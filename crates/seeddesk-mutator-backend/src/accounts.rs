//! Subscription identities, private sign-ins, and account selection for the
//! providers a person can connect several accounts of: Codex, Claude, and
//! Gemini.
//!
//! Each provider's ordinary state directory remains its default account.
//! Additional profiles live beneath it, so the existing provider-state sandbox
//! binds and masks cover their credentials too. No operation replaces the
//! default account's sign-in. Removing the default account takes it off the
//! list the Mutator chooses from and leaves the CLI signed in.

mod claude_login;
mod claude_session;
#[cfg(test)]
mod claude_tests;
mod codex_login;
mod codex_session;
pub mod gemini_keyring;
mod gemini_login;
mod gemini_session;
mod oauth_login;
mod sign_in_network;
#[cfg(any(test, feature = "test-support"))]
pub mod test_fixtures {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    /// The file a provider double records every limit reset it spent in, one
    /// idempotency key per line, inside the profile the reset was spent on.
    pub const SPENT_LIMIT_RESETS: &str = "spent-limit-resets";

    /// Codex app-server double for account requests; starts every profile with 2 banked resets and
    /// exhausted limits. Only `reset…` modes spend resets into `SPENT_LIMIT_RESETS`; other modes
    /// refuse reset requests so tests cannot spend unrequested resets.
    pub fn fake_account_server(directory: &Path, mode: &str) -> PathBuf {
        let executable = directory.join("codex-fake");
        let code = r#"#!/usr/bin/python3
import json, os, pathlib, sys
home = pathlib.Path(os.environ['CODEX_HOME'])
managed = home.parent.name == 'seeddesk-accounts'
mode = MODE
unsettled = 0
for line in sys.stdin:
    request = json.loads(line)
    if 'id' not in request: continue
    method = request['method']
    if method == 'initialize': result = {}
    elif method == 'account/read':
        # The real app-server installs the credentials a device-code sign-in
        # obtained only after it has announced that the sign-in completed.
        if managed and (unsettled > 0 or mode == 'signed-out'):
            unsettled -= 1
            print(json.dumps({'id': request['id'], 'result': {'account': None}}), flush=True)
            # It announces the credentials once it installed them; this
            # one installs them over several announcements.
            if mode == 'unsettled':
                print(json.dumps({'method': 'account/updated', 'params': {}}), flush=True)
            continue
        if managed and mode == 'api-key':
            print(json.dumps({'id': request['id'], 'result': {'account': {'type': 'apiKey'}}}), flush=True)
            continue
        if not managed and mode == 'gated-default':
            # A FIFO the test writes to once it saw the sign-in proceed.
            (home / 'release-default').read_bytes()
        if not managed and mode == 'default-error':
            print(json.dumps({'id': request['id'], 'error': {'code': -32000, 'message': 'The ordinary Codex login cannot be read'}}), flush=True)
            continue
        email = ('other' if managed and mode != 'duplicate' else 'default') + '@example.invalid'
        if mode == 'plus-address': email = ('main+tag' if managed else 'main') + '@example.invalid'
        result = {'account': {'type': 'chatgpt', 'email': email}}
    elif method == 'account/rateLimitResetCredit/consume':
        assert mode.startswith('reset'), 'this test never asked to spend a limit reset'
        assert list(request['params']) == ['idempotencyKey'], request['params']
        key = request['params']['idempotencyKey']
        spent = home / 'spent-limit-resets'
        keys = spent.read_text().split() if spent.exists() else []
        if key in keys: result = {'outcome': 'alreadyRedeemed'}
        elif mode == 'reset-nothing': result = {'outcome': 'nothingToReset'}
        elif len(keys) >= 2: result = {'outcome': 'noCredit'}
        else:
            with spent.open('a') as record: record.write(key + '\n')
            # The reset was spent, and its answer never reaches the client.
            if mode == 'reset-unanswered': sys.exit(0)
            result = {'outcome': 'reset'}
    elif method == 'account/rateLimits/read' and mode.startswith('reset'):
        spent = home / 'spent-limit-resets'
        spent = len(spent.read_text().split()) if spent.exists() else 0
        used = 0 if spent else 100
        result = {
            'rateLimits': {'primary': {'usedPercent': used, 'windowDurationMins': 300}, 'secondary': {'usedPercent': used, 'windowDurationMins': 10080}},
            'rateLimitResetCredits': {'availableCount': 2 - spent, 'credits': []},
        }
    elif method == 'account/rateLimits/read':
        if managed and mode == 'usage-error':
            print(json.dumps({'id': request['id'], 'error': {'code': -32000, 'message': 'Usage is temporarily unavailable'}}), flush=True)
            continue
        result = {'rateLimits': {'primary': {'usedPercent': 100, 'windowDurationMins': 300}, 'secondary': {'usedPercent': 95, 'windowDurationMins': 10080}}}
        if managed and mode == 'no-windows': result = {'rateLimits': {'primary': None, 'secondary': None}}
    elif method == 'model/list':
        assert request['params']['includeHidden'] is True
        result = {'data': [{'model': 'gpt-6-sol', 'availableAccessPrograms': {'cyber': ['daybreakBlue'] if managed else ['standard']}}], 'nextCursor': None}
    elif method == 'account/login/start':
        assert managed and request['params']['type'] == 'chatgptDeviceCode'
        assert 'cli_auth_credentials_store="file"' in sys.argv
        staged = home / 'auth.json.partial'
        staged.write_text(json.dumps({'tokens': {'account_id': 'default' if mode == 'duplicate' else 'other'}}))
        staged.replace(home / 'auth.json')
        if mode == 'unsettled': unsettled = 4
        result = {'verificationUrl': 'https://auth.openai.com/codex/device', 'userCode': 'TEST-CODE', 'loginId': 'test-login'}
        if mode == 'moved-page': result['verificationUrl'] = 'https://auth.example.invalid/device?session=private'
    elif method == 'account/logout':
        assert managed
        (home / 'auth.json').unlink(missing_ok=True)
        result = {}
    else: raise Exception('account setup must never start a model: ' + method)
    print(json.dumps({'id': request['id'], 'result': result}), flush=True)
    if method == 'account/login/start' and mode != 'wait':
        completed = {'loginId': 'test-login', 'success': True}
        if mode == 'refused': completed = {'loginId': 'test-login', 'success': False, 'error': 'that sign-in code has expired'}
        print(json.dumps({'method': 'account/login/completed', 'params': completed}), flush=True)
"#.replace("MODE", &serde_json::to_string(mode).unwrap());
        seeddesk_atomic_file::write(&executable, code).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        executable
    }
}

#[cfg(test)]
pub(crate) mod tests;
#[cfg(all(not(test), feature = "test-support"))]
pub mod tests {
    pub use super::test_fixtures::{fake_account_server, SPENT_LIMIT_RESETS};
}

pub use claude_login::*;
pub use claude_session::*;
pub use codex_login::*;
pub use codex_session::*;
pub use gemini_keyring::*;
pub use gemini_login::*;
pub use gemini_session::*;

