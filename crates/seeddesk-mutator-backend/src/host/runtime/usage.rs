use super::{
    chat_host_queue_recovery, AgentRunner, ChatHostQueueRecovery, ChatHostRuntime,
    BACKGROUND_TASK_QUIESCENCE_GRACE,
};
use crate::{
    diagnostic_line, ensure_mixed_history_attachment, mixed_handover_prompt, mixed_history_note,
    now_unix_ms, resumed_chat_diagnostic_line, usage_limit_automatic_retry_allowed,
    usage_limit_continuation_request_id, usage_limit_has_capacity, usage_limit_resume_allowed,
    usage_limit_specific_work_pending, AgentIdentity, AgentLaunch, ChatAgent, ChatStatus,
    HostCommand, HostCommandReply, HostCommandRequest, UsageLimitWait, UsageLimitWindowKind,
    CHAT_CONTROL_REQUEST_LIFETIME, CREDENTIAL_CONTINUATION, MODEL_CAPACITY_CONTINUATION,
    TRANSIENT_ERROR_CONTINUATION, USAGE_LIMIT_CONTINUATION, USAGE_VIEW_REFRESH_INTERVAL,
};
use anyhow::{ensure, Context, Result};
use std::time::Instant;

pub const PROVIDER_WAIT_HANDED_OVER: &str =
    "This chat's work was handed over to be merged while it waited for the provider, so it \
     won't carry on by itself when the provider has room again. Write to it if there is more \
     to do.";

/// What `usage_resume_diagnostic` records while this wait's own provider start is under way.
const WAITING_FOR_PROVIDER: &str = "waiting_for_provider";

/// A provider ended before it could take a message, as a sign-in refused during session setup
/// does. Whether its stream reports an end depends on how soon its output closes: nothing polls it
/// once its termination began.
fn ended_before_ready(runner: &AgentRunner) -> bool {
    runner.termination_started()
        && !runner.client.ready_for_input()
        && !runner.client.account_recovery_requested()
}

struct RunningAccount {
    provider: crate::AccountProvider,
    accounts: crate::AccountsStore,
    selected: String,
    managed: bool,
    refused_model: bool,
    quota_failure: Option<(String, u64)>,
}

struct AccountRecoveryPlan {
    provider_label: &'static str,
    model: crate::AgentModel,
    replaces_process: bool,
    key: String,
    text: &'static str,
}

/// Tracks post-turn idle period while background tasks remain; grace clock restarts whenever the
/// reported task set changes (indicating active tending) and ends when status leaves Ready or count
/// hits zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackgroundQuiescence {
    /// The wall-clock moment the spell began — when the agent's answer ended
    /// with tasks still reported — which is what an overdue status names.
    pub since_unix_ms: u64,
    /// Where the grace clock last started: the spell's beginning, or the
    /// last change of the reported task set.
    pub grace_from: Instant,
    /// The task identities the grace clock was measured against, in the
    /// provider's own order.
    observed_task_ids: Vec<String>,
    /// Whether the grace clock ran out on the observed set; written only by the host tick that
    /// crosses the boundary (which also logs and bumps revision) so snapshots and host gating stay
    /// consistent.
    overdue: bool,
}

impl ChatHostRuntime {
    /// Dead providers cannot retract counts; leaving them nonzero deadlocks pre-dispatch
    /// observation forever.
    pub(in crate::host::runtime) fn forget_dead_provider_work(&mut self) -> bool {
        if self.core.background_tasks == 0 && self.core.live_subordinate_agents == 0 {
            return false;
        }
        // Mixed chats between handovers hold no provider, while single-agent chats retain a dead
        // runner as a queue projection; neither can report a live count, which is why a live stream
        // is checked.
        if self
            .host
            .session
            .runner
            .as_ref()
            .is_some_and(|runner| !runner.stream_ended)
        {
            return false;
        }
        let _ = diagnostic_line(format!(
            "mutator_provider_work_forgotten chat={} background_tasks={} subordinate_agents={}\n",
            self.host.session.workspace.identity,
            self.core.background_tasks,
            self.core.live_subordinate_agents,
        ));
        self.core.clear_provider_work();
        true
    }

    pub fn observe_background_quiescence(&mut self) -> bool {
        let quiet = matches!(self.core.status, ChatStatus::Ready) && self.core.background_tasks > 0;
        if !quiet {
            return self.background_quiescence.take().is_some();
        }
        let task_ids: Vec<String> = self
            .core
            .background_task_details
            .iter()
            .map(|task| task.task_id.clone())
            .collect();
        let Some(quiescence) = self.background_quiescence.as_mut() else {
            self.background_quiescence = Some(BackgroundQuiescence {
                since_unix_ms: now_unix_ms(),
                grace_from: seeddesk_core::clock::behaviour(),
                observed_task_ids: task_ids,
                overdue: false,
            });
            return true;
        };
        if quiescence.observed_task_ids != task_ids {
            let was_overdue = quiescence.overdue;
            quiescence.grace_from = seeddesk_core::clock::behaviour();
            quiescence.observed_task_ids = task_ids;
            quiescence.overdue = false;
            return was_overdue;
        }
        if !quiescence.overdue
            && seeddesk_core::clock::behaviour_since(quiescence.grace_from)
                >= BACKGROUND_TASK_QUIESCENCE_GRACE
        {
            quiescence.overdue = true;
            let quiet_ms = now_unix_ms().saturating_sub(quiescence.since_unix_ms);
            let _ = diagnostic_line(format!(
                "mutator_background_tasks_overdue chat={} pending={} quiet_ms={quiet_ms}\n",
                self.host.session.workspace.identity, self.core.background_tasks,
            ));
            return true;
        }
        false
    }

    pub fn background_tasks_overdue(&self) -> bool {
        self.background_quiescence
            .as_ref()
            .is_some_and(|quiescence| quiescence.overdue)
    }

    /// Replaces an exited provider that still owns durable work (the frontend already retired its
    /// draft on outbox accept); recovers with bounded backoff unless a clean detach sent
    /// Retire/Stop.
    pub fn recover_pending_provider_if_due(&mut self) -> bool {
        if self.transcript_durability_frozen
            || self.subagent_restart_fencing()
            || self.shutdown_requested_at.is_some()
            || self.pending_diagnostic.is_some()
            || self.pending_prepared_chat.is_some()
            || self.provider_parked()
            || self.host.session.review_waits_for_person
            // A directly refused request stays in the outbox. Its access
            // wait alone may restart it, including after a host restart.
            || self.core.usage_limit.is_some_and(|wait| wait.window == UsageLimitWindowKind::ModelAccess)
            || self.host.session.runner.as_ref().is_some_and(|runner| {
                if ended_before_ready(runner) {
                    // The wait that ended it replaces it once there is capacity; sooner, the
                    // replacement would only be refused again. A message the person writes
                    // ends that wait and needs the replacement here.
                    self.core.usage_limit.is_some()
                } else {
                    !runner.stream_ended
                }
            })
            || (!self.provider_queue_recovery_needed
                && self.host.session.durable_pending_message_count() == 0)
        {
            return false;
        }
        let now = seeddesk_core::clock::behaviour();
        if !self.provider_recovery_retry.ready(now) {
            return false;
        }
        let store = self.host.session.ownership.store.clone();
        let identity = self.host.session.workspace.identity.clone();
        let already_stopping = self
            .host
            .session
            .runner
            .as_ref()
            .is_none_or(AgentRunner::termination_started);
        if let Some(runner) = self.host.session.runner.as_mut() {
            runner.terminate(&mut self.core);
        }
        if !already_stopping {
            return true;
        }
        match self.host.session.poll_terminated_runner() {
            Ok(true) => {}
            Ok(false) => return true,
            Err(error) => {
                let delay = self.provider_recovery_retry.failed(now);
                self.core.fail(format!(
                    "fence the previous provider before recovery; retrying in {} ms: {error:#}",
                    delay.as_millis()
                ));
                return true;
            }
        }
        // Defer queue recovery (which fences and fsyncs durable state) until the old provider is
        // proved gone, avoiding repeated directory fsyncs across multi-tick async kill polls.
        let recovery = match chat_host_queue_recovery(
            &store,
            &identity,
            self.core.agent,
            self.core.transcript_messages_total,
        ) {
            Ok(recovery) => recovery,
            Err(error) => {
                let delay = self.provider_recovery_retry.failed(now);
                self.core.fail(format!(
                    "durable provider recovery failed and will retry in {} ms: {error:#}",
                    delay.as_millis()
                ));
                return true;
            }
        };
        // The model a mixed chat's queued handover is for takes the turn
        // here exactly as a handover the person made would give it.
        let handed_to = match recovery {
            ChatHostQueueRecovery::Mixed(model) => Some(model),
            ChatHostQueueRecovery::None | ChatHostQueueRecovery::SingleAgent => None,
        };
        let started = match recovery {
            ChatHostQueueRecovery::None => {
                self.provider_queue_recovery_needed = false;
                self.provider_recovery_retry.reset();
                // Once mixed-handover reconciliation proves delivery and empties the queue, release
                // the retained dead-runner projection so the chat returns to ready-between-models
                // instead of appearing failed.
                let changed = self.host.session.runner.take().is_some();
                if changed {
                    self.core.status = ChatStatus::Ready;
                }
                return changed;
            }
            ChatHostQueueRecovery::SingleAgent => {
                let provider = match self.core.single_agent_identity(&identity) {
                    Ok(Some(provider)) => provider,
                    Ok(None) => {
                        self.core
                            .fail("single-agent recovery resolved to a mixed chat".to_owned());
                        return true;
                    }
                    Err(error) => {
                        self.core
                            .fail(format!("resolve provider recovery: {error:#}"));
                        return true;
                    }
                };
                let recorded = match store.read_agent_session(&identity) {
                    Ok(recorded) => recorded,
                    Err(error) => {
                        let delay = self.provider_recovery_retry.failed(now);
                        self.core.fail(format!(
                            "read provider recovery identity; retrying in {} ms: {error:#}",
                            delay.as_millis()
                        ));
                        return true;
                    }
                };
                let launch = recorded
                    .as_ref()
                    .map_or(AgentLaunch::Start, AgentLaunch::Resume);
                // Keep the reaped projection until replacement commits. Its
                // durable queue keeps retry accounting truthful if startup
                // itself fails.
                let predecessor = self.host.session.runner.take();
                let result = (|| {
                    if recorded.is_none() {
                        self.prepare_scripted_model_context()?;
                    }
                    self.host.session.run_agent_for(
                        &mut self.core,
                        provider,
                        &self.executables,
                        launch,
                    )
                })();
                (result, recorded, predecessor)
            }
            ChatHostQueueRecovery::Mixed(model) => {
                let recorded = self
                    .host
                    .session
                    .roster
                    .as_ref()
                    .and_then(|roster| roster.session(model));
                let launch = recorded
                    .as_ref()
                    .map_or(AgentLaunch::Start, AgentLaunch::Resume);
                let predecessor = self.host.session.runner.take();
                let result =
                    AgentIdentity::of_mixed_member(model, &identity).and_then(|member_identity| {
                        self.host.session.run_agent_for(
                            &mut self.core,
                            member_identity,
                            &self.executables,
                            launch,
                        )
                    });
                (result, recorded, predecessor)
            }
        };
        match started {
            (Ok(()), recorded, predecessor) => {
                drop(predecessor);
                self.provider_queue_recovery_needed = false;
                let _ = self.provider_recovery_retry.restarted(now);
                self.core.status = ChatStatus::Connecting;
                if handed_to.is_some() {
                    self.core.voice = handed_to;
                }
                if let Some(line) = resumed_chat_diagnostic_line(
                    recorded.is_some(),
                    &identity,
                    self.core.agent,
                    recorded.as_ref(),
                    &self.host.session.workspace.path,
                    &self.host.session.workspace.branch,
                ) {
                    let _ = diagnostic_line(line);
                }
            }
            (Err(error), _, predecessor) => {
                self.host.session.runner = predecessor;
                if self.core.quarantine_review {
                    self.host.session.review_waits_for_person = true;
                    self.core.fail(format!(
                        "this review's agent could not start. Write to it to try again: {error:#}"
                    ));
                } else {
                    let delay = self.provider_recovery_retry.failed(now);
                    self.core.fail(format!(
                        "restart provider for durable queued work; retrying in {} ms: {error:#}",
                        delay.as_millis()
                    ));
                }
            }
        }
        true
    }

