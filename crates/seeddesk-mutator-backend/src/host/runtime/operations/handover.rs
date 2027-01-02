use super::super::ChatHostRuntime;
use crate::{
    chat_host_wire_fingerprint, diagnostic_line, durable_host_command_operation,
    durable_retarget_operation, prepared_retarget_item, AgentIdentity, AgentLaunch, ChatAgent,
    ChatHostWireCommand, ChatHostWireRequest, ChatStatus, HostCommand, HostCommandRequest,
    MixedRoster, StableCommandSpeaker, StableUserOperation, TranscriptRecord,
};
use anyhow::{bail, ensure, Context, Result};

#[derive(Debug)]
pub struct HandoverProviderDisabled(pub crate::Backend);
impl std::fmt::Display for HandoverProviderDisabled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is disabled. Open Mutator Settings → Providers to set it up and enable it. This chat keeps its recorded model and conversation.", self.0.label())
    }
}
impl std::error::Error for HandoverProviderDisabled {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoverPreparation {
    Ready,
    ProviderExitPending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetargetPreparation {
    Ready,
    ProviderExitPending,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingHandoverPreparation {
    pub(in crate::host::runtime) request_id: String,
    pub(in crate::host::runtime) fingerprint: [u8; 32],
    /// Wire operation owning this preparation; manager delegations retry the delegation, not the
    /// internal Handover, so fence both.
    pub(in crate::host::runtime) command: HostCommand,
    retry_request_id: String,
    retry_fingerprint: [u8; 32],
    /// Renewed on exact retry; expiration still waits for child-exit proof before releasing the
    /// fence.
    pub deadline_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingRetargetPreparation {
    pub(in crate::host::runtime) request_id: String,
    pub(in crate::host::runtime) fingerprint: [u8; 32],
    pub(in crate::host::runtime) target: ChatAgent,
    /// Renewed on exact retry; expiration releases the fence only after original provider exit is
    /// proved.
    pub(in crate::host::runtime) deadline_unix_ms: u64,
}

impl PendingHandoverPreparation {
    pub fn authorizes(&self, request: &HostCommandRequest) -> bool {
        self.request_id == request.request_id && self.command == request.command
    }

    pub(in crate::host::runtime) fn admits_retry(&self, request: &ChatHostWireRequest) -> bool {
        self.retry_request_id == request.request_id
            && self.retry_fingerprint == chat_host_wire_fingerprint(&request.command)
    }

    pub(in crate::host::runtime) fn matches(&self, request: &ChatHostWireRequest) -> bool {
        self.request_id == request.request_id
            && self.fingerprint == chat_host_wire_fingerprint(&request.command)
    }
}

impl PendingRetargetPreparation {
    pub(in crate::host::runtime) fn matches(
        &self,
        request: &ChatHostWireRequest,
        target: ChatAgent,
    ) -> bool {
        self.request_id == request.request_id
            && self.fingerprint == chat_host_wire_fingerprint(&request.command)
            && self.target == target
    }
}

impl ChatHostRuntime {
    /// Retargeted is the replay commit point; prove the original provider gone and clear its
    /// unspoken session metadata before appending it.
    pub fn prepare_submission_agent(
        &mut self,
        request: &ChatHostWireRequest,
        target: ChatAgent,
    ) -> Result<RetargetPreparation> {
        let ChatHostWireCommand::Submit {
            text,
            agent: Some(requested_target),
        } = &request.command
        else {
            bail!("a prepared model change is not attached to a modelled submission")
        };
        ensure!(
            *requested_target == target,
            "a prepared model change disagrees with its submitted model"
        );
        let identity = self.host.session.workspace.identity.clone();
        let (item_prefix, item) = prepared_retarget_item(request);
        let recorded = if self.core.host_command_index.maybe_contains(&item_prefix) {
            durable_retarget_operation(
                &self.host.session.ownership.store.log_path(&identity),
                &identity,
                &item_prefix,
                &item,
                target,
            )?
        } else {
            StableUserOperation::Absent
        };
        match recorded {
            StableUserOperation::Exact => {
                if self.core.agent != target {
                    let submitted = HostCommandRequest {
                        personal_takeover: None,
                        request_id: request.request_id.clone(),
                        deadline_unix_ms: request.deadline_unix_ms,
                        durable_item: None,
                        command: HostCommand::Submit { text: text.clone() },
                    };
                    match durable_host_command_operation(
                        &self.host.session.ownership.store.log_path(&identity),
                        &identity,
                        submitted.item_scope(),
                        &submitted.item_prefix(),
                        &submitted.item(),
                        StableCommandSpeaker::User,
                        text,
                    )? {
                        StableUserOperation::Exact => {}
                        StableUserOperation::Conflict => {
                            bail!("this prepared opening conflicts with its durable submission")
                        }
                        StableUserOperation::Absent => {
                            bail!(
                                "the prepared model change was superseded before its opening was admitted"
                            )
                        }
                    }
                }
                if self
                    .retarget_preparation
                    .as_ref()
                    .is_some_and(|preparation| preparation.matches(request, target))
                {
                    self.retarget_preparation = None;
                }
                return Ok(RetargetPreparation::Ready);
            }
            StableUserOperation::Conflict => {
                bail!("this request UUID already names a different prepared model change")
            }
            StableUserOperation::Absent => {}
        }
        if target == self.core.agent {
            if self
                .retarget_preparation
                .as_ref()
                .is_some_and(|preparation| preparation.matches(request, target))
            {
                self.retarget_preparation = None;
            }
            return Ok(RetargetPreparation::Ready);
        }
        ensure!(
            !self.core.has_agent_input_ever,
            "a chat which already received agent input cannot change its model"
        );
        ensure!(
            self.core.background_tasks == 0
                && self.core.live_subordinate_agents == 0
                && self.host.session.durable_pending_message_count() == 0
                && !self.host.session.message_is_waiting(),
            "the prepared chat is not idle enough to change its model"
        );
        self.host
            .session
            .provider_settings
            .require_agent_enabled(target)?;
        if let Some(preparation) = self.retarget_preparation.as_mut() {
            ensure!(
                preparation.matches(request, target),
                "another exact prepared model change is still fencing its predecessor provider"
            );
            preparation.deadline_unix_ms =
                preparation.deadline_unix_ms.max(request.deadline_unix_ms);
        } else {
            self.retarget_preparation = Some(PendingRetargetPreparation {
                request_id: request.request_id.clone(),
                fingerprint: chat_host_wire_fingerprint(&request.command),
                target,
                deadline_unix_ms: request.deadline_unix_ms,
            });
        }
        if !self.host.session.release_runner(&mut self.core)? {
            return Ok(RetargetPreparation::ProviderExitPending);
        }

        let from = self.core.agent;
        let predecessor = self.host.session.runner.take();
        let store = self.host.session.ownership.store.clone();
        store
            .clear_agent_session(&identity)
            .context("forget the unspoken original provider conversation")?;
        store
            .clear_mixed_roster(&identity)
            .context("forget the unspoken original mixed-model roster")?;
        store
            .ensure_sidecars_durable()
            .context("fence the prepared chat's cleared provider state")?;

        self.host.session.roster = target.is_mixed().then(MixedRoster::empty);
        // Single-model retarget keeps the scripted first turn and only selects its fallback model;
        // mixed retarget drops the script and hands over.
        let program_keeps_the_first_turn = self.scripted_first_turn.is_some() && !target.is_mixed();
        let started = if program_keeps_the_first_turn {
            Ok(())
        } else {
            self.host.session.retains_dormant_build = false;
            match AgentIdentity::of_chat(target, &identity)? {
                Some(provider) => self.host.session.run_agent_for(
                    &mut self.core,
                    provider,
                    &self.executables,
                    AgentLaunch::Start,
                ),
                None => Ok(()),
            }
        };
        if let Err(error) = started {
            self.host.session.runner = predecessor;
            self.host.session.roster = from.is_mixed().then(MixedRoster::empty);
            self.retarget_preparation = None;
            return Err(error).context("start the selected provider");
        }
        drop(predecessor);

        ensure!(
            self.core.apply_and_record(TranscriptRecord::Retargeted {
                item,
                from,
                to: target,
            }),
            "the prepared model change could not be recorded durably"
        );
        self.core.voice = None;
        if target.is_mixed() {
            self.core.status = ChatStatus::Ready;
        } else if !program_keeps_the_first_turn {
            self.core.status = ChatStatus::Connecting;
        }
        // A chat whose program keeps the turn is left exactly as it stands:
        // nothing is connecting, and the program sets the status it waits in
        // when the same call starts it one step further on.
        self.retarget_preparation = None;
        self.revision = self.revision.wrapping_add(1).max(1);
        let _ = diagnostic_line(format!(
            "mutator_chat_retargeted chat={identity} from={} to={}\n",
            from.diagnostic_model(),
            target.diagnostic_model(),
        ));
        Ok(RetargetPreparation::Ready)
    }

    pub(in crate::host::runtime) fn prepare_handover(
        &mut self,
        request: &ChatHostWireRequest,
        command: &HostCommand,
    ) -> Result<HandoverPreparation> {
        self.prepare_handover_from(request, command, request)
    }

    pub(in crate::host::runtime) fn prepare_handover_from(
        &mut self,
        request: &ChatHostWireRequest,
        command: &HostCommand,
        retry: &ChatHostWireRequest,
    ) -> Result<HandoverPreparation> {
        let HostCommand::Handover { model, fed, .. } = command else {
            return Ok(HandoverPreparation::Ready);
        };
        ensure!(
            self.core.agent.is_mixed(),
            "only a mixed chat accepts a handover"
        );
        let host_request = HostCommandRequest {
            personal_takeover: None,
            request_id: request.request_id.clone(),
            deadline_unix_ms: request.deadline_unix_ms,
            durable_item: None,
            command: command.clone(),
        };
        if self
            .host
            .completed_or_pending_handover(
                host_request.item_scope(),
                &host_request.item_prefix(),
                &host_request.item(),
                command,
            )
            .is_some()
        {
            return Ok(HandoverPreparation::Ready);
        }
        let backend = model.active_backend()?;
        // A typed refusal distinguishes an explicit opt-out from a settings
        // read failure. Keep the ordinary guard immediately before dispatch.
        if !self
            .host
            .session
            .provider_settings
            .load()?
            .enabled_providers
            .contains(&backend)
        {
            return Err(HandoverProviderDisabled(backend).into());
        }
        self.host
            .session
            .provider_settings
            .require_provider_enabled(backend)?;
        crate::agents::verify_provider_executable(
            backend,
            self.executables
                .selected(&self.host.session.provider_settings)?
                .path(backend),
        )?;
        let exact_prepared = self.handover_preparation.is_some();
        if let Some(preparation) = self.handover_preparation.as_mut() {
            ensure!(
                preparation.matches(request)
                    && preparation.admits_retry(retry)
                    && preparation.command == *command,
                "another exact handover is still fencing its predecessor provider"
            );
            preparation.deadline_unix_ms =
                preparation.deadline_unix_ms.max(request.deadline_unix_ms);
        }
        ensure!(
            *fed == self.core.transcript_messages_total
                || (exact_prepared && *fed < self.core.transcript_messages_total),
            "handover feed boundary changed before admission"
        );
        ensure!(
            self.core.status.releases_the_worktree()
                && self.core.background_tasks == 0
                && self.core.live_subordinate_agents == 0,
            "this chat is still working; stop it before handing the turn to another model"
        );
        // Refuse handover if a queued message is steering a live provider. If the previous provider
        // ended, its undelivered outbox entry is pinned to that dead model (blocking other models
        // and looping the replacement timer), so it is cleared below once exit is confirmed.
        let previous_provider_ended = self
            .host
            .session
            .runner
            .as_ref()
            .is_none_or(|runner| runner.stream_ended);
        ensure!(
            previous_provider_ended || !self.host.session.message_is_waiting(),
            "a message is already on its way to this chat's model; it arrives before a handover can"
        );
        // Providers keep their startup concurrent-subagent limit and mixed chats do not interrupt
        // turns for changes, so a changed limit restarts the model on its existing conversation at
        // handover.
        let limit_changed = (crate::model_takes_subagent_limit(*model)
            && self
                .host
                .session
                .ownership
                .store
                .read_subagent_limit(&self.host.session.workspace.identity)?
                != self.host.session.subagent_limit)
            // Changed coordinator roles change the model's tools, which only
            // a new provider is given.
            || crate::coordination::tool_roles(
                &self.host.session.ownership.store,
                &self.host.session.workspace.identity,
            ) != self.host.session.tool_roles
            || crate::coordination::coordinator_models(
                &self.host.session.ownership.store,
                &self.host.session.workspace.identity,
                &self.host.session.provider_settings.load()?.enabled_providers,
            ) != self.host.session.coordinator_models
            // Changed files and folders change the sandbox, which only a new
            // provider is started in.
            || self
                .host
                .session
                .ownership
                .store
                .effective_path_access(&self.host.session.workspace.identity)
                .unwrap_or_default()
                != self.host.session.path_access;
        let reused = !limit_changed
            && self
                .host
                .session
                .runner
                .as_ref()
                .is_some_and(|runner| runner.identity.model == *model && !runner.stream_ended);
        if !reused {
            self.handover_preparation
                .get_or_insert_with(|| PendingHandoverPreparation {
                    request_id: request.request_id.clone(),
                    fingerprint: chat_host_wire_fingerprint(&request.command),
                    command: command.clone(),
                    retry_request_id: retry.request_id.clone(),
                    retry_fingerprint: chat_host_wire_fingerprint(&retry.command),
                    deadline_unix_ms: request.deadline_unix_ms,
                });
            if !self.host.session.release_mixed_runner(&mut self.core)? {
                return Ok(HandoverPreparation::ProviderExitPending);
            }
            // Clear undeliverable outbox only after exit proof (not at admission) so transcript
            // stays fixed and fence retries match their feed boundary.
            let abandoned = self.host.session.abandon_undeliverable_outbox()?;
            if abandoned > 0 {
                let _ = diagnostic_line(format!(
                    "mutator_handover_abandoned_outbox chat={} from={} to={} entries={abandoned}\n",
                    self.host.session.workspace.identity,
                    self.core
                        .voice
                        .map_or("none", |previous| previous.context_key()),
                    model.context_key(),
                ));
            }
            let predecessor = self.host.session.runner.take();
            let recorded = self
                .host
                .session
                .roster
                .as_ref()
                .and_then(|roster| roster.session(*model));
            let identity =
                AgentIdentity::of_mixed_member(*model, &self.host.session.workspace.identity)?;
            let started = self.host.session.run_agent_for(
                &mut self.core,
                identity,
                &self.executables,
                recorded
                    .as_ref()
                    .map_or(AgentLaunch::Start, AgentLaunch::Resume),
            );
            if let Err(error) = started {
                self.host.session.runner = predecessor;
                self.handover_preparation = None;
                return Err(error);
            }
            self.core.status = ChatStatus::Connecting;
        }
        self.core.voice = Some(*model);
        Ok(HandoverPreparation::Ready)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::runtime::test_support::{
        answer_ipc_command, runner_pid, set_all_executables, test_agent_runner, test_claude_client,
        test_runtime_socket, wire_request_for, write_executable_script, HostTestRig,
    };
    use crate::tests_prelude::*;

    #[track_caller]
    fn queued(runtime: &ChatHostRuntime) -> Vec<QueuedMessageRecord> {
        runtime
            .host
            .session
            .ownership
            .store
            .read_chat_queued(&runtime.host.session.workspace.identity)
            .unwrap()
    }

    fn instruction_count(runtime: &ChatHostRuntime) -> usize {
        runtime
            .core
            .messages
            .iter()
            .filter(|message| message.speaker == Speaker::Instruction)
            .count()
    }

    #[test]
    fn a_prepared_model_change_durably_rejects_uuid_aliases_before_outbox_admission() {
        let mut rig = HostTestRig::single_socket(835, "i-48-09abcdef.sock");
        let original = rig.runtime.core.agent;
        let target = ChatAgent::Mixed;
        let exact = rig.wire_request(
            "dededede-abab-4ccc-8ddd-787878787878",
            ChatHostWireCommand::Submit {
                text: "move this untouched opening".to_owned(),
                agent: Some(target),
            },
        );

        // Stop exactly between the transition record and the ordinary Submit
        // outbox admission, as a process crash could. No in-memory wire
        // receipt exists, so only the transcript can settle the retry.
        assert_eq!(
            rig.runtime
                .prepare_submission_agent(&exact, target)
                .unwrap(),
            RetargetPreparation::Ready
        );
        assert_eq!(rig.runtime.core.agent, target);
        assert_eq!(rig.runtime.host.session.durable_pending_message_count(), 0);
        assert_eq!(
            rig.runtime
                .prepare_submission_agent(&exact, target)
                .unwrap(),
            RetargetPreparation::Ready,
            "an exact retry must resume after the transition commit point"
        );

        let alias = rig.wire_request(
            &exact.request_id,
            ChatHostWireCommand::Submit {
                text: "move this untouched opening".to_owned(),
                agent: Some(original),
            },
        );
        let error = rig
            .runtime
            .prepare_submission_agent(&alias, original)
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("different prepared model change"),
            "{error:#}"
        );
        assert_eq!(rig.runtime.core.agent, target);
        assert_eq!(rig.runtime.host.session.durable_pending_message_count(), 0);
    }

    #[test]
    fn a_prepared_model_change_retries_an_uncertain_transcript_commit() {
        let mut rig = HostTestRig::single_socket(836, "i-49-09abcdef.sock");
        let target = ChatAgent::Mixed;
        let exact = rig.wire_request(
            "efefefef-bcbc-4ddd-8eee-898989898989",
            ChatHostWireCommand::Submit {
                text: "keep this opening through transcript recovery".to_owned(),
                agent: Some(target),
            },
        );
        rig.runtime.core.recorder.as_mut().unwrap().fault =
            Some(TranscriptRecorderFault::SyncAfterCompleteWrite);

        let uncertain = rig.runtime.answer_ipc(&exact);
        assert!(!uncertain.ok && uncertain.retryable, "{uncertain:?}");
        assert!(rig.runtime.core.transcript_durability_problem().is_some());
        assert_eq!(rig.runtime.core.agent, target);
        assert!(rig.runtime.retarget_preparation.is_some());
        assert!(rig.runtime.freeze_poisoned_transcript());
        rig.runtime.transcript_recovery_retry.next_attempt =
            Some(seeddesk_core::clock::behaviour());
        assert!(rig.runtime.restore_transcript_durability_if_due());

        assert_eq!(
            rig.runtime
                .prepare_submission_agent(&exact, target)
                .unwrap(),
            RetargetPreparation::Ready,
            "the durable transition must settle the exact retry after reopen"
        );
        assert!(rig.runtime.retarget_preparation.is_none());
        assert_eq!(rig.runtime.host.session.durable_pending_message_count(), 0);
    }

    /// Covers a crash-looping backend (dead process, handover-inviting transcript, durable outbox
    /// entry pinned to the dead model) so handovers succeed instead of retrying the broken model
    /// indefinitely.
    #[track_caller]
    fn mixed_chat_whose_model_left_a_turn_behind(
        chat_id: u64,
    ) -> (TempDir, HostedChat, ConversationCore, String) {
        let (temporary, mut host, chat) = test_hosted_mixed_chat(chat_id);
        let identity = host.session.workspace.identity.clone();
        let stranded = AgentIdentity::of_mixed_member(AgentModel::ClaudeOpus, &identity).unwrap();
        let process = AgentProcess::start(Command::new("/bin/cat"), Backend::Claude).unwrap();
        let pending = VecDeque::from([PendingMessage::Handover {
            item: PINNED_HANDOVER_ITEM.to_owned(),
            text: "the turn this model never took".to_owned(),
            model: AgentModel::ClaudeOpus,
            fed: 0,
            dispatch_unknown: ProviderDispatchState::Ready,
        }]);
        let client = AgentClient::Claude(ClaudeClient {
            turn_active: false,
            ..test_claude_client(&stranded, process)
        });
        host.session.runner = Some(AgentRunner {
            stream_ended: true,
            pending,
            ..test_agent_runner(stranded, client)
        });
        host.session.store_pending_messages().unwrap();
        (temporary, host, chat, identity)
    }

    const PINNED_HANDOVER_ITEM: &str = "seeddesk-handover-the-dead-model-kept";

    /// Retries `request` across the predecessor-exit fence, asserting every intermediate refusal
    /// matches `pending` exactly because merge operations mark all refusals retryable and would
    /// mask unrelated failures.
    fn handover_until_accepted(
        runtime: &mut ChatHostRuntime,
        request: &ChatHostWireRequest,
        pending: &str,
    ) -> ChatHostWireResponse {
        let deadline = test_deadline(Duration::from_secs(5));
        loop {
            let response = runtime.answer_ipc(request);
            if response.ok {
                return response;
            }
            assert!(
                response.retryable && response.error.as_deref() == Some(pending),
                "{response:?}"
            );
            assert!(
                seeddesk_test_seal::hang_guard::now() < deadline,
                "the handover never crossed the predecessor-exit fence: {response:?}"
            );
            // The runtime announces none of what it waits for; step it again.
            std::thread::yield_now();
        }
    }

    #[track_caller]
    fn test_mixed_handover_runtime_default(
        host: HostedChat,
        chat: ConversationCore,
        socket: &str,
    ) -> ChatHostRuntime {
        let executable = write_executable_script(
            &host.session.workspace.path,
            "handover-provider",
            "#!/bin/sh\nwhile IFS= read -r line; do :; done\n",
        );
        let mut runtime = test_runtime_socket(host, chat, socket);
        set_all_executables(&mut runtime, executable);
        runtime
    }

    #[track_caller]
    fn test_mixed_handover_runtime(
        host: HostedChat,
        chat: ConversationCore,
        epoch: &str,
        nonce: &str,
        socket: &str,
    ) -> ChatHostRuntime {
        let executable = write_executable_script(
            &host.session.workspace.path,
            "handover-provider",
            "#!/bin/sh\nwhile IFS= read -r line; do :; done\n",
        );
        let mut runtime = test_chat_host_runtime(host, chat, epoch, nonce, socket);
        set_all_executables(&mut runtime, executable);
        runtime
    }

    #[track_caller]
    fn repair_waiting_for_predecessor() -> (TempDir, ChatHostRuntime, ChatHostWireRequest) {
        let (temporary, host, chat, _) = mixed_chat_whose_model_left_a_turn_behind(893);
        let mut runtime = test_mixed_handover_runtime_default(host, chat, "i-93-repair.sock");
        runtime.core.status = ChatStatus::Ready;
        runtime.core.voice = Some(AgentModel::ClaudeOpus);
        let base_oid = runtime.host.session.workspace.base_oid.clone();
        runtime.core.repair = Some(crate::MutatorRepairBinding {
            operation_id: "repair-1".to_owned(),
            base_oid: base_oid.clone(),
            diff_sha256: None,
        });
        let instruction_id = "abababab-cdcd-4efe-8a8a-121212121212";
        let request = wire_request_for(
            &runtime,
            instruction_id,
            ChatHostWireCommand::CarryMergeRepair {
                repair: crate::MergeRepairInstruction {
                    operation_id: "repair-1".to_owned(),
                    instruction_id: instruction_id.to_owned(),
                    operation:
                        seeddesk_workflow::merge_manager_protocol::GitOperationKind::ValidationFailure,
                    base_oid,
                    incoming_oid: None,
                    validation_output_path: None,
                    model: AgentModel::ClaudeFable,
                    attempt: 2,
                    notice: None,
                    repositories: Vec::new(),
                    failure: None,
                },
            },
        );
        let first = runtime.answer_ipc(&request);
        assert!(!first.ok && first.retryable, "{first:?}");
        assert_eq!(
            first.error.as_deref(),
            Some(crate::MERGE_AGENT_STILL_WORKING)
        );
        assert!(runtime.handover_preparation.is_some());
        (temporary, runtime, request)
    }

    #[test]
    fn disabled_merge_repair_is_typed_and_reuses_its_instruction_after_enablement() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, mut runtime, request) = repair_waiting_for_predecessor();
        let recorded = runtime.core.transcript_messages_total;
        runtime
            .host
            .session
            .provider_settings
            .set_provider_enabled(Backend::Claude, false)
            .unwrap();
        let refusal = runtime.answer_ipc(&request);
        assert!(refusal.merge_repair_provider_disabled(), "{refusal:?}");
        assert!(!refusal.retryable);
        assert!(refusal.error.as_deref().unwrap().ends_with(
            "Claude is disabled. Open Mutator Settings → Providers to set it up and enable it. This chat keeps its recorded model and conversation."
        ));
        runtime
            .host
            .session
            .provider_settings
            .set_provider_enabled(Backend::Claude, true)
            .unwrap();
        observe_predecessor_exit(&runtime);
        assert!(runtime.answer_ipc(&request).ok);
        assert_eq!(runtime.core.transcript_messages_total, recorded);
    }

    /// Waits for the killed child without reaping so production code consumes the exit proof
    /// deterministically. Direct `/bin/cat` fixtures close output before wait returns, whereas
    /// `run_agent` Bubblewrap namespace init holds output writers past monitor exit (requiring
    /// `handover_until_accepted`).
    #[track_caller]
    fn observe_predecessor_exit(runtime: &ChatHostRuntime) {
        let runner = runtime.host.session.runner.as_ref().unwrap();
        assert!(runner.termination_started());
        let pid = runner_pid(runner);
        loop {
            let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::uninit();
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid,
                    info.as_mut_ptr(),
                    libc::WEXITED | libc::WNOWAIT,
                )
            };
            if result == 0 {
                break;
            }
            let error = std::io::Error::last_os_error();
            assert_eq!(error.kind(), std::io::ErrorKind::Interrupted, "{error}");
        }
    }

