use super::{
    chat_host_may_restore_without_provider, chat_host_queue_recovery, durably_activate_chat_owner,
    validate_chat_host_recovery_fence, AutomaticProtocolSyncPending, AutomaticProtocolSyncResult,
    BackgroundQuiescence, ChatHostQueueRecovery, ChatSession, HostProviderRecoveryRetry,
    HostTranscriptRecoveryRetry, HostWorkspaceObservationPending, HostedChat, OwnerReleaseRetry,
    PendingHandoverPreparation, PendingRetargetPreparation, WorkspaceObservationResult,
    CHAT_HOST_BOOTSTRAP_VERSION, CHAT_HOST_NONCE_BYTES,
};
use crate::events::mpsc::{self, Receiver, Sender, SyncSender};
use crate::{
    claim_global_chat_host_slot, diagnostic_line, diagnostic_timing, elapsed_milliseconds,
    open_chat_log, resolve_canonical_repository, trusted_controller, validate_host_descriptor,
    vm_bridge, vm_controller, vm_lease, AgentExecutables, AgentIdentity, AgentLaunch, AgentSession,
    ChatAgent, ChatHostBootstrap, ChatHostIpcServer, ChatHostProcessLease, ChatHostWireReceipts,
    ChatMergeIndicator, ChatOwnership, ChatStartupRefusalReason, ChatStatus, ChatStore,
    ChatWorkspace, ConversationCore, DiagnosticTurnBinding, DuplicatedFrom, DurableDiagnosticState,
    DurablePreparedChatState, FlakeGateWire, GlobalChatHostSlot, GuardianHostedChatDescriptor,
    LoadedChatLog, PendingDiagnosticConsent, PendingPreparedChatConsent, PreviewProbeResult,
    ProtectedArtifactDirectory, ScriptedTurnRecord, SoakConsentWire, UsageLimitWait, UsageStore,
};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
use std::{
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc},
    time::Instant,
};

