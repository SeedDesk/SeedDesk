use super::*;
use crate::host::runtime::test_support::*;
use crate::test_git::git_head as head_oid;
use crate::tests_prelude::*;
use std::io::{BufRead, BufReader};

const CODEX_DNS_DIAGNOSTIC: &[u8] = b"ERROR codex_api::endpoint::responses_websocket: failed to connect: failed to lookup address information\n";

#[track_caller]
fn merge_in_progress(path: &Path) -> bool {
    test_git_status(path, &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"]).unwrap()
}

#[track_caller]
fn commit_and_head(path: &Path, relative: &str, contents: &str, message: &str) -> String {
    commit_file(path, relative, contents, message);
    head_oid(path)
}

#[track_caller]
fn start_test_ipc_server(
    store: &ChatStore,
    gateway: Arc<vm_controller::VmGateway>,
) -> ChatHostIpcServer {
    let socket_name = format!("i-{}.sock", uuid::Uuid::new_v4().simple());
    ChatHostIpcServer::start(store, &socket_name, TEST_EPOCH, TEST_NONCE, gateway).unwrap()
}

fn wire_request(request_id: &str, command: ChatHostWireCommand) -> ChatHostWireRequest {
    test_chat_host_wire_request(request_id, TEST_EPOCH, TEST_NONCE, command)
}

#[track_caller]
fn assert_command_accepted(response: &ChatHostWireResponse, needle: &str) {
    assert!(response.ok, "{response:?}");
    assert!(
        matches!(
            response.payload,
            Some(ChatHostWirePayload::Command {
                accepted: true,
                ref outcome,
            }) if outcome.contains(needle)
        ),
        "{response:?}"
    );
}

#[track_caller]
fn assert_wire_refused(response: &ChatHostWireResponse, needle: &str) {
    assert!(!response.ok, "{response:?}");
    assert!(
        response
            .error
            .as_deref()
            .is_some_and(|error| error.contains(needle)),
        "{response:?}"
    );
}

#[track_caller]
fn json_round_trip<T>(value: &T) -> serde_json::Value
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let encoded = serde_json::to_value(value).unwrap();
    let decoded = serde_json::from_value::<T>(encoded.clone()).unwrap();
    assert_eq!(&decoded, value);
    encoded
}

#[track_caller]
fn poll_until(deadline: std::time::Instant, context: &str, mut step: impl FnMut() -> bool) {
    while !step() {
        assert!(
            seeddesk_test_seal::hang_guard::now() < deadline,
            "{context}"
        );
    }
}

#[track_caller]
fn test_pipe(nonblock: bool) -> (File, File) {
    let mut descriptors = [0; 2];
    let flags = if nonblock {
        libc::O_CLOEXEC | libc::O_NONBLOCK
    } else {
        libc::O_CLOEXEC
    };
    assert_eq!(unsafe { libc::pipe2(descriptors.as_mut_ptr(), flags) }, 0);
    unsafe {
        (
            File::from_raw_fd(descriptors[0]),
            File::from_raw_fd(descriptors[1]),
        )
    }
}

#[track_caller]
fn expect_transport_problem(event: AgentEvent) -> (String, u64, std::time::Instant) {
    match event {
        AgentEvent::TransportProblem {
            detail,
            turn_epoch,
            observed_at,
        } => (detail, turn_epoch, observed_at),
        _ => panic!("expected a transport diagnostic"),
    }
}

#[track_caller]
fn stall_ipc_workers(socket_path: &Path) -> Vec<UnixStream> {
    (0..CHAT_HOST_CONNECTION_WORKERS)
        .map(|_| UnixStream::connect(socket_path).unwrap())
        .collect()
}

#[track_caller]
fn read_ipc_response(client: UnixStream, worker: thread::JoinHandle<()>) -> ChatHostWireResponse {
    let mut response = String::new();
    BufReader::new(client).read_line(&mut response).unwrap();
    worker.join().unwrap();
    serde_json::from_str(&response).unwrap()
}

fn proposal_conflict(
    operation_id: &str,
    proposal_id: &str,
    proposal_oid: String,
    integration_oid: String,
    notice: Option<&str>,
) -> ProposalConflictMerge {
    ProposalConflictMerge {
        repositories: Vec::new(),
        operation_id: operation_id.to_owned(),
        proposal_id: proposal_id.to_owned(),
        proposal_oid,
        integration_oid,
        model: AgentModel::ClaudeOpus,
        notice: notice.map(str::to_owned),
    }
}

#[track_caller]
fn merge_delegated_conflict(worktree: &Path, conflict: &ProposalConflictMerge) -> IncomingMerge {
    merge_proposal_conflict_into_worktree(
        &ChatGitPlaces::from_worktree_pointers(worktree).unwrap(),
        conflict,
        "the Merge Manager's delegated integration",
        &mut |_| {},
    )
    .unwrap()
}

#[track_caller]
fn publish_stage_failing_final_sync(
    store: &ChatStore,
    identity: &str,
    staged: TranscriptRecorder,
    link_context: &str,
    sync_error: &str,
) -> TranscriptRecorder {
    store
        .publish_staged_recorder_observed_and_sync(
            identity,
            staged,
            |_| {},
            |file, _, destination| hard_link_open_file(file, destination, link_context),
            |_| Err(anyhow::anyhow!("{sync_error}")),
        )
        .unwrap()
}

#[track_caller]
fn publish_stage_failing_link(
    store: &ChatStore,
    identity: &str,
    staged: TranscriptRecorder,
    link_error: &str,
    sync_panic: &str,
) -> TranscriptRecorder {
    store
        .publish_staged_recorder_observed_and_sync(
            identity,
            staged,
            |_| {},
            |_, _, _| Err(anyhow::anyhow!("{link_error}")),
            |_| panic!("{sync_panic}"),
        )
        .unwrap()
}

fn arg_value<'a>(arguments: &'a [String], flag: &str) -> Option<&'a str> {
    arguments
        .iter()
        .position(|argument| argument == flag)
        .and_then(|index| arguments.get(index + 1))
        .map(String::as_str)
}

#[track_caller]
fn install_test_lab_bundle(runtime: &ChatHostRuntime, head_oid: &str, fault_twins: bool) {
    let workspace = &runtime.host.session.workspace;
    let receipt = write_test_vm_lab_bundle_with(workspace, head_oid, fault_twins);
    let (_, artifacts) = restore_vm_lab_bundle(workspace)
        .unwrap()
        .expect("the test diagnostic bundle restores");
    let mut state = runtime
        .host
        .session
        .build_broker
        .build_state
        .lock()
        .unwrap();
    state.revision = state.revision.wrapping_add(1);
    state.lab_bundle = Some((receipt, artifacts));
}

#[track_caller]
fn dormant_claude_rig(chat_id: u64, script_name: &str, retains_dormant_build: bool) -> HostTestRig {
    let mut rig = HostTestRig::single(chat_id);
    let recorded = test_agent_session(Backend::Claude, &claude_session_id(&rig.identity).unwrap());
    rig.store
        .write_agent_session(&rig.identity, &recorded)
        .unwrap();
    if retains_dormant_build {
        rig.runtime.host.session.retains_dormant_build = true;
    } else {
        assert!(!rig.runtime.host.session.retains_dormant_build);
    }
    assert!(rig.runtime.host.session.runner.is_none());
    rig.install_fake_executables(
        script_name,
        "#!/bin/sh\nwhile IFS= read -r line; do :; done\n",
    );
    rig.runtime.core.status = ChatStatus::Ready;
    rig
}

#[track_caller]
fn run_dormant_conflicting_merge(
    chat_id: u64,
    script_name: &str,
    retains_dormant_build: bool,
    request_id: &str,
) -> HostTestRig {
    let mut rig = dormant_claude_rig(chat_id, script_name, retains_dormant_build);
    commit_file(
        rig.canonical_root(),
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { canonical() }\n",
        "canonical work",
    );
    commit_file(
        rig.worktree(),
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { chat() }\n",
        "chat work",
    );
    assert!(rig.runtime.core.apply_and_record(TranscriptRecord::User {
        item: None,
        text: "Implement the chat's work.".to_owned(),
        at_unix_ms: None,
    }));
    let response = rig.answer(
        request_id,
        ChatHostWireCommand::Merge {
            source: MergeSource::Canonical,
        },
    );
    assert_command_accepted(&response, "needs the agent");
    assert!(rig.runtime.host.session.runner.is_some());
    assert_eq!(rig.runtime.host.session.durable_pending_message_count(), 1);
    assert!(rig
        .runtime
        .core
        .messages
        .iter()
        .any(|message| message.speaker == Speaker::Instruction
            && message.text.contains("crates/seeddesk-desktop/src/main.rs")));
    assert!(merge_in_progress(rig.worktree()));
    rig
}

#[track_caller]
fn snapshot_mut(response: &mut ChatHostWireResponse) -> &mut ChatHostSnapshotWire {
    let Some(ChatHostWirePayload::Snapshot { snapshot }) = response.payload.as_mut() else {
        panic!("the fixture carries a snapshot");
    };
    snapshot
}

#[track_caller]
fn drain_abandoned_chat_stages(
    store: &ChatStore,
    done: impl Fn() -> bool,
    timeout: Duration,
    context: &str,
) -> usize {
    let deadline = seeddesk_test_seal::hang_guard::now() + timeout;
    let mut removed = 0;
    if !done() {
        poll_until(deadline, context, || {
            removed += store.cleanup_abandoned_chat_stages().unwrap().removed;
            done()
        });
    }
    removed
}

#[track_caller]
fn write_repeated_transcript_lines(path: &Path, record: &TranscriptRecord, total: usize) {
    let mut line = serde_json::to_vec(record).unwrap();
    line.push(b'\n');
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt builds the fixture before anything reads it
    let mut file = File::create(path).unwrap();
    for _ in 0..total {
        file.write_all(&line).unwrap();
    }
}

#[track_caller]
fn sync_failing_chat(store: &ChatStore, uuid: &str) -> ConversationCore {
    let mut recorder = store
        .create_recorder(&test_created_record(uuid, 1))
        .unwrap();
    recorder.fault = Some(TranscriptRecorderFault::SyncAfterCompleteWrite);
    let mut chat = chat();
    chat.recorder = Some(recorder);
    chat
}

/// A host whose endpoint closed under the request and then refuses a new
/// connection is gone; one that takes the new connection is still there,
/// and a request that failed any other way proves neither.
#[test]
fn a_request_refused_by_an_endpoint_that_then_takes_nothing_finds_its_host_gone() {
    for kind in [io::ErrorKind::BrokenPipe, io::ErrorKind::ConnectionReset] {
        assert!(peer_closed_before_reading(kind));
    }
    for kind in [
        io::ErrorKind::TimedOut,
        io::ErrorKind::WouldBlock,
        io::ErrorKind::Other,
    ] {
        assert!(!peer_closed_before_reading(kind));
    }
    assert!(host_gone_after_refused_request(true, || false));
    assert!(!host_gone_after_refused_request(true, || true));
    let mut asked = false;
    assert!(!host_gone_after_refused_request(false, || {
        asked = true;
        false
    }));
    assert!(!asked, "a request that was not refused never reconnects");

    // An endpoint whose listener is gone takes no new connection, which
    // is what the second look reads.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("host.sock");
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    assert!(connect_unix_with_timeout(&path, CHAT_CONTROL_CONNECT_TIMEOUT).is_ok());
    drop(listener);
    assert!(connect_unix_with_timeout(&path, CHAT_CONTROL_CONNECT_TIMEOUT).is_err());
}

/// A request's kind is the tag it travels under, so a timing record names
/// it the way the wire does, and no two kinds share a word.
#[test]
fn a_requests_kind_is_its_wire_tag() {
    for command in [
        snapshot_command(),
        ChatHostWireCommand::CoordinatorDecision {
            decision: CoordinatorDecisionWire::SwitchOn,
        },
        ChatHostWireCommand::ToMixed,
        ChatHostWireCommand::DiagnosticAttachSafe,
        ChatHostWireCommand::DiagnosticAttachRecentJournal,
        ChatHostWireCommand::VmScreen,
        ChatHostWireCommand::StopBackgroundTasks,
        ChatHostWireCommand::WindowBadgeAnswered { presses: 2 },
        ChatHostWireCommand::Stop,
        ChatHostWireCommand::CoordinatorStop {
            parent: "0123456789abcdef0123456789abcdef".into(),
        },
        ChatHostWireCommand::SetPiModel {
            provider: "seeddesk-local".to_owned(),
            model_id: "model-one".to_owned(),
        },
    ] {
        let tag = serde_json::to_value(&command).unwrap()["command"].clone();
        assert_eq!(tag, command.kind(), "{command:?}");
        assert!(CHAT_HOST_COMMAND_KINDS.contains(&command.kind()));
    }
    let distinct: std::collections::BTreeSet<_> = CHAT_HOST_COMMAND_KINDS.iter().collect();
    assert_eq!(distinct.len(), CHAT_HOST_COMMAND_KINDS.len());
}

#[test]
fn sandbox_probe_waits_out_launch_pressure_and_a_lagging_positive_observation() {
    let mut attempts = 0;
    let observed = retry_sandbox_probe(true, || {
        attempts += 1;
        match attempts {
            1 => bail!("the namespace was temporarily unavailable"),
            2 => Ok(false),
            _ => Ok(true),
        }
    })
    .unwrap();

    assert!(observed);
    assert_eq!(attempts, 3);

    let mut negative_attempts = 0;
    let observed = retry_sandbox_probe(false, || {
        negative_attempts += 1;
        if negative_attempts == 1 {
            bail!("the namespace was temporarily unavailable");
        }
        Ok(false)
    })
    .unwrap();
    assert!(!observed);
    assert_eq!(negative_attempts, 2);
}

#[test]
fn duplicate_workspace_cleanup_is_iterative_and_never_follows_a_symlink() {
    let temporary = tempfile::tempdir().unwrap();
    let outside = temporary.path().join("outside");
    fs::create_dir(&outside).unwrap();
    seeddesk_atomic_file::write(outside.join("keep"), "untouched").unwrap();

    let root = temporary.path().join("deep");
    fs::create_dir(&root).unwrap();
    let mut directory = root.clone();
    for _ in 0..300 {
        directory = directory.join("d");
        fs::create_dir(&directory).unwrap();
    }
    std::os::unix::fs::symlink(&outside, directory.join("outside-link")).unwrap();
    seeddesk_atomic_file::write(directory.join("leaf"), "remove me").unwrap();

    remove_workspace_entry(&root).unwrap();
    assert!(!root.exists());
    assert_eq!(
        fs::read_to_string(outside.join("keep")).unwrap(),
        "untouched"
    );
}

#[track_caller]
fn anchored_test_branches() -> (TempDir, PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
    let (temporary, repository) = test_repository();
    run_git(&repository, &["branch", "mutator/anchored/chat-1"]);
    run_git(&repository, &["branch", "mutator/plain/chat-2"]);
    let (anchored, anchored_reflog) =
        chat_branch_directories(&repository, "mutator/anchored/chat-1");
    let (plain, plain_reflog) = chat_branch_directories(&repository, "mutator/plain/chat-2");
    anchor_sandbox_bind_directory(&anchored, "chat branch reference directory").unwrap();
    anchor_sandbox_bind_directory(&anchored_reflog, "chat branch reflog directory").unwrap();
    (
        temporary,
        repository,
        anchored,
        anchored_reflog,
        plain,
        plain_reflog,
    )
}

#[test]
fn an_anchored_reference_directory_survives_git_packing_its_references() {
    let (_temporary, repository, anchored, _, plain, _) = anchored_test_branches();
    let anchored_inode = fs::metadata(&anchored).unwrap().ino();

    run_git(&repository, &["pack-refs", "--all", "--prune"]);

    // A sandbox binds the directory itself, not the path leading to it, so
    // one Git removed and recreated is a different directory to every
    // sandbox already holding the old one.
    assert_eq!(fs::metadata(&anchored).unwrap().ino(), anchored_inode);
    assert!(!plain.exists());
    // The anchor holds the directory without holding the reference loose:
    // packing still moved it out, leaving the anchor alone behind.
    assert_eq!(fs::read_dir(&anchored).unwrap().count(), 1);
    assert_eq!(
        checkout_git_stdout(
            &repository,
            &["rev-parse", "mutator/anchored/chat-1"],
            "resolve a packed chat branch",
        )
        .unwrap()
        .trim(),
        head_oid(&repository)
    );
}

#[test]
fn an_anchored_reflog_directory_survives_deleting_its_reference() {
    let (_temporary, repository, _, anchored_reflog, _, plain_reflog) = anchored_test_branches();
    let reflog_inode = fs::metadata(&anchored_reflog).unwrap().ino();

    run_git(&repository, &["branch", "-D", "mutator/anchored/chat-1"]);
    run_git(&repository, &["branch", "-D", "mutator/plain/chat-2"]);

    assert_eq!(fs::metadata(&anchored_reflog).unwrap().ino(), reflog_inode);
    assert!(!plain_reflog.exists());
}

#[test]
fn replacing_a_vm_bundle_withdraws_its_live_projection_before_removing_its_files() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 176).unwrap();
    let head_oid = head_oid(&workspace.path);
    let receipt = write_test_vm_lab_bundle(&workspace, &head_oid);
    let (_, protected) = restore_vm_lab_bundle(&workspace)
        .unwrap()
        .expect("the old diagnostic bundle stands before replacement");
    let state = Arc::new(Mutex::new(BrokerBuildState {
        lab_bundle: Some((receipt, protected)),
        ..BrokerBuildState::default()
    }));

    update_broker_vm_lab_state(&state, None).unwrap();
    prepare_brokered_vm_lab_build(&workspace, false).unwrap();

    let state = state.lock().unwrap();
    assert!(state.lab_bundle.is_none());
    assert_eq!(state.revision, 1);
    assert!(
        !workspace.vm_lab_path.exists(),
        "a failed replacement must not leave vm_status advertising the removed old directory"
    );
}

#[test]
fn a_retained_manager_build_outweighs_mutable_release_output() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 77).unwrap();
    let head = head_oid(&repository);
    let head = head.as_str();

    let shared = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
    let integration = shared.join(MERGE_MANAGER_INTEGRATION_WORKTREE);
    fs::create_dir_all(integration.parent().unwrap()).unwrap();
    run_git(
        &repository,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            integration.to_str().unwrap(),
            head,
        ],
    );
    let integration_release = integration.join("target/release");
    write_test_release_outputs_at(&integration_release);
    let accepted_candidate = test_candidate_id_for_release_outputs(&integration_release);
    drop(
        retain_canonical_build(
            &workspace.common_git_directory,
            &integration_release,
            head,
            &GateScope::Full,
        )
        .unwrap(),
    );

    // Source landing deliberately does not deploy ignored build output
    // into the canonical checkout. Both mutable targets may change after
    // the manager retains the exact accepted runtime.
    let canonical_release = repository.join("target/release");
    write_test_release_outputs_at(&canonical_release);
    seeddesk_atomic_file::write(
        canonical_release.join("seeddesk-desktop"),
        b"stale canonical desktop",
    )
    .unwrap();
    seeddesk_atomic_file::write(
        integration_release.join("seeddesk-desktop"),
        b"unaccepted integration desktop",
    )
    .unwrap();

    inherit_canonical_build(&workspace)
        .unwrap()
        .expect("the landed manager build is the exact accepted canonical build");
    let (_, protected) = restore_protected_build(&workspace)
        .unwrap()
        .expect("the inherited manager build is durable");
    assert_eq!(
        fs::read(protected.publication_path("seeddesk-desktop")).unwrap(),
        b"desktop"
    );
    assert_eq!(
        expected_candidate_id(&protected).unwrap(),
        accepted_candidate
    );
}

#[test]
fn brokered_build_masks_provider_state_but_not_rust_toolchains() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path().join("home");
    let codex = home.join(".codex");
    let claude = home.join(".claude");
    let claude_json = home.join(".claude.json");
    let gemini = home.join(".gemini");
    let antigravity_auth = home.join(".config/antigravity");
    let xdg = temporary.path().join("xdg");
    let xdg_antigravity = xdg.join("antigravity");
    let custom_codex = temporary.path().join("custom-codex");
    let cargo = home.join(".cargo");
    let rustup = home.join(".rustup");
    for directory in [
        &codex,
        &claude,
        &gemini,
        &antigravity_auth,
        &xdg_antigravity,
        &custom_codex,
        &cargo,
        &rustup,
    ] {
        fs::create_dir_all(directory).unwrap();
    }
    seeddesk_atomic_file::write(codex.join("auth.json"), "secret").unwrap();
    seeddesk_atomic_file::write(claude.join(".credentials.json"), "secret").unwrap();
    seeddesk_atomic_file::write(&claude_json, "secret").unwrap();

    let environment = BTreeMap::from([
        (OsString::from("HOME"), home.as_os_str().to_owned()),
        (
            OsString::from("CODEX_HOME"),
            custom_codex.as_os_str().to_owned(),
        ),
        (
            OsString::from("XDG_CONFIG_HOME"),
            xdg.as_os_str().to_owned(),
        ),
    ]);
    let masks = provider_state_masks_from_environment(&environment).unwrap();
    let canonical = |path: &Path| fs::canonicalize(path).unwrap();
    for (path, kind) in [
        (&codex, ProviderStateKind::Directory),
        (&claude, ProviderStateKind::Directory),
        (&claude_json, ProviderStateKind::File),
        (&gemini, ProviderStateKind::Directory),
        (&antigravity_auth, ProviderStateKind::Directory),
        (&xdg_antigravity, ProviderStateKind::Directory),
        (&custom_codex, ProviderStateKind::Directory),
    ] {
        let expected = ProviderStateMask {
            path: canonical(path),
            kind,
        };
        assert!(masks.contains(&expected), "missing mask {expected:?}");
    }
    assert!(masks
        .iter()
        .all(|mask| mask.path != canonical(&cargo) && mask.path != canonical(&rustup)));

    let mut command = Command::new("/usr/bin/true");
    append_provider_state_masks(&mut command, &masks);
    let arguments = command
        .get_args()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    for mask in &masks {
        let path = mask.path.to_string_lossy();
        match mask.kind {
            ProviderStateKind::Directory => assert!(arguments
                .windows(2)
                .any(|pair| { pair[0] == "--tmpfs" && pair[1] == path.as_ref() })),
            ProviderStateKind::File => assert!(arguments.windows(3).any(|triple| {
                triple[0] == "--ro-bind" && triple[1] == "/dev/null" && triple[2] == path.as_ref()
            })),
        }
    }
}

