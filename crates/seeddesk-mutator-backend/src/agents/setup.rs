//! Optional provider setup. No provider command runs when SeedDesk starts.
use super::Backend;
use crate::{bounded_command_output, BoundedCommandOutput};
use anyhow::{ensure, Context, Result};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};

// 30s quiet-machine bound covers CLIs starting a language runtime; `bounded_command_output` scales
// for host/Bubblewrap mount contention.
// Runs off the UI thread and stays bounded even if the CLI never answers.
pub(crate) const SETUP_PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PROBE_OUTPUT_BYTES: usize = 256 * 1024;
/// Room for every model the picker keeps, whose table row takes some 150 bytes.
const MAX_PI_MODEL_LIST_BYTES: usize = 1024 * 1024;

pub fn provider_setup_instructions(backend: Backend) -> &'static str {
    crate::localization::text(match backend {
        Backend::Codex => "setup.instructions.codex",
        Backend::Claude => "setup.instructions.claude",
        Backend::Gemini => "setup.instructions.gemini",
        Backend::Pi => "setup.instructions.pi",
    })
}

fn claude_release_refusal(version: &str) -> Option<String> {
    let Some(release) = crate::claude_cli_release(version) else {
        return Some(format!(
            "{} has an unsupported CLI. {}",
            Backend::Claude.label(),
            provider_setup_instructions(Backend::Claude)
        ));
    };
    (release < crate::CLAUDE_USAGE_MINIMUM_VERSION).then(|| {
        let [major, minor, patch] = crate::CLAUDE_USAGE_MINIMUM_VERSION;
        crate::localization::format_message(
            "setup.claude_too_old",
            &[
                ("minimum", &format!("{major}.{minor}.{patch}")),
                (
                    "version",
                    &format!("{}.{}.{}", release[0], release[1], release[2]),
                ),
            ],
        )
    })
}

fn pi_release_refusal(release: [u32; 3]) -> Option<String> {
    let printed = |release: [u32; 3]| release.map(|part| part.to_string()).join(".");
    (release < super::PI_MINIMUM_VERSION).then(|| {
        crate::localization::format_message(
            "setup.pi_too_old",
            &[
                ("minimum", &printed(super::PI_MINIMUM_VERSION)),
                ("version", &printed(release)),
            ],
        )
    })
}

pub fn verify_provider_executable(backend: Backend, executable: &Path) -> Result<()> {
    ensure!(
        executable.is_absolute(),
        "{} needs an absolute executable path. Correct its path, then check again in Settings → Providers.",
        backend.label()
    );
    let metadata = std::fs::metadata(executable).with_context(|| {
        format!(
            "{} is not installed at {}. {}",
            backend.label(),
            executable.display(),
            provider_setup_instructions(backend)
        )
    })?;
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
        "{} cannot run {}. Install its executable, then check again in Settings → Providers.",
        backend.label(),
        executable.display()
    );
    if backend == Backend::Pi {
        ensure!(
            !super::paths::is_pi_installers_copy(&crate::agent_home_directory()?, executable),
            crate::localization::format_message(
                "setup.pi_own_installer",
                &[("path", &executable.display().to_string())],
            )
        );
    }
    Ok(())
}

fn valid_version(backend: Backend, text: &str) -> bool {
    let version = match backend {
        Backend::Pi => return super::pi_release(text).is_some(),
        Backend::Codex => text.strip_prefix("codex-cli "),
        Backend::Claude => text.strip_suffix(" (Claude Code)"),
        Backend::Gemini => {
            let trimmed = text.trim();
            let trimmed = trimmed.strip_prefix("agy ").unwrap_or(trimmed);
            if trimmed.chars().any(char::is_whitespace) {
                return false;
            }
            let core = trimmed
                .split_once(['-', '+'])
                .map_or(trimmed, |(core, _)| core);
            let parts = core.split('.').collect::<Vec<_>>();
            return parts.len() == 3
                && parts.iter().all(|part| {
                    !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
                });
        }
    };
    version.is_some_and(|version| !version.is_empty() && !version.chars().any(char::is_whitespace))
}

fn authenticated(backend: Backend, stdout: &[u8], stderr: &[u8]) -> bool {
    match backend {
        Backend::Pi => {
            // `pi --list-models` names only models whose provider has a key.
            !super::pi_models_from_list(&String::from_utf8_lossy(stdout)).is_empty()
        }
        Backend::Codex => String::from_utf8_lossy(stdout)
            .lines()
            .chain(String::from_utf8_lossy(stderr).lines())
            .any(|line| line.trim() == "Logged in using ChatGPT"),
        Backend::Claude => {
            serde_json::from_slice::<serde_json::Value>(stdout)
                .ok()
                .and_then(|value| value.get("loggedIn").and_then(serde_json::Value::as_bool))
                == Some(true)
        }
        Backend::Gemini => serde_json::from_slice::<serde_json::Value>(stdout)
            .ok()
            .and_then(|value| crate::gemini_usage_windows(&value).ok())
            .is_some(),
    }
}

/// A Pi agent directory holding exactly what a chat's Pi gets, for asking the
/// host's Pi what a chat could use. Pi reads models from extensions and account
/// sign-ins as well, and a chat has neither.
struct PiProbeDirectory {
    directory: tempfile::TempDir,
    left_out_notice: Option<String>,
}

