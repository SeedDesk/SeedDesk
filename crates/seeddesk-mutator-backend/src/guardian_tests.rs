use super::*;
use crate::host::runtime::test_support::{
    answer_ipc_command, runner_pid, set_all_executables, snapshot_command, test_agent_runner,
    test_claude_client, write_executable_script, TEST_EPOCH, TEST_NONCE,
};
use crate::tests_prelude::*;
use std::ffi::OsString;

const TEST_IDENTITY: &str = "0123456789abcdef0123456789abcdef";
const TEST_GUARDIAN_REQUEST_ID: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

fn command_environment(command: &Command, name: &str) -> Option<Option<OsString>> {
    command
        .get_envs()
        .find(|(candidate, _)| *candidate == OsStr::new(name))
        .map(|(_, value)| value.map(OsStr::to_os_string))
}

fn false_executables() -> AgentExecutables {
    AgentExecutables {
        codex: PathBuf::from("/bin/false"),
        claude: PathBuf::from("/bin/false"),
        gemini: PathBuf::from("/bin/false"),
        pi: PathBuf::from("/bin/false"),
        rediscover: false,
    }
}

fn test_registry(store: ChatStore, guardian_epoch: impl Into<String>) -> GuardianHostRegistry {
    let project_root = store.shared_state_directory.clone();
    GuardianHostRegistry {
        executable: PathBuf::from("/bin/false"),
        guardian_pid: std::process::id(),
        guardian_epoch: guardian_epoch.into(),
        project_root,
        store,
        executables: false_executables(),
        hosts: BTreeMap::new(),
        crashed_hosts: BTreeMap::new(),
        reap_cursor: 0,
        retirement_cursor: 0,
        receipts: BTreeMap::new(),
        receipt_order: VecDeque::new(),
        recovery_ownership: None,
    }
}

fn guardian_request(
    guardian_epoch: impl Into<String>,
    request_id: impl Into<String>,
    command: GuardianHostWireCommand,
) -> GuardianHostWireRequest {
    GuardianHostWireRequest {
        version: GUARDIAN_HOST_PROTOCOL_VERSION,
        guardian_epoch: guardian_epoch.into(),
        request_id: request_id.into(),
        // A deadline never reached: the machine's clock decides no test.
        deadline_unix_ms: u64::MAX,
        command,
    }
}

#[track_caller]
fn test_guardian_client_pair(
    guardian_epoch: impl Into<String>,
) -> (UnixStream, GuardianHostClient) {
    let (server, client_stream) = UnixStream::pair().unwrap();
    let client = GuardianHostClient {
        connection: Mutex::new(GuardianHostConnection {
            reader: BufReader::new(client_stream.try_clone().unwrap()),
            writer: client_stream,
        }),
        guardian_epoch: guardian_epoch.into(),
        recovery_identity: None,
        recovery_problem: None,
        guardian_process: None,
    };
    (server, client)
}

#[track_caller]
fn spawn_guardian_channel(
    registry: &Arc<Mutex<GuardianHostRegistry>>,
) -> (UnixStream, thread::JoinHandle<()>) {
    let (service, client) = UnixStream::pair().unwrap();
    let service_registry = Arc::clone(registry);
    let worker = thread::spawn(move || {
        serve_guardian_host_channel(
            service,
            service_registry,
            Arc::new(seeddesk_wait::Flag::new().unwrap()),
        );
    });
    (client, worker)
}

fn empty_test_snapshot() -> ChatHostSnapshotWire {
    let response = test_snapshot_response(String::new());
    let Some(ChatHostWirePayload::Snapshot { snapshot }) = response.payload else {
        unreachable!()
    };
    snapshot
}

fn ok_chat_host_response(
    request: &ChatHostWireRequest,
    payload: ChatHostWirePayload,
) -> ChatHostWireResponse {
    ChatHostWireResponse {
        version: CHAT_HOST_PROTOCOL_VERSION,
        request_id: Some(request.request_id.clone()),
        guardian_epoch: request.guardian_epoch.clone(),
        revision: 1,
        ok: true,
        retryable: false,
        error: None,
        payload: Some(payload),
    }
}

#[track_caller]
fn spawn_retirement_host_server(
    store: &ChatStore,
    socket_name: &str,
    configure_snapshot: impl Fn(&mut ChatHostSnapshotWire) + Send + 'static,
) -> (PathBuf, thread::JoinHandle<Vec<ChatHostWireCommand>>) {
    let socket_path = store.directory.join(socket_name);
    let listener = UnixListener::bind(&socket_path).unwrap();
    let server = thread::spawn(move || {
        let mut observed = Vec::new();
        loop {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            if line.trim() == "end" {
                return observed;
            }
            let request: ChatHostWireRequest = serde_json::from_str(&line).unwrap();
            observed.push(request.command.clone());
            let payload = match request.command {
                ChatHostWireCommand::Snapshot { .. } => {
                    let mut snapshot = empty_test_snapshot();
                    configure_snapshot(&mut snapshot);
                    ChatHostWirePayload::Snapshot { snapshot }
                }
                ChatHostWireCommand::Retire {
                    expected_revision: 1,
                } => ChatHostWirePayload::Command {
                    outcome: "stopped".to_owned(),
                    accepted: true,
                },
                command => panic!("unexpected retirement command {command:?}"),
            };
            write_chat_host_response(&mut stream, &ok_chat_host_response(&request, payload))
                .unwrap();
        }
    });
    (socket_path, server)
}

#[track_caller]
fn finish_retirement_host_server(
    socket_path: &Path,
    server: thread::JoinHandle<Vec<ChatHostWireCommand>>,
) -> Vec<ChatHostWireCommand> {
    UnixStream::connect(socket_path)
        .unwrap()
        .write_all(b"end\n")
        .unwrap();
    server.join().unwrap()
}

#[track_caller]
fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool, failure: &str) {
    let deadline = test_deadline(timeout);
    while !check() {
        assert!(
            seeddesk_test_seal::hang_guard::now() < deadline,
            "{failure}"
        );
        // The runtime announces none of what it waits for; step it again.
        thread::yield_now();
    }
}