pub struct ChatHostRuntime {
    pub published_projection: Option<super::readiness::Projection>,
    /// A deadline that elapsed after owner work started still owes a turn.
    /// Record both clocks before work so wait admission cannot spend it.
    pub last_tick_started: Instant,
    pub last_tick_wall_unix_ms: u64,
    pub hunt_authority_veto: bool,
    pub _global_slot: GlobalChatHostSlot,
    /// Shared worktree presence for this host. `None` is used only by unit
    /// runtimes constructed inside the already-isolated test process.
    pub _process_presence: Option<ChatHostProcessLease>,
    pub host: HostedChat,
    pub core: ConversationCore,
    pub executables: AgentExecutables,
    /// The account-capacity snapshot published by the elected Mutator
    /// window. This host only reads it; it never multiplies provider polling.
    pub usage_store: UsageStore,
    pub trusted_controller: PathBuf,
    pub guardian_epoch: String,
    pub resuming_stored_chat: bool,
    /// Host runs no provider and holds no build offer; started solely to carry repository work into
    /// the worktree and exits once done.
    pub merge_only_host: bool,
    pub revision: u64,
    pub wire_receipts: ChatHostWireReceipts,
    pub owner: GuardianHostedChatDescriptor,
    pub ipc: ChatHostIpcServer,
    /// Exact handover whose predecessor provider is being synchronously
    /// fenced. It blocks detached retirement and transcript-changing
    /// commands until that UUID either commits or fails terminally.
    pub handover_preparation: Option<PendingHandoverPreparation>,
    /// Exact first submission which is fencing the provider belonging to the
    /// model removed from its prepared opening. It is separate from a mixed
    /// handover because this transition changes the chat's durable agent.
    pub retarget_preparation: Option<PendingRetargetPreparation>,
    pub shutdown_requested_at: Option<Instant>,
    pub shutdown_finalized: bool,
    pub owner_release_retry: OwnerReleaseRetry,
    pub provider_recovery_retry: HostProviderRecoveryRetry,
    /// A durable outbox appeared after the provider that projected it in
    /// memory was reaped. Keep this host alive until ordinary queue recovery
    /// has loaded that outbox into the recorded replacement session.
    pub provider_queue_recovery_needed: bool,
    pub transcript_durability_frozen: bool,
    pub transcript_recovery_retry: HostTranscriptRecoveryRetry,
    pub workspace_observation_sender: SyncSender<WorkspaceObservationResult>,
    pub workspace_observation_receiver: Receiver<WorkspaceObservationResult>,
    pub workspace_observation_pending: Option<HostWorkspaceObservationPending>,
    pub next_workspace_observation_serial: u64,
    /// Whether this host has looked, since it started, at whether a done
    /// mark waiting for the chat's work to land can be filled. It looks
    /// again whenever an observation changes what the chat holds.
    pub done_landing_checked: bool,
    pub refresh_before_dispatch: bool,
    /// Quiet spell after turn end while the provider still reports background tasks; bounds how
    /// long that report keeps the chat counted as working.
    pub background_quiescence: Option<BackgroundQuiescence>,
    pub automatic_sync_sender: SyncSender<AutomaticProtocolSyncResult>,
    pub automatic_sync_receiver: Receiver<AutomaticProtocolSyncResult>,
    pub automatic_sync_pending: Option<AutomaticProtocolSyncPending>,
    pub automatic_sync_requested: bool,
    /// Last merge-manager revision reported by a frontend (never cleared by guardian probes).
    /// Compared against observed HEAD so older-commit reports are harmless once the chat commits
    /// again.
    pub merge_accepted_revision: Option<String>,
    /// Whether a frontend that reads the manager has supplied the sidebar's
    /// current derived stage, and that stage when it has one. Unknown is
    /// conservative: provider capacity alone may not restart accepted work.
    pub merge_indicator_observed: bool,
    pub merge_indicator: Option<ChatMergeIndicator>,
    pub next_usage_limit_check: Instant,
    /// Last wait, fixed decision and capacity announcement, to log transitions
    /// without repeating an unchanged decision on every usage refresh.
    pub usage_resume_diagnostic: Option<(crate::UsageLimitWait, &'static str, bool)>,
    pub next_automatic_sync_attempt: Instant,
    pub next_workspace_refresh: Instant,
    pub asset_repository_list: super::AssetRepositoryListFollow,
    pub preview_probe_sender: Sender<PreviewProbeResult>,
    pub preview_probe_receiver: Receiver<PreviewProbeResult>,
    pub preview_probe_pending: Option<(String, String)>,
    pub next_preview_liveness_check: Instant,
    pub pending_diagnostic: Option<PendingDiagnosticConsent>,
    /// Once a backend-turn request is denied, that same turn cannot create
    /// another prompt. This enforces the no-reprompt rule independently of
    /// whether the requesting model follows its written instructions.
    pub denied_diagnostic_turn: Option<DiagnosticTurnBinding>,
    /// The chat this chat's agent has asked to prepare, while the person has
    /// not answered. Nothing is created from it until they do.
    pub pending_prepared_chat: Option<PendingPreparedChatConsent>,
    /// The one owner of provider suspension and its retained recovery evidence.
    pub suspension: super::suspension::SuspensionController,
    /// This chat's part in questions and messages between chats, as kept
    /// beside its log.
    pub question_routing: crate::question_routing::QuestionRoutingRecord,
    /// Parent messages handed over by a window but not yet delivered to the agent. The window
    /// resends them on every request until persisted, so this need not outlive the host.
    pub pending_parent_messages: Vec<crate::question_routing::ParentMessage>,
    /// The messages from the parent the last snapshot request handed over,
    /// which are the only ones this host reports as handed to its agent.
    pub offered_parent_messages: Vec<String>,
    /// Why the last attempt to hand the agent something about questions
    /// between chats failed, so the journal hears of each reason once.
    pub question_routing_problem: Option<String>,
    /// The waits this host ended and the routed messages it held back.
    pub wakes: crate::host::wake::WakeLedger,
    /// Per `(asking_chat, question)`, tracks turns finished at last notice/reminder and rest start
    /// after a later turn. Ephemeral per host run since only a running host watches its agent.
    pub question_rest:
        std::collections::BTreeMap<(String, String), crate::question_routing::HeldQuestionRest>,
    pub next_children_poll: std::time::Instant,
    pub children_retry: bool,
    /// The children's reported commits this chat's branch did not hold when
    /// last asked, beside the branch tips they were compared with.
    pub child_integration: super::children::ChildIntegrationMemory,
    /// The chats this one started, while the event loop follows the store.
    pub child_index: super::children::ChildIndex,
    /// What this host watches so that a request it does not force observes
    /// the workspace only once something the observation reads changed.
    pub observation_inputs: super::ObservationInputs,
    /// Why the standing Prepare-chat transaction last failed to advance, and
    /// the same for a raw-diagnostic transaction: both are retried on every
    /// tick, and the journal hears of each reason once.
    pub prepared_chat_problem: Option<String>,
    pub diagnostic_problem: Option<String>,
    /// What this chat is owed because a SeedDesk restart ended the work it
    /// was doing. Only a host running after that restart holds one, and it
    /// holds it until the message reaches the chat.
    pub restart_notice: Option<crate::DurableRestartNotice>,
    pub restart_notice_retry: HostProviderRecoveryRetry,
    /// What this host has told the chat about worktrees away from its branch.
    pub checkout_watch: super::checkout_watch::CheckoutWatch,
    pub keep_going: super::keep_going::KeepGoingRuntime,
    /// One frozen Full Repository soak request owned by this chat's broker.
    /// The broker persists it; the host only projects and decides its card.
    pub pending_soak: Option<SoakConsentWire>,
    /// Host-side projection of what this exact revision owes the Flake Gate; selection, marks, and
    /// runs are owned by the Flake Gate itself.
    pub flake_gate: Option<FlakeGateWire>,
    pub flake_gate_polled: Instant,
    pub flake_gate_notice: Option<(String, String)>,
    /// Which of the projection's rows `make check` still requires once a
    /// landing moved the chat's bases (`host/runtime/flake_gate.rs`).
    pub flake_replan: super::flake_gate::FlakeReplan,
    /// Account the provider started on (when multiple exist), retained after exit so the next
    /// provider reuses it unless exhausted; initialized from the chat's account record.
    pub provider_account: Option<crate::ChatHostAccountWire>,
    /// This chat's interactive VM lease. Every transition below happens on
    /// this one serial loop, which is what makes a grant racing an archive
    /// two ordinary sequential statements rather than a race.
    pub vm: vm_lease::VmLeaseManager,
    pub vm_worker: Option<vm_controller::VmWorkerHandle>,
    pub vm_event_sender: Sender<vm_controller::VmWorkerEvent>,
    pub vm_events: Receiver<vm_controller::VmWorkerEvent>,
    pub vm_lifecycle_sender: SyncSender<vm_controller::VmLifecycleJob>,
    pub vm_lifecycle_requests: Receiver<vm_controller::VmLifecycleJob>,
    /// A fresh reprovision waits until the old QEMU process has actually been
    /// reaped and its slot released before starting this profile.
    pub vm_boot_after_stop: Option<(vm_bridge::VmProfile, String)>,
    /// Pins the exact bundle descriptor for as long as the current worker can
    /// resolve its `/proc/<host>/fd/...` path.
    pub vm_artifact_guard: Option<Arc<ProtectedArtifactDirectory>>,
    /// Where this chat's durable VM run record and scratch live, inside its
    /// recorded private storage which every agent sandbox masks.
    pub vm_state_directory: PathBuf,
    /// A store invalidation owns one read of the durable archive marker.
    /// An unrelated provider event does not reread an unchanged marker.
    pub vm_archive_dirty: bool,
    /// Lease, bundle state, and cached workspace identity last published to the portal gateway.
    /// Diagnostic builds and new commits can stale bundle state without changing the lease, so both
    /// must independently republish.
    pub vm_published_revision: Option<(u64, u64, String, bool)>,
    /// Pending scripted program for the first turn; keeps the model from starting on a program
    /// opening and is cleared once the program finishes or checkout divergence leaves only a model
    /// able to continue.
    pub scripted_first_turn: Option<ScriptedTurnRecord>,
    pub scripted_reconciliation: super::operations::scripted::ScriptedReconciliation,
    pub fleet_observation: Option<super::children::FleetObservation>,
    pub quarantine_snapshot: crate::quarantine::QuarantineSnapshotCache,
    #[cfg(test)]
    pub fleet_models_completion: Option<Arc<super::children::TestFleetModelCompletion>>,
}

impl ChatHostRuntime {
    pub(in crate::host::runtime) fn open(bootstrap: &ChatHostBootstrap) -> Result<Self> {
        Self::open_using(bootstrap, trusted_controller)
    }

