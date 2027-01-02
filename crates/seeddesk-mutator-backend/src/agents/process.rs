use super::{
    diagnostics::{
        fence_agent_diagnostics, run_agent_diagnostic_reader_keeping, AgentDiagnosticRecord,
        KeptStartupStderr,
    },
    events::{
        agent_event_capacity, agent_event_channel, AgentEvent, AgentEventReceiver,
        AgentEventReservation, MAX_QUEUED_AGENT_WRITES,
    },
    model::Backend,
};
use crate::events::mpsc::{self, SyncSender, TrySendError};
use crate::{
    child_exit_observed_without_reaping, kill_process_group, queue_terminated_child_for_reaping,
    try_wait_observed_child, wait_observed_child, ChatProcessLease, SandboxCommand,
};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::desktop_observation::ObservedProcess;
use serde_json::Value;
use std::{
    io::{self, BufRead, BufReader, Write},
    mem,
    os::{
        fd::{AsRawFd, RawFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Child, Command, Stdio},
    sync::Arc,
    thread,
};

/// Stream lines carry large tool results and attachments, not just messages; keep higher than
/// message cap.
pub const MAX_AGENT_STREAM_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Shared process plumbing for backends speaking newline-delimited JSON over stdin/stdout (shared
/// framing, size bounds, and failure reporting; only message vocabulary differs).
pub struct AgentProcess {
    pub child: Child,
    /// The private provider state this process runs on, with the mirror of
    /// its account's sign-in. Released once the exit fence proves the
    /// process gone ([`Self::poll_fenced_termination`]).
    pub provider_state: Option<super::ProviderState>,
    /// Exact identity captured beside spawn. It is exported only through the
    /// frontend's transient process-role declaration and never persisted.
    process_identity: Option<ObservedProcess>,
    pub input: AgentInput,
    pub events: AgentEventReceiver,
    /// Kill delivery alone is not an ownership fence; leader must be reaped and output writers
    /// closed.
    termination_started: bool,
    reaped: bool,
    /// Generic drops transfer waitpid ownership to the process-wide reaper.
    /// Provider replacement never does: it retains the Child and observes
    /// exit itself before another provider can enter the same worktree.
    reaping_queued: bool,
    /// Drops before startup completes must synchronously reap so recovery never races a
    /// half-started process.
    pub startup_complete: bool,
    /// Stdout/stderr pipe inodes used to detect escaped sandbox processes holding write ends after
    /// the monitor exits, which would otherwise block the output reader from seeing EOF.
    output_pipes: Vec<u64>,
    output_readers: Vec<SharedOutputPipe>,
    startup_lease: Option<ChatProcessLease>,
    /// The beginning of what the process wrote to stderr, for a provider that says only there
    /// why it could not start.
    kept_stderr: Option<Arc<KeptStartupStderr>>,
    /// When escaped holders were last looked for; the scan reads every
    /// process's descriptors, so a stop polled every few milliseconds repeats
    /// it only every [`ESCAPED_HOLDER_SCAN_INTERVAL`].
    escaped_holders_scanned_at: Option<std::time::Instant>,
}

const ESCAPED_HOLDER_SCAN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

fn pipe_inode(descriptor: RawFd) -> Option<u64> {
    let mut status = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe { libc::fstat(descriptor, &mut status) } != 0
        || status.st_mode & libc::S_IFMT != libc::S_IFIFO
    {
        return None;
    }
    Some(status.st_ino)
}

/// Bwrap arms --die-with-parent post-fork, leaking sandbox writers; kill ONLY write-end holders
/// (child spawns inherit read ends until exec).
pub fn kill_output_pipe_holders(pipes: &[u64]) -> usize {
    kill_output_pipe_holders_checked(pipes).unwrap_or(0)
}

fn kill_output_pipe_holders_checked(pipes: &[u64]) -> io::Result<usize> {
    if pipes.is_empty() {
        return Ok(0);
    }
    let names: Vec<String> = pipes
        .iter()
        .map(|inode| format!("pipe:[{inode}]"))
        .collect();
    let own = std::process::id();
    let processes = std::fs::read_dir("/proc")?;
    let mut killed = 0;
    for entry in processes.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == own {
            continue;
        }
        let Ok(descriptors) = std::fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        let holds = descriptors.flatten().any(|descriptor| {
            std::fs::read_link(descriptor.path())
                .is_ok_and(|target| names.iter().any(|name| target.as_os_str() == name.as_str()))
                && opened_for_writing(&entry.path().join("fdinfo").join(descriptor.file_name()))
        });
        if holds {
            if let Ok(pid) = libc::pid_t::try_from(pid) {
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
                killed += 1;
            }
        }
    }
    Ok(killed)
}

/// Whether the descriptor `fdinfo` describes was opened for writing. One that
/// can no longer be read belongs to a process that has gone or has closed it.
fn opened_for_writing(fdinfo: &std::path::Path) -> bool {
    std::fs::read_to_string(fdinfo).is_ok_and(|info| {
        info.lines()
            .find_map(|line| line.strip_prefix("flags:"))
            .and_then(|flags| u32::from_str_radix(flags.trim(), 8).ok())
            .is_some_and(|flags| {
                flags & libc::O_ACCMODE.unsigned_abs() != libc::O_RDONLY.unsigned_abs()
            })
    })
}

/// Share the actual read end with its reader, without duplicating a descriptor.
#[derive(Clone)]
pub(in crate::agents) struct SharedOutputPipe(Arc<std::fs::File>, Option<u64>);
impl AsRawFd for SharedOutputPipe {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}
impl io::Read for SharedOutputPipe {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        io::Read::read(&mut &*self.0, bytes)
    }
}

