//! Owned native Pulse/recorder fixtures, usable by a recorder or broker test.
//!
//! The caller owns behavior time. This module owns real processes, PCM and
//! descriptor lifetimes and observes actual recorder/encoder completion. It
//! neither advances a clock nor renders or supplies broker capture pixels.
//!
//! When a test using these fixtures fails, each fixture keeps bounded
//! evidence below the job run before its directories go ([`crate::evidence`]):
//! the recorder's last observed PCM of every consented source, the
//! independent observers' captures, the recorder's and the Pulse daemon's
//! logs, and a manifest naming the consent choice, the frames supplied and
//! recorded, per-second tone levels, the last completed stage and the wait
//! that was still open.

use crate::evidence::{self, End};
use crate::process::{Birth, OwnedProcess, ProcessSpec};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    env,
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError},
    thread,
    time::Duration,
};

/// PipeWire startup silence can advance ConsentPcm's 2 s REFRESH_FRAMES re-anchor frontier before
/// feeding begins, requiring >3 s (4 s here) for a full 1 s tone window past it.
const MIN_AWAIT_MICROPHONE_FRAMES: usize = 48_000 * 4;

fn assert_await_microphone_feed(supplied_frames: Option<usize>) {
    assert!(
        supplied_frames.is_some_and(|frames| frames >= MIN_AWAIT_MICROPHONE_FRAMES),
        "fixture misuse: awaiting a recorded microphone tone needs at least {MIN_AWAIT_MICROPHONE_FRAMES} frames past the 2 s timing-refresh frontier and 1 s tone window, got {supplied_frames:?}"
    );
}

pub const CHILD: &str = "SEEDDESK_RECORDER_NATIVE_CHILD";
pub const GUARD: Duration = Duration::from_secs(120);
pub const MICROPHONE: &str = "fixture_microphone";
pub const SYSTEM: &str = "fixture_output.monitor";
const FFMPEG: &str = "/usr/bin/ffmpeg";
// Match the loopback's normal 200 ms transport buffer. Synthetic sources
// share an exact sample rate, so hardware clock correction would detune them.
const PLAYBACK_LOOPBACK: &str =
    "source=fixture_playback sink=fixture_output latency_msec=200 adjust_time=0";
const OUTPUT_TONE: f64 = 880.0;

/// The most of one PCM capture a failing test keeps: its first 43.69 s.
const EVIDENCE_PCM_BYTES: u64 = 8 * 1024 * 1024;
/// The most of one fixture log a failing test keeps: its end.
const EVIDENCE_LOG_BYTES: u64 = 1024 * 1024;
const EVIDENCE_SECONDS: usize = 120;
const EVIDENCE_STAGES: usize = 48;
const EVIDENCE_OBSERVERS: usize = 6;

/// What this test's media fixtures did, for its failure evidence. These are
/// harness facts only; no assertion reads them.
#[derive(Default)]
struct Facts {
    /// Completed stages, oldest first, each with how often it completed in a
    /// row; `earlier_stages` counts those dropped from the front.
    stages: VecDeque<(String, u64)>,
    earlier_stages: u64,
    waiting_for: Option<String>,
    consent: Option<(bool, bool)>,
    /// The microphone feed's frequency, its frames and those supplied.
    microphone: Option<(f64, usize, usize)>,
    expected_tones: Vec<f64>,
    encoder_released: bool,
    accepted_frames: u64,
    last_frame_millis: Option<u64>,
    recorder_sources: Vec<serde_json::Value>,
    observers: Vec<serde_json::Value>,
}

static FACTS: LazyLock<Mutex<Facts>> = LazyLock::new(Mutex::default);

fn facts() -> MutexGuard<'static, Facts> {
    FACTS.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Facts {
    fn completed(&mut self, stage: &str) {
        match self.stages.back_mut() {
            Some((last, times)) if last == stage => *times += 1,
            _ => {
                self.stages.push_back((stage.to_owned(), 1));
                if self.stages.len() > EVIDENCE_STAGES {
                    self.stages.pop_front();
                    self.earlier_stages += 1;
                }
            }
        }
    }

    fn tones(&self) -> Vec<f64> {
        let mut tones = vec![OUTPUT_TONE];
        tones.extend(self.microphone.map(|(frequency, _, _)| frequency));
        tones.extend(&self.expected_tones);
        tones.sort_by(f64::total_cmp);
        tones.dedup();
        tones
    }

    fn manifest(&self) -> serde_json::Value {
        serde_json::json!({
            "fixture": "seeddesk-test-seal native media",
            "last_completed_stage": self.stages.back().map(|(stage, _)| stage),
            "waiting_for": self.waiting_for,
            "stages": self.stages.iter()
                .map(|(stage, times)| serde_json::json!({"stage": stage, "times": times}))
                .collect::<Vec<_>>(),
            "earlier_stages": self.earlier_stages,
            "consent": self.consent.map(|(microphone, system)| {
                serde_json::json!({"microphone": microphone, "system": system})
            }),
            "microphone_feed": self.microphone.map(|(frequency, frames, supplied)| {
                serde_json::json!({
                    "frequency_hz": frequency,
                    "frames": frames,
                    "frames_supplied": supplied,
                })
            }),
            "expected_tones_hz": self.expected_tones,
            "encoder_released": self.encoder_released,
            "accepted_frames": self.accepted_frames,
            "last_accepted_frame_millis": self.last_frame_millis,
            "recorder_sources": self.recorder_sources,
            "observers": self.observers,
        })
    }
}

fn keep_media_evidence(keep: impl FnOnce(&mut evidence::Sink, &mut Facts)) {
    evidence::on_failure(|sink| {
        let mut facts = facts();
        keep(sink, &mut facts);
        if let Err(error) = sink.write_manifest(facts.manifest()) {
            eprintln!("media fixture evidence manifest: {error}");
        }
    });
}

fn keep_file(sink: &mut evidence::Sink, file: &str, source: &Path, limit: u64, end: End) {
    if let Err(error) = sink.keep_file(file, source, limit, end) {
        sink.omit(format!("{file}: {error}"));
    }
}

fn pcm_facts(pcm: &[u8], tones: &[f64]) -> serde_json::Value {
    let named = |tone: &f64| format!("{tone}");
    serde_json::json!({
        "frames": pcm.len() / 4,
        "peak_one_second_level": tones.iter()
            .map(|tone| (named(tone), serde_json::json!(peak_level(pcm, *tone).round())))
            .collect::<serde_json::Map<_, _>>(),
        "seconds": pcm.chunks(48_000 * 4)
            .filter(|second| second.len() >= 4)
            .take(EVIDENCE_SECONDS)
            .map(|second| serde_json::json!({
                "greatest_sample": second.chunks_exact(2)
                    .map(|sample| i16::from_le_bytes([sample[0], sample[1]]).unsigned_abs())
                    .max(),
                "levels": tones.iter()
                    .map(|tone| (named(tone), serde_json::json!(level(second, *tone).round())))
                    .collect::<serde_json::Map<_, _>>(),
            }))
            .collect::<Vec<_>>(),
    })
}

/// The caller's single session clock, already shared with its broker and
/// generation. A real recorder child reads the same file and consent stamp.
pub struct RecorderClock<'a> {
    pub path: &'a Path,
    pub consent_started_micros: u64,
}

fn session_home() -> io::Result<PathBuf> {
    crate::assert_sealed("a native media fixture");
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| io::Error::other("the sealed fixture has no absolute HOME"))?;
    Ok(home)
}

