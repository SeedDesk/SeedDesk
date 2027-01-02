//! Shared durable contract for SeedDesk's bounded provider-capacity reading.
//!
//! One same-user process polls each provider under a kernel lock and publishes
//! this content-free account snapshot. Other processes read it without making
//! duplicate rate-limited requests. A failed or stale reading never claims a
//! remaining percentage.

use serde::{Deserialize, Deserializer, Serialize};

use crate::merge_manager_protocol::{RepairBackend, RepairModel};

pub const USAGE_STORE_DIRECTORY_NAME: &str = "mutator-usage";
pub const USAGE_SNAPSHOT_NAME: &str = "usage.json";
pub const USAGE_POLLER_LOCK_NAME: &str = "poller.lock";
pub const USAGE_SNAPSHOT_SCHEMA: u32 = 4;
pub const MAX_USAGE_SNAPSHOT_BYTES: u64 = 64 * 1024;
pub const USAGE_STALE_AFTER_MS: u64 = 900 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageProvider {
    Codex,
    Claude,
    Gemini,
    Pi,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageWindow {
    pub label: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub scope: Option<String>,
    pub used_percent: u32,
    #[serde(deserialize_with = "Option::deserialize")]
    pub resets_at_unix_ms: Option<u64>,
}

impl UsageWindow {
    pub fn display_label(&self) -> String {
        match &self.scope {
            Some(scope) => format!("{} {scope}", self.label),
            None => self.label.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageFailure {
    pub unix_ms: u64,
    pub detail: String,
}

/// Capacity is ordered without converting purchased credits to subscription
/// percentages. Unknown readings remain eligible for an exploratory repair.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProviderCapacity {
    Unavailable,
    #[default]
    Unknown,
    Credits,
    Included(u32),
}

impl ProviderCapacity {
    pub fn from_weekly(remaining: Option<u32>) -> Self {
        match remaining {
            Some(0) => Self::Unavailable,
            Some(left) => Self::Included(left),
            None => Self::Unknown,
        }
    }

    pub fn weekly_remaining(self) -> Option<u32> {
        match self {
            Self::Included(left) => Some(left),
            Self::Unavailable => Some(0),
            Self::Unknown | Self::Credits => None,
        }
    }
}

/// Authoritative credit eligibility; Codex may grant credits without a balance, and balance alone
/// never grants use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexCredits {
    pub has_credits: bool,
    pub unlimited: bool,
}

impl CodexCredits {
    pub fn usable(&self) -> bool {
        self.has_credits || self.unlimited
    }
}

/// Facts from the same Codex account/rateLimits/read as the usage windows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexCapacity {
    pub credits: Option<CodexCredits>,
    pub included_allowed: Option<bool>,
    /// Explicit provider refusals, unscoped for the whole account or scoped
    /// to a separately metered model. Credits cannot override these.
    pub refused_scopes: Vec<Option<String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderUsage {
    #[serde(deserialize_with = "Option::deserialize")]
    pub read_unix_ms: Option<u64>,
    pub windows: Vec<UsageWindow>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub failure: Option<UsageFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_capacity: Option<CodexCapacity>,
}

impl ProviderUsage {
    pub fn record_reading(&mut self, windows: Vec<UsageWindow>, unix_ms: u64) {
        self.read_unix_ms = Some(unix_ms);
        self.windows = windows;
        self.failure = None;
        self.codex_capacity = None;
    }

    pub fn record_failure(&mut self, detail: impl Into<String>, unix_ms: u64) {
        self.failure = Some(UsageFailure {
            unix_ms,
            detail: detail.into(),
        });
    }

    pub fn is_current(&self, now: u64) -> bool {
        self.failure.is_none()
            && self
                .read_unix_ms
                .is_some_and(|read| now.saturating_sub(read) <= USAGE_STALE_AFTER_MS)
    }

    /// The common account and backend eligibility rule. Only Codex's
    /// subscription-wide windows can fall back to credits; model-specific
    /// windows and explicit provider refusals still stop that model.
    pub fn capacity(&self, model: RepairModel, now: u64) -> ProviderCapacity {
        let codex = (model.backend() == Some(RepairBackend::Codex))
            .then_some(self.codex_capacity.as_ref())
            .flatten();
        if self.provider_refuses(model) {
            return ProviderCapacity::Unavailable;
        }
        let mut included_exhausted =
            codex.is_some_and(|facts| facts.included_allowed == Some(false));
        for window in self.windows.iter().filter(|window| {
            window.used_percent >= 100
                && crate::provider_accounts::window_meters_model(window, model)
        }) {
            if window.scope.is_some() {
                return ProviderCapacity::Unavailable;
            }
            included_exhausted = true;
        }
        let credits = self.is_current(now)
            && codex
                .and_then(|facts| facts.credits.as_ref())
                .is_some_and(CodexCredits::usable);
        if included_exhausted {
            return if credits {
                ProviderCapacity::Credits
            } else {
                ProviderCapacity::Unavailable
            };
        }
        match self.current_weekly_remaining(now) {
            Some(left) if left > 0 => ProviderCapacity::Included(left),
            _ if credits => ProviderCapacity::Credits,
            None if self.is_current(now)
                && self.windows.is_empty()
                && codex.and_then(|facts| facts.credits.as_ref()).is_some() =>
            {
                ProviderCapacity::Unavailable
            }
            remaining => ProviderCapacity::from_weekly(remaining),
        }
    }

    /// An explicit Codex quota or spend-control refusal applies even to credits.
    pub fn provider_refuses(&self, model: RepairModel) -> bool {
        let codex = (model.backend() == Some(RepairBackend::Codex))
            .then_some(self.codex_capacity.as_ref())
            .flatten();
        codex.is_some_and(|facts| {
            facts.refused_scopes.iter().any(|scope| {
                scope.as_ref().is_none_or(|scope| {
                    model
                        .usage_scope_names()
                        .iter()
                        .any(|name| scope.eq_ignore_ascii_case(name))
                })
            })
        })
    }

    /// The unscoped weekly share which is comparable between native Codex
    /// and Claude, or `None` when the latest reading cannot support a choice.
    pub fn current_weekly_remaining(&self, now_unix_ms: u64) -> Option<u32> {
        if !self.is_current(now_unix_ms) {
            return None;
        }
        self.windows
            .iter()
            .find(|window| window.scope.is_none() && window.label == "weekly")
            .map(|window| 100_u32.saturating_sub(window.used_percent.min(100)))
    }
}

/// Accepts and discards retired "cursor" fields in old snapshots while keeping deny_unknown_fields.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RetiredUsageField;

impl<'de> Deserialize<'de> for RetiredUsageField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        serde::de::IgnoredAny::deserialize(deserializer).map(|_| Self)
    }
}

