//! Whether any provider account can take the model a repair is handed to.
//!
//! The Mutator lists every connected Codex and Claude account and keeps each
//! one's usage current, including a limit a chat has just run into. A repair
//! chat chooses its account by the rule every chat does
//! ([`ProviderAccounts::select`]); the manager reads the same lists only to
//! decide whether a model can run at all before handing it the repair.
//! Before the Mutator has written a list, a provider has only its own login,
//! judged by the shared usage snapshot as it always was.

use super::*;
use seeddesk_workflow::provider_accounts::{
    read_provider_accounts, ProviderAccount, ProviderAccounts,
};
use seeddesk_workflow::provider_usage::{ProviderCapacity, UsageSnapshot};
use seeddesk_workflow::usage_limit_reset::local_minute_label;

/// The state directory a provider's own login keeps, which roots its
/// account list: `CODEX_HOME` or `~/.codex`, `CLAUDE_CONFIG_DIR` or
/// `~/.claude`, and `ANTIGRAVITY_GEMINI_DIR` or `~/.gemini`.
pub(super) fn provider_home(backend: RepairBackend) -> Result<PathBuf> {
    // Isolates unit tests from the developer's local provider accounts by returning a non-existent
    // temp directory so every provider starts with its default login only.
    if cfg!(test) {
        return Ok(env::temp_dir()
            .join(format!(
                "seeddesk-merge-manager-test-{}",
                std::process::id()
            ))
            .join(backend.label()));
    }
    let home = || -> Result<PathBuf> {
        Ok(PathBuf::from(
            env::var_os("HOME").context("HOME is required for repair auth")?,
        ))
    };
    let path = match backend {
        RepairBackend::Codex => env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .map_or_else(|| home().map(|home| home.join(".codex")), Ok)?,
        RepairBackend::Claude => env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .map_or_else(|| home().map(|home| home.join(".claude")), Ok)?,
        RepairBackend::Gemini => env::var_os("ANTIGRAVITY_GEMINI_DIR")
            .map(PathBuf::from)
            .map_or_else(|| home().map(|home| home.join(".gemini")), Ok)?,
        // A Pi chat runs on the person's own endpoint and is never a repair
        // target, so no provider profile exists for it.
        RepairBackend::Pi => bail!("a Pi chat is never a repair target"),
    };
    ensure!(
        path.is_absolute(),
        "{} state directory must be absolute",
        backend.label()
    );
    Ok(path)
}