impl PiProbeDirectory {
    fn prepare() -> Result<Self> {
        Self::prepare_from(&super::providers::pi::pi_agent_directory()?)
    }

    fn prepare_from(source: &Path) -> Result<Self> {
        let configuration = super::providers::pi::PiConfiguration::read(source)?;
        let directory = tempfile::Builder::new()
            .prefix("seeddesk-pi-check-")
            .tempdir()
            .context("create a folder for checking Pi")?;
        configuration.place_in(directory.path())?;
        Ok(Self {
            directory,
            left_out_notice: configuration.left_out_notice(),
        })
    }

    fn apply(&self, command: &mut Command) {
        command.env("PI_CODING_AGENT_DIR", self.directory.path());
    }

    /// `error` of a check, and for one that found no model also the sign-ins
    /// that do not count, which can be the whole reason.
    fn explain(&self, error: anyhow::Error) -> anyhow::Error {
        let text = crate::localization::text("setup.pi_no_models");
        match &self.left_out_notice {
            Some(notice) if error.to_string() == text => anyhow::anyhow!("{text} {notice}"),
            _ => error,
        }
    }
}

/// The models a new Pi chat can start on, read by a bounded `--list-models`
/// probe for the New Chat and New App picker.
pub fn pi_chat_models(executable: &Path) -> Result<Vec<super::PiModel>> {
    verify_provider_executable(Backend::Pi, executable)?;
    let configuration = PiProbeDirectory::prepare()?;
    let path = super::provider_search_path(executable)?;
    let mut command = Command::new(executable);
    command
        .args(["--list-models"])
        .env("PATH", path)
        .env("LANG", "C.UTF-8");
    configuration.apply(&mut command);
    let output = bounded_command_output(
        &mut command,
        "list Pi chat models",
        SETUP_PROBE_TIMEOUT,
        MAX_PI_MODEL_LIST_BYTES,
    )?;
    let models = super::pi_models_from_list(&String::from_utf8_lossy(&output.stdout));
    if !output.status.success() || models.is_empty() {
        let text = crate::localization::text("setup.pi_no_models");
        return Err(configuration.explain(anyhow::anyhow!(text)));
    }
    Ok(models)
}

/// Bounded status probes only: never create a thread, prompt a model, or ask
/// for the cloud catalog. Exact model/protocol capabilities are checked by the
/// existing provider handshake when that model is used.
pub fn verify_provider_setup(backend: Backend, executable: &Path) -> Result<()> {
    let accounts = crate::AccountProvider::of(backend)
        .map(crate::AccountsStore::discover)
        .transpose()?;
    verify_provider_setup_with_accounts(backend, executable, accounts.as_ref())
}

fn verify_provider_setup_with_accounts(
    backend: Backend,
    executable: &Path,
    accounts: Option<&crate::AccountsStore>,
) -> Result<()> {
    // With accounts added, the probe asks the profile a chat would run on.
    let account_home = match accounts {
        Some(store) => {
            let provider = store.provider;
            if store.is_configured() {
                let accounts = store.read()?;
                let account = accounts
                    .accounts
                    .iter()
                    .find(|account| account.enabled && account.identity.is_some())
                    .or_else(|| {
                        // A single-entry list holding only the default CLI
                        // login (e.g. written before identity was populated)
                        // stays checkable rather than trapping re-enable.
                        (accounts.accounts.len() == 1)
                            .then(|| &accounts.accounts[0])
                            .filter(|account| {
                                account.enabled && account.id == crate::DEFAULT_ACCOUNT
                            })
                    })
                    .with_context(|| {
                        format!(
                            "Add or enable a connected {0} account in Settings → Providers → {0} accounts",
                            provider.label()
                        )
                    })?;
                Some((
                    store.profile(&account.id)?,
                    account.id != crate::DEFAULT_ACCOUNT,
                    account.id.clone(),
                ))
            } else {
                None
            }
        }
        None => None,
    };
    let gemini_store = (backend == Backend::Gemini).then_some(accounts).flatten();
    // The program itself is checked first: its own refusal says more than one
    // about a configuration it has never read.
    verify_provider_executable(backend, executable)?;
    let pi_configuration = (backend == Backend::Pi)
        .then(PiProbeDirectory::prepare)
        .transpose()?;
    let checked = verify_provider_setup_with_probe(backend, executable, |args| {
        // Never invoke `agy --print /usage` without an existing token on a
        // real installation: unauthenticated `agy` waits 60s for OAuth stdin.
        if backend == Backend::Gemini
            && !cfg!(any(test, feature = "test-support"))
            && args == ["--print", "/usage", "--output-format", "json"]
        {
            if let Some(store) = gemini_store {
                let target_id = account_home
                    .as_ref()
                    .map_or(crate::DEFAULT_ACCOUNT, |(_, _, id)| id.as_str());
                if !crate::gemini_account_has_token(store, target_id)? {
                    return Ok(BoundedCommandOutput {
                        status: std::process::ExitStatus::default(),
                        stdout: b"{}".to_vec(),
                        stderr: Vec::new(),
                    });
                }
            }
        }
        let mut command = Command::new(executable);
        let gemini_sandbox = if backend == Backend::Gemini {
            Some(match &account_home {
                Some((home, true, _)) => {
                    crate::GeminiCommandSandbox::for_managed_profile(executable, home)?
                }
                _ => crate::GeminiCommandSandbox::for_default_account(
                    executable,
                    gemini_store.map(|store| store.default_home.as_path()),
                    args != ["--version"],
                )?,
            })
        } else {
            None
        };
        if let Some(sandbox) = &gemini_sandbox {
            command.args(args);
            sandbox.apply(&mut command);
        } else {
            let path = super::provider_search_path(executable)?;
            if let Some((home, managed, _)) = &account_home {
                match backend {
                    Backend::Pi => {}
                    Backend::Codex => {
                        command.env("CODEX_HOME", home);
                        if *managed {
                            command.args(["-c", "cli_auth_credentials_store=\"file\""]);
                        }
                    }
                    // The person's own login is found by the CLI itself.
                    Backend::Claude if *managed => {
                        command.env("CLAUDE_CONFIG_DIR", home);
                    }
                    Backend::Claude | Backend::Gemini => {}
                }
            }
            command.args(args).env("PATH", path).env("LANG", "C.UTF-8");
            if let Some(configuration) = &pi_configuration {
                configuration.apply(&mut command);
            }
        }
        if backend == Backend::Gemini && args.first() == Some(&"acp") {
            let mut request = serde_json::to_vec(&super::gemini_initialize_request())?;
            request.push(b'\n');
            let stdout = crate::command_bytes_with_input(
                &mut command,
                "check Gemini chat support",
                &request,
                SETUP_PROBE_TIMEOUT,
                MAX_PROBE_OUTPUT_BYTES,
            )?;
            if let Some(sandbox) = &gemini_sandbox {
                sandbox.sync_refreshed_token();
            }
            return Ok(BoundedCommandOutput {
                status: std::process::ExitStatus::default(),
                stdout,
                stderr: Vec::new(),
            });
        }
        let output = bounded_command_output(
            &mut command,
            &format!("check {} setup", backend.label()),
            SETUP_PROBE_TIMEOUT,
            if backend == Backend::Pi {
                MAX_PI_MODEL_LIST_BYTES
            } else {
                MAX_PROBE_OUTPUT_BYTES
            },
        )?;
        if let Some(sandbox) = &gemini_sandbox {
            sandbox.sync_refreshed_token();
        }
        Ok(output)
    });
    match pi_configuration {
        Some(configuration) => checked.map_err(|error| configuration.explain(error)),
        None => checked,
    }
}

