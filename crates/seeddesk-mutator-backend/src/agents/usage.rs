use super::model::{AgentModel, Backend};
#[cfg(any(test, feature = "test-support"))]
use crate::{is_progress_line, ChatMessage, Speaker};
use crate::{
    TranscriptRecord, UsageLimitWait, UsageLimitWindowKind, UsageWindow, CLAUDE_SESSION_LABEL,
    EMPTY_CHAT_STOPPED_MESSAGE, PROGRESS_NOTICE_PREFIX, USAGE_LIMIT_NOTICE_PREFIX,
    USAGE_LIMIT_RESOLVED_NOTICE_PREFIX, WEEKLY_WINDOW_LABEL,
};
use seeddesk_workflow::provider_usage::{UsageSnapshot, USAGE_STALE_AFTER_MS};
use serde_json::Value;
use std::time::Duration;

/// Sidebar landing applies to prior work so it no longer holds a usage wait
/// (`crate::usage_limit_automatic_retry_allowed`). Previews hold generic continuation while letting
/// specific wakes run; manager-held or unknown manager state hold both.
pub fn usage_limit_resume_allowed(
    observed: bool,
    stage: Option<crate::ChatMergeIndicator>,
    previewing: bool,
    specific_work_pending: bool,
) -> bool {
    crate::usage_limit_automatic_retry_allowed(observed, stage, previewing)
        || (observed
            && specific_work_pending
            && matches!(
                stage,
                Some(crate::ChatMergeIndicator::Canon | crate::ChatMergeIndicator::Active)
            ))
}

/// A generic capacity retry is not new work. Specific user messages, child
/// reports, questions and wait wakes are, including a mixed handover carrying
/// them. Compare durable identities rather than their message text.
pub fn usage_limit_specific_work_pending<'a>(
    chat: &str,
    wait: UsageLimitWait,
    mut items: impl Iterator<Item = &'a str>,
) -> bool {
    let generic = format!(
        "{}{}:",
        crate::HOST_COMMAND_ITEM_NAMESPACE,
        crate::usage_limit_continuation_request_id(chat, wait)
    );
    items.any(|item| !item.starts_with(&generic))
}

/// Wakes at the terminal message's reset clock if named; otherwise requires an account reading
/// newer than the failure, because a pre-failure nonempty snapshot does not prove a retry will
/// work.
pub fn usage_limit_has_capacity(
    wait: UsageLimitWait,
    snapshot: &UsageSnapshot,
    now_unix_ms: u64,
) -> bool {
    // A retired provider has no launch path and no usage reading, so its wait
    // never wakes for automatic retry.
    let Some(usage_provider) = wait.model.backend().map(Backend::usage_provider) else {
        return false;
    };
    if wait.window == UsageLimitWindowKind::ModelAccess {
        // A usage reading, even a new one, says nothing about access.
        return false;
    }
    // Model-capacity and transient errors spend no account quota, so meter readings cannot predict
    // recovery; wait out the backoff ladder and ask again.
    if let UsageLimitWindowKind::ModelCapacity { attempts }
    | UsageLimitWindowKind::TransientError { attempts } = wait.window
    {
        let delay =
            u64::try_from(model_capacity_retry_delay(attempts).as_millis()).unwrap_or(u64::MAX);
        return now_unix_ms >= wait.observed_unix_ms.saturating_add(delay);
    }
    // Credential failures end only on a successful reading newer than the failure using the shared
    // credential; pre-failure readings prove nothing and requiring a newer one prevents tight retry
    // loops.
    if wait.window == UsageLimitWindowKind::Credential {
        let provider = snapshot.provider(usage_provider);
        if provider.failure.is_some() {
            return false;
        }
        let Some(read_unix_ms) = provider.read_unix_ms else {
            return false;
        };
        if now_unix_ms.saturating_sub(read_unix_ms) > USAGE_STALE_AFTER_MS {
            return false;
        }
        return read_unix_ms > wait.observed_unix_ms;
    }
    if wait
        .message_reset_unix_ms
        .is_some_and(|reset| reset > wait.observed_unix_ms && now_unix_ms >= reset)
    {
        return true;
    }
    let provider = snapshot.provider(usage_provider);
    if provider.failure.is_some() {
        return false;
    }
    let Some(read_unix_ms) = provider.read_unix_ms else {
        return false;
    };
    if now_unix_ms.saturating_sub(read_unix_ms) > USAGE_STALE_AFTER_MS {
        return false;
    }
    let Some(window) = usage_limit_relevant_window(wait, &provider.windows) else {
        return false;
    };
    if window
        .resets_at_unix_ms
        .is_some_and(|reset| reset > wait.observed_unix_ms && now_unix_ms >= reset)
    {
        return true;
    }
    read_unix_ms > wait.observed_unix_ms && window.used_percent < 100
}