use crate::{
    agent_home_directory, claude_configuration_directory, now_unix_ms, sanitize_usage_text,
    AgentModel, Backend,
};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::lock_diagnostics::{
    publish_lock_context, CrossProcessLockPurpose, HeldFlock, LockAttempt, LockMode, LockProvenance,
};
use seeddesk_workflow::provider_usage::UsageWindow;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

pub use seeddesk_workflow::agent_models::SecurityOffering;
pub use seeddesk_workflow::provider_accounts::{
    read_private_json, ProviderAccount, ProviderAccounts, SecurityAccess, DEFAULT_ACCOUNT,
    MAX_PROVIDER_ACCOUNTS,
};
use seeddesk_workflow::provider_accounts::{valid_account_id, MAX_ACCOUNTS_BYTES};
/// How long a name given to an account may be. The name stands in a sidebar
/// row beside the share still available and the reset count, so it is bounded
/// well below the address it stands in for.
pub const MAX_ACCOUNT_NAME_CHARACTERS: usize = 40;
pub const CLAUDE_USAGE_READ_LOCK_NAME: &str = "usage-read.lock";
pub const GEMINI_USAGE_READ_LOCK_NAME: &str = "gemini-usage-read.lock";
pub const GEMINI_KEYRING_LOCK_NAME: &str = "gemini-keyring.lock";
pub const CODEX_FILE_CREDENTIALS: [&str; 2] = ["-c", "cli_auth_credentials_store=\"file\""];
/// The program SeedTerm starts for **Open in CLI**, which sets the
/// environment naming one account and then starts the provider's CLI.
const ENVIRONMENT_PROGRAM: &str = "/usr/bin/env";

/// Presentation facts derived from the same discovery that admits a chat.
/// Layout and wording belong to the frontend; eligibility lives in workflow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecurityAccountStatus {
    pub offering: SecurityOffering,
    pub access: SecurityAccess,
    pub checked_unix_ms: Option<u64>,
    pub models: Vec<String>,
    pub error: Option<String>,
}

pub fn security_account_status(
    provider: AccountProvider,
    account: &ProviderAccount,
    now: u64,
) -> Option<SecurityAccountStatus> {
    let offering = SecurityOffering::of_backend(provider.backend().repair_backend())?;
    // Only Blue is read from the account; Mythos is the person's mark.
    let reading = account
        .model_access
        .as_ref()
        .filter(|_| offering == SecurityOffering::DaybreakBlue);
    Some(SecurityAccountStatus {
        offering,
        access: account.security_access(offering, now),
        checked_unix_ms: reading.map(|reading| reading.read_unix_ms),
        models: reading
            .map(|reading| reading.blue_models().map(str::to_owned).collect())
            .unwrap_or_default(),
        error: reading.and_then(|reading| reading.error.clone()),
    })
}

/// Resolve an offering to a durable concrete model, without considering
/// quota or changing existing chats when a better model appears later.
pub fn best_security_model(accounts: &ProviderAccounts, now: u64) -> Option<AgentModel> {
    accounts
        .best_security_model(now)
        .and_then(AgentModel::from_repair_model)
}

/// The security models new work may be started on: of each offering the
/// strongest one an enabled account has access to. With none that has, there
/// is none, so a catalog entry alone never offers one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SecurityOffer {
    pub blue: Option<AgentModel>,
    pub mythos: Option<AgentModel>,
}

impl SecurityOffer {
    /// Host-side discovery from the shared snapshots; no provider is polled.
    /// Drawing code uses the frontend's observed account snapshots instead.
    pub fn current(now: u64) -> Self {
        let best = |provider| {
            let accounts = AccountsStore::discover(provider).ok()?.read().ok()?;
            best_security_model(&accounts, now)
        };
        Self {
            blue: best(AccountProvider::Codex),
            mythos: best(AccountProvider::Claude),
        }
    }

    pub fn models(self) -> impl Iterator<Item = AgentModel> {
        [self.blue, self.mythos].into_iter().flatten()
    }

    pub fn admits(self, model: AgentModel) -> bool {
        !model.is_security_model() || self.models().any(|offered| offered == model)
    }
}

/// Recheck account eligibility before a tool creates a chat on a security
/// model. The provider launch repeats this check when it binds the concrete
/// account.
pub fn require_security_model_access(model: AgentModel, now: u64) -> Result<()> {
    let Some(offering) = model.security_offering() else {
        return Ok(());
    };
    let provider = model
        .backend()
        .and_then(AccountProvider::of)
        .context("This model's provider has no accounts to check")?;
    let accounts = AccountsStore::discover(provider)?.read()?;
    if accounts
        .accounts
        .iter()
        .any(|account| account.enabled && account.admits_model(model, now))
    {
        return Ok(());
    }
    match offering {
        SecurityOffering::DaybreakBlue => bail!(
            "No enabled Codex account has confirmed Daybreak Blue access to {}. Refresh the accounts in Settings and try again.",
            model.id()
        ),
        SecurityOffering::Mythos => bail!(
            "No enabled Claude account is marked as having Mythos. Mark one in Settings and try again."
        ),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AccountProvider {
    Codex,
    Claude,
    Gemini,
}

impl AccountProvider {
    pub const ALL: [Self; 3] = [Self::Codex, Self::Claude, Self::Gemini];

    pub const fn backend(self) -> Backend {
        match self {
            Self::Codex => Backend::Codex,
            Self::Claude => Backend::Claude,
            Self::Gemini => Backend::Gemini,
        }
    }

    pub const fn usage_provider(self) -> seeddesk_workflow::provider_usage::UsageProvider {
        use seeddesk_workflow::provider_usage::UsageProvider;
        match self {
            Self::Codex => UsageProvider::Codex,
            Self::Claude => UsageProvider::Claude,
            Self::Gemini => UsageProvider::Gemini,
        }
    }

    pub const fn of(backend: Backend) -> Option<Self> {
        match backend {
            Backend::Codex => Some(Self::Codex),
            Backend::Claude => Some(Self::Claude),
            Backend::Gemini => Some(Self::Gemini),
            Backend::Pi => None,
        }
    }

    pub fn label(self) -> &'static str {
        self.backend().label()
    }

    pub fn diagnostic_name(self) -> &'static str {
        self.backend().diagnostic_name()
    }

    /// Whether Settings grays out Add when any account is listed. Codex returns true because
    /// OpenAI's terms prohibit rotating accounts; this governs only that UI control and its label.
    pub const fn connects_one_account(self) -> bool {
        matches!(self, Self::Codex)
    }

    fn default_home(self) -> Result<PathBuf> {
        // Isolate tests from the user's real provider state so test observations and recorded usage
        // waits cannot mark real accounts exhausted for live chats.
        if cfg!(any(test, feature = "test-support")) {
            return Ok(std::env::temp_dir()
                .join(format!("seeddesk-mutator-test-{}", std::process::id()))
                .join(self.diagnostic_name()));
        }
        match self {
            Self::Codex => codex_home_directory(),
            Self::Claude => claude_configuration_directory(),
            Self::Gemini => gemini_home_directory(),
        }
    }
}