fn outputs_closed(outputs: &[SharedOutputPipe]) -> io::Result<bool> {
    for output in outputs {
        let mut descriptor = libc::pollfd {
            fd: output.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut descriptor, 1, 0) } < 0 {
            return Err(io::Error::last_os_error());
        }
        if descriptor.revents & libc::POLLHUP == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Every failed startup kills the group, reaps the monitor, then kills escaped
/// write-end holders. The read ends pin the identities throughout the scan.
fn clean_failed_startup(
    child: Option<&mut Child>,
    reaped: &mut bool,
    outputs: &[SharedOutputPipe],
) -> Result<()> {
    if !*reaped {
        let child =
            child.context("failed-startup monitor is unavailable; cleanup is still finishing")?;
        kill_process_group(child);
        let _ = child.kill();
        wait_observed_child(child).context("reap guarded child after failed startup")?;
        *reaped = true;
    }
    let pipes: Vec<_> = outputs.iter().filter_map(|output| output.1).collect();
    ensure!(
        pipes.len() == outputs.len(),
        "provider output pipe identities are unavailable; cleanup is still finishing"
    );
    kill_output_pipe_holders_checked(&pipes).context("find escaped provider output holders")?;
    ensure!(
        outputs_closed(outputs)?,
        "provider startup cleanup is still finishing"
    );
    Ok(())
}

fn defer_startup_cleanup(
    outputs: Vec<SharedOutputPipe>,
    lease: Option<ChatProcessLease>,
    monitor: Option<(u32, Option<u64>)>,
) {
    let _ = crate::diagnostic_line(
        "mutator_provider_startup_cleanup_pending: provider startup cleanup is still finishing\n"
            .to_owned(),
    );
    // If the worker cannot start, retain the fence rather than permit a second
    // provider to enter a worktree whose first one might still be alive.
    let held = Arc::new((outputs, lease));
    let finishing = Arc::clone(&held);
    if thread::Builder::new()
        .name("mutator-startup-cleanup".into())
        .spawn(move || {
            let pipes: Vec<_> = finishing.0.iter().filter_map(|p| p.1).collect();
            loop {
                let monitor_gone = monitor.is_none_or(|(pid, ticks)| match ticks {
                    Some(ticks) => match crate::vm_controller::process_start_ticks(pid) {
                        Some(current) => current != ticks,
                        None => std::fs::symlink_metadata(format!("/proc/{pid}"))
                            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound),
                    },
                    None => std::fs::symlink_metadata(format!("/proc/{pid}"))
                        .is_err_and(|error| error.kind() == io::ErrorKind::NotFound),
                });
                if pipes.len() == finishing.0.len()
                    && kill_output_pipe_holders_checked(&pipes).is_ok()
                    && monitor_gone
                    && outputs_closed(&finishing.0).unwrap_or(false)
                {
                    break;
                }
                let bound = seeddesk_wait::Once::after(ESCAPED_HOLDER_SCAN_INTERVAL);
                if let Some(output) = finishing
                    .0
                    .iter()
                    .find(|output| !outputs_closed(std::slice::from_ref(*output)).unwrap_or(false))
                {
                    let _ = seeddesk_wait::ready(
                        output.0.as_ref(),
                        seeddesk_wait::Interest::Ended,
                        &bound,
                    );
                } else if let Some(process) = monitor
                    .filter(|_| !monitor_gone)
                    .and_then(|(pid, _)| seeddesk_wait::Process::pin(pid).ok().flatten())
                {
                    let _ = process.wait(&bound);
                } else {
                    // Kernel observation failed and no remaining pipe writer
                    // or monitor provides an event to announce its recovery.
                    #[allow(clippy::disallowed_methods)]
                    // sleep: exempt failed procfs observation has no readiness event
                    let _ = seeddesk_wait::pause(&bound);
                }
            }
        })
        .is_err()
    {
        std::mem::forget(held);
    }
}