fn usage_limit_relevant_window(
    wait: UsageLimitWait,
    windows: &[UsageWindow],
) -> Option<&UsageWindow> {
    let unscoped = |label: &str| {
        windows
            .iter()
            .find(|window| window.scope.is_none() && window.label == label)
            .or_else(|| windows.iter().find(|window| window.label == label))
    };
    match wait.window {
        UsageLimitWindowKind::Session => unscoped(CLAUDE_SESSION_LABEL),
        UsageLimitWindowKind::Weekly => unscoped(WEEKLY_WINDOW_LABEL),
        // Unnamed refusals check `windows.first()` (the most binding window), not the weekly window
        // shown by the panel row, which could have room left while the stricter throttle is still
        // spent.
        UsageLimitWindowKind::Account => windows.first(),
        // Intentional `None`: callers answer capacity and transient waits from the retry clock and
        // credential waits from reading freshness before reaching window lookup.
        UsageLimitWindowKind::ModelCapacity { .. }
        | UsageLimitWindowKind::TransientError { .. }
        | UsageLimitWindowKind::ModelAccess
        | UsageLimitWindowKind::Credential => None,
    }
}

pub const MODEL_CAPACITY_RETRY_STEP: Duration = Duration::from_secs(5);
/// The longest a chat ever waits between two attempts, however long the
/// provider stays busy. A chat that has been held up for an hour is still
/// asking every five minutes, which is what keeps it worth watching.
pub const MODEL_CAPACITY_RETRY_MAX: Duration = Duration::from_secs(300);

/// Quadratic backoff (5, 20, 45, 80, 125, 180, 245s, then cap) where `attempts` includes the
/// opening refusal: retries one-off turns fast while backing off under sustained load.
pub fn model_capacity_retry_delay(attempts: u32) -> Duration {
    // The clamp is what keeps the square inside a u32 rather than a bound on
    // how long a chat may go on retrying; every step past the eighth is the
    // maximum anyway.
    let step = attempts.clamp(1, 1 << 15);
    MODEL_CAPACITY_RETRY_STEP
        .saturating_mul(step.saturating_mul(step))
        .min(MODEL_CAPACITY_RETRY_MAX)
}

/// Detects transient provider load (Codex "at capacity" / HTTP 429, Claude "overloaded") that must
/// not be shown as an account limit; explicit account limits still take precedence in
/// `provider_wait_window`.
pub fn model_capacity_refusal(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    ["at capacity", "overloaded", "too many requests"]
        .into_iter()
        .any(|marker| lower.contains(marker))
}