fn draft_directory() -> io::Result<PathBuf> {
    Ok(session_home()?.join(".local/state/seeddesk/recordings"))
}

fn media_command(program: &str) -> Command {
    let mut command = Command::new(program);
    command.env("LC_ALL", "C").env("LANGUAGE", "C");
    command
}

fn audio_capture_command(source: &OsStr) -> Command {
    let mut command = media_command(FFMPEG);
    command
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "pulse",
            "-i",
        ])
        .arg(source)
        .args([
            "-acodec",
            "pcm_s16le",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-f",
            "s16le",
            "pipe:1",
        ]);
    command
}

/// Resolve the declared root-all-features build's exact recorder test
/// executable. Missing, ambiguous, relative or removed artifacts are errors;
/// no fixture compiles or guesses a hashed executable on its own.
pub fn recorded_recorder(record: &Path) -> io::Result<PathBuf> {
    let document: serde_json::Value = serde_json::from_slice(&fs::read(record)?)?;
    if document["schema"] != 1 {
        return Err(io::Error::other("invalid Rust executable record"));
    }
    let entries = document["executables"]
        .as_array()
        .ok_or_else(|| io::Error::other("missing Rust executables"))?;
    let mut paths = std::collections::BTreeSet::new();
    for entry in entries {
        if entry["package"] == "seeddesk"
            && entry["kind"] == "bin"
            && entry["name"] == "seeddesk-recorder"
        {
            let path = entry["executable"]
                .as_str()
                .ok_or_else(|| io::Error::other("recorder executable has no path"))?;
            paths.insert(PathBuf::from(path));
        }
    }
    if paths.len() != 1 {
        return Err(io::Error::other("recorder executable absent or ambiguous"));
    }
    let path = paths.into_iter().next().unwrap();
    if !path.is_absolute() || !path.is_file() {
        return Err(io::Error::other("recorder executable is unavailable"));
    }
    Ok(path)
}

#[derive(Serialize, Deserialize)]
pub struct Invocation {
    pub arguments: Vec<OsString>,
    pub control: Option<PathBuf>,
    pub packets: Option<PathBuf>,
    /// What the owned recorder is to find of FFmpeg's encoders instead of
    /// asking the machine, in a form the recorder's tests define.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoder_fixture: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Source {
    pub pid: u32,
    pub scratch: PathBuf,
    pub device: u64,
    pub inode: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "stage")]
pub enum Receipt {
    Sources { sources: Vec<Source> },
    Frame { millis: u64 },
    SourcesClosed,
}

/// What a fixture wait wakes for to observe again. Each owns what it waits
/// on, so the observation is free to change the fixture it looks at.
pub enum Wake {
    Read(OwnedFd),
    Write(OwnedFd),
    Files(seeddesk_wait::Changes),
    /// Pulse announcing a change to a source or a stream; a client coming
    /// and going, which every observation of Pulse is, wakes nothing.
    Pulse(Arc<PulseEvents>),
}

impl Wake {
    pub fn read(fd: &impl AsFd) -> Self {
        Self::Read(
            fd.as_fd()
                .try_clone_to_owned()
                .expect("hold a wake's descriptor"),
        )
    }

    pub fn write(fd: &impl AsFd) -> Self {
        Self::Write(
            fd.as_fd()
                .try_clone_to_owned()
                .expect("hold a wake's descriptor"),
        )
    }

    pub fn files(path: &Path) -> Self {
        Self::Files(changes_of(path))
    }

    pub fn reads(path: &Path) -> Self {
        let changes = seeddesk_wait::Changes::new().expect("watch a FIFO's reads");
        changes
            .watch_reads(path)
            .unwrap_or_else(|error| panic!("watch {} for reads: {error}", path.display()));
        Self::Files(changes)
    }

    fn watched(&self) -> (BorrowedFd<'_>, seeddesk_wait::Interest) {
        match self {
            Self::Read(fd) => (fd.as_fd(), seeddesk_wait::Interest::Readable),
            Self::Write(fd) => (fd.as_fd(), seeddesk_wait::Interest::Writable),
            Self::Files(changes) => (changes.as_fd(), seeddesk_wait::Interest::Readable),
            Self::Pulse(events) => (events.changes.as_fd(), seeddesk_wait::Interest::Readable),
        }
    }

    fn took_news(&self) -> bool {
        match self {
            Self::Read(_) | Self::Write(_) => true,
            Self::Files(changes) => {
                changes
                    .forget()
                    .expect("take note of a media fixture's file changes");
                true
            }
            Self::Pulse(events) => events.took_news(),
        }
    }
}

/// Observes `observe` until it answers, again whenever one of `wakes`
/// announces something, under the hang guard. Nothing decides on time: an
/// observation is made only because something it looks at may have changed.
pub fn wait_for<T>(label: &str, wakes: &[Wake], observe: impl FnMut() -> Option<T>) -> T {
    let deadline = crate::hang_guard::deadline(GUARD);
    wait_for_until(label, wakes, deadline, observe)
}

fn wait_for_until<T>(
    label: &str,
    wakes: &[Wake],
    deadline: std::time::Instant,
    mut observe: impl FnMut() -> Option<T>,
) -> T {
    facts().waiting_for = Some(label.to_owned());
    let value = wait_observed(wakes, deadline, &mut observe, || {
        panic!("stalled waiting for {label}")
    });
    let mut facts = facts();
    facts.waiting_for = None;
    facts.completed(label);
    value
}

fn wait_observed<T>(
    wakes: &[Wake],
    deadline: std::time::Instant,
    observe: &mut impl FnMut() -> Option<T>,
    stalled: impl FnOnce() -> T,
) -> T {
    loop {
        if let Some(value) = observe() {
            return value;
        }
        loop {
            let watched = wakes.iter().map(Wake::watched).collect::<Vec<_>>();
            let woke =
                seeddesk_wait::first_ready(&watched, &|| crate::hang_guard::remaining(deadline))
                    .expect("wait for a media fixture's next change");
            let Some(index) = woke else {
                if let Some(value) = observe() {
                    return value;
                }
                return stalled();
            };
            if wakes[index].took_news() {
                break;
            }
        }
    }
}

/// The changes Pulse announces, read from a `pactl subscribe` that runs as
/// long as its daemon.
pub struct PulseEvents {
    changes: seeddesk_wait::Changes,
    output: PathBuf,
    read: std::sync::atomic::AtomicUsize,
}