impl From<AgentModel> for seeddesk_workflow::merge_manager_protocol::RepairModel {
    fn from(model: AgentModel) -> Self {
        model.repair_model()
    }
}

#[derive(Clone, Debug)]
pub struct AccountsStore {
    pub provider: AccountProvider,
    pub default_home: PathBuf,
    /// Claude CLI without CLAUDE_CONFIG_DIR writes its account record beside its state dir, not
    /// inside it.
    pub default_account_record: PathBuf,
    directory: PathBuf,
}

/// One state of a stored sign-in file. Holds nothing the file says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SignInStamp {
    file: (u64, u64, u64),
    modified: (i64, i64),
    changed: (i64, i64),
}

pub fn codex_home_directory() -> Result<PathBuf> {
    let path = match std::env::var_os("CODEX_HOME") {
        Some(path) => PathBuf::from(path),
        None => agent_home_directory()?.join(".codex"),
    };
    ensure!(
        path.is_absolute(),
        "Codex's state directory must be absolute"
    );
    Ok(path)
}

impl AccountsStore {
    pub fn discover(provider: AccountProvider) -> Result<Self> {
        let mut store = Self::at(provider, provider.default_home()?);
        if provider == AccountProvider::Claude && std::env::var_os("CLAUDE_CONFIG_DIR").is_some() {
            store.default_account_record = store.default_home.join(".claude.json");
        }
        Ok(store)
    }

    pub fn at(provider: AccountProvider, default_home: PathBuf) -> Self {
        Self {
            provider,
            directory: default_home.join("seeddesk-accounts"),
            default_account_record: default_home
                .parent()
                .unwrap_or(&default_home)
                .join(".claude.json"),
            default_home,
        }
    }