    /// Resumes a waiting conversation once provider capacity returns and merge state permits
    /// (outside merge or Conflict returned). Runs after IPC requests each tick so newly observed
    /// merge stages fence dispatch before continuation leaves.
    pub fn poll_usage_limit(&mut self) -> bool {
        let Some(wait) = self.core.usage_limit else {
            self.usage_resume_diagnostic = None;
            return false;
        };
        if self
            .usage_resume_diagnostic
            .as_ref()
            .is_none_or(|(previous, _, _)| *previous != wait)
        {
            self.usage_resume_diagnostic = Some((wait, "", false));
            let _ = diagnostic_line(format!(
                "mutator_provider_usage_unavailable chat={} elapsed_ms=0\n",
                self.host.session.workspace.identity
            ));
        }
        // A crash after automatic continuation crossed the provider boundary cannot be repaired by
        // resending; retire the capacity wait and surface the durable-dispatch ambiguity.
        if let Some(notice) = self.host.session.unknown_dispatch_notice() {
            self.observe_usage_resume_decision("dispatch_unknown");
            if self.core.end_usage_limit(format!("Error: {notice}")) {
                self.core.status = ChatStatus::Failed(notice);
            }
            return true;
        }
        if self.handover_preparation.is_some() {
            self.observe_usage_resume_decision("request_pending");
            return false;
        }
        let automatic_retry_allowed = self.usage_limit_resume_allowed(wait);
        if self
            .host
            .session
            .runner
            .as_ref()
            .is_some_and(|runner| runner.client.turn_active())
        {
            if !automatic_retry_allowed {
                self.observe_usage_resume_decision(if self.merge_indicator_observed {
                    "merge_fence"
                } else {
                    "manager_unknown"
                });
                // A provider can self-wake on background task completion, which is still an
                // automatic continuation; terminate it so an unknown or post-Conflict merge stage
                // fences it just like a Mutator-submitted turn.
                if let Some(runner) = self.host.session.runner.as_mut() {
                    runner.terminate(&mut self.core);
                }
                self.core.status = wait.status();
                return true;
            }
            self.observe_usage_resume_decision("provider_turn_active");
            // A background notification can open a turn without proving
            // that the provider will answer it. Leave the process running;
            // only its actual response can resolve this usage wait.
            return false;
        }

        let mut changed = false;
        if self.core.status != wait.status() {
            self.core.status = wait.status();
            changed = true;
        }
        let now = seeddesk_core::clock::behaviour();
        if now < self.next_usage_limit_check {
            return changed;
        }
        self.next_usage_limit_check = now + USAGE_VIEW_REFRESH_INTERVAL;
        if !automatic_retry_allowed {
            self.observe_usage_resume_decision(if self.merge_indicator_observed {
                "merge_fence"
            } else {
                "manager_unknown"
            });
            return changed;
        }
        let mut snapshot = self.usage_store.read().ok().flatten().unwrap_or_default();
        // Credential waits end only on the account poller's next successful CLI reading of this
        // chat's own login (which also renews logins); another account's login does not repair it.
        let now_ms = now_unix_ms();
        let chat_account = if wait.window == UsageLimitWindowKind::Credential {
            self.credential_wait_account(wait)
        } else {
            None
        };
        if let Some(account) = &chat_account {
            if account.provider == crate::AccountProvider::Codex || account.managed {
                // Managed profiles use their own poll.
                *snapshot.provider_mut(account.provider.usage_provider()) = account
                    .accounts
                    .read()
                    .ok()
                    .and_then(|accounts| {
                        accounts
                            .account(&account.selected)
                            .map(|listed| listed.usage.clone())
                    })
                    .unwrap_or_default();
            }
        }
        let account_capacity = match self.account_capacity(wait, now_ms) {
            Ok(capacity) => capacity,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_{}_account_selection_failed reason={error:#}\n",
                    wait.model.backend_diagnostic_name()
                ));
                self.observe_usage_resume_decision("account_read_failed");
                return changed;
            }
        };
        if !account_capacity.unwrap_or_else(|| usage_limit_has_capacity(wait, &snapshot, now_ms)) {
            self.observe_usage_resume_decision("out_of_usage");
            return changed;
        }
        if let Some((_, _, capacity_seen)) = self.usage_resume_diagnostic.as_mut() {
            if !*capacity_seen {
                *capacity_seen = true;
                let _ = diagnostic_line(format!(
                    "mutator_provider_usage_available chat={} elapsed_ms=0\n",
                    self.host.session.workspace.identity
                ));
            }
        }
        match self.ensure_usage_limit_agent_started(wait) {
            Ok(true) => {
                self.observe_usage_resume_decision(WAITING_FOR_PROVIDER);
                return true;
            }
            Ok(false) => {}
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_usage_limit_provider_resume_failed chat={} reason={}\n",
                    self.host.session.workspace.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                self.observe_usage_resume_decision("resume_failed");
                return changed;
            }
        }
        if !self
            .host
            .session
            .runner
            .as_ref()
            .is_some_and(|runner| runner.client.ready_for_input())
        {
            self.observe_usage_resume_decision(WAITING_FOR_PROVIDER);
            return changed;
        }
        match self.ensure_usage_limit_continuation_queued(wait) {
            Ok(queued) => changed |= queued,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_usage_limit_continuation_failed chat={} reason={}\n",
                    self.host.session.workspace.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                self.observe_usage_resume_decision("dispatch_failed");
                return changed;
            }
        }

        // The special status held every queued message in place. Open this
        // exact dispatch attempt, then keep or retire the wait according to
        // whether the provider actually accepted a new turn.
        self.core.status = ChatStatus::Ready;
        match self.host.session.dispatch_waiting_message(&mut self.core) {
            Ok(_) => {}
            Err(error) => {
                self.core.fail(format!(
                    "the automatic continuation could not be delivered and remains queued: {error:#}"
                ));
                self.observe_usage_resume_decision("dispatch_failed");
                return true;
            }
        }
        if self
            .host
            .session
            .runner
            .as_ref()
            .is_some_and(|runner| runner.client.turn_active())
        {
            if self
                .core
                .end_usage_limit("This chat is trying the provider again.".to_owned())
            {
                let _ = diagnostic_line(format!(
                    "mutator_usage_limit_continued chat={} backend={}\n",
                    self.host.session.workspace.identity,
                    wait.model.backend_diagnostic_name()
                ));
            }
            self.observe_usage_resume_decision("resumed");
            true
        } else {
            self.observe_usage_resume_decision("dispatch_held");
            self.core.status = wait.status();
            changed
        }
    }

    fn observe_usage_resume_decision(&mut self, decision: &'static str) {
        let Some((_, previous, _)) = self.usage_resume_diagnostic.as_mut() else {
            return;
        };
        if *previous != decision {
            *previous = decision;
            let _ = diagnostic_line(format!(
                "mutator_usage_wait_decision chat={} elapsed_ms=0 outcome={decision}\n",
                self.host.session.workspace.identity
            ));
        }
    }

    fn usage_limit_resume_allowed(&self, wait: UsageLimitWait) -> bool {
        let session = &self.host.session;
        let pending = session.runner.as_ref().is_some_and(|runner| {
            usage_limit_specific_work_pending(
                &session.workspace.identity,
                wait,
                runner.pending.iter().flat_map(|message| {
                    message
                        .outbox_id()
                        .into_iter()
                        .chain(message.carried().iter().map(|notice| notice.item.as_str()))
                }),
            )
        }) || ((self.provider_queue_recovery_needed
            || session
                .runner
                .as_ref()
                .is_none_or(|runner| runner.stream_ended))
            && session
                .ownership
                .store
                .read_chat_queued(&session.workspace.identity)
                .ok()
                .is_some_and(|queued| {
                    usage_limit_specific_work_pending(
                        &session.workspace.identity,
                        wait,
                        queued.iter().flat_map(|record| record.identities()),
                    )
                }));
        usage_limit_resume_allowed(
            self.merge_indicator_observed,
            self.merge_indicator,
            self.previewing_own_commit(),
            pending,
        )
    }

    /// Whether the desktop runs a preview of this chat's commit that the
    /// person has not approved yet. Only this host knows: the stage a frontend
    /// reports says Active for that preview and for a landing alike.
    pub fn previewing_own_commit(&self) -> bool {
        self.host
            .session
            .candidate
            .as_ref()
            .is_some_and(|candidate| {
                crate::candidate_claims_active_preview(candidate) && !candidate.approved
            })
    }

    /// Retire any standing provider wait on merge handover: the work is taken as-is, so nothing
    /// continues the interrupted turn after landing and the landing never describes the old wait.
    pub fn retire_provider_wait_for_handover(&mut self) {
        if self.core.usage_limit.is_none() {
            return;
        }
        if self
            .core
            .end_usage_limit(PROVIDER_WAIT_HANDED_OVER.to_owned())
            && self.core.status.waits_for_provider()
        {
            self.core.status = ChatStatus::Ready;
        }
    }

    /// Keeps the host alive for eligible waits (including unknown manager state until resolved and
    /// newer work behind a historical landing), while releasing for active manager proposals or
    /// previews.
    pub fn provider_wait_holds_the_host(&self) -> bool {
        self.core.usage_limit.is_some_and(|wait| {
            !self.merge_indicator_observed || self.usage_limit_resume_allowed(wait)
        })
    }

    fn running_account(&self, provider: crate::AccountProvider) -> Option<RunningAccount> {
        let runner = self.host.session.runner.as_ref()?;
        macro_rules! from_account {
            ($account:expr) => {
                $account.as_ref().map(|context| RunningAccount {
                    provider,
                    accounts: context.accounts.clone(),
                    selected: context.selected.id.clone(),
                    managed: context.managed_accounts,
                    refused_model: context
                        .selected
                        .model_refusals
                        .contains_key(runner.identity.model.context_key()),
                    quota_failure: context.binding.quota_failure.clone(),
                })
            };
        }
        match (&runner.client, provider) {
            (crate::AgentClient::Codex(client), crate::AccountProvider::Codex) => {
                from_account!(client.account)
            }
            (crate::AgentClient::Claude(client), crate::AccountProvider::Claude) => {
                from_account!(client.account)
            }
            (crate::AgentClient::Gemini(client), crate::AccountProvider::Gemini) => {
                from_account!(client.account)
            }
            _ => None,
        }
    }

    fn recorded_wait_account(
        &self,
        provider: crate::AccountProvider,
        model: crate::AgentModel,
    ) -> Option<String> {
        let store = &self.host.session.ownership.store;
        let identity = &self.host.session.workspace.identity;
        match provider {
            crate::AccountProvider::Claude => {
                crate::ClaudeSessionContext::recorded_account(store, identity, model)
                    .ok()
                    .flatten()
            }
            crate::AccountProvider::Gemini => {
                crate::GeminiSessionContext::recorded_account(store, identity, model)
                    .ok()
                    .flatten()
            }
            crate::AccountProvider::Codex => {
                let primary = crate::CodexSessionContext::path(store, identity, model);
                let legacy = crate::CodexSessionContext::legacy_path(store, identity, model);
                seeddesk_workflow::provider_accounts::read_private_json::<crate::CodexSessionBinding>(
                    &primary,
                )
                .ok()
                .flatten()
                .or_else(|| {
                    seeddesk_workflow::provider_accounts::read_private_json::<
                        crate::CodexSessionBinding,
                    >(&legacy)
                    .ok()
                    .flatten()
                })
                .map(|binding| binding.account)
                .filter(|account| !account.is_empty())
            }
        }
    }

    /// Returns the running provider's account, or for a dormant Claude/Gemini replacement host
    /// (which has no runner until the wait ends) the account recorded from its last run.
    fn credential_wait_account(&self, wait: UsageLimitWait) -> Option<RunningAccount> {
        let provider = crate::AccountProvider::of(wait.model.backend()?)?;
        if let Some(running) = self.running_account(provider) {
            return Some(running);
        }
        if !matches!(
            provider,
            crate::AccountProvider::Claude | crate::AccountProvider::Gemini
        ) || self.host.session.runner.is_some()
        {
            return None;
        }
        let accounts = crate::AccountsStore::discover(provider).ok()?;
        let selected = self
            .recorded_wait_account(provider, wait.model)
            .unwrap_or_else(|| crate::DEFAULT_ACCOUNT.to_owned());
        Some(RunningAccount {
            provider,
            managed: accounts.is_configured(),
            refused_model: false,
            accounts,
            selected,
            quota_failure: None,
        })
    }

    /// Moves a waiting chat off a refused account before the person sends a message or handover:
    /// otherwise input went to the exhausted process and failed again while fresh chats used an
    /// account with room.
    pub(in crate::host::runtime) fn leave_a_refused_account(&mut self) {
        let Some(wait) = self
            .core
            .usage_limit
            .filter(|_| self.core.status.waits_for_provider())
        else {
            return;
        };
        if !self
            .host
            .session
            .runner
            .as_ref()
            .is_some_and(|runner| !runner.stream_ended && runner.identity.model == wait.model)
        {
            return;
        }
        if let Err(error) = self.account_capacity(wait, now_unix_ms()) {
            let _ = diagnostic_line(format!(
                "mutator_{}_account_selection_failed reason={error:#}\n",
                wait.model.backend_diagnostic_name()
            ));
            return;
        }
        if self
            .host
            .session
            .runner
            .as_ref()
            .is_some_and(|runner| runner.stream_ended)
        {
            let _ = diagnostic_line(format!(
                "mutator_usage_wait_account_left chat={} backend={}\n",
                self.host.session.workspace.identity,
                wait.model.backend_diagnostic_name()
            ));
        }
    }

    /// Selects another enabled account for model access, quota or sign-in refusals
    /// (provider-wide capacity and Codex refused logins keep their own recovery). Returns
    /// Some(can_continue), or None for a broken sign-in waiting on its own login.
    fn account_capacity(&mut self, wait: UsageLimitWait, now: u64) -> Result<Option<bool>> {
        if !crate::account_handover_wait(wait) {
            return Ok(None);
        }
        let Some(provider) = wait.model.backend().and_then(crate::AccountProvider::of) else {
            return Ok(None);
        };
        let access_wait = wait.window == UsageLimitWindowKind::ModelAccess;
        let running = self
            .running_account(provider)
            .filter(|running| running.managed || access_wait);
        let store = running
            .as_ref()
            .map(|running| Ok(running.accounts.clone()))
            .unwrap_or_else(|| crate::AccountsStore::discover(provider))?;
        if !store.is_configured() {
            return Ok(None);
        }
        if access_wait {
            // The client recorded the denial before it published this wait.
            // A repeated poll must never reapply it to a repaired login.
            let accounts = store.read()?;
            if running.is_some_and(|running| {
                running.refused_model
                    || accounts
                        .account(&running.selected)
                        .is_none_or(|account| account.is_exhausted(wait.model, now))
            }) {
                if let Some(runner) = self.host.session.runner.as_mut() {
                    runner.terminate(&mut self.core);
                }
            }
            return Ok(Some(
                accounts.capacity(wait.model, now)
                    != seeddesk_workflow::provider_usage::ProviderCapacity::Unavailable,
            ));
        }
        if let Some((account, _)) = running
            .as_ref()
            .and_then(|running| running.quota_failure.as_ref())
            .filter(|(_, observed)| *observed == wait.observed_unix_ms)
        {
            store.note_wait(account, wait)?;
        }
        let current = running.map(|running| running.selected);
        // A provider started before accounts were added still owns the default
        // login. New providers record failures against their own account at
        // the event boundary, so an old wait cannot exhaust its replacement.
        if current.is_none() && self.host.session.runner.is_some() {
            store.note_wait(crate::DEFAULT_ACCOUNT, wait)?;
        }
        let accounts = store.read()?;
        let Some(selected) = current
            .as_deref()
            .and_then(|id| accounts.account(id))
            .filter(|account| {
                matches!(
                    account.capacity(wait.model, now),
                    seeddesk_workflow::provider_usage::ProviderCapacity::Included(_)
                        | seeddesk_workflow::provider_usage::ProviderCapacity::Credits
                )
            })
            .or_else(|| accounts.select(wait.model, now))
        else {
            if wait.window == UsageLimitWindowKind::Credential {
                return Ok(None);
            }
            // If periodic polling has not yet checked capacity after the provider-stated reset
            // instant (between ticks, poller failure, or weekly-less meter), wake on this account
            // unless a reading at/after reset already proved it full.
            if let Some(reset) = wait
                .message_reset_unix_ms
                .filter(|reset| *reset > wait.observed_unix_ms && now >= *reset)
            {
                let owner_id = current
                    .as_deref()
                    .map(str::to_owned)
                    .or_else(|| self.recorded_wait_account(provider, wait.model))
                    .unwrap_or_else(|| crate::DEFAULT_ACCOUNT.to_owned());
                let owner_can_retry = accounts.account(&owner_id).is_some_and(|account| {
                    account.enabled
                        && account.signed_out.is_none()
                        && account.admits_model(wait.model, now)
                        && !account.usage.read_unix_ms.is_some_and(|read| {
                            read >= reset
                                && account.usage.failure.is_none()
                                && account.usage.capacity(wait.model.into(), now)
                                    == seeddesk_workflow::provider_usage::ProviderCapacity::Unavailable
                        })
                });
                if owner_can_retry {
                    return Ok(Some(true));
                }
            }
            return Ok(Some(false));
        };
        if current.as_deref().unwrap_or(crate::DEFAULT_ACCOUNT) != selected.id {
            if let Some(runner) = self.host.session.runner.as_mut() {
                runner.terminate(&mut self.core);
            }
        }
        Ok(Some(true))
    }

    fn account_recovery_allowed(&self) -> bool {
        self.shutdown_requested_at.is_none()
            && self.handover_preparation.is_none()
            && self.host.session.unknown_dispatch_notice().is_none()
            && usage_limit_automatic_retry_allowed(
                self.merge_indicator_observed,
                self.merge_indicator,
                self.previewing_own_commit(),
            )
    }

    fn apply_account_recovery(&mut self, plan: AccountRecoveryPlan) -> bool {
        if plan.replaces_process {
            if let Some(runner) = self.host.session.runner.as_mut() {
                runner.terminate(&mut self.core);
            }
        }
        // For mixed chats replacing a process, drain queued messages the failed turn never took
        // into handover history before retiring their entries so they don't sit ahead of the
        // handover in the outbox.
        if plan.replaces_process && self.core.agent.is_mixed() {
            while let Some(message) = self
                .host
                .session
                .runner
                .as_ref()
                .and_then(|runner| runner.pending.front())
                .filter(|message| !message.is_handover())
                .cloned()
            {
                if let Err(error) = self
                    .host
                    .session
                    .give_message_back_to_the_transcript(&mut self.core, &message)
                {
                    self.core.fail(format!(
                        "Could not retain a waiting message before continuing {}: {error:#}",
                        plan.provider_label
                    ));
                    return true;
                }
            }
        }
        if self.host.session.durable_pending_message_count() == 0 {
            use sha2::{Digest, Sha256};
            let digest = Sha256::digest(&plan.key);
            let request_id =
                uuid::Uuid::from_bytes(digest[..16].try_into().expect("digest prefix"));
            let command = if self.core.agent.is_mixed() {
                match self.mixed_continuation_command(plan.model) {
                    Ok(HostCommand::Handover {
                        text: history,
                        model,
                        fed,
                    }) => HostCommand::Handover {
                        text: format!("{history}\n\n{}", plan.text),
                        model,
                        fed,
                    },
                    Ok(_) => unreachable!("mixed continuation is a handover"),
                    Err(error) => {
                        self.core.fail(format!(
                            "Could not read this conversation before continuing {}: {error:#}",
                            plan.provider_label
                        ));
                        return true;
                    }
                }
            } else {
                HostCommand::Instruction {
                    text: plan.text.to_owned(),
                }
            };
            let request = HostCommandRequest {
                personal_takeover: None,
                request_id: request_id.to_string(),
                deadline_unix_ms: crate::host::wire::REQUEST_LIFETIME
                    .wall_unix_millis()
                    .saturating_add(60_000),
                durable_item: None,
                command,
            };
            let reply = self.host.apply(&mut self.core, request);
            if !matches!(reply, HostCommandReply::Applied(ref outcome) | HostCommandReply::Replayed(ref outcome) if outcome.accepted())
            {
                self.core.fail(format!(
                    "Could not queue the {} account handover. Send a message to retry.",
                    plan.provider_label
                ));
                return true;
            }
        }
        self.provider_queue_recovery_needed = true;
        true
    }

    pub fn poll_codex_account_recovery(&mut self) -> bool {
        if !self.account_recovery_allowed() {
            return false;
        }
        let identity = &self.host.session.workspace.identity;
        let Some(plan) = self.host.session.runner.as_ref().and_then(|runner| {
            let crate::AgentClient::Codex(client) = &runner.client else {
                return None;
            };
            let context = client.account.as_ref()?;
            let recovery = context
                .recovery_requested
                .filter(|_| !context.binding.automatic_fallback_cancelled)?;
            let key = match (recovery, context.binding.login_recovery.as_deref()) {
                (crate::CodexAccountRecovery::ContinueAfterHardwareKey, _) => format!(
                    "codex-hardware-key:{identity}:{}",
                    context
                        .binding
                        .hardware_key_continuation
                        .as_deref()
                        .unwrap_or(&context.binding.thread)
                ),
                (crate::CodexAccountRecovery::ReloadLogin, Some(attempt)) => {
                    format!("codex-login-reload:{identity}:{attempt}")
                }
                (crate::CodexAccountRecovery::RebuildHistory, Some(attempt)) => {
                    format!("codex-login-history:{identity}:{attempt}")
                }
                _ => format!(
                    "codex-account-fallback:{identity}:{}:{}",
                    context.binding.thread, context.selected.id
                ),
            };
            let text = match recovery {
                crate::CodexAccountRecovery::ReloadLogin => "Codex could not refresh its previous login. Continue the existing work with the current Codex login, keeping the same model and worktree. Verify earlier tool results before repeating work.",
                crate::CodexAccountRecovery::ContinueAfterHardwareKey => "Daybreak Blue held back your previous reply because this session was not signed in with an authorized hardware key; the person saw only that notice. Continue the existing work, keeping the same model and worktree. Subagents you started may still be running or may have finished meanwhile; check their results before starting replacements. Verify earlier tool results before repeating work.",
                crate::CodexAccountRecovery::RebuildHistory => "Codex could not resume the saved native session with the next account. Continue this conversation from its saved history, keeping the same model and worktree. Verify earlier tool results before repeating work.",
            };
            Some(AccountRecoveryPlan {
                provider_label: "Codex",
                model: runner.identity.model,
                replaces_process: recovery.replaces_process(),
                key,
                text,
            })
        }) else {
            return false;
        };
        if !plan.replaces_process {
            if let Some(crate::AgentClient::Codex(client)) = self
                .host
                .session
                .runner
                .as_mut()
                .map(|runner| &mut runner.client)
            {
                // The process stays, with whatever its subagents are doing, and
                // takes the continuation as its next turn.
                if let Some(context) = client.account.as_mut() {
                    context.recovery_requested = None;
                }
            }
        }
        self.apply_account_recovery(plan)
    }

    /// Recovers a Gemini chat whose new account rejected the prior account's native session (e.g.,
    /// account-bound thought signatures) by replacing the process with a fresh session seeded from
    /// saved history.
    pub fn poll_gemini_account_recovery(&mut self) -> bool {
        if !self.account_recovery_allowed() {
            return false;
        }
        let identity = &self.host.session.workspace.identity;
        let Some(plan) = self.host.session.runner.as_ref().and_then(|runner| {
            let crate::AgentClient::Gemini(client) = &runner.client else {
                return None;
            };
            let context = client.account.as_ref()?;
            let recovery = context
                .recovery_requested
                .filter(|_| !context.binding.automatic_fallback_cancelled)?;
            let crate::GeminiAccountRecovery::RebuildHistory = recovery;
            Some(AccountRecoveryPlan {
                provider_label: "Gemini",
                model: runner.identity.model,
                replaces_process: true,
                key: format!(
                    "gemini-account-fallback:{identity}:{}:{}",
                    context.binding.session, context.selected.id
                ),
                text: "Gemini could not resume the saved native session with the next account. Continue this conversation from its saved history, keeping the same model and worktree. Verify earlier tool results before repeating work.",
            })
        }) else {
            return false;
        };
        self.apply_account_recovery(plan)
    }

    /// Queues a durable continuation behind any returned Mutator work; an existing outbox entry
    /// (conflict instruction or user message) takes precedence over a generic continue nudge.
    fn ensure_usage_limit_continuation_queued(&mut self, wait: UsageLimitWait) -> Result<bool> {
        if self.host.session.durable_pending_message_count() > 0 {
            return Ok(false);
        }
        let command = self.usage_limit_continuation_command(wait)?;
        let request = HostCommandRequest {
            personal_takeover: None,
            request_id: usage_limit_continuation_request_id(
                &self.host.session.workspace.identity,
                wait,
            ),
            deadline_unix_ms: crate::host::wire::REQUEST_LIFETIME
                .wall_unix_millis()
                .saturating_add(
                    u64::try_from(
                        crate::host_pressure::dilated(CHAT_CONTROL_REQUEST_LIFETIME).as_millis(),
                    )
                    .unwrap_or(u64::MAX),
                ),
            durable_item: None,
            command,
        };
        let reply = self.host.apply(&mut self.core, request);
        ensure!(
            matches!(
                reply,
                HostCommandReply::Applied(ref outcome) | HostCommandReply::Replayed(ref outcome)
                    if outcome.accepted()
            ),
            "the automatic usage-limit continuation was refused"
        );
        Ok(true)
    }

    fn usage_limit_continuation_command(&self, wait: UsageLimitWait) -> Result<HostCommand> {
        if !self.core.agent.is_mixed() {
            return Ok(HostCommand::Instruction {
                text: match wait.window {
                    UsageLimitWindowKind::ModelCapacity { .. } => {
                        MODEL_CAPACITY_CONTINUATION.to_owned()
                    }
                    UsageLimitWindowKind::TransientError { .. } => {
                        TRANSIENT_ERROR_CONTINUATION.to_owned()
                    }
                    UsageLimitWindowKind::Credential => CREDENTIAL_CONTINUATION.to_owned(),
                    UsageLimitWindowKind::ModelAccess => {
                        crate::MODEL_ACCESS_CONTINUATION.to_owned()
                    }
                    _ => USAGE_LIMIT_CONTINUATION.to_owned(),
                },
            });
        }
        self.mixed_continuation_command(wait.model)
    }

    pub(super) fn mixed_continuation_command(
        &self,
        model: crate::AgentModel,
    ) -> Result<HostCommand> {
        let identity = &self.host.session.workspace.identity;
        let fed = self
            .host
            .session
            .roster
            .as_ref()
            .context("the continuing mixed chat has no durable model roster")?
            .fed(model);
        let handed = self.core.transcript_messages_total;
        let history_gaps = self.core.mixed_handover_history_gaps(fed, handed);
        let mut text = mixed_handover_prompt(
            &self.core.messages,
            fed.saturating_sub(self.core.transcript_base),
            model,
            self.core.duplicated_message_boundary(),
        );
        if history_gaps > 0 {
            let history =
                ensure_mixed_history_attachment(&self.host.session.ownership.store, identity)?;
            text.push_str("\n\n");
            text.push_str(&mixed_history_note(history_gaps, &history));
        }
        Ok(HostCommand::Handover {
            text,
            model,
            fed: handed,
        })
    }

    /// Defers starting/resuming the exact waiting model until both capacity and merge state allow
    /// retry, keeping dormant reconstructed hosts cheap and preventing a different mixed-chat model
    /// from taking the continuation.
    ///
    /// A provider that is alive but never became ready is replaced too: its session setup is what
    /// was refused, so waiting for it would never end. One this wait already started is left to
    /// finish starting.
    fn ensure_usage_limit_agent_started(&mut self, wait: UsageLimitWait) -> Result<bool> {
        if let Some(runner) = self.host.session.runner.as_ref() {
            if !runner.stream_ended {
                ensure!(
                    runner.identity.model == wait.model,
                    "the usage-limited wait names {}, but {} is running",
                    wait.model.full_label(),
                    runner.identity.model.full_label()
                );
                let already_starting = self
                    .usage_resume_diagnostic
                    .as_ref()
                    .is_some_and(|(_, decision, _)| *decision == WAITING_FOR_PROVIDER);
                let setup_refused = !runner.client.ready_for_input()
                    && !runner.client.account_recovery_requested()
                    && !already_starting;
                if !setup_refused && !ended_before_ready(runner) {
                    return Ok(false);
                }
            }
        }

        let already_stopping = self
            .host
            .session
            .runner
            .as_ref()
            .is_none_or(AgentRunner::termination_started);
        if let Some(runner) = self.host.session.runner.as_mut() {
            runner.terminate(&mut self.core);
        }
        if !already_stopping || !self.host.session.poll_terminated_runner()? {
            return Ok(true);
        }
        let identity = self.host.session.workspace.identity.clone();
        let recorded = match self.core.agent {
            ChatAgent::Single { model } => {
                ensure!(
                    model == wait.model,
                    "the usage-limited wait names {}, but this chat runs {}",
                    wait.model.full_label(),
                    model.full_label()
                );
                self.host
                    .session
                    .ownership
                    .store
                    .read_agent_session(&identity)?
            }
            ChatAgent::Mixed => self
                .host
                .session
                .roster
                .as_ref()
                .and_then(|roster| roster.session(wait.model)),
        };
        // A refusal during setup can precede the first session ID. In a
        // mixed chat another model can already have answered. Only a
        // recoverable opening for this model can start it from scratch.
        let opening = if recorded.is_none() && wait.window == UsageLimitWindowKind::ModelAccess {
            match chat_host_queue_recovery(
                &self.host.session.ownership.store,
                &identity,
                self.core.agent,
                self.core.transcript_messages_total,
            )? {
                ChatHostQueueRecovery::Mixed(model) => model == wait.model,
                ChatHostQueueRecovery::SingleAgent => !self.core.has_answered(),
                ChatHostQueueRecovery::None => false,
            }
        } else {
            false
        };
        ensure!(
            recorded.is_some()
                || opening
                || !self.core.has_agent_input()
                || self.core.solo_conversation_unopened(),
            "the usage-limited chat records no provider conversation to resume"
        );
        let launch = recorded
            .as_ref()
            .map_or(AgentLaunch::Start, AgentLaunch::Resume);
        let provider = match self.core.agent {
            ChatAgent::Single { .. } => self
                .core
                .single_agent_identity(&identity)?
                .context("a usage-limited single-agent chat resolved to no provider")?,
            ChatAgent::Mixed => AgentIdentity::of_mixed_member(wait.model, &identity)?,
        };
        let predecessor = self.host.session.runner.take();
        if let Err(error) =
            self.host
                .session
                .run_agent_for(&mut self.core, provider, &self.executables, launch)
        {
            self.host.session.runner = predecessor;
            return Err(error).context("resume the usage-limited provider");
        }
        drop(predecessor);
        self.host.session.retains_dormant_build = false;
        self.provider_queue_recovery_needed = false;
        self.core.status = wait.status();
        let _ = diagnostic_line(format!(
            "mutator_usage_limit_provider_resumed chat={} backend={}\n",
            identity,
            wait.model.backend_diagnostic_name()
        ));
        Ok(true)
    }
}

