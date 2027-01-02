use super::{
    events::{AgentEvent, AgentEventSender},
    model::Backend,
    transport::agent_transport_problem,
};
use crate::diagnostic_line;
use crate::events::mpsc::TrySendError;
use std::{
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    time::{Duration, Instant},
};

pub const MAX_RETAINED_TRANSCRIPT_BYTES: usize = 1024 * 1024;
pub const MAX_QUARANTINE_STDERR_BYTES: u64 = 1024 * 1024;
/// What a Quarantine stderr file is cut down to once it outgrows its limit:
/// its newest part, leaving room so a chatty provider does not rewrite the
/// whole file for every line.
const QUARANTINE_STDERR_KEPT_BYTES: u64 = MAX_QUARANTINE_STDERR_BYTES / 4 * 3;
pub const MAX_AGENT_DIAGNOSTIC_BYTES: usize = 64 * 1024;
pub const AGENT_DIAGNOSTIC_FENCE_ACK: u8 = 0xa5;
pub const AGENT_DIAGNOSTIC_FENCE_TIMEOUT: Duration = Duration::from_secs(5);
#[derive(Default)]
pub struct AgentDiagnosticFramer {
    pub line: Vec<u8>,
    overflowed: bool,
    line_turn_epoch: Option<u64>,
    line_observed_at: Option<Instant>,
}

impl AgentDiagnosticFramer {
    pub fn observe(
        &mut self,
        bytes: &[u8],
        backend: Backend,
        turn_epoch: u64,
        observed_at: Instant,
        sender: &AgentEventSender,
    ) -> bool {
        for &byte in bytes {
            if byte == b'\n' {
                if !self.emit(backend, sender) {
                    return false;
                }
                continue;
            }
            if self.line_turn_epoch.is_none() {
                self.line_turn_epoch = Some(turn_epoch);
                self.line_observed_at = Some(observed_at);
            }
            if self.overflowed {
                continue;
            }
            if self.line.len() == MAX_AGENT_DIAGNOSTIC_BYTES {
                self.line.clear();
                self.overflowed = true;
            } else {
                self.line.push(byte);
            }
        }
        true
    }

    fn finish(&mut self, backend: Backend, sender: &AgentEventSender) -> bool {
        if !self.line.is_empty() || self.overflowed {
            return self.emit(backend, sender);
        }
        true
    }

    fn emit(&mut self, backend: Backend, sender: &AgentEventSender) -> bool {
        let turn_epoch = self.line_turn_epoch.take();
        let observed_at = self.line_observed_at.take();
        let event = if self.overflowed {
            None
        } else {
            agent_transport_problem(&String::from_utf8_lossy(&self.line), backend).and_then(
                |detail| {
                    Some(AgentEvent::TransportProblem {
                        detail,
                        turn_epoch: turn_epoch?,
                        observed_at: observed_at?,
                    })
                },
            )
        };
        self.line.clear();
        self.overflowed = false;
        match event.map(|event| sender.try_send(event)) {
            None | Some(Ok(())) | Some(Err(TrySendError::Full(_))) => true,
            Some(Err(TrySendError::Disconnected(_))) => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentDiagnosticRecord {
    Journal,
    /// Quarantine stderr can echo untrusted reviewed content, so the shared component log records
    /// only the byte count while raw bytes go to this private chat-store file for host terminal
    /// inspection.
    Quarantine(std::path::PathBuf),
}

impl AgentDiagnosticRecord {
    fn record(&self, backend: Backend, bytes: &[u8]) {
        match self {
            Self::Journal => {
                // Keep the agent's complete diagnostics in the Mutator
                // journal incrementally, without retaining an unbounded line.
                let _ = diagnostic_line(String::from_utf8_lossy(bytes).into_owned());
            }
            Self::Quarantine(path) => {
                let kept = append_quarantine_stderr(path, bytes);
                let _ = diagnostic_line(format!(
                    "mutator_quarantine_provider_stderr backend={} bytes={} kept={}\n",
                    backend.diagnostic_name(),
                    bytes.len(),
                    kept.is_ok()
                ));
            }
        }
    }
}

/// Append `bytes` to the Quarantine stderr file at `path`, an owned regular
/// file opened without following a link, and drop its oldest part once it
/// outgrows [`MAX_QUARANTINE_STDERR_BYTES`].
pub fn append_quarantine_stderr(path: &std::path::Path, bytes: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::other(
            "the Quarantine stderr file is not an owned regular file",
        ));
    }
    append_bounded(&mut file, bytes)
}

/// Appends to a read+append fd and trims to the newest bytes past MAX_QUARANTINE_STDERR_BYTES;
/// operates strictly on the fd so an unlinked directory cannot redirect writes.
pub fn append_bounded(file: &mut std::fs::File, bytes: &[u8]) -> io::Result<()> {
    use std::io::{Seek as _, SeekFrom};
    file.write_all(bytes)?;
    let length = file.metadata()?.len();
    if length > MAX_QUARANTINE_STDERR_BYTES {
        let mut newest = Vec::new();
        file.seek(SeekFrom::Start(length - QUARANTINE_STDERR_KEPT_BYTES))?;
        (&mut *file)
            .take(QUARANTINE_STDERR_KEPT_BYTES)
            .read_to_end(&mut newest)?;
        // Appending writes at the new end, which truncation moved to zero.
        file.set_len(0)?;
        file.write_all(&newest)?;
    }
    Ok(())
}

/// Set once this process's standard error is sealed into a Quarantine chat's
/// private host log; holds that log's writer, which
/// [`crate::flush_diagnostics`] finishes in place of the component log's.
static STDERR_SEALED: std::sync::OnceLock<SealedStderr> = std::sync::OnceLock::new();

pub fn sealed_stderr() -> Option<&'static SealedStderr> {
    STDERR_SEALED.get()
}