    fn label(&self) -> &'static str {
        self.provider.label()
    }

    /// What tells a watcher that the account list or the CLI's own login changed. The login file is
    /// here because a person signs in again in a terminal, which touches nothing else.
    pub fn observed_paths(&self) -> Vec<PathBuf> {
        let mut paths = vec![
            self.directory.join("accounts.json"),
            self.sign_in_file(&self.default_home),
        ];
        if self.provider == AccountProvider::Claude {
            paths.push(self.default_account_record.clone());
        }
        paths
    }

    /// Where the provider CLI keeps the sign-in of the profile at `home`, whether or not there is
    /// one now.
    fn sign_in_file(&self, home: &Path) -> PathBuf {
        match self.provider {
            AccountProvider::Codex => home.join("auth.json"),
            AccountProvider::Claude => home.join(".credentials.json"),
            AccountProvider::Gemini if home == self.default_home => gemini_default_token_path(home),
            AccountProvider::Gemini => gemini_profile_token_path(home),
        }
    }

    /// Identifies the stored sign-in of one account as it stands now; none while it has none. Any
    /// replacement or rewrite of the file makes another value.
    pub(crate) fn sign_in_stamp(&self, id: &str) -> Option<SignInStamp> {
        let metadata = fs::metadata(self.sign_in_file(&self.profile(id).ok()?)).ok()?;
        Some(SignInStamp {
            file: (metadata.dev(), metadata.ino(), metadata.size()),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }

    pub fn profile(&self, id: &str) -> Result<PathBuf> {
        ensure!(
            valid_account_id(id),
            "The {} account identity is invalid",
            self.label()
        );
        Ok(if id == DEFAULT_ACCOUNT {
            self.default_home.clone()
        } else {
            self.directory.join(id)
        })
    }

    pub fn is_configured(&self) -> bool {
        self.directory.join("accounts.json").exists()
    }

    pub fn read(&self) -> Result<ProviderAccounts> {
        let mut accounts: ProviderAccounts =
            read_private_json(&self.directory.join("accounts.json"))?
                .unwrap_or_else(|| ProviderAccounts::new(self.provider.label()));
        accounts.validate(self.label())?;
        for account in &mut accounts.accounts {
            ensure!(
                account.failures.len() <= AgentModel::DURABLE.len(),
                "The saved {} account entry is too large",
                self.label()
            );
            account.label = sanitize_usage_text(&account.label);
            account.name = account
                .name
                .as_deref()
                .map(sanitize_account_name)
                .filter(|name| !name.is_empty());
        }
        Ok(accounts)
    }

    fn lock(&self) -> Result<HeldFlock> {
        // Wait instead of failing on contention: the usage poller acquires this lock on its own
        // schedule, and refusing on overlap broke sign-ins, pauses, and exhausted-account
        // recording.
        self.wait_for_lock(
            "settings.lock",
            CrossProcessLockPurpose::MutatorSettingsWrite,
        )
        .with_context(|| format!("lock the {} account settings", self.label()))
    }

    /// Serialize Claude usage reads across all windows; each probe spawns a full Claude Code CLI,
    /// so overlapping reads would stack CLI processes.
    pub fn claude_usage_read_lock(&self) -> Result<HeldFlock> {
        self.wait_for_lock(
            CLAUDE_USAGE_READ_LOCK_NAME,
            CrossProcessLockPurpose::ClaudeUsageRead,
        )
        .context("wait for the turn to read Claude usage")
    }

    /// Wait for this user's turn to read a Gemini account's usage so no two
    /// `agy` usage probes overlap across windows.
    pub fn gemini_usage_read_lock(&self) -> Result<HeldFlock> {
        self.wait_for_lock(
            GEMINI_USAGE_READ_LOCK_NAME,
            CrossProcessLockPurpose::GeminiUsageRead,
        )
        .context("wait for the turn to read Gemini usage")
    }

    /// Cross-process lock for Gemini keyring access: works around a gnome-keyring-daemon 46.1 race
    /// in
    /// plain_negotiate/gkd_secret_service_get_pkcs11_session that crashes the daemon and locks all
    /// keyrings.
    pub fn gemini_keyring_lock(&self) -> Result<HeldFlock> {
        self.wait_for_lock(
            GEMINI_KEYRING_LOCK_NAME,
            CrossProcessLockPurpose::GeminiKeyringAccess,
        )
        .context("wait for the turn to use the login keyring")
    }

    /// Wait for the lock `name` in the account directory and hold it. Its
    /// holder is waited for rather than refused; the first contention is
    /// still reported, so the journal keeps who was holding it.
    fn wait_for_lock(&self, name: &str, purpose: CrossProcessLockPurpose) -> Result<HeldFlock> {
        fs::create_dir_all(&self.directory)
            .with_context(|| format!("Create the {} account directory", self.label()))?;
        crate::require_owned_real_directory(
            &self.directory,
            &format!("{} accounts", self.label()),
        )?;
        fs::set_permissions(&self.directory, fs::Permissions::from_mode(0o700))?;
        let path = self.directory.join(name);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.nlink() == 1,
            "The {} lock {name} is not a private owned regular file",
            self.label()
        );
        let mut contention_reported = false;
        loop {
            // A held lock unlocks when it is dropped, so an unrelated thread
            // forking while it is held never carries it on.
            match HeldFlock::acquire(file, LockMode::Exclusive, !contention_reported, purpose)? {
                Ok(guard) => {
                    publish_lock_context(
                        guard.file(),
                        purpose,
                        LockMode::Exclusive,
                        LockProvenance::ExclusiveAcquisition,
                    )?;
                    return Ok(guard);
                }
                Err((returned, LockAttempt::Contended)) => {
                    crate::report_lock_contention(&path, purpose);
                    contention_reported = true;
                    file = returned;
                }
                Err((returned, _)) => file = returned,
            }
        }
    }

    fn update<T>(&self, change: impl FnOnce(&mut ProviderAccounts) -> Result<T>) -> Result<T> {
        let _lock = self.lock()?;
        let mut accounts = self.read()?;
        let before = accounts.clone();
        let changed = change(&mut accounts)?;
        if accounts == before {
            return Ok(changed);
        }
        let bytes = serde_json::to_vec(&accounts)?;
        ensure!(
            bytes.len() as u64 <= MAX_ACCOUNTS_BYTES,
            "The {} account list is too large",
            self.label()
        );
        let temporary = self
            .directory
            .join(format!("accounts-{}.tmp", uuid::Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)?;
        let result = (|| -> Result<()> {
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(&temporary, self.directory.join("accounts.json"))?;
            crate::sync_directory(
                &self.directory,
                &format!("{} account settings", self.label()),
            )?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result?;
        Ok(changed)
    }

    fn update_account(&self, id: &str, change: impl FnOnce(&mut ProviderAccount)) -> Result<()> {
        let label = self.label();
        self.update(|accounts| {
            let account = accounts
                .accounts
                .iter_mut()
                .find(|account| account.id == id)
                .with_context(|| format!("That {label} account is no longer present"))?;
            change(account);
            Ok(())
        })
    }

    pub fn toggle(&self, id: &str) -> Result<()> {
        self.update_account(id, |account| account.enabled = !account.enabled)
    }

    /// Move an account earlier or later in the list (no-op at bounds). List order controls both
    /// usage-panel order and selection order among equal-priority accounts for new chats.
    pub fn move_account(&self, id: &str, earlier: bool) -> Result<()> {
        let label = self.label();
        self.update(|accounts| {
            let index = accounts
                .accounts
                .iter()
                .position(|account| account.id == id)
                .with_context(|| format!("That {label} account is no longer present"))?;
            let neighbour = if earlier {
                index.checked_sub(1)
            } else {
                Some(index + 1).filter(|next| *next < accounts.accounts.len())
            };
            if let Some(neighbour) = neighbour {
                accounts.accounts.swap(index, neighbour);
            }
            Ok(())
        })
    }

    /// Give one account priority, or take it away again. Several accounts
    /// may have it at once; it decides only which account a new chat starts
    /// on, never moves a chat already running.
    pub fn toggle_priority(&self, id: &str) -> Result<()> {
        self.update_account(id, |account| account.priority = !account.priority)
    }

    pub fn toggle_mythos(&self, id: &str) -> Result<()> {
        ensure!(
            self.provider == AccountProvider::Claude,
            "Only a Claude account can have Mythos"
        );
        self.update_account(id, |account| account.mythos = !account.mythos)
    }

    /// Set or clear an account's display name (falling back to its address when cleared).
    /// User-chosen names are preserved across usage reads, which only refresh the address and
    /// meters.
    pub fn rename(&self, id: &str, name: &str) -> Result<()> {
        let name = sanitize_account_name(name);
        self.update_account(id, |account| {
            account.name = (!name.is_empty()).then(|| name.clone());
        })
    }

    pub fn register(&self, account: ProviderAccount) -> Result<()> {
        let label = self.label();
        self.update(|accounts| {
            ensure!(
                accounts.accounts.len() < MAX_PROVIDER_ACCOUNTS,
                "The {label} account list is full"
            );
            ensure!(
                !accounts.accounts.iter().any(|entry| entry.id == account.id
                    || (entry.identity.is_some()
                        && entry.label.eq_ignore_ascii_case(&account.label))
                    || account
                        .identity
                        .as_ref()
                        .is_some_and(|id| entry.identity.as_ref() == Some(id))),
                "This {label} account is already connected"
            );
            accounts.accounts.push(account);
            Ok(())
        })
    }

    /// Delete an added profile (only symlinks for Claude shared dirs) before removing the list
    /// entry under lock so failed deletions remain retryable; removing the default account only
    /// unlists it without altering CLI state. Running chats fail over on next start.
    pub fn remove(&self, id: &str) -> Result<()> {
        let label = self.label();
        let home = (id != DEFAULT_ACCOUNT)
            .then(|| self.profile(id))
            .transpose()?;
        self.update(|accounts| {
            let index = accounts
                .accounts
                .iter()
                .position(|account| account.id == id)
                .with_context(|| format!("That {label} account is no longer present"))?;
            let Some(home) = &home else {
                accounts.accounts.remove(index);
                return Ok(());
            };
            match fs::remove_dir_all(home) {
                Ok(()) => {}
                // An earlier removal deleted the profile and then could not
                // write the list.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("Delete the {label} account's stored sign-in"))
                }
            }
            crate::sync_directory(&self.directory, &format!("{label} accounts"))?;
            accounts.accounts.remove(index);
            Ok(())
        })
    }

    /// Switch an added account to the CLI login (when it matches), deleting the added profile and
    /// carrying over priority/settings/position to the CLI entry. Chats bound to the old account
    /// fail over on next start.
    pub fn use_cli_login(&self, id: &str, reading: AccountReading) -> Result<()> {
        ensure!(
            id != DEFAULT_ACCOUNT,
            "The CLI login already is the CLI's own sign-in"
        );
        let label = self.label();
        let home = self.profile(id)?;
        self.update(|accounts| {
            let index = accounts
                .accounts
                .iter()
                .position(|account| account.id == id)
                .with_context(|| format!("That {label} account is no longer present"))?;
            cli_login_matches(&accounts.accounts[index], &reading)?;
            match fs::remove_dir_all(&home) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("Delete the {label} account's stored sign-in"))
                }
            }
            crate::sync_directory(&self.directory, &format!("{label} accounts"))?;
            let replaced = accounts.accounts.remove(index);
            match accounts
                .accounts
                .iter_mut()
                .find(|account| account.id == DEFAULT_ACCOUNT)
            {
                Some(cli) => {
                    cli.record(reading);
                    cli.enabled = true;
                    cli.priority |= replaced.priority;
                    cli.signed_out = None;
                    cli.model_refusals.clear();
                }
                None => {
                    let mut cli = ProviderAccount {
                        name: replaced.name,
                        enabled: replaced.enabled,
                        priority: replaced.priority,
                        ..ProviderAccount::default_account(label)
                    };
                    cli.record(reading);
                    accounts.accounts.insert(index, cli);
                }
            }
            Ok(())
        })
    }

    pub fn record_reading(&self, id: &str, reading: Result<AccountReading>) -> Result<()> {
        self.update_account(id, |account| match reading {
            Ok(reading) => account.record(reading),
            Err(error) => {
                let detail = sanitize_usage_text(&error.to_string());
                if let Some(access) = &mut account.model_access {
                    access.error = Some(detail.clone());
                }
                account.usage.record_failure(detail, now_unix_ms());
            }
        })
    }

    /// Store the refusal before publishing the wait. A replacement host
    /// must not send the same turn to the login that just refused it.
    pub fn note_model_refusal(
        &self,
        selected: &ProviderAccount,
        model: AgentModel,
        observed: u64,
    ) -> Result<()> {
        self.update(|accounts| {
            if let Some(account) = accounts.accounts.iter_mut().find(|a| a.id == selected.id) {
                // A delayed failure from a replaced login says nothing about its successor.
                if selected.identity.is_some() && selected.identity != account.identity {
                    return Ok(());
                }
                let recorded = account
                    .model_refusals
                    .entry(model.context_key().to_owned())
                    .or_default();
                *recorded = (*recorded).max(observed);
            }
            Ok(())
        })
    }

    pub fn note_exhausted(&self, id: &str, model: AgentModel, observed: u64) -> Result<()> {
        self.update(|accounts| {
            if let Some(account) = accounts
                .accounts
                .iter_mut()
                .find(|account| account.id == id)
            {
                let recorded = account.failures.entry(model.id().to_owned()).or_default();
                *recorded = (*recorded).max(observed);
            }
            Ok(())
        })
    }

    /// Record that a chat on account `id` found its stored sign-in refused at
    /// `observed`, which keeps every chat off it until the sign-in is shown
    /// to work again.
    pub fn note_signed_out(&self, id: &str, observed: u64) -> Result<()> {
        self.update(|accounts| {
            if let Some(account) = accounts
                .accounts
                .iter_mut()
                .find(|account| account.id == id)
            {
                account.signed_out = Some(account.signed_out.unwrap_or_default().max(observed));
            }
            Ok(())
        })
    }

    /// Record what one wait says about the account a chat ran on: a broken
    /// sign-in keeps every model off it, an exhausted window only `model`.
    pub fn note_wait(&self, id: &str, wait: crate::UsageLimitWait) -> Result<()> {
        match wait.window {
            // The refusing client already recorded this for its exact login.
            crate::UsageLimitWindowKind::ModelAccess => Ok(()),
            crate::UsageLimitWindowKind::Credential => {
                self.note_signed_out(id, wait.observed_unix_ms)
            }
            _ => self.note_exhausted(id, wait.model, wait.observed_unix_ms),
        }
    }

    /// Create the private profile an account being added signs in in, for
    /// its provider's CLI to store the new sign-in in. A full list is
    /// refused, because the profile is for an account that is not listed yet.
    pub fn prepare_profile(&self) -> Result<(String, PathBuf)> {
        let _lock = self.lock()?;
        ensure!(
            self.read()?.accounts.len() < MAX_PROVIDER_ACCOUNTS,
            "The {} account list is full",
            self.label()
        );
        let id = uuid::Uuid::new_v4().simple().to_string();
        let home = self.profile(&id)?;
        fs::create_dir(&home)?;
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
        let prepared = match self.provider {
            AccountProvider::Codex => self.prepare_codex_profile(&home),
            AccountProvider::Claude => self.prepare_claude_profile(&home),
            AccountProvider::Gemini => self.prepare_gemini_profile(&home),
        };
        if let Err(error) = prepared {
            let _ = fs::remove_dir_all(&home);
            return Err(error);
        }
        Ok((id, home))
    }

    fn prepare_codex_profile(&self, home: &Path) -> Result<()> {
        // These are shared user configuration and installed capabilities;
        // credentials and session indexes remain private to the new account.
        for name in ["config.toml", "skills", "plugins", "AGENTS.md"] {
            let source = self.default_home.join(name);
            if source.exists() {
                if name == "config.toml" {
                    fs::copy(source, home.join(name))?;
                } else {
                    std::os::unix::fs::symlink(source, home.join(name))?;
                }
            }
        }
        Ok(())
    }

    /// Copy settings.json and symlink instructions, extensions, and session dirs (enabling
    /// cross-account session resume). Keep credentials, .claude.json (created by CLI on first run),
    /// caches, shell snapshots, and the process registry private.
    fn prepare_claude_profile(&self, home: &Path) -> Result<()> {
        for name in [
            "settings.json",
            "CLAUDE.md",
            "plugins",
            "skills",
            "agents",
            "commands",
        ] {
            let source = self.default_home.join(name);
            if fs::symlink_metadata(&source).is_err() {
                continue;
            }
            if name == "settings.json" {
                fs::copy(&source, home.join(name))
                    .with_context(|| format!("copy the Claude {name}"))?;
            } else {
                std::os::unix::fs::symlink(&source, home.join(name))
                    .with_context(|| format!("share the Claude {name}"))?;
            }
        }
        for name in CLAUDE_SHARED_SESSION_DIRECTORIES {
            let source = self.default_home.join(name);
            // Pre-create missing target dirs so broken symlinks don't stop Claude CLI from creating
            // them.
            if fs::symlink_metadata(&source).is_err() {
                fs::create_dir_all(&source)
                    .with_context(|| format!("create the shared Claude {name} directory"))?;
                fs::set_permissions(&source, fs::Permissions::from_mode(0o700))?;
            }
            std::os::unix::fs::symlink(&source, home.join(name))
                .with_context(|| format!("share the Claude {name} directory"))?;
        }
        Ok(())
    }

    /// Lay out one isolated Gemini (`agy`) profile directory. Credentials and
    /// conversations stay strictly private inside this profile while shared
    /// user rules and skills are linked read-only when present.
    fn prepare_gemini_profile(&self, home: &Path) -> Result<()> {
        let gemini_dir = gemini_profile_state_dir(home);
        let app_data = gemini_profile_app_data_dir(home);
        let config_dir = gemini_dir.join("config");
        let xdg_config = home.join(".config");
        for directory in [&gemini_dir, &app_data, &config_dir, &xdg_config] {
            fs::create_dir_all(directory)?;
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
        }
        for relative in ["skills", "config/skills"] {
            let source = self.default_home.join(relative);
            if fs::symlink_metadata(&source).is_err() {
                continue;
            }
            let destination = gemini_dir.join(relative);
            if fs::symlink_metadata(&destination).is_err() {
                std::os::unix::fs::symlink(&source, &destination)
                    .with_context(|| format!("share the Gemini {relative}"))?;
            }
        }
        Ok(())
    }
}