pub struct AgentStartupGuard {
    pub child: Option<Child>,
    pub(in crate::agents) stdout: Option<SharedOutputPipe>,
    stderr: Option<SharedOutputPipe>,
    lease: Option<ChatProcessLease>,
    disarmed: bool,
}

impl AgentStartupGuard {
    pub fn new(mut child: Child) -> Self {
        // Capture immediately, while Child still owns both output handles.
        let stdout_identity = child
            .stdout
            .as_ref()
            .and_then(|pipe| pipe_inode(pipe.as_raw_fd()));
        let stdout = child.stdout.take().map(|pipe| {
            SharedOutputPipe(
                Arc::new(std::fs::File::from(std::os::fd::OwnedFd::from(pipe))),
                stdout_identity,
            )
        });
        let stderr_identity = child
            .stderr
            .as_ref()
            .and_then(|pipe| pipe_inode(pipe.as_raw_fd()));
        let stderr = child.stderr.take().map(|pipe| {
            SharedOutputPipe(
                Arc::new(std::fs::File::from(std::os::fd::OwnedFd::from(pipe))),
                stderr_identity,
            )
        });
        Self {
            child: Some(child),
            stdout,
            stderr,
            lease: None,
            disarmed: false,
        }
    }
    fn outputs(&self) -> Vec<SharedOutputPipe> {
        self.stdout
            .iter()
            .chain(self.stderr.iter())
            .cloned()
            .collect()
    }
    pub fn child_mut(&mut self) -> Result<&mut Child> {
        self.child
            .as_mut()
            .context("agent startup guard lost its child before setup completed")
    }
    pub fn try_wait(&mut self) -> Result<Option<std::process::ExitStatus>> {
        let status = try_wait_observed_child(self.child_mut()?)
            .context("poll guarded child during startup")?;
        if status.is_some() {
            self.child.take();
        }
        Ok(status)
    }
    fn cleanup(&mut self) -> Result<()> {
        let outputs = self.outputs();
        let mut reaped = self.child.is_none();
        let monitor = self.child.as_ref().map(|child| {
            (
                child.id(),
                crate::vm_controller::process_start_ticks(child.id()),
            )
        });
        let result = clean_failed_startup(self.child.as_mut(), &mut reaped, &outputs);
        if result.is_err() {
            if !reaped {
                if let Some(child) = &self.child {
                    queue_terminated_child_for_reaping(child.id() as libc::pid_t);
                }
            }
            defer_startup_cleanup(
                outputs,
                self.lease.take(),
                if reaped { None } else { monitor },
            );
        }
        self.child.take();
        self.disarmed = true;
        result
    }
    pub fn terminate_and_reap(mut self) -> Result<()> {
        self.cleanup()
    }
    pub fn disarm(mut self) -> Result<Child> {
        self.disarmed = true;
        self.child
            .take()
            .context("agent startup guard lost its child while completing setup")
    }
}
impl Drop for AgentStartupGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            let _ = self.cleanup();
        }
    }
}

pub struct AgentWrite {
    pub bytes: Vec<u8>,
    pub diagnostic_fence: Option<u64>,
    pub delivery_id: Option<u64>,
}

/// The provider writer runs on its own thread. Chunking keeps large envelopes
/// flowing without either a content limit or work on the window thread.
pub fn write_agent_request(input: &mut impl Write, bytes: &[u8]) -> Result<()> {
    for chunk in bytes.chunks(64 * 1024) {
        input.write_all(chunk).context("write agent request")?;
    }
    input.flush().context("flush agent request")
}

pub struct AgentInput {
    pub writes: SyncSender<AgentWrite>,
    pub pending_fence: Option<u64>,
    pub next_delivery_id: u64,
}

impl AgentInput {
    pub fn begin_turn(&mut self, epoch: u64) -> Result<()> {
        if self.pending_fence.is_some() {
            bail!("an agent turn fence was queued without its request");
        }
        self.pending_fence = Some(epoch);
        Ok(())
    }