#[test]
fn brokered_build_reapplies_provider_state_masked_by_a_dev_null_bind() {
    const MASKED_HOME_ENV: &str = "SEEDDESK_TEST_MASKED_PROVIDER_HOME";
    if let Some(home) = std::env::var_os(MASKED_HOME_ENV).map(PathBuf::from) {
        let claude_json = home.join(".claude.json");
        let metadata = fs::symlink_metadata(&claude_json).unwrap();
        assert!(metadata.file_type().is_char_device());
        assert_eq!(metadata.rdev(), fs::metadata("/dev/null").unwrap().rdev());

        let environment = BTreeMap::from([(OsString::from("HOME"), home.as_os_str().to_owned())]);
        let masks = provider_state_masks_from_environment(&environment).unwrap();
        assert_eq!(
            masks,
            vec![ProviderStateMask {
                path: fs::canonicalize(&claude_json).unwrap(),
                kind: ProviderStateKind::File,
            }]
        );

        let mut command = Command::new("/usr/bin/true");
        append_provider_state_masks(&mut command, &masks);
        let arguments = command.get_args().collect::<Vec<_>>();
        assert!(arguments.windows(3).any(|triple| {
            triple[0] == "--ro-bind"
                && triple[1] == "/dev/null"
                && triple[2] == claude_json.as_os_str()
        }));
        return;
    }

    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path().join("home");
    fs::create_dir(&home).unwrap();
    let claude_json = home.join(".claude.json");
    seeddesk_atomic_file::write(&claude_json, "secret").unwrap();
    let status = Command::new("/usr/bin/bwrap")
        .args(["--die-with-parent", "--ro-bind", "/", "/", "--ro-bind"])
        .arg("/dev/null")
        .arg(&claude_json)
        .arg("--")
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "host::wire::tests::brokered_build_reapplies_provider_state_masked_by_a_dev_null_bind",
            "--nocapture",
        ])
        .env(MASKED_HOME_ENV, &home)
        .status()
        .unwrap();

    assert!(status.success());
}

/// One command of every kind, each free text the same word, so only the tags tell them apart.
fn one_command_of_every_kind() -> Vec<ChatHostWireCommand> {
    type Cmd = ChatHostWireCommand;
    let word = || "grant".to_owned();
    let agent = || ChatAgent::chosen(AgentModel::ClaudeOpus);
    let model = AgentModel::ClaudeOpus;
    vec![
        Cmd::WindowControl {
            request: seeddesk_core::window_access::WindowSessionCommand::Pick,
        },
        snapshot_command(),
        Cmd::Submit {
            text: word(),
            agent: None,
        },
        Cmd::Instruction { text: word() },
        Cmd::Failure { text: word() },
        Cmd::SystemNote { text: word() },
        Cmd::Handover {
            text: word(),
            model,
            fed: 0,
        },
        Cmd::Merge {
            source: MergeSource::Canonical,
        },
        Cmd::BrowseAsAgent,
        Cmd::ResolveProposalConflict {
            conflict: proposal_conflict("grant", "grant", word(), word(), None),
        },
        Cmd::CarryMergeRepair {
            repair: MergeRepairInstruction {
                operation_id: word(),
                instruction_id: word(),
                operation:
                    seeddesk_workflow::merge_manager_protocol::GitOperationKind::MergeCanonical,
                base_oid: word(),
                incoming_oid: None,
                validation_output_path: None,
                model,
                attempt: 1,
                notice: None,
                repositories: Vec::new(),
                failure: None,
            },
        },
        Cmd::ToMixed,
        Cmd::ToSolo { model },
        Cmd::Candidate {
            action: CandidateAction::Try,
            merge_manager_socket: None,
            request: CandidateRequest::Ordinary,
            repair_operation: None,
        },
        Cmd::Duplicate {
            agent: agent(),
            chat_id: 0,
        },
        Cmd::Dispatch { text: word() },
        Cmd::QuestionReply {
            key: word(),
            answers: None,
        },
        Cmd::DiagnosticReview {
            diagnostic_request_id: word(),
            digest: word(),
        },
        Cmd::DiagnosticDecision {
            diagnostic_request_id: word(),
            digest: word(),
            decision: DiagnosticDecisionWire::ShareOnce,
        },
        Cmd::SoakDecision {
            operation_id: word(),
            digest: word(),
            decision: SoakDecisionWire::Start,
        },
        Cmd::FlakeSignOff {
            targets: vec![crate::flake_gate::FlakeSignOffTarget {
                identity: word(),
                fingerprint: word(),
                name: word(),
            }],
            scope: crate::flake_gate::FlakeSignOffScope::Tests,
        },
        Cmd::DiagnosticAttachSafe,
        Cmd::DiagnosticAttachRecentJournal,
        Cmd::VmControl {
            action: VmControlActionWire::Grant,
        },
        Cmd::CoordinatorDecision {
            decision: CoordinatorDecisionWire::SwitchOn,
        },
        Cmd::KeepGoingMerge {
            step: crate::keep_going::KeepGoingMergeStep::ApproveKept {
                proposal_id: word(),
            },
            merge_manager_socket: None,
        },
        Cmd::VmScreen,
        Cmd::PreparedChatDecision {
            prepared_chat_request_id: word(),
            decision: PreparedChatDecisionWire::Cancel,
        },
        Cmd::Retire {
            expected_revision: 0,
        },
        Cmd::StopBackgroundTasks,
        Cmd::WindowBadgeAnswered { presses: 0 },
        Cmd::WithdrawQueued { item: word() },
        Cmd::CoordinatorStop { parent: word() },
        Cmd::Stop,
        Cmd::SetPiModel {
            provider: word(),
            model_id: word(),
        },
    ]
}

/// A receipt answers a repeated request by its fingerprint, so two kinds that could share one
/// would let a report of a failure be answered as the person's VM grant.
#[test]
fn no_two_kinds_of_command_share_a_fingerprint() {
    let commands = one_command_of_every_kind();
    let covered: std::collections::BTreeSet<_> =
        commands.iter().map(ChatHostWireCommand::kind).collect();
    assert_eq!(
        covered,
        CHAT_HOST_COMMAND_KINDS.iter().copied().collect(),
        "a new kind of command needs a sample here"
    );
    let mut seen = std::collections::BTreeMap::new();
    for command in &commands {
        if let Some(other) = seen.insert(chat_host_wire_fingerprint(command), command.kind()) {
            panic!("{other} and {} share a fingerprint", command.kind());
        }
    }
    for action in [VmControlActionWire::Grant, VmControlActionWire::Release] {
        assert_ne!(
            chat_host_wire_fingerprint(&ChatHostWireCommand::Failure {
                text: action.wire().to_owned()
            }),
            chat_host_wire_fingerprint(&ChatHostWireCommand::VmControl { action })
        );
    }
}

#[test]
fn person_vm_commands_keep_their_json_and_fingerprint() {
    for action in [VmControlActionWire::Grant, VmControlActionWire::Release] {
        let command = ChatHostWireCommand::VmControl { action };
        let old_json = format!(r#"{{"command":"vm_control","action":"{}"}}"#, action.wire());
        assert_eq!(serde_json::to_string(&command).unwrap(), old_json);
        let decoded: ChatHostWireCommand = serde_json::from_str(&old_json).unwrap();
        assert_eq!(
            chat_host_wire_fingerprint(&decoded),
            chat_host_wire_fingerprint(&command)
        );
        let mut old_hash = Sha256::new();
        old_hash.update(b"seeddesk-chat-host-wire-command-v1");
        old_hash.update([11]);
        hash_host_command_part(&mut old_hash, action.wire().as_bytes());
        let old_fingerprint: [u8; 32] = old_hash.finalize().into();
        assert_eq!(chat_host_wire_fingerprint(&command), old_fingerprint);
    }
}

#[test]
fn only_an_agent_sandbox_receives_chat_scoped_vm_and_soak_portals() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 62).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 62).unwrap();
    let agent = workspace
        .sandboxed_agent_command(
            Path::new("/bin/true"),
            &[],
            62,
            AgentModel::ClaudeOpus,
            broker.access(),
            None,
        )
        .unwrap();
    let declared = agent
        .get_envs()
        .filter_map(|(name, value)| Some((name.to_str()?, value?.to_str()?.to_owned())))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        declared.get(vm_bridge::VM_PORTAL_SOCKET_ENV),
        Some(&broker.access().vm_socket_path.display().to_string())
    );
    assert!(declared.contains_key(vm_bridge::VM_PORTAL_CREDENTIAL_ENV));
    assert_eq!(
        declared.get(SOAK_SOCKET_ENV),
        Some(&broker.access().soak_socket_path.display().to_string())
    );
    assert!(declared.contains_key(SOAK_CREDENTIAL_ENV));
    assert_eq!(
        declared.get(SOAK_CLIENT_ENV),
        Some(&broker.access().client_path.display().to_string())
    );

    let build = workspace
        .sandboxed_build_helper_command(Path::new("/bin/true"), &[], 62)
        .unwrap();
    for (name, value) in build.get_envs() {
        if name == OsStr::new(vm_bridge::VM_PORTAL_SOCKET_ENV)
            || name == OsStr::new(vm_bridge::VM_PORTAL_CREDENTIAL_ENV)
            || name == OsStr::new(vm_bridge::VM_PORTAL_CLIENT_ENV)
            || name == OsStr::new(SOAK_SOCKET_ENV)
            || name == OsStr::new(SOAK_CREDENTIAL_ENV)
            || name == OsStr::new(SOAK_CLIENT_ENV)
        {
            assert!(
                value.is_none(),
                "a brokered build answers to no chat's person and must reach no VM portal"
            );
        }
    }
}

/// The chat's own host writes the person's widening, refuses to allow a
/// model while the mode is off, and the first switch allows the model
/// the chat runs on and nothing else.
#[test]
fn a_coordinator_widening_is_written_by_the_chats_own_host() {
    use crate::{CoordinatorSetter, PickerChoice, COORDINATOR_MIXED_KEY};
    use std::collections::BTreeSet;
    let mut rig = HostTestRig::single(64);
    let while_off = rig.answer(
        "64646464-2323-4545-8787-646464646466",
        ChatHostWireCommand::CoordinatorDecision {
            decision: CoordinatorDecisionWire::Allow {
                key: COORDINATOR_MIXED_KEY.to_owned(),
            },
        },
    );
    assert_wire_refused(&while_off, "switched off");
    assert_eq!(
        rig.store.read_coordinator_setting(&rig.identity).unwrap(),
        None
    );

    let on = rig.answer(
        "64646464-2323-4545-8787-646464646467",
        ChatHostWireCommand::CoordinatorDecision {
            decision: CoordinatorDecisionWire::SwitchOn,
        },
    );
    assert!(on.ok, "{:?}", on.error);
    let own = PickerChoice::of_agent(rig.runtime.core.agent)
        .key()
        .to_owned();
    let written = rig
        .store
        .read_coordinator_setting(&rig.identity)
        .unwrap()
        .unwrap();
    assert!(written.enabled);
    assert_eq!(written.allowed, BTreeSet::from([own.clone()]));
    assert_eq!(written.set_by, CoordinatorSetter::Person);

    let allowed = rig.answer(
        "64646464-2323-4545-8787-646464646468",
        ChatHostWireCommand::CoordinatorDecision {
            decision: CoordinatorDecisionWire::Allow {
                key: COORDINATOR_MIXED_KEY.to_owned(),
            },
        },
    );
    assert!(allowed.ok, "{:?}", allowed.error);
    assert_eq!(
        rig.store
            .read_coordinator_setting(&rig.identity)
            .unwrap()
            .unwrap()
            .allowed,
        BTreeSet::from([own, COORDINATOR_MIXED_KEY.to_owned()])
    );
}

#[test]
fn a_soak_start_must_name_the_frozen_card_and_denial_starts_nothing() {
    let mut rig = HostTestRig::single(631);
    let controller = Arc::clone(&rig.runtime.host.session.build_broker.soak_controller);
    let source_commit = head_oid(rig.worktree());
    controller
        .request(SoakSpec {
            source_commit,
            runs: 2,
            stagger_seconds: 7,
        })
        .unwrap();
    let pending = controller.pending_consent().unwrap();
    rig.runtime.pending_soak = Some(pending.clone());

    // A Start pressed on a card that has since been replaced starts
    // nothing.
    let stale = rig.answer(
        "64646464-2323-4545-8787-646464646463",
        ChatHostWireCommand::SoakDecision {
            operation_id: pending.operation_id.clone(),
            digest: "0".repeat(64),
            decision: SoakDecisionWire::Start,
        },
    );
    assert_wire_refused(&stale, "exact pending flake soak");
    let untouched = controller.snapshot_wait(None, None, 0).unwrap().unwrap();
    assert_eq!(untouched.phase, SoakOperationPhase::AwaitingApproval);
    assert!(untouched.runs.iter().all(|run| run.worktree_path.is_none()));

    let denied = rig.answer(
        "64646464-2323-4545-8787-646464646464",
        ChatHostWireCommand::SoakDecision {
            operation_id: pending.operation_id,
            digest: pending.digest,
            decision: SoakDecisionWire::Deny,
        },
    );
    assert!(denied.ok, "{denied:?}");
    let terminal = controller.snapshot_wait(None, None, 0).unwrap().unwrap();
    assert_eq!(terminal.phase, SoakOperationPhase::Denied);
    assert!(terminal.runs.iter().all(|run| {
        run.outcome == Some(SoakRunOutcome::NotStartedDenied) && run.worktree_path.is_none()
    }));
}

#[test]
fn an_archived_chat_is_refused_a_vm_by_its_backend_however_the_press_arrives() {
    let mut rig = HostTestRig::single(64);
    // Archived in some other window, durably, after this host started.
    rig.store.write_chat_archived(&rig.identity, true).unwrap();
    let refused = rig.answer(
        "64646464-2323-4545-8787-646464646464",
        ChatHostWireCommand::VmControl {
            action: VmControlActionWire::Grant,
        },
    );
    assert_wire_refused(&refused, "archived");
    assert_eq!(rig.runtime.vm.phase(), vm_lease::VmPhase::Off);
    assert!(rig.runtime.vm.archived());

    // Unarchiving permits a later press and resurrects nothing.
    rig.store.write_chat_archived(&rig.identity, false).unwrap();
    rig.runtime.observe_vm_archive_state_now();
    assert!(!rig.runtime.vm.archived());
    assert_eq!(rig.runtime.vm.phase(), vm_lease::VmPhase::Off);
    assert!(rig.runtime.vm.grant_available());
}

#[test]
fn a_grant_survives_a_missing_exact_vm_bundle() {
    let mut rig = HostTestRig::single(65);
    let granted = rig.answer(
        "65656565-2323-4545-8787-656565656565",
        ChatHostWireCommand::VmControl {
            action: VmControlActionWire::Grant,
        },
    );
    assert!(granted.ok, "{granted:?}");
    let Some(ChatHostWirePayload::Command {
        accepted: true,
        outcome,
    }) = granted.payload
    else {
        panic!("a successful grant returns its command outcome");
    };
    assert!(outcome.contains("make vm-build"), "{outcome}");
    assert!(outcome.contains("same human grant"), "{outcome}");
    assert!(!outcome.contains("accepted build to boot"), "{outcome}");
    // Artifact availability never outvotes the person's decision. The lab
    // remains idle until an agent prepares an exact bundle under this
    // same grant.
    assert_eq!(rig.runtime.vm.phase(), vm_lease::VmPhase::Idle);
    let status = rig
        .runtime
        .vm_status_wire()
        .expect("an idle granted lab is worth showing");
    assert!(
        status
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("make vm-build")),
        "{status:?}"
    );
    assert!(!status.grant_available);
    assert!(status.release_available);
}

/// VM grant/revocation presses bypass post-turn barrier, card-wait, and auto-sync fences while
/// keeping all other mutations fenced; restoring saved history still refuses the press retryably.
#[test]
fn vm_decisions_cross_the_fences_a_working_turn_raises() {
    let mut rig = HostTestRig::single(66);
    rig.runtime.core.status = ChatStatus::Streaming;
    rig.runtime.core.live_subordinate_agents = 1;
    rig.runtime.refresh_before_dispatch = true;
    let (diagnostic_reply, _diagnostic_answer) = mpsc::sync_channel(1);
    install_test_diagnostic_request(
        &mut rig.runtime,
        "bf519ec4-5d92-4c69-804f-8192a3b4c5d6",
        "diagnose the failed launch",
        "journal bytes",
        true,
        None,
        diagnostic_reply,
    );
    let (prepared_reply, _prepared_answer) = mpsc::sync_channel(1);
    install_test_prepared_chat_request(
        &mut rig.runtime,
        "0b8e0944-0f1e-4a2b-8c3d-4e5f60718293",
        ChatAgent::Mixed,
        "Take one part of my work.",
        true,
        None,
        prepared_reply,
    );
    let controller = Arc::clone(&rig.runtime.host.session.build_broker.soak_controller);
    controller
        .request(SoakSpec {
            source_commit: head_oid(rig.worktree()),
            runs: 2,
            stagger_seconds: 7,
        })
        .unwrap();
    rig.runtime.pending_soak = Some(controller.pending_consent().unwrap());
    rig.runtime.automatic_sync_pending = Some(crate::host::runtime::AutomaticProtocolSyncPending {
        serial: 7,
        workspace_epoch: rig.runtime.host.session.workspace_observation_epoch,
        expected_head: rig
            .runtime
            .host
            .session
            .workspace_assessment
            .head_oid
            .clone(),
        base_branch: rig.runtime.host.session.workspace.base_branch.clone(),
    });

    let fenced = rig.answer(
        "66666666-2323-4545-8787-666666666660",
        ChatHostWireCommand::Submit {
            text: "still waits for the fences".to_owned(),
            agent: None,
        },
    );
    assert!(
        fenced.retryable && fenced.refused_before_execution(),
        "{fenced:?}"
    );

    let granted = rig.answer(
        "66666666-2323-4545-8787-666666666661",
        ChatHostWireCommand::VmControl {
            action: VmControlActionWire::Grant,
        },
    );
    assert!(granted.ok, "{granted:?}");
    assert_eq!(rig.runtime.vm.phase(), vm_lease::VmPhase::Idle);
    let taken = rig.answer(
        "66666666-2323-4545-8787-666666666662",
        ChatHostWireCommand::VmControl {
            action: VmControlActionWire::Release,
        },
    );
    assert!(taken.ok, "{taken:?}");
    assert!(!rig.runtime.vm.release_available());
    // Neither press lowered a fence on the way through.
    assert!(rig.runtime.refresh_before_dispatch);
    assert!(rig.runtime.automatic_sync_pending.is_some());
    assert!(rig.runtime.pending_diagnostic.is_some());
    assert!(rig.runtime.pending_prepared_chat.is_some());
    assert!(rig.runtime.pending_soak.is_some());

    rig.runtime.transcript_durability_frozen = true;
    let restoring = rig.answer(
        "66666666-2323-4545-8787-666666666663",
        ChatHostWireCommand::VmControl {
            action: VmControlActionWire::Grant,
        },
    );
    assert!(
        restoring.retryable && restoring.refused_before_execution(),
        "{restoring:?}"
    );
}

/// Diagnostic bundles over the copied canonical runtime lack fault-instrumented twins (only
/// complete runtimes carry them), so vm_status omits the fault profile and boot refuses it with
/// build instructions.
#[test]
fn a_bundle_without_fault_twins_refuses_the_fault_profile_and_says_how_to_get_one() {
    let mut rig = HostTestRig::single(179);
    let head_oid = rig
        .runtime
        .host
        .session
        .workspace_assessment
        .head_oid
        .clone();
    rig.runtime.vm.grant("nonce".to_owned()).unwrap();
    {
        let mut state = rig
            .runtime
            .host
            .session
            .build_broker
            .build_state
            .lock()
            .unwrap();
        state.attestation = None;
        state.protected_artifacts = None;
    }
    install_test_lab_bundle(&rig.runtime, &head_oid, false);
    rig.runtime.publish_vm_authority();
    let gateway = Arc::clone(rig.runtime.host.session.build_broker.vm_gateway());
    let status = gateway.answer(&vm_bridge::VmToolRequest::Status);
    assert_eq!(status.data["available_bundle"], json!("diagnostic"));
    let profiles = status.data["available_profiles"].as_array().unwrap();
    assert!(profiles.contains(&json!("normal")));
    assert!(!profiles.contains(&json!("fault")), "{profiles:?}");

    assert!(rig
        .runtime
        .select_current_vm_bundle(vm_bridge::VmProfile::Normal)
        .is_ok());
    let refusal = rig
        .runtime
        .select_current_vm_bundle(vm_bridge::VmProfile::Fault)
        .err()
        .expect("the fault profile needs the twins");
    assert!(
        format!("{refusal:#}").contains("make vm-build FAULT_TWINS=1"),
        "{refusal:#}"
    );
}