#[cfg(test)]
mod codex_account_tests {
    use crate::tests_prelude::*;

    fn fixture() -> (TempDir, ChatHostRuntime, crate::AccountsStore) {
        fixture_for(false)
    }

    fn fixture_for(mixed: bool) -> (TempDir, ChatHostRuntime, crate::AccountsStore) {
        let (temporary, host, chat) = if mixed {
            test_hosted_mixed_chat(871)
        } else {
            test_hosted_single_chat_for(871, AgentModel::CodexSol)
        };
        let accounts = crate::AccountsStore::at(
            crate::AccountProvider::Codex,
            temporary.path().join("codex"),
        );
        let mut selected = accounts.read().unwrap().accounts.remove(0);
        selected.usage.record_reading(
            vec![seeddesk_workflow::provider_usage::UsageWindow {
                label: "weekly".into(),
                scope: None,
                used_percent: 10,
                resets_at_unix_ms: None,
            }],
            now_unix_ms(),
        );
        accounts
            .record_reading(
                "default",
                Ok(crate::AccountReading {
                    probe_unix_ms: now_unix_ms(),
                    label: "first@example.invalid".into(),
                    identity: Some("first".into()),
                    windows: selected.usage.windows.clone(),
                    limit_resets_available: None,
                    credits_balance: None,
                    codex_capacity: None,
                    model_access: None,
                }),
            )
            .unwrap();
        let mut other = selected.clone();
        other.id = "66666666666666666666666666666666".into();
        other.label = "second@example.invalid".into();
        other.identity = Some("second".into());
        accounts.register(other).unwrap();
        let identity = host.session.workspace.identity.clone();
        let context = crate::CodexSessionContext::for_test(
            host.session.ownership.store.clone(),
            identity.clone(),
            accounts.clone(),
            selected,
            crate::CodexSessionBinding {
                account: "default".into(),
                thread: "original".into(),
                ..Default::default()
            },
        );
        let mut runtime = test_chat_host_runtime(
            host,
            chat,
            "22222222-3333-4444-8555-666666666666",
            "fedcba9876543210fedcba9876543210",
            "i-871-account.sock",
        );
        runtime.host.session.runner = Some(AgentRunner {
            egress_proxy: None,
            identity: if mixed {
                AgentIdentity::of_mixed_member(AgentModel::CodexSol, &identity).unwrap()
            } else {
                AgentIdentity::of_chat(runtime.core.agent, &identity)
                    .unwrap()
                    .unwrap()
            },
            client: AgentClient::Codex(CodexClient::account_test_client(context)),
            stream_ended: false,
            session_recorded: false,
            session_problem_reported: false,
            pending: VecDeque::new(),
            pending_event: None,
            delivery_in_flight: None,
            turn_epoch: 1,
            last_turn_activity_at: None,
            last_protocol_evidence_at: None,
            latest_status_evidence_at: None,
        });
        runtime.merge_indicator_observed = true;
        runtime.merge_indicator = None;
        (temporary, runtime, accounts)
    }

    fn submit_queued_instruction(runtime: &mut ChatHostRuntime, text: &str) {
        let reply = runtime.host.apply(
            &mut runtime.core,
            HostCommandRequest {
                personal_takeover: None,
                request_id: uuid::Uuid::new_v4().to_string(),
                // Never reached: the machine's clock decides no test.
                deadline_unix_ms: u64::MAX,
                durable_item: None,
                command: HostCommand::Submit { text: text.into() },
            },
        );
        assert!(matches!(reply, HostCommandReply::Applied(ref outcome) if outcome.accepted()));
    }

    fn codex_client_mut(runner: &mut Option<AgentRunner>) -> &mut CodexClient {
        let AgentClient::Codex(client) = &mut runner.as_mut().unwrap().client else {
            unreachable!()
        };
        client
    }

    #[test]
    fn model_refusal_switches_only_the_rejected_model_and_preserves_the_wait() {
        let (_temporary, mut runtime, accounts) = fixture();
        let model = AgentModel::CodexSol;
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner.client.handle_message(json!({"id": crate::THREAD_RESUME_REQUEST_ID, "result": {"thread": {"id": "original"}}}), &mut runtime.core, 871, 1).unwrap();
        runner.client.submit("Continue", 1).unwrap();
        let detail = format!(
            "The '{}' model is not supported when using Codex with a ChatGPT account.",
            model.id()
        );
        let failure = |thread: &str, status: &str| {
            json!({
                "method": "turn/completed",
                "params": {"threadId": thread, "turn": {"id":"turn", "status":status, "error":{"message":detail}}}
            })
        };
        runner
            .client
            .handle_message(failure("child", "failed"), &mut runtime.core, 871, 1)
            .unwrap();
        assert!(runtime.core.usage_limit.is_none());
        assert!(accounts.read().unwrap().accounts[0]
            .model_refusals
            .is_empty());
        runner
            .client
            .handle_message(failure("original", "failed"), &mut runtime.core, 871, 1)
            .unwrap();
        let wait = runtime.core.usage_limit.unwrap();
        assert_eq!(wait.window, UsageLimitWindowKind::ModelAccess);
        assert_eq!(wait.model, model);
        assert_eq!(
            crate::retained_usage_limit_wait(&runtime.core.messages),
            Some(wait)
        );
        assert_eq!(runtime.core.status, ChatStatus::ModelAccessLimited);
        let now = wait.observed_unix_ms;
        assert_eq!(runtime.account_capacity(wait, now).unwrap(), Some(true));
        assert!(runtime.host.session.runner.as_ref().unwrap().stream_ended);
        let registry = accounts.read().unwrap();
        let first = &registry.accounts[0];
        let other = &registry.accounts[1];
        assert!(first.failures.is_empty() && first.signed_out.is_none());
        assert!(first.admits_model(AgentModel::CodexAstra, now));
        assert_eq!(
            registry.for_conversation(Some(&first.id), model, now),
            Some(other)
        );
        assert_eq!(registry.select(model, now), Some(other));
        accounts.note_model_refusal(other, model, now).unwrap();
        assert_eq!(runtime.account_capacity(wait, now).unwrap(), Some(false));
        assert!(accounts
            .read()
            .unwrap()
            .for_conversation(Some(&first.id), model, now)
            .is_none());
        assert!(!runtime.recover_pending_provider_if_due());
        let fresh = crate::AccountReading {
            probe_unix_ms: now + 1,
            label: "another@example.invalid".into(),
            identity: Some("changed".into()),
            windows: first.usage.windows.clone(),
            limit_resets_available: None,
            credits_balance: None,
            codex_capacity: None,
            model_access: None,
        };
        accounts.record_reading(&first.id, Ok(fresh)).unwrap();
        assert_eq!(runtime.account_capacity(wait, now + 1).unwrap(), Some(true));
    }

    #[test]
    fn model_refusal_before_input_acceptance_keeps_the_original_outbox_item() {
        seeddesk_test_seal::seal_test!();
        let temporary = tempfile::tempdir().unwrap();
        let _clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        let (_temporary, mut runtime, accounts) = fixture();
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner.client.handle_message(json!({"id": crate::THREAD_RESUME_REQUEST_ID, "result": {"thread": {"id": "original"}}}), &mut runtime.core, 871, 1).unwrap();
        submit_queued_instruction(&mut runtime, "Keep this exact input");
        assert!(runtime
            .host
            .session
            .dispatch_waiting_message(&mut runtime.core)
            .unwrap());
        let runner = runtime.host.session.runner.as_mut().unwrap();
        let item = runner
            .pending
            .front()
            .unwrap()
            .outbox_id()
            .unwrap()
            .to_owned();
        assert!(runner.delivery_in_flight.is_some());
        let refusal = json!({"id":20, "error":{"message":format!("Your account does not have access to model '{}'.", AgentModel::CodexSol.id())}});
        runner.pending_event = Some(crate::QueuedAgentEvent::for_test(
            crate::AgentEvent::Message {
                bytes: serde_json::to_vec(&refusal).unwrap(),
                observed_at: seeddesk_core::clock::behaviour(),
            },
        ));
        let mut budget = AgentPollBudget::for_ui_turn();
        budget.remaining = 1;
        runtime
            .host
            .session
            .poll_agent(&mut runtime.core, &mut budget, false)
            .unwrap();
        let wait = runtime.core.usage_limit.unwrap();
        assert_eq!(wait.window, UsageLimitWindowKind::ModelAccess);
        assert!(runtime.host.session.unknown_dispatch_notice().is_none());
        let runner = runtime.host.session.runner.as_ref().unwrap();
        assert_eq!(runner.pending.len(), 1);
        let pending = runner.pending.front().unwrap();
        assert_eq!(pending.outbox_id(), Some(item.as_str()));
        assert_eq!(
            pending.dispatch_state(),
            crate::ProviderDispatchState::Ready
        );
        assert!(runner.delivery_in_flight.is_none());
        assert!(
            !accounts.read().unwrap().accounts[0].admits_model(wait.model, wait.observed_unix_ms)
        );
        assert_eq!(
            runtime
                .account_capacity(wait, wait.observed_unix_ms)
                .unwrap(),
            Some(true)
        );
        assert!(!runtime.recover_pending_provider_if_due());
    }

    #[test]
    fn codex_accounts_quota_switch_fences_the_old_process_and_does_not_exhaust_the_replacement() {
        let (_temporary, mut runtime, accounts) = fixture();
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner.client.handle_message(json!({"id": crate::THREAD_RESUME_REQUEST_ID, "result": {"thread": {"id": "original"}}}), &mut runtime.core, 871, 1).unwrap();
        runner.client.submit("Continue", 1).unwrap();
        runner
            .client
            .handle_message(
                json!({"id": 20, "error": {"code": -32000, "message": "Weekly limit reached"}}),
                &mut runtime.core,
                871,
                1,
            )
            .unwrap();
        let wait = runtime
            .core
            .usage_limit
            .expect("a refused turn waits for account capacity");
        assert_eq!(wait.window, UsageLimitWindowKind::Weekly);
        let now = wait.observed_unix_ms;
        assert_eq!(runtime.account_capacity(wait, now).unwrap(), Some(true));
        assert!(runtime.host.session.runner.as_ref().unwrap().stream_ended);
        let registry = accounts.read().unwrap();
        let other = registry.accounts[1].clone();
        codex_client_mut(&mut runtime.host.session.runner)
            .account
            .as_mut()
            .unwrap()
            .selected = other.clone();
        assert_eq!(runtime.account_capacity(wait, now).unwrap(), Some(true));
        assert!(accounts
            .read()
            .unwrap()
            .account(&other.id)
            .unwrap()
            .failures
            .is_empty());
        accounts.note_exhausted(&other.id, wait.model, now).unwrap();
        assert_eq!(runtime.account_capacity(wait, now).unwrap(), Some(false));
        assert_eq!(
            runtime
                .account_capacity(
                    UsageLimitWait {
                        window: UsageLimitWindowKind::Credential,
                        ..wait
                    },
                    now
                )
                .unwrap(),
            None
        );
    }

    #[test]
    fn a_message_written_during_a_codex_usage_wait_is_for_an_account_with_room() {
        let (_temporary, mut runtime, accounts) = fixture();
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner.client.handle_message(json!({"id": crate::THREAD_RESUME_REQUEST_ID, "result": {"thread": {"id": "original"}}}), &mut runtime.core, 871, 1).unwrap();
        runner.client.submit("Continue", 1).unwrap();
        runner
            .client
            .handle_message(
                json!({"id": 20, "error": {"code": -32000, "message": "Weekly limit reached"}}),
                &mut runtime.core,
                871,
                1,
            )
            .unwrap();
        let wait = runtime.core.usage_limit.expect("the refused turn waits");
        assert_eq!(runtime.core.status, ChatStatus::UsageLimited);

        let response = runtime.answer_ipc(&test_chat_host_wire_request(
            "64646464-7878-4a4a-9b9b-121212121212",
            "22222222-3333-4444-8555-666666666666",
            "fedcba9876543210fedcba9876543210",
            ChatHostWireCommand::Submit {
                text: "Continue".into(),
                agent: None,
            },
        ));
        assert!(response.ok, "{response:?}");
        runtime
            .host
            .session
            .dispatch_waiting_message(&mut runtime.core)
            .unwrap();

        let runner = runtime.host.session.runner.as_ref().unwrap();
        assert!(
            runner.stream_ended,
            "the process on the exhausted account was ended before the message could reach it"
        );
        assert!(
            runner.delivery_in_flight.is_none(),
            "nothing was sent to it"
        );
        assert_eq!(runtime.host.session.durable_pending_message_count(), 1);
        let registry = accounts.read().unwrap();
        assert_eq!(
            registry
                .for_conversation(Some("default"), wait.model, now_unix_ms())
                .unwrap()
                .id,
            registry.accounts[1].id,
            "the replacement starts on the account with room"
        );
    }