#[derive(Clone)]
pub struct SealedStderr(std::sync::Arc<SealedStderrWriter>);

struct SealedStderrWriter {
    stopped: std::sync::Mutex<bool>,
    changed: std::sync::Condvar,
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl SealedStderr {
    /// Redirects fd 2 to /dev/null to close our pipe write-end and joins the writer up to deadline;
    /// bounded so an exiting process is not blocked by a child that inherited the pipe.
    pub fn finish(&self, deadline: Instant) -> bool {
        use std::os::fd::AsRawFd as _;
        if let Ok(null) = std::fs::OpenOptions::new().write(true).open("/dev/null") {
            unsafe { libc::dup2(null.as_raw_fd(), libc::STDERR_FILENO) };
        }
        let stopped = self
            .0
            .stopped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let watchdog = crate::DIAGNOSTIC_DRAIN;
        let (stopped, finished) = seeddesk_wait::wait_condvar_until(
            &self.0.changed,
            stopped,
            &|| {
                let remaining = deadline.saturating_duration_since(watchdog.now());
                (!remaining.is_zero()).then_some(remaining)
            },
            |stopped| *stopped,
        );
        drop(stopped);
        if finished {
            let thread = self
                .0
                .thread
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(thread) = thread {
                let _ = thread.join();
            }
        }
        finished
    }
}

/// Redirects fd 2 (for this process and children) into Quarantine's bounded host log at path,
/// retaining no copy in the component log or original stderr.
pub fn seal_quarantine_host_stderr(path: &std::path::Path) -> anyhow::Result<SealedStderr> {
    use anyhow::Context as _;
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    static SETUP: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _setup = SETUP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(sealed) = STDERR_SEALED.get() {
        return Ok(sealed.clone());
    }
    // The file must take what is written before anything is sent to it.
    append_quarantine_stderr(path, b"")
        .with_context(|| format!("open the Quarantine host log {}", path.display()))?;
    let mut pipe = [-1; 2];
    if unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error()).context("create the Quarantine host log pipe");
    }
    let reader = unsafe { OwnedFd::from_raw_fd(pipe[0]) };
    let writer = unsafe { OwnedFd::from_raw_fd(pipe[1]) };
    let sealed = SealedStderr(std::sync::Arc::new(SealedStderrWriter {
        stopped: std::sync::Mutex::new(false),
        changed: std::sync::Condvar::new(),
        thread: std::sync::Mutex::new(None),
    }));
    let worker = std::sync::Arc::clone(&sealed.0);
    let log = path.to_owned();
    let thread = std::thread::Builder::new()
        .name("quarantine-host-log".into())
        .spawn(move || {
            let mut reader = std::fs::File::from(reader);
            let mut buffer = [0; 8192];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    // A log that cannot be written loses those bytes, never
                    // the host that wrote them.
                    Ok(count) => {
                        let _ = append_quarantine_stderr(&log, &buffer[..count]);
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            *worker
                .stopped
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
            worker.changed.notify_all();
        })
        .context("start the Quarantine host log writer")?;
    *sealed
        .0
        .thread
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(thread);
    // Descriptor 2 becomes the pipe's only write end in this process, and
    // children inherit it; dropping `writer` closes the original.
    if unsafe { libc::dup2(writer.as_raw_fd(), libc::STDERR_FILENO) } < 0 {
        return Err(io::Error::last_os_error()).context("install the Quarantine host log");
    }
    drop(writer);
    let _ = STDERR_SEALED.set(sealed.clone());
    Ok(sealed)
}