impl PulseEvents {
    /// Whether Pulse announced a change other than a client's since a wait
    /// last asked: a client is what every observation of Pulse itself is.
    fn took_news(&self) -> bool {
        self.changes.forget().expect("take note of Pulse's events");
        let output = fs::read(&self.output).expect("read Pulse's events");
        let read = self
            .read
            .swap(output.len(), std::sync::atomic::Ordering::AcqRel);
        output[read.min(output.len())..]
            .split(|byte| *byte == b'\n')
            .any(|line| !line.is_empty() && !contains(line, b" on client #"))
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn changes_of(path: &Path) -> seeddesk_wait::Changes {
    seeddesk_wait::Changes::of(path)
        .unwrap_or_else(|error| panic!("watch {} for changes: {error}", path.display()))
}

/// All processes, including read-only probes, have a subreaper before release.
/// Normal completion requires its terminal descendant-reaped receipt too.
pub struct Process {
    owner: OwnedProcess,
    output: PathBuf,
    errors: PathBuf,
    retired_after_failure: bool,
}

impl Process {
    pub fn spawn(command: &Command, directory: &Path, input: Option<OwnedFd>) -> Self {
        let id = uuid::Uuid::new_v4();
        let output = directory.join(format!("{id}.stdout"));
        let errors = directory.join(format!("{id}.stderr"));
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt captures a child's output, read after it exits
        let mut spec = ProcessSpec::new(command.get_program(), directory)
            .environment(command)
            .stdout(File::create(&output).unwrap().into())
            .stderr(File::create(&errors).unwrap().into());
        for argument in command.get_args() {
            spec = spec.arg(argument);
        }
        spec = spec.stdin(input.unwrap_or_else(|| File::open("/dev/null").unwrap().into()));
        let mut owner = OwnedProcess::spawn_held(spec).expect("own the process before release");
        owner.release().expect("release exactly once");
        Self {
            owner,
            output,
            errors,
            retired_after_failure: false,
        }
    }

    pub fn finish(&mut self) -> Vec<u8> {
        let state = self
            .owner
            .finish()
            .expect("await exact process-tree retirement");
        assert!(state.complete, "incomplete process retirement: {state:?}");
        assert_eq!(
            state.exit_code,
            Some(0),
            "{}",
            fs::read_to_string(&self.errors).unwrap()
        );
        assert!(
            !state.cancelled,
            "normal completion was replaced by cancellation"
        );
        fs::read(&self.output).unwrap()
    }

    pub fn reports(&self) -> Wake {
        Wake::read(&self.owner.reports())
    }

    #[track_caller]
    fn running(&mut self) {
        let state = self.owner.snapshot().expect("read owned process state");
        assert!(
            state.exit_code.is_none() && !state.spawn_failed && !state.complete,
            "process ended before its receipt: {state:?}: {}",
            fs::read_to_string(&self.errors).unwrap()
        );
    }

    fn authenticate_observer(&mut self, stream: &UnixStream) {
        self.running();
        let principal = self.owner.snapshot().unwrap().principal.unwrap();
        let mut credentials = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut size = std::mem::size_of_val(&credentials) as libc::socklen_t;
        // SAFETY: this owned socket fills one correctly sized ucred. The kernel
        // translates its peer PID into this observer's PID namespace.
        assert_eq!(
            unsafe {
                libc::getsockopt(
                    stream.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    (&raw mut credentials).cast(),
                    &raw mut size,
                )
            },
            0
        );
        assert_eq!(size as usize, std::mem::size_of::<libc::ucred>());
        assert_eq!(credentials.pid as u32, principal.pid);
        assert_eq!(Birth::read(principal.pid).unwrap(), principal);
    }

    fn cancel_and_finish(&mut self) {
        self.owner
            .cancel()
            .expect("close the sampler's lifetime owner");
        let state = self
            .owner
            .finish()
            .expect("retire every owned sampler descendant");
        assert!(
            state.complete && state.cancelled,
            "sampler did not retire by the explicit release: {state:?}"
        );
    }
}

impl Process {
    /// After a failure, retires the process tree independently of how it
    /// ended, once, and reports its log's end. A fixture keeping evidence
    /// calls this first, so the logs it keeps are complete.
    fn retire_after_failure(&mut self) {
        if std::mem::replace(&mut self.retired_after_failure, true) {
            return;
        }
        let cancelled = self.owner.cancel();
        let retired = self.owner.finish();
        eprintln!("media fixture cleanup: cancel={cancelled:?}, retired={retired:?}");
        if let Ok(bytes) = fs::read(&self.errors) {
            let tail = &bytes[bytes.len().saturating_sub(16 * 1024)..];
            eprintln!("media fixture stderr: {}", String::from_utf8_lossy(tail));
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if thread::panicking() {
            // Preserve synthetic fixture diagnostics after independently
            // retiring children, before the owning temporary directory drops.
            self.retire_after_failure();
        }
    }
}

/// Before the FIFO is fed, neither provider may supply fixture signal.
/// PulseAudio blocks; PipeWire's pipe tunnel may clock exact silence.
#[derive(Clone, Copy, Debug)]
enum UnfedPcm {
    PulseAudioEmpty,
    PipeWireExactZero,
}

impl UnfedPcm {
    fn from_fixture_facts(facts: &str) -> Self {
        let lines = facts.lines().collect::<Vec<_>>();
        match lines.as_slice() {
            ["pulse", "empty", "pulseaudio"] => Self::PulseAudioEmpty,
            ["pipewire", "exact-zero", package]
                if package.starts_with("PulseAudio (on PipeWire ") && package.ends_with(')') =>
            {
                Self::PipeWireExactZero
            }
            _ => panic!("invalid private audio fixture facts"),
        }
    }

    fn assert_unfed(self, microphone_fed: bool, pcm: &[u8]) {
        assert!(
            !microphone_fed,
            "fixture misuse: an unfed microphone check requires a source that was never fed"
        );
        self.assert_no_signal(pcm);
    }

    fn assert_no_signal(self, pcm: &[u8]) {
        let expected = match self {
            Self::PulseAudioEmpty => "PulseAudio: empty PCM",
            Self::PipeWireExactZero => "PipeWire: exact-zero PCM",
        };
        let nonzero = pcm.iter().filter(|byte| **byte != 0).count();
        let valid = match self {
            Self::PulseAudioEmpty => pcm.is_empty(),
            Self::PipeWireExactZero => nonzero == 0,
        };
        assert!(
            valid,
            "no fixture signal may reach the recorder before the FIFO is fed; \
             expected={expected}, bytes={}, nonzero_bytes={nonzero}, peak={}",
            pcm.len(),
            pcm.chunks_exact(2)
                .map(|sample| i16::from_le_bytes([sample[0], sample[1]]).unsigned_abs())
                .max()
                .unwrap_or(0)
        );
    }
}

pub struct Pulse {
    server: Process,
    _tone: Process,
    subscriber: Option<Process>,
    events: Option<Arc<PulseEvents>>,
    address: String,
    runtime: PathBuf,
    client_config: PathBuf,
    microphone: PathBuf,
    loopback: Option<(u64, u64)>,
    unfed_pcm: UnfedPcm,
    microphone_fed: bool,
    observers: VecDeque<(String, PathBuf)>,
    // Processes retire before their owned addresses, FIFOs and logs disappear.
    _directory: tempfile::TempDir,
}

impl Pulse {
    pub fn start() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let runtime = path.join("run");
        let state = path.join("state");
        fs::create_dir(&runtime).unwrap();
        fs::create_dir(&state).unwrap();
        let microphone = path.join("microphone.fifo");
        let playback = path.join("playback.fifo");
        let socket = path.join("pulse");
        let config = path.join("default.pa");
        let daemon_config = path.join("daemon.conf");
        let client_config = path.join("client.conf");
        let fixture_facts = path.join("fixture-facts");
        seeddesk_atomic_file::write(&daemon_config, "daemonize=no\nrealtime-scheduling=no\nhigh-priority=no\ndefault-sample-format=s16le\ndefault-sample-rate=48000\nalternate-sample-rate=48000\ndefault-sample-channels=2\nenable-shm=no\n").unwrap();
        seeddesk_atomic_file::write(
            &client_config,
            "autospawn=no\nenable-shm=no\nauto-connect-localhost=no\nauto-connect-display=no\n",
        )
        .unwrap();
        // The microphone produces only the samples its owner writes. The
        // system tone is real playback through a sink, observed at its monitor;
        // its lifetime is the daemon's custody, never a startup-sensitive timer.
        seeddesk_atomic_file::write(
            &config,
            format!(
                ".fail\nload-module module-native-protocol-unix socket={} auth-anonymous=1\n\
                 load-module module-pipe-source source_name={MICROPHONE} file={} format=s16le rate=48000 channels=2\n\
                 load-module module-null-sink sink_name=fixture_output format=s16le rate=48000 channels=2\n\
                 load-module module-pipe-source source_name=fixture_playback file={} format=s16le rate=48000 channels=2\n\
                 load-module module-loopback {PLAYBACK_LOOPBACK}\n",
                socket.display(), microphone.display(), playback.display(),
            ),
        ).unwrap();
        let address = format!("unix:{}", socket.display());
        let mut command = Command::new("/usr/bin/python3");
        command.args([
            "-c",
            include_str!("../../../scripts/private_pulse_server.py"),
        ]);
        command
            .args([
                "-n",
                "--daemonize=no",
                "--exit-idle-time=-1",
                "--use-pid-file=no",
                "--disable-shm=1",
                "--log-target=stderr",
                "-F",
            ])
            .arg(config)
            .env("HOME", session_home().unwrap())
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("PULSE_RUNTIME_PATH", &runtime)
            .env("PULSE_STATE_PATH", state)
            .env("PULSE_CONFIG", daemon_config)
            .env("PULSE_CONFIG_PATH", path)
            .env("PULSE_CLIENTCONFIG", &client_config)
            .env("SEEDDESK_PRIVATE_AUDIO_FACTS", &fixture_facts)
            .env("LC_ALL", "C");
        // The daemon tells systemd's notification socket once it has loaded
        // every module and listens: its one announcement of being ready.
        let notify = path.join("notify");
        let notifications = std::os::unix::net::UnixDatagram::bind(&notify).unwrap();
        notifications.set_nonblocking(true).unwrap();
        command.env("NOTIFY_SOCKET", &notify);
        let mut server = Process::spawn(&command, path, None);
        let wakes = [Wake::read(&notifications), server.reports()];
        let ready = wait_for(
            "the real Pulse daemon announcing it is ready",
            &wakes,
            || {
                server.running();
                let mut message = [0_u8; 4096];
                match notifications.recv(&mut message) {
                    Ok(count) => Some(message[..count].to_vec()),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => None,
                    Err(error) => panic!("read the daemon's readiness: {error}"),
                }
            },
        );
        assert!(
            ready
                .split(|byte| *byte == b'\n')
                .any(|line| line == b"READY=1"),
            "the daemon announced something other than readiness: {:?}",
            String::from_utf8_lossy(&ready)
        );
        assert!(
            UnixStream::connect(&socket).is_ok(),
            "the ready daemon does not listen"
        );
        let mut tone = Command::new("/usr/bin/python3");
        tone.args(["-c", include_str!("../../../scripts/audio_tone.py")])
            .arg(&playback)
            .arg(OUTPUT_TONE.to_string());
        let tone = Process::spawn(&tone, path, None);
        let mut pulse = Self {
            server,
            _tone: tone,
            subscriber: None,
            events: None,
            _directory: directory,
            address,
            runtime,
            client_config,
            microphone,
            loopback: None,
            unfed_pcm: UnfedPcm::from_fixture_facts(&fs::read_to_string(fixture_facts).unwrap()),
            microphone_fed: false,
            observers: VecDeque::new(),
        };
        let sources = pulse.list("sources");
        for name in [MICROPHONE, SYSTEM] {
            assert!(
                sources
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|source| source["name"] == name),
                "the ready daemon lacks its {name} source: {sources}"
            );
        }
        let source = sources
            .as_array()
            .unwrap()
            .iter()
            .find(|source| source["name"] == "fixture_playback")
            .expect("the owned playback source")["index"]
            .as_u64()
            .unwrap();
        // pactl's short view includes actual module indices on both servers;
        // its JSON module view on older clients omits those indices.
        let mut modules = Command::new("/usr/bin/pactl");
        pulse.configure(&mut modules);
        modules.args(["list", "short", "modules"]);
        let modules = Process::spawn(&modules, pulse._directory.path(), None).finish();
        pulse.loopback = Some((
            playback_loopback_index(std::str::from_utf8(&modules).unwrap()),
            source,
        ));
        pulse.subscribe();
        pulse.prove_output_tone();
        pulse
    }

    pub fn assert_unfed_microphone(&self, pcm: &[u8]) {
        self.unfed_pcm.assert_unfed(self.microphone_fed, pcm);
    }

    /// Starts the subscriber whose output announces Pulse's changes, and
    /// returns once it is known to see them.
    fn subscribe(&mut self) {
        let mut command = Command::new("/usr/bin/pactl");
        self.configure(&mut command);
        command.arg("subscribe");
        let subscriber = Process::spawn(&command, self._directory.path(), None);
        let changes = changes_of(&subscriber.output);
        // pactl takes its subscription some moment after it connects and says
        // nothing when it has. A client coming and going is announced only
        // to a subscriber that has it, so one is made until the subscriber's
        // output shows one.
        let guard = crate::hang_guard::deadline(GUARD);
        while fs::metadata(&subscriber.output).unwrap().len() == 0 {
            assert!(
                !crate::hang_guard::passed(guard),
                "the Pulse event subscriber never received an event"
            );
            let _ = self.list("modules");
            if changes
                .wait(&seeddesk_wait::Now)
                .expect("watch the Pulse event subscriber")
            {
                continue;
            }
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt pactl announces nothing when its subscription takes
            // effect, so only another client after a pause can show it
            thread::sleep(Duration::from_millis(5));
        }
        changes.forget().unwrap();
        self.events = Some(Arc::new(PulseEvents {
            read: std::sync::atomic::AtomicUsize::new(fs::read(&subscriber.output).unwrap().len()),
            output: subscriber.output.clone(),
            changes,
        }));
        self.subscriber = Some(subscriber);
    }

    pub fn changes(&self) -> Wake {
        Wake::Pulse(Arc::clone(
            self.events
                .as_ref()
                .expect("Pulse's events are watched from its start"),
        ))
    }

    pub fn configure(&self, command: &mut Command) {
        command
            .env("HOME", session_home().unwrap())
            .env("PULSE_SERVER", &self.address)
            .env("PULSE_RUNTIME_PATH", &self.runtime)
            .env("PULSE_CONFIG_PATH", self._directory.path())
            .env("PULSE_CLIENTCONFIG", &self.client_config)
            .env("LC_ALL", "C");
    }

    fn list(&self, kind: &str) -> serde_json::Value {
        let mut command = Command::new("/usr/bin/pactl");
        self.configure(&mut command);
        command.args(["--format=json", "list", kind]);
        let output = Process::spawn(&command, self._directory.path(), None).finish();
        serde_json::from_slice(&output).expect("complete Pulse introspection")
    }

    pub fn source_outputs(&self) -> Vec<(u64, u32, u64)> {
        recorder_source_outputs(
            self.list("source-outputs").as_array().unwrap(),
            self.loopback
                .expect("the owned playback module was admitted"),
        )
    }

    pub fn feed_microphone(&mut self, frequency: f64, frames: usize) {
        self.feed_microphone_clocked(frequency, frames, |_| {});
    }

    /// Feeds microphone samples synchronously with the caller's session clock: a native reader uses
    /// device latency and sample indices, so feeding ahead of consent time places samples before
    /// consent. This fixture never advances a clock itself.
    pub fn feed_microphone_clocked(
        &mut self,
        frequency: f64,
        frames: usize,
        mut reached: impl FnMut(Duration),
    ) {
        assert!(
            frames >= 4_800,
            "a tone witness needs a 100 ms sample interval"
        );
        facts().microphone = Some((frequency, frames, 0));
        let baseline = self.source_outputs();
        let mut command = audio_capture_command(OsStr::new(MICROPHONE));
        self.configure(&mut command);
        let mut sampler = Process::spawn(&command, self._directory.path(), None);
        self.observe(format!("microphone-{frequency}hz"), &sampler);
        let changes = [self.changes(), self.server.reports(), sampler.reports()];
        // module-pipe-source reads only in RUNNING state: without a subscriber,
        // a producer fills the FIFO and stalls. This independent observer keeps
        // excluded and post-revocation sources active without opening recorder
        // consent, and proves the finite tone reached an actual PCM consumer.
        wait_for(
            "the independent microphone observer running",
            &changes,
            || {
                self.server.running();
                sampler.running();
                let sources = self.list("sources");
                let microphone = sources
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|source| source["name"] == MICROPHONE)
                    .unwrap();
                let index = microphone["index"].as_u64().unwrap();
                let outputs = self.source_outputs();
                (microphone["state"] == "RUNNING"
                    && outputs.len() == baseline.len() + 1
                    && baseline.iter().all(|previous| outputs.contains(previous))
                    && outputs
                        .iter()
                        .any(|output| !baseline.contains(output) && output.2 == index))
                .then_some(())
            },
        );
        let mut pipe = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&self.microphone)
            .expect("the real source owns its FIFO reader");
        let samples = microphone_tone(frequency, frames);
        let mut written = 0;
        let label = format!("Pulse consuming {frames} microphone frames at {frequency} Hz");
        let room = [Wake::write(&pipe), self.server.reports(), sampler.reports()];
        // One guard still covers the whole finite transfer, including its
        // device periods, rather than restarting a budget for every period.
        let deadline = crate::hang_guard::deadline(GUARD);
        let started = crate::hang_guard::now();
        clocked_pcm(
            &samples,
            |period| {
                let end = written + period.len();
                wait_for_until(&label, &room, deadline, || {
                    self.server.running();
                    sampler.running();
                    match pipe.write(&samples[written..end]) {
                        Ok(count) => {
                            self.microphone_fed |= count != 0;
                            written += count;
                            facts().microphone = Some((frequency, frames, written / 4));
                            reached(Duration::from_nanos(
                                (written / 4) as u64 * 1_000_000_000 / 48_000,
                            ));
                        }
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                            ) => {}
                        Err(error) => panic!("write the owned PCM source: {error}"),
                    }
                    (written == end).then_some(())
                });
            },
            || crate::hang_guard::since(started),
            sample_period,
        );
        let reads = [
            Wake::reads(&self.microphone),
            self.server.reports(),
            sampler.reports(),
        ];
        wait_for(
            "Pulse reading the producer's final PCM bytes",
            &reads,
            || {
                self.server.running();
                sampler.running();
                let mut queued: libc::c_int = 0;
                // SAFETY: pipe is our live FIFO and FIONREAD fills one integer.
                assert_eq!(
                    unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD, &mut queued) },
                    0
                );
                (queued == 0).then_some(())
            },
        );
        let label = format!("the independent observer receiving {frequency} Hz microphone PCM");
        let output = [
            Wake::files(&sampler.output),
            self.server.reports(),
            sampler.reports(),
        ];
        wait_for(&label, &output, || {
            self.server.running();
            sampler.running();
            let bytes = fs::read(&sampler.output).unwrap();
            bytes
                .chunks_exact(4_800 * 4)
                .any(|samples| level(samples, frequency) > 9_000.0)
                .then_some(())
        });
        sampler.cancel_and_finish();
        wait_for(
            "microphone observer connection retirement",
            &[self.changes()],
            || (self.source_outputs() == baseline).then_some(()),
        );
    }

    pub fn prove_output_tone(&mut self) {
        let baseline = self.source_outputs();
        let mut command = audio_capture_command(OsStr::new(SYSTEM));
        self.configure(&mut command);
        let mut sampler = Process::spawn(&command, self._directory.path(), None);
        self.observe("monitor".to_owned(), &sampler);
        // A connection or a fixed number of startup fragments can precede
        // playback. Wait for an actual finite interval of the known output
        // tone instead, then explicitly retire this observation process.
        let output = [
            Wake::files(&sampler.output),
            self.server.reports(),
            sampler.reports(),
        ];
        wait_for(
            "real output playback reaching its monitor as PCM",
            &output,
            || {
                self.server.running();
                sampler.running();
                let bytes = fs::read(&sampler.output).unwrap();
                bytes
                    .chunks_exact(4_800 * 4)
                    .any(|samples| {
                        level(samples, OUTPUT_TONE) > 9_000.0 && level(samples, 440.0) < 50.0
                    })
                    .then_some(())
            },
        );
        sampler.cancel_and_finish();
        wait_for(
            "monitor sampler connection retirement",
            &[self.changes()],
            || (self.source_outputs() == baseline).then_some(()),
        );
    }

    fn observe(&mut self, label: String, sampler: &Process) {
        if self.observers.len() == EVIDENCE_OBSERVERS {
            self.observers.pop_front();
        }
        self.observers.push_back((label, sampler.output.clone()));
    }

    /// Holds the real daemon at a kernel-confirmed stop. Only a deliberate
    /// failure schedule calls this; media behavior time does not change.
    pub fn pause(&mut self) {
        self.server
            .owner
            .pause()
            .expect("hold the owned Pulse daemon");
    }

    pub fn resume(&mut self) {
        self.server
            .owner
            .resume()
            .expect("release the owned Pulse daemon");
    }

    pub fn stop(mut self) {
        // EXIT is a server policy decision (pipewire-pulse refuses it). End
        // the process allocation we own, including every support descendant.
        // Retire the feeder while its FIFO reader still exists, so it cannot
        // race cancellation by naturally exiting on a broken pipe.
        self._tone.cancel_and_finish();
        self.server.cancel_and_finish();
    }
}

