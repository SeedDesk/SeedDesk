use super::ChatHostRuntime;
use crate::{
    read_private_json, AccountProvider, AccountsStore, AgentClient, ChatAgent, ChatHostAccountWire,
    ChatStore, ClaudeSessionContext, CodexSessionBinding, CodexSessionContext, ConversationCore,
};

impl ChatHostRuntime {
    /// Publish the provider's startup account; it stays fixed across idle, gate-parked, or limit
    /// waits until a replacement provider picks another.
    /// A provider started with only one login clears it so single-login chats keep the snapshot
    /// shape a window of any age reads.
    pub fn poll_provider_account(&mut self) {
        let Some(runner) = self.host.session.runner.as_ref() else {
            return;
        };
        let running = running_provider_account(&runner.client);
        if self.provider_account != running {
            self.provider_account = running;
            self.revision = self.revision.wrapping_add(1).max(1);
        }
    }
}

fn running_provider_account(client: &AgentClient) -> Option<ChatHostAccountWire> {
    let (provider, account) = match client {
        AgentClient::Pi(_) => return None,
        AgentClient::Codex(client) => client
            .account
            .as_ref()
            .filter(|context| context.managed_accounts)
            .map(|context| (AccountProvider::Codex, &context.selected.id))?,
        AgentClient::Claude(client) => client
            .account
            .as_ref()
            .filter(|context| context.managed_accounts)
            .map(|context| (AccountProvider::Claude, &context.selected.id))?,
        AgentClient::Gemini(client) => client
            .account
            .as_ref()
            .filter(|context| context.managed_accounts)
            .map(|context| (AccountProvider::Gemini, &context.selected.id))?,
    };
    Some(ChatHostAccountWire {
        backend: provider.backend(),
        account: account.clone(),
    })
}

/// Read the recorded account for a host starting without a provider (post-restart
/// parked/limit-waiting chats have none until the wait ends), using the turn-holder or latest
/// message in mixed chats.
/// Never-run, pre-account, single-login, and unreadable records yield None: this is a label, never
/// a reason to refuse a host.
pub(super) fn recorded_provider_account(
    store: &ChatStore,
    identity: &str,
    core: &ConversationCore,
) -> Option<ChatHostAccountWire> {
    recorded_provider_account_in(store, identity, core, |provider| {
        AccountsStore::discover(provider).is_ok_and(|accounts| accounts.is_configured())
    })
}

