//! Host-side HTTP `CONNECT` egress proxy and in-sandbox loopback-to-Unix bridge
//! for SeedDesk Mutator Quarantine sandboxes.
//!
//! This module is a thin Mutator-specific wrapper around
//! [`seeddesk_core::egress_proxy`]. It supplies the per-[`Backend`] Quarantine
//! allowlist and silent-deny tables, formats `quarantine_egress ...` diagnostic
//! lines, delivers [`BlockedEgressNotice`] alarms to the Mutator host, and
//! dispatches [`EGRESS_BRIDGE_ARGUMENT`] to the shared loopback bridge.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{bail, Result};
use seeddesk_core::egress_proxy::{
    self as core_proxy, DomainEgressPolicy, EgressCoreEvent, EgressEventCallback, HostEgressServer,
    PlainHttpHandler,
};
use serde::{Deserialize, Serialize};

use crate::Backend;

pub use seeddesk_core::egress_proxy::{is_globally_routable_ip, EgressDecision, LoopbackBridge};

#[cfg(test)]
use std::net::SocketAddr;

/// Hidden CLI flag that runs this executable as the in-sandbox loopback-to-Unix
/// proxy bridge:
/// `<mutator-bin> --seeddesk-mutator-egress-bridge <unix-socket-path> -- <program> [args...]`
pub const EGRESS_BRIDGE_ARGUMENT: &str = "--seeddesk-mutator-egress-bridge";

pub type AlarmCallback = Arc<dyn Fn(BlockedEgressNotice) + Send + Sync>;

/// Content-free security alarm payload delivered to the Mutator host when a
/// Quarantine sandbox attempts unauthorized egress.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedEgressNotice {
    pub backend: Backend,
    pub method: String,
    pub target: String,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub reason: String,
    pub observed_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EgressEvent {
    pub backend: Backend,
    pub method: String,
    pub target: String,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub decision: EgressDecision,
    pub observed_unix_ms: u64,
}

impl EgressEvent {
    fn from_core(backend: Backend, event: EgressCoreEvent) -> Self {
        Self {
            backend,
            method: event.method,
            target: event.target,
            host: event.host,
            port: event.port,
            decision: event.decision,
            observed_unix_ms: event.observed_unix_ms,
        }
    }

    pub fn to_blocked_notice(&self) -> Option<BlockedEgressNotice> {
        let EgressDecision::DenyAndAlarm { reason } = &self.decision else {
            return None;
        };
        Some(BlockedEgressNotice {
            backend: self.backend,
            method: self.method.clone(),
            target: self.target.clone(),
            host: self.host.clone(),
            port: self.port,
            reason: reason.clone(),
            observed_unix_ms: self.observed_unix_ms,
        })
    }

