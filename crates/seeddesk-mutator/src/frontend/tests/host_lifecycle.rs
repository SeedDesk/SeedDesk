use super::*;
use crate::frontend::headless::{accepted_host_command, HeadlessMutator, Lane};

const LANE_A: &str = "0000000000000000000000000000000a";
const LANE_B: &str = "0000000000000000000000000000000b";
const TEST_GUARDIAN_EPOCH: &str = "11111111-2222-4333-8444-555555555555";

fn lane_request(identity: &str, command: ChatHostWireCommand) -> FrontendHostOperationRequest {
    test_host_op_request(
        identity,
        test_host_descriptor(identity, "i-lanes.sock", std::process::id()),
        uuid::Uuid::new_v4().hyphenated().to_string(),
        command,
    )
}

fn lane_status_check() -> ChatHostWireCommand {
    ChatHostWireCommand::Snapshot {
        since_revision: None,
        after_transcript_ordinal: None,
        merge_manager_hold: None,
        question_routing: None,
        merge_manager_socket: None,
    }
}

fn lane_press() -> ChatHostWireCommand {
    ChatHostWireCommand::CoordinatorDecision {
        decision: CoordinatorDecisionWire::SwitchOn,
    }
}

fn taken(request: Option<FrontendHostOperationRequest>) -> Option<(String, &'static str)> {
    request.map(|request| (request.identity, request.command.kind()))
}

#[track_caller]
fn notice_message(event: &GateLifecycleEvent) -> ChatMessage {
    match event.transcript_record() {
        TranscriptRecord::Notice { item, text, .. } => ChatMessage {
            item_id: Some(item),
            ..test_message(Speaker::System, text)
        },
        _ => unreachable!(),
    }
}

#[track_caller]
fn write_spend_record(store: &ChatStore, identity: &str, spend: ChatSpend) {
    seeddesk_atomic_file::write(
        store.spend_path(identity),
        serde_json::to_vec(&ChatSpendRecord {
            schema: CHAT_SIDECAR_SCHEMA,
            spend,
        })
        .unwrap(),
    )
    .unwrap();
}

#[track_caller]
fn run_guardian_recovery_fixture(
    store: ChatStore,
    epoch: &str,
    hosts: BTreeMap<String, GuardianHostedChild>,
    identity: &str,
    expected_owner_socket_name: &str,
) -> (
    FrontendGuardianOperationResult,
    Arc<Mutex<GuardianHostRegistry>>,
) {
    let registry = Arc::new(Mutex::new(GuardianHostRegistry {
        executable: PathBuf::from("/bin/false"),
        guardian_pid: 42,
        guardian_epoch: epoch.to_owned(),
        project_root: store.shared_state_directory.clone(),
        store: store.clone(),
        executables: AgentExecutables {
            codex: PathBuf::from("/bin/false"),
            claude: PathBuf::from("/bin/false"),
            gemini: PathBuf::from("/bin/false"),
            pi: PathBuf::from("/bin/false"),
            rediscover: false,
        },
        hosts,
        crashed_hosts: BTreeMap::new(),
        reap_cursor: 0,
        retirement_cursor: 0,
        receipts: BTreeMap::new(),
        receipt_order: VecDeque::new(),
        recovery_ownership: None,
    }));
    let (guardian_stream, frontend_stream) = UnixStream::pair().unwrap();
    let service_registry = Arc::clone(&registry);
    let frontend_gone = Arc::new(seeddesk_wait::Flag::new().unwrap());
    let service_frontend_gone = Arc::clone(&frontend_gone);
    let service = thread::spawn(move || {
        serve_guardian_host_channel(guardian_stream, service_registry, service_frontend_gone)
    });
    let reader = BufReader::new(frontend_stream.try_clone().unwrap());
    let client = Arc::new(GuardianHostClient {
        connection: Mutex::new(GuardianHostConnection {
            writer: frontend_stream,
            reader,
        }),
        guardian_epoch: epoch.to_owned(),
        recovery_identity: None,
        recovery_problem: None,
        guardian_process: None,
    });
    let (request_sender, requests) = mpsc::sync_channel(1);
    let (results, result_receiver) = mpsc::sync_channel(1);
    spawn_frontend_guardian_operation_pump(client, store, requests, results).unwrap();
    request_sender
        .send(FrontendGuardianOperationRequest {
            identity: identity.to_owned(),
            operation: FrontendGuardianOperation::Recover {
                expected_owner_socket_name: expected_owner_socket_name.to_owned(),
            },
            admitted_at: seeddesk_core::clock::measurement(),
        })
        .unwrap();
    let result = result_receiver
        .recv_timeout(fixture_completion_budget())
        .unwrap();
    frontend_gone.raise();
    service.join().unwrap();
    drop(request_sender);
    (result, registry)
}

fn pending_user_message(
    item: impl Into<String>,
    text: impl Into<String>,
    recorded: bool,
    dispatch_unknown: ProviderDispatchState,
    carried: Vec<CarriedNotice>,
) -> PendingMessage {
    PendingMessage::User {
        item: item.into(),
        text: text.into(),
        recorded,
        prompt: None,
        dispatch_unknown,
        carried,
    }
}

#[track_caller]
fn install_claude_cat_runner(
    host: &mut HostedChat,
    chat: &ConversationCore,
    pending: VecDeque<PendingMessage>,
) {
    let identity = host.session.workspace.identity.clone();
    let agent_identity = AgentIdentity::of_chat(chat.agent, &identity)
        .unwrap()
        .unwrap();
    let process = AgentProcess::start(Command::new("/bin/cat"), Backend::Claude).unwrap();
    host.session.runner = Some(AgentRunner {
        egress_proxy: None,
        identity: agent_identity.clone(),
        client: AgentClient::Claude(ClaudeClient {
            account: None,
            process,
            stream: ClaudeStream::default(),
            session_id: agent_identity.claude_session,
            model: agent_identity.model,
            resumed: false,
            ready: true,
            turn_active: false,
            awaiting_command: None,
            lifecycle_correlated: false,
            stop_task_serial: 0,
        }),
        stream_ended: false,
        session_recorded: true,
        session_problem_reported: false,
        pending,
        pending_event: None,
        delivery_in_flight: None,
        turn_epoch: 0,
        last_turn_activity_at: None,
        last_protocol_evidence_at: None,
        latest_status_evidence_at: None,
    });
}

fn frozen_candidate(
    head: String,
    base: String,
    previewed: bool,
    approved: bool,
) -> FrozenCandidate {
    FrozenCandidate {
        repositories: Vec::new(),
        candidate_id: previewed.then(|| "a".repeat(64)),
        revision_oid: head,
        base_oid: base,
        previewed,
        activation_token: previewed.then(|| "550e8400-e29b-41d4-a716-446655440000".to_owned()),
        activation_build_id: previewed.then(|| "b".repeat(40)),
        approved,
        proposal_id: approved.then(|| "proposal-1".to_owned()),
    }
}

fn create_entry(
    store: &ChatStore,
    identity: &str,
    mixed: bool,
    owner: Option<&GuardianHostedChatDescriptor>,
) -> ChatEntry {
    let mut created = test_created_record(identity, 1);
    if mixed {
        let TranscriptRecord::Created { agent, .. } = &mut created else {
            unreachable!()
        };
        *agent = Some(ChatAgent::Mixed);
    }
    store.create_recorder(&created).unwrap();
    if let Some(owner) = owner {
        store.write_owner_host(identity, owner, true).unwrap();
    }
    let (mut entries, unreadable) = restore_stored_chats(store).unwrap();
    assert!(unreadable.is_empty());
    entries.remove(0)
}