#[test]
fn an_idle_lab_republishes_workspace_and_diagnostic_bundle_changes() {
    let mut rig = HostTestRig::single(176);
    let original = rig.runtime.host.session.workspace_assessment.clone();
    let head_oid = original.head_oid.clone();
    rig.runtime.vm.grant("nonce".to_owned()).unwrap();
    rig.runtime.publish_vm_authority();
    let gateway = Arc::clone(rig.runtime.host.session.build_broker.vm_gateway());
    let before = gateway.answer(&vm_bridge::VmToolRequest::Status);
    assert_eq!(before.data["current_commit"], json!(head_oid));
    assert!(before.data["available_bundle"].is_null());

    // A new dirty checkout makes the old answer stale without changing the
    // grant or build-state revision. Workspace identity is therefore part
    // of the publication key in its own right.
    let mut changed = original.clone();
    changed.head_oid = "f".repeat(40);
    changed.dirty = true;
    rig.runtime.host.session.workspace_assessment = changed;
    rig.runtime.publish_vm_authority();
    let dirty = gateway.answer(&vm_bridge::VmToolRequest::Status);
    assert_eq!(dirty.data["current_commit"], json!("f".repeat(40)));
    assert_eq!(dirty.data["commit_required"], json!(true));

    rig.runtime.host.session.workspace_assessment = original;
    install_test_lab_bundle(&rig.runtime, &head_oid, true);
    rig.runtime.publish_vm_authority();
    let available = gateway.answer(&vm_bridge::VmToolRequest::Status);
    assert_eq!(available.data["current_commit"], json!(head_oid));
    assert_eq!(available.data["available_bundle"], json!("diagnostic"));
    assert!(available.data["available_profiles"]
        .as_array()
        .is_some_and(|profiles| profiles.contains(&json!("fault"))));
    assert_eq!(available.data["accepted"], json!(false));
    assert_eq!(available.data["phase"], json!("idle"));
}

#[test]
fn settings_sync_failure_is_a_committed_pending_value_recovered_by_a_new_store() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join(MUTATOR_SETTINGS_FILE_NAME);
    let open_store = || MutatorSettingsStore {
        path: path.clone(),
        canonical_root: temporary.path().to_path_buf(),
        common_git_directory: temporary.path().to_path_buf(),
        durability: Arc::new(Mutex::new(None)),
        cleanup_cursor: Arc::new(Mutex::new(None)),
    };
    let store = open_store();
    let settings = MutatorSettingsFile {
        schema: MUTATOR_SETTINGS_SCHEMA,
        live_chat_host_limit: crate::default_live_chat_host_limit(),
        enabled_providers: Default::default(),
        provider_paths: Default::default(),
        usage_polling_disabled: Default::default(),
        read_only_mounts: vec!["/retained".to_owned()],
        worktree_storage_bases: Vec::new(),
        cpu_target_percent: None,
        build_previews_on_demand: true,
        root_code_stops_automatic_merges: true,
        terminal_chats_start_mutator_chats: false,
        push_landed_work_to_origin: false,
        maintainer_mode: false,
        attention_silenced_until_unix_ms: None,
        attention_silenced_until_enabled: false,
        upgrade_chat_model: None,
    };
    store
        .update_observed(
            |published| published.read_only_mounts = vec!["/retained".to_owned()],
            |_| Err(anyhow::anyhow!("injected settings directory sync failure")),
        )
        .expect("rename is a committed pending value, not a false rollback");
    assert!(store.durability.lock().unwrap().is_some());
    assert!(path.exists());

    let reopened = open_store();
    assert_eq!(reopened.load().unwrap(), settings);
    assert!(reopened.durability.lock().unwrap().is_none());
}
#[test]
fn a_new_directory_is_not_accepted_until_its_parent_fence_succeeds() {
    let temporary = tempfile::tempdir().unwrap();
    let child = temporary.path().join("durable-child");
    let error = create_or_verify_real_directory_observed(&child, "test directory", |_| {
        Err(anyhow::anyhow!("injected parent fsync failure"))
    })
    .unwrap_err();
    assert!(format!("{error:#}").contains("parent fsync failure"));
    assert!(child.is_dir(), "mkdir itself may already be visible");

    let observed_parent = Arc::new(Mutex::new(None));
    let observed = observed_parent.clone();
    create_or_verify_real_directory_observed(&child, "test directory", move |parent| {
        *observed.lock().unwrap() = Some(parent.to_path_buf());
        Ok(())
    })
    .unwrap();
    assert_eq!(
        observed_parent.lock().unwrap().as_deref(),
        Some(temporary.path()),
        "the EEXIST retry still fences a directory another process may have created"
    );
}

#[test]
fn agent_sandbox_restores_configured_read_only_mounts_but_builds_do_not() {
    let home = agent_home_directory().unwrap();
    let mount = tempfile::TempDir::new_in(&home).unwrap();
    let marker = mount.path().join("reference-marker");
    seeddesk_atomic_file::write(&marker, "look here\n").unwrap();
    let marker = fs::canonicalize(&marker).unwrap();
    let mount_path = fs::canonicalize(mount.path()).unwrap();

    let (_temporary, repository) = test_repository();
    MutatorSettingsStore::open(&repository)
        .unwrap()
        .set_read_only_mounts(std::slice::from_ref(&mount_path))
        .unwrap();
    let workspace = ChatWorkspace::create(&repository, 17).unwrap();

    assert!(
        run_sandboxed_until_success(
            &workspace,
            "/usr/bin/test",
            &["-r", marker.to_str().unwrap()]
        ),
        "configured read-only mounts must be visible to the chat agent"
    );
    assert!(
        !run_sandboxed(
            &workspace,
            "/bin/sh",
            &["-c", &format!("printf x >> '{}'", marker.display()),] // atomic-write: exempt a write the sandbox must refuse, checked after it exits
        ),
        "configured mounts must stay read-only inside the agent sandbox"
    );

    let build_status = workspace
        .sandboxed_build_helper_command(
            Path::new("/usr/bin/test"),
            &["-e".to_owned(), marker.to_string_lossy().into_owned()],
            17,
        )
        .unwrap()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(
        !build_status.success(),
        "brokered builds must not receive chat reference mounts"
    );

    let broker = ChatBuildBroker::start(&workspace, 17).unwrap();
    let command = workspace
        .sandboxed_agent_command(
            Path::new("/usr/bin/true"),
            &[],
            17,
            AgentModel::CodexSol,
            broker.access(),
            None,
        )
        .unwrap();
    let arguments = command
        .prepared_arguments()
        .into_iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(
        arguments.windows(3).any(|window| {
            window[0] == "--ro-bind-fd"
                && window[1].parse::<i32>().is_ok()
                && window[2] == mount_path.to_string_lossy()
        }),
        "the agent sandbox must bind the configured mount read-only by descriptor: {arguments:?}"
    );
}

/// Chat-scoped files and folders reach its agent at their own paths with assigned access; missing
/// entries are omitted without blocking startup, and brokered builds receive none.
#[test]
fn agent_sandbox_shows_the_chats_own_files_and_folders_with_their_access() {
    let home = agent_home_directory().unwrap();
    let data = tempfile::TempDir::new_in(&home).unwrap();
    let root = fs::canonicalize(data.path()).unwrap();
    let folder = root.join("writable");
    fs::create_dir(&folder).unwrap();
    let notes = root.join("notes.txt");
    seeddesk_atomic_file::write(&notes, "notes\n").unwrap();
    let gone = root.join("gone");
    fs::create_dir(&gone).unwrap();

    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 18).unwrap();
    let grant = |path: &Path, kind, access| PathGrant {
        path: path.to_path_buf(),
        kind,
        access,
        granted_by: PathGrantSetter::Person,
    };
    ChatStore::open(&repository)
        .unwrap()
        .write_path_access(
            &workspace.identity,
            &ChatPathAccess {
                grants: vec![
                    grant(&gone, PathKind::Directory, PathAccess::Read),
                    grant(&folder, PathKind::Directory, PathAccess::ReadWrite),
                    grant(&notes, PathKind::File, PathAccess::Read),
                ],
            },
        )
        .unwrap();
    fs::remove_dir(&gone).unwrap();

    let made = folder.join("made");
    assert!(
        run_sandboxed_until_success(
            &workspace,
            "/bin/sh",
            &["-c", &format!("printf x > '{}'", made.display())] // atomic-write: exempt a write the sandbox must allow, checked after it exits
        ),
        "a folder given read and write is writable inside the agent sandbox"
    );
    assert_eq!(fs::read(&made).unwrap(), b"x");
    assert!(
        run_sandboxed_until_success(
            &workspace,
            "/usr/bin/test",
            &["-r", notes.to_str().unwrap()]
        ),
        "a file given for reading is readable inside the agent sandbox"
    );
    assert!(
        !run_sandboxed(
            &workspace,
            "/bin/sh",
            &["-c", &format!("printf x >> '{}'", notes.display())] // atomic-write: exempt a write the sandbox must refuse, checked after it exits
        ),
        "a file given for reading stays read-only inside the agent sandbox"
    );
    assert_eq!(fs::read(&notes).unwrap(), b"notes\n");

    let build_status = workspace
        .sandboxed_build_helper_command(
            Path::new("/usr/bin/test"),
            &["-e".to_owned(), notes.to_string_lossy().into_owned()],
            18,
        )
        .unwrap()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(
        !build_status.success(),
        "brokered builds must not receive a chat's own files and folders"
    );
}

/// Exposes pasted/transcript-named pictures plus durable transcript and activity files to the agent
/// sandbox, while excluding unsent sidecars, draft pictures, host-control sockets, and broker-owned
/// proof.
#[test]
fn agent_sandbox_reads_sent_attachments_and_durable_chat_journals_only() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 21).unwrap();
    let other_workspace = ChatWorkspace::create(&repository, 22).unwrap();
    let shared = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
    let attachments = chat_attachment_directory(&shared, &workspace.identity).unwrap();
    let attached = attachments.join("paste.png");
    seeddesk_atomic_file::write(&attached, b"\x89PNG\r\n\x1a\nthis chat").unwrap();
    let foreign_attachments =
        chat_attachment_directory(&shared, &other_workspace.identity).unwrap();
    let foreign = foreign_attachments.join("paste.png");
    seeddesk_atomic_file::write(&foreign, b"\x89PNG\r\n\x1a\nanother chat").unwrap();
    let (attachment_store, stages) = agent_attachment_store(&shared).unwrap();
    let mut drafts = Vec::new();
    for identity in [&workspace.identity, &other_workspace.identity] {
        let stage = stages.join(format!(
            "{ATTACHMENT_FILE_STAGE_PREFIX}{identity}-{}{ATTACHMENT_FILE_STAGE_SUFFIX}",
            "0".repeat(32)
        ));
        fs::create_dir(&stage).unwrap();
        let payload = stage.join(ATTACHMENT_FILE_STAGE_PAYLOAD_NAME);
        seeddesk_atomic_file::write(&payload, b"\x89PNG\r\n\x1a\nnot sent").unwrap();
        drafts.push(payload);
    }
    let store =
        create_or_verify_real_subdirectory(&shared, Path::new(CHAT_STORE_DIRECTORY_NAME), "s")
            .unwrap();
    let transcript = store.join(format!("{}{CHAT_LOG_SUFFIX}", other_workspace.identity));
    seeddesk_atomic_file::write(&transcript, "{}\n").unwrap();
    let activity = store.join(format!(
        "{}{CHAT_ACTIVITY_SUFFIX}",
        other_workspace.identity
    ));
    seeddesk_atomic_file::write(&activity, "{\"kind\":\"created\"}\n").unwrap();
    let unsent = store.join(format!(
        "{}{CHAT_PREPARED_SUFFIX}",
        other_workspace.identity
    ));
    seeddesk_atomic_file::write(&unsent, "[\"not sent\"]\n").unwrap();
    let host_socket = store.join("i-123-review-must-not-control.sock");
    let _host_listener = UnixListener::bind(&host_socket).unwrap();
    let build_proof_marker = workspace
        .private_store(seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Proof)
        .unwrap()
        .join("broker-owned-proof");
    seeddesk_atomic_file::write(&build_proof_marker, "trusted build evidence\n").unwrap();

    let can_read = |path: &Path| {
        run_sandboxed_until_success(&workspace, "/usr/bin/test", &["-r", path.to_str().unwrap()])
    };
    let exists =
        |path: &Path| run_sandboxed(&workspace, "/usr/bin/test", &["-e", path.to_str().unwrap()]);
    let can_touch =
        |path: &Path| run_sandboxed(&workspace, "/usr/bin/touch", &[path.to_str().unwrap()]);
    assert!(
        can_read(&attached),
        "an agent cannot answer about a picture it cannot open"
    );
    assert!(
        !can_touch(&attachments.join("agent-written")),
        "the attachment directory holds what the user pasted, not what an agent writes"
    );
    assert!(!attachments.join("agent-written").exists());
    assert!(
        can_read(&foreign),
        "a chat reading another chat's transcript must open the pictures it names"
    );
    assert!(
        !can_touch(&foreign_attachments.join("agent-written")),
        "another chat's attachments are read, never written"
    );
    assert!(!foreign_attachments.join("agent-written").exists());
    for draft in &drafts {
        assert!(
            !exists(draft),
            "{} is in an unsent draft and must stay hidden from every agent",
            draft.display()
        );
    }
    assert!(
        !can_touch(&stages.join("agent-written")),
        "the hidden staging directory must not take an agent's writes either"
    );
    let can_append = |path: &Path, tag: &str| {
        run_sandboxed(
            &workspace,
            "/bin/sh",
            &[
                "-c",
                "printf changed >> \"$1\"", // atomic-write: exempt a write the sandbox must refuse, checked after it exits
                tag,
                path.to_str().unwrap(),
            ],
        )
    };
    assert!(
        can_read(&transcript),
        "durable transcripts must be available for cross-chat investigation"
    );
    assert!(
        !can_append(&transcript, "seeddesk-transcript-read-only-test"),
        "an agent must not append to a durable transcript"
    );
    assert_eq!(fs::read_to_string(&transcript).unwrap(), "{}\n");
    assert!(
        can_read(&activity),
        "provider activity must be available for cross-chat investigation"
    );
    assert!(
        !can_append(&activity, "seeddesk-activity-read-only-test"),
        "an agent must not append to another chat's activity journal"
    );
    assert_eq!(
        fs::read_to_string(&activity).unwrap(),
        "{\"kind\":\"created\"}\n"
    );
    for hidden in [&unsent, &host_socket] {
        assert!(
            !exists(hidden),
            "{} must stay outside the durable-journal-only view",
            hidden.display()
        );
    }
    assert!(
        !exists(&build_proof_marker),
        "broker-owned durable build evidence must stay outside every agent sandbox"
    );

    // The brokered build answers to no chat's user, so it receives no
    // chat's pictures either.
    let build_arguments = workspace
        .sandboxed_build_command(21)
        .unwrap()
        .get_args()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    for (forbidden, message) in [
        (
            &attachments,
            "a validation build must not mount a chat's attachments",
        ),
        (
            &attachment_store,
            "a validation build must not mount a chat's attachments",
        ),
        (
            &transcript,
            "a validation build must not mount chat transcripts",
        ),
        (
            &activity,
            "a validation build must not mount provider activity",
        ),
    ] {
        assert!(
            !build_arguments
                .iter()
                .any(|argument| argument == forbidden.to_str().unwrap()),
            "{message}"
        );
    }
}