    fn format_diagnostic_line(&self) -> String {
        let backend = self.backend.diagnostic_name();
        let outcome = match &self.decision {
            EgressDecision::Allow => "allow",
            EgressDecision::SilentDeny => "silent_deny",
            // Untrusted request method/target may come from the external repo; written only to the
            // Quarantine chat's private host log via external_repository_text.
            EgressDecision::DenyAndAlarm { reason } => {
                return format!(
                    "quarantine_egress backend={backend} outcome=deny_and_alarm method={} target={} reason={}\n",
                    crate::external_repository_text(&self.method),
                    crate::external_repository_text(&self.target),
                    crate::external_repository_text(reason),
                );
            }
        };
        // Both outcomes name a host of SeedDesk's own lists.
        format!(
            "quarantine_egress backend={backend} outcome={outcome} host={} port={}\n",
            self.host.as_deref().unwrap_or("none"),
            self.port
                .map_or_else(|| "none".to_owned(), |port| port.to_string()),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EgressPolicy {
    backend: Backend,
    inner: DomainEgressPolicy,
}

impl EgressPolicy {
    pub fn for_backend(backend: Backend) -> Result<Self> {
        let (allow, silent_deny): (&[&str], &[&str]) = match backend {
            Backend::Gemini => (
                &[
                    "daily-cloudcode-pa.googleapis.com",
                    "cloudcode-pa.googleapis.com",
                    "oauth2.googleapis.com",
                    "www.googleapis.com",
                ],
                &[
                    "play.googleapis.com",
                    "antigravity-cli-auto-updater-974169037036.us-central1.run.app",
                ],
            ),
            Backend::Claude => (
                // Requests use the host gateway; former provider hosts stay silently denied so
                // background/auth traffic raises no alarm.
                &[],
                &[
                    "api.anthropic.com",
                    "claude.ai",
                    "console.anthropic.com",
                    "platform.claude.com",
                    "statsig.anthropic.com",
                    "sentry.io",
                    "http-intake.logs.datadoghq.com",
                ],
            ),
            // A review reads untrusted content, and where Pi's requests go is
            // the person's own configuration, not a list SeedDesk knows.
            Backend::Pi => bail!("Pi cannot run a Quarantine review"),
            Backend::Codex => (
                // Requests use the host gateway; former provider hosts stay silently denied so
                // background/auth traffic raises no alarm.
                &[],
                &[
                    "api.openai.com",
                    "chatgpt.com",
                    "auth.openai.com",
                    "ab.chatgpt.com",
                    "o33249.ingest.sentry.io",
                ],
            ),
        };

        let inner = DomainEgressPolicy::new(
            allow.iter().map(|host| (*host).to_owned()),
            silent_deny.iter().map(|host| (*host).to_owned()),
        )?;

        Ok(Self { backend, inner })
    }

    pub fn backend(&self) -> Backend {
        self.backend
    }

    #[cfg(test)]
    pub fn with_allowed_port(mut self, port: u16) -> Self {
        self.inner = self
            .inner
            .with_allowed_port(port)
            .expect("test allowed port must be non-zero");
        self
    }

    pub fn evaluate_request_line(
        &self,
        method: &str,
        target: &str,
        version: &str,
    ) -> (Option<String>, Option<u16>, EgressDecision) {
        self.inner.evaluate_request_line(method, target, version)
    }

    pub fn evaluate_connect(
        &self,
        authority: &str,
    ) -> (Option<String>, Option<u16>, EgressDecision) {
        self.inner.evaluate_connect(authority)
    }

    pub fn evaluate_host_port(&self, host: &str, port: u16) -> EgressDecision {
        self.inner.evaluate_host_port(host, port)
    }
}

#[cfg(test)]
pub type EgressProxyStats = core_proxy::EgressServerStats;

#[cfg(test)]
type TestResolver = core_proxy::EgressResolver;

fn mutator_event_callback(backend: Backend, on_alarm: AlarmCallback) -> EgressEventCallback {
    Arc::new(move |core_event| {
        let event = EgressEvent::from_core(backend, core_event);
        let _ = crate::diagnostic_line(event.format_diagnostic_line());
        if let Some(notice) = event.to_blocked_notice() {
            (on_alarm)(notice);
        }
    })
}

/// Host-side HTTP CONNECT proxy on a 0600 Unix socket; Drop deterministically wakes/joins the
/// accept thread, shuts down and joins all active workers, and removes the socket.
pub struct HostEgressProxy {
    server: HostEgressServer,
}

impl HostEgressProxy {
    pub fn start(
        policy: EgressPolicy,
        socket_path: PathBuf,
        on_alarm: AlarmCallback,
    ) -> Result<Self> {
        let callback = mutator_event_callback(policy.backend, on_alarm);
        let server = HostEgressServer::start(&socket_path, policy.inner, Some(callback))?;
        Ok(Self { server })
    }

    /// Start a production [`HostEgressProxy`] with a [`PlainHttpHandler`] for
    /// non-`CONNECT` HTTP requests (the Quarantine gateway for Claude and Codex).
    pub fn start_with_plain_handler(
        policy: EgressPolicy,
        socket_path: PathBuf,
        on_alarm: AlarmCallback,
        plain_handler: PlainHttpHandler,
    ) -> Result<Self> {
        let callback = mutator_event_callback(policy.backend, on_alarm);
        let server = HostEgressServer::start_with_plain_handler(
            &socket_path,
            policy.inner,
            Some(callback),
            plain_handler,
        )?;
        Ok(Self { server })
    }

    #[cfg(test)]
    pub fn start_with_test_upstream(
        policy: EgressPolicy,
        socket_path: PathBuf,
        test_upstream_addr: SocketAddr,
        on_alarm: AlarmCallback,
    ) -> Result<Self> {
        let callback = mutator_event_callback(policy.backend, on_alarm);
        let server = HostEgressServer::start_with_fixed_upstream(
            &socket_path,
            policy.inner,
            test_upstream_addr,
            Some(callback),
        )?;
        Ok(Self { server })
    }

    #[cfg(test)]
    pub fn start_with_test_resolver(
        policy: EgressPolicy,
        socket_path: PathBuf,
        resolver: TestResolver,
        on_alarm: AlarmCallback,
    ) -> Result<Self> {
        let callback = mutator_event_callback(policy.backend, on_alarm);
        let server = HostEgressServer::start_with_resolver(
            &socket_path,
            policy.inner,
            resolver,
            Some(callback),
        )?;
        Ok(Self { server })
    }

    pub fn socket_path(&self) -> &Path {
        self.server.socket_path()
    }

    #[cfg(test)]
    pub fn stats(&self) -> EgressProxyStats {
        self.server.stats()
    }
}

pub fn run_bridge_cli(args: &[String]) -> i32 {
    let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
    if let Err(message) = core_proxy::parse_bridge_cli_args(EGRESS_BRIDGE_ARGUMENT, &os_args) {
        eprintln!("SeedDesk egress bridge error: {message}");
        return 2;
    }
    let mut full_args = Vec::with_capacity(os_args.len() + 1);
    full_args.push(OsString::from(EGRESS_BRIDGE_ARGUMENT));
    full_args.extend(os_args);
    match core_proxy::maybe_run_bridge_cli(EGRESS_BRIDGE_ARGUMENT, &full_args) {
        Some(Ok(code)) => code,
        Some(Err(error)) => {
            eprintln!("SeedDesk egress bridge failed: {error:#}");
            1
        }
        None => unreachable!("EGRESS_BRIDGE_ARGUMENT was prepended"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ffi::OsStr,
        fs,
        io::{self, BufRead, BufReader, Read, Write},
        net::{IpAddr, Ipv4Addr, Shutdown, TcpListener, TcpStream},
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::{
                fs::MetadataExt,
                net::{UnixListener, UnixStream},
            },
        },
        process::{Command, Stdio},
        sync::{
            atomic::{AtomicBool, Ordering},
            Mutex,
        },
        thread::{self, JoinHandle},
    };

    const BWRAP_INNER_SOCKET_ENV: &str = "SEEDDESK_TEST_EGRESS_BWRAP_SOCKET";
    const BWRAP_INNER_CLIENT_ENV: &str = "SEEDDESK_TEST_EGRESS_BWRAP_CLIENT";
    const SIGTERM_INNER_SOCKET_ENV: &str = "SEEDDESK_TEST_EGRESS_SIGTERM_SOCKET";
    const SIGTERM_INNER_CHILD_ENV: &str = "SEEDDESK_TEST_EGRESS_SIGTERM_CHILD";

    struct TestStopSignal {
        raised: AtomicBool,
        event_fd: OwnedFd,
    }

    impl TestStopSignal {
        fn new() -> Self {
            // SAFETY: `eventfd` takes plain integer flags and returns a new fd.
            let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
            assert!(fd >= 0, "eventfd failed: {}", io::Error::last_os_error());
            // SAFETY: `fd` was just created and is owned solely here.
            let event_fd = unsafe { OwnedFd::from_raw_fd(fd) };
            Self {
                raised: AtomicBool::new(false),
                event_fd,
            }
        }

        fn signal(&self) {
            self.raised.store(true, Ordering::SeqCst);
            let value = 1_u64.to_ne_bytes();
            // SAFETY: `event_fd` is open and `value` is 8 bytes.
            let _ = unsafe { libc::write(self.event_fd.as_raw_fd(), value.as_ptr().cast(), 8) };
        }

        fn is_raised(&self) -> bool {
            self.raised.load(Ordering::SeqCst)
        }

        fn wait_readable(&self, fd: std::os::fd::RawFd) -> bool {
            loop {
                if self.is_raised() {
                    return false;
                }
                let mut fds = [
                    libc::pollfd {
                        fd,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: self.event_fd.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: `fds` points to 2 valid `pollfd` structs.
                let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                if rc < 0 {
                    if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return false;
                }
                if self.is_raised() || (fds[1].revents & libc::POLLIN) != 0 {
                    return false;
                }
                if fds[0].revents != 0 {
                    return true;
                }
            }
        }
    }

    fn start_local_echo_upstream() -> (SocketAddr, Arc<TestStopSignal>, JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let shutdown = Arc::new(TestStopSignal::new());
        let accept_shutdown = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            let mut conn_handles = Vec::new();
            while !accept_shutdown.is_raised() {
                if !accept_shutdown.wait_readable(listener.as_raw_fd()) {
                    break;
                }
                loop {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            stream.set_nonblocking(false).unwrap();
                            conn_handles.push(thread::spawn(move || {
                                let mut incoming = Vec::new();
                                let _ = stream.read_to_end(&mut incoming);
                                let mut reply = b"echo:".to_vec();
                                reply.extend_from_slice(&incoming);
                                let _ = stream.write_all(&reply);
                                let _ = stream.shutdown(Shutdown::Write);
                            }));
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                        Err(_) => break,
                    }
                }
            }
            for conn in conn_handles {
                let _ = conn.join();
            }
        });
        (addr, shutdown, handle)
    }

    fn read_http_response_head(stream: &mut impl Read) -> String {
        let mut buf = Vec::new();
        let mut byte = [0_u8; 1];
        while !buf.ends_with(b"\r\n\r\n") && buf.len() < 4096 {
            match stream.read(&mut byte) {
                Ok(0) => break,
                Ok(1) => buf.push(byte[0]),
                Ok(_) => unreachable!(),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    fn collecting_alarm() -> (Arc<Mutex<Vec<BlockedEgressNotice>>>, AlarmCallback) {
        let notices = Arc::new(Mutex::new(Vec::new()));
        let notices_cb = Arc::clone(&notices);
        let callback: AlarmCallback = Arc::new(move |notice| {
            notices_cb
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(notice);
        });
        (notices, callback)
    }

    #[test]
    fn is_globally_routable_ip_classifies_public_and_non_public_addresses() {
        let public_ips = [
            "1.1.1.1",
            "8.8.8.8",
            "142.250.185.206",
            "104.18.32.47",
            "100.63.255.255",
            "100.128.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "198.17.255.255",
            "198.20.0.0",
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            "2a00:1450:4001:82a::200e",
            "::ffff:8.8.8.8",
        ];
        for text in public_ips {
            let ip: IpAddr = text.parse().unwrap();
            assert!(
                is_globally_routable_ip(ip),
                "expected public IP {text} to be globally routable"
            );
        }

        let non_public_ips = [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "10.255.255.255",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.0.1",
            "192.168.255.254",
            "100.64.0.1",
            "100.127.255.254",
            "127.0.0.1",
            "127.255.255.254",
            "169.254.0.1",
            "169.254.169.254",
            "192.0.0.1",
            "192.0.2.1",
            "192.88.99.1",
            "198.18.0.1",
            "198.19.255.254",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "239.255.255.255",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::127.0.0.1",
            "64:ff9b::10.0.0.1",
            "100::1",
            "fc00::1",
            "fd12:3456:789a::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "2001:db8::1",
            "2001::1",
            "2001:2::1",
            "2001:10::1",
            "2001:20::1",
            "2002:0a00:0001::1",
            "3fff::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:172.16.0.1",
            "::ffff:192.168.1.1",
            "::ffff:100.64.0.1",
            "::ffff:0.0.0.0",
        ];
        for text in non_public_ips {
            let ip: IpAddr = text.parse().unwrap();
            assert!(
                !is_globally_routable_ip(ip),
                "expected non-public IP {text} to be rejected"
            );
        }
    }

    #[test]
    fn no_policy_lets_a_pi_review_reach_the_network() {
        assert!(EgressPolicy::for_backend(Backend::Pi).is_err());
    }

    #[test]
    fn a_refused_request_is_logged_as_outside_text_and_a_listed_host_by_name() {
        let policy = EgressPolicy::for_backend(Backend::Claude).unwrap();
        let line = |method: &str, target: &str| {
            let (host, port, decision) = policy.evaluate_request_line(method, target, "HTTP/1.1");
            EgressEvent {
                backend: Backend::Claude,
                method: method.to_owned(),
                target: target.to_owned(),
                host,
                port,
                decision,
                observed_unix_ms: 1,
            }
            .format_diagnostic_line()
        };
        assert!(line("CONNECT", "API.anthropic.com:443")
            .ends_with(" outcome=silent_deny host=api.anthropic.com port=443\n"));
        assert!(line("CONNECT", "sentry.io:443")
            .ends_with(" outcome=silent_deny host=sentry.io port=443\n"));

        let target = format!("marker.example\" outcome=allow:443{}", "x".repeat(8192));
        let refused = line("marker", &target);
        let mut rest = refused
            .strip_suffix('\n')
            .unwrap()
            .strip_prefix(&format!(
                "quarantine_egress backend={} outcome=deny_and_alarm",
                Backend::Claude.diagnostic_name()
            ))
            .unwrap();
        for (key, text) in [
            ("method", Some("marker")),
            ("target", Some(&target[..4096])),
            ("reason", None),
        ] {
            let value = rest.strip_prefix(&format!(" {key}=")).unwrap();
            let mut values = serde_json::Deserializer::from_str(value)
                .into_iter::<serde_json::Map<String, serde_json::Value>>();
            let object = values.next().unwrap().unwrap();
            assert_eq!(object.len(), 2, "{refused}");
            let shown = object["external_repository_text"].as_str().unwrap();
            assert!(text.is_none_or(|text| text == shown), "{refused}");
            if key == "target" {
                assert_eq!(object["bytes"], target.len());
            }
            rest = &value[values.byte_offset()..];
        }
        assert_eq!(rest, "", "{refused}");
    }

    #[test]
    fn policy_classification_covers_backends_case_ports_ips_and_methods() {
        let gemini = EgressPolicy::for_backend(Backend::Gemini).unwrap();
        assert_eq!(
            gemini.evaluate_connect("daily-cloudcode-pa.googleapis.com:443"),
            (
                Some("daily-cloudcode-pa.googleapis.com".to_owned()),
                Some(443),
                EgressDecision::Allow
            )
        );
        assert_eq!(
            gemini.evaluate_connect("DAILY-CLOUDCODE-PA.GOOGLEAPIS.COM:443"),
            (
                Some("daily-cloudcode-pa.googleapis.com".to_owned()),
                Some(443),
                EgressDecision::Allow
            )
        );
        assert_eq!(
            gemini.evaluate_connect("play.googleapis.com:443"),
            (
                Some("play.googleapis.com".to_owned()),
                Some(443),
                EgressDecision::SilentDeny
            )
        );
        assert_eq!(
            gemini.evaluate_connect(
                "ANTIGRAVITY-CLI-AUTO-UPDATER-974169037036.US-CENTRAL1.RUN.APP:443"
            ),
            (
                Some("antigravity-cli-auto-updater-974169037036.us-central1.run.app".to_owned()),
                Some(443),
                EgressDecision::SilentDeny
            )
        );

        // Claude and Codex: tunnels are closed; former provider hosts are silently denied.
        let claude = EgressPolicy::for_backend(Backend::Claude).unwrap();
        for host in [
            "api.anthropic.com",
            "claude.ai",
            "console.anthropic.com",
            "platform.claude.com",
            "statsig.anthropic.com",
        ] {
            assert_eq!(
                claude.evaluate_host_port(host, 443),
                EgressDecision::SilentDeny,
                "Claude CONNECT to {host} must be silently denied"
            );
        }

        let codex = EgressPolicy::for_backend(Backend::Codex).unwrap();
        for host in [
            "api.openai.com",
            "chatgpt.com",
            "auth.openai.com",
            "ab.chatgpt.com",
        ] {
            assert_eq!(
                codex.evaluate_host_port(host, 443),
                EgressDecision::SilentDeny,
                "Codex CONNECT to {host} must be silently denied"
            );
        }

        let custom_port = gemini.clone().with_allowed_port(8443);
        assert_eq!(
            custom_port.evaluate_host_port("daily-cloudcode-pa.googleapis.com", 8443),
            EgressDecision::Allow
        );
        assert!(matches!(
            custom_port.evaluate_host_port("daily-cloudcode-pa.googleapis.com", 443),
            EgressDecision::DenyAndAlarm { .. }
        ));

        let rejected_authorities = [
            "github.com:443",
            "daily-cloudcode-pa.googleapis.com:80",
            "daily-cloudcode-pa.googleapis.com:8443",
            "daily-cloudcode-pa.googleapis.com:0",
            "daily-cloudcode-pa.googleapis.com:0443",
            "play.googleapis.com:80",
            "1.1.1.1:443",
            "127.0.0.1:443",
            "127.1:443",
            "2130706433:443",
            "0x7f000001:443",
            "[::1]:443",
            "[2606:4700:4700::1111]:443",
            "::1:443",
            "daily-cloudcode-pa.googleapis.com.:443",
            "daily-cloudcode-pa.googleapis.com",
            ":443",
            "bad host.com:443",
            "user@daily-cloudcode-pa.googleapis.com:443",
            "daily-cloudcode-pa.googleapis.com/path:443",
        ];
        for authority in rejected_authorities {
            let (_, _, decision) = gemini.evaluate_connect(authority);
            assert!(
                matches!(decision, EgressDecision::DenyAndAlarm { .. }),
                "expected DenyAndAlarm for authority {authority:?}, got {decision:?}"
            );
        }

        for (method, target, version) in [
            (
                "GET",
                "http://daily-cloudcode-pa.googleapis.com/",
                "HTTP/1.1",
            ),
            ("POST", "daily-cloudcode-pa.googleapis.com:443", "HTTP/1.1"),
            (
                "connect",
                "daily-cloudcode-pa.googleapis.com:443",
                "HTTP/1.1",
            ),
            (
                "CONNECT",
                "daily-cloudcode-pa.googleapis.com:443",
                "HTTP/2.0",
            ),
            (
                "CONNECT",
                "daily-cloudcode-pa.googleapis.com:443",
                "HTTP/0.9",
            ),
        ] {
            let (_, _, decision) = gemini.evaluate_request_line(method, target, version);
            assert!(
                matches!(decision, EgressDecision::DenyAndAlarm { .. }),
                "expected DenyAndAlarm for {method} {target} {version}, got {decision:?}"
            );
        }
    }

    #[test]
    fn host_proxy_socket_mode_stale_cleanup_and_non_socket_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let regular_file = dir.path().join("not-a-socket");
        seeddesk_atomic_file::write(&regular_file, b"keep-me").unwrap();

        let (_, alarm_cb) = collecting_alarm();
        let policy = EgressPolicy::for_backend(Backend::Gemini).unwrap();
        assert!(
            HostEgressProxy::start(policy.clone(), regular_file.clone(), Arc::clone(&alarm_cb))
                .is_err(),
            "proxy must refuse to overwrite a regular file"
        );
        assert_eq!(fs::read(&regular_file).unwrap(), b"keep-me");

        let sock_path = dir.path().join("egress.sock");
        let stale_listener = UnixListener::bind(&sock_path).unwrap();
        drop(stale_listener);
        assert!(sock_path.exists());

        let proxy = HostEgressProxy::start(policy, sock_path.clone(), alarm_cb).unwrap();
        assert_eq!(proxy.socket_path(), sock_path.as_path());
        let mode = fs::symlink_metadata(&sock_path).unwrap().mode() & 0o7777;
        assert_eq!(mode, 0o600, "egress proxy socket must be 0600");

        drop(proxy);
        assert!(
            !sock_path.exists(),
            "dropping HostEgressProxy must remove its Unix socket file"
        );
    }

    #[test]
    fn host_proxy_blocks_dns_rebinding_and_raises_alarm() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("rebind.sock");
        let (notices, alarm_cb) = collecting_alarm();

        // Simulate DNS returning a mix of one public IP and one loopback/private IP
        // (split-record DNS rebinding) for an allowlisted hostname.
        let resolver: TestResolver = Arc::new(|_host, port| {
            Ok(vec![
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(142, 250, 185, 206)), port),
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), port),
            ])
        });
        let policy = EgressPolicy::for_backend(Backend::Gemini).unwrap();
        let proxy = HostEgressProxy::start_with_test_resolver(
            policy,
            sock_path.clone(),
            resolver,
            alarm_cb,
        )
        .unwrap();