/// The per-conversation directories a Claude profile shares with the default
/// home, so a session one account recorded resumes under another.
pub const CLAUDE_SHARED_SESSION_DIRECTORIES: [&str; 5] =
    ["projects", "file-history", "session-env", "tasks", "todos"];

pub struct AccountReading {
    /// When this probe began, before its authenticated request.
    pub probe_unix_ms: u64,
    pub label: String,
    pub identity: Option<String>,
    pub windows: Vec<UsageWindow>,
    pub limit_resets_available: Option<u64>,
    pub credits_balance: Option<String>,
    pub codex_capacity: Option<seeddesk_workflow::provider_usage::CodexCapacity>,
    pub model_access: Option<seeddesk_workflow::provider_accounts::ModelAccess>,
}

pub trait RecordAccountReading {
    fn record(&mut self, reading: AccountReading);
}

impl RecordAccountReading for ProviderAccount {
    fn record(&mut self, reading: AccountReading) {
        let observed = reading.probe_unix_ms;
        // Only an unavailable-to-available transition proves credit recovery; repeated positive
        // flags would loop on refused turns.
        let no_credits_read = self
            .usage
            .codex_capacity
            .as_ref()
            .and_then(|facts| facts.credits.as_ref())
            .filter(|credits| !credits.usable() && self.usage.failure.is_none())
            .and(self.usage.read_unix_ms);
        let credits_returned = reading
            .codex_capacity
            .as_ref()
            .and_then(|facts| facts.credits.as_ref())
            .is_some_and(|credits| credits.usable());
        if let Some(read) = no_credits_read.filter(|read| credits_returned && *read < observed) {
            self.failures.retain(|_, failed| *failed >= read);
        }
        // Repeated readings of the same list (even a positive one) must
        // not continually send a refused turn back to the same account.
        if self.identity.is_some() && self.identity != reading.identity {
            self.model_refusals.clear();
        } else if let Some(access) = reading.model_access.as_ref().filter(|a| a.error.is_none()) {
            self.model_refusals.retain(|key, refused| {
                let Some(model) = AgentModel::DURABLE
                    .into_iter()
                    .find(|m| m.context_key() == key)
                else {
                    return true;
                };
                access.read_unix_ms <= *refused
                    || !access.lists(model.id(), model.codex_access_program())
                    || self.model_access.as_ref().is_none_or(|previous| {
                        previous.models.is_empty()
                            || previous.lists(model.id(), model.codex_access_program())
                    })
            });
        }
        if let Some(mut access) = reading.model_access {
            if access.error.is_some() && self.identity == reading.identity {
                if let Some(previous) = &self.model_access {
                    access.models = previous.models.clone();
                    access.read_unix_ms = previous.read_unix_ms;
                }
            }
            self.model_access = Some(access);
        } else if self.identity != reading.identity {
            self.model_access = None;
        }
        // The mark was given to the account that was signed in then.
        if self.identity.is_some() && self.identity != reading.identity {
            self.mythos = false;
        }
        self.label = reading.label;
        self.identity = reading.identity;
        self.limit_resets_available = reading.limit_resets_available;
        self.credits_balance = reading.credits_balance;
        self.usage.record_reading(reading.windows, observed);
        self.usage.codex_capacity = reading.codex_capacity;
        // A reading made with the stored sign-in after a chat found it
        // refused is the proof it works again.
        if self.signed_out.is_some_and(|refused| observed > refused) {
            self.signed_out = None;
        }
    }
}