/// Detects transient network/upstream failures (`agy acp` warning banners, gRPC/HTTP 5xx, transient
/// 404 `NOT_FOUND` routing errors, Claude/Codex stream disconnects) that spend no quota and recover
/// via quadratic retry without switching accounts.
pub fn transient_provider_error(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    [
        "network issue connecting to the server",
        "network issue",
        "network error",
        "unable to connect",
        "failed to connect",
        "connection reset",
        "connection refused",
        "connection closed",
        "connection terminated",
        "socket hang up",
        "other side closed",
        "econnreset",
        "econnrefused",
        "etimedout",
        "eai_again",
        "timed out",
        "request timeout",
        "temporary failure in name resolution",
        "failed to lookup address",
        "dns error",
        "stream disconnected before completion",
        "unexpected eof",
        "internal server error",
        "internal (code 500)",
        "bad gateway",
        "(code 502)",
        "service unavailable",
        "temporarily unavailable",
        "unavailable (code 503)",
        "gateway timeout",
        "(code 504)",
        "deadline_exceeded",
        "deadline exceeded",
        "http 500",
        "http 502",
        "http 503",
        "http 504",
        "http 529",
        "status 500",
        "status 502",
        "status 503",
        "status 504",
        "status 529",
        "status: 500",
        "status: 502",
        "status: 503",
        "status: 504",
        "status: 529",
        "api error: 500",
        "api error: 502",
        "api error: 503",
        "api error: 504",
        "api error: 529",
        "requested entity was not found",
    ]
    .into_iter()
    .any(|marker| lower.contains(marker))
}

/// Concurrent Claude Code processes share one rotating OAuth refresh token, so renewal losers or
/// lock contenders (since CLI 2.1.246) fail with auth errors while the winner updates the shared
/// login; waits for a working reading (covers logout and `claude_account_refusal` too).
pub fn claude_credential_refusal(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    [
        "failed to authenticate",
        "authentication_failed",
        "authentication failed",
        "oauth session expired",
        "oauth token has expired",
        "failed to refresh oauth token",
        "please run /login",
        "invalid api key",
    ]
    .into_iter()
    .any(|marker| lower.contains(marker))
        || claude_account_refusal(detail)
}

/// Recognize Antigravity (`agy`) ending a session or turn because its stored
/// Google OAuth sign-in is missing, expired, or revoked.
pub fn gemini_credential_refusal(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    [
        "authentication required",
        "unauthenticated",
        "invalid_grant",
        "oauth token",
        "token has expired",
        "token expired",
        "failed to refresh",
        "credentials expired",
        "not authenticated",
        "please log in",
        "please sign in",
    ]
    .into_iter()
    .any(|marker| lower.contains(marker))
}

/// Detects account-wide Claude Code refusals (HTTP 403 `oauth_org_not_allowed` /
/// `oauth_not_allowed_for_organization`, `claude_subscription_unpaid`, or post-weekly-limit quirk)
/// with no reset time; fences the account across all chats until a later reading succeeds.
pub fn claude_account_refusal(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    [
        "disabled claude subscription access",
        "oauth_org_not_allowed",
        "oauth_not_allowed_for_organization",
    ]
    .into_iter()
    .any(|marker| lower.contains(marker))
        || claude_subscription_unpaid(detail)
}

/// Detects past-due Claude subscription billing errors, which fail every model on that account with
/// no reset time; matching it avoids repeated plain-error failures while another account still has
/// room.
pub fn claude_subscription_unpaid(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    ["use your claude subscription", "payment is past due"]
        .into_iter()
        .any(|marker| lower.contains(marker))
}

pub fn claude_account_refusal_notice(account: Option<&str>, detail: &str) -> String {
    let reason = if claude_subscription_unpaid(detail) {
        "its Claude subscription cannot be used right now, usually because a payment is past due"
    } else {
        "its organization has turned off Claude subscription access for Claude Code"
    };
    match account {
        Some(account) => format!(
            "Claude refused account {account} for this chat: {reason}. This chat continues by \
             itself on another Claude account as soon as one has room, or on {account} once it \
             works again."
        ),
        None => format!(
            "Claude refused the account this chat is signed in with: {reason}. This chat \
             continues by itself once that account works again, or once you sign in with \
             another account (run {} in a terminal).",
            Backend::Claude.login_command()
        ),
    }
}

