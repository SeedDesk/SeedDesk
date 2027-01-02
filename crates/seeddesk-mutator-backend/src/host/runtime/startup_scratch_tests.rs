use super::*;
use crate::tests_prelude::*;
use seeddesk_test_seal::descriptors::ForkedDescriptorHolder;
use std::os::unix::fs::DirBuilderExt;

const GUARDIAN_EPOCH: &str = "11111111-2222-4333-8444-555555555555";
const HOST_NONCE: &str = "0123456789abcdef0123456789abcdef";

fn bootstrap_for(
    workspace: &ChatWorkspace,
    host_nonce: &str,
    ipc_socket_name: &str,
    expected_previous_owner_socket: Option<String>,
) -> ChatHostBootstrap {
    ChatHostBootstrap {
        version: CHAT_HOST_BOOTSTRAP_VERSION,
        guardian_pid: unsafe { libc::getppid() } as u32,
        guardian_epoch: GUARDIAN_EPOCH.into(),
        host_nonce: host_nonce.into(),
        identity: workspace.identity.clone(),
        ipc_socket_name: ipc_socket_name.into(),
        expected_previous_owner_socket,
        resuming_stored_chat: true,
        provider_deferred: true,
        project_root: workspace.canonical_root.clone(),
        codex: "/bin/false".into(),
        claude: "/bin/false".into(),
        gemini: "/bin/false".into(),
        pi: "/bin/false".into(),
        rediscover_provider_paths: false,
    }
}

fn fork_presence_holder(store: &ChatStore, identity: &str) -> ForkedDescriptorHolder {
    // The real child inherits an InheritedFlock; closing this process's
    // descriptor cannot release its open-file description.
    let presence = seeddesk_core::lock_diagnostics::contention::with_seed(None, || {
        store
            .claim_chat_process_presence(identity)
            .unwrap()
            .unwrap()
    });
    let holder = ForkedDescriptorHolder::fork();
    drop(presence);
    holder
}

#[test]
fn host_startup_reclaims_interrupted_scratch_only_after_prior_processes_end() {
    seeddesk_test_seal::seal_test!();
    for prior_process in [false, true] {
        let (_temporary, host, chat) = test_hosted_single_chat(787);
        let workspace = host.session.workspace.clone();
        let identity = workspace.identity.clone();
        let store = host.session.ownership.store.clone();
        let bootstrap = bootstrap_for(&workspace, HOST_NONCE, "i-787-scratch-recovery.sock", None);
        drop(chat);
        drop(host);
        let abandoned = workspace
            .private_state_directory
            .join("diagnostic-scratch")
            .join(&identity)
            .join("run-abandoned");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&abandoned)
            .unwrap();
        seeddesk_atomic_file::write(abandoned.join("derived"), b"synthetic output").unwrap();

        if prior_process {
            let holder = fork_presence_holder(&store, &identity);
            let error = ChatHostRuntime::open_using(&bootstrap, || Ok("/bin/false".into()))
                .err()
                .expect("a prior process must prevent startup");
            assert!(
                format!("{error:#}").contains("previous chat host's provider, build, or cleanup"),
                "{error:#}"
            );
            assert!(
                abandoned.join("derived").exists(),
                "a live predecessor's scratch must remain"
            );
            drop(holder);
        }

        let runtime = ChatHostRuntime::open_using(&bootstrap, || Ok("/bin/false".into())).unwrap();
        assert!(
            !abandoned.exists(),
            "actual startup must reclaim interrupted scratch"
        );
        assert!(
            runtime.host.session.runner.is_none(),
            "recovery starts no provider"
        );
        assert!(runtime._process_presence.is_some());
        seeddesk_core::lock_diagnostics::contention::with_seed(None, || {
            assert!(
                store
                    .probe_chat_process_exclusion(&identity)
                    .unwrap()
                    .is_none(),
                "the host must keep its original process fence after cleanup"
            );
            assert!(
                store
                    .claim_chat_process_presence(&identity)
                    .unwrap()
                    .is_some(),
                "the same fence must finish downgraded to shared presence"
            );
        });
        drop(runtime);
    }
}

/// A host rebuilt after a crash starts while the kernel is still finishing
/// the processes its guardian killed: it waits for the last of them rather
/// than failing a recovery that only had to wait a moment.
#[test]
fn a_host_rebuilt_after_a_crash_waits_for_the_killed_processes_to_exit() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, host, chat) = test_hosted_single_chat(788);
    let workspace = host.session.workspace.clone();
    let identity = workspace.identity.clone();
    let store = host.session.ownership.store.clone();
    drop(chat);
    drop(host);
    let crashed = crate::GuardianHostedChatDescriptor {
        identity: identity.clone(),
        guardian_epoch: GUARDIAN_EPOCH.into(),
        host_nonce: HOST_NONCE.into(),
        ipc_socket_name: "i-788-crashed.sock".into(),
        host_pid: 788,
    };
    store.write_owner_host(&identity, &crashed, true).unwrap();
    let bootstrap = bootstrap_for(
        &workspace,
        "fedcba9876543210fedcba9876543210",
        "i-788-rebuilt.sock",
        Some(crashed.ipc_socket_name),
    );
    // A killed process the kernel has not finished still holds its inherited
    // presence, as the forked holder does until it is released.
    let holder = fork_presence_holder(&store, &identity);
    let waiting = crate::store::CHAT_PROCESS_EXIT_WAITING.subscribe().unwrap();
    let exited = std::thread::spawn(move || {
        let deadline = test_deadline(std::time::Duration::from_secs(30));
        assert!(
            seeddesk_wait::ready(&*waiting, seeddesk_wait::Interest::Readable, &|| {
                seeddesk_test_seal::hang_guard::remaining(deadline)
            })
            .unwrap(),
            "the rebuilt host never waited for the killed process"
        );
        drop(holder);
    });
    let runtime = ChatHostRuntime::open_using(&bootstrap, || Ok("/bin/false".into()))
        .expect("the rebuilt host starts once the killed process has exited");
    exited.join().unwrap();
    assert!(runtime._process_presence.is_some());
}