#[test]
fn mutator_manager_connect_is_bounded_when_accept_backlog_is_full() {
    let directory = tempfile::tempdir().unwrap();
    let socket_path = directory.path().join("backlog.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 1) }, 0);
    let mut queued = Vec::new();
    let mut saturation_error = None;
    let started = seeddesk_test_seal::hang_guard::now();
    for _ in 0..8 {
        match connect_unix_with_timeout(&socket_path, Duration::from_millis(40)) {
            Ok(stream) => queued.push(stream),
            Err(error) => {
                saturation_error = Some(error);
                break;
            }
        }
    }
    let error = saturation_error.expect("listen(1) backlog never saturated");
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(seeddesk_test_seal::hang_guard::since(started) < test_budget(Duration::from_secs(1)));
    assert!(!queued.is_empty());
}

#[test]
fn chat_host_reaps_only_adopted_sandbox_children() {
    const INNER_ENV: &str = "SEEDDESK_TEST_ADOPTED_BWRAP_REAPER";
    /// Waits until `pid`, which this process does not reap, has ended
    /// and is left a zombie for its subreaper.
    fn assert_zombie_soon(pid: libc::pid_t, what: &str) {
        let deadline = test_deadline(Duration::from_secs(5));
        let process = seeddesk_wait::Process::pin(u32::try_from(pid).unwrap())
            .unwrap()
            .unwrap_or_else(|| panic!("{what}: it is gone"));
        assert!(
            process
                .wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
                .unwrap(),
            "{what}"
        );
        let state = fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| stat.rsplit_once(')').map(|(_, tail)| tail.to_owned()))
            .and_then(|tail| tail.split_whitespace().next().map(str::to_owned));
        assert_eq!(state.as_deref(), Some("Z"), "{what}");
    }
    if std::env::var_os(INNER_ENV).is_some() {
        assert_eq!(
            unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) },
            0,
            "the isolated test process must become a child subreaper"
        );

        // An ordinary direct child retains its exact status for the code
        // that owns its Child handle, even while it is a zombie.
        let mut ordinary = Command::new("/usr/bin/true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = test_deadline(Duration::from_secs(5));
        let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
        assert!(
            crate::gate::await_child_exit_without_reaping(&ordinary, &bound).unwrap(),
            "ordinary child did not exit"
        );
        assert_eq!(reap_adopted_sandbox_children_nonblocking(8), 0);
        assert!(ordinary.wait().unwrap().success());

        // A sandbox spawned here is likewise left to its registered
        // owner. This is the race-sensitive case: the child may exit
        // before the spawning thread has returned its handle.
        let mut sandbox = Command::new("/usr/bin/bwrap");
        sandbox
            .args([
                "--die-with-parent",
                "--ro-bind",
                "/",
                "/",
                "--",
                "/usr/bin/true",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut supervised = spawn_supervised_sandbox_child(&mut sandbox).unwrap();
        let supervised_pid = libc::pid_t::try_from(supervised.id()).unwrap();
        let deadline = test_deadline(Duration::from_secs(5));
        let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
        assert!(
            crate::gate::await_child_exit_without_reaping(&supervised, &bound).unwrap(),
            "supervised sandbox did not exit"
        );
        assert!(supervised_sandbox_children()
            .lock()
            .unwrap()
            .contains(&supervised_pid));
        assert_eq!(reap_adopted_sandbox_children_nonblocking(8), 0);
        wait_observed_child(&mut supervised).unwrap();
        assert!(!supervised_sandbox_children()
            .lock()
            .unwrap()
            .contains(&supervised_pid));

        // Bubblewrap's monitor can exit while a child still holds output open, staying a zombie
        // while its owner reads; reaping directly prevents the subreaper from stealing that
        // zombie's status during stopped-VM input cleanup.
        let scratch = tempfile::tempdir().unwrap();
        let monitor_file = scratch.path().join("monitor");
        let holder_file = scratch.path().join("holder");
        let release = scratch.path().join("release");
        // The holder keeps the output open until the test writes to it.
        let fifo = std::ffi::CString::new(release.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let script = format!(
            "echo collected; echo $PPID > {monitor}.new && mv -- {monitor}.new {monitor}; \
             /bin/sh -c 'echo $$ > {holder}.new && mv -- {holder}.new {holder}; \
             cat {release} >/dev/null' & exit 3",
            monitor = monitor_file.display(),
            holder = holder_file.display(),
            release = release.display(),
        );
        let collected = thread::spawn(move || {
            let mut sandbox = Command::new("/usr/bin/bwrap");
            sandbox.args([
                "--die-with-parent",
                "--bind",
                "/",
                "/",
                "--dev",
                "/dev",
                "--",
                "/bin/sh",
                "-c",
                &script,
            ]);
            crate::gate::supervised_sandbox_output(&mut sandbox)
        });
        let renamed = seeddesk_wait::Changes::of(scratch.path()).unwrap();
        let written_pid = |path: &Path| -> libc::pid_t {
            let deadline = test_deadline(Duration::from_secs(5));
            let read = || {
                fs::read_to_string(path)
                    .ok()
                    .and_then(|text| text.trim().parse().ok())
            };
            assert!(
                renamed
                    .wait_until(
                        &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                        || read().is_some()
                    )
                    .unwrap(),
                "{} was never written",
                path.display()
            );
            read().unwrap()
        };
        let monitor = written_pid(&monitor_file);
        let holder = written_pid(&holder_file);
        assert_zombie_soon(
            monitor,
            "the sandbox's Bubblewrap monitor did not become a zombie",
        );
        let taken = reap_adopted_sandbox_children_nonblocking(8);
        drop(fs::OpenOptions::new().write(true).open(&release).unwrap());
        let output = collected.join().unwrap();
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(holder, &mut status, 0) }, holder);
        assert_eq!(taken, 0, "the reaper took a supervised sandbox's status");
        let output = output.unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stdout, b"collected\n");
        assert!(supervised_sandbox_children().lock().unwrap().is_empty());

        // Omit `--die-with-parent`: launcher exits immediately and would kill the monitor before
        // its child, leaking a foreign zombie.
        let mut launcher = Command::new("/bin/sh")
            .arg("-c")
            .arg(
                "/usr/bin/bwrap --ro-bind / / -- /usr/bin/true \
                 >/dev/null 2>&1 & printf '%s\\n' \"$!\"",
            )
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut adopted = String::new();
        BufReader::new(launcher.stdout.take().unwrap())
            .read_line(&mut adopted)
            .unwrap();
        let adopted_pid = adopted.trim().parse::<libc::pid_t>().unwrap();
        assert!(launcher.wait().unwrap().success());
        let process = PathBuf::from(format!("/proc/{adopted_pid}"));
        assert_zombie_soon(
            adopted_pid,
            "adopted Bubblewrap monitor did not become a zombie",
        );
        assert_eq!(reap_adopted_sandbox_children_nonblocking(8), 1);
        assert!(
            !process.exists(),
            "adopted Bubblewrap zombie survived reaping"
        );

        // Killing the monitor first reparents the PID namespace's init here so nothing else can
        // wait for it; the command prints "started" once namespace init has launched it.
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "echo started; exec sleep infinity"]);
        let mut contained = crate::isolated_auxiliary_command(&command).unwrap();
        contained
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0);
        let mut monitor = crate::spawn_parent_fenced_sandbox_child(&mut contained).unwrap();
        let mut started = String::new();
        BufReader::new(monitor.stdout.take().unwrap())
            .read_line(&mut started)
            .unwrap();
        assert_eq!(started, "started\n", "the contained command never ran");
        let monitor_pid = monitor.id();
        let children = PathBuf::from(format!("/proc/{monitor_pid}/task/{monitor_pid}/children"));
        let init_pid = fs::read_to_string(&children)
            .unwrap()
            .split_whitespace()
            .next()
            .expect("the contained command's monitor never started its init")
            .parse::<libc::pid_t>()
            .unwrap();
        unsafe {
            libc::kill(libc::pid_t::try_from(monitor_pid).unwrap(), libc::SIGKILL);
        }
        wait_observed_child(&mut monitor).unwrap();
        let process = PathBuf::from(format!("/proc/{init_pid}"));
        assert_zombie_soon(
            init_pid,
            "the orphaned namespace init did not die with its monitor",
        );
        assert_eq!(reap_adopted_sandbox_children_nonblocking(8), 1);
        assert!(
            !process.exists(),
            "an adopted namespace init survived reaping"
        );
        return;
    }

    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "host::wire::tests::chat_host_reaps_only_adopted_sandbox_children",
            "--nocapture",
        ])
        .env(INNER_ENV, "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "isolated child-reaper test failed with {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn undo_restores_deleted_text_word_by_word() {
    let mut history = EditHistory::default();
    let mut editor = typed("one two");
    for _ in 0.."one two".len() {
        assert!(history.try_backspace(&mut editor).unwrap());
    }
    assert_eq!(editor.text(), "");
    // Deleting past the field's edge must not add an empty undo step.
    assert!(!history.try_backspace(&mut editor).unwrap());
    assert!(history.try_undo(&mut editor).unwrap());
    assert_eq!(editor.text(), "one ");
    assert!(history.try_undo(&mut editor).unwrap());
    assert_eq!(editor.text(), "one two");
    assert!(!history.try_undo(&mut editor).unwrap());
    // Delete coalesces the same way from the other side.
    editor.move_to_start(false);
    for _ in 0..4 {
        assert!(history.try_delete(&mut editor).unwrap());
    }
    assert_eq!(editor.text(), "two");
    assert!(history.try_undo(&mut editor).unwrap());
    assert_eq!(editor.text(), " two");
    assert!(history.try_undo(&mut editor).unwrap());
    assert_eq!(editor.text(), "one two");
}

#[test]
fn guardian_does_not_finish_draft_retirement_before_the_final_directory_fence() {
    let (_temporary, store) = test_chat_store();
    let frontend = "550e8400-e29b-41d4-a716-44665544000b";
    let mut checkpoint = DurableFrontendDraftFile::empty(frontend);
    checkpoint.revision = 1;
    replace_frontend_draft_file(&store, 0, &checkpoint).unwrap();

    let error = retire_frontend_draft_observed(&store, frontend, |store| {
        store.ensure_sidecars_durable_observed(|_| {
            Err(anyhow::anyhow!("injected final retirement fence failure"))
        })
    })
    .unwrap_err();
    assert!(format!("{error:#}").contains("injected final retirement fence failure"));
    assert!(!frontend_draft_path(&store, frontend).unwrap().exists());
    assert!(!frontend_draft_lock_path(&store, frontend).unwrap().exists());

    // Retrying after both logical unlinks is intentional: the new lock
    // name is removed again and the unconditional fence covers the prior
    // failed attempt before the guardian may exit.
    retire_frontend_draft(&store, frontend).unwrap();
    assert!(!frontend_draft_path(&store, frontend).unwrap().exists());
    assert!(!frontend_draft_lock_path(&store, frontend).unwrap().exists());
}

/// A held writer lock is the whole of what keeps a stage alive: the
/// janitor removes a stage only once nothing holds its writer lock, and
/// a writer that lets go unlocks it for every copy of its descriptor.
#[test]
fn attachment_bundle_janitor_skips_live_writers_and_removes_crash_remnants() {
    let (_temporary, store) = test_chat_store();
    let identity = "36363636363636363636363636363636";
    let mut bundle = AttachmentBundle::create(&store.shared_state_directory, identity).unwrap();
    bundle
        .write_with("evidence.log", 64, |output| {
            output.write_all(b"not public")?;
            Ok(())
        })
        .unwrap();
    let stage = bundle.stage_path.clone().unwrap();
    let mut state = AttachmentBundleJanitorState::default();
    let live = cleanup_abandoned_attachment_bundles(&store, &mut state).unwrap();
    assert_eq!(live.removed, 0);
    assert!(stage.exists());

    // Model SIGKILL: release the descriptors without running the
    // transaction's ordinary rollback.
    bundle.stage_path = None;
    drop(bundle);

    // Models a live writer holding the stage lock via its own open file description
    // (indistinguishable from an active stage, so no pass may remove it), using unseeded contention
    // so the kernel grants the real lock immediately.
    let held = seeddesk_core::lock_diagnostics::contention::with_seed(None, || {
        claim_attachment_lock(
            open_existing_attachment_lock(
                &stage.join(ATTACHMENT_BUNDLE_LOCK_NAME),
                "attachment-bundle writer lock",
            )
            .unwrap(),
            true,
            CrossProcessLockPurpose::AttachmentBundleStageCleanup,
        )
    })
    .unwrap()
    .expect("the stage's own writer lock was released with its bundle");
    state = AttachmentBundleJanitorState::default();
    for _ in 0..=MAX_ATTACHMENT_BUNDLE_JANITOR_SCANS_PER_PASS {
        assert_eq!(
            cleanup_abandoned_attachment_bundles(&store, &mut state)
                .unwrap()
                .removed,
            0,
            "a stage whose lock is held is kept, however often it is scanned"
        );
    }
    assert!(stage.exists());

    // Once the writer is gone, the janitor removes the remnant. A pass is
    // bounded by time as well as by entry counts, so a loaded host can
    // end several passes before one reaches this stage.
    drop(held);
    state = AttachmentBundleJanitorState::default();
    let mut removed = 0;
    if stage.exists() {
        poll_until(
            test_deadline(Duration::from_secs(10)),
            "the janitor never removed the abandoned attachment stage",
            || {
                removed += cleanup_abandoned_attachment_bundles(&store, &mut state)
                    .unwrap()
                    .removed;
                !stage.exists()
            },
        );
    }
    assert_eq!(removed, 1);
}

#[test]
fn attachment_bundle_sigkill_remnants_are_bounded_and_eventually_drained() {
    const ROOT_ENV: &str = "SEEDDESK_TEST_ATTACHMENT_CRASH_ROOT";
    const PHASE_ENV: &str = "SEEDDESK_TEST_ATTACHMENT_CRASH_PHASE";
    const IDENTITY: &str = "39393939393939393939393939393939";
    if let Some(root) = std::env::var_os(ROOT_ENV).map(PathBuf::from) {
        let mut bundle = AttachmentBundle::create(&root, IDENTITY).unwrap();
        bundle
            .write_with("kill-loop.log", 64, |output| {
                output.write_all(b"whole or hidden")?;
                Ok(())
            })
            .unwrap();
        if std::env::var(PHASE_ENV).as_deref() == Ok("public") {
            let _published = bundle.publish().unwrap();
        }
        unsafe { libc::raise(libc::SIGKILL) };
        unreachable!();
    }

    let (_temporary, store) = test_chat_store();
    for phase in ["stage", "public"] {
        for _ in 0..4 {
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "host::wire::tests::attachment_bundle_sigkill_remnants_are_bounded_and_eventually_drained",
                    "--nocapture",
                ])
                .env(ROOT_ENV, &store.shared_state_directory)
                .env(PHASE_ENV, phase)
                .status()
                .unwrap();
            assert_eq!(status.signal(), Some(libc::SIGKILL));
            let mut state = AttachmentBundleJanitorState::default();
            let remnant = store
                .shared_state_directory
                .join(CHAT_ATTACHMENT_DIRECTORY_NAME)
                .join(IDENTITY);
            // Each janitor pass stays bounded and retries safely: a lock held by a live writer or a
            // spawn's inherited descriptor copy merely defers cleanup to another pass rather than
            // misclassifying the stage.
            poll_until(
                test_deadline(Duration::from_secs(10)),
                &format!("the janitor never drained the {phase} remnant a SIGKILL left"),
                || {
                    let cleanup = cleanup_abandoned_attachment_bundles(&store, &mut state).unwrap();
                    assert!(cleanup.scanned <= MAX_ATTACHMENT_BUNDLE_JANITOR_SCANS_PER_PASS);
                    assert!(cleanup.removed <= MAX_ATTACHMENT_BUNDLE_JANITOR_REMOVALS_PER_PASS);
                    !cleanup.more_possible && !remnant.exists()
                },
            );
        }
    }
}

#[test]
fn every_active_chat_assignment_goes_through_the_transition_gate() {
    fn collect_rust_sources(directory: &Path, sources: &mut Vec<PathBuf>) {
        let mut entries = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                if path.file_name().is_none_or(|name| name != "tests") {
                    collect_rust_sources(&path, sources);
                }
            } else if path.extension().is_some_and(|extension| extension == "rs")
                && path.file_name().is_none_or(|name| name != "tests.rs")
            {
                sources.push(path);
            }
        }
    }

    let source_root = source_checkout().join("crates/seeddesk-mutator/src");
    let mut sources = vec![source_root.join("frontend.rs")];
    collect_rust_sources(&source_root.join("frontend"), &mut sources);
    let mut assignments = Vec::new();
    for path in sources {
        let source = fs::read_to_string(path).unwrap();
        assignments.extend(
            source
                .lines()
                .map(str::trim)
                .filter(|line| line.starts_with("self.active_chat ="))
                .map(str::to_owned),
        );
    }
    assignments.sort();
    assert_eq!(
        assignments,
        vec![
            "self.active_chat = next;".to_owned(),
            "self.active_chat = remapped;".to_owned()
        ]
    );
}

#[test]
fn agent_poll_budget_retains_events_for_later_ui_turns() {
    let (sender, receiver) = mpsc::sync_channel(16);
    for number in 0..10 {
        sender.send(number).unwrap();
    }
    let mut budget = AgentPollBudget {
        remaining: 3,
        deadline: seeddesk_core::clock::behaviour() + Duration::from_secs(1),
    };
    let mut seen = Vec::new();
    while budget.has_room() {
        let number = receiver.try_recv().unwrap();
        budget.consume();
        seen.push(number);
    }
    assert_eq!(seen, vec![0, 1, 2]);
    assert_eq!(
        receiver.try_iter().collect::<Vec<_>>(),
        (3..10).collect::<Vec<_>>()
    );
}

#[test]
fn diagnostic_sink_releases_stderr_between_lines() {
    const INNER_ENV: &str = "SEEDDESK_TEST_DIAGNOSTIC_STDERR_LOCK";
    const READY: &str = "mutator_test_diagnostic_lock_ready";
    if std::env::var_os(INNER_ENV).is_some() {
        diagnostic_line(format!("{READY}\n")).unwrap();
        let mut trigger = [0_u8; 1];
        io::stdin().read_exact(&mut trigger).unwrap();

        let (locked, observed) = mpsc::sync_channel(0);
        let contender = thread::spawn(move || {
            let stderr = io::stderr();
            let _guard = stderr.lock();
            locked.send(()).unwrap();
        });
        observed
            .recv_timeout(test_budget(Duration::from_secs(2)))
            .expect("an idle diagnostic worker retained the stderr lock");
        contender.join().unwrap();
        return;
    }

    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "host::wire::tests::diagnostic_sink_releases_stderr_between_lines",
            "--nocapture",
        ])
        .env(INNER_ENV, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (line_sender, line_receiver) = mpsc::sync_channel(1);
    let reader = thread::spawn(move || {
        let mut stderr = BufReader::new(stderr);
        let mut line = String::new();
        let result = stderr.read_line(&mut line);
        let _ = line_sender.send((stderr, line, result));
    });
    let (mut stderr, line, result) =
        match line_receiver.recv_timeout(test_budget(Duration::from_secs(2))) {
            Ok(read) => read,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                reader.join().unwrap();
                panic!("diagnostic worker did not write its ready line: {error}");
            }
        };
    reader.join().unwrap();
    result.unwrap();
    assert_eq!(line.trim_end(), READY);
    child.stdin.take().unwrap().write_all(b"x").unwrap();

    let deadline = test_deadline(Duration::from_secs(4));
    let Some(status) = seeddesk_wait::child_exit(&mut child, &|| {
        seeddesk_test_seal::hang_guard::remaining(deadline)
    })
    .unwrap() else {
        let _ = child.kill();
        let _ = child.wait();
        panic!("diagnostic worker kept stderr locked while its queue was idle");
    };
    let mut remaining = String::new();
    stderr.read_to_string(&mut remaining).unwrap();
    assert!(
        status.success(),
        "isolated diagnostic-lock test failed with {status}: {remaining}"
    );
}

#[test]
fn stderr_diagnostic_framing_is_bounded_and_turn_stamped() {
    let (sender, events) = agent_event_channel();
    let mut framer = AgentDiagnosticFramer::default();
    let oversized_chunk = vec![b'x'; 8192];
    for _ in 0..16 {
        assert!(framer.observe(
            &oversized_chunk,
            Backend::Codex,
            7,
            seeddesk_core::clock::behaviour(),
            &sender
        ));
        assert!(
            framer.line.capacity() <= MAX_AGENT_DIAGNOSTIC_BYTES,
            "stderr framing retained more than its fixed line bound"
        );
    }
    assert!(framer.observe(
        b"\n",
        Backend::Codex,
        7,
        seeddesk_core::clock::behaviour(),
        &sender
    ));
    assert!(events.try_recv().is_err(), "an oversized line is ignored");

    let diagnostic = b"ERROR codex_api::endpoint::responses_websocket: failed to connect to websocket: failed to lookup address information\n";
    let observed_at = seeddesk_core::clock::behaviour();
    assert!(framer.observe(diagnostic, Backend::Codex, 7, observed_at, &sender));
    let (detail, turn_epoch, event_observed_at) =
        expect_transport_problem(events.try_recv().unwrap());
    assert_eq!(turn_epoch, 7);
    assert_eq!(event_observed_at, observed_at);
    assert!(detail.contains("DNS lookup failed"));
}

#[test]
fn stderr_line_spanning_a_turn_boundary_keeps_its_first_byte_stamp() {
    let (sender, events) = agent_event_channel();
    let mut framer = AgentDiagnosticFramer::default();
    let first_observed_at = seeddesk_core::clock::behaviour();
    assert!(framer.observe(
        b"ERROR codex_api::endpoint::responses_websocket: failed to connect: failed to ",
        Backend::Codex,
        4,
        first_observed_at,
        &sender,
    ));
    assert!(framer.observe(
        b"lookup address information\nERROR codex_api::endpoint::responses_websocket: failed to connect: failed to lookup address information\n",
        Backend::Codex,
        5,
        first_observed_at + Duration::from_secs(1),
        &sender,
    ));

    let (_, turn_epoch, observed_at) =
        expect_transport_problem(events.recv_timeout(Duration::from_secs(1)).unwrap());
    assert_eq!(turn_epoch, 4);
    assert_eq!(observed_at, first_observed_at);
    let (_, turn_epoch, observed_at) =
        expect_transport_problem(events.recv_timeout(Duration::from_secs(1)).unwrap());
    assert_eq!(turn_epoch, 5);
    assert_eq!(observed_at, first_observed_at + Duration::from_secs(1));
}

#[test]
fn turn_fence_drains_buffered_stderr_before_installing_the_new_epoch() {
    let (diagnostic_reader, mut diagnostic_writer) = test_pipe(true);
    let (reader_control, mut control) = test_pipe(false);
    let (mut acknowledgement, reader_acknowledgement) = test_pipe(false);
    let (sender, events) = agent_event_channel();
    diagnostic_writer.write_all(CODEX_DNS_DIAGNOSTIC).unwrap();

    let reader = thread::spawn(move || {
        run_agent_diagnostic_reader(
            diagnostic_reader,
            reader_control,
            reader_acknowledgement,
            Backend::Codex,
            sender,
            crate::agents::AgentDiagnosticRecord::Journal,
        );
    });
    write_agent_diagnostic_fence(&mut control, 9).unwrap();
    read_agent_diagnostic_fence_acknowledgement(&mut acknowledgement).unwrap();
    diagnostic_writer.write_all(CODEX_DNS_DIAGNOSTIC).unwrap();

    assert_eq!(
        expect_transport_problem(events.recv_timeout(Duration::from_secs(1)).unwrap()).1,
        0,
        "stderr buffered before the fence must retain the preceding epoch"
    );
    assert_eq!(
        expect_transport_problem(events.recv_timeout(Duration::from_secs(1)).unwrap()).1,
        9,
        "stderr written after the acknowledged fence must use the new epoch"
    );

    drop(diagnostic_writer);
    drop(control);
    drop(acknowledgement);
    reader.join().unwrap();
}

#[test]
fn prepared_messages_round_trip_through_the_store_and_clear_back() {
    let (_temporary, store) = test_chat_store();
    let uuid = "00000000000000000000000000000010";
    assert!(store.read_chat_prepared(uuid).is_empty());
    store
        .write_chat_prepared(uuid, &["start the menu bar".to_owned()])
        .unwrap();
    assert_eq!(store.read_chat_prepared(uuid), ["start the menu bar"]);
    // Writing more into a chat that has not spoken adds to what it will
    // open with, and the order it was written in is the order it goes out
    // in.
    store
        .write_chat_prepared(
            uuid,
            &["start the menu bar".to_owned(), "and the clock".to_owned()],
        )
        .unwrap();
    assert_eq!(
        store.read_chat_prepared(uuid),
        ["start the menu bar", "and the clock"]
    );
    // A message written over more than one line keeps its lines, because
    // that is how the field held it and how it goes out.
    store
        .write_chat_prepared(uuid, &["start the menu bar\nthen the clock".to_owned()])
        .unwrap();
    assert_eq!(
        store.read_chat_prepared(uuid),
        ["start the menu bar\nthen the clock"]
    );
    // Sending them removes the sidecar entirely, and clearing the cleared
    // messages is not an error.
    store.write_chat_prepared(uuid, &[]).unwrap();
    assert!(store.read_chat_prepared(uuid).is_empty());
    assert!(!store.prepared_path(uuid).exists());
    store.write_chat_prepared(uuid, &[]).unwrap();
    store.write_chat_prepared(uuid, &[String::new()]).unwrap();
    assert!(
        !store.prepared_path(uuid).exists(),
        "an empty message is no message, and no chat waits to send one"
    );
    let many = (0..129)
        .map(|index| format!("step {index}"))
        .collect::<Vec<_>>();
    store.write_chat_prepared(uuid, &many).unwrap();
    assert_eq!(store.read_chat_prepared(uuid), many);
    let message = format!("{}END", "full β message\n".repeat(256 * 1024));
    assert!(message.len() > 2 * 1024 * 1024);
    store
        .write_chat_prepared(uuid, std::slice::from_ref(&message))
        .unwrap();
    let loaded = store.read_chat_prepared(uuid);
    assert_eq!(loaded.len(), 1);
    assert!(
        loaded[0] == message,
        "the complete prepared message is retained"
    );
    seeddesk_atomic_file::write(store.prepared_path(uuid), b"invalid JSON").unwrap();
    assert_eq!(
        store.read_chat_prepared_state(uuid),
        PreparedMessagesRead::Deferred
    );
    fs::remove_file(store.prepared_path(uuid)).unwrap();
    std::os::unix::fs::symlink("/dev/null", store.prepared_path(uuid)).unwrap();
    assert!(store.read_chat_prepared(uuid).is_empty());
    assert_eq!(
        store.read_chat_prepared_state(uuid),
        PreparedMessagesRead::Deferred
    );
}

#[test]
fn large_prepared_messages_survive_a_store_restart_without_a_retention_refusal() {
    let (_temporary, repository) = test_repository();
    let store = ChatStore::open(&repository).unwrap();
    let uuid = "00000000000000000000000000000013";
    let message = format!("{}END", "🦀界 complete\n".repeat(192 * 1024));
    assert!(message.len() > 2 * 1024 * 1024);
    store
        .write_chat_prepared(uuid, std::slice::from_ref(&message))
        .unwrap();
    let reopened = ChatStore::open(&repository).unwrap();
    let PreparedMessagesRead::Loaded(loaded) = reopened.read_chat_prepared_state(uuid) else {
        panic!("the reopened store reads the large prepared message");
    };
    assert_eq!(loaded.len(), 1);
    assert!(
        loaded[0] == message,
        "the restarted store retains every byte"
    );
}

#[test]
fn every_shared_decision_about_a_chat_notices_it() {
    let (_temporary, store) = test_chat_store();
    let peer = independently_reopened_chat_store(&store);
    let uuid = "00000000000000000000000000000032";
    let sibling = "00000000000000000000000000000033";
    let _ = peer.take_chat_changes();

    #[track_caller]
    fn assert_noticed(peer: &ChatStore, uuid: &str) {
        assert_eq!(peer.take_chat_changes(), vec![uuid.to_owned()]);
    }
    store.write_chat_name(uuid, "renamed").unwrap();
    assert_noticed(&peer, uuid);
    store.write_chat_name(uuid, "").unwrap();
    assert_noticed(&peer, uuid);
    store
        .write_chat_excuse(uuid, Some(ChatExcuse::Forever))
        .unwrap();
    assert_noticed(&peer, uuid);
    store.write_chat_excuse(uuid, None).unwrap();
    assert_noticed(&peer, uuid);
    store.write_chat_auto_merge(uuid, true).unwrap();
    assert_noticed(&peer, uuid);
    assert!(peer.read_chat_auto_merge(uuid));
    store.write_chat_auto_merge(uuid, false).unwrap();
    assert_noticed(&peer, uuid);
    assert!(!peer.read_chat_auto_merge(uuid));
    store
        .write_chat_done(uuid, Some(&crate::ChatDone::by_person(1)))
        .unwrap();
    assert_noticed(&peer, uuid);
    assert!(peer.read_chat_done(uuid).is_some());
    assert!(store.clear_chat_done(uuid).unwrap());
    assert_noticed(&peer, uuid);
    assert!(peer.read_chat_done(uuid).is_none());
    store.request_empty_chat_deletion(uuid).unwrap();
    assert_noticed(&peer, uuid);

    // A drag renumbers every chat it passed, so every stored position is
    // owed its own notice.
    for stored in store.write_chat_orders(&[(uuid, 0), (sibling, 1)]) {
        stored.unwrap();
    }
    let mut rearranged = peer.take_chat_changes();
    rearranged.sort();
    assert_eq!(
        rearranged,
        vec![uuid.to_owned(), sibling.to_owned()],
        "a rearrangement notices every chat it moved"
    );
}