impl Drop for Pulse {
    /// A failing test keeps the daemon's, the tone producer's and the event
    /// subscriber's logs, the provider's facts and the independent observers'
    /// captures, after retiring every process and before the directory goes.
    fn drop(&mut self) {
        if !thread::panicking() {
            return;
        }
        self._tone.retire_after_failure();
        if let Some(subscriber) = self.subscriber.as_mut() {
            subscriber.retire_after_failure();
        }
        self.server.retire_after_failure();
        keep_media_evidence(|sink, facts| {
            let logs = [
                ("pulse-server.stderr", Some(&self.server.errors)),
                ("tone-producer.stderr", Some(&self._tone.errors)),
                (
                    "pulse-events.log",
                    self.subscriber
                        .as_ref()
                        .map(|subscriber| &subscriber.output),
                ),
            ];
            for (file, source) in logs {
                if let Some(source) = source {
                    keep_file(sink, file, source, EVIDENCE_LOG_BYTES, End::Tail);
                }
            }
            let provider = self._directory.path().join("fixture-facts");
            keep_file(sink, "provider-facts", &provider, 4096, End::Head);
            let tones = facts.tones();
            facts.observers.clear();
            for (index, (label, capture)) in self.observers.iter().enumerate() {
                let file = format!("observer-{index}-{label}.s16le");
                let pcm = fs::read(capture).unwrap_or_default();
                facts.observers.push(serde_json::json!({
                    "file": file,
                    "pcm": pcm_facts(&pcm, &tones),
                }));
                if let Err(error) = sink.keep_bytes(&file, &pcm, EVIDENCE_PCM_BYTES, End::Head) {
                    sink.omit(format!("{file}: {error}"));
                }
            }
        });
    }
}