/// Restore only an unresolved wait. User or agent speech after the marker
/// supersedes it; Mutator notices and queued instructions do not, because a
/// conflict may be returned to the chat while its provider is still empty.
#[cfg(any(test, feature = "test-support"))]
pub fn retained_usage_limit_wait(messages: &[ChatMessage]) -> Option<UsageLimitWait> {
    for message in messages.iter().rev() {
        if message.speaker == Speaker::System {
            if message.text == EMPTY_CHAT_STOPPED_MESSAGE {
                return None;
            }
            if message
                .item_id
                .as_deref()
                .and_then(usage_limit_wait_from_resolution_item)
                .is_some()
            {
                return None;
            }
            if let Some(wait) = message
                .item_id
                .as_deref()
                .and_then(usage_limit_wait_from_notice_item)
            {
                return Some(wait);
            }
        }
        if matches!(message.speaker, Speaker::User | Speaker::Agent) || is_progress_line(message) {
            return None;
        }
    }
    None
}

/// Replays durable transcript records to track an active capacity wait: instructions intentionally
/// keep it standing (conflicts can return while empty), while human/agent speech, progress lines,
/// stops, and agent transitions supersede it.
pub fn apply_usage_limit_record(wait: &mut Option<UsageLimitWait>, record: &TranscriptRecord) {
    match record {
        TranscriptRecord::Notice { item, .. }
            if usage_limit_wait_from_resolution_item(item).is_some()
                || item.starts_with(PROGRESS_NOTICE_PREFIX) =>
        {
            *wait = None;
        }
        TranscriptRecord::Notice { item, .. } => {
            if let Some(next) = usage_limit_wait_from_notice_item(item) {
                *wait = Some(next);
            }
        }
        TranscriptRecord::User { .. }
        | TranscriptRecord::Delta { .. }
        | TranscriptRecord::Final { .. }
        | TranscriptRecord::Mixed { .. }
        | TranscriptRecord::Solo { .. }
        | TranscriptRecord::Retargeted { .. } => *wait = None,
        TranscriptRecord::System { text, .. } if text == EMPTY_CHAT_STOPPED_MESSAGE => {
            *wait = None;
        }
        TranscriptRecord::NoticeDelta { item, .. } if item.starts_with(PROGRESS_NOTICE_PREFIX) => {
            *wait = None;
        }
        TranscriptRecord::Created { .. }
        | TranscriptRecord::NoticeUpdate { .. }
        | TranscriptRecord::NoticeDelta { .. }
        | TranscriptRecord::System { .. }
        | TranscriptRecord::Failure { .. }
        | TranscriptRecord::Instruction { .. } => {}
    }
}

fn usage_limit_wait_from_resolution_item(item: &str) -> Option<UsageLimitWait> {
    let payload = item.strip_prefix(USAGE_LIMIT_RESOLVED_NOTICE_PREFIX)?;
    usage_limit_wait_from_notice_item(&format!("{USAGE_LIMIT_NOTICE_PREFIX}{payload}"))
}

fn usage_limit_wait_from_notice_item(item: &str) -> Option<UsageLimitWait> {
    let mut parts = item.strip_prefix(USAGE_LIMIT_NOTICE_PREFIX)?.splitn(4, ':');
    let observed_unix_ms = parts.next()?.parse::<u64>().ok()?;
    let message_reset_unix_ms = match parts.next()? {
        "-" => None,
        value => Some(value.parse::<u64>().ok()?),
    };
    let window = UsageLimitWindowKind::from_wire(parts.next()?)?;
    let model_key = parts.next()?;
    let model = AgentModel::DURABLE
        .into_iter()
        .find(|model| model.context_key() == model_key)?;
    Some(UsageLimitWait {
        model,
        window,
        observed_unix_ms,
        message_reset_unix_ms,
    })
}

pub fn usage_limit_resolution_item(wait: UsageLimitWait) -> String {
    let notice = usage_limit_notice_item(wait);
    format!(
        "{USAGE_LIMIT_RESOLVED_NOTICE_PREFIX}{}",
        notice
            .strip_prefix(USAGE_LIMIT_NOTICE_PREFIX)
            .unwrap_or_default()
    )
}

pub fn usage_limit_notice_item(wait: UsageLimitWait) -> String {
    format!(
        "{USAGE_LIMIT_NOTICE_PREFIX}{}:{}:{}:{}",
        wait.observed_unix_ms,
        wait.message_reset_unix_ms
            .map_or_else(|| "-".to_owned(), |reset| reset.to_string()),
        wait.window.wire(),
        wait.model.context_key(),
    )
}