        let mut client = UnixStream::connect(&sock_path).unwrap();
        client
            .write_all(
                b"CONNECT daily-cloudcode-pa.googleapis.com:443 HTTP/1.1\r\nHost: daily-cloudcode-pa.googleapis.com:443\r\n\r\n",
            )
            .unwrap();
        let head = read_http_response_head(&mut client);
        assert!(
            head.starts_with("HTTP/1.1 403 Forbidden\r\n"),
            "unexpected response: {head:?}"
        );
        drop(client);

        let stats = proxy.stats();
        assert_eq!(stats.allowed, 0);
        assert_eq!(stats.silent_denied, 0);
        assert_eq!(stats.alarmed, 1);

        let recorded = notices.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(
            recorded[0].host.as_deref(),
            Some("daily-cloudcode-pa.googleapis.com")
        );
        assert!(
            recorded[0].reason.contains("169.254.169.254"),
            "alarm reason should identify non-public IP: {}",
            recorded[0].reason
        );
    }

    #[test]
    fn host_proxy_rejects_oversized_header_and_tears_down_open_tunnel_on_drop() {
        let (upstream_addr, upstream_stop, upstream_thread) = start_local_echo_upstream();
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("drop.sock");
        let (notices, alarm_cb) = collecting_alarm();
        let policy = EgressPolicy::for_backend(Backend::Gemini).unwrap();
        let proxy = HostEgressProxy::start_with_test_upstream(
            policy,
            sock_path.clone(),
            upstream_addr,
            alarm_cb,
        )
        .unwrap();

        // Oversized header (> 8 KiB without terminator) must be rejected with 403 + alarm.
        let mut big = UnixStream::connect(&sock_path).unwrap();
        let mut oversized = b"CONNECT daily-cloudcode-pa.googleapis.com:443 HTTP/1.1\r\n".to_vec();
        oversized.extend(std::iter::repeat_n(
            b'A',
            core_proxy::MAX_CONNECT_HEADER_BYTES + 256,
        ));
        let _ = big.write_all(&oversized);
        let head = read_http_response_head(&mut big);
        assert!(
            head.starts_with("HTTP/1.1 403 Forbidden\r\n"),
            "unexpected oversized response: {head:?}"
        );
        drop(big);
        assert_eq!(notices.lock().unwrap().len(), 1);

        // Open an allowed tunnel and leave it idle, then drop `proxy`: Drop must
        // shut down the active tunnel immediately and return cleanly without hanging.
        let mut idle = UnixStream::connect(&sock_path).unwrap();
        idle.write_all(
            b"CONNECT daily-cloudcode-pa.googleapis.com:443 HTTP/1.1\r\nHost: daily-cloudcode-pa.googleapis.com:443\r\n\r\n",
        )
        .unwrap();
        let established = read_http_response_head(&mut idle);
        assert_eq!(established, "HTTP/1.1 200 Connection Established\r\n\r\n");

        drop(proxy);

        let mut buf = [0_u8; 16];
        let n = idle.read(&mut buf).unwrap_or(0);
        assert_eq!(n, 0, "open tunnel should be closed on HostEgressProxy drop");

        upstream_stop.signal();
        upstream_thread.join().unwrap();
    }

    #[test]
    fn in_process_loopback_bridge_relays_and_enforces_three_way_policy() {
        let (upstream_addr, upstream_stop, upstream_thread) = start_local_echo_upstream();
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("inproc.sock");
        let (notices, alarm_cb) = collecting_alarm();
        let policy = EgressPolicy::for_backend(Backend::Gemini).unwrap();

        let proxy = HostEgressProxy::start_with_test_upstream(
            policy,
            sock_path.clone(),
            upstream_addr,
            alarm_cb,
        )
        .unwrap();
        let bridge = LoopbackBridge::start(sock_path).unwrap();
        let bridge_addr = bridge.local_addr();

        let mut allowed = TcpStream::connect(bridge_addr).unwrap();
        allowed
            .write_all(
                b"CONNECT daily-cloudcode-pa.googleapis.com:443 HTTP/1.1\r\nHost: daily-cloudcode-pa.googleapis.com:443\r\n\r\npipelined-",
            )
            .unwrap();
        let head = read_http_response_head(&mut allowed);
        assert_eq!(head, "HTTP/1.1 200 Connection Established\r\n\r\n");
        allowed.write_all(b"payload").unwrap();
        allowed.shutdown(Shutdown::Write).unwrap();
        let mut echoed = Vec::new();
        allowed.read_to_end(&mut echoed).unwrap();
        assert_eq!(echoed, b"echo:pipelined-payload");

        let mut silent = TcpStream::connect(bridge_addr).unwrap();
        silent
            .write_all(
                b"CONNECT play.googleapis.com:443 HTTP/1.1\r\nHost: play.googleapis.com:443\r\n\r\n",
            )
            .unwrap();
        assert!(read_http_response_head(&mut silent).starts_with("HTTP/1.1 403 Forbidden\r\n"));
        drop(silent);

        let mut unknown = TcpStream::connect(bridge_addr).unwrap();
        unknown
            .write_all(
                b"CONNECT attacker.example:443 HTTP/1.1\r\nHost: attacker.example:443\r\n\r\n",
            )
            .unwrap();
        assert!(read_http_response_head(&mut unknown).starts_with("HTTP/1.1 403 Forbidden\r\n"));
        drop(unknown);

        drop(bridge);
        let stats = proxy.stats();
        assert_eq!(stats.allowed, 1);
        assert_eq!(stats.silent_denied, 1);
        assert_eq!(stats.alarmed, 1);

        let recorded = notices.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].host.as_deref(), Some("attacker.example"));
        assert_eq!(recorded[0].port, Some(443));

        drop(proxy);
        upstream_stop.signal();
        upstream_thread.join().unwrap();
    }

    #[test]
    fn bridge_command_propagates_exit_status_and_forwards_sigterm_without_orphaning() {
        if let Some(socket_os) = std::env::var_os(SIGTERM_INNER_SOCKET_ENV) {
            let socket = socket_os.to_string_lossy().into_owned();
            let exe = std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            std::env::remove_var(SIGTERM_INNER_SOCKET_ENV);
            std::env::set_var(SIGTERM_INNER_CHILD_ENV, "1");
            let code = run_bridge_cli(&[
                socket,
                "--".to_owned(),
                exe,
                "--exact".to_owned(),
                "egress_proxy::tests::bridge_command_propagates_exit_status_and_forwards_sigterm_without_orphaning"
                    .to_owned(),
                "--nocapture".to_owned(),
            ]);
            std::process::exit(code);
        }

        if std::env::var_os(SIGTERM_INNER_CHILD_ENV).is_some() {
            // Child spawned inside `run_bridge_cli`: announce PID + readiness and
            // block on stdin until SIGTERM arrives from the bridge.
            println!("BRIDGE_CHILD_READY:{}", std::process::id());
            let _ = io::stdout().flush();
            let mut buf = [0_u8; 16];
            let _ = io::stdin().read(&mut buf);
            panic!("bridged child exited stdin wait without receiving forwarded SIGTERM");
        }

        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("bridge-ctl.sock");
        let (_, alarm_cb) = collecting_alarm();
        let proxy = HostEgressProxy::start(
            EgressPolicy::for_backend(Backend::Gemini).unwrap(),
            sock_path.clone(),
            alarm_cb,
        )
        .unwrap();

        let exit_code = core_proxy::run_loopback_bridge_with_signal_forwarding(
            &sock_path,
            OsStr::new("/bin/sh"),
            &[OsString::from("-c"), OsString::from("exit 42")],
            false,
        )
        .unwrap();
        assert_eq!(exit_code, 42);

        let mut bridge_proc = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "egress_proxy::tests::bridge_command_propagates_exit_status_and_forwards_sigterm_without_orphaning",
                "--nocapture",
            ])
            .env(SIGTERM_INNER_SOCKET_ENV, &sock_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();

        // Keep stdin open so the grandchild remains blocked until SIGTERM kills it.
        let _keep_stdin_open = bridge_proc.stdin.take().unwrap();
        let stdout = bridge_proc.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut child_pid: Option<libc::pid_t> = None;
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap() > 0 {
            if let Some(pid_text) = line.trim().strip_prefix("BRIDGE_CHILD_READY:") {
                child_pid = Some(pid_text.parse().unwrap());
                break;
            }
            line.clear();
        }
        let child_pid = child_pid.expect("bridged child never announced readiness");

        // SAFETY: `bridge_proc` has not been waited yet, so its PID is valid.
        assert_eq!(
            unsafe { libc::kill(bridge_proc.id() as libc::pid_t, libc::SIGTERM) },
            0
        );
        let status = bridge_proc.wait().unwrap();
        assert_eq!(
            status.code(),
            Some(128 + libc::SIGTERM),
            "bridge should report 128 + SIGTERM when its child is terminated by forwarded SIGTERM"
        );

        // Verify the grandchild was reaped by the bridge before the bridge exited.
        // SAFETY: `kill(pid, 0)` only checks process existence.
        let probe = unsafe { libc::kill(child_pid, 0) };
        assert_ne!(
            probe, 0,
            "bridged child pid {child_pid} must not be orphaned"
        );
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));

        drop(proxy);
    }

    #[test]
    fn bwrap_unshare_net_end_to_end_proxy_and_bridge() {
        if let Some(socket_os) = std::env::var_os(BWRAP_INNER_SOCKET_ENV) {
            let socket = socket_os.to_string_lossy().into_owned();
            let exe = std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            std::env::remove_var(BWRAP_INNER_SOCKET_ENV);
            std::env::set_var(BWRAP_INNER_CLIENT_ENV, "1");
            let code = run_bridge_cli(&[
                socket,
                "--".to_owned(),
                exe,
                "--exact".to_owned(),
                "egress_proxy::tests::bwrap_unshare_net_end_to_end_proxy_and_bridge".to_owned(),
                "--nocapture".to_owned(),
            ]);
            std::process::exit(code);
        }

        if std::env::var_os(BWRAP_INNER_CLIENT_ENV).is_some() {
            let proxy_url = std::env::var("HTTPS_PROXY").expect("HTTPS_PROXY missing");
            assert!(
                proxy_url.starts_with("http://127.0.0.1:"),
                "unexpected HTTPS_PROXY: {proxy_url}"
            );
            for var in [
                "HTTP_PROXY",
                "https_proxy",
                "http_proxy",
                "ALL_PROXY",
                "all_proxy",
            ] {
                assert_eq!(
                    std::env::var(var).as_deref(),
                    Ok(proxy_url.as_str()),
                    "mismatch in {var}"
                );
            }
            assert_eq!(std::env::var("NODE_USE_ENV_PROXY").as_deref(), Ok("1"));
            assert_eq!(std::env::var("NO_PROXY").as_deref(), Ok(""));
            assert_eq!(std::env::var("no_proxy").as_deref(), Ok(""));

            let mut stdin_line = String::new();
            io::stdin().read_line(&mut stdin_line).unwrap();
            assert_eq!(stdin_line.trim(), "ping-from-host");
            println!("BRIDGE_STDIO_OK:ping-from-host");
            let _ = io::stdout().flush();

            let direct =
                TcpStream::connect(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 443));
            let direct_err = direct.expect_err("direct 1.1.1.1:443 must fail under --unshare-net");
            assert_eq!(
                direct_err.raw_os_error(),
                Some(libc::ENETUNREACH),
                "expected ENETUNREACH for direct egress, got {direct_err:?}"
            );

            let proxy_addr: SocketAddr =
                proxy_url.strip_prefix("http://").unwrap().parse().unwrap();

            let mut allowed = TcpStream::connect(proxy_addr).unwrap();
            allowed
                .write_all(
                    b"CONNECT daily-cloudcode-pa.googleapis.com:443 HTTP/1.1\r\nHost: daily-cloudcode-pa.googleapis.com:443\r\n\r\n",
                )
                .unwrap();
            let established = read_http_response_head(&mut allowed);
            assert_eq!(established, "HTTP/1.1 200 Connection Established\r\n\r\n");
            allowed.write_all(b"quarantine-hello").unwrap();
            allowed.shutdown(Shutdown::Write).unwrap();
            let mut body = Vec::new();
            allowed.read_to_end(&mut body).unwrap();
            assert_eq!(body, b"echo:quarantine-hello");

            let mut silent = TcpStream::connect(proxy_addr).unwrap();
            silent
                .write_all(
                    b"CONNECT play.googleapis.com:443 HTTP/1.1\r\nHost: play.googleapis.com:443\r\n\r\n",
                )
                .unwrap();
            assert!(read_http_response_head(&mut silent).starts_with("HTTP/1.1 403 Forbidden\r\n"));

            let mut unknown = TcpStream::connect(proxy_addr).unwrap();
            unknown
                .write_all(
                    b"CONNECT exfil.example.com:443 HTTP/1.1\r\nHost: exfil.example.com:443\r\n\r\n",
                )
                .unwrap();
            assert!(read_http_response_head(&mut unknown).starts_with("HTTP/1.1 403 Forbidden\r\n"));

            let mut raw_ip = TcpStream::connect(proxy_addr).unwrap();
            raw_ip
                .write_all(b"CONNECT 1.1.1.1:443 HTTP/1.1\r\nHost: 1.1.1.1:443\r\n\r\n")
                .unwrap();
            assert!(read_http_response_head(&mut raw_ip).starts_with("HTTP/1.1 403 Forbidden\r\n"));

            let mut plain_get = TcpStream::connect(proxy_addr).unwrap();
            plain_get
                .write_all(
                    b"GET http://daily-cloudcode-pa.googleapis.com/ HTTP/1.1\r\nHost: daily-cloudcode-pa.googleapis.com\r\n\r\n",
                )
                .unwrap();
            assert!(
                read_http_response_head(&mut plain_get).starts_with("HTTP/1.1 403 Forbidden\r\n")
            );

            let mut bad_port = TcpStream::connect(proxy_addr).unwrap();
            bad_port
                .write_all(
                    b"CONNECT daily-cloudcode-pa.googleapis.com:8443 HTTP/1.1\r\nHost: daily-cloudcode-pa.googleapis.com:8443\r\n\r\n",
                )
                .unwrap();
            assert!(
                read_http_response_head(&mut bad_port).starts_with("HTTP/1.1 403 Forbidden\r\n")
            );
            return;
        }

        let (upstream_addr, upstream_stop, upstream_thread) = start_local_echo_upstream();
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("quarantine-egress.sock");
        let (notices, alarm_cb) = collecting_alarm();
        let policy = EgressPolicy::for_backend(Backend::Gemini).unwrap();
        let proxy = HostEgressProxy::start_with_test_upstream(
            policy,
            sock_path.clone(),
            upstream_addr,
            alarm_cb,
        )
        .unwrap();

        let mut child = Command::new("/usr/bin/bwrap")
            .args(["--die-with-parent", "--unshare-net", "--ro-bind", "/", "/"])
            .arg("--bind")
            .arg(&sock_path)
            .arg(&sock_path)
            .args(["--dev", "/dev", "--proc", "/proc", "--"])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "egress_proxy::tests::bwrap_unshare_net_end_to_end_proxy_and_bridge",
                "--nocapture",
            ])
            .env(BWRAP_INNER_SOCKET_ENV, &sock_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"ping-from-host\n")
            .unwrap();
        let output = child.wait_with_output().unwrap();
        let stdout_text = String::from_utf8_lossy(&output.stdout);
        let stderr_text = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "bwrap --unshare-net test failed (status {:?})\nstdout:\n{stdout_text}\nstderr:\n{stderr_text}",
            output.status
        );
        assert!(
            stdout_text.contains("BRIDGE_STDIO_OK:ping-from-host"),
            "missing bridged stdio marker in stdout:\n{stdout_text}"
        );

        let stats = proxy.stats();
        assert_eq!(stats.allowed, 1);
        assert_eq!(stats.silent_denied, 1);
        assert_eq!(stats.alarmed, 4);

        let recorded = notices.lock().unwrap();
        assert_eq!(recorded.len(), 4);
        assert!(
            recorded
                .iter()
                .all(|n| n.host.as_deref() != Some("play.googleapis.com")),
            "silent_deny host must never trigger alarm callback: {recorded:?}"
        );
        assert!(recorded
            .iter()
            .any(|n| n.host.as_deref() == Some("exfil.example.com")));
        assert!(recorded.iter().any(|n| n.target == "1.1.1.1:443"));
        assert!(recorded.iter().any(|n| n.method == "GET"));
        assert!(recorded.iter().any(|n| n.port == Some(8443)));

        drop(proxy);
        assert!(!sock_path.exists());
        upstream_stop.signal();
        upstream_thread.join().unwrap();
    }
}