    pub fn send(&mut self, bytes: Vec<u8>, tracked: bool) -> Result<Option<u64>> {
        let delivery_id = tracked.then(|| {
            let id = self.next_delivery_id;
            self.next_delivery_id = self.next_delivery_id.wrapping_add(1).max(1);
            id
        });
        let write = AgentWrite {
            bytes,
            diagnostic_fence: self.pending_fence.take(),
            delivery_id,
        };
        match self.writes.try_send(write) {
            Ok(()) => Ok(delivery_id),
            Err(TrySendError::Full(write)) => {
                self.pending_fence = write.diagnostic_fence;
                bail!("agent input queue is full; the agent is not reading its requests")
            }
            Err(TrySendError::Disconnected(write)) => {
                self.pending_fence = write.diagnostic_fence;
                bail!("agent input writer stopped")
            }
        }
    }

    /// Discards the pending diagnostic boundary when a request is rejected before writer admission;
    /// retaining it would make every retry fail at `begin_turn` before reaching the provider.
    pub fn abandon_pending_fence(&mut self) {
        self.pending_fence = None;
    }

    /// Advances the diagnostic reader to `epoch` for an agent-initiated turn without writing to the
    /// agent; travels through the writer so queued diagnostics stay on the prior turn, and is
    /// discarded on queue refusal so it cannot block the next request.
    pub fn fence_without_request(&mut self, epoch: u64) -> Result<()> {
        self.begin_turn(epoch)?;
        self.send(Vec::new(), false).map(|_| ()).inspect_err(|_| {
            self.abandon_pending_fence();
        })
    }
}

/// Cannot use BufRead::read_line because it allocates an unbounded line before reporting length.
pub fn read_bounded_agent_line<R: BufRead>(
    reader: &mut R,
    line: &mut Vec<u8>,
    limit: usize,
) -> io::Result<usize> {
    line.clear();
    let probe_limit = limit.checked_add(1).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "agent line limit overflowed")
    })?;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return if line.is_empty() {
                Ok(0)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "agent protocol frame ended without a newline",
                ))
            };
        }
        let available_probe = available.len().min(probe_limit.saturating_sub(line.len()));
        let take = available[..available_probe]
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available_probe, |index| index + 1);
        let next_len = line.len().checked_add(take).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "agent message size overflowed")
        })?;
        line.try_reserve(take).map_err(|error| {
            io::Error::other(format!(
                "could not reserve bounded agent protocol frame memory: {error}"
            ))
        })?;
        let ended = available[take - 1] == b'\n';
        line.extend_from_slice(&available[..take]);
        reader.consume(take);
        if next_len > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("agent message exceeded {limit} bytes"),
            ));
        }
        if ended {
            return Ok(line.len());
        }
    }
}

/// How much of an oversized frame's beginning names its record.
const FRAME_HEAD_BYTES: usize = 64;

/// Whether an oversized frame may be dropped instead of ending the chat, judged by its first
/// [`FRAME_HEAD_BYTES`]. Pi's `agent_end` repeats every message of the finished run, pictures
/// included, and carries nothing the earlier records have not.
fn oversized_frame_is_redundant(backend: Backend, head: &[u8]) -> bool {
    backend == Backend::Pi && head.starts_with(br#"{"type":"agent_end""#)
}

/// Reads past the rest of the current frame, its newline included.
fn skip_agent_frame<R: BufRead>(reader: &mut R) -> io::Result<()> {
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "agent protocol frame ended without a newline",
            ));
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let take = newline.map_or(available.len(), |index| index + 1);
        reader.consume(take);
        if newline.is_some() {
            return Ok(());
        }
    }
}