fn recorded_provider_account_in(
    store: &ChatStore,
    identity: &str,
    core: &ConversationCore,
    configured: impl FnOnce(AccountProvider) -> bool,
) -> Option<ChatHostAccountWire> {
    let model = match core.agent {
        ChatAgent::Single { model } => model,
        ChatAgent::Mixed => core
            .voice
            .or_else(|| core.messages.iter().rev().find_map(|message| message.model))?,
    };
    let backend = model.backend()?;
    let provider = AccountProvider::of(backend).filter(|provider| configured(*provider))?;
    let account = match provider {
        AccountProvider::Claude => {
            ClaudeSessionContext::recorded_account(store, identity, model).ok()??
        }
        AccountProvider::Codex => read_private_json::<CodexSessionBinding>(
            &CodexSessionContext::path(store, identity, model),
        )
        .ok()??
        .account
        .clone(),
        AccountProvider::Gemini => {
            crate::GeminiSessionContext::recorded_account(store, identity, model).ok()??
        }
    };
    (!account.is_empty()).then_some(ChatHostAccountWire { backend, account })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::runtime::test_support::*;
    use crate::tests_prelude::*;

    const SECOND: &str = "77777777777777777777777777777777";

    /// A Claude provider started on `account`, or on no account context at
    /// all; `managed` says whether its person had configured accounts.
    #[track_caller]
    fn claude_runner(
        runtime: &ChatHostRuntime,
        account: Option<&str>,
        managed: bool,
    ) -> AgentRunner {
        let identity = runtime.host.session.workspace.identity.clone();
        let context = account.map(|account| {
            let accounts = crate::AccountsStore::at(
                crate::AccountProvider::Claude,
                runtime.host.session.workspace.path.join(".claude-accounts"),
            );
            let mut selected = accounts.read().unwrap().accounts.remove(0);
            selected.id = account.to_owned();
            let mut context = crate::ClaudeSessionContext::for_test(
                runtime.host.session.ownership.store.clone(),
                &identity,
                accounts,
                selected,
                crate::ClaudeSessionBinding::default(),
            );
            context.managed_accounts = managed;
            Box::new(context)
        });
        let agent_identity = AgentIdentity::of_chat(runtime.core.agent, &identity)
            .unwrap()
            .unwrap();
        let process = AgentProcess::start(Command::new("/bin/cat"), Backend::Claude).unwrap();
        let mut client = test_claude_client(&agent_identity, process);
        client.account = context;
        client.session_id = "claude-session".to_owned();
        client.model = AgentModel::ClaudeOpus;
        client.resumed = true;
        client.turn_active = false;
        let mut runner = test_agent_runner(agent_identity, AgentClient::Claude(client));
        runner.session_recorded = false;
        runner.turn_epoch = 1;
        runner
    }

    #[track_caller]
    fn runtime(chat_id: u64, model: AgentModel) -> (TempDir, ChatHostRuntime) {
        let (temporary, host, chat) = test_hosted_single_chat_for(chat_id, model);
        let runtime = test_chat_host_runtime(
            host,
            chat,
            "44444444-5555-4666-8777-888888888888",
            TEST_NONCE,
            &format!("i-{chat_id}-account.sock"),
        );
        (temporary, runtime)
    }

    fn claude(account: &str) -> Option<ChatHostAccountWire> {
        Some(ChatHostAccountWire {
            backend: Backend::Claude,
            account: account.to_owned(),
        })
    }

    #[test]
    fn the_snapshot_names_the_account_the_running_provider_was_started_on() {
        let (_temporary, mut runtime) = runtime(881, AgentModel::ClaudeOpus);
        runtime.poll_provider_account();
        assert_eq!(runtime.snapshot(None).provider_account, None);

        runtime.host.session.runner = Some(claude_runner(&runtime, Some(SECOND), true));
        let before = runtime.revision;
        runtime.poll_provider_account();
        assert_ne!(
            runtime.revision, before,
            "a window reading NotModified would never see the account"
        );
        assert_eq!(runtime.snapshot(None).provider_account, claude(SECOND));
        let settled = runtime.revision;
        runtime.poll_provider_account();
        assert_eq!(
            runtime.revision, settled,
            "an unchanged account must not make every poll a new snapshot"
        );

        // A replacement on another account is the only way the answer moves.
        runtime.host.session.runner =
            Some(claude_runner(&runtime, Some(crate::DEFAULT_ACCOUNT), true));
        runtime.poll_provider_account();
        assert_eq!(
            runtime.snapshot(None).provider_account,
            claude(crate::DEFAULT_ACCOUNT)
        );
    }

    #[test]
    fn the_account_outlives_its_provider_until_a_provider_without_one_answers() {
        let (_temporary, mut runtime) = runtime(882, AgentModel::ClaudeOpus);
        runtime.host.session.runner = Some(claude_runner(&runtime, Some(SECOND), true));
        runtime.poll_provider_account();
        runtime.host.session.runner = None;
        let settled = runtime.revision;
        runtime.poll_provider_account();
        assert_eq!(runtime.snapshot(None).provider_account, claude(SECOND));
        assert_eq!(runtime.revision, settled);

        runtime.host.session.runner = Some(claude_runner(&runtime, None, true));
        runtime.poll_provider_account();
        assert_eq!(runtime.snapshot(None).provider_account, None);
        assert_ne!(runtime.revision, settled);
    }

    #[test]
    fn a_chat_on_the_only_login_writes_no_account_field_at_all() {
        let (_temporary, mut runtime) = runtime(885, AgentModel::ClaudeOpus);
        runtime.host.session.runner =
            Some(claude_runner(&runtime, Some(crate::DEFAULT_ACCOUNT), false));
        let settled = runtime.revision;
        runtime.poll_provider_account();
        assert_eq!(runtime.revision, settled);
        let snapshot = serde_json::to_value(runtime.snapshot(None)).unwrap();
        assert!(
            snapshot.get("provider_account").is_none(),
            "a window of any age must read the ordinary snapshot of a chat with one login"
        );
    }

    #[test]
    fn a_host_without_a_provider_reads_the_account_from_the_chat_record() {
        let (_temporary, runtime) = runtime(883, AgentModel::ClaudeOpus);
        let store = &runtime.host.session.ownership.store;
        let identity = &runtime.host.session.workspace.identity;
        assert_eq!(
            recorded_provider_account_in(store, identity, &runtime.core, |_| true),
            None,
            "a chat that never ran on an account has nothing to name"
        );
        store
            .replace_sidecar(
                &ClaudeSessionContext::path(store, identity, AgentModel::ClaudeOpus),
                &serde_json::to_vec(&crate::ClaudeSessionBinding {
                    account: SECOND.to_owned(),
                    quota_failure: None,
                })
                .unwrap(),
            )
            .unwrap();
        assert_eq!(
            recorded_provider_account_in(store, identity, &runtime.core, |_| true),
            claude(SECOND)
        );
        assert_eq!(
            recorded_provider_account_in(store, identity, &runtime.core, |_| false),
            None,
            "a provider with only the one login is not named, whatever an old record says"
        );

        let (_temporary, runtime) = self::runtime(884, AgentModel::CodexSol);
        let store = &runtime.host.session.ownership.store;
        let identity = &runtime.host.session.workspace.identity;
        store
            .replace_sidecar(
                &CodexSessionContext::path(store, identity, AgentModel::CodexSol),
                &serde_json::to_vec(&CodexSessionBinding {
                    account: SECOND.to_owned(),
                    thread: "thread".to_owned(),
                    ..Default::default()
                })
                .unwrap(),
            )
            .unwrap();
        assert_eq!(
            recorded_provider_account_in(store, identity, &runtime.core, |_| true),
            Some(ChatHostAccountWire {
                backend: Backend::Codex,
                account: SECOND.to_owned(),
            })
        );
    }
}