#[track_caller]
fn read_json_line<T: serde::de::DeserializeOwned>(stream: &UnixStream) -> T {
    let mut line = String::new();
    BufReader::new(stream.try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

#[track_caller]
fn spawn_detached_shell(script: &str) -> Child {
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    command.spawn().unwrap()
}

#[test]
fn automatic_recovery_fallback_opens_unleased_and_dispatch_claim_can_recover() {
    let (_temporary, store) = test_chat_store();
    let parked = store.directory.with_extension("parked");
    fs::rename(&store.directory, &parked).unwrap();
    seeddesk_atomic_file::write(&store.directory, b"not a directory").unwrap();
    let ownership = select_frontend_recovery_ownership(&store, None).unwrap();
    assert!(ownership.lease.is_none());
    assert!(ownership.problem.is_some());
    let identity = ownership.identity.clone();
    fs::remove_file(&store.directory).unwrap();
    fs::rename(parked, &store.directory).unwrap();
    let epoch = uuid::Uuid::new_v4().hyphenated().to_string();
    let mut registry = test_registry(store, epoch.clone());
    registry.recovery_ownership = Some(ownership);
    let request = guardian_request(
        epoch,
        uuid::Uuid::new_v4().hyphenated().to_string(),
        GuardianHostWireCommand::ClaimFrontendRecovery {
            identity: identity.clone(),
        },
    );
    let response = registry.answer(&request, &seeddesk_wait::Flag::new().unwrap());
    assert!(response.ok, "{response:?}");
    let ownership = registry.recovery_ownership.as_ref().unwrap();
    assert!(ownership.lease.is_some());
    assert!(ownership.problem.is_none());
    assert!(
        crate::try_claim_frontend_recovery(&registry.store, &identity)
            .unwrap()
            .is_none()
    );
    assert!(!crate::frontend_draft_path(&registry.store, &identity)
        .unwrap()
        .exists());
}

#[test]
fn the_sdscheduler_ready_listener_hears_only_its_ready_word_and_each_word_once() {
    let listener = ReadyListener::new().unwrap();
    assert!(listener.path.as_os_str().len() < 108);
    let service = std::os::unix::net::UnixDatagram::unbound().unwrap();
    assert!(!listener.heard_ready());
    service
        .send_to(b"STATUS=loading proofs", &listener.path)
        .unwrap();
    assert!(!listener.heard_ready());
    service
        .send_to(b"STATUS=listening\nREADY=1\n", &listener.path)
        .unwrap();
    assert!(listener.heard_ready());
    assert!(
        !listener.heard_ready(),
        "a word heard once does not speak for a later start"
    );
}

#[test]
fn sdscheduler_service_is_a_host_process_with_only_login_and_cache_environment() {
    let command =
        sdscheduler_service_command(Path::new("/installed/sdscheduler"), Path::new("/checkout"));
    assert_eq!(command.get_program(), "/installed/sdscheduler");
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        vec!["--service", "--repo", "/checkout"]
    );
    for (name, _) in command.get_envs() {
        assert!(
            [
                "HOME",
                "USER",
                "LOGNAME",
                "PATH",
                "LANG",
                "LC_ALL",
                "XDG_STATE_HOME",
                "XDG_CONFIG_HOME",
                "RUSTUP_HOME",
                "CARGO_HOME",
                "SSH_AUTH_SOCK",
                "XDG_RUNTIME_DIR",
                "SEEDDESK_RUNTIME_LAYOUT",
                seeddesk_core::resource_control::BACKGROUND_WORK_SOCKET_ENV
            ]
            .iter()
            .any(|allowed| name == OsStr::new(allowed)),
            "unexpected service environment {name:?}"
        );
    }
    assert!(command_environment(&command, "SEEDDESK_MUTATOR_BUILD_SOCKET").is_none());
}

#[test]
fn only_the_first_frontend_command_receives_a_bounded_launch_proof() {
    let mut command = Command::new("/bin/true");
    command
        .env(XDG_ACTIVATION_TOKEN_ENVIRONMENT, "ambient")
        .env(DESKTOP_STARTUP_ID_ENVIRONMENT, "ambient");

    set_frontend_activation_environment(&mut command, None);
    assert_eq!(
        command_environment(&command, XDG_ACTIVATION_TOKEN_ENVIRONMENT),
        Some(None)
    );
    assert_eq!(
        command_environment(&command, DESKTOP_STARTUP_ID_ENVIRONMENT),
        Some(None)
    );

    set_frontend_activation_environment(&mut command, Some("one-use-proof"));
    for name in [
        XDG_ACTIVATION_TOKEN_ENVIRONMENT,
        DESKTOP_STARTUP_ID_ENVIRONMENT,
    ] {
        assert_eq!(
            command_environment(&command, name),
            Some(Some(OsString::from("one-use-proof")))
        );
    }

    set_frontend_activation_environment(&mut command, Some("line\nbreak"));
    assert_eq!(
        command_environment(&command, XDG_ACTIVATION_TOKEN_ENVIRONMENT),
        Some(None)
    );
}

#[test]
fn frontend_guardian_restart_backoff_is_bounded() {
    assert_eq!(
        mutator_frontend_restart_delay(1),
        Duration::from_millis(100)
    );
    assert_eq!(
        mutator_frontend_restart_delay(2),
        Duration::from_millis(200)
    );
    assert_eq!(mutator_frontend_restart_delay(7), Duration::from_secs(5));
    assert_eq!(
        mutator_frontend_restart_delay(u32::MAX),
        Duration::from_secs(5)
    );
}

#[test]
fn a_host_owing_a_vm_slot_is_never_asked_to_retire() {
    let settled =
        |holds_a_vm| chat_host_state_is_safe_to_retire("ready", 0, 0, 0, false, holds_a_vm, false);
    assert!(settled(false));
    assert!(
        !settled(true),
        "only this host's own reaping frees the slot, so nothing may retire it first"
    );
}

#[test]
fn chat_host_client_authenticates_pid_before_disclosing_the_nonce() {
    let (_temporary, store) = test_chat_store();
    let socket_name = format!("i-{}.sock", uuid::Uuid::new_v4().simple());
    let socket_path = store.directory.join(&socket_name);
    let listener = UnixListener::bind(&socket_path).unwrap();
    let peer = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(test_budget(Duration::from_secs(2))))
            .unwrap();
        let mut disclosed = Vec::new();
        stream.read_to_end(&mut disclosed).unwrap();
        disclosed
    });
    let mut descriptor = test_host_descriptor(
        TEST_IDENTITY,
        &socket_name,
        std::process::id().saturating_add(1),
    );
    descriptor.host_nonce = "the-private-host-nonce".to_owned();
    let error = chat_host_round_trip(
        &store,
        &descriptor,
        TEST_GUARDIAN_REQUEST_ID.to_owned(),
        ChatHostWireCommand::Stop,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("expected uid"), "{error}");
    assert!(
        peer.join().unwrap().is_empty(),
        "a path-swapped same-UID listener must learn no host nonce"
    );
}

#[test]
fn detached_guardian_retires_only_hosts_with_no_live_work() {
    let mut snapshot = empty_test_snapshot();
    snapshot.status = "ready".to_owned();
    assert!(chat_host_snapshot_is_safe_to_retire(&snapshot));

    snapshot.status = "streaming".to_owned();
    assert!(
        !chat_host_snapshot_is_safe_to_retire(&snapshot),
        "an active provider turn must outlive its detached frontend"
    );
    snapshot.status = "transport_problem:provider connection interrupted".to_owned();
    assert!(
        !chat_host_snapshot_is_safe_to_retire(&snapshot),
        "a recoverable transport problem may still produce more work"
    );
    snapshot.status = "ready".to_owned();
    snapshot.background_tasks = 1;
    assert!(!chat_host_snapshot_is_safe_to_retire(&snapshot));
    snapshot.background_tasks = 0;
    snapshot.live_subordinate_agents = 1;
    assert!(
        !chat_host_snapshot_is_safe_to_retire(&snapshot),
        "a live collaboration thread must keep its provider host attached"
    );
    snapshot.live_subordinate_agents = 0;
    snapshot.durable_pending_messages = 1;
    assert!(!chat_host_snapshot_is_safe_to_retire(&snapshot));

    snapshot.status = "failed:provider response was invalid".to_owned();
    assert!(
        chat_host_snapshot_is_safe_to_retire(&snapshot),
        "a terminal provider failure cannot drain its durable queue and must release ownership"
    );
    snapshot.background_tasks = 1;
    assert!(
        !chat_host_snapshot_is_safe_to_retire(&snapshot),
        "independent background work still outlives a failed foreground turn"
    );
    snapshot.background_tasks = 0;
    snapshot.durable_pending_messages = 0;
    snapshot.build_in_progress = true;
    assert!(
        !chat_host_snapshot_is_safe_to_retire(&snapshot),
        "a brokered build and its descendants must finish before retirement"
    );
    snapshot.build_in_progress = false;
    snapshot.status = "ready".to_owned();
    assert!(chat_host_snapshot_is_safe_to_retire(&snapshot));
    snapshot.provider_parked = true;
    assert!(
        !chat_host_snapshot_is_safe_to_retire(&snapshot),
        "a parked wait, such as one for other chats to land, is resumed only by a running host"
    );
}

#[test]
fn detached_guardian_stops_a_failed_host_even_with_a_durable_queue() {
    let (_temporary, store) = test_chat_store();
    let socket_name = "i-failed-detached-host.sock";
    let (socket_path, server) = spawn_retirement_host_server(&store, socket_name, |snapshot| {
        snapshot.status = "failed:provider response was invalid".to_owned();
        snapshot.durable_pending_messages = 1;
    });
    let mut registry = test_registry(store, TEST_EPOCH);
    registry.guardian_pid = 42;
    registry.hosts.insert(
        TEST_IDENTITY.to_owned(),
        GuardianHostedChild {
            child: None,
            descriptor: test_host_descriptor(TEST_IDENTITY, socket_name, std::process::id()),
        },
    );

    registry.retire_detached_hosts(1);

    let observed = finish_retirement_host_server(&socket_path, server);
    assert!(matches!(
        observed.as_slice(),
        [
            ChatHostWireCommand::Snapshot { .. },
            ChatHostWireCommand::Retire {
                expected_revision: 1
            }
        ]
    ));
}

