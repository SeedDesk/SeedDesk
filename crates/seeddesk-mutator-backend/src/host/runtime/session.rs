mod outbox;
pub(in crate::host::runtime) use outbox::is_wait_resume_handover;
mod poll;

use super::{AgentRunner, PendingMessage, ProviderAdmissionRetry, QueuedMessageRecord};
use crate::{
    app_size_advisory_details, blocked_try_reason_for_state, build_input_stamp,
    candidate_action_for_state, diagnostic_line, diagnostic_timing, elapsed_milliseconds,
    inspect_build_readiness, open_chat_log, reconcile_queued_transcript_operations,
    AgentExecutables, AgentIdentity, AgentLaunch, AgentModel, BuildInputStamp, BuildReadiness,
    CandidateAction, CandidateRequest, ChatAgent, ChatBuildBroker, ChatOwnership, ChatStatus,
    ChatWorkspace, ConversationCore, FrozenCandidate, IncomingMergeForecast, MixedRoster,
    ScriptedTurn, ScriptedTurnRecord, WorkspaceAssessment,
};
use anyhow::{bail, ensure, Context, Result};
use std::collections::BTreeSet;
use std::time::Instant;

pub struct ChatSession {
    pub subagent_limit: crate::SubagentLimitSetting,
    /// The coordinator roles the running provider was started with; a
    /// change restarts it on the same conversation (`subagent_limits.rs`).
    pub tool_roles: crate::ToolRoles,
    /// The model schema of that same provider launch.
    pub coordinator_models: Vec<String>,
    /// The files and folders given to this chat, as the running provider's
    /// sandbox was built with them; a change restarts it on the same
    /// conversation (`subagent_limits.rs`).
    pub path_access: Vec<crate::EffectivePathGrant>,
    /// Launch changes not yet carried by this provider's first input.
    pub(in crate::host::runtime) provider_tool_notices: Vec<crate::ProviderToolNotice>,
    pub subagent_handoff: Option<crate::SubagentLimitHandoff>,
    pub subagent_handoff_recovered: bool,
    pub next_subagent_limit_poll: Instant,
    pub subagent_limit_retry: bool,
    pub(in crate::host::runtime) id: u64,
    /// Running agent process. Single-agent chats hold one for the whole session; mixed chats hold
    /// Some only during a model's turn (None before first handover or between turns means idle, not
    /// dead).
    pub runner: Option<AgentRunner>,
    /// The asset repositories the running agent's sandbox lets it commit in,
    /// recorded as that agent started
    /// (`ChatWorkspace::committable_asset_repositories`).
    pub agent_asset_repositories: BTreeSet<String>,
    /// A repository outside those that the agent opened a worktree in. Its
    /// clone stays invisible to the running sandbox, so the host restarts
    /// the agent on the same conversation (`subagent_limits.rs`).
    pub unmounted_asset_repository: Option<String>,
    /// The start of this provider's launch, retained until its protocol first
    /// reaches Ready so diagnostics distinguish process setup from a slow
    /// provider handshake. A later foreground turn does not restart it.
    pub(in crate::host::runtime) agent_startup_started_at: Option<Instant>,
    pub(in crate::host::runtime) provider_starts: crate::host::wake::ProviderStarts,
    /// Set when those starts just became repeated, until the chat says so.
    pub(in crate::host::runtime) provider_starts_repeated: bool,
    /// This window took up a dormant chat only to expose its durable build.
    /// No agent runs until the user writes to the chat again.
    pub retains_dormant_build: bool,
    /// The program answering this chat's first turn, while it runs. It stands
    /// exactly where a provider would: in the chat's own sandbox, holding the
    /// same process presence, and ended by the same Stop.
    pub scripted_turn: Option<ScriptedTurn>,
    /// What each of a mixed chat's models holds, mirrored from the chat's
    /// `.mixed` sidecar, or `None` in a chat that has one agent and records
    /// its one conversation in `.session` instead.
    pub roster: Option<MixedRoster>,
    pub build_broker: ChatBuildBroker,
    /// What this window holds the chat by, which outlives any single agent
    /// process: the store it is recorded in, the claim on running it, and
    /// when it was created.
    pub ownership: ChatOwnership,
    pub workspace: ChatWorkspace,
    pub workspace_assessment: WorkspaceAssessment,
    /// Incremented before every synchronous workspace inspection/mutation
    /// fence. Background Git answers are accepted only for the epoch they
    /// captured, including across ABA changes back to the same HEAD.
    pub workspace_observation_epoch: u64,
    pub build_input_stamp: BuildInputStamp,
    pub build_state_revision: u64,
    pub build_readiness: BuildReadiness,
    /// The latest trial merge of this chat's committed revision against the
    /// work a merge would meet, refreshed by the background workspace
    /// observation. Advisory presentation only, never authorization.
    pub incoming_merge_forecast: Option<IncomingMergeForecast>,
    pub candidate: Option<FrozenCandidate>,
    /// Backoff for requests proven not to have entered the provider writer.
    /// The outbox front is still `Ready`, but repeated global/agent queue
    /// pressure must not turn the host's 10 ms poll into a durable fsync loop.
    pub provider_admission_retry: ProviderAdmissionRetry,
    pub(in crate::host::runtime) provider_settings: crate::MutatorSettingsStore,
    pub(in crate::host::runtime) provider_pause_reported: Option<crate::Backend>,
    /// Incompatible HEAD most recently handed to automatic synchronization.
    /// A refusal is reported to the agent once, not every refresh; any new
    /// commit gets a fresh attempt.
    pub(in crate::host::runtime) automatic_sync_attempt: Option<String>,
    /// This Quarantine review's running provider failed a turn and must end
    /// without accepting any further queued message.
    pub(in crate::host::runtime) review_provider_spent: bool,
    /// This Quarantine review stopped after a failed turn or start and waits
    /// for the person to write before starting its provider again.
    pub(in crate::host::runtime) review_waits_for_person: bool,
}