#[test]
fn a_whole_arrangement_costs_one_device_fence() {
    // Dragging across a long list renumbers hundreds of chats; per-chat device fences cost
    // milliseconds each while blocking window drawing and input, so the entire arrangement
    // publishes under a single fence.
    let (_temporary, store) = test_chat_store();
    let identities: Vec<String> = (0..64u32).map(|index| format!("{index:032x}")).collect();
    let places: Vec<(&str, u32)> = identities
        .iter()
        .enumerate()
        .map(|(index, identity)| (identity.as_str(), 63 - index as u32))
        .collect();
    let writes: Vec<(PathBuf, Vec<u8>)> = places
        .iter()
        .map(|(identity, place)| (store.order_path(identity), place.to_string().into_bytes()))
        .collect();

    let fences = Arc::new(AtomicUsize::new(0));
    let counted = fences.clone();
    let stored = store.replace_arrangement_sidecars_observed(&writes, move |directory| {
        counted.fetch_add(1, Ordering::Release);
        sync_directory(directory, "arranged chat sidecars")
    });
    assert!(stored.iter().all(Result::is_ok));
    assert_eq!(
        fences.load(Ordering::Acquire),
        1,
        "an arrangement fences the store once, however many chats moved"
    );
    for (identity, place) in &places {
        assert_eq!(store.read_chat_order(identity), Some(*place));
    }

    let none = store.replace_arrangement_sidecars_observed(&[], |_| {
        panic!("an arrangement that moved no chat must not fence the store")
    });
    assert!(none.is_empty());
}

#[test]
fn an_arrangement_whose_fence_failed_reads_back_and_stays_pending() {
    // The positions are committed the moment they are renamed, exactly as
    // one replaced sidecar is, so a failed fence leaves them readable and
    // leaves the store owing one directory sync.
    let (_temporary, store) = test_chat_store();
    let first = "000000000000000000000000000000d0";
    let second = "000000000000000000000000000000d1";
    let writes: Vec<(PathBuf, Vec<u8>)> = [(first, 1u32), (second, 0)]
        .into_iter()
        .map(|(identity, place)| (store.order_path(identity), place.to_string().into_bytes()))
        .collect();
    let stored = store.replace_arrangement_sidecars_observed(&writes, |_| {
        Err(anyhow::anyhow!("injected directory sync failure"))
    });
    assert!(stored.iter().all(Result::is_ok));
    assert_eq!(store.read_chat_order(first), Some(1));
    assert_eq!(store.read_chat_order(second), Some(0));
    assert!(store.sidecar_durability.lock().unwrap().pending.is_some());
    store.ensure_sidecars_durable().unwrap();
    assert!(store.sidecar_durability.lock().unwrap().pending.is_none());
}

#[test]
fn a_stopped_chat_records_what_stopped_and_how_to_continue() {
    let mut chat = ConversationCore::new(ChatAgent::chosen(AgentModel::CodexSol));
    chat.background_tasks = 4;
    chat.live_subordinate_agents = 2;
    chat.status = ChatStatus::Streaming;
    chat.note_stopped();

    assert!(matches!(chat.status, ChatStatus::Failed(_)));
    assert_eq!(
        chat.background_tasks, 0,
        "the tasks the agent reported died with it"
    );
    assert_eq!(
        chat.live_subordinate_agents, 0,
        "provider cancellation also ends every collaboration descendant"
    );
    let last = chat.messages.last().unwrap();
    assert_eq!(last.speaker, Speaker::System);
    assert!(
        !last.text.contains("Error"),
        "a stop the user asked for is not an error: {}",
        last.text
    );
    assert!(last.text.contains("every process it had launched"));
    assert!(
        last.text
            .contains("take its recorded conversation up again"),
        "the transcript must say the conversation survives the stop"
    );
}

#[test]
fn hosted_merge_resumes_a_dormant_agent_and_durably_reports_a_conflict() {
    let rig = run_dormant_conflicting_merge(
        815,
        "resumed-merge-provider",
        true,
        "45454545-2323-4545-8787-454545454545",
    );
    assert!(!rig.runtime.host.session.retains_dormant_build);
}

#[test]
fn delegated_proposal_conflict_merges_exact_inputs_and_wakes_its_recorded_model() {
    let mut rig = dormant_claude_rig(821, "delegated-conflict-provider", true);
    let proposal_oid = commit_and_head(
        rig.worktree(),
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { proposal() }\n",
        "proposal work",
    );
    let integration_oid = commit_and_head(
        rig.canonical_root(),
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { integration() }\n",
        "integration work",
    );
    let operation_id = "51515151-2323-4545-8787-515151515151";
    let conflict = proposal_conflict(
        operation_id,
        "proposal-821",
        proposal_oid,
        integration_oid.clone(),
        None,
    );
    let request = rig.wire_request(
        operation_id,
        ChatHostWireCommand::ResolveProposalConflict {
            conflict: conflict.clone(),
        },
    );

    let response = rig.runtime.answer_ipc(&request);

    assert_command_accepted(&response, "recorded model was started");
    assert_eq!(
        rig.runtime
            .host
            .session
            .runner
            .as_ref()
            .map(|runner| runner.identity.model),
        Some(AgentModel::ClaudeOpus)
    );
    assert_eq!(rig.runtime.host.session.durable_pending_message_count(), 1);
    assert!(rig.runtime.core.messages.iter().any(|message| {
        message.speaker == Speaker::Instruction
            && message
                .text
                .contains("Merge Manager's delegated integration")
            && message.text.contains("crates/seeddesk-desktop/src/main.rs")
    }));
    assert_eq!(
        test_git_stdout(rig.worktree(), &["rev-parse", "MERGE_HEAD^{commit}"])
            .unwrap()
            .trim(),
        integration_oid
    );
    assert!(matches!(
        merge_delegated_conflict(rig.worktree(), &conflict),
        IncomingMerge::Conflicted { .. }
    ));

    let replay = rig.runtime.answer_ipc(&request);
    assert!(replay.ok, "{replay:?}");
    assert_eq!(
        rig.runtime.host.session.durable_pending_message_count(),
        1,
        "replaying the manager operation UUID cannot add a second instruction"
    );
}

/// A re-delegation where the chat already merged integration leaves Git with nothing to merge, so
/// the conflict notice itself must be delivered as an instruction rather than a notice-only reply
/// that would leave the chat silently idle.
#[test]
fn a_renewed_delegation_instructs_a_chat_that_has_already_merged() {
    let mut rig = dormant_claude_rig(824, "renewed-conflict-provider", true);
    let proposal_oid =
        commit_and_head(rig.worktree(), "PROPOSAL.md", "proposal\n", "proposal work");
    let integration_oid = commit_and_head(
        rig.canonical_root(),
        "INTEGRATION.md",
        "integration\n",
        "integration work",
    );
    assert!(test_git_status(
        rig.worktree(),
        &["merge", "--no-edit", "--no-gpg-sign", &integration_oid],
    )
    .unwrap());
    commit_file(
        rig.worktree(),
        "BUILD_FIXUP.md",
        "what the build changed\n",
        "commit what the build changed",
    );
    let operation_id = "54545454-2323-4545-8787-545454545454";
    let conflict = proposal_conflict(
        operation_id,
        "proposal-824",
        proposal_oid.clone(),
        integration_oid.clone(),
        Some("this chat committed on top of its resolution"),
    );
    assert!(matches!(
        merge_delegated_conflict(rig.worktree(), &conflict),
        IncomingMerge::AlreadyCurrent { .. }
    ));
    let response = rig.answer(
        operation_id,
        ChatHostWireCommand::ResolveProposalConflict { conflict },
    );

    assert!(response.ok, "{response:?}");
    assert_eq!(rig.runtime.host.session.durable_pending_message_count(), 1);
    let instruction = rig
        .runtime
        .core
        .messages
        .iter()
        .find(|message| message.speaker == Speaker::Instruction)
        .expect("a renewed delegation is an instruction, not a notice");
    assert!(instruction
        .text
        .contains("this chat committed on top of its resolution"));
    assert!(
        instruction.text.contains(short_oid(&proposal_oid))
            && instruction.text.contains(short_oid(&integration_oid)),
        "the acceptance rule names both commits the branch has to contain: {}",
        instruction.text
    );
    assert_eq!(
        rig.runtime
            .host
            .session
            .runner
            .as_ref()
            .map(|runner| runner.identity.model),
        Some(AgentModel::ClaudeOpus),
        "the chat's recorded model is put back on the work"
    );
}

#[test]
fn delegated_proposal_conflict_refuses_a_branch_moved_before_handoff() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 822).unwrap();
    let proposal_oid = commit_and_head(
        &workspace.path,
        "PROPOSAL.md",
        "proposal\n",
        "proposal work",
    );
    let integration_oid = commit_and_head(
        &repository,
        "INTEGRATION.md",
        "integration\n",
        "integration work",
    );
    commit_file(
        &workspace.path,
        "LATER.md",
        "not part of the accepted proposal\n",
        "move chat before handoff",
    );
    let conflict = proposal_conflict(
        "52525252-2323-4545-8787-525252525252",
        "proposal-822",
        proposal_oid,
        integration_oid,
        None,
    );

    let outcome = merge_delegated_conflict(&workspace.path, &conflict);

    assert!(matches!(
        outcome,
        IncomingMerge::Refused { ref reason, .. }
            if reason.contains("moved from the accepted proposal commit")
    ));
    assert!(!merge_in_progress(&workspace.path));
}

/// Ordinary dormant-chat canonical sync: a clean Git merge leaves a quiet chat dormant without
/// waking or starting a model.
#[test]
fn a_conflict_free_merge_needs_no_agent_and_starts_none() {
    let mut rig = HostTestRig::single(817);
    commit_file(
        rig.canonical_root(),
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { canonical() }\n",
        "canonical work",
    );
    commit_file(rig.worktree(), "README.md", "chat work\n", "chat work");
    assert!(rig.runtime.host.session.runner.is_none());
    assert!(!rig.runtime.host.session.retains_dormant_build);
    // Nothing can start here: every provider path is /bin/false, so a
    // merge that reached for one would fail rather than pass quietly.
    rig.runtime.core.status = ChatStatus::Ready;

    let response = rig.answer(
        "47474747-2323-4545-8787-474747474747",
        ChatHostWireCommand::Merge {
            source: MergeSource::Canonical,
        },
    );

    assert_command_accepted(&response, "Merged");
    assert!(
        rig.runtime.host.session.runner.is_none(),
        "a merge Git finished by itself must not have woken a model"
    );
    assert!(!merge_in_progress(rig.worktree()));
    assert!(rig
        .runtime
        .core
        .messages
        .iter()
        .any(|message| message.speaker == Speaker::System
            && message.text.contains("into this chat's branch")));
}

/// A merge Git stops in is what makes an agent necessary, so a chat
/// nothing was running has one started for it then — not before, and not
/// only when it happened to be holding a build.
#[test]
fn a_stopped_merge_starts_the_agent_it_has_to_tell() {
    let _rig = run_dormant_conflicting_merge(
        818,
        "stopped-merge-provider",
        false,
        "48484848-2323-4545-8787-484848484848",
    );
}

/// A host started only to carry a merge in gives itself up once the merge
/// is over, so a chat that no window was running is one no window runs
/// afterwards either — the merge went in and nothing was woken.
#[test]
fn a_host_started_only_to_merge_lets_the_chat_go_dormant_again() {
    let mut rig = HostTestRig::single(820);
    commit_file(
        rig.canonical_root(),
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { canonical() }\n",
        "canonical work",
    );
    commit_file(rig.worktree(), "README.md", "chat work\n", "chat work");
    // Exactly what the bootstrap leaves behind when a window asks for a
    // host without a provider.
    rig.runtime.host.session.retains_dormant_build = true;
    assert!(rig.runtime.host.session.runner.is_none());
    assert!(!rig.runtime.host.session.terminal_single_agent_host());

    rig.runtime.merge_only_host = true;
    rig.runtime.core.status = ChatStatus::Ready;

    let response = rig.answer(
        "50505050-2323-4545-8787-505050505050",
        ChatHostWireCommand::Merge {
            source: MergeSource::Canonical,
        },
    );

    assert!(response.ok, "{response:?}");
    assert!(rig.runtime.host.session.runner.is_none());
    assert!(!rig.runtime.merge_only_host);
    assert!(
        rig.runtime.host.session.terminal_single_agent_host(),
        "a host with nothing left to do must not keep the chat awake"
    );
}

#[track_caller]
fn prepared_merge_runtime(host: HostedChat, chat: ConversationCore) -> ChatHostRuntime {
    let identity = host.session.workspace.identity.clone();
    host.session
        .ownership
        .store
        .write_chat_prepared(&identity, &["Implement the prepared task.".to_owned()])
        .unwrap();
    let mut runtime = test_runtime_socket(host, chat, "i-51-09abcdef.sock");
    runtime.merge_only_host = true;
    runtime.host.session.retains_dormant_build = true;
    runtime.core.status = ChatStatus::Ready;
    assert!(!runtime.core.has_agent_input());
    runtime
}

fn request_prepared_merge(
    runtime: &mut ChatHostRuntime,
    source: MergeSource,
) -> ChatHostWireResponse {
    answer_ipc_command(
        runtime,
        &uuid::Uuid::new_v4().hyphenated().to_string(),
        ChatHostWireCommand::Merge { source },
    )
}

fn assert_merge_kept_chat_prepared(runtime: &ChatHostRuntime) {
    let session = &runtime.host.session;
    let store = &session.ownership.store;
    let identity = &session.workspace.identity;
    assert!(session.runner.is_none());
    assert!(session.terminal_single_agent_host());
    assert!(!runtime.merge_only_host);
    assert!(!runtime.core.has_agent_input());
    assert_eq!(session.durable_pending_message_count(), 0);
    assert!(store.read_agent_session(identity).unwrap().is_none());
    assert_eq!(
        store.read_chat_prepared(identity),
        ["Implement the prepared task."]
    );
    let loaded = open_chat_log(&store.log_path(identity)).unwrap().unwrap();
    assert!(!loaded.has_agent_input_ever);
    assert!(!loaded.has_spoken_ever);
}

#[test]
fn a_prepared_chat_can_merge_either_source_and_retry_a_git_lock_without_starting() {
    for source in MergeSource::ALL {
        let (_temporary, host, chat) = test_hosted_single_chat(825);
        let workspace = host.session.workspace.path.clone();
        let repository = host.session.workspace.canonical_root.clone();
        commit_file(&repository, "incoming", "new source\n", "incoming work");
        run_git(
            &repository,
            &[
                "update-ref",
                "refs/seeddesk/merge-manager/integration",
                "HEAD",
            ],
        );
        let before = MergeWorktreeState::read(&crate::chat_git_for_test(&workspace)).unwrap();
        let incoming = resolve_merge_source(source, &repository).unwrap();
        let index = test_git_stdout(
            &workspace,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        )
        .unwrap();
        let index = Path::new(index.trim());
        let index_before = fs::read(index).unwrap();
        let lock = index.with_file_name("index.lock");
        seeddesk_atomic_file::write(&lock, "another Git operation").unwrap();
        let mut runtime = prepared_merge_runtime(host, chat);

        let refused = request_prepared_merge(&mut runtime, source);
        assert!(!refused.ok, "{refused:?}");
        let error = refused.error.unwrap();
        assert!(error.contains("This chat has not started"), "{error}");
        assert!(error.contains("index.lock"), "{error}");
        assert_eq!(
            MergeWorktreeState::read(&crate::chat_git_for_test(&workspace)).unwrap(),
            before
        );
        assert_eq!(fs::read(index).unwrap(), index_before);
        assert_eq!(fs::read_to_string(&lock).unwrap(), "another Git operation");
        assert_merge_kept_chat_prepared(&runtime);

        fs::remove_file(lock).unwrap();
        let merged = request_prepared_merge(&mut runtime, source);
        assert!(merged.ok, "{merged:?}");
        assert_eq!(
            MergeWorktreeState::read(&crate::chat_git_for_test(&workspace))
                .unwrap()
                .head,
            Some(incoming)
        );
        assert_eq!(
            fs::read_to_string(workspace.join("incoming")).unwrap(),
            "new source\n"
        );
        assert_merge_kept_chat_prepared(&runtime);
        let current = request_prepared_merge(&mut runtime, source);
        assert!(current.ok, "{current:?}");
        assert_merge_kept_chat_prepared(&runtime);
    }
}

#[test]
fn a_prepared_chats_merge_conflict_never_starts_its_agent_or_aborts_existing_work() {
    for preexisting in [false, true] {
        let (_temporary, host, chat) = test_hosted_single_chat(826);
        let workspace = host.session.workspace.path.clone();
        let repository = host.session.workspace.canonical_root.clone();
        let path = "crates/seeddesk-desktop/src/main.rs";
        commit_file(
            &repository,
            path,
            "fn main() { canonical() }\n",
            "incoming work",
        );
        commit_file(
            &workspace,
            path,
            "fn main() { prepared() }\n",
            "earlier imported work",
        );
        let before = MergeWorktreeState::read(&crate::chat_git_for_test(&workspace)).unwrap();
        let incoming = resolve_merge_source(MergeSource::Canonical, &repository).unwrap();
        if preexisting {
            assert!(matches!(
                merge_into_worktree(
                    &ChatGitPlaces::from_worktree_pointers(&workspace).unwrap(),
                    &incoming,
                    "canonical",
                    &mut |_| {}
                )
                .unwrap(),
                IncomingMerge::Conflicted { .. }
            ));
        }
        let contents = fs::read(workspace.join(path)).unwrap();
        let mut runtime = prepared_merge_runtime(host, chat);

        let refused = request_prepared_merge(&mut runtime, MergeSource::Canonical);
        assert!(!refused.ok, "{refused:?}");
        assert!(refused.error.unwrap().contains("This chat has not started"));
        let after = MergeWorktreeState::read(&crate::chat_git_for_test(&workspace)).unwrap();
        assert_eq!(after.head, before.head);
        assert_eq!(after.merge_in_progress, preexisting);
        assert_eq!(fs::read(workspace.join(path)).unwrap(), contents);
        assert_merge_kept_chat_prepared(&runtime);
    }
}