/// Supply finite source PCM on its device clock. FIFO capacity alone says
/// nothing about how much Pulse has queued ahead of its actual consumers.
fn clocked_pcm(
    samples: &[u8],
    mut supply: impl FnMut(&[u8]),
    mut elapsed: impl FnMut() -> Duration,
    mut sample_period: impl FnMut(Duration),
) {
    // Keep at most one 100 ms period ahead on an absolute device schedule, as
    // in scripts/audio_tone.py: minor sleep or write overshoot is absorbed by
    // the next period's shorter wait instead of accumulating into PipeWire
    // underruns, while a stall past a full period resets the schedule from now
    // so a delayed producer never floods Pulse with a catch-up burst.
    let mut deadline: Option<Duration> = None;
    for period in samples.chunks(4_800 * 4) {
        let duration = Duration::from_nanos((period.len() / 4) as u64 * 1_000_000_000 / 48_000);
        supply(period);
        let now = elapsed();
        let next = match deadline {
            Some(previous) if previous + duration > now => previous + duration,
            _ => now + duration,
        };
        deadline = Some(next);
        sample_period(next - now);
    }
}

fn sample_period(period: Duration) {
    #[allow(clippy::disallowed_methods)]
    // sleep: exempt this is the synthetic audio device's sample clock,
    // never a readiness wait. A delayed device supplies no catch-up burst.
    thread::sleep(period);
}