/// Claude can emit rate-limit codes or HTTP 429 in structured fields beside a generic result
/// string; classifies from the complete message while keeping those structured fields out of
/// user-facing text.
pub fn claude_usage_limit_window(message: &Value, detail: &str) -> Option<UsageLimitWindowKind> {
    if let Some(window) = usage_limit_window_from_detail(detail) {
        return Some(window);
    }
    let structured = message.get("error").and_then(|error| {
        [
            error.as_str(),
            error.get("type").and_then(Value::as_str),
            error.get("message").and_then(Value::as_str),
        ]
        .into_iter()
        .flatten()
        .find_map(usage_limit_window_from_detail)
    });
    if structured.is_some() {
        return structured;
    }
    [
        "apiErrorStatus",
        "api_error_status",
        "httpStatus",
        "http_status",
        "httpStatusCode",
        "http_status_code",
        "statusCode",
        "status_code",
    ]
    .into_iter()
    .any(|key| message.get(key).and_then(Value::as_u64) == Some(429))
    .then_some(UsageLimitWindowKind::Account)
}

/// Only provider errors scoped to the selected model and login establish
/// a refusal. Missing models, unsupported parameters, policy blocks, login
/// failures and overload alone are not evidence about account access.
pub fn model_access_refusal(model: AgentModel, detail: &str) -> bool {
    let normalized = detail.to_ascii_lowercase().replace(['\'', '"', '`'], "");
    let id = model.id().to_ascii_lowercase();
    let subjects = [format!("the {id} model"), format!("model {id}"), id];
    let message = normalized
        .trim()
        .trim_start_matches("api error: ")
        .trim_start_matches("error: ");
    // Compare complete sentences. Model IDs can themselves contain periods.
    let rest = message.split(" (status ").next().unwrap_or(message);
    let rest = rest
        .split(". ")
        .next()
        .unwrap_or(rest)
        .trim_end_matches('.');
    if model.backend() == Some(Backend::Codex)
        && rest
            == format!(
                "{} is not supported when using codex with a chatgpt account",
                subjects[0]
            )
    {
        return true;
    }
    for subject in &subjects {
        let Some(reason) = rest.strip_prefix(subject.as_str()) else {
            continue;
        };
        if [
            " is not supported",
            " is not available",
            " is unavailable",
            " is not enabled",
        ]
        .iter()
        .filter_map(|phrase| reason.strip_prefix(phrase))
        .any(|scope| {
            [
                " for your account",
                " for this account",
                " for your plan",
                " on your plan",
                " for your organization",
                " for your subscription",
            ]
            .contains(&scope)
        }) {
            return true;
        }
    }
    [
        "you do not have access to ",
        "your account does not have access to ",
        "this account does not have access to ",
        "your organization does not have access to ",
    ]
    .iter()
    .filter_map(|prefix| rest.strip_prefix(prefix))
    .any(|target| {
        let target = target.strip_prefix("the model ").unwrap_or(target);
        subjects.iter().any(|subject| target == subject)
    })
}

/// Called only for a terminal provider refusal, never an assistant message
/// or warning banner. Publish the account evidence before the durable wait.
pub fn handle_model_refusal(
    chat: &mut crate::ConversationCore,
    epoch: u64,
    model: AgentModel,
    detail: &str,
    account: Option<(&crate::AccountsStore, &mut crate::ProviderAccount)>,
) -> anyhow::Result<bool> {
    let (Some((accounts, selected)), Some(backend)) = (account, model.backend()) else {
        return Ok(false);
    };
    if !model_access_refusal(model, detail) || !accounts.is_configured() {
        return Ok(false);
    }
    if !chat.quarantine_review {
        let observed = crate::now_unix_ms();
        accounts.note_model_refusal(selected, model, observed)?;
        // The process still holds the old sign-in even if the same account
        // is reconnected before the host observes the wait.
        selected
            .model_refusals
            .insert(model.context_key().to_owned(), observed);
    }
    chat.fail_turn_for_usage(epoch, backend, UsageLimitWindowKind::ModelAccess, detail);
    Ok(true)
}

