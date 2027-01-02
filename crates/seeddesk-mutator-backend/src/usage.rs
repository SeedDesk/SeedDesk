use crate::create_or_verify_real_subdirectory;
use crate::diagnostic_usage_failed;
use crate::diagnostic_usage_read;
use crate::diagnostic_usage_unpublished;
#[cfg(any(test, feature = "test-support"))]
use crate::events::mpsc;
use crate::isolated_auxiliary_command;
use crate::now_unix_ms;
#[cfg(any(test, feature = "test-support"))]
use crate::read_bounded_agent_line;
use crate::require_owned_real_directory;
use crate::resolve_canonical_repository;
#[cfg(any(test, feature = "test-support"))]
use crate::response_error;
use crate::shared_seeddesk_state_directory;
use crate::spawn_parent_fenced_sandbox_child;
use crate::terminate_process_tree;
use crate::AgentExecutables;
use crate::AgentModel;
use crate::Backend;
use crate::TokenRates;
#[cfg(any(test, feature = "test-support"))]
use crate::INITIALIZE_REQUEST_ID;
use crate::TOKENS_PER_RATE_UNIT;
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::lock_diagnostics::{
    publish_lock_context, CrossProcessLockPurpose, HeldFlock, LockMode, LockProvenance,
};
use seeddesk_workflow::provider_usage::{
    CodexCapacity, CodexCredits, UsageSnapshot, UsageWindow, MAX_USAGE_SNAPSHOT_BYTES,
    USAGE_POLLER_LOCK_NAME, USAGE_SNAPSHOT_NAME, USAGE_SNAPSHOT_SCHEMA, USAGE_STALE_AFTER_MS,
    USAGE_STORE_DIRECTORY_NAME,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
#[cfg(any(test, feature = "test-support"))]
use std::io::BufReader;
use std::{
    cmp,
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub const MAX_USAGE_PROTOCOL_MESSAGE_BYTES: usize = 1024 * 1024;
/// Kept separate from the shared capacity snapshot so an older merge manager will not reject
/// unknown UI fields.
const USAGE_PRESENTATION_SNAPSHOT_NAME: &str = "presentation.json";
const USAGE_PRESENTATION_SNAPSHOT_SCHEMA: u32 = 1;
const MAX_USAGE_PRESENTATION_SNAPSHOT_BYTES: u64 = 4 * 1024;
/// What the card puts in place of a share for a window the reading dates no
/// reset for or names no length for, which is exactly what the row's own
/// headline shows when there is no share to draw.
pub const USAGE_HOVER_UNKNOWN: &str = "—";

/// Single-poller rate-limit policy across all open windows and chats: wait 180s after a published
/// reading and 600s after a failure, because the commonest failure is provider refusal.
pub const USAGE_REFRESH_INTERVAL: Duration = Duration::from_secs(180);
pub const USAGE_FAILURE_INTERVAL: Duration = Duration::from_secs(600);
/// How soon a failed reading is tried again once its sign-in changed. A CLI writes its login in
/// several steps, so the reading waits for the last of them.
const USAGE_SIGN_IN_SETTLE: Duration = Duration::from_secs(3);
/// How often a window that is not the polling one offers to take that duty
/// over, which it succeeds at exactly when the window holding it is gone.
pub const USAGE_POLLER_CLAIM_INTERVAL: Duration = Duration::from_secs(5);
/// UI re-read interval (2s) so clock-driven countdowns update between 180s
/// [`USAGE_REFRESH_INTERVAL`] polls; windows repaint only when the derived panel changes.
pub const USAGE_VIEW_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

pub const MODEL_ACCESS_CONTINUATION: &str =
    "Continue the conversation where the previous account was refused access to this model. \
     Check earlier results before repeating any work.";

pub const USAGE_LIMIT_CONTINUATION: &str =
    "Continue the work from where the provider's usage limit stopped this chat.";

/// The same nudge for the other automatic wait. It says what actually
/// happened, because the model reads this as its own instruction and an
/// exhausted account is a different situation from a busy provider.
pub const MODEL_CAPACITY_CONTINUATION: &str =
    "Continue the work from where the provider ran out of capacity for this model.";

pub const TRANSIENT_ERROR_CONTINUATION: &str =
    "Continue the work from where a temporary network or server error interrupted this chat. \
     Verify earlier tool results and workspace state before repeating work.";

/// And for the third: the CLI process that answered the last turn could not
/// authenticate and gave up, and the process reading this is its replacement,
/// started once the shared login worked again.
pub const CREDENTIAL_CONTINUATION: &str =
    "Continue the work from where the provider CLI's expired login stopped this chat.";

pub const USAGE_LIMIT_CONTINUATION_ID_DOMAIN: &[u8] = b"seeddesk-usage-limit-continuation-v1\0";

pub const USAGE_LIMIT_RESOLVED_NOTICE_PREFIX: &str = "seeddesk:usage-limit-resolved-v1:";

/// Durable notice prefix preserving account-limit wait across chat-host restarts; continuation
/// prompts are queued only after provider reset or a newer capacity reading allows another turn.
pub const USAGE_LIMIT_NOTICE_PREFIX: &str = "seeddesk:usage-limit-v1:";
pub const USAGE_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Codex's app-server is a child process that may never report the limits.
#[cfg(any(test, feature = "test-support"))]
const CODEX_USAGE_READ: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.codex_usage_read");
/// The most limit windows one provider reading keeps, most consumed first.
/// A provider reporting more than this has its least binding ones dropped,
/// which is exactly the end of the list the panel never names.
pub const MAX_USAGE_WINDOWS: usize = 8;
/// The longest limit name and failure detail a reading records, so a
/// provider's prose can never grow the published file without bound.
pub const MAX_USAGE_TEXT_CHARACTERS: usize = 120;
/// The Claude Code CLI is a child process that may never report the limits.
pub const CLAUDE_USAGE_READ: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.claude_usage_read");
/// Minimum CLI version where cached usage omits 'limits'; older versions return cached copies
/// indistinguishable from fresh ones.
pub const CLAUDE_USAGE_MINIMUM_VERSION: [u32; 3] = [2, 1, 277];
/// Starts Claude Code as a stateless headless control session (no settings, MCP servers, tools, or
/// saved session) that handles two control requests without running a model turn.
pub const CLAUDE_USAGE_ARGUMENTS: [&str; 12] = [
    "--print",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--strict-mcp-config",
    "--setting-sources",
    "",
    "--tools",
    "",
    "--no-session-persistence",
];
/// Must not disable nonessential traffic here, or the CLI skips fetching and returns only its
/// cached copy.
pub const CLAUDE_USAGE_ENVIRONMENT: [(&str, &str); 4] = [
    ("DISABLE_TELEMETRY", "1"),
    ("DISABLE_ERROR_REPORTING", "1"),
    ("DISABLE_AUTOUPDATER", "1"),
    ("ENABLE_CLAUDEAI_MCP_SERVERS", "false"),
];
/// The switch that turns the CLI's traffic off as a whole, taken out of what
/// a reading inherits for the reason above.
pub const CLAUDE_TRAFFIC_SWITCH: &str = "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC";
pub const CLAUDE_USAGE_INITIALIZE_ID: &str = "seeddesk-usage-initialize";
pub const CLAUDE_USAGE_REQUEST_ID: &str = "seeddesk-usage";
const MAX_CLAUDE_USAGE_OUTPUT_BYTES: usize = 4 * MAX_USAGE_PROTOCOL_MESSAGE_BYTES;
/// Shared label produced by [`claude_window_label`] and Codex duration formatting so both
/// providers' rows locate the weekly subscription window under one name.
pub const WEEKLY_WINDOW_LABEL: &str = "weekly";
/// What [`claude_window_label`] calls the five-hour session throttle running
/// inside that week. The Claude row draws a meter of every window the
/// endpoint reports; these two are only the names of the ones it always has.
pub const CLAUDE_SESSION_LABEL: &str = "session";
/// The account reading a usage app-server process sends after `initialize`.
/// Such a process starts no thread, so it sends exactly these two requests
/// and the identifier a chat process would give `thread/start` is free here.
#[cfg(any(test, feature = "test-support"))]
pub const CODEX_USAGE_REQUEST_ID: u64 = 2;

/// Thread-cumulative token totals re-sent unchanged on resume, not per-turn or per-process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodexTokenTotals {
    pub input: u64,
    /// The share of `input` the app server served from its prompt cache, which
    /// is billed at the cached rate.
    pub cached_input: u64,
    pub output: u64,
}

impl CodexTokenTotals {
    fn is_empty(self) -> bool {
        self == Self::default()
    }

    pub fn priced(self, rates: TokenRates) -> f64 {
        let uncached = self.input.saturating_sub(self.cached_input);
        (uncached as f64 * rates.input
            + self.cached_input.min(self.input) as f64 * rates.cached_input
            + self.output as f64 * rates.output)
            / TOKENS_PER_RATE_UNIT
    }
}

pub const CLAUDE_WEB_SEARCH_USD: f64 = 0.01;
/// What the Claude Code CLI multiplies the price of a call's tokens by when
/// that call was confined to inference in the United States.
pub const CLAUDE_US_INFERENCE_MULTIPLIER: f64 = 1.1;

/// Streamed per-call reports carry cumulative usage so far; merge rather than sum repeated reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClaudeCallUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    /// Every token the call wrote into the prompt cache.
    pub cache_creation: u64,
    /// The share of `cache_creation` the cache keeps for an hour rather than
    /// the default five minutes.
    pub cache_creation_1h: u64,
    pub web_search_requests: u64,
    pub fast: bool,
    pub us_inference: bool,
}

impl ClaudeCallUsage {
    pub fn from_report(usage: &Value) -> Self {
        let count = |pointer: &str| usage.pointer(pointer).and_then(Value::as_u64).unwrap_or(0);
        Self {
            input: count("/input_tokens"),
            output: count("/output_tokens"),
            cache_read: count("/cache_read_input_tokens"),
            cache_creation: count("/cache_creation_input_tokens"),
            cache_creation_1h: count("/cache_creation/ephemeral_1h_input_tokens"),
            web_search_requests: count("/server_tool_use/web_search_requests"),
            fast: usage.get("speed").and_then(Value::as_str) == Some("fast"),
            us_inference: usage.get("inference_geo").and_then(Value::as_str) == Some("us"),
        }
    }

    /// Take up a later report of the same call. Each of a call's counts only
    /// grows while it runs, so the larger of two reports is the call's.
    pub fn merge(&mut self, later: Self) {
        self.input = self.input.max(later.input);
        self.output = self.output.max(later.output);
        self.cache_read = self.cache_read.max(later.cache_read);
        self.cache_creation = self.cache_creation.max(later.cache_creation);
        self.cache_creation_1h = self.cache_creation_1h.max(later.cache_creation_1h);
        self.web_search_requests = self.web_search_requests.max(later.web_search_requests);
        self.fast |= later.fast;
        self.us_inference |= later.us_inference;
    }

    pub fn priced(self, model: AgentModel) -> Option<f64> {
        if model.backend() != Some(Backend::Claude) {
            return None;
        }
        let rates = if self.fast {
            model.fast_token_rates()
        } else {
            model.token_rates()
        }?;
        // The CLI prices at most the call's whole cache creation at the hour
        // rate, and the rest of it at the five-minute rate.
        let hour = self.cache_creation_1h.min(self.cache_creation);
        let five_minutes = self.cache_creation - hour;
        let tokens = (self.input as f64 * rates.input
            + self.output as f64 * rates.output
            + self.cache_read as f64 * rates.cached_input
            + five_minutes as f64 * rates.cache_creation
            + hour as f64 * rates.cache_creation_1h)
            / TOKENS_PER_RATE_UNIT;
        let region = if self.us_inference {
            CLAUDE_US_INFERENCE_MULTIPLIER
        } else {
            1.0
        };
        Some(tokens * region + self.web_search_requests as f64 * CLAUDE_WEB_SEARCH_USD)
    }
}

/// Resumed processes cap their first result at streamed call cost because Claude Code replays prior
/// session cost-state if any earlier process exited gracefully.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ClaudeProcessSpend {
    resumed: bool,
    reported: bool,
    /// How much of the process's running total the chat has been charged.
    charged_usd: f64,
}

impl ClaudeProcessSpend {
    pub fn new(resumed: bool) -> Self {
        Self {
            resumed,
            ..Self::default()
        }
    }

    /// Returns the delta a result total adds over `charged_usd` (accounting for streamed calls
    /// since the prior result), or `None` if `total` decreased since a backward total cannot vouch
    /// for streamed calls.
    pub fn report(&mut self, total: f64, streamed: f64) -> Option<f64> {
        if total < self.charged_usd {
            return None;
        }
        let growth = total - self.charged_usd;
        self.charged_usd = total;
        let first = !std::mem::replace(&mut self.reported, true);
        Some(if first && self.resumed {
            growth.min(streamed)
        } else {
            growth
        })
    }
}

/// Tracks chat spend in USD split by backend accounting: Claude totals are per-process and summed
/// (with [`ClaudeProcessSpend`] avoiding double-charging on resume and streamed call pricing
/// covering interrupted turns), whereas Codex resends cumulative thread usage on resume and is
/// replaced per model.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatSpend {
    pub claude_usd: f64,
    /// Cumulative Codex spend keyed by exact model identifier; mixed chats keep one thread per
    /// Codex model that has spoken.
    pub codex_usd: BTreeMap<String, f64>,
}

impl ChatSpend {
    pub fn difference(&self, baseline: &ChatSpend) -> ChatSpend {
        ChatSpend {
            claude_usd: (self.claude_usd - baseline.claude_usd).max(0.0),
            codex_usd: self
                .codex_usd
                .iter()
                .filter_map(|(model, usd)| {
                    let difference =
                        (usd - baseline.codex_usd.get(model).copied().unwrap_or(0.0)).max(0.0);
                    (difference > 0.0).then(|| (model.clone(), difference))
                })
                .collect(),
        }
    }
    pub fn sanitize(&mut self) {
        self.codex_usd.retain(|key, usd| {
            usd.is_finite()
                && *usd >= 0.0
                && AgentModel::DURABLE.into_iter().any(|model| {
                    model.backend() == Some(Backend::Codex) && model.context_key() == key
                })
        });
        if !self.claude_usd.is_finite() || self.claude_usd < 0.0 {
            self.claude_usd = 0.0;
        }
    }

    pub fn total_usd(&self) -> f64 {
        self.codex_usd
            .values()
            .copied()
            .fold(self.claude_usd, |total, model| total + model)
    }

    /// Whether anything is known about this chat's spending at all. A chat
    /// that has never had an agent answer it shows no figure rather than a
    /// zero, because nothing has reported one.
    pub fn recorded(&self) -> bool {
        self.claude_usd > 0.0 || !self.codex_usd.is_empty()
    }

    pub fn add_claude_usd(&mut self, usd: f64) -> bool {
        if !usd.is_finite() || usd <= 0.0 {
            return false;
        }
        self.claude_usd += usd;
        true
    }

    /// Price what one Codex model's current thread has used, including the
    /// spend retained from threads reconstructed after an account switch,
    /// answering whether the chat's figure changed.
    pub fn price_codex_usage(
        &mut self,
        model: AgentModel,
        totals: CodexTokenTotals,
        prior_spend: f64,
    ) -> bool {
        // A thread that has used nothing has cost nothing, and a chat with
        // nothing to report shows no figure rather than a zero. Claude models
        // have rates too, but their money is never a Codex thread's.
        if totals.is_empty()
            || model.backend() != Some(Backend::Codex)
            || !prior_spend.is_finite()
            || prior_spend < 0.0
        {
            return false;
        }
        let Some(rates) = model.token_rates() else {
            return false;
        };
        let usd = totals.priced(rates) + prior_spend;
        if !usd.is_finite() {
            return false;
        }
        // Include prior_spend before comparing so duplicate or lower resume replays do not re-add
        // it.
        match self.codex_usd.get_mut(model.context_key()) {
            Some(recorded) if *recorded >= usd => false,
            Some(recorded) => {
                *recorded = usd;
                true
            }
            None => {
                self.codex_usd.insert(model.context_key().to_owned(), usd);
                true
            }
        }
    }

    /// Monotonically merges higher components from `other` into `self`, allowing owning host
    /// updates and frontend reads to converge without erasing either side's observed spend.
    pub fn absorb(&mut self, other: &ChatSpend) -> bool {
        let mut changed = false;
        if other.claude_usd.is_finite() && other.claude_usd > self.claude_usd {
            self.claude_usd = other.claude_usd;
            changed = true;
        }
        for (model, usd) in &other.codex_usd {
            if !usd.is_finite() {
                continue;
            }
            match self.codex_usd.get_mut(model) {
                Some(recorded) if *recorded >= *usd => {}
                Some(recorded) => {
                    *recorded = *usd;
                    changed = true;
                }
                None => {
                    self.codex_usd.insert(model.clone(), *usd);
                    changed = true;
                }
            }
        }
        changed
    }

    /// Sums `spends` into a `ChatSpend` (preserving unrecorded vs under-$0.01 formatting and
    /// ignoring non-finite parts); callers must pass all listed chats including archived and idle
    /// ones, not only visible rows.
    pub fn sum<'a>(spends: impl IntoIterator<Item = &'a ChatSpend>) -> ChatSpend {
        let mut total = ChatSpend::default();
        for spend in spends {
            total.add(spend);
        }
        total
    }

    pub fn add(&mut self, other: &ChatSpend) {
        if other.claude_usd.is_finite() && other.claude_usd > 0.0 {
            self.claude_usd += other.claude_usd;
        }
        for (model, usd) in &other.codex_usd {
            if !usd.is_finite() || *usd < 0.0 {
                continue;
            }
            *self.codex_usd.entry(model.clone()).or_insert(0.0) += usd;
        }
    }

    /// Formats total spend for a chat row (or `None` if unrecorded); positive amounts under a cent
    /// are shown as under $0.01 rather than rounding down to zero.
    pub fn label(&self) -> Option<String> {
        if !self.recorded() {
            return None;
        }
        let total = self.total_usd();
        let amount = if !total.is_finite() {
            return None;
        } else if total >= SPEND_SMALLEST_SHOWN_USD {
            format!("${total:.2}")
        } else if total > 0.0 {
            format!("<${SPEND_SMALLEST_SHOWN_USD:.2}")
        } else {
            "$0.00".to_owned()
        };
        Some(amount)
    }

    /// Formats compact row spend (under-$0.01 indicator, cents under $1, one decimal under $10,
    /// whole dollars, or thousands); the row's card shows the exact cent figure.
    pub fn compact_label(&self) -> Option<String> {
        if !self.recorded() {
            return None;
        }
        let total = self.total_usd();
        if !total.is_finite() {
            return None;
        }
        Some(if total < SPEND_SMALLEST_SHOWN_USD {
            "<1¢".to_owned()
        } else if total < 0.995 {
            format!("{:.0}¢", total * 100.0)
        } else if total < 9.95 {
            format!("${total:.1}")
        } else if total < 999.5 {
            format!("${total:.0}")
        } else {
            format!("${:.1}k", total / 1000.0)
        })
    }
}

pub const SPEND_SMALLEST_SHOWN_USD: f64 = 0.01;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatSpendRecord {
    pub schema: u32,
    pub spend: ChatSpend,
}

/// UI-only provider facts stored beside the stable capacity snapshot with independent read
/// timestamps so a newer Mutator can populate this file while an older running Mutator still owns
/// the stable contract.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UsagePresentationSnapshot {
    schema: u32,
    #[serde(deserialize_with = "Option::deserialize")]
    codex_limit_resets: Option<CodexLimitResetReading>,
}

impl Default for UsagePresentationSnapshot {
    fn default() -> Self {
        Self {
            schema: USAGE_PRESENTATION_SNAPSHOT_SCHEMA,
            codex_limit_resets: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CodexLimitResetReading {
    read_unix_ms: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    available: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    credits_balance: Option<String>,
}

impl UsagePresentationSnapshot {
    fn record_codex_account_facts(
        &mut self,
        available: Option<u64>,
        credits_balance: Option<String>,
        read_unix_ms: u64,
    ) {
        self.codex_limit_resets = Some(CodexLimitResetReading {
            read_unix_ms,
            available,
            credits_balance,
        });
    }
}

/// Selects the weekly window for Claude, Codex, and Gemini instead of the first (most-binding)
/// window so short-cycle session throttles do not hijack or flap the subscription summary; falls
/// back to the most-binding window if no weekly window exists.
pub fn answering_window(backend: Backend, windows: &[UsageWindow]) -> Option<&UsageWindow> {
    if matches!(backend, Backend::Claude | Backend::Codex | Backend::Gemini) {
        if let Some(weekly) = windows
            .iter()
            .find(|window| window.scope.is_none() && window.label == WEEKLY_WINDOW_LABEL)
        {
            return Some(weekly);
        }
    }
    windows.first()
}

/// Shared usage store elected across Mutator windows via a kernel-released `flock` so only one
/// process polls rate-limited provider endpoints, publishing the stable capacity contract and
/// presentation supplement for all windows.
#[derive(Clone, Debug)]
pub struct UsageStore {
    directory: PathBuf,
}

impl UsageStore {
    pub fn open(canonical_root: &Path) -> Result<Self> {
        let (_, common_git_directory) = resolve_canonical_repository(canonical_root)?;
        let shared_state_directory = shared_seeddesk_state_directory(&common_git_directory)?;
        let directory = create_or_verify_real_subdirectory(
            &shared_state_directory,
            Path::new(USAGE_STORE_DIRECTORY_NAME),
            "shared Mutator usage store",
        )?;
        require_owned_real_directory(&directory, "shared Mutator usage store")?;
        crate::restrict_directory_mode(&directory, 0o700, "shared Mutator usage store")?;
        Ok(Self { directory })
    }

    pub fn snapshot_path(&self) -> PathBuf {
        self.directory.join(USAGE_SNAPSHOT_NAME)
    }

    pub fn codex_warning_path(&self) -> PathBuf {
        self.directory.join(crate::agents::CODEX_WARNING_FILE)
    }

    pub fn codex_compatibility_warning(&self) -> Option<String> {
        crate::agents::codex_warning(&self.directory)
    }

    pub fn presentation_snapshot_path(&self) -> PathBuf {
        self.directory.join(USAGE_PRESENTATION_SNAPSHOT_NAME)
    }

    fn lock_path(&self) -> PathBuf {
        self.directory.join(USAGE_POLLER_LOCK_NAME)
    }

    /// Claims exclusive poller ownership via an open-file-description `flock` (dropped by the
    /// kernel on process crash, avoiding stale-lock split-brain); releasing it unlocks every
    /// duplicated descriptor.
    pub fn claim_poller(&self) -> Result<Option<HeldFlock>> {
        let path = self.lock_path();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)
            .with_context(|| format!("open usage poller claim {}", path.display()))?;
        if !file
            .metadata()
            .with_context(|| format!("inspect usage poller claim {}", path.display()))?
            .is_file()
        {
            bail!(
                "usage poller claim {} is not a regular file",
                path.display()
            );
        }
        let purpose = CrossProcessLockPurpose::UsagePolling;
        match HeldFlock::acquire(file, LockMode::Exclusive, true, purpose)
            .with_context(|| format!("claim usage polling {}", path.display()))?
        {
            Ok(lock) => {
                publish_lock_context(
                    lock.file(),
                    purpose,
                    LockMode::Exclusive,
                    LockProvenance::ExclusiveAcquisition,
                )
                .with_context(|| format!("publish usage poller acquisition {}", path.display()))?;
                Ok(Some(lock))
            }
            // Another window holds the duty, or a signal interrupted this
            // offer. Neither is a failure: the next offer asks again.
            Err(_) => Ok(None),
        }
    }

    /// Reads the published usage snapshot, returning `None` only when absent; corrupt or untrusted
    /// files must return `Err` rather than `None` to avoid displaying fabricated state.
    pub fn read(&self) -> Result<Option<UsageSnapshot>> {
        let path = self.snapshot_path();
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("open published usage {}", path.display()))
            }
        };
        let metadata = file
            .metadata()
            .with_context(|| format!("inspect published usage {}", path.display()))?;
        if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
            bail!(
                "published usage {} must be a regular file owned by this user",
                path.display()
            );
        }
        let mut bytes = Vec::new();
        file.take(MAX_USAGE_SNAPSHOT_BYTES)
            .read_to_end(&mut bytes)
            .with_context(|| format!("read published usage {}", path.display()))?;
        let snapshot: UsageSnapshot = serde_json::from_slice(&bytes)
            .with_context(|| format!("decode published usage {}", path.display()))?;
        if snapshot.schema != USAGE_SNAPSHOT_SCHEMA {
            bail!(
                "published usage {} declares schema {} instead of {USAGE_SNAPSHOT_SCHEMA}",
                path.display(),
                snapshot.schema
            );
        }
        Ok(Some(snapshot))
    }

    /// Combines the capacity snapshot with Codex reset/credit supplement; a malformed or older
    /// supplement withholds only those extra fields and must never hide the valid capacity meter.
    pub fn read_for_panel(&self) -> Result<UsageReading> {
        let Some(snapshot) = self.read()? else {
            return Ok(UsageReading::Pending);
        };
        let facts = self
            .read_presentation()
            .ok()
            .flatten()
            .and_then(|presentation| presentation.codex_limit_resets)
            // A newer successful capacity reading supersedes the supplement.
            // Failures retain both facts and the row marks them as stale.
            .filter(|reading| Some(reading.read_unix_ms) >= snapshot.codex.read_unix_ms);
        let (available, balance) = facts
            .map(|reading| (reading.available, reading.credits_balance))
            .unwrap_or_default();
        Ok(UsageReading::Published(
            Box::new(snapshot),
            available,
            balance,
        ))
    }

    fn read_presentation(&self) -> Result<Option<UsagePresentationSnapshot>> {
        let path = self.presentation_snapshot_path();
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("open usage presentation {}", path.display()))
            }
        };
        let metadata = file
            .metadata()
            .with_context(|| format!("inspect usage presentation {}", path.display()))?;
        if !metadata.is_file()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.len() > MAX_USAGE_PRESENTATION_SNAPSHOT_BYTES
        {
            bail!(
                "usage presentation {} must be a bounded regular file owned by this user",
                path.display()
            );
        }
        let mut bytes = Vec::new();
        file.take(MAX_USAGE_PRESENTATION_SNAPSHOT_BYTES)
            .read_to_end(&mut bytes)
            .with_context(|| format!("read usage presentation {}", path.display()))?;
        let snapshot: UsagePresentationSnapshot = serde_json::from_slice(&bytes)
            .with_context(|| format!("decode usage presentation {}", path.display()))?;
        if snapshot.schema != USAGE_PRESENTATION_SNAPSHOT_SCHEMA {
            bail!(
                "usage presentation {} declares schema {} instead of {USAGE_PRESENTATION_SNAPSHOT_SCHEMA}",
                path.display(),
                snapshot.schema
            );
        }
        Ok(Some(snapshot))
    }

    /// Atomically replaces the published snapshot via a private temporary file and rename so
    /// concurrent readers never observe partial writes.
    pub fn publish(&self, snapshot: &UsageSnapshot) -> Result<()> {
        let path = self.snapshot_path();
        let temporary = self
            .directory
            .join(format!("{USAGE_SNAPSHOT_NAME}.{}", std::process::id()));
        let mut contents = serde_json::to_vec(snapshot).context("encode provider usage")?;
        contents.push(b'\n');
        let written = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)
            .and_then(|mut file| file.write_all(&contents))
            .with_context(|| format!("write provider usage {}", temporary.display()))
            .and_then(|()| {
                fs::rename(&temporary, &path)
                    .with_context(|| format!("publish provider usage {}", path.display()))
            });
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written
    }

    fn publish_presentation(&self, snapshot: &UsagePresentationSnapshot) -> Result<()> {
        let path = self.presentation_snapshot_path();
        let temporary = self.directory.join(format!(
            "{USAGE_PRESENTATION_SNAPSHOT_NAME}.{}",
            std::process::id()
        ));
        let mut contents = serde_json::to_vec(snapshot).context("encode usage presentation")?;
        contents.push(b'\n');
        let written = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)
            .and_then(|mut file| file.write_all(&contents))
            .with_context(|| format!("write usage presentation {}", temporary.display()))
            .and_then(|()| {
                fs::rename(&temporary, &path)
                    .with_context(|| format!("publish usage presentation {}", path.display()))
            });
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written
    }
}