/// Wire shape for [`UsageSnapshot`] deserialization: accepts and discards a
/// retired `cursor` entry from snapshots written before Cursor was removed,
/// while still rejecting unknown fields.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UsageSnapshotWire {
    schema: u32,
    codex: ProviderUsage,
    claude: ProviderUsage,
    #[serde(default, rename = "cursor")]
    _retired_cursor: RetiredUsageField,
    #[serde(default)]
    gemini: ProviderUsage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "UsageSnapshotWire")]
pub struct UsageSnapshot {
    pub schema: u32,
    pub codex: ProviderUsage,
    pub claude: ProviderUsage,
    pub gemini: ProviderUsage,
    /// Always the empty reading, and never written: Pi has no account whose
    /// usage could be read, and a running program that knows no Pi refuses a
    /// snapshot naming a provider it does not know.
    #[serde(skip)]
    pub pi: ProviderUsage,
}

impl From<UsageSnapshotWire> for UsageSnapshot {
    fn from(wire: UsageSnapshotWire) -> Self {
        Self {
            schema: wire.schema,
            codex: wire.codex,
            claude: wire.claude,
            gemini: wire.gemini,
            pi: ProviderUsage::default(),
        }
    }
}

impl Default for UsageSnapshot {
    fn default() -> Self {
        Self {
            schema: USAGE_SNAPSHOT_SCHEMA,
            codex: ProviderUsage::default(),
            claude: ProviderUsage::default(),
            gemini: ProviderUsage::default(),
            pi: ProviderUsage::default(),
        }
    }
}