fn verify_provider_setup_with_probe(
    backend: Backend,
    executable: &Path,
    mut run_probe: impl FnMut(&[&str]) -> Result<BoundedCommandOutput>,
) -> Result<()> {
    verify_provider_executable(backend, executable)?;
    let mut probe = |args: &[&str]| {
        run_probe(args).with_context(|| {
            format!(
                "{} setup could not be checked. Try Check and enable again in Mutator Settings → Providers. {}",
                backend.label(), provider_setup_instructions(backend)
            )
        })
    };
    let answer = probe(&["--version"])?;
    let version = String::from_utf8_lossy(&answer.stdout).trim().to_owned();
    ensure!(
        answer.status.success() && valid_version(backend, &version),
        "{} has an unsupported CLI. {}",
        backend.label(),
        provider_setup_instructions(backend)
    );
    // Usage is read through the CLI, and only a release that says when its
    // answer is an old saved copy can be read without showing that copy as
    // current.
    if backend == Backend::Claude {
        if let Some(refusal) = claude_release_refusal(&version) {
            anyhow::bail!(refusal);
        }
    }
    if backend == Backend::Pi {
        if let Some(refusal) = super::pi_release(&version).and_then(pi_release_refusal) {
            anyhow::bail!(refusal);
        }
    }
    let args: &[&str] = match backend {
        Backend::Codex => &["login", "status"],
        Backend::Claude => &["auth", "status"],
        Backend::Gemini => &["--print", "/usage", "--output-format", "json"],
        Backend::Pi => &["--list-models"],
    };
    let login = probe(args)?;
    if backend == Backend::Pi {
        ensure!(
            login.status.success() && authenticated(backend, &login.stdout, &login.stderr),
            crate::localization::text("setup.pi_no_models")
        );
    } else {
        ensure!(login.status.success() && authenticated(backend, &login.stdout, &login.stderr),
            "{} is not signed in or could not confirm its account. Run {} in a terminal, then check again in Settings → Providers.", backend.label(), backend.login_command());
    }
    if backend == Backend::Gemini {
        let arguments = super::gemini_arguments(None);
        let args = arguments.iter().map(String::as_str).collect::<Vec<_>>();
        let handshake = probe(&args)?;
        ensure!(handshake.status.success(), "Gemini could not confirm chat support. Check its executable path in Settings → Providers.");
        let response = String::from_utf8_lossy(&handshake.stdout).lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|message| super::gemini_response_id(message) == Some(super::GEMINI_INITIALIZE_REQUEST_ID))
            .context("Gemini did not answer the chat support check. Update Antigravity CLI (agy), then check it again in Settings → Providers.")?;
        if let Some(error) = super::response_error(&response) {
            anyhow::bail!("Gemini could not confirm chat support: {error}");
        }
        super::verify_gemini_initialize(
            response
                .get("result")
                .context("Gemini answered without chat support information")?,
            false,
        )?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitIdentityFollowUp {
    CheckProviderAgain,
    TryAgain,
}

pub fn git_identity_problem(problem: &seeddesk_agent_git::IdentityProblem) -> String {
    use crate::localization::{format_message, text};
    use seeddesk_agent_git::IdentityProblem;
    match problem {
        IdentityProblem::Missing {
            name: true,
            email: true,
        } => text("git_identity.missing_both").to_owned(),
        IdentityProblem::Missing { name: true, .. } => text("git_identity.missing_name").to_owned(),
        IdentityProblem::Missing { .. } => text("git_identity.missing_email").to_owned(),
        IdentityProblem::Refused { reason } => {
            format_message("git_identity.refused", &[("reason", reason)])
        }
    }
}

pub fn git_identity_refusal(
    problem: &seeddesk_agent_git::IdentityProblem,
    follow_up: GitIdentityFollowUp,
) -> String {
    let what = git_identity_problem(problem);
    // One paragraph: a provider's row wraps it into the lines it has.
    let how = crate::localization::text(match follow_up {
        GitIdentityFollowUp::CheckProviderAgain => "git_identity.how_to_set.check_again",
        GitIdentityFollowUp::TryAgain => "git_identity.how_to_set.try_again",
    });
    format!("{what} {how}")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitIdentityStatus {
    pub identity: seeddesk_agent_git::PersonIdentity,
    pub problem: Option<String>,
}

impl GitIdentityStatus {
    pub fn read(common: &Path) -> Self {
        let identity = seeddesk_agent_git::PersonIdentity::read_for_repository(common);
        let problem = identity
            .check()
            .err()
            .map(|problem| git_identity_problem(&problem));
        Self { identity, problem }
    }
}

pub fn save_git_identity(name: &str, email: &str) -> Result<(), String> {
    use seeddesk_agent_git::{IdentitySaveError, PersonIdentity};
    PersonIdentity::entered(name, email)
        .save_globally()
        .map_err(|error| match error {
            IdentitySaveError::Identity(problem) => git_identity_problem(&problem),
            IdentitySaveError::Write { reason } => crate::localization::format_message(
                "git_identity.save_failed",
                &[("reason", &reason)],
            ),
        })
}

/// Requires a Git name and email (from global config handed to chat sandboxes/merges, or repo
/// config).
/// Without them, Git either refuses commits or invents an address from the host name.
pub fn require_git_identity(common: &Path, follow_up: GitIdentityFollowUp) -> Result<()> {
    seeddesk_agent_git::check_person_identity(common)
        .map(|_| ())
        .map_err(|problem| {
            anyhow::Error::new(GitIdentityRefusal(git_identity_refusal(
                &problem, follow_up,
            )))
        })
}

/// [`require_git_identity`]'s refusal, whose text is already the person's
/// whole explanation: whoever reports it shows it without its own context.
#[derive(Debug)]
pub struct GitIdentityRefusal(pub String);

impl std::fmt::Display for GitIdentityRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for GitIdentityRefusal {}

/// UI polling reads this bounded result without blocking rendering. Dropping
/// a panel never changes the persisted choice; only the UI adopts a success.
#[derive(Clone, Debug)]
pub struct ProviderSetupCheck {
    pub backend: Backend,
    pub settings_revision: Option<crate::SettingsRevision>,
    result: Arc<Mutex<Option<Result<(), String>>>>,
}

impl ProviderSetupCheck {
    pub fn start(
        backend: Backend,
        executable: PathBuf,
        settings_revision: Option<crate::SettingsRevision>,
        common: PathBuf,
    ) -> Result<Self> {
        let result = Arc::new(Mutex::new(None));
        let published = Arc::clone(&result);
        std::thread::Builder::new()
            .name("provider-setup".to_owned())
            .spawn(move || {
                let checked = verify_provider_setup(backend, &executable)
                    .and_then(|()| {
                        require_git_identity(&common, GitIdentityFollowUp::CheckProviderAgain)
                    })
                    .map_err(|error| format!("{error:#}"));
                *published.lock().unwrap() = Some(checked);
                crate::events::notify();
            })
            .context("start provider setup check")?;
        Ok(Self {
            backend,
            result,
            settings_revision,
        })
    }

    pub fn take_result(&self) -> Option<Result<(), String>> {
        self.result.lock().unwrap().take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;
    use std::os::unix::process::ExitStatusExt;

    fn probe_output(stdout: &str) -> BoundedCommandOutput {
        BoundedCommandOutput {
            status: std::process::ExitStatus::from_raw(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        }
    }

    fn fake_cli(directory: &Path, backend: Backend, signed_in: bool) -> PathBuf {
        let executable = directory.join(backend.diagnostic_name());
        let (version, status_args, status) = match backend {
            Backend::Codex => (
                "codex-cli 999.0.0",
                "login status",
                if signed_in {
                    "Logged in using ChatGPT"
                } else {
                    "Not logged in"
                },
            ),
            Backend::Claude => (
                "999.0.0 (Claude Code)",
                "auth status",
                if signed_in {
                    r#"{"loggedIn":true}"#
                } else {
                    r#"{"loggedIn":false}"#
                },
            ),
            Backend::Gemini => (
                "1.5.17",
                "--print /usage --output-format json",
                if signed_in {
                    r#"{"command":{"data":{"groups":[{"name":"Gemini Models","buckets":[{"window":"weekly","remaining_fraction":0.95,"reset_time":"2030-01-01T00:00:00Z"}]}]}}}"#
                } else {
                    r#"{}"#
                },
            ),
            Backend::Pi => (
                "pi 1.12.0",
                "--list-models",
                "provider  model\nseeddesk-local  seeddesk-local-model",
            ),
        };
        seeddesk_atomic_file::write(&executable, format!("#!/bin/sh\ncase \"$*\" in\n--version) printf '%s\\n' '{version}';;\n'{status_args}') printf '%s\\n' '{status}';;\n'acp --stdio --dangerously-skip-permissions --disable-telemetry') read -r request; printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":1,\"authMethods\":[{{\"id\":\"oauth-personal\"}}],\"agentCapabilities\":{{\"loadSession\":true,\"sessionCapabilities\":{{\"resume\":{{}}}}}}}}}}';;\n*) exit 91;;\nesac\n")).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        executable
    }

    #[test]
    fn providers_start_disabled_and_choices_survive_independent_store_updates() {
        let (_temporary, repository) = test_repository();
        let store = MutatorSettingsStore::open(&repository).unwrap();
        assert!(!store.path.exists());
        assert!(store.load().unwrap().enabled_providers.is_empty());
        for backend in Backend::ALL {
            assert!(store.require_provider_enabled(backend).is_err());
        }
        seeddesk_atomic_file::write(&store.path, br#"{"schema":1,"read_only_mounts":[]}"#).unwrap();
        assert!(
            store.load().unwrap().enabled_providers.is_empty(),
            "upgrading never opts the user in"
        );
        store.set_provider_enabled(Backend::Claude, true).unwrap();
        let second = MutatorSettingsStore::open(&repository).unwrap();
        second.set_provider_enabled(Backend::Codex, true).unwrap();
        store.set_build_previews_on_demand(false).unwrap();
        assert_eq!(
            second.load().unwrap().enabled_providers,
            [Backend::Codex, Backend::Claude].into()
        );
        second.set_provider_enabled(Backend::Claude, false).unwrap();
        assert_eq!(
            store.load().unwrap().enabled_providers,
            [Backend::Codex].into()
        );
        store.require_provider_enabled(Backend::Codex).unwrap();
        let error = store
            .require_provider_enabled(Backend::Claude)
            .unwrap_err()
            .to_string();
        assert!(error.contains("Claude is disabled"));
        assert!(error.contains("Settings → Providers"));
        assert!(!store.load().unwrap().build_previews_on_demand);
    }
    #[test]
    fn a_finished_setup_check_cannot_undo_a_later_disable() {
        let (_temporary, repository) = test_repository();
        let store = MutatorSettingsStore::open(&repository).unwrap();
        store.set_provider_enabled(Backend::Claude, false).unwrap();
        let (_, before) = store.provider_choice_snapshot(Backend::Claude).unwrap();
        let other = MutatorSettingsStore::open(&repository).unwrap();
        other.set_provider_enabled(Backend::Claude, true).unwrap();
        other.set_provider_enabled(Backend::Claude, false).unwrap();
        assert!(store
            .finish_provider_setup(Backend::Claude, before)
            .is_err());
        assert!(!store
            .load()
            .unwrap()
            .enabled_providers
            .contains(&Backend::Claude));
        let (_, current) = store.provider_choice_snapshot(Backend::Claude).unwrap();
        store
            .finish_provider_setup(Backend::Claude, current)
            .unwrap();
        other.require_provider_enabled(Backend::Claude).unwrap();
    }

    #[test]
    fn a_git_identity_refusal_names_what_is_missing_and_both_commands() {
        use seeddesk_agent_git::IdentityProblem;
        let missing = |name, email| IdentityProblem::Missing { name, email };
        for (problem, opening) in [
            (
                missing(true, true),
                "Git does not know your name and email address yet. ",
            ),
            (missing(true, false), "Git does not know your name yet. "),
            (
                missing(false, true),
                "Git does not know your email address yet. ",
            ),
            (
                IdentityProblem::Refused {
                    reason: "name consists only of disallowed characters: <>".to_owned(),
                },
                "Git refuses the name and email address set for your commits: \
                 name consists only of disallowed characters: <>. ",
            ),
        ] {
            for (follow_up, ending) in [
                (
                    GitIdentityFollowUp::CheckProviderAgain,
                    ", then check again in Settings → Providers.",
                ),
                (GitIdentityFollowUp::TryAgain, ", then try again."),
            ] {
                let refusal = git_identity_refusal(&problem, follow_up);
                assert!(refusal.starts_with(opening), "{refusal}");
                assert!(refusal.ends_with(ending), "{refusal}");
                for expected in [
                    "Every commit you keep records your name and email address.",
                    "git config --global user.name \"Your Name\"",
                    "git config --global user.email \"you@example.com\"",
                ] {
                    assert!(refusal.contains(expected), "{expected:?}: {refusal}");
                }
            }
        }
    }

    #[test]
    fn setup_checks_only_the_selected_cli_without_a_model_request() {
        let temporary = tempfile::tempdir().unwrap();
        for backend in Backend::ALL {
            let executable = fake_cli(temporary.path(), backend, true);
            let patience = seeddesk_core::clock::patience::observe();
            verify_provider_setup(backend, &executable).unwrap();
            // Local CLIs can exceed 15s, so probes on `BOUNDED_COMMAND` must receive the full setup
            // budget.
            // Reads the deadline immediately via `patience::observe()` without waiting out a CLI.
            let given = patience.given(crate::workspace::BOUNDED_COMMAND);
            assert!(
                !given.is_empty()
                    && given.iter().all(|given| {
                        *given >= SETUP_PROBE_TIMEOUT && *given > Duration::from_secs(15)
                    }),
                "{} setup probes were given {given:?}, not the setup budget",
                backend.label()
            );
            fs::remove_file(executable).unwrap();
        }
    }

    /// With Claude accounts added, the setup check asks the profile a chat
    /// would run on; without them, the CLI retains the inherited provider
    /// directory (the harness gives tests a private one).
    #[test]
    fn claude_setup_asks_the_profile_a_chat_would_run_on() {
        let temporary = tempfile::tempdir().unwrap();
        let store = crate::AccountsStore::at(
            crate::AccountProvider::Claude,
            temporary.path().join(".claude"),
        );
        let executable = temporary.path().join("claude");
        let write_cli = |expected: &str| {
            seeddesk_atomic_file::write(
                &executable,
                format!(
                    "#!/bin/sh\ncase \"$*\" in\n--version) printf '%s\\n' '999.0.0 (Claude Code)';;\n\
                     'auth status') if [ \"${{CLAUDE_CONFIG_DIR-unset}}\" = '{expected}' ]; then printf '%s\\n' '{{\"loggedIn\":true}}'; \
                     else printf '%s\\n' '{{\"loggedIn\":false}}'; fi;;\n*) exit 91;;\nesac\n"
                ),
            )
            .unwrap();
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        };
        let inherited_directory =
            std::env::var("CLAUDE_CONFIG_DIR").unwrap_or_else(|_| "unset".to_owned());
        write_cli(&inherited_directory);
        verify_provider_setup_with_accounts(Backend::Claude, &executable, Some(&store)).unwrap();

        let mut added = store.read().unwrap().accounts.remove(0);
        added.id = "11111111111111111111111111111111".into();
        added.label = "second@example.invalid".into();
        added.identity = Some("second".into());
        store.register(added.clone()).unwrap();
        let profile = store.profile(&added.id).unwrap();
        let error = verify_provider_setup_with_accounts(Backend::Claude, &executable, Some(&store))
            .unwrap_err()
            .to_string();
        assert!(error.contains("not signed in"), "{error}");
        write_cli(profile.to_str().unwrap());
        verify_provider_setup_with_accounts(Backend::Claude, &executable, Some(&store)).unwrap();

        store.toggle(&added.id).unwrap();
        let paused =
            verify_provider_setup_with_accounts(Backend::Claude, &executable, Some(&store))
                .unwrap_err()
                .to_string();
        assert!(
            paused.contains("Settings → Providers → Claude accounts"),
            "{paused}"
        );
    }

    #[test]
    fn gemini_setup_mirrors_default_token_isolates_runtime_and_blocks_xdg_open() {
        let temporary = tempfile::tempdir().unwrap();
        let default_home = temporary.path().join(".gemini");
        let store = crate::AccountsStore::at(crate::AccountProvider::Gemini, default_home.clone());
        let token_path = crate::gemini_default_token_path(&default_home);
        crate::write_gemini_token_file(
            &token_path,
            br#"{"auth_method":"consumer","id_token_email":"setup@example.invalid","token":{"access_token":"setup-access","refresh_token":"setup-refresh"}}"#,
        )
        .unwrap();
        let executable = temporary.path().join("agy");
        let parent_runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
        seeddesk_atomic_file::write(
            &executable,
            format!(
                r#"#!/bin/sh
set -eu
[ -z "${{DISPLAY-}}" ]
[ -z "${{WAYLAND_DISPLAY-}}" ]
[ -z "${{WAYLAND_SOCKET-}}" ]
[ -z "${{DBUS_SESSION_BUS_ADDRESS-}}" ]
[ -z "${{XAUTHORITY-}}" ]
[ "${{AGY_CLI_FORCE_FILE_TOKEN_STORAGE-}}" = "1" ]
[ -n "${{XDG_RUNTIME_DIR-}}" ]
if [ -n "{parent_runtime}" ]; then
    [ "${{XDG_RUNTIME_DIR}}" != "{parent_runtime}" ]
fi
if xdg-open "https://accounts.google.com/o/oauth2/auth?test=1" 2>/dev/null; then
    echo "xdg-open escaped sandbox" >&2
    exit 73
fi
case "$*" in
--version)
    printf '1.5.17\n'
    ;;
'--print /usage --output-format json')
    grep -q 'setup-access' "${{ANTIGRAVITY_APP_DATA_DIR}}/antigravity-oauth-token"
    printf '%s\n' '{{"command":{{"data":{{"groups":[{{"name":"Gemini Models","buckets":[{{"window":"weekly","remaining_fraction":0.95,"reset_time":"2099-01-01T00:00:00Z"}}]}}]}}}}}}'
    ;;
'acp --stdio --dangerously-skip-permissions --disable-telemetry')
    read -r _request
    printf '%s\n' '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1,"authMethods":[{{"id":"oauth-personal"}}],"agentCapabilities":{{"loadSession":true,"sessionCapabilities":{{"resume":{{}}}}}}}}}}'
    ;;
*)
    exit 91
    ;;
esac
"#
            ),
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();

        verify_provider_setup_with_accounts(Backend::Gemini, &executable, Some(&store)).unwrap();
    }

    #[test]
    fn setup_failures_name_the_selected_provider_and_do_not_enable_it() {
        let (temporary, repository) = test_repository();
        let store = MutatorSettingsStore::open(&repository).unwrap();
        for backend in Backend::ALL {
            store.set_provider_enabled(backend, false).unwrap();
            let invalid_path = verify_provider_setup(backend, Path::new("relative-cli"))
                .unwrap_err()
                .to_string();
            assert!(invalid_path.contains(backend.label()));
            assert!(invalid_path.contains("absolute executable path"));
            let absent = temporary.path().join("absent");
            let error = verify_provider_setup(backend, &absent)
                .unwrap_err()
                .to_string();
            assert!(error.contains(backend.label()));
            let executable = fake_cli(temporary.path(), backend, false);
            // Authentication and transport failure are different outcomes.
            // Exercise the setup sequence with exact responses here; the real
            // command and VM checks cover the sandbox/process boundary.
            let version = match backend {
                Backend::Codex => "codex-cli 999.0.0",
                Backend::Claude => "999.0.0 (Claude Code)",
                Backend::Gemini => "1.5.17",
                Backend::Pi => "1.12.0",
            };
            let mut calls = Vec::new();
            let error = verify_provider_setup_with_probe(backend, &executable, |args| {
                calls.push(args.join(" "));
                Ok(probe_output(if args == ["--version"] {
                    version
                } else {
                    "{}"
                }))
            })
            .unwrap_err()
            .to_string();
            assert!(error.contains(backend.label()), "{error}");
            assert!(error.contains(backend.login_command()), "{error}");
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0], "--version");
            assert_eq!(
                calls[1],
                match backend {
                    Backend::Codex => "login status",
                    Backend::Claude => "auth status",
                    Backend::Gemini => "--print /usage --output-format json",
                    Backend::Pi => "--list-models",
                }
            );
            let error = verify_provider_setup_with_probe(backend, &executable, |_| {
                anyhow::bail!("probe deadline expired")
            })
            .unwrap_err();
            let message = format!("{error:#}");
            assert!(message.contains(backend.label()), "{message}");
            assert!(message.contains("Settings → Providers"), "{message}");
            assert!(message.contains("probe deadline expired"), "{message}");
            assert!(!store.load().unwrap().enabled_providers.contains(&backend));
        }
    }

    /// Claude CLI releases before 2.1.277 return cached usage readings indistinguishable from fresh
    /// ones.
    /// Setup must refuse those releases before checking sign-in.
    #[test]
    fn claude_setup_refuses_a_release_too_old_to_read_usage() {
        let temporary = tempfile::tempdir().unwrap();
        let executable = fake_cli(temporary.path(), Backend::Claude, true);
        for (version, accepted) in [
            ("2.1.276 (Claude Code)", false),
            ("2.0.300 (Claude Code)", false),
            ("2.1.277 (Claude Code)", true),
            ("2.1.294 (Claude Code)", true),
        ] {
            let mut calls = Vec::new();
            let checked = verify_provider_setup_with_probe(Backend::Claude, &executable, |args| {
                calls.push(args.join(" "));
                Ok(probe_output(if args == ["--version"] {
                    version
                } else {
                    r#"{"loggedIn":true}"#
                }))
            });
            if accepted {
                checked.unwrap();
                assert_eq!(calls, ["--version", "auth status"]);
            } else {
                let refusal = checked.unwrap_err().to_string();
                let release = version.trim_end_matches(" (Claude Code)");
                assert_eq!(
                    refusal,
                    format!(
                        "The Mutator needs Claude Code 2.1.277 or newer, and this one is {release}. \
                         Update it with claude update, then check again in Settings → Providers."
                    )
                );
                assert_eq!(calls, ["--version"], "{version}");
            }
        }
    }

    #[test]
    fn pi_setup_refuses_a_release_without_what_a_chat_needs() {
        let temporary = tempfile::tempdir().unwrap();
        let executable = fake_cli(temporary.path(), Backend::Pi, true);
        for (version, accepted) in [
            ("0.99.2", false),
            ("pi 1.0.3", false),
            ("1.1.0", true),
            ("1.1.0-beta.1", true),
            ("1.12.0", true),
        ] {
            let mut calls = Vec::new();
            let checked = verify_provider_setup_with_probe(Backend::Pi, &executable, |args| {
                calls.push(args.join(" "));
                Ok(probe_output(if args == ["--version"] {
                    version
                } else {
                    "provider  model\nlocal  one"
                }))
            });
            if accepted {
                checked.unwrap();
                assert_eq!(calls, ["--version", "--list-models"], "{version}");
            } else {
                let refusal = checked.unwrap_err().to_string();
                assert_eq!(
                    refusal,
                    format!(
                        "The Mutator needs Pi 1.1.0 or newer, and this one is {}. Update it with \
                         npm install -g @earendil-works/pi-coding-agent, then check again in \
                         Settings → Providers.",
                        version.trim_start_matches("pi ")
                    )
                );
                assert_eq!(calls, ["--version"], "{version}");
            }
        }
    }

    #[test]
    fn pi_is_asked_only_about_what_a_chat_can_use() {
        let source = tempfile::tempdir().unwrap();
        seeddesk_atomic_file::write(
            source.path().join("auth.json"),
            br#"{"anthropic":{"type":"oauth","access":"a","refresh":"r","expires":1}}"#,
        )
        .unwrap();
        seeddesk_atomic_file::write(
            source.path().join("settings.json"),
            br#"{"packages":["npm:x"],"defaultModel":"m"}"#,
        )
        .unwrap();
        let probe = PiProbeDirectory::prepare_from(source.path()).unwrap();
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "cat \"$PI_CODING_AGENT_DIR/auth.json\" \"$PI_CODING_AGENT_DIR/settings.json\"",
        ]);
        probe.apply(&mut command);
        let output =
            bounded_command_output(&mut command, "read", SETUP_PROBE_TIMEOUT, 1024).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            r#"{}{"defaultModel":"m"}"#
        );

        let no_models = crate::localization::text("setup.pi_no_models");
        let explained = probe.explain(anyhow::anyhow!(no_models)).to_string();
        assert!(explained.starts_with(no_models), "{explained}");
        assert!(explained.contains("anthropic"), "{explained}");
        let other = probe.explain(anyhow::anyhow!("another failure"));
        assert_eq!(other.to_string(), "another failure");
    }

    #[test]
    fn cli_identity_and_authentication_require_explicit_provider_evidence() {
        for backend in Backend::ALL {
            for invalid in [
                "",
                "0.1",
                "codex-cli ",
                " (Claude Code)",
                "codex-cli 1\nwarning",
            ] {
                assert!(!valid_version(backend, invalid));
            }
            for invalid in [b"{}".as_slice(), b"true", b"not JSON"] {
                assert!(!authenticated(backend, invalid, b""));
            }
        }
        assert!(authenticated(
            Backend::Codex,
            b"",
            b"Logged in using ChatGPT\n"
        ));
        assert!(!authenticated(
            Backend::Claude,
            br#"{"loggedIn":false}"#,
            b""
        ));
    }

    #[test]
    fn changing_a_provider_path_disables_only_that_provider_and_fences_old_setup_results() {
        let (temporary, repository) = test_repository();
        let store = MutatorSettingsStore::open(&repository).unwrap();
        store.set_provider_enabled(Backend::Codex, true).unwrap();
        store.set_provider_enabled(Backend::Claude, true).unwrap();
        let (_, before) = store.provider_choice_snapshot(Backend::Codex).unwrap();
        let executable = fake_cli(temporary.path(), Backend::Codex, true);
        store
            .set_provider_path(Backend::Codex, Some(executable.clone()))
            .unwrap();
        assert!(store.finish_provider_setup(Backend::Codex, before).is_err());
        let stored = store.load().unwrap();
        assert_eq!(
            stored.provider_paths.get(&Backend::Codex),
            Some(&executable)
        );
        assert_eq!(stored.enabled_providers, [Backend::Claude].into());
        let defaults = AgentExecutables {
            codex: "/missing-codex".into(),
            claude: "/missing-claude".into(),
            gemini: "/missing-gemini".into(),
            pi: "/missing-pi".into(),
            rediscover: false,
        };
        assert_eq!(defaults.selected(&store).unwrap().codex, executable);
        assert!(store
            .set_provider_path(Backend::Codex, Some("relative".into()))
            .is_err());
        store.set_provider_path(Backend::Codex, None).unwrap();
        assert_eq!(defaults.selected(&store).unwrap().codex, defaults.codex);
    }

    #[test]
    fn disabled_existing_chat_retains_its_model_session_and_transcript() {
        let (_temporary, mut host, chat) = test_hosted_single_chat(916);
        let settings = MutatorSettingsStore::open(&host.session.workspace.canonical_root).unwrap();
        let identity = AgentIdentity::of_chat(chat.agent, &host.session.workspace.identity)
            .unwrap()
            .unwrap();
        let recorded = AgentSession {
            schema: CHAT_SIDECAR_SCHEMA,
            backend: RecordedBackend::Claude,
            id: "retained-exact-session".to_owned(),
        };
        let store = &host.session.ownership.store;
        store
            .write_agent_session(&host.session.workspace.identity, &recorded)
            .unwrap();
        let path = store.log_path(&host.session.workspace.identity);
        let before = fs::read(&path).unwrap();
        settings
            .set_provider_enabled(Backend::Claude, false)
            .unwrap();
        let unavailable = PathBuf::from("/does/not/exist");
        let executables = AgentExecutables {
            codex: unavailable.clone(),
            claude: unavailable.clone(),
            pi: unavailable.clone(),
            gemini: unavailable,
            rediscover: false,
        };
        let error = host
            .session
            .run_agent(identity, &executables, AgentLaunch::Resume(&recorded))
            .unwrap_err();
        assert!(error.to_string().contains("Claude is disabled"));
        assert!(host.session.runner.is_none());
        assert_eq!(fs::read(path).unwrap(), before);
        assert_eq!(
            host.session
                .ownership
                .store
                .read_agent_session(&host.session.workspace.identity)
                .unwrap()
                .unwrap()
                .id,
            recorded.id
        );
        assert_eq!(chat.agent, ChatAgent::chosen(AgentModel::ClaudeOpus));
        settings.set_provider_enabled(Backend::Codex, true).unwrap();
        settings.require_provider_enabled(Backend::Codex).unwrap();
    }
}