    pub(in crate::host::runtime) fn open_using(
        bootstrap: &ChatHostBootstrap,
        controller: impl FnOnce() -> Result<PathBuf>,
    ) -> Result<Self> {
        ensure!(
            bootstrap.version == CHAT_HOST_BOOTSTRAP_VERSION,
            "chat-host bootstrap version mismatch"
        );
        ensure!(
            bootstrap.guardian_pid == unsafe { libc::getppid() } as u32,
            "chat host was not started by its declared guardian"
        );
        ensure!(
            uuid::Uuid::try_parse(&bootstrap.guardian_epoch).is_ok(),
            "chat-host guardian epoch is not a UUID"
        );
        ensure!(
            bootstrap.host_nonce.len() == CHAT_HOST_NONCE_BYTES
                && bootstrap
                    .host_nonce
                    .bytes()
                    .all(|byte| { byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte) }),
            "chat-host nonce is not a bounded lowercase capability"
        );
        let store = ChatStore::open(&bootstrap.project_root)?;
        let usage_store = UsageStore::open(&bootstrap.project_root)?;
        let global_slot = claim_global_chat_host_slot(&store)?;
        let purpose = CrossProcessLockPurpose::ChatOwnershipHost;
        let claim = store
            .claim_chat_ownership(&bootstrap.identity, purpose)?
            .ok_or_else(|| store.chat_ownership_contention(&bootstrap.identity, purpose))?;
        validate_chat_host_recovery_fence(
            &store,
            &bootstrap.identity,
            bootstrap.expected_previous_owner_socket.as_deref(),
        )?;
        // A host rebuilt after a crash follows its predecessor's killed
        // processes so closely that the kernel may not have finished them.
        let process_exclusion = if bootstrap.expected_previous_owner_socket.is_some() {
            store.claim_chat_process_exclusion_after_crash(&bootstrap.identity)?
        } else {
            store.probe_chat_process_exclusion(&bootstrap.identity)?
        }
        .context(
            "the previous chat host's provider, build, or cleanup process tree is still exiting",
        )?;