impl UsageSnapshot {
    pub const fn provider(&self, provider: UsageProvider) -> &ProviderUsage {
        match provider {
            UsageProvider::Codex => &self.codex,
            UsageProvider::Claude => &self.claude,
            UsageProvider::Gemini => &self.gemini,
            UsageProvider::Pi => &self.pi,
        }
    }

    pub fn provider_mut(&mut self, provider: UsageProvider) -> &mut ProviderUsage {
        match provider {
            UsageProvider::Codex => &mut self.codex,
            UsageProvider::Claude => &mut self.claude,
            UsageProvider::Gemini => &mut self.gemini,
            UsageProvider::Pi => &mut self.pi,
        }
    }

    /// Returns the default login's capacity for model, where model-scoped windows limit only that
    /// model. Retired-provider models and legacy records name no active provider, so their capacity
    /// is unknown.
    pub fn capacity(&self, model: RepairModel, now_unix_ms: u64) -> ProviderCapacity {
        // Pi chats run on the person's own endpoint and are never repair
        // targets, so they have no repair capacity to wait for.
        if model.backend() == Some(RepairBackend::Pi) {
            return ProviderCapacity::Unavailable;
        }
        let provider = match model.backend() {
            Some(RepairBackend::Codex) => UsageProvider::Codex,
            Some(RepairBackend::Claude) => UsageProvider::Claude,
            Some(RepairBackend::Gemini) => UsageProvider::Gemini,
            Some(RepairBackend::Pi) => UsageProvider::Pi,
            None => return ProviderCapacity::Unknown,
        };
        self.provider(provider).capacity(model, now_unix_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn weekly(used_percent: u32) -> UsageWindow {
        UsageWindow {
            label: "weekly".to_owned(),
            scope: None,
            used_percent,
            resets_at_unix_ms: Some(10_000),
        }
    }

    #[test]
    fn only_a_fresh_successful_account_week_supports_a_capacity_choice() {
        let mut usage = ProviderUsage::default();
        assert_eq!(usage.current_weekly_remaining(1_000), None);
        usage.record_reading(vec![weekly(37)], 1_000);
        assert_eq!(usage.current_weekly_remaining(1_001), Some(63));

        usage.record_failure("network unavailable".to_owned(), 2_000);
        assert_eq!(usage.current_weekly_remaining(2_001), None);

        usage.record_reading(vec![weekly(100)], 3_000);
        assert_eq!(usage.current_weekly_remaining(3_001), Some(0));
        assert_eq!(
            usage.current_weekly_remaining(3_000 + USAGE_STALE_AFTER_MS + 1),
            None
        );
    }

    #[test]
    fn a_retired_cursor_entry_in_an_existing_snapshot_is_ignored_and_not_written() {
        let earlier = serde_json::json!({
            "schema": USAGE_SNAPSHOT_SCHEMA,
            "codex": ProviderUsage::default(),
            "claude": ProviderUsage::default(),
            "cursor": {
                "read_unix_ms": 1_000,
                "windows": [{
                    "label": "Included",
                    "scope": null,
                    "used_percent": 100,
                    "resets_at_unix_ms": null,
                }],
                "failure": null,
            },
            "gemini": ProviderUsage::default(),
        });
        let snapshot: UsageSnapshot = serde_json::from_value(earlier).unwrap();
        assert_eq!(snapshot, UsageSnapshot::default());

        let written = serde_json::to_value(&snapshot).unwrap();
        assert!(written.get("cursor").is_none(), "{written}");
        assert_eq!(
            serde_json::from_value::<UsageSnapshot>(written).unwrap(),
            UsageSnapshot::default()
        );
    }

    #[test]
    fn a_model_scoped_week_never_stands_in_for_the_account_week() {
        let usage = ProviderUsage {
            read_unix_ms: Some(1_000),
            windows: vec![UsageWindow {
                label: "weekly".to_owned(),
                scope: Some("one model".to_owned()),
                used_percent: 1,
                resets_at_unix_ms: None,
            }],
            failure: None,
            codex_capacity: None,
        };
        assert_eq!(usage.current_weekly_remaining(1_001), None);
    }
}