#[test]
fn host_operation_lanes_and_nonblocking_pump() {
    // Wedged chat host never blocks frontend operation admission.
    let (_temporary, store) = test_chat_store();
    let socket_name = format!("i-{}.sock", uuid::Uuid::new_v4().simple());
    let listener = UnixListener::bind(store.directory.join(&socket_name)).unwrap();
    let (read, request_read) = mpsc::sync_channel(1);
    let (release, released) = mpsc::sync_channel::<()>(1);
    let peer = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(&stream).read_line(&mut request).unwrap();
        read.send(()).unwrap();
        let _ = released.recv();
        drop(stream);
        request
    });
    let (sender, requests) = host_operation_queue();
    let (results, receiver) = mpsc::sync_channel(MAX_FRONTEND_HOST_OPERATIONS);
    spawn_frontend_host_operation_pump(store.clone(), requests, results).unwrap();
    let request_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".to_owned();
    let command = ChatHostWireCommand::Stop;
    sender
        .try_send(FrontendHostOperationRequest {
            personal_takeover: None,
            window_control_token: None,
            submission_stop_fence: None,
            identity: "0123456789abcdef0123456789abcdef".to_owned(),
            host: GuardianHostedChatDescriptor {
                identity: "0123456789abcdef0123456789abcdef".to_owned(),
                guardian_epoch: TEST_GUARDIAN_EPOCH.to_owned(),
                host_nonce: "0123456789abcdef0123456789abcdef".to_owned(),
                ipc_socket_name: socket_name,
                host_pid: std::process::id(),
            },
            request_id: request_id.clone(),
            command: command.clone(),
            admitted_at: seeddesk_core::clock::measurement(),
        })
        .unwrap();
    request_read
        .recv_timeout(fixture_completion_budget())
        .unwrap();
    assert!(matches!(
        receiver.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    release.send(()).unwrap();
    let result = receiver.recv_timeout(fixture_completion_budget()).unwrap();
    assert_eq!(result.request_id, request_id);
    assert_eq!(
        chat_host_wire_fingerprint(&result.command),
        chat_host_wire_fingerprint(&command)
    );
    assert!(result.response.is_err());
    assert!(!peer.join().unwrap().is_empty());
    drop(sender);

    // Per-chat lane isolation, press priority over status checks, and bounded lane isolation.
    let mut table = LaneTable::default();
    for (identity, command) in [
        (LANE_A, ChatHostWireCommand::Stop),
        (LANE_A, ChatHostWireCommand::StopBackgroundTasks),
        (LANE_B, ChatHostWireCommand::Stop),
    ] {
        table.admit(lane_request(identity, command)).unwrap();
    }
    assert_eq!(taken(table.take(true)), Some((LANE_A.to_owned(), "stop")));
    assert_eq!(taken(table.take(true)), Some((LANE_B.to_owned(), "stop")));
    assert_eq!(taken(table.take(true)), None);
    table.finish(LANE_A);
    assert_eq!(
        taken(table.take(true)),
        Some((LANE_A.to_owned(), "stop_background_tasks"))
    );
    table.finish(LANE_B);
    table.finish(LANE_A);
    assert_eq!(taken(table.take(true)), None);

    table
        .admit(lane_request(LANE_A, lane_status_check()))
        .unwrap();
    assert!(matches!(
        table.admit(lane_request(LANE_A, lane_status_check())),
        Err(TrySendError::Full(_))
    ));
    table.admit(lane_request(LANE_A, lane_press())).unwrap();
    assert_eq!(
        taken(table.take(false)),
        Some((LANE_A.to_owned(), "coordinator_decision"))
    );
    assert_eq!(
        taken(table.take(false)),
        Some((LANE_A.to_owned(), "snapshot"))
    );
    for command in [
        ChatHostWireCommand::StopBackgroundTasks,
        lane_status_check(),
        lane_press(),
    ] {
        table.admit(lane_request(LANE_A, command)).unwrap();
    }
    for kind in ["stop_background_tasks", "coordinator_decision", "snapshot"] {
        assert_eq!(taken(table.take(false)), Some((LANE_A.to_owned(), kind)));
    }
    assert_eq!(taken(table.take(false)), None);

    for _ in 0..MAX_WAITING_HOST_OPERATIONS_PER_CHAT {
        table
            .admit(lane_request(
                LANE_A,
                ChatHostWireCommand::StopBackgroundTasks,
            ))
            .unwrap();
    }
    assert!(matches!(
        table.admit(lane_request(LANE_A, lane_press())),
        Err(TrySendError::Full(_))
    ));
    table.admit(lane_request(LANE_B, lane_press())).unwrap();

    // Slow host exchange journal formatting and safe-journal content-free allowlist.
    assert_eq!(
        slow_host_exchange_line(
            LANE_A,
            "snapshot",
            Duration::from_millis(400),
            Duration::from_millis(599),
            "answered",
        ),
        None
    );
    let line = slow_host_exchange_line(
        LANE_A,
        "coordinator_decision",
        Duration::from_millis(19_000),
        Duration::from_millis(12),
        "answered",
    )
    .unwrap();
    assert_eq!(
        line,
        format!(
            "mutator_host_exchange_slow elapsed_ms=19012 queue_ms=19000 exchange_ms=12 \
             kind=coordinator_decision outcome=answered chat={LANE_A}\n"
        )
    );
    let safe = crate::portals::safe_mutator_journal_message;
    assert_eq!(
        safe(&line),
        Some((
            "mutator_host_exchange_slow elapsed_ms=19012 outcome=answered queue_ms=19000 \
             exchange_ms=12 kind=coordinator_decision"
                .to_owned(),
            6
        ))
    );
    let failed = slow_host_exchange_line(
        LANE_A,
        "snapshot",
        Duration::ZERO,
        Duration::from_secs(20),
        "failed",
    )
    .unwrap();
    assert_eq!(safe(&failed).map(|(_, priority)| priority), Some(3));
    for refused in [
        "mutator_host_exchange_slow elapsed_ms=2 queue_ms=1 exchange_ms=1 kind=private outcome=answered",
        "mutator_host_exchange_slow elapsed_ms=2 queue_ms=1 kind=stop outcome=answered",
        "mutator_host_exchange_slow elapsed_ms=2 queue_ms=1 exchange_ms=1 outcome=answered",
        "mutator_host_exchange_slow elapsed_ms=2 queue_ms=1 exchange_ms=1 kind=stop outcome=lost",
        "mutator_host_exchange_slow elapsed_ms=2 queue_ms=1 queue_ms=1 exchange_ms=1 kind=stop outcome=answered",
        "mutator_agent_ready elapsed_ms=2 kind=stop",
        "mutator_agent_ready elapsed_ms=2 exchange_ms=1",
    ] {
        assert_eq!(safe(refused), None, "{refused}");
    }
    assert_eq!(
        safe(&format!(
            "mutator_chat_startup_completed chat={LANE_A} elapsed_ms=30 queue_ms=12"
        )),
        Some((
            "mutator_chat_startup_completed elapsed_ms=30 queue_ms=12".to_owned(),
            6
        ))
    );
    assert_eq!(
        safe(&format!(
            "mutator_chat_startup_failed chat={LANE_A} elapsed_ms=30"
        )),
        Some(("mutator_chat_startup_failed elapsed_ms=30".to_owned(), 3))
    );

    use crate::frontend::headless::hosted::{describe_retiring_process, summarize_threads};
    assert_eq!(
        describe_retiring_process(
            4242,
            "4242 (bwrap (init)) S 1 4240 4239 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 1 0 77\n",
            "do_wait\n",
        ),
        "pid 4242 (bwrap (init)) state S parent 1 group 4240 session 4239 waiting in do_wait"
    );
    assert_eq!(
        describe_retiring_process(7, "7 (provider) Z 3 7 7 0", "0"),
        "pid 7 (provider) state Z parent 3 group 7 session 7 waiting in nothing"
    );
    assert_eq!(
        describe_retiring_process(9, "", ""),
        "pid 9 (?) state ? parent ? group ? session ? waiting in nothing"
    );
    let mut threads = (10..16)
        .map(|tid| {
            (
                tid,
                "mutator-host-op".to_owned(),
                "S".to_owned(),
                "futex_wait_queue".to_owned(),
            )
        })
        .collect::<Vec<_>>();
    threads.push((
        2,
        "seeddesk-mutato".to_owned(),
        "D".to_owned(),
        "flock_lock_inode_wait".to_owned(),
    ));
    threads.push((
        7,
        "mutator-guardia".to_owned(),
        "R".to_owned(),
        "0".to_owned(),
    ));
    assert_eq!(
        summarize_threads(&threads),
        [
            "1 × mutator-guardia state R waiting in nothing (threads 7)",
            "1 × seeddesk-mutato state D waiting in flock_lock_inode_wait (threads 2)",
            "6 × mutator-host-op state S waiting in futex_wait_queue (threads 10,11,12,13,…)",
        ]
    );
}

#[test]
fn guardian_background_start_and_recovery_pump() {
    // Provider-deferral contract per startup purpose.
    const PURPOSES: &[(FrontendHostStartPurpose, bool)] = &[
        (FrontendHostStartPurpose::Submission, true),
        (FrontendHostStartPurpose::NewChat, false),
        (FrontendHostStartPurpose::DormantBuild, true),
        (FrontendHostStartPurpose::WindowControl, true),
        (FrontendHostStartPurpose::VmControl, true),
        (FrontendHostStartPurpose::CoordinatorDecision, true),
        (FrontendHostStartPurpose::RestartNotice, true),
    ];
    for &(purpose, defers) in PURPOSES {
        assert_eq!(purpose.defers_the_provider(), defers, "{purpose:?}");
    }

    // Slow first chat start never blocks Wayland or later chat admission.
    let (_temporary, store) = test_chat_store();
    let epoch = TEST_GUARDIAN_EPOCH.to_owned();
    let identities = [
        "0123456789abcdef0123456789abcdef",
        "fedcba9876543210fedcba9876543210",
        "00112233445566778899aabbccddeeff",
        "102132435465768798a9bacbdcedfe0f",
        "f0efdecdbcab9a897867564534231201",
    ];
    let descriptors = identities
        .iter()
        .enumerate()
        .map(|(index, identity)| GuardianHostedChatDescriptor {
            identity: (*identity).to_owned(),
            guardian_epoch: epoch.clone(),
            host_nonce: format!("{index:032x}"),
            ipc_socket_name: format!("i-42-background-start-{index}.sock"),
            host_pid: u32::try_from(index + 41).unwrap(),
        })
        .collect::<Vec<_>>();
    for descriptor in &descriptors {
        store
            .write_owner_host(&descriptor.identity, descriptor, true)
            .unwrap();
    }
    let (mut server, client_stream) = UnixStream::pair().unwrap();
    let client = Arc::new(GuardianHostClient {
        connection: Mutex::new(GuardianHostConnection {
            reader: BufReader::new(client_stream.try_clone().unwrap()),
            writer: client_stream,
        }),
        guardian_epoch: epoch.clone(),
        recovery_identity: None,
        recovery_problem: None,
        guardian_process: None,
    });
    let server_descriptors = descriptors.clone();
    let server_epoch = epoch.clone();
    let (first_received, first_is_running) = mpsc::sync_channel(1);
    let (release_first, first_may_finish) = mpsc::sync_channel(1);
    let peer = thread::spawn(move || {
        let mut reader = BufReader::new(server.try_clone().unwrap());
        for (index, descriptor) in server_descriptors.into_iter().enumerate() {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let request: crate::GuardianHostWireRequest = serde_json::from_str(&line).unwrap();
            assert!(matches!(
                request.command,
                crate::GuardianHostWireCommand::SpawnExisting {
                    ref identity,
                    resuming_stored_chat,
                    provider_deferred,
                } if identity == &descriptor.identity
                    && resuming_stored_chat == (index != 3)
                    && provider_deferred == matches!(index, 0 | 1 | 2 | 4)
            ));
            if index == 0 {
                first_received.send(()).unwrap();
                first_may_finish.recv().unwrap();
            }
            serde_json::to_writer(
                &mut server,
                &crate::GuardianHostWireResponse {
                    version: crate::GUARDIAN_HOST_PROTOCOL_VERSION,
                    request_id: Some(request.request_id),
                    guardian_epoch: server_epoch.clone(),
                    ok: true,
                    error: None,
                    host: Some(descriptor),
                },
            )
            .unwrap();
            server.write_all(b"\n").unwrap();
        }
    });
    let (request_sender, requests) = mpsc::sync_channel(MAX_FRONTEND_GUARDIAN_OPERATIONS);
    let (results, result_receiver) = mpsc::sync_channel(MAX_FRONTEND_GUARDIAN_OPERATIONS);
    spawn_frontend_guardian_operation_pump(client, store, requests, results).unwrap();
    let starts = [
        (identities[0], FrontendHostStartPurpose::Submission, true),
        (identities[1], FrontendHostStartPurpose::DormantBuild, false),
        (identities[2], FrontendHostStartPurpose::WindowControl, true),
        (identities[3], FrontendHostStartPurpose::NewChat, true),
        (identities[4], FrontendHostStartPurpose::RestartNotice, true),
    ];
    for (idx, &(identity, purpose, prior_incarnation_inactive)) in starts.iter().enumerate() {
        request_sender
            .try_send(FrontendGuardianOperationRequest {
                identity: identity.to_owned(),
                operation: FrontendGuardianOperation::Start {
                    purpose,
                    prior_incarnation_inactive,
                },
                admitted_at: seeddesk_core::clock::measurement(),
            })
            .unwrap();
        if idx == 0 {
            first_is_running
                .recv_timeout(fixture_completion_budget())
                .unwrap();
        }
    }
    assert!(matches!(
        result_receiver.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    release_first.send(()).unwrap();
    for (expected, purpose, prior_incarnation_inactive) in starts {
        let result = result_receiver
            .recv_timeout(fixture_completion_budget())
            .unwrap();
        assert_eq!(result.identity, expected);
        assert_eq!(
            result.operation,
            FrontendGuardianOperation::Start {
                purpose,
                prior_incarnation_inactive,
            }
        );
        assert_eq!(result.descriptor.unwrap().identity, result.identity);
    }
    peer.join().unwrap();
    drop(request_sender);

    let id = "0123456789abcdef0123456789abcdef".to_owned();
    let host = |ipc: &str, host_pid: u32| GuardianHostedChatDescriptor {
        identity: id.clone(),
        guardian_epoch: epoch.clone(),
        host_nonce: id.clone(),
        ipc_socket_name: ipc.to_owned(),
        host_pid,
    };
    let live = host("i-42-existing-host.sock", 4242);
    let (_tmp, store) = test_chat_store();
    store.write_owner_host(&id, &live, true).unwrap();
    let hosts = BTreeMap::from([(
        id.clone(),
        GuardianHostedChild {
            child: None,
            descriptor: live.clone(),
        },
    )]);
    let (res, registry) =
        run_guardian_recovery_fixture(store, &epoch, hosts, &id, &live.ipc_socket_name);
    assert!(!res.restarted && !res.stale);
    assert_eq!(res.descriptor.unwrap().host_pid, live.host_pid);
    assert_eq!(
        registry
            .lock()
            .unwrap()
            .hosts
            .get(&id)
            .unwrap()
            .descriptor
            .host_pid,
        live.host_pid
    );

    let replacement = host("i-43-record-moved-on.sock", 4343);
    for registered in [replacement.clone(), live.clone()] {
        let (_tmp, store) = test_chat_store();
        store.write_owner_host(&id, &replacement, true).unwrap();
        let hosts = BTreeMap::from([(
            id.clone(),
            GuardianHostedChild {
                child: None,
                descriptor: registered,
            },
        )]);
        let (res, _) =
            run_guardian_recovery_fixture(store, &epoch, hosts, &id, &live.ipc_socket_name);
        assert!(res.stale && res.descriptor.is_err() && !res.restarted);
    }

    for (holds_host, owner_active, expect_stale) in [
        (false, false, true),
        (true, false, true),
        (false, true, false),
    ] {
        let (_tmp, store) = test_chat_store();
        store.write_owner_host(&id, &live, owner_active).unwrap();
        let hosts = if holds_host {
            BTreeMap::from([(
                id.clone(),
                GuardianHostedChild {
                    child: None,
                    descriptor: live.clone(),
                },
            )])
        } else {
            BTreeMap::new()
        };
        let (res, _) =
            run_guardian_recovery_fixture(store, &epoch, hosts, &id, &live.ipc_socket_name);
        assert!(res.descriptor.is_err());
        assert_eq!(res.stale, expect_stale);
    }

    // Bounded owner-scoped recovery candidates exclude inactive, foreign-epoch, and in-flight chats.
    let (_tmp, store) = test_chat_store();
    let other_epoch = "22222222-3333-4444-8555-666666666666";
    for (identity, ep, active) in [
        (
            "00000000000000000000000000000021",
            TEST_GUARDIAN_EPOCH,
            true,
        ),
        (
            "00000000000000000000000000000022",
            TEST_GUARDIAN_EPOCH,
            true,
        ),
        (
            "00000000000000000000000000000023",
            TEST_GUARDIAN_EPOCH,
            false,
        ),
        (
            "00000000000000000000000000000024",
            TEST_GUARDIAN_EPOCH,
            true,
        ),
        ("00000000000000000000000000000025", other_epoch, true),
    ] {
        store
            .create_recorder(&test_created_record(identity, 1))
            .unwrap();
        let mut d = test_host_descriptor(identity, &format!("i-42-{identity}.sock"), 42);
        d.guardian_epoch = ep.to_owned();
        store.write_owner_host(identity, &d, active).unwrap();
    }
    let (entries, unreadable) = restore_stored_chats(&store).unwrap();
    assert!(unreadable.is_empty());
    let first = guardian_recovery_candidates(
        &entries,
        TEST_GUARDIAN_EPOCH,
        &BTreeSet::new(),
        MAX_GUARDIAN_RECOVERIES_PER_LOOP,
    );
    assert_eq!(first.len(), 1);
    let already: BTreeSet<_> = first.iter().cloned().collect();
    let second = guardian_recovery_candidates(&entries, TEST_GUARDIAN_EPOCH, &already, 8);
    assert_eq!(second.len(), 2);
    assert_ne!(first, second);
    assert!(first
        .iter()
        .chain(&second)
        .all(|i| i.ends_with("21") || i.ends_with("22") || i.ends_with("24")));
    let attempted: BTreeSet<_> = first.into_iter().chain(second).collect();
    assert!(guardian_recovery_candidates(&entries, TEST_GUARDIAN_EPOCH, &attempted, 8).is_empty());

    let session = AgentSession {
        schema: CHAT_SIDECAR_SCHEMA,
        backend: RecordedBackend::Codex,
        id: "thread-seeddesk-2".to_owned(),
    };
    let agent = ChatAgent::chosen(AgentModel::CodexSol);
    let wt = Path::new("/worktrees/chat-7");
    assert_eq!(
        resumed_chat_diagnostic_line(true, &id, agent, Some(&session), wt, "mutator/chat-7")
            .unwrap(),
        "mutator_chat_resumed chat=0123456789abcdef0123456789abcdef \
         backend=codex model=codex:gpt-5.6-sol session=thread-seeddesk-2 \
         worktree=/worktrees/chat-7 branch=mutator/chat-7 conversation=resumed\n"
    );
    assert_eq!(
        resumed_chat_diagnostic_line(true, &id, agent, None, wt, "mutator/chat-7").unwrap(),
        "mutator_chat_resumed chat=0123456789abcdef0123456789abcdef \
         backend=codex model=codex:gpt-5.6-sol session=none \
         worktree=/worktrees/chat-7 branch=mutator/chat-7 conversation=started\n"
    );
    assert!(
        resumed_chat_diagnostic_line(false, &id, agent, Some(&session), wt, "mutator/chat-7")
            .is_none()
    );
}

const WAITING_MESSAGE: &str = "The exact first message";

/// Window open on a stopped-host chat holding a just-sent message before any turn acts on it. With
/// `earlier` None it is the chat's opening; with Some it is an ordinary message after prior
/// history.
fn message_to_a_stopped_chat(
    identity: &str,
    earlier: Option<&str>,
) -> (HeadlessMutator, usize, PendingSharedSubmission) {
    let mut window = HeadlessMutator::open_with_guardian_and_providers();
    let index = match earlier {
        Some(earlier) => window.store_started_chat(identity, earlier),
        None => window.store_chat(identity),
    };
    let predecessor = test_host_descriptor(identity, "i-dormant.sock", 1);
    window.mutator.chats[index].shared.host = Some(predecessor);
    window.mutator.chats[index].shared.owner_active = false;
    window.mutator.chats[index].shared.liveness = SharedLiveness::Dormant;
    window.mutator.select_chat(index);
    window.focus();
    window.type_text(WAITING_MESSAGE);
    window.press_key(Keysym::Return, None);
    window.settle_filesystem();
    if earlier.is_none() {
        // The first Enter of a new chat prepares its opening; the second
        // sends it.
        window.press_key(Keysym::Return, None);
        window.settle_filesystem();
    }
    let pending = window.mutator.chats[index]
        .shared
        .pending_submission
        .clone()
        .expect("the message waits to be sent");
    assert_eq!(pending.text, WAITING_MESSAGE);
    assert_eq!(pending.opening.is_none(), earlier.is_some());
    (window, index, pending)
}

/// The window's own turns, as a session runs them while nobody touches the
/// window: each draft checkpoint a turn hands the draft saver is written and
/// its answer left for the next turn, until a turn hands it nothing more.
fn untouched_turns(window: &mut HeadlessMutator) {
    loop {
        window.whole_turn();
        let drafts = window
            .queued()
            .into_iter()
            .find(|queued| queued.lane == Lane::Drafts)
            .expect("the window has a draft lane");
        if drafts.unapplied == 0 {
            return;
        }
        if drafts.kept.is_empty() {
            window.run(Lane::Drafts);
        }
        window.deliver(Lane::Drafts);
    }
}

fn host_requests(window: &mut HeadlessMutator) -> Vec<FrontendHostOperationRequest> {
    std::iter::from_fn(|| window.host_request()).collect()
}

fn ready_snapshot(probe: &FrontendHostOperationRequest) -> ChatHostWireResponse {
    let mut response = test_snapshot_response(String::new());
    response.request_id = Some(probe.request_id.clone());
    let Some(ChatHostWirePayload::Snapshot { snapshot }) = response.payload.as_mut() else {
        unreachable!()
    };
    snapshot.identity = probe.identity.clone();
    snapshot.host_pid = probe.host.host_pid;
    snapshot.status = "ready".to_owned();
    response
}

#[track_caller]
fn assert_nothing_submitted(requests: &[FrontendHostOperationRequest]) {
    assert!(
        !requests
            .iter()
            .any(|request| matches!(request.command, ChatHostWireCommand::Submit { .. })),
        "nothing may be sent to the chat: {:?}",
        requests
            .iter()
            .map(|request| request.command.kind())
            .collect::<Vec<_>>()
    );
}

#[track_caller]
fn assert_returned_to_the_field(window: &HeadlessMutator, index: usize) {
    assert_eq!(
        window.mutator.chats[index].chat.input.text(),
        WAITING_MESSAGE
    );
    assert!(window.mutator.chats[index]
        .shared
        .pending_submission
        .is_none());
}

/// A message to a stopped chat must reach the new host via the window's own turns once its status
/// reply arrives, rather than waiting for the next click or key press.
#[test]
fn a_message_to_a_stopped_chat_reaches_its_new_host_without_further_input() {
    seeddesk_test_seal::seal_test!();
    reaches_its_new_host_without_further_input("00000000000000000000000000002400", None);
    reaches_its_new_host_without_further_input(
        "00000000000000000000000000002405",
        Some("An earlier message"),
    );
}

fn reaches_its_new_host_without_further_input(identity: &str, earlier: Option<&str>) {
    let (mut window, index, pending) = message_to_a_stopped_chat(identity, earlier);
    // The startup goes to the background worker, not to the guardian from
    // the window thread.
    untouched_turns(&mut window);
    let start = window.guardian_request().expect("one worker startup");
    assert_eq!(start.identity, identity);
    assert!(matches!(
        start.operation,
        FrontendGuardianOperation::Start {
            purpose: FrontendHostStartPurpose::Submission,
            prior_incarnation_inactive: true,
            ..
        }
    ));
    untouched_turns(&mut window);
    assert!(window.guardian_request().is_none());
    assert!(window.host_request().is_none());
    assert_eq!(
        window.mutator.chats[index]
            .shared
            .pending_submission
            .as_ref(),
        Some(&pending)
    );
    assert!(!window.guardian_was_asked_directly());

    let replacement = test_host_descriptor(identity, "i-replacement.sock", 2);
    window.queue_guardian_answer(start, replacement.clone());
    untouched_turns(&mut window);
    assert_eq!(
        window.mutator.chats[index].shared.liveness,
        SharedLiveness::Unknown
    );
    let probe = window.host_request().expect("read-only observation");
    assert_eq!(probe.host, replacement);
    assert!(matches!(
        probe.command,
        ChatHostWireCommand::Snapshot { .. }
    ));
    // The message waits for the new host's own account of itself.
    untouched_turns(&mut window);
    assert!(window.host_request().is_none());

    // Nothing else is due that could send it in passing: the host's answer
    // alone has to.
    assert!(!window.mutator.readiness.drafts);
    assert!(!window.mutator.workers.draft_operation_receiver.is_ready());
    let response = ready_snapshot(&probe);
    window.answer_host(probe, response);
    untouched_turns(&mut window);
    let submitted = window
        .host_request()
        .expect("the message goes once the new host has answered");
    assert_eq!(submitted.host, replacement);
    assert_eq!(submitted.request_id, pending.request_id);
    assert!(matches!(
        submitted.command,
        ChatHostWireCommand::Submit { text, .. } if text == pending.text
    ));
    untouched_turns(&mut window);
    assert!(window.host_request().is_none(), "sent exactly once");
}

#[test]
fn stop_while_a_message_waits_for_its_new_host_returns_it_and_sends_nothing() {
    seeddesk_test_seal::seal_test!();
    let identity = "00000000000000000000000000002402";
    let (mut window, index, _) = message_to_a_stopped_chat(identity, Some("An earlier message"));
    untouched_turns(&mut window);
    let start = window.guardian_request().expect("one worker startup");
    let replacement = test_host_descriptor(identity, "i-replacement.sock", 2);
    window.queue_guardian_answer(start, replacement);
    untouched_turns(&mut window);
    let probe = window.host_request().expect("read-only observation");

    window.mutator.stop_active_agent();
    assert_returned_to_the_field(&window, index);
    let response = ready_snapshot(&probe);
    window.answer_host(probe, response);
    untouched_turns(&mut window);
    let requests = host_requests(&mut window);
    assert_nothing_submitted(&requests);
    let stop = requests
        .into_iter()
        .find(|request| matches!(request.command, ChatHostWireCommand::Stop))
        .expect("the Stop goes to the new host");
    let accepted = accepted_host_command(&stop, "stopped");
    window.answer_host(stop, accepted);
    untouched_turns(&mut window);
    assert_nothing_submitted(&host_requests(&mut window));
    assert!(window.guardian_request().is_none());
    assert_returned_to_the_field(&window, index);
}

#[test]
fn stop_while_the_host_starts_returns_the_message_and_sends_nothing() {
    seeddesk_test_seal::seal_test!();
    let identity = "00000000000000000000000000002403";
    let (mut window, index, _) = message_to_a_stopped_chat(identity, Some("An earlier message"));
    untouched_turns(&mut window);
    let start = window.guardian_request().expect("one worker startup");
    assert!(window.mutator.chats[index].shared.host_start_pending);

    window.mutator.stop_active_agent();
    assert_returned_to_the_field(&window, index);
    untouched_turns(&mut window);
    assert_nothing_submitted(&host_requests(&mut window));

    let replacement = test_host_descriptor(identity, "i-replacement.sock", 2);
    window.queue_guardian_answer(start, replacement);
    untouched_turns(&mut window);
    let requests = host_requests(&mut window);
    assert_nothing_submitted(&requests);
    assert!(
        requests
            .iter()
            .any(|request| matches!(request.command, ChatHostWireCommand::Stop)),
        "the started host is stopped"
    );
    for request in requests {
        let response = match request.command {
            ChatHostWireCommand::Snapshot { .. } => ready_snapshot(&request),
            _ => accepted_host_command(&request, "stopped"),
        };
        window.answer_host(request, response);
    }
    untouched_turns(&mut window);
    assert_nothing_submitted(&host_requests(&mut window));
    assert!(window.guardian_request().is_none());
    assert_returned_to_the_field(&window, index);
}

#[test]
fn a_message_sent_after_stop_goes_once_the_stop_settles_without_further_input() {
    seeddesk_test_seal::seal_test!();
    let identity = "00000000000000000000000000002404";
    let (mut window, index, _) = message_to_a_stopped_chat(identity, Some("An earlier message"));
    untouched_turns(&mut window);
    let start = window.guardian_request().expect("one worker startup");
    let replacement = test_host_descriptor(identity, "i-replacement.sock", 2);
    window.queue_guardian_answer(start, replacement);
    untouched_turns(&mut window);
    let probe = window.host_request().expect("read-only observation");
    let response = ready_snapshot(&probe);
    window.answer_host(probe, response);
    window.mutator.stop_active_agent();
    assert_returned_to_the_field(&window, index);
    untouched_turns(&mut window);
    let requests = host_requests(&mut window);
    assert_nothing_submitted(&requests);
    let stop = requests
        .into_iter()
        .find(|request| matches!(request.command, ChatHostWireCommand::Stop))
        .expect("the Stop goes to the new host");

    window.press_key(Keysym::Return, None);
    window.settle_filesystem();
    let later = window.mutator.chats[index]
        .shared
        .pending_submission
        .clone()
        .expect("the message sent after Stop waits");
    assert_eq!(
        later.after_explicit_stop.as_deref(),
        Some(stop.request_id.as_str())
    );
    untouched_turns(&mut window);
    assert_nothing_submitted(&host_requests(&mut window));
    assert!(window.guardian_request().is_none(), "it waits for the Stop");

    let accepted = accepted_host_command(&stop, "stopped");
    window.answer_host(stop, accepted);
    untouched_turns(&mut window);
    let next = window
        .guardian_request()
        .expect("the settled Stop lets the message start the next turn");
    assert!(matches!(
        next.operation,
        FrontendGuardianOperation::Start {
            purpose: FrontendHostStartPurpose::Submission,
            ..
        }
    ));
    assert_eq!(
        window.mutator.chats[index]
            .shared
            .pending_submission
            .as_ref()
            .map(|pending| &pending.request_id),
        Some(&later.request_id)
    );
}

#[test]
fn headless_stale_recovery_backoff() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open_with_guardian_and_providers();
    // Stale guardian recovery retries quietly after manual backoff without polluting UI.
    let stale_id = "00000000000000000000000000002401";
    let stale_idx = window.store_chat(stale_id);
    let host = window.attach_host(stale_idx);
    let shared = &mut window.mutator.chats[stale_idx].shared;
    shared.owner_recorded = true;
    shared.owner_active = true;
    shared.owner_socket = window
        .mutator
        .chat_store
        .directory
        .join(&host.ipc_socket_name);
    window
        .mutator
        .guardian_recovery_queue
        .push_back(stale_id.to_owned());
    window.mutator.recover_guardian_chats();
    let recover = window.guardian_request().expect("initial recovery");
    let messages = window.mutator.chats[stale_idx].chat.messages.clone();
    window.fail_guardian_recovery(recover, true);
    assert_eq!(window.mutator.chats[stale_idx].chat.messages, messages);
    assert_eq!(
        window.mutator.chats[stale_idx].shared.reported_failure,
        None
    );
    assert_eq!(window.mutator.notice, None);
    window.mutator.recover_guardian_chats();
    assert!(window.guardian_request().is_none());
    let retry_at = window.mutator.guardian_recovery_backoff[stale_id].next_attempt;
    window.advance(retry_at.saturating_duration_since(seeddesk_core::clock::behaviour()));
    window.mutator.recover_guardian_chats();
    let retry = window.guardian_request().expect("stale reply retried");
    assert_eq!(retry.identity, stale_id);
    assert!(matches!(
        retry.operation,
        FrontendGuardianOperation::Recover { expected_owner_socket_name }
            if expected_owner_socket_name == host.ipc_socket_name
    ));
    assert_eq!(window.mutator.chats[stale_idx].chat.messages, messages);
}

#[test]
fn gate_wire_snapshots_and_lifecycle_bubbles() {
    let mut response = test_snapshot_response("answer".to_owned());
    let quiet = serde_json::to_value(&response).unwrap();
    for field in [
        "build_elapsed_millis",
        "build_scope",
        "build_attempt_id",
        "build_failures",
        "blocked_try_reason",
        "unreviewed_candidate_action",
        "submission_fenced",
    ] {
        assert_eq!(
            quiet.pointer(&format!("/payload/snapshot/{field}")),
            None,
            "idle snapshot omits {field}"
        );
    }
    fn snap(r: &mut ChatHostWireResponse) -> &mut ChatHostSnapshotWire {
        let Some(ChatHostWirePayload::Snapshot { snapshot }) = r.payload.as_mut() else {
            unreachable!()
        };
        snapshot
    }
    snap(&mut response).submission_fenced = true;
    let fenced = serde_json::to_value(&response).unwrap();
    assert_eq!(
        fenced.pointer("/payload/snapshot/submission_fenced"),
        Some(&serde_json::Value::Bool(true))
    );
    assert_eq!(
        serde_json::from_value::<ChatHostWireResponse>(fenced).unwrap(),
        response
    );

    let s = snap(&mut response);
    s.submission_fenced = false;
    s.build_in_progress = true;
    s.build_elapsed_millis = Some(65_432);
    s.build_authoritative = true;
    s.build_failures = Some(0);
    let running = serde_json::to_value(&response).unwrap();
    assert_eq!(
        running.pointer("/payload/snapshot/build_elapsed_millis"),
        Some(&serde_json::Value::Number(65_432_u64.into()))
    );
    assert_eq!(
        running.pointer("/payload/snapshot/build_authoritative"),
        Some(&serde_json::Value::Bool(true))
    );
    assert_eq!(running.pointer("/payload/snapshot/build_scope"), None);
    assert_eq!(
        running.pointer("/payload/snapshot/build_failures"),
        Some(&serde_json::Value::Number(0_u32.into()))
    );
    assert_eq!(
        serde_json::from_value::<ChatHostWireResponse>(running.clone()).unwrap(),
        response
    );

    // The running build names its attempt, whose record in SDScheduler every
    // figure of its progress is read from.
    snap(&mut response).build_attempt_id = Some("a".repeat(32));
    let named = serde_json::to_value(&response).unwrap();
    assert_eq!(
        named.pointer("/payload/snapshot/build_attempt_id"),
        Some(&serde_json::Value::String("a".repeat(32)))
    );
    assert_eq!(
        serde_json::from_value::<ChatHostWireResponse>(named).unwrap(),
        response
    );

    // Legacy route-named host snapshots still deserialize cleanly.
    for route in [
        serde_json::json!({"route": "full"}),
        serde_json::json!({"route": "mutator"}),
        serde_json::json!({"route": "apps", "application_ids": ["notepad"]}),
        serde_json::json!({"route": "desktop", "application_ids": ["notepad"]}),
        serde_json::json!({"route": "desktop_mutator", "application_ids": ["notepad"]}),
        serde_json::json!({"route": "mutator_apps", "application_ids": ["notepad"]}),
    ] {
        let mut older = running.clone();
        let fields = older["payload"]["snapshot"].as_object_mut().unwrap();
        fields.remove("build_authoritative");
        fields.insert("build_scope".to_owned(), route.clone());
        let Some(ChatHostWirePayload::Snapshot { snapshot: read }) =
            serde_json::from_value::<ChatHostWireResponse>(older)
                .unwrap()
                .payload
        else {
            unreachable!()
        };
        assert!(
            read.build_scope.is_some() && !read.build_authoritative,
            "{route}"
        );
    }

    let s = snap(&mut response);
    s.build_in_progress = false;
    s.build_elapsed_millis = None;
    s.build_authoritative = false;
    s.build_failures = None;
    s.build_attempt_id = None;
    s.blocked_try_reason = Some("The exact reason Try cannot act.".to_owned());
    let blocked = serde_json::to_value(&response).unwrap();
    assert_eq!(
        serde_json::from_value::<ChatHostWireResponse>(blocked).unwrap(),
        response
    );

    let attempt_id = "0123456789abcdef0123456789abcdef".to_owned();
    let finished =
        |succeeded: bool,
         jobs: Option<GateJobCounts>,
         advisories: Vec<AppArtifactSizeAdvisory>,
         app_work: Vec<crate::AppWorktreeWork>| GateLifecycleEvent::Finished {
            attempt_id: attempt_id.clone(),
            elapsed: Duration::from_secs(3_723),
            succeeded,
            host_unusable: false,
            app_size_advisories: advisories,
            jobs,
            app_work,
        };
    assert!(finished(true, None, Vec::new(), Vec::new())
        .text()
        .contains("1h 02m 03s"));
    let counted = finished(
        true,
        Some(GateJobCounts {
            pending: 0,
            running: 0,
            passed: 12,
            proven: 30,
            failed: 0,
        }),
        Vec::new(),
        Vec::new(),
    )
    .text();
    assert!(counted.contains("12 of 12") && counted.contains("30"));
    let failed_jobs = finished(
        false,
        Some(GateJobCounts {
            pending: 6,
            running: 1,
            passed: 4,
            proven: 0,
            failed: 1,
        }),
        Vec::new(),
        Vec::new(),
    )
    .text();
    assert!(
        failed_jobs.contains("4 of 12")
            && failed_jobs.contains("1 failed")
            && failed_jobs.contains("7 did not finish")
    );
    let all_proven = finished(
        true,
        Some(GateJobCounts {
            proven: 1,
            ..GateJobCounts::default()
        }),
        Vec::new(),
        Vec::new(),
    )
    .text();
    assert!(all_proven.contains("No job needed to run") && all_proven.contains("1 job"));
    assert!(GateLifecycleEvent::Started {
        attempt_id: attempt_id.clone(),
    }
    .text()
    .contains("started"));

    let ordinary = ChatMessage {
        speaker: Speaker::System,
        text: "ordinary notice".to_owned(),
        item_id: Some(format!(
            "{AUTHORITATIVE_GATE_NOTICE_PREFIX}not-a-real-attempt:started"
        )),
        model: None,
        at_unix_ms: None,
    };
    assert_eq!(gate_bubble_kind(&ordinary), None);

    let warned = notice_message(&finished(
        true,
        None,
        vec![
            AppArtifactSizeAdvisory::new("film-cutter", 78 * 1024 * 1024).unwrap(),
            AppArtifactSizeAdvisory::new("world-map", 65 * 1024 * 1024).unwrap(),
        ],
        Vec::new(),
    ));
    assert_eq!(
        gate_bubble_kind(&warned),
        Some(GateBubbleKind::SucceededWithWarnings)
    );
    assert!(warned.text.contains("`film-cutter` is 78 MiB"));
    assert!(warned.text.contains("`world-map` is 65 MiB"));
    assert_eq!(
        GateBubbleKind::SucceededWithWarnings.palette(),
        (gate_warning_bubble_color(), gate_warning_accent_color())
    );

    let tail = format!(
        "{}usage: scheduler_command.py run [-h] --label ...\n\
         scheduler_command.py run: error: argument --label: invalid choice: 'preview-build'\n\n",
        "earlier line\n".repeat(20)
    );
    let preview_err = notice_message(&GateLifecycleEvent::PreviewBuildFailed {
        attempt_id: attempt_id.clone(),
        output_tail: tail,
        output_log: Some(PathBuf::from(
            "/worktree/.artifacts/diagnostic-output/0123456789abcdef0123456789abcdef.log",
        )),
    });
    assert_eq!(
        gate_bubble_kind(&preview_err),
        Some(GateBubbleKind::PreviewBuildFailed)
    );
    assert_eq!(
        GateBubbleKind::PreviewBuildFailed.palette(),
        GateBubbleKind::Failed.palette()
    );
    assert_eq!(
        TranscriptMarkKind::of(&preview_err).unwrap().card_heading(),
        "Preview build failed"
    );
    assert!(preview_err.text.contains("invalid choice: 'preview-build'"));
    assert_eq!(preview_err.text.matches("earlier line").count(), 6);
    assert!(preview_err
        .text
        .contains("`/worktree/.artifacts/diagnostic-output/0123456789abcdef0123456789abcdef.log`"));
    let lookalike = ChatMessage {
        item_id: Some(format!(
            "{AUTHORITATIVE_GATE_NOTICE_PREFIX}not-a-real-attempt:preview-build-failed"
        )),
        ..preview_err
    };
    assert_eq!(gate_bubble_kind(&lookalike), None);

    let work = |repository: &str, commits| crate::AppWorktreeWork {
        manual_integration_reasons: Vec::new(),
        repository: repository.to_owned(),
        commits,
        uncommitted: false,
        head_oid: Some("a".repeat(40)),
        base_oid: Some("b".repeat(40)),
        changed_paths: vec!["app/src/main.rs".to_owned()],
        path: PathBuf::from(format!("/workspace/{repository}")),
        clone: PathBuf::from(format!("/clones/{repository}")),
        base_branch: "main".to_owned(),
    };
    let covered = notice_message(&finished(
        true,
        None,
        Vec::new(),
        vec![work("our-apps", 2), work("tools", 0)],
    ));
    assert_eq!(gate_bubble_kind(&covered), Some(GateBubbleKind::Succeeded));
    assert!(covered.text.contains("our-apps (2 commits)"));
    assert!(!covered.text.contains("tools") && !covered.text.contains("Not merged"));
    let failed_work = notice_message(&finished(
        false,
        None,
        Vec::new(),
        vec![work("our-apps", 1)],
    ));
    assert_eq!(gate_bubble_kind(&failed_work), Some(GateBubbleKind::Failed));
    assert!(!failed_work.text.contains("Not merged"));
}

#[test]
fn candidate_actions_advisories_and_merge_manager_holds() {
    let (_temporary, host, chat) = test_hosted_single_chat(843);
    let mut runtime = test_chat_host_runtime(
        host,
        chat,
        TEST_GUARDIAN_EPOCH,
        "0123456789abcdef0123456789abcdef",
        "i-53-09abcdef.sock",
    );
    runtime.core.status = ChatStatus::Ready;
    let running = DesktopProtocolCompatibility::current();
    let incompatible = HotReloadEligibility::PreviewIncompatible {
        candidate: DesktopProtocolCompatibility {
            contract_key: Some(seeddesk_desktop_contract::current()),
            api_version: running.api_version.wrapping_add(1),
            state_schema: running.state_schema,
        },
        running,
    };
    let head = runtime.host.session.workspace_assessment.head_oid.clone();
    let base = runtime
        .host
        .session
        .workspace_assessment
        .proposal_base_oid
        .clone();
    assert!(!head.is_empty());

    // 1. Preview-incompatible revision: Shift override offered only when gated, not during sync or after merge.
    runtime.host.session.workspace_assessment.dirty = false;
    runtime.host.session.workspace_assessment.eligibility = incompatible.clone();
    runtime.host.session.build_readiness = BuildReadiness::Required;
    let unbuilt = runtime.snapshot(None);
    assert_eq!(unbuilt.candidate_action, None);
    assert_eq!(unbuilt.unreviewed_candidate_action, None);
    assert!(unbuilt
        .blocked_try_reason
        .as_deref()
        .is_some_and(|r| !r.contains("Hold Shift")));

    runtime.host.session.build_readiness = BuildReadiness::Ready;
    let offered = runtime.snapshot(None);
    assert_eq!(offered.candidate_action, None);
    assert_eq!(
        offered.unreviewed_candidate_action,
        Some(CandidateAction::MergeUnreviewed)
    );
    let reason = offered.blocked_try_reason.unwrap();
    assert!(reason.contains("Hold Shift") && reason.contains("Merge untested"));

    runtime.automatic_sync_pending = Some(AutomaticProtocolSyncPending {
        serial: 1,
        workspace_epoch: runtime.host.session.workspace_observation_epoch,
        expected_head: head.clone(),
        base_branch: runtime.host.session.workspace.base_branch.clone(),
    });
    let updating = runtime.snapshot(None);
    assert_eq!(updating.candidate_action, None);
    assert_eq!(updating.unreviewed_candidate_action, None);
    assert!(updating
        .blocked_try_reason
        .as_deref()
        .is_some_and(|r| !r.contains("Hold Shift")));
    runtime.automatic_sync_pending = None;

    // 2. Automatic protocol sync respects merge-manager holds and local approvals.
    let probe = |req_id: &str, hold| {
        test_chat_host_wire_request(
            req_id,
            TEST_GUARDIAN_EPOCH,
            "0123456789abcdef0123456789abcdef",
            ChatHostWireCommand::Snapshot {
                since_revision: None,
                after_transcript_ordinal: None,
                merge_manager_hold: hold,
                question_routing: None,
                merge_manager_socket: None,
            },
        )
    };
    assert!(
        runtime
            .answer_ipc(&probe("30303030-2222-4333-8444-555555555555", None))
            .ok
    );
    assert!(!runtime.automatic_sync_requested && runtime.merge_accepted_revision.is_none());
    assert!(
        runtime
            .answer_ipc(&probe(
                "31313131-2222-4333-8444-555555555555",
                Some(MergeManagerHold {
                    accepted_revision: Some(head.clone()),
                    merge_indicator: Some(ChatMergeIndicator::Queued),
                    waited_chats: Vec::new(),
                }),
            ))
            .ok
    );
    assert!(runtime.automatic_sync_requested);
    assert_eq!(
        runtime.merge_accepted_revision.as_deref(),
        Some(head.as_str())
    );
    assert!(runtime.revision_left_this_chat());
    assert!(!runtime.schedule_automatic_protocol_sync_if_needed());
    assert!(runtime.automatic_sync_pending.is_none());
    assert_eq!(
        workspace_status_text(&runtime.host.session, None, true),
        "queued with the merge manager"
    );
    let left = runtime.snapshot(None);
    assert_eq!(left.unreviewed_candidate_action, None);
    assert!(left.blocked_try_reason.is_none());

    assert!(
        runtime
            .answer_ipc(&probe(
                "32323232-2222-4333-8444-555555555555",
                Some(MergeManagerHold {
                    accepted_revision: None,
                    merge_indicator: None,
                    waited_chats: Vec::new(),
                }),
            ))
            .ok
    );
    assert!(runtime.merge_accepted_revision.is_none() && !runtime.revision_left_this_chat());
    runtime.merge_accepted_revision = Some("f".repeat(40));
    assert!(!runtime.revision_left_this_chat());
    runtime.merge_accepted_revision = None;

    runtime.host.session.candidate =
        Some(frozen_candidate(head.clone(), base.clone(), false, true));
    assert!(runtime.revision_left_this_chat());
    assert!(!runtime.schedule_automatic_protocol_sync_if_needed());
    runtime.host.session.candidate = None;
    assert!(runtime.schedule_automatic_protocol_sync_if_needed());
    assert!(runtime.automatic_sync_pending.is_some());
    runtime.automatic_sync_pending = None;
    runtime.automatic_sync_requested = false;

    // 3. HotReloadable offers Try + MergeUnreviewed, Approve drops override, manager hold hides both.
    runtime.host.session.workspace_assessment.eligibility = HotReloadEligibility::HotReloadable;
    runtime.host.session.build_readiness = BuildReadiness::Required;
    assert_eq!(runtime.snapshot(None).candidate_action, None);
    assert_eq!(runtime.snapshot(None).unreviewed_candidate_action, None);
    runtime.host.session.build_readiness = BuildReadiness::Ready;
    let try_offer = runtime.snapshot(None);
    assert_eq!(try_offer.candidate_action, Some(CandidateAction::Try));
    assert_eq!(
        try_offer.unreviewed_candidate_action,
        Some(CandidateAction::MergeUnreviewed)
    );
    runtime.host.session.candidate = Some(frozen_candidate(head.clone(), base, true, false));
    let previewing = runtime.snapshot(None);
    assert_eq!(previewing.candidate_action, Some(CandidateAction::Approve));
    assert_eq!(previewing.unreviewed_candidate_action, None);
    runtime.merge_accepted_revision = Some(head);
    let held = runtime.snapshot(None);
    assert_eq!(held.candidate_action, None);
    assert_eq!(held.unreviewed_candidate_action, None);
    assert!(held.blocked_try_reason.is_none());
    assert_eq!(runtime.candidate_action(CandidateRequest::Ordinary), None);
    runtime.merge_accepted_revision = Some("f".repeat(40));
    assert_eq!(
        runtime.snapshot(None).candidate_action,
        Some(CandidateAction::Approve)
    );
    runtime.merge_accepted_revision = None;
    runtime.host.session.candidate = None;

    let (_tmp, store) = test_chat_store();
    let id = "000000000000000000000000000000a7";
    let mut entry = create_entry(&store, id, false, None);
    entry.chat.status = ChatStatus::Ready;
    entry.shared.unreviewed_candidate_action = Some(CandidateAction::MergeUnreviewed);
    entry.shared.blocked_try_reason = Some(format!("Candidate: {UNREVIEWED_MERGE_HINT}"));
    assert_eq!(entry.header_candidate_action(None, true), None);
    entry.shared.host = Some(test_host_descriptor(id, "i-1-unreviewed.sock", 4242));
    assert_eq!(entry.header_candidate_action(None, false), None);
    assert!(entry.header_blocked_try_reason(None, false).is_some());
    assert_eq!(
        entry.header_candidate_action(None, true),
        Some(CandidateAction::MergeUnreviewed)
    );
    assert_eq!(entry.header_blocked_try_reason(None, true), None);
    assert!(entry.header_candidate_control_is_visible(None));
    entry.shared.unreviewed_candidate_action = None;
    assert_eq!(entry.header_candidate_action(None, true), None);
    assert!(entry.header_blocked_try_reason(None, true).is_some());
    entry.shared.blocked_try_reason = None;
    entry.shared.candidate_action = Some(CandidateAction::Try);
    entry.shared.unreviewed_candidate_action = Some(CandidateAction::MergeUnreviewed);
    assert_eq!(
        entry.header_candidate_action(None, false),
        Some(CandidateAction::Try)
    );
    assert_eq!(
        entry.header_candidate_action(None, true),
        Some(CandidateAction::MergeUnreviewed)
    );
    entry.shared.candidate_action = Some(CandidateAction::Approve);
    assert_eq!(
        entry.header_candidate_action(None, true),
        Some(CandidateAction::Approve)
    );

    // 5. Real commit: deferred Build preview sends no size warning; exact receipt projects advisory; dirty edit clears it.
    let changed = runtime
        .host
        .session
        .workspace
        .path
        .join("crates/seeddesk-desktop/src/main.rs");
    seeddesk_atomic_file::write(&changed, "fn main() {}\n// candidate\n").unwrap();
    run_git(
        &runtime.host.session.workspace.path,
        &["add", "crates/seeddesk-desktop/src/main.rs"],
    );
    run_git(
        &runtime.host.session.workspace.path,
        &["commit", "-q", "-m", "candidate"],
    );
    let assessment = runtime.host.session.workspace.inspect().unwrap();
    let scope = chat_preview_scope(&runtime.host.session.workspace)
        .unwrap()
        .gate_selection()
        .unwrap()
        .into_gate_scope()
        .unwrap();
    runtime.host.session.workspace_assessment = assessment.clone();
    runtime.host.session.build_readiness = BuildReadiness::Ready;
    let set_receipt = |runtime: &mut ChatHostRuntime, receipt: BuildReceipt| {
        let mut state = runtime
            .host
            .session
            .build_broker
            .build_state
            .lock()
            .unwrap();
        state.attestation = Some(receipt);
        state.revision = state.revision.wrapping_add(1);
    };
    set_receipt(
        &mut runtime,
        BuildReceipt::gated(&assessment.head_oid, scope.clone()).with_runtime_deferred(),
    );
    let deferred = runtime.snapshot(None);
    assert_eq!(deferred.candidate_action, Some(CandidateAction::Try));
    assert!(deferred.preview_build_required && deferred.blocked_try_reason.is_none());

    set_receipt(
        &mut runtime,
        BuildReceipt::gated(&assessment.head_oid, scope).with_app_size_advisories(vec![
            AppArtifactSizeAdvisory::new("film-cutter", 78 * 1024 * 1024).unwrap(),
        ]),
    );
    let advised = runtime.snapshot(None);
    assert_eq!(advised.candidate_action, Some(CandidateAction::Try));
    let detail = advised.blocked_try_reason.expect("advisory detail");
    assert!(detail.contains("film-cutter is 78 MiB"));

    seeddesk_atomic_file::write(&changed, "fn main() { println!(\"newer\"); }\n").unwrap();
    runtime.host.session.workspace_assessment = runtime.host.session.workspace.inspect().unwrap();
    runtime.host.session.build_readiness = BuildReadiness::Required;
    let newer = runtime.snapshot(None);
    assert_eq!(newer.candidate_action, None);
    assert!(newer
        .blocked_try_reason
        .as_deref()
        .is_none_or(|r| !r.contains("film-cutter")));
}

#[test]
fn sidecar_consent_transactions_and_outcome_delivery() {
    let (temporary, host, chat) = test_hosted_single_chat(825);
    let repository = temporary.path().join(TEST_REPOSITORY_NAME);
    let mut runtime = test_chat_host_runtime(
        host,
        chat,
        TEST_GUARDIAN_EPOCH,
        "0123456789abcdef0123456789abcdea",
        "i-47-09abcdea.sock",
    );
    let assert_private_file = |path: &Path| {
        let meta = fs::symlink_metadata(path).unwrap();
        assert!(meta.is_file() && !meta.file_type().is_symlink());
        assert_eq!(meta.uid(), unsafe { libc::geteuid() });
        assert_eq!(meta.permissions().mode() & 0o077, 0);
    };

    let prep_id = "3e9f2c66-2f3e-4c4d-8e5f-607182930415";
    let (reply, _answer) = mpsc::sync_channel(1);
    let durable = install_test_prepared_chat_request(
        &mut runtime,
        prep_id,
        ChatAgent::chosen(AgentModel::CodexSol),
        "The full opening survives every frontend and host replacement.",
        true,
        None,
        reply,
    );
    let source = durable.source_chat.clone();
    let store = runtime.host.session.ownership.store.clone();
    assert_private_file(&store.prepare_chat_path(&source));
    store.clear_agent_session(&source).unwrap();
    store
        .restore_prepared_chat_source_session(&durable)
        .unwrap();
    assert_eq!(
        store.read_agent_session(&source).unwrap(),
        Some(durable.source_session.clone())
    );
    let loaded = open_chat_log(&store.log_path(&source)).unwrap().unwrap();
    let entry = shared_entry_from_log(&store, loaded);
    assert_eq!(
        entry
            .shared
            .pending_prepared_chat
            .as_ref()
            .map(|c| c.request_id.as_str()),
        Some(prep_id)
    );
    runtime.pending_prepared_chat = None;
    drop(entry);
    let recovered = ChatStore::open(&repository)
        .unwrap()
        .read_prepared_chat_request(&source)
        .unwrap()
        .expect("recovered prepare-chat transaction");
    assert_eq!(recovered, durable);
    runtime.pending_prepared_chat = Some(PendingPreparedChatConsent {
        durable: recovered,
        reply: None,
        delivered: Arc::new(AtomicBool::new(false)),
        live_outcome_sent_at: None,
    });
    assert_eq!(
        runtime
            .snapshot(None)
            .pending_prepared_chat
            .as_ref()
            .map(|c| c.request_id.as_str()),
        Some(prep_id)
    );

    let diag_id = "af408db3-4c81-4b58-9f3e-708192a3b4c5";
    let (reply, _answer) = mpsc::sync_channel(1);
    let diag = install_test_diagnostic_request(
        &mut runtime,
        diag_id,
        "recover the exact failed launch evidence",
        "private frozen journal evidence\n",
        true,
        None,
        reply,
    );
    assert_private_file(&store.diagnostic_path(&source));
    store.clear_agent_session(&source).unwrap();
    store.restore_diagnostic_source_session(&diag).unwrap();
    assert_eq!(
        store.read_agent_session(&source).unwrap(),
        Some(diag.source_session.clone())
    );
    let loaded = open_chat_log(&store.log_path(&source)).unwrap().unwrap();
    let mut entry = shared_entry_from_log(&store, loaded);
    assert_eq!(
        entry
            .shared
            .pending_diagnostic
            .as_ref()
            .map(|c| (c.request_id.as_str(), c.requester_paused)),
        Some((diag_id, true))
    );
    assert!(retire_frontend_private_host(&mut entry.shared));
    assert_eq!(
        entry
            .shared
            .pending_diagnostic
            .as_ref()
            .map(|c| c.request_id.as_str()),
        Some(diag_id)
    );
    runtime.pending_diagnostic = None;
    drop(entry);
    let recovered = ChatStore::open(&repository)
        .unwrap()
        .read_diagnostic_request(&source)
        .unwrap()
        .expect("recovered diagnostic transaction");
    assert_eq!(recovered, diag);
    runtime.pending_diagnostic = Some(PendingDiagnosticConsent {
        wire: recovered.consent.clone(),
        snapshot: Arc::new(recovered.snapshot.clone()),
        reply: None,
        user_attachment: false,
        durable: Some(recovered),
        delivered: Arc::new(AtomicBool::new(false)),
        live_outcome_sent_at: None,
    });
    let card = runtime.snapshot(None).pending_diagnostic.unwrap();
    assert_eq!(card.request_id, diag_id);
    assert!(card.requester_paused);

    let (mut client, mut portal) = UnixStream::pair().unwrap();
    let (requests, received) = seeddesk_wait::sync_channel(1).unwrap();
    let outcome = "Trusted Mutator Prepare-chat outcome: prepared once.".to_owned();
    let answered = outcome.clone();
    let waiter = thread::spawn(move || {
        await_prepare_chat_consent_with_lifetime(
            &mut portal,
            &requests,
            PrepareChatWireRequest {
                version: PREPARE_CHAT_PROTOCOL_VERSION,
                agent: ChatAgent::chosen(AgentModel::ClaudeOpus),
                fleet: PreparedFleet::default(),
                opening: "Split the chooser out.".to_owned(),
                additional_launches: Vec::new(),
                branch_from_requester: false,
            },
            Duration::from_secs(30),
        )
        .unwrap();
    });
    let waiting = recv_within(&received, fixture_completion_budget());
    assert!(!waiting.delivered.load(Ordering::Acquire));
    let proof = Arc::clone(&waiting.delivered);
    let decision = PreparedChatRequestOutcome::Prepared {
        request_id: waiting.request_id.clone(),
        chat_id: 9,
        chat_identity: "0123456789abcdef0123456789abcdef".to_owned(),
    };
    waiting
        .reply
        .try_send(PrepareChatPortalDecision::Decided {
            decision: decision.clone(),
            outcome: answered,
        })
        .unwrap();
    let mut encoded = Vec::new();
    client.read_to_end(&mut encoded).unwrap();
    waiter.join().unwrap();
    assert_eq!(
        serde_json::from_slice::<PrepareChatWireResponse>(&encoded).unwrap(),
        PrepareChatWireResponse::Decided { decision, outcome }
    );
    assert!(proof.load(Ordering::Acquire));
}

#[test]
fn wayland_watchdog_cloexec_and_staged_publication() {
    // Watchdog descriptor is FD_CLOEXEC and never inherited across child exec.
    let (display, _peer) = UnixStream::pair().unwrap();
    let watchdog = duplicate_close_on_exec(display.as_raw_fd()).unwrap();
    let flags = unsafe { libc::fcntl(watchdog.as_raw_fd(), libc::F_GETFD) };
    assert!(flags >= 0 && (flags & libc::FD_CLOEXEC) != 0);
    // descriptor-path: in-process the shell checks that its own table lacks this
    // process's close-on-exec number; nothing is handed over
    let descriptor_path = format!("/proc/self/fd/{}", watchdog.as_raw_fd());
    let status = Command::new("/bin/sh")
        .args(["-c", "test ! -e \"$1\"", "watchdog-inheritance-test"])
        .arg(&descriptor_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(
        status.success(),
        "child inherited watchdog at {descriptor_path}"
    );

    // Already-open peer discovers and publishes a dead creator's `.ready` staged chat.
    let (_temporary, creator) = test_chat_store();
    let identity = "18181818181818181818181818181818";
    let staged = creator
        .create_staged_recorder(&test_created_record(identity, 18))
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
    let expected = fs::read(&recorder.path).unwrap();
    drop(recorder);

    let peer = independently_reopened_chat_store(&creator);
    let deadline = test_deadline(TEST_LOADED_PROCESS_DEADLINE);
    loop {
        let (sender, receiver) = mpsc::sync_channel(1);
        spawn_chat_store_observation(
            41,
            peer.clone(),
            Vec::new(),
            Vec::new(),
            BTreeSet::new().into(),
            true,
            peer.take_chat_changes(),
            BTreeSet::new(),
            None,
            None,
            sender,
        )
        .unwrap();
        let observed = receiver.recv_timeout(fixture_completion_budget()).unwrap();
        assert!(observed.scan_error.is_none(), "{:?}", observed.scan_error);
        if observed
            .discoveries
            .iter()
            .any(|d| d.identity == identity && d.outcome.is_ok())
        {
            break;
        }
        assert!(!seeddesk_test_seal::hang_guard::passed(deadline));
    }
    assert_eq!(fs::read(creator.log_path(identity)).unwrap(), expected);

    // Reopened store fences predecessor sidecars even without a process-local pending bit.
    let reopened = independently_reopened_chat_store(&creator);
    assert!(reopened
        .sidecar_durability
        .lock()
        .unwrap()
        .pending
        .is_none());
    let called = Arc::new(AtomicBool::new(false));
    let observed = called.clone();
    let error = reopened
        .ensure_sidecars_durable_observed(move |_| {
            observed.store(true, Ordering::Release);
            Err(anyhow::anyhow!("injected cross-process fence failure"))
        })
        .unwrap_err();
    assert!(called.load(Ordering::Acquire));
    assert!(format!("{error:#}").contains("another Mutator process"));
    reopened.ensure_sidecars_durable().unwrap();
}

#[test]
fn operation_and_handover_ledger_retries() {
    type Cmd = ChatHostWireCommand;
    type Kind = FrontendHostOperationKind;
    let origin = seeddesk_core::clock::behaviour();
    let reserve = reserve_frontend_host_operation;
    let settle = settle_frontend_host_operation;
    let fp = chat_host_wire_fingerprint;
    let ok_wire = |id: &str, rev: u64| {
        Ok(test_wire_command_ok(
            Some(id),
            TEST_GUARDIAN_EPOCH,
            rev,
            "ok",
        ))
    };
    let err_wire = |id: &str, rev: u64, retryable: bool, msg: &str| {
        test_wire_error(Some(id), TEST_GUARDIAN_EPOCH, rev, retryable, msg)
    };

    // 1. UUID reuse across transport loss, retryable refusal, mismatched reply, and release on terminal reply.
    let mut pending = BTreeMap::new();
    let original = Cmd::Instruction {
        text: "preserve this exact instruction".to_owned(),
    };
    let req_id = reserve(&mut pending, &original).unwrap();
    settle(
        &mut pending,
        &original,
        &req_id,
        &Err(anyhow::anyhow!("lost")),
    );
    assert_eq!(reserve(&mut pending, &original).unwrap(), req_id);
    assert!(reserve(
        &mut pending,
        &Cmd::Instruction {
            text: "different".to_owned()
        }
    )
    .is_err());
    let retryable = err_wire(&req_id, 1, true, "host queue saturated");
    settle(&mut pending, &original, &req_id, &Ok(retryable.clone()));
    assert_eq!(reserve(&mut pending, &original).unwrap(), req_id);
    let mut mismatched = retryable;
    mismatched.retryable = false;
    mismatched.request_id = Some("ffffffff-ffff-4fff-8fff-ffffffffffff".to_owned());
    settle(&mut pending, &original, &req_id, &Ok(mismatched));
    assert!(pending.contains_key(&Kind::Instruction));
    settle(&mut pending, &original, &req_id, &ok_wire(&req_id, 2));
    assert!(pending.is_empty());
    assert_ne!(reserve(&mut pending, &original).unwrap(), req_id);

    // 2. Refused merge admission names holder (delegated conflict vs canonical merge).
    pending.clear();
    let conflict_op = "11111111-2222-4333-8444-555555555555";
    let held_conflict = Cmd::ResolveProposalConflict {
        conflict: ProposalConflictMerge {
            repositories: Vec::new(),
            operation_id: conflict_op.to_owned(),
            proposal_id: "0c17e0f6-722d-420b-9898-e9da075c2ce7".to_owned(),
            proposal_oid: "a".repeat(40),
            integration_oid: "b".repeat(40),
            model: AgentModel::CodexSol,
            notice: None,
        },
    };
    reserve(&mut pending, &held_conflict).unwrap();
    let refusal = reserve(
        &mut pending,
        &Cmd::Merge {
            source: MergeSource::Integration,
        },
    )
    .unwrap_err()
    .to_string();
    assert!(
        refusal.contains("0c17e0f6-722d-420b-9898-e9da075c2ce7") && refusal.contains("waiting")
    );
    pending.clear();
    reserve(
        &mut pending,
        &Cmd::Merge {
            source: MergeSource::Canonical,
        },
    )
    .unwrap();
    assert!(reserve(&mut pending, &held_conflict)
        .unwrap_err()
        .to_string()
        .contains("canonical checkout"));

    // 3. Duplicate retry preserves UUID, agent, and chat number; terminal refusal frees them.
    pending.clear();
    let agent = ChatAgent::chosen(AgentModel::CodexSol);
    let (dup, fresh) = frontend_duplicate_command(&pending, agent, 73).unwrap();
    assert!(fresh);
    let dup_id = reserve(&mut pending, &dup).unwrap();
    assert!(frontend_duplicate_was_reserved(&pending, &dup));
    settle(
        &mut pending,
        &dup,
        &dup_id,
        &Err(anyhow::anyhow!("queue full")),
    );
    let (retry, fresh) = frontend_duplicate_command(&pending, agent, 74).unwrap();
    assert!(!fresh && fp(&retry) == fp(&dup));
    assert_eq!(reserve(&mut pending, &retry).unwrap(), dup_id);
    assert!(
        frontend_duplicate_command(&pending, ChatAgent::chosen(AgentModel::ClaudeOpus), 74)
            .is_err()
    );
    settle(
        &mut pending,
        &retry,
        &dup_id,
        &Ok(err_wire(&dup_id, 1, false, "source is not idle")),
    );
    let (later, fresh) = frontend_duplicate_command(&pending, agent, 74).unwrap();
    assert!(fresh && matches!(later, Cmd::Duplicate { chat_id: 74, .. }));
    assert_ne!(reserve(&mut pending, &later).unwrap(), dup_id);

    // 4. Restarted host drops only Stop ledger & host revision counters.
    pending.clear();
    reserve(&mut pending, &original).unwrap();
    reserve(&mut pending, &Cmd::Stop).unwrap();
    let (mut snap_pending, mut rev, mut sub_from) = (true, 91, Some(88));
    reset_restarted_host_frontend_state(&mut pending, &mut snap_pending, &mut rev, &mut sub_from);
    assert!(!pending.contains_key(&Kind::Stop) && pending.contains_key(&Kind::Instruction));
    assert!(!snap_pending && rev == 0 && sub_from.is_none());
    assert!(reserve(&mut pending, &Cmd::Stop).is_ok());

    // 5. Whole-chat operations on gone host retry under exact UUID with exponential backoff.
    for command in [
        Cmd::ToMixed,
        Cmd::Merge {
            source: MergeSource::Canonical,
        },
    ] {
        let kind = frontend_host_operation_kind(&command).unwrap();
        let mut p = BTreeMap::new();
        let id = reserve(&mut p, &command).unwrap();
        let unreachable: Result<ChatHostWireResponse> = Err(anyhow::anyhow!("connect refused"));
        assert!(!frontend_operation_is_held(&command, &unreachable));
        assert!(settle(&mut p, &command, &id, &unreachable));
        assert_eq!(
            schedule_frontend_owner_gone_retry(&mut p, &command, &id, origin),
            Some(SHARED_SUBMISSION_RETRY_INITIAL)
        );
        assert!(due_frontend_held_retry(
            &p,
            kind,
            origin + SHARED_SUBMISSION_RETRY_INITIAL - Duration::from_nanos(1)
        )
        .is_none());
        let (rid, rcmd) =
            due_frontend_held_retry(&p, kind, origin + SHARED_SUBMISSION_RETRY_INITIAL).unwrap();
        assert!(rid == id && fp(&rcmd) == fp(&command));
        assert_eq!(reserve(&mut p, &rcmd).unwrap(), id);
        assert!(schedule_frontend_owner_gone_retry(&mut p, &command, &id, origin).is_none());
        assert!(settle(&mut p, &command, &id, &unreachable));
        assert_eq!(
            schedule_frontend_owner_gone_retry(&mut p, &command, &id, origin),
            Some(shared_submission_retry_delay(2))
        );
        assert!(schedule_frontend_owner_gone_retry(
            &mut p,
            &command,
            "ffffffff-0000-4000-8000-000000000000",
            origin
        )
        .is_none());
        reserve(&mut p, &command).unwrap();
        assert!(settle(&mut p, &command, &id, &ok_wire(&id, 4)));
        assert!(!p.contains_key(&kind));
    }

    // 6. Operations held by working agent / post-turn work retry unchanged, announce once per click,
    //    and stay scoped to the refused operation kind.
    let to_solo = Cmd::ToSolo {
        model: AgentModel::CodexSol,
    };
    let canonical = Cmd::Merge {
        source: MergeSource::Canonical,
    };
    let held_cases = [
        (
            canonical.clone(),
            Kind::Merge,
            MERGE_AGENT_STILL_WORKING,
            false,
            Some(MERGE_HELD_NOTICE),
        ),
        (
            Cmd::ToMixed,
            Kind::ToMixed,
            TO_MIXED_AGENT_STILL_WORKING,
            false,
            Some(TO_MIXED_HELD_NOTICE),
        ),
        (
            to_solo.clone(),
            Kind::ToSolo,
            TO_SOLO_AGENT_STILL_WORKING,
            false,
            Some(TO_SOLO_HELD_NOTICE),
        ),
        (
            to_solo.clone(),
            Kind::ToSolo,
            TO_SOLO_PROVIDER_EXIT_PENDING,
            false,
            None,
        ),
        (
            canonical.clone(),
            Kind::Merge,
            "this chat is busy looking at its files after the last turn",
            true,
            None,
        ),
        (
            Cmd::ToMixed,
            Kind::ToMixed,
            "this chat is busy restoring its saved history",
            true,
            None,
        ),
        (
            to_solo,
            Kind::ToSolo,
            "this chat is busy looking at its files after the last turn",
            true,
            None,
        ),
    ];
    for (command, kind, hold, not_executed, expected_notice) in held_cases {
        let mut p = BTreeMap::new();
        let id = reserve(&mut p, &command).unwrap();
        let mut wire = err_wire(&id, 3, true, hold);
        if not_executed {
            assert!(!frontend_operation_is_held(&command, &Ok(wire.clone())));
            wire.mark_not_executed();
            let mut terminal = wire.clone();
            terminal.retryable = false;
            assert!(!frontend_operation_is_held(&command, &Ok(terminal)));
        }
        let held = Ok(wire);
        assert!(frontend_operation_is_held(&command, &held));
        assert!(settle(&mut p, &command, &id, &held));
        if let Some(sentence) = expected_notice {
            assert_eq!(
                take_frontend_held_announcement(&mut p, &command, &held),
                Some(sentence)
            );
            assert_eq!(
                take_frontend_held_announcement(&mut p, &command, &held),
                None
            );
            announce_frontend_hold_again(&mut p, kind);
            assert_eq!(
                take_frontend_held_announcement(&mut p, &command, &held),
                Some(sentence)
            );
        } else if !not_executed {
            assert_eq!(
                take_frontend_held_announcement(&mut p, &command, &held),
                None
            );
            assert!(!frontend_operation_is_held(&Cmd::ToMixed, &held));
        }
        assert_eq!(
            schedule_frontend_held_retry(&mut p, &command, &id, &held, origin),
            Some(CHAT_HOST_ADMISSION_RETRY)
        );
        assert!(due_frontend_held_retry(
            &p,
            kind,
            origin + CHAT_HOST_ADMISSION_RETRY - Duration::from_nanos(1)
        )
        .is_none());
        let (rid, rcmd) =
            due_frontend_held_retry(&p, kind, origin + CHAT_HOST_ADMISSION_RETRY).unwrap();
        assert!(rid == id && fp(&rcmd) == fp(&command));
        assert_eq!(reserve(&mut p, &rcmd).unwrap(), id);
        let applied = ok_wire(&id, 4);
        assert!(!frontend_operation_is_held(&command, &applied));
        assert_eq!(
            take_frontend_held_announcement(&mut p, &command, &applied),
            None
        );
        assert!(settle(&mut p, &command, &id, &applied));
        assert!(p.is_empty());
    }

    // Hold belongs only to its refused kind; delegated conflicts never announce and retry on transport error.
    let held_merge = Ok(err_wire(
        TEST_GUARDIAN_EPOCH,
        3,
        true,
        MERGE_AGENT_STILL_WORKING,
    ));
    assert!(!frontend_operation_is_held(&Cmd::ToMixed, &held_merge));
    assert!(!frontend_operation_is_held(&Cmd::Stop, &held_merge));
    let mut p = BTreeMap::new();
    assert_eq!(
        reserve_frontend_host_operation_with_id(&mut p, &held_conflict, Some(conflict_op)).unwrap(),
        conflict_op
    );
    let held_c = Ok(err_wire(conflict_op, 3, true, MERGE_AGENT_STILL_WORKING));
    assert!(frontend_operation_is_held(&held_conflict, &held_c));
    assert_eq!(
        take_frontend_held_announcement(&mut p, &held_conflict, &held_c),
        None
    );
    let failed: Result<ChatHostWireResponse> = Err(anyhow::anyhow!("queue full"));
    assert!(settle(&mut p, &held_conflict, conflict_op, &failed));
    let delay =
        schedule_frontend_held_retry(&mut p, &held_conflict, conflict_op, &failed, origin).unwrap();
    assert!(delay >= SHARED_SUBMISSION_RETRY_INITIAL);
    assert_eq!(
        due_frontend_held_retry(&p, Kind::Merge, origin + delay),
        Some((conflict_op.to_owned(), held_conflict))
    );

    // 7. Whole-chat operation held for startup is due, deduplicated, and blocks conflicting merge source.
    let mut p = BTreeMap::new();
    let integration = Cmd::Merge {
        source: MergeSource::Integration,
    };
    let id = hold_frontend_host_operation_until_started(&mut p, &canonical, origin).unwrap();
    let op = &p[&Kind::Merge];
    assert!(!op.in_flight && op.next_retry == Some(origin) && op.merge == Some(canonical.clone()));
    let later = origin + Duration::from_secs(1);
    assert_eq!(
        hold_frontend_host_operation_until_started(&mut p, &canonical, later).unwrap(),
        id
    );
    assert_eq!(p[&Kind::Merge].next_retry, Some(later));
    assert!(hold_frontend_host_operation_until_started(&mut p, &integration, later).is_err());
    assert_eq!(p[&Kind::Merge].merge, Some(canonical));
    hold_frontend_host_operation_until_started(&mut p, &Cmd::ToMixed, later).unwrap();
    assert_eq!(
        due_frontend_held_retry(&p, Kind::ToMixed, later),
        Some((p[&Kind::ToMixed].request_id.clone(), Cmd::ToMixed))
    );

    // 8. Handover exact UUID/payload preservation across provider-exit wait, transport backoff,
    //    durable owner observation, and Stop ordering fence.
    let handover = Cmd::Handover {
        text: "retain this exact shared context".to_owned(),
        model: AgentModel::ClaudeOpus,
        fed: 37,
    };
    let mut p = BTreeMap::new();
    let req_id = reserve(&mut p, &handover).unwrap();
    let provider_pending = Ok(test_wire_error(
        Some(&req_id),
        "",
        0,
        true,
        HANDOVER_PROVIDER_EXIT_PENDING,
    ));
    assert!(settle(&mut p, &handover, &req_id, &provider_pending));
    assert_eq!(
        schedule_frontend_handover_retry(&mut p, &handover, &req_id, &provider_pending, origin),
        Some(CHAT_HOST_ADMISSION_RETRY)
    );
    assert!(due_frontend_handover_retry(
        &p,
        origin + CHAT_HOST_ADMISSION_RETRY - Duration::from_nanos(1)
    )
    .is_none());
    let (rid, rcmd) = due_frontend_handover_retry(&p, origin + CHAT_HOST_ADMISSION_RETRY).unwrap();
    assert!(rid == req_id && fp(&rcmd) == fp(&handover));
    assert_eq!(reserve(&mut p, &rcmd).unwrap(), req_id);
    let lost = Err(anyhow::anyhow!("queue full"));
    assert!(settle(&mut p, &rcmd, &req_id, &lost));
    assert_eq!(
        schedule_frontend_handover_retry(&mut p, &rcmd, &req_id, &lost, origin),
        Some(SHARED_SUBMISSION_RETRY_INITIAL)
    );
    let (owner_id, owner_cmd) =
        due_frontend_handover_retry(&p, origin + SHARED_SUBMISSION_RETRY_INITIAL).unwrap();
    assert!(owner_id == req_id && fp(&owner_cmd) == fp(&handover));
    assert!(reserve(
        &mut p,
        &Cmd::Handover {
            text: "retain this exact shared context".to_owned(),
            model: AgentModel::ClaudeOpus,
            fed: 38
        }
    )
    .is_err());

    let prepare_ambiguous = || {
        let mut p = BTreeMap::new();
        let id = reserve(&mut p, &handover).unwrap();
        let gone = Err(anyhow::anyhow!("recorded owner socket disappeared"));
        assert!(settle(&mut p, &handover, &id, &gone));
        schedule_frontend_handover_retry(&mut p, &handover, &id, &gone, origin).unwrap();
        assert!(await_frontend_handover_owner_observation(
            &mut p, &handover, &id, 42
        ));
        (p, id)
    };
    let (mut retired, id) = prepare_ambiguous();
    assert!(due_frontend_handover_retry(&retired, origin + SHARED_SUBMISSION_RETRY_MAX).is_none());
    assert_eq!(
        settle_frontend_handover_owner_observation(&mut retired, false, 41, origin),
        HandoverOwnerObservation::Unchanged
    );
    assert_eq!(
        settle_frontend_handover_owner_observation(&mut retired, false, 42, origin),
        HandoverOwnerObservation::Retry
    );
    assert_eq!(due_frontend_handover_retry(&retired, origin).unwrap().0, id);
    let (mut stopped, _) = prepare_ambiguous();
    assert_eq!(
        settle_frontend_handover_owner_observation(&mut stopped, true, 42, origin),
        HandoverOwnerObservation::CanceledByStop
    );
    assert!(!stopped.contains_key(&Kind::Handover));

    let mut p = BTreeMap::new();
    let stop_id = reserve(&mut p, &Cmd::Stop).unwrap();
    assert!(settle(
        &mut p,
        &Cmd::Stop,
        &stop_id,
        &Err(anyhow::anyhow!("lost"))
    ));
    assert!(pending_frontend_operation_blocks_handover(&p));
    assert!(!settle_frontend_stop_owner_observation(
        &mut p,
        Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee")
    ));
    assert!(settle_frontend_stop_owner_observation(
        &mut p,
        Some(&stop_id)
    ));
    assert!(!pending_frontend_operation_blocks_handover(&p));
    reserve(&mut p, &handover).unwrap();
    assert!(pending_frontend_operation_blocks_handover(&p));
}

#[test]
fn spend_durability_and_recovery_reconciliation() {
    use crate::{ChatSpendRead, SpendAvailability};
    let (_temporary, store) = test_chat_store();

    // 1. Roundtrip, hostile bounds clamping, unreadable-bytes preservation, and I/O errors.
    let id_basic = "0123456789abcdef0123456789abcdef";
    assert_eq!(store.read_chat_spend(id_basic), ChatSpendRead::Missing);
    let mut spend = ChatSpend::default();
    spend.add_claude_usd(1.5);
    spend.price_codex_usage(
        AgentModel::CodexSol,
        CodexTokenTotals {
            input: 30_000,
            cached_input: 20_000,
            output: 900,
        },
        0.0,
    );
    store.write_chat_spend(id_basic, &spend).unwrap();
    assert_eq!(
        store.read_chat_spend(id_basic),
        ChatSpendRead::Loaded(spend)
    );

    let hostile_models = (0..128)
        .map(|i| (format!("foreign-{i}"), i as f64))
        .collect::<BTreeMap<_, _>>();
    write_spend_record(
        &store,
        id_basic,
        ChatSpend {
            claude_usd: -1.0,
            codex_usd: hostile_models,
        },
    );
    let bounded = store.read_chat_spend(id_basic).loaded();
    assert!(bounded.codex_usd.is_empty() && bounded.claude_usd == 0.0);

    let rejected = br#"{"schema":99,"spend":{"claude_usd":9.0,"codex_usd":{}}}"#;
    for contents in [rejected.as_slice(), b"not a figure".as_slice()] {
        seeddesk_atomic_file::write(store.spend_path(id_basic), contents).unwrap();
        assert!(matches!(
            store.read_chat_spend(id_basic),
            ChatSpendRead::Unreadable(_)
        ));
        assert!(store
            .write_chat_spend(id_basic, &ChatSpend::default())
            .is_err());
        assert_eq!(fs::read(store.spend_path(id_basic)).unwrap(), contents);
    }
    let refused = store.read_chat_spend_with(id_basic, |_| {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "injected access failure",
        ))
    });
    assert!(
        matches!(refused, ChatSpendRead::Unreadable(r) if r.contains("injected access failure"))
    );

    // 2. Unreadable main record journals live charges and recovers exactly once across restarts/interruptions.
    let id_rec = "00000000000000000000000000002390";
    seeddesk_atomic_file::write(store.spend_path(id_rec), rejected).unwrap();
    let mut fresh = ChatSpend::default();
    fresh.add_claude_usd(0.5);
    let unavail = SpendAvailability::Unreadable {
        reason: "newer format".to_owned(),
    };
    let observed = store
        .reconcile_chat_spend(id_rec, &fresh, &ChatSpend::default(), &unavail)
        .unwrap();
    assert!(observed.availability.unreadable() && observed.spend == fresh);
    assert_eq!(fs::read(store.spend_path(id_rec)).unwrap(), rejected);
    assert!(store.spend_recovery_path(id_rec).is_file());

    let reopened = independently_reopened_chat_store(&store);
    let retained = reopened.load_chat_spend(id_rec);
    assert!(retained.availability.unreadable() && retained.spend == fresh);
    let mut historic = ChatSpend::default();
    historic.add_claude_usd(9.0);
    write_spend_record(&store, id_rec, historic.clone());
    let recovered = reopened
        .reconcile_chat_spend(
            id_rec,
            &retained.spend,
            &retained.persisted,
            &retained.availability,
        )
        .unwrap();
    assert_eq!(recovered.availability, SpendAvailability::Readable);
    assert_eq!(recovered.spend.claude_usd, 9.5);
    assert!(!store.spend_recovery_path(id_rec).exists());
    let again = reopened
        .reconcile_chat_spend(
            id_rec,
            &recovered.spend,
            &recovered.persisted,
            &recovered.availability,
        )
        .unwrap();
    assert_eq!(again.spend.claude_usd, 9.5);
    assert_eq!(
        store.read_chat_spend(id_rec),
        ChatSpendRead::Loaded(again.spend)
    );

    // Interrupted target replay does not double-count.
    seeddesk_atomic_file::write(
        store.spend_recovery_path(id_rec),
        serde_json::to_vec(&serde_json::json!({
            "schema": 3, "baseline": recovered.spend, "fresh": ChatSpend::default(),
            "merged": recovered.spend,
            "contribution": {"baseline": recovered.persisted, "current": recovered.spend},
        }))
        .unwrap(),
    )
    .unwrap();
    let interrupted = independently_reopened_chat_store(&store).load_chat_spend(id_rec);
    let replayed = store
        .reconcile_chat_spend(
            id_rec,
            &interrupted.spend,
            &interrupted.persisted,
            &interrupted.availability,
        )
        .unwrap();
    assert_eq!(replayed.spend.claude_usd, 9.5);
    assert!(!store.spend_recovery_path(id_rec).exists());

    // 3. Interrupted target preserves later charges when main record becomes unreadable again.
    let id_target = "00000000000000000000000000002391";
    let mut target = ChatSpend::default();
    target.add_claude_usd(9.5);
    seeddesk_atomic_file::write(
        store.spend_recovery_path(id_target),
        serde_json::to_vec(&serde_json::json!({
            "schema": 3, "baseline": target, "fresh": ChatSpend::default(), "merged": target,
            "contribution": {"baseline": target, "current": target}
        }))
        .unwrap(),
    )
    .unwrap();
    seeddesk_atomic_file::write(store.spend_path(id_target), rejected).unwrap();
    let restored = independently_reopened_chat_store(&store).load_chat_spend(id_target);
    assert_eq!(restored.spend.claude_usd, 9.5);
    let mut current = restored.spend.clone();
    current.add_claude_usd(0.25);
    let obs = store
        .reconcile_chat_spend(
            id_target,
            &current,
            &restored.persisted,
            &restored.availability,
        )
        .unwrap();
    assert_eq!(obs.spend.claude_usd, 9.75);
    assert_eq!(fs::read(store.spend_path(id_target)).unwrap(), rejected);
    let restarted = independently_reopened_chat_store(&store).load_chat_spend(id_target);
    assert_eq!(restarted.spend.claude_usd, 9.75);
    write_spend_record(&store, id_target, historic);
    let healed = store
        .reconcile_chat_spend(
            id_target,
            &restarted.spend,
            &restarted.persisted,
            &restarted.availability,
        )
        .unwrap();
    assert_eq!(healed.spend.claude_usd, 9.75);
    assert!(!store.spend_recovery_path(id_target).exists());

    // 4. Unlanded recovery schema version is refused without modifying bytes.
    let id_old = "0000000000000000000000000000239f";
    let old_bytes = serde_json::to_vec(&serde_json::json!({
        "schema": 2, "baseline": ChatSpend::default(), "fresh": ChatSpend::default(), "merged": null
    }))
    .unwrap();
    seeddesk_atomic_file::write(store.spend_recovery_path(id_old), &old_bytes).unwrap();
    assert!(store.load_chat_spend(id_old).availability.unreadable());
    assert!(store
        .reconcile_chat_spend(
            id_old,
            &ChatSpend::default(),
            &ChatSpend::default(),
            &SpendAvailability::Readable,
        )
        .is_err());
    assert_eq!(
        fs::read(store.spend_recovery_path(id_old)).unwrap(),
        old_bytes
    );

    // 5. Fresh costs keep origin per host figure, and interrupted targets keep prior contribution cursor.
    let id_origin = "00000000000000000000000000002398";
    seeddesk_atomic_file::write(store.spend_path(id_origin), b"unreadable").unwrap();
    store
        .reconcile_chat_spend(id_origin, &fresh, &ChatSpend::default(), &unavail)
        .unwrap();
    let mut ten = ChatSpend::default();
    ten.add_claude_usd(10.0);
    write_spend_record(&store, id_origin, ten.clone());
    let restarted = store.load_chat_spend(id_origin);
    assert_eq!(restarted.spend.claude_usd, 10.5);
    seeddesk_atomic_file::write(store.spend_path(id_origin), b"unreadable again").unwrap();
    let mut later = restarted.spend.clone();
    later.add_claude_usd(0.25);
    let r1 = store
        .reconcile_chat_spend(id_origin, &later, &restarted.persisted, &unavail)
        .unwrap();
    let r2 = store
        .reconcile_chat_spend(id_origin, &later, &restarted.persisted, &unavail)
        .unwrap();
    assert_eq!(r1.spend.claude_usd, 10.75);
    assert_eq!(r2.spend.claude_usd, 10.75);
    write_spend_record(&store, id_origin, ten);
    assert_eq!(
        store
            .reconcile_chat_spend(id_origin, &r2.spend, &r2.persisted, &r2.availability)
            .unwrap()
            .spend
            .claude_usd,
        10.75
    );

    let id_cursor = "00000000000000000000000000002399";
    let mut prior = ChatSpend::default();
    prior.add_claude_usd(0.5);
    let mut tgt = ChatSpend::default();
    tgt.add_claude_usd(10.5);
    seeddesk_atomic_file::write(
        store.spend_recovery_path(id_cursor),
        serde_json::to_vec(&serde_json::json!({
            "schema": 3, "baseline": tgt, "fresh": ChatSpend::default(), "merged": tgt,
            "contribution": {"baseline": ChatSpend::default(), "current": prior},
        }))
        .unwrap(),
    )
    .unwrap();
    seeddesk_atomic_file::write(store.spend_path(id_cursor), b"unreadable").unwrap();
    prior.add_claude_usd(0.25);
    let retained = store
        .reconcile_chat_spend(id_cursor, &prior, &ChatSpend::default(), &unavail)
        .unwrap();
    assert_eq!(retained.spend.claude_usd, 10.75);
    assert_eq!(
        store
            .reconcile_chat_spend(id_cursor, &prior, &ChatSpend::default(), &unavail)
            .unwrap()
            .spend
            .claude_usd,
        10.75
    );
    write_spend_record(&store, id_cursor, tgt);
    assert_eq!(
        store
            .reconcile_chat_spend(
                id_cursor,
                &retained.spend,
                &retained.persisted,
                &retained.availability
            )
            .unwrap()
            .spend
            .claude_usd,
        10.75
    );
}

#[test]
fn headless_spend_observation_and_unreadable_notices() {
    seeddesk_test_seal::seal_test!();
    use crate::host::runtime::inspect_chat_sidecar;
    use crate::SpendAvailability;

    // 1. Settings retains unreadable status when an older host reports a live figure, and
    //    windows observe costs without contributing absorbed historic figures.
    let (temporary, repository) = test_repository();
    let mut window = HeadlessMutator::open_with_guardian(temporary, repository);
    let readable = window.store_chat("00000000000000000000000000002391");
    let unreadable = window.store_chat("00000000000000000000000000002392");
    let identity = window.mutator.chats[unreadable].identity().to_owned();
    let mut known = ChatSpend::default();
    known.add_claude_usd(1.25);
    window
        .mutator
        .chat_store
        .write_chat_spend(window.mutator.chats[readable].identity(), &known)
        .unwrap();
    let rejected = br#"{"schema":99,"spend":{"claude_usd":9.0,"codex_usd":{}}}"#;
    seeddesk_atomic_file::write(window.mutator.chat_store.spend_path(&identity), rejected).unwrap();
    window.observe_store();
    let label = |w: &HeadlessMutator| {
        total_chat_spend_label(
            w.mutator
                .chats
                .iter()
                .map(|e| (&e.chat.spend, &e.chat.spend_availability)),
        )
    };
    assert_eq!(label(&window), "$1.25 known; 1 unreadable");
    let host = window.attach_host(unreadable);
    window.mutator.chats[unreadable].shared.owner_active = true;
    window.mutator.probe_shared_chat_at(unreadable);
    let request = window.host_request().expect("snapshot of live host");
    let mut response = test_snapshot_response(String::new());
    response.request_id = Some(request.request_id.clone());
    let Some(ChatHostWirePayload::Snapshot { snapshot }) = response.payload.as_mut() else {
        unreachable!()
    };
    snapshot.identity = identity.clone();
    snapshot.host_pid = host.host_pid;
    snapshot.status = "ready".to_owned();
    snapshot.spend.claude_usd = 0.5;
    assert_eq!(snapshot.spend_availability, None);
    window.answer_host(request, response);
    window.mutator.poll_frontend_host_operations();
    window.observe_store();
    assert_eq!(
        window.mutator.chats[unreadable]
            .chat
            .spend_availability
            .label(&window.mutator.chats[unreadable].chat.spend),
        Some("unreadable".to_owned())
    );
    assert_eq!(label(&window), "$1.75 known; 1 unreadable");
    assert_eq!(
        fs::read(window.mutator.chat_store.spend_path(&identity)).unwrap(),
        rejected
    );
    assert!(!window
        .mutator
        .chat_store
        .spend_recovery_path(&identity)
        .exists());
    assert!(matches!(
        window.mutator.chats[unreadable].chat.spend_availability,
        SpendAvailability::Unreadable { .. }
    ));

    // Absorbed historic figures observed before or after spend corruption are never double-counted.
    for (listed_before_loss, id) in [
        (true, "0000000000000000000000000000239a"),
        (false, "0000000000000000000000000000239b"),
    ] {
        let mut historic = ChatSpend::default();
        historic.add_claude_usd(10.0);
        window
            .mutator
            .chat_store
            .write_chat_spend(id, &historic)
            .unwrap();
        let idx = listed_before_loss.then(|| window.store_chat(id));
        let host_seed =
            (!listed_before_loss).then(|| window.mutator.chat_store.load_chat_spend(id));
        seeddesk_atomic_file::write(window.mutator.chat_store.spend_path(id), b"unreadable")
            .unwrap();
        let idx = idx.unwrap_or_else(|| window.store_chat(id));
        let seed = host_seed.unwrap_or_else(|| window.mutator.chat_store.load_chat_spend(id));
        let mut host_figure = seed.spend.clone();
        host_figure.add_claude_usd(0.5);
        if !listed_before_loss {
            window.mutator.chats[idx]
                .chat
                .absorb_sidebar_spend(&host_figure);
        }
        let before = fs::read(window.mutator.chat_store.spend_path(id)).unwrap();
        let obs = inspect_chat_sidecar(
            &window.mutator.chat_store,
            window.mutator.chat_sidecar_query(idx),
        );
        assert!(obs.spend_availability.unreadable());
        assert!(!window.mutator.chat_store.spend_recovery_path(id).exists());
        let host_result = window
            .mutator
            .chat_store
            .reconcile_chat_spend(id, &host_figure, &seed.persisted, &seed.availability)
            .unwrap();
        inspect_chat_sidecar(
            &window.mutator.chat_store,
            window.mutator.chat_sidecar_query(idx),
        );
        assert_eq!(
            fs::read(window.mutator.chat_store.spend_path(id)).unwrap(),
            before
        );
        window
            .mutator
            .chat_store
            .write_chat_spend(id, &historic)
            .unwrap_err();
        write_spend_record(&window.mutator.chat_store, id, historic);
        let healed = window
            .mutator
            .chat_store
            .reconcile_chat_spend(
                id,
                &host_result.spend,
                &host_result.persisted,
                &host_result.availability,
            )
            .unwrap();
        assert_eq!(healed.spend.claude_usd, 10.5);
    }

    // 2. Unreadable spending notices respect the local-timezone October cutoff, coalesce multiple
    //    chats into one notice, remain idempotent, and still report chats with created_unix_ms == 0.
    const OCTOBER_CUTOFF_UTC_MS: u64 = 1_790_812_800_000;
    for offset in [0, -7 * 60 * 60] {
        let mut w = HeadlessMutator::open();
        crate::frontend::headless::harness_clock(&w.mutator.chat_store.directory)
            .set_utc_offset(offset);
        let local_cutoff = OCTOBER_CUTOFF_UTC_MS
            .checked_add_signed(-i64::from(offset) * 1000)
            .unwrap();
        if offset == 0 {
            let id = format!("{:032x}", 0x2400 + 10);
            let path = w.mutator.chat_store.spend_path(&id);
            seeddesk_atomic_file::write(&path, b"unreadable").unwrap();
            w.store_recorded_chat(&test_created_record(&id, 0), &[]);
            w.mutator.note_unreadable_spending();
            assert!(w
                .mutator
                .notice
                .as_deref()
                .unwrap()
                .contains("recorded cost could not be read"));
            w.mutator.chats.clear();
        }
        let mut paths = Vec::new();
        let mut add_unreadable = |w: &mut HeadlessMutator, num: usize, created_ms: u64| {
            let id = format!("{:032x}", 0x2400 + num);
            let path = w.mutator.chat_store.spend_path(&id);
            seeddesk_atomic_file::write(&path, b"unreadable").unwrap();
            paths.push(path);
            w.store_recorded_chat(&test_created_record(&id, created_ms), &[]);
        };
        add_unreadable(&mut w, 0, local_cutoff - 1);
        add_unreadable(&mut w, 1, local_cutoff - 86_400_000);
        let trigger = |w: &mut HeadlessMutator| {
            w.mutator.notice = None;
            for mut entry in w.mutator.chats.maintained_mut() {
                entry.chat.core.spend_unreadable_notified = false;
            }
            w.mutator.note_unreadable_spending();
        };
        trigger(&mut w);
        assert!(w.mutator.notice.is_none());
        assert_eq!(label(&w), "$0.00 known; 2 unreadable");

        add_unreadable(&mut w, 2, local_cutoff);
        trigger(&mut w);
        assert!(w
            .mutator
            .notice
            .as_deref()
            .unwrap()
            .contains("recorded cost could not be read"));
        assert_eq!(label(&w), "$0.00 known; 3 unreadable");

        add_unreadable(&mut w, 3, local_cutoff + 86_400_000);
        trigger(&mut w);
        assert!(w
            .mutator
            .notice
            .as_deref()
            .unwrap()
            .starts_with("2 chats' spending"));
        assert!(w
            .mutator
            .chats
            .iter()
            .filter(|e| {
                e.chat.core.spend_availability.unreadable()
                    && e.shared.created_unix_ms >= local_cutoff
            })
            .all(|e| e.chat.core.spend_unreadable_notified));
        let before = w.mutator.notice.clone();
        w.mutator.note_unreadable_spending();
        assert_eq!(w.mutator.notice, before);
        assert_eq!(label(&w), "$0.00 known; 4 unreadable");
        for path in paths {
            assert_eq!(fs::read(path).unwrap(), b"unreadable");
        }
    }
}

#[test]
fn instruction_handover_and_composer_layout() {
    seeddesk_test_seal::seal_test!();

    let mut c = chat();
    c.push_user_message("please fix the bug");
    c.push_instruction_message("Finish the conflicted merge.");
    assert_eq!(c.messages.len(), 2);
    assert_eq!(c.messages[1].speaker, Speaker::Instruction);
    assert!(c.messages[1].at_unix_ms.is_some());
    assert_eq!(c.fallback_title(), chat_title_text("please fix the bug"));

    let line = serde_json::to_string(&TranscriptRecord::Instruction {
        item: Some("instruction:test".to_owned()),
        text: "Finish the conflicted merge.".to_owned(),
        at_unix_ms: None,
        solo_catch_up: false,
    })
    .unwrap();
    assert!(line.contains(r#""kind":"instruction""#));
    let mut replayed = Vec::new();
    assert!(apply_transcript_record(
        &mut replayed,
        &serde_json::from_str(&line).unwrap()
    ));
    assert_eq!(replayed[0].speaker, Speaker::Instruction);

    let mut unspoken = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
    unspoken.prepared.push("Fix this later.".to_owned());
    assert!(!unspoken.has_agent_input());
    unspoken.push_instruction_message("Finish the conflicted merge.");
    assert!(!unspoken.has_spoken() && unspoken.has_agent_input());

    assert!(Speaker::User.addresses_the_agent() && Speaker::Instruction.addresses_the_agent());
    assert!(!Speaker::Agent.addresses_the_agent() && !Speaker::System.addresses_the_agent());

    let font = test_font();
    let width = i32::try_from(INITIAL_WIDTH).unwrap();
    let height = i32::try_from(INITIAL_HEIGHT).unwrap();
    let block = |speaker: Speaker| {
        let layout = MarkdownMessageLayout::from_lines(
            markdown::layout(
                "Finish the conflicted merge.",
                markdown::Room::of(400),
                &markdown::Metrics {
                    size: message_text_size(),
                    advance: &|ch, sz| font.metrics(ch, sz).advance_width,
                    code_advance: &|ch, sz| font.code().metrics(ch, sz).advance_width,
                    line_box: &message_line_box,
                    fences: Default::default(),
                    captions: Default::default(),
                },
            ),
            Vec::new(),
            false,
        );
        MessageBlock {
            message: ChatMessage {
                speaker,
                text: "Finish the conflicted merge.".to_owned(),
                item_id: None,
                model: None,
                at_unix_ms: None,
            }
            .into(),
            standing: MessageStanding::Recorded,
            lines: layout.lines,
            inlays: layout.inlays,
            line_offsets: layout.line_offsets,
            shortened: false,
            bubble_width: 200,
            bubble_height: 40,
            block_height: 68,
            activity_after: None,
            offers_template: false,
        }
    };
    assert_eq!(
        bubble_left(DEFAULT_SIDEBAR_WIDTH, width, &block(Speaker::Instruction)),
        bubble_left(DEFAULT_SIDEBAR_WIDTH, width, &block(Speaker::User))
    );
    assert_eq!(
        bubble_left(DEFAULT_SIDEBAR_WIDTH, width, &block(Speaker::System)),
        agent_bubble_left(DEFAULT_SIDEBAR_WIDTH)
    );
    const { assert!(INSTRUCTION_OUTLINE < BUBBLE_TEXT_INSET) };

    let msg = |speaker, model, text: &str| ChatMessage {
        speaker,
        text: text.to_owned(),
        item_id: None,
        model,
        at_unix_ms: None,
    };
    let messages = vec![
        msg(Speaker::User, None, "start the argument"),
        msg(Speaker::Agent, Some(AgentModel::ClaudeOpus), "Opus opens"),
        msg(Speaker::System, None, "Network problem: reset."),
        msg(Speaker::Instruction, None, "Finish the conflicted merge."),
        msg(Speaker::Agent, Some(AgentModel::CodexSol), "Sol answers"),
        msg(Speaker::User, None, "keep going"),
    ];
    let sol = mixed_handover_prompt(&messages, 0, AgentModel::CodexSol, 0);
    assert!(sol.starts_with(MIXED_HANDOVER_PREAMBLE));
    assert!(
        sol.contains("start the argument")
            && sol.contains("Opus opens")
            && sol.contains("keep going")
    );
    assert!(!sol.contains("Sol answers") && !sol.contains("Network problem"));
    assert!(sol.contains("The Mutator wrote") && sol.contains("Finish the conflicted merge."));
    assert!(
        mixed_handover_prompt(&messages, 0, AgentModel::CodexSol, messages.len())
            .contains("Sol answers")
    );
    let opus = mixed_handover_prompt(&messages, 3, AgentModel::ClaudeOpus, 0);
    assert!(
        opus.contains("Sol answers")
            && opus.contains("keep going")
            && !opus.contains("start the argument")
    );
    let again = mixed_handover_prompt(&messages, messages.len(), AgentModel::CodexSol, 0);
    assert!(
        again.starts_with(MIXED_HANDOVER_PREAMBLE) && again.contains("Nothing has been recorded")
    );

    let content_top = content_top();
    assert_eq!(message_field_rows(&[]), 1);
    assert_eq!(
        message_field_rows(&vec![1; INPUT_MAX_ROWS as usize]),
        INPUT_MAX_ROWS
    );
    assert_eq!(
        message_field_rows(&vec![1; INPUT_MAX_ROWS as usize + 400]),
        INPUT_MAX_ROWS
    );
    assert_eq!(message_field_rows(&[1, PICTURE_ROWS]), PICTURE_ROWS + 1);
    let one = message_field_area(DEFAULT_SIDEBAR_WIDTH, width, height, 1);
    assert_eq!(one.height, 58);
    for rows in 1..=INPUT_MAX_ROWS {
        let area = message_field_area(DEFAULT_SIDEBAR_WIDTH, width, height, rows);
        assert_eq!(area.y + area.height, one.y + one.height);
        assert_eq!(area.height, one.height + (rows - 1) * input_line_height());
        assert_eq!(area.y, message_field_top(height, rows));
        assert_eq!(
            message_field_text_top(height, rows) + rows * input_line_height() + INPUT_FIELD_PADDING,
            area.y + area.height
        );
        assert_eq!(
            transcript_band(height, content_top, false, rows).1,
            transcript_band(height, content_top, false, 1).1 - (rows - 1) * input_line_height()
        );
    }

    let room = input_text_width(DEFAULT_SIDEBAR_WIDTH, width) as f32;
    let draft = "wrap this draft ".repeat(30);
    let lines = message_field_lines(&font, &draft, &[], DEFAULT_SIDEBAR_WIDTH, width);
    assert!(lines.len() > INPUT_MAX_ROWS as usize);
    assert_eq!(lines.first().unwrap().start, 0);
    assert_eq!(lines.last().unwrap().end, draft.len());
    assert!(lines.iter().all(|l| text_width(
        &font,
        draft[l.clone()].trim_end(),
        input_text_size()
    ) <= room));
    let broken = message_field_lines(&font, "a\n\nb", &[], DEFAULT_SIDEBAR_WIDTH, width);
    assert_eq!(broken, vec![0..1, 2..2, 3..4]);
    assert_eq!(
        message_field_rows(&draft_line_rows("a\n\nb", &broken, &[])),
        3
    );
    assert_eq!(
        sanitize_pasted_message("one\r\ntwo\tthree"),
        "one\ntwo three"
    );
    assert_eq!(
        sanitize_clipboard_text("one\r\ntwo\tthree"),
        "one two three"
    );
    assert_eq!(sanitize_pasted_message("a\n\nb"), "a\n\nb");
    assert_eq!(sanitize_pasted_message("a\rb"), "a\nb");

    let mut window = HeadlessMutator::open();
    let idx = window.store_mixed_chat("00000000000000000000000000000735");
    window.mutator.select_chat(idx);
    window.mutator.chats[idx].chat.input = Editor::with_text("complete draft\n".repeat(20));
    window.mutator.dragged_field_rows = INPUT_MAX_ROWS;
    window.resize(640, 480);
    let rows = window.mutator.field_rows();
    if window
        .mutator
        .question_viewport()
        .is_some_and(|layout| layout.plain)
    {
        window.mutator.scroll_question_upper(i32::MAX);
    }
    let (small_top, small_bottom) = window.mutator.plain_transcript_band().map_or_else(
        || transcript_band(480, window.mutator.transcript_top(), true, rows),
        |area| (area.y, area.y + area.height),
    );
    assert!(small_bottom > small_top && handover_row_top(480, rows) >= small_bottom);

    let every = handover_models(
        &BTreeSet::from(Backend::ALL),
        crate::SecurityOffer::default(),
        None,
    );
    let buttons = handover_layout(DEFAULT_SIDEBAR_WIDTH, width, height, 1, &every);
    assert_eq!(
        buttons.iter().map(|(m, _)| *m).collect::<Vec<_>>(),
        AgentModel::ALL
            .into_iter()
            .filter(|m| !m.is_security_model())
            .collect::<Vec<_>>()
    );
    assert_eq!(buttons[0].1.x, one.x);
    let last = buttons[buttons.len() - 1].1;
    assert!(
        last.x + last.width <= one.x + one.width && last.y + last.height + HANDOVER_GAP <= one.y
    );
    let (_, plain_bottom) = transcript_band(height, content_top, false, 1);
    let (_, mixed_bottom) = transcript_band(height, content_top, true, 1);
    assert_eq!(plain_bottom - mixed_bottom, handover_band());
    assert!(mixed_bottom <= buttons[0].1.y);
    for &(model, area) in &buttons {
        let center = (
            f64::from(area.x + area.width / 2),
            f64::from(area.y + area.height / 2),
        );
        assert_eq!(
            handover_target(center, DEFAULT_SIDEBAR_WIDTH, width, height, 1, &every),
            Some(model)
        );
    }
    assert_eq!(
        handover_target(
            (f64::from(one.x + 4), f64::from(one.y + 4)),
            DEFAULT_SIDEBAR_WIDTH,
            width,
            height,
            1,
            &every
        ),
        None
    );
    assert_eq!(
        handover_target(
            (f64::NAN, 0.0),
            DEFAULT_SIDEBAR_WIDTH,
            width,
            height,
            1,
            &every
        ),
        None
    );
    let grown = handover_layout(DEFAULT_SIDEBAR_WIDTH, width, height, INPUT_MAX_ROWS, &every);
    let taken = message_field_height(INPUT_MAX_ROWS) - message_field_height(1);
    assert_eq!(buttons[0].1.y - grown[0].1.y, taken);
    assert_eq!(
        transcript_band(height, content_top, true, INPUT_MAX_ROWS).1,
        mixed_bottom - taken
    );

    let enabled_backends = BTreeSet::from([Backend::Codex, Backend::Claude]);
    let enabled = handover_models(&enabled_backends, crate::SecurityOffer::default(), None);
    let filtered = handover_layout(DEFAULT_SIDEBAR_WIDTH, width, height, 1, &enabled);
    assert!(filtered
        .iter()
        .all(|(m, _)| m.backend().is_some_and(|b| enabled_backends.contains(&b))));
    for (model, area) in buttons {
        let center = (
            f64::from(area.x + area.width / 2),
            f64::from(area.y + area.height / 2),
        );
        let target = handover_target(center, DEFAULT_SIDEBAR_WIDTH, width, height, 1, &enabled);
        assert!(target.is_none_or(|t| t.backend().is_some_and(|b| enabled_backends.contains(&b))));
        if !model
            .backend()
            .is_some_and(|b| enabled_backends.contains(&b))
        {
            assert_ne!(target, Some(model));
        }
    }
    assert!(handover_layout(
        DEFAULT_SIDEBAR_WIDTH,
        width,
        height,
        1,
        &handover_models(&BTreeSet::new(), crate::SecurityOffer::default(), None),
    )
    .is_empty());
}

#[test]
fn ambiguous_dispatch_discard_and_queue_preservation() {
    // 1. Precondition (Ready head refused) and append-failure atomicity keep in-memory & durable queues intact.
    {
        let (_temporary, mut host, mut chat) = test_hosted_single_chat(916);
        let identity = host.session.workspace.identity.clone();
        let stranded = "the stranded head";
        let long_follower = format!(
            "Queued follower preserved on append failure {} — KEEP-INTACT-TAIL",
            "preserve-me ".repeat(14)
        );
        let first_item = "user:stranded-head".to_owned();
        let follower_item = "user:follower-keep".to_owned();
        assert!(chat.push_user_message_with_item(Some(first_item.as_str()), stranded));
        install_claude_cat_runner(
            &mut host,
            &chat,
            VecDeque::from([
                pending_user_message(
                    first_item.clone(),
                    stranded,
                    true,
                    ProviderDispatchState::Ready,
                    Vec::new(),
                ),
                pending_user_message(
                    follower_item,
                    long_follower.clone(),
                    false,
                    ProviderDispatchState::Ready,
                    Vec::new(),
                ),
            ]),
        );
        host.session.store_pending_messages().unwrap();

        assert!(host.session.discard_pending_dispatches(&mut chat).is_err());
        assert_eq!(host.session.runner.as_ref().unwrap().pending.len(), 2);

        host.session
            .set_front_dispatch_state(&first_item, ProviderDispatchState::Unknown)
            .unwrap();
        let expected_durable = host
            .session
            .ownership
            .store
            .read_chat_queued(&identity)
            .unwrap();
        chat.recorder.as_mut().unwrap().file =
            File::open(host.session.ownership.store.log_path(&identity)).unwrap();
        assert!(host.session.discard_pending_dispatches(&mut chat).is_err());
        assert_eq!(host.session.runner.as_ref().unwrap().pending.len(), 2);
        assert_eq!(
            host.session
                .ownership
                .store
                .read_chat_queued(&identity)
                .unwrap(),
            expected_durable
        );

        chat.recorder = Some(
            host.session
                .ownership
                .store
                .open_recorder(&identity)
                .unwrap(),
        );
        let discarded = host.session.discard_pending_dispatches(&mut chat).unwrap();
        assert_eq!(discarded, vec![stranded.to_owned(), long_follower.clone()]);
        assert!(host.session.unknown_dispatch().is_none());
        assert_eq!(host.session.durable_pending_message_count(), 0);
        let report = discarded_dispatch_report(&discarded);
        assert!(report.contains(stranded) && !report.contains("/dispatch"));
    }

    // 2. Submitting after Unknown/Refused head preserves every follower & carried notice verbatim durably.
    for (chat_id, head_state) in [
        (914, ProviderDispatchState::Unknown),
        (915, ProviderDispatchState::Refused),
    ] {
        let (_temporary, mut host, mut chat) = test_hosted_single_chat(chat_id);
        let identity = host.session.workspace.identity.clone();
        let stranded = "the message whose fate nobody observed";
        let long_user_one = format!("First follower {} — TAIL-ONE", "alpha-beta ".repeat(14));
        let long_notice = format!("Attached notice {} — TAIL-NOTICE", "parent-ctx ".repeat(14));
        let long_user_two = format!("Second follower {} — TAIL-TWO", "delta-eps ".repeat(14));
        let long_inst = format!(
            "Queued instruction {} — TAIL-INST",
            "merge-next ".repeat(14)
        );
        let (first_item, f1, f2, ni, f3) = (
            "user:stranded-head",
            "user:follower-one",
            "user:follower-two",
            "instruction:after-follower-two",
            "instruction:follower-three",
        );
        assert!(chat.push_user_message_with_item(Some(first_item), stranded));
        let carried = CarriedNotice {
            item: ni.to_owned(),
            text: long_notice.clone(),
            after_message: true,
            prompt: None,
        };
        install_claude_cat_runner(
            &mut host,
            &chat,
            VecDeque::from([
                pending_user_message(first_item, stranded, true, head_state, Vec::new()),
                pending_user_message(
                    f1,
                    &long_user_one,
                    false,
                    ProviderDispatchState::Ready,
                    Vec::new(),
                ),
                pending_user_message(
                    f2,
                    &long_user_two,
                    false,
                    ProviderDispatchState::Ready,
                    vec![carried],
                ),
                PendingMessage::Instruction {
                    item: f3.to_owned(),
                    text: long_inst.clone(),
                    recorded: false,
                    prompt: None,
                    dispatch_unknown: ProviderDispatchState::Ready,
                    carried: Vec::new(),
                },
            ]),
        );
        host.session.store_pending_messages().unwrap();

        let fresh = "Fresh message superseding stuck queue";
        let reply = host.apply(
            &mut chat,
            test_host_request(
                TEST_GUARDIAN_EPOCH,
                HostCommand::Submit {
                    text: fresh.to_owned(),
                },
            ),
        );
        assert_eq!(
            reply,
            HostCommandReply::Applied(HostCommandOutcome::Message(MessageDisposition::Hold))
        );
        assert!(host.session.unknown_dispatch().is_none());
        let pending = &host.session.runner.as_ref().unwrap().pending;
        assert_eq!(pending.len(), 1);
        assert!(matches!(&pending[0], PendingMessage::User { text, .. } if text == fresh));
        assert_eq!(
            host.session
                .ownership
                .store
                .read_chat_queued(&identity)
                .unwrap()
                .len(),
            1
        );

        let reloaded = open_chat_log(&host.session.ownership.store.log_path(&identity))
            .unwrap()
            .unwrap();
        for messages in [&chat.messages, &reloaded.messages] {
            assert_eq!(
                messages
                    .iter()
                    .filter(|m| m.item_id.as_deref() == Some(first_item))
                    .count(),
                1
            );
            let pos = |item: &str| {
                messages
                    .iter()
                    .position(|m| m.item_id.as_deref() == Some(item))
                    .unwrap()
            };
            let (i1, i2, inot, i3) = (pos(f1), pos(f2), pos(ni), pos(f3));
            assert!(i1 < i2 && i2 < inot && inot < i3);
            for (idx, speaker, text) in [
                (i1, Speaker::User, long_user_one.as_str()),
                (i2, Speaker::User, long_user_two.as_str()),
                (inot, Speaker::Instruction, long_notice.as_str()),
                (i3, Speaker::Instruction, long_inst.as_str()),
            ] {
                assert_eq!(
                    (messages[idx].speaker, messages[idx].text.as_str()),
                    (speaker, text)
                );
            }
            let fail_idx = messages
                .iter()
                .position(|m| m.speaker == Speaker::Failure)
                .unwrap();
            assert!(fail_idx > i3 && messages[fail_idx].text.contains(stranded));
        }
    }
}

#[test]
fn transcript_restore_tailing_and_activity_projection() {
    let (_temporary, store) = test_chat_store();
    let newer = "00000000000000000000000000000002";
    let older = "00000000000000000000000000000003";
    let broken = "00000000000000000000000000000004";
    store
        .create_recorder(&test_created_record(newer, 2_000))
        .unwrap()
        .record(&TranscriptRecord::User {
            item: Some("user:newer-chat".to_owned()),
            text: "newer chat".to_owned(),
            at_unix_ms: None,
        })
        .unwrap();
    store
        .create_recorder(&test_created_record(older, 1_000))
        .unwrap();
    seeddesk_atomic_file::write(store.log_path(broken), b"not a chat log\n").unwrap();
    seeddesk_atomic_file::write(store.directory.join("not-a-chat.jsonl.bak"), b"x").unwrap();
    let (entries, unreadable) = restore_stored_chats(&store).unwrap();
    assert_eq!(
        entries.iter().map(ChatEntry::identity).collect::<Vec<_>>(),
        vec![older, newer]
    );
    assert_eq!(entries[1].chat.title(), "newer chat");
    assert_eq!(entries[0].shared.liveness, SharedLiveness::Unknown);
    assert_eq!(
        unreadable.into_iter().collect::<Vec<_>>(),
        vec![broken.to_owned()]
    );

    let legacy_id = "00000000000000000000000000000001";
    let legacy = concat!(
        r#"{"kind":"created","schema":1,"uuid":"00000000000000000000000000000001","chat":1,"#,
        r#""backend":"claude","model":"claude-opus","#,
        r#""branch":"mutator/00000000000000000000000000000001/chat-1","#,
        r#""worktree":"/home/seeddesk/projects/.seeddesk-mutator-worktrees/SeedDesk/chat-1","#,
        r#""base_branch":"agent/example-mainbranch","#,
        r#""base_oid":"1111111111111111111111111111111111111111","#,
        r#""created_unix_ms":1786000000000,"#,
        r#""owner_socket":"g-1-0123456789abcdef0123456789abcdef.sock"}"#,
        "\n",
        r#"{"kind":"user","text":"the first thing this reader ever asked"}"#,
        "\n",
        r#"{"kind":"delta","item":"msg_1#0","text":"and the answer"}"#,
        "\n",
    );
    seeddesk_atomic_file::write(store.log_path(legacy_id), legacy).unwrap();
    let loaded = open_chat_log(&store.log_path(legacy_id)).unwrap().unwrap();
    assert_eq!(
        loaded.header.agent,
        ChatAgent::chosen(AgentModel::ClaudeOpus)
    );
    assert_eq!(loaded.messages.len(), 2);
    assert_eq!(
        legacy_chat_agent(Some(RecordedBackend::Claude), None),
        Some(ChatAgent::chosen(AgentModel::first_offered(
            Backend::Claude
        )))
    );
    assert_eq!(
        legacy_chat_agent(Some(RecordedBackend::RetiredCursor), None),
        Some(ChatAgent::chosen(AgentModel::CursorSol))
    );
    assert_eq!(legacy_chat_agent(None, None), Some(ChatAgent::Mixed));

    // 3. Trimmed chat restore recovers beginning, preserves exact message totals, and tails without double-counting.
    let (_t2, store2) = test_chat_store();
    let trimmed_id = "0000000000000000000000000000003b";
    let mut rec = store2
        .create_recorder(&test_created_record(trimmed_id, 1))
        .unwrap();
    let first = "the first thing the reader ever asked";
    rec.record(&test_user_record(Some("user:first"), first, Some(1)))
        .unwrap();
    for turn in 0..40 {
        rec.record(&test_final_record(
            format!("answer-{turn}"),
            "x".repeat(1024),
            Some(2),
        ))
        .unwrap();
    }
    drop(rec);
    store2
        .write_owner_host(
            trimmed_id,
            &test_host_descriptor(trimmed_id, "i-4242.sock", 4242),
            true,
        )
        .unwrap();
    let (mut entries, _) = restore_stored_chats(&store2).unwrap();
    let entry = &mut entries[0];
    assert!(entry.chat.core.transcript_base > 0);
    assert_eq!(entry.chat.core.transcript_messages_total, 41);
    let (sender, rx) = mpsc::sync_channel(1);
    spawn_transcript_restore(
        trimmed_id.to_owned(),
        entry.shared.tail.path.clone(),
        sender,
    )
    .unwrap();
    let restored_log = rx.recv().unwrap().outcome.unwrap().unwrap();
    let rev_before = entry.chat.layout_revision.get();
    install_restored_transcript(&mut entry.shared, &mut entry.chat, restored_log);
    assert_ne!(entry.chat.layout_revision.get(), rev_before);
    assert_eq!(entry.chat.core.transcript_base, 0);
    assert_eq!(entry.chat.messages[0].text.trim(), first);
    assert_eq!(entry.chat.core.transcript_messages_total, 41);
    assert!(!transcript_projection_is_behind(
        &entry.shared,
        &entry.chat.core
    ));
    let mut rec = store2.open_recorder(trimmed_id).unwrap();
    rec.record(&TranscriptRecord::Final {
        item: "answer-after".to_owned(),
        text: "the newest answer".to_owned(),
        model: None,
        at_unix_ms: Some(3),
    })
    .unwrap();
    drop(rec);
    while tail_shared_chat(&mut entry.shared, &mut entry.chat) {}
    assert_eq!(entry.chat.core.transcript_messages_total, 42);
    assert_eq!(
        entry.chat.messages.last().unwrap().text.trim(),
        "the newest answer"
    );

    // 4. Delta-heavy log beyond bounded poll slice reports behind until complete restore catches up.
    let delta_id = "000000000000000000000000000000c3";
    let mut rec = store2
        .create_recorder(&test_created_record(delta_id, 1))
        .unwrap();
    for turn in 0..3_000 {
        rec.record(&TranscriptRecord::Delta {
            item: format!("answer-{}", turn / 500),
            text: "x".repeat(200),
            model: None,
            at_unix_ms: Some(2),
        })
        .unwrap();
    }
    rec.record(&TranscriptRecord::Mixed {
        from: AgentModel::CodexSol,
    })
    .unwrap();
    rec.record(&TranscriptRecord::User {
        item: Some("user:late".to_owned()),
        text: "late user".to_owned(),
        at_unix_ms: Some(3),
    })
    .unwrap();
    drop(rec);
    let path = store2.log_path(delta_id);
    let bounded = open_chat_log_with_pending_limit(&path, MAX_CHAT_TAIL_READ_BYTES_PER_POLL)
        .unwrap()
        .unwrap();
    let mut entry = shared_entry_from_log(&store2, bounded);
    assert_eq!(entry.chat.core.transcript_base, 0);
    assert!(transcript_projection_is_behind(
        &entry.shared,
        &entry.chat.core
    ));
    assert!(!entry.chat.core.has_agent_input_ever);
    let full = open_chat_log(&path).unwrap().unwrap();
    install_restored_transcript(&mut entry.shared, &mut entry.chat, full);
    assert!(!transcript_projection_is_behind(
        &entry.shared,
        &entry.chat.core
    ));
    assert_eq!(entry.chat.messages.len(), 7);
    assert_eq!(entry.chat.core.agent, ChatAgent::Mixed);
    assert!(entry.chat.core.has_agent_input_ever);

    // 5. Queued message clears once tailed into log; activity journal discovered separately from messages.
    let (_t3, store3) = test_chat_store();
    let qid = "000000000000000000000000000000c4";
    let mut entry = create_entry(&store3, qid, false, None);
    let item = format!("{}abcd", submitted_item_prefix(TEST_GUARDIAN_EPOCH));
    entry.shared.host_queued = vec![queued(&item, "and now the clock")];
    entry.shared.pending_submission =
        Some(pending_submission(TEST_GUARDIAN_EPOCH, "and now the clock"));
    assert!(project_queued_messages(&entry.shared, &mut entry.chat));
    assert_eq!(entry.chat.queued.len(), 1);
    let mut rec = store3.open_recorder(qid).unwrap();
    rec.record(&TranscriptRecord::User {
        item: Some(item),
        text: "and now the clock".to_owned(),
        at_unix_ms: Some(2),
    })
    .unwrap();
    drop(rec);
    assert!(tail_shared_chat(&mut entry.shared, &mut entry.chat));
    assert!(entry.chat.queued.is_empty() && entry.chat.messages.len() == 1);

    let (mut act_rec, _) = store3.open_or_create_activity_recorder(qid).unwrap();
    act_rec
        .record(&ActivityEvent {
            model: AgentModel::ClaudeOpus,
            backend: RecordedBackend::Claude,
            turn: 1,
            call: "0123456789abcdef0123456789abcdef".to_owned(),
            status: ActivityStatus::Started,
            category: Some(ActivityCategory::Inspect),
            tool: Some("inspect".to_owned()),
            summary: Some("Inspecting source".to_owned()),
            command: None,
            command_truncated: false,
            commentary: None,
            target: None,
            result_bytes: None,
            after_transcript_ordinal: Some(0),
            at_unix_ms: 2,
        })
        .unwrap();
    drop(act_rec);
    assert!(tail_shared_chat(&mut entry.shared, &mut entry.chat));
    assert_eq!(entry.chat.activity.total, 1);
    assert_eq!(entry.chat.messages.len(), 1);

    let mut queue = VecDeque::new();
    assert!(queue_transcript_restore(&mut queue, None, "a"));
    assert!(!queue_transcript_restore(&mut queue, None, "a"));
    assert!(!queue_transcript_restore(&mut queue, Some("b"), "b"));
    for i in 0..MAX_QUEUED_TRANSCRIPT_RESTORES * 2 {
        assert!(queue_transcript_restore(
            &mut queue,
            None,
            &format!("chat-{i}")
        ));
    }
    assert_eq!(queue.len(), MAX_QUEUED_TRANSCRIPT_RESTORES);
    assert_eq!(
        queue.back().map(String::as_str),
        Some(format!("chat-{}", MAX_QUEUED_TRANSCRIPT_RESTORES * 2 - 1).as_str())
    );
}

#[test]
fn owner_observation_routing_and_submission_status() {
    type S = SharedSubmissionAction;
    type H = SharedHandoverAction;
    type R = ChatOperationRoute;
    let (_t0, store0) = test_chat_store();
    let mut entry = create_entry(&store0, "00000000000000000000000000000051", false, None);
    entry.chat.input = Editor::with_text("and this is what I wrote after".to_owned());
    let pending = pending_submission(
        "7a7a7a7a-1b1b-4c4c-8d8d-5e5e5e5e5e5e",
        "look at the printing service",
    );
    entry.shared.pending_submission = Some(pending.clone());
    entry.shared.pending_submission_in_flight = true;
    assert!(!take_back_pending_submission(&mut entry, &pending).restored_an_opening());
    assert!(
        entry.shared.pending_submission.is_none() && !entry.shared.pending_submission_in_flight
    );
    assert_eq!(
        entry.chat.input.text(),
        "look at the printing service\n\nand this is what I wrote after"
    );

    // 2. Handover preflight adopts durable stop, bumps sidecar revision, and keeps later handover after confirmed stop.
    let (_t1, store1) = test_chat_store();
    let id_pre = "0000000000000000000000000000001e";
    let owner = test_host_descriptor(id_pre, "i-4242-preflight.sock", 4242);
    let mut entry = create_entry(&store1, id_pre, true, Some(&owner));
    entry.chat.core.status = ChatStatus::Streaming;
    entry.chat.core.background_tasks = 2;
    entry.chat.core.live_subordinate_agents = 2;
    let rev_before = entry.chat.sidecar_revision;
    let explicit_stop = "88888888-9999-4aaa-8bbb-cccccccccccc";
    store1
        .record_host_stop(id_pre, &owner, explicit_stop, [41; 32], true)
        .unwrap();
    assert!(refresh_shared_owner_entry_before_handover(&store1, &mut entry).unwrap());
    assert_ne!(entry.chat.sidecar_revision, rev_before);
    assert_eq!(
        (entry.chat.core.status, entry.chat.core.background_tasks),
        (ChatStatus::Ready, 0)
    );
    assert!(!entry.shared.owner_active && entry.shared.liveness == SharedLiveness::Dormant);
    assert_eq!(
        entry.shared.observed_explicit_stop.as_deref(),
        Some(explicit_stop)
    );

    let (_t2, store2) = test_chat_store();
    let id_stop = "0000000000000000000000000000001f";
    let owner2 = test_host_descriptor(id_stop, "i-4242-confirmed-stop.sock", 4242);
    let mut entry = create_entry(&store2, id_stop, true, Some(&owner2));
    let stop_id = reserve_frontend_host_operation(
        &mut entry.shared.pending_host_operations,
        &ChatHostWireCommand::Stop,
    )
    .unwrap();
    assert!(pending_frontend_operation_blocks_handover(
        &entry.shared.pending_host_operations
    ));
    entry
        .shared
        .pending_host_operations
        .remove(&FrontendHostOperationKind::Stop);
    store2
        .record_host_stop(id_stop, &owner2, &stop_id, [61; 32], true)
        .unwrap();
    project_accepted_frontend_stop(&mut entry, &stop_id);
    assert!(entry.shared.host.is_none() && !entry.shared.owner_active);
    assert_eq!(
        entry.shared.observed_explicit_stop.as_deref(),
        Some(stop_id.as_str())
    );
    assert!(!pending_frontend_operation_blocks_handover(
        &entry.shared.pending_host_operations
    ));
    reserve_frontend_host_operation(
        &mut entry.shared.pending_host_operations,
        &ChatHostWireCommand::Handover {
            text: "start next".to_owned(),
            model: AgentModel::CodexSol,
            fed: 0,
        },
    )
    .unwrap();
    refresh_shared_owner_entry_before_handover(&store2, &mut entry).unwrap();
    assert!(entry
        .shared
        .pending_host_operations
        .contains_key(&FrontendHostOperationKind::Handover));

    let (absent, first, repl) = (
        Path::new(""),
        Path::new("i-4242-first.sock"),
        Path::new("i-4343-replacement.sock"),
    );
    for (queried, current) in [(None, absent), (Some(first), first)] {
        assert!(owner_observation_is_adoptable(
            true, false, true, queried, current
        ));
        for (u, p, r) in [
            (false, false, true),
            (true, true, true),
            (true, false, false),
        ] {
            assert!(!owner_observation_is_adoptable(u, p, r, queried, current));
        }
    }
    for (q, c) in [(None, first), (Some(first), absent), (Some(first), repl)] {
        assert!(!owner_observation_is_adoptable(true, false, true, q, c));
    }

    let (_t3, store3) = test_chat_store();
    let id_ret = "0000000000000000000000000000002f";
    let owner3 = test_host_descriptor(id_ret, "i-4242-ledger.sock", 4242);
    let mut entry = create_entry(&store3, id_ret, true, Some(&owner3));
    let shared = &mut entry.shared;
    let predecessor = shared.host.clone().unwrap();
    reserve_frontend_host_operation(
        &mut shared.pending_host_operations,
        &ChatHostWireCommand::Handover {
            text: "keep".to_owned(),
            model: AgentModel::CodexSol,
            fed: 0,
        },
    )
    .unwrap();
    reserve_frontend_host_operation(
        &mut shared.pending_host_operations,
        &ChatHostWireCommand::Stop,
    )
    .unwrap();
    shared.pending_host_snapshot = true;
    shared.host_revision = 17;
    shared.host_retirement_in_flight = true;
    let replacement_path = store3.directory.join("i-4343-replacement.sock");
    assert!(owner_observation_retires_private_host(
        shared.host.as_ref(),
        &replacement_path,
        true
    ));
    assert!(retire_frontend_private_host(shared));
    assert!(
        shared.host.is_none()
            && !shared.pending_host_snapshot
            && !shared.host_retirement_in_flight
            && shared.host_revision == 0
    );
    assert!(!shared
        .pending_host_operations
        .contains_key(&FrontendHostOperationKind::Stop));
    assert!(shared
        .pending_host_operations
        .contains_key(&FrontendHostOperationKind::Handover));
    let replacement_host = test_host_descriptor(id_ret, "i-4343-replacement.sock", 4343);
    shared.host = Some(replacement_host.clone());
    shared.owner_active = true;
    shared.host_retirement_in_flight = true;
    assert!(!project_host_retirement_response(
        shared,
        &predecessor,
        true
    ));
    assert_eq!(shared.host.as_ref(), Some(&replacement_host));
    assert!(shared.host_retirement_in_flight);
    let matching_socket = PathBuf::from("/state/mutator-chats/i-4242-ledger.sock");
    assert!(!owner_observation_retires_private_host(
        Some(&predecessor),
        &matching_socket,
        true
    ));
    assert!(owner_observation_retires_private_host(
        Some(&predecessor),
        &matching_socket,
        false
    ));
    assert!(owner_observation_completes_archived_host_retirement(
        true,
        true,
        Some(&predecessor),
        &matching_socket,
        false
    ));
    assert!(!owner_observation_completes_archived_host_retirement(
        false,
        true,
        Some(&predecessor),
        &matching_socket,
        false
    ));
    assert!(!owner_observation_completes_archived_host_retirement(
        true,
        true,
        Some(&predecessor),
        Path::new("/state/mutator-chats/i-99-replacement.sock"),
        true,
    ));

    let live = live_ready_liveness();
    let fenced = SharedLiveness::Live {
        status: "ready".to_owned(),
        accepts_handover: true,
        submission_fenced: true,
    };
    let publishing = SharedLiveness::PublicationPending {
        launch_after_publication: true,
        next_retry: seeddesk_core::clock::behaviour(),
        problem: "sync pending".to_owned(),
    };
    let requested = SharedLiveness::PreparedChatPending {
        source_chat: "0123456789abcdef0123456789abcdef".to_owned(),
        request_id: "d0ffb3c2-5e6a-4b7c-8d9e-0f1a2b3c4d5e".to_owned(),
    };
    let (unk, dorm) = (SharedLiveness::Unknown, SharedLiveness::Dormant);
    for (h, a, l, fl, ck, due, exp) in [
        (false, true, &live, false, true, true, S::ProbeOwner),
        (true, true, &live, false, true, true, S::DispatchPrivate),
        (true, true, &fenced, false, true, true, S::ProbeOwner),
        (true, true, &unk, false, true, true, S::ProbeOwner),
        (true, true, &dorm, false, true, true, S::ResumeLocally),
        (false, false, &dorm, false, true, true, S::ResumeLocally),
        (false, true, &live, true, true, true, S::Wait),
        (false, true, &live, false, false, true, S::Wait),
        (false, true, &live, false, true, false, S::Wait),
    ] {
        assert_eq!(shared_submission_action(h, a, l, fl, ck, due), exp);
    }
    assert_eq!(
        submission_host_start_action(true, true, &dorm, false),
        SubmissionHostStartAction::Start {
            prior_incarnation_inactive: true
        }
    );
    assert_eq!(
        submission_host_start_action(true, true, &dorm, true),
        SubmissionHostStartAction::Wait
    );
    for (h, a, l, exp) in [
        (true, true, &unk, R::DispatchPrivate),
        (true, true, &dorm, R::ResumeLocally),
        (true, false, &unk, R::ResumeLocally),
        (false, false, &dorm, R::ResumeLocally),
    ] {
        assert_eq!(chat_operation_route(h, a, l), exp);
    }
    assert!(requested.is_settling() && publishing.is_settling());
    assert!(!unk.is_settling() && !dorm.is_settling() && !live.is_settling());
    for blocked in [&requested, &publishing] {
        for (h, a) in [(false, false), (false, true), (true, false), (true, true)] {
            assert_eq!(
                shared_submission_action(h, a, blocked, false, true, true),
                S::Wait
            );
            assert_eq!(shared_handover_action(h, a, blocked, true), H::Wait);
        }
    }
    assert!(
        publishing.status_line().0.contains("finishing publication")
            && requested.status_line().0.contains("Preparing")
    );
    for (h, a, l, ok, exp) in [
        (false, true, &live, true, H::ProbeOwner),
        (true, true, &live, true, H::DispatchPrivate),
        (true, true, &unk, true, H::DispatchPrivate),
        (true, true, &dorm, true, H::ResumeLocally),
        (false, true, &live, false, H::ProbeOwner),
    ] {
        assert_eq!(shared_handover_action(h, a, l, ok), exp);
    }
    for status in [
        "ready",
        "connecting",
        "waiting",
        "streaming",
        "stalled",
        "failed",
    ] {
        let busy = SharedLiveness::Live {
            status: status.to_owned(),
            accepts_handover: false,
            submission_fenced: false,
        };
        assert_eq!(
            shared_handover_action(false, true, &busy, true),
            H::ProbeOwner
        );
    }

    let mut core = ConversationCore::new(ChatAgent::Mixed);
    core.status = ChatStatus::Ready;
    let mut liveness = live;
    project_accepted_handover(&mut core, &mut liveness, AgentModel::ClaudeOpus);
    assert_eq!(
        (core.voice, &core.status),
        (Some(AgentModel::ClaudeOpus), &ChatStatus::Connecting)
    );
    assert_eq!(
        shared_handover_action(false, true, &liveness, false),
        H::ProbeOwner
    );
    core.background_tasks = 3;
    core.live_subordinate_agents = 2;
    project_accepted_stop(&mut core);
    assert_eq!(
        (
            core.status,
            core.background_tasks,
            core.live_subordinate_agents
        ),
        (ChatStatus::Ready, 0, 0)
    );
    let mut single = ConversationCore::new(ChatAgent::chosen(AgentModel::CodexSol));
    project_accepted_stop(&mut single);
    assert!(matches!(single.status, ChatStatus::Failed(_)));

    let origin = seeddesk_core::clock::behaviour();
    let mut retry = SharedSubmissionRetry::default();
    assert_eq!(retry.failed(origin), SHARED_SUBMISSION_RETRY_INITIAL);
    let deadline = origin + SHARED_SUBMISSION_RETRY_INITIAL;
    assert!(
        !retry.ready(origin)
            && !retry.ready(deadline - Duration::from_nanos(1))
            && retry.ready(deadline)
    );
    for failure in 0..=32 {
        let delay = shared_submission_retry_delay(failure);
        assert!(delay <= SHARED_SUBMISSION_RETRY_MAX && !retry_delay_phrase(delay).contains("ms"));
    }
    assert_eq!(
        shared_submission_retry_delay(u32::MAX),
        SHARED_SUBMISSION_RETRY_MAX
    );
    assert_eq!(retry_delay_phrase(Duration::from_millis(999)), "a moment");
    assert_eq!(retry_delay_phrase(Duration::from_secs(1)), "1 second");
    assert_eq!(
        retry_delay_phrase(SHARED_SUBMISSION_RETRY_MAX),
        "30 seconds"
    );

    let mut warn = SharedSubmissionRetry::default();
    assert_eq!(warn.status_line(origin).0, "Sending your message…");
    warn.failed(origin);
    warn.failed(origin + Duration::from_secs(10));
    warn.retry_now(origin + Duration::from_secs(20));
    warn.wait_for_provider_exit(origin + Duration::from_secs(25));
    assert!(!warn.refresh_status(origin + Duration::from_secs(29)));
    assert!(warn.refresh_status(origin + Duration::from_secs(30)));
    assert!(warn
        .status_line(origin + Duration::from_secs(30))
        .0
        .contains("saved; retrying"));
    assert!(!warn.refresh_status(origin + Duration::from_secs(31)));
    warn.reset();
    assert!(warn.ready(origin));

    let (_tmp, store) = test_chat_store();
    let mut entry = create_entry(&store, "00000000000000000000000000000075", false, None);
    let before = entry.status_line(now_unix_ms()).0;
    entry.shared.pending_submission = Some(pending_submission(TEST_GUARDIAN_EPOCH, "one message"));
    entry.shared.pending_submission_retry.failed(origin);
    assert_eq!(entry.status_line(now_unix_ms()).0, "Sending your message…");
    entry.shared.host_start_pending = true;
    assert!(entry
        .status_line(now_unix_ms())
        .0
        .contains("Starting this chat"));
    entry.shared.pending_submission_retry.reset();
    entry
        .shared
        .pending_submission_retry
        .failed(origin - Duration::from_secs(31));
    assert!(entry
        .status_line(now_unix_ms())
        .0
        .contains("saved; retrying"));
    entry.shared.host_start_pending = false;
    entry.shared.pending_submission_retry.reset();
    entry.shared.pending_submission = None;
    assert_eq!(entry.status_line(now_unix_ms()).0, before);
    assert!(entry.chat.messages.is_empty());
}