/// Closing the Mutator window retires settled detached hosts, but a chat controlling a window keeps
/// its host so the person's grant outlives the window.
#[test]
fn detached_guardian_keeps_a_host_whose_chat_controls_a_window() {
    let (_temporary, store) = test_chat_store();
    let chats = [
        (
            "0123456789abcdef0123456789abcd01",
            "i-window-active.sock",
            Some("active"),
        ),
        (
            "0123456789abcdef0123456789abcd02",
            "i-window-paused.sock",
            Some("paused"),
        ),
        (
            "0123456789abcdef0123456789abcd03",
            "i-window-off.sock",
            Some("off"),
        ),
        ("0123456789abcdef0123456789abcd04", "i-no-window.sock", None),
    ];
    let servers = chats
        .iter()
        .map(|&(identity, socket, phase)| {
            spawn_retirement_host_server(&store, socket, move |snapshot| {
                snapshot.identity = identity.to_owned();
                snapshot.status = "ready".to_owned();
                snapshot.window_control =
                    phase.map(|phase| seeddesk_core::window_access::WindowSessionStatus {
                        session: identity.to_owned(),
                        epoch: 3,
                        phase: phase.to_owned(),
                        ..Default::default()
                    });
            })
        })
        .collect::<Vec<_>>();
    let mut registry = test_registry(store.clone(), TEST_EPOCH);
    registry.guardian_pid = 42;
    registry.hosts = chats
        .iter()
        .map(|(identity, socket, _)| {
            (
                (*identity).to_owned(),
                GuardianHostedChild {
                    child: None,
                    descriptor: test_host_descriptor(identity, socket, std::process::id()),
                },
            )
        })
        .collect();

    registry.retire_detached_hosts(chats.len());

    let retired = servers
        .into_iter()
        .map(|(socket, server)| {
            finish_retirement_host_server(&socket, server)
                .iter()
                .any(|command| {
                    matches!(
                        command,
                        ChatHostWireCommand::Retire {
                            expected_revision: 1
                        }
                    )
                })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        retired,
        [false, false, true, true],
        "an active or paused window session keeps its host; none, or one that is off, does not"
    );
}

#[test]
fn conditional_retirement_fences_new_work_and_releases_a_failed_host() {
    let (_temporary, mut host, chat) = test_hosted_mixed_chat(808);
    let store = host.session.ownership.store.clone();
    let identity = host.session.workspace.identity.clone();
    let ipc_name = "i-42-09abcdef.sock";
    let queued = QueuedMessageRecord::Handover {
        item: "handover:durable-retirement-test".to_owned(),
        text: "preserve this exact queued handover".to_owned(),
        model: AgentModel::ClaudeOpus,
        fed: 0,
        dispatch_unknown: ProviderDispatchState::Ready,
    };
    store
        .write_chat_queued(&identity, std::slice::from_ref(&queued))
        .unwrap();

    let agent_identity = AgentIdentity::of_mixed_member(AgentModel::ClaudeOpus, &identity).unwrap();
    let process = AgentProcess::start(Command::new("/bin/cat"), Backend::Claude).unwrap();
    let mut client = test_claude_client(&agent_identity, process);
    client.turn_active = false;
    let mut runner = test_agent_runner(agent_identity, AgentClient::Claude(client));
    runner.pending.push_back(PendingMessage::Handover {
        item: "handover:durable-retirement-test".to_owned(),
        text: "preserve this exact queued handover".to_owned(),
        model: AgentModel::ClaudeOpus,
        fed: 0,
        dispatch_unknown: ProviderDispatchState::Ready,
    });
    host.session.runner = Some(runner);
    let mut runtime = test_chat_host_runtime(host, chat, TEST_EPOCH, TEST_NONCE, ipc_name);
    runtime.core.status = ChatStatus::Failed("provider response was invalid".to_owned());
    let observed = runtime.snapshot(None);
    assert_eq!(observed.durable_pending_messages, 1);
    assert!(chat_host_snapshot_is_safe_to_retire(&observed));

    // A required post-turn observation is a dispatch barrier that keeps Snapshot responsive and the
    // durable item unsent until the exact epoch/turn/build result is adopted before single
    // dispatch.
    runtime.core.status = ChatStatus::Ready;
    let observation_serial = 77;
    let workspace_epoch = runtime.host.session.workspace_observation_epoch;
    runtime.refresh_before_dispatch = true;
    runtime.workspace_observation_pending = Some(HostWorkspaceObservationPending {
        serial: observation_serial,
        workspace_epoch,
        provider_turn_epoch: runtime.provider_turn_epoch(),
        required_before_dispatch: true,
    });
    runtime.tick();
    assert!(runtime.refresh_before_dispatch);
    assert!(runtime
        .host
        .session
        .runner
        .as_ref()
        .is_some_and(|runner| runner.delivery_in_flight.is_none()));
    let observing_snapshot = answer_ipc_command(
        &mut runtime,
        "00000000-2222-4333-8444-555555555555",
        snapshot_command(),
    );
    let Some(ChatHostWirePayload::Snapshot {
        snapshot: observing_snapshot,
    }) = observing_snapshot.payload
    else {
        panic!("the responsive host returns its snapshot");
    };
    assert!(
        observing_snapshot.submission_fenced,
        "the read-only probe must report that a durable submission still waits behind the observation"
    );
    runtime
        .workspace_observation_sender
        .send(WorkspaceObservationResult {
            spend_observation: None,
            serial: observation_serial,
            chat_identity: identity.clone(),
            workspace_path: runtime.host.session.workspace.path.clone(),
            workspace_epoch: Some(workspace_epoch),
            outcome: Ok(WorkspaceObservation::Local {
                assessment: Box::new(runtime.host.session.workspace_assessment.clone()),
                build_input_stamp: runtime.host.session.build_input_stamp.clone(),
                build_readiness: runtime.host.session.build_readiness,
                build_state_revision: runtime.host.session.build_state_revision,
                incoming_merge_forecast: None,
            }),
            settled: true,
            checkout_departures: None,
        })
        .unwrap();
    runtime.tick();
    assert!(!runtime.refresh_before_dispatch);
    assert!(
        !runtime.snapshot(None).submission_fenced,
        "the host reports the durable-submission fence lowered with the adopted observation"
    );
    let first_delivery = runtime
        .host
        .session
        .runner
        .as_ref()
        .and_then(|runner| runner.delivery_in_flight.as_ref())
        .map(|delivery| delivery.id)
        .expect("the durable item dispatches after observation adoption");
    runtime.tick();
    assert_eq!(
        runtime
            .host
            .session
            .runner
            .as_ref()
            .and_then(|runner| runner.delivery_in_flight.as_ref())
            .map(|delivery| delivery.id),
        Some(first_delivery),
        "a later tick must not submit the same durable item again"
    );
    runtime
        .host
        .session
        .set_front_dispatch_state(
            "handover:durable-retirement-test",
            ProviderDispatchState::Ready,
        )
        .unwrap();
    if let Some(runner) = runtime.host.session.runner.as_mut() {
        runner.delivery_in_flight = None;
        runner.client.clear_turn();
    }
    runtime.automatic_sync_requested = false;
    runtime.core.status = ChatStatus::Failed("provider response was invalid".to_owned());

    // A failed transcript fence or in-flight background work leaves Snapshot responsive while
    // rejecting new mutations under that UUID; ordinary Failed status must not retire the
    // durability owner.
    runtime.core.recorder.as_mut().unwrap().fault =
        Some(TranscriptRecorderFault::SyncAfterCompleteWrite);
    assert!(!runtime.core.apply_and_record(TranscriptRecord::System {
        text: "exercise the real hosted transcript freeze".to_owned(),
        at_unix_ms: None,
    }));
    assert!(runtime.core.transcript_durability_problem().is_some());
    runtime.tick();
    assert!(runtime.transcript_durability_frozen);
    assert!(runtime
        .host
        .session
        .runner
        .as_ref()
        .is_some_and(|runner| runner.stream_ended && runner.pending.len() == 1));
    let frozen_snapshot = answer_ipc_command(
        &mut runtime,
        "01010101-2222-4333-8444-555555555555",
        snapshot_command(),
    );
    assert!(frozen_snapshot.ok);
    let frozen_submit = answer_ipc_command(
        &mut runtime,
        "02020202-2222-4333-8444-555555555555",
        ChatHostWireCommand::Submit {
            text: "must not cross the failed transcript fence".to_owned(),
            agent: None,
        },
    );
    assert!(!frozen_submit.ok && frozen_submit.retryable);
    let frozen_revision = runtime.revision;
    let frozen_retire = answer_ipc_command(
        &mut runtime,
        "03030303-2222-4333-8444-555555555555",
        ChatHostWireCommand::Retire {
            expected_revision: frozen_revision,
        },
    );
    assert!(!frozen_retire.ok && frozen_retire.retryable);
    assert_eq!(runtime.host.session.durable_pending_message_count(), 1);
    runtime.transcript_recovery_retry.next_attempt = Some(seeddesk_core::clock::behaviour());
    assert!(runtime.restore_transcript_durability_if_due());
    assert!(!runtime.transcript_durability_frozen);
    assert!(runtime.core.transcript_durability_problem().is_none());

    runtime.automatic_sync_pending = Some(AutomaticProtocolSyncPending {
        serial: 7,
        workspace_epoch: runtime.host.session.workspace_observation_epoch,
        expected_head: runtime.host.session.workspace_assessment.head_oid.clone(),
        base_branch: runtime.host.session.workspace.base_branch.clone(),
    });
    let syncing_submit = answer_ipc_command(
        &mut runtime,
        "04040404-2222-4333-8444-555555555555",
        ChatHostWireCommand::Submit {
            text: "must wait outside the worktree transaction".to_owned(),
            agent: None,
        },
    );
    assert!(!syncing_submit.ok && syncing_submit.retryable);
    assert_eq!(runtime.host.session.durable_pending_message_count(), 1);
    let syncing_stop = answer_ipc_command(
        &mut runtime,
        "05050505-2222-4333-8444-555555555555",
        ChatHostWireCommand::Stop,
    );
    assert!(!syncing_stop.ok && syncing_stop.retryable);
    assert!(runtime.shutdown_requested_at.is_none());
    runtime.automatic_sync_pending = None;

    // Unexpected provider termination is not an implicit Stop. The host
    // keeps the active ownership fence while durable work remains, then
    // replaces only that chat's provider from its recorded queue.
    runtime.host.session.runner.as_mut().unwrap().stream_ended = true;
    assert!(!runtime.ready_to_exit().unwrap());
    assert!(store
        .read_owner_record(&identity)
        .unwrap()
        .is_some_and(|owner| owner.active));
    let executable = write_executable_script(
        &runtime.host.session.workspace.path,
        "recovering-hosted-claude",
        "#!/bin/sh\nwhile IFS= read -r line; do :; done\n",
    );
    set_all_executables(&mut runtime, executable);
    let predecessor_pid = runner_pid(runtime.host.session.runner.as_ref().unwrap());
    assert!(runtime.recover_pending_provider_if_due());
    assert!(store
        .read_owner_record(&identity)
        .unwrap()
        .is_some_and(|owner| owner.active));

    wait_until(
        Duration::from_secs(3),
        || {
            if runtime
                .host
                .session
                .runner
                .as_ref()
                .is_some_and(|runner| runner_pid(runner) == predecessor_pid || runner.stream_ended)
            {
                assert!(runtime.recover_pending_provider_if_due());
                false
            } else {
                true
            }
        },
        "the killed predecessor did not leave before provider recovery",
    );
    assert!(runtime.host.session.runner.as_ref().is_some_and(|runner| {
        !runner.stream_ended
            && runner.identity.model == AgentModel::ClaudeOpus
            && runner.pending.len() == 1
    }));
    assert_eq!(runtime.core.status, ChatStatus::Connecting);

    // A pending liveness probe never blocks the host from answering a
    // Snapshot. Its result applies only to the exact candidate/token it
    // queried, so a late inactive answer cannot release a replacement.
    let candidate = test_candidate(&runtime.host.session.workspace, Some("a".repeat(64)), None);
    let candidate_id = candidate.candidate_id.clone().unwrap();
    let activation_token = candidate.activation_token.clone().unwrap();
    runtime.host.session.candidate = Some(candidate);
    runtime.preview_probe_pending = Some((candidate_id.clone(), activation_token.clone()));
    runtime.next_preview_liveness_check =
        seeddesk_core::clock::behaviour() + Duration::from_secs(60);
    runtime.refresh_preview_liveness();
    let held_snapshot = answer_ipc_command(
        &mut runtime,
        "06060606-2222-4333-8444-555555555555",
        snapshot_command(),
    );
    assert!(held_snapshot.ok);
    // The unanswered probe is still pending after Snapshot returns.
    // This ordering proves Snapshot did not await its result without
    // treating descheduling of this test as a slow host response.
    assert_eq!(
        runtime.preview_probe_pending,
        Some((candidate_id.clone(), activation_token.clone()))
    );
    let replacement_token = "replacement-activation-token".to_owned();
    runtime
        .host
        .session
        .candidate
        .as_mut()
        .unwrap()
        .activation_token = Some(replacement_token.clone());
    runtime
        .preview_probe_sender
        .send(PreviewProbeResult {
            chat_identity: identity.clone(),
            candidate_id,
            activation_token,
            response: Ok(PreviewActivationProbe::Inactive),
        })
        .unwrap();
    runtime.refresh_preview_liveness();
    assert!(runtime.preview_probe_pending.is_none());
    assert!(runtime
        .host
        .session
        .candidate
        .as_ref()
        .is_some_and(|candidate| candidate_claims_active_preview(candidate)
            && candidate.activation_token.as_deref() == Some(&replacement_token)));
    runtime.preview_probe_pending = Some(("a".repeat(64), replacement_token.clone()));
    runtime
        .preview_probe_sender
        .send(PreviewProbeResult {
            chat_identity: identity.clone(),
            candidate_id: "a".repeat(64),
            activation_token: replacement_token,
            response: Ok(PreviewActivationProbe::Inactive),
        })
        .unwrap();
    runtime.refresh_preview_liveness();
    assert!(runtime.preview_probe_pending.is_none());
    assert!(runtime
        .host
        .session
        .candidate
        .as_ref()
        .is_some_and(|candidate| !candidate_claims_active_preview(candidate)));
    if runtime.workspace_observation_pending.is_some() {
        let completed = runtime
            .workspace_observation_receiver
            .recv_timeout(test_budget(Duration::from_secs(3)))
            .expect("snapshot workspace observation completes");
        runtime
            .workspace_observation_sender
            .send(completed)
            .unwrap();
        runtime.poll_workspace_observation_result();
    }
    assert!(runtime.workspace_observation_pending.is_none());

    // A provider transition or authenticated submission accepted after
    // the Snapshot advances the serial host revision before this request.
    runtime.core.status = ChatStatus::Waiting;
    runtime.revision = runtime.revision.wrapping_add(1).max(1);
    let stale = answer_ipc_command(
        &mut runtime,
        TEST_GUARDIAN_REQUEST_ID,
        ChatHostWireCommand::Retire {
            expected_revision: observed.revision,
        },
    );
    assert!(matches!(
        stale.payload,
        Some(ChatHostWirePayload::Command {
            accepted: false,
            ..
        })
    ));
    assert!(runtime.shutdown_requested_at.is_none());
    assert!(runtime.host.session.runner.is_some());
    assert!(store
        .read_owner_record(&identity)
        .unwrap()
        .is_some_and(|owner| owner.active));

    // In a terminal state, conditional Stop composes durable precommit, teardown, and owner release
    // without consuming the queued recovery record.
    // An in-flight read-only Snapshot observation is not a retirement barrier (only post-turn
    // observations are), though final exit waits for it before releasing ownership.
    runtime.core.status = ChatStatus::Failed("provider response was invalid".to_owned());
    runtime.revision = runtime.revision.wrapping_add(1).max(1);
    runtime.workspace_observation_pending = Some(HostWorkspaceObservationPending {
        serial: 99,
        workspace_epoch: runtime.host.session.workspace_observation_epoch,
        provider_turn_epoch: runtime.provider_turn_epoch(),
        required_before_dispatch: false,
    });
    let current_revision = runtime.revision;
    let retired = answer_ipc_command(
        &mut runtime,
        "bbbbbbbb-cccc-4ddd-8eee-ffffffffffff",
        ChatHostWireCommand::Retire {
            expected_revision: current_revision,
        },
    );
    assert!(matches!(
        retired.payload,
        Some(ChatHostWirePayload::Command { accepted: true, .. })
    ));
    assert!(runtime.shutdown_requested_at.is_some());
    assert!(runtime
        .host
        .session
        .runner
        .as_ref()
        .is_some_and(|runner| { runner.stream_ended && runner.termination_started() }));
    assert!(runtime.workspace_observation_pending.is_some());

    let late_private = answer_ipc_command(
        &mut runtime,
        "cccccccc-dddd-4eee-8fff-000000000000",
        ChatHostWireCommand::Instruction {
            text: "must wait for the next host".to_owned(),
        },
    );
    assert!(late_private.retryable);
    assert!(late_private
        .error
        .as_deref()
        .is_some_and(|error| error.contains("shutting down")));

    assert!(runtime.host.session.runner.is_some());

    runtime.workspace_observation_pending = None;
    runtime.shutdown_requested_at =
        Some(seeddesk_core::clock::behaviour() - Duration::from_millis(300));
    wait_until(
        Duration::from_secs(3),
        || runtime.ready_to_exit().unwrap(),
        "host released neither its terminated provider nor its owner fence",
    );
    let owner = store.read_owner_record(&identity).unwrap().unwrap();
    assert!(!owner.active);
    assert!(owner.last_stop.as_ref().is_some_and(|stop| !stop.explicit));
    assert_eq!(store.read_chat_queued(&identity).unwrap(), vec![queued]);

    drop(runtime);
    assert!(
        store
            .claim_chat_ownership(&identity, CrossProcessLockPurpose::ChatOwnershipHost)
            .unwrap()
            .is_some(),
        "durably retired failed host must leave the chat claimable by a fresh host"
    );
}

#[test]
fn chat_host_round_trip_accepts_a_valid_snapshot_larger_than_an_ordinary_response() {
    let (_temporary, store) = test_chat_store();
    let socket_name = "i-large-valid-snapshot.sock";
    let socket_path = store.directory.join(socket_name);
    let listener = UnixListener::bind(&socket_path).unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request: ChatHostWireRequest = read_json_line(&stream);
        let mut response = test_snapshot_response("s".repeat(MAX_CHAT_HOST_FRAME_BYTES + 8 * 1024));
        response.request_id = Some(request.request_id);
        write_chat_host_response(&mut stream, &response).unwrap();
    });
    let response = chat_host_round_trip(
        &store,
        &test_host_descriptor(TEST_IDENTITY, socket_name, std::process::id()),
        TEST_GUARDIAN_REQUEST_ID.to_owned(),
        snapshot_command(),
    )
    .unwrap();
    assert!(matches!(
        response.payload,
        Some(ChatHostWirePayload::Snapshot { snapshot })
            if snapshot.retained_messages[0].text.len() > MAX_CHAT_HOST_FRAME_BYTES
    ));
    server.join().unwrap();
}