fn chat_host_test_round_trip(
    socket_path: &Path,
    request: &ChatHostWireRequest,
) -> ChatHostWireResponse {
    let mut stream = UnixStream::connect(socket_path).unwrap();
    stream
        .set_read_timeout(Some(test_budget(Duration::from_secs(3))))
        .unwrap();
    serde_json::to_writer(&mut stream, request).unwrap();
    stream.write_all(b"\n").unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn a_chat_with_no_vm_says_so_instead_of_sending_an_empty_picture() {
    let gateway = Arc::new(vm_controller::VmGateway::new());
    let request = wire_request(
        &uuid::Uuid::new_v4().hyphenated().to_string(),
        ChatHostWireCommand::VmScreen,
    );

    let response = answer_vm_screen(&request, &request.guardian_epoch, &gateway);

    assert_wire_refused(&response, "no VM");
    assert!(response.payload.is_none());
}

#[test]
fn a_picture_of_a_guest_is_never_replayed_as_if_it_were_an_operation() {
    // Receipts exist for idempotent retry of state-changing operations; VmScreen has no outcome to
    // land, and recording megabytes of screenshots per frame under single-use UUIDs would waste
    // memory on every watched frame.
    assert!(!ChatHostWireReceipts::records(
        &ChatHostWireCommand::VmScreen
    ));
    assert!(ChatHostWireReceipts::records(&ChatHostWireCommand::Stop));
}

#[test]
fn no_picture_of_a_declared_guest_screen_can_outgrow_the_wire() {
    // Worst-case size bound for a 1280x800 guest screen: PNG row filtering adds 1 byte + 3/pixel,
    // the repo's fixed-Huffman encoder uses at most 9 bits per unmatchable byte, and Base64 expands
    // 3 bytes to 4 chars.
    let filtered = 800_u64 * (1280 * 3 + 1);
    let worst_png = filtered * 9 / 8 + 1_024;
    let worst_encoded = worst_png.div_ceil(3) * 4;
    // Plus the response's own JSON around it, with room to spare.
    assert!(
        worst_encoded + 4_096 <= MAX_CHAT_HOST_VM_SCREEN_BYTES as u64,
        "a {worst_encoded} byte picture does not fit {MAX_CHAT_HOST_VM_SCREEN_BYTES}"
    );
}

#[test]
fn a_watched_guests_picture_never_stands_in_front_of_the_conversation() {
    let (_temporary, store) = test_chat_store();
    let png = seeddesk_core::png::encode_rgba(1, 1, &[3, 2, 1, 255]).unwrap();
    let (gateway, _asked, worker) = published_test_vm_gateway(
        vm_bridge::VmPortalReply::new(
            vm_bridge::VmPortalOutcome::Ok,
            "The guest's screen right now.",
            json!({}),
        )
        .with_image(vm_bridge::base64(&png)),
    );
    let server = start_test_ipc_server(&store, Arc::clone(&gateway));
    let request = wire_request(
        &uuid::Uuid::new_v4().hyphenated().to_string(),
        ChatHostWireCommand::VmScreen,
    );

    let response = chat_host_test_round_trip(&server.socket_path, &request);

    assert!(response.ok, "{:?}", response.error);
    assert_eq!(
        response.payload,
        Some(ChatHostWirePayload::VmScreen {
            image_png_base64: vm_bridge::base64(&png),
        })
    );
    // The whole point of answering it on the connection worker: the chat's
    // own event loop never saw it, so a conversation is not stopped for
    // every frame a person watches.
    assert!(matches!(
        server.requests.try_recv(),
        Err(TryRecvError::Empty)
    ));
    drop(server);
    drop(gateway);
    worker.join().unwrap();
}

#[test]
fn chat_host_ipc_rejects_invalid_request_ids_before_the_host_queue() {
    let (_temporary, store) = test_chat_store();
    let server = start_test_ipc_server(&store, Arc::new(vm_controller::VmGateway::new()));
    let request = wire_request("NOT-A-CANONICAL-UUID", ChatHostWireCommand::Stop);

    let response = chat_host_test_round_trip(&server.socket_path, &request);
    assert_wire_refused(&response, "canonical lowercase UUID");
    assert!(matches!(
        server.requests.try_recv(),
        Err(TryRecvError::Empty)
    ));
}

#[test]
fn chat_host_ipc_shutdown_interrupts_stalled_connections_and_joins_workers() {
    let (_temporary, store) = test_chat_store();
    let server = start_test_ipc_server(&store, Arc::new(vm_controller::VmGateway::new()));
    let socket_path = server.socket_path.clone();
    let clients = stall_ipc_workers(&socket_path);
    let deadline = test_deadline(Duration::from_secs(10));
    assert!(server.await_serving(CHAT_HOST_CONNECTION_WORKERS, &|| {
        seeddesk_test_seal::hang_guard::remaining(deadline)
    }));

    let started = seeddesk_test_seal::hang_guard::now();
    drop(server);
    assert!(
        seeddesk_test_seal::hang_guard::since(started) < test_budget(Duration::from_millis(500)),
        "server shutdown waited {:?} on stalled clients",
        seeddesk_test_seal::hang_guard::since(started)
    );
    assert!(!socket_path.exists());
    drop(clients);
}

/// A host whose server is gone takes no connection any more, even while a
/// child forked meanwhile still holds a copy of its listener, which
/// merely closing it would leave accepting into a backlog nobody reads.
#[test]
fn a_dropped_chat_host_server_refuses_at_once_while_a_fork_holds_its_listener() {
    let (_temporary, store) = test_chat_store();
    let server = start_test_ipc_server(&store, Arc::new(vm_controller::VmGateway::new()));
    // A second name for the same socket, which outlives the one the
    // server removes as it goes.
    let alias = store.directory.join("i-alias.sock");
    fs::hard_link(&server.socket_path, &alias).unwrap();
    let _holder = seeddesk_test_seal::descriptors::ForkedDescriptorHolder::fork();
    drop(server);
    let refused = UnixStream::connect(&alias).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::ConnectionRefused);
}

#[test]
fn parallel_chat_host_namespaces_repeat_readiness_cancellation_and_cleanup() {
    const ROUNDS: usize = 8;
    const SERVERS: usize = 4;
    struct RunningServer {
        _namespace: TempDir,
        server: Option<ChatHostIpcServer>,
        socket_path: PathBuf,
        epoch: String,
        nonce: String,
    }

    for _ in 0..ROUNDS {
        let namespaces = (0..SERVERS)
            .map(|_| {
                let (temporary, store) = test_chat_store();
                (
                    temporary,
                    store,
                    uuid::Uuid::new_v4().hyphenated().to_string(),
                    uuid::Uuid::new_v4().simple().to_string(),
                )
            })
            .collect::<Vec<_>>();
        let all_started = Arc::new(Barrier::new(SERVERS));
        let workers = namespaces
            .into_iter()
            .map(|(temporary, store, epoch, nonce)| {
                let all_started = Arc::clone(&all_started);
                thread::spawn(move || {
                    let socket_name = "i-parallel-isolation.sock";
                    all_started.wait();
                    let server = ChatHostIpcServer::start(
                        &store,
                        socket_name,
                        &epoch,
                        &nonce,
                        Arc::new(vm_controller::VmGateway::new()),
                    )?;
                    Ok::<_, anyhow::Error>(RunningServer {
                        socket_path: server.socket_path.clone(),
                        _namespace: temporary,
                        server: Some(server),
                        epoch,
                        nonce,
                    })
                })
            })
            .collect::<Vec<_>>();

        let mut servers = workers
            .into_iter()
            .map(|worker| {
                worker
                    .join()
                    .expect("parallel chat-host setup panicked")
                    .expect("parallel chat-host setup failed")
            })
            .collect::<Vec<_>>();
        assert_eq!(
            servers
                .iter()
                .map(|running| running.socket_path.clone())
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            SERVERS,
            "the same socket leaf must resolve inside distinct stores"
        );
        for index in 0..SERVERS {
            let own = &servers[index];
            let own_request = test_chat_host_wire_request(
                "NOT-A-CANONICAL-UUID",
                &own.epoch,
                &own.nonce,
                ChatHostWireCommand::Stop,
            );
            let own_response = chat_host_test_round_trip(&own.socket_path, &own_request);
            assert_wire_refused(&own_response, "canonical lowercase UUID");

            let peer = &servers[(index + 1) % SERVERS];
            let cross_request = test_chat_host_wire_request(
                &uuid::Uuid::new_v4().hyphenated().to_string(),
                &own.epoch,
                &own.nonce,
                ChatHostWireCommand::Stop,
            );
            let cross_response = chat_host_test_round_trip(&peer.socket_path, &cross_request);
            assert!(!cross_response.ok);
            assert_eq!(
                cross_response.guardian_epoch, peer.epoch,
                "a cross-namespace probe must be answered by the listener it reached"
            );
        }

        let clients = servers
            .iter()
            .map(|running| stall_ipc_workers(&running.socket_path))
            .collect::<Vec<_>>();
        let deadline = test_deadline(Duration::from_secs(10));
        for running in &servers {
            assert!(running
                .server
                .as_ref()
                .unwrap()
                .await_serving(CHAT_HOST_CONNECTION_WORKERS, &|| {
                    seeddesk_test_seal::hang_guard::remaining(deadline)
                }));
        }
        let paths = servers
            .iter()
            .map(|running| running.socket_path.clone())
            .collect::<Vec<_>>();
        for index in 0..SERVERS {
            let cleanup_started = seeddesk_test_seal::hang_guard::now();
            drop(servers[index].server.take());
            assert!(
                seeddesk_test_seal::hang_guard::since(cleanup_started)
                    < test_budget(Duration::from_secs(5)),
                "cancelling stalled parallel clients exceeded the bounded join"
            );
            assert!(!paths[index].exists());
            assert!(
                paths.iter().skip(index + 1).all(|path| path.exists()),
                "one server's cleanup removed another namespace's listener"
            );
        }
        drop(clients);
        assert!(
            paths.iter().all(|path| !path.exists()),
            "parallel chat-host cleanup left a socket behind"
        );
    }
}

#[test]
fn private_host_protocol_requires_every_field_its_current_writer_emits() {
    let mut response = serde_json::to_value(test_snapshot_response("answer".to_owned())).unwrap();
    assert!(response
        .get("error")
        .is_some_and(serde_json::Value::is_null));
    response.as_object_mut().unwrap().remove("error");
    assert!(serde_json::from_value::<ChatHostWireResponse>(response).is_err());

    let request = wire_request("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", snapshot_command());
    let mut request = serde_json::to_value(request).unwrap();
    let command = request
        .get_mut("command")
        .and_then(serde_json::Value::as_object_mut)
        .unwrap();
    assert!(command
        .get("since_revision")
        .is_some_and(serde_json::Value::is_null));
    command.remove("since_revision");
    assert!(serde_json::from_value::<ChatHostWireRequest>(request).is_err());
}

#[test]
fn a_host_reports_cost_availability_only_while_its_record_is_unreadable() {
    let mut rig = HostTestRig::single(2397);
    rig.runtime.core.spend_availability_known = true;
    rig.runtime.core.spend_availability = crate::SpendAvailability::Readable;
    let quiet = serde_json::to_value(rig.runtime.snapshot(None)).unwrap();
    assert!(
        quiet.get("spend_availability").is_none(),
        "ordinary hosts keep the snapshot older windows decode"
    );
    rig.runtime.core.spend_availability = crate::SpendAvailability::Unreadable {
        reason: "injected read refusal".to_owned(),
    };
    let unreadable = serde_json::to_value(rig.runtime.snapshot(None)).unwrap();
    assert_eq!(unreadable["spend_availability"]["state"], "unreadable");
    serde_json::from_value::<ChatHostSnapshotWire>(unreadable).unwrap();
    rig.runtime.core.spend_availability = crate::SpendAvailability::Readable;
    assert!(serde_json::to_value(rig.runtime.snapshot(None))
        .unwrap()
        .get("spend_availability")
        .is_none());
}

/// Previewing can leave window and chat host on different revisions, and snapshots reject unknown
/// fields; so preview-loaded fields are emitted only while a preview is actually loaded, keeping
/// non-preview snapshots compatible with older windows.
#[test]
fn a_host_names_its_loaded_preview_only_while_it_has_one() {
    let mut response = test_snapshot_response("answer".to_owned());
    let quiet = serde_json::to_value(&response).unwrap();
    assert_eq!(
        quiet.pointer("/payload/snapshot/preview_active"),
        None,
        "a chat with no preview loaded writes nothing about one"
    );
    assert_eq!(
        quiet.pointer("/payload/snapshot/preview_revision_oid"),
        None,
        "and names no commit for the preview it does not have"
    );
    serde_json::from_value::<ChatHostWireResponse>(quiet).unwrap();

    let snapshot = snapshot_mut(&mut response);
    snapshot.preview_active = true;
    snapshot.preview_revision_oid = Some("a".repeat(40));
    let loaded = json_round_trip(&response);
    assert_eq!(
        loaded.pointer("/payload/snapshot/preview_active"),
        Some(&serde_json::Value::Bool(true))
    );
    assert_eq!(
        loaded.pointer("/payload/snapshot/preview_revision_oid"),
        Some(&serde_json::Value::String("a".repeat(40))),
        "a loaded preview is named by the commit it was built from"
    );

    // A host from before that commit was published still describes its
    // loaded preview, and a window reads that as a preview it cannot
    // place rather than as no preview at all.
    let mut unnamed = serde_json::to_value(&response).unwrap();
    unnamed["payload"]["snapshot"]
        .as_object_mut()
        .unwrap()
        .remove("preview_revision_oid");
    let mut decoded = serde_json::from_value::<ChatHostWireResponse>(unnamed).unwrap();
    let snapshot = snapshot_mut(&mut decoded);
    assert!(snapshot.preview_active);
    assert_eq!(snapshot.preview_revision_oid, None);
}

/// Publishes the loaded preview's commit alongside the loaded flag (only while loaded) so the
/// window shows the Active badge as soon as Try returns without waiting for the broker's generation
/// record.
#[test]
fn a_host_names_the_commit_its_loaded_preview_was_built_from() {
    let mut rig = HostTestRig::single(177);
    let workspace = rig.runtime.host.session.workspace.clone();
    let quiet = rig.runtime.snapshot(None);
    assert!(!quiet.preview_active);
    assert_eq!(quiet.preview_revision_oid, None);

    let candidate = test_candidate(&workspace, Some("candidate-1".to_owned()), None);
    let revision = candidate.revision_oid.clone();
    rig.runtime.host.session.candidate = Some(candidate);
    let loaded = rig.runtime.snapshot(None);
    assert!(loaded.preview_active);
    assert_eq!(
        loaded.preview_revision_oid.as_deref(),
        Some(revision.as_str()),
        "a loaded preview is named by the commit it was built from"
    );
    assert_eq!(
        loaded.workspace_head_oid, revision,
        "which is the commit the workspace stands on, so the chat holds nothing beyond it"
    );

    release_preview_activation(rig.runtime.host.session.candidate.as_mut().unwrap());
    let released = rig.runtime.snapshot(None);
    assert!(!released.preview_active);
    assert_eq!(
        released.preview_revision_oid, None,
        "a preview the broker no longer runs names nothing"
    );
}

#[test]
fn snapshots_project_exact_collaboration_liveness_with_an_idle_default() {
    let mut response = test_snapshot_response("answer".to_owned());
    let idle = serde_json::to_value(&response).unwrap();
    assert_eq!(
        idle.pointer("/payload/snapshot/live_subordinate_agents"),
        None,
        "the additive field preserves the wire shape while no descendant is live"
    );
    let mut decoded = serde_json::from_value::<ChatHostWireResponse>(idle).unwrap();
    assert_eq!(snapshot_mut(&mut decoded).live_subordinate_agents, 0);

    snapshot_mut(&mut response).live_subordinate_agents = 2;
    let working = json_round_trip(&response);
    assert_eq!(
        working.pointer("/payload/snapshot/live_subordinate_agents"),
        Some(&json!(2))
    );
}

#[test]
fn snapshots_carry_a_prompt_suggestion_only_while_one_stands() {
    let mut response = test_snapshot_response("answer".to_owned());
    let plain = serde_json::to_value(&response).unwrap();
    assert_eq!(
        plain.pointer("/payload/snapshot/prompt_suggestion"),
        None,
        "a snapshot without a suggestion keeps the shape older windows understand"
    );
    snapshot_mut(&mut response).prompt_suggestion = Some("run the tests".to_owned());
    let suggesting = json_round_trip(&response);
    assert_eq!(
        suggesting.pointer("/payload/snapshot/prompt_suggestion"),
        Some(&json!("run the tests"))
    );
}

#[test]
fn snapshots_carry_a_last_turn_error_only_while_one_stands() {
    let mut response = test_snapshot_response("answer".to_owned());
    let plain = serde_json::to_value(&response).unwrap();
    assert_eq!(
        plain.pointer("/payload/snapshot/last_turn_error"),
        None,
        "a snapshot without a turn error keeps the shape older windows understand"
    );
    let mut decoded = serde_json::from_value::<ChatHostWireResponse>(plain).unwrap();
    assert_eq!(snapshot_mut(&mut decoded).last_turn_error, None);

    snapshot_mut(&mut response).last_turn_error = Some("INVALID_ARGUMENT (code 400)".to_owned());
    let errored = json_round_trip(&response);
    assert_eq!(
        errored.pointer("/payload/snapshot/last_turn_error"),
        Some(&json!("INVALID_ARGUMENT (code 400)"))
    );
}

#[test]
fn unchanged_chat_snapshots_keep_reporting_a_live_gate_timer() {
    let mut rig = HostTestRig::single(839);
    let active = rig.begin_active_build();
    active
        .bind_preview(PreviewScope::registry(["paint".to_owned()]).unwrap())
        .unwrap();
    assert!(
        active.bind_preview(PreviewScope::Bundle).is_err(),
        "one attempt has one preview, so a second classification is a fault"
    );
    rig.runtime
        .host
        .session
        .build_broker
        .build_state
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .started_at = seeddesk_core::clock::behaviour()
        .checked_sub(Duration::from_secs(67))
        .unwrap();

    let mut command = snapshot_command();
    if let ChatHostWireCommand::Snapshot { since_revision, .. } = &mut command {
        *since_revision = Some(rig.runtime.revision);
    }
    let snapshot = rig.answer("33333333-2222-4333-8444-555555555555", command);
    let Some(ChatHostWirePayload::Snapshot { snapshot }) = snapshot.payload else {
        panic!("a running gate must bypass the unchanged-revision shortcut");
    };
    assert!(snapshot.build_in_progress);
    assert!(snapshot
        .build_elapsed_millis
        .is_some_and(|millis| millis >= 67_000));
    assert!(
        snapshot.build_authoritative,
        "an authoritative gate says so beside the elapsed time it belongs to"
    );
    assert_eq!(snapshot.build_scope, None, "a job gate names no route");
    // How far the gate has got is its attempt's record in SDScheduler, which
    // a window reads itself: the snapshot names the attempt and passes on no
    // progress of its own.
    assert_eq!(
        snapshot.build_attempt_id.as_deref(),
        Some(active.attempt_id.as_str())
    );

    drop(active);
    let cleared = rig.runtime.snapshot(None);
    assert!(!cleared.build_in_progress);
    assert_eq!(cleared.build_elapsed_millis, None);
    assert!(
        !cleared.build_authoritative && cleared.build_attempt_id.is_none(),
        "a chat with no gate running names no gate"
    );
}

/// Snapshots identify which diagnostic is running so the window can mark the chat row, but omit the
/// field for gates and idle hosts so older windows continue to accept their snapshots.
#[test]
fn a_snapshot_names_the_running_diagnostic_and_never_a_gate() {
    use crate::{
        BuildRequestKind, DiagnosticOperation, FocusedCommand, TestAllProfileMode, VmTestMode,
    };
    let rig = HostTestRig::single(861);

    let gate = rig.begin_active_build();
    gate.bind_preview(PreviewScope::Bundle).unwrap();
    let gating = rig.runtime.snapshot(None);
    assert!(gating.build_authoritative);
    assert_eq!(gating.build_diagnostic, None);
    assert_eq!(
        serde_json::to_value(&gating)
            .unwrap()
            .get("build_diagnostic"),
        None,
        "a gate's snapshot keeps the shape older windows understand"
    );
    gate.note_succeeded();
    drop(gate);

    let focused = rig.begin_active_build();
    assert_eq!(
        rig.runtime.snapshot(None).build_diagnostic,
        None,
        "an attempt whose request has not named it yet is a build like any other"
    );
    let command = FocusedCommand::parse("./scripts/cargo.sh check -p seeddesk-mutator").unwrap();
    focused.mark_diagnostic(
        DiagnosticOperation::new(BuildRequestKind::FocusedCommand, None, None, Some(&command))
            .unwrap(),
    );
    let running = rig.runtime.snapshot(None);
    assert!(running.build_in_progress && !running.build_authoritative);
    assert_eq!(
        running.build_diagnostic,
        Some(RunningDiagnosticWire::FocusedCommand)
    );
    let wire = json_round_trip(&running);
    assert_eq!(
        wire.get("build_diagnostic"),
        Some(&json!("focused_command")),
        "the window is told the kind and nothing of the command line"
    );
    focused.note_succeeded();
    drop(focused);
    assert_eq!(rig.runtime.snapshot(None).build_diagnostic, None);

    // Every other diagnostic is named as its own kind, never as a
    // focused command.
    for (kind, named) in [
        (
            BuildRequestKind::FocusedVm(VmTestMode::Mutator),
            RunningDiagnosticWire::FocusedVmTest,
        ),
        (
            BuildRequestKind::VmLab { fault_twins: true },
            RunningDiagnosticWire::VmLabBuild,
        ),
        (
            BuildRequestKind::TestAllProfile(TestAllProfileMode::Light),
            RunningDiagnosticWire::FullRepository,
        ),
    ] {
        let diagnostic = DiagnosticOperation::new(kind, None, None, None).unwrap();
        assert_eq!(
            RunningDiagnosticWire::of(&diagnostic),
            Some(named),
            "{kind:?}"
        );
    }
}

/// Only frontends subscribe to the merge manager, so snapshot requests distinguish three states:
/// unknown (guardian liveness probe, omitted for older-host compatibility), known-empty, or the
/// manager's exact revision.
#[test]
fn a_snapshot_request_tells_an_unread_merge_manager_from_an_empty_one() {
    let request = |request_id: &str, hold| {
        let mut command = snapshot_command();
        if let ChatHostWireCommand::Snapshot {
            merge_manager_hold, ..
        } = &mut command
        {
            *merge_manager_hold = hold;
        }
        wire_request(request_id, command)
    };
    let round_trip = |request: &ChatHostWireRequest| {
        let encoded = serde_json::to_value(request).unwrap();
        let decoded = serde_json::from_value::<ChatHostWireRequest>(encoded.clone()).unwrap();
        assert_eq!(serde_json::to_value(&decoded).unwrap(), encoded);
        encoded
    };

    let unread = request("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", None);
    assert_eq!(
        round_trip(&unread).pointer("/command/merge_manager_hold"),
        None,
        "a probe that reads no manager writes nothing an older host could reject"
    );

    let empty = request(
        "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeef",
        Some(MergeManagerHold {
            accepted_revision: None,
            merge_indicator: None,
            waited_chats: Vec::new(),
        }),
    );
    assert_eq!(
        round_trip(&empty).pointer("/command/merge_manager_hold/accepted_revision"),
        Some(&serde_json::Value::Null),
        "a frontend that read an empty manager still says so"
    );
    assert_eq!(
        round_trip(&empty).pointer("/command/merge_manager_hold/merge_indicator"),
        Some(&serde_json::Value::Null),
        "a known absence is distinct from a requester that read no manager"
    );

    let held = request(
        "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeef0",
        Some(MergeManagerHold {
            accepted_revision: Some("c".repeat(40)),
            merge_indicator: Some(ChatMergeIndicator::Queued),
            waited_chats: Vec::new(),
        }),
    );
    assert_eq!(
        round_trip(&held).pointer("/command/merge_manager_hold/accepted_revision"),
        Some(&serde_json::Value::String("c".repeat(40)))
    );
    assert_eq!(
        round_trip(&held).pointer("/command/merge_manager_hold/merge_indicator"),
        Some(&serde_json::Value::String("queued".to_owned()))
    );

    let mut without_revision = serde_json::to_value(&held).unwrap();
    without_revision
        .pointer_mut("/command/merge_manager_hold")
        .and_then(serde_json::Value::as_object_mut)
        .unwrap()
        .remove("accepted_revision");
    assert!(
        serde_json::from_value::<ChatHostWireRequest>(without_revision).is_err(),
        "a report is only a report when it says what the manager holds"
    );
    let mut without_stage = serde_json::to_value(&held).unwrap();
    without_stage
        .pointer_mut("/command/merge_manager_hold")
        .and_then(serde_json::Value::as_object_mut)
        .unwrap()
        .remove("merge_indicator");
    assert!(
        serde_json::from_value::<ChatHostWireRequest>(without_stage).is_err(),
        "an automatic retry fence needs the exact stage the frontend derived"
    );
}