    #[test]
    fn codex_login_recovery_keeps_queued_work_and_obeys_the_process_and_stop_fences() {
        for already_queued in [false, true] {
            let (_temporary, mut runtime, _accounts) = fixture();
            let runner = runtime.host.session.runner.as_mut().unwrap();
            runner.client.handle_message(json!({"id": crate::THREAD_RESUME_REQUEST_ID, "result": {"thread": {"id": "original"}}}), &mut runtime.core, 871, 1).unwrap();
            runner.client.handle_message(json!({"method": "turn/completed", "params": {"threadId": "original", "turn": {"id": "failed-turn", "status": "failed", "error": {"message": crate::CODEX_LOGIN_CHANGED_ERROR}}}}), &mut runtime.core, 871, 1).unwrap();
            assert!(
                !runner.client.ready_for_input(),
                "queued work cannot enter the stale process before the next recovery tick"
            );
            assert!(
                runtime.core.usage_limit.is_none(),
                "a replaced login is not an account quota failure"
            );
            if already_queued {
                submit_queued_instruction(&mut runtime, "Keep this exact queued instruction");
                assert!(!runtime
                    .host
                    .session
                    .dispatch_waiting_message(&mut runtime.core)
                    .unwrap());
                let runner = runtime.host.session.runner.as_ref().unwrap();
                assert!(!runner.client.turn_active());
                assert!(runner.delivery_in_flight.is_none());
                assert_eq!(runner.pending.len(), 1);
                assert_eq!(
                    runner.pending[0].dispatch_state(),
                    ProviderDispatchState::Ready
                );
            }
            runtime.merge_indicator_observed = false;
            assert!(!runtime.poll_codex_account_recovery());
            assert!(!runtime.host.session.runner.as_ref().unwrap().stream_ended);
            runtime.merge_indicator_observed = true;
            assert!(runtime.poll_codex_account_recovery());
            assert!(runtime.poll_codex_account_recovery());
            assert!(runtime.host.session.runner.as_ref().unwrap().stream_ended);
            assert_eq!(runtime.host.session.durable_pending_message_count(), 1);
            let queued = runtime
                .host
                .session
                .ownership
                .store
                .read_chat_queued(&runtime.host.session.workspace.identity)
                .unwrap();
            assert_eq!(queued.len(), 1);
            let serialized = serde_json::to_string(&queued).unwrap();
            assert!(serialized.contains(if already_queued {
                "Keep this exact queued instruction"
            } else {
                "current Codex login"
            }));
            runtime.host.session.stop(&mut runtime.core, true);
            assert!(!runtime.poll_codex_account_recovery());
        }
    }

    /// Daybreak Blue's hardware-key refusal ends only the root turn: the
    /// process and its subagents stay, and the chat continues in it with
    /// one durable continuation, unless the person already wrote one.
    #[test]
    fn codex_hardware_key_refusal_continues_in_the_running_process() {
        for already_queued in [false, true] {
            let (_temporary, mut runtime, _accounts) = fixture();
            let runner = runtime.host.session.runner.as_mut().unwrap();
            runner.client.handle_message(json!({"id": crate::THREAD_RESUME_REQUEST_ID, "result": {"thread": {"id": "original"}}}), &mut runtime.core, 871, 1).unwrap();
            runner.client.handle_message(json!({"method": "turn/completed", "params": {"threadId": "original", "turn": {"id": "failed-turn", "status": "failed", "error": {"message": crate::CODEX_HARDWARE_KEY_REFUSAL}}}}), &mut runtime.core, 871, 1).unwrap();
            assert!(
                !runner.client.ready_for_input(),
                "nothing enters the process before the continuation is decided"
            );
            assert!(runtime.core.usage_limit.is_none());
            if already_queued {
                submit_queued_instruction(&mut runtime, "Keep this exact queued instruction");
            }
            assert!(runtime.poll_codex_account_recovery());
            assert!(
                !runtime.poll_codex_account_recovery(),
                "one refusal continues once"
            );
            let runner = runtime.host.session.runner.as_ref().unwrap();
            assert!(!runner.stream_ended, "the process and its subagents stay");
            assert!(runner.client.ready_for_input());
            assert_eq!(runtime.host.session.durable_pending_message_count(), 1);
            let queued = runtime
                .host
                .session
                .ownership
                .store
                .read_chat_queued(&runtime.host.session.workspace.identity)
                .unwrap();
            let serialized = serde_json::to_string(&queued).unwrap();
            assert!(serialized.contains(if already_queued {
                "Keep this exact queued instruction"
            } else {
                "check their results before starting replacements"
            }));
        }
    }

    #[test]
    fn codex_login_recovery_carries_waiting_mixed_messages_in_one_resumable_handover() {
        for dispatch_before_recovery in [false, true] {
            let (_temporary, mut runtime, _accounts) = fixture_for(true);
            let runner = runtime.host.session.runner.as_mut().unwrap();
            runner.client.handle_message(json!({"id": crate::THREAD_RESUME_REQUEST_ID, "result": {"thread": {"id": "original"}}}), &mut runtime.core, 871, 1).unwrap();
            runner.client.submit("Work", 1).unwrap();
            for text in ["Keep the first instruction", "Keep the second instruction"] {
                submit_queued_instruction(&mut runtime, text);
            }
            assert_eq!(runtime.host.session.durable_pending_message_count(), 2);
            runtime.host.session.runner.as_mut().unwrap().client.handle_message(json!({"method": "turn/completed", "params": {"threadId": "original", "turn": {"id": "failed-turn", "status": "failed", "error": {"message": crate::CODEX_LOGIN_CHANGED_ERROR}}}}), &mut runtime.core, 871, 1).unwrap();
            if dispatch_before_recovery {
                runtime
                    .host
                    .session
                    .dispatch_waiting_message(&mut runtime.core)
                    .unwrap();
            }
            assert!(runtime.poll_codex_account_recovery());
            assert!(runtime.poll_codex_account_recovery());
            let runner = runtime.host.session.runner.as_ref().unwrap();
            assert!(!runner.client.turn_active());
            assert!(runner.delivery_in_flight.is_none());
            assert_eq!(runner.pending.len(), 1);
            assert!(runner.pending[0].is_handover());
            for text in [
                "Keep the first instruction",
                "Keep the second instruction",
                "current Codex login",
            ] {
                assert!(runner.pending[0].text().contains(text));
            }
            assert_eq!(
                chat_host_queue_recovery(
                    &runtime.host.session.ownership.store,
                    &runtime.host.session.workspace.identity,
                    runtime.core.agent,
                    runtime.core.transcript_messages_total,
                )
                .unwrap(),
                ChatHostQueueRecovery::Mixed(AgentModel::CodexSol)
            );
            runtime.host.session.stop(&mut runtime.core, true);
            assert!(!runtime.poll_codex_account_recovery());
        }
    }

    /// Guards Codex credit fallback: when two accounts both hit their 5-hour rate limit and only
    /// the second has credits, the chat moves to the second and stays there even if its credits are
    /// refused.
    #[test]
    fn a_spent_codex_account_hands_the_chat_to_an_account_with_credits() {
        use seeddesk_workflow::provider_usage::ProviderCapacity;
        let set = |result: &mut Value, field: &str, value: Value| {
            for path in ["/rateLimits", "/rateLimitsByLimitId/codex"] {
                result.pointer_mut(path).unwrap()[field] = value.clone();
            }
        };
        let with_credits = json!({"hasCredits": true, "unlimited": false, "balance": "12.5"});
        let mut spend_control = codex_included_spent_result(with_credits.clone());
        set(&mut spend_control, "spendControlReached", json!(true));
        let mut depleted = codex_included_spent_result(with_credits.clone());
        set(
            &mut depleted,
            "rateLimitReachedType",
            json!("workspace_owner_credits_depleted"),
        );
        let mut single_bucket = codex_included_spent_result(with_credits.clone());
        single_bucket
            .as_object_mut()
            .unwrap()
            .remove("rateLimitsByLimitId");
        for (second_result, moves) in [
            (codex_included_spent_result(with_credits), true),
            (single_bucket, true),
            (spend_control, false),
            (depleted, false),
        ] {
            let (_temporary, mut runtime, accounts) = fixture();
            let second = accounts.read().unwrap().accounts[1].id.clone();
            for (id, result) in [
                (
                    "default",
                    codex_included_spent_result(
                        json!({"hasCredits": false, "unlimited": false, "balance": "0"}),
                    ),
                ),
                (second.as_str(), second_result.clone()),
            ] {
                let reading = crate::usage::codex_usage_reading(&result).unwrap();
                accounts
                    .record_reading(
                        id,
                        Ok(crate::AccountReading {
                            probe_unix_ms: now_unix_ms(),
                            label: format!("{id}@example.invalid"),
                            identity: Some(id.into()),
                            windows: reading.windows,
                            limit_resets_available: reading.limit_resets_available,
                            credits_balance: reading.credits_balance,
                            codex_capacity: Some(reading.capacity),
                            model_access: None,
                        }),
                    )
                    .unwrap();
            }
            let runner = runtime.host.session.runner.as_mut().unwrap();
            runner.client.handle_message(json!({"id": crate::THREAD_RESUME_REQUEST_ID, "result": {"thread": {"id": "original"}}}), &mut runtime.core, 871, 1).unwrap();
            runner.client.submit("Continue", 1).unwrap();
            runner
                .client
                .handle_message(
                    json!({"id": 20, "error": {"code": -32000, "message": "You've hit your usage limit."}}),
                    &mut runtime.core,
                    871,
                    1,
                )
                .unwrap();
            let wait = runtime.core.usage_limit.expect("the refused turn waits");
            assert_eq!(runtime.core.status, ChatStatus::UsageLimited);
            let now = wait.observed_unix_ms;
            let registry = accounts.read().unwrap();
            let capacity = |id: &str| registry.account(id).unwrap().capacity(wait.model, now);
            assert_eq!(capacity("default"), ProviderCapacity::Unavailable);
            assert_eq!(
                capacity(&second),
                if moves {
                    ProviderCapacity::Credits
                } else {
                    ProviderCapacity::Unavailable
                },
                "{second_result}"
            );

            runtime.leave_a_refused_account();

            assert_eq!(
                runtime.host.session.runner.as_ref().unwrap().stream_ended,
                moves,
                "{second_result}"
            );
            assert_eq!(
                runtime.account_capacity(wait, now).unwrap(),
                Some(moves),
                "{second_result}"
            );
            let registry = accounts.read().unwrap();
            assert_eq!(
                registry.select(wait.model, now).map(|account| &account.id),
                moves.then_some(&second)
            );
            if moves {
                assert_eq!(
                    registry
                        .for_conversation(Some("default"), wait.model, now)
                        .unwrap()
                        .id,
                    second,
                    "the replacement starts on the account with credits"
                );
            }
        }
    }

    #[test]
    fn codex_accounts_fallback_queues_one_instruction_and_obeys_stop() {
        let (_temporary, mut runtime, _accounts) = fixture();
        let context = codex_client_mut(&mut runtime.host.session.runner)
            .account
            .as_mut()
            .unwrap();
        context.binding.native_from_account = Some("earlier-account".into());
        assert!(context
            .request_fallback("invalid_encrypted_content", &runtime.core)
            .unwrap());
        runtime.merge_indicator_observed = false;
        assert!(
            !runtime.poll_codex_account_recovery(),
            "an unknown merge state must hold automatic work"
        );
        runtime.merge_indicator_observed = true;
        assert!(runtime.poll_codex_account_recovery());
        assert!(runtime.poll_codex_account_recovery());
        assert_eq!(runtime.host.session.durable_pending_message_count(), 1);
        assert_eq!(runtime.core.agent, ChatAgent::chosen(AgentModel::CodexSol));
        codex_client_mut(&mut runtime.host.session.runner)
            .account
            .as_mut()
            .unwrap()
            .recovery_requested = None;
        assert!(
            !runtime.poll_codex_account_recovery(),
            "the replacement startup must not be killed for the old process's error"
        );
        codex_client_mut(&mut runtime.host.session.runner)
            .account
            .as_mut()
            .unwrap()
            .recovery_requested = Some(crate::CodexAccountRecovery::RebuildHistory);
        runtime.host.session.stop(&mut runtime.core, true);
        assert!(!runtime.poll_codex_account_recovery());
    }

    fn review_fixture() -> (TempDir, ChatHostRuntime, crate::AccountsStore) {
        let (temporary, host, chat) = test_hosted_single_chat_for(872, AgentModel::CodexSol);
        let identity = host.session.workspace.identity.clone();
        host.session
            .ownership
            .store
            .write_quarantine_record(
                &identity,
                &crate::store::QuarantineRecord {
                    schema: 1,
                    role: crate::store::QuarantineRole::AdversarialSecurity,
                    source: crate::store::QuarantineSource::ExternalBundle {
                        label: "Bundle".into(),
                    },
                    bundle_id: "fedcba9876543210fedcba9876543210".into(),
                    review_group_id: None,
                    model: AgentModel::CodexSol.spec().key.into(),
                    created_unix_ms: 100,
                },
            )
            .unwrap();
        let accounts = crate::AccountsStore::at(
            crate::AccountProvider::Codex,
            temporary.path().join("codex"),
        );
        let mut selected = accounts.read().unwrap().accounts.remove(0);
        selected.usage.record_reading(
            vec![seeddesk_workflow::provider_usage::UsageWindow {
                label: "weekly".into(),
                scope: None,
                used_percent: 10,
                resets_at_unix_ms: None,
            }],
            now_unix_ms(),
        );
        accounts
            .record_reading(
                "default",
                Ok(crate::AccountReading {
                    probe_unix_ms: now_unix_ms(),
                    label: "first@example.invalid".into(),
                    identity: Some("first".into()),
                    windows: selected.usage.windows.clone(),
                    limit_resets_available: None,
                    credits_balance: None,
                    codex_capacity: None,
                    model_access: None,
                }),
            )
            .unwrap();
        let mut other = selected.clone();
        other.id = "66666666666666666666666666666666".into();
        other.label = "second@example.invalid".into();
        other.identity = Some("second".into());
        accounts.register(other).unwrap();
        let context = crate::CodexSessionContext::for_test(
            host.session.ownership.store.clone(),
            identity.clone(),
            accounts.clone(),
            selected,
            crate::CodexSessionBinding {
                account: "default".into(),
                thread: "original".into(),
                ..Default::default()
            },
        );
        let mut runtime = test_chat_host_runtime(
            host,
            chat,
            "22222222-3333-4444-8555-666666666666",
            "fedcba9876543210fedcba9876543210",
            "i-872-review-account.sock",
        );
        runtime.core.quarantine_review = true;
        runtime.host.session.runner = Some(AgentRunner {
            egress_proxy: None,
            identity: AgentIdentity::of_chat(runtime.core.agent, &identity)
                .unwrap()
                .unwrap(),
            client: AgentClient::Codex(CodexClient::account_test_client(context)),
            stream_ended: false,
            session_recorded: false,
            session_problem_reported: false,
            pending: VecDeque::new(),
            pending_event: None,
            delivery_in_flight: None,
            turn_epoch: 1,
            last_turn_activity_at: None,
            last_protocol_evidence_at: None,
            latest_status_evidence_at: None,
        });
        runtime.merge_indicator_observed = true;
        runtime.merge_indicator = None;
        (temporary, runtime, accounts)
    }

    #[test]
    fn quarantine_model_refusal_never_changes_or_marks_an_account() {
        let (_temporary, mut runtime, accounts) = review_fixture();
        let before = accounts.read().unwrap();
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner.client.handle_message(json!({"id":crate::THREAD_RESUME_REQUEST_ID,
            "error":{"message":format!("Model {} is not available for your account.", AgentModel::CodexSol.id())}
        }), &mut runtime.core, 872, 1).unwrap();
        assert!(runtime.core.usage_limit.is_none());
        assert!(runtime.core.review_turn_failed);
        assert_eq!(accounts.read().unwrap(), before);
    }

    #[test]
    fn quarantine_review_codex_refusals_stop_without_marking_accounts() {
        // Usage refusal via turn request error: provider text appears only inside fence.
        let (_temporary, mut runtime, accounts) = review_fixture();
        let accounts_path = accounts.observed_paths().into_iter().next().unwrap();
        let before = fs::read(&accounts_path).unwrap();
        let detail = "You've hit your usage limit.";
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner
            .client
            .handle_message(
                json!({"id": crate::THREAD_RESUME_REQUEST_ID, "result": {"thread": {"id": "original"}}}),
                &mut runtime.core,
                872,
                1,
            )
            .unwrap();
        runner.client.submit("Continue", 1).unwrap();
        runner
            .client
            .handle_message(
                json!({"id": 20, "error": {"code": -32000, "message": detail}}),
                &mut runtime.core,
                872,
                1,
            )
            .unwrap();
        let mut budget = AgentPollBudget::for_ui_turn();
        runtime
            .host
            .session
            .poll_agent(&mut runtime.core, &mut budget, false)
            .unwrap();
        assert!(runtime.core.usage_limit.is_none());
        assert_eq!(runtime.core.status, ChatStatus::Ready);
        assert!(runtime.host.session.runner.as_ref().unwrap().stream_ended);
        let notice = &runtime.core.messages.last().unwrap().text;
        assert!(notice.contains("does not continue by itself"), "{notice}");
        let (outside, fenced) = notice
            .split_once("Codex wrote:\n```")
            .expect("provider text must be fenced");
        assert!(!outside.contains(detail), "{notice}");
        assert!(fenced.contains(detail), "{notice}");
        assert_eq!(fs::read(&accounts_path).unwrap(), before);
        assert!(!runtime.poll_usage_limit());

        let (_temporary, mut runtime, accounts) = review_fixture();
        let accounts_path = accounts.observed_paths().into_iter().next().unwrap();
        let before = fs::read(&accounts_path).unwrap();
        let sign_in_detail = "Your access token could not be refreshed. Please sign in again.";
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner
            .client
            .handle_message(
                json!({"id": crate::THREAD_RESUME_REQUEST_ID, "result": {"thread": {"id": "original"}}}),
                &mut runtime.core,
                872,
                1,
            )
            .unwrap();
        runner.client.submit("Continue", 1).unwrap();
        runner
            .client
            .handle_message(
                json!({
                    "method": "turn/completed",
                    "params": {
                        "threadId": "original",
                        "turn": {
                            "id": "failed-turn",
                            "status": "failed",
                            "error": {"message": sign_in_detail}
                        }
                    }
                }),
                &mut runtime.core,
                872,
                1,
            )
            .unwrap();
        let mut budget = AgentPollBudget::for_ui_turn();
        runtime
            .host
            .session
            .poll_agent(&mut runtime.core, &mut budget, false)
            .unwrap();
        assert!(runtime.core.usage_limit.is_none());
        assert_eq!(runtime.core.status, ChatStatus::Ready);
        assert!(runtime.host.session.runner.as_ref().unwrap().stream_ended);
        let notice = &runtime.core.messages.last().unwrap().text;
        assert!(notice.contains("does not continue by itself"), "{notice}");
        assert!(notice.contains(sign_in_detail), "{notice}");
        assert_eq!(fs::read(&accounts_path).unwrap(), before);
        assert!(!runtime.poll_usage_limit());
    }