fn read_usage<T>(
    executables: &AgentExecutables,
    settings: &crate::MutatorSettingsStore,
    backend: Backend,
    read: impl FnOnce(&Path) -> Result<T>,
) -> Result<T> {
    // Polling outlives provider setup and executable upgrades. Resolve the
    // current choice just as a new chat does, for every account reading.
    let selected = executables.selected(settings)?;
    read(selected.path(backend))
}

/// Only re-read accounts when watched files actually changed; settings reads touch a lockfile in
/// the watched directory and would self-trigger in a loop.
struct UsageWakes {
    /// The watch on the settings and account files; none once it has failed,
    /// when the poller looks again once a second instead.
    changes: Option<seeddesk_wait::Paths>,
    /// When the account lists are next to be looked over for an added
    /// account's reading: at once for the first look, then whenever the last
    /// look found the next reading due; none while no added account waits.
    accounts_due: Option<Instant>,
}

impl UsageWakes {
    fn new(changes: Option<seeddesk_wait::Paths>) -> Self {
        Self {
            changes,
            accounts_due: Some(seeddesk_core::clock::behaviour()),
        }
    }

    fn watching(&self) -> bool {
        self.changes.is_some()
    }

    /// Whether a watched file may have changed since the last wake. A watch
    /// that fails is given up, which may have missed a change.
    fn files_changed(&mut self) -> bool {
        match self.changes.as_mut().map(seeddesk_wait::Paths::take) {
            Some(Ok(changed)) => changed,
            Some(Err(_)) => {
                self.changes = None;
                true
            }
            None => false,
        }
    }

    fn accounts_wanted(&self, files_changed: bool, now: Instant) -> bool {
        files_changed || !self.watching() || self.accounts_due.is_some_and(|at| at <= now)
    }

    fn accounts_looked_over(&mut self, next: Option<Instant>) {
        self.accounts_due = next;
    }

    fn wait(&mut self, next_due: Option<Instant>) {
        if let Some(paths) = &self.changes {
            let waited = match next_due {
                Some(next) => seeddesk_wait::ready(
                    paths,
                    seeddesk_wait::Interest::Readable,
                    &seeddesk_core::clock::behaviour_until(next),
                ),
                None => seeddesk_wait::ready(
                    paths,
                    seeddesk_wait::Interest::Readable,
                    &seeddesk_wait::Forever,
                ),
            };
            if waited.is_err() {
                self.changes = None;
            }
        } else {
            // Fallback only when inotify watches are unavailable: notice
            // newly added accounts or setting changes once a second.
            let next = next_due
                .unwrap_or_else(seeddesk_core::clock::behaviour)
                .min(seeddesk_core::clock::behaviour() + Duration::from_secs(1));
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt fallback when inotify watches for settings/accounts are unavailable
            let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(
                next.saturating_duration_since(seeddesk_core::clock::behaviour()),
            ));
        }
    }
}

/// The readings that failed, each with its account's stored sign-in as the failed reading left it.
/// Only a later change of that sign-in brings the next try forward: the failure itself is recorded
/// in the watched account list, and a CLI may rewrite its login while it is refused, so trying
/// again on any watched change would ask a refusing provider every few seconds.
#[derive(Default)]
struct FailedReadings(
    BTreeMap<(crate::AccountProvider, String), Option<crate::accounts::SignInStamp>>,
);

impl FailedReadings {
    fn settle(&mut self, accounts: &crate::AccountsStore, id: &str, succeeded: bool) {
        let key = (accounts.provider, id.to_owned());
        if succeeded {
            self.0.remove(&key);
        } else {
            self.0.insert(key, accounts.sign_in_stamp(id));
        }
    }

    /// Bring forward every failed reading whose sign-in changed since. A further change while the
    /// try is pending moves it again, so it follows the last write.
    fn retry_changed_sign_ins(
        &mut self,
        now: Instant,
        due: &mut [Option<Instant>; Backend::ACCOUNT_BACKED.len()],
        account_due: &mut BTreeMap<(crate::AccountProvider, String), Instant>,
        discover: impl Fn(crate::AccountProvider) -> Result<crate::AccountsStore>,
    ) {
        for (key, failed_with) in &mut self.0 {
            let (provider, id) = key;
            let Ok(accounts) = discover(*provider) else {
                continue;
            };
            let current = accounts.sign_in_stamp(id);
            if current == *failed_with {
                continue;
            }
            *failed_with = current;
            let next = now + USAGE_SIGN_IN_SETTLE;
            if id == crate::DEFAULT_ACCOUNT {
                for (backend, slot) in Backend::ACCOUNT_BACKED.into_iter().zip(due.iter_mut()) {
                    // An empty slot belongs to a provider nobody polls.
                    if backend == provider.backend() && slot.is_some() {
                        *slot = Some(next);
                    }
                }
            } else if let Some(slot) = account_due.get_mut(key) {
                *slot = next;
            }
        }
    }
}

/// Spawns the usage poller thread holding `claim` until process exit; nothing inside may panic,
/// because unwinding silently stops all future usage readings while the UI stays alive.
pub fn spawn_usage_poller(
    store: UsageStore,
    claim: HeldFlock,
    executables: AgentExecutables,
    settings: crate::MutatorSettingsStore,
) -> Result<()> {
    thread::Builder::new()
        .name("mutator-usage".to_owned())
        .spawn(move || {
            let _claim = claim;
            let mut snapshot = store.read().ok().flatten().unwrap_or_default();
            let mut presentation = store.read_presentation().ok().flatten().unwrap_or_default();
            // The poll cadence is the product's own: behaviour time.
            let mut watched_paths = vec![settings.path.clone()];
            for provider in crate::AccountProvider::ALL {
                if let Ok(accounts) = crate::AccountsStore::discover(provider) {
                    watched_paths.extend(accounts.observed_paths());
                }
            }
            let mut wakes = UsageWakes::new(seeddesk_wait::Paths::new(watched_paths).ok());
            let mut due = [Some(seeddesk_core::clock::behaviour()); Backend::ACCOUNT_BACKED.len()];
            let mut compatibility = crate::agents::Compatibility::default();
            let mut account_due = BTreeMap::<(crate::AccountProvider, String), Instant>::new();
            let mut failed = FailedReadings::default();
            loop {
                let files_changed = wakes.files_changed();
                let now = seeddesk_core::clock::behaviour();
                compatibility.schedule(&store.directory, &executables, &settings, files_changed);
                if files_changed {
                    for slot in &mut due {
                        if slot.is_none() {
                            *slot = Some(now);
                        }
                    }
                }
                if files_changed || !wakes.watching() {
                    failed.retry_changed_sign_ins(
                        now,
                        &mut due,
                        &mut account_due,
                        crate::AccountsStore::discover,
                    );
                }
                for (index, backend) in Backend::ACCOUNT_BACKED.into_iter().enumerate() {
                    let usage_provider = backend.usage_provider();
                    if due[index].is_none_or(|at| now < at) {
                        continue;
                    }
                    if settings.require_usage_polling(backend).is_err() {
                        due[index] = (!wakes.watching()).then(|| now + Duration::from_secs(1));
                        continue;
                    }
                    // Resolve each provider's state per reading so a missing provider state only
                    // fails that provider instead of aborting the other's readings.
                    let mut codex_account_facts = None;
                    let mut codex_capacity = None;
                    // `None` is a provider whose CLI login was removed from
                    // its account list: nothing reads that login any more,
                    // and its listed accounts are read below.
                    let reading =
                        read_usage(
                            &executables,
                            &settings,
                            backend,
                            |executable| match backend {
                                // Never polled: it has no account.
                                Backend::Pi => Ok(None),
                                Backend::Codex => (|| {
                                    let accounts = crate::AccountsStore::discover(
                                        crate::AccountProvider::Codex,
                                    )?;
                                    if !accounts.read()?.lists_default() {
                                        return Ok(None);
                                    }
                                    let reading = crate::read_codex_account(
                                        executable,
                                        &accounts.default_home,
                                        false,
                                    );
                                    let result = match &reading {
                                        Ok(reading) => Ok(CodexUsageReading {
                                            windows: reading.windows.clone(),
                                            limit_resets_available: reading.limit_resets_available,
                                            credits_balance: reading.credits_balance.clone(),
                                            capacity: reading
                                                .codex_capacity
                                                .clone()
                                                .unwrap_or_default(),
                                        }),
                                        Err(error) => Err(anyhow::anyhow!("{error:#}")),
                                    };
                                    if accounts.is_configured() || reading.is_ok() {
                                        accounts.record_reading(crate::DEFAULT_ACCOUNT, reading)?;
                                    }
                                    result.map(Some)
                                })()
                                .map(|reading| {
                                    reading.map(|reading| {
                                        codex_capacity = Some(reading.capacity);
                                        codex_account_facts = Some((
                                            reading.limit_resets_available,
                                            reading.credits_balance,
                                        ));
                                        reading.windows
                                    })
                                }),
                                Backend::Claude => read_default_claude_usage(executable),
                                Backend::Gemini => read_default_gemini_usage(executable),
                            },
                        );
                    let observed = now_unix_ms();
                    if let Some(Ok(accounts)) =
                        crate::AccountProvider::of(backend).map(crate::AccountsStore::discover)
                    {
                        failed.settle(&accounts, crate::DEFAULT_ACCOUNT, reading.is_ok());
                    }
                    let interval = match reading {
                        Ok(None) => {
                            due[index] =
                                Some(seeddesk_core::clock::behaviour() + USAGE_REFRESH_INTERVAL);
                            continue;
                        }
                        Ok(Some(windows)) => {
                            let _ = diagnostic_usage_read(backend, &windows);
                            snapshot
                                .provider_mut(usage_provider)
                                .record_reading(windows, observed);
                            if backend == Backend::Codex {
                                snapshot.codex.codex_capacity = codex_capacity;
                            }
                            USAGE_REFRESH_INTERVAL
                        }
                        Err(error) => {
                            // Log the full cause chain (`{error:#}`) to diagnostics, but send only
                            // the outermost error message to the panel so its two-line space shows
                            // what to repair rather than internal context.
                            let _ = diagnostic_usage_failed(backend, &format!("{error:#}"));
                            snapshot
                                .provider_mut(usage_provider)
                                .record_failure(sanitize_usage_text(&error.to_string()), observed);
                            USAGE_FAILURE_INTERVAL
                        }
                    };
                    due[index] = Some(seeddesk_core::clock::behaviour() + interval);
                    if let Err(error) = store.publish(&snapshot) {
                        let _ = diagnostic_usage_unpublished(&format!("{error:#}"));
                    }
                    if let Some((available, balance)) = codex_account_facts {
                        presentation.record_codex_account_facts(available, balance, observed);
                        if let Err(error) = store.publish_presentation(&presentation) {
                            let _ = diagnostic_usage_unpublished(&format!("{error:#}"));
                        }
                    }
                }
                // Every added account is read on its own schedule, apart from
                // the provider's default reading above. Looking over the
                // account lists reads the settings, so it waits for a reason.
                if wakes.accounts_wanted(files_changed, now) {
                    let mut next_account_due: Option<Instant> = None;
                    for provider in crate::AccountProvider::ALL {
                        if settings.require_usage_polling(provider.backend()).is_err() {
                            continue;
                        }
                        let Ok(accounts) = crate::AccountsStore::discover(provider) else {
                            continue;
                        };
                        let Ok(registry) = accounts.read() else {
                            continue;
                        };
                        for account in registry
                            .accounts
                            .iter()
                            .filter(|account| account.id != crate::DEFAULT_ACCOUNT)
                        {
                            // A prior account may have taken time to read. Honor a
                            // choice changed meanwhile before starting the next one.
                            if settings.require_usage_polling(provider.backend()).is_err() {
                                break;
                            }
                            let next = account_due
                                .entry((provider, account.id.clone()))
                                .or_insert_with(|| {
                                    seeddesk_core::clock::behaviour()
                                        + USAGE_REFRESH_INTERVAL.saturating_sub(
                                            Duration::from_millis(now_unix_ms().saturating_sub(
                                                account.usage.read_unix_ms.unwrap_or_default(),
                                            )),
                                        )
                                });
                            if seeddesk_core::clock::behaviour() < *next {
                                next_account_due = Some(
                                    next_account_due.map_or(*next, |current| current.min(*next)),
                                );
                                continue;
                            }
                            let reading = read_usage(
                                &executables,
                                &settings,
                                provider.backend(),
                                |executable| match provider {
                                    crate::AccountProvider::Codex => {
                                        accounts.profile(&account.id).and_then(|home| {
                                            crate::read_codex_account(executable, &home, true)
                                        })
                                    }
                                    crate::AccountProvider::Claude => {
                                        crate::read_claude_account(&accounts, account, executable)
                                    }
                                    crate::AccountProvider::Gemini => {
                                        crate::read_gemini_account(&accounts, account, executable)
                                    }
                                },
                            );
                            failed.settle(&accounts, &account.id, reading.is_ok());
                            let interval = if reading.is_ok() {
                                USAGE_REFRESH_INTERVAL
                            } else {
                                USAGE_FAILURE_INTERVAL
                            };
                            *next = seeddesk_core::clock::behaviour() + interval;
                            next_account_due =
                                Some(next_account_due.map_or(*next, |current| current.min(*next)));
                            if let Err(error) = accounts.record_reading(&account.id, reading) {
                                let _ = diagnostic_usage_unpublished(&format!("{error:#}"));
                            }
                        }
                    }
                    wakes.accounts_looked_over(next_account_due);
                }
                wakes.wait(
                    due.into_iter()
                        .flatten()
                        .chain(wakes.accounts_due)
                        .chain(compatibility.next)
                        .min(),
                );
            }
        })
        .map(|_| ())
        .context("start the Mutator usage poller")
}

/// Reads the user's own Claude login (also shared as the default account entry once added accounts
/// exist), returning `None` if that login was removed; preserves the reader's outermost error
/// message for the row UI.
fn read_default_claude_usage(executable: &Path) -> Result<Option<Vec<UsageWindow>>> {
    let accounts = crate::AccountsStore::discover(crate::AccountProvider::Claude)?;
    if !accounts.is_configured() {
        return read_claude_usage(&accounts, executable, None).map(Some);
    }
    let Some(listed) = accounts.read()?.account(crate::DEFAULT_ACCOUNT).cloned() else {
        return Ok(None);
    };
    let (result, recorded) = match crate::read_claude_account(&accounts, &listed, executable) {
        Ok(reading) => (Ok(reading.windows.clone()), Ok(reading)),
        Err(error) => {
            let recorded = Err(anyhow::anyhow!("{error}"));
            (Err(error), recorded)
        }
    };
    accounts.record_reading(crate::DEFAULT_ACCOUNT, recorded)?;
    result.map(Some)
}

fn read_default_gemini_usage(executable: &Path) -> Result<Option<Vec<UsageWindow>>> {
    let accounts = crate::AccountsStore::discover(crate::AccountProvider::Gemini)?;
    if !accounts.is_configured() {
        return read_gemini_usage(&accounts, executable, None).map(Some);
    }
    let Some(listed) = accounts.read()?.account(crate::DEFAULT_ACCOUNT).cloned() else {
        return Ok(None);
    };
    let (result, recorded) = match crate::read_gemini_account(&accounts, &listed, executable) {
        Ok(reading) => (Ok(reading.windows.clone()), Ok(reading)),
        Err(error) => {
            let recorded = Err(anyhow::anyhow!("{error}"));
            (Err(error), recorded)
        }
    };
    accounts.record_reading(crate::DEFAULT_ACCOUNT, recorded)?;
    result.map(Some)
}

pub fn read_gemini_usage(
    accounts: &crate::AccountsStore,
    executable: &Path,
    profile: Option<&Path>,
) -> Result<Vec<UsageWindow>> {
    let turn = accounts.gemini_usage_read_lock()?;
    if profile.is_some() {
        return read_gemini_usage_in_turn(&turn, executable, profile, Some(&accounts.default_home));
    }
    // The default login is read once and that same token is what the CLI
    // runs with: asking the keyring twice within a millisecond is the burst
    // of sessions gnome-keyring-daemon 46.1 crashes under.
    let token = crate::read_default_gemini_token(&accounts.default_home)?;
    if !cfg!(any(test, feature = "test-support")) && token.is_none() {
        bail!("Gemini CLI is not signed in · run agy acp --login");
    }
    read_default_gemini_usage_with_token(&turn, executable, &accounts.default_home, token)
}

/// [`read_gemini_usage_in_turn`] for the default login, whose `token` the
/// caller has already read, so the keyring is not asked for it again.
pub fn read_default_gemini_usage_with_token(
    _turn: &HeldFlock,
    executable: &Path,
    default_home: &Path,
    token: Option<seeddesk_core::authentication::PrivateBytes>,
) -> Result<Vec<UsageWindow>> {
    crate::verify_provider_executable(Backend::Gemini, executable)?;
    let sandbox = crate::GeminiCommandSandbox::for_default_account_token(
        executable,
        Some(default_home),
        token,
    )?;
    read_gemini_usage_in_sandbox(executable, &sandbox)
}

/// Runs agy in GeminiCommandSandbox so missing or expired tokens cannot open a host browser window.
pub fn read_gemini_usage_in_turn(
    _turn: &HeldFlock,
    executable: &Path,
    profile: Option<&Path>,
    default_home: Option<&Path>,
) -> Result<Vec<UsageWindow>> {
    crate::verify_provider_executable(Backend::Gemini, executable)?;
    let sandbox = match profile {
        Some(profile) => crate::GeminiCommandSandbox::for_managed_profile(executable, profile)?,
        None => crate::GeminiCommandSandbox::for_default_account(executable, default_home, true)?,
    };
    read_gemini_usage_in_sandbox(executable, &sandbox)
}

fn read_gemini_usage_in_sandbox(
    executable: &Path,
    sandbox: &crate::GeminiCommandSandbox,
) -> Result<Vec<UsageWindow>> {
    let directory = tempfile::Builder::new()
        .prefix("seeddesk-gemini-usage-")
        .tempdir()
        .context("Gemini usage could not be read: no empty directory could be made for it")?;
    let mut command = Command::new(executable);
    command
        .args(["--print", "/usage", "--output-format", "json"])
        .current_dir(directory.path());
    sandbox.apply(&mut command);
    let output = crate::bounded_command_output(
        &mut command,
        "read Gemini subscription usage",
        USAGE_READ_TIMEOUT,
        256 * 1024,
    )?;
    sandbox.sync_refreshed_token();
    ensure!(
        output.status.success(),
        "Gemini could not read usage ({})",
        sanitize_usage_text(&String::from_utf8_lossy(&output.stderr))
    );
    let response: Value =
        serde_json::from_slice(&output.stdout).context("Gemini returned unreadable usage JSON")?;
    gemini_usage_windows(&response)
}

pub fn gemini_usage_windows(response: &Value) -> Result<Vec<UsageWindow>> {
    let groups = response
        .pointer("/command/data/groups")
        .or_else(|| response.pointer("/data/groups"))
        .or_else(|| response.get("groups"))
        .and_then(Value::as_array)
        .context("Gemini reported no usage groups")?;
    let group = groups
        .iter()
        .find(|group| {
            group
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| name.eq_ignore_ascii_case("Gemini Models"))
        })
        .or_else(|| {
            groups.iter().find(|group| {
                group
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| name.to_ascii_lowercase().contains("gemini"))
            })
        })
        .or_else(|| (groups.len() == 1).then(|| &groups[0]))
        .context("Gemini usage omitted the Gemini Models quota group")?;
    let buckets = group
        .get("buckets")
        .and_then(Value::as_array)
        .filter(|buckets| !buckets.is_empty())
        .context("Gemini reported no quota buckets")?;
    let mut windows = Vec::new();
    for bucket in buckets {
        let Some(remaining) = bucket.get("remaining_fraction").and_then(Value::as_f64) else {
            continue;
        };
        ensure!(
            remaining.is_finite() && (0.0..=1.0).contains(&remaining),
            "Gemini reported an out-of-range remaining quota fraction"
        );
        let raw_window = bucket
            .get("window")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let label = match raw_window.to_ascii_lowercase().as_str() {
            "weekly" | "week" | "7d" => WEEKLY_WINDOW_LABEL.to_owned(),
            "5h" | "5-hour" | "session" => CLAUDE_SESSION_LABEL.to_owned(),
            "daily" | "day" | "24h" => "daily".to_owned(),
            "" => "limit".to_owned(),
            other => sanitize_usage_text(&other.replace('_', " ")),
        };
        let resets_at_unix_ms = match bucket.get("reset_time") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) if text.trim().is_empty() => None,
            Some(Value::String(text)) => Some(parse_rfc3339_unix_ms(text)?),
            Some(_) => bail!("Gemini reported a non-string quota reset timestamp"),
        };
        windows.push(UsageWindow {
            label,
            scope: None,
            used_percent: clamp_used_percent((1.0 - remaining) * 100.0),
            resets_at_unix_ms,
        });
    }
    ensure!(
        !windows.is_empty(),
        "Gemini reported no metered limit window"
    );
    Ok(order_usage_windows(windows))
}

pub fn claude_configuration_directory() -> Result<PathBuf> {
    if let Some(declared) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        let path = PathBuf::from(declared);
        if !path.is_absolute() {
            bail!("CLAUDE_CONFIG_DIR must be absolute when set");
        }
        return Ok(path);
    }
    let home = PathBuf::from(
        std::env::var_os("HOME").context("HOME is required to read Claude subscription usage")?,
    );
    if !home.is_absolute() {
        bail!("HOME must be absolute to read Claude subscription usage");
    }
    Ok(home.join(".claude"))
}

/// Read signed-in Codex account limits over the app-server protocol with no thread or turn started,
/// so nothing executable can ever be requested.
#[cfg(any(test, feature = "test-support"))]
pub fn read_codex_usage(executable: &Path) -> Result<CodexUsageReading> {
    crate::agents::verify_provider_executable(Backend::Codex, executable)?;
    let mut command = Command::new(executable);
    command
        .arg("app-server")
        // Avoid inheriting an unreachable cwd from the scheduling window.
        .current_dir("/")
        .env("PATH", crate::provider_search_path(executable)?);
    let mut isolated = isolated_auxiliary_command(&command)?;
    isolated
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = spawn_parent_fenced_sandbox_child(&mut isolated)
        .with_context(|| format!("start exact {}", executable.display()))
        .context("the Codex app-server could not be started")?;
    let reading = codex_usage_exchange(&mut child);
    terminate_process_tree(&mut child);
    reading
}