/// Landing records are included only for hosts waiting on those chats; an ordinary hold serializes
/// and hashes identically to older versions so hosts of any age waiting on nothing still accept it.
#[test]
fn a_hold_carries_landing_records_only_for_a_host_that_waits() {
    let snapshot = |waited_chats| ChatHostWireCommand::Snapshot {
        since_revision: None,
        after_transcript_ordinal: None,
        merge_manager_hold: Some(MergeManagerHold {
            accepted_revision: None,
            merge_indicator: Some(ChatMergeIndicator::Queued),
            waited_chats,
        }),
        question_routing: None,
        merge_manager_socket: None,
    };
    let ordinary = snapshot(Vec::new());
    let encoded = serde_json::to_value(&ordinary).unwrap();
    assert_eq!(encoded.pointer("/merge_manager_hold/waited_chats"), None);
    let record = crate::landing_wait::ManagerLandingRecord {
        submission: None,
        chat: "0123456789abcdef0123456789abcdef".to_owned(),
        landed_oid: Some("d".repeat(40)),
        pending: false,
        done: false,
        stopped: None,
        landed_repositories: Vec::new(),
    };
    let waiting = snapshot(vec![record.clone()]);
    let encoded = json_round_trip(&waiting);
    assert_eq!(
        encoded.pointer("/merge_manager_hold/waited_chats/0/landed_oid"),
        Some(&serde_json::Value::String("d".repeat(40)))
    );
    assert_ne!(
        chat_host_wire_fingerprint(&ordinary),
        chat_host_wire_fingerprint(&waiting)
    );
    let mut landed_elsewhere = record;
    landed_elsewhere.landed_oid = Some("e".repeat(40));
    assert_ne!(
        chat_host_wire_fingerprint(&waiting),
        chat_host_wire_fingerprint(&snapshot(vec![landed_elsewhere]))
    );
}

#[track_caller]
fn serve_single_ipc_connection(
    gateway: Arc<vm_controller::VmGateway>,
    sender: mpsc::SyncSender<ChatHostIpcRequest>,
    request: &ChatHostWireRequest,
) -> (UnixStream, thread::JoinHandle<()>) {
    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(test_budget(TEST_LOADED_PROCESS_DEADLINE)))
        .unwrap();
    let worker = thread::spawn(move || {
        serve_chat_host_ipc_connection(
            EndOnDrop::new(server),
            &sender,
            TEST_EPOCH,
            TEST_NONCE,
            &seeddesk_wait::Flag::new().unwrap(),
            &gateway,
        );
    });
    let mut bytes = serde_json::to_vec(request).unwrap();
    bytes.push(b'\n');
    client.write_all(&bytes).unwrap();
    (client, worker)
}

#[test]
fn a_full_request_queue_reports_retryable_uncertainty() {
    let (_temporary, host, _chat) = test_hosted_single_chat(839);
    let gateway = Arc::clone(host.session.build_broker.vm_gateway());
    let request = wire_request(
        "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
        ChatHostWireCommand::Instruction {
            text: "keep this exact instruction".into(),
        },
    );
    let (sender, queued) = mpsc::sync_channel(1);
    let (reply, _response) = mpsc::sync_channel(1);
    assert!(sender
        .send(ChatHostIpcRequest {
            request: request.clone(),
            reply,
            queued_at: seeddesk_core::clock::measurement()
        })
        .is_ok());
    let (client, worker) = serve_single_ipc_connection(gateway, sender, &request);
    let response = read_ipc_response(client, worker);
    assert!(!response.ok && response.retryable);
    assert!(!response.refused_before_execution());
    assert_eq!(
        response.request_id.as_deref(),
        Some(request.request_id.as_str())
    );
    assert_eq!(response.guardian_epoch, TEST_EPOCH);
    assert!(response.payload.is_none());
    assert!(response.error.unwrap().contains("queue is full"));
    assert_eq!(
        queued.try_recv().unwrap().request.request_id,
        request.request_id
    );
    assert!(queued.try_recv().is_err());
}

#[test]
fn a_reply_deadline_reports_retryable_uncertainty_and_retires_the_listener() {
    let (_temporary, host, _chat) = test_hosted_single_chat(840);
    let gateway = Arc::clone(host.session.build_broker.vm_gateway());
    let mut request = wire_request(
        "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
        ChatHostWireCommand::Submit {
            text: "one delayed acknowledgement".to_owned(),
            agent: None,
        },
    );
    // An already elapsed deadline (a fixed one, never read from the
    // machine's clock) deterministically exercises the connection's
    // shortest reply wait, without a scheduler-speed test.
    request.deadline_unix_ms = 0;
    let (sender, queued) = mpsc::sync_channel(1);
    let (client, worker) = serve_single_ipc_connection(gateway, sender, &request);
    let admitted = queued
        .recv_timeout(test_budget(TEST_LOADED_PROCESS_DEADLINE))
        .unwrap();
    let response = read_ipc_response(client, worker);
    assert!(!response.ok && response.retryable);
    assert_eq!(
        response.request_id.as_deref(),
        Some(request.request_id.as_str())
    );
    assert!(response
        .error
        .as_deref()
        .unwrap()
        .contains("acknowledgement deadline"));
    assert!(
        admitted.reply.try_send(response).is_err(),
        "a late host result has no lingering connection worker"
    );
}

#[test]
fn hosted_commands_replay_conflict_and_expire_before_mutating() {
    let (_temporary, mut host, mut chat) = test_hosted_mixed_chat(801);
    let request_id = "11111111-2222-4333-8444-555555555555";
    let request = test_host_request(
        request_id,
        HostCommand::Submit {
            text: "preserve this work".to_owned(),
        },
    );
    let item = request.item();

    assert_eq!(
        host.apply(&mut chat, request.clone()),
        HostCommandReply::Applied(HostCommandOutcome::Recorded)
    );
    assert_eq!(chat.messages.len(), 1);
    assert_eq!(chat.messages[0].item_id.as_deref(), Some(item.as_str()));
    let mut replay = request;
    // Deadlines already past are fixed, never read from the machine's clock.
    replay.deadline_unix_ms = 0;
    assert_eq!(
        host.apply(&mut chat, replay),
        HostCommandReply::Replayed(HostCommandOutcome::Recorded),
        "an exact retry must replay its receipt after deadline rather than append"
    );
    assert_eq!(chat.messages.len(), 1);

    let mut conflict = test_host_request(
        request_id,
        HostCommand::Submit {
            text: "replace it with different work".to_owned(),
        },
    );
    conflict.deadline_unix_ms = 0;
    assert!(matches!(
        host.apply(&mut chat, conflict),
        HostCommandReply::Rejected(reason) if reason.contains("different operation")
    ));
    assert_eq!(chat.messages.len(), 1);

    let mut expired = test_host_request(
        "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
        HostCommand::Instruction {
            text: "too late".to_owned(),
        },
    );
    expired.deadline_unix_ms = 0;
    assert!(matches!(
        host.apply(&mut chat, expired),
        HostCommandReply::Rejected(reason) if reason.contains("expired")
    ));
    assert_eq!(chat.messages.len(), 1);
}

#[test]
fn hosted_command_receipts_are_strictly_bounded() {
    let mut receipts = HostCommandReceipts::default();
    let now = now_unix_ms();
    let mut oldest = None;
    for index in 0..=MAX_HOST_COMMAND_RECEIPTS {
        let request = HostCommandRequest {
            personal_takeover: None,
            request_id: uuid::Uuid::from_u128(index as u128 + 1)
                .hyphenated()
                .to_string(),
            deadline_unix_ms: now.saturating_add(60_000),
            durable_item: None,
            command: HostCommand::Instruction {
                text: format!("instruction {index}"),
            },
        };
        oldest.get_or_insert_with(|| request.request_id.clone());
        assert!(matches!(
            receipts.admit(&request, now),
            HostCommandAdmission::Execute
        ));
        receipts.complete(&request.request_id, HostCommandOutcome::Recorded);
    }
    assert_eq!(receipts.entries.len(), MAX_HOST_COMMAND_RECEIPTS);
    assert_eq!(receipts.order.len(), MAX_HOST_COMMAND_RECEIPTS);
    assert!(!receipts.entries.contains_key(oldest.as_deref().unwrap()));
}

#[test]
fn host_command_fingerprints_ignore_transport_time_but_cover_every_semantic_field() {
    let mut request = test_host_request(
        "12345678-1234-4567-89ab-123456789abc",
        HostCommand::Handover {
            text: "continue carefully".to_owned(),
            model: AgentModel::CodexSol,
            fed: 17,
        },
    );
    let fingerprint = request.fingerprint();
    // Another transport time: the fixture's deadline is never reached,
    // this one has already passed.
    request.deadline_unix_ms = 0;
    assert_eq!(request.fingerprint(), fingerprint);

    let mut changed = request.clone();
    changed.command = HostCommand::Handover {
        text: "continue carefully".to_owned(),
        model: AgentModel::CodexSol,
        fed: 18,
    };
    assert_ne!(changed.fingerprint(), fingerprint);
    changed.command = HostCommand::Handover {
        text: "continue carefully".to_owned(),
        model: AgentModel::ClaudeOpus,
        fed: 17,
    };
    assert_ne!(changed.fingerprint(), fingerprint);
    changed.command = HostCommand::Instruction {
        text: "continue carefully".to_owned(),
    };
    assert_ne!(changed.fingerprint(), fingerprint);
    changed.durable_item = Some("existing-protocol:item".to_owned());
    assert_ne!(changed.fingerprint(), fingerprint);
}

#[test]
fn host_command_index_has_no_false_negative_and_keeps_exact_namespaces_exact() {
    let request = test_host_request(
        "87654321-4321-4765-8abc-cba987654321",
        HostCommand::Submit {
            text: "indexed".to_owned(),
        },
    );
    let prefix = request.item_prefix();
    let item = request.item();
    let mut index = HostCommandIndex::default();
    assert!(!index.maybe_contains(&prefix));
    index.observe_item(&item);
    assert!(index.maybe_contains(&prefix));
    assert_eq!(
        generated_host_command_item_prefix(&item),
        Some(prefix.as_str())
    );
    let allocation_failed = HostCommandIndex {
        words: None,
        conservative: true,
    };
    assert!(
        allocation_failed.maybe_contains("any request"),
        "allocation pressure must force verification rather than create a false absence"
    );

    assert!(HostCommandItemScope::Exact.matches(
        "existing-protocol:item",
        "existing-protocol:item",
        "existing-protocol:item"
    ));
    assert!(!HostCommandItemScope::Exact.matches(
        "existing-protocol:item:other",
        "existing-protocol:item",
        "existing-protocol:item"
    ));
}

#[test]
fn hosted_instruction_and_snapshot_project_the_existing_conversation_policy() {
    let (_temporary, mut host, mut chat) = test_hosted_mixed_chat(803);
    let request = test_host_request(
        "33333333-4444-4555-8666-777777777777",
        HostCommand::Instruction {
            text: "inspect the same invariant".to_owned(),
        },
    );
    let item = request.item();
    let mut direct = ConversationCore::new(ChatAgent::Mixed);
    assert!(direct.push_instruction_message_with_item(Some(&item), "inspect the same invariant"));

    assert_eq!(
        host.apply(&mut chat, request),
        HostCommandReply::Applied(HostCommandOutcome::Recorded)
    );
    assert_eq!(chat.messages.len(), 1);
    assert_eq!(direct.messages.len(), 1);
    assert_eq!(chat.messages[0].speaker, direct.messages[0].speaker);
    assert_eq!(chat.messages[0].text, direct.messages[0].text);
    assert_eq!(chat.messages[0].item_id, direct.messages[0].item_id);
    assert_eq!(chat.messages[0].model, direct.messages[0].model);
    assert_eq!(chat.status, ChatStatus::Ready);
    assert_eq!(chat.transcript_messages_total, 1);
    assert_eq!(host.session.durable_pending_message_count(), 0);
    assert_eq!(
        host.session
            .candidate_action(&chat, None, CandidateRequest::Ordinary),
        host.candidate_action(&chat, None, CandidateRequest::Ordinary)
    );
}

#[test]
fn stale_or_conflicting_handover_commands_never_touch_the_conversation() {
    let (_temporary, mut host, mut chat) = test_hosted_mixed_chat(804);
    let request_id = "44444444-5555-4666-8777-888888888888";
    let mut stale = test_host_request(
        request_id,
        HostCommand::Handover {
            text: "bounded handover".to_owned(),
            model: AgentModel::CodexSol,
            fed: 0,
        },
    );
    stale.deadline_unix_ms = 0;
    assert!(matches!(
        host.apply(&mut chat, stale),
        HostCommandReply::Rejected(reason) if reason.contains("expired")
    ));
    assert!(host.runner.is_none());
    assert!(chat.messages.is_empty());
    assert_eq!(chat.voice, None);

    let future_history = test_host_request(
        "55555555-6666-4777-8888-999999999999",
        HostCommand::Handover {
            text: "claims history which does not exist".to_owned(),
            model: AgentModel::CodexSol,
            fed: 1,
        },
    );
    assert!(matches!(
        host.apply(&mut chat, future_history),
        HostCommandReply::Applied(HostCommandOutcome::Refused(reason))
            if reason.contains("transcript ordinal 1")
    ));
    assert!(host.runner.is_none());
    assert!(chat.messages.is_empty());

    let first = test_host_request(
        request_id,
        HostCommand::Handover {
            text: "bounded handover".to_owned(),
            model: AgentModel::CodexSol,
            fed: 0,
        },
    );
    assert!(matches!(
        host.apply(&mut chat, first.clone()),
        HostCommandReply::Retry(reason) if reason.contains("not retained")
    ));
    let prefix = first.item_prefix();
    let mut roster = MixedRoster::empty();
    roster.entry(AgentModel::CodexSol).last_handover = Some(first.item());
    roster.entry(AgentModel::ClaudeOpus).last_handover = Some(format!("{prefix}conflict"));
    host.session.roster = Some(roster);
    assert!(matches!(
        host.apply(&mut chat, first),
        HostCommandReply::Applied(HostCommandOutcome::Refused(reason))
            if reason.contains("more than one completed handover")
    ));
    let conflict = test_host_request(
        request_id,
        HostCommand::Handover {
            text: "different handover".to_owned(),
            model: AgentModel::ClaudeOpus,
            fed: 1,
        },
    );
    assert!(matches!(
        host.apply(&mut chat, conflict),
        HostCommandReply::Rejected(reason) if reason.contains("different operation")
    ));
    assert!(chat.messages.is_empty());
    assert_eq!(chat.voice, None);
}

#[test]
fn failed_final_directory_sync_leaves_a_ready_stage_that_recovers_a_lost_link() {
    let (_temporary, store) = test_chat_store();
    let identity = "13131313131313131313131313131313";
    let header = test_created_record(identity, 13);
    let staged = store.create_staged_recorder(&header).unwrap();
    let expected = fs::read(&staged.path).unwrap();
    let recorder = publish_stage_failing_final_sync(
        &store,
        identity,
        staged,
        "test chat publication",
        "injected final directory sync failure",
    );
    let ready = fs::read_dir(store.stage_directory().unwrap())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .find(|entry| {
            staged_chat_entry(&entry.file_name()) == Some((identity, ChatStageKind::Ready))
        })
        .expect("post-commit sync failure retains durable recovery intent")
        .path();
    assert_eq!(fs::read(&ready).unwrap(), expected);

    // Models reboot loss of an un-fsynced final directory entry after process death releases the
    // stage inode lock: the janitor must recreate the exact final link instead of deleting the only
    // surviving transcript.
    fs::remove_file(store.log_path(identity)).unwrap();
    drop(recorder);
    // A pass is bounded by wall clock as well as by entry counts, so a
    // loaded host can end passes before one adjudicates this entry. The
    // recovery owed is that it happens, and exactly once.
    let removed = drain_abandoned_chat_stages(
        &store,
        || !ready.exists(),
        test_budget(Duration::from_secs(10)),
        "the janitor never recreated the lost final link",
    );
    assert_eq!(removed, 1);
    assert_eq!(fs::read(store.log_path(identity)).unwrap(), expected);
    assert!(open_chat_log(&store.log_path(identity)).unwrap().is_some());
}

#[test]
fn pending_retry_accepts_only_the_same_existing_final_inode() {
    let (_temporary, store) = test_chat_store();
    let identity = "19191919191919191919191919191919";
    let staged = store
        .create_staged_recorder(&test_created_record(identity, 19))
        .unwrap();
    let recorder = publish_stage_failing_final_sync(
        &store,
        identity,
        staged,
        "test existing publication",
        "injected final fence failure",
    );
    assert_eq!(recorder.publication, TranscriptPublication::Pending);
    let final_metadata = fs::metadata(store.log_path(identity)).unwrap();
    let ready = store
        .pending_chat_publications
        .lock()
        .unwrap()
        .get(identity)
        .cloned()
        .unwrap();

    // Retrying encounters EEXIST. It may settle only when the final name
    // is the exact retained ready inode, never merely any regular file
    // with the same UUID-shaped path.
    store.ensure_chat_publications_durable().unwrap();
    assert!(store.pending_chat_publications.lock().unwrap().is_empty());
    assert_eq!(fs::metadata(ready).unwrap().ino(), final_metadata.ino());
}

#[test]
fn failed_initial_link_is_a_committed_pending_publication_not_a_false_rollback() {
    let (_temporary, store) = test_chat_store();
    let identity = "14141414141414141414141414141414";
    let staged = store
        .create_staged_recorder(&test_created_record(identity, 14))
        .unwrap();
    let recorder = publish_stage_failing_link(
        &store,
        identity,
        staged,
        "injected hard-link failure",
        "the final directory cannot be synced before it is linked",
    );
    assert!(!store.log_path(identity).exists());
    assert_eq!(
        staged_chat_entry(recorder.path.file_name().unwrap()),
        Some((identity, ChatStageKind::Ready))
    );
    assert_eq!(
        store
            .pending_chat_publications
            .lock()
            .unwrap()
            .get(identity),
        Some(&recorder.path)
    );

    // Models an ambiguous creator response where the writer drops before same-process retry:
    // janitor and in-memory pending map must retire atomically, or retry would open a ready alias
    // the janitor already removed.
    drop(recorder);
    store.recover_chat_publication_intents().unwrap();
    assert!(store.log_path(identity).exists());
    assert!(store.pending_chat_publications.lock().unwrap().is_empty());
    store.cleanup_abandoned_chat_stages().unwrap();
    assert!(open_chat_log(&store.log_path(identity)).unwrap().is_some());
}

#[test]
fn failed_ready_fence_never_returns_a_rollback_and_a_new_store_recovers_it() {
    let (_temporary, store) = test_chat_store();
    let identity = "15151515151515151515151515151515";
    let mut staged = store
        .create_staged_recorder(&test_created_record(identity, 15))
        .unwrap();
    staged.fault = Some(TranscriptRecorderFault::ReadyDirectorySyncFailure);
    let recorder = publish_stage_failing_link(
        &store,
        identity,
        staged,
        "injected link failure after ready failure",
        "an absent final link cannot be fenced",
    );
    assert_eq!(recorder.publication, TranscriptPublication::Pending);
    assert_eq!(
        staged_chat_entry(recorder.path.file_name().unwrap()),
        Some((identity, ChatStageKind::Ready))
    );
    let expected = fs::read(&recorder.path).unwrap();
    drop(recorder);

    // A replacement process has none of the predecessor's Arc state. Its
    // janitor must derive the exact committed intent from disk alone.
    let reopened = independently_reopened_chat_store(&store);
    assert!(reopened
        .pending_chat_publications
        .lock()
        .unwrap()
        .is_empty());
    // Passes are wall-time bounded and only a complete traversal owes an answer, so drive bounded
    // passes up to TEST_LOADED_PROCESS_DEADLINE rather than assuming a fixed pass count reaches the
    // stage.
    let removed = drain_abandoned_chat_stages(
        &reopened,
        || reopened.log_path(identity).exists(),
        TEST_LOADED_PROCESS_DEADLINE,
        "the janitor never recovered the committed ready publication",
    );
    assert_eq!(removed, 1);
    assert_eq!(fs::read(reopened.log_path(identity)).unwrap(), expected);
    assert!(open_chat_log(&reopened.log_path(identity))
        .unwrap()
        .is_some());
}

#[test]
fn a_recovered_host_finds_a_duplicate_committed_before_the_previous_power_cycle() {
    let (_temporary, store) = test_chat_store();
    let source = "25252525252525252525252525252525";
    let destination = "26262626262626262626262626262626";
    let request_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    let agent = ChatAgent::chosen(AgentModel::CodexSol);
    let mut header = test_created_record(destination, 26);
    let TranscriptRecord::Created {
        chat,
        duplicated_from,
        duplicated_messages,
        duplicate_request_id,
        ..
    } = &mut header
    else {
        unreachable!()
    };
    *chat = 91;
    *duplicated_from = Some(source.to_owned());
    *duplicated_messages = Some(17);
    *duplicate_request_id = Some(request_id.to_owned());

    let staged = store.create_staged_recorder(&header).unwrap();
    let recorder = publish_stage_failing_link(
        &store,
        destination,
        staged,
        "injected death before final link",
        "an absent final link cannot be fenced",
    );
    assert!(!store.log_path(destination).exists());
    drop(recorder);

    // Simulates post-reboot recovery without the predecessor's in-memory pending map: recovers
    // .ready and resolves the exact request from the immutable Created line instead of creating a
    // duplicate worktree.
    let reopened = independently_reopened_chat_store(&store);
    reopened.recover_chat_publication_intents().unwrap();
    assert_eq!(
        reopened
            .completed_hosted_duplicate(request_id, source, agent, 91)
            .unwrap()
            .as_deref(),
        Some(destination)
    );
    assert!(reopened
        .completed_hosted_duplicate(
            request_id,
            source,
            ChatAgent::chosen(AgentModel::ClaudeOpus),
            91,
        )
        .unwrap_err()
        .to_string()
        .contains("different durable operation"));
    assert_eq!(reopened.scan_chat_logs().unwrap().len(), 1);
}