    #[test]
    fn quarantine_review_codex_unknown_turn_error_stops_and_waits_for_person() {
        let (_temporary, mut runtime, _accounts) = review_fixture();
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner
            .client
            .handle_message(
                json!({"id": crate::THREAD_RESUME_REQUEST_ID, "result": {"thread": {"id": "original"}}}),
                &mut runtime.core,
                872,
                1,
            )
            .unwrap();
        runner.client.submit("Work", 1).unwrap();
        submit_queued_instruction(&mut runtime, "Waiting for next turn");
        let unknown_error = json!({
            "id": 20,
            "error": {"code": -32000, "message": "unknown server failure"}
        });
        runtime.host.session.runner.as_mut().unwrap().pending_event =
            Some(crate::QueuedAgentEvent::for_test(AgentEvent::Message {
                bytes: serde_json::to_vec(&unknown_error).unwrap(),
                observed_at: seeddesk_core::clock::behaviour(),
            }));
        let mut budget = AgentPollBudget::for_ui_turn();
        runtime
            .host
            .session
            .poll_agent(&mut runtime.core, &mut budget, false)
            .unwrap();
        assert!(matches!(runtime.core.status, ChatStatus::Failed(_)));
        assert!(runtime.host.session.runner.as_ref().unwrap().stream_ended);
        let stopped_count = runtime
            .core
            .messages
            .iter()
            .filter(|m| {
                m.text
                    .contains(crate::conversation::REVIEW_STOPPED_SENTENCE)
            })
            .count();
        assert_eq!(stopped_count, 1);
        assert!(
            !runtime.recover_pending_provider_if_due(),
            "queue recovery must stay false until the person writes"
        );
        let response = runtime.answer_ipc(&test_chat_host_wire_request(
            "71717171-7878-4a4a-9b9b-121212121212",
            "22222222-3333-4444-8555-666666666666",
            "fedcba9876543210fedcba9876543210",
            ChatHostWireCommand::Submit {
                text: "Continue".into(),
                agent: None,
            },
        ));
        assert!(response.ok, "{response:?}");
        assert!(!runtime.host.session.review_waits_for_person);
        assert!(runtime.recover_pending_provider_if_due());
    }

    #[test]
    fn quarantine_review_codex_hardware_key_refusal_keeps_running_process() {
        let (_temporary, mut runtime, _accounts) = review_fixture();
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner
            .client
            .handle_message(
                json!({"id": crate::THREAD_RESUME_REQUEST_ID, "result": {"thread": {"id": "original"}}}),
                &mut runtime.core,
                872,
                1,
            )
            .unwrap();
        runner
            .client
            .handle_message(
                json!({
                    "method": "turn/completed",
                    "params": {
                        "threadId": "original",
                        "turn": {
                            "id": "failed-turn",
                            "status": "failed",
                            "error": {"message": crate::CODEX_HARDWARE_KEY_REFUSAL}
                        }
                    }
                }),
                &mut runtime.core,
                872,
                1,
            )
            .unwrap();
        let mut budget = AgentPollBudget::for_ui_turn();
        runtime
            .host
            .session
            .poll_agent(&mut runtime.core, &mut budget, false)
            .unwrap();
        assert!(
            !runtime.host.session.runner.as_ref().unwrap().stream_ended,
            "hardware-key continuation must keep the live Codex process on a review"
        );
        assert!(runtime.core.messages.iter().all(|m| !m
            .text
            .contains(crate::conversation::REVIEW_STOPPED_SENTENCE)));
        assert!(runtime.poll_codex_account_recovery());
        let runner = runtime.host.session.runner.as_ref().unwrap();
        assert!(!runner.stream_ended);
        assert!(runner.client.ready_for_input());
    }
}

#[cfg(test)]
mod claude_account_tests {
    use crate::tests_prelude::*;

    const SECOND: &str = "77777777777777777777777777777777";

    fn reading(label: &str, remaining: u32) -> crate::AccountReading {
        crate::AccountReading {
            probe_unix_ms: now_unix_ms(),
            label: label.into(),
            identity: Some(label.into()),
            windows: vec![seeddesk_workflow::provider_usage::UsageWindow {
                label: "weekly".into(),
                scope: None,
                used_percent: 100 - remaining,
                resets_at_unix_ms: None,
            }],
            limit_resets_available: None,
            credits_balance: None,
            codex_capacity: None,
            model_access: None,
        }
    }

    const EPOCH: &str = "33333333-4444-4555-8666-777777777777";
    const NONCE: &str = "0123456789abcdef0123456789abcdef";

    /// A Claude chat running on the person's own login, with one added
    /// account beside it that has room.
    fn fixture() -> (TempDir, ChatHostRuntime, crate::AccountsStore) {
        fixture_for(false)
    }

    /// [`fixture`], as a single-agent chat or as a mixed chat whose Claude
    /// Opus holds the turn.
    fn fixture_for(mixed: bool) -> (TempDir, ChatHostRuntime, crate::AccountsStore) {
        let (temporary, host, chat) = if mixed {
            test_hosted_mixed_chat(873)
        } else {
            test_hosted_single_chat_for(873, AgentModel::ClaudeOpus)
        };
        let accounts = crate::AccountsStore::at(
            crate::AccountProvider::Claude,
            temporary.path().join(".claude"),
        );
        accounts
            .record_reading(
                crate::DEFAULT_ACCOUNT,
                Ok(reading("first@example.invalid", 60)),
            )
            .unwrap();
        let mut second = accounts.read().unwrap().accounts.remove(0);
        second.id = SECOND.into();
        second.label = "second@example.invalid".into();
        second.identity = Some("second".into());
        accounts.register(second).unwrap();
        accounts
            .record_reading(SECOND, Ok(reading("second@example.invalid", 30)))
            .unwrap();
        let selected = accounts
            .read()
            .unwrap()
            .account(crate::DEFAULT_ACCOUNT)
            .cloned()
            .unwrap();
        let identity = host.session.workspace.identity.clone();
        let context = crate::ClaudeSessionContext::for_test(
            host.session.ownership.store.clone(),
            &identity,
            accounts.clone(),
            selected,
            crate::ClaudeSessionBinding {
                account: crate::DEFAULT_ACCOUNT.into(),
                quota_failure: None,
            },
        );
        let mut runtime = test_chat_host_runtime(host, chat, EPOCH, NONCE, "i-873-account.sock");
        if mixed {
            runtime.core.voice = Some(AgentModel::ClaudeOpus);
        }
        runtime.host.session.runner = Some(AgentRunner {
            egress_proxy: None,
            identity: if mixed {
                AgentIdentity::of_mixed_member(AgentModel::ClaudeOpus, &identity).unwrap()
            } else {
                AgentIdentity::of_chat(runtime.core.agent, &identity)
                    .unwrap()
                    .unwrap()
            },
            client: AgentClient::Claude(ClaudeClient {
                account: Some(Box::new(context)),
                process: AgentProcess::start(Command::new("/bin/cat"), Backend::Claude).unwrap(),
                stream: ClaudeStream::default(),
                session_id: "claude-session".to_owned(),
                model: AgentModel::ClaudeOpus,
                resumed: true,
                ready: true,
                turn_active: true,
                awaiting_command: None,
                lifecycle_correlated: false,
                stop_task_serial: 0,
            }),
            stream_ended: false,
            session_recorded: false,
            session_problem_reported: false,
            pending: VecDeque::new(),
            pending_event: None,
            delivery_in_flight: None,
            turn_epoch: 1,
            last_turn_activity_at: None,
            last_protocol_evidence_at: None,
            latest_status_evidence_at: None,
        });
        runtime.merge_indicator_observed = true;
        runtime.merge_indicator = None;
        (temporary, runtime, accounts)
    }