/// Whether this process's standard error is sealed into a Quarantine chat's
/// private host log, so nothing else may copy it.
pub fn stderr_is_sealed() -> bool {
    STDERR_SEALED.get().is_some()
}

/// Seals the standard error of the host of chat `identity`, whose store is
/// `chat_store_directory`, when that chat is a Quarantine chat, and keeps it
/// as it is otherwise. A record that cannot be read counts as Quarantine.
pub fn seal_quarantine_chat_host_stderr(
    chat_store_directory: &std::path::Path,
    identity: &str,
) -> anyhow::Result<Option<SealedStderr>> {
    anyhow::ensure!(
        crate::is_chat_identity(identity),
        "the chat host was started for no valid chat"
    );
    if !crate::has_quarantine_sidecar(chat_store_directory, identity) {
        return Ok(None);
    }
    seal_quarantine_host_stderr(&crate::quarantine_host_stderr_path(
        chat_store_directory,
        identity,
    ))
    .map(Some)
}

/// How much of a provider's first stderr output is kept to explain a start that failed.
const KEPT_STARTUP_STDERR_BYTES: usize = 16 * 1024;
/// The longest reason quoted from it.
const MAX_STARTUP_REASON_BYTES: usize = 400;

/// The beginning of one provider process's stderr, filled by its diagnostic reader.
#[derive(Debug, Default)]
pub struct KeptStartupStderr(seeddesk_wait::Shared<KeptStderr>);

#[derive(Debug, Default)]
struct KeptStderr {
    bytes: Vec<u8>,
    ended: bool,
}

impl KeptStartupStderr {
    fn keep(&self, bytes: &[u8]) {
        self.0.update(|kept| {
            let room = KEPT_STARTUP_STDERR_BYTES.saturating_sub(kept.bytes.len());
            kept.bytes
                .extend_from_slice(&bytes[..bytes.len().min(room)]);
        });
    }

    fn end(&self) {
        self.0.update(|kept| kept.ended = true);
    }

    /// Waits until everything written to stderr has been kept. Stdout can close first, and the
    /// reason for a failed start is then still on its way. Bounded, because a process that left
    /// the sandbox can hold stderr open.
    pub fn wait_ended(&self) {
        let timeout = crate::host_pressure::dilated(AGENT_DIAGNOSTIC_FENCE_TIMEOUT);
        drop(
            self.0
                .wait_until(&AGENT_DIAGNOSTIC_FENCE.within(timeout), |kept| kept.ended),
        );
    }

    /// The first line that calls itself an error, else the last line that is not a warning.
    pub fn reason(&self) -> Option<String> {
        let kept = self.0.lock();
        let text = String::from_utf8_lossy(&kept.bytes);
        let lines = || text.lines().map(str::trim).filter(|line| !line.is_empty());
        let reason = lines()
            .find_map(|line| line.strip_prefix("Error: "))
            .or_else(|| lines().rfind(|line| !line.starts_with("Warning:")))?;
        let end = (0..=reason.len().min(MAX_STARTUP_REASON_BYTES))
            .rev()
            .find(|end| reason.is_char_boundary(*end))?;
        let reason = reason[..end].trim_end_matches('.');
        (!reason.is_empty()).then(|| reason.to_owned())
    }
}

/// A provider's stderr whose beginning is also kept. Ends the kept text with the reader, so a
/// reader that stopped early never leaves anyone waiting for it.
struct KeepingStderr<R> {
    inner: R,
    kept: Option<std::sync::Arc<KeptStartupStderr>>,
}

impl<R> KeepingStderr<R> {
    fn end(&self) {
        if let Some(kept) = &self.kept {
            kept.end();
        }
    }
}

impl<R: Read> Read for KeepingStderr<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(bytes)?;
        if let Some(kept) = &self.kept {
            kept.keep(&bytes[..count]);
        }
        Ok(count)
    }
}