impl ChatSession {
    /// Take this chat's private workspace and its build broker up, without
    /// running any agent in it yet.
    pub fn open(
        id: u64,
        agent: ChatAgent,
        workspace: ChatWorkspace,
        ownership: ChatOwnership,
    ) -> Result<Self> {
        let started = seeddesk_core::clock::measurement();
        let provider_settings = crate::MutatorSettingsStore::open(&workspace.canonical_root)?;
        let workspace_assessment = workspace
            .inspect()
            .unwrap_or_else(|error| WorkspaceAssessment::failed(format!("{error:#}")));
        let build_input_stamp = build_input_stamp(&workspace, &workspace_assessment.head_oid);
        let build_broker = ChatBuildBroker::start_fenced(&workspace, id, &ownership.store)?;
        let build_state = build_broker.build_state();
        let build_readiness = inspect_build_readiness(
            &workspace,
            &workspace_assessment.head_oid,
            build_state.attestation.as_ref(),
        );
        let roster = match agent {
            ChatAgent::Single { .. } => None,
            ChatAgent::Mixed => Some(ownership.store.read_mixed_roster(&workspace.identity)?),
        };
        let subagent_handoff = ownership.store.read_subagent_handoff(&workspace.identity)?;
        let session = Self {
            subagent_limit: crate::SubagentLimitSetting::default(),
            tool_roles: crate::ToolRoles::default(),
            coordinator_models: Vec::new(),
            path_access: Vec::new(),
            provider_tool_notices: ownership
                .store
                .read_provider_tools(&workspace.identity)?
                .map(|state| state.notices)
                .unwrap_or_default(),
            subagent_handoff_recovered: subagent_handoff.is_some(),
            subagent_handoff,
            next_subagent_limit_poll: seeddesk_core::clock::behaviour(),
            subagent_limit_retry: false,
            id,
            runner: None,
            agent_asset_repositories: BTreeSet::new(),
            unmounted_asset_repository: None,
            agent_startup_started_at: None,
            provider_starts: Default::default(),
            provider_starts_repeated: false,
            retains_dormant_build: false,
            scripted_turn: None,
            roster,
            build_broker,
            ownership,
            workspace,
            workspace_assessment,
            workspace_observation_epoch: 1,
            build_input_stamp,
            build_state_revision: build_state.revision,
            build_readiness,
            incoming_merge_forecast: None,
            candidate: None,
            provider_admission_retry: ProviderAdmissionRetry::default(),
            provider_settings,
            provider_pause_reported: None,
            automatic_sync_attempt: None,
            review_provider_spent: false,
            review_waits_for_person: false,
        };
        let _ = diagnostic_timing(format!(
            "mutator_chat_session_opened chat={} elapsed_ms={}\n",
            session.workspace.identity,
            elapsed_milliseconds(started)
        ));
        Ok(session)
    }

    /// Take a stored mixed chat up in this window. It runs no agent until the
    /// user hands a model the turn, so there is nothing to resume here: the
    /// ten conversations stay exactly where their backends keep them.
    pub(in crate::host::runtime) fn attach_mixed(
        id: u64,
        workspace: ChatWorkspace,
        ownership: ChatOwnership,
    ) -> Result<Self> {
        Self::open(id, ChatAgent::Mixed, workspace, ownership)
    }

    /// Put `identity`'s agent process in place as the one this chat runs, and
    /// clear any stale failed-turn flag left on `chat` by a prior process.
    pub(in crate::host::runtime) fn run_agent_for(
        &mut self,
        chat: &mut ConversationCore,
        identity: AgentIdentity,
        executables: &AgentExecutables,
        launch: AgentLaunch,
    ) -> Result<()> {
        let pi_model = self.pi_model_to_start_on(chat, identity.backend, launch)?;
        self.launch_agent(identity, executables, launch, pi_model)?;
        chat.review_turn_failed = false;
        Ok(())
    }

