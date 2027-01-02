use super::{
    collaboration::{codex_message_belongs_to_root, CodexCollaborationState},
    requests::{
        codex_steer_answer, codex_token_totals, fork_index_request, thread_fork_request,
        thread_resume_request_with_sandbox, thread_start_request_with_sandbox, turn_start_request,
        turn_steer_request, CodexSteerAnswer, FORK_GOAL_REQUEST_ID, FORK_INDEX_REQUEST_ID,
        INITIALIZE_REQUEST_ID, THREAD_FORK_REQUEST_ID, THREAD_RESUME_REQUEST_ID,
        THREAD_START_REQUEST_ID,
    },
};
use crate::agents::{
    launch::ProviderProcessLaunch,
    model::{AgentModel, Backend},
    process::AgentProcess,
    transport::{apply_codex_completed_item, required_json_string, response_error},
    usage::codex_usage_limit_window,
};
use crate::workspace::ProviderFile;
use crate::{
    diagnostic_chat_ready, diagnostic_steer_refused, diagnostic_stream_delta,
    diagnostic_turn_completed, diagnostic_turn_failed, diagnostic_usage_unreadable, now_unix_ms,
    vm_bridge, BuildBrokerAccess, ChatStatus, ChatWorkspace, ConversationCore, TurnOutcome,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::os::fd::AsRawFd;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub struct CodexClient {
    pub account: Option<Box<crate::CodexSessionContext>>,
    pub process: AgentProcess,
    pub(in crate::agents) questions: super::questions::CodexQuestions,
    pub(in crate::agents) thread_id: Option<String>,
    /// The thread this process was told to take up, while it has not confirmed
    /// it yet. A started chat has none: Codex assigns the identity.
    pub(in crate::agents) resumed_thread_id: Option<String>,
    /// The turn the app server is running, once it has named it. `turn/steer`
    /// names the turn it is meant for, so a message can only be put into a
    /// turn this window has already been told the identity of.
    pub(in crate::agents) turn_id: Option<String>,
    /// In-flight `turn/start` request ID before its response names the turn.
    /// The server answers the request before its announcement arrives, so early steers need not
    /// wait.
    pub(in crate::agents) turn_request_id: Option<u64>,
    /// Pending `turn/steer` request IDs and their message text; kept until accepted
    /// because steering a turn that ended in the meantime is refused rather than applied.
    pub(in crate::agents) outstanding_steers: BTreeMap<u64, String>,
    pub(in crate::agents) next_request_id: u64,
    pub(in crate::agents) turn_active: bool,
    /// Event-derived liveness for child collaboration threads. The app server broadcasts all
    /// attached
    /// threads on one connection, so these must be tracked separately from the root conversation.
    pub(in crate::agents) collaboration: CodexCollaborationState,
    pub(in crate::agents) project_root: PathBuf,
    pub(in crate::agents) instructions: String,
    /// The model the chat's thread is declared on, held until the app server
    /// finishes initializing and the thread request can be sent.
    pub(in crate::agents) model: AgentModel,
    /// Whether this Codex process runs in Quarantine mode (`sandbox: "read-only"`).
    pub(in crate::agents) quarantine: bool,
}

impl CodexClient {
    pub(super) fn require_account_access(&self) -> Result<()> {
        if let Some(account) = &self.account {
            account.require_access()?;
        }
        Ok(())
    }

    pub(in crate::agents) fn root_thread_id(&self) -> Option<&str> {
        self.thread_id
            .as_deref()
            .or(self.resumed_thread_id.as_deref())
    }

    pub(in crate::agents) fn start(
        executable: &Path,
        workspace: &ChatWorkspace,
        chat_id: u64,
        build_access: &BuildBrokerAccess,
        model: AgentModel,
        provider: ProviderProcessLaunch<'_>,
    ) -> Result<Self> {
        let ProviderProcessLaunch {
            lease: provider_lease,
            conversation: launch,
            native_questions,
            subagent_limit,
            tool_roles,
            coordinator_models,
            egress_socket,
            initial_pi_model: _,
        } = provider;
        if let Some(crate::coordinator_tools::QuarantineToolRole::Unreadable) =
            tool_roles.quarantine
        {
            bail!(crate::coordinator_tools::QuarantineToolRole::Unreadable.refusal());
        }
        let quarantine = tool_roles.quarantine.is_some();
        let mut account = Box::new(crate::CodexSessionContext::prepare(
            workspace, model, launch,
        )?);
        let (state, project_root) = if quarantine {
            crate::quarantine::gateway::maybe_renew_quarantine_codex(
                executable,
                &account.home,
                account.managed_accounts && account.selected.id != crate::DEFAULT_ACCOUNT,
            );
            let storage = crate::store::quarantine_storage_directory(&workspace.canonical_root)?;
            let cell = crate::store::quarantine_cell_directory(&storage, &workspace.identity)?;
            let accepted_sign_ins = egress_socket
                .as_ref()
                .and_then(|handle| handle.accepted_sign_ins.clone());
            let state = crate::agents::ProviderState::prepare_quarantine_at(
                model,
                &account.home,
                &account.history_home,
                &cell,
                accepted_sign_ins,
            )?;
            (state, cell)
        } else {
            let state = crate::agents::ProviderState::prepare_at(
                workspace,
                model,
                &account.home,
                &account.history_home,
            )?;
            account.isolate_native_state(&state)?;
            (state, workspace.directory.clone())
        };
        let resumed_thread_id = account.resume_thread();
        // Managed accounts retain their explicit account overrides. Codex
        // reads its configuration, native history and the selected login
        // from the private provider profile prepared above.
        let mut bridge = build_access.mcp_bridge(model, tool_roles, &coordinator_models);
        if quarantine {
            bridge = bridge.with_review_files(&project_root);
        }
        let mut arguments = state.codex_arguments(
            &bridge,
            quarantine
                || (account.managed_accounts && account.selected.id != crate::DEFAULT_ACCOUNT),
            !quarantine && native_questions,
        )?;
        if let Some(limit) = subagent_limit {
            arguments.splice(
                0..0,
                [
                    "-c".to_owned(),
                    format!("agents.max_concurrent_threads_per_session={limit}"),
                ],
            );
        }
        let mut command = workspace.sandboxed_agent_command_with_provider_state_and_egress(
            executable,
            &arguments,
            chat_id,
            model,
            build_access,
            Some(provider_lease.file.as_raw_fd()),
            Some(&state),
            egress_socket.as_ref().map(|h| h.socket_path.as_path()),
            &[ProviderFile {
                path: vm_bridge::BRIDGE_SECRETS_PATH,
                contents: &bridge.secrets_file(),
            }],
        )?;
        command.env("CODEX_HOME", &account.history_home);
        if quarantine {
            command.env(crate::command_guard::QUARANTINE_GUARD_ENV, "1");
        }
        let mut process =
            AgentProcess::start_with_provider_lease(command, Backend::Codex, provider_lease)
                .with_context(|| {
                    format!("start exact Codex app-server {}", executable.display())
                })?;
        process.provider_state = Some(state);
        process.send(&super::requests::codex_initialize_request(
            quarantine || account.uses_native_path() || model.codex_access_program().is_some(),
        ))?;
        Ok(Self {
            account: Some(account),
            process,
            questions: super::questions::CodexQuestions::default(),
            thread_id: None,
            resumed_thread_id,
            turn_id: None,
            turn_request_id: None,
            outstanding_steers: BTreeMap::new(),
            next_request_id: super::requests::VERIFY_GOAL_REQUEST_ID + 1,
            turn_active: false,
            collaboration: CodexCollaborationState::default(),
            project_root,
            instructions: crate::agents::developer_instructions_for(
                workspace,
                tool_roles,
                Backend::Codex,
            ),
            model,
            quarantine,
        })
    }

    /// The original settings still apply after Codex has created the child.
    pub(super) fn terminal_fork(&self) -> Option<&crate::agents::codex_fork::Fork> {
        self.account
            .as_ref()
            .and_then(|account| account.binding.terminal_fork.as_ref())
    }

    pub(in crate::agents) fn submit(&mut self, text: &str, turn_epoch: u64) -> Result<u64> {
        self.require_account_access()?;
        let thread_id = self
            .thread_id
            .as_ref()
            .context("Codex thread is not ready")?
            .clone();
        if self.turn_active {
            bail!("Codex is already answering a message");
        }
        let id = self.next_request_id;
        self.next_request_id = self
            .next_request_id
            .checked_add(1)
            .context("Codex request identifier overflowed")?;
        self.process.begin_turn(turn_epoch)?;
        let request = turn_start_request(
            id,
            &thread_id,
            text,
            now_unix_ms(),
            self.model,
            self.terminal_fork(),
        );
        let delivery_id = self.process.send_tracked(&request)?;
        self.turn_id = None;
        self.turn_request_id = Some(id);
        self.turn_active = true;
        Ok(delivery_id)
    }

    /// True when the active turn's ID has been announced; `turn/steer` requires
    /// the client to name the exact turn ID.
    pub(in crate::agents) fn can_steer(&self) -> bool {
        self.thread_id.is_some() && self.turn_id.is_some() && self.turn_active
    }

    pub(in crate::agents) fn steer(&mut self, text: &str) -> Result<u64> {
        self.require_account_access()?;
        let thread_id = self
            .thread_id
            .as_ref()
            .context("Codex thread is not ready")?
            .clone();
        let turn_id = self
            .turn_id
            .as_ref()
            .context("Codex has not named the turn it is running")?
            .clone();
        if !self.turn_active {
            bail!("Codex is not answering a message");
        }
        let id = self.next_request_id;
        self.next_request_id = self
            .next_request_id
            .checked_add(1)
            .context("Codex request identifier overflowed")?;
        let delivery_id = self.process.send_tracked(&turn_steer_request(
            id,
            &thread_id,
            &turn_id,
            text,
            now_unix_ms(),
        ))?;
        // What is kept is the user's own message, without the send time the
        // request carries: a refused message is sent again as the next turn,
        // and that turn stamps the moment it is actually handed over.
        self.outstanding_steers.insert(id, text.to_owned());
        Ok(delivery_id)
    }

    fn model_refused(
        &mut self,
        chat: &mut ConversationCore,
        epoch: u64,
        detail: &str,
    ) -> Result<bool> {
        crate::handle_model_refusal(
            chat,
            epoch,
            self.model,
            detail,
            self.account
                .as_mut()
                .map(|account| (&account.accounts, &mut account.selected)),
        )
    }

    fn thread_request(&self) -> Result<Value> {
        let mut request = if let Some(fork) = self
            .account
            .as_ref()
            .and_then(|account| account.pending_terminal_fork())
        {
            thread_fork_request(&self.project_root, self.model, &self.instructions, fork)
        } else {
            let sandbox_mode = if self.quarantine {
                "read-only"
            } else {
                "danger-full-access"
            };
            match &self.resumed_thread_id {
                Some(thread_id) => thread_resume_request_with_sandbox(
                    &self.project_root,
                    thread_id,
                    self.model,
                    &self.instructions,
                    sandbox_mode,
                ),
                None => thread_start_request_with_sandbox(
                    &self.project_root,
                    self.model,
                    &self.instructions,
                    sandbox_mode,
                ),
            }
        };
        if self.resumed_thread_id.is_some() {
            if let Some(path) = self
                .account
                .as_ref()
                .filter(|account| {
                    account.binding.terminal_fork.is_none()
                        && account.uses_native_path()
                        && !account.binding.resume_by_thread_id
                })
                .and_then(|account| account.sandbox_rollout())
            {
                request["params"]["path"] = json!(path);
            }
        }
        if let Some(account) = &self.account {
            if let Some(fork) = &account.binding.terminal_fork {
                super::requests::apply_fork_settings(&mut request, fork);
            }
            if let Some(history) = account.history_instructions()? {
                let instructions = request["params"]["developerInstructions"]
                    .as_str()
                    .unwrap_or_default();
                request["params"]["developerInstructions"] =
                    json!(format!("{instructions}\n\n{history}"));
            }
        }
        Ok(request)
    }

    fn send_thread_request(&mut self) -> Result<()> {
        let request = self.thread_request()?;
        if request["id"] == THREAD_FORK_REQUEST_ID {
            let account = self
                .account
                .as_mut()
                .context("Codex fork lost its account")?;
            ensure!(
                !account.fork_request_sent,
                "Codex already received this fork request"
            );
            account.fork_request_sent = true;
        }
        self.process.send(&request)?;
        Ok(())
    }

    fn fork_index_request(&self, cursor: Option<&str>) -> Result<Value> {
        let fork = self
            .account
            .as_ref()
            .and_then(|account| account.pending_terminal_fork())
            .context("Codex has no pending native fork")?;
        Ok(fork_index_request(
            cursor,
            fork.path.starts_with("archived_sessions"),
        ))
    }

    fn fork_goal_request(&self) -> Result<Value> {
        let account = self
            .account
            .as_ref()
            .context("Codex fork lost its account")?;
        let fork = account
            .pending_terminal_fork()
            .context("Codex has no pending native fork")?;
        let goal = account
            .terminal_goal
            .as_ref()
            .context("Codex fork has no recorded goal")?;
        Ok(
            json!({"id":FORK_GOAL_REQUEST_ID,"method":"thread/goal/set","params":goal.restore_params(&fork.thread)}),
        )
    }

    pub(in crate::agents) fn handle_message(
        &mut self,
        message: Value,
        chat: &mut ConversationCore,
        chat_id: u64,
        turn_epoch: u64,
    ) -> Result<()> {
        if let Some(method) = message.get("method") {
            ensure!(method.is_string(), "Codex event has an invalid method");
            if matches!(
                method.as_str(),
                Some(
                    "turn/started"
                        | "turn/completed"
                        | "item/agentMessage/delta"
                        | "item/completed"
                        | "thread/tokenUsage/updated"
                )
            ) {
                ensure!(
                    message
                        .pointer("/params/threadId")
                        .is_none_or(|id| id.as_str().is_some_and(|id| !id.is_empty())),
                    "Codex {method} has an invalid threadId"
                );
            }
        }
        let root = self.root_thread_id().map(str::to_owned);
        self.collaboration.observe(root.as_deref(), &message);
        chat.live_subordinate_agents = self.collaboration.live_count();
        let question_handled = self.observe_questions(&message, chat, turn_epoch)?;
        chat.record_question_history()?;
        if question_handled {
            return Ok(());
        }
        if message.get("method").is_none()
            && message.get("id").and_then(Value::as_u64) == Some(INITIALIZE_REQUEST_ID)
        {
            if let Some(error) = response_error(&message) {
                bail!("Codex initialize failed: {error}");
            }
            ensure!(
                message["result"].is_object() && message["error"].is_null(),
                "Codex initialize response has no valid result"
            );
            self.process
                .send(&json!({"method": "initialized", "params": {}}))?;
            if self.account.as_ref().is_some_and(|account| {
                account.pending_terminal_fork().is_some() && account.terminal_goal.is_some()
            }) {
                self.process.send(&self.fork_index_request(None)?)?;
                return Ok(());
            }
            return self.send_thread_request();
        }
        if message.get("method").is_none() && message["id"].as_u64() == Some(FORK_INDEX_REQUEST_ID)
        {
            if !message["error"].is_null() {
                bail!("Codex thread/list could not index private fork history. Check for Codex and Mutator updates.");
            }
            ensure!(
                self.account
                    .as_ref()
                    .is_some_and(|account| account.pending_terminal_fork().is_some()),
                "unexpected Codex fork index response"
            );
            // Native thread-ID forks resolve ancestry themselves. Only a recorded
            // goal needs indexing: goal/set requires a stored, unloaded source.
            ensure!(
                message["result"]["data"].is_array(),
                "Codex returned no private history index"
            );
            let cursor = &message["result"]["nextCursor"];
            ensure!(
                cursor.is_null() || cursor.is_string(),
                "invalid Codex history index cursor"
            );
            if let Some(cursor) = cursor.as_str() {
                let account = self
                    .account
                    .as_mut()
                    .context("Codex fork lost its account")?;
                ensure!(
                    !cursor.is_empty()
                        && cursor.len() <= 4096
                        && account.fork_index_cursors.len() < 128
                        && account.fork_index_cursors.insert(cursor.to_owned()),
                    "Codex private history indexing did not advance within its bound"
                );
                self.process.send(&self.fork_index_request(Some(cursor))?)?;
            } else {
                self.process.send(&self.fork_goal_request()?)?;
            }
            return Ok(());
        }
        if message.get("method").is_none() && message["id"].as_u64() == Some(FORK_GOAL_REQUEST_ID) {
            if !message["error"].is_null() {
                bail!("Codex thread/goal/set could not restore the native goal. Check the remaining budget and Codex version.");
            }
            let expected = self.fork_goal_request()?;
            super::requests::verify_goal(&message["result"]["goal"], &expected["params"])?;
            return self.send_thread_request();
        }
        // A successful goal/set on the unloaded parent does not establish
        // inheritance. Check the child before publishing readiness.
        let message = if message.get("method").is_none()
            && message["id"] == super::requests::VERIFY_GOAL_REQUEST_ID
            && self
                .account
                .as_ref()
                .is_some_and(|account| account.pending_goal_check.is_some())
        {
            let account = self.account.as_mut().context("missing Codex account")?;
            let saved = account
                .pending_goal_check
                .take()
                .context("missing fork response")?;
            let thread = required_json_string(&saved, "/result/thread/id")?;
            let goal = account
                .terminal_goal
                .as_ref()
                .context("missing Codex goal")?;
            ensure!(
                message["error"].is_null(),
                "Codex thread/goal/get failed. Check for Codex and Mutator updates."
            );
            super::requests::verify_goal(&message["result"]["goal"], &goal.restore_params(thread))?;
            account.terminal_goal = None;
            saved
        } else {
            message
        };
        let forking = self
            .account
            .as_ref()
            .is_some_and(|account| account.pending_terminal_fork().is_some());
        let (thread_request_id, method) = if forking {
            (THREAD_FORK_REQUEST_ID, "thread/fork")
        } else {
            match self.resumed_thread_id {
                Some(_) => (THREAD_RESUME_REQUEST_ID, "thread/resume"),
                None => (THREAD_START_REQUEST_ID, "thread/start"),
            }
        };
        if message.get("method").is_none()
            && message.get("id").and_then(Value::as_u64) == Some(thread_request_id)
        {
            if let Some(error) = response_error(&message) {
                if self.model_refused(chat, turn_epoch, &error)? {
                    self.process.begin_fenced_termination();
                    return Ok(());
                }
                if let Some(account) = self.account.as_mut() {
                    if self.resumed_thread_id.as_deref() == Some(account.binding.thread.as_str())
                        && account.binding.terminal_fork.is_none()
                        && account.uses_native_path()
                        && account.retry_stale_resume_path(&error)?
                    {
                        self.process.send(&self.thread_request()?)?;
                        return Ok(());
                    }
                    account.request_recovery(&error, chat)?;
                }
                if self.terminal_fork().is_some() {
                    bail!("Codex {method} failed. Check the selected account and Codex version before retrying. The private conversation was kept.");
                }
                bail!("Codex {method} failed: {error}");
            }
            ensure!(
                message["error"].is_null(),
                "Codex {method} returned a malformed error"
            );
            let thread_id = message
                .pointer("/result/thread/id")
                .and_then(Value::as_str)
                .filter(|id| !id.trim().is_empty())
                .with_context(|| format!("Codex {method} response omitted result.thread.id"))?
                .to_owned();
            if let Some(fork) = self.terminal_fork() {
                if forking {
                    ensure!(
                        self.account.as_ref().is_some_and(|a| a.fork_request_sent),
                        "unexpected Codex thread/fork response"
                    );
                }
                super::requests::verify_settings(&message["result"], self.model, fork)?;
            } else if let Some(model) = message["result"].get("model") {
                ensure!(
                    *model == self.model.id(),
                    "Codex {method} changed the selected model. Check the provider and model settings."
                );
            }
            if self.quarantine
                && message
                    .pointer("/result/thread/environments")
                    .and_then(Value::as_array)
                    .is_none_or(|environments| !environments.is_empty())
            {
                // `self.thread_id` is still unset here and `submit` needs it,
                // so no message has reached the model.
                self.process.begin_fenced_termination();
                bail!(
                    "SeedDesk did not start this Quarantine review: Codex did not confirm that it \
                     has no place to run programs. Check for Codex and Mutator updates, then start \
                     the review again."
                );
            }
            if forking {
                crate::agents::codex_fork::validate_thread(&thread_id)?;
                ensure!(
                    self.account
                        .as_ref()
                        .and_then(|account| account.pending_terminal_fork())
                        .is_some_and(|fork| fork.thread != thread_id),
                    "Codex returned the source conversation instead of a new fork"
                );
                ensure!(
                    message
                        .pointer("/result/thread/path")
                        .and_then(Value::as_str)
                        .is_some(),
                    "Codex fork response omitted its durable history path"
                );
                ensure!(
                    self.account
                        .as_ref()
                        .and_then(|account| account.sandbox_fork_path())
                        .is_some_and(|source| message
                            .pointer("/result/thread/path")
                            .and_then(Value::as_str)
                            .is_some_and(|path| source != Path::new(path))),
                    "Codex returned the source history path instead of a new fork"
                );
            }
            if let Some(requested) = &self.resumed_thread_id {
                ensure!(
                    *requested == thread_id,
                    "Codex resumed a different thread. Check the selected account before retrying."
                );
            }
            if let Some(account) = self
                .account
                .as_mut()
                .filter(|account| account.terminal_goal.is_some())
            {
                ensure!(
                    account.pending_goal_check.is_none(),
                    "duplicate Codex thread response during goal verification"
                );
                account.pending_goal_check = Some(message);
                self.process.send(&json!({"id":super::requests::VERIFY_GOAL_REQUEST_ID,"method":"thread/goal/get","params":{"threadId":thread_id}}))?;
                return Ok(());
            }
            self.collaboration.set_root_thread(&thread_id);
            chat.live_subordinate_agents = self.collaboration.live_count();
            if let Some(account) = self.account.as_mut() {
                let switching = account.binding.account != account.selected.id
                    && !account.binding.account.is_empty();
                if switching {
                    chat.apply_and_record(crate::TranscriptRecord::System {
                        text: format!(
                            "Continuing with Codex account {}.",
                            account.selected.display_name()
                        ),
                        at_unix_ms: None,
                    });
                }
                let reconstructed = account.binding.fallback_requested;
                account.ready(
                    &thread_id,
                    message
                        .pointer("/result/thread/path")
                        .and_then(Value::as_str),
                )?;
                if reconstructed {
                    chat.apply_and_record(crate::TranscriptRecord::System {
                        text: "Codex could not reopen its conversation after the account switch. Continuing from this chat's saved history.".into(),
                        at_unix_ms: None,
                    });
                }
            }
            self.thread_id = Some(thread_id);
            // A thread taken up again can announce a turn of its own before
            // this answer, and that turn is running rather than ready.
            chat.status = if self.turn_active {
                ChatStatus::Waiting
            } else {
                ChatStatus::Ready
            };
            diagnostic_chat_ready(chat_id, Backend::Codex)?;
            return Ok(());
        }
        // A `turn/steer` refusal is scoped to that message and means the named turn ended
        // before delivery, which is a normal race rather than a broken chat.
        if let Some(answer) = codex_steer_answer(&mut self.outstanding_steers, &message) {
            if let CodexSteerAnswer::Refused { text: _, detail } = answer {
                diagnostic_steer_refused(chat_id, Backend::Codex, &detail)?;
            }
            return Ok(());
        }
        if let Some(error) = response_error(&message) {
            if message.get("method").is_none()
                && message
                    .get("id")
                    .and_then(Value::as_u64)
                    .is_some_and(|id| self.turn_request_id == Some(id))
            {
                let usage_limit = codex_usage_limit_window(&message, &error);
                if usage_limit.is_none() && self.model_refused(chat, turn_epoch, &error)? {
                    self.turn_active = false;
                    self.turn_id = None;
                    self.turn_request_id = None;
                    return Ok(());
                }
                if let Some(account) = self.account.as_mut() {
                    account.request_recovery(&error, chat)?;
                }
                if let Some(window) = chat.provider_wait_window(usage_limit, &error) {
                    self.turn_active = false;
                    self.turn_id = None;
                    self.turn_request_id = None;
                    chat.fail_turn_for_usage(turn_epoch, Backend::Codex, window, error);
                    if let (Some(account), Some(wait)) = (&mut self.account, chat.usage_limit) {
                        if crate::account_handover_wait(wait) {
                            account.note_quota_failure(wait.observed_unix_ms)?;
                        }
                    }
                    return Ok(());
                }
            }
            bail!("Codex request failed: {error}");
        }
        // The answer to this window's own turn request names the turn it
        // opened, which is what a message written into that turn must name.
        // A server request numbered from the server's own sequence can carry
        // the same identifier, so only a message with no method is an answer.
        if let Some(request_id) = self.turn_request_id {
            if message.get("method").is_none()
                && message.get("id").and_then(Value::as_u64) == Some(request_id)
            {
                self.turn_request_id = None;
                self.turn_id = Some(required_json_string(&message, "/result/turn/id")?.to_owned());
                if let (Some(thread), Some(turn)) = (&self.thread_id, &self.turn_id) {
                    self.questions
                        .turns
                        .insert(thread.clone(), (turn.clone(), true));
                }
                return Ok(());
            }
        }
        // Still answer subordinate thread server requests so they do not block, without letting
        // them mutate or fail the root turn.
        if !codex_message_belongs_to_root(self.root_thread_id(), &message) {
            if let (Some(method), Some(id)) = (
                message.get("method").and_then(Value::as_str),
                message.get("id"),
            ) {
                self.process.send(&json!({
                    "id": id.clone(),
                    "error": {
                        "code": -32601,
                        "message": format!("Mutator does not yet implement Codex server request {method}")
                    }
                }))?;
            }
            return Ok(());
        }

        chat.record_provider_activity(self.model, turn_epoch, &message)?;
        match message.get("method").and_then(Value::as_str) {
            // The same turn announced to every client of the thread. It
            // arrives alongside the answer above, and names any turn the
            // server started that this window did not ask for.
            Some("turn/started") => {
                self.turn_id = Some(required_json_string(&message, "/params/turn/id")?.to_owned());
                self.turn_active = true;
            }
            Some("item/agentMessage/delta") => {
                let item_id = required_json_string(&message, "/params/itemId")?;
                let delta = required_json_string(&message, "/params/delta")?;
                ensure!(
                    chat.append_assistant_delta(item_id, delta),
                    "Codex output could not be committed to the durable transcript"
                );
                if chat.resolve_usage_limit() {
                    chat.status = ChatStatus::Streaming;
                }
                diagnostic_stream_delta(delta.len(), chat_id, Backend::Codex)?;
            }
            Some("item/completed") => {
                let item = message
                    .pointer("/params/item")
                    .context("item/completed omitted params.item")?;
                if item.get("type").and_then(Value::as_str) == Some("contextCompaction") {
                    let item_id = required_json_string(item, "/id")?;
                    ensure!(
                        !item_id.is_empty(),
                        "Codex context compaction omitted its identity"
                    );
                    ensure!(
                        chat.note_context_compaction(self.model, item_id),
                        "Codex context compaction could not be committed to the durable transcript"
                    );
                } else {
                    apply_codex_completed_item(item, chat)?;
                }
            }
            // Cumulative thread usage reported after every turn and resent unchanged on resume;
            // must replace the model's recorded figure rather than be added to it.
            Some("thread/tokenUsage/updated") => match codex_token_totals(&message) {
                Some(totals) => {
                    let prior_spend = self
                        .account
                        .as_ref()
                        .map_or(0.0, |account| account.binding.prior_spend);
                    let Some(rates) = self.model.token_rates() else {
                        return Ok(());
                    };
                    let total_usd = totals.priced(rates);
                    if !total_usd.is_finite() || total_usd < 0.0 {
                        return Ok(());
                    }
                    let thread = self.root_thread_id().unwrap_or_default().to_owned();
                    let key = self.model.context_key().to_owned();
                    let prior = chat
                        .spend_provider_baselines
                        .get(&key)
                        .filter(|prior| prior.thread == thread);
                    // `last` is one model request, not the whole turn, and resumed totals may
                    // include prior
                    // recorded charges; use an unknown first report as a baseline and count only
                    // growth.
                    let baseline = prior.map_or_else(
                        || {
                            if self.resumed_thread_id.is_some() {
                                total_usd
                            } else {
                                0.0
                            }
                        },
                        |prior| prior.total_usd,
                    );
                    if chat.spend_availability.unreadable() {
                        let growth = (total_usd - baseline).max(0.0);
                        if growth > 0.0 {
                            *chat.spend.codex_usd.entry(key.clone()).or_default() += growth;
                        }
                    } else {
                        chat.spend
                            .price_codex_usage(self.model, totals, prior_spend);
                    }
                    chat.spend_provider_baselines.insert(
                        key,
                        crate::ProviderSpendBaseline {
                            thread,
                            total_usd: total_usd.max(baseline),
                        },
                    );
                }
                // An unreadable usage report costs the chat its figure, never the conversation;
                // emit a diagnostic rather than failing or ending the turn.
                None => diagnostic_usage_unreadable(chat_id, Backend::Codex)?,
            },
            Some("turn/completed") => {
                if self.turn_id.is_none() && self.question_turn_is_starting(chat) {
                    // The reply's start response names the new turn before it
                    // can complete. A delayed old completion cannot clear it.
                    return Ok(());
                }
                if message
                    .pointer("/params/turn/id")
                    .and_then(Value::as_str)
                    .zip(self.turn_id.as_deref())
                    .is_some_and(|(ended, current)| ended != current)
                {
                    return Ok(());
                }
                let status = required_json_string(&message, "/params/turn/status")?;
                chat.interrupt_provider_activity_turn(self.model, turn_epoch)?;
                self.turn_active = false;
                self.turn_id = None;
                self.turn_request_id = None;
                if status == "completed" {
                    if let Some(account) = self.account.as_mut() {
                        account.confirmed_turn()?;
                    }
                    chat.finish_turn_notices(turn_epoch, TurnOutcome::Completed);
                    chat.completed_turns = chat.completed_turns.saturating_add(1);
                    if chat.resolve_usage_limit() {
                        chat.status = ChatStatus::Ready;
                    }
                    diagnostic_turn_completed(chat.completed_turns, chat_id, Backend::Codex)?;
                } else {
                    let error = message.pointer("/params/turn/error");
                    let detail = error
                        .and_then(|error| error.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or("Codex turn did not complete");
                    let usage_limit = codex_usage_limit_window(&message, detail);
                    if status == "failed"
                        && usage_limit.is_none()
                        && self.model_refused(chat, turn_epoch, detail)?
                    {
                        diagnostic_turn_failed(chat_id, Backend::Codex, detail)?;
                        return Ok(());
                    }
                    if let Some(account) = self.account.as_mut() {
                        if status == "failed" {
                            account.request_recovery(detail, chat)?;
                        } else {
                            account.request_fallback(detail, chat)?;
                        }
                    }
                    let shown = self
                        .account
                        .as_ref()
                        .and_then(|account| account.turn_failure_text(detail));
                    let detail = format!("{detail} (status {status})");
                    diagnostic_turn_failed(chat_id, Backend::Codex, &detail)?;
                    let detail = shown.unwrap_or(detail);
                    match chat.provider_wait_window(usage_limit, &detail) {
                        Some(window) => {
                            chat.fail_turn_for_usage(turn_epoch, Backend::Codex, window, detail);
                            if let (Some(account), Some(wait)) =
                                (&mut self.account, chat.usage_limit)
                            {
                                if crate::account_handover_wait(wait) {
                                    account.note_quota_failure(wait.observed_unix_ms)?;
                                }
                            }
                        }
                        None => {
                            if self
                                .account
                                .as_ref()
                                .is_some_and(|account| account.recovery_requested.is_some())
                            {
                                chat.fail_turn_recoverably_with_text(
                                    turn_epoch,
                                    format!("Error: {detail}"),
                                );
                            } else {
                                chat.fail_turn_recoverably(turn_epoch, detail);
                            }
                        }
                    }
                }
            }
            Some(method) if message.get("id").is_some() => {
                let id = message["id"].clone();
                self.process.send(&json!({
                    "id": id,
                    "error": {
                        "code": -32601,
                        "message": format!("Mutator does not yet implement Codex server request {method}")
                    }
                }))?;
                // A new optional request may be independent of the
                // running turn. Codex owns the outcome after our refusal.
            }
            _ => {}
        }
        Ok(())
    }
}