impl<R> Drop for KeepingStderr<R> {
    fn drop(&mut self) {
        self.end();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentDiagnosticDrain {
    Open,
    Closed,
    EventReceiverClosed,
}

pub fn set_agent_diagnostics_nonblocking(descriptor: i32) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(descriptor, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn queued_agent_diagnostic_bytes(descriptor: i32) -> io::Result<usize> {
    loop {
        let mut queued: libc::c_int = 0;
        if unsafe { libc::ioctl(descriptor, libc::FIONREAD, &mut queued) } >= 0 {
            return usize::try_from(queued).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "diagnostic pipe reported a negative queued-byte count",
                )
            });
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

pub fn finish_agent_diagnostics(
    framer: &mut AgentDiagnosticFramer,
    backend: Backend,
    sender: &AgentEventSender,
) -> AgentDiagnosticDrain {
    if framer.finish(backend, sender) {
        AgentDiagnosticDrain::Closed
    } else {
        AgentDiagnosticDrain::EventReceiverClosed
    }
}

#[allow(clippy::too_many_arguments)]
pub fn drain_agent_diagnostics<R: Read>(
    diagnostics: &mut R,
    framer: &mut AgentDiagnosticFramer,
    backend: Backend,
    turn_epoch: u64,
    mut remaining: usize,
    sender: &AgentEventSender,
    record: &AgentDiagnosticRecord,
) -> io::Result<AgentDiagnosticDrain> {
    let mut buffer = [0_u8; 8192];
    while remaining > 0 {
        let chunk = remaining.min(buffer.len());
        match diagnostics.read(&mut buffer[..chunk]) {
            Ok(0) => {
                return Ok(finish_agent_diagnostics(framer, backend, sender));
            }
            Ok(bytes) => {
                remaining -= bytes;
                record.record(backend, &buffer[..bytes]);
                if !framer.observe(
                    &buffer[..bytes],
                    backend,
                    turn_epoch,
                    seeddesk_core::clock::behaviour(),
                    sender,
                ) {
                    return Ok(AgentDiagnosticDrain::EventReceiverClosed);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "diagnostic pipe lost bytes from its queued-byte snapshot",
                ))
            }
            Err(error) => return Err(error),
        }
    }
    Ok(AgentDiagnosticDrain::Open)
}

pub fn drain_queued_agent_diagnostics<R: Read>(
    diagnostics: &mut R,
    diagnostic_descriptor: i32,
    framer: &mut AgentDiagnosticFramer,
    backend: Backend,
    turn_epoch: u64,
    sender: &AgentEventSender,
    record: &AgentDiagnosticRecord,
) -> io::Result<AgentDiagnosticDrain> {
    let queued = queued_agent_diagnostic_bytes(diagnostic_descriptor)?;
    drain_agent_diagnostics(
        diagnostics,
        framer,
        backend,
        turn_epoch,
        queued,
        sender,
        record,
    )
}

/// Drains a finite snapshot of ready stderr per fence so a continuously logging agent cannot starve
/// the turn boundary.
pub fn run_agent_diagnostic_reader<R, C, A>(
    diagnostics: R,
    control_input: C,
    control_acknowledgement: A,
    backend: Backend,
    sender: AgentEventSender,
    record: AgentDiagnosticRecord,
) where
    R: Read + AsRawFd,
    C: Read + AsRawFd,
    A: Write,
{
    run_agent_diagnostic_reader_keeping(
        diagnostics,
        control_input,
        control_acknowledgement,
        backend,
        sender,
        record,
        None,
    );
}

/// [`run_agent_diagnostic_reader`], with the beginning of the provider's stderr also put in `kept`.
pub fn run_agent_diagnostic_reader_keeping<R, C, A>(
    diagnostics: R,
    mut control_input: C,
    mut control_acknowledgement: A,
    backend: Backend,
    sender: AgentEventSender,
    record: AgentDiagnosticRecord,
    kept: Option<std::sync::Arc<KeptStartupStderr>>,
) where
    R: Read + AsRawFd,
    C: Read + AsRawFd,
    A: Write,
{
    let label = backend.label();
    let diagnostic_descriptor = diagnostics.as_raw_fd();
    let mut diagnostics = KeepingStderr {
        inner: diagnostics,
        kept,
    };
    if let Err(error) = set_agent_diagnostics_nonblocking(diagnostic_descriptor) {
        let _ = sender.try_send(AgentEvent::Failed(format!(
            "configure {label} diagnostics: {error}"
        )));
        return;
    }

    let control_descriptor = control_input.as_raw_fd();
    let mut diagnostics_open = true;
    let mut turn_epoch = 0;
    let mut framer = AgentDiagnosticFramer::default();
    loop {
        if !diagnostics_open {
            diagnostics.end();
        }
        let mut descriptors = [
            libc::pollfd {
                fd: if diagnostics_open {
                    diagnostic_descriptor
                } else {
                    -1
                },
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: control_descriptor,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let ready = unsafe { libc::poll(descriptors.as_mut_ptr(), descriptors.len() as _, -1) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            let _ = sender.try_send(AgentEvent::Failed(format!(
                "wait for {label} diagnostics: {error}"
            )));
            return;
        }

        let diagnostic_events = descriptors[0].revents;
        let control_events = descriptors[1].revents;
        if control_events & libc::POLLIN != 0 {
            if diagnostics_open {
                match drain_queued_agent_diagnostics(
                    &mut diagnostics,
                    diagnostic_descriptor,
                    &mut framer,
                    backend,
                    turn_epoch,
                    &sender,
                    &record,
                ) {
                    Ok(AgentDiagnosticDrain::Open) => {}
                    Ok(AgentDiagnosticDrain::Closed) => diagnostics_open = false,
                    Ok(AgentDiagnosticDrain::EventReceiverClosed) => return,
                    Err(error) => {
                        let _ = sender.try_send(AgentEvent::Failed(format!(
                            "read {label} diagnostics: {error}"
                        )));
                        return;
                    }
                }
                if diagnostics_open && diagnostic_events & libc::POLLHUP != 0 {
                    match finish_agent_diagnostics(&mut framer, backend, &sender) {
                        AgentDiagnosticDrain::Closed => diagnostics_open = false,
                        AgentDiagnosticDrain::EventReceiverClosed => return,
                        AgentDiagnosticDrain::Open => diagnostics_open = false,
                    }
                }
            }

            let mut encoded_epoch = [0_u8; std::mem::size_of::<u64>()];
            if control_input.read_exact(&mut encoded_epoch).is_err() {
                return;
            }
            turn_epoch = u64::from_le_bytes(encoded_epoch);
            if control_acknowledgement
                .write_all(&[AGENT_DIAGNOSTIC_FENCE_ACK])
                .is_err()
            {
                return;
            }
        }
        if control_events & (libc::POLLERR | libc::POLLNVAL) != 0
            || control_events & libc::POLLHUP != 0 && control_events & libc::POLLIN == 0
        {
            return;
        }

        if diagnostics_open && diagnostic_events & (libc::POLLERR | libc::POLLNVAL) != 0 {
            let _ = sender.try_send(AgentEvent::Failed(format!(
                "poll {label} diagnostics reported an invalid pipe"
            )));
            return;
        }
        if diagnostics_open && diagnostic_events & (libc::POLLIN | libc::POLLHUP) != 0 {
            match drain_queued_agent_diagnostics(
                &mut diagnostics,
                diagnostic_descriptor,
                &mut framer,
                backend,
                turn_epoch,
                &sender,
                &record,
            ) {
                Ok(AgentDiagnosticDrain::Open) => {}
                Ok(AgentDiagnosticDrain::Closed) => diagnostics_open = false,
                Ok(AgentDiagnosticDrain::EventReceiverClosed) => return,
                Err(error) => {
                    let _ = sender.try_send(AgentEvent::Failed(format!(
                        "read {label} diagnostics: {error}"
                    )));
                    return;
                }
            }
            if diagnostics_open && diagnostic_events & libc::POLLHUP != 0 {
                match finish_agent_diagnostics(&mut framer, backend, &sender) {
                    AgentDiagnosticDrain::Closed => diagnostics_open = false,
                    AgentDiagnosticDrain::EventReceiverClosed => return,
                    AgentDiagnosticDrain::Open => diagnostics_open = false,
                }
            }
        }
    }
}

pub fn write_agent_diagnostic_fence<W: Write>(control: &mut W, turn_epoch: u64) -> io::Result<()> {
    control.write_all(&turn_epoch.to_le_bytes())
}

pub fn read_agent_diagnostic_fence_acknowledgement<R: Read>(control: &mut R) -> io::Result<()> {
    let mut acknowledgement = [0_u8; 1];
    control.read_exact(&mut acknowledgement)?;
    if acknowledgement[0] == AGENT_DIAGNOSTIC_FENCE_ACK {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "diagnostic reader returned an invalid turn-fence acknowledgement",
    ))
}

const AGENT_DIAGNOSTIC_FENCE: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.agent_diagnostic_fence");

pub fn fence_agent_diagnostics(control: &mut UnixStream, turn_epoch: u64) -> io::Result<()> {
    // The socket's timeouts only end one wait early: whether the reader
    // answered in time is decided on the watchdog.
    let timeout = crate::host_pressure::dilated(AGENT_DIAGNOSTIC_FENCE_TIMEOUT);
    let mut control = seeddesk_core::unix_socket::Watched::new(
        control,
        AGENT_DIAGNOSTIC_FENCE,
        Some(timeout),
        Some(timeout),
    )?;
    write_agent_diagnostic_fence(&mut control, turn_epoch)?;
    read_agent_diagnostic_fence_acknowledgement(&mut control)
}