    /// The model the person chose for this chat, while it is theirs to decide
    /// and not yet Pi's own session's: on every start before Pi has answered,
    /// whether a conversation is recorded for it or not.
    pub(in crate::host::runtime) fn pi_model_to_start_on(
        &self,
        chat: &ConversationCore,
        backend: crate::Backend,
        launch: AgentLaunch,
    ) -> Result<Option<crate::agents::PiModel>> {
        if backend != crate::Backend::Pi
            || (matches!(launch, AgentLaunch::Resume(_)) && !crate::pi_model_choice_stands(chat))
        {
            return Ok(None);
        }
        Ok(self
            .ownership
            .store
            .read_pi_model_setting(&self.workspace.identity)
            .context("read this chat's chosen Pi model")?
            .map(|setting| setting.pi_model()))
    }

    pub fn run_agent(
        &mut self,
        identity: AgentIdentity,
        executables: &AgentExecutables,
        launch: AgentLaunch,
    ) -> Result<()> {
        self.launch_agent(identity, executables, launch, None)
    }

    /// `initial_pi_model` is the model a Pi process is told to use; without
    /// one it uses what its session recorded, or its own default.
    fn launch_agent(
        &mut self,
        identity: AgentIdentity,
        executables: &AgentExecutables,
        launch: AgentLaunch,
        initial_pi_model: Option<crate::agents::PiModel>,
    ) -> Result<()> {
        let started = seeddesk_core::clock::measurement();
        self.provider_settings
            .require_provider_enabled(identity.backend)?;
        ensure!(
            self.runner.is_none(),
            "cannot start a provider before its predecessor exit is fenced"
        );
        // Fsync prior renames before reading provider identity so crash recovery sees a durable
        // namespace boundary.
        self.ownership
            .store
            .ensure_chat_publications_durable()
            .context("publish this chat durably before provider startup")?;
        self.ownership
            .store
            .ensure_sidecars_durable()
            .context("fence durable provider state before provider startup")?;
        let mut queued = self
            .ownership
            .store
            .read_chat_queued(&self.workspace.identity)?;
        let reconciled = reconcile_queued_transcript_operations(
            &self.ownership.store.log_path(&self.workspace.identity),
            &self.workspace.identity,
            &mut queued,
        )?;
        if queued
            .iter()
            .any(|record| matches!(record, QueuedMessageRecord::Handover { .. }))
        {
            let log = open_chat_log(&self.ownership.store.log_path(&self.workspace.identity))?
                .context("the mixed chat log has no complete identity record")?;
            for record in &queued {
                if let QueuedMessageRecord::Handover {
                    item, model, fed, ..
                } = record
                {
                    ensure!(
                        *fed <= log.transcript_messages_total,
                        "queued handover feed boundary {fed} exceeds the durable transcript total {}",
                        log.transcript_messages_total
                    );
                    ensure!(
                        !self.roster.as_ref().is_some_and(|roster| {
                            roster
                                .member(*model)
                                .is_some_and(|member| member.last_handover.as_deref() == Some(item))
                        }),
                        "queued handover {item:?} was already committed to the mixed roster"
                    );
                }
            }
        }
        self.prepare_workspace_for_agent()?;
        self.record_agent_file_roots();
        let committable = self.workspace.committable_asset_repositories();
        let subagent_limit = self
            .ownership
            .store
            .read_subagent_limit(&self.workspace.identity)?;
        let tool_roles =
            crate::coordination::tool_roles(&self.ownership.store, &self.workspace.identity);
        let coordinator_models = crate::coordination::coordinator_models(
            &self.ownership.store,
            &self.workspace.identity,
            &self.provider_settings.load()?.enabled_providers,
        );
        // Read before the sandbox reads it again, so a change landing in
        // between is one the running provider is restarted for, never one it
        // is thought to have.
        let path_access = self
            .ownership
            .store
            .effective_path_access(&self.workspace.identity)
            .unwrap_or_default();
        let mut runner = AgentRunner::start(
            identity,
            executables,
            &self.workspace,
            self.id,
            self.build_broker.access(),
            crate::ProviderProcessLaunch {
                subagent_limit: subagent_limit.limit,
                lease: self
                    .ownership
                    .store
                    .claim_chat_process_presence(&self.workspace.identity)?
                    .context("a replacement host is fencing this chat's worktree")?,
                conversation: launch,
                // A chat another chat prepared asks that chat first, which
                // only the Mutator's own question tool can carry. Quarantine
                // chats never offer native questions.
                native_questions: tool_roles.quarantine.is_none()
                    && self
                        .ownership
                        .store
                        .read_chat_spawned_by(&self.workspace.identity)
                        .is_none(),
                tool_roles: tool_roles.in_maintainer_mode(crate::maintainer_mode(
                    &self.ownership.store.shared_state_directory,
                )),
                coordinator_models: coordinator_models.clone(),
                egress_socket: None,
                initial_pi_model,
            },
        )?;
        self.record_provider_tools_launch(tool_roles, &coordinator_models)?;
        let mixed = self.roster.is_some();
        for record in queued {
            let message = match record {
                QueuedMessageRecord::User {
                    item,
                    text,
                    recorded,
                    prompt,
                    dispatch_unknown,
                    carried,
                } => {
                    ensure!(!mixed, "mixed chat outbox contains a user delivery");
                    PendingMessage::User {
                        item,
                        text,
                        recorded,
                        prompt,
                        dispatch_unknown,
                        carried,
                    }
                }
                QueuedMessageRecord::Instruction {
                    item,
                    text,
                    recorded,
                    prompt,
                    dispatch_unknown,
                    carried,
                } => {
                    ensure!(!mixed, "mixed chat outbox contains an instruction delivery");
                    PendingMessage::Instruction {
                        item,
                        text,
                        recorded,
                        prompt,
                        dispatch_unknown,
                        carried,
                    }
                }
                QueuedMessageRecord::Handover {
                    item,
                    text,
                    model,
                    fed,
                    dispatch_unknown,
                } => {
                    ensure!(mixed, "single-agent chat outbox contains a model handover");
                    ensure!(
                        runner.identity.model == model,
                        "queued {} handover does not match the running mixed-chat model",
                        model.full_label()
                    );
                    PendingMessage::Handover {
                        item,
                        text,
                        model,
                        fed,
                        dispatch_unknown,
                    }
                }
            };
            runner.pending.push_back(message);
        }
        if reconciled {
            self.store_runner_pending_messages(&runner, 0)
                .context("record reconciled queued transcript operations")?;
        }
        self.record_runner_session(&mut runner)?;
        runner.mark_startup_complete();
        self.subagent_limit = subagent_limit;
        self.tool_roles = tool_roles;
        self.coordinator_models = coordinator_models;
        self.path_access = path_access;
        self.runner = Some(runner);
        self.review_provider_spent = false;
        // A fresh sandbox shows every clone configured now, so whatever an
        // earlier agent could not see is settled.
        self.agent_asset_repositories = committable;
        self.unmounted_asset_repository = None;
        self.agent_startup_started_at = Some(started);
        self.retains_dormant_build = false;
        let repeated = self
            .provider_starts
            .record(seeddesk_core::clock::behaviour());
        let _ = diagnostic_timing(format!(
            "mutator_agent_process_started chat={} elapsed_ms={} starts={} recent_starts={}\n",
            self.workspace.identity,
            elapsed_milliseconds(started),
            self.provider_starts.total(),
            self.provider_starts.recent(),
        ));
        if repeated {
            self.provider_starts_repeated = true;
            let _ = diagnostic_line(format!(
                "mutator_agent_restarts_repeated elapsed_ms={} recent_starts={} starts={} chat={}\n",
                self.provider_starts.recent_span().as_millis(),
                self.provider_starts.recent(),
                self.provider_starts.total(),
                self.workspace.identity,
            ));
        }
        Ok(())
    }