pub fn codex_usage_limit_window(message: &Value, detail: &str) -> Option<UsageLimitWindowKind> {
    let structured = message
        .pointer("/params/turn/error/codexErrorInfo")
        .and_then(Value::as_str)
        == Some("usageLimitExceeded");
    if structured {
        Some(usage_limit_window_from_detail(detail).unwrap_or(UsageLimitWindowKind::Account))
    } else {
        usage_limit_window_from_detail(detail)
    }
}

/// Matches bounded account-capacity phrases from Claude Code, Gemini ACP, and fallback responses;
/// provider-specific structured evidence (such as Codex's `usageLimitExceeded`) is handled by the
/// caller.
pub fn usage_limit_window_from_detail(detail: &str) -> Option<UsageLimitWindowKind> {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("session limit") {
        return Some(UsageLimitWindowKind::Session);
    }
    if lower.contains("weekly limit") || lower.contains("week limit") {
        return Some(UsageLimitWindowKind::Weekly);
    }
    [
        "usage limit",
        "usage exhausted",
        "usage allocation",
        "out of usage",
        "out of extra usage",
        "usage credits",
        "usagelimitexceeded",
        "hit your limit",
        "rate limit",
        "rate_limit",
        "rate limited",
        "quota",
        "quota exceeded",
        "insufficient_quota",
        "resource_exhausted",
        "resource exhausted",
        "credit balance",
    ]
    .into_iter()
    .any(|marker| lower.contains(marker))
    .then_some(UsageLimitWindowKind::Account)
}

pub use seeddesk_workflow::usage_limit_reset::usage_limit_message_reset_unix_ms;

#[cfg(test)]
mod resume_tests {
    use super::*;
    use crate::ChatMergeIndicator::*;

    /// Guards resumption fencing: landing badges fence neither mode, previews fence only generic
    /// continuation (allowing specific wakes), and manager-carried work or unread stages fence
    /// both.
    #[test]
    fn usage_resumption_keeps_carried_work_previews_and_unknown_stages_fenced() {
        for specific_work_pending in [false, true] {
            for previewing in [false, true] {
                for stage in [
                    None,
                    Some(Conflict),
                    Some(Queued),
                    Some(Merged),
                    Some(Canon),
                    Some(Active),
                ] {
                    assert!(!usage_limit_resume_allowed(
                        false,
                        stage,
                        previewing,
                        specific_work_pending
                    ));
                    let expected = match stage {
                        None | Some(Conflict | Canon) => true,
                        Some(Queued | Merged) => false,
                        Some(Active) => !previewing || specific_work_pending,
                    };
                    assert_eq!(
                        usage_limit_resume_allowed(true, stage, previewing, specific_work_pending),
                        expected,
                        "{stage:?}, previewing {previewing}, specific {specific_work_pending}"
                    );
                }
            }
        }
    }

    #[test]
    fn only_specific_queued_work_can_reopen_an_accepted_landing() {
        let wait = UsageLimitWait {
            model: AgentModel::ClaudeOpus,
            window: UsageLimitWindowKind::Session,
            observed_unix_ms: 42,
            message_reset_unix_ms: None,
        };
        let identity = "0123456789abcdef0123456789abcdef";
        let generic = format!(
            "{}{}:fingerprint",
            crate::HOST_COMMAND_ITEM_NAMESPACE,
            crate::usage_limit_continuation_request_id(identity, wait)
        );
        assert!(!usage_limit_specific_work_pending(
            identity,
            wait,
            std::iter::empty()
        ));
        assert!(!usage_limit_specific_work_pending(
            identity,
            wait,
            [generic.as_str()].into_iter()
        ));
        assert!(usage_limit_specific_work_pending(
            identity,
            wait,
            [generic.as_str(), "child-report:stable"].into_iter()
        ));
    }
}