/// Reserve full frame budget only once bytes are readable so silent pipes hold nothing and partial
/// reads cannot deadlock. An oversized frame is an error unless it repeats what `backend` already
/// reported; such a frame is skipped and the next one read.
pub fn read_bounded_agent_line_reserved<R: BufRead>(
    reader: &mut R,
    line: &mut Vec<u8>,
    limit: usize,
    backend: Backend,
) -> io::Result<Option<AgentEventReservation>> {
    line.clear();
    let mut reservation: Option<AgentEventReservation> = None;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if line.is_empty() {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "agent protocol frame ended without a newline",
            ));
        }
        let take = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |index| index + 1);
        let next_len = line.len().checked_add(take).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "agent message size overflowed")
        })?;
        if next_len > limit {
            let head: Vec<u8> = line
                .iter()
                .chain(available)
                .take(FRAME_HEAD_BYTES)
                .copied()
                .collect();
            if oversized_frame_is_redundant(backend, &head) {
                skip_agent_frame(reader)?;
                // The next frame can be a long time coming: hold neither the memory nor the
                // shared budget of the dropped one until then.
                *line = Vec::new();
                reservation = None;
                continue;
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("agent message exceeded {limit} bytes"),
            ));
        }
        if reservation.is_none() {
            reservation = agent_event_capacity().reserve(limit.max(1));
            if reservation.is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "agent message limit exceeds the global event budget",
                ));
            }
        }
        line.try_reserve(take).map_err(|error| {
            io::Error::other(format!(
                "could not reserve bounded agent protocol frame memory: {error}"
            ))
        })?;
        line.extend_from_slice(&available[..take]);
        let complete = available[take - 1] == b'\n';
        reader.consume(take);
        if complete {
            return Ok(reservation);
        }
    }
}