/// Refuse `reading` of the CLI's login for `listed` unless it is the same
/// account, recognised as a sign-in again recognises it: by its identity, or
/// by its address while the listed account has none recorded.
pub fn cli_login_matches(listed: &ProviderAccount, reading: &AccountReading) -> Result<()> {
    let same = match &listed.identity {
        Some(_) => listed.identity == reading.identity,
        None => listed.label.eq_ignore_ascii_case(&reading.label),
    };
    let name = listed.display_name();
    ensure!(
        same,
        "The Codex CLI is signed in as {}, not {name}. Run codex login in a terminal, sign in as {name}, then press Use CLI login again.",
        reading.label
    );
    Ok(())
}

pub fn sanitize_account_name(name: &str) -> String {
    sanitize_usage_text(name)
        .chars()
        .take(MAX_ACCOUNT_NAME_CHARACTERS)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// How much of a failed sign-in's reason is kept. It is longer than other
/// provider text, because a reason such as an unrecognised sign-in page names
/// both the page offered and the pages expected; the panel wraps it.
pub const MAX_SIGN_IN_FAILURE_CHARACTERS: usize = 400;

pub fn sanitize_sign_in_failure(text: &str) -> String {
    crate::sanitize_bounded_text(text, MAX_SIGN_IN_FAILURE_CHARACTERS)
}

/// The longest sign-in address a provider's CLI is believed to offer.
const MAX_SIGN_IN_ADDRESS_BYTES: usize = 4096;
const MAX_SHOWN_SIGN_IN_DESTINATION_CHARACTERS: usize = 160;

/// Where a sign-in address leads, for a refusal to show: its site and path
/// only. The query and fragment carry the sign-in's challenge and state, so
/// they are replaced by `?…`.
fn sign_in_address_destination(address: &str) -> String {
    let end = address.find(['?', '#']).unwrap_or(address.len());
    let destination = sanitize_usage_text(&address[..end])
        .chars()
        .take(MAX_SHOWN_SIGN_IN_DESTINATION_CHARACTERS)
        .collect::<String>();
    match (destination.is_empty(), end < address.len()) {
        (true, _) => "an empty address".to_owned(),
        (false, true) => format!("{destination}?…"),
        (false, false) => destination,
    }
}

/// Refuse any URL not matching `pages` (plus query) before opening a browser. Errors include both
/// expected and offered destinations so upstream sign-in URL changes are diagnosed immediately.
fn validated_sign_in_address(provider: &str, address: &str, pages: &[&str]) -> Result<String> {
    let offered = sign_in_address_destination(address);
    let expected = pages
        .iter()
        .map(|page| format!("{page}?…"))
        .collect::<Vec<_>>()
        .join(" or ");
    ensure!(
        pages.iter().any(|page| address
            .strip_prefix(page)
            .is_some_and(|query| query.starts_with('?'))),
        "{provider} offered a sign-in page Mutator does not recognise, so it was not opened: got {offered}, expected {expected}"
    );
    ensure!(
        address.len() <= MAX_SIGN_IN_ADDRESS_BYTES,
        "{provider} offered a sign-in address for {offered} that is {} bytes long, more than the {MAX_SIGN_IN_ADDRESS_BYTES} Mutator accepts, so it was not opened",
        address.len()
    );
    ensure!(
        address
            .chars()
            .all(|c| c.is_ascii_graphic() && !matches!(c, '"' | '\\' | '<' | '>' | '`')),
        "{provider} offered a sign-in address for {offered} containing characters a sign-in address never has (spaces, quotes, backslashes, angle brackets, backticks or non-ASCII characters), so it was not opened"
    );
    Ok(address.to_owned())
}

/// The digest an account is recognised by, so a repeat sign-in of the same
/// subscription is refused without keeping the provider's own identifier.
fn identity_digest(id: &str) -> Option<String> {
    (!id.is_empty()).then(|| seeddesk_core::digest::hex(Sha256::digest(id.as_bytes())))
}

fn account_identity(home: &Path, email: &str) -> Option<String> {
    let auth: Option<serde_json::Value> = read_private_json(&home.join("auth.json")).ok().flatten();
    let id = auth
        .as_ref()
        .and_then(|auth| auth.pointer("/tokens/account_id"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or(email);
    identity_digest(id)
}

/// An account can run out of usage or lack model access independently
/// of other accounts. Provider-wide overload keeps its own retry clock,
/// and Codex has separate recovery for refused logins.
pub fn account_handover_wait(wait: crate::UsageLimitWait) -> bool {
    use crate::UsageLimitWindowKind as Window;
    if wait.window == Window::ModelAccess {
        return wait.model.backend().is_some();
    }
    match wait.model.backend() {
        Some(Backend::Pi) => false,
        Some(Backend::Codex) => matches!(
            wait.window,
            Window::Session | Window::Weekly | Window::Account
        ),
        Some(Backend::Claude | Backend::Gemini) => matches!(
            wait.window,
            Window::Session | Window::Weekly | Window::Account | Window::Credential
        ),
        None => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountAction {
    Manage,
    Add,
    Cancel,
    Open,
    Copy,
    Toggle(usize),
    Priority(usize),
    Mythos(usize),
    /// Open one listed account's name for typing, or keep what has been
    /// typed into an open one.
    Rename(usize),
    /// Re-authenticate a listed added account in its isolated profile (unreachable by the CLI's own
    /// login), verifying that the same account returns.
    SignInAgain(usize),
    /// Abort Codex re-sign-in and switch the account to the Codex CLI login once verified to be the
    /// same account, deleting the isolated profile.
    UseCliLogin,
    /// Spend one banked Codex limit reset on one listed account. The first
    /// press only asks for confirmation on that account's own row, and a
    /// second press on the same control spends it.
    UseLimitReset(usize),
    /// Remove one listed account. The first press only asks for
    /// confirmation on that account's own row, and a second press on the
    /// same control removes it.
    Remove(usize),
    MoveUp(usize),
    MoveDown(usize),
}

/// What one account control is called in the journal. Only the control is
/// named: an account's label is its address and never belongs in a
/// diagnostic line.
pub fn account_action_name(action: AccountAction) -> &'static str {
    match action {
        AccountAction::Manage => "manage",
        AccountAction::Add => "add",
        AccountAction::Cancel => "cancel",
        AccountAction::Open => "open",
        AccountAction::Copy => "copy",
        AccountAction::Toggle(_) => "toggle",
        AccountAction::Priority(_) => "priority",
        AccountAction::Mythos(_) => "mythos",
        AccountAction::Rename(_) => "rename",
        AccountAction::SignInAgain(_) => "sign_in_again",
        AccountAction::UseCliLogin => "use_cli_login",
        AccountAction::UseLimitReset(_) => "use_limit_reset",
        AccountAction::Remove(_) => "remove",
        AccountAction::MoveUp(_) => "move_up",
        AccountAction::MoveDown(_) => "move_down",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoginProgress {
    Starting,
    /// The sign-in waits for the person in their browser at `url`. Codex
    /// shows a `code` to type there; Claude instead shows one there that is
    /// pasted back into Settings.
    Waiting {
        url: String,
        code: Option<String>,
    },
    Finishing,
    Connected,
    Failed(String),
    Cancelled,
}

/// What one sign-in has reached, for the journal. Sign-in codes are live
/// credentials and are deliberately not part of the name it is reported
/// under, and neither is the address the person was sent to.
pub fn login_progress_name(progress: &LoginProgress) -> &'static str {
    match progress {
        LoginProgress::Starting => "starting",
        LoginProgress::Waiting { .. } => "waiting",
        LoginProgress::Finishing => "finishing",
        LoginProgress::Connected => "connected",
        LoginProgress::Failed(_) => "failed",
        LoginProgress::Cancelled => "cancelled",
    }
}

/// Asks a sign-in's worker to stop once the last handle to it is dropped.
#[derive(Debug)]
struct LoginCancellation(Arc<AtomicBool>);

impl Drop for LoginCancellation {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[derive(Clone, Debug)]
pub enum AccountLogin {
    Codex(CodexLogin),
    Claude(ClaudeLogin),
    Gemini(GeminiLogin),
}

impl AccountLogin {
    pub fn progress(&self) -> LoginProgress {
        match self {
            Self::Codex(login) => login.progress(),
            Self::Claude(login) => login.progress(),
            Self::Gemini(login) => login.progress(),
        }
    }

    pub fn cancel(&self) {
        match self {
            Self::Codex(login) => login.cancel(),
            Self::Claude(login) => login.cancel(),
            Self::Gemini(login) => login.cancel(),
        }
    }

    /// The listed account this sign-in repairs, when it signs one in again
    /// rather than adding one.
    pub fn repairing(&self) -> Option<&str> {
        match self {
            Self::Codex(login) => login.repairing(),
            Self::Claude(login) => login.repairing(),
            Self::Gemini(login) => login.repairing(),
        }
    }
}

/// Build usage-panel rows for enabled providers only; disabled providers emit no rows so they never
/// spend panel room or force other providers' accounts to fold.
pub fn usage_panel_rows(
    reading: &crate::UsageReading,
    mut listed: Vec<(AccountProvider, ProviderAccounts)>,
    enabled: &std::collections::BTreeSet<Backend>,
    capacity: usize,
    now: u64,
) -> Vec<crate::UsageRow> {
    let mut rows = crate::usage_rows(reading, now);
    rows.retain(|row| enabled.contains(&row.backend));
    listed.retain(|(provider, _)| enabled.contains(&provider.backend()));
    account_usage_rows(rows, &listed, capacity, now)
}

/// Expand enabled providers into per-account rows (or a placeholder when all accounts are removed).
/// If vertical `capacity` is exceeded, fold the provider with the most accounts into one summary
/// row first.
pub fn account_usage_rows(
    mut rows: Vec<crate::UsageRow>,
    listed: &[(AccountProvider, ProviderAccounts)],
    capacity: usize,
    now: u64,
) -> Vec<crate::UsageRow> {
    let several = |accounts: &ProviderAccounts| accounts.accounts.len() > 1;
    let mut folded = std::collections::BTreeSet::new();
    loop {
        let drawn = rows.len()
            + listed
                .iter()
                .filter(|(provider, accounts)| several(accounts) && !folded.contains(provider))
                .map(|(_, accounts)| accounts.accounts.len() - 1)
                .sum::<usize>();
        if drawn <= capacity {
            break;
        }
        let Some((provider, _)) = listed
            .iter()
            .filter(|(provider, accounts)| several(accounts) && !folded.contains(provider))
            .max_by_key(|(provider, accounts)| (accounts.accounts.len(), *provider))
        else {
            break;
        };
        folded.insert(*provider);
    }
    for (provider, accounts) in listed {
        let backend = provider.backend();
        // The provider's own row is its CLI login's reading, which answers
        // for a list only while that login is on it.
        if accounts.names_each_account() {
            let place = rows
                .iter()
                .position(|row| row.backend == backend)
                .unwrap_or(rows.len());
            rows.retain(|row| row.backend != backend);
            if accounts.accounts.is_empty() {
                rows.insert(place, no_account_row(*provider));
            } else if folded.contains(provider) {
                rows.insert(place, account_summary_row(*provider, accounts, now));
            } else {
                rows.splice(
                    place..place,
                    accounts
                        .accounts
                        .iter()
                        .map(|account| account_usage_row(*provider, account, now)),
                );
            }
        } else if let Some(account) = accounts.accounts.first() {
            // A list that names no account apart holds the CLI login alone,
            // which the provider's own row reads.
            for row in rows.iter_mut().filter(|row| row.backend == backend) {
                row.account = Some(account.id.clone());
                row.security = security_account_status(*provider, account, now);
                if let Some(name) = account.name.as_deref() {
                    row.account_label = Some(name.to_owned());
                }
            }
        }
    }
    rows
}

/// Format a chat header's account label (omitted when only the CLI login exists). Distinguishes
/// removed accounts and paused accounts, which block new chats while existing chats continue.
pub fn chat_account_label(
    provider: AccountProvider,
    account: &str,
    listed: &ProviderAccounts,
) -> Option<String> {
    if !listed.names_each_account() {
        return None;
    }
    let provider = provider.label();
    Some(match listed.account(account) {
        Some(account) if account.enabled => {
            format!("{provider} account: {}", account.display_name())
        }
        Some(account) => format!("{provider} account: {} (paused)", account.display_name()),
        None => format!("{provider} account no longer listed"),
    })
}

/// Omit CLAUDE_CONFIG_DIR for the default Claude login unless claude_directory_declared is set, or
/// the CLI looks for its account record inside ~/.claude instead of beside it.
pub fn account_cli_command(
    store: &AccountsStore,
    account: &str,
    executable: &Path,
    search_path: &OsStr,
    claude_directory_declared: bool,
) -> Result<Vec<String>> {
    let text = |value: &OsStr, what: &str| {
        value
            .to_str()
            .map(str::to_owned)
            .with_context(|| format!("{what} is not text, which SeedTerm needs"))
    };
    let profile = store.profile(account)?;
    let added = account != DEFAULT_ACCOUNT;
    let mut command = vec![ENVIRONMENT_PROGRAM.to_owned()];
    match store.provider {
        AccountProvider::Claude => {
            if added || claude_directory_declared {
                let profile = text(profile.as_os_str(), "The account's profile path")?;
                command.push(format!("CLAUDE_CONFIG_DIR={profile}"));
            }
        }
        AccountProvider::Codex => {
            let profile = text(profile.as_os_str(), "The account's profile path")?;
            command.push(format!("CODEX_HOME={profile}"));
        }
        AccountProvider::Gemini => {
            if added {
                let home = text(profile.as_os_str(), "The account's profile path")?;
                let xdg = text(
                    profile.join(".config").as_os_str(),
                    "The account's config path",
                )?;
                let gemini_dir = text(
                    gemini_profile_state_dir(&profile).as_os_str(),
                    "The account's Gemini directory",
                )?;
                let app_data = text(
                    gemini_profile_app_data_dir(&profile).as_os_str(),
                    "The account's Gemini app data directory",
                )?;
                command.push(format!("HOME={home}"));
                command.push(format!("XDG_CONFIG_HOME={xdg}"));
                command.push(format!("ANTIGRAVITY_GEMINI_DIR={gemini_dir}"));
                command.push(format!("ANTIGRAVITY_APP_DATA_DIR={app_data}"));
                command.push("AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1".to_owned());
            }
        }
    }
    command.push(format!(
        "PATH={}",
        text(search_path, "The search path for the CLI")?
    ));
    command.push(text(executable.as_os_str(), "The CLI's path")?);
    if store.provider == AccountProvider::Codex && added {
        command.extend(CODEX_FILE_CREDENTIALS.map(str::to_owned));
    }
    Ok(command)
}

/// The row of a provider whose list holds no account at all, because every
/// one was removed: no chat can start on it until one is added.
fn no_account_row(provider: AccountProvider) -> crate::UsageRow {
    let mut row = crate::usage_row(provider.backend(), &crate::UsageReading::Pending, 0);
    row.remaining_percent = None;
    row.reset_remaining_percent = None;
    row.limit_resets_available = None;
    row.credits_balance = None;
    row.submeters.clear();
    row.window.clear();
    row.failed = false;
    row.detail = "No account · add one in Settings".to_owned();
    row
}

/// One row standing for all of a provider's accounts: the one with the most
/// weekly allowance left that a chat can use, the one listed earliest of
/// several level ones, and how many there are.
fn account_summary_row(
    provider: AccountProvider,
    accounts: &ProviderAccounts,
    now: u64,
) -> crate::UsageRow {
    let usable = |account: &&ProviderAccount| account.enabled && account.signed_out.is_none();
    // Walk in reverse because max_by_key keeps the last of equal maxima.
    let best = accounts
        .accounts
        .iter()
        .rev()
        .filter(usable)
        .max_by_key(|account| account.usage.current_weekly_remaining(now).unwrap_or(0))
        .unwrap_or(&accounts.accounts[0]);
    let mut row = account_usage_row(provider, best, now);
    // It stands for every account, so it opens none of them.
    row.account = None;
    row.security = None;
    row.account_label = Some(format!(
        "{} accounts · {}",
        accounts.accounts.len(),
        best.display_name()
    ));
    row
}

/// Build one account's usage row with the same layout as a single-account provider row (Codex:
/// week + manual resets; Claude: week + session).
pub fn account_usage_row(
    provider: AccountProvider,
    account: &ProviderAccount,
    now: u64,
) -> crate::UsageRow {
    let mut snapshot = seeddesk_workflow::provider_usage::UsageSnapshot::default();
    *snapshot.provider_mut(provider.usage_provider()) = account.usage.clone();
    let mut row = crate::usage_row(
        provider.backend(),
        &crate::UsageReading::Published(
            Box::new(snapshot),
            account.limit_resets_available,
            account.credits_balance.clone(),
        ),
        now,
    );
    // A signed-out account keeps its last successful reading too. Only an
    // account with no cached meter needs a placeholder.
    let has_meter = row.remaining_percent.is_some() || !row.submeters.is_empty();
    let signed_out_detail = if account.id == DEFAULT_ACCOUNT {
        format!("Signed out · run {}", provider.backend().login_command())
    } else {
        "Signed out · sign in again in Settings".to_owned()
    };
    if has_meter && account.signed_out.is_some() {
        row.stale = account.usage.read_unix_ms.map(|read| {
            format!(
                "{} {signed_out_detail}.",
                crate::usage::usage_warning_text(&account.usage, read, now)
            )
        });
    } else if account.signed_out.is_some() {
        row.remaining_percent = None;
        row.reset_remaining_percent = None;
        row.limit_resets_available = None;
        row.credits_balance = None;
        row.submeters.clear();
        row.window.clear();
        row.failed = true;
        row.stale = None;
        row.detail = signed_out_detail;
    }
    row.account_label = Some(if account.enabled {
        account.display_name().to_owned()
    } else {
        format!("{} · paused", account.display_name())
    });
    row.account = Some(account.id.clone());
    row.security = security_account_status(provider, account, now);
    row
}