#[cfg(any(test, feature = "test-support"))]
pub fn codex_usage_exchange(child: &mut Child) -> Result<CodexUsageReading> {
    let output = child
        .stdout
        .take()
        .context("Codex app-server has no stdout")?;
    let mut input = child
        .stdin
        .take()
        .context("Codex app-server has no stdin")?;
    // Bound to 4 lines so a chatty app-server blocks on its pipe rather than growing Mutator's
    // heap.
    let (sender, lines) = mpsc::sync_channel(4);
    thread::Builder::new()
        .name("mutator-usage-codex".to_owned())
        .spawn(move || {
            let mut reader = BufReader::new(output);
            let mut bytes = Vec::new();
            loop {
                let line = match read_bounded_agent_line(
                    &mut reader,
                    &mut bytes,
                    MAX_USAGE_PROTOCOL_MESSAGE_BYTES,
                ) {
                    Ok(0) => return,
                    Ok(_) => String::from_utf8(bytes.clone())
                        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
                    Err(error) => Err(error),
                };
                let failed = line.is_err();
                if sender.send(line).is_err() || failed {
                    return;
                }
            }
        })
        .context("start the Codex usage reader")?;
    send_json_line(
        &mut input,
        &json!({
            "method": "initialize",
            "id": INITIALIZE_REQUEST_ID,
            "params": {
                "clientInfo": {
                    "name": "seeddesk_mutator",
                    "title": "SeedDesk Mutator",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        }),
    )?;
    let deadline = CODEX_USAGE_READ.deadline(USAGE_READ_TIMEOUT);
    consume_codex_usage(&mut input, deadline, |remaining| {
        lines.recv_timeout(remaining)
    })
}

#[cfg(any(test, feature = "test-support"))]
fn consume_codex_usage(
    input: &mut impl Write,
    deadline: Instant,
    mut receive: impl FnMut(Duration) -> std::result::Result<io::Result<String>, mpsc::RecvTimeoutError>,
) -> Result<CodexUsageReading> {
    loop {
        ensure!(
            !CODEX_USAGE_READ.expired(deadline),
            "Codex app-server did not report the account's limits within {} second(s)",
            USAGE_READ_TIMEOUT.as_secs()
        );
        let remaining = CODEX_USAGE_READ.remaining(deadline);
        let received = receive(remaining);
        ensure!(
            !CODEX_USAGE_READ.expired(deadline),
            "Codex app-server did not report the account's limits within {} second(s)",
            USAGE_READ_TIMEOUT.as_secs()
        );
        let line = match received {
            Ok(line) => line.context("read Codex app-server output")?,
            // The wait's own timeout only ends it early; the watchdog decides.
            Err(mpsc::RecvTimeoutError::Timeout) if !CODEX_USAGE_READ.expired(deadline) => continue,
            Err(mpsc::RecvTimeoutError::Timeout) => bail!(
                "Codex app-server did not report the account's limits within {} second(s)",
                USAGE_READ_TIMEOUT.as_secs()
            ),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                bail!("Codex app-server ended before reporting the account's limits")
            }
        };
        let message: Value =
            serde_json::from_str(&line).context("Codex app-server emitted invalid JSON")?;
        let id = message.get("id").and_then(Value::as_u64);
        if id == Some(INITIALIZE_REQUEST_ID) {
            if let Some(error) = response_error(&message) {
                bail!("Codex initialize failed: {error}");
            }
            send_json_line(input, &json!({"method": "initialized", "params": {}}))?;
            send_json_line(
                input,
                &json!({
                    "method": "account/rateLimits/read",
                    "id": CODEX_USAGE_REQUEST_ID,
                    "params": null
                }),
            )?;
            continue;
        }
        if id == Some(CODEX_USAGE_REQUEST_ID) {
            if let Some(error) = response_error(&message) {
                bail!("Codex account/rateLimits/read failed: {error}");
            }
            let result = message
                .get("result")
                .context("Codex account/rateLimits/read answered without a result")?;
            return codex_usage_reading(result);
        }
    }
}

pub fn send_json_line(input: &mut impl Write, message: &Value) -> Result<()> {
    serde_json::to_writer(&mut *input, message).context("encode Codex app-server request")?;
    input
        .write_all(b"\n")
        .and_then(|()| input.flush())
        .context("send Codex app-server request")
}

/// The `rateLimitReachedType` Codex reports when ordinary usage reaches its
/// limit, as distinct from credit, workspace or spending refusals.
const CODEX_ORDINARY_RATE_LIMIT_REACHED: &str = "rate_limit_reached";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexUsageReading {
    pub windows: Vec<UsageWindow>,
    pub limit_resets_available: Option<u64>,
    pub credits_balance: Option<String>,
    pub capacity: CodexCapacity,
}

/// Decode account/rateLimits/read into limits, manual resets, and account credit balance; model
/// balances never stand in for account balance, and optional reset credits retain 0 when present
/// while leaving the meter intact when absent.
pub fn codex_usage_reading(result: &Value) -> Result<CodexUsageReading> {
    let account_bucket = match result.get("rateLimitsByLimitId").and_then(Value::as_object) {
        Some(buckets) if !buckets.is_empty() => buckets.get("codex"),
        _ => result.get("rateLimits").filter(|bucket| {
            bucket
                .get("limitName")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
                && bucket
                    .get("limitId")
                    .and_then(Value::as_str)
                    .is_none_or(|id| id == "codex")
        }),
    };
    let credits = account_bucket
        .and_then(|bucket| bucket.get("credits"))
        .and_then(|credits| serde_json::from_value::<CodexCredits>(credits.clone()).ok());
    let mut refused_scopes = Vec::new();
    let mut included_spent = false;
    let mut inspect = |bucket: &Value| {
        let scope = bucket
            .get("limitName")
            .and_then(Value::as_str)
            .map(sanitize_usage_text)
            .filter(|name| !name.is_empty());
        let spend_control =
            bucket.get("spendControlReached").and_then(Value::as_bool) == Some(true);
        let reached = bucket
            .get("rateLimitReachedType")
            .filter(|value| !value.is_null());
        // The plan's own bucket reaching its ordinary rate limit is the
        // included allowance being spent, which credits may continue. Every
        // other marker, a model's own limit and spend control refuse outright.
        if !spend_control
            && scope.is_none()
            && account_bucket.is_some_and(|account| std::ptr::eq(account, bucket))
            && reached.and_then(Value::as_str) == Some(CODEX_ORDINARY_RATE_LIMIT_REACHED)
        {
            included_spent = true;
        } else if reached.is_some() || spend_control {
            refused_scopes.push(scope);
        }
    };
    match result.get("rateLimitsByLimitId").and_then(Value::as_object) {
        Some(buckets) if !buckets.is_empty() => {
            for bucket in buckets.values() {
                inspect(bucket);
            }
        }
        _ => {
            if let Some(bucket) = result.get("rateLimits") {
                inspect(bucket);
            }
        }
    }
    let capacity = CodexCapacity {
        credits,
        refused_scopes,
        included_allowed: if included_spent {
            Some(false)
        } else {
            result.get("ordinaryUsageAllowed").and_then(Value::as_bool)
        },
    };
    // Flexible credit plans may have no included windows at all.
    let windows = codex_usage_windows(result).or_else(|error| {
        if capacity.credits.is_some()
            || !capacity.refused_scopes.is_empty()
            || capacity.included_allowed == Some(false)
        {
            Ok(Vec::new())
        } else {
            Err(error)
        }
    })?;
    Ok(CodexUsageReading {
        windows,
        capacity,
        limit_resets_available: result
            .get("rateLimitResetCredits")
            .filter(|credits| !credits.is_null())
            .and_then(|credits| credits.get("availableCount"))
            .and_then(Value::as_u64),
        credits_balance: account_bucket
            .and_then(|bucket| bucket.get("credits"))
            .filter(|credits| credits.get("unlimited").and_then(Value::as_bool) != Some(true))
            .and_then(|credits| credits.get("balance"))
            .and_then(Value::as_str)
            .filter(|balance| {
                let magnitude = balance.strip_prefix('-').unwrap_or(balance);
                !magnitude.is_empty()
                    && magnitude
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || byte == b'.')
                    && balance.parse::<f64>().is_ok_and(f64::is_finite)
            })
            .map(str::to_owned),
    })
}

/// Decode account/rateLimits/read, preferring the authoritative multi-bucket rateLimitsByLimitId
/// view when sent and falling back to single-bucket rateLimits only when it is absent.
pub fn codex_usage_windows(result: &Value) -> Result<Vec<UsageWindow>> {
    let mut windows = Vec::new();
    match result.get("rateLimitsByLimitId").and_then(Value::as_object) {
        Some(buckets) if !buckets.is_empty() => {
            for bucket in buckets.values() {
                append_codex_bucket(bucket, &mut windows);
            }
        }
        _ => {
            let bucket = result
                .get("rateLimits")
                .context("Codex reported no rate limits at all")?;
            append_codex_bucket(bucket, &mut windows);
        }
    }
    if windows.is_empty() {
        bail!("Codex reported no metered limit window");
    }
    Ok(order_usage_windows(windows))
}

/// Add both windows from a Codex bucket: buckets with limitName meter that specific model, whereas
/// the bucket without one is the subscription-wide plan bucket.
pub fn append_codex_bucket(bucket: &Value, windows: &mut Vec<UsageWindow>) {
    let scope = bucket
        .get("limitName")
        .and_then(Value::as_str)
        .map(sanitize_usage_text)
        .filter(|name| !name.is_empty());
    for key in ["primary", "secondary"] {
        let Some(window) = bucket.get(key).filter(|window| !window.is_null()) else {
            continue;
        };
        let Some(used_percent) = window.get("usedPercent").and_then(Value::as_f64) else {
            continue;
        };
        windows.push(UsageWindow {
            label: usage_window_label(window.get("windowDurationMins").and_then(Value::as_u64)),
            scope: scope.clone(),
            used_percent: clamp_used_percent(used_percent),
            resets_at_unix_ms: window
                .get("resetsAt")
                .and_then(Value::as_u64)
                .map(|seconds| seconds.saturating_mul(1000)),
        });
    }
}

/// Serialized via the accounts read lock because each CLI invocation takes ~1s and ~200MB RAM.
pub fn read_claude_usage(
    accounts: &crate::AccountsStore,
    executable: &Path,
    profile: Option<&Path>,
) -> Result<Vec<UsageWindow>> {
    let turn = accounts.claude_usage_read_lock()?;
    read_claude_usage_in_turn(&turn, executable, profile)
}

/// [`read_claude_usage`] for a caller that already holds `turn`, the account
/// list's read lock, because it reads something else about the account in
/// the same turn.
pub fn read_claude_usage_in_turn(
    _turn: &HeldFlock,
    executable: &Path,
    profile: Option<&Path>,
) -> Result<Vec<UsageWindow>> {
    crate::verify_provider_executable(Backend::Claude, executable)?;
    require_claude_usage_release(executable)?;
    let directory = tempfile::Builder::new()
        .prefix("seeddesk-claude-usage-")
        .tempdir()
        .context("Claude usage could not be read: no empty directory could be made for it")?;
    let mut command = Command::new(executable);
    command
        .args(CLAUDE_USAGE_ARGUMENTS)
        .current_dir(directory.path())
        .envs(CLAUDE_USAGE_ENVIRONMENT)
        .env_remove(CLAUDE_TRAFFIC_SWITCH)
        .env("PATH", crate::provider_search_path(executable)?);
    // The person's own login is where the CLI finds it by itself, exactly as
    // for a chat on it; an added account names its own profile.
    if let Some(profile) = profile {
        command.env("CLAUDE_CONFIG_DIR", profile);
    }
    let mut isolated = isolated_auxiliary_command(&command)?;
    isolated
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = spawn_parent_fenced_sandbox_child(&mut isolated)
        .with_context(|| format!("start exact {}", executable.display()))
        .context("Claude Code could not be started to read usage")?;
    let answers = claude_usage_exchange(&mut child);
    terminate_process_tree(&mut child);
    claude_cli_usage_windows(&answers?, profile.is_some())
}

/// What one reading's CLI answered: what `initialize` says the profile is
/// signed in with, and the `get_usage` answer itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClaudeUsageAnswers {
    pub account: Option<Value>,
    pub usage: Value,
}

/// Send initialize and get_usage at once and close stdin so the CLI exits after answering; stdout
/// is awaited as a descriptor under the reading's watchdog, whose clock tests advance directly.
pub fn claude_usage_exchange(child: &mut Child) -> Result<ClaudeUsageAnswers> {
    let mut output = child
        .stdout
        .take()
        .context("Claude Code has no output to read usage from")?;
    let mut input = child
        .stdin
        .take()
        .context("Claude Code has no input to ask for usage on")?;
    let mut requests = Vec::new();
    for (id, request) in [
        (CLAUDE_USAGE_INITIALIZE_ID, json!({"subtype": "initialize"})),
        (
            CLAUDE_USAGE_REQUEST_ID,
            json!({"subtype": "get_usage", "skip_behaviors": true}),
        ),
    ] {
        serde_json::to_writer(
            &mut requests,
            &json!({"type": "control_request", "request_id": id, "request": request}),
        )?;
        requests.push(b'\n');
    }
    input
        .write_all(&requests)
        .and_then(|()| input.flush())
        .context("Claude Code stopped before it could be asked for usage")?;
    drop(input);
    let deadline = CLAUDE_USAGE_READ.deadline(USAGE_READ_TIMEOUT);
    let mut account = None;
    let mut pending = Vec::new();
    let mut read = 0_usize;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            // Anything but a control answer, such as a line the CLI prints
            // about itself, answers neither request.
            let Ok(message) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            if message.get("type").and_then(Value::as_str) != Some("control_response") {
                continue;
            }
            let Some(response) = message.get("response") else {
                continue;
            };
            match response.get("request_id").and_then(Value::as_str) {
                Some(CLAUDE_USAGE_INITIALIZE_ID) => {
                    if let Some(error) = response.get("error").and_then(Value::as_str) {
                        bail!(
                            "Claude Code could not start a usage reading: {}",
                            sanitize_usage_text(error)
                        );
                    }
                    account = response.pointer("/response/account").cloned();
                }
                Some(CLAUDE_USAGE_REQUEST_ID) => {
                    return Ok(ClaudeUsageAnswers {
                        account,
                        usage: response.clone(),
                    });
                }
                _ => {}
            }
        }
        ensure!(
            pending.len() <= MAX_USAGE_PROTOCOL_MESSAGE_BYTES
                && read <= MAX_CLAUDE_USAGE_OUTPUT_BYTES,
            "Claude Code printed more than a usage answer before answering"
        );
        if !seeddesk_wait::ready(
            &output,
            seeddesk_wait::Interest::Readable,
            &CLAUDE_USAGE_READ.until(deadline),
        )
        .context("Claude Code's answer could not be waited for")?
        {
            bail!(
                "Claude Code did not report the account's usage within {} seconds",
                USAGE_READ_TIMEOUT.as_secs()
            );
        }
        let count = output
            .read(&mut buffer)
            .context("Claude Code's answer could not be read")?;
        if count == 0 {
            bail!("Claude Code ended before reporting the account's usage");
        }
        read += count;
        pending.extend_from_slice(&buffer[..count]);
    }
}

/// Require a fresh, fully recognized get_usage response (failing on CLI-cached copies lacking
/// limits or unknown schema changes so stale readings stay labelled); managed marks added accounts
/// re-authenticated via Settings.
pub fn claude_cli_usage_windows(
    answers: &ClaudeUsageAnswers,
    managed: bool,
) -> Result<Vec<UsageWindow>> {
    let unrecognised = |detail: &str| {
        anyhow::anyhow!("{detail}")
            .context("Claude Code answered in a form SeedDesk does not recognise")
    };
    let usage = &answers.usage;
    match usage.get("subtype").and_then(Value::as_str) {
        Some("success") => {}
        Some("error") => bail!(
            "Claude Code could not read usage: {}",
            sanitize_usage_text(
                usage
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("it gave no reason")
            )
        ),
        _ => {
            return Err(unrecognised(
                "an answer that is neither a success nor an error",
            ))
        }
    }
    let answer = usage
        .get("response")
        .filter(|answer| answer.is_object())
        .ok_or_else(|| unrecognised("a success without an answer"))?;
    let available = answer
        .get("rate_limits_available")
        .and_then(Value::as_bool)
        .ok_or_else(|| unrecognised("no word on whether limits are available"))?;
    if !available {
        if answers
            .account
            .as_ref()
            .and_then(|account| account.get("apiKeySource"))
            .is_some()
        {
            bail!("Claude Code is set up with an API key, which has no subscription usage");
        }
        if managed {
            bail!("This Claude account is not signed in · press Sign in again in Settings");
        }
        bail!("Claude Code is not signed in to a Claude subscription · run claude auth login");
    }
    let limits = match answer.get("rate_limits") {
        Some(Value::Null) => bail!("Claude did not answer, and no recent reading was saved"),
        Some(limits @ Value::Object(_)) => limits,
        _ => return Err(unrecognised("limits that are not an object")),
    };
    let Some(windows) = limits.get("limits") else {
        bail!("Claude did not answer; only an older saved reading was offered");
    };
    let windows = windows
        .as_array()
        .filter(|windows| !windows.is_empty())
        .ok_or_else(|| unrecognised("no limit windows"))?;
    for window in windows {
        let recognised = window.get("kind").and_then(Value::as_str).is_some()
            && window.get("percent").and_then(Value::as_f64).is_some()
            && match window.get("resets_at") {
                None | Some(Value::Null) => true,
                Some(Value::String(text)) => parse_rfc3339_unix_ms(text).is_ok(),
                Some(_) => false,
            };
        if !recognised {
            return Err(unrecognised(
                "a limit window without a kind, share or readable reset",
            ));
        }
    }
    claude_usage_windows(limits).map_err(|error| unrecognised(&format!("{error:#}")))
}

/// Three dot-separated release numbers from `version`, reading the leading
/// ASCII digits of each component so pre-release or build suffixes on the
/// patch number are ignored.
pub fn claude_release_numbers(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.');
    let mut release = [0_u32; 3];
    for number in &mut release {
        let part = parts.next()?;
        let end = part
            .find(|character: char| !character.is_ascii_digit())
            .unwrap_or(part.len());
        *number = part[..end].parse().ok()?;
    }
    Some(release)
}

pub fn claude_cli_release(version: &str) -> Option<[u32; 3]> {
    let version = version.trim().strip_suffix(" (Claude Code)")?;
    claude_release_numbers(version)
}

pub fn require_claude_usage_version(version: &str) -> Result<()> {
    let [major, minor, patch] = CLAUDE_USAGE_MINIMUM_VERSION;
    let release = claude_cli_release(version)
        .with_context(|| format!("Claude Code did not name its version (it said {version:?})"))?;
    ensure!(
        release >= CLAUDE_USAGE_MINIMUM_VERSION,
        "Claude Code {}.{}.{} is too old to read usage · update it to {major}.{minor}.{patch} or newer",
        release[0],
        release[1],
        release[2]
    );
    Ok(())
}

/// Enforce CLAUDE_USAGE_MINIMUM_VERSION here too in case a CLI predates setup checks or was
/// replaced; cache the verdict by executable identity so unchanged binaries spawn no extra process.
fn require_claude_usage_release(executable: &Path) -> Result<()> {
    type Verdict = (PathBuf, (u64, u64, u64, i64, i64), Result<(), String>);
    static CHECKED: std::sync::Mutex<Option<Verdict>> = std::sync::Mutex::new(None);
    let metadata =
        fs::metadata(executable).with_context(|| format!("inspect {}", executable.display()))?;
    let identity = (
        metadata.dev(),
        metadata.ino(),
        metadata.size(),
        metadata.mtime_nsec(),
        metadata.mtime(),
    );
    let checked = CHECKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some((path, file, verdict)) = checked {
        if path == executable && file == identity {
            return verdict.map_err(anyhow::Error::msg);
        }
    }
    let mut command = Command::new(executable);
    command
        .arg("--version")
        .env("PATH", crate::provider_search_path(executable)?);
    let output = crate::bounded_command_output(
        &mut command,
        "check the Claude Code version",
        USAGE_READ_TIMEOUT,
        4096,
    )?;
    ensure!(
        output.status.success(),
        "Claude Code could not say which version it is"
    );
    let verdict = require_claude_usage_version(&String::from_utf8_lossy(&output.stdout))
        .map_err(|error| error.to_string());
    *CHECKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some((executable.to_path_buf(), identity, verdict.clone()));
    verdict.map_err(anyhow::Error::msg)
}