#[test]
fn a_durable_final_link_supersedes_an_ambiguous_ready_fence() {
    let (_temporary, store) = test_chat_store();
    let identity = "16161616161616161616161616161616";
    let mut staged = store
        .create_staged_recorder(&test_created_record(identity, 16))
        .unwrap();
    staged.fault = Some(TranscriptRecorderFault::ReadyDirectorySyncFailure);
    let recorder = store
        .publish_staged_recorder_observed_and_sync(
            identity,
            staged,
            |_| {},
            |file, _, destination| hard_link_open_file(file, destination, "test exact publication"),
            |directory| sync_directory(directory, "test final publication"),
        )
        .unwrap();
    assert_eq!(recorder.publication, TranscriptPublication::Published);
    assert_eq!(recorder.path, store.log_path(identity));
    assert!(store.pending_chat_publications.lock().unwrap().is_empty());
}

/// A stage the janitor could not lock is not ruled out; treating a traversal that skipped one as
/// complete would let recovery conclude no committed duplicate existed while its creator was still
/// linking it.
#[test]
fn a_stage_the_janitor_could_not_lock_is_not_an_answered_stage() {
    let (_temporary, store) = test_chat_store();
    let identity = "27272727272727272727272727272727";
    let staged = store
        .create_staged_recorder(&test_created_record(identity, 27))
        .unwrap();
    let recorder = publish_stage_failing_link(
        &store,
        identity,
        staged,
        "injected death before final link",
        "the final directory cannot be synced before it is linked",
    );
    let stage = recorder.path.clone();
    assert_eq!(
        staged_chat_entry(stage.file_name().unwrap()),
        Some((identity, ChatStageKind::Ready))
    );
    assert!(!store.log_path(identity).exists());

    // A creator still holding its committed stage: a second descriptor
    // takes the same inode's lock the moment the recorder lets go of it.
    drop(recorder);
    let creator = seeddesk_core::lock_diagnostics::HeldFlock::acquire(
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&stage)
            .unwrap(),
        seeddesk_core::lock_diagnostics::LockMode::Exclusive,
        true,
        CrossProcessLockPurpose::TranscriptStageWriter,
    )
    .unwrap()
    .expect("the dropped recorder released its stage lock");

    // Forces a partial traversal past the locked stage so recovery finishes it and waits on carried
    // debt without rescanning; a fresh-scan notification would not prove reaching this wait and
    // might never arrive.
    store.inject_deferred_stage_yield();
    let mut deferred = None;
    poll_until(
        test_deadline(Duration::from_secs(3)),
        "the janitor never reached the locked ready publication",
        || {
            let pass = store.cleanup_abandoned_chat_stages().unwrap();
            assert_eq!(pass.removed, 0, "a locked stage is never removed");
            if pass.deferred_publications > 0 {
                deferred = Some(pass);
                true
            } else {
                false
            }
        },
    );
    let deferred = deferred.unwrap();
    assert!(
        deferred.more_possible,
        "the fixture stopped within the traversal"
    );
    assert_eq!(deferred.deferred_publications, 1);
    assert!(stage.exists());

    // Release the creator synchronously at recovery's actual wait point.
    // No worker needs a second scan or a scheduled peer within the lock
    // wait's finite budget; the held inode remains real.
    let mut creator = Some(creator);
    store
        .recover_chat_publication_intents_observing_wait(|| {
            if let Some(creator) = creator.take() {
                assert!(stage.exists());
                assert!(!store.log_path(identity).exists());
                drop(creator);
            }
            // Later probes may meet seeded holders too; those ordinary
            // deferrals need another wait, not another creator release.
        })
        .unwrap();
    assert!(
        creator.is_none(),
        "recovery must answer the held publication"
    );
    assert!(!stage.exists());
    assert!(store.log_path(identity).exists());
}

#[test]
fn stage_janitor_caps_each_pass_and_eventually_drains_abandoned_batches() {
    let (_temporary, store) = test_chat_store();
    let staging = store.stage_directory().unwrap();
    let total = MAX_CHAT_STAGE_JANITOR_REMOVALS_PER_OPEN * 3 + 7;
    for index in 0..total {
        let identity = format!("{index:032x}");
        let nonce = format!("{:032x}", index + total);
        seeddesk_atomic_file::write(
            staging.join(format!(
                "{CHAT_STAGE_FILE_PREFIX}{identity}-{nonce}{CHAT_STAGE_FILE_SUFFIX}"
            )),
            b"abandoned",
        )
        .unwrap();
    }

    let first = store.cleanup_abandoned_chat_stages().unwrap();
    assert!(first.scanned <= MAX_CHAT_STAGE_JANITOR_SCANS_PER_OPEN);
    assert!(first.removed <= MAX_CHAT_STAGE_JANITOR_REMOVALS_PER_OPEN);
    assert!(first.more_possible);

    let stage_count = || {
        fs::read_dir(&staging)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| staged_chat_identity(&entry.file_name()).is_some())
            .count()
    };
    // Wall-clock pass bounds can stop a pass before removing anything under full-suite load, so
    // drive the bounded janitor via poll_until rather than assuming one removal per call.
    if stage_count() > 0 {
        poll_until(
            test_deadline(Duration::from_secs(10)),
            "the bounded janitor never drained its abandoned batches",
            || {
                let pass = store.cleanup_abandoned_chat_stages().unwrap();
                assert!(pass.scanned <= MAX_CHAT_STAGE_JANITOR_SCANS_PER_OPEN);
                assert!(pass.removed <= MAX_CHAT_STAGE_JANITOR_REMOVALS_PER_OPEN);
                stage_count() == 0
            },
        );
    }
    assert_eq!(stage_count(), 0);
}

#[test]
fn transcript_tail_yields_large_valid_bursts_across_ui_turns() {
    let temporary = TempDir::new().unwrap();
    let path = temporary.path().join("burst.jsonl");
    let record = TranscriptRecord::User {
        item: Some("user:large-tail-record".to_owned()),
        text: "x".repeat(2048),
        at_unix_ms: None,
    };
    let line_len = serde_json::to_vec(&record).unwrap().len() + 1;
    let total = MAX_CHAT_TAIL_READ_BYTES_PER_POLL / line_len + 50;
    write_repeated_transcript_lines(&path, &record, total);

    let mut tail = TranscriptTail::open(&path).unwrap();
    let (first, problem) = tail.take_complete_lines();
    assert!(problem.is_none());
    assert!(
        first.len() < total,
        "one poll must not consume an arbitrarily large append"
    );
    assert!(first.len() <= MAX_CHAT_TAIL_RECORDS_PER_POLL);
    let mut loaded = first.len();
    for _ in 0..8 {
        let (records, problem) = tail.take_complete_lines();
        assert!(problem.is_none());
        loaded += records.len();
        if loaded == total {
            break;
        }
    }
    assert_eq!(loaded, total);
}

#[test]
fn transcript_tail_bounds_tiny_record_bursts_without_losing_backlog() {
    let temporary = TempDir::new().unwrap();
    let path = temporary.path().join("tiny-burst.jsonl");
    let record = TranscriptRecord::User {
        item: Some("user:tiny-tail-record".to_owned()),
        text: String::new(),
        at_unix_ms: None,
    };
    let total = MAX_CHAT_TAIL_RECORDS_PER_POLL * 3 + 1;
    write_repeated_transcript_lines(&path, &record, total);

    let mut tail = TranscriptTail::open(&path).unwrap();
    let mut loaded = 0;
    for _ in 0..8 {
        let (records, problem) = tail.take_complete_lines();
        assert!(problem.is_none());
        assert!(records.len() <= MAX_CHAT_TAIL_RECORDS_PER_POLL);
        loaded += records.len();
        if loaded == total {
            break;
        }
    }
    assert_eq!(loaded, total);
    assert!(tail.pending.is_empty());
}

#[test]
fn a_complete_line_with_failed_sync_is_projected_but_blocks_delivery_until_reopen() {
    let (_temporary, store) = test_chat_store();
    let uuid = "00000000000000000000000000000026";
    let mut chat = sync_failing_chat(&store, uuid);
    let record = TranscriptRecord::User {
        item: Some("user:stable-sync-failure".to_owned()),
        text: "logically visible".to_owned(),
        at_unix_ms: None,
    };

    assert!(
        !chat.apply_and_record(record.clone()),
        "provider/outbox progress waits for durable reopen"
    );
    assert_eq!(chat.messages.len(), 1);
    assert_eq!(chat.transcript_messages_total, 1);
    assert_eq!(chat.messages[0].text, "logically visible");
    assert!(matches!(chat.status, ChatStatus::Failed(_)));
    assert!(
        !chat.apply_and_record(TranscriptRecord::System {
            text: "must not be concatenated behind poison".to_owned(),
            at_unix_ms: None,
        }),
        "the poisoned handle refuses every later append"
    );
    assert_eq!(chat.messages.len(), 1);
    drop(chat.recorder.take());

    let loaded = open_chat_log(&store.log_path(uuid)).unwrap().unwrap();
    assert_eq!(loaded.messages.len(), 1);
    assert_eq!(loaded.messages[0].text, "logically visible");
    let mut reopened = store.open_recorder(uuid).unwrap();
    reopened.record(&record).unwrap();
    drop(reopened);
    let loaded = open_chat_log(&store.log_path(uuid)).unwrap().unwrap();
    assert_eq!(
        loaded.messages.len(),
        1,
        "the stable operation remains one visible message after retry"
    );
}

#[test]
fn a_completed_agent_answer_is_synced_before_it_is_accepted() {
    let (_temporary, store) = test_chat_store();
    let uuid = "0000000000000000000000000000003c";
    let mut chat = sync_failing_chat(&store, uuid);

    assert!(!chat.apply_and_record(TranscriptRecord::Final {
        item: "agent:completed-before-sync-failure".to_owned(),
        text: "a complete answer must cross a durability boundary".to_owned(),
        model: None,
        at_unix_ms: None,
    }));
    assert_eq!(chat.messages.len(), 1);
    assert_eq!(chat.messages[0].speaker, Speaker::Agent);
    assert_eq!(
        chat.messages[0].text,
        "a complete answer must cross a durability boundary"
    );
    assert!(matches!(chat.status, ChatStatus::Failed(_)));
    assert!(chat
        .recorder
        .as_ref()
        .is_some_and(|recorder| recorder.poisoned.is_some()));
}

#[test]
fn a_claude_chat_records_its_conversation_under_its_own_identity() {
    let identity = "0123456789abcdef0123456789abcdef";
    let session_id = claude_session_id(identity).unwrap();
    assert_eq!(
        session_id, "01234567-89ab-cdef-0123-456789abcdef",
        "the chat's UUID is the conversation's identity, so nothing has to be searched for"
    );
    assert!(claude_session_id("not-a-chat-identity").is_err());

    // Every provider launch draws its own spawn call scope, so both
    // launches take one declaration to compare what they are told.
    let bridge = test_mcp_bridge();
    let started = claude_arguments(
        &session_id,
        AgentModel::ClaudeOpus,
        AgentLaunch::Start,
        &bridge,
    );
    assert_eq!(
        arg_value(&started, "--session-id"),
        Some(session_id.as_str()),
        "the first process declares the conversation it records"
    );
    assert!(
        !started.iter().any(|argument| argument == "--resume"),
        "a chat's first process has no conversation to take up"
    );

    let session = test_agent_session(Backend::Claude, &session_id);
    let resumed = claude_arguments(
        &session_id,
        AgentModel::ClaudeOpus,
        AgentLaunch::Resume(&session),
        &bridge,
    );
    assert_eq!(
        arg_value(&resumed, "--resume"),
        Some(session_id.as_str()),
        "a later process takes exactly the recorded conversation up"
    );
    assert!(
        !resumed.iter().any(|argument| argument == "--session-id"),
        "a resumed conversation keeps its identity instead of declaring a new one"
    );
    // Resuming must not quietly change what the chat may do or is told.
    let contract = |arguments: &[String]| {
        arguments
            .iter()
            .filter(|argument| {
                *argument != "--session-id" && *argument != "--resume" && **argument != session_id
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(contract(&started), contract(&resumed));
}

/// A chat forked from a terminal conversation starts by forking it into
/// its own identity, and is otherwise told and allowed exactly what any
/// first process is.
#[test]
fn a_forked_chat_s_first_process_forks_the_terminal_conversation_into_its_own() {
    let identity = "0123456789abcdef0123456789abcdef";
    let session_id = claude_session_id(identity).unwrap();
    let source = "11111111-2222-4333-8444-555555555555";
    let bridge = test_mcp_bridge();
    let started = claude_arguments(
        &session_id,
        AgentModel::ClaudeOpus,
        AgentLaunch::Start,
        &bridge,
    );
    let mut forked = started.clone();
    fork_claude_start(&mut forked, source).unwrap();
    let at = forked
        .iter()
        .position(|argument| argument == "--resume")
        .unwrap();
    assert_eq!(
        forked[at..at + 5],
        [
            "--resume",
            source,
            "--fork-session",
            "--session-id",
            session_id.as_str()
        ]
    );
    let without_fork = |arguments: &[String]| {
        arguments
            .iter()
            .filter(|argument| {
                *argument != "--resume" && *argument != "--fork-session" && *argument != source
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(without_fork(&forked), started);

    let session = test_agent_session(Backend::Claude, &session_id);
    let mut resumed = claude_arguments(
        &session_id,
        AgentModel::ClaudeOpus,
        AgentLaunch::Resume(&session),
        &bridge,
    );
    assert!(
        fork_claude_start(&mut resumed, source).is_err(),
        "a chat with a conversation of its own has nothing to fork into"
    );
}

#[test]
fn post_rename_sidecar_sync_failure_commits_memory_and_blocks_until_retried() {
    let (_temporary, store) = test_chat_store();
    let identity = "0000000000000000000000000000007a";
    let path = store.name_path(identity);
    store
        .replace_sidecar_observed(&path, b"durable name", |_| {
            Err(anyhow::anyhow!("injected directory sync failure"))
        })
        .unwrap();
    assert_eq!(
        store.read_chat_name(identity).as_deref(),
        Some("durable name")
    );
    assert!(store.sidecar_durability.lock().unwrap().pending.is_some());
    store.ensure_sidecars_durable().unwrap();
    assert!(store.sidecar_durability.lock().unwrap().pending.is_none());
}

#[test]
fn sidecar_mutation_lock_orders_the_rename_fence_and_pending_state() {
    let (_temporary, store) = test_chat_store();
    let identity = "0000000000000000000000000000007c";
    let path = store.name_path(identity);
    let (first_entered_tx, first_entered_rx) = mpsc::channel();
    let (release_first_tx, release_first_rx) = mpsc::channel();
    let first_store = store.clone();
    let first_path = path.clone();
    let first = thread::spawn(move || {
        first_store
            .replace_sidecar_observed(&first_path, b"first", |_| {
                first_entered_tx.send(()).unwrap();
                release_first_rx.recv().unwrap();
                Ok(())
            })
            .unwrap();
    });
    first_entered_rx.recv().unwrap();

    let (second_entered_tx, second_entered_rx) = mpsc::channel();
    let second_store = store.clone();
    let second_path = path.clone();
    let second = thread::spawn(move || {
        second_store
            .replace_sidecar_observed(&second_path, b"second", |_| {
                second_entered_tx.send(()).unwrap();
                Err(anyhow::anyhow!("newer injected fence failure"))
            })
            .unwrap();
    });
    assert!(matches!(
        second_entered_rx.recv_timeout(Duration::from_millis(50)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert_eq!(fs::read(&path).unwrap(), b"first");

    release_first_tx.send(()).unwrap();
    first.join().unwrap();
    second_entered_rx
        .recv_timeout(test_budget(Duration::from_secs(1)))
        .unwrap();
    second.join().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"second");
    assert!(store.sidecar_durability.lock().unwrap().pending.is_some());
}

#[test]
fn child_reaper_thread_creation_failure_is_retryable() {
    let reaper = Arc::new(TerminatedChildReaper::default());
    let mut child = Command::new("/bin/sh")
        .arg("-c")
        .arg("exec sleep infinity")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = libc::pid_t::try_from(child.id()).unwrap();
    reaper.pending.lock().unwrap().insert(pid, Vec::new());
    let reaped = reaper.reaped.subscribe().unwrap();

    let failure = try_start_terminated_child_reaper(Arc::clone(&reaper), |_| {
        Err(io::Error::other("injected reaper thread exhaustion"))
    });
    assert!(failure.is_err());
    assert!(!reaper.running.load(Ordering::Acquire));
    assert!(!reap_terminated_children_nonblocking(&reaper, 1));
    assert!(reaper.pending.lock().unwrap().contains_key(&pid));

    kill_process_group(&child);
    let _ = child.kill();
    drop(child);
    spawn_terminated_child_reaper(Arc::clone(&reaper)).unwrap();
    let deadline = test_deadline(Duration::from_secs(2));
    while (!reaper.pending.lock().unwrap().is_empty() || reaper.running.load(Ordering::Acquire))
        && seeddesk_wait::ready(&*reaped, seeddesk_wait::Interest::Readable, &|| {
            seeddesk_test_seal::hang_guard::remaining(deadline)
        })
        .unwrap()
    {
        reaped.clear().unwrap();
    }
    assert!(reaper.pending.lock().unwrap().is_empty());
    assert!(!reaper.running.load(Ordering::Acquire));
}

#[test]
fn one_streaming_item_cannot_bypass_the_transcript_byte_bound() {
    let mut chat = chat();
    for _ in 0..100 {
        chat.append_assistant_delta("one-answer", &"x".repeat(64 * 1024));
    }
    assert_eq!(chat.messages.len(), 1);
    assert!(chat.messages[0].text.len() <= MAX_RETAINED_MESSAGE_BYTES);
    assert!(chat.messages[0]
        .text
        .contains("retained in durable history"));
}

#[test]
fn shared_tail_cache_pressure_keeps_a_work_slice_available_to_every_record() {
    let mut retained = 0usize;
    let slice = MAX_CHAT_TAIL_READ_BYTES_PER_POLL;
    let mut admitted = 0usize;
    for _ in 0..4_096 {
        let limit = shared_tail_pending_limit(retained, 0);
        let take = slice.min(limit);
        retained = retained.saturating_add(take);
        admitted += usize::from(take > 0);
    }
    assert_eq!(admitted, 4_096);
    assert!(retained > MAX_RETAINED_SHARED_TAIL_BYTES);
    assert_eq!(shared_tail_pending_limit(retained, 0), slice);
    assert_eq!(
        shared_tail_pending_limit(retained, slice),
        2 * slice,
        "cache pressure cannot prevent a partial record from growing to completion"
    );
    let current = MAX_RETAINED_SHARED_TAIL_BYTES + slice;
    assert_eq!(
        shared_tail_pending_limit(retained.saturating_add(current), current),
        current + slice,
        "one record may grow past the aggregate reclamation threshold"
    );
}

#[test]
fn recorder_reopen_requires_a_durable_validated_boundary() {
    let (_temporary, store) = test_chat_store();
    let identity = "0000000000000000000000000000003e";
    drop(
        store
            .create_recorder(&test_created_record(identity, 1))
            .unwrap(),
    );

    let error = store
        .open_recorder_observed_and_sync(
            identity,
            || {},
            |_| Err(io::Error::other("injected reopen sync failure")),
        )
        .unwrap_err();
    assert!(format!("{error:#}").contains("sync validated chat log"));
    assert!(
        store.open_recorder(identity).is_ok(),
        "a failed durability check never corrupts the complete journal"
    );
}

#[test]
fn incomplete_early_chat_logs_cannot_starve_later_discovery() {
    let (_temporary, store) = test_chat_store();
    let _clock = seeddesk_core::clock::harness::HarnessClock::install(_temporary.path());
    for index in 1..=5 {
        let identity = format!("{index:032x}");
        seeddesk_atomic_file::write(store.log_path(&identity), []).unwrap();
    }
    let mut reached = BTreeSet::new();
    for _ in 0..8 {
        reached.extend(
            store
                .scan_unknown_chat_logs(&BTreeSet::new(), &BTreeSet::new(), None, 4)
                .unwrap()
                .logs
                .into_iter()
                .map(|(identity, _)| identity),
        );
        if reached.len() == 5 {
            break;
        }
    }
    assert_eq!(
        reached,
        (1..=5).map(|index| format!("{index:032x}")).collect(),
        "retaining a bounded read_dir cursor eventually reaches every incomplete entry"
    );
}

#[test]
fn a_transiently_unreadable_chat_is_retried_instead_of_blacklisted() {
    let (_temporary, store) = test_chat_store();
    let _clock = seeddesk_core::clock::harness::HarnessClock::install(_temporary.path());
    let identity = "0000000000000000000000000000007d";
    seeddesk_atomic_file::write(store.log_path(identity), b"not-json\n").unwrap();
    let unreadable = BTreeSet::from([identity.to_owned()]);
    let found = store
        .scan_unknown_chat_logs(&BTreeSet::new(), &unreadable, None, 4)
        .unwrap()
        .logs;
    assert!(found.iter().any(|(candidate, _)| candidate == identity));
    assert!(open_chat_log(&store.log_path(identity)).is_err());

    fs::remove_file(store.log_path(identity)).unwrap();
    drop(
        store
            .create_recorder(&test_created_record(identity, 1))
            .unwrap(),
    );
    assert!(open_chat_log(&store.log_path(identity)).unwrap().is_some());
}