#[test]
fn guardian_channel_is_capability_scoped_and_keeps_lifecycle_receipts_past_locates() {
    let (_temporary, store) = test_chat_store();
    let registry = Arc::new(Mutex::new(test_registry(store, TEST_EPOCH)));
    let (mut client, worker) = spawn_guardian_channel(&registry);
    client
        .set_read_timeout(Some(test_budget(Duration::from_secs(2))))
        .unwrap();
    let request = guardian_request(
        TEST_EPOCH,
        TEST_GUARDIAN_REQUEST_ID,
        GuardianHostWireCommand::SpawnExisting {
            identity: TEST_IDENTITY.to_owned(),
            resuming_stored_chat: true,
            provider_deferred: false,
        },
    );
    {
        let mut read_response = |request: &GuardianHostWireRequest| {
            serde_json::to_writer(&mut client, request).unwrap();
            client.write_all(b"\n").unwrap();
            read_json_line::<GuardianHostWireResponse>(&client)
        };
        let first = read_response(&request);
        let mut expired_replay = request.clone();
        expired_replay.deadline_unix_ms = 0;
        let replay = read_response(&expired_replay);
        assert_eq!(replay, first);
        assert!(!first.ok);
        let mut conflict = expired_replay;
        conflict.command = GuardianHostWireCommand::RecoverExisting {
            identity: TEST_IDENTITY.to_owned(),
            previous_socket: "i-42-ABI0VniavN7wEjRWeJq83v.sock".to_owned(),
        };
        let conflict = read_response(&conflict);
        assert!(conflict
            .error
            .as_deref()
            .is_some_and(|error| error.contains("different operation")));

        let mut first_locate = None;
        for index in 0..=MAX_HOST_COMMAND_RECEIPTS {
            let locate = guardian_request(
                &request.guardian_epoch,
                uuid::Uuid::from_u128(index as u128 + 1)
                    .hyphenated()
                    .to_string(),
                GuardianHostWireCommand::Locate {
                    identity: TEST_IDENTITY.to_owned(),
                },
            );
            let response = read_response(&locate);
            assert!(!response.ok);
            first_locate.get_or_insert(locate);
        }
        let mut repeated_locate = first_locate.unwrap();
        repeated_locate.deadline_unix_ms = 0;
        let current = read_response(&repeated_locate);
        assert!(current
            .error
            .as_deref()
            .is_some_and(|error| error.contains("expired")));

        let retained = read_response(&request);
        assert_eq!(retained, first);
    }
    drop(client);
    worker.join().unwrap();
    let registry = registry.lock().unwrap();
    assert_eq!(registry.receipts.len(), 1);
    assert_eq!(registry.receipt_order.len(), 1);
    assert!(registry.hosts.is_empty());
}