fn playback_loopback_index(modules: &str) -> u64 {
    let indices = modules
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let index = fields.next()?;
            if fields.next() == Some("module-loopback") && fields.next() == Some(PLAYBACK_LOOPBACK)
            {
                Some(
                    index
                        .parse()
                        .expect("the actual bounded loopback module index"),
                )
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(indices.len(), 1, "the exact owned playback loopback module");
    indices[0]
}

fn recorder_source_outputs(
    outputs: &[serde_json::Value],
    loopback: (u64, u64),
) -> Vec<(u64, u32, u64)> {
    outputs
        .iter()
        .filter_map(|value| {
            let module = value["owner_module"].as_u64().or_else(|| {
                value["owner_module"]
                    .as_str()
                    .and_then(|value| value.parse().ok())
            });
            if module == Some(loopback.0) {
                assert!(
                    value["client"].is_null(),
                    "the owned loopback became a client recording"
                );
                assert_eq!(
                    value["source"].as_u64(),
                    Some(loopback.1),
                    "the owned loopback changed source"
                );
                assert!(
                    value["properties"]["application.process.id"].is_null(),
                    "the owned loopback acquired a process ID"
                );
                return None;
            }
            Some((
                value["index"].as_u64().unwrap(),
                value["properties"]["application.process.id"]
                    .as_str()
                    .expect("an unowned source output has no process ID")
                    .parse()
                    .unwrap(),
                value["source"].as_u64().unwrap(),
            ))
        })
        .collect()
}

#[cfg(test)]
#[path = "media_tests.rs"]
mod tests;

fn tone_with_amplitude(frequency: f64, frames: usize, amplitude: f64) -> Vec<u8> {
    (0..frames)
        .flat_map(|index| {
            let sample = (amplitude
                * (index as f64 * frequency * std::f64::consts::TAU / 48_000.0).sin())
                as i16;
            let bytes = sample.to_le_bytes();
            [bytes[0], bytes[1], bytes[0], bytes[1]]
        })
        .collect()
}

#[cfg(test)]
fn tone(frequency: f64, frames: usize) -> Vec<u8> {
    tone_with_amplitude(frequency, frames, 10_000.0)
}

/// The synthetic microphone's tone, loud enough that a complete one-second
/// witness survives the real Pulse pipe source's scheduling gaps without
/// exceeding i16 range or the shared producer's mixing headroom.
fn microphone_tone(frequency: f64, frames: usize) -> Vec<u8> {
    tone_with_amplitude(frequency, frames, 20_000.0)
}

pub fn level(pcm: &[u8], frequency: f64) -> f64 {
    let samples = pcm
        .chunks_exact(4)
        .map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]]) as f64)
        .collect::<Vec<_>>();
    assert!(!samples.is_empty(), "no PCM is never evidence of isolation");
    let (sin, cos) = samples
        .iter()
        .enumerate()
        .fold((0.0, 0.0), |(sin, cos), (index, sample)| {
            let phase = index as f64 * frequency * std::f64::consts::TAU / 48_000.0;
            (sin + sample * phase.sin(), cos + sample * phase.cos())
        });
    2.0 * sin.hypot(cos) / samples.len() as f64
}

/// Greatest tone level over complete sliding one-second intervals. Startup
/// silence and normalized gaps are retained; neither can choose the alignment
/// of the interval that witnesses the tone. Incomplete intervals prove nothing.
pub fn peak_level(pcm: &[u8], frequency: f64) -> f64 {
    const FRAMES: usize = 48_000;
    let frames = pcm.chunks_exact(4);
    if frames.len() < FRAMES {
        return 0.0;
    }
    // Retains only the active 1 s window's sample contributions for O(N) sliding evaluation; a
    // shared phase origin rotates the Fourier sum without changing its magnitude, matching `level`
    // on each window.
    let mut contributions = frames.enumerate().map(|(index, bytes)| {
        let sample = f64::from(i16::from_le_bytes([bytes[0], bytes[1]]));
        let phase = index as f64 * frequency * std::f64::consts::TAU / FRAMES as f64;
        let (sin, cos) = phase.sin_cos();
        (sample * sin, sample * cos)
    });
    let mut window = contributions.by_ref().take(FRAMES).collect::<Vec<_>>();
    let (mut sin, mut cos) = window.iter().fold((0.0, 0.0), |(sin, cos), sample| {
        (sin + sample.0, cos + sample.1)
    });
    let mut peak = sin.hypot(cos);
    for (index, sample) in contributions.enumerate() {
        let previous = &mut window[index % FRAMES];
        sin += sample.0 - previous.0;
        cos += sample.1 - previous.1;
        *previous = sample;
        peak = peak.max(sin.hypot(cos));
    }
    2.0 * peak / FRAMES as f64
}

pub fn pcm(source: &Source) -> Vec<u8> {
    let metadata = fs::metadata(&source.scratch).unwrap();
    assert_eq!(
        (metadata.dev(), metadata.ino()),
        (source.device, source.inode)
    );
    fs::read(&source.scratch).unwrap()
}

pub struct Recording {
    process: Process,
    input: Option<File>,
    control: UnixStream,
    buffered: Vec<u8>,
    sources_closed: bool,
    sources: Vec<Source>,
    kinds: Vec<&'static str>,
    /// Each source's PCM as last observed, kept as evidence on failure: the
    /// recorder removes its scratch when it fails.
    observed: Vec<Vec<u8>>,
    draft: PathBuf,
    packets: PathBuf,
    executable: PathBuf,
    width: usize,
    height: usize,
    directory: tempfile::TempDir,
}

pub struct RecordingSpec<'a> {
    pub microphone: bool,
    pub system: bool,
    pub quality: &'a str,
    pub width: usize,
    pub height: usize,
    pub rate: u64,
}