pub fn claude_usage_windows(response: &Value) -> Result<Vec<UsageWindow>> {
    let limits = response
        .get("limits")
        .and_then(Value::as_array)
        .context("Claude reported no metered limits at all")?;
    let mut windows = Vec::new();
    for limit in limits {
        let Some(used_percent) = limit.get("percent").and_then(Value::as_f64) else {
            continue;
        };
        let scope = limit
            .pointer("/scope/model/display_name")
            .and_then(Value::as_str)
            .map(sanitize_usage_text)
            .filter(|name| !name.is_empty());
        let label = claude_window_label(
            limit
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        windows.push(UsageWindow {
            label,
            scope,
            used_percent: clamp_used_percent(used_percent),
            resets_at_unix_ms: limit
                .get("resets_at")
                .and_then(Value::as_str)
                .and_then(|text| parse_rfc3339_unix_ms(text).ok()),
        });
    }
    if windows.is_empty() {
        bail!("Claude reported no metered limit window");
    }
    Ok(order_usage_windows(windows))
}

/// Map Claude limit kind to its window label; weekly_scoped spans the same week as weekly_all,
/// separated only by scope.
pub fn claude_window_label(kind: &str) -> String {
    match kind {
        "session" => CLAUDE_SESSION_LABEL.to_owned(),
        "weekly_all" | "weekly_scoped" => WEEKLY_WINDOW_LABEL.to_owned(),
        "" => "limit".to_owned(),
        // A kind this build has no name of its own for is still metered, and
        // is shown as the words of its name rather than as the protocol's
        // underscored token.
        other => sanitize_usage_text(&other.replace('_', " ")),
    }
}

pub fn usage_window_label(minutes: Option<u64>) -> String {
    match minutes {
        Some(10080) => "weekly".to_owned(),
        Some(1440) => "daily".to_owned(),
        Some(minutes) if minutes >= 60 && minutes % 60 == 0 => format!("{}h", minutes / 60),
        Some(minutes) => format!("{minutes}m"),
        None => "limit".to_owned(),
    }
}

/// Sort windows subscription-wide first (model sub-limits do not reflect overall remaining
/// allowance), then most-consumed first, with ties broken by name so unchanged readings never
/// shuffle or repaint.
pub fn order_usage_windows(mut windows: Vec<UsageWindow>) -> Vec<UsageWindow> {
    windows.sort_by(|left, right| {
        left.scope
            .is_some()
            .cmp(&right.scope.is_some())
            .then_with(|| right.used_percent.cmp(&left.used_percent))
            .then_with(|| left.label.cmp(&right.label))
            .then_with(|| left.scope.cmp(&right.scope))
    });
    windows.truncate(MAX_USAGE_WINDOWS);
    windows
}

pub fn clamp_used_percent(used_percent: f64) -> u32 {
    if used_percent >= 100.0 {
        return 100;
    }
    if used_percent.is_nan() || used_percent <= 0.0 {
        return 0;
    }
    // Inside (0, 100) by the two bounds above, so the cast is exact.
    used_percent.round() as u32
}

pub fn sanitize_usage_text(text: &str) -> String {
    sanitize_bounded_text(text, MAX_USAGE_TEXT_CHARACTERS)
}

pub fn sanitize_bounded_text(text: &str, limit: usize) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// Parse an RFC 3339 reset timestamp from Claude into Unix ms, requiring full date, time, and Z or
/// numeric offset so a partially parsed timestamp cannot render a wrong countdown.
pub fn parse_rfc3339_unix_ms(text: &str) -> Result<u64> {
    let text = text.trim();
    let (date, rest) = text
        .split_once(['T', 't'])
        .context("an RFC 3339 timestamp separates its date and time with T")?;
    let (year, month, day) = {
        let mut parts = date.split('-');
        let year: i64 = parts
            .next()
            .context("an RFC 3339 date names a year")?
            .parse()
            .context("an RFC 3339 year is a number")?;
        let month: u32 = parts
            .next()
            .context("an RFC 3339 date names a month")?
            .parse()
            .context("an RFC 3339 month is a number")?;
        let day: u32 = parts
            .next()
            .context("an RFC 3339 date names a day")?
            .parse()
            .context("an RFC 3339 day is a number")?;
        if parts.next().is_some() {
            bail!("an RFC 3339 date names exactly a year, a month, and a day");
        }
        (year, month, day)
    };
    let (clock, offset_seconds) = split_rfc3339_offset(rest)?;
    let (hour, minute, second) = {
        let mut parts = clock.split(':');
        let hour: i64 = parts
            .next()
            .context("an RFC 3339 time names an hour")?
            .parse()
            .context("an RFC 3339 hour is a number")?;
        let minute: i64 = parts
            .next()
            .context("an RFC 3339 time names a minute")?
            .parse()
            .context("an RFC 3339 minute is a number")?;
        let seconds_field = parts.next().context("an RFC 3339 time names a second")?;
        if parts.next().is_some() {
            bail!("an RFC 3339 time names exactly an hour, a minute, and a second");
        }
        // A fraction of a second is finer than any countdown drawn from it.
        let whole = seconds_field
            .split_once('.')
            .map_or(seconds_field, |(whole, _)| whole);
        let second: i64 = whole.parse().context("an RFC 3339 second is a number")?;
        (hour, minute, second)
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        bail!("an RFC 3339 date names a real month and day");
    }
    if !(0..24).contains(&hour) || !(0..60).contains(&minute) || !(0..=60).contains(&second) {
        bail!("an RFC 3339 time names a real hour, minute, and second");
    }
    let seconds = days_from_civil(year, month, day)
        .saturating_mul(86_400)
        .saturating_add(hour * 3600 + minute * 60 + second)
        .saturating_sub(offset_seconds);
    u64::try_from(seconds.saturating_mul(1000))
        .context("an RFC 3339 timestamp before the epoch is not a reset")
}

/// Split an RFC 3339 time from the zone offset it is given in, and turn that
/// offset into the seconds the clock runs ahead of UTC.
pub fn split_rfc3339_offset(rest: &str) -> Result<(&str, i64)> {
    if let Some(clock) = rest.strip_suffix(['Z', 'z']) {
        return Ok((clock, 0));
    }
    let sign_at = rest
        .rfind(['+', '-'])
        .context("an RFC 3339 timestamp names its zone offset")?;
    let (clock, offset) = rest.split_at(sign_at);
    let negative = offset.starts_with('-');
    let (hours, minutes) = offset[1..]
        .split_once(':')
        .context("an RFC 3339 zone offset is written as hours and minutes")?;
    let hours: i64 = hours
        .parse()
        .context("an RFC 3339 zone offset names whole hours")?;
    let minutes: i64 = minutes
        .parse()
        .context("an RFC 3339 zone offset names whole minutes")?;
    if !(0..=23).contains(&hours) || !(0..=59).contains(&minutes) {
        bail!("an RFC 3339 zone offset names a real hour and minute");
    }
    let seconds = hours * 3600 + minutes * 60;
    Ok((clock, if negative { -seconds } else { seconds }))
}

pub use seeddesk_mutator_paint::days_from_civil;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsagePolling {
    /// This window offers to take the duty over whenever it is free, which
    /// is what every window does until one of them holds it.
    Offering,
    /// This window holds the provider-reading duty and publishes both capacity
    /// and presentation facts.
    Reading,
    /// This window could not take the duty up and has stopped offering to.
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UsageReading {
    Pending,
    Published(Box<UsageSnapshot>, Option<u64>, Option<String>),
    Unreadable(String),
}

/// One drawn row of the usage panel, resolved from the published reading so
/// that the renderer draws exactly what the window last decided and a repaint
/// is owed exactly when that decision changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageSubmeter {
    pub label: String,
    pub remaining_percent: u32,
    /// Remaining fraction of this submeter's own window before reset, or None when it shares the
    /// row's window; Codex and Claude week and session windows reset independently.
    pub reset_remaining_percent: Option<u32>,
    /// When this meter's own window starts over, for a meter that runs one.
    /// Empty for a meter answered for by the row's own line.
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageRow {
    pub backend: Backend,
    pub account_label: Option<String>,
    pub security: Option<crate::SecurityAccountStatus>,
    /// Account identity opened by "Open in CLI"; None when the row does not represent a single
    /// listed account (unreadable list, merged accounts, or none listed).
    pub account: Option<String>,
    pub limit_resets_available: Option<u64>,
    pub credits_balance: Option<String>,
    /// The last observed share, advanced past a reported reset if necessary.
    /// Absent when no successful reading is available.
    pub remaining_percent: Option<u32>,
    /// Remaining fraction of the limit's window before reset (100 = right edge, window just began;
    /// 0 = left edge, resetting now), or None if undated or window duration is unknown.
    pub reset_remaining_percent: Option<u32>,
    pub detail: String,
    /// Provider's name for the row's single window, kept separate from detail for the hover card;
    /// empty for multi-submeter rows or rows without a reading.
    pub window: String,
    /// Whether `detail` reports a failure rather than a limit.
    pub failed: bool,
    /// Why this row is an estimate, including when it was last updated.
    /// The heading draws a warning and the hover card explains it.
    pub stale: Option<String>,
    /// Side-by-side limits for multi-window providers (Codex/Claude week and session); empty for
    /// single-limit providers, which render remaining_percent directly.
    pub submeters: Vec<UsageSubmeter>,
}

impl UsageRow {
    /// Heading combining provider and account label when present, since Claude and Codex can share
    /// account names across multiple connected accounts.
    pub fn heading(&self) -> String {
        match &self.account_label {
            Some(account) => format!("{} · {account}", self.backend.label()),
            None => self.backend.label().to_owned(),
        }
    }
}

pub fn usage_rows(reading: &UsageReading, now_unix_ms: u64) -> Vec<UsageRow> {
    Backend::ACCOUNT_BACKED
        .into_iter()
        .map(|backend| usage_row(backend, reading, now_unix_ms))
        .collect()
}

pub fn usage_stale_text(read_unix_ms: u64, now_unix_ms: u64) -> String {
    let age = usage_span_text(now_unix_ms.saturating_sub(read_unix_ms)).map_or_else(
        || "less than a minute ago".to_owned(),
        |span| format!("{span} ago"),
    );
    let at = crate::local_civil_time(read_unix_ms).map_or_else(String::new, |at| {
        format!(
            " on {:04}-{:02}-{:02} at {:02}:{:02}",
            at.year, at.month, at.day, at.hour, at.minute
        )
    });
    format!("Usage is stale. Last updated {age}{at}. Countdowns advance locally; reset estimates assume no further usage.")
}

/// Stale-age warning including why re-reading failed; a failed reading is never presented as
/// current.
pub fn usage_warning_text(
    usage: &seeddesk_workflow::provider_usage::ProviderUsage,
    read_unix_ms: u64,
    now_unix_ms: u64,
) -> String {
    let stale = usage_stale_text(read_unix_ms, now_unix_ms);
    match &usage.failure {
        Some(failure) => format!(
            "Usage can't be read right now: {}. {stale}",
            failure.detail.trim_end_matches('.')
        ),
        None => stale,
    }
}

fn usage_reset_passed(window: &UsageWindow, now_unix_ms: u64) -> bool {
    window
        .resets_at_unix_ms
        .is_some_and(|reset| now_unix_ms >= reset)
}

fn usage_remaining_percent(window: &UsageWindow, now_unix_ms: u64) -> u32 {
    if usage_reset_passed(window, now_unix_ms) {
        // A reported reset releases the old usage. No new activity or next
        // reset date can be inferred; this is only a labelled UI estimate.
        100
    } else {
        100_u32.saturating_sub(window.used_percent)
    }
}

fn usage_countdown(resets_at: u64, now: u64, compact: bool) -> String {
    if now >= resets_at {
        "reset passed".to_owned()
    } else if compact {
        usage_time_left_text(resets_at - now)
    } else {
        usage_reset_text(resets_at - now)
    }
}

pub fn usage_row(backend: Backend, reading: &UsageReading, now_unix_ms: u64) -> UsageRow {
    let usage_provider = backend.usage_provider();
    let pending = |detail: &str| UsageRow {
        backend,
        security: None,
        account_label: None,
        account: None,
        limit_resets_available: None,
        credits_balance: None,
        remaining_percent: None,
        reset_remaining_percent: None,
        detail: detail.to_owned(),
        window: String::new(),
        failed: false,
        stale: None,
        submeters: Vec::new(),
    };
    // Failed rows omit shares and meters so detail can state the actionable repair reason without
    // wasting space on "unavailable".
    let failed = |detail: &str| UsageRow {
        backend,
        security: None,
        account_label: None,
        account: None,
        limit_resets_available: None,
        credits_balance: None,
        remaining_percent: None,
        reset_remaining_percent: None,
        detail: detail.to_owned(),
        window: String::new(),
        failed: true,
        stale: None,
        submeters: Vec::new(),
    };
    match reading {
        UsageReading::Pending => pending("reading"),
        UsageReading::Unreadable(detail) => failed(detail),
        UsageReading::Published(snapshot, codex_limit_resets_available, codex_credits_balance) => {
            let provider = snapshot.provider(usage_provider);
            let Some(window) = answering_window(backend, &provider.windows) else {
                return provider
                    .failure
                    .as_ref()
                    .map_or_else(|| pending("reading"), |failure| failed(&failure.detail));
            };
            let Some(read_unix_ms) = provider.read_unix_ms else {
                return pending("reading");
            };
            let age = now_unix_ms.saturating_sub(read_unix_ms);
            let displayed_windows = || {
                provider
                    .windows
                    .iter()
                    .filter(|window| backend != Backend::Codex || window.scope.is_none())
            };
            let reset_passed =
                displayed_windows().any(|window| usage_reset_passed(window, now_unix_ms));
            let stale = (provider.failure.is_some() || age > USAGE_STALE_AFTER_MS || reset_passed)
                .then(|| usage_warning_text(provider, read_unix_ms, now_unix_ms));
            if let Some(submeters) = usage_submeters(displayed_windows(), now_unix_ms) {
                return UsageRow {
                    backend,
                    security: None,
                    account_label: None,
                    account: None,
                    limit_resets_available: if backend == Backend::Codex {
                        *codex_limit_resets_available
                    } else {
                        None
                    },
                    credits_balance: if backend == Backend::Codex {
                        codex_credits_balance.clone()
                    } else {
                        None
                    },
                    remaining_percent: None,
                    reset_remaining_percent: None,
                    // Each meter names its own window's reset, so the row
                    // has nothing left to say for both of them at once.
                    detail: String::new(),
                    window: String::new(),
                    failed: false,
                    stale,
                    submeters,
                };
            }
            UsageRow {
                backend,
                security: None,
                account_label: None,
                account: None,
                limit_resets_available: if backend == Backend::Codex {
                    *codex_limit_resets_available
                } else {
                    None
                },
                credits_balance: if backend == Backend::Codex {
                    codex_credits_balance.clone()
                } else {
                    None
                },
                remaining_percent: Some(usage_remaining_percent(window, now_unix_ms)),
                reset_remaining_percent: usage_reset_remaining_percent(window, now_unix_ms),
                detail: if matches!(backend, Backend::Claude | Backend::Gemini)
                    || codex_credits_balance.is_some()
                {
                    compact_usage_detail(window, now_unix_ms)
                } else {
                    usage_detail(window, now_unix_ms)
                },
                window: usage_panel_label(window),
                failed: false,
                stale,
                submeters: Vec::new(),
            }
        }
    }
}

/// Build side-by-side submeters for multi-window providers (Codex subscription windows; Claude
/// subscription plus dynamic model limits), ordered account-wide then longer-window first,
/// returning None for single-window readings.
pub fn usage_submeters<'a>(
    windows: impl IntoIterator<Item = &'a UsageWindow>,
    now_unix_ms: u64,
) -> Option<Vec<UsageSubmeter>> {
    let mut ordered: Vec<&UsageWindow> = windows.into_iter().collect();
    if ordered.len() < 2 {
        return None;
    }
    ordered.sort_by_key(|window| {
        (
            window.scope.is_some(),
            cmp::Reverse(usage_window_duration_ms(&window.label).unwrap_or(0)),
        )
    });
    Some(
        ordered
            .into_iter()
            .map(|window| UsageSubmeter {
                label: usage_panel_label(window),
                remaining_percent: usage_remaining_percent(window, now_unix_ms),
                reset_remaining_percent: usage_reset_remaining_percent(window, now_unix_ms),
                detail: window
                    .resets_at_unix_ms
                    .map_or_else(String::new, |resets_at| {
                        usage_countdown(resets_at, now_unix_ms, true)
                    }),
            })
            .collect(),
    )
}

/// The window and a compact reset countdown, leaving room beside it for
/// account facts, as beneath Claude's narrow per-category meters.
fn compact_usage_detail(window: &UsageWindow, now_unix_ms: u64) -> String {
    match window.resets_at_unix_ms {
        Some(resets_at) => format!(
            "{} · {}",
            usage_panel_label(window),
            usage_countdown(resets_at, now_unix_ms, true)
        ),
        None => usage_panel_label(window),
    }
}

/// What the usage panel writes for one limit: the model when a window is
/// scoped to one, otherwise the window's own name. Combining both ("weekly
/// Fable") overflows the narrow submeter column and truncates to "weekl…".
fn usage_panel_label(window: &UsageWindow) -> String {
    window.scope.clone().unwrap_or_else(|| window.label.clone())
}

pub fn usage_detail(window: &UsageWindow, now_unix_ms: u64) -> String {
    match window.resets_at_unix_ms {
        Some(resets_at) => format!(
            "{} · {}",
            usage_panel_label(window),
            usage_countdown(resets_at, now_unix_ms, false)
        ),
        None => usage_panel_label(window),
    }
}

/// Format a span at the coarsest meaningful unit (days for week-scale, minutes inside an hour),
/// returning None below one minute.
pub fn usage_span_text(milliseconds: u64) -> Option<String> {
    let minutes = milliseconds / 60_000;
    let (days, hours, minutes) = (minutes / 1440, minutes % 1440 / 60, minutes % 60);
    if days > 0 {
        return Some(if hours > 0 {
            format!("{days}d {hours}h")
        } else {
            format!("{days}d")
        });
    }
    if hours > 0 {
        return Some(if minutes > 0 {
            format!("{hours}h {minutes}m")
        } else {
            format!("{hours}h")
        });
    }
    (minutes > 0).then(|| format!("{minutes}m"))
}

pub fn usage_reset_text(remaining_ms: u64) -> String {
    usage_span_text(remaining_ms).map_or_else(
        || "resetting".to_owned(),
        |span| format!("resets in {span}"),
    )
}

/// The reset countdown without a prose preamble, for Claude's narrow
/// per-category columns.
fn usage_time_left_text(remaining_ms: u64) -> String {
    usage_span_text(remaining_ms).unwrap_or_else(|| "resetting".to_owned())
}

/// How long the named limit window runs, when the label itself is enough to
/// know. Codex and Claude name weeks, days, hours, and Claude's five-hour
/// session.
pub fn usage_window_duration_ms(label: &str) -> Option<u64> {
    const MINUTE_MS: u64 = 60_000;
    const HOUR_MS: u64 = 60 * MINUTE_MS;
    const DAY_MS: u64 = 24 * HOUR_MS;
    match label {
        "weekly" => Some(7 * DAY_MS),
        "daily" => Some(DAY_MS),
        "session" => Some(5 * HOUR_MS),
        other => {
            if let Some(hours) = other
                .strip_suffix('h')
                .and_then(|text| text.parse::<u64>().ok())
            {
                return Some(hours.saturating_mul(HOUR_MS));
            }
            if let Some(minutes) = other
                .strip_suffix('m')
                .and_then(|text| text.parse::<u64>().ok())
            {
                return Some(minutes.saturating_mul(MINUTE_MS));
            }
            None
        }
    }
}

pub fn usage_reset_remaining_percent(window: &UsageWindow, now_unix_ms: u64) -> Option<u32> {
    let resets_at = window.resets_at_unix_ms?;
    let duration_ms = usage_window_duration_ms(&window.label)?;
    if duration_ms == 0 {
        return None;
    }
    let remaining_ms = resets_at.saturating_sub(now_unix_ms).min(duration_ms);
    Some(u32::try_from(remaining_ms.saturating_mul(100) / duration_ms).unwrap_or(100))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageTimeLine {
    pub label: String,
    /// Must match the meter's reset_remaining_percent so the hover card and reset marker never
    /// disagree; None when reset date or window length is unknown.
    pub left_percent: Option<u32>,
}

/// Return per-window time lines for the hover card, or an empty list when nothing was read so the
/// card does not cover the row's error message.
pub fn usage_time_lines(row: &UsageRow) -> Vec<UsageTimeLine> {
    if row.window.is_empty() {
        return row
            .submeters
            .iter()
            .map(|meter| UsageTimeLine {
                label: meter.label.clone(),
                left_percent: meter.reset_remaining_percent,
            })
            .collect();
    }
    vec![UsageTimeLine {
        label: row.window.clone(),
        left_percent: row.reset_remaining_percent,
    }]
}

pub fn usage_time_text(line: &UsageTimeLine) -> String {
    line.left_percent.map_or_else(
        || USAGE_HOVER_UNKNOWN.to_owned(),
        |percent| format!("{percent}%"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;
    use seeddesk_workflow::provider_usage::UsageProvider;
    use std::os::unix::fs::PermissionsExt;

    /// Uses a privately named interpreter so system Node on PATH cannot satisfy the dependency.
    fn linked_npm_codex(directory: &Path, server: PathBuf) -> PathBuf {
        use std::os::unix::fs::symlink;

        let prefix = directory.join("node-installation");
        let bin = prefix.join("bin");
        let cli = prefix.join("lib/node_modules/codex/bin/codex.js");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(cli.parent().unwrap()).unwrap();
        fs::rename(server, bin.join("codex-server")).unwrap();
        let interpreter = bin.join("seeddesk-test-codex-node");
        // Like Node, consume the script filename before passing the CLI's
        // arguments to the server. The fixture checks app-server is first.
        seeddesk_atomic_file::write(
            &interpreter,
            b"#!/bin/sh\nshift\nexec \"${0%/*}/codex-server\" \"$@\"\n",
        )
        .unwrap();
        fs::set_permissions(&interpreter, fs::Permissions::from_mode(0o700)).unwrap();
        symlink("seeddesk-test-codex-node", bin.join("node")).unwrap();
        seeddesk_atomic_file::write(&cli, b"#!/usr/bin/env seeddesk-test-codex-node\n").unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        let launcher = directory.join("codex");
        symlink(cli, &launcher).unwrap();
        launcher
    }

    #[test]
    fn codex_usage_readers_use_the_launchers_node_installation() {
        let temporary = tempfile::tempdir().unwrap();
        let home = temporary.path().join("profile");
        let managed_home = home.join("seeddesk-accounts/account");
        fs::create_dir_all(&managed_home).unwrap();
        let server = crate::accounts::tests::fake_account_server(temporary.path(), "normal");
        let launcher = linked_npm_codex(temporary.path(), server);
        for (profile, managed) in [(&home, false), (&managed_home, true)] {
            let reading = crate::read_codex_account(&launcher, profile, managed).unwrap();
            assert!(!reading.windows.is_empty());
        }

        let directory = temporary.path().join("unlisted");
        fs::create_dir(&directory).unwrap();
        let response = json!({"id": CODEX_USAGE_REQUEST_ID, "result": codex_rate_limits_result()});
        let server = fake_codex_app_server(&directory, &response.to_string());
        let launcher = linked_npm_codex(&directory, server);
        assert_eq!(
            read_codex_usage(&launcher).unwrap().windows,
            codex_usage_windows(&response["result"]).unwrap()
        );
    }

    #[test]
    fn codex_account_readers_recover_from_an_unreachable_parent_directory() {
        seeddesk_test_seal::seal_test!();
        struct RestoreDirectory(PathBuf);
        impl Drop for RestoreDirectory {
            fn drop(&mut self) {
                std::env::set_current_dir(&self.0).unwrap();
            }
        }

        let temporary = tempfile::tempdir().unwrap();
        let home = temporary.path().join("profile");
        let managed_home = home.join("seeddesk-accounts/account");
        fs::create_dir_all(&managed_home).unwrap();
        let server = crate::accounts::tests::fake_account_server(temporary.path(), "normal");
        let account_launcher = temporary.path().join("account-launcher");
        let unlisted = temporary.path().join("unlisted");
        fs::create_dir(&unlisted).unwrap();
        let response = json!({"id": CODEX_USAGE_REQUEST_ID, "result": codex_rate_limits_result()});
        let usage_server = fake_codex_app_server(&unlisted, &response.to_string());
        let usage_launcher = temporary.path().join("usage-launcher");
        for (launcher, server) in [(&account_launcher, server), (&usage_launcher, usage_server)] {
            // Check os.getcwd() so an invalid cwd fails this test stand-in like real Codex.
            seeddesk_test_seal::descriptors::write_executable(
                launcher,
                format!(
                    "#!/usr/bin/python3\nimport os, sys\nos.getcwd()\nserver = {}\nos.execv(server, [server, *sys.argv[1:]])\n",
                    serde_json::to_string(&server).unwrap()
                )
                .as_bytes(),
            )
            .unwrap();
        }
        let removed = temporary.path().join("removed-working-directory");
        fs::create_dir(&removed).unwrap();
        let _restore = RestoreDirectory(std::env::current_dir().unwrap());
        std::env::set_current_dir(&removed).unwrap();
        fs::remove_dir(&removed).unwrap();
        assert_eq!(
            std::env::current_dir().unwrap_err().kind(),
            io::ErrorKind::NotFound
        );

        for (profile, managed) in [(&home, false), (&managed_home, true)] {
            let reading = crate::read_codex_account(&account_launcher, profile, managed).unwrap();
            assert!(!reading.windows.is_empty());
        }
        assert_eq!(
            read_codex_usage(&usage_launcher).unwrap().windows,
            codex_usage_windows(&response["result"]).unwrap()
        );
        assert!(
            std::env::current_dir().is_err(),
            "recovering each child must leave the parent's directory alone"
        );
    }

    #[test]
    fn codex_account_connection_reports_bounded_startup_diagnostics() {
        let temporary = tempfile::tempdir().unwrap();
        let executable = temporary.path().join("codex");
        seeddesk_atomic_file::write(
            &executable,
            b"#!/usr/bin/python3\nimport sys\nsys.stdin.readline()\nsys.stderr.write('Codex startup failed: missing interpreter\\n' + 'x' * 131072)\nsys.stderr.flush()\nsys.exit(1)\n",
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let error = crate::read_codex_account(&executable, temporary.path(), false)
            .err()
            .expect("the startup failure must be reported")
            .to_string();
        assert!(
            error.contains("Codex closed the account connection"),
            "{error}"
        );
        assert!(
            error.contains("Codex startup failed: missing interpreter"),
            "{error}"
        );
        assert!(
            error.len() < 1024,
            "diagnostics must be bounded: {}",
            error.len()
        );
    }

    /// Prevents an infinite self-wake loop: reading settings takes a lock and writes into the
    /// watched directory, so watcher events on unrelated sibling files must not trigger re-reads.
    #[test]
    fn unrelated_changes_beside_the_settings_never_make_the_poller_read_them_again() {
        let (_temporary, repository) = test_repository();
        let settings = crate::MutatorSettingsStore::open(&repository).unwrap();
        let directory = settings.path.parent().unwrap().to_owned();
        let mut wakes = UsageWakes::new(Some(
            seeddesk_wait::Paths::new([settings.path.clone()]).unwrap(),
        ));
        let reads = std::cell::Cell::new(0_usize);
        let look_over = |wakes: &mut UsageWakes, now: Instant, next: Option<Instant>| {
            let files_changed = wakes.files_changed();
            if !wakes.accounts_wanted(files_changed, now) {
                return false;
            }
            for provider in crate::AccountProvider::ALL {
                let _ = settings.require_usage_polling(provider.backend());
                reads.set(reads.get() + 1);
            }
            wakes.accounts_looked_over(next);
            true
        };
        let start = seeddesk_core::clock::behaviour();
        let next = start + USAGE_REFRESH_INTERVAL;
        assert!(
            look_over(&mut wakes, start, Some(next)),
            "the first pass looks the account lists over"
        );
        let first_reads = reads.get();
        for round in 0..3 {
            seeddesk_atomic_file::write(directory.join(format!("unrelated-{round}")), "sibling")
                .unwrap();
            // The sibling, and the lock the previous reads published into,
            // both wake the watch.
            wakes.wait(None);
            assert!(
                !look_over(&mut wakes, start, Some(next)),
                "an unrelated change in round {round} read the settings again"
            );
        }
        assert_eq!(reads.get(), first_reads);

        settings.set_usage_polling(Backend::Codex, false).unwrap();
        wakes.wait(None);
        assert!(look_over(&mut wakes, start, None));
        let changed_reads = reads.get();
        seeddesk_atomic_file::write(directory.join("unrelated-after"), "sibling").unwrap();
        wakes.wait(None);
        assert!(!look_over(&mut wakes, start, None));
        assert_eq!(reads.get(), changed_reads);

        // An added account's reading falling due is looked at without any
        // change to wake for.
        wakes.accounts_looked_over(Some(next));
        assert!(!wakes.accounts_wanted(false, start));
        assert!(wakes.accounts_wanted(false, next));
    }

    /// Signing in again in a terminal touches only the CLI's login file. The failed reading is then
    /// tried again within seconds, while what a failure itself writes never hastens the next try.
    #[test]
    fn a_changed_sign_in_brings_only_its_failed_usage_reading_forward() {
        seeddesk_test_seal::seal_test!();
        let temporary = tempfile::tempdir().unwrap();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        let added = "77777777777777777777777777777777";
        for (provider, login) in [
            (crate::AccountProvider::Codex, "auth.json"),
            (crate::AccountProvider::Claude, ".credentials.json"),
        ] {
            let home = temporary.path().join(provider.diagnostic_name());
            let profile = home.join("seeddesk-accounts").join(added);
            fs::create_dir_all(&profile).unwrap();
            fs::set_permissions(
                home.join("seeddesk-accounts"),
                fs::Permissions::from_mode(0o700),
            )
            .unwrap();
            let accounts = crate::AccountsStore::at(provider, home.clone());
            assert!(accounts.observed_paths().contains(&home.join(login)));
            let mut wakes = UsageWakes::new(Some(
                seeddesk_wait::Paths::new(accounts.observed_paths()).unwrap(),
            ));
            let index = Backend::ACCOUNT_BACKED
                .into_iter()
                .position(|backend| backend == provider.backend())
                .unwrap();
            let failed_at = seeddesk_core::clock::behaviour();
            let backoff = failed_at + USAGE_FAILURE_INTERVAL;
            let mut due = [Some(backoff); Backend::ACCOUNT_BACKED.len()];
            let key = (provider, added.to_owned());
            let mut account_due = BTreeMap::from([(key.clone(), backoff)]);
            let mut failed = FailedReadings::default();
            failed.settle(&accounts, crate::DEFAULT_ACCOUNT, false);
            failed.settle(&accounts, added, false);
            let look = |now,
                        due: &mut [Option<Instant>; Backend::ACCOUNT_BACKED.len()],
                        account_due: &mut BTreeMap<_, _>,
                        failed: &mut FailedReadings| {
                failed.retry_changed_sign_ins(now, due, account_due, |_| Ok(accounts.clone()));
            };

            // Recording the failure wakes the poller through the account list.
            seeddesk_atomic_file::write(home.join("seeddesk-accounts/accounts.json"), "{}")
                .unwrap();
            wakes.wait(None);
            assert!(wakes.files_changed());
            look(failed_at, &mut due, &mut account_due, &mut failed);
            assert_eq!(due, [Some(backoff); Backend::ACCOUNT_BACKED.len()]);
            assert_eq!(account_due[&key], backoff);

            clock.advance(Duration::from_secs(30));
            let signed_in = seeddesk_core::clock::behaviour();
            seeddesk_atomic_file::write(home.join(login), "signed in").unwrap();
            wakes.wait(None);
            assert!(wakes.files_changed(), "{login} is watched");
            look(signed_in, &mut due, &mut account_due, &mut failed);
            let retry = signed_in + USAGE_SIGN_IN_SETTLE;
            for (slot, at) in due.iter().enumerate() {
                let expected = if slot == index { retry } else { backoff };
                assert_eq!(*at, Some(expected), "{login}: slot {slot}");
            }
            assert_eq!(account_due[&key], backoff, "{login}: the other sign-in");

            // An added account signs in inside its own profile.
            seeddesk_atomic_file::write(profile.join(login), "signed in").unwrap();
            look(signed_in, &mut due, &mut account_due, &mut failed);
            assert_eq!(account_due[&key], retry);

            // The retry failed as well, and its CLI rewrote the login meanwhile.
            seeddesk_atomic_file::write(home.join(login), "refreshed").unwrap();
            failed.settle(&accounts, crate::DEFAULT_ACCOUNT, false);
            due[index] = Some(backoff);
            look(signed_in, &mut due, &mut account_due, &mut failed);
            assert_eq!(due[index], Some(backoff), "{login}: no retry of its own");

            // A provider nobody polls stays that way, and a reading that
            // worked leaves its ordinary schedule alone.
            due[index] = None;
            seeddesk_atomic_file::write(home.join(login), "again").unwrap();
            look(signed_in, &mut due, &mut account_due, &mut failed);
            assert_eq!(due[index], None);
            failed.settle(&accounts, crate::DEFAULT_ACCOUNT, true);
            due[index] = Some(backoff);
            seeddesk_atomic_file::write(home.join(login), "and again").unwrap();
            look(signed_in, &mut due, &mut account_due, &mut failed);
            assert_eq!(due[index], Some(backoff));
        }
    }

    #[test]
    fn usage_polling_reads_the_current_cli_for_default_and_connected_accounts() {
        let (temporary, repository) = test_repository();
        let settings = crate::MutatorSettingsStore::open(&repository).unwrap();
        let executables = AgentExecutables {
            codex: temporary.path().join("missing-startup-codex"),
            claude: temporary.path().join("missing-startup-claude"),
            gemini: temporary.path().join("missing-startup-agy"),
            pi: temporary.path().join("missing-startup-pi"),
            rediscover: false,
        };
        // The CLI login's reading needs no configured account list.
        let response = json!({"id": CODEX_USAGE_REQUEST_ID, "result": codex_rate_limits_result()});
        let executable = fake_codex_app_server(temporary.path(), &response.to_string());
        settings
            .set_provider_path(Backend::Codex, Some(executable))
            .unwrap();
        let reading =
            read_usage(&executables, &settings, Backend::Codex, read_codex_usage).unwrap();
        assert_eq!(
            reading.windows,
            codex_usage_windows(&response["result"]).unwrap()
        );

        // Both the listed CLI login and an added account use the same saved
        // choice, even when it changes after polling has already begun.
        let home = temporary.path().join("codex");
        let managed_home = home.join("seeddesk-accounts").join("account");
        fs::create_dir_all(&managed_home).unwrap();
        for (mode, used_percent) in [("normal", 95), ("reset", 100)] {
            let directory = temporary.path().join(mode);
            fs::create_dir(&directory).unwrap();
            let executable = crate::accounts::tests::fake_account_server(&directory, mode);
            settings
                .set_provider_path(Backend::Codex, Some(executable))
                .unwrap();
            for (profile, managed) in [(&home, false), (&managed_home, true)] {
                let reading = read_usage(&executables, &settings, Backend::Codex, |executable| {
                    crate::read_codex_account(executable, profile, managed)
                })
                .unwrap();
                let windows = reading.windows;
                assert_eq!(
                    windows
                        .iter()
                        .find(|window| window.label == WEEKLY_WINDOW_LABEL)
                        .unwrap()
                        .used_percent,
                    used_percent,
                    "{mode}: the current CLI must read the {managed} profile"
                );
            }
        }
    }

    #[test]
    fn account_polling_refuses_relative_provider_paths_before_starting_a_process() {
        let executable = Path::new("an-unconfigured-relative-provider");
        let message = read_codex_usage(executable)
            .expect_err("relative Codex path")
            .to_string();
        assert!(message.contains("Codex"), "{message}");
        assert!(message.contains("absolute executable path"), "{message}");
    }

    #[test]
    fn a_figure_that_is_not_a_number_is_not_money() {
        let mut spend = ChatSpend::default();
        assert!(!spend.add_claude_usd(f64::NAN));
        assert!(!spend.add_claude_usd(f64::INFINITY));
        assert!(!spend.add_claude_usd(-1.0));
        assert!(!spend.recorded(), "nothing reported, nothing shown");
        assert_eq!(spend.label(), None);
    }

    /// One `thread/tokenUsage/updated` notification, in the exact shape the
    /// Codex app server sends: the thread's cumulative usage under `total`,
    /// and the last model request's under `last`.
    fn codex_usage_notification(total: Value, last: Value) -> Value {
        json!({
            "method": "thread/tokenUsage/updated",
            "params": {
                "threadId": "01931ab7-7a90-7ee0-8000-000000000001",
                "turnId": "01931ab7-7a90-7ee0-8000-000000000002",
                "tokenUsage": {"total": total, "last": last, "modelContextWindow": 121600}
            }
        })
    }

    fn codex_usage_counts(input: u64, cached: u64, output: u64, reasoning: u64) -> Value {
        json!({
            "totalTokens": input + output,
            "inputTokens": input,
            "cachedInputTokens": cached,
            "cacheWriteInputTokens": 0,
            "outputTokens": output,
            "reasoningOutputTokens": reasoning
        })
    }

    #[test]
    fn codex_reports_the_threads_whole_usage_and_the_last_requests() {
        let message = codex_usage_notification(
            codex_usage_counts(24359, 16768, 74, 59),
            codex_usage_counts(12188, 12032, 24, 16),
        );
        assert_eq!(
            codex_token_totals(&message),
            Some(CodexTokenTotals {
                input: 24359,
                cached_input: 16768,
                output: 74,
            }),
            "the thread's cumulative total is the figure, not one request's"
        );
        assert_eq!(
            codex_token_totals(&json!({"method": "thread/tokenUsage/updated"})),
            None,
            "a notification without the declared counts prices nothing"
        );
    }

    #[test]
    fn codex_usage_is_priced_from_the_models_published_rates() {
        let totals = CodexTokenTotals {
            input: 24359,
            cached_input: 16768,
            output: 74,
        };
        // The uncached share of the input at the input rate, the cached share
        // at the cached rate, and the output at the output rate.
        let expected = (7591.0 * 1.75 + 16768.0 * 0.175 + 74.0 * 14.0) / 1_000_000.0;
        assert!(
            (totals.priced(AgentModel::CodexSpark.token_rates().unwrap()) - expected).abs() < 1e-12
        );
        assert!(
            totals.priced(AgentModel::CodexAstra.token_rates().unwrap())
                > totals.priced(AgentModel::CodexSpark.token_rates().unwrap()),
            "the flagship costs more than the budget model for the same work"
        );
        assert_eq!(
            AgentModel::CodexAstra.token_rates().unwrap(),
            TokenRates {
                input: 10.0,
                cached_input: 1.0,
                output: 50.0,
                cache_creation: 10.0,
                cache_creation_1h: 10.0,
            },
            "Astra uses OpenAI's published standard rates"
        );
        let luna = AgentModel::CodexLuna.token_rates().unwrap();
        assert_eq!(
            luna,
            TokenRates {
                input: 0.2,
                cached_input: 0.02,
                output: 1.2,
                cache_creation: 0.2,
                cache_creation_1h: 0.2,
            },
            "Luna uses OpenAI's published standard rates"
        );
        assert!(
            totals.priced(AgentModel::CodexSpark.token_rates().unwrap()) > totals.priced(luna),
            "Luna is the cheaper Codex budget model for the same work"
        );
        let mut spend = ChatSpend::default();
        assert!(
            !spend.price_codex_usage(AgentModel::ClaudeOpus, totals, 0.0),
            "a Claude model's rates never price a Codex thread"
        );
        assert!(!spend.recorded());
    }

    fn claude_call_usd(usage: Value, model: AgentModel) -> f64 {
        ClaudeCallUsage::from_report(&usage).priced(model).unwrap()
    }

    #[test]
    fn claude_calls_are_priced_the_way_the_claude_cli_prices_them() {
        let close = |actual: f64, expected: f64| (actual - expected).abs() < 1e-9;
        // Opus 5 at $5 input and $25 output per million, reading its cache at
        // a tenth of input and writing it for an hour at twice input.
        let opus = claude_call_usd(
            claude_usage(2_000, 40_000, 1_000_000, 0, 100_000),
            AgentModel::ClaudeOpus,
        );
        assert!(close(opus, 0.01 + 1.00 + 0.50 + 1.00), "{opus}");
        // The default five-minute write costs a quarter more than input.
        let five_minutes =
            claude_call_usd(claude_usage(0, 0, 0, 80_000, 0), AgentModel::ClaudeOpus);
        assert!(close(five_minutes, 0.50), "{five_minutes}");
        // Opus 5.5 at $4 input and $20 output, reading its cache at a flat
        // $0.20 rather than at a tenth of input, and writing it for an hour at
        // twice input.
        let opus55 = claude_call_usd(
            claude_usage(2_000, 40_000, 1_000_000, 0, 100_000),
            AgentModel::ClaudeOpus55,
        );
        assert!(close(opus55, 0.008 + 0.80 + 0.20 + 0.80), "{opus55}");
        // Sonnet 5 at $2 and $10.
        let sonnet = claude_call_usd(
            claude_usage(1_000_000, 100_000, 0, 0, 0),
            AgentModel::ClaudeSonnet,
        );
        assert!(close(sonnet, 2.0 + 1.0), "{sonnet}");
        // Fable 5.1 reads its cache at a flat $0.25, where Fable 5 reads it at
        // a tenth of the same $10 input.
        let reads = claude_usage(0, 0, 1_000_000, 0, 0);
        assert!(close(
            claude_call_usd(reads.clone(), AgentModel::ClaudeFable51),
            0.25
        ));
        assert!(close(claude_call_usd(reads, AgentModel::ClaudeFable), 1.0));
        let writes = claude_usage(0, 0, 0, 80_000, 100_000);
        assert!(close(
            claude_call_usd(writes, AgentModel::ClaudeFable51),
            1.00 + 2.00
        ));

        // The CLI's own surcharges: fast mode doubles Opus 5, inference kept
        // in the United States costs a tenth more, and a web search is a cent.
        let mut fast = claude_usage(2_000, 40_000, 1_000_000, 0, 100_000);
        fast["speed"] = json!("fast");
        assert!(close(
            claude_call_usd(fast.clone(), AgentModel::ClaudeOpus),
            2.0 * opus
        ));
        assert!(close(
            claude_call_usd(fast.clone(), AgentModel::ClaudeOpus55),
            2.0 * opus55
        ));
        assert!(
            close(
                claude_call_usd(fast, AgentModel::ClaudeSonnet),
                0.004 + 0.4 + 0.2 + 0.4
            ),
            "only the Opus models have a fast price; the others keep their standard one"
        );
        let mut searched = claude_usage(2_000, 40_000, 1_000_000, 0, 100_000);
        searched["inference_geo"] = json!("us");
        searched["server_tool_use"]["web_search_requests"] = json!(3);
        assert!(close(
            claude_call_usd(searched, AgentModel::ClaudeOpus),
            opus * 1.1 + 0.03
        ));

        // An hour-long share larger than the whole write is capped by it.
        let mut odd = claude_usage(0, 0, 0, 0, 0);
        odd["cache_creation_input_tokens"] = json!(100_000);
        odd["cache_creation"]["ephemeral_1h_input_tokens"] = json!(900_000);
        assert!(close(claude_call_usd(odd, AgentModel::ClaudeOpus), 1.0));
        assert_eq!(
            ClaudeCallUsage::from_report(&claude_usage(1, 1, 1, 1, 1)).priced(AgentModel::CodexSol),
            None,
            "a Codex model never prices a Claude call"
        );

        // Reports of one call carry its whole usage so far and are merged.
        let mut call = ClaudeCallUsage::from_report(&claude_usage(2_000, 1, 1_000_000, 0, 100_000));
        call.merge(ClaudeCallUsage::from_report(
            &json!({"output_tokens": 40_000}),
        ));
        assert!(close(call.priced(AgentModel::ClaudeOpus).unwrap(), opus));
    }

    #[test]
    fn a_resumed_codex_thread_is_not_charged_for_its_earlier_turns_again() {
        let mut chat = ConversationCore::new(ChatAgent::chosen(AgentModel::CodexSol));
        let first = CodexTokenTotals {
            input: 12171,
            cached_input: 4736,
            output: 50,
        };
        assert!(chat
            .spend
            .price_codex_usage(AgentModel::CodexSol, first, 0.0));
        let after_one_turn = chat.spend.total_usd();
        assert!(after_one_turn > 0.0);

        // Resuming the thread replays exactly that usage before the new turn
        // lands: the app server reports the thread's whole total, so the
        // replay must leave the figure standing rather than double it.
        assert!(!chat
            .spend
            .price_codex_usage(AgentModel::CodexSol, first, 0.0));
        assert_eq!(chat.spend.total_usd(), after_one_turn);

        let after_resume = CodexTokenTotals {
            input: 24359,
            cached_input: 16768,
            output: 74,
        };
        assert!(chat
            .spend
            .price_codex_usage(AgentModel::CodexSol, after_resume, 0.0));
        assert_eq!(
            chat.spend.total_usd(),
            after_resume.priced(AgentModel::CodexSol.token_rates().unwrap()),
            "the thread's cost is what its whole usage prices to"
        );
    }

    #[test]
    fn codex_fallback_prices_preserve_model_boundaries_and_reject_invalid_offsets() {
        let totals = CodexTokenTotals {
            input: 1_000,
            cached_input: 100,
            output: 100,
        };
        let mut spend = ChatSpend::default();
        for model in [AgentModel::CodexSol, AgentModel::CodexLuna] {
            let prior = if model == AgentModel::CodexSol {
                1.25
            } else {
                2.5
            };
            assert!(spend.price_codex_usage(model, totals, prior));
            assert_eq!(
                spend.codex_usd[model.context_key()],
                totals.priced(model.token_rates().unwrap()) + prior
            );
        }
        let recorded = spend.clone();
        for prior in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0] {
            let mut empty = ChatSpend::default();
            assert!(!empty.price_codex_usage(AgentModel::CodexSol, totals, prior));
            assert!(!empty.recorded());
            assert!(!spend.price_codex_usage(AgentModel::CodexSol, totals, prior));
            assert_eq!(spend, recorded);
        }
        for model in AgentModel::DURABLE {
            if model.backend() != Some(Backend::Codex) {
                assert!(!spend.price_codex_usage(model, totals, 10.0));
                assert_eq!(spend, recorded);
            }
        }
        assert!(!spend.price_codex_usage(AgentModel::CodexSol, CodexTokenTotals::default(), 1.25));
        assert!(!spend.price_codex_usage(AgentModel::CodexSol, totals, 1.25));
        assert_eq!(spend, recorded);

        // Historical figures remain monotone even if an older host inflated
        // one. This change fixes future accounting and does not repair them.
        spend
            .codex_usd
            .insert(AgentModel::CodexSol.context_key().into(), 100.0);
        let historical = spend.clone();
        assert!(!spend.price_codex_usage(AgentModel::CodexSol, totals, 1.25));
        assert!(!spend.absorb(&recorded));
        assert_eq!(spend, historical);
    }

    #[test]
    fn each_model_of_a_mixed_chat_carries_its_own_thread() {
        let mut chat = ConversationCore::new(ChatAgent::Mixed);
        let totals = CodexTokenTotals {
            input: 10_000,
            cached_input: 0,
            output: 1_000,
        };
        chat.spend
            .price_codex_usage(AgentModel::CodexAstra, totals, 0.0);
        chat.spend
            .price_codex_usage(AgentModel::CodexSpark, totals, 0.0);
        chat.spend
            .price_codex_usage(AgentModel::CodexLuna, totals, 0.0);
        let mut stream = ClaudeStream::default();
        stream.apply(&claude_result(0.5), &mut chat).unwrap();
        assert_eq!(
            chat.spend.total_usd(),
            0.5 + totals.priced(AgentModel::CodexAstra.token_rates().unwrap())
                + totals.priced(AgentModel::CodexSpark.token_rates().unwrap())
                + totals.priced(AgentModel::CodexLuna.token_rates().unwrap()),
            "a chat costs what every model answering it has cost"
        );
    }

    #[test]
    fn a_chats_cost_reads_as_money_and_never_rounds_a_spend_away() {
        let mut spend = ChatSpend::default();
        spend.add_claude_usd(0.0004);
        assert_eq!(
            spend.label(),
            Some("<$0.01".to_owned()),
            "a chat that spent something must not read as one that spent nothing"
        );
        spend.add_claude_usd(1.2349);
        assert_eq!(spend.label(), Some("$1.24".to_owned()));
    }

    #[test]
    fn every_chats_cost_adds_up_part_by_part() {
        let mut first = ChatSpend::default();
        first.add_claude_usd(1.25);
        first.price_codex_usage(
            AgentModel::CodexSol,
            CodexTokenTotals {
                input: 1_000,
                cached_input: 0,
                output: 100,
            },
            0.0,
        );
        let mut second = ChatSpend::default();
        second.add_claude_usd(0.5);
        second.price_codex_usage(
            AgentModel::CodexSol,
            CodexTokenTotals {
                input: 3_000,
                cached_input: 0,
                output: 300,
            },
            0.0,
        );
        second.price_codex_usage(
            AgentModel::CodexSpark,
            CodexTokenTotals {
                input: 4_000,
                cached_input: 0,
                output: 200,
            },
            0.0,
        );
        let third = ChatSpend::default();
        let total = ChatSpend::sum([&first, &second, &third]);
        assert!(
            (total.claude_usd - 1.75).abs() < 1e-9,
            "Claude's dollars are added across chats"
        );
        let sol = AgentModel::CodexSol.context_key();
        assert!(
            (total.codex_usd[sol] - (first.codex_usd[sol] + second.codex_usd[sol])).abs() < 1e-9,
            "one model's thread in each chat is a separate thread, so their money adds"
        );
        assert_eq!(
            total.codex_usd.len(),
            2,
            "a model that answered only one chat is still part of the total"
        );
        assert!(
            (total.total_usd() - (first.total_usd() + second.total_usd())).abs() < 1e-9,
            "the total is what the chats together cost, and a chat that reported nothing adds nothing"
        );
        assert!(
            !ChatSpend::sum([&third]).recorded(),
            "a store in which no chat reported a cost has no figure to show"
        );
        let broken = ChatSpend {
            claude_usd: f64::NAN,
            codex_usd: BTreeMap::from([(sol.to_owned(), f64::INFINITY)]),
        };
        assert_eq!(
            ChatSpend::sum([&first, &broken]),
            first,
            "a part that is not a number is left out rather than poisoning the sum"
        );
    }

    #[test]
    fn two_windows_watching_one_chat_never_erase_each_others_figure() {
        let mut here = ChatSpend::default();
        here.add_claude_usd(1.0);
        here.price_codex_usage(
            AgentModel::CodexSol,
            CodexTokenTotals {
                input: 1_000,
                cached_input: 0,
                output: 100,
            },
            0.0,
        );
        let mut there = ChatSpend::default();
        there.add_claude_usd(2.5);
        there.price_codex_usage(
            AgentModel::CodexSpark,
            CodexTokenTotals {
                input: 4_000,
                cached_input: 0,
                output: 200,
            },
            0.0,
        );
        let mut merged = here.clone();
        assert!(merged.absorb(&there));
        assert_eq!(merged.claude_usd, 2.5, "the larger total is the true one");
        assert_eq!(
            merged.codex_usd.len(),
            2,
            "a model only one window watched is still part of the chat's cost"
        );
        assert!(
            !merged.absorb(&there),
            "a figure that adds nothing changes nothing"
        );
        // Merging is the same both ways round, which is what lets either
        // window be the one that records it.
        let mut other_way = there.clone();
        other_way.absorb(&here);
        assert_eq!(other_way, merged);
        assert!(
            !merged.absorb(&ChatSpend::default()),
            "an empty figure never walks a recorded one back"
        );
    }

    /// A retired provider has no launch path, so any stored wait on one of its
    /// models never reports capacity or wakes for automatic retry.
    #[test]
    fn a_retired_provider_wait_never_resumes() {
        let mut snapshot = UsageSnapshot::default();
        for provider in [
            UsageProvider::Codex,
            UsageProvider::Claude,
            UsageProvider::Gemini,
        ] {
            snapshot.provider_mut(provider).record_reading(
                vec![UsageWindow {
                    label: WEEKLY_WINDOW_LABEL.to_owned(),
                    scope: None,
                    used_percent: 0,
                    resets_at_unix_ms: None,
                }],
                20_000,
            );
        }
        for window in [
            UsageLimitWindowKind::Account,
            UsageLimitWindowKind::Weekly,
            UsageLimitWindowKind::Credential,
            UsageLimitWindowKind::ModelAccess,
            UsageLimitWindowKind::ModelCapacity { attempts: 1 },
            UsageLimitWindowKind::TransientError { attempts: 1 },
        ] {
            let wait = UsageLimitWait {
                model: AgentModel::CursorAuto,
                window,
                observed_unix_ms: 10_000,
                message_reset_unix_ms: Some(15_000),
            };
            assert!(
                !usage_limit_has_capacity(wait, &snapshot, 60_000),
                "{window:?}: a retired provider wait must never resume"
            );
        }
    }

    #[test]
    fn usage_capacity_requires_a_reset_or_a_new_nonempty_reading() {
        let wait = UsageLimitWait {
            model: AgentModel::ClaudeOpus,
            window: UsageLimitWindowKind::Session,
            observed_unix_ms: 10_000,
            message_reset_unix_ms: None,
        };
        let mut snapshot = UsageSnapshot::default();
        snapshot.claude.record_reading(
            vec![UsageWindow {
                label: CLAUDE_SESSION_LABEL.to_owned(),
                scope: None,
                used_percent: 0,
                resets_at_unix_ms: Some(20_000),
            }],
            9_999,
        );
        assert!(
            !usage_limit_has_capacity(wait, &snapshot, 10_001),
            "the optimistic reading from before the failed turn proves nothing"
        );
        snapshot.claude.record_reading(
            vec![UsageWindow {
                label: CLAUDE_SESSION_LABEL.to_owned(),
                scope: None,
                used_percent: 100,
                resets_at_unix_ms: Some(20_000),
            }],
            10_001,
        );
        assert!(!usage_limit_has_capacity(wait, &snapshot, 10_002));
        snapshot.claude.record_reading(
            vec![UsageWindow {
                label: CLAUDE_SESSION_LABEL.to_owned(),
                scope: None,
                used_percent: 0,
                resets_at_unix_ms: Some(30_000),
            }],
            20_001,
        );
        assert!(usage_limit_has_capacity(wait, &snapshot, 20_002));

        let dated = UsageLimitWait {
            message_reset_unix_ms: Some(15_000),
            ..wait
        };
        assert!(!usage_limit_has_capacity(
            dated,
            &UsageSnapshot::default(),
            14_999
        ));
        assert!(usage_limit_has_capacity(
            dated,
            &UsageSnapshot::default(),
            15_000
        ));

        let generic = UsageLimitWait {
            window: UsageLimitWindowKind::Account,
            ..wait
        };
        snapshot.claude.record_reading(
            vec![
                UsageWindow {
                    label: CLAUDE_SESSION_LABEL.to_owned(),
                    scope: None,
                    used_percent: 100,
                    resets_at_unix_ms: Some(30_000),
                },
                UsageWindow {
                    label: WEEKLY_WINDOW_LABEL.to_owned(),
                    scope: None,
                    used_percent: 10,
                    resets_at_unix_ms: Some(40_000),
                },
            ],
            20_001,
        );
        assert!(
            !usage_limit_has_capacity(generic, &snapshot, 20_002),
            "a generic Claude limit follows the binding session meter, not the display row's weekly summary"
        );

        // A Codex refusal naming no window watches the throttle that is actually spent and ends
        // when that throttle resets, not when the weekly window is read again.
        let codex = UsageLimitWait {
            model: AgentModel::CodexSol,
            window: UsageLimitWindowKind::Account,
            observed_unix_ms: 10_000,
            message_reset_unix_ms: None,
        };
        snapshot.codex.record_reading(
            vec![
                UsageWindow {
                    label: "5h".to_owned(),
                    scope: None,
                    used_percent: 100,
                    resets_at_unix_ms: Some(30_000),
                },
                UsageWindow {
                    label: WEEKLY_WINDOW_LABEL.to_owned(),
                    scope: None,
                    used_percent: 10,
                    resets_at_unix_ms: Some(40_000),
                },
            ],
            20_001,
        );
        assert!(!usage_limit_has_capacity(codex, &snapshot, 20_002));
        assert!(
            usage_limit_has_capacity(codex, &snapshot, 30_001),
            "the spent window's own reset is what ends the wait"
        );
    }

    #[test]
    fn provider_usage_limit_signals_are_classified_without_guessing_from_turn_caps() {
        assert_eq!(
            usage_limit_window_from_detail(
                "You've hit your session limit · resets 1:50pm (Europe/Berlin)"
            ),
            Some(UsageLimitWindowKind::Session)
        );
        assert_eq!(
            usage_limit_window_from_detail("You've hit your weekly limit · resets Aug 3, 8pm"),
            Some(UsageLimitWindowKind::Weekly)
        );
        for message in [
            "You're out of usage credits",
            "You've hit your limit",
            "You're out of extra usage",
            "Your usage allocation is exhausted",
            "usageLimitExceeded",
            "Provider rate limit exceeded",
            "Provider rate_limit",
            "Provider usage limit reached",
        ] {
            assert_eq!(
                usage_limit_window_from_detail(message),
                Some(UsageLimitWindowKind::Account),
                "provider exhaustion marker: {message}"
            );
        }
        assert_eq!(
            codex_usage_limit_window(
                &json!({
                    "params": {"turn": {"error": {
                        "message": "usage exhausted",
                        "codexErrorInfo": "usageLimitExceeded"
                    }}}
                }),
                "usage exhausted"
            ),
            Some(UsageLimitWindowKind::Account),
            "Codex's structured protocol field is authoritative"
        );
        assert_eq!(
            claude_usage_limit_window(
                &json!({
                    "error": {
                        "type": "api_error",
                        "message": "account rate limited"
                    }
                }),
                "request rejected by provider"
            ),
            Some(UsageLimitWindowKind::Account),
            "Claude's generic error type cannot hide a limit in its structured message"
        );
        for ordinary in [
            "Provider turn stopped with max_requests",
            "the model refused",
            "sandbox failed",
        ] {
            assert_eq!(usage_limit_window_from_detail(ordinary), None, "{ordinary}");
        }
    }

    #[test]
    fn a_broken_login_becomes_a_credential_wait_that_ends_on_evidence() {
        // The exact terminal error four parallel chats emitted at once when
        // the CLI's rotating refresh token was renewed underneath them.
        let failure = "Failed to authenticate: OAuth session expired and could not be refreshed";
        assert!(claude_credential_refusal(failure));
        assert!(claude_credential_refusal(
            "Invalid API key · Please run /login"
        ));
        assert!(
            !claude_credential_refusal("the model refused this request"),
            "an ordinary refusal ends its turn instead of opening a wait"
        );
        assert_eq!(
            usage_limit_window_from_detail(failure),
            None,
            "a login failure is not an account meter"
        );
        a_claude_login_failure_is_a_credential_wait(failure);
    }

    /// The CLI serializes stored-login renewal behind a config-dir lock; a chat hitting that lock
    /// failed outright even though the lock holder is the renewal that restores the login.
    #[test]
    fn a_contended_login_renewal_is_a_credential_wait_rather_than_a_failure() {
        // The CLI's exact words, as 2.1.268 ends a headless turn with them.
        let failure = "Failed to refresh OAuth token: another Claude Code process is refreshing it or exited mid-refresh. This is usually transient; retry in a minute, and if it persists close other Claude Code processes or sign in again";
        assert!(claude_credential_refusal(failure));
        assert_eq!(
            usage_limit_window_from_detail(failure),
            None,
            "a contended renewal is not an account meter"
        );
        a_claude_login_failure_is_a_credential_wait(failure);
    }

    /// Claude refusing the account a chat runs on for Claude Code as a whole
    /// is waited out like a login that stopped working, never ended as a
    /// plain error the next message meets again.
    #[test]
    fn claude_refusing_the_account_is_a_credential_wait() {
        // The CLI's exact words, and the error the API sent.
        let refusal = "Your organization has disabled Claude subscription access for Claude \
            Code · Use an Anthropic API key instead, or ask your admin to enable access";
        let unpaid = "Claude Code can't use your Claude subscription, usually because a payment \
            is past due · Pay or renew at https://claude.ai/settings/billing (if you just paid, \
            try again shortly), or use an Anthropic API key instead";
        for detail in [
            refusal,
            "oauth_org_not_allowed",
            "oauth_not_allowed_for_organization (status error_during_execution)",
            unpaid,
        ] {
            assert!(claude_account_refusal(detail), "{detail}");
            assert!(claude_credential_refusal(detail), "{detail}");
            assert_eq!(usage_limit_window_from_detail(detail), None, "{detail}");
            assert_eq!(
                claude_subscription_unpaid(detail),
                detail == unpaid,
                "{detail}"
            );
        }
        for other in [
            "Failed to authenticate: OAuth session expired and could not be refreshed",
            "You've hit your weekly limit · resets Oct 13, 2pm (Europe/Berlin)",
            "the model refused this request",
        ] {
            assert!(!claude_account_refusal(other), "{other}");
        }
        a_claude_login_failure_is_a_credential_wait(refusal);
        a_claude_login_failure_is_a_credential_wait(unpaid);
    }

    /// Carry one terminal Claude login failure through the stream, the chat and
    /// the retained notice, and prove only a newer successful reading ends it.
    fn a_claude_login_failure_is_a_credential_wait(failure: &str) {
        let mut chat = ConversationCore::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        let mut stream = ClaudeStream::default();
        let update = stream
            .apply(
                &json!({
                    "type": "result",
                    "subtype": "error_during_execution",
                    "is_error": true,
                    "result": failure,
                    "total_cost_usd": 0.0
                }),
                &mut chat,
            )
            .unwrap();
        let ClaudeUpdate::TurnFailed {
            detail,
            usage_limit,
        } = update
        else {
            panic!("an authentication failure ends the turn: {update:?}");
        };
        assert_eq!(usage_limit, Some(UsageLimitWindowKind::Credential));

        chat.status = ChatStatus::Streaming;
        let window = chat
            .provider_wait_window(usage_limit, &detail)
            .expect("a broken shared login is a wait, not the end of the work");
        chat.fail_turn_for_usage(1, Backend::Claude, window, detail);
        assert_eq!(chat.status, ChatStatus::CredentialLimited);
        let wait = chat.usage_limit.expect("the host retains its wait");
        assert_eq!(wait.window, UsageLimitWindowKind::Credential);
        assert_eq!(
            wait.message_reset_unix_ms, None,
            "no clock in the prose can date a login"
        );
        assert_eq!(
            retained_usage_limit_wait(&chat.messages),
            Some(wait),
            "a replacement host reconstructs the exact wait from the notice"
        );
        assert!(
            chat.messages
                .last()
                .is_some_and(|message| message.text.contains("claude auth login")),
            "the notice names the repair a person can make themselves"
        );

        // Only evidence that the shared login works again ends the wait: a
        // successful account reading made after the failure, which used
        // exactly that credential.
        let mut snapshot = UsageSnapshot::default();
        assert!(!usage_limit_has_capacity(
            wait,
            &snapshot,
            wait.observed_unix_ms + 1
        ));
        snapshot
            .claude
            .record_reading(vec![], wait.observed_unix_ms.saturating_sub(1));
        assert!(
            !usage_limit_has_capacity(wait, &snapshot, wait.observed_unix_ms + 1),
            "a reading from before the failure proves nothing — the failure is newer"
        );
        snapshot
            .claude
            .record_failure("the Claude credential expired", wait.observed_unix_ms + 1);
        assert!(!usage_limit_has_capacity(
            wait,
            &snapshot,
            wait.observed_unix_ms + 2
        ));
        snapshot
            .claude
            .record_reading(vec![], wait.observed_unix_ms + 3);
        assert!(usage_limit_has_capacity(
            wait,
            &snapshot,
            wait.observed_unix_ms + 4
        ));
        assert!(
            !usage_limit_has_capacity(
                wait,
                &snapshot,
                wait.observed_unix_ms + 4 + USAGE_STALE_AFTER_MS
            ),
            "a stale reading is no longer evidence"
        );
    }

    #[test]
    fn a_usage_wait_is_not_cleared_when_its_resolution_cannot_be_recorded() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000043";
        let recorder = store
            .create_recorder(&test_created_record_for_agent(
                identity,
                43,
                ChatAgent::chosen(AgentModel::ClaudeOpus),
            ))
            .unwrap();
        let mut chat = ConversationCore::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        chat.recorder = Some(recorder);
        chat.fail_turn_for_usage(
            1,
            Backend::Claude,
            UsageLimitWindowKind::Session,
            "You've hit your session limit",
        );
        let wait = chat
            .usage_limit
            .expect("the durable limit marker was accepted");
        chat.recorder.as_mut().unwrap().file =
            std::fs::File::open(store.log_path(identity)).unwrap();

        assert!(!chat.resolve_usage_limit());
        assert_eq!(chat.usage_limit, Some(wait));
        assert!(matches!(chat.status, ChatStatus::Failed(_)));
        drop(chat.recorder.take());
        assert_eq!(
            open_chat_log(&store.log_path(identity))
                .unwrap()
                .unwrap()
                .usage_limit,
            Some(wait),
            "a replacement host still waits because no resolution reached the log"
        );
    }

    /// A progress line is the agent speaking, so like its answers it
    /// supersedes a recorded wait for anyone replaying the log, even one that
    /// never reached the resolution recorded after it.
    #[test]
    fn a_progress_line_supersedes_a_recorded_usage_wait() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000044";
        let wait = UsageLimitWait {
            model: AgentModel::ClaudeOpus,
            window: UsageLimitWindowKind::Session,
            observed_unix_ms: 10_000,
            message_reset_unix_ms: None,
        };
        let mut recorder = store
            .create_recorder(&test_created_record_for_agent(
                identity,
                44,
                ChatAgent::chosen(AgentModel::ClaudeOpus),
            ))
            .unwrap();
        recorder
            .record(&TranscriptRecord::Notice {
                item: usage_limit_notice_item(wait),
                text: "Error: You've hit your session limit".to_owned(),
                at_unix_ms: Some(wait.observed_unix_ms),
            })
            .unwrap();
        recorder
            .record(&TranscriptRecord::Notice {
                item: "seeddesk-mutator-turn-2-stall".to_owned(),
                text: "No agent activity has arrived.".to_owned(),
                at_unix_ms: Some(wait.observed_unix_ms + 1),
            })
            .unwrap();
        drop(recorder);
        let loaded = open_chat_log(&store.log_path(identity)).unwrap().unwrap();
        assert_eq!(loaded.usage_limit, Some(wait), "a Mutator notice leaves it");
        assert_eq!(retained_usage_limit_wait(&loaded.messages), Some(wait));

        let mut recorder = store.open_recorder(identity).unwrap();
        recorder
            .record(&TranscriptRecord::Notice {
                item: progress_item(Some(AgentModel::ClaudeOpus), "msg_A#1"),
                text: "Picking the work up again.".to_owned(),
                at_unix_ms: Some(wait.observed_unix_ms + 2),
            })
            .unwrap();
        drop(recorder);
        let loaded = open_chat_log(&store.log_path(identity)).unwrap().unwrap();
        assert_eq!(loaded.usage_limit, None);
        assert_eq!(retained_usage_limit_wait(&loaded.messages), None);

        // A streamed progress line clears a fresh wait just as a full notice does.
        let mut recorder = store.open_recorder(identity).unwrap();
        recorder
            .record(&TranscriptRecord::Notice {
                item: usage_limit_notice_item(wait),
                text: "Error: You've hit your session limit".to_owned(),
                at_unix_ms: Some(wait.observed_unix_ms + 3),
            })
            .unwrap();
        recorder
            .record(&TranscriptRecord::NoticeDelta {
                item: progress_item(Some(AgentModel::ClaudeOpus), "msg_A#2"),
                text: "Picking the work up again.".to_owned(),
                at_unix_ms: Some(wait.observed_unix_ms + 4),
            })
            .unwrap();
        drop(recorder);
        let loaded = open_chat_log(&store.log_path(identity)).unwrap().unwrap();
        assert_eq!(loaded.usage_limit, None);
        assert_eq!(retained_usage_limit_wait(&loaded.messages), None);
    }

    #[test]
    fn complete_history_retains_a_usage_wait_after_its_notice_leaves_rendered_memory() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000042";
        let wait = UsageLimitWait {
            model: AgentModel::ClaudeOpus,
            window: UsageLimitWindowKind::Session,
            observed_unix_ms: 10_000,
            message_reset_unix_ms: Some(20_000),
        };
        let mut recorder = store
            .create_recorder(&test_created_record(identity, 42))
            .unwrap();
        recorder
            .record(&TranscriptRecord::Notice {
                item: usage_limit_notice_item(wait),
                text: "Error: You've hit your session limit".to_owned(),
                at_unix_ms: Some(wait.observed_unix_ms),
            })
            .unwrap();
        for index in 0..MAX_RETAINED_TRANSCRIPT_MESSAGES + 32 {
            recorder
                .record(&TranscriptRecord::Instruction {
                    item: Some(format!("seeddesk:test:waiting:{index}")),
                    text: format!("Mutator notice {index}"),
                    at_unix_ms: Some(wait.observed_unix_ms + index as u64 + 1),
                    solo_catch_up: false,
                })
                .unwrap();
        }
        drop(recorder);

        let loaded = open_chat_log(&store.log_path(identity)).unwrap().unwrap();
        assert_eq!(loaded.usage_limit, Some(wait));
        assert_eq!(
            retained_usage_limit_wait(&loaded.messages),
            None,
            "the test must evict the marker from the bounded rendering projection"
        );

        let mut recorder = store.open_recorder(identity).unwrap();
        recorder
            .record(&TranscriptRecord::Notice {
                item: usage_limit_resolution_item(wait),
                text: "Provider usage became available.".to_owned(),
                at_unix_ms: Some(wait.message_reset_unix_ms.unwrap()),
            })
            .unwrap();
        drop(recorder);
        assert_eq!(
            open_chat_log(&store.log_path(identity))
                .unwrap()
                .unwrap()
                .usage_limit,
            None
        );
    }

    #[test]
    fn provider_usage_failures_enter_a_durable_automatic_wait() {
        let mut chat = ConversationCore::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        chat.status = ChatStatus::Streaming;
        chat.fail_turn_for_usage(
            1,
            Backend::Claude,
            UsageLimitWindowKind::Session,
            "You've hit your session limit · resets 1:50pm (Europe/Berlin)",
        );
        assert_eq!(chat.status, ChatStatus::UsageLimited);
        let wait = chat.usage_limit.expect("the host retains its retry fence");
        assert_eq!(wait.model, AgentModel::ClaudeOpus);
        assert_eq!(wait.window, UsageLimitWindowKind::Session);
        assert_eq!(
            chat.messages.last().map(|message| message.speaker),
            Some(Speaker::System),
            "the provider error is still a Mutator message"
        );
        assert_eq!(
            retained_usage_limit_wait(&chat.messages),
            Some(wait),
            "a replacement host reconstructs the exact wait from its notice"
        );

        assert!(chat.push_instruction_message_with_item(
            Some("seeddesk:test:conflict"),
            "Resolve the returned merge conflict."
        ));
        assert_eq!(
            retained_usage_limit_wait(&chat.messages),
            Some(wait),
            "Mutator work returned during the wait does not lose the capacity fence"
        );
        assert!(chat.resolve_usage_limit());
        assert_eq!(
            retained_usage_limit_wait(&chat.messages),
            None,
            "a silent automatic turn remains durably resolved without an Agent bubble"
        );
        chat.fail_turn_for_usage(
            2,
            Backend::Claude,
            UsageLimitWindowKind::Session,
            "You've hit your session limit",
        );
        assert!(chat.push_user_message("Try this now."));
        assert_eq!(
            retained_usage_limit_wait(&chat.messages),
            None,
            "a later user message deliberately supersedes automatic waiting"
        );
    }

    #[test]
    fn a_busy_provider_is_retried_on_a_quadratic_ladder_capped_at_five_minutes() {
        let ladder = (1..=10)
            .map(|attempts| model_capacity_retry_delay(attempts).as_secs())
            .collect::<Vec<_>>();
        assert_eq!(
            ladder,
            vec![5, 20, 45, 80, 125, 180, 245, 300, 300, 300],
            "the wait grows with the square of the refusals already met"
        );
        assert_eq!(
            model_capacity_retry_delay(0),
            MODEL_CAPACITY_RETRY_STEP,
            "a wait always counts the refusal that opened it, so it is never zero"
        );
        assert_eq!(
            model_capacity_retry_delay(u32::MAX),
            MODEL_CAPACITY_RETRY_MAX,
            "a chat that has been refused all day still asks again every five minutes"
        );
    }

    #[test]
    fn a_capacity_wait_asks_again_on_its_own_clock_rather_than_on_the_account_meter() {
        let wait = UsageLimitWait {
            model: AgentModel::ClaudeOpus,
            window: UsageLimitWindowKind::ModelCapacity { attempts: 2 },
            observed_unix_ms: 100_000,
            message_reset_unix_ms: None,
        };
        // An exhausted meter is the ordinary reading here: a provider with no
        // room for the model spent none of the account, so the account has
        // nothing to say about when it will have the model again.
        let mut snapshot = UsageSnapshot::default();
        snapshot.claude.record_reading(
            vec![UsageWindow {
                label: CLAUDE_SESSION_LABEL.to_owned(),
                scope: None,
                used_percent: 100,
                resets_at_unix_ms: Some(10_000_000),
            }],
            99_000,
        );
        assert!(!usage_limit_has_capacity(wait, &snapshot, 119_999));
        assert!(
            usage_limit_has_capacity(wait, &snapshot, 120_000),
            "the second step of the ladder is twenty seconds, and a full meter cannot hold it back"
        );
        assert!(
            !usage_limit_has_capacity(wait, &UsageSnapshot::default(), 119_999),
            "and an account nobody has read cannot release it early either"
        );
    }

    #[test]
    fn a_provider_with_no_room_for_the_model_waits_and_retries_instead_of_stopping() {
        let detail = "Selected model is at capacity. Please try a different model. (status failed)";
        assert_eq!(
            usage_limit_window_from_detail(detail),
            None,
            "a busy provider is not the account's meter and must never be shown as one"
        );
        assert_eq!(
            codex_usage_limit_window(&json!({"params": {"turn": {}}}), detail),
            None,
            "Codex reports no structured exhaustion for a model it simply has no room for"
        );

        let mut chat = ConversationCore::new(ChatAgent::chosen(AgentModel::CodexSol));
        chat.status = ChatStatus::Streaming;
        let window = chat
            .provider_wait_window(None, detail)
            .expect("a busy provider is a wait, not the end of the work");
        assert_eq!(window, UsageLimitWindowKind::ModelCapacity { attempts: 1 });
        chat.fail_turn_for_usage(1, Backend::Codex, window, detail);
        assert_eq!(
            chat.status,
            ChatStatus::CapacityLimited,
            "the chat waits the provider out instead of returning to the person"
        );
        let wait = chat.usage_limit.expect("the host retains its retry clock");
        assert_eq!(
            retained_usage_limit_wait(&chat.messages),
            Some(wait),
            "a replacement host reconstructs the exact ladder step from the notice"
        );
        assert!(
            chat.messages
                .last()
                .is_some_and(|message| message.text.contains("Trying again in 5 seconds")),
            "the notice that carries the refusal says when this chat acts on it"
        );

        // The retry opens a turn, which retires the wait, and the provider
        // refuses it again: the second wait is a step further up the ladder.
        assert!(chat.resolve_usage_limit());
        let window = chat
            .provider_wait_window(None, detail)
            .expect("the provider is still busy");
        assert_eq!(window, UsageLimitWindowKind::ModelCapacity { attempts: 2 });
        chat.fail_turn_for_usage(2, Backend::Codex, window, detail);
        assert!(chat
            .messages
            .last()
            .is_some_and(|message| message.text.contains("Trying again in 20 seconds")));

        // A turn the provider really ran ends the ladder, and an ordinary
        // refusal is still the end of its turn rather than a wait.
        chat.finish_turn_notices(3, TurnOutcome::Completed);
        assert_eq!(
            chat.provider_wait_window(None, detail),
            Some(UsageLimitWindowKind::ModelCapacity { attempts: 1 })
        );
        assert_eq!(
            chat.provider_wait_window(None, "the model refused this request"),
            None
        );
    }

    #[test]
    fn a_capacity_wait_survives_the_host_that_opened_it() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000044";
        let recorder = store
            .create_recorder(&test_created_record_for_agent(
                identity,
                44,
                ChatAgent::chosen(AgentModel::CodexSol),
            ))
            .unwrap();
        let mut chat = ConversationCore::new(ChatAgent::chosen(AgentModel::CodexSol));
        chat.recorder = Some(recorder);
        chat.capacity_refusals = 3;
        let window = chat.next_capacity_window();
        chat.fail_turn_for_usage(1, Backend::Codex, window, "Selected model is at capacity.");
        let wait = chat
            .usage_limit
            .expect("the durable retry marker was accepted");
        drop(chat.recorder.take());

        let loaded = open_chat_log(&store.log_path(identity)).unwrap().unwrap();
        assert_eq!(
            loaded.usage_limit,
            Some(wait),
            "a replacement host takes up the same wait"
        );
        assert_eq!(
            loaded.usage_limit.map(UsageLimitWait::capacity_attempts),
            Some(4),
            "and the ladder step it had climbed to, so the retries keep slowing down"
        );
        assert_eq!(
            loaded.usage_limit.map(UsageLimitWait::status),
            Some(ChatStatus::CapacityLimited)
        );
    }

    #[test]
    fn a_transient_error_wait_survives_the_host_that_opened_it() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000045";
        let recorder = store
            .create_recorder(&test_created_record_for_agent(
                identity,
                45,
                ChatAgent::chosen(AgentModel::GeminiNeon),
            ))
            .unwrap();
        let mut chat = ConversationCore::new(ChatAgent::chosen(AgentModel::GeminiNeon));
        chat.recorder = Some(recorder);
        chat.capacity_refusals = 2;
        let window = chat.next_transient_error_window();
        chat.fail_turn_for_usage(
            1,
            Backend::Gemini,
            window,
            "There was a network issue connecting to the server, please try again.",
        );
        let wait = chat
            .usage_limit
            .expect("the durable transient retry marker was accepted");
        assert_eq!(
            wait.window.wait_label(),
            "wait after a temporary provider error"
        );
        drop(chat.recorder.take());

        let loaded = open_chat_log(&store.log_path(identity)).unwrap().unwrap();
        assert_eq!(loaded.usage_limit, Some(wait));
        assert_eq!(
            loaded.usage_limit.map(UsageLimitWait::capacity_attempts),
            Some(3)
        );
        assert_eq!(
            loaded.usage_limit.map(UsageLimitWait::status),
            Some(ChatStatus::TransientError)
        );
    }

    #[test]
    fn an_ordinary_failed_turn_on_a_live_agent_returns_the_chat_to_ready() {
        let mut chat = ConversationCore::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        chat.status = ChatStatus::Streaming;
        chat.fail_turn_recoverably(1, "the model refused this request");
        assert_eq!(
            chat.status,
            ChatStatus::Ready,
            "the agent still holds the session, so the next message can resume the work"
        );
        assert_eq!(
            chat.messages.last().map(|message| message.text.as_str()),
            Some("Error: the model refused this request"),
            "the failure stays visible in the transcript"
        );
        chat.fail("Claude closed its output stream");
        assert!(
            matches!(chat.status, ChatStatus::Failed(_)),
            "a dead agent still ends the chat for good"
        );
    }

    #[test]
    fn hostile_fifo_store_entries_never_block_chat_reads() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000007b";
        let paths = [
            store.log_path(identity),
            store.name_path(identity),
            store.archived_path(identity),
            store.prepared_path(identity),
            store.queued_path(identity),
            store.starts_path(identity),
            store.spend_path(identity),
            store.merged_path(identity),
            store.session_path(identity),
        ];
        for path in &paths {
            let name = CString::new(path.as_os_str().as_bytes()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        }
        let started = seeddesk_test_seal::hang_guard::now();
        assert!(TranscriptTail::open(&paths[0]).is_err());
        assert_eq!(store.read_chat_name(identity), None);
        assert!(!store.read_chat_archived(identity));
        assert!(matches!(
            store.read_prepared_bytes(identity),
            PreparedBytesRead::Deferred
        ));
        assert!(store.read_chat_queued(identity).is_err());
        assert_eq!(store.read_chat_fleet(identity), PreparedFleet::default());
        assert!(matches!(
            store.read_chat_spend(identity),
            crate::ChatSpendRead::Unreadable(_)
        ));
        assert_eq!(store.read_chat_merged(identity), None);
        assert!(store.read_agent_session(identity).is_err());
        assert!(
            seeddesk_test_seal::hang_guard::since(started) < test_budget(Duration::from_secs(1)),
            "hostile FIFOs must be rejected at fstat without waiting for a writer"
        );
    }

    /// The exact answer shape the Claude usage endpoint returns.
    fn claude_usage_response() -> Value {
        json!({
            "five_hour": {"utilization": 20.0, "resets_at": "2026-08-05T12:00:00.500000+00:00"},
            "limits": [
                {
                    "kind": "session",
                    "group": "session",
                    "percent": 20,
                    "severity": "normal",
                    "resets_at": "2026-08-05T12:00:00.500000+00:00",
                    "scope": null,
                    "is_active": false
                },
                {
                    "kind": "weekly_all",
                    "group": "weekly",
                    "percent": 50,
                    "severity": "normal",
                    "resets_at": "2026-08-11T12:00:00.500000+00:00",
                    "scope": null,
                    "is_active": false
                },
                {
                    "kind": "weekly_scoped",
                    "group": "weekly",
                    "percent": 80,
                    "severity": "warning",
                    "resets_at": "2026-08-11T12:00:00.750000+00:00",
                    "scope": {"model": {"id": null, "display_name": "Fable"}, "surface": null},
                    "is_active": true
                }
            ]
        })
    }

    #[test]
    fn codex_usage_rejects_output_queued_at_or_received_after_its_deadline() {
        seeddesk_test_seal::seal_test!();
        let temporary = tempfile::tempdir().unwrap();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        clock.opt_in_watchdog(CODEX_USAGE_READ);
        let initialize = json!({"id": INITIALIZE_REQUEST_ID, "result": {}}).to_string();
        let limits =
            json!({"id": CODEX_USAGE_REQUEST_ID, "result": codex_rate_limits_result()}).to_string();
        let deadline = CODEX_USAGE_READ.deadline(USAGE_READ_TIMEOUT);
        clock.advance(USAGE_READ_TIMEOUT);
        let mut input = Vec::new();
        let error = consume_codex_usage(&mut input, deadline, |_| {
            panic!("an expired read must not consume queued irrelevant output")
        })
        .unwrap_err();
        assert!(error.to_string().contains("within"));
        assert!(input.is_empty());

        for late in [&initialize, &limits] {
            let deadline = CODEX_USAGE_READ.deadline(USAGE_READ_TIMEOUT);
            let error = consume_codex_usage(&mut input, deadline, |_| {
                clock.advance(USAGE_READ_TIMEOUT);
                Ok(Ok(late.clone()))
            })
            .unwrap_err();
            assert!(error.to_string().contains("within"));
            assert!(
                input.is_empty(),
                "late initialization sends no more requests"
            );
        }
        let deadline = CODEX_USAGE_READ.deadline(USAGE_READ_TIMEOUT);
        let mut responses = [initialize, limits].into_iter();
        let reading =
            consume_codex_usage(&mut input, deadline, |_| Ok(Ok(responses.next().unwrap())))
                .unwrap();
        assert_eq!(
            reading,
            codex_usage_reading(&codex_rate_limits_result()).unwrap()
        );
        let requests = String::from_utf8(input).unwrap();
        assert!(requests.contains("initialized") && requests.contains("account/rateLimits/read"));
    }

    #[test]
    fn a_refused_codex_account_read_is_reported_rather_than_guessed() {
        let temporary = tempfile::tempdir().unwrap();
        let refusal = json!({
            "id": CODEX_USAGE_REQUEST_ID,
            "error": {"code": -32000, "message": "not signed in"}
        });
        let executable = fake_codex_app_server(temporary.path(), &refusal.to_string());

        let error = format!("{:#}", read_codex_usage(&executable).unwrap_err());

        assert!(
            error.contains("not signed in"),
            "the provider's own refusal is what the panel reports: {error}"
        );
    }

    #[test]
    fn the_single_bucket_codex_view_is_read_when_it_is_all_that_was_sent() {
        let reading = codex_usage_reading(&json!({
            "rateLimits": {
                "limitId": "codex",
                "primary": {"usedPercent": 40, "windowDurationMins": 10080, "resetsAt": 1_786_320_000_u64}
            }
        }))
        .unwrap();

        assert_eq!(
            reading.limit_resets_available, None,
            "older Codex versions keep the meter and simply omit the reset count"
        );
        assert_eq!(
            reading.windows,
            vec![UsageWindow {
                label: "weekly".to_owned(),
                scope: None,
                used_percent: 40,
                resets_at_unix_ms: Some(1_786_320_000_000),
            }]
        );
        assert!(codex_usage_windows(&json!({})).is_err());
        assert!(
            codex_usage_windows(&json!({"rateLimits": {"limitId": "codex"}})).is_err(),
            "a bucket metering no window is no reading"
        );
    }

    #[test]
    fn codex_credit_balances_are_optional_account_facts_with_exact_precision() {
        let mut result = codex_rate_limits_result();
        assert_eq!(codex_usage_reading(&result).unwrap().credits_balance, None);
        for balance in ["12500", "0", "0.125", "-0.125", "9007199254740993"] {
            result["rateLimitsByLimitId"]["codex"]["credits"] = json!({
                "balance": balance, "hasCredits": true, "unlimited": false
            });
            assert_eq!(
                codex_usage_reading(&result)
                    .unwrap()
                    .credits_balance
                    .as_deref(),
                Some(balance)
            );
        }
        for balance in [
            json!(null),
            json!(12500),
            json!("NaN"),
            json!("--1"),
            json!("1\\ncredit"),
            json!("1.2.3"),
        ] {
            result["rateLimitsByLimitId"]["codex"]["credits"]["balance"] = balance;
            assert_eq!(codex_usage_reading(&result).unwrap().credits_balance, None);
        }
        result["rateLimitsByLimitId"]["codex"]["credits"] = json!({
            "balance": "12500", "hasCredits": true, "unlimited": true
        });
        assert_eq!(codex_usage_reading(&result).unwrap().credits_balance, None);
        result["rateLimitsByLimitId"]["codex"]["credits"] = Value::Null;
        result["rateLimitsByLimitId"]["codex_bengalfox"]["credits"] = json!({"balance": "99"});
        assert_eq!(codex_usage_reading(&result).unwrap().credits_balance, None);
        // Older app servers supply only the single account bucket.
        result
            .as_object_mut()
            .unwrap()
            .remove("rateLimitsByLimitId");
        result["rateLimits"]["credits"] = json!({"balance": "12500"});
        assert_eq!(
            codex_usage_reading(&result)
                .unwrap()
                .credits_balance
                .as_deref(),
            Some("12500")
        );
    }

    #[test]
    fn codex_credit_eligibility_uses_provider_flags_and_preserves_real_refusals() {
        use seeddesk_workflow::provider_usage::{ProviderCapacity, ProviderUsage};
        let mut result = json!({"rateLimits": {
            "limitId": "codex", "primary": {"usedPercent": 100, "windowDurationMins": 10080}
        }});
        let model = AgentModel::CodexAstra.repair_model();
        let capacity = |result: &Value| {
            let reading = codex_usage_reading(result).unwrap();
            let mut usage = ProviderUsage::default();
            usage.record_reading(reading.windows, 1_000);
            usage.codex_capacity = Some(reading.capacity);
            usage.capacity(model, 1_001)
        };
        for (credits, expected) in [
            (
                json!({"hasCredits": true, "unlimited": false, "balance": "0.00000001"}),
                ProviderCapacity::Credits,
            ),
            (
                json!({"hasCredits": true, "unlimited": false, "balance": null}),
                ProviderCapacity::Credits,
            ),
            (
                json!({"hasCredits": false, "unlimited": true}),
                ProviderCapacity::Credits,
            ),
            (
                json!({"hasCredits": false, "unlimited": false, "balance": "0"}),
                ProviderCapacity::Unavailable,
            ),
            (
                json!({"hasCredits": false, "unlimited": false, "balance": "99"}),
                ProviderCapacity::Unavailable,
            ),
            (json!({"balance": "99"}), ProviderCapacity::Unavailable),
            (Value::Null, ProviderCapacity::Unavailable),
        ] {
            result["rateLimits"]["credits"] = credits;
            assert_eq!(capacity(&result), expected, "{result}");
        }
        result["rateLimits"]["credits"] = json!({"hasCredits": true, "unlimited": false});
        result["ordinaryUsageAllowed"] = json!(false);
        assert_eq!(
            capacity(&result),
            ProviderCapacity::Credits,
            "included permission is separate from credits"
        );
        for (field, value) in [
            (
                "rateLimitReachedType",
                json!("workspace_owner_credits_depleted"),
            ),
            ("spendControlReached", json!(true)),
        ] {
            result["rateLimits"][field] = value;
            assert_eq!(capacity(&result), ProviderCapacity::Unavailable);
            result["rateLimits"].as_object_mut().unwrap().remove(field);
        }
        // Unlimited credit accounts need not report an included window.
        result["rateLimits"]["primary"] = Value::Null;
        assert_eq!(capacity(&result), ProviderCapacity::Credits);
        result["rateLimits"]["credits"] =
            json!({"hasCredits": false, "unlimited": false, "balance": "0"});
        assert_eq!(capacity(&result), ProviderCapacity::Unavailable);
        // A separately metered model's credits never stand in for the account.
        result["rateLimitsByLimitId"] = json!({
            "codex": {"primary": {"usedPercent": 100, "windowDurationMins": 10080}},
            "other": {"limitName": "other", "credits": {"hasCredits": true, "unlimited": true}}
        });
        assert_eq!(capacity(&result), ProviderCapacity::Unavailable);
    }

    /// Codex marks a bucket rate_limit_reached whenever its included allowance is spent, which is
    /// not a refusal: flagged credits continue past it in either account view, while real refusals
    /// still stop the account.
    #[test]
    fn the_ordinary_rate_limit_marker_leaves_spent_included_usage_to_credits() {
        use seeddesk_workflow::provider_usage::{
            ProviderCapacity, ProviderUsage, USAGE_STALE_AFTER_MS,
        };
        let with_credits = json!({"hasCredits": true, "unlimited": false, "balance": "12.5"});
        let without_credits = json!({"hasCredits": false, "unlimited": false, "balance": "0"});
        let astra = AgentModel::CodexAstra.repair_model();
        let usage = |result: &Value| {
            let reading = codex_usage_reading(result).unwrap();
            let mut usage = ProviderUsage::default();
            usage.record_reading(reading.windows, 1_000);
            usage.codex_capacity = Some(reading.capacity);
            usage
        };
        let capacity = |result: &Value| usage(result).capacity(astra, 1_001);
        let multi = codex_included_spent_result(with_credits.clone());
        let mut single = multi.clone();
        single
            .as_object_mut()
            .unwrap()
            .remove("rateLimitsByLimitId");
        let set = |result: &mut Value, field: &str, value: Value| {
            for path in ["/rateLimits", "/rateLimitsByLimitId/codex"] {
                if let Some(bucket) = result.pointer_mut(path) {
                    bucket[field] = value.clone();
                }
            }
        };
        for second in [multi, single] {
            let reading = codex_usage_reading(&second).unwrap();
            assert!(reading.capacity.refused_scopes.is_empty(), "{second}");
            assert_eq!(reading.capacity.included_allowed, Some(false));
            assert_eq!(reading.credits_balance.as_deref(), Some("12.5"));
            assert_eq!(capacity(&second), ProviderCapacity::Credits, "{second}");
            // The marker alone records the spent allowance.
            let mut marker_only = second.clone();
            marker_only
                .as_object_mut()
                .unwrap()
                .remove("ordinaryUsageAllowed");
            set(
                &mut marker_only,
                "primary",
                json!({"usedPercent": 40, "windowDurationMins": 300}),
            );
            assert_eq!(
                codex_usage_reading(&marker_only)
                    .unwrap()
                    .capacity
                    .included_allowed,
                Some(false)
            );
            assert_eq!(capacity(&marker_only), ProviderCapacity::Credits);
            // A stale reading's credits supply nothing.
            assert_eq!(
                usage(&second).capacity(astra, 1_001 + USAGE_STALE_AFTER_MS),
                ProviderCapacity::Unavailable
            );
            // Main: the same spent allowance without credits. A balance alone,
            // or no credit flags at all, never grants credit use.
            for credits in [
                without_credits.clone(),
                json!({"balance": "12.5"}),
                Value::Null,
            ] {
                let mut main = second.clone();
                set(&mut main, "credits", credits);
                assert_eq!(capacity(&main), ProviderCapacity::Unavailable, "{main}");
            }
            // Real refusals stop the account whatever its credits.
            for (field, value) in [
                ("spendControlReached", json!(true)),
                (
                    "rateLimitReachedType",
                    json!("workspace_owner_credits_depleted"),
                ),
                (
                    "rateLimitReachedType",
                    json!("workspace_member_usage_limit_reached"),
                ),
                ("rateLimitReachedType", json!("a_marker_codex_adds_later")),
            ] {
                let mut refused = second.clone();
                set(&mut refused, field, value);
                assert_eq!(
                    codex_usage_reading(&refused)
                        .unwrap()
                        .capacity
                        .refused_scopes,
                    vec![None],
                    "{refused}"
                );
                assert_eq!(
                    capacity(&refused),
                    ProviderCapacity::Unavailable,
                    "{refused}"
                );
            }
        }
        // A separately metered model reaching its own limit refuses that
        // model even with credits, and leaves the others on credits.
        let scope = astra.usage_scope_names()[0];
        let mut scoped = codex_included_spent_result(with_credits);
        scoped["rateLimitsByLimitId"]["codex_astra"] = json!({
            "limitId": "codex_astra",
            "limitName": scope,
            "primary": {"usedPercent": 100, "windowDurationMins": 10080},
            "rateLimitReachedType": "rate_limit_reached"
        });
        let reading = codex_usage_reading(&scoped).unwrap();
        assert_eq!(
            reading.capacity.refused_scopes,
            vec![Some(scope.to_owned())]
        );
        assert_eq!(capacity(&scoped), ProviderCapacity::Unavailable);
        let other = AgentModel::CodexSol.repair_model();
        assert!(!other.usage_scope_names().contains(&scope));
        assert_eq!(
            usage(&scoped).capacity(other, 1_001),
            ProviderCapacity::Credits
        );
    }

    #[test]
    fn codex_limit_reset_credits_keep_zero_and_refuse_non_counts() {
        let mut result = json!({
            "rateLimits": {
                "limitId": "codex",
                "primary": {"usedPercent": 40, "windowDurationMins": 10080, "resetsAt": 1_786_320_000_u64}
            },
            "rateLimitResetCredits": {"availableCount": 0, "credits": []}
        });
        assert_eq!(
            codex_usage_reading(&result).unwrap().limit_resets_available,
            Some(0),
            "zero is an available-count reading, not an absent reading"
        );

        result["rateLimitResetCredits"]["availableCount"] = json!(-1);
        assert_eq!(
            codex_usage_reading(&result).unwrap().limit_resets_available,
            None,
            "a negative number cannot claim how many resets remain"
        );
    }

    #[test]
    fn claude_limits_are_read_from_the_endpoints_complete_metering() {
        let windows = claude_usage_windows(&claude_usage_response()).unwrap();

        // The account's own weekly window leads the one metering a single
        // model, even at half its share: a sub-limit of one model nearly
        // spent says nothing about what the rest of the plan has left.
        assert_eq!(
            windows,
            vec![
                UsageWindow {
                    label: "weekly".to_owned(),
                    scope: None,
                    used_percent: 50,
                    resets_at_unix_ms: Some(1_786_449_600_000),
                },
                UsageWindow {
                    label: "session".to_owned(),
                    scope: None,
                    used_percent: 20,
                    resets_at_unix_ms: Some(1_785_931_200_000),
                },
                UsageWindow {
                    label: "weekly".to_owned(),
                    scope: Some("Fable".to_owned()),
                    used_percent: 80,
                    resets_at_unix_ms: Some(1_786_449_600_000),
                },
            ]
        );
        assert!(
            claude_usage_windows(&json!({"five_hour": {"utilization": 10.0}})).is_err(),
            "an answer without the metering is no reading"
        );
    }

    #[test]
    fn reported_shares_stay_inside_the_range_a_share_can_have() {
        let windows = claude_usage_windows(&json!({
            "limits": [
                {"kind": "session", "percent": 140, "resets_at": null},
                {"kind": "weekly_all", "percent": -3, "resets_at": null},
                {
                    "kind": "weekly_scoped",
                    "percent": 84.5,
                    "resets_at": null,
                    "scope": {"model": {"display_name": "Fable"}}
                }
            ]
        }))
        .unwrap();

        assert_eq!(windows[0].used_percent, 100);
        assert_eq!(windows[1].used_percent, 0);
        assert_eq!(
            windows[2].used_percent, 85,
            "a fractional share is read to the nearest whole percent"
        );
        assert_eq!(windows[0].resets_at_unix_ms, None);
    }

    #[test]
    fn a_reading_keeps_the_binding_windows_and_drops_the_rest() {
        let windows = order_usage_windows(
            (0..u32::try_from(MAX_USAGE_WINDOWS).unwrap() + 4)
                .map(|index| UsageWindow {
                    label: format!("window {index}"),
                    scope: None,
                    used_percent: index,
                    resets_at_unix_ms: None,
                })
                .collect(),
        );

        assert_eq!(windows.len(), MAX_USAGE_WINDOWS);
        assert!(
            windows
                .windows(2)
                .all(|pair| pair[0].used_percent >= pair[1].used_percent),
            "the most consumed window leads, so the dropped ones are the least binding"
        );
    }

    #[test]
    fn limit_windows_are_named_by_how_long_they_run() {
        assert_eq!(usage_window_label(Some(10080)), "weekly");
        assert_eq!(usage_window_label(Some(1440)), "daily");
        assert_eq!(usage_window_label(Some(300)), "5h");
        assert_eq!(usage_window_label(Some(45)), "45m");
        assert_eq!(usage_window_label(None), "limit");
        assert_eq!(claude_window_label("session"), "session");
        assert_eq!(claude_window_label("weekly_all"), "weekly");
        assert_eq!(claude_window_label("weekly_scoped"), "weekly");
        assert_eq!(claude_window_label("monthly_all"), "monthly all");
        assert_eq!(claude_window_label(""), "limit");

        // A scoped limit runs the same window the shared one does. The shared
        // helper still joins both names; the panel uses only the model so the
        // narrow submeter column is not truncated.
        let scoped = UsageWindow {
            label: "weekly".to_owned(),
            scope: Some("Fable".to_owned()),
            used_percent: 84,
            resets_at_unix_ms: None,
        };
        assert_eq!(scoped.display_label(), "weekly Fable");
        assert_eq!(usage_panel_label(&scoped), "Fable");
        assert_eq!(
            UsageWindow {
                scope: None,
                ..scoped.clone()
            }
            .display_label(),
            "weekly"
        );
        assert_eq!(
            usage_panel_label(&UsageWindow {
                scope: None,
                ..scoped
            }),
            "weekly"
        );
    }

    #[test]
    fn provider_prose_cannot_grow_the_published_file_or_the_panel() {
        assert_eq!(sanitize_usage_text(" a\tb\nc "), "a b c");
        assert_eq!(
            sanitize_usage_text(&"x".repeat(MAX_USAGE_TEXT_CHARACTERS * 3))
                .chars()
                .count(),
            MAX_USAGE_TEXT_CHARACTERS
        );
    }

    #[test]
    fn rfc3339_resets_become_the_instant_they_name() {
        assert_eq!(parse_rfc3339_unix_ms("1970-01-01T00:00:00Z").unwrap(), 0);
        assert_eq!(
            parse_rfc3339_unix_ms("2024-02-29T12:00:00Z").unwrap(),
            1_709_208_000_000
        );
        assert_eq!(
            parse_rfc3339_unix_ms("2026-08-11T12:00:00.500000+00:00").unwrap(),
            1_786_449_600_000
        );
        // An offset is what the clock runs ahead of UTC, so it comes off the
        // instant rather than being ignored.
        assert_eq!(
            parse_rfc3339_unix_ms("2026-08-11T14:00:00+02:00").unwrap(),
            1_786_449_600_000
        );
        assert_eq!(
            parse_rfc3339_unix_ms("2026-08-11T07:00:00-05:00").unwrap(),
            1_786_449_600_000
        );

        for malformed in [
            "2026-08-11",
            "2026-08-11 12:00:00Z",
            "2026-08-11T12:00Z",
            "2026-13-10T18:00:00Z",
            "2026-08-11T25:00:00Z",
            "2026-08-11T12:00:00",
            "2026-08-11T12:00:00+0200",
            "not a timestamp",
        ] {
            assert!(
                parse_rfc3339_unix_ms(malformed).is_err(),
                "{malformed:?} is not a reset this may draw a countdown to"
            );
        }
    }

    #[test]
    fn a_countdown_is_read_at_the_coarsest_scale_that_still_says_something() {
        assert_eq!(usage_reset_text(0), "resetting");
        assert_eq!(usage_reset_text(30_000), "resetting");
        assert_eq!(usage_reset_text(12 * 60_000), "resets in 12m");
        assert_eq!(usage_reset_text(3 * 3_600_000), "resets in 3h");
        assert_eq!(
            usage_reset_text(3 * 3_600_000 + 12 * 60_000),
            "resets in 3h 12m"
        );
        assert_eq!(usage_reset_text(2 * 86_400_000), "resets in 2d");
        assert_eq!(
            usage_reset_text(2 * 86_400_000 + 4 * 3_600_000 + 59 * 60_000),
            "resets in 2d 4h"
        );
        assert_eq!(usage_time_left_text(30_000), "resetting");
        assert_eq!(usage_time_left_text(12 * 60_000), "12m");
        assert_eq!(usage_time_left_text(3 * 3_600_000), "3h");
        assert_eq!(
            usage_time_left_text(2 * 86_400_000 + 4 * 3_600_000),
            "2d 4h"
        );
    }

    #[test]
    fn the_reset_marker_rides_the_window_from_right_to_left() {
        const DAY_MS: u64 = 86_400_000;
        const WEEK_MS: u64 = 7 * DAY_MS;
        let now = 1_000_000_000_000;

        assert_eq!(usage_window_duration_ms("weekly"), Some(WEEK_MS));
        assert_eq!(usage_window_duration_ms("session"), Some(5 * 3_600_000));
        assert_eq!(usage_window_duration_ms("5h"), Some(5 * 3_600_000));
        assert_eq!(usage_window_duration_ms("limit"), None);

        // A window that just began sits the marker on the right; one that is
        // due sits it on the left; one halfway through sits it in the middle.
        let weekly = |resets_at| UsageWindow {
            label: "weekly".to_owned(),
            scope: None,
            used_percent: 0,
            resets_at_unix_ms: Some(resets_at),
        };
        assert_eq!(
            usage_reset_remaining_percent(&weekly(now + WEEK_MS), now),
            Some(100)
        );
        assert_eq!(
            usage_reset_remaining_percent(&weekly(now + WEEK_MS / 2), now),
            Some(50)
        );
        assert_eq!(usage_reset_remaining_percent(&weekly(now), now), Some(0));
        assert_eq!(
            usage_reset_remaining_percent(
                &UsageWindow {
                    label: "weekly".to_owned(),
                    scope: None,
                    used_percent: 0,
                    resets_at_unix_ms: None,
                },
                now
            ),
            None,
            "an undated reset has no place to put the marker"
        );
    }

    #[test]
    fn the_panel_meters_each_providers_displayed_windows() {
        let now = 1_786_200_000_000;
        let CodexUsageReading {
            windows: codex_windows,
            limit_resets_available,
            credits_balance,
            ..
        } = codex_usage_reading(&codex_rate_limits_result()).unwrap();
        let mut snapshot = UsageSnapshot::default();
        snapshot
            .provider_mut(UsageProvider::Codex)
            .record_reading(codex_windows, now);
        snapshot
            .provider_mut(UsageProvider::Claude)
            .record_reading(claude_usage_windows(&claude_usage_response()).unwrap(), now);
        snapshot.provider_mut(UsageProvider::Gemini).record_reading(
            vec![
                UsageWindow {
                    label: "weekly".to_owned(),
                    scope: None,
                    used_percent: 20,
                    resets_at_unix_ms: Some(now + 3 * 86_400_000),
                },
                UsageWindow {
                    label: "session".to_owned(),
                    scope: None,
                    used_percent: 10,
                    resets_at_unix_ms: Some(now + 2 * 3_600_000),
                },
            ],
            now,
        );

        let rows = usage_rows(
            &UsageReading::Published(Box::new(snapshot), limit_resets_available, credits_balance),
            now,
        );

        assert_eq!(
            rows,
            vec![
                UsageRow {
                    backend: Backend::Codex,
                    security: None,
                    account_label: None,
                    account: None,
                    limit_resets_available: Some(1),
                    credits_balance: None,
                    remaining_percent: None,
                    reset_remaining_percent: None,
                    detail: String::new(),
                    window: String::new(),
                    failed: false,
                    stale: Some(usage_stale_text(now, now)),
                    submeters: vec![
                        UsageSubmeter {
                            label: "weekly".into(),
                            remaining_percent: 10,
                            reset_remaining_percent: Some(19),
                            detail: "1d 9h".into()
                        },
                        UsageSubmeter {
                            label: "5h".into(),
                            remaining_percent: 100,
                            reset_remaining_percent: Some(0),
                            detail: "reset passed".into()
                        },
                    ],
                },
                // The account's own weekly and session windows lead as separate meters, followed by
                // any single-model weekly sub-limit after plan-wide capacity.
                UsageRow {
                    backend: Backend::Claude,
                    security: None,
                    account_label: None,
                    account: None,
                    limit_resets_available: None,
                    credits_balance: None,
                    remaining_percent: None,
                    reset_remaining_percent: None,
                    detail: String::new(),
                    window: String::new(),
                    failed: false,
                    stale: Some(usage_stale_text(now, now)),
                    submeters: vec![
                        UsageSubmeter {
                            label: "weekly".to_owned(),
                            remaining_percent: 50,
                            reset_remaining_percent: Some(41),
                            detail: "2d 21h".to_owned(),
                        },
                        UsageSubmeter {
                            label: "session".to_owned(),
                            remaining_percent: 100,
                            reset_remaining_percent: Some(0),
                            detail: "reset passed".to_owned(),
                        },
                        UsageSubmeter {
                            label: "Fable".to_owned(),
                            remaining_percent: 20,
                            reset_remaining_percent: Some(41),
                            detail: "2d 21h".to_owned(),
                        },
                    ],
                },
                UsageRow {
                    backend: Backend::Gemini,
                    security: None,
                    account_label: None,
                    account: None,
                    limit_resets_available: None,
                    credits_balance: None,
                    remaining_percent: None,
                    reset_remaining_percent: None,
                    detail: String::new(),
                    window: String::new(),
                    failed: false,
                    stale: None,
                    submeters: vec![
                        UsageSubmeter {
                            label: "weekly".to_owned(),
                            remaining_percent: 80,
                            reset_remaining_percent: Some(42),
                            detail: "3d".to_owned(),
                        },
                        UsageSubmeter {
                            label: "session".to_owned(),
                            remaining_percent: 90,
                            reset_remaining_percent: Some(40),
                            detail: "2h".to_owned(),
                        },
                    ],
                },
            ]
        );
    }

    #[test]
    fn the_codex_row_meters_the_week_and_five_hour_window_separately() {
        let now = 1_786_200_000_000;
        let windows = codex_usage_windows(&json!({
            "rateLimitsByLimitId": {
                "codex": {
                    "limitName": null,
                    "primary": {"usedPercent": 47, "windowDurationMins": 10080, "resetsAt": 1_786_800_000},
                    "secondary": {"usedPercent": 100, "windowDurationMins": 300, "resetsAt": 1_786_200_060}
                },
                "codex_fakemodel": {
                    "limitName": "Fake Model",
                    "primary": {"usedPercent": 5, "windowDurationMins": 10080, "resetsAt": 1_786_800_000},
                    "secondary": null
                }
            }
        }))
        .unwrap();
        assert_eq!(
            windows.first().map(|window| window.label.clone()),
            Some("5h".to_owned()),
            "the reading itself still records the most consumed window first"
        );
        // The single diagnostic answer still names the week, while the UI
        // must also show why the account currently needs credits.
        assert_eq!(
            answering_window(Backend::Codex, &windows).map(UsageWindow::display_label),
            Some("weekly".to_owned())
        );
        let mut snapshot = UsageSnapshot::default();
        snapshot
            .provider_mut(UsageProvider::Codex)
            .record_reading(windows, now);

        let reading = UsageReading::Published(Box::new(snapshot), Some(2), Some("12500".into()));
        let row = usage_row(Backend::Codex, &reading, now);
        assert!(row.window.is_empty());
        assert_eq!(row.remaining_percent, None);
        assert_eq!(row.limit_resets_available, Some(2));
        assert_eq!(row.credits_balance.as_deref(), Some("12500"));
        assert_eq!(
            row.submeters
                .iter()
                .map(|meter| (meter.label.as_str(), meter.remaining_percent))
                .collect::<Vec<_>>(),
            [("weekly", 53), ("5h", 0)],
            "model-scoped buckets do not add columns to the account's two bars"
        );
        assert_ne!(
            row.submeters[0].reset_remaining_percent,
            row.submeters[1].reset_remaining_percent
        );
        assert!(row.stale.is_none());
        let after_reset = usage_row(Backend::Codex, &reading, now + 60_000);
        assert_eq!(after_reset.submeters[0].remaining_percent, 53);
        assert_eq!(after_reset.submeters[1].remaining_percent, 100);
        assert_eq!(after_reset.submeters[1].detail, "reset passed");
        assert!(
            after_reset.stale.is_some(),
            "the short-window reset is an estimate until refreshed"
        );

        let mut lone = UsageSnapshot::default();
        lone.codex.record_reading(
            vec![UsageWindow {
                label: "weekly".into(),
                scope: None,
                used_percent: 47,
                resets_at_unix_ms: None,
            }],
            now,
        );
        let row = usage_row(
            Backend::Codex,
            &UsageReading::Published(Box::new(lone), None, None),
            now,
        );
        assert!(row.submeters.is_empty());
        assert_eq!(row.remaining_percent, Some(53));
    }

    #[test]
    fn the_claude_row_meters_the_week_and_the_session_running_inside_it() {
        let now = 1_786_200_000_000;
        let windows = claude_usage_windows(&json!({
            "limits": [
                {
                    "kind": "session",
                    "percent": 92,
                    "resets_at": "2026-08-08T16:40:00.500000+00:00",
                    "scope": null
                },
                {
                    "kind": "weekly_all",
                    "percent": 20,
                    "resets_at": "2026-08-11T12:00:00.500000+00:00",
                    "scope": null
                }
            ]
        }))
        .unwrap();
        assert_eq!(
            windows.first().map(|window| window.label.clone()),
            Some("session".to_owned()),
            "the reading itself still records the most consumed window first"
        );
        // The week is still the one window the reading is named by, because
        // what the subscription has left is what a single answer must be.
        assert_eq!(
            answering_window(Backend::Claude, &windows).map(UsageWindow::display_label),
            Some("weekly".to_owned())
        );
        let mut snapshot = UsageSnapshot::default();
        snapshot
            .provider_mut(UsageProvider::Claude)
            .record_reading(windows, now);

        let rows = usage_rows(
            &UsageReading::Published(Box::new(snapshot), None, None),
            now,
        );

        // The five-hour session window cycles independently of the weekly subscription allowance,
        // so the row meters both (week first) with separate progress and reset times.
        assert_eq!(
            rows[1],
            UsageRow {
                backend: Backend::Claude,
                security: None,
                account_label: None,
                account: None,
                limit_resets_available: None,
                credits_balance: None,
                remaining_percent: None,
                reset_remaining_percent: None,
                detail: String::new(),
                window: String::new(),
                failed: false,
                stale: None,
                submeters: vec![
                    UsageSubmeter {
                        label: "weekly".to_owned(),
                        remaining_percent: 80,
                        reset_remaining_percent: Some(41),
                        detail: "2d 21h".to_owned(),
                    },
                    UsageSubmeter {
                        label: "session".to_owned(),
                        remaining_percent: 8,
                        reset_remaining_percent: Some(40),
                        detail: "2h".to_owned(),
                    },
                ],
            }
        );

        let mut weekless = UsageSnapshot::default();
        weekless.provider_mut(UsageProvider::Claude).record_reading(
            vec![
                UsageWindow {
                    label: "session".to_owned(),
                    scope: None,
                    used_percent: 92,
                    resets_at_unix_ms: None,
                },
                UsageWindow {
                    label: "weekly".to_owned(),
                    scope: Some("Fable".to_owned()),
                    used_percent: 84,
                    resets_at_unix_ms: None,
                },
            ],
            now,
        );

        let rows = usage_rows(
            &UsageReading::Published(Box::new(weekless), None, None),
            now,
        );

        // An account without its own weekly window still draws every reported window: its session
        // window leads ahead of any single-model weekly sub-limit.
        assert_eq!(rows[1].remaining_percent, None);
        assert_eq!(
            rows[1].submeters,
            vec![
                UsageSubmeter {
                    label: "session".to_owned(),
                    remaining_percent: 8,
                    reset_remaining_percent: None,
                    detail: String::new(),
                },
                UsageSubmeter {
                    label: "Fable".to_owned(),
                    remaining_percent: 16,
                    reset_remaining_percent: None,
                    detail: String::new(),
                },
            ]
        );

        let mut lone = UsageSnapshot::default();
        lone.provider_mut(UsageProvider::Claude).record_reading(
            vec![UsageWindow {
                label: "session".to_owned(),
                scope: None,
                used_percent: 92,
                resets_at_unix_ms: Some(now + 2 * 3_600_000),
            }],
            now,
        );

        let rows = usage_rows(&UsageReading::Published(Box::new(lone), None, None), now);

        // A reading naming one window alone has no row of meters to divide,
        // and the row keeps the category beside the same compact reset time.
        assert!(rows[1].submeters.is_empty());
        assert_eq!(rows[1].remaining_percent, Some(8));
        assert_eq!(rows[1].detail, "session · 2h");
    }

    #[test]
    fn a_limit_the_endpoint_adds_becomes_its_own_meter_without_a_code_change() {
        // Anthropic changes limit shapes over time, so every reported window is drawn dynamically:
        // account-wide before model-scoped, with longer windows first within each.
        let windows = claude_usage_windows(&json!({
            "limits": [
                {"kind": "session", "percent": 15, "resets_at": null, "scope": null},
                {"kind": "monthly_all", "percent": 55.4, "resets_at": null, "scope": null},
                {"kind": "weekly_all", "percent": 13, "resets_at": null, "scope": null},
                {
                    "kind": "weekly_scoped",
                    "percent": 2,
                    "resets_at": null,
                    "scope": {"model": {"id": null, "display_name": "Fable"}, "surface": null}
                }
            ]
        }))
        .unwrap();

        let meters = usage_submeters(&windows, 1_786_200_000_000)
            .unwrap()
            .iter()
            .map(|meter| (meter.label.clone(), meter.remaining_percent))
            .collect::<Vec<_>>();

        assert_eq!(
            meters,
            vec![
                ("weekly".to_owned(), 87),
                ("session".to_owned(), 85),
                // A window whose name gives no length is still metered, after
                // the ones whose names do.
                ("monthly all".to_owned(), 45),
                ("Fable".to_owned(), 98),
            ]
        );
    }

    #[test]
    fn a_failed_provider_keeps_its_cached_share_with_a_warning() {
        let mut snapshot = UsageSnapshot::default();
        snapshot.provider_mut(UsageProvider::Codex).record_reading(
            vec![UsageWindow {
                label: "weekly".to_owned(),
                scope: None,
                used_percent: 40,
                resets_at_unix_ms: None,
            }],
            1_000,
        );
        snapshot
            .provider_mut(UsageProvider::Codex)
            .record_failure("the network is unreachable", 2_000);

        let rows = usage_rows(
            &UsageReading::Published(Box::new(snapshot), None, None),
            2_000,
        );

        assert_eq!(rows[0].remaining_percent, Some(60));
        assert!(!rows[0].failed);
        assert_eq!(rows[0].detail, "weekly");
        assert!(rows[0]
            .stale
            .as_deref()
            .unwrap()
            .contains("less than a minute ago"));
        assert_eq!(
            rows[1],
            UsageRow {
                backend: Backend::Claude,
                security: None,
                account_label: None,
                account: None,
                limit_resets_available: None,
                credits_balance: None,
                remaining_percent: None,
                reset_remaining_percent: None,
                detail: "reading".to_owned(),
                window: String::new(),
                failed: false,
                stale: None,
                submeters: Vec::new(),
            },
            "a provider with neither a reading nor a failure is simply not read yet"
        );
    }

    #[test]
    fn a_reading_nothing_is_refreshing_keeps_its_meter_and_reports_its_age() {
        let mut snapshot = UsageSnapshot::default();
        snapshot.provider_mut(UsageProvider::Codex).record_reading(
            vec![UsageWindow {
                label: "weekly".to_owned(),
                scope: None,
                used_percent: 40,
                resets_at_unix_ms: None,
            }],
            1_786_200_000_000,
        );
        let published = UsageReading::Published(Box::new(snapshot), None, None);

        let current = usage_rows(&published, 1_786_200_000_000 + USAGE_STALE_AFTER_MS);
        assert_eq!(current[0].remaining_percent, Some(60));
        assert!(!current[0].failed);
        assert!(current[0].stale.is_none());

        // A poller that stopped leaves a usable, explicitly stale estimate.
        let stale = usage_rows(
            &published,
            1_786_200_000_000 + USAGE_STALE_AFTER_MS + 60_000,
        );
        assert_eq!(stale[0].remaining_percent, Some(60));
        assert!(!stale[0].failed);
        assert!(stale[0]
            .stale
            .as_deref()
            .unwrap()
            .contains("Last updated 16m ago"));
    }

    #[test]
    fn the_published_file_names_only_the_providers_with_accounts() {
        let (_temporary, repository) = test_repository();
        let store = UsageStore::open(&repository).unwrap();
        let mut snapshot = UsageSnapshot::default();
        for backend in Backend::ALL {
            snapshot
                .provider_mut(backend.usage_provider())
                .record_reading(Vec::new(), 1_000);
        }
        store.publish(&snapshot).unwrap();
        // A merge manager or window started before Pi existed reads this same
        // file and refuses one with a provider it does not know.
        let read = r#"{"read_unix_ms":1000,"windows":[],"failure":null}"#;
        assert_eq!(
            fs::read_to_string(store.snapshot_path()).unwrap(),
            format!(
                "{{\"schema\":{USAGE_SNAPSHOT_SCHEMA},\"codex\":{read},\"claude\":{read},\"gemini\":{read}}}\n"
            )
        );
        let reopened = store.read().unwrap().unwrap();
        assert_eq!(reopened.gemini, snapshot.gemini);
        assert_eq!(reopened.pi, Default::default());
    }

    #[test]
    fn cached_usage_advances_each_reset_without_changing_the_saved_reading() {
        let (_temporary, repository) = test_repository();
        let store = UsageStore::open(&repository).unwrap();
        let now = 1_786_200_000_000;
        let mut snapshot = UsageSnapshot::default();
        let providers = [
            UsageProvider::Codex,
            UsageProvider::Claude,
            UsageProvider::Gemini,
        ];
        for provider in providers {
            let labels: &[&str] = match provider {
                UsageProvider::Codex => &["weekly"],
                UsageProvider::Claude | UsageProvider::Gemini => &["weekly", "session"],
                UsageProvider::Pi => &[],
            };
            snapshot.provider_mut(provider).record_reading(
                labels
                    .iter()
                    .map(|label| UsageWindow {
                        label: (*label).to_owned(),
                        scope: None,
                        used_percent: 60,
                        resets_at_unix_ms: Some(
                            now + if *label == "session" { 60_000 } else { 120_000 },
                        ),
                    })
                    .collect(),
                now,
            );
        }
        store.publish(&snapshot).unwrap();
        let initial = usage_rows(
            &UsageReading::Published(Box::new(snapshot.clone()), None, None),
            now,
        );
        assert!(initial.iter().all(|row| row.stale.is_none()));
        assert_eq!(initial[0].detail, "weekly · resets in 2m");

        for provider in providers {
            snapshot
                .provider_mut(provider)
                .record_failure("offline", now + 1);
        }
        store.publish(&snapshot).unwrap();
        // Reopen the durable store as a new Mutator window would.
        let reopened = UsageStore::open(&repository).unwrap();
        let reading = reopened.read_for_panel().unwrap();
        let halfway = usage_rows(&reading, now + 60_000);
        assert_eq!(halfway[0].remaining_percent, Some(40));
        assert_eq!(halfway[0].detail, "weekly · resets in 1m");
        assert_eq!(halfway[1].submeters[0].remaining_percent, 40);
        assert_eq!(halfway[1].submeters[1].remaining_percent, 100);
        assert_eq!(halfway[1].submeters[1].detail, "reset passed");
        assert!(halfway.iter().all(|row| row
            .stale
            .as_deref()
            .unwrap()
            .contains("Last updated 1m ago")));

        let after = usage_rows(&reading, now + 120_000);
        assert_eq!(after[0].remaining_percent, Some(100));
        assert_eq!(after[0].reset_remaining_percent, Some(0));
        assert!(after
            .iter()
            .flat_map(|row| &row.submeters)
            .all(|meter| meter.remaining_percent == 100));
        assert_eq!(
            reopened.read().unwrap(),
            Some(snapshot.clone()),
            "estimates never overwrite provider evidence"
        );
        assert_eq!(
            snapshot.codex.current_weekly_remaining(now + 120_000),
            None,
            "cached display estimates never authorize capacity decisions"
        );

        let fresh = now + 180_000;
        snapshot.codex.record_reading(
            vec![UsageWindow {
                label: "weekly".to_owned(),
                scope: None,
                used_percent: 23,
                resets_at_unix_ms: Some(fresh + 7 * 86_400_000),
            }],
            fresh,
        );
        store.publish(&snapshot).unwrap();
        let recovered = usage_rows(&reopened.read_for_panel().unwrap(), fresh);
        assert_eq!(recovered[0].remaining_percent, Some(77));
        assert!(recovered[0].stale.is_none());
        assert!(recovered[1].stale.is_some(), "recovery is per provider");

        // A reset makes even an otherwise fresh reading an estimate.
        let mut due = UsageSnapshot::default();
        due.codex.record_reading(
            vec![UsageWindow {
                label: "weekly".into(),
                scope: None,
                used_percent: 100,
                resets_at_unix_ms: Some(now + 1),
            }],
            now,
        );
        let row = usage_row(
            Backend::Codex,
            &UsageReading::Published(Box::new(due), None, None),
            now + 1,
        );
        assert_eq!(row.remaining_percent, Some(100));
        assert!(row.stale.is_some());
    }

    #[test]
    fn nothing_published_and_something_untrustworthy_are_told_apart() {
        let pending = usage_rows(&UsageReading::Pending, 0);
        assert_eq!(pending.len(), Backend::ACCOUNT_BACKED.len());
        assert!(pending
            .iter()
            .all(|row| !row.failed && row.detail == "reading"));

        let unreadable = usage_rows(&UsageReading::Unreadable("torn file".to_owned()), 0);
        assert_eq!(unreadable.len(), Backend::ACCOUNT_BACKED.len());
        assert!(unreadable
            .iter()
            .all(|row| row.failed && row.detail == "torn file"));
        assert!(unreadable.iter().all(|row| row.remaining_percent.is_none()));
    }

    #[test]
    fn a_reading_survives_the_file_every_window_draws_from() {
        let (_temporary, repository) = test_repository();
        let store = UsageStore::open(&repository).unwrap();

        assert_eq!(store.read().unwrap(), None, "nothing is published yet");

        let mut snapshot = UsageSnapshot::default();
        snapshot.provider_mut(UsageProvider::Claude).record_reading(
            claude_usage_windows(&claude_usage_response()).unwrap(),
            1_785_000_000_000,
        );
        snapshot
            .provider_mut(UsageProvider::Codex)
            .record_failure("codex is signed out", 1_785_000_000_001);
        store.publish(&snapshot).unwrap();

        assert_eq!(store.read().unwrap(), Some(snapshot));

        // A reading this window cannot trust is an error, never an absent
        // one: drawing a half-understood file would put a share on the panel
        // that no provider ever reported.
        seeddesk_atomic_file::write(store.snapshot_path(), b"{\"schema\":9999}\n").unwrap();
        assert!(store.read().is_err());
        seeddesk_atomic_file::write(store.snapshot_path(), b"not json\n").unwrap();
        assert!(store.read().is_err());
    }

    #[test]
    fn cached_codex_account_facts_survive_failure_but_not_a_newer_reading() {
        let (_temporary, repository) = test_repository();
        let store = UsageStore::open(&repository).unwrap();
        let now = 1_000;
        let mut snapshot = UsageSnapshot::default();
        snapshot.codex.record_reading(
            vec![UsageWindow {
                label: "weekly".to_owned(),
                scope: None,
                used_percent: 40,
                resets_at_unix_ms: None,
            }],
            now,
        );
        store.publish(&snapshot).unwrap();

        let mut presentation = UsagePresentationSnapshot::default();
        presentation.record_codex_account_facts(Some(1), Some("12500".into()), now);
        store.publish_presentation(&presentation).unwrap();
        assert_eq!(
            store.read_for_panel().unwrap(),
            UsageReading::Published(Box::new(snapshot.clone()), Some(1), Some("12500".into()))
        );

        presentation.record_codex_account_facts(Some(2), Some("60000.25".into()), now + 1);
        store.publish_presentation(&presentation).unwrap();
        assert_eq!(
            store.read_for_panel().unwrap(),
            UsageReading::Published(Box::new(snapshot.clone()), Some(2), Some("60000.25".into()))
        );
        snapshot
            .codex
            .record_failure("offline", now + USAGE_STALE_AFTER_MS + 1);
        store.publish(&snapshot).unwrap();
        assert_eq!(
            store.read_for_panel().unwrap(),
            UsageReading::Published(Box::new(snapshot.clone()), Some(2), Some("60000.25".into()))
        );
        let row = usage_row(
            Backend::Codex,
            &store.read_for_panel().unwrap(),
            now + USAGE_STALE_AFTER_MS + 60_000,
        );
        assert_eq!(row.limit_resets_available, Some(2));
        assert_eq!(row.credits_balance.as_deref(), Some("60000.25"));
        assert!(row.stale.is_some());

        snapshot
            .codex
            .record_reading(snapshot.codex.windows.clone(), now + 2);
        store.publish(&snapshot).unwrap();
        assert_eq!(
            store.read_for_panel().unwrap(),
            UsageReading::Published(Box::new(snapshot.clone()), None, None),
            "a newer reading must not inherit an older supplement"
        );

        // A successful provider response can omit the optional reset count.
        // The capacity meter remains available without that presentation fact.
        presentation.record_codex_account_facts(None, None, now + 2);
        store.publish_presentation(&presentation).unwrap();
        assert_eq!(
            store.read_for_panel().unwrap(),
            UsageReading::Published(Box::new(snapshot.clone()), None, None)
        );

        // The supplement never has authority over the meter itself. A torn
        // or foreign-schema presentation withholds the count and leaves the
        // independently valid shared capacity reading visible.
        seeddesk_atomic_file::write(store.presentation_snapshot_path(), b"not json\n").unwrap();
        assert_eq!(
            store.read_for_panel().unwrap(),
            UsageReading::Published(Box::new(snapshot), None, None)
        );
    }

    #[test]
    fn exactly_one_window_ever_publishes_provider_capacity() {
        // The election itself, which is what the kernel answers: no holder
        // is injected in its way, where a window would simply ask again.
        seeddesk_core::lock_diagnostics::contention::with_seed(None, one_window_publishes_capacity);
    }

    fn one_window_publishes_capacity() {
        let (_temporary, repository) = test_repository();
        let store = UsageStore::open(&repository).unwrap();
        // A second window opening the same repository is the same store: the
        // duty is held against the repository, not against a process's copy.
        let second = UsageStore::open(&repository).unwrap();

        let claim = store.claim_poller().unwrap().expect("the duty was free");
        assert!(
            second.claim_poller().unwrap().is_none(),
            "a window that lost the election never owns capacity polling"
        );

        // The duty is free again the moment its holder lets go — no timeout,
        // no repair — even while a child forked meanwhile still holds a copy
        // of the claim's descriptor.
        let _holder = seeddesk_test_seal::descriptors::ForkedDescriptorHolder::fork();
        drop(claim);
        assert!(
            second.claim_poller().unwrap().is_some(),
            "the duty was not free again"
        );
    }

    /// What one reading's CLI answered `get_usage` with, beside an
    /// `initialize` that named `account`.
    fn claude_cli_answers(usage: Value, account: Option<Value>) -> ClaudeUsageAnswers {
        ClaudeUsageAnswers { account, usage }
    }

    /// The limits part of a `get_usage` answer as the CLI gives it, fresh
    /// with `limits` or as its saved copy without.
    fn claude_cli_limits(fresh: bool) -> Value {
        let mut limits = json!({
            "five_hour": {"utilization": 50, "resets_at": "2030-01-01T05:00:00.500000+00:00", "limit_dollars": null, "used_dollars": null, "remaining_dollars": null, "locked_reason": null},
            "seven_day": {"utilization": 20, "resets_at": "2030-01-07T00:00:00.500000+00:00", "limit_dollars": null, "used_dollars": null, "remaining_dollars": null, "locked_reason": null},
            "seven_day_oauth_apps": null, "seven_day_opus": null, "seven_day_sonnet": null,
            "extra_usage": {"is_enabled": false, "monthly_limit": null, "used_credits": null, "utilization": null},
            "member_dashboard_available": false
        });
        if fresh {
            limits["limits"] = json!([
                {"kind": "session", "group": "session", "percent": 50, "severity": "normal", "resets_at": "2030-01-01T05:00:00.500000+00:00", "scope": null, "is_active": true},
                {"kind": "weekly_all", "group": "weekly", "percent": 20, "severity": "normal", "resets_at": "2030-01-07T00:00:00.500000+00:00", "scope": null, "is_active": false},
                {"kind": "weekly_scoped", "group": "weekly", "percent": 0, "severity": "normal", "resets_at": "2030-01-07T00:00:00+00:00", "scope": {"model": {"id": null, "display_name": "Fable"}, "surface": null}, "is_active": false}
            ]);
            limits["model_scoped"] = json!([{"display_name": "Fable", "utilization": 0, "resets_at": "2030-01-07T00:00:00+00:00"}]);
        }
        limits
    }

    fn claude_cli_success(available: bool, limits: Value) -> Value {
        json!({"subtype": "success", "request_id": CLAUDE_USAGE_REQUEST_ID, "response": {
            "session": {"total_cost_usd": 0, "total_api_duration_ms": 0, "total_duration_ms": 1000, "total_lines_added": 0, "total_lines_removed": 0, "model_usage": {}},
            "subscription_type": if available { json!("max") } else { Value::Null },
            "rate_limits_available": available,
            "rate_limits": limits,
            "behaviors": null
        }})
    }

    /// Only a fresh, fully recognized get_usage response counts as a Claude reading (parsed like
    /// the usage endpoint); any other or unrecognized shape fails loudly so CLI format changes
    /// never misreport figures.
    #[test]
    fn only_a_fresh_get_usage_answer_is_a_claude_reading() {
        let signed_in = Some(
            json!({"email": "<redacted>", "subscriptionType": "Claude Max", "apiProvider": "firstParty"}),
        );
        let fresh = claude_cli_answers(
            claude_cli_success(true, claude_cli_limits(true)),
            signed_in.clone(),
        );
        assert_eq!(
            claude_cli_usage_windows(&fresh, false).unwrap(),
            claude_usage_windows(&claude_cli_limits(true)).unwrap(),
            "the limits are the usage endpoint's own"
        );
        let windows = claude_cli_usage_windows(&fresh, true).unwrap();
        let read: Vec<(&str, Option<&str>, u32)> = windows
            .iter()
            .map(|window| {
                (
                    window.label.as_str(),
                    window.scope.as_deref(),
                    window.used_percent,
                )
            })
            .collect();
        assert_eq!(
            read,
            [
                ("session", None, 50),
                ("weekly", None, 20),
                ("weekly", Some("Fable"), 0)
            ]
        );
        assert_eq!(
            windows[1].resets_at_unix_ms,
            Some(parse_rfc3339_unix_ms("2030-01-07T00:00:00.500000+00:00").unwrap())
        );

        let failure = |answers: &ClaudeUsageAnswers, managed: bool| {
            let error = claude_cli_usage_windows(answers, managed)
                .expect_err("only a fresh answer is a reading");
            (error.to_string(), format!("{error:#}"))
        };
        let no_login = Some(json!({"tokenSource": "none", "apiProvider": "firstParty"}));
        let api_key = Some(
            json!({"tokenSource": "none", "apiKeySource": "ANTHROPIC_API_KEY", "apiProvider": "firstParty"}),
        );
        for (answers, managed, reason) in [
            (
                claude_cli_answers(
                    claude_cli_success(true, claude_cli_limits(false)),
                    signed_in.clone(),
                ),
                false,
                "Claude did not answer; only an older saved reading was offered",
            ),
            (
                claude_cli_answers(claude_cli_success(true, Value::Null), signed_in.clone()),
                false,
                "Claude did not answer, and no recent reading was saved",
            ),
            (
                claude_cli_answers(claude_cli_success(false, Value::Null), no_login.clone()),
                false,
                "Claude Code is not signed in to a Claude subscription · run claude auth login",
            ),
            (
                claude_cli_answers(claude_cli_success(false, Value::Null), no_login),
                true,
                "This Claude account is not signed in · press Sign in again in Settings",
            ),
            (
                claude_cli_answers(claude_cli_success(false, Value::Null), api_key),
                true,
                "Claude Code is set up with an API key, which has no subscription usage",
            ),
            (
                claude_cli_answers(
                    json!({"subtype": "error", "request_id": CLAUDE_USAGE_REQUEST_ID, "error": "Unsupported control request subtype: get_usage"}),
                    signed_in.clone(),
                ),
                false,
                "Claude Code could not read usage: Unsupported control request subtype: get_usage",
            ),
        ] {
            assert_eq!(failure(&answers, managed).0, reason);
        }

        // Every part of the answer a reading depends on is checked before
        // the limits are read.
        let mut strange = Vec::new();
        strange.push(json!({"request_id": CLAUDE_USAGE_REQUEST_ID, "response": {}}));
        strange.push(json!({"subtype": "success"}));
        strange.push(json!({"subtype": "success", "response": []}));
        let mut answer = claude_cli_success(true, claude_cli_limits(true));
        answer["response"]
            .as_object_mut()
            .unwrap()
            .remove("rate_limits_available");
        strange.push(answer);
        strange.push(claude_cli_success(true, json!("limits")));
        let mut answer = claude_cli_success(true, claude_cli_limits(true));
        answer["response"]["rate_limits"]["limits"] = json!([]);
        strange.push(answer);
        let mut answer = claude_cli_success(true, claude_cli_limits(true));
        answer["response"]["rate_limits"]["limits"] = json!({"kind": "session"});
        strange.push(answer);
        for (field, value) in [
            ("percent", Value::Null),
            ("percent", json!("53")),
            ("kind", Value::Null),
            ("resets_at", json!("tomorrow")),
            ("resets_at", json!(1_791_000_000)),
        ] {
            let mut answer = claude_cli_success(true, claude_cli_limits(true));
            answer["response"]["rate_limits"]["limits"][1][field] = value;
            strange.push(answer);
        }
        let mut answer = claude_cli_success(true, claude_cli_limits(true));
        for limit in answer["response"]["rate_limits"]["limits"]
            .as_array_mut()
            .unwrap()
        {
            let percent = limit.as_object_mut().unwrap().remove("percent").unwrap();
            limit["utilization"] = percent;
        }
        strange.push(answer);
        for usage in strange {
            let (shown, chain) =
                failure(&claude_cli_answers(usage.clone(), signed_in.clone()), false);
            assert_eq!(
                shown, "Claude Code answered in a form SeedDesk does not recognise",
                "{usage}"
            );
            assert!(
                chain.len() > shown.len(),
                "the cause is kept for diagnostics: {chain}"
            );
        }

        // A null reset is a limit with no date, which the limits name as such.
        let mut answer = claude_cli_success(true, claude_cli_limits(true));
        answer["response"]["rate_limits"]["limits"][2]["resets_at"] = Value::Null;
        let windows =
            claude_cli_usage_windows(&claude_cli_answers(answer, signed_in), false).unwrap();
        assert_eq!(windows[2].resets_at_unix_ms, None);
    }

    /// Below the release whose saved copy leaves its limits out, a saved copy
    /// looks exactly like a fresh reading, so no such release is asked.
    #[test]
    fn claude_code_releases_older_than_the_usage_floor_are_refused() {
        assert_eq!(claude_release_numbers("2.1.295"), Some([2, 1, 295]));
        assert_eq!(claude_release_numbers("2.1.300-beta.1"), Some([2, 1, 300]));
        for invalid in ["", "2.1", "x"] {
            assert_eq!(claude_release_numbers(invalid), None, "{invalid}");
        }
        assert_eq!(
            claude_cli_release("2.1.294 (Claude Code)"),
            Some([2, 1, 294])
        );
        assert_eq!(
            claude_cli_release("2.1.300-beta.1 (Claude Code)"),
            Some([2, 1, 300])
        );
        for unnamed in [
            "2.1 (Claude Code)",
            "2.1.294",
            "codex-cli 2.1.294",
            "x.1.294 (Claude Code)",
        ] {
            assert_eq!(claude_cli_release(unnamed), None, "{unnamed}");
            assert!(require_claude_usage_version(unnamed).is_err(), "{unnamed}");
        }
        for supported in [
            "2.1.277 (Claude Code)",
            "2.1.294 (Claude Code)",
            "2.2.0 (Claude Code)",
            "3.0.0 (Claude Code)",
        ] {
            assert!(
                require_claude_usage_version(supported).is_ok(),
                "{supported}"
            );
        }
        for old in [
            "2.1.276 (Claude Code)",
            "2.0.999 (Claude Code)",
            "1.9.999 (Claude Code)",
        ] {
            let refusal = require_claude_usage_version(old).unwrap_err().to_string();
            assert!(
                refusal.contains("is too old to read usage")
                    && refusal.contains("2.1.277 or newer"),
                "{refusal}"
            );
        }
    }

    #[test]
    fn a_failed_reading_shows_the_last_meter_as_stale_and_says_why() {
        // Before either window the sample reports resets.
        let now = parse_rfc3339_unix_ms("2030-01-01T00:00:00+00:00").unwrap();
        let mut snapshot = UsageSnapshot::default();
        snapshot.claude.record_reading(
            claude_usage_windows(&claude_cli_limits(true)).unwrap(),
            now - 60_000,
        );
        let current = usage_row(
            Backend::Claude,
            &UsageReading::Published(Box::new(snapshot.clone()), None, None),
            now,
        );
        assert_eq!(current.stale, None);
        snapshot.claude.record_failure(
            "Claude did not answer; only an older saved reading was offered",
            now,
        );
        let row = usage_row(
            Backend::Claude,
            &UsageReading::Published(Box::new(snapshot.clone()), None, None),
            now,
        );
        assert!(!row.failed);
        assert_eq!(
            row.submeters, current.submeters,
            "the meters are the last reading's"
        );
        let warning = row.stale.unwrap();
        assert_eq!(
            warning,
            format!(
                "Usage can't be read right now: Claude did not answer; only an older saved reading was offered. {}",
                usage_stale_text(now - 60_000, now)
            )
        );
        assert_eq!(snapshot.claude.current_weekly_remaining(now), None);
    }

    #[test]
    fn gemini_usage_windows_parses_5h_and_weekly_and_rejects_invalid_values() {
        let payload = json!({
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Other Models",
                            "buckets": [{"window": "5h", "remaining_fraction": 0.1}]
                        },
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {
                                    "window": "5h",
                                    "remaining_fraction": 0.75,
                                    "reset_time": "2026-11-26T05:00:00Z"
                                },
                                {
                                    "window": "weekly",
                                    "remaining_fraction": 0.40,
                                    "reset_time": "2026-12-01T00:00:00Z"
                                }
                            ]
                        }
                    ]
                }
            }
        });
        let windows = gemini_usage_windows(&payload).unwrap();
        assert_eq!(windows.len(), 2);
        // Most consumed window comes first (weekly 60% used before session 25% used).
        assert_eq!(windows[0].label, "weekly");
        assert_eq!(windows[0].used_percent, 60);
        assert!(windows[0].resets_at_unix_ms.is_some());
        assert_eq!(windows[1].label, "session");
        assert_eq!(windows[1].used_percent, 25);
        assert!(windows[1].resets_at_unix_ms.is_some());

        let invalid_fraction = json!({
            "command": {"data": {"groups": [{"name": "Gemini Models", "buckets": [{"window": "5h", "remaining_fraction": 1.5}]}]}}
        });
        assert!(gemini_usage_windows(&invalid_fraction).is_err());

        let empty_groups = json!({"command": {"data": {"groups": []}}});
        assert!(gemini_usage_windows(&empty_groups).is_err());
    }
}