    fn fail_turn(runtime: &mut ChatHostRuntime, detail: &str) -> UsageLimitWait {
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner
            .client
            .handle_message(
                json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
                    "result": detail, "total_cost_usd": 0.0}),
                &mut runtime.core,
                873,
                1,
            )
            .unwrap();
        runtime.core.usage_limit.expect("the refused turn waits")
    }

    #[test]
    fn claude_model_refusal_in_a_mixed_chat_keeps_the_model_and_login() {
        let (_temporary, mut runtime, accounts) = fixture_for(true);
        let model = AgentModel::ClaudeOpus;
        let wait = fail_turn(
            &mut runtime,
            &format!("Model {} is not available for your account.", model.id()),
        );
        assert_eq!(wait.model, model);
        assert_eq!(wait.window, UsageLimitWindowKind::ModelAccess);
        assert_eq!(
            runtime
                .account_capacity(wait, wait.observed_unix_ms)
                .unwrap(),
            Some(true)
        );
        let listed = accounts.read().unwrap();
        assert!(listed.accounts[0].signed_out.is_none());
        assert_eq!(
            listed.select(model, wait.observed_unix_ms).unwrap().id,
            SECOND
        );
    }

    #[test]
    fn claude_accounts_quota_switch_fences_the_old_process() {
        let (_temporary, mut runtime, accounts) = fixture();
        let wait = fail_turn(&mut runtime, "You've hit your weekly limit");
        assert_eq!(wait.window, UsageLimitWindowKind::Weekly);
        let now = wait.observed_unix_ms;
        assert_eq!(runtime.account_capacity(wait, now).unwrap(), Some(true));
        assert!(
            runtime.host.session.runner.as_ref().unwrap().stream_ended,
            "the process on the exhausted account is ended so the next one starts elsewhere"
        );
        let listed = accounts.read().unwrap();
        assert!(listed
            .account(crate::DEFAULT_ACCOUNT)
            .unwrap()
            .failures
            .contains_key(AgentModel::ClaudeOpus.id()));
        assert!(listed.account(SECOND).unwrap().failures.is_empty());
        accounts.note_exhausted(SECOND, wait.model, now).unwrap();
        assert_eq!(
            runtime.account_capacity(wait, now).unwrap(),
            Some(false),
            "with every account out of room the chat waits for one to have room again"
        );
    }

    /// A host switching accounts tears down the exhausted runner before starting the replacement,
    /// looking briefly like a finished chat; the host must stay alive across the swap rather than
    /// exiting and stranding weekly-limited chats.
    #[test]
    fn a_host_moving_a_chat_to_another_account_stays_to_start_it_there() {
        let (_temporary, mut runtime, _accounts) = fixture();
        let wait = fail_turn(&mut runtime, "You've hit your weekly limit");
        assert_eq!(
            runtime
                .account_capacity(wait, wait.observed_unix_ms)
                .unwrap(),
            Some(true)
        );
        assert!(runtime.host.session.runner.as_ref().unwrap().stream_ended);
        // The process on the exhausted account has been reaped, and the
        // next is due at the following check. Every other reason to stay is
        // absent, so only the wait can keep the host.
        runtime.host.session.runner = None;
        assert!(runtime.host.session.terminal_single_agent_host());
        assert_eq!(runtime.host.session.durable_pending_message_count(), 0);
        assert_eq!(runtime.core.background_tasks, 0);
        assert_eq!(runtime.core.live_subordinate_agents, 0);
        assert!(!runtime.provider_queue_recovery_needed);
        assert!(runtime.suspension.gate().is_none());
        assert!(
            !runtime.ready_to_exit().unwrap(),
            "the host left between ending the provider on the exhausted account \
             and starting the next one"
        );

        // A wait nobody continues does not hold it: the merge stage has
        // carried the work on.
        runtime.merge_indicator = Some(ChatMergeIndicator::Queued);
        assert!(!runtime.provider_wait_holds_the_host());
        // A stage not yet heard does, since only hearing it allows the
        // continuation.
        runtime.merge_indicator_observed = false;
        assert!(runtime.provider_wait_holds_the_host());
        runtime.merge_indicator_observed = true;
        runtime.merge_indicator = Some(ChatMergeIndicator::Conflict);
        assert!(runtime.provider_wait_holds_the_host());

        // The wait ending is what frees the host, so this cannot strand one.
        assert!(runtime
            .core
            .end_usage_limit("This chat is trying the provider again.".to_owned()));
        assert!(runtime.ready_to_exit().unwrap());
    }

    /// A broken sign-in on one account is exhaustion for choosing an account:
    /// the chat moves to a healthy one instead of waiting, and waits on its
    /// own login only when none is left.
    #[test]
    fn claude_accounts_hand_a_broken_sign_in_over_to_a_healthy_account() {
        let (_temporary, mut runtime, accounts) = fixture();
        let wait = fail_turn(
            &mut runtime,
            "Failed to refresh OAuth token: another Claude Code process is refreshing it or exited mid-refresh.",
        );
        assert_eq!(wait.window, UsageLimitWindowKind::Credential);
        let now = wait.observed_unix_ms;
        assert_eq!(runtime.account_capacity(wait, now).unwrap(), Some(true));
        assert!(runtime.host.session.runner.as_ref().unwrap().stream_ended);
        let listed = accounts.read().unwrap();
        assert!(listed
            .account(crate::DEFAULT_ACCOUNT)
            .unwrap()
            .signed_out
            .is_some());
        assert_eq!(listed.select(wait.model, now).unwrap().id, SECOND);

        let (_temporary, mut runtime, accounts) = fixture();
        accounts.note_signed_out(SECOND, now_unix_ms()).unwrap();
        let wait = fail_turn(
            &mut runtime,
            "Failed to authenticate: OAuth session expired and could not be refreshed",
        );
        assert_eq!(
            runtime
                .account_capacity(wait, wait.observed_unix_ms)
                .unwrap(),
            None,
            "with no healthy account the chat waits for its own login to work again"
        );
        assert!(!runtime.host.session.runner.as_ref().unwrap().stream_ended);
    }

    #[test]
    fn a_dormant_claude_credential_wait_reads_the_chats_own_account() {
        let (_temporary, mut runtime, _accounts) = fixture();
        let wait = UsageLimitWait {
            model: AgentModel::ClaudeOpus,
            window: UsageLimitWindowKind::Credential,
            observed_unix_ms: now_unix_ms(),
            message_reset_unix_ms: None,
        };
        let running = runtime.credential_wait_account(wait).unwrap();
        assert_eq!(running.selected, crate::DEFAULT_ACCOUNT);
        runtime.host.session.runner = None;
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.host.session.workspace.identity.clone();
        store
            .replace_sidecar(
                &crate::ClaudeSessionContext::path(&store, &identity, wait.model),
                &serde_json::to_vec(&crate::ClaudeSessionBinding {
                    account: SECOND.into(),
                    quota_failure: None,
                })
                .unwrap(),
            )
            .unwrap();
        let dormant = runtime.credential_wait_account(wait).unwrap();
        assert_eq!(dormant.selected, SECOND);
        assert_eq!(dormant.provider, crate::AccountProvider::Claude);
    }

    fn write(runtime: &mut ChatHostRuntime, request_id: &str, text: &str) {
        let response = runtime.answer_ipc(&test_chat_host_wire_request(
            request_id,
            EPOCH,
            NONCE,
            ChatHostWireCommand::Submit {
                text: text.into(),
                agent: None,
            },
        ));
        assert!(response.ok, "{response:?}");
    }

    fn replacement_account(runtime: &ChatHostRuntime, accounts: &crate::AccountsStore) -> String {
        crate::ClaudeSessionContext::prepare_in(
            accounts.clone(),
            runtime.host.session.ownership.store.clone(),
            &runtime.host.session.workspace.identity,
            AgentModel::ClaudeOpus,
            AgentLaunch::Resume(&crate::AgentSession {
                schema: crate::CHAT_SIDECAR_SCHEMA,
                backend: crate::RecordedBackend::Claude,
                id: "claude-session".into(),
            }),
        )
        .unwrap()
        .selected
        .id
    }

    fn process_id(runner: &AgentRunner) -> u32 {
        let AgentClient::Claude(client) = &runner.client else {
            unreachable!("the fixture runs Claude")
        };
        client.process.child.id()
    }

    /// A message written during a usage wait must end the still-running process on the spent
    /// account first and queue the message for the replacement on an account with room.
    #[test]
    fn a_message_written_during_a_usage_wait_is_for_an_account_with_room() {
        let (_temporary, mut runtime, accounts) = fixture();
        fail_turn(&mut runtime, "You've hit your weekly limit");
        assert_eq!(runtime.core.status, ChatStatus::UsageLimited);

        write(
            &mut runtime,
            "61616161-7878-4a4a-9b9b-121212121212",
            "Continue",
        );
        runtime
            .host
            .session
            .dispatch_waiting_message(&mut runtime.core)
            .unwrap();

        let runner = runtime.host.session.runner.as_ref().unwrap();
        assert!(
            runner.stream_ended,
            "the process on the exhausted account was ended before the message could reach it"
        );
        assert!(
            runner.delivery_in_flight.is_none(),
            "nothing was sent to it"
        );
        assert_eq!(
            runtime.host.session.durable_pending_message_count(),
            1,
            "the message waits for the replacement"
        );
        assert_eq!(runtime.core.status, ChatStatus::Connecting);
        assert!(accounts
            .read()
            .unwrap()
            .account(crate::DEFAULT_ACCOUNT)
            .unwrap()
            .failures
            .contains_key(AgentModel::ClaudeOpus.id()));
        assert_eq!(replacement_account(&runtime, &accounts), SECOND);
    }

    #[test]
    fn a_message_written_while_no_account_has_room_goes_to_the_running_provider() {
        let (_temporary, mut runtime, accounts) = fixture();
        accounts
            .note_exhausted(SECOND, AgentModel::ClaudeOpus, now_unix_ms())
            .unwrap();
        fail_turn(&mut runtime, "You've hit your weekly limit");
        write(
            &mut runtime,
            "62626262-7878-4a4a-9b9b-121212121212",
            "Continue",
        );
        runtime
            .host
            .session
            .dispatch_waiting_message(&mut runtime.core)
            .unwrap();
        let runner = runtime.host.session.runner.as_ref().unwrap();
        assert!(!runner.stream_ended);
        assert!(runner.delivery_in_flight.is_some(), "the message was sent");
        assert!(runtime.core.usage_limit.is_none());
    }

    /// Handing the turn of a mixed chat back to the model that waits reuses
    /// that model's process, so it ends the wait exactly as a message does
    /// and must not reach the process on the exhausted account either.
    #[test]
    fn a_handover_back_to_the_waiting_model_is_for_an_account_with_room() {
        let (_temporary, mut runtime, accounts) = fixture_for(true);
        fail_turn(&mut runtime, "You've hit your weekly limit");
        assert_eq!(runtime.core.status, ChatStatus::UsageLimited);
        let executable = runtime
            .host
            .session
            .workspace
            .path
            .join("handover-provider");
        seeddesk_atomic_file::write(
            &executable,
            "#!/bin/sh\nwhile IFS= read -r line; do :; done\n",
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        runtime.executables = AgentExecutables {
            codex: executable.clone(),
            claude: executable.clone(),
            pi: executable.clone(),
            gemini: executable,
            rediscover: false,
        };
        let exhausted = process_id(runtime.host.session.runner.as_ref().unwrap());

        let _ = runtime.answer_ipc(&test_chat_host_wire_request(
            "63636363-7878-4a4a-9b9b-121212121212",
            EPOCH,
            NONCE,
            ChatHostWireCommand::Handover {
                text: "Continue".into(),
                model: AgentModel::ClaudeOpus,
                fed: runtime.core.transcript_messages_total,
            },
        ));

        // Whether the replacement has started yet depends on how soon the
        // ended process was reaped; either way the turn is not the exhausted
        // process's.
        let runner = runtime.host.session.runner.as_ref().unwrap();
        if process_id(runner) == exhausted {
            assert!(runner.stream_ended, "the exhausted process was reused");
            assert!(runner.pending.is_empty(), "the handover went to it");
        }
        assert!(accounts
            .read()
            .unwrap()
            .account(crate::DEFAULT_ACCOUNT)
            .unwrap()
            .failures
            .contains_key(AgentModel::ClaudeOpus.id()));
        assert_eq!(replacement_account(&runtime, &accounts), SECOND);
    }

    /// Claude org-disabled and past-due subscription refusals ban that account for the chat across
    /// models, switch to an account with room, or surface one deduplicated wait notice rather than
    /// failing turns in place repeatedly.
    #[test]
    fn an_account_claude_refuses_hands_the_chat_to_another_account() {
        for (refusal, reason) in [
            (
                "Your organization has disabled Claude subscription access for Claude Code · \
                 Use an Anthropic API key instead, or ask your admin to enable access",
                "its organization has turned off Claude subscription access for Claude Code",
            ),
            (
                "Claude Code can't use your Claude subscription, usually because a payment is \
                 past due · Pay or renew at https://claude.ai/settings/billing (if you just \
                 paid, try again shortly), or use an Anthropic API key instead",
                "its Claude subscription cannot be used right now, usually because a payment \
                 is past due",
            ),
        ] {
            an_account_claude_refuses_hands_the_chat_over(refusal, reason);
        }
    }

    fn an_account_claude_refuses_hands_the_chat_over(refusal: &str, reason: &str) {
        let notices = |runtime: &ChatHostRuntime| {
            runtime
                .core
                .messages
                .iter()
                .filter(|message| message.text.contains(reason))
                .count()
        };
        let (_temporary, mut runtime, accounts) = fixture();
        let wait = fail_turn(&mut runtime, refusal);
        assert_eq!(wait.window, UsageLimitWindowKind::Credential);
        assert_eq!(runtime.core.status, ChatStatus::CredentialLimited);
        let notice = runtime
            .core
            .messages
            .iter()
            .find(|message| {
                message.item_id.as_deref() == Some(crate::usage_limit_notice_item(wait).as_str())
            })
            .expect("the wait has its notice");
        assert!(
            notice.text.starts_with(&format!(
                "Claude refused account first@example.invalid for this chat: {reason}."
            )),
            "{}",
            notice.text
        );
        assert!(
            !notice.text.contains("API key"),
            "the provider's own remedy is not one SeedDesk offers: {}",
            notice.text
        );
        assert!(accounts
            .read()
            .unwrap()
            .account(crate::DEFAULT_ACCOUNT)
            .unwrap()
            .signed_out
            .is_some());
        assert_eq!(
            runtime
                .account_capacity(wait, wait.observed_unix_ms)
                .unwrap(),
            Some(true)
        );
        assert!(runtime.host.session.runner.as_ref().unwrap().stream_ended);
        assert_eq!(replacement_account(&runtime, &accounts), SECOND);

        let (_temporary, mut runtime, accounts) = fixture();
        accounts
            .note_exhausted(SECOND, AgentModel::ClaudeOpus, now_unix_ms())
            .unwrap();
        let wait = fail_turn(&mut runtime, refusal);
        assert_eq!(
            runtime
                .account_capacity(wait, wait.observed_unix_ms)
                .unwrap(),
            None,
            "with no account that has room the chat waits"
        );
        assert!(!runtime.host.session.runner.as_ref().unwrap().stream_ended);
        assert_eq!(runtime.core.status, ChatStatus::CredentialLimited);
        assert_eq!(notices(&runtime), 1);
        let repeated = fail_turn(&mut runtime, refusal);
        assert_eq!(repeated, wait, "the same refusal again keeps the wait");
        assert_eq!(notices(&runtime), 1, "and says nothing new");
    }

    fn review_fixture() -> (TempDir, ChatHostRuntime, crate::AccountsStore) {
        let (temporary, host, chat) = test_hosted_single_chat_for(875, AgentModel::ClaudeOpus);
        let identity = host.session.workspace.identity.clone();
        host.session
            .ownership
            .store
            .write_quarantine_record(
                &identity,
                &crate::store::QuarantineRecord {
                    schema: 1,
                    role: crate::store::QuarantineRole::AdversarialSecurity,
                    source: crate::store::QuarantineSource::ExternalBundle {
                        label: "Bundle".into(),
                    },
                    bundle_id: "fedcba9876543210fedcba9876543210".into(),
                    review_group_id: None,
                    model: AgentModel::ClaudeOpus.spec().key.into(),
                    created_unix_ms: 100,
                },
            )
            .unwrap();
        let accounts = crate::AccountsStore::at(
            crate::AccountProvider::Claude,
            temporary.path().join(".claude"),
        );
        accounts
            .record_reading(
                crate::DEFAULT_ACCOUNT,
                Ok(reading("first@example.invalid", 60)),
            )
            .unwrap();
        let mut second = accounts.read().unwrap().accounts.remove(0);
        second.id = SECOND.into();
        second.label = "second@example.invalid".into();
        second.identity = Some("second".into());
        accounts.register(second).unwrap();
        accounts
            .record_reading(SECOND, Ok(reading("second@example.invalid", 30)))
            .unwrap();
        let selected = accounts
            .read()
            .unwrap()
            .account(crate::DEFAULT_ACCOUNT)
            .cloned()
            .unwrap();
        let context = crate::ClaudeSessionContext::for_test(
            host.session.ownership.store.clone(),
            &identity,
            accounts.clone(),
            selected,
            crate::ClaudeSessionBinding {
                account: crate::DEFAULT_ACCOUNT.into(),
                quota_failure: None,
            },
        );
        host.session
            .ownership
            .store
            .replace_sidecar(
                &crate::ClaudeSessionContext::path(
                    &host.session.ownership.store,
                    &identity,
                    AgentModel::ClaudeOpus,
                ),
                &serde_json::to_vec(&crate::ClaudeSessionBinding {
                    account: crate::DEFAULT_ACCOUNT.into(),
                    quota_failure: None,
                })
                .unwrap(),
            )
            .unwrap();
        let mut runtime = test_chat_host_runtime(host, chat, EPOCH, NONCE, "i-875-review.sock");
        runtime.core.quarantine_review = true;
        runtime.host.session.runner = Some(AgentRunner {
            egress_proxy: None,
            identity: AgentIdentity::of_chat(runtime.core.agent, &identity)
                .unwrap()
                .unwrap(),
            client: AgentClient::Claude(ClaudeClient {
                account: Some(Box::new(context)),
                process: AgentProcess::start(Command::new("/bin/cat"), Backend::Claude).unwrap(),
                stream: ClaudeStream::default(),
                session_id: "claude-session".to_owned(),
                model: AgentModel::ClaudeOpus,
                resumed: true,
                ready: true,
                turn_active: true,
                awaiting_command: None,
                lifecycle_correlated: false,
                stop_task_serial: 0,
            }),
            stream_ended: false,
            session_recorded: false,
            session_problem_reported: false,
            pending: VecDeque::new(),
            pending_event: None,
            delivery_in_flight: None,
            turn_epoch: 1,
            last_turn_activity_at: None,
            last_protocol_evidence_at: None,
            latest_status_evidence_at: None,
        });
        runtime.merge_indicator_observed = true;
        runtime.merge_indicator = None;
        (temporary, runtime, accounts)
    }

    fn deliver_claude_error(runtime: &mut ChatHostRuntime, detail: &str) {
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner
            .client
            .handle_message(
                json!({
                    "type": "result",
                    "subtype": "error_during_execution",
                    "is_error": true,
                    "result": detail,
                    "total_cost_usd": 0.0
                }),
                &mut runtime.core,
                875,
                1,
            )
            .unwrap();
    }

    fn poll_once(runtime: &mut ChatHostRuntime) {
        let mut budget = AgentPollBudget::for_ui_turn();
        runtime
            .host
            .session
            .poll_agent(&mut runtime.core, &mut budget, false)
            .unwrap();
    }

    #[test]
    fn quarantine_review_claude_refusals_stop_without_marking_accounts() {
        let cases = [
            ("You've hit your weekly limit", false, false),
            (
                "Failed to authenticate: OAuth session expired and could not be refreshed",
                true,
                false,
            ),
            (
                "Your organization has disabled Claude subscription access for Claude Code · Use an Anthropic API key instead, or ask your admin to enable access",
                false,
                true,
            ),
            (
                "Claude Code can't use your Claude subscription, usually because a payment is past due · Pay or renew at https://claude.ai/settings/billing",
                false,
                true,
            ),
        ];
        for (detail, expects_login_hint, expects_no_login_command) in cases {
            let (_temporary, mut runtime, accounts) = review_fixture();
            let accounts_path = accounts.observed_paths().into_iter().next().unwrap();
            let before = fs::read(&accounts_path).unwrap();
            deliver_claude_error(&mut runtime, detail);
            poll_once(&mut runtime);
            assert!(runtime.core.usage_limit.is_none(), "{detail}");
            assert_eq!(runtime.core.status, ChatStatus::Ready, "{detail}");
            assert!(
                runtime.host.session.runner.as_ref().unwrap().stream_ended,
                "{detail}"
            );
            let notice = &runtime.core.messages.last().unwrap().text;
            assert!(notice.contains("does not continue by itself"), "{notice}");
            let (outside, fenced) = notice
                .split_once("Claude wrote:\n```")
                .expect("provider text must appear only inside fence");
            assert!(!outside.contains(detail), "{notice}");
            assert!(fenced.contains(detail), "{notice}");
            if expects_login_hint {
                assert!(
                    outside.contains("claude auth login"),
                    "sign-in refusal should name login command: {notice}"
                );
            }
            if expects_no_login_command {
                assert!(
                    outside.contains("Check that account; its own message below says why."),
                    "{notice}"
                );
                assert!(
                    !outside.contains("claude auth login") && !outside.contains("Sign in again"),
                    "org/unpaid refusal must name no login command: {notice}"
                );
            }
            assert_eq!(fs::read(&accounts_path).unwrap(), before, "{detail}");
            assert!(!runtime.poll_usage_limit(), "{detail}");
        }
    }

    #[test]
    fn quarantine_review_claude_model_capacity_still_waits_with_live_process() {
        let (_temporary, mut runtime, _accounts) = review_fixture();
        deliver_claude_error(
            &mut runtime,
            "The model is currently overloaded. Please try again later.",
        );
        poll_once(&mut runtime);
        let wait = runtime
            .core
            .usage_limit
            .expect("ModelCapacity must still open its wait on a review");
        assert!(matches!(
            wait.window,
            UsageLimitWindowKind::ModelCapacity { .. }
        ));
        assert_eq!(runtime.core.status, ChatStatus::CapacityLimited);
        assert!(
            !runtime.host.session.runner.as_ref().unwrap().stream_ended,
            "ModelCapacity must leave the provider running"
        );
    }

    #[test]
    fn quarantine_review_host_leaves_when_queue_empty_and_stays_when_message_waits() {
        let (_temporary, mut runtime, _accounts) = review_fixture();
        deliver_claude_error(&mut runtime, "You've hit your weekly limit");
        poll_once(&mut runtime);
        runtime.host.session.wait_for_terminated_runner().unwrap();
        assert!(runtime.ready_to_exit().unwrap());

        let (_temporary, mut runtime, _accounts) = review_fixture();
        write(
            &mut runtime,
            "72727272-7878-4a4a-9b9b-121212121212",
            "Waiting message",
        );
        deliver_claude_error(&mut runtime, "You've hit your weekly limit");
        poll_once(&mut runtime);
        runtime.host.session.wait_for_terminated_runner().unwrap();
        assert!(runtime.core.usage_limit.is_none());
        assert!(runtime.host.session.review_waits_for_person);
        assert_eq!(runtime.host.session.durable_pending_message_count(), 1);
        assert!(!runtime.ready_to_exit().unwrap());
    }

    #[test]
    fn quarantine_review_waiting_message_holds_recovery_until_person_writes_and_keeps_account() {
        let (_temporary, mut runtime, accounts) = review_fixture();
        accounts
            .note_exhausted(
                crate::DEFAULT_ACCOUNT,
                AgentModel::ClaudeOpus,
                now_unix_ms(),
            )
            .unwrap();
        write(
            &mut runtime,
            "73737373-7878-4a4a-9b9b-121212121212",
            "Earlier waiting message",
        );
        deliver_claude_error(&mut runtime, "You've hit your weekly limit");
        poll_once(&mut runtime);
        assert!(runtime.host.session.runner.as_ref().unwrap().stream_ended);
        assert!(
            !runtime.recover_pending_provider_if_due(),
            "queue recovery must hold until the person writes"
        );
        write(
            &mut runtime,
            "74747474-7878-4a4a-9b9b-121212121212",
            "Continue",
        );
        let queued = runtime
            .host
            .session
            .ownership
            .store
            .read_chat_queued(&runtime.host.session.workspace.identity)
            .unwrap();
        let texts: Vec<&str> = queued
            .iter()
            .map(|record| match record {
                QueuedMessageRecord::User { text, .. } => text.as_str(),
                other => panic!("unexpected queued record: {other:?}"),
            })
            .collect();
        assert_eq!(texts, vec!["Earlier waiting message", "Continue"]);
        assert_eq!(
            replacement_account(&runtime, &accounts),
            crate::DEFAULT_ACCOUNT,
            "the review must stay on its recorded account although the other has room"
        );
        assert!(runtime.recover_pending_provider_if_due());
    }

    #[test]
    fn quarantine_review_in_flight_delivery_defers_termination_and_blocks_writes_to_spent_runner() {
        let (_temporary, mut runtime, _accounts) = review_fixture();
        write(
            &mut runtime,
            "75757575-7878-4a4a-9b9b-121212121212",
            "In-flight message",
        );
        let outbox_id = runtime
            .host
            .session
            .runner
            .as_ref()
            .unwrap()
            .pending
            .front()
            .unwrap()
            .outbox_id()
            .unwrap()
            .to_owned();
        runtime
            .host
            .session
            .runner
            .as_mut()
            .unwrap()
            .delivery_in_flight = Some(crate::host::runtime::messages::PendingDelivery {
            id: 1,
            outbox_id,
            disposition: MessageDisposition::Submit,
            writer_written: false,
            provider_evidence: false,
            problem_reported: false,
        });

        deliver_claude_error(&mut runtime, "You've hit your weekly limit");
        poll_once(&mut runtime);
        assert!(
            !runtime.host.session.runner.as_ref().unwrap().stream_ended,
            "the poll must keep the provider running while a delivery is still settling"
        );

        write(
            &mut runtime,
            "76767676-7878-4a4a-9b9b-121212121212",
            "Written while settling",
        );
        assert!(
            !runtime
                .host
                .session
                .dispatch_waiting_message(&mut runtime.core)
                .unwrap(),
            "a message written after failure must never go to the spent provider"
        );
        assert!(!runtime.host.session.runner.as_ref().unwrap().stream_ended);

        {
            let delivery = runtime
                .host
                .session
                .runner
                .as_mut()
                .unwrap()
                .delivery_in_flight
                .as_mut()
                .unwrap();
            delivery.writer_written = true;
            delivery.provider_evidence = true;
        }
        poll_once(&mut runtime);
        let runner = runtime.host.session.runner.as_ref().unwrap();
        assert!(runner.delivery_in_flight.is_none());
        assert!(
            runner.stream_ended,
            "settling the delivery must end the spent provider"
        );
        assert!(
            !runtime.host.session.review_waits_for_person,
            "the person's message written meanwhile already authorized recovery"
        );
        assert!(runtime.recover_pending_provider_if_due());
    }

    #[test]
    fn quarantine_review_process_death_with_waiting_message_stops_and_waits_for_person() {
        let (_temporary, mut runtime, _accounts) = review_fixture();
        write(
            &mut runtime,
            "77777777-7878-4a4a-9b9b-121212121212",
            "Waiting when process dies",
        );
        runtime.host.session.runner.as_mut().unwrap().pending_event =
            Some(crate::QueuedAgentEvent::for_test(AgentEvent::Ended));
        poll_once(&mut runtime);
        assert!(matches!(runtime.core.status, ChatStatus::Failed(_)));
        assert!(runtime.host.session.runner.as_ref().unwrap().stream_ended);
        let stopped_count = runtime
            .core
            .messages
            .iter()
            .filter(|m| {
                m.text
                    .contains(crate::conversation::REVIEW_STOPPED_SENTENCE)
            })
            .count();
        assert_eq!(stopped_count, 1);
        assert!(
            !runtime.recover_pending_provider_if_due(),
            "queue recovery must stay false after process death until the person writes"
        );
        write(
            &mut runtime,
            "78787878-7878-4a4a-9b9b-121212121212",
            "Continue after death",
        );
        assert!(runtime.recover_pending_provider_if_due());
    }

    #[test]
    fn quarantine_review_dormant_submit_and_failed_recovery_respect_recorded_account() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, mut runtime, _fixture_accounts) = review_fixture();
        // Under cfg(test), AccountsStore::discover points at a per-process test
        // directory; seal_test!() isolates this process so populating it exercises
        // the real ClaudeSessionContext::prepare path inside AgentRunner::start.
        let accounts = crate::AccountsStore::discover(crate::AccountProvider::Claude).unwrap();
        let claude_dir = accounts.default_home.clone();
        struct CleanupAccounts(PathBuf);
        impl Drop for CleanupAccounts {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = CleanupAccounts(claude_dir.clone());
        fs::create_dir_all(&claude_dir).unwrap();
        accounts
            .record_reading(
                crate::DEFAULT_ACCOUNT,
                Ok(reading("first@example.invalid", 40)),
            )
            .unwrap();
        let mut second = accounts.read().unwrap().accounts.remove(0);
        second.id = SECOND.into();
        second.label = "second@example.invalid".into();
        second.identity = Some("second".into());
        accounts.register(second).unwrap();
        accounts
            .record_reading(SECOND, Ok(reading("second@example.invalid", 60)))
            .unwrap();

        let identity = runtime.host.session.workspace.identity.clone();
        let store = runtime.host.session.ownership.store.clone();
        store
            .write_agent_session(
                &identity,
                &crate::AgentSession {
                    schema: crate::CHAT_SIDECAR_SCHEMA,
                    backend: crate::RecordedBackend::Claude,
                    id: "claude-session".into(),
                },
            )
            .unwrap();
        accounts
            .note_exhausted(
                crate::DEFAULT_ACCOUNT,
                AgentModel::ClaudeOpus,
                now_unix_ms(),
            )
            .unwrap();

        let fresh_creds = json!({
            "claudeAiOauth": {
                "accessToken": "test-access-token",
                "refreshToken": "test-refresh-token",
                "expiresAt": now_unix_ms().saturating_add(3_600_000)
            }
        });
        seeddesk_atomic_file::write(
            claude_dir.join(".credentials.json"),
            serde_json::to_vec(&fresh_creds).unwrap(),
        )
        .unwrap();

        let storage_root = crate::store::quarantine_storage_directory(
            &runtime.host.session.workspace.canonical_root,
        )
        .unwrap();
        let cell_dir = crate::store::quarantine_cell_directory(&storage_root, &identity).unwrap();
        fs::create_dir_all(&cell_dir).unwrap();
        fs::set_permissions(&cell_dir, fs::Permissions::from_mode(0o700)).unwrap();
        let fake_claude = cell_dir.join("fake-claude");
        seeddesk_atomic_file::write(
            &fake_claude,
            "#!/bin/sh\nwhile IFS= read -r line; do :; done\n",
        )
        .unwrap();
        fs::set_permissions(&fake_claude, fs::Permissions::from_mode(0o755)).unwrap();
        runtime.executables = AgentExecutables {
            codex: fake_claude.clone(),
            claude: fake_claude.clone(),
            pi: fake_claude.clone(),
            gemini: fake_claude,
            rediscover: false,
        };

        runtime.host.session.runner = None;
        runtime.host.session.retains_dormant_build = true;
        runtime.core.status = ChatStatus::Ready;
        accounts.toggle(crate::DEFAULT_ACCOUNT).unwrap();

        let refused = runtime.answer_ipc(&test_chat_host_wire_request(
            "79797979-7878-4a4a-9b9b-121212121212",
            EPOCH,
            NONCE,
            ChatHostWireCommand::Submit {
                text: "Should be refused".into(),
                agent: None,
            },
        ));
        assert!(!refused.ok, "{refused:?}");
        assert!(!refused.retryable, "{refused:?}");
        let detail = refused.error.as_deref().unwrap_or("");
        assert!(detail.contains("turned off in Settings"), "{detail}");
        assert!(
            !detail.contains("resume dormant hosted agent"),
            "refusal must not be wrapped with dormant-resume prefix: {detail}"
        );
        assert!(store.read_chat_queued(&identity).unwrap().is_empty());

        accounts.toggle(crate::DEFAULT_ACCOUNT).unwrap();
        runtime.core.review_turn_failed = true;
        let accepted = runtime.answer_ipc(&test_chat_host_wire_request(
            "7a7a7a7a-7878-4a4a-9b9b-121212121212",
            EPOCH,
            NONCE,
            ChatHostWireCommand::Submit {
                text: "Start on pinned account".into(),
                agent: None,
            },
        ));
        assert!(accepted.ok, "{accepted:?}");
        assert!(
            !runtime.core.review_turn_failed,
            "starting a new runner must clear any stale review_turn_failed flag"
        );
        let started_account = match &runtime.host.session.runner.as_ref().unwrap().client {
            AgentClient::Claude(client) => client.account.as_ref().unwrap().selected.id.clone(),
            _ => unreachable!("expected Claude runner"),
        };
        assert_eq!(started_account, crate::DEFAULT_ACCOUNT);

        runtime
            .host
            .session
            .runner
            .as_mut()
            .unwrap()
            .terminate(&mut runtime.core);
        runtime.host.session.wait_for_terminated_runner().unwrap();
        accounts.toggle(crate::DEFAULT_ACCOUNT).unwrap();
        write(
            &mut runtime,
            "7b7b7b7b-7878-4a4a-9b9b-121212121212",
            "Retry recovery",
        );

        assert!(runtime.recover_pending_provider_if_due());
        assert!(runtime.host.session.review_waits_for_person);
        let count_turned_off = |runtime: &ChatHostRuntime| {
            runtime
                .core
                .messages
                .iter()
                .filter(|m| {
                    m.text
                        .contains("this review's agent could not start. Write to it to try again:")
                        && m.text.contains("turned off in Settings")
                })
                .count()
        };
        assert_eq!(count_turned_off(&runtime), 1);
        runtime.provider_recovery_retry.reset();
        assert!(
            !runtime.recover_pending_provider_if_due(),
            "a failed review start must hold on review_waits_for_person even when retry backoff is ready"
        );
        assert_eq!(count_turned_off(&runtime), 1);
    }

    #[test]
    fn quarantine_review_stale_turn_failed_flag_does_not_end_new_runner() {
        let (_temporary, mut runtime, _accounts) = review_fixture();
        write(
            &mut runtime,
            "7c7c7c7c-7878-4a4a-9b9b-121212121212",
            "Waiting across stopped drain",
        );
        let refusal = json!({
            "type": "result",
            "subtype": "error_during_execution",
            "is_error": true,
            "result": "You've hit your weekly limit",
            "total_cost_usd": 0.0
        });
        runtime.host.session.runner.as_mut().unwrap().pending_event =
            Some(crate::QueuedAgentEvent::for_test(AgentEvent::Message {
                bytes: serde_json::to_vec(&refusal).unwrap(),
                observed_at: seeddesk_core::clock::behaviour(),
            }));
        let _ = runtime
            .host
            .session
            .stop_and_drain_output(&mut runtime.core)
            .unwrap();
        assert!(
            !runtime.core.review_turn_failed,
            "draining a stopped runner must consume review_turn_failed"
        );
        assert!(runtime.host.session.review_provider_spent);
        assert!(runtime.host.session.review_waits_for_person);
        runtime
            .host
            .session
            .runner
            .as_mut()
            .unwrap()
            .terminate(&mut runtime.core);
        runtime.host.session.wait_for_terminated_runner().unwrap();
        assert!(
            !runtime.recover_pending_provider_if_due(),
            "a failed review turn decoded during drain must stop automatic recovery until the person writes"
        );
        write(
            &mut runtime,
            "7d7d7d7d-7878-4a4a-9b9b-121212121212",
            "Continue after drained failure",
        );
        assert!(!runtime.host.session.review_waits_for_person);
        assert!(runtime.recover_pending_provider_if_due());

        let (_temporary, mut runtime, _accounts) = review_fixture();
        write(
            &mut runtime,
            "7e7e7e7e-7878-4a4a-9b9b-121212121212",
            "Waiting across failed tail",
        );
        runtime.host.session.runner.as_mut().unwrap().pending_event =
            Some(crate::QueuedAgentEvent::for_test(AgentEvent::Message {
                bytes: serde_json::to_vec(
                    &json!({"type": "system", "subtype": "compact_boundary"}),
                )
                .unwrap(),
                observed_at: seeddesk_core::clock::behaviour(),
            }));
        let _ = runtime
            .host
            .session
            .stop_and_drain_output(&mut runtime.core)
            .unwrap();
        assert!(matches!(runtime.core.status, ChatStatus::Failed(_)));
        assert!(runtime.host.session.review_provider_spent);
        assert!(runtime.host.session.review_waits_for_person);
        let stopped_count = runtime
            .core
            .messages
            .iter()
            .filter(|m| {
                m.text
                    .contains(crate::conversation::REVIEW_STOPPED_SENTENCE)
            })
            .count();
        assert_eq!(stopped_count, 1);
        runtime
            .host
            .session
            .runner
            .as_mut()
            .unwrap()
            .terminate(&mut runtime.core);
        runtime.host.session.wait_for_terminated_runner().unwrap();
        assert!(!runtime.recover_pending_provider_if_due());

        let (_temporary, host, chat) = test_hosted_single_chat_for(877, AgentModel::ClaudeOpus);
        let mut runtime = test_chat_host_runtime(host, chat, EPOCH, NONCE, "i-877-stale-flag.sock");
        runtime.core.quarantine_review = true;
        runtime.core.review_turn_failed = true;
        let executable = runtime
            .host
            .session
            .workspace
            .path
            .join("fresh-review-claude");
        seeddesk_atomic_file::write(
            &executable,
            "#!/bin/sh\nwhile IFS= read -r line; do :; done\n",
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let executables = AgentExecutables {
            codex: executable.clone(),
            claude: executable.clone(),
            pi: executable.clone(),
            gemini: executable,
            rediscover: false,
        };
        let identity = runtime.host.session.workspace.identity.clone();
        let provider = AgentIdentity::of_chat(runtime.core.agent, &identity)
            .unwrap()
            .unwrap();
        runtime
            .host
            .session
            .run_agent_for(
                &mut runtime.core,
                provider,
                &executables,
                AgentLaunch::Start,
            )
            .unwrap();
        assert!(!runtime.core.review_turn_failed);
        poll_once(&mut runtime);
        assert!(!runtime.host.session.review_provider_spent);
        assert!(!runtime.host.session.review_waits_for_person);
        assert!(
            !runtime.host.session.runner.as_ref().unwrap().stream_ended,
            "first poll of a newly started runner must not end it for a stale failure flag"
        );
        runtime
            .host
            .session
            .runner
            .as_mut()
            .unwrap()
            .terminate(&mut runtime.core);
        runtime.host.session.wait_for_terminated_runner().unwrap();
    }
}