fn child_command(executable: &Path, invocation: &Invocation) -> Command {
    let mut command = Command::new(executable);
    command
        .args([
            "--exact",
            "native_tests::recorder_process",
            "--ignored",
            "--nocapture",
        ])
        .env(CHILD, serde_json::to_string(invocation).unwrap())
        .env("HOME", session_home().unwrap())
        .env(
            crate::SEALED_TEST_ENV,
            env::var_os(crate::SEALED_TEST_ENV).unwrap(),
        );
    command
}

impl Recording {
    pub fn start(
        pulse: &Pulse,
        executable: &Path,
        clock: RecorderClock<'_>,
        spec: RecordingSpec<'_>,
    ) -> Self {
        Self::start_with_encoders(pulse, executable, clock, spec, None)
    }

    pub fn start_with_encoders(
        pulse: &Pulse,
        executable: &Path,
        clock: RecorderClock<'_>,
        spec: RecordingSpec<'_>,
        encoder_fixture: Option<String>,
    ) -> Self {
        crate::assert_sealed("a native recorder fixture");
        assert!(executable.is_absolute() && executable.is_file());
        let RecordingSpec {
            microphone,
            system,
            quality,
            width,
            height,
            rate,
        } = spec;
        {
            let mut facts = facts();
            facts.consent = Some((microphone, system));
            facts.microphone = None;
        }
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("observer");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let packets = directory.path().join("encoded-packets");
        let draft = draft_directory()
            .unwrap()
            .join(format!(".draft-{}.mp4", uuid::Uuid::new_v4()));
        let invocation = Invocation {
            arguments: vec![
                "record".into(),
                width.to_string().into(),
                height.to_string().into(),
                rate.to_string().into(),
                quality.into(),
                if microphone { MICROPHONE } else { "" }.into(),
                if system { SYSTEM } else { "" }.into(),
                draft.as_os_str().to_owned(),
                clock.consent_started_micros.to_string().into(),
            ],
            control: Some(socket),
            packets: Some(packets.clone()),
            encoder_fixture,
        };
        let mut command = child_command(executable, &invocation);
        pulse.configure(&mut command);
        command.env("SEEDDESK_HARNESS_CLOCK", clock.path);
        let mut descriptors = [-1; 2];
        // SAFETY: the two writable descriptors become individually owned Files.
        assert_eq!(
            unsafe { libc::pipe2(descriptors.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        let (reader, writer) = unsafe {
            (
                File::from_raw_fd(descriptors[0]),
                File::from_raw_fd(descriptors[1]),
            )
        };
        // SAFETY: the writer is an owned pipe endpoint; only its own open-file
        // description becomes nonblocking, not the recorder's input reader.
        assert_eq!(
            unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) },
            0
        );
        let mut process = Process::spawn(&command, directory.path(), Some(reader.into()));
        let connection = [Wake::read(&listener), process.reports()];
        let control = wait_for(
            "the exact recorder's observer connection",
            &connection,
            || {
                process.running();
                match listener.accept() {
                    Ok((stream, _)) => Some(stream),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => None,
                    Err(error) => panic!("accept recorder observer: {error}"),
                }
            },
        );
        process.authenticate_observer(&control);
        control.set_nonblocking(true).unwrap();
        let mut recording = Self {
            directory,
            process,
            input: Some(writer),
            control,
            buffered: Vec::new(),
            sources_closed: false,
            sources: Vec::new(),
            kinds: [(microphone, "microphone"), (system, "system")]
                .into_iter()
                .filter_map(|(consented, kind)| consented.then_some(kind))
                .collect(),
            observed: Vec::new(),
            draft,
            packets,
            executable: executable.to_owned(),
            width,
            height,
        };
        let Receipt::Sources { sources } = recording.next() else {
            panic!("sources precede every frame")
        };
        recording.observed = vec![Vec::new(); sources.len()];
        recording.sources = sources;
        facts().completed("the recorder's consented sources received");
        recording
    }

    fn next(&mut self) -> Receipt {
        let receipts = [Wake::read(&self.control), self.process.reports()];
        wait_for("the exact recorder's next receipt", &receipts, || {
            if let Some(end) = self.buffered.iter().position(|byte| *byte == b'\n') {
                let bytes = self.buffered.drain(..=end).collect::<Vec<_>>();
                return Some(serde_json::from_slice(&bytes).unwrap());
            }
            let mut bytes = [0; 4096];
            match self.control.read(&mut bytes) {
                Ok(0) => panic!("recorder observer closed before its receipt"),
                Ok(count) => self.buffered.extend_from_slice(&bytes[..count]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("read recorder receipt: {error}"),
            }
            if let Some(end) = self.buffered.iter().position(|byte| *byte == b'\n') {
                let bytes = self.buffered.drain(..=end).collect::<Vec<_>>();
                return Some(serde_json::from_slice(&bytes).unwrap());
            }
            self.process.running();
            None
        })
    }

    pub fn connected(&mut self, pulse: &Pulse, expected: &[&str]) -> Vec<u64> {
        assert_eq!(
            self.sources.len(),
            expected.len(),
            "recorder opened an unconsented source"
        );
        let listed = pulse.list("sources");
        let indices = expected
            .iter()
            .map(|name| {
                listed
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|source| source["name"] == *name)
                    .unwrap()["index"]
                    .as_u64()
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let changes = [pulse.changes(), self.process.reports()];
        wait_for(
            "each exact FFmpeg reader connected to Pulse",
            &changes,
            || {
                self.process.running();
                let outputs = pulse.source_outputs();
                (outputs.len() == self.sources.len()
                    && self.sources.iter().zip(&indices).all(|(source, index)| {
                        outputs
                            .iter()
                            .any(|(_, pid, selected)| *pid == source.pid && selected == index)
                    }))
                .then(|| outputs.into_iter().map(|(id, _, _)| id).collect())
            },
        )
    }

    pub fn await_pcm(&mut self) {
        for (source, observed) in self.sources.iter().zip(&mut self.observed) {
            let scratch = [Wake::files(&source.scratch), self.process.reports()];
            wait_for(
                "real source PCM, after connection and producer release",
                &scratch,
                || {
                    self.process.running();
                    *observed = pcm(source);
                    (observed.len() >= 48_000 * 4).then_some(())
                },
            );
        }
    }

    /// Observes a complete recorded tone interval, including after a real
    /// source's startup silence, rather than treating file length as sound.
    pub fn await_tones(&mut self, frequencies: &[f64]) {
        assert_eq!(frequencies.len(), self.sources.len());
        if self.kinds.contains(&"microphone") {
            assert_await_microphone_feed(facts().microphone.map(|(_, _, supplied)| supplied));
        }
        facts().expected_tones = frequencies.to_vec();
        let sources = self.sources.iter().zip(&mut self.observed).zip(frequencies);
        for ((source, observed), frequency) in sources {
            let scratch = [Wake::files(&source.scratch), self.process.reports()];
            wait_for("a complete recorded source tone interval", &scratch, || {
                self.process.running();
                *observed = pcm(source);
                (peak_level(observed, *frequency) > 9_000.0).then_some(())
            });
        }
    }

    pub fn release_encoder(&mut self) {
        self.control.write_all(b"R").unwrap();
        let mut facts = facts();
        facts.encoder_released = true;
        facts.completed("the encoder released");
    }

    pub fn write_frame(&mut self, color: [u8; 4]) {
        let bytes = color.repeat(self.width * self.height);
        self.submit_frame(&bytes);
    }

    /// Queues one caller-supplied RGBA frame. This is producer completion,
    /// before the distinct `accepted_frame` and encoded-packet boundaries.
    pub fn submit_frame(&mut self, bytes: &[u8]) {
        assert_eq!(bytes.len(), self.width * self.height * 4);
        let mut written = 0;
        let room = [
            Wake::write(self.input.as_ref().unwrap()),
            self.process.reports(),
        ];
        wait_for(
            "the recorder accepting the producer's frame bytes",
            &room,
            || {
                self.process.running();
                match self.input.as_mut().unwrap().write(&bytes[written..]) {
                    Ok(count) => written += count,
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) => {}
                    Err(error) => panic!("write the owned video input: {error}"),
                }
                (written == bytes.len()).then_some(())
            },
        );
    }

    /// Receives completion of one full frame at the recorder's shared-clock
    /// timestamp. The caller advances the session clock only after this.
    pub fn accepted_frame(&mut self) -> u64 {
        loop {
            match self.next() {
                Receipt::Frame { millis } => {
                    let mut facts = facts();
                    facts.accepted_frames += 1;
                    facts.last_frame_millis = Some(millis);
                    return millis;
                }
                Receipt::SourcesClosed => {
                    self.sources_closed = true;
                    facts().completed("the recorder's sound sources closed");
                }
                other => panic!("unexpected recorder receipt: {other:?}"),
            }
        }
    }

    /// Waits until the recorder's consent watchdog reports that every sound
    /// reader has exited and published `SourcesClosed` on stdout.
    pub fn await_sources_closed(&mut self) {
        if self.sources_closed {
            return;
        }
        match self.next() {
            Receipt::SourcesClosed => {
                self.sources_closed = true;
                facts().completed("the recorder's sound sources closed");
            }
            other => panic!("unexpected recorder receipt while awaiting sources_closed: {other:?}"),
        }
    }

    pub fn stdout(&self) -> String {
        fs::read_to_string(&self.process.output).unwrap()
    }

    /// Transfers the only capture writer to the broker. The caller must revoke
    /// and drain its capture before `finish_and_save`; this owner never retains
    /// a duplicate that could hide EOF from the recorder's consent watchdog.
    pub fn take_capture_writer(&mut self) -> OwnedFd {
        self.input
            .take()
            .expect("capture writer already transferred or closed")
            .into()
    }

    pub fn sources(&self) -> &[Source] {
        &self.sources
    }

    pub fn packet_observer_exists(&self) -> bool {
        self.packets.exists()
    }

    pub fn await_encoded_packet(&mut self) {
        let packets = [
            Wake::files(self.packets.parent().expect("packets lie in a directory")),
            self.process.reports(),
        ];
        wait_for(
            "a real H.264 encoded packet for this recording",
            &packets,
            || {
                self.process.running();
                let text = fs::read_to_string(&self.packets).ok()?;
                text.lines().find_map(|line| {
                    let fields = line.split_whitespace().collect::<Vec<_>>();
                    (fields.len() == 3 && fields[2].parse::<usize>().is_ok_and(|size| size > 0))
                        .then_some(())
                })
            },
        );
    }

    /// Ends locally supplied input. A transferred writer is closed by its
    /// broker owner instead; this method never claims that external EOF.
    pub fn close_input(&mut self) {
        drop(
            self.input
                .take()
                .expect("the capture writer belongs to its broker"),
        );
    }

    /// Waits for the recorder and all its descendants, independently of when
    /// Pulse processes their closed sockets. Useful while that server is held.
    pub fn await_recorder_exit(&mut self) {
        assert!(self.input.is_none(), "the owner closes consent explicitly");
        self.process.finish();
    }

    pub fn finish_and_save(mut self, pulse: &Pulse) -> PathBuf {
        self.await_recorder_exit();
        wait_for(
            "Pulse retiring the recorder's closed source outputs",
            &[pulse.changes()],
            || pulse.source_outputs().is_empty().then_some(()),
        );
        assert!(
            !fs::read_to_string(&self.packets).unwrap().is_empty(),
            "no actual encoded packet"
        );
        let metadata: serde_json::Value =
            serde_json::from_slice(&fs::read(self.draft.with_extension("json")).unwrap()).unwrap();
        assert_eq!(
            (metadata["width"].as_u64(), metadata["height"].as_u64()),
            (Some(self.width as u64), Some(self.height as u64))
        );
        for source in &self.sources {
            assert!(
                !source.scratch.exists(),
                "sensitive PCM scratch survived finalization"
            );
        }
        let saved = session_home()
            .unwrap()
            .join("Videos")
            .join(format!("{}.mp4", uuid::Uuid::new_v4()));
        let invocation = Invocation {
            arguments: vec![
                "save".into(),
                self.draft.as_os_str().to_owned(),
                saved.parent().unwrap().as_os_str().to_owned(),
                saved.file_name().unwrap().to_owned(),
            ],
            control: None,
            packets: None,
            encoder_fixture: None,
        };
        Process::spawn(
            &child_command(&self.executable, &invocation),
            self.directory.path(),
            None,
        )
        .finish();
        assert!(saved.is_file());
        assert!(!self.draft.exists(), "saver retained the private draft");
        assert!(
            !self.draft.with_extension("json").exists(),
            "saver retained recovery metadata"
        );
        assert!(
            fs::read_dir(draft_directory().unwrap())
                .unwrap()
                .all(|entry| {
                    let entry = entry.unwrap();
                    entry.file_name() == "unfinished"
                        && entry.file_type().unwrap().is_dir()
                        && fs::read_dir(entry.path()).unwrap().next().is_none()
                }),
            "recording scratch survived saver completion"
        );
        saved
    }
}

impl Drop for Recording {
    /// A failing test keeps the recorder's log, its encoded-packet record and
    /// each consented source's PCM: the scratch while it still exists, else
    /// the last observation, since a failed recorder removes its scratch.
    fn drop(&mut self) {
        if !thread::panicking() {
            return;
        }
        self.process.retire_after_failure();
        keep_media_evidence(|sink, facts| {
            keep_file(
                sink,
                "recorder.stderr",
                &self.process.errors,
                EVIDENCE_LOG_BYTES,
                End::Tail,
            );
            if self.packets.exists() {
                keep_file(sink, "encoded-packets", &self.packets, 64 * 1024, End::Head);
            }
            let tones = facts.tones();
            facts.recorder_sources.clear();
            for (index, source) in self.sources.iter().enumerate() {
                let kind = self.kinds.get(index).copied().unwrap_or("unknown");
                let file = format!("recorder-{index}-{kind}.s16le");
                let live = fs::metadata(&source.scratch)
                    .ok()
                    .filter(|metadata| {
                        (metadata.dev(), metadata.ino()) == (source.device, source.inode)
                    })
                    .and_then(|_| fs::read(&source.scratch).ok());
                let (origin, pcm) = match live {
                    Some(pcm) => ("the recorder's scratch at failure", pcm),
                    None => (
                        "the fixture's last observation",
                        self.observed.get(index).cloned().unwrap_or_default(),
                    ),
                };
                facts.recorder_sources.push(serde_json::json!({
                    "file": file,
                    "kind": kind,
                    "expected_tone_hz": facts.expected_tones.get(index),
                    "pcm_origin": origin,
                    "pcm": pcm_facts(&pcm, &tones),
                }));
                if let Err(error) = sink.keep_bytes(&file, &pcm, EVIDENCE_PCM_BYTES, End::Head) {
                    sink.omit(format!("{file}: {error}"));
                }
            }
        });
    }
}

pub fn media_output(directory: &Path, arguments: &[&str], input: &Path) -> Vec<u8> {
    let mut command = media_command(FFMPEG);
    command
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(input)
        .args(arguments);
    Process::spawn(&command, directory, None).finish()
}