        super::super::stop::finish_stopped_host(&store, &bootstrap.identity)?;
        // The reason is the root cause and the sentence its context, so the
        // error reads as before while the host can still name the reason.
        let damaged = |what: &'static str| {
            anyhow::Error::new(ChatStartupRefusalReason::RecordDamaged).context(what)
        };
        let loaded = open_chat_log(&store.log_path(&bootstrap.identity))?
            .ok_or_else(|| damaged("hosted chat has no complete identity record"))?;
        if loaded.header.uuid != bootstrap.identity {
            return Err(damaged(
                "host bootstrap identity does not match its durable transcript",
            ));
        }
        ensure!(
            !loaded.tail.corrupt && loaded.tail.pending.is_empty(),
            "hosted chat transcript is not completely valid"
        );
        let LoadedChatLog {
            header,
            agent,
            solo,
            messages,
            usage_limit,
            host_command_index,
            classification_notice_revisions,
            transcript_base,
            past_transcript_marks,
            truncated_transcript_ordinals,
            has_agent_input_ever,
            has_spoken_ever,
            has_answered_ever,
            has_replied_ever,
            spoken_title,
            transcript_messages_total,
            tail: _,
        } = loaded;
        let mut recorder = store.open_recorder(&bootstrap.identity)?;
        let (activity_recorder, activity) =
            store.open_or_create_activity_recorder(&bootstrap.identity)?;
        let chat_id = header.chat;
        let workspace_was_materialized = if header.workspace_deferred {
            store
                .read_chat_workspace_materialized(&bootstrap.identity)
                .context("read the chat's workspace materialization boundary")?
        } else {
            true
        };
        let materializing_deferred_workspace =
            header.workspace_deferred && !workspace_was_materialized;
        let lifecycle = store
            .claim_workspace_lifecycle(
                &bootstrap.identity,
                CrossProcessLockPurpose::WorkspaceStorageMigration,
            )?
            .context("the chat workspace is being changed")?;
        let (canonical_root, common) = resolve_canonical_repository(&bootstrap.project_root)?;
        // Must validate private base before orphan reaping or storage activation creates, chmods,
        // or deletes files.
        if let Err(error) = ChatWorkspace::recorded_location_in_trusted_base(
            &canonical_root,
            &common,
            &bootstrap.identity,
            &header.worktree,
            &header.branch,
        ) {
            end_waits_for_refused_start(&store, &mut recorder, &bootstrap.identity, &error);
            return Err(error);
        }
        // Ownership and process exclusion are held across recovery and routing.
        // A corrupt record remains evidence and prevents migration.
        for artifact in seeddesk_workflow::worktree_storage::artifacts::chat_artifacts(
            &common,
            &bootstrap.identity,
        )? {
            if artifact.record && artifact.path.extension().is_some_and(|s| s == "json") {
                if let Some(record) = vm_controller::read_vm_run_record(&artifact.path)? {
                    vm_controller::reap_orphan_vm(&record, &artifact.path)?;
                }
            }
        }
        seeddesk_workflow::worktree_storage::artifacts::activate_chat_storage(
            &common,
            &header.worktree,
            &bootstrap.identity,
        )?;
        drop(lifecycle);
        let process_presence = ChatHostProcessLease::install(process_exclusion)?;
        let workspace_started = seeddesk_core::clock::measurement();
        let workspace = if header.worktrees_on_demand {
            ChatWorkspace::open_stored_directory(&store, &bootstrap.project_root, &header)
        } else {
            ChatWorkspace::attach_recreate_or_materialize(
                &bootstrap.project_root,
                &bootstrap.identity,
                &header.worktree,
                &header.branch,
                &header.base_branch,
                &header.base_oid,
                materializing_deferred_workspace,
            )
        };
        let workspace = match workspace {
            Ok(workspace) => workspace,
            Err(error) => {
                end_waits_for_refused_start(&store, &mut recorder, &bootstrap.identity, &error);
                return Err(error);
            }
        };
        // Returns clean checkouts to the chat's branch and records all departures. Non-fatal on
        // error so startup never blocks; the first workspace observation re-reads the same state.
        let checkout_departures =
            crate::return_chat_checkouts(&workspace).unwrap_or_else(|error| {
                let _ = diagnostic_line(format!(
                    "mutator_checkout_return_failed chat={} reason={}\n",
                    bootstrap.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                Vec::new()
            });
        if materializing_deferred_workspace {
            store
                .write_chat_workspace_materialized(&bootstrap.identity)
                .and_then(|()| store.ensure_sidecars_durable())
                .context("record the completed deferred chat workspace")?;
            let _ = diagnostic_timing(format!(
                "mutator_deferred_workspace_materialized chat={} elapsed_ms={}\n",
                bootstrap.identity,
                elapsed_milliseconds(workspace_started)
            ));
        }
        // Reclaim scratch while holding the exclusive fence, before downgrading or spawning
        // broker/provider.
        crate::gate::diagnostic_inputs::reclaim_scratch(
            &workspace.private_state_directory,
            &workspace.identity,
        )?;
        let ownership = ChatOwnership {
            store: store.clone(),
            _claim: claim,
        };
        let executables = bootstrap.executables();
        let trusted_controller = controller()?;
        let mut core = ConversationCore::new(agent);
        let spend = store.load_chat_spend(&bootstrap.identity);
        core.spend = spend.spend;
        core.spend_persisted = spend.persisted;
        core.spend_provider_baselines = spend.provider_baselines;
        core.spend_availability = spend.availability;
        core.spend_availability_known = true;
        core.solo = solo;
        core.messages = messages;
        core.usage_limit = usage_limit;
        core.capacity_refusals = usage_limit.map_or(0, UsageLimitWait::capacity_attempts);
        core.host_command_index = host_command_index;
        core.classification_notice_revisions = classification_notice_revisions;
        core.transcript_base = transcript_base;
        core.past_transcript_marks = past_transcript_marks;
        core.truncated_transcript_ordinals = truncated_transcript_ordinals;
        core.has_agent_input_ever = has_agent_input_ever;
        core.has_spoken_ever = has_spoken_ever;
        core.has_answered_ever = has_answered_ever;
        core.has_replied_ever = has_replied_ever;
        core.spoken_title = spoken_title;
        core.transcript_messages_total = transcript_messages_total;
        core.duplicated_from = header.duplicated_from.clone().map(|source| DuplicatedFrom {
            source,
            messages: header.duplicated_messages.unwrap_or_default(),
        });
        core.repair = header.repair.clone();
        core.quarantine_review = store.is_quarantined_or_unreadable(&bootstrap.identity);
        core.recorder = Some(recorder);
        if core.quarantine_review && core.usage_limit.is_some_and(crate::account_handover_wait) {
            core.end_usage_limit(
                "This review no longer continues by itself. Write to it to go on.".to_owned(),
            );
        }
        core.questions = crate::questions::QuestionBook::open(&store, &bootstrap.identity)?;
        core.activity = activity;
        core.activity_recorder = Some(activity_recorder);
        core.activity_chat_identity = Some(bootstrap.identity.clone());
        core.interrupt_all_provider_activities()?;
        let mut diagnostic_transaction = store.read_diagnostic_request(&bootstrap.identity)?;
        if let Some(transaction) = diagnostic_transaction.as_mut() {
            ensure!(
                transaction.source_agent == agent,
                "diagnostic transaction source agent does not match its transcript"
            );
            if matches!(
                transaction.state,
                DurableDiagnosticState::Awaiting {
                    requester_paused: false
                }
            ) {
                // The old host and its blocking provider call are both gone.
                // That ends the wait route, never the durable consent card.
                transaction.state = DurableDiagnosticState::Awaiting {
                    requester_paused: true,
                };
                transaction.consent.requester_paused = true;
                store.write_diagnostic_request(&bootstrap.identity, transaction)?;
                store.ensure_sidecars_durable()?;
            }
            store.restore_diagnostic_source_session(transaction)?;
        }
        let mut prepared_chat_transaction =
            store.read_prepared_chat_request(&bootstrap.identity)?;
        if let Some(transaction) = prepared_chat_transaction.as_mut() {
            ensure!(
                transaction.source_agent == agent,
                "Prepare-chat transaction source agent does not match its transcript"
            );
            if matches!(
                transaction.state,
                DurablePreparedChatState::Awaiting {
                    requester_paused: false
                }
            ) {
                // The predecessor host and provider are gone before this
                // process acquired exclusion. Persist that recovered fact
                // before exposing a card or starting any replacement.
                transaction.state = DurablePreparedChatState::Awaiting {
                    requester_paused: true,
                };
                transaction.consent.requester_paused = true;
                store.write_prepared_chat_request(&bootstrap.identity, transaction)?;
                store.ensure_sidecars_durable()?;
            }
            store.restore_prepared_chat_source_session(transaction)?;
        }
        ensure!(
            diagnostic_transaction.is_none() || prepared_chat_transaction.is_none(),
            "chat records two provider-blocking trusted-card transactions"
        );
        let suspension =
            super::suspension::SuspensionController::recover(&store, &bootstrap.identity);
        // A window hands this host questions between chats only once it can
        // tell this very process reads them.
        if let Some(start_ticks) = crate::vm_controller::process_start_ticks(std::process::id()) {
            if let Err(error) = store.write_question_routing_host(
                &bootstrap.identity,
                std::process::id(),
                start_ticks,
            ) {
                let _ = diagnostic_line(format!(
                    "mutator_question_routing_host_unmarked chat={} reason={}\n",
                    bootstrap.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
        // A record that cannot be read costs the chat its questions between
        // chats, never the chat: a window offers what it still holds again.
        let question_routing = store
            .read_question_routing(&bootstrap.identity)
            .unwrap_or_else(|error| {
                let _ = diagnostic_line(format!(
                    "mutator_question_routing_unreadable chat={} reason={}\n",
                    bootstrap.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                None
            })
            .unwrap_or_default();
        // A wait for other chats to land holds the provider exactly as a
        // gate wait does: only the wait's own ending resumes it.
        let gate_wait_pauses_provider = suspension.owns_provider();
        let diagnostic_pauses_provider = diagnostic_transaction.is_some();
        let prepared_chat_pauses_provider = prepared_chat_transaction.is_some();
        // A chat a restart interrupted is started for the message that says
        // so. Hold its provider until that message is durably queued, so the
        // model is resumed with it rather than beside it.
        let restart_notice = super::recover_restart_notice(
            &store,
            &bootstrap.identity,
            crate::current_seeddesk_session().as_deref(),
            diagnostic_pauses_provider || prepared_chat_pauses_provider,
        );
        let restart_notice_pauses_provider = restart_notice.is_some();
        // The program owns only its opening. Reconcile its durable finish
        // before deciding whether the surviving queue should start a model.
        let mut scripted_first_turn = store.read_chat_scripted_turn(&bootstrap.identity)?;
        let mut scripted_reconciliation =
            super::operations::scripted::ScriptedReconciliation::default();
        let scripted_queue_recovery = if let Some(record) = scripted_first_turn.as_mut() {
            match super::operations::scripted::reconcile_scripted_queue(
                &store,
                &bootstrap.identity,
                &mut core,
                &workspace.path,
                record,
            ) {
                Ok(recovery) => recovery,
                Err(error) => {
                    scripted_reconciliation.note_scripted_reconciliation_failure(
                        &mut core,
                        &bootstrap.identity,
                        &error,
                        false,
                    );
                    false
                }
            }
        } else {
            false
        };
        let queue_recovery = chat_host_queue_recovery(
            &store,
            &bootstrap.identity,
            agent,
            core.transcript_messages_total,
        )?;
        let duplicate_pending = core.pending_duplicate_prefix().is_some();
        // Fail-closed invariant: an unreadable scripted-turn record errors rather than degrading to
        // `None`, so a chat prepared for a program never starts its model on that opening.
        let retained_transaction_session = diagnostic_transaction
            .as_ref()
            .map(|transaction| transaction.source_session.clone())
            .or_else(|| {
                prepared_chat_transaction
                    .as_ref()
                    .map(|transaction| transaction.source_session.clone())
            });
        let recorded_session = match (agent, retained_transaction_session) {
            (ChatAgent::Single { .. }, Some(session)) => Some(session),
            (ChatAgent::Mixed, _) => None,
            (ChatAgent::Single { .. }, None) if !core.has_agent_input() => {
                store.clear_agent_session(&bootstrap.identity)?;
                None
            }
            (ChatAgent::Single { .. }, None) if duplicate_pending => {
                store.read_agent_session(&bootstrap.identity)?
            }
            (ChatAgent::Single { .. }, None) => {
                match store.read_agent_session(&bootstrap.identity)? {
                    Some(session) => Some(session),
                    // Missing backend session is valid only before any model has answered (scripted
                    // first turn or unopened solo); otherwise refuse rather than reopening fresh
                    // and silently dropping prior model context.
                    None if !core.has_answered() || core.solo_conversation_unopened() => None,
                    None => bail!("hosted spoken chat records no provider conversation"),
                }
            }
        };
        // If a model session already exists, clear any leftover scripted-first-turn record here—the
        // sole place knowing both—so a later host can never rerun the opening program.
        let scripted_first_turn = match (scripted_first_turn, &recorded_session) {
            (Some(_), Some(_)) => {
                if let Err(error) = store.clear_chat_scripted_turn(&bootstrap.identity) {
                    let _ = diagnostic_line(format!(
                        "mutator_scripted_turn_record_unspent chat={} reason={}\n",
                        bootstrap.identity,
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                }
                None
            }
            (record, _) => record,
        };
        // Downgrade the same open-file description without an unlock gap before exposing broker or
        // provider.
        process_presence.downgrade_to_presence()?;
        let mut merge_only_host = false;
        let retired_provider = agent.is_retired_provider();
        let session = match (&recorded_session, agent) {
            (Some(recorded), _) => {
                let mut opened = ChatSession::open(chat_id, agent, workspace, ownership)?;
                let holds_dormant_build = chat_host_may_restore_without_provider(
                    queue_recovery,
                    opened.build_readiness,
                    &opened.workspace_assessment.eligibility,
                );
                let restore_without_provider = bootstrap.provider_deferred
                    || retired_provider
                    || diagnostic_pauses_provider
                    || prepared_chat_pauses_provider
                    || gate_wait_pauses_provider
                    || restart_notice_pauses_provider
                    || holds_dormant_build
                    || core.usage_limit.is_some();
                if restore_without_provider {
                    merge_only_host = bootstrap.provider_deferred
                        && !retired_provider
                        && !diagnostic_pauses_provider
                        && !prepared_chat_pauses_provider
                        && !gate_wait_pauses_provider
                        && !restart_notice_pauses_provider
                        && !holds_dormant_build
                        && core.usage_limit.is_none();
                    opened.retains_dormant_build = true;
                    opened
                } else {
                    let identity = core
                        .single_agent_identity(&opened.workspace.identity)?
                        .context("a mixed chat records no single conversation to take up")?;
                    opened.run_agent_for(
                        &mut core,
                        identity,
                        &executables,
                        AgentLaunch::Resume(recorded),
                    )?;
                    opened
                }
            }
            (None, ChatAgent::Single { .. }) if bootstrap.provider_deferred => {
                let mut opened = ChatSession::open(chat_id, agent, workspace, ownership)?;
                merge_only_host = !retired_provider;
                opened.retains_dormant_build = true;
                opened
            }
            (None, ChatAgent::Single { .. }) => {
                // Restoring a dormant chat only for its retained build must not start a model, or a
                // chat stopped before speaking would resurrect on the next workspace observation;
                // only writing to it starts the model.
                let mut opened = ChatSession::open(chat_id, agent, workspace, ownership)?;
                let holds_dormant_build = chat_host_may_restore_without_provider(
                    queue_recovery,
                    opened.build_readiness,
                    &opened.workspace_assessment.eligibility,
                );
                if retired_provider
                    || holds_dormant_build
                    || scripted_first_turn.is_some()
                    || diagnostic_pauses_provider
                    || prepared_chat_pauses_provider
                    || gate_wait_pauses_provider
                    || restart_notice_pauses_provider
                    || core.usage_limit.is_some()
                {
                    opened.retains_dormant_build = true;
                    opened
                } else {
                    let identity = core
                        .single_agent_identity(&opened.workspace.identity)?
                        .context("a mixed chat cannot start a single-agent conversation")?;
                    opened.run_agent_for(&mut core, identity, &executables, AgentLaunch::Start)?;
                    opened
                }
            }
            (None, ChatAgent::Mixed) => {
                let mut opened = ChatSession::attach_mixed(chat_id, workspace, ownership)?;
                if !diagnostic_pauses_provider
                    && !prepared_chat_pauses_provider
                    && !gate_wait_pauses_provider
                    && !restart_notice_pauses_provider
                    && core.usage_limit.is_none()
                {
                    if let ChatHostQueueRecovery::Mixed(model) = queue_recovery {
                        if !model.is_retired_provider() {
                            let recorded = opened
                                .roster
                                .as_ref()
                                .and_then(|roster| roster.session(model));
                            let launch = recorded
                                .as_ref()
                                .map_or(AgentLaunch::Start, AgentLaunch::Resume);
                            opened.run_agent_for(
                                &mut core,
                                AgentIdentity::of_mixed_member(model, &opened.workspace.identity)?,
                                &executables,
                                launch,
                            )?;
                            // The queued handover gives this model the turn, as
                            // the person's handover would.
                            core.voice = Some(model);
                        }
                    }
                }
                opened
            }
        };
        ensure!(
            session.id == chat_id,
            "hosted chat session number diverged from its durable transcript"
        );
        let resume_diagnostic = resumed_chat_diagnostic_line(
            bootstrap.resuming_stored_chat && session.runner.is_some(),
            &bootstrap.identity,
            agent,
            recorded_session.as_ref(),
            &session.workspace.path,
            &session.workspace.branch,
        );
        core.status = if let Some(wait) = core.usage_limit {
            wait.status()
        } else if session.runner.is_some() {
            ChatStatus::Connecting
        } else {
            ChatStatus::Ready
        };
        let durable_stop = store
            .read_owner_record(&bootstrap.identity)?
            .and_then(|record| record.last_stop);
        let mut host = HostedChat::new(session);
        let pending_soak = host.session.build_broker.soak_controller.pending_consent();
        if let Some(stop) = durable_stop {
            host.restore_durable_stop(stop);
        }
        // Bind the IPC endpoint before publishing the active owner record; no fallible setup may
        // occur after owner publication until the guardian's Snapshot readiness boundary.
        let ipc = ChatHostIpcServer::start(
            &store,
            &bootstrap.ipc_socket_name,
            &bootstrap.guardian_epoch,
            &bootstrap.host_nonce,
            Arc::clone(host.session.build_broker.vm_gateway()),
        )?;
        let owner = GuardianHostedChatDescriptor {
            identity: bootstrap.identity.clone(),
            guardian_epoch: bootstrap.guardian_epoch.clone(),
            host_nonce: bootstrap.host_nonce.clone(),
            ipc_socket_name: bootstrap.ipc_socket_name.clone(),
            host_pid: std::process::id(),
        };
        validate_host_descriptor(owner.clone(), &bootstrap.identity)?;
        durably_activate_chat_owner(&store, &bootstrap.identity, &owner)?;
        if let Some(line) = resume_diagnostic {
            let _ = diagnostic_line(line);
        }
        let (workspace_observation_sender, workspace_observation_receiver) = mpsc::sync_channel(1);
        let (automatic_sync_sender, automatic_sync_receiver) = mpsc::sync_channel(1);
        let (preview_probe_sender, preview_probe_receiver) = mpsc::channel();
        let (vm_event_sender, vm_events) = mpsc::channel();
        let (vm_lifecycle_sender, vm_lifecycle_requests) = mpsc::sync_channel(2);
        // A VM never outlives its owning host; unconditionally reap any prior run record here so
        // unarchive, resume, and crash recovery can never resurrect an orphan VM.
        let vm_state_directory =
            vm_controller::vm_state_directory(&host.session.workspace.private_state_directory)?;
        let vm_paths = vm_controller::vm_run_paths(&vm_state_directory, &bootstrap.identity);
        if let Ok(Some(record)) = vm_controller::read_vm_run_record(&vm_paths.record) {
            match vm_controller::reap_orphan_vm(&record, &vm_paths.record) {
                Ok(true) => {
                    let _ = diagnostic_line(format!(
                        "mutator_vm_orphan_reaped chat={} epoch={} slot={}\n",
                        bootstrap.identity, record.epoch, record.slot
                    ));
                }
                Ok(false) => {}
                Err(error) => {
                    let _ = diagnostic_line(format!(
                        "mutator_vm_orphan_reap_failed chat={} error={error:#}\n",
                        bootstrap.identity
                    ));
                }
            }
        }
        let mut vm = vm_lease::VmLeaseManager::new();
        // Archive state is durable and authoritative, and it is read before
        // anything can ask for a VM rather than after.
        vm.set_archived(store.read_chat_archived(&bootstrap.identity));
        let provider_account = super::recorded_provider_account(&store, &bootstrap.identity, &core);
        // A retained capacity wait starts its own provider only once the
        // account has room. Other deferred hosts must not strand their outbox.
        let deferred_outbox_recovery = bootstrap.provider_deferred && core.usage_limit.is_none();
        // A Stop the transcript recorded still holds for a new host.
        let person_stopped_at = super::person_stop_in(&core);
        let quarantine_snapshot = crate::quarantine::QuarantineSnapshotCache::open(
            &store,
            &host.session.workspace.canonical_root,
            &bootstrap.identity,
        );
        Ok(Self {
            published_projection: None,
            last_tick_started: seeddesk_core::clock::behaviour(),
            last_tick_wall_unix_ms: crate::host::wire::REQUEST_LIFETIME.wall_unix_millis(),
            _global_slot: global_slot,
            _process_presence: Some(process_presence),
            host,
            core,
            executables,
            usage_store,
            trusted_controller,
            guardian_epoch: bootstrap.guardian_epoch.clone(),
            resuming_stored_chat: bootstrap.resuming_stored_chat,
            merge_only_host,
            revision: 1,
            wire_receipts: ChatHostWireReceipts::default(),
            owner,
            ipc,
            handover_preparation: None,
            retarget_preparation: None,
            hunt_authority_veto: false,
            shutdown_requested_at: None,
            shutdown_finalized: false,
            owner_release_retry: OwnerReleaseRetry::default(),
            provider_recovery_retry: HostProviderRecoveryRetry::default(),
            restart_notice_retry: HostProviderRecoveryRetry::default(),
            checkout_watch: super::checkout_watch::CheckoutWatch::starting_with(
                checkout_departures,
            ),
            keep_going: super::keep_going::KeepGoingRuntime::new(),
            provider_queue_recovery_needed: (deferred_outbox_recovery
                || scripted_queue_recovery
                || diagnostic_pauses_provider
                || prepared_chat_pauses_provider
                || restart_notice_pauses_provider)
                && queue_recovery != ChatHostQueueRecovery::None,
            transcript_durability_frozen: false,
            transcript_recovery_retry: HostTranscriptRecoveryRetry::default(),
            workspace_observation_sender,
            workspace_observation_receiver,
            workspace_observation_pending: None,
            next_workspace_observation_serial: 1,
            done_landing_checked: false,
            refresh_before_dispatch: false,
            background_quiescence: None,
            automatic_sync_sender,
            automatic_sync_receiver,
            automatic_sync_pending: None,
            automatic_sync_requested: false,
            merge_accepted_revision: None,
            merge_indicator_observed: false,
            merge_indicator: None,
            next_usage_limit_check: seeddesk_core::clock::behaviour(),
            usage_resume_diagnostic: None,
            next_automatic_sync_attempt: seeddesk_core::clock::behaviour(),
            next_workspace_refresh: seeddesk_core::clock::behaviour(),
            asset_repository_list: super::AssetRepositoryListFollow::new(),
            preview_probe_sender,
            preview_probe_receiver,
            preview_probe_pending: None,
            next_preview_liveness_check: seeddesk_core::clock::behaviour(),
            // The predecessor connection is gone. Its exact snapshot and
            // destination binding come from the private durable envelope;
            // every later outcome therefore takes the recovery route.
            pending_diagnostic: diagnostic_transaction.map(|durable| PendingDiagnosticConsent {
                wire: durable.consent.clone(),
                snapshot: Arc::new(durable.snapshot.clone()),
                reply: None,
                user_attachment: false,
                durable: Some(durable),
                delivered: Arc::new(AtomicBool::new(false)),
                live_outcome_sent_at: None,
            }),
            denied_diagnostic_turn: None,
            // A transaction recovered from its sidecar has no call left to
            // answer into: the process that made it did not survive whatever
            // this host is starting after. It takes the durable route.
            pending_prepared_chat: prepared_chat_transaction.map(|durable| {
                PendingPreparedChatConsent {
                    durable,
                    reply: None,
                    delivered: Arc::new(AtomicBool::new(false)),
                    live_outcome_sent_at: None,
                }
            }),
            suspension,
            question_routing,
            pending_parent_messages: Vec::new(),
            offered_parent_messages: Vec::new(),
            question_routing_problem: None,
            wakes: crate::host::wake::WakeLedger::new(person_stopped_at),
            question_rest: Default::default(),
            next_children_poll: seeddesk_core::clock::behaviour(),
            children_retry: false,
            child_integration: Default::default(),
            child_index: Default::default(),
            observation_inputs: super::ObservationInputs::unwatched(),
            prepared_chat_problem: None,
            diagnostic_problem: None,
            restart_notice,
            pending_soak,
            flake_gate: None,
            flake_gate_polled: seeddesk_core::clock::behaviour(),
            flake_gate_notice: None,
            flake_replan: Default::default(),
            provider_account,
            vm,
            vm_worker: None,
            vm_event_sender,
            vm_events,
            vm_lifecycle_sender,
            vm_lifecycle_requests,
            vm_boot_after_stop: None,
            vm_artifact_guard: None,
            vm_state_directory,
            vm_archive_dirty: true,
            vm_published_revision: None,
            scripted_first_turn,
            scripted_reconciliation,
            fleet_observation: None,
            quarantine_snapshot,
            #[cfg(test)]
            fleet_models_completion: None,
        })
    }
}

/// Clear non-transient parking waits on startup refusal so chats do not appear parked forever;
/// transient capacity refusals keep their wait because the window retries them. Best-effort since
/// startup fails either way.
pub(in crate::host::runtime) fn end_waits_for_refused_start(
    store: &ChatStore,
    recorder: &mut crate::TranscriptRecorder,
    identity: &str,
    error: &anyhow::Error,
) {
    let Some(reason) = error
        .downcast_ref::<ChatStartupRefusalReason>()
        .copied()
        .filter(|reason| *reason != ChatStartupRefusalReason::Capacity)
    else {
        return;
    };
    if let Err(problem) =
        super::gate_wait::end_gate_wait_for_refused_start(store, recorder, identity, reason)
    {
        let _ = diagnostic_line(format!(
            "mutator_refused_start_wait_not_ended chat={identity} reason={}\n",
            serde_json::to_string(&format!("{problem:#}")).unwrap_or_default()
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_deferred_host_recovers_an_unspent_continuation_without_a_notice_or_wait() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, host, mut chat) = test_hosted_single_chat(786);
        let store = host.session.ownership.store.clone();
        let identity = host.session.workspace.identity.clone();
        chat.apply_and_record(crate::TranscriptRecord::User {
            item: Some("user:opening".into()),
            text: "Finish the requested work.".into(),
            at_unix_ms: None,
        });
        let queued = crate::QueuedMessageRecord::Instruction {
            item: "gate-result:unspent".into(),
            text: "The gate finished. Continue the task.".into(),
            recorded: false,
            prompt: None,
            carried: Vec::new(),
            dispatch_unknown: crate::ProviderDispatchState::Ready,
        };
        store
            .write_chat_queued(&identity, std::slice::from_ref(&queued))
            .unwrap();
        let executable = host.session.workspace.path.join("deferred-provider");
        seeddesk_atomic_file::write(
            &executable,
            "#!/bin/sh\nwhile IFS= read -r line; do :; done\n",
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let bootstrap = ChatHostBootstrap {
            version: CHAT_HOST_BOOTSTRAP_VERSION,
            guardian_pid: unsafe { libc::getppid() } as u32,
            guardian_epoch: "11111111-2222-4333-8444-555555555555".into(),
            host_nonce: "0123456789abcdef0123456789abcdef".into(),
            identity: identity.clone(),
            ipc_socket_name: "i-786-recovered.sock".into(),
            expected_previous_owner_socket: None,
            resuming_stored_chat: true,
            provider_deferred: true,
            project_root: host.session.workspace.canonical_root.clone(),
            codex: executable.clone(),
            claude: executable.clone(),
            pi: executable.clone(),
            gemini: executable,
            rediscover_provider_paths: false,
        };
        drop(chat);
        drop(host);
        let mut recovered =
            ChatHostRuntime::open_using(&bootstrap, || Ok(PathBuf::from("/bin/false"))).unwrap();
        assert!(recovered.host.session.runner.is_none());
        assert!(recovered.restart_notice.is_none());
        assert!(!recovered.provider_parked());
        assert!(recovered.recover_pending_provider_if_due());
        assert!(
            !recovered.recover_pending_provider_if_due(),
            "the same live provider is never replaced twice"
        );
        assert_eq!(recovered.host.session.durable_pending_message_count(), 1);
        assert_eq!(store.read_chat_queued(&identity).unwrap(), vec![queued]);
        recovered.host.session.stop(&mut recovered.core, true);
        assert!(store.read_chat_queued(&identity).unwrap().is_empty());
    }

    fn stored_chat_bootstrap(repository: &Path, identity: &str) -> ChatHostBootstrap {
        ChatHostBootstrap {
            version: CHAT_HOST_BOOTSTRAP_VERSION,
            guardian_pid: unsafe { libc::getppid() } as u32,
            guardian_epoch: "11111111-2222-4333-8444-555555555555".into(),
            host_nonce: "0123456789abcdef0123456789abcdef".into(),
            identity: identity.to_owned(),
            ipc_socket_name: "i-refused-start.sock".into(),
            expected_previous_owner_socket: None,
            resuming_stored_chat: true,
            provider_deferred: true,
            project_root: repository.to_path_buf(),
            codex: PathBuf::from("/bin/false"),
            claude: PathBuf::from("/bin/false"),
            gemini: PathBuf::from("/bin/false"),
            pi: PathBuf::from("/bin/false"),
            rediscover_provider_paths: false,
        }
    }

    fn refused_start(repository: &Path, identity: &str) -> Option<ChatStartupRefusalReason> {
        match ChatHostRuntime::open_using(&stored_chat_bootstrap(repository, identity), || {
            Ok(PathBuf::from("/bin/false"))
        }) {
            Ok(_) => panic!("the chat started"),
            Err(error) => error.downcast_ref::<ChatStartupRefusalReason>().copied(),
        }
    }

    fn old_layout_prepared_chat(
        repository: &Path,
        store: &ChatStore,
        chat: u64,
        identity: &str,
        branch: Option<String>,
    ) -> PathBuf {
        let plan = ChatWorkspace::plan_with_identity(repository, chat, identity).unwrap();
        store
            .create_recorder(&crate::TranscriptRecord::Created {
                schema: crate::CHAT_LOG_SCHEMA,
                uuid: identity.to_owned(),
                chat,
                agent: Some(ChatAgent::chosen(crate::AgentModel::CodexSol)),
                backend: None,
                model: None,
                branch: branch.unwrap_or(plan.branch),
                worktree: plan.path.clone(),
                base_branch: plan.base_branch,
                base_oid: plan.base_oid,
                workspace_deferred: true,
                worktrees_on_demand: false,
                created_unix_ms: 1,
                repair: None,
                duplicated_from: None,
                duplicated_messages: None,
                duplicate_request_id: None,
            })
            .unwrap();
        plan.path
    }

    #[test]
    fn a_chat_below_a_base_others_can_change_is_refused_before_its_storage_is_touched() {
        seeddesk_test_seal::seal_test!();
        let (temporary, repository) = test_repository();
        let store = ChatStore::open(&repository).unwrap();
        let common = repository.join(".git");
        let storage = crate::worktree_storage_directory(&repository).unwrap();
        let prepared = crate::guardian::create_dormant_prepared_chat(
            &repository,
            &store,
            31,
            ChatAgent::chosen(crate::AgentModel::CodexSol),
            "Start the work.".to_owned(),
            None,
        )
        .unwrap();
        let old_layout = "31313131313131313131313131313131";
        old_layout_prepared_chat(&repository, &store, 32, old_layout, None);
        let base = temporary.path();
        let private = fs::metadata(base).unwrap().permissions();
        fs::set_permissions(base, fs::Permissions::from_mode(0o777)).unwrap();
        for (chat, identity) in [(31, prepared.as_str()), (32, old_layout)] {
            assert_eq!(
                refused_start(&repository, identity),
                Some(ChatStartupRefusalReason::StorageNotPrivate),
                "chat {identity}"
            );
            assert!(fs::symlink_metadata(
                common
                    .join("seeddesk")
                    .join(seeddesk_workflow::worktree_storage::artifacts::LOCATION_DIRECTORY)
                    .join(format!("{identity}.json"))
            )
            .is_err());
            assert!(fs::symlink_metadata(storage.join(format!("chat-{chat}-{identity}"))).is_err());
        }
        fs::set_permissions(base, private).unwrap();
    }

    /// An old-layout chat whose record names another chat's branch is a
    /// damaged record on every layout, reported once instead of retried.
    #[test]
    fn an_old_layout_chat_recording_another_chats_branch_is_refused_as_damaged() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, repository) = test_repository();
        let store = ChatStore::open(&repository).unwrap();
        let identity = "33333333333333333333333333333333";
        let path = old_layout_prepared_chat(
            &repository,
            &store,
            33,
            identity,
            Some("mutator/44444444444444444444444444444444/chat-33".to_owned()),
        );
        assert_eq!(
            refused_start(&repository, identity),
            Some(ChatStartupRefusalReason::RecordDamaged)
        );
        assert!(fs::symlink_metadata(&path).is_err());
    }

    #[test]
    fn chat_host_session_number_always_comes_from_the_durable_header() {
        let source = include_str!("state.rs");
        let runtime = source
            .split_once("impl ChatHostRuntime {")
            .expect("chat-host runtime implementation")
            .1
            .split_once("\n}\n\n#[cfg(test)]")
            .expect("chat-host open ends before its structural tests")
            .0;
        assert!(runtime.contains("let chat_id = header.chat;"));
        for forbidden in ["ChatSession::open(1", "ChatSession::attach_mixed(1"] {
            assert!(
                !runtime.contains(forbidden),
                "chat-host startup substituted a window-local number: {forbidden}"
            );
        }
    }

    #[test]
    fn a_chat_hosted_only_for_its_retained_build_starts_no_provider() {
        let source = include_str!("state.rs");
        let runtime = source
            .split_once("impl ChatHostRuntime {")
            .expect("chat-host runtime implementation")
            .1
            .split_once("\n}\n\n#[cfg(test)]")
            .expect("chat-host open ends before its structural tests")
            .0;
        let nothing_to_resume = runtime
            .split_once("(None, ChatAgent::Single { .. }) => {")
            .expect("the arm opening a chat with no recorded conversation")
            .1
            .split_once("(None, ChatAgent::Mixed) => {")
            .expect("that arm ends where the mixed one begins")
            .0;
        assert!(
            nothing_to_resume.contains("chat_host_may_restore_without_provider("),
            "a dormant chat hosted again only to take its retained build up must start no \
             provider; without this a chat the person stopped before it ever spoke comes back \
             to life on the next ordinary workspace observation"
        );
    }

    #[test]
    fn quarantine_review_host_start_ends_saved_account_wait_while_ordinary_chat_keeps_it() {
        seeddesk_test_seal::seal_test!();
        for is_review in [true, false] {
            let (_temporary, host, mut chat) =
                test_hosted_single_chat_for(789, AgentModel::ClaudeOpus);
            let store = host.session.ownership.store.clone();
            let identity = host.session.workspace.identity.clone();
            let repository = host.session.workspace.canonical_root.clone();
            if is_review {
                store
                    .write_quarantine_record(
                        &identity,
                        &crate::store::QuarantineRecord {
                            schema: 1,
                            role: crate::store::QuarantineRole::CodeReview,
                            source: crate::store::QuarantineSource::ExternalBundle {
                                label: "Review".into(),
                            },
                            bundle_id: "fedcba9876543210fedcba9876543210".into(),
                            review_group_id: None,
                            model: AgentModel::ClaudeOpus.spec().key.into(),
                            created_unix_ms: 100,
                        },
                    )
                    .unwrap();
            }
            // Simulate a weekly wait saved by an older build before Quarantine
            // reviews stopped entering account waits.
            chat.fail_turn_for_usage(
                1,
                Backend::Claude,
                UsageLimitWindowKind::Weekly,
                "You've hit your weekly limit",
            );
            assert!(chat.usage_limit.is_some());
            drop(chat);
            drop(host);

            let bootstrap = stored_chat_bootstrap(&repository, &identity);
            let reopened =
                ChatHostRuntime::open_using(&bootstrap, || Ok(PathBuf::from("/bin/false")))
                    .unwrap();
            if is_review {
                assert!(reopened.core.quarantine_review);
                assert!(
                    reopened.core.usage_limit.is_none(),
                    "a Quarantine review's saved weekly wait must be ended on host start"
                );
                let last_text = reopened
                    .core
                    .messages
                    .last()
                    .map(|m| m.text.as_str())
                    .unwrap_or("");
                assert_eq!(
                    last_text,
                    "This review no longer continues by itself. Write to it to go on."
                );
            } else {
                assert!(!reopened.core.quarantine_review);
                assert!(
                    reopened.core.usage_limit.is_some(),
                    "an ordinary chat's saved weekly wait must stay"
                );
            }
        }
    }
}

#[cfg(test)]
#[path = "startup_scratch_tests.rs"]
mod startup_scratch_tests;

/// Stable lifecycle diagnostic emitted only when an isolated host actually starts a provider
/// (dormant builds do not qualify). Acceptance reads this independently of provider output to
/// distinguish resumed vs fresh conversations.
pub fn resumed_chat_diagnostic_line(
    provider_started: bool,
    identity: &str,
    agent: ChatAgent,
    session: Option<&AgentSession>,
    worktree: &Path,
    branch: &str,
) -> Option<String> {
    if !provider_started {
        return None;
    }
    let conversation = match (session, agent) {
        (Some(_), _) => "resumed",
        (None, ChatAgent::Single { .. }) => "started",
        (None, ChatAgent::Mixed) => "none",
    };
    Some(format!(
        "mutator_chat_resumed chat={identity} backend={} model={} session={} worktree={} branch={branch} conversation={conversation}\n",
        agent.diagnostic_backend(),
        agent.diagnostic_model(),
        session.map_or("none", |session| session.id.as_str()),
        worktree.display(),
    ))
}