#[test]
fn frontend_death_cancels_a_stalled_host_start_before_guardian_restart() {
    let (temporary, store) = test_chat_store();
    let stale_owner = test_host_descriptor(TEST_IDENTITY, "i-41-D-3LqYdlQyEP7cuph2VDIQ.sock", 41);
    store
        .write_owner_host(TEST_IDENTITY, &stale_owner, true)
        .unwrap();
    let pid_path = temporary.path().join("stalled-host.pid");
    let executable = temporary.path().join("stalled-host.sh");
    seeddesk_atomic_file::write(
        &executable,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$$\" > \"{pid}.new\" && mv -- \"{pid}.new\" \"{pid}\"\nexec /bin/sleep 600\n",
            pid = pid_path.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let mut inner = test_registry(store.clone(), TEST_EPOCH);
    inner.executable = executable;
    let registry = Arc::new(Mutex::new(inner));
    let (service_stream, mut frontend_stream) = UnixStream::pair().unwrap();
    let frontend_gone = Arc::new(seeddesk_wait::Flag::new().unwrap());
    let service_registry = Arc::clone(&registry);
    let service_frontend_gone = Arc::clone(&frontend_gone);
    let (done_sender, done) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || {
        serve_guardian_host_channel(service_stream, service_registry, service_frontend_gone);
        let _ = done_sender.send(());
    });
    let request = guardian_request(
        TEST_EPOCH,
        TEST_GUARDIAN_REQUEST_ID,
        GuardianHostWireCommand::SpawnExisting {
            identity: TEST_IDENTITY.to_owned(),
            resuming_stored_chat: true,
            provider_deferred: false,
        },
    );
    serde_json::to_writer(&mut frontend_stream, &request).unwrap();
    frontend_stream.write_all(b"\n").unwrap();

    let child_pid = {
        // The stand-in publishes the pid whole by a rename; a file that
        // does not parse yet is still "not started yet".
        let deadline = test_deadline(Duration::from_secs(5));
        let read = || {
            fs::read_to_string(&pid_path)
                .ok()
                .and_then(|pid| pid.trim().parse::<i32>().ok())
        };
        assert!(
            seeddesk_wait::Changes::of(pid_path.parent().unwrap())
                .unwrap()
                .wait_until(
                    &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                    || read().is_some()
                )
                .unwrap(),
            "stalled test host did not start"
        );
        read().unwrap()
    };
    assert!(foreign_process_runs(child_pid));

    let cancelled_at = seeddesk_test_seal::hang_guard::now();
    frontend_gone.raise();
    drop(frontend_stream);
    if done
        .recv_timeout(test_budget(Duration::from_secs(2)))
        .is_err()
    {
        unsafe {
            libc::kill(-child_pid, libc::SIGKILL);
        }
        let _ = done.recv_timeout(test_budget(Duration::from_secs(2)));
        worker.join().unwrap();
        panic!("dead frontend left guardian startup blocked");
    }
    worker.join().unwrap();

    assert!(
        seeddesk_test_seal::hang_guard::since(cancelled_at) < test_budget(Duration::from_secs(2))
    );
    assert!(!foreign_process_runs(child_pid));
    assert!(registry.lock().unwrap().hosts.is_empty());
    let owner = store.read_owner_record(TEST_IDENTITY).unwrap().unwrap();
    assert_eq!(owner.host, stale_owner);
    assert!(!owner.active);
}

#[test]
fn guardian_channel_supervises_a_host_while_the_frontend_is_idle() {
    let (_temporary, store) = test_chat_store();
    let identity = TEST_IDENTITY.to_owned();
    let ipc = "i-42-idle-supervision.sock".to_owned();
    let ipc_path = store.directory.join(&ipc);
    let ipc_listener = UnixListener::bind(&ipc_path).unwrap();
    drop(ipc_listener);
    assert!(ipc_path.exists());
    let child = spawn_detached_shell("exit 0");
    let host_pid = child.id();
    let descriptor = test_host_descriptor(&identity, &ipc, host_pid);
    store
        .write_owner_host(&identity, &descriptor, true)
        .unwrap();
    let mut inner = test_registry(store, TEST_EPOCH);
    inner.guardian_pid = 42;
    inner.hosts.insert(
        identity.clone(),
        GuardianHostedChild {
            child: Some(child),
            descriptor,
        },
    );
    let registry = Arc::new(Mutex::new(inner));
    let (client, worker) = spawn_guardian_channel(&registry);

    wait_until(
        Duration::from_secs(2),
        || {
            let registry = registry.lock().unwrap();
            !registry.hosts.contains_key(&identity)
                && registry.crashed_hosts.get(&identity) == Some(&ipc)
        },
        "an idle frontend left its crashed chat host unsupervised",
    );
    assert!(!ipc_path.exists());
    drop(client);
    worker.join().unwrap();
}