#[cfg(test)]
mod gemini_account_tests {
    use super::{ended_before_ready, WAITING_FOR_PROVIDER};
    use crate::tests_prelude::*;

    const SECOND: &str = "99999999999999999999999999999999";
    const EPOCH: &str = "44444444-5555-4666-8777-888888888888";
    const NONCE: &str = "11223344556677889900aabbccddeeff";

    fn reading(label: &str, weekly_used: u32, session_used: u32) -> crate::AccountReading {
        crate::AccountReading {
            probe_unix_ms: now_unix_ms(),
            label: label.into(),
            identity: Some(label.into()),
            windows: vec![
                seeddesk_workflow::provider_usage::UsageWindow {
                    label: "session".into(),
                    scope: None,
                    used_percent: session_used,
                    resets_at_unix_ms: None,
                },
                seeddesk_workflow::provider_usage::UsageWindow {
                    label: "weekly".into(),
                    scope: None,
                    used_percent: weekly_used,
                    resets_at_unix_ms: None,
                },
            ],
            limit_resets_available: None,
            credits_balance: None,
            codex_capacity: None,
            model_access: None,
        }
    }

    fn fixture() -> (TempDir, ChatHostRuntime, crate::AccountsStore) {
        let (temporary, host, chat) = test_hosted_single_chat_for(874, AgentModel::GeminiNeon);
        let accounts = crate::AccountsStore::at(
            crate::AccountProvider::Gemini,
            temporary.path().join(".gemini"),
        );
        accounts
            .record_reading(
                crate::DEFAULT_ACCOUNT,
                Ok(reading("first@example.invalid", 40, 20)),
            )
            .unwrap();
        let mut second = accounts.read().unwrap().accounts.remove(0);
        second.id = SECOND.into();
        second.label = "second@example.invalid".into();
        second.identity = Some("second".into());
        accounts.register(second).unwrap();
        accounts
            .record_reading(SECOND, Ok(reading("second@example.invalid", 50, 10)))
            .unwrap();
        let selected = accounts
            .read()
            .unwrap()
            .account(crate::DEFAULT_ACCOUNT)
            .cloned()
            .unwrap();
        let identity = host.session.workspace.identity.clone();
        let context = crate::GeminiSessionContext::for_test(
            host.session.ownership.store.clone(),
            identity.clone(),
            accounts.clone(),
            selected,
            crate::GeminiSessionBinding {
                account: crate::DEFAULT_ACCOUNT.into(),
                session: "gem-session-1".into(),
                ..Default::default()
            },
        );
        let mut client = GeminiClient::for_park_yield_test(
            host.session.workspace.directory.clone(),
            "gem-session-1",
            temporary.path().join("park"),
        );
        client.account = Some(Box::new(context));
        let mut runtime = test_chat_host_runtime(host, chat, EPOCH, NONCE, "i-874-account.sock");
        runtime.host.session.runner = Some(AgentRunner {
            egress_proxy: None,
            identity: AgentIdentity::of_chat(runtime.core.agent, &identity)
                .unwrap()
                .unwrap(),
            client: AgentClient::Gemini(client),
            stream_ended: false,
            session_recorded: false,
            session_problem_reported: false,
            pending: VecDeque::new(),
            pending_event: None,
            delivery_in_flight: None,
            turn_epoch: 1,
            last_turn_activity_at: None,
            last_protocol_evidence_at: None,
            latest_status_evidence_at: None,
        });
        runtime.merge_indicator_observed = true;
        runtime.merge_indicator = None;
        (temporary, runtime, accounts)
    }