    /// Ensure generated workspace files and a read-only canonical copy exist for Workspace-layout
    /// chats (non-Workspace chats need nothing; the guardian keeps canonical current).
    fn prepare_workspace_for_agent(&self) -> Result<()> {
        if self.workspace.layout != crate::WorkspaceLayout::Workspace {
            return Ok(());
        }
        self.workspace
            .write_workspace_files()
            .context("write the generated files in this chat's workspace")?;
        if let Err(error) =
            crate::canonical_source::ensure_canonical_source(&self.workspace.canonical_root)
        {
            // The agent still starts: its instructions also name the
            // worktree's own AGENTS.md, which opening one provides.
            let _ = diagnostic_line(format!(
                "mutator_canonical_source_unavailable chat={} reason={}\n",
                self.workspace.identity,
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
        Ok(())
    }

    /// Put this chat's scripted first turn in place, where a provider would
    /// otherwise be. The model travels with it only so the sandbox is the one
    /// that model would have received; nothing here asks a model anything.
    pub fn run_scripted_turn(
        &mut self,
        record: &ScriptedTurnRecord,
        model: AgentModel,
    ) -> Result<()> {
        ensure!(
            self.runner.is_none() && self.scripted_turn.is_none(),
            "this chat already runs something in its worktree"
        );
        self.ownership
            .store
            .ensure_chat_publications_durable()
            .context("publish this chat durably before its scripted turn")?;
        let lease = self
            .ownership
            .store
            .claim_chat_process_presence(&self.workspace.identity)?
            .context("a replacement host is fencing this chat's worktree")?;
        self.record_agent_file_roots();
        let turn = ScriptedTurn::start(
            record,
            &self.workspace,
            self.id,
            model,
            self.build_broker.access(),
            lease,
        )?;
        self.scripted_turn = Some(turn);
        self.retains_dormant_build = true;
        let _ = diagnostic_line(format!(
            "mutator_scripted_turn_started chat={} program={} model={}\n",
            self.workspace.identity,
            record.program.diagnostic_name(),
            model.context_key(),
        ));
        Ok(())
    }

    /// Record where the agent about to start may name files for app calls,
    /// as its sandbox shows them. When they cannot be read, it may name none.
    fn record_agent_file_roots(&self) {
        let roots = self.workspace.agent_file_roots().unwrap_or_else(|error| {
            let _ = diagnostic_line(format!(
                "mutator_agent_file_roots_unread chat={} error={:?}\n",
                self.workspace.identity,
                format!("{error:#}")
            ));
            crate::window_control::FileRoots::default()
        });
        self.build_broker
            .vm_gateway()
            .window_control
            .record_file_roots(roots);
    }

    pub fn terminal_single_agent_host(&self) -> bool {
        self.roster.is_none()
            && self.subagent_handoff.is_none()
            && !self.retains_dormant_build
            && self.scripted_turn.is_none()
            && self
                .runner
                .as_ref()
                .is_none_or(|runner| runner.stream_ended)
    }

    /// Clear a mixed chat's retained dead runner (kept only to project a queue across freeze) once
    /// no durable work remains, so it does not stay permanently Failed between handovers.
    pub fn restore_idle_mixed_after_transcript_recovery(
        &mut self,
        core: &mut ConversationCore,
    ) -> bool {
        if !core.agent.is_mixed()
            || self.durable_pending_message_count() != 0
            || !self
                .runner
                .as_ref()
                .is_none_or(|runner| runner.stream_ended)
        {
            return false;
        }
        self.runner = None;
        core.clear_provider_work();
        core.status = ChatStatus::Ready;
        true
    }

    /// Record the backend conversation one agent holds, so a later process can
    /// take exactly it up again. Nothing is recorded until the backend names
    /// the conversation, and a single-agent chat's is recorded exactly once.
    pub(in crate::host::runtime) fn record_runner_session(
        &mut self,
        runner: &mut AgentRunner,
    ) -> Result<()> {
        if runner.session_recorded {
            return Ok(());
        }
        let Some(session) = runner.client.session() else {
            return Ok(());
        };
        match &self.roster {
            // Mixed chats pin one backend conversation per model alongside its fed-context mark; an
            // unexpected conversation identity change is a broken resume, never silently adopted.
            Some(roster) => {
                let model = runner.identity.model;
                let recorded = roster
                    .member(model)
                    .and_then(|entry| entry.session.as_ref());
                match recorded {
                    Some(recorded) if *recorded == session.id => {}
                    Some(recorded)
                        if matches!(&runner.client, crate::AgentClient::Codex(client)
                        if client.account.as_ref().is_some_and(|account| account.permits_replacement(recorded, &session.id)))
                            || matches!(&runner.client, crate::AgentClient::Gemini(client)
                        if client.account.as_ref().is_some_and(|account| account.permits_replacement(recorded, &session.id))) =>
                    {
                        let mut next = roster.clone();
                        next.entry(model).session = Some(session.id.clone());
                        self.ownership
                            .store
                            .write_mixed_roster(&self.workspace.identity, &next)?;
                        self.roster = Some(next);
                    }
                    Some(recorded) => bail!(
                        "{} already holds conversation {recorded} in this chat; refusing to \
                         record {}",
                        model.full_label(),
                        session.id
                    ),
                    None => {
                        let mut next = roster.clone();
                        next.entry(model).session = Some(session.id.clone());
                        self.ownership
                            .store
                            .write_mixed_roster(&self.workspace.identity, &next)?;
                        self.roster = Some(next);
                    }
                }
            }
            None => {
                let recorded = self
                    .ownership
                    .store
                    .read_agent_session(&self.workspace.identity)?;
                if let (Some(recorded), crate::AgentClient::Codex(client)) =
                    (recorded.as_ref(), &runner.client)
                {
                    if let Some(account) = client
                        .account
                        .as_ref()
                        .filter(|account| account.permits_replacement(&recorded.id, &session.id))
                    {
                        account.replace_session(recorded, &session)?;
                    } else {
                        self.ownership
                            .store
                            .write_agent_session(&self.workspace.identity, &session)?;
                    }
                } else if let (Some(recorded), crate::AgentClient::Gemini(client)) =
                    (recorded.as_ref(), &runner.client)
                {
                    if let Some(account) = client
                        .account
                        .as_ref()
                        .filter(|account| account.permits_replacement(&recorded.id, &session.id))
                    {
                        account.replace_session(recorded, &session)?;
                    } else {
                        self.ownership
                            .store
                            .write_agent_session(&self.workspace.identity, &session)?;
                    }
                } else {
                    self.ownership
                        .store
                        .write_agent_session(&self.workspace.identity, &session)?;
                }
            }
        }
        runner.session_recorded = true;
        let _ = diagnostic_line(format!(
            "mutator_chat_session_recorded chat={} backend={} model={} session={}\n",
            self.workspace.identity,
            session.backend.diagnostic_name(),
            runner.identity.model.context_key(),
            session.id
        ));
        Ok(())
    }

    /// Record that the model now holding the turn has been given everything
    /// the transcript held when that turn began.
    pub(in crate::host::runtime) fn note_fed(
        &mut self,
        model: AgentModel,
        fed: usize,
        outbox_id: &str,
    ) -> Result<()> {
        let Some(roster) = self.roster.as_ref() else {
            return Ok(());
        };
        if roster
            .member(model)
            .is_some_and(|member| member.last_handover.as_deref() == Some(outbox_id))
        {
            return Ok(());
        }
        let mut next = roster.clone();
        let member = next.entry(model);
        member.fed = member.fed.max(self.provider_tool_feed_mark(outbox_id, fed));
        member.last_handover = Some(outbox_id.to_owned());
        self.ownership
            .store
            .write_mixed_roster(&self.workspace.identity, &next)?;
        self.roster = Some(next);
        Ok(())
    }

    /// Advance a mixed model's fed mark for a mid-turn steered message so the next handover skips
    /// it; no-op for single-agent chats, and mark write failures only log (worst case is duplicate
    /// context, never loss).
    pub(in crate::host::runtime) fn note_steered_into_a_mixed_turn(
        &mut self,
        chat: &ConversationCore,
        model: AgentModel,
        message: &PendingMessage,
    ) {
        let Some(roster) = self.roster.as_ref() else {
            return;
        };
        let (Some(item), Some(speaker)) = (message.transcript_item(), message.transcript_speaker())
        else {
            return;
        };
        let held = roster.fed(model);
        let Some(fed) = chat.mixed_feed_mark_after(held, model, item, speaker) else {
            return;
        };
        if fed <= held {
            return;
        }
        let mut next = roster.clone();
        next.entry(model).fed = fed;
        if let Err(error) = self
            .ownership
            .store
            .write_mixed_roster(&self.workspace.identity, &next)
        {
            let _ = diagnostic_line(format!(
                "mutator_mixed_steer_mark_unrecorded chat={} model={} fed={fed} reason={}\n",
                self.workspace.identity,
                model.context_key(),
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
            return;
        }
        self.roster = Some(next);
    }

    pub(in crate::host::runtime) fn adopt_workspace_observation(
        &mut self,
        next: WorkspaceAssessment,
        next_build_input_stamp: BuildInputStamp,
        next_build_readiness: BuildReadiness,
        next_build_state_revision: u64,
    ) -> bool {
        // A candidate and the readiness behind it are for the exact set of
        // commits: SeedDesk's, and each asset repository worktree's.
        let app_heads_moved = next.app_heads() != self.workspace_assessment.app_heads();
        if self
            .candidate
            .as_ref()
            .is_some_and(|candidate| candidate.revision_oid != next.head_oid || app_heads_moved)
        {
            if let Some(candidate) = &mut self.candidate {
                crate::release_preview_activation(candidate);
            }
            self.candidate = None;
        }
        if self
            .incoming_merge_forecast
            .as_ref()
            .is_some_and(|forecast| forecast.head_oid != next.head_oid)
        {
            self.incoming_merge_forecast = None;
        }
        let mut changed = next != self.workspace_assessment;
        if changed {
            self.workspace_assessment = next;
        }
        // The list of asset repositories the agent's own tools read follows
        // the same commits on its own (`host/runtime/asset_repository_list.rs`):
        // this observation is never taken while the agent works.
        if next_build_input_stamp != self.build_input_stamp
            || next_build_state_revision != self.build_state_revision
            || app_heads_moved
        {
            self.build_input_stamp = next_build_input_stamp;
            self.build_state_revision = next_build_state_revision;
            changed |= next_build_readiness != self.build_readiness;
            self.build_readiness = next_build_readiness;
        }
        changed
    }

    /// Adopt an async merge forecast if its head_oid still matches HEAD; synchronous
    /// refresh_workspace intentionally skips trial merges and leaves the prior forecast for
    /// unchanged HEAD.
    pub(in crate::host::runtime) fn adopt_incoming_merge_forecast(
        &mut self,
        forecast: Option<IncomingMergeForecast>,
    ) -> bool {
        let forecast =
            forecast.filter(|forecast| forecast.head_oid == self.workspace_assessment.head_oid);
        if forecast == self.incoming_merge_forecast {
            return false;
        }
        self.incoming_merge_forecast = forecast;
        true
    }

    pub(in crate::host::runtime) fn adopt_opened_worktree(&mut self, workspace: ChatWorkspace) {
        self.build_broker.replace_workspace(&workspace);
        self.workspace = workspace;
        self.refresh_workspace();
    }

    pub(in crate::host::runtime) fn refresh_workspace(&mut self) -> bool {
        self.workspace_observation_epoch = self.workspace_observation_epoch.wrapping_add(1).max(1);
        let next = self
            .workspace
            .inspect()
            .unwrap_or_else(|error| WorkspaceAssessment::failed(format!("{error:#}")));
        let next_build_input_stamp = build_input_stamp(&self.workspace, &next.head_oid);
        let next_build_state = self.build_broker.build_state();
        let next_build_readiness = inspect_build_readiness(
            &self.workspace,
            &next.head_oid,
            next_build_state.attestation.as_ref(),
        );
        self.adopt_workspace_observation(
            next,
            next_build_input_stamp,
            next_build_readiness,
            next_build_state.revision,
        )
    }

    /// Offer authorized by this session's state; caller supplies merge_accepted_revision from the
    /// merge manager because session.candidate is lost across host replacements.
    pub fn candidate_action(
        &self,
        chat: &ConversationCore,
        merge_accepted_revision: Option<&str>,
        request: CandidateRequest,
    ) -> Option<CandidateAction> {
        candidate_action_for_state(
            matches!(chat.status, ChatStatus::Ready) && chat.live_subordinate_agents == 0,
            &self.workspace_assessment,
            self.build_readiness,
            self.candidate.as_ref(),
            merge_accepted_revision,
            chat.merge_repair_state(),
            request,
        )
    }

    /// Plain-language reason a candidate control cannot act; unreviewed_offer carries the
    /// Shift-held offer from the same snapshot so the message names Shift only when honored.
    pub fn blocked_try_reason(
        &self,
        chat: &ConversationCore,
        build_in_progress: bool,
        unreviewed_offer: Option<CandidateAction>,
    ) -> Option<String> {
        blocked_try_reason_for_state(
            matches!(chat.status, ChatStatus::Ready) && chat.live_subordinate_agents == 0,
            &self.workspace_assessment,
            self.build_readiness,
            build_in_progress,
            self.candidate.as_ref(),
            chat.merge_repair_state(),
            unreviewed_offer,
        )
    }

    /// Size warning for large app payloads from the authorizing proof, sent in the existing
    /// candidate-detail slot for rolling-upgrade compat; must carry only size warnings.
    pub fn candidate_size_advisory(&self) -> Option<String> {
        if self.build_readiness != BuildReadiness::Ready {
            return None;
        }
        let state = self.build_broker.build_state();
        let receipt = state.attestation.as_ref()?;
        (receipt.head_oid == self.workspace_assessment.head_oid
            && !receipt.app_size_advisories.is_empty())
        .then(|| app_size_advisory_details(&receipt.app_size_advisories))
    }

    /// Whether this exact accepted revision has deferred preview payloads,
    /// so that its Try press builds those payloads
    /// first (`BuildRequestKind::PreviewBuild`) rather than previewing.
    pub fn preview_build_required(&self) -> bool {
        self.build_readiness == BuildReadiness::Ready
            && self
                .build_broker
                .build_state()
                .attestation
                .as_ref()
                .is_some_and(|receipt| {
                    receipt.head_oid == self.workspace_assessment.head_oid
                        && receipt.awaits_runtime()
                })
    }
}

pub const PREVIEW_BUILDING_DETAIL: &str =
    "This version's preview is being built. Try this version is offered once the build finishes.";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn build_ready_power_cycle_chat_resumes_and_dispatches_its_durable_queue() {
        let (_temporary, repository) = test_repository();
        let settings = MutatorSettingsStore::open(&repository).unwrap();
        // Exactly one enabled provider, which is this chat's own. Codex and
        // Gemini are never enabled here and their executables never exist,
        // so the whole power cycle below runs on a single-provider desktop.
        settings
            .set_provider_enabled(Backend::Claude, true)
            .unwrap();
        for absent in [Backend::Codex, Backend::Gemini] {
            assert!(settings.require_provider_enabled(absent).is_err());
        }
        let workspace = ChatWorkspace::create(&repository, 810).unwrap();
        let identity = workspace.identity.clone();
        let store = ChatStore::open(&repository).unwrap();
        let agent = ChatAgent::chosen(AgentModel::ClaudeOpus);
        let recorder = store
            .create_recorder(&TranscriptRecord::Created {
                schema: CHAT_LOG_SCHEMA,
                uuid: identity.clone(),
                chat: 810,
                agent: Some(agent),
                backend: None,
                model: None,
                branch: workspace.branch.clone(),
                worktree: workspace.path.clone(),
                base_branch: workspace.base_branch.clone(),
                base_oid: workspace.base_oid.clone(),
                workspace_deferred: false,
                worktrees_on_demand: false,
                created_unix_ms: 1,
                repair: None,
                duplicated_from: None,
                duplicated_messages: None,
                duplicate_request_id: None,
            })
            .unwrap();
        drop(recorder);
        let recorded = AgentSession {
            schema: CHAT_SIDECAR_SCHEMA,
            backend: crate::RecordedBackend::Claude,
            id: identity.clone(),
        };
        store.write_agent_session(&identity, &recorded).unwrap();
        store
            .write_chat_queued(
                &identity,
                &[QueuedMessageRecord::User {
                    item: "user:single-power-cycle-recovery".to_owned(),
                    text: "deliver this without another user message".to_owned(),
                    recorded: false,
                    prompt: None,
                    dispatch_unknown: ProviderDispatchState::Ready,
                    carried: Vec::new(),
                }],
            )
            .unwrap();
        let claim = store
            .claim_chat_ownership(&identity, CrossProcessLockPurpose::ChatOwnershipHost)
            .unwrap()
            .expect("claim single-agent recovery chat");
        let mut session = ChatSession::open(
            810,
            agent,
            workspace,
            ChatOwnership {
                store: store.clone(),
                _claim: claim,
            },
        )
        .unwrap();
        session.build_readiness = BuildReadiness::Ready;
        let recovery = chat_host_queue_recovery(&store, &identity, agent, 0).unwrap();
        assert_eq!(recovery, ChatHostQueueRecovery::SingleAgent);
        assert!(!chat_host_may_restore_without_provider(
            recovery,
            session.build_readiness,
            &session.workspace_assessment.eligibility,
        ));

        let executable = session.workspace.path.join("recovering-single-claude");
        seeddesk_atomic_file::write(
            &executable,
            "#!/bin/sh\nwhile IFS= read -r line; do :; done\n",
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let executables = AgentExecutables {
            codex: PathBuf::from("/does/not/exist/codex"),
            claude: executable,
            gemini: PathBuf::from("/does/not/exist/agy"),
            pi: PathBuf::from("/does/not/exist/pi"),
            rediscover: false,
        };
        session
            .run_agent(
                AgentIdentity::of_chat(agent, &identity).unwrap().unwrap(),
                &executables,
                AgentLaunch::Resume(&recorded),
            )
            .unwrap();

        let runner = session.runner.as_ref().unwrap();
        assert_eq!(runner.identity.backend, Backend::Claude);
        assert_eq!(runner.identity.model, AgentModel::ClaudeOpus);
        assert!(matches!(
            runner.pending.front(),
            Some(PendingMessage::User {
                item,
                text,
                ..
            }) if item == "user:single-power-cycle-recovery"
                && text == "deliver this without another user message"
        ));
        assert_eq!(session.durable_pending_message_count(), 1);

        // Reproduce power-cycle takeover race: a durable message accepted while the replacement
        // provider is Connecting (resume handshake) must stay queued until Ready, then dispatch
        // without another frontend request.
        let mut core = ConversationCore::new(agent);
        core.recorder = Some(store.open_recorder(&identity).unwrap());
        core.status = ChatStatus::Connecting;
        assert!(!session.dispatch_waiting_message(&mut core).unwrap());
        assert!(session
            .runner
            .as_ref()
            .is_some_and(|runner| runner.delivery_in_flight.is_none()));
        assert_eq!(session.durable_pending_message_count(), 1);

        let Some(AgentClient::Claude(client)) =
            session.runner.as_mut().map(|runner| &mut runner.client)
        else {
            panic!("power-cycle recovery started the wrong provider");
        };
        client.ready = true;
        core.status = ChatStatus::Ready;
        settings
            .set_provider_enabled(Backend::Claude, false)
            .unwrap();
        let queued_before = store.read_chat_queued(&identity).unwrap();
        assert!(
            session.dispatch_waiting_message(&mut core).unwrap(),
            "publish the paused-provider notice"
        );
        assert_eq!(core.status, ChatStatus::Ready);
        assert_eq!(session.provider_pause_reported, Some(Backend::Claude));
        assert_eq!(store.read_chat_queued(&identity).unwrap(), queued_before);
        assert!(session
            .runner
            .as_ref()
            .unwrap()
            .delivery_in_flight
            .is_none());
        settings
            .set_provider_enabled(Backend::Claude, true)
            .unwrap();
        session.provider_admission_retry.reset();
        assert!(session.dispatch_waiting_message(&mut core).unwrap());
        let runner = session.runner.as_ref().unwrap();
        assert!(runner.delivery_in_flight.is_some());
        assert!(runner.client.turn_active());
        assert_eq!(session.durable_pending_message_count(), 1);
        assert_eq!(core.status, ChatStatus::Waiting);
        assert_eq!(core.messages.len(), 2);
        assert!(core.messages[0].text.contains("Claude was disabled"));
        assert_eq!(
            core.messages[1].text,
            "deliver this without another user message"
        );
        assert!(
            !session.dispatch_waiting_message(&mut core).unwrap(),
            "an in-flight durable operation cannot be submitted twice"
        );
        assert!(matches!(
            store.read_chat_queued(&identity).unwrap().as_slice(),
            [QueuedMessageRecord::User {
                item,
                recorded: true,
                dispatch_unknown: ProviderDispatchState::Unknown,
                ..
            }] if item == "user:single-power-cycle-recovery"
        ));
    }
}