    #[track_caller]
    fn clean_delegation_waiting_for_predecessor() -> (TempDir, ChatHostRuntime, ChatHostWireRequest)
    {
        let (temporary, host, chat, _) = mixed_chat_whose_model_left_a_turn_behind(895);
        let mut runtime = test_mixed_handover_runtime_default(host, chat, "i-95-clean.sock");
        runtime.core.status = ChatStatus::Ready;
        runtime.core.voice = Some(AgentModel::ClaudeOpus);
        let request = clean_conflict_request_with(
            &runtime,
            "95959595-2323-4545-8787-515151515151",
            "clean-895",
            "clean-integration.txt",
            "incoming\n",
            "clean integration",
            AgentModel::ClaudeFable,
        )
        .0;
        let first = runtime.answer_ipc(&request);
        assert!(!first.ok && first.retryable, "{first:?}");
        assert!(runtime.handover_preparation.is_some());
        assert_eq!(instruction_count(&runtime), 1);
        (temporary, runtime, request)
    }

    #[test]
    fn clean_delegation_reuses_its_fenced_feed_and_leaves_later_context_unfed() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, mut runtime, request) = clean_delegation_waiting_for_predecessor();
        let frozen = runtime
            .handover_preparation
            .as_ref()
            .unwrap()
            .command
            .clone();
        let HostCommand::Handover { fed, .. } = frozen else {
            unreachable!()
        };
        assert!(runtime.core.push_instruction_message_with_item(
            Some("later-handover-context"),
            "context appended between attempts",
        ));
        let mut changed = request.clone();
        if let ChatHostWireCommand::ResolveProposalConflict { conflict } = &mut changed.command {
            conflict.model = AgentModel::CodexSol;
        }
        assert!(!runtime.answer_ipc(&changed).ok);
        observe_predecessor_exit(&runtime);
        let accepted = runtime.answer_ipc(&request);
        assert!(accepted.ok, "{accepted:?}");
        let queued = queued(&runtime);
        assert_eq!(queued.len(), 1);
        let QueuedMessageRecord::Handover {
            item,
            text,
            model,
            fed: queued_fed,
            ..
        } = &queued[0]
        else {
            panic!("{queued:?}")
        };
        assert_eq!(*queued_fed, fed);
        assert!(!text.contains("context appended between attempts"));
        assert_eq!(*model, AgentModel::ClaudeFable);
        assert_eq!(
            runtime
                .core
                .messages
                .iter()
                .filter(|message| message.speaker == Speaker::Instruction
                    && message.text.contains("make check"))
                .count(),
            1
        );
        assert_eq!(runtime.answer_ipc(&request), accepted);
        assert_eq!(self::queued(&runtime), queued);
        // Delivery commits exactly the prepared ordinal. The next ordinary
        // handover therefore still includes the append which came afterwards.
        runtime.host.session.note_fed(*model, fed, item).unwrap();
        let next = runtime.mixed_handover_command(*model).unwrap();
        assert!(
            matches!(next, HostCommand::Handover { text, .. } if text.contains("context appended between attempts"))
        );
        let stale = runtime.host.apply(
            &mut runtime.core,
            HostCommandRequest {
                personal_takeover: None,
                request_id: "95959595-2323-4545-8787-616161616161".into(),
                deadline_unix_ms: request.deadline_unix_ms,
                durable_item: None,
                command: frozen,
            },
        );
        assert!(
            matches!(
                stale,
                HostCommandReply::Applied(HostCommandOutcome::Refused(_))
            ),
            "{stale:?}"
        );
    }

    #[test]
    fn clean_delegation_resumes_from_its_instruction_after_host_replacement() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, runtime, request) = clean_delegation_waiting_for_predecessor();
        observe_predecessor_exit(&runtime);
        let session = runtime.host.session;
        let workspace = session.workspace.clone();
        let ownership = session.ownership;
        drop(session.runner);
        drop(runtime.ipc);
        let core = runtime.core;
        let durable = open_chat_log(&ownership.store.log_path(&workspace.identity))
            .unwrap()
            .unwrap();
        assert_eq!(durable.messages, core.messages);
        let chat = core;
        let session = ChatSession::open(895, ChatAgent::Mixed, workspace, ownership).unwrap();
        let mut replacement = test_mixed_handover_runtime_default(
            HostedChat::new(session),
            chat,
            "i-95-replaced.sock",
        );
        // The real host constructor first restores the model named by the
        // durable queued handover. Reconstruct that projection here before
        // exercising delegation, then end its turn as the predecessor did.
        let recovery = crate::host::runtime::chat_host_queue_recovery(
            &replacement.host.session.ownership.store,
            &replacement.host.session.workspace.identity,
            ChatAgent::Mixed,
            replacement.core.transcript_messages_total,
        )
        .unwrap();
        assert_eq!(
            recovery,
            crate::host::runtime::ChatHostQueueRecovery::Mixed(AgentModel::ClaudeOpus)
        );
        replacement
            .host
            .session
            .run_agent(
                AgentIdentity::of_mixed_member(
                    AgentModel::ClaudeOpus,
                    &replacement.host.session.workspace.identity,
                )
                .unwrap(),
                &replacement.executables,
                AgentLaunch::Start,
            )
            .unwrap();
        replacement
            .host
            .session
            .runner
            .as_mut()
            .unwrap()
            .stream_ended = true;
        replacement.core.voice = Some(AgentModel::ClaudeOpus);
        replacement.core.status = ChatStatus::Ready;
        // Holds a writer to the sandboxed provider's output (simulating Bubblewrap namespace init
        // outliving the monitor); cleanup spares this process so monitor exit alone
        // deterministically keeps the exit fence up.
        let monitor = match &replacement.host.session.runner.as_ref().unwrap().client {
            AgentClient::Claude(client) => client.process.child.id(),
            _ => unreachable!("the replacement runs Claude Opus"),
        };
        let writer = fs::OpenOptions::new()
            .write(true)
            .open(format!("/proc/{monitor}/fd/1"))
            .unwrap();
        let pending = replacement.answer_ipc(&request);
        assert!(!pending.ok && pending.retryable, "{pending:?}");
        observe_predecessor_exit(&replacement);
        let held = replacement.answer_ipc(&request);
        assert!(
            !held.ok && held.retryable,
            "a reaped monitor whose output still has a writer is no exit proof: {held:?}"
        );
        assert_eq!(
            held.error.as_deref(),
            Some(crate::MERGE_AGENT_STILL_WORKING)
        );
        drop(writer);
        handover_until_accepted(&mut replacement, &request, crate::MERGE_AGENT_STILL_WORKING);
        assert_eq!(instruction_count(&replacement), 1);
        assert_eq!(queued(&replacement).len(), 1);
    }

    #[test]
    fn merge_repair_hand_back_refused_before_execution_has_a_definite_answer() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, host, chat) = test_hosted_mixed_chat(894);
        let mut runtime = test_mixed_handover_runtime_default(host, chat, "i-94-repair.sock");
        runtime.refresh_before_dispatch = true;
        let response = answer_ipc_command(
            &mut runtime,
            "acacacac-cdcd-4efe-8a8a-121212121212",
            ChatHostWireCommand::Candidate {
                action: crate::CandidateAction::UseAsMergeRepair,
                merge_manager_socket: None,
                request: crate::CandidateRequest::Ordinary,
                repair_operation: None,
            },
        );
        assert!(
            !response.ok && !response.retryable,
            "a refusal before dispatch is not uncertain: {response:?}"
        );
        assert!(response.error.unwrap().contains("looking at its files"));
        assert!(!runtime.core.repair_concluded);
    }

    #[test]
    fn merge_repair_retry_crosses_its_own_handover_fence_after_provider_exit() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, mut runtime, request) = repair_waiting_for_predecessor();
        let recorded = runtime.core.transcript_messages_total;
        let mut alias = request.clone();
        if let ChatHostWireCommand::CarryMergeRepair { repair } = &mut alias.command {
            repair.model = AgentModel::CodexSol;
        }
        assert!(
            !runtime.answer_ipc(&alias).ok,
            "the same UUID cannot change the model"
        );
        alias = request.clone();
        alias.request_id = "babababa-cdcd-4efe-8a8a-121212121212".to_owned();
        assert!(
            !runtime.answer_ipc(&alias).ok,
            "another operation cannot take the fence"
        );
        observe_predecessor_exit(&runtime);

        let accepted = runtime.answer_ipc(&request);
        assert!(
            accepted.ok,
            "the very next exact retry after exit must finish: {accepted:?}"
        );
        assert!(runtime.handover_preparation.is_none());
        assert_eq!(
            runtime.host.session.runner.as_ref().unwrap().identity.model,
            AgentModel::ClaudeFable
        );
        // The instruction was recorded before preparation; a handover only
        // queues that transcript for its model and adds no second message.
        assert_eq!(runtime.core.transcript_messages_total, recorded);
        assert_eq!(runtime.host.session.durable_pending_message_count(), 1);
        let identity = &runtime.host.session.workspace.identity;
        let store = &runtime.host.session.ownership.store;
        let queued = store.read_chat_queued(identity).unwrap();
        assert_eq!(queued.len(), 1, "{queued:?}");
        let handover_id = crate::merge_repair_handover_request_id(identity, &request.request_id);
        let prefix = format!("{HOST_COMMAND_ITEM_NAMESPACE}{handover_id}:");
        assert!(
            matches!(
                &queued[0],
                QueuedMessageRecord::Handover { item, model, fed, .. }
                    if item.starts_with(&prefix)
                        && *model == AgentModel::ClaudeFable
                        && *fed == recorded
            ),
            "{queued:?}"
        );
        runtime
            .host
            .session
            .provider_settings
            .set_provider_enabled(Backend::Claude, false)
            .unwrap();
        assert_eq!(runtime.answer_ipc(&request), accepted);
        runtime.wire_receipts.entries.clear();
        runtime.wire_receipts.order.clear();
        assert!(
            runtime.answer_ipc(&request).ok,
            "durable completed handover remains deliverable without an in-memory receipt"
        );
        assert_eq!(
            runtime.core.transcript_messages_total, recorded,
            "the retry records no second instruction"
        );
        assert_eq!(
            self::queued(&runtime),
            queued,
            "the retry queues no second handover"
        );
    }

    #[test]
    fn merge_repair_hand_back_passes_a_handover_and_prevents_the_obsolete_model_start() {
        use seeddesk_workflow::merge_manager_protocol::{
            ManagerAction, ManagerRequest, ManagerResponse,
        };
        use std::io::{BufRead as _, Write as _};
        seeddesk_test_seal::seal_test!();
        let (_temporary, mut runtime, instruction) = repair_waiting_for_predecessor();
        // The provider fixture is a runtime executable, not a source edit.
        let worktree = runtime.host.session.workspace.path.clone();
        run_git(&worktree, &["add", "handover-provider"]);
        run_git(&worktree, &["commit", "-qm", "repair"]);
        runtime.host.session.refresh_workspace();
        let head = runtime.host.session.workspace_assessment.head_oid.clone();
        let ungated = answer_ipc_command(
            &mut runtime,
            "adadadad-cdcd-4efe-8a8a-121212121212",
            ChatHostWireCommand::Candidate {
                action: crate::CandidateAction::UseAsMergeRepair,
                merge_manager_socket: None,
                request: crate::CandidateRequest::Ordinary,
                repair_operation: Some("repair-1".to_owned()),
            },
        );
        assert!(!ungated.ok && !ungated.retryable, "{ungated:?}");
        assert!(ungated.error.unwrap().contains("no longer offers"));
        assert!(runtime.handover_preparation.is_some());
        assert!(!runtime.core.repair_concluded);
        let scope = crate::chat_preview_scope_of(
            &runtime.host.session.workspace,
            &runtime.host.session.workspace_assessment,
        )
        .unwrap()
        .gate_selection()
        .unwrap()
        .into_gate_scope()
        .unwrap();
        {
            let mut build = runtime
                .host
                .session
                .build_broker
                .build_state
                .lock()
                .unwrap();
            build.attestation = Some(crate::BuildReceipt::gated(&head, scope));
            build.revision += 1;
        }
        runtime.host.session.refresh_workspace();
        assert_eq!(
            runtime.candidate_action(crate::CandidateRequest::Ordinary),
            Some(crate::CandidateAction::UseAsMergeRepair)
        );
        let sockets = tempfile::tempdir().unwrap();
        let socket = sockets.path().join("manager.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let manager = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            std::io::BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let request: ManagerRequest = serde_json::from_str(&line).unwrap();
            if matches!(request, ManagerRequest::Act { .. }) {
                serde_json::to_writer(
                    &mut stream,
                    &ManagerResponse::ActionAccepted {
                        proposal_id: None,
                        operation_id: Some("repair-1".to_owned()),
                        message: "accepted".to_owned(),
                    },
                )
                .unwrap();
                stream.write_all(b"\n").unwrap();
            }
            request
        });
        let hand_back = wire_request_for(
            &runtime,
            "acacacac-cdcd-4efe-8a8a-121212121212",
            ChatHostWireCommand::Candidate {
                action: crate::CandidateAction::UseAsMergeRepair,
                merge_manager_socket: Some(socket.clone()),
                request: crate::CandidateRequest::Ordinary,
                repair_operation: Some("repair-1".to_owned()),
            },
        );
        let answer = runtime.answer_ipc(&hand_back);
        if !answer.ok {
            // Release the probe even on the regression's refusal, before
            // asserting: a failing test must leave no listener thread behind.
            let mut wake = std::os::unix::net::UnixStream::connect(&socket).unwrap();
            serde_json::to_writer(&mut wake, &ManagerRequest::Ping).unwrap();
            wake.write_all(b"\n").unwrap();
        }
        let received = manager.join().unwrap();
        assert!(
            answer.ok,
            "a gated repair must reach the manager during a handover: {answer:?}"
        );
        assert!(
            matches!(received, ManagerRequest::Act { action: ManagerAction::AcceptRepairChat {
            operation_id, expected_repaired_oid, expected_repositories, ..
        }} if operation_id == "repair-1" && expected_repaired_oid == head && expected_repositories.is_empty())
        );
        assert!(runtime.core.repair_concluded);
        let before = runtime.core.transcript_messages_total;
        observe_predecessor_exit(&runtime);
        let retry = runtime.answer_ipc(&instruction);
        assert!(retry.ok, "{retry:?}");
        assert!(runtime.handover_preparation.is_none());
        assert_eq!(runtime.core.transcript_messages_total, before);
        assert_ne!(
            runtime.host.session.runner.as_ref().unwrap().identity.model,
            AgentModel::ClaudeFable,
            "handing the gated repair back makes the pending escalation obsolete"
        );
        assert_eq!(
            runtime.answer_ipc(&hand_back),
            answer,
            "a repeated press replays the hand-back receipt"
        );
    }

    #[test]
    fn a_handover_replaces_the_turn_an_ended_model_never_took() {
        let (_temporary, host, chat, _identity) = mixed_chat_whose_model_left_a_turn_behind(861);
        let mut runtime = test_mixed_handover_runtime_default(host, chat, "i-61-09abcdef.sock");
        // Exactly what a mixed chat reads after `note_mixed_agent_ended`: the
        // conversation is intact and waiting for somebody to be handed it.
        runtime.core.status = ChatStatus::Ready;
        runtime.core.voice = Some(AgentModel::ClaudeOpus);
        let fed = runtime.core.transcript_messages_total;
        assert_eq!(runtime.host.session.durable_pending_message_count(), 1);

        let request = wire_request_for(
            &runtime,
            "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
            ChatHostWireCommand::Handover {
                text: "take this chat on".to_owned(),
                model: AgentModel::CodexSol,
                fed,
            },
        );
        let settings =
            MutatorSettingsStore::open(&runtime.host.session.workspace.canonical_root).unwrap();
        settings
            .set_provider_enabled(Backend::Codex, false)
            .unwrap();
        let queued_before = queued(&runtime);
        let error = runtime
            .prepare_handover(
                &request,
                &HostCommand::Handover {
                    text: "take this chat on".to_owned(),
                    model: AgentModel::CodexSol,
                    fed,
                },
            )
            .unwrap_err();
        assert!(error.to_string().contains("Codex is disabled"));
        assert!(runtime.handover_preparation.is_none());
        assert_eq!(runtime.core.voice, Some(AgentModel::ClaudeOpus));
        assert_eq!(queued(&runtime), queued_before);
        settings.set_provider_enabled(Backend::Codex, true).unwrap();
        let accepted =
            handover_until_accepted(&mut runtime, &request, HANDOVER_PROVIDER_EXIT_PENDING);
        assert!(
            matches!(
                accepted.payload,
                Some(ChatHostWirePayload::Command { accepted: true, .. })
            ),
            "{accepted:?}"
        );

        let replacement = runtime.host.session.runner.as_ref().unwrap();
        assert_eq!(replacement.identity.model, AgentModel::CodexSol);
        let queued = queued(&runtime);
        assert_eq!(queued.len(), 1, "{queued:?}");
        assert!(
            matches!(
                &queued[0],
                QueuedMessageRecord::Handover { item, model, .. }
                    if item != PINNED_HANDOVER_ITEM && *model == AgentModel::CodexSol
            ),
            "{queued:?}"
        );
        // Clearing it must not have moved the transcript: the handover's own
        // feed boundary is checked against it on every retry across the fence.
        assert_eq!(runtime.core.transcript_messages_total, fed);
    }

    /// Guards the case where a failed replacement attempt leaves the chat `Failed` on a timer,
    /// hiding the Stop control and making handover buttons the only way out.
    #[test]
    fn a_handover_overrides_a_chat_left_failed_by_its_own_replacement_timer() {
        let (_temporary, host, chat, _identity) = mixed_chat_whose_model_left_a_turn_behind(862);
        let epoch = "22222222-3333-4444-8555-666666666666";
        let nonce = "fedcba9876543210fedcba9876543210";
        let mut runtime =
            test_mixed_handover_runtime(host, chat, epoch, nonce, "i-62-f6543210.sock");
        runtime.core.voice = Some(AgentModel::ClaudeOpus);
        runtime.core.status =
            ChatStatus::Failed("restart provider for durable queued work".to_owned());
        let fed = runtime.core.transcript_messages_total;

        let request = test_chat_host_wire_request(
            "bbbbbbbb-cccc-4ddd-8eee-ffffffffffff",
            epoch,
            nonce,
            ChatHostWireCommand::Handover {
                text: "take this chat on".to_owned(),
                model: AgentModel::CodexSol,
                fed,
            },
        );
        let accepted =
            handover_until_accepted(&mut runtime, &request, HANDOVER_PROVIDER_EXIT_PENDING);
        assert!(
            matches!(
                accepted.payload,
                Some(ChatHostWirePayload::Command { accepted: true, .. })
            ),
            "{accepted:?}"
        );
        assert_eq!(
            runtime.host.session.runner.as_ref().unwrap().identity.model,
            AgentModel::CodexSol
        );
        assert!(
            !matches!(runtime.core.status, ChatStatus::Failed(_)),
            "the accepted handover left the chat failed: {:?}",
            runtime.core.status
        );
        // The backoff counted attempts to start the model this handover just
        // replaced, so none of it may be charged to the model taking over.
        assert_eq!(runtime.provider_recovery_retry.failures, 0);
        assert!(!runtime.provider_queue_recovery_needed);
    }

    #[test]
    fn authenticated_handover_fences_the_old_provider_and_replays_exactly_once() {
        let (_temporary, mut host, chat) = test_hosted_mixed_chat(807);
        let identity = host.session.workspace.identity.clone();
        let old_identity =
            AgentIdentity::of_mixed_member(AgentModel::ClaudeOpus, &identity).unwrap();
        let process = AgentProcess::start(Command::new("/bin/cat"), Backend::Claude).unwrap();
        let old_pid = process.child.id();
        let client = AgentClient::Claude(ClaudeClient {
            turn_active: false,
            ..test_claude_client(&old_identity, process)
        });
        host.session.runner = Some(test_agent_runner(old_identity, client));
        let mut runtime = test_mixed_handover_runtime_default(host, chat, "i-42-09abcdef.sock");
        runtime.core.status = ChatStatus::Ready;
        let request_id = "abababab-cdcd-4efe-8a8a-121212121212";
        let request = |runtime: &ChatHostRuntime, text: &str, model: AgentModel, fed: usize| {
            wire_request_for(
                runtime,
                request_id,
                ChatHostWireCommand::Handover {
                    text: text.to_owned(),
                    model,
                    fed,
                },
            )
        };
        let exact = request(
            &runtime,
            "continue with this exact context",
            AgentModel::CodexSol,
            0,
        );

        let first = runtime.answer_ipc(&exact);
        assert!(!first.ok && first.retryable);
        assert_eq!(first.error.as_deref(), Some(HANDOVER_PROVIDER_EXIT_PENDING));
        let fenced = runtime.host.session.runner.as_ref().unwrap();
        assert_eq!(runner_pid(fenced), old_pid);
        assert!(fenced.stream_ended && fenced.termination_started());
        assert!(runtime.host.session.durable_pending_message_count() == 0);
        assert!(runtime.handover_preparation.is_some());

        runtime.automatic_sync_pending = Some(AutomaticProtocolSyncPending {
            serial: 17,
            workspace_epoch: runtime.host.session.workspace_observation_epoch,
            expected_head: runtime.host.session.workspace_assessment.head_oid.clone(),
            base_branch: runtime.host.session.workspace.base_branch.clone(),
        });
        let deferred_stop = answer_ipc_command(
            &mut runtime,
            "03030303-2323-4545-8787-030303030303",
            ChatHostWireCommand::Stop,
        );
        assert!(!deferred_stop.ok && deferred_stop.retryable);
        assert!(
            runtime.handover_preparation.is_some(),
            "an uncommitted Stop must not expose the predecessor-exit window to retirement or another handover"
        );
        runtime.automatic_sync_pending = None;

        let revision = runtime.revision;
        let retire = answer_ipc_command(
            &mut runtime,
            "01010101-2323-4545-8787-010101010101",
            ChatHostWireCommand::Retire {
                expected_revision: revision,
            },
        );
        assert!(matches!(
            retire.payload,
            Some(ChatHostWirePayload::Command {
                accepted: false,
                ..
            })
        ));
        assert!(runtime
            .host
            .session
            .ownership
            .store
            .read_owner_record(&identity)
            .unwrap()
            .is_some_and(|owner| owner.active));

        runtime
            .handover_preparation
            .as_mut()
            .unwrap()
            .deadline_unix_ms = now_unix_ms().saturating_sub(1);
        let abandonment_deadline = test_deadline(Duration::from_secs(3));
        while runtime.handover_preparation.is_some() {
            assert!(runtime.release_abandoned_handover_preparation());
            assert!(
                seeddesk_test_seal::hang_guard::now() < abandonment_deadline,
                "an abandoned handover never released its predecessor fence"
            );
            // The runtime announces none of what it waits for; step it again.
            std::thread::yield_now();
        }
        assert!(
            !foreign_process_runs(i32::try_from(old_pid).unwrap()),
            "an expired handover exposed the chat before reaping its exact predecessor"
        );

        let deadline = test_deadline(Duration::from_secs(3));
        let accepted = loop {
            let response = runtime.answer_ipc(&exact);
            if response.ok {
                break response;
            }
            assert!(response.retryable, "{response:?}");
            assert!(
                seeddesk_test_seal::hang_guard::now() < deadline,
                "the exact handover never crossed the predecessor-exit fence"
            );
            std::thread::yield_now();
        };
        let replacement = runtime.host.session.runner.as_ref().unwrap();
        assert!(runtime.handover_preparation.is_none());
        assert_eq!(replacement.identity.model, AgentModel::CodexSol);
        let replacement_startup_complete = match &replacement.client {
            AgentClient::Codex(client) => client.process.startup_complete,
            AgentClient::Claude(client) => client.process.startup_complete,
            AgentClient::Gemini(client) => client.process.startup_complete,
            AgentClient::Pi(client) => client.process.startup_complete,
        };
        assert!(replacement_startup_complete);
        assert!(
            !foreign_process_runs(i32::try_from(old_pid).unwrap()),
            "the replacement became visible before its predecessor exited"
        );
        assert_eq!(runtime.host.session.durable_pending_message_count(), 1);
        assert_eq!(queued(&runtime).len(), 1);

        assert_eq!(runtime.answer_ipc(&exact), accepted);
        assert_eq!(runtime.host.session.durable_pending_message_count(), 1);
        let conflict = request(
            &runtime,
            "different context under the same UUID",
            AgentModel::CodexSol,
            0,
        );
        let rejected = runtime.answer_ipc(&conflict);
        assert!(!rejected.ok && !rejected.retryable);
        assert!(rejected
            .error
            .as_deref()
            .is_some_and(|error| error.contains("different operation")));
        assert_eq!(runtime.host.session.durable_pending_message_count(), 1);
    }

    #[test]
    fn a_handover_restarts_its_models_provider_on_a_changed_subagent_limit() {
        let (_temporary, mut host, chat) = test_hosted_mixed_chat(808);
        let identity = host.session.workspace.identity.clone();
        let member = AgentIdentity::of_mixed_member(AgentModel::ClaudeOpus, &identity).unwrap();
        let mut roster = MixedRoster::empty();
        roster.entry(AgentModel::ClaudeOpus).session = Some(member.claude_session.clone());
        host.session
            .ownership
            .store
            .write_mixed_roster(&identity, &roster)
            .unwrap();
        host.session.roster = Some(roster);
        let process = AgentProcess::start(Command::new("/bin/cat"), Backend::Claude).unwrap();
        let old_pid = process.child.id();
        let client = AgentClient::Claude(ClaudeClient {
            turn_active: false,
            ..test_claude_client(&member, process)
        });
        host.session.runner = Some(test_agent_runner(member.clone(), client));
        let environment = host.session.workspace.path.join("provider-environment.txt");
        let arguments = host.session.workspace.path.join("provider-arguments.txt");
        let executable = write_executable_script(
            &host.session.workspace.path,
            "capture-claude",
            &format!(
                "#!/bin/sh\nenv > '{0}.tmp'\nmv '{0}.tmp' '{0}'\nprintf '%s\\n' \"$@\" > '{1}.tmp'\nmv '{1}.tmp' '{1}'\nexec /bin/cat\n",
                environment.display(),
                arguments.display()
            ),
        );
        let mut runtime = test_runtime_socket(host, chat, "i-43-09abcdef.sock");
        set_all_executables(&mut runtime, executable);
        runtime.core.status = ChatStatus::Ready;
        let handover = |runtime: &ChatHostRuntime, request_id: &str| {
            wire_request_for(
                runtime,
                request_id,
                ChatHostWireCommand::Handover {
                    text: "carry on".to_owned(),
                    model: AgentModel::ClaudeOpus,
                    fed: 0,
                },
            )
        };

        let standing = handover(&runtime, "12121212-3434-4565-8787-909090909090");
        let command = HostCommand::Handover {
            text: "carry on".to_owned(),
            model: AgentModel::ClaudeOpus,
            fed: 0,
        };
        assert_eq!(
            runtime.prepare_handover(&standing, &command).unwrap(),
            HandoverPreparation::Ready
        );
        let kept = runtime.host.session.runner.as_ref().unwrap();
        assert!(!kept.termination_started());
        assert_eq!(
            runner_pid(kept),
            old_pid,
            "an unchanged limit keeps the provider"
        );

        runtime
            .host
            .session
            .ownership
            .store
            .write_subagent_limit(&identity, &crate::SubagentLimitSetting { limit: Some(5) })
            .unwrap();
        let request = handover(&runtime, "34343434-5656-4787-8909-121212121212");
        let accepted =
            handover_until_accepted(&mut runtime, &request, HANDOVER_PROVIDER_EXIT_PENDING);
        assert!(
            matches!(
                accepted.payload,
                Some(ChatHostWirePayload::Command { accepted: true, .. })
            ),
            "{accepted:?}"
        );
        let replacement = runtime.host.session.runner.as_ref().unwrap();
        assert_eq!(replacement.identity.model, AgentModel::ClaudeOpus);
        assert_ne!(runner_pid(replacement), old_pid);
        assert!(
            !foreign_process_runs(i32::try_from(old_pid).unwrap()),
            "the replacement started before its predecessor exited"
        );
        assert_eq!(runtime.host.session.subagent_limit.limit, Some(5));
        let deadline = test_deadline(TEST_LOADED_PROCESS_DEADLINE);
        while !environment.exists() || !arguments.exists() {
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "the replacement provider never launched"
            );
            std::thread::yield_now();
        }
        let launched = fs::read_to_string(&environment).unwrap();
        assert!(
            launched
                .lines()
                .any(|line| line == "CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS=5"),
            "{launched}"
        );
        let launched = fs::read_to_string(&arguments).unwrap();
        let launched = launched.lines().collect::<Vec<_>>();
        assert!(
            launched
                .windows(2)
                .any(|pair| pair == ["--resume", member.claude_session.as_str()]),
            "the model resumes the conversation it holds: {launched:?}"
        );
    }
    #[test]
    fn clean_delegation_recognizes_an_admitted_handover_after_host_replacement() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, mut runtime, request) = clean_delegation_waiting_for_predecessor();
        observe_predecessor_exit(&runtime);
        assert!(runtime.answer_ipc(&request).ok);
        let session = runtime.host.session;
        let workspace = session.workspace.clone();
        let ownership = session.ownership;
        let queued = ownership
            .store
            .read_chat_queued(&workspace.identity)
            .unwrap();
        assert_eq!(
            queued
                .iter()
                .filter(|message| matches!(message, crate::QueuedMessageRecord::Handover { .. }))
                .count(),
            1
        );
        drop(session.runner);
        drop(runtime.ipc);
        let mut core = runtime.core;
        core.apply_and_record(TranscriptRecord::System {
            text: "context after admission".into(),
            at_unix_ms: None,
        });
        let chat = core;
        let session = ChatSession::open(895, ChatAgent::Mixed, workspace, ownership).unwrap();
        let mut replacement = test_mixed_handover_runtime_default(
            HostedChat::new(session),
            chat,
            "i-95-admitted.sock",
        );
        assert!(replacement.answer_ipc(&request).ok);
        assert_eq!(self::queued(&replacement), queued);
        assert_eq!(instruction_count(&replacement), 1);
    }
    #[test]
    fn clean_delegation_single_retries_provider_start_after_git_already_merged() {
        seeddesk_test_seal::seal_test!();
        let mut rig = HostTestRig::single_socket(1471, "i-1471-clean.sock");
        let workspace = rig.runtime.host.session.workspace.clone();
        let (request, integration_oid) = clean_conflict_request_with(
            &rig.runtime,
            "14711471-2323-4545-8787-515151515151",
            "single-clean",
            "incoming-clean.txt",
            "clean\n",
            "incoming clean commit",
            AgentModel::ClaudeOpus,
        );
        rig.runtime.executables.claude = workspace.canonical_root.join("missing-provider");
        let failed = rig.runtime.answer_ipc(&request);
        assert!(!failed.ok && failed.retryable, "{failed:?}");
        assert_eq!(
            test_git_stdout(&workspace.path, &["rev-parse", "HEAD"])
                .unwrap()
                .trim(),
            integration_oid
        );
        assert_eq!(instruction_count(&rig.runtime), 0);
        rig.runtime.executables.claude = PathBuf::from("/bin/cat");
        let accepted = rig.runtime.answer_ipc(&request);
        assert!(accepted.ok, "{accepted:?}");
        assert_eq!(
            rig.runtime
                .core
                .messages
                .iter()
                .filter(|message| message.speaker == Speaker::Instruction
                    && message.text.contains("make check"))
                .count(),
            1
        );
        assert!(rig.runtime.answer_ipc(&request).ok);
        assert_eq!(instruction_count(&rig.runtime), 1);
    }

    const WAITED_CHAT: &str = "3333333333333333333333333333333c";

    /// Park the agent, its provider already reaped, in a wait for another
    /// chat to land, as a host that read the saved wait back holds it.
    #[track_caller]
    fn park_until_another_chat_lands(runtime: &mut ChatHostRuntime, model: AgentModel) {
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.host.session.workspace.identity.clone();
        drop(
            store
                .create_recorder(&test_created_record(WAITED_CHAT, 1))
                .unwrap(),
        );
        let durable = crate::landing_wait::DurableLandingWait {
            coordinator: false,
            children: false,
            child_change: None,
            child_changes: Vec::new(),
            id: "c".repeat(32),
            model,
            wake_on: crate::landing_wait::WakeOn::All,
            until: crate::landing_wait::Until::Landed,
            chats: vec![crate::landing_wait::WaitedChat::waiting(WAITED_CHAT)],
            woke: None,
            restarted: false,
        };
        store.write_landing_wait(&identity, &durable).unwrap();
        runtime
            .suspension
            .set_landing(Some(
                crate::host::runtime::landing_wait::LandingWait::recovered(
                    store.read_landing_wait(&identity).unwrap().unwrap(),
                ),
            ))
            .unwrap();
        assert!(runtime.provider_parked());
    }

    #[track_caller]
    fn clean_conflict_request_with(
        runtime: &ChatHostRuntime,
        operation_id: &str,
        proposal_id: &str,
        file_name: &str,
        file_contents: &str,
        commit_message: &str,
        model: AgentModel,
    ) -> (ChatHostWireRequest, String) {
        let workspace = &runtime.host.session.workspace;
        let proposal_oid = test_git_stdout(&workspace.path, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_owned();
        commit_file(
            &workspace.canonical_root,
            file_name,
            file_contents,
            commit_message,
        );
        let integration_oid = checkout_git_stdout(
            &workspace.canonical_root,
            &["rev-parse", "HEAD"],
            "read integration",
        )
        .unwrap()
        .trim()
        .to_owned();
        let request = wire_request_for(
            runtime,
            operation_id,
            ChatHostWireCommand::ResolveProposalConflict {
                conflict: crate::ProposalConflictMerge {
                    operation_id: operation_id.into(),
                    proposal_id: proposal_id.into(),
                    proposal_oid,
                    integration_oid: integration_oid.clone(),
                    model,
                    notice: None,
                    repositories: Vec::new(),
                },
            },
        );
        (request, integration_oid)
    }

    /// The Merge Manager returning this chat's proposal with a commit of
    /// canonical's that Git merges cleanly, delegated to `model`.
    #[track_caller]
    fn clean_conflict_request(
        runtime: &ChatHostRuntime,
        operation_id: &str,
        model: AgentModel,
    ) -> ChatHostWireRequest {
        clean_conflict_request_with(
            runtime,
            operation_id,
            "parked-proposal",
            "incoming-while-parked.txt",
            "incoming\n",
            "incoming while parked",
            model,
        )
        .0
    }

    /// Guards against a livelock where a parked agent refused Merge Manager conflict handoffs
    /// (re-offered every 30s) while waiting for its own landing.
    #[test]
    fn a_returned_conflict_ends_the_wait_a_single_agent_is_parked_in() {
        seeddesk_test_seal::seal_test!();
        let mut rig = HostTestRig::single_socket(1472, "i-1472-parked.sock");
        rig.runtime.executables.claude = PathBuf::from("/bin/cat");
        park_until_another_chat_lands(&mut rig.runtime, AgentModel::ClaudeOpus);
        let request = clean_conflict_request(
            &rig.runtime,
            "14721472-2323-4545-8787-515151515151",
            AgentModel::ClaudeOpus,
        );

        let accepted = rig.runtime.answer_ipc(&request);
        assert!(accepted.ok, "{accepted:?}");
        assert!(!rig.runtime.provider_parked());
        assert_eq!(rig.store.read_landing_wait(&rig.identity).unwrap(), None);
        assert!(rig.runtime.host.session.runner.is_some());
        let instructions = |runtime: &ChatHostRuntime| {
            runtime
                .core
                .messages
                .iter()
                .filter(|message| message.speaker == Speaker::Instruction)
                .map(|message| message.text.clone())
                .collect::<Vec<_>>()
        };
        let handed = instructions(&rig.runtime);
        assert_eq!(handed.len(), 2, "{handed:?}");
        assert!(
            handed[0].contains("The Mutator wrote to you, which ended the wait."),
            "the wait's resume comes first: {handed:?}"
        );
        assert!(
            handed[1].contains("make check"),
            "the delegated instruction follows it: {handed:?}"
        );

        assert!(rig.runtime.answer_ipc(&request).ok);
        assert_eq!(instructions(&rig.runtime), handed);
    }

    /// Routes a returned conflict to the proposal's author model even if a different model parked,
    /// combining the wait resume and conflict instruction in one turn with nothing left queued for
    /// the parked model.
    #[test]
    fn a_returned_conflict_ends_a_mixed_wait_and_hands_both_to_the_proposals_model() {
        seeddesk_test_seal::seal_test!();
        let (_temporary, host, chat) = test_hosted_mixed_chat(1473);
        let mut runtime = test_mixed_handover_runtime_default(host, chat, "i-1473-parked.sock");
        runtime.core.status = ChatStatus::Ready;
        runtime.core.voice = Some(AgentModel::ClaudeOpus);
        park_until_another_chat_lands(&mut runtime, AgentModel::ClaudeOpus);
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.host.session.workspace.identity.clone();
        let request = clean_conflict_request(
            &runtime,
            "14731473-2323-4545-8787-515151515151",
            AgentModel::ClaudeFable,
        );

        let accepted =
            handover_until_accepted(&mut runtime, &request, crate::MERGE_AGENT_STILL_WORKING);
        assert!(!runtime.provider_parked());
        assert_eq!(store.read_landing_wait(&identity).unwrap(), None);
        let queued = queued(&runtime);
        let [QueuedMessageRecord::Handover { text, model, .. }] = queued.as_slice() else {
            panic!("{queued:?}")
        };
        assert_eq!(*model, AgentModel::ClaudeFable);
        assert!(
            text.contains("The Mutator wrote to you, which ended the wait."),
            "{text}"
        );
        assert!(text.contains("make check"), "{text}");

        assert_eq!(runtime.answer_ipc(&request), accepted);
        assert_eq!(self::queued(&runtime), queued);
    }
}