    fn emit_quota_banner_turn(runtime: &mut ChatHostRuntime, banner: &str) -> UsageLimitWait {
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner.client.submit("Continue", 1).unwrap();
        let prompt_id = crate::GEMINI_FIRST_DYNAMIC_REQUEST_ID;
        runner
            .client
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "gem-session-1",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": banner}
                        }
                    }
                }),
                &mut runtime.core,
                874,
                1,
            )
            .unwrap();
        runner
            .client
            .handle_message(
                json!({"jsonrpc": "2.0", "id": prompt_id, "result": {"stopReason": "end_turn"}}),
                &mut runtime.core,
                874,
                1,
            )
            .unwrap();
        runtime
            .core
            .usage_limit
            .expect("the quota banner must open a UsageLimitWait")
    }

    #[test]
    fn gemini_model_refusal_from_the_provider_changes_accounts() {
        let (_temporary, mut runtime, accounts) = fixture();
        let model = AgentModel::GeminiNeon;
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner.client.submit("Continue", 1).unwrap();
        runner.client.handle_message(json!({
            "jsonrpc":"2.0", "id":crate::GEMINI_FIRST_DYNAMIC_REQUEST_ID,
            "error":{"code":-32000, "message":format!("Your account does not have access to model {}.", model.id())}
        }), &mut runtime.core, 874, 1).unwrap();
        let wait = runtime.core.usage_limit.unwrap();
        assert_eq!(wait.window, UsageLimitWindowKind::ModelAccess);
        assert_eq!(
            runtime
                .account_capacity(wait, wait.observed_unix_ms)
                .unwrap(),
            Some(true)
        );
        let listed = accounts.read().unwrap();
        assert_eq!(
            listed.select(model, wait.observed_unix_ms).unwrap().id,
            SECOND
        );
        assert!(listed.accounts[0].failures.is_empty());
    }

    #[test]
    fn gemini_quota_banner_hands_over_or_honors_reset_clock_when_all_accounts_spent() {
        let (_temporary, mut runtime, accounts) = fixture();
        let wait = emit_quota_banner_turn(
            &mut runtime,
            "\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 58m25s.\n",
        );
        assert_eq!(runtime.core.status, ChatStatus::UsageLimited);
        assert_eq!(wait.window, UsageLimitWindowKind::Account);
        let reset = wait
            .message_reset_unix_ms
            .expect("relative reset duration must be recorded");
        assert_eq!(reset, wait.observed_unix_ms + (58 * 60 + 25) * 1_000);

        assert_eq!(
            runtime
                .account_capacity(wait, wait.observed_unix_ms)
                .unwrap(),
            Some(true)
        );
        assert!(runtime.host.session.runner.as_ref().unwrap().stream_ended);
        assert!(accounts
            .read()
            .unwrap()
            .account(crate::DEFAULT_ACCOUNT)
            .unwrap()
            .failures
            .contains_key(AgentModel::GeminiNeon.id()));

        let (_temporary, mut runtime, accounts) = fixture();
        let wait = emit_quota_banner_turn(
            &mut runtime,
            "\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 58m25s.\n",
        );
        let reset = wait.message_reset_unix_ms.unwrap();
        accounts
            .note_exhausted(SECOND, wait.model, wait.observed_unix_ms)
            .unwrap();
        assert_eq!(
            runtime.account_capacity(wait, reset - 1).unwrap(),
            Some(false)
        );
        assert!(!runtime.host.session.runner.as_ref().unwrap().stream_ended);
        assert_eq!(runtime.account_capacity(wait, reset).unwrap(), Some(true));
        assert!(
            !runtime.host.session.runner.as_ref().unwrap().stream_ended,
            "resuming on the chat's own account at its stated reset keeps the live process"
        );

        let mut post_reset = reading("first@example.invalid", 100, 0);
        post_reset.probe_unix_ms = reset;
        accounts
            .record_reading(crate::DEFAULT_ACCOUNT, Ok(post_reset))
            .unwrap();
        assert_eq!(
            runtime.account_capacity(wait, reset + 1).unwrap(),
            Some(false)
        );
    }

    #[test]
    fn gemini_transient_network_banner_retries_on_same_account_with_continuation_prompt() {
        let (_temporary, mut runtime, accounts) = fixture();
        let wait = emit_quota_banner_turn(
            &mut runtime,
            "\n⚠ There was a network issue connecting to the server, please try again.\n",
        );
        assert_eq!(runtime.core.status, ChatStatus::TransientError);
        assert_eq!(
            wait.window,
            UsageLimitWindowKind::TransientError { attempts: 1 }
        );
        assert_eq!(wait.message_reset_unix_ms, None);

        assert_eq!(
            runtime
                .account_capacity(wait, wait.observed_unix_ms)
                .unwrap(),
            None
        );
        assert!(!runtime.host.session.runner.as_ref().unwrap().stream_ended);
        assert!(accounts
            .read()
            .unwrap()
            .account(crate::DEFAULT_ACCOUNT)
            .unwrap()
            .failures
            .is_empty());

        runtime.next_usage_limit_check = seeddesk_core::clock::behaviour();
        runtime.poll_usage_limit();
        assert_eq!(runtime.core.usage_limit, Some(wait));
        assert_eq!(runtime.core.status, ChatStatus::TransientError);
        assert_eq!(runtime.host.session.durable_pending_message_count(), 0);

        runtime.core.usage_limit = Some(UsageLimitWait {
            observed_unix_ms: wait
                .observed_unix_ms
                .saturating_sub(crate::MODEL_CAPACITY_RETRY_STEP.as_millis() as u64 + 1),
            ..wait
        });
        runtime.next_usage_limit_check = seeddesk_core::clock::behaviour();
        assert!(runtime.poll_usage_limit());
        assert_eq!(runtime.core.usage_limit, None);
        assert!(runtime
            .host
            .session
            .runner
            .as_ref()
            .is_some_and(|runner| !runner.stream_ended && runner.client.turn_active()));
        assert!(runtime
            .core
            .messages
            .iter()
            .any(|message| message.text == crate::TRANSIENT_ERROR_CONTINUATION));
        assert!(runtime.core.messages.iter().any(|message| message
            .text
            .contains("This chat is trying the provider again.")));
    }

    /// A provider whose sign-in was refused before it opened its session, in a chat whose only
    /// account is that one.
    fn refuse_session_setup(runtime: &mut ChatHostRuntime, accounts: &crate::AccountsStore) {
        accounts.toggle(SECOND).unwrap();
        let mut client = GeminiClient::for_session_reopen_test(
            runtime.host.session.workspace.directory.clone(),
            "gem-session-1",
        );
        let runner = runtime.host.session.runner.as_mut().unwrap();
        let AgentClient::Gemini(ready) = &mut runner.client else {
            unreachable!("the fixture runs Gemini");
        };
        client.account = ready.account.take();
        runner.client.stop();
        runner.client.wait_stopped().unwrap();
        runner.client = AgentClient::Gemini(client);
        runner.pending_event = Some(crate::QueuedAgentEvent::for_test(AgentEvent::Message {
            bytes: serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "id": crate::GEMINI_SESSION_REQUEST_ID,
                "error": {"code": -32000, "message": "UNAUTHENTICATED: invalid_grant"}
            }))
            .unwrap(),
            observed_at: seeddesk_core::clock::behaviour(),
        }));
        poll_once(runtime);
        assert_eq!(
            runtime.core.usage_limit.unwrap().window,
            UsageLimitWindowKind::Credential
        );
        assert_eq!(runtime.core.status, ChatStatus::CredentialLimited);
    }

    fn assert_replaced_and_end(runtime: &mut ChatHostRuntime) {
        let runner = runtime.host.session.runner.as_mut().unwrap();
        assert!(
            !runner.stream_ended && !runner.termination_started(),
            "a fresh provider takes the refused one's place"
        );
        runner.terminate(&mut runtime.core);
        runtime.host.session.wait_for_terminated_runner().unwrap();
    }

    fn check_usage_limit(runtime: &mut ChatHostRuntime) {
        runtime.next_usage_limit_check = seeddesk_core::clock::behaviour();
        runtime.poll_usage_limit();
    }

    fn sign_in_again(
        clock: &seeddesk_core::clock::harness::HarnessClock,
        accounts: &crate::AccountsStore,
    ) {
        clock.advance(Duration::from_secs(5));
        accounts
            .record_reading(
                crate::DEFAULT_ACCOUNT,
                Ok(reading("first@example.invalid", 40, 20)),
            )
            .unwrap();
    }

    fn decision(runtime: &ChatHostRuntime) -> &'static str {
        runtime.usage_resume_diagnostic.unwrap().1
    }

    /// The refused process is never asked for a session again, so the chat continues only if the
    /// host replaces it once the sign-in works.
    #[test]
    fn gemini_sign_in_refused_at_session_setup_is_replaced_once_it_works() {
        seeddesk_test_seal::seal_test!();
        let clock_directory = tempfile::tempdir().unwrap();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(clock_directory.path());
        let (_temporary, mut runtime, accounts) = fixture();
        refuse_session_setup(&mut runtime, &accounts);
        check_usage_limit(&mut runtime);
        assert_eq!(decision(&runtime), "out_of_usage");
        runtime.provider_queue_recovery_needed = true;
        for stream_ended in [true, false] {
            let runner = runtime.host.session.runner.as_mut().unwrap();
            assert!(ended_before_ready(runner));
            runner.stream_ended = stream_ended;
            assert!(
                !runtime.recover_pending_provider_if_due(),
                "nothing restarts it while its sign-in is still refused"
            );
        }

        sign_in_again(clock, &accounts);
        runtime.host.session.wait_for_terminated_runner().unwrap();
        check_usage_limit(&mut runtime);
        assert_eq!(decision(&runtime), WAITING_FOR_PROVIDER);
        assert_replaced_and_end(&mut runtime);
    }

    #[test]
    fn a_message_written_after_a_refused_session_setup_replaces_the_provider() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, mut runtime, accounts) = fixture();
        refuse_session_setup(&mut runtime, &accounts);
        let reply = runtime.host.apply(
            &mut runtime.core,
            HostCommandRequest {
                personal_takeover: None,
                request_id: "83838383-7878-4a4a-9b9b-121212121212".into(),
                deadline_unix_ms: u64::MAX,
                durable_item: None,
                command: HostCommand::Submit {
                    text: "I signed in again".into(),
                },
            },
        );
        assert!(matches!(reply, HostCommandReply::Applied(ref outcome) if outcome.accepted()));
        assert!(runtime.core.usage_limit.is_none());
        runtime.host.session.wait_for_terminated_runner().unwrap();
        assert!(
            runtime.recover_pending_provider_if_due(),
            "the message needs a provider that can take it"
        );
        assert_eq!(runtime.host.session.durable_pending_message_count(), 1);
        assert_replaced_and_end(&mut runtime);
    }

    /// Alive but never ready when its capacity returns: it is ended and replaced. The replacement
    /// this wait started is left to finish starting.
    #[test]
    fn a_live_provider_that_never_became_ready_is_replaced_when_capacity_returns() {
        let (_temporary, mut runtime, _accounts) = fixture();
        let unready = |runtime: &mut ChatHostRuntime| {
            let client = GeminiClient::for_session_reopen_test(
                runtime.host.session.workspace.directory.clone(),
                "gem-session-1",
            );
            let runner = runtime.host.session.runner.as_mut().unwrap();
            runner.client.stop();
            runner.client.wait_stopped().unwrap();
            runner.client = AgentClient::Gemini(client);
            runner.stream_ended = false;
        };
        let wait = UsageLimitWait {
            model: AgentModel::GeminiNeon,
            window: UsageLimitWindowKind::Credential,
            observed_unix_ms: now_unix_ms(),
            message_reset_unix_ms: None,
        };
        unready(&mut runtime);
        runtime.usage_resume_diagnostic = Some((wait, "out_of_usage", true));
        assert!(runtime.ensure_usage_limit_agent_started(wait).unwrap());
        let runner = runtime.host.session.runner.as_ref().unwrap();
        assert!(runner.stream_ended && runner.termination_started());

        unready(&mut runtime);
        runtime.observe_usage_resume_decision(WAITING_FOR_PROVIDER);
        assert!(!runtime.ensure_usage_limit_agent_started(wait).unwrap());
        let runner = runtime.host.session.runner.as_ref().unwrap();
        assert!(!runner.stream_ended && !runner.termination_started());
    }

    fn review_fixture() -> (TempDir, ChatHostRuntime, crate::AccountsStore) {
        let (temporary, host, chat) = test_hosted_single_chat_for(876, AgentModel::GeminiNeon);
        let identity = host.session.workspace.identity.clone();
        host.session
            .ownership
            .store
            .write_quarantine_record(
                &identity,
                &crate::store::QuarantineRecord {
                    schema: 1,
                    role: crate::store::QuarantineRole::AdversarialSecurity,
                    source: crate::store::QuarantineSource::ExternalBundle {
                        label: "Bundle".into(),
                    },
                    bundle_id: "fedcba9876543210fedcba9876543210".into(),
                    review_group_id: None,
                    model: AgentModel::GeminiNeon.spec().key.into(),
                    created_unix_ms: 100,
                },
            )
            .unwrap();
        let accounts = crate::AccountsStore::at(
            crate::AccountProvider::Gemini,
            temporary.path().join(".gemini"),
        );
        accounts
            .record_reading(
                crate::DEFAULT_ACCOUNT,
                Ok(reading("first@example.invalid", 40, 20)),
            )
            .unwrap();
        let mut second = accounts.read().unwrap().accounts.remove(0);
        second.id = SECOND.into();
        second.label = "second@example.invalid".into();
        second.identity = Some("second".into());
        accounts.register(second).unwrap();
        accounts
            .record_reading(SECOND, Ok(reading("second@example.invalid", 50, 10)))
            .unwrap();
        let selected = accounts
            .read()
            .unwrap()
            .account(crate::DEFAULT_ACCOUNT)
            .cloned()
            .unwrap();
        let context = crate::GeminiSessionContext::for_test(
            host.session.ownership.store.clone(),
            identity.clone(),
            accounts.clone(),
            selected,
            crate::GeminiSessionBinding {
                account: crate::DEFAULT_ACCOUNT.into(),
                session: "gem-session-1".into(),
                ..Default::default()
            },
        );
        let mut client = GeminiClient::for_park_yield_test(
            host.session.workspace.directory.clone(),
            "gem-session-1",
            temporary.path().join("park"),
        );
        client.account = Some(Box::new(context));
        let mut runtime =
            test_chat_host_runtime(host, chat, EPOCH, NONCE, "i-876-review-account.sock");
        runtime.core.quarantine_review = true;
        runtime.host.session.runner = Some(AgentRunner {
            egress_proxy: None,
            identity: AgentIdentity::of_chat(runtime.core.agent, &identity)
                .unwrap()
                .unwrap(),
            client: AgentClient::Gemini(client),
            stream_ended: false,
            session_recorded: false,
            session_problem_reported: false,
            pending: VecDeque::new(),
            pending_event: None,
            delivery_in_flight: None,
            turn_epoch: 1,
            last_turn_activity_at: None,
            last_protocol_evidence_at: None,
            latest_status_evidence_at: None,
        });
        runtime.merge_indicator_observed = true;
        runtime.merge_indicator = None;
        (temporary, runtime, accounts)
    }

    fn poll_once(runtime: &mut ChatHostRuntime) {
        let mut budget = AgentPollBudget::for_ui_turn();
        runtime
            .host
            .session
            .poll_agent(&mut runtime.core, &mut budget, false)
            .unwrap();
    }

    #[test]
    fn quarantine_review_gemini_refusals_stop_without_marking_accounts() {
        let (_temporary, mut runtime, accounts) = review_fixture();
        let accounts_path = accounts.observed_paths().into_iter().next().unwrap();
        let before = fs::read(&accounts_path).unwrap();
        let banner = "\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 58m25s.\n";
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner.client.submit("Continue", 1).unwrap();
        let prompt_id = crate::GEMINI_FIRST_DYNAMIC_REQUEST_ID;
        runner
            .client
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "gem-session-1",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": banner}
                        }
                    }
                }),
                &mut runtime.core,
                876,
                1,
            )
            .unwrap();
        runner
            .client
            .handle_message(
                json!({"jsonrpc": "2.0", "id": prompt_id, "result": {"stopReason": "end_turn"}}),
                &mut runtime.core,
                876,
                1,
            )
            .unwrap();
        poll_once(&mut runtime);
        assert!(runtime.core.usage_limit.is_none());
        assert_eq!(runtime.core.status, ChatStatus::Ready);
        assert!(runtime.host.session.runner.as_ref().unwrap().stream_ended);
        let notice = &runtime.core.messages.last().unwrap().text;
        assert!(notice.contains("does not continue by itself"), "{notice}");
        let (outside, fenced) = notice
            .split_once("Gemini wrote:\n```")
            .expect("provider text must be fenced");
        assert!(!outside.contains("Individual quota reached"), "{notice}");
        assert!(fenced.contains("Individual quota reached"), "{notice}");
        assert_eq!(fs::read(&accounts_path).unwrap(), before);
        assert!(!runtime.poll_usage_limit());

        let (_temporary, mut runtime, accounts) = review_fixture();
        let accounts_path = accounts.observed_paths().into_iter().next().unwrap();
        let before = fs::read(&accounts_path).unwrap();
        let detail = "UNAUTHENTICATED: invalid_grant";
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner.client.submit("Continue", 1).unwrap();
        runner
            .client
            .handle_message(
                json!({"jsonrpc": "2.0", "id": prompt_id, "error": {"code": -32000, "message": detail}}),
                &mut runtime.core,
                876,
                1,
            )
            .unwrap();
        poll_once(&mut runtime);
        assert!(runtime.core.usage_limit.is_none());
        assert_eq!(runtime.core.status, ChatStatus::Ready);
        assert!(runtime.host.session.runner.as_ref().unwrap().stream_ended);
        let notice = &runtime.core.messages.last().unwrap().text;
        assert!(notice.contains("does not continue by itself"), "{notice}");
        let (outside, fenced) = notice
            .split_once("Gemini wrote:\n```")
            .expect("provider text must be fenced");
        assert!(!outside.contains(detail), "{notice}");
        assert!(fenced.contains(detail), "{notice}");
        assert_eq!(fs::read(&accounts_path).unwrap(), before);
        assert!(!runtime.poll_usage_limit());
    }

    #[test]
    fn quarantine_review_gemini_session_reopen_error_stops_and_waits_for_person() {
        let (_temporary, mut runtime, accounts) = review_fixture();
        let identity = runtime.host.session.workspace.identity.clone();
        let selected = accounts
            .read()
            .unwrap()
            .account(crate::DEFAULT_ACCOUNT)
            .cloned()
            .unwrap();
        let context = crate::GeminiSessionContext::for_test(
            runtime.host.session.ownership.store.clone(),
            identity,
            accounts,
            selected,
            crate::GeminiSessionBinding {
                account: crate::DEFAULT_ACCOUNT.into(),
                session: "gem-session-1".into(),
                ..Default::default()
            },
        );
        let mut client = GeminiClient::for_session_reopen_test(
            runtime.host.session.workspace.directory.clone(),
            "gem-session-1",
        );
        client.account = Some(Box::new(context));
        runtime.host.session.runner.as_mut().unwrap().client = AgentClient::Gemini(client);

        let reply = runtime.host.apply(
            &mut runtime.core,
            HostCommandRequest {
                personal_takeover: None,
                request_id: "81818181-7878-4a4a-9b9b-121212121212".into(),
                deadline_unix_ms: u64::MAX,
                durable_item: None,
                command: HostCommand::Submit {
                    text: "Queued before reopen failed".into(),
                },
            },
        );
        assert!(matches!(reply, HostCommandReply::Applied(ref outcome) if outcome.accepted()));

        let reopen_error = json!({
            "jsonrpc": "2.0",
            "id": crate::GEMINI_SESSION_REQUEST_ID,
            "error": {"code": -32000, "message": "cannot reopen saved session"}
        });
        runtime.host.session.runner.as_mut().unwrap().pending_event =
            Some(crate::QueuedAgentEvent::for_test(AgentEvent::Message {
                bytes: serde_json::to_vec(&reopen_error).unwrap(),
                observed_at: seeddesk_core::clock::behaviour(),
            }));
        poll_once(&mut runtime);

        assert!(matches!(runtime.core.status, ChatStatus::Failed(_)));
        assert!(runtime.host.session.runner.as_ref().unwrap().stream_ended);
        let stopped_count = runtime
            .core
            .messages
            .iter()
            .filter(|m| {
                m.text
                    .contains(crate::conversation::REVIEW_STOPPED_SENTENCE)
            })
            .count();
        assert_eq!(stopped_count, 1);
        assert!(
            !runtime.recover_pending_provider_if_due(),
            "queue recovery must stay false until the person writes"
        );
        let response = runtime.answer_ipc(&test_chat_host_wire_request(
            "82828282-7878-4a4a-9b9b-121212121212",
            EPOCH,
            NONCE,
            ChatHostWireCommand::Submit {
                text: "Continue".into(),
                agent: None,
            },
        ));
        assert!(response.ok, "{response:?}");
        assert!(runtime.recover_pending_provider_if_due());
    }

    #[test]
    fn quarantine_review_gemini_refused_request_holds_recovery_until_person_writes() {
        let (_temporary, mut runtime, _accounts) = review_fixture();
        runtime.core.status = ChatStatus::Ready;
        let response = runtime.answer_ipc(&test_chat_host_wire_request(
            "83838383-7878-4a4a-9b9b-121212121212",
            EPOCH,
            NONCE,
            ChatHostWireCommand::Submit {
                text: "Message that will be refused".into(),
                agent: None,
            },
        ));
        assert!(response.ok, "{response:?}");
        assert!(runtime
            .host
            .session
            .dispatch_waiting_message(&mut runtime.core)
            .unwrap());
        assert!(runtime
            .host
            .session
            .runner
            .as_ref()
            .unwrap()
            .delivery_in_flight
            .is_some());

        let refusal = json!({
            "jsonrpc": "2.0",
            "id": crate::GEMINI_FIRST_DYNAMIC_REQUEST_ID,
            "error": {"code": -32602, "message": "invalid prompt request"}
        });
        runtime.host.session.runner.as_mut().unwrap().pending_event =
            Some(crate::QueuedAgentEvent::for_test(AgentEvent::Message {
                bytes: serde_json::to_vec(&refusal).unwrap(),
                observed_at: seeddesk_core::clock::behaviour(),
            }));
        poll_once(&mut runtime);

        let runner = runtime.host.session.runner.as_ref().unwrap();
        assert!(runner.stream_ended);
        assert_eq!(
            runner.pending.front().unwrap().dispatch_state(),
            ProviderDispatchState::Refused
        );
        assert!(runtime.host.session.unknown_dispatch_notice().is_some());
        assert!(
            !runtime.recover_pending_provider_if_due(),
            "a refused request at the front of the queue must hold recovery until the person writes"
        );

        let next = runtime.answer_ipc(&test_chat_host_wire_request(
            "84848484-7878-4a4a-9b9b-121212121212",
            EPOCH,
            NONCE,
            ChatHostWireCommand::Submit {
                text: "Replacement message".into(),
                agent: None,
            },
        ));
        assert!(next.ok, "{next:?}");
        assert!(runtime.host.session.unknown_dispatch().is_none());
        assert!(!runtime.host.session.review_waits_for_person);
        assert!(runtime.recover_pending_provider_if_due());
    }
}