#[test]
fn guardian_client_discards_a_late_timed_out_response_without_losing_the_next_frame() {
    let (server, client) = test_guardian_client_pair(TEST_EPOCH);
    let server = thread::spawn(move || {
        let mut reader = BufReader::new(server.try_clone().unwrap());
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        let first: GuardianHostWireRequest = serde_json::from_str(&first).unwrap();
        // The client sends the second request only once the first timed
        // out, so reading it is what makes the first answer late.
        let mut second = String::new();
        reader.read_line(&mut second).unwrap();
        let second: GuardianHostWireRequest = serde_json::from_str(&second).unwrap();
        let response = |request: &GuardianHostWireRequest, host_pid| {
            serde_json::to_string(&GuardianHostWireResponse {
                version: GUARDIAN_HOST_PROTOCOL_VERSION,
                request_id: Some(request.request_id.clone()),
                guardian_epoch: TEST_EPOCH.to_owned(),
                ok: true,
                error: None,
                host: Some(test_host_descriptor(
                    TEST_IDENTITY,
                    "i-42-frame-test.sock",
                    host_pid,
                )),
            })
            .unwrap()
        };
        // Coalesce both lines in one write to ensure the persistent BufReader does not drop the
        // second frame.
        let joined = format!("{}\n{}\n", response(&first, 41), response(&second, 42));
        (&server).write_all(joined.as_bytes()).unwrap();
    });
    assert!(client
        .request_with_timeout(
            GuardianHostWireCommand::Locate {
                identity: TEST_IDENTITY.to_owned(),
            },
            Duration::from_millis(25),
        )
        .is_err());
    let descriptor = client
        .request_with_timeout(
            GuardianHostWireCommand::Locate {
                identity: TEST_IDENTITY.to_owned(),
            },
            Duration::from_secs(1),
        )
        .unwrap();
    assert_eq!(descriptor.host_pid, 42);
    server.join().unwrap();
}

#[test]
fn a_busy_guardian_connection_fails_fast_without_writing_another_request() {
    let (mut server, client) = test_guardian_client_pair(TEST_EPOCH);
    server.set_nonblocking(true).unwrap();
    let _held = client.connection.lock().unwrap();
    let started = seeddesk_test_seal::hang_guard::now();
    let error = client
        .request_with_timeout(
            GuardianHostWireCommand::Locate {
                identity: TEST_IDENTITY.to_owned(),
            },
            CHAT_HOST_BOOTSTRAP_TIMEOUT,
        )
        .unwrap_err();
    assert!(error.to_string().contains("in progress"), "{error}");
    assert_eq!(
        GuardianRequestFailure::of(&error),
        Some(GuardianRequestFailure::Busy),
        "a request this window never sent is told apart from a guardian's answer"
    );
    assert!(
        seeddesk_test_seal::hang_guard::since(started) < test_budget(Duration::from_secs(1)),
        "one chat's lifecycle operation blocked another caller"
    );
    let mut byte = [0_u8; 1];
    assert!(matches!(
        server.read(&mut byte),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock
    ));
}

/// Guardian refusals preserve their exact wording and classify as missing-host only when the
/// guardian neither holds nor saw the host exit; this class survives caller error-context wrapping.
#[test]
fn a_guardian_refusal_keeps_its_words_and_is_classed_by_what_it_refuses() {
    for (refusal, expected) in [
        (
            format!("spawn chat host: {CHAT_HOST_CAPACITY_FULL}: this window already owns 256 live chat hosts"),
            GuardianRequestFailure::Capacity,
        ),
        (
            format!("recover chat host: {GUARDIAN_UNOBSERVED_HOST_EXIT}"),
            GuardianRequestFailure::HostMissing,
        ),
        (
            GUARDIAN_NO_LIVE_HOST.to_owned(),
            GuardianRequestFailure::HostMissing,
        ),
        (
            "recover chat host: live host does not match the frontend's durable owner endpoint"
                .to_owned(),
            GuardianRequestFailure::Refused,
        ),
    ] {
        let (server, client) = test_guardian_client_pair(TEST_EPOCH);
        let answer = refusal.clone();
        let guardian = thread::spawn(move || {
            let request: GuardianHostWireRequest = read_json_line(&server);
            let response = serde_json::to_string(&GuardianHostWireResponse {
                version: GUARDIAN_HOST_PROTOCOL_VERSION,
                request_id: Some(request.request_id),
                guardian_epoch: TEST_EPOCH.to_owned(),
                ok: false,
                error: Some(answer),
                host: None,
            })
            .unwrap();
            (&server)
                .write_all(format!("{response}\n").as_bytes())
                .unwrap();
        });
        let error = client
            .recover_existing(TEST_IDENTITY, "i-42-refused.sock")
            .unwrap_err()
            .context("locate the retained chat host first: no live host");
        guardian.join().unwrap();
        assert_eq!(
            format!("{error:#}"),
            format!("locate the retained chat host first: no live host: {refusal}")
        );
        assert_eq!(
            GuardianRequestFailure::of(&error),
            Some(expected),
            "{refusal}"
        );
    }

    let timed_out = anyhow::Error::new(io::Error::from(io::ErrorKind::WouldBlock))
        .context("read guardian-host response");
    assert_eq!(
        GuardianRequestFailure::of(&timed_out),
        Some(GuardianRequestFailure::TimedOut)
    );
    let broken = anyhow::Error::new(io::Error::from(io::ErrorKind::BrokenPipe))
        .context("write guardian-host request");
    assert_eq!(
        GuardianRequestFailure::of(&broken),
        Some(GuardianRequestFailure::Unreachable)
    );
    let garbled = anyhow::Error::new(serde_json::from_str::<u8>("{").unwrap_err())
        .context("decode guardian-host response");
    assert_eq!(
        GuardianRequestFailure::of(&garbled),
        Some(GuardianRequestFailure::Unreachable)
    );
    assert_eq!(
        GuardianRequestFailure::of(&anyhow::anyhow!(
            "guardian-host response belongs to another protocol or guardian epoch"
        )),
        None,
        "an error nothing classed has no class"
    );
}

#[test]
fn expensive_host_lifecycle_operations_do_not_inherit_probe_deadlines() {
    let identity = TEST_IDENTITY.to_owned();
    assert_eq!(
        guardian_host_request_timeout(&GuardianHostWireCommand::SpawnExisting {
            identity: identity.clone(),
            resuming_stored_chat: true,
            provider_deferred: false,
        }),
        CHAT_HOST_BOOTSTRAP_TIMEOUT
    );
    assert_eq!(
        guardian_host_request_timeout(&GuardianHostWireCommand::RecoverExisting {
            identity: identity.clone(),
            previous_socket: "i-42-ABI0VniavN7wEjRWeJq83v.sock".to_owned(),
        }),
        CHAT_HOST_BOOTSTRAP_TIMEOUT
    );
    assert_eq!(
        guardian_host_request_timeout(&GuardianHostWireCommand::Locate { identity }),
        CHAT_CONTROL_IO_TIMEOUT
    );
    assert_eq!(
        chat_host_operation_timeout(&ChatHostWireCommand::Duplicate {
            agent: ChatAgent::Mixed,
            chat_id: 42,
        }),
        CHAT_HOST_DUPLICATE_TIMEOUT
    );
    assert_eq!(
        chat_host_operation_timeout(&snapshot_command()),
        CHAT_CONTROL_IO_TIMEOUT
    );
}