/// Lets the child inherit `descriptors` at their parent fd numbers; use only for unreferenced
/// leases, since fds whose numbers the child is told go through spawner slots.
pub fn inherit_file_descriptors(command: &mut Command, descriptors: &[RawFd]) {
    if !descriptors.is_empty() {
        let descriptors = descriptors.to_vec();
        unsafe {
            command.pre_exec(move || {
                for descriptor in &descriptors {
                    let flags = libc::fcntl(*descriptor, libc::F_GETFD);
                    if flags < 0
                        || libc::fcntl(*descriptor, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }
}

pub fn inherit_chat_process_lease(command: &mut Command, lease: Option<&ChatProcessLease>) {
    let descriptors = lease
        .map(|lease| vec![lease.file.as_raw_fd()])
        .unwrap_or_default();
    inherit_file_descriptors(command, &descriptors);
}

impl AgentProcess {
    #[cfg(any(test, feature = "test-support"))]
    pub fn start(command: Command, backend: Backend) -> Result<Self> {
        Self::start_inner(command.into(), backend, None)
    }

    pub fn start_with_provider_lease(
        command: SandboxCommand,
        backend: Backend,
        provider_lease: ChatProcessLease,
    ) -> Result<Self> {
        Self::start_inner(command, backend, Some(provider_lease))
    }

    fn start_inner(
        mut command: SandboxCommand,
        backend: Backend,
        provider_lease: Option<ChatProcessLease>,
    ) -> Result<Self> {
        let label = backend.label();
        let diagnostic_record = match command.quarantine_stderr_path() {
            Some(path) => AgentDiagnosticRecord::Quarantine(path.to_owned()),
            None => AgentDiagnosticRecord::Journal,
        };
        // The sandbox holds the provider lease: as its `--sync-fd`, which a
        // provider's sandbox is built with, or else as a lease alone.
        if let Some(lease) = &provider_lease {
            command.hold(lease.file.as_raw_fd());
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Put the outer Bubblewrap monitor in its own process group so stopping signals the
            // monitor/setup helpers without hitting the window's group; Bubblewrap's
            // die-with-parent kills the PID-namespace init (agent), and the kernel kills all
            // descendants regardless of group or session.
            .process_group(0);
        let child = command
            .spawn_supervised()
            .with_context(|| format!("start exact {label} agent process"))?;
        let process_identity =
            crate::vm_controller::process_start_ticks(child.id()).map(|start_ticks| {
                ObservedProcess {
                    pid: child.id(),
                    start_ticks,
                }
            });
        // Retain our inherited-fence copy until startup succeeds or checked
        // cleanup proves the monitor and every output holder are gone.
        let mut starting = AgentStartupGuard::new(child);
        starting.lease = provider_lease;
        let setup = (|| -> Result<_> {
            let mut input = starting
                .child_mut()?
                .stdin
                .take()
                .with_context(|| format!("{label} agent process has no stdin"))?;
            let output = starting
                .stdout
                .clone()
                .with_context(|| format!("{label} agent process has no stdout"))?;
            let diagnostics = starting
                .stderr
                .clone()
                .with_context(|| format!("{label} agent process has no stderr"))?;
            let output_readers = starting.outputs();
            let output_pipes = output_readers.iter().filter_map(|p| p.1).collect();
            let (sender, events) = agent_event_channel();
            let (write_sender, writes) = mpsc::sync_channel::<AgentWrite>(MAX_QUEUED_AGENT_WRITES);
            let (diagnostic_control, diagnostic_reader_control) = UnixStream::pair()
                .with_context(|| format!("create {label} diagnostic turn fence"))?;
            // The writer's end hanging up is what stops the diagnostic reader, so
            // end it for every copy a concurrent spawn may still hold.
            let mut diagnostic_control =
                seeddesk_core::socket_end::EndOnDrop::new(diagnostic_control);
            let diagnostic_reader_acknowledgement = diagnostic_reader_control
                .try_clone()
                .with_context(|| format!("clone {label} diagnostic turn fence"))?;
            let diagnostic_sender = sender.clone();
            let kept_stderr =
                (backend == Backend::Pi).then(|| Arc::new(KeptStartupStderr::default()));
            let diagnostic_kept = kept_stderr.clone();
            // Both threads below can notice a failed start first.
            let writer_stderr = kept_stderr.clone();
            let ended_stderr = kept_stderr.clone();
            thread::Builder::new()
                .name(format!("mutator-{}-diagnostics", backend.diagnostic_name()))
                .spawn(move || {
                    run_agent_diagnostic_reader_keeping(
                        diagnostics,
                        diagnostic_reader_control,
                        diagnostic_reader_acknowledgement,
                        backend,
                        diagnostic_sender,
                        diagnostic_record,
                        diagnostic_kept,
                    );
                })
                .with_context(|| format!("start {label} diagnostic reader"))?;
            let writer_sender = sender.clone();
            thread::Builder::new()
                .name(format!("mutator-{}-writer", backend.diagnostic_name()))
                .spawn(move || {
                    while let Ok(write) = writes.recv() {
                        let result = (|| -> Result<()> {
                            if let Some(epoch) = write.diagnostic_fence {
                                fence_agent_diagnostics(&mut diagnostic_control, epoch)
                                    .context("fence diagnostics before agent request")?;
                            }
                            write_agent_request(&mut input, &write.bytes)
                        })();
                        if let Err(error) = result {
                            if let Some(stderr) = &writer_stderr {
                                stderr.wait_ended();
                            }
                            let _ = writer_sender.send(AgentEvent::Failed(format!(
                                "write {label} stream: {error:#}"
                            )));
                            return;
                        }
                        if let Some(delivery_id) = write.delivery_id {
                            if writer_sender
                                .send(AgentEvent::InputWritten { delivery_id })
                                .is_err()
                            {
                                return;
                            }
                        }
                    }
                })
                .with_context(|| format!("start {label} writer"))?;
            thread::Builder::new()
                .name(format!("mutator-{}-reader", backend.diagnostic_name()))
                .spawn(move || {
                    let mut reader = BufReader::new(output);
                    let mut line = Vec::new();
                    loop {
                        match read_bounded_agent_line_reserved(
                            &mut reader,
                            &mut line,
                            MAX_AGENT_STREAM_FRAME_BYTES,
                            backend,
                        ) {
                            Ok(None) => {
                                if let Some(stderr) = &ended_stderr {
                                    stderr.wait_ended();
                                }
                                let _ = sender.send(AgentEvent::Ended);
                                return;
                            }
                            Ok(Some(reservation)) => {
                                match serde_json::from_slice::<serde::de::IgnoredAny>(&line) {
                                    Ok(_) => {
                                        if sender
                                            .send_reserved(
                                                AgentEvent::Message {
                                                    bytes: mem::take(&mut line),
                                                    observed_at: seeddesk_core::clock::behaviour(),
                                                },
                                                reservation,
                                            )
                                            .is_err()
                                        {
                                            return;
                                        }
                                    }
                                    Err(error) => {
                                        drop(reservation);
                                        let _ = sender.send(AgentEvent::Failed(format!(
                                            "{label} emitted invalid JSON: {error}"
                                        )));
                                        let _ = sender.send(AgentEvent::Ended);
                                        return;
                                    }
                                }
                            }
                            Err(error) => {
                                let _ = sender.send(AgentEvent::Failed(format!(
                                    "read {label} stream: {error}"
                                )));
                                let _ = sender.send(AgentEvent::Ended);
                                return;
                            }
                        }
                    }
                })
                .with_context(|| format!("start {label} reader"))?;
            Ok((
                write_sender,
                events,
                output_pipes,
                output_readers,
                kept_stderr,
            ))
        })();
        let (write_sender, events, output_pipes, output_readers, kept_stderr) = match setup {
            Ok(ready) => ready,
            Err(error) => {
                return match starting.cleanup() {
                    Ok(()) => Err(error),
                    Err(cleanup) => Err(error.context(format!(
                        "provider startup cleanup is still finishing: {cleanup:#}"
                    ))),
                };
            }
        };
        let startup_lease = starting.lease.take();
        Ok(Self {
            child: starting.disarm()?,
            provider_state: None,
            process_identity,
            input: AgentInput {
                writes: write_sender,
                pending_fence: None,
                next_delivery_id: 1,
            },
            events,
            termination_started: false,
            reaped: false,
            reaping_queued: false,
            startup_complete: false,
            output_pipes,
            output_readers,
            startup_lease,
            kept_stderr,
            escaped_holders_scanned_at: None,
        })
    }

    /// Why the process says it could not start, from its stderr. Complete once
    /// [`AgentEvent::Ended`] arrived; `None` for a provider whose stderr is not kept.
    pub(in crate::agents) fn startup_reason(&self) -> Option<String> {
        self.kept_stderr.as_ref()?.reason()
    }

    pub(in crate::agents) fn send(&mut self, message: &Value) -> Result<()> {
        let bytes = crate::encode_content_json(message)?;
        self.input.send(bytes, false).map(|_| ())
    }

    /// The provider sandbox root this host spawned, guarded against PID reuse.
    pub fn process_identity(&self) -> Option<ObservedProcess> {
        self.process_identity.clone()
    }

    pub(in crate::agents) fn send_tracked(&mut self, message: &Value) -> Result<u64> {
        let bytes = crate::encode_content_json(message)?;
        self.input
            .send(bytes, true)?
            .context("tracked agent write did not receive a delivery identifier")
    }

    pub(in crate::agents) fn begin_turn(&mut self, epoch: u64) -> Result<()> {
        self.input.begin_turn(epoch)
    }

    pub(in crate::agents) fn abandon_pending_fence(&mut self) {
        self.input.abandon_pending_fence();
    }

    /// Begin a provider-owned termination without giving another waiter its
    /// PID. The chat host can then prove exit before replacement or ownership
    /// release, while Drop still has a nonblocking fallback.
    pub fn begin_fenced_termination(&mut self) {
        if self.termination_started || self.reaped {
            self.kill_escaped_output_holders();
            return;
        }
        self.termination_started = true;
        kill_process_group(&self.child);
        let _ = self.child.kill();
    }

    /// Kills escaped sandbox processes still holding output pipe write ends after monitor exit;
    /// repeated on termination start and every fence poll while output stays open, even after the
    /// monitor is reaped.
    fn kill_escaped_output_holders(&mut self) {
        if !self.termination_started {
            return;
        }
        if self.escaped_holders_scanned_at.is_some_and(|at| {
            seeddesk_core::clock::behaviour_since(at) < ESCAPED_HOLDER_SCAN_INTERVAL
        }) {
            return;
        }
        let monitor_exited =
            self.reaped || child_exit_observed_without_reaping(&self.child).unwrap_or(false);
        if !monitor_exited {
            return;
        }
        self.escaped_holders_scanned_at = Some(seeddesk_core::clock::behaviour());
        kill_output_pipe_holders(&self.output_pipes);
    }

    pub(in crate::agents) fn fenced_termination_started(&self) -> bool {
        self.termination_started
    }

    pub fn mark_startup_complete(&mut self) {
        self.startup_complete = true;
        self.startup_lease.take();
    }

    pub fn poll_fenced_termination(&mut self) -> Result<bool> {
        ensure!(
            !self.reaping_queued,
            "provider exit proof was transferred to the background reaper"
        );
        if !self.reaped {
            self.begin_fenced_termination();
            if !child_exit_observed_without_reaping(&self.child)
                .context("observe terminated provider leader")?
            {
                return Ok(false);
            }
            // Signal the process group before reaping the zombie so its PID/PGID stays pinned
            // against reuse.
            kill_process_group(&self.child);
            wait_observed_child(&mut self.child).context("reap terminated provider leader")?;
            self.reaped = true;
        }
        // Retry escaped-holder kill after reaping in case the monitor exited mid-race leaving
        // namespace init writers.
        self.kill_escaped_output_holders();
        let exited = outputs_closed(&self.output_readers)
            .context("observe terminated provider output writers")?;
        if exited {
            // Stop credential mirror only after output writers close; an active mirror would copy a
            // replacement account's sign-in over this one.
            self.provider_state.take();
        }
        Ok(exited)
    }

    /// Wait until fenced termination has reaped the provider leader and every
    /// output pipe writer has closed, waking directly on leader exit or pipe
    /// hang-up rather than asserting on a single nonblocking poll.
    #[cfg(test)]
    pub fn wait_for_fenced_termination(&mut self) -> Result<()> {
        let deadline = seeddesk_test_seal::hang_guard::deadline(
            crate::tests_prelude::TEST_LOADED_PROCESS_DEADLINE,
        );
        let monitor = (!self.reaped)
            .then(|| seeddesk_wait::Process::of_child(&self.child))
            .transpose()?;
        while !self.poll_fenced_termination()? {
            ensure!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "provider cleanup never settled its exit fence"
            );
            let remaining = seeddesk_test_seal::hang_guard::remaining(deadline)
                .unwrap_or_default()
                .min(ESCAPED_HOLDER_SCAN_INTERVAL);
            let bound = seeddesk_wait::Once::after(remaining);
            if !self.reaped {
                if let Some(monitor) = monitor.as_ref() {
                    let _ = monitor.wait(&bound);
                }
            } else if let Some(output) = self
                .output_readers
                .iter()
                .find(|output| !outputs_closed(std::slice::from_ref(*output)).unwrap_or(false))
            {
                let _ =
                    seeddesk_wait::ready(output.0.as_ref(), seeddesk_wait::Interest::Ended, &bound);
            }
        }
        Ok(())
    }

    /// Nonblocking fallback for owners that are being dropped rather than
    /// retained across a provider-replacement fence.
    pub fn terminate(&mut self) {
        if self.reaped || self.reaping_queued {
            return;
        }
        self.begin_fenced_termination();
        if !self.startup_complete {
            // Do not hand Child to background reaper on incomplete startup; Drop must reap it
            // before scanning escaped holders.
            return;
        }
        if let Ok(pid) = libc::pid_t::try_from(self.child.id()) {
            queue_terminated_child_for_reaping(pid);
            self.reaping_queued = true;
        }
    }
}

impl Drop for AgentProcess {
    fn drop(&mut self) {
        if !self.startup_complete {
            let monitor = self
                .process_identity
                .as_ref()
                .map(|p| (p.pid, Some(p.start_ticks)))
                .or_else(|| {
                    Some((
                        self.child.id(),
                        crate::vm_controller::process_start_ticks(self.child.id()),
                    ))
                });
            if clean_failed_startup(
                Some(&mut self.child),
                &mut self.reaped,
                &self.output_readers,
            )
            .is_err()
            {
                if !self.reaped {
                    queue_terminated_child_for_reaping(self.child.id() as libc::pid_t);
                }
                defer_startup_cleanup(
                    std::mem::take(&mut self.output_readers),
                    self.startup_lease.take(),
                    if self.reaped { None } else { monitor },
                );
            }
            return;
        }
        self.terminate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_for_fenced_termination_waits_for_output_pipe_closure_after_monitor_exit() {
        struct GuardedChild(Child);
        impl Drop for GuardedChild {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg("printf '{\"ready\":true}\\n'; exec sleep infinity");
        let mut process = AgentProcess::start(command, Backend::Claude).unwrap();
        assert!(matches!(
            process
                .events
                .recv_timeout(crate::tests_prelude::TEST_LOADED_PROCESS_DEADLINE)
                .unwrap(),
            AgentEvent::Message { .. }
        ));
        process.mark_startup_complete();

        // Hold an extra writer on stdout while the leader exits and is reaped,
        // so the first nonblocking poll returns Ok(false) with `reaped == true`.
        let writer_fd = std::fs::OpenOptions::new()
            .write(true)
            .open(format!("/proc/{}/fd/1", process.child.id()))
            .unwrap();
        let monitor = seeddesk_wait::Process::of_child(&process.child).unwrap();
        process.begin_fenced_termination();
        assert!(monitor.wait(&seeddesk_wait::Forever).unwrap());
        assert!(
            !process.poll_fenced_termination().unwrap(),
            "first poll must report Ok(false) while an extra stdout writer stays open"
        );
        assert!(process.reaped);

        // Move the writer fd into a surviving child process so cleanup kills it
        // and wait_for_fenced_termination wakes on POLLHUP once its pipe closes.
        let mut writer = GuardedChild(
            Command::new("/bin/sleep")
                .arg("infinity")
                .stdin(Stdio::null())
                .stdout(Stdio::from(writer_fd))
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );

        process.wait_for_fenced_termination().unwrap();
        assert!(process.poll_fenced_termination().unwrap());
        let status = writer.0.wait().unwrap();
        assert!(!status.success(), "escaped output holder must be killed");
    }
}