#[derive(Clone, Debug, Default)]
pub(super) struct RepairCapacity {
    pub(super) now_unix_ms: u64,
    /// The shared snapshot, which reads each provider's own login. It judges
    /// every model, a limit scoped to one model included, of a provider the
    /// Mutator has written no account list for yet.
    pub(super) snapshot: UsageSnapshot,
    pub(super) codex: Option<ProviderAccounts>,
    pub(super) claude: Option<ProviderAccounts>,
    pub(super) gemini: Option<ProviderAccounts>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AccountRefusal {
    UsedUp {
        resets_at_unix_ms: Option<u64>,
    },
    SignedOut,
    ProviderRefused,
    /// A chat on the account found the model's limit reached since its last
    /// reading.
    ChatFoundLimit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ModelStanding {
    pub(super) capacity: ProviderCapacity,
    pub(super) refused: Vec<(RepairAccount, AccountRefusal)>,
    /// Whether the provider's account list enables no account at all.
    pub(super) no_account: bool,
}

fn repair_account(account: &ProviderAccount) -> RepairAccount {
    RepairAccount {
        id: account.id.clone(),
        name: account
            .name
            .clone()
            .filter(|name| !name.is_empty() && name.len() <= 256),
    }
}

impl RepairCapacity {
    /// Read the snapshot and both account lists now. An account list the
    /// manager cannot read is treated as absent, so a repair still runs on
    /// the provider's own login rather than stopping.
    pub(super) fn read(paths: &ManagerPaths, now_unix_ms: u64) -> Self {
        let list = |backend: RepairBackend| {
            provider_home(backend)
                .and_then(|home| read_provider_accounts(&home, backend.label()))
                .ok()
                .flatten()
        };
        Self {
            now_unix_ms,
            snapshot: read_usage_snapshot(paths).unwrap_or_default(),
            codex: list(RepairBackend::Codex),
            claude: list(RepairBackend::Claude),
            gemini: list(RepairBackend::Gemini),
        }
    }

    fn accounts(&self, backend: RepairBackend) -> Option<&ProviderAccounts> {
        match backend {
            RepairBackend::Codex => self.codex.as_ref(),
            RepairBackend::Claude => self.claude.as_ref(),
            RepairBackend::Gemini => self.gemini.as_ref(),
            // Pi chats run on the person's own endpoint; no provider account
            // is ever consulted for them.
            RepairBackend::Pi => None,
        }
    }

    fn refusal(&self, model: RepairModel, account: &ProviderAccount) -> Option<AccountRefusal> {
        let now = self.now_unix_ms;
        if !account.is_exhausted(model, now) {
            return None;
        }
        if account.signed_out.is_some() {
            return Some(AccountRefusal::SignedOut);
        }
        if account.usage.provider_refuses(model) {
            return Some(AccountRefusal::ProviderRefused);
        }
        let used_up = account.usage.windows.iter().filter(|window| {
            window.used_percent >= 100
                && seeddesk_workflow::provider_accounts::window_meters_model(window, model)
        });
        let mut any = false;
        let mut latest: Option<u64> = None;
        for window in used_up {
            any = true;
            latest = match (latest, window.resets_at_unix_ms) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
        }
        Some(if any {
            AccountRefusal::UsedUp {
                resets_at_unix_ms: latest,
            }
        } else {
            AccountRefusal::ChatFoundLimit
        })
    }

    pub(super) fn standing(&self, model: RepairModel) -> ModelStanding {
        let default_login = || RepairAccount {
            id: DEFAULT_ACCOUNT.to_owned(),
            name: None,
        };
        let Some(backend) = model.backend() else {
            return ModelStanding {
                capacity: ProviderCapacity::Unknown,
                refused: Vec::new(),
                no_account: false,
            };
        };
        let Some(listed) = self.accounts(backend) else {
            let capacity = self.snapshot.capacity(model, self.now_unix_ms);
            return ModelStanding {
                capacity,
                refused: if capacity == ProviderCapacity::Unavailable {
                    vec![(
                        default_login(),
                        AccountRefusal::UsedUp {
                            resets_at_unix_ms: None,
                        },
                    )]
                } else {
                    Vec::new()
                },
                no_account: false,
            };
        };
        let now = self.now_unix_ms;
        let mut refused = Vec::new();
        for account in listed.accounts.iter().filter(|account| account.enabled) {
            if let Some(refusal) = self.refusal(model, account) {
                refused.push((repair_account(account), refusal));
            }
        }
        ModelStanding {
            capacity: listed.capacity(model, now),
            refused,
            no_account: !listed.accounts.iter().any(|account| account.enabled),
        }
    }

    pub(super) fn earliest_known_reset(&self, models: &[RepairModel]) -> Option<u64> {
        models
            .iter()
            .flat_map(|model| self.standing(*model).refused)
            .filter_map(|(_, refusal)| match refusal {
                AccountRefusal::UsedUp { resets_at_unix_ms } => resets_at_unix_ms,
                AccountRefusal::SignedOut
                | AccountRefusal::ProviderRefused
                | AccountRefusal::ChatFoundLimit => None,
            })
            .filter(|reset| *reset > self.now_unix_ms)
            .min()
    }

    pub(super) fn retry_not_before(&self, models: &[RepairModel]) -> u64 {
        let interval = self.now_unix_ms.saturating_add(
            u64::try_from(REPAIR_CAPACITY_RETRY_INTERVAL.as_millis()).unwrap_or(u64::MAX),
        );
        self.earliest_known_reset(models)
            .map_or(interval, |reset| reset.min(interval))
    }

    pub(super) fn unavailable_clause(&self, model: RepairModel) -> String {
        let Some(backend) = model.backend() else {
            return format!("{} cannot run", model.label());
        };
        let standing = self.standing(model);
        if standing.no_account {
            return format!(
                "{}: no {} account is enabled in Mutator Settings",
                model.label(),
                backend.label()
            );
        }
        if standing.refused.is_empty() {
            return format!("{}: its weekly limit is used up", model.label());
        }
        let accounts = standing
            .refused
            .iter()
            .map(|(account, refusal)| {
                let name = account.display(backend);
                match refusal {
                    AccountRefusal::UsedUp {
                        resets_at_unix_ms: Some(reset),
                    } => format!(
                        "{name} has used up its limit until {}",
                        local_minute_label(*reset)
                    ),
                    AccountRefusal::UsedUp {
                        resets_at_unix_ms: None,
                    } => format!("{name} has used up its limit"),
                    AccountRefusal::SignedOut => format!("{name} is signed out"),
                    AccountRefusal::ProviderRefused => {
                        format!("{name} cannot run it under the provider’s current limits")
                    }
                    AccountRefusal::ChatFoundLimit => {
                        format!("{name} just reached its limit in a chat")
                    }
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!("{}: {accounts}", model.label())
    }
}

pub(super) fn capacity_wait_reason_for(
    capacity: &RepairCapacity,
    models: &[RepairModel],
    unknown_failures: &[RepairModel],
    retry_unix_ms: u64,
) -> String {
    let subject = match models {
        [] => "No model can".to_owned(),
        [only] => format!("{} cannot", only.label()),
        [rest @ .., last] => format!(
            "Neither {} nor {} can",
            rest.iter()
                .map(|model| model.label())
                .collect::<Vec<_>>()
                .join(", "),
            last.label()
        ),
    };
    let clauses = models
        .iter()
        .map(|model| {
            if unknown_failures.contains(model)
                && capacity.standing(*model).capacity == ProviderCapacity::Unknown
            {
                format!(
                    "{}: it failed while its usage could not be read",
                    model.label()
                )
            } else {
                capacity.unavailable_clause(*model)
            }
        })
        .collect::<Vec<_>>()
        .join(". ");
    format!(
        "{subject} take the repair right now. {clauses}. Automatic repair tries again at {}.",
        local_minute_label(retry_unix_ms)
    )
}

pub(super) fn no_provider_wait_reason(retry_unix_ms: u64) -> String {
    format!(
        "No AI provider is enabled in Mutator Settings → Providers, so automatic repair has no model to use. Enable one there; automatic repair looks again at {}.",
        local_minute_label(retry_unix_ms)
    )
}