#[test]
fn guardian_host_service_thread_outlives_every_frontend_generation() {
    let (session_sender, sessions) = mpsc::sync_channel(1);
    let (host_pid_sender, host_pid_receiver) = mpsc::sync_channel(1);
    let service = thread::spawn(move || {
        let mut generation = 0_u32;
        guardian_host_service_loop(sessions, move |mut stream, _frontend_gone| {
            generation += 1;
            if generation == 1 {
                let mut command = Command::new("/bin/sleep");
                command
                    .arg("infinity")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .process_group(0);
                unsafe {
                    command.pre_exec(|| {
                        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                            return Err(io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
                let child = command.spawn().unwrap();
                host_pid_sender.send(child.id()).unwrap();
                // The persistent service is the kernel parent while the registry owns the real
                // Child handle separately, so this fixture retains only the PID and reaps it
                // explicitly.
                drop(child);
            }
            let mut byte = [0_u8; 1];
            let _ = stream.read(&mut byte);
        });
    });

    let serve_generation = || {
        let (service_stream, frontend_stream) = UnixStream::pair().unwrap();
        let (completed, completion) = mpsc::sync_channel(1);
        session_sender
            .send(GuardianHostServiceSession {
                stream: service_stream,
                frontend_gone: Arc::new(seeddesk_wait::Flag::new().unwrap()),
                completed,
            })
            .unwrap();
        drop(frontend_stream);
        completion
            .recv_timeout(test_budget(Duration::from_secs(2)))
            .unwrap();
    };

    serve_generation();
    let host_pid = host_pid_receiver
        .recv_timeout(test_budget(Duration::from_secs(2)))
        .unwrap();
    assert!(
        foreign_process_runs(i32::try_from(host_pid).unwrap()),
        "ending one frontend generation killed its isolated host"
    );
    serve_generation();
    assert!(
        foreign_process_runs(i32::try_from(host_pid).unwrap()),
        "serving a replacement frontend replaced or killed the isolated host"
    );

    drop(session_sender);
    service.join().unwrap();
    let deadline = test_deadline(Duration::from_secs(2));
    assert!(
        seeddesk_wait::Process::pin(host_pid)
            .unwrap()
            .is_none_or(|host| host
                .wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
                .unwrap()),
        "guardian service exit did not kill its isolated host"
    );
    let host_pid = i32::try_from(host_pid).unwrap();
    let mut status = 0;
    assert_eq!(
        unsafe { libc::waitpid(host_pid, &mut status, 0) },
        host_pid,
        "wait for guardian-fenced host failed"
    );
    assert!(libc::WIFSIGNALED(status));
    assert_eq!(libc::WTERMSIG(status), libc::SIGKILL);
}

#[test]
fn guardian_reap_kills_descendants_of_a_crashed_chat_host() {
    let (_temporary, store) = test_chat_store();
    let child = spawn_detached_shell("sleep infinity & exit 0");
    let process_group = i32::try_from(child.id()).unwrap();
    let deadline = test_deadline(Duration::from_secs(2));
    assert!(
        crate::gate::await_child_exit_without_reaping(&child, &|| {
            seeddesk_test_seal::hang_guard::remaining(deadline)
        })
        .unwrap(),
        "test host leader did not exit"
    );

    let mut registry = test_registry(store, TEST_EPOCH);
    registry.hosts.insert(
        TEST_IDENTITY.to_owned(),
        GuardianHostedChild {
            child: Some(child),
            descriptor: test_host_descriptor(
                TEST_IDENTITY,
                "i-42-09abcdef.sock",
                u32::try_from(process_group).unwrap(),
            ),
        },
    );
    registry.reap();
    assert!(!registry.hosts.contains_key(TEST_IDENTITY));

    // A zombie still answers signal-zero on the group, so check each member's state instead.
    let deadline = test_deadline(Duration::from_secs(2));
    // Every member still alive is waited for by its own pidfd; a member
    // that ended is gone from the count however slowly it is reaped.
    for member in live_process_group_members(process_group) {
        if let Some(process) = seeddesk_wait::Process::pin(u32::try_from(member).unwrap()).unwrap()
        {
            process
                .wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
                .unwrap();
        }
    }
    let survivors = live_process_group_members(process_group);
    assert!(
        survivors.is_empty(),
        "descendants {survivors:?} survived their chat-host group leader"
    );
}

#[test]
fn guardian_refuses_new_hosts_at_its_live_process_cap() {
    let (_temporary, store) = test_chat_store();
    let mut registry = test_registry(store, TEST_EPOCH);
    for value in 0..crate::DEFAULT_LIVE_CHAT_HOST_LIMIT {
        let identity = format!("{value:032x}");
        registry.hosts.insert(
            identity.clone(),
            GuardianHostedChild {
                child: None,
                descriptor: test_host_descriptor(&identity, "i-1-a.sock", 1),
            },
        );
    }
    let existing = "00000000000000000000000000000000";
    let frontend_gone = seeddesk_wait::Flag::new().unwrap();
    assert!(registry
        .spawn_existing(existing, true, false, &frontend_gone)
        .is_ok());
    let error = registry
        .spawn_existing(
            "ffffffffffffffffffffffffffffffff",
            true,
            false,
            &frontend_gone,
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains(CHAT_HOST_CAPACITY_FULL), "{error}");
    assert_eq!(registry.hosts.len(), crate::DEFAULT_LIVE_CHAT_HOST_LIMIT);
}

#[test]
fn repository_host_slots_bound_independent_guardians_and_recover_on_exit() {
    let (_temporary, store) = test_chat_store();
    let mut slots = (0..crate::DEFAULT_LIVE_CHAT_HOST_LIMIT)
        .map(|_| claim_global_chat_host_slot(&store).unwrap())
        .collect::<Vec<_>>();
    let error = claim_global_chat_host_slot(&store)
        .err()
        .expect("one more independent guardian must be refused")
        .to_string();
    assert!(error.contains(CHAT_HOST_CAPACITY_FULL), "{error}");

    slots.swap_remove(0);
    // Panic with the formatted error instead of a bare assert because exhausted FDs, refused open,
    // and interrupted non-blocking claims all surface as a missing slot.
    if let Err(error) = claim_global_chat_host_slot(&store) {
        panic!("the kernel-released slot must be reusable after host exit: {error:#}");
    }
}

#[test]
fn repository_host_capacity_follows_settings_without_disturbing_existing_hosts() {
    let (_temporary, store) = test_chat_store();
    assert_eq!(
        crate::read_live_chat_host_limit(&store.shared_state_directory).unwrap(),
        256
    );
    let settings = store.shared_state_directory.join("mutator-settings.json");
    let publish = |limit| {
        seeddesk_atomic_file::write(
            &settings,
            format!(r#"{{"schema":1,"read_only_mounts":[],"live_chat_host_limit":{limit}}}"#),
        )
        .unwrap();
    };
    publish(2);
    let first = claim_global_chat_host_slot(&store).unwrap();
    let second = claim_global_chat_host_slot(&store).unwrap();
    let error = claim_global_chat_host_slot(&store)
        .err()
        .expect("capacity is full");
    assert_eq!(
        error.downcast_ref::<crate::ChatStartupRefusalReason>(),
        Some(&crate::ChatStartupRefusalReason::Capacity)
    );
    publish(3);
    let third =
        claim_global_chat_host_slot(&store).expect("raising the limit releases waiting starts");
    assert_eq!(third._index, 2);
    drop(first);
    assert_eq!(claim_global_chat_host_slot(&store).unwrap()._index, 0);
    publish(1);
    assert!(
        claim_global_chat_host_slot(&store).is_err(),
        "lowering the limit counts existing higher-numbered leases"
    );
    drop((second, third));
    assert_eq!(claim_global_chat_host_slot(&store).unwrap()._index, 0);
    for invalid in [0, 4097] {
        publish(invalid);
        assert!(claim_global_chat_host_slot(&store).is_err());
    }
}

/// A slot its host let go of is free at once, even while a child forked
/// meanwhile still holds a copy of every descriptor the host had open.
#[test]
fn a_slot_released_while_a_fork_holds_it_is_free_at_once() {
    let (_temporary, store) = test_chat_store();
    let mut slots = (0..crate::DEFAULT_LIVE_CHAT_HOST_LIMIT)
        .map(|_| claim_global_chat_host_slot(&store).unwrap())
        .collect::<Vec<_>>();
    let _holder = seeddesk_test_seal::descriptors::ForkedDescriptorHolder::fork();
    slots.swap_remove(0);
    if let Err(error) = claim_global_chat_host_slot(&store) {
        panic!("a released slot a fork still holds is not a live host: {error:#}");
    }
}

#[test]
fn prepared_chat_fences_a_pending_publication_before_releasing_its_stage_lock() {
    let (_temporary, creator) = test_chat_store();
    let identity = "17171717171717171717171717171717";
    let staged = creator
        .create_staged_recorder(&test_created_record(identity, 17))
        .unwrap();
    let recorder = creator
        .publish_staged_recorder_observed_and_sync(
            identity,
            staged,
            |_| {},
            |_, _, _| Err(anyhow::anyhow!("injected creator link failure")),
            |_| panic!("an absent final link cannot be fenced"),
        )
        .unwrap();
    assert_eq!(recorder.publication, TranscriptPublication::Pending);
    let ready = recorder.path.clone();
    let peer = independently_reopened_chat_store(&creator);

    finish_prepared_chat_publication_observed(&creator, recorder, || {
        // Exercise the exact interval immediately before the endpoint's
        // publication barrier. A peer janitor must see the creator's
        // inode lock and defer this ready entry instead of consuming it.
        let deadline = test_deadline(Duration::from_secs(3));
        loop {
            let cleanup = peer.cleanup_abandoned_chat_stages().unwrap();
            assert_eq!(cleanup.removed, 0);
            assert!(!peer.log_path(identity).exists());
            if cleanup.deferred_publications > 0 {
                break;
            }
            assert!(
                seeddesk_test_seal::hang_guard::now() < deadline,
                "the peer janitor never reached the locked prepared-chat publication"
            );
        }
        assert!(ready.exists());
    })
    .unwrap();

    assert!(creator.pending_chat_publications.lock().unwrap().is_empty());
    assert!(creator.log_path(identity).exists());
}

#[test]
fn failed_host_start_cleanup_unpublishes_the_exact_endpoint() {
    let (_temporary, store) = test_chat_store();
    let descriptor = test_host_descriptor(
        "0000000000000000000000000000003a",
        "i-42-failed-start.sock",
        42,
    );
    let ipc_path = store.directory.join(&descriptor.ipc_socket_name);
    let ipc_listener = UnixListener::bind(&ipc_path).unwrap();
    drop(ipc_listener);

    remove_dead_chat_host_endpoints(&store, &descriptor).unwrap();

    assert!(!ipc_path.exists());
    // Cleanup is deliberately idempotent: a normal Drop racing with the
    // guardian, or a retry after an uncertain error, must also succeed.
    remove_dead_chat_host_endpoints(&store, &descriptor).unwrap();
}

/// Uses PID 1 because reap_orphan_vm never signals it, exercising dead-guest record cleanup.
fn stored_vm_run_record(root: &Path, identity: &str) -> PathBuf {
    stored_vm_run_record_of_process(root, identity, 1, 0)
}

fn stored_vm_run_record_of_process(
    root: &Path,
    identity: &str,
    qemu_pid: u32,
    qemu_start_ticks: u64,
) -> PathBuf {
    let state_directory = vm_controller::vm_state_directory(root).unwrap();
    let paths = vm_controller::vm_run_paths(&state_directory, identity);
    fs::create_dir_all(&paths.directory).unwrap();
    seeddesk_atomic_file::write(
        &paths.record,
        serde_json::to_vec(&vm_controller::VmRunRecord {
            schema: vm_controller::RUN_RECORD_SCHEMA,
            chat: identity.to_owned(),
            epoch: 1,
            incarnation: 1,
            nonce: "0".repeat(32),
            qemu_pid,
            qemu_start_ticks,
            slot: 0,
            work: paths.directory.clone(),
            started_unix_ms: 0,
            revision_oid: "c0ffee".to_owned(),
            profile: "normal".to_owned(),
        })
        .unwrap(),
    )
    .unwrap();
    paths.record
}

#[test]
fn the_window_never_stands_behind_an_orphan_vm_sweep() {
    let (_temporary, store) = test_chat_store();
    let identity = "0000000000000000000000000000001a";
    seeddesk_atomic_file::write(store.log_path(identity), "").unwrap();
    let record = stored_vm_run_record(&store.shared_state_directory, identity);
    let owner = store
        .claim_chat_ownership(identity, CrossProcessLockPurpose::ChatOwnershipHost)
        .unwrap()
        .expect("the chat's own host owns it");

    // The sweep cannot do any work until its caller has returned and
    // releases it. This proves the handoff without measuring scheduling.
    let (release, pending) = mpsc::sync_channel(1);
    let sweep = start_orphan_vm_sweep_observed(&store, None, move || {
        pending
            .recv_timeout(test_budget(TEST_LOADED_PROCESS_DEADLINE))
            .expect("starting the sweep must return before its work finishes");
    })
    .expect("the sweep starts");
    release.send(()).unwrap();
    // Complete the first sweep while the owner still holds its claim:
    // cleanup skips a busy chat, rather than waiting for it to exit.
    sweep.join().expect("the sweep finished");
    assert!(
        record.is_file(),
        "a chat its own host still runs is not an orphan"
    );

    // The next reconciliation reaps it: the released claim is unlocked,
    // whatever child a fork was holding a copy of it in meanwhile.
    drop(owner);
    start_orphan_vm_sweep(&store, None)
        .expect("the next sweep starts")
        .join()
        .expect("the next sweep finished");
    assert!(
        !record.is_file(),
        "a slot whose chat has no host left was never given back"
    );
}

#[test]
fn archived_and_deleted_vm_recovery_still_requires_process_exclusion() {
    let (_temporary, store) = test_chat_store();
    let deleted = "0000000000000000000000000000001b";
    let archived = "0000000000000000000000000000001c";
    seeddesk_atomic_file::write(store.log_path(archived), "").unwrap();
    store.write_chat_archived(archived, true).unwrap();
    let deleted_record = stored_vm_run_record(&store.shared_state_directory, deleted);
    let archived_record = stored_vm_run_record(&store.shared_state_directory, archived);

    let owner = store
        .claim_chat_ownership(archived, CrossProcessLockPurpose::ChatOwnershipHost)
        .unwrap()
        .unwrap();
    assert_eq!(reap_orphan_vm_runs(&store).unwrap(), 1);
    assert!(!deleted_record.is_file());
    assert!(archived_record.exists());
    drop(owner);
    assert_eq!(
        reap_orphan_vm_runs(&store).unwrap(),
        1,
        "an archived chat whose owner released it was never reaped"
    );
    assert!(!deleted_record.is_file());
    assert!(!archived_record.is_file());
    for identity in [deleted, archived] {
        assert!(
            store.owner_lock_path(identity).exists(),
            "archival never bypasses the actual ownership claim"
        );
    }
}

/// A leftover guest whose chat's storage base another account can change is
/// still ended, but its record and scratch stay below that base until a
/// later sweep finds the base private again.
#[test]
fn an_orphan_vm_below_a_base_others_can_change_is_ended_and_its_files_kept() {
    use std::os::unix::process::ExitStatusExt;
    let (temporary, store) = test_chat_store();
    let common = store.shared_state_directory.parent().unwrap().to_path_buf();
    let base = temporary.path().join("extra-base");
    let storage = base.join(".seeddesk-mutator-worktrees").join("SeedDesk");
    fs::create_dir_all(&storage).unwrap();
    for directory in [&base, &base.join(".seeddesk-mutator-worktrees"), &storage] {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    }
    seeddesk_workflow::worktree_storage::initialize_mutator_worktree_storage_marker(
        &storage, &common,
    )
    .unwrap();
    let identity = "0000000000000000000000000000001d";
    seeddesk_workflow::worktree_storage::artifacts::activate_chat_storage(
        &common,
        &storage.join(format!("chat-29-{identity}")),
        identity,
    )
    .unwrap();
    let root = storage.join(".seeddesk-private");

    let mut child = std::process::Command::new("sleep")
        .arg("infinity")
        .spawn()
        .unwrap();
    let pid = child.id();
    let start_ticks =
        vm_controller::process_start_ticks(pid).expect("the child has a process identity");
    let waiter = thread::spawn(move || child.wait().unwrap());
    let record = stored_vm_run_record_of_process(&root, identity, pid, start_ticks);
    let scratch = record.with_file_name(identity);
    seeddesk_atomic_file::write(scratch.join("overlay"), "guest disk").unwrap();

    fs::set_permissions(&base, fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(reap_orphan_vm_runs(&store).unwrap(), 0);
    let status = waiter.join().unwrap();
    assert_eq!(status.signal(), Some(libc::SIGTERM), "{status:?}");
    assert!(record.is_file());
    assert!(scratch.join("overlay").is_file());

    fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(reap_orphan_vm_runs(&store).unwrap(), 1);
    assert!(fs::symlink_metadata(&record).is_err());
    assert!(fs::symlink_metadata(&scratch).is_err());
}

#[test]
fn maybe_drain_stale_external_sdscheduler_drains_only_when_mismatched_and_idle() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let status_json = |sha: Option<&str>, draining: bool, active: serde_json::Value| {
        let mut obj = serde_json::json!({
            "done": true,
            "protocol_version": 1,
            "draining": draining,
            "active": active,
            "waiting": [],
            "runs": [],
            "machines": []
        });
        if let Some(sha) = sha {
            obj["binary_sha256"] = serde_json::json!(sha);
        }
        obj
    };

    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("sdscheduler.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let drained = Arc::new(AtomicUsize::new(0));
    let drained_srv = Arc::clone(&drained);
    let status_payload = Arc::new(std::sync::Mutex::new(status_json(
        Some("aaaa"),
        false,
        serde_json::json!([]),
    )));
    let payload_srv = Arc::clone(&status_payload);
    let server = thread::spawn(move || {
        for _ in 0..5 {
            let (mut stream, _) = listener.accept().unwrap();
            let req: serde_json::Value = read_json_line(&stream);
            let reply = match req["command"].as_str() {
                Some("status") => payload_srv.lock().unwrap().clone(),
                Some("drain") => {
                    drained_srv.fetch_add(1, Ordering::SeqCst);
                    serde_json::json!({"done": true, "running": 0})
                }
                other => panic!("unexpected command {other:?}"),
            };
            stream.write_all(format!("{reply}\n").as_bytes()).unwrap();
        }
    });

    let timeout = Duration::from_secs(2);
    assert!(!maybe_drain_stale_external_sdscheduler(
        &socket, "aaaa", timeout
    ));
    assert_eq!(drained.load(Ordering::SeqCst), 0);

    *status_payload.lock().unwrap() = status_json(
        Some("old"),
        false,
        serde_json::json!([{"id": 1, "worktree": "/tmp/w"}]),
    );
    assert!(!maybe_drain_stale_external_sdscheduler(
        &socket, "bbbb", timeout
    ));
    assert_eq!(drained.load(Ordering::SeqCst), 0);

    *status_payload.lock().unwrap() = status_json(Some("old"), false, serde_json::json!([]));
    assert!(maybe_drain_stale_external_sdscheduler(
        &socket, "bbbb", timeout
    ));
    assert_eq!(drained.load(Ordering::SeqCst), 1);

    // Older daemon omitting binary_sha256 while idle does not drain (4 requests already used:
    // status, status, status+drain; 1 left).
    *status_payload.lock().unwrap() = status_json(None, true, serde_json::json!([]));
    assert!(!maybe_drain_stale_external_sdscheduler(
        &socket, "bbbb", timeout
    ));
    assert_eq!(drained.load(Ordering::SeqCst), 1);
    server.join().unwrap();
}
