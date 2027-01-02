//! Hosted-window test hooks shared between `seeddesk-mutator-backend` and
//! `seeddesk-mutator`'s headless harness (`frontend/headless/hosted.rs`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::Backend;

/// Set in a chat host this harness started. Only the test build reads it.
pub const HOSTED_CHAT_HOST: &str = "SEEDDESK_HEADLESS_CHAT_HOST";
/// Names the broker stand-in a chat host this harness started takes as
/// SeedDesk's controller. Only the test build reads it.
pub const HOSTED_CONTROLLER: &str = "SEEDDESK_HEADLESS_CONTROLLER";
/// A real read-only control socket owned by a hosted test fixture.
pub const HOSTED_BROKER_CONTROL_SOCKET: &str = "SEEDDESK_HEADLESS_BROKER_CONTROL_SOCKET";
/// Set in the environment of a SeedDesk tool bridge a hosted chat's provider
/// starts. Only the test build reads it.
pub const HOSTED_VM_BRIDGE: &str = "SEEDDESK_HEADLESS_VM_BRIDGE";
pub const BRIDGE_ROLE_TEST: &str = "frontend::headless::hosted::vm_bridge_role";
/// Set in the environment of a hosted chat's sandbox: the copied client the
/// provider would have been handed for prepare-chat and diagnostic requests,
/// including focused commands through its workspace Makefile.
pub const HOSTED_PORTAL_CLIENT: &str = "SEEDDESK_HEADLESS_PORTAL_CLIENT";
pub const PORTAL_CLIENT_ROLE_TEST: &str = "frontend::headless::hosted::portal_client_role";

// A sealed test has its own process. The window's observation workers share
// that process; child chat hosts take the same endpoint through their launcher.
// Keep the fixture scoped to its owner instead of consulting the actual login.
static WINDOW_BROKER_CONTROL_SOCKET: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn attach_window_broker_control_socket(path: PathBuf) -> bool {
    let mut window = WINDOW_BROKER_CONTROL_SOCKET.lock().unwrap();
    if window.is_some() {
        false
    } else {
        *window = Some(path);
        true
    }
}

pub fn detach_window_broker_control_socket(path: &Path) {
    let mut window = WINDOW_BROKER_CONTROL_SOCKET.lock().unwrap();
    if window.as_deref() == Some(path) {
        *window = None;
    }
}

pub fn hosted_broker_control_socket() -> Option<PathBuf> {
    if let Some(path) = WINDOW_BROKER_CONTROL_SOCKET.lock().unwrap().clone() {
        assert!(crate::is_sealed_test_process());
        return Some(path);
    }
    if std::env::var(HOSTED_CHAT_HOST).as_deref() != Ok("1") {
        return None;
    }
    let path = std::env::var_os(HOSTED_BROKER_CONTROL_SOCKET).map(PathBuf::from)?;
    assert!(
        crate::is_sealed_test_process(),
        "a hosted broker fixture requires a sealed test"
    );
    Some(path)
}

pub fn bridge_through_test_role(
    declaration: crate::vm_bridge::McpBridgeDeclaration,
) -> crate::vm_bridge::McpBridgeDeclaration {
    if std::env::var_os(HOSTED_CHAT_HOST).is_none() {
        return declaration;
    }
    let mut environment = declaration.environment;
    environment.insert(HOSTED_VM_BRIDGE.to_owned(), "1".to_owned());
    crate::vm_bridge::McpBridgeDeclaration {
        command: "/bin/sh".to_owned(),
        arguments: vec![
            "-c".to_owned(),
            format!(
                "exec 3>&1 >/dev/null; exec \"$0\" --exact {BRIDGE_ROLE_TEST} --nocapture --test-threads=1"
            ),
            declaration.command,
        ],
        environment,
        secrets: declaration.secrets,
    }
}

pub fn portal_clients_through_test_role(command: &mut std::process::Command, client: &Path) {
    if std::env::var_os(HOSTED_CHAT_HOST).is_none() {
        return;
    }
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let wrapper = Path::new(&home).join(".local/bin/seeddesk-portal-client");
    if !wrapper.is_file() {
        return;
    }
    command
        .env(crate::workspace::PREPARE_CHAT_CLIENT_ENV, &wrapper)
        .env(crate::workspace::DIAGNOSTIC_PORTAL_CLIENT_ENV, &wrapper)
        .env(crate::workspace::BUILD_BROKER_CLIENT_ENV, &wrapper)
        .env(HOSTED_PORTAL_CLIENT, client);
}

/// Exact software and observer capabilities belonging to our installed
/// provider double. Production binaries never contain or consult this fixture.
pub fn provider_double_sandbox_inputs(
    home: &Path,
    executable: &Path,
) -> Option<(Vec<PathBuf>, PathBuf)> {
    let backend = Backend::ALL.into_iter().find(|backend| {
        home.join(match backend {
            Backend::Codex => ".local/bin/codex",
            Backend::Claude => ".local/bin/claude",
            Backend::Gemini => ".local/bin/agy",
            Backend::Pi => ".local/bin/pi",
        }) == executable
    })?;
    if !fs::read_to_string(executable)
        .ok()?
        .contains("# SeedDesk provider double\n")
    {
        return None;
    }
    let double = match backend {
        Backend::Codex => "fake_codex.py",
        Backend::Claude => "fake_claude.py",
        Backend::Gemini => "fake_agy.py",
        Backend::Pi => "fake_pi.py",
    };
    let bin = home.join(".local/bin");
    Some((
        [
            double,
            "fake_mcp.py",
            "fake_provider_timing.py",
            "seeddesk-portal-client",
        ]
        .map(|name| bin.join(name))
        .to_vec(),
        home.join(".seeddesk-provider-observations")
            .join(backend.diagnostic_name()),
    ))
}

/// The session's mocked clock, kept beside the window's temporary repository
/// by whichever window or test of this process installed it first.
pub fn harness_clock(directory: &Path) -> &'static seeddesk_core::clock::harness::HarnessClock {
    seeddesk_core::clock::harness::HarnessClock::install(directory)
}
