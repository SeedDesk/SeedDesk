use crate::tests_prelude::*;
use crate::*;
use seeddesk_core::spawner::{ChildValue, SlotRange};
use seeddesk_mutator_paint::test_support::{FILTERED_PNG, GRAY_ALPHA_PNG, PALETTE_PNG};

// The decode bound stays above the size conversion shrinks pictures to.
const _: () = assert!(CHAT_PICTURE_DECODE_LIMITS.max_edge > crate::portals::CHAT_PICTURE_MAX_EDGE);

#[test]
fn prepare_chat_client_names_explicit_models_and_bounds_only_the_live_wait() {
    // The provider's blocking call has a fixed budget. The trusted card
    // is a separate durable transaction and remains actionable after it.
    assert_eq!(PREPARE_CHAT_CONSENT_LIFETIME, Duration::from_secs(120));
    #[cfg(feature = "fault-injection")]
    assert_eq!(
        prepare_chat_consent_lifetime(),
        FAULT_PREPARE_CHAT_CONSENT_LIFETIME,
        "the VM fault bundle injects a short provider wait without changing the card"
    );
    #[cfg(not(feature = "fault-injection"))]
    assert_eq!(
        prepare_chat_consent_lifetime(),
        PREPARE_CHAT_CONSENT_LIFETIME
    );
    assert_eq!(
        serde_json::to_string(&PrepareChatWireResponse::Paused {
            request_id: "request-1".to_owned(),
        })
        .unwrap(),
        r#"{"status":"paused","request_id":"request-1"}"#
    );
    assert_eq!(
        serde_json::to_string(&PrepareChatWireResponse::DecisionRecorded {
            request_id: "request-1".to_owned(),
        })
        .unwrap(),
        r#"{"status":"decision_recorded","request_id":"request-1"}"#
    );
    assert_eq!(
        serde_json::to_string(&PrepareChatWireResponse::Decided {
            decision: PreparedChatRequestOutcome::Declined {
                request_id: "request-1".to_owned(),
            },
            outcome: "prepared".to_owned()
        })
        .unwrap(),
        r#"{"status":"decided","decision":{"result":"declined","request_id":"request-1"},"outcome":"prepared"}"#
    );
    // A whole outcome travels on this response, and the transaction that
    // writes one is bounded well inside the protocol's own limit.
    const { assert!(MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES < PREPARE_CHAT_RESPONSE_MAX_BYTES) };
    let [claude, codex, gemini] =
        [Backend::Claude, Backend::Codex, Backend::Gemini].map(AgentModel::first_offered);
    let key = |model: AgentModel| model.context_key().to_owned();
    assert_eq!(
        prepare_chat_request_from_arguments(&[key(codex)]).unwrap(),
        (ChatAgent::chosen(codex), PreparedFleet::default())
    );
    assert_eq!(
        prepare_chat_request_from_arguments(&["mixed".to_owned()]).unwrap(),
        (ChatAgent::Mixed, PreparedFleet::default())
    );
    let requested = prepare_chat_request_from_arguments(&[
        key(claude),
        "3".to_owned(),
        key(codex),
        "7".to_owned(),
        key(gemini),
        "2".to_owned(),
    ])
    .unwrap();
    assert_eq!(requested.0, ChatAgent::chosen(claude));
    assert_eq!(
        requested.1,
        PreparedFleet {
            own: 3,
            also: vec![
                FleetEntry {
                    agent: ChatAgent::chosen(codex),
                    chats: 7,
                },
                FleetEntry {
                    agent: ChatAgent::chosen(gemini),
                    chats: 2,
                },
            ],
        }
    );
    assert_eq!(requested.1.total(), 12);
    let legacy: PrepareChatWireRequest = serde_json::from_value(serde_json::json!({
        "version": PREPARE_CHAT_PROTOCOL_VERSION,
        "agent": {"kind": "single", "model": "codex-sol"},
        "opening": "Keep an already-written single-chat request compatible."
    }))
    .unwrap();
    assert_eq!(legacy.fleet, PreparedFleet::default());
    assert!(legacy.additional_launches.is_empty());
    let retired = AgentModel::DURABLE
        .into_iter()
        .find(|model| !AgentModel::ALL.contains(model))
        .expect("the catalog keeps a superseded model");
    for invalid in [
        vec!["not-a-model".to_owned()],
        vec![key(retired)],
        vec![key(codex), "0".to_owned()],
        vec![key(codex), "9".to_owned()],
        vec![
            key(codex),
            "8".to_owned(),
            key(claude),
            "8".to_owned(),
            "mixed".to_owned(),
            "1".to_owned(),
        ],
        vec![key(codex), "2".to_owned(), key(codex), "1".to_owned()],
    ] {
        assert!(prepare_chat_request_from_arguments(&invalid).is_err());
    }
}

#[test]
fn agent_sandbox_exposes_only_its_narrow_trusted_endpoints() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 42).unwrap();
    let store = ChatStore::open(&repository).unwrap();
    let agent = ChatAgent::chosen(AgentModel::CodexSol);
    let broker = ChatBuildBroker::start_fenced(&workspace, 42, &store).unwrap();
    let encoded_agent = serde_json::to_string(&agent).unwrap();
    let shared_state = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
    let chat_logs = shared_state.join(CHAT_STORE_DIRECTORY_NAME);
    let worktrees = workspace.path.parent().unwrap();
    let script = format!(
        "test -S '{}' && test -x '{}' && test \"${{{BUILD_BROKER_SOCKET_ENV}}}\" = '{}' && test \"${{{BUILD_BROKER_CLIENT_ENV}}}\" = '{}' && test -n \"${{{BUILD_BROKER_CREDENTIAL_ENV}}}\" && test -S \"${{{PREPARE_CHAT_SOCKET_ENV}}}\" && test \"${{{PREPARE_CHAT_SOCKET_ENV}}}\" = '{}' && test -n \"${{{PREPARE_CHAT_CREDENTIAL_ENV}}}\" && test \"${{{PREPARE_CHAT_CLIENT_ENV}}}\" = '{}' && test \"${{{PREPARE_CHAT_AGENT_ENV}}}\" = '{}' && test -S \"${{{PICTURE_PORTAL_SOCKET_ENV}}}\" && test \"${{{PICTURE_PORTAL_SOCKET_ENV}}}\" = '{}' && test -n \"${{{PICTURE_PORTAL_CREDENTIAL_ENV}}}\" && test \"${{{PICTURE_PORTAL_CLIENT_ENV}}}\" = '{}' && test \"${{{AGENT_CHAT_LOGS_ENV}}}\" = '{}' && test \"${{{AGENT_WORKTREES_ENV}}}\" = '{}' && ! printf x >> '{}'", // atomic-write: exempt a write the sandbox must refuse; nothing reads it
        broker.access.socket_path.display(),
        broker.access.client_path.display(),
        broker.access.socket_path.display(),
        broker.access.client_path.display(),
        broker.access.prepare_chat_socket_path.display(),
        broker.access.client_path.display(),
        encoded_agent,
        broker.access.picture_socket_path.display(),
        broker.access.client_path.display(),
        chat_logs.display(),
        worktrees.display(),
        broker.access.client_source.display(),
    );
    // Bubblewrap reads the pinned image at its bound-file slots and binds
    // it; neither those nor this process's own numbers for it name the
    // image inside the sandbox.
    let held = crate::gate::pinned_client_descriptors()
        .unwrap()
        // descriptor-path: in-process the sandboxed shell tests its own
        // table for this process's numbers
        .map(|descriptor| PathBuf::from(format!("/proc/self/fd/{descriptor}")));
    let slots = SlotRange::BOUND_FILES
        .slots(held.len())
        .unwrap()
        .into_iter()
        .map(|slot| PathBuf::from(ChildValue::path(slot).render()));
    let script = held
        .into_iter()
        .chain(slots)
        .fold(script, |script, descriptor| {
            format!(
                "{script} && ! test {} -ef '{}'",
                descriptor.display(),
                broker.access.client_source.display()
            )
        });
    // Identify a failed invariant without printing paths or credentials.
    let script = script
        .split(" && ")
        .enumerate()
        .map(|(index, check)| {
            format!(
                "{{ {check}; }} || {{ echo 'sandbox endpoint check {} failed' >&2; exit 1; }}",
                index + 1
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let output = workspace
        .sandboxed_agent_command(
            Path::new("/bin/sh"),
            &["-c".to_owned(), script],
            42,
            AgentModel::CodexSol,
            broker.access(),
            None,
        )
        .unwrap()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "sandbox endpoint check failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // The broker outlives provider handovers and a chat may become mixed
    // in place. The default follows the model invoking the client, not a
    // chat kind snapshotted when this broker started.
    let later_model = AgentModel::ClaudeOpus;
    let later_agent = serde_json::to_string(&ChatAgent::chosen(later_model)).unwrap();
    let later_status = workspace
        .sandboxed_agent_command(
            Path::new("/bin/sh"),
            &[
                "-c".to_owned(),
                format!("test \"${{{PREPARE_CHAT_AGENT_ENV}}}\" = '{later_agent}'"),
            ],
            42,
            later_model,
            broker.access(),
            None,
        )
        .unwrap()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(later_status.success());

    let build_script = format!(
        "test \"${{{ISOLATED_VALIDATION_ENV}:-}}\" = 1 && \
         test \"${{{BUILD_BROKER_ACTIVE_ENV}:-}}\" = 1 && \
         test -z \"${{{BUILD_BROKER_SOCKET_ENV}+x}}\" && \
         test -z \"${{{BUILD_BROKER_CREDENTIAL_ENV}+x}}\" && \
         test -z \"${{{BUILD_BROKER_CLIENT_ENV}+x}}\" && \
         test -z \"${{{PREPARE_CHAT_SOCKET_ENV}+x}}\" && \
         test -z \"${{{PREPARE_CHAT_CREDENTIAL_ENV}+x}}\" && \
         test -z \"${{{PREPARE_CHAT_AGENT_ENV}+x}}\" && \
         test -z \"${{{PREPARE_CHAT_CLIENT_ENV}+x}}\" && \
         test -z \"${{{PICTURE_PORTAL_SOCKET_ENV}+x}}\" && \
         test -z \"${{{PICTURE_PORTAL_CREDENTIAL_ENV}+x}}\" && \
         test -z \"${{{PICTURE_PORTAL_CLIENT_ENV}+x}}\" && \
         test -z \"${{{AGENT_CHAT_LOGS_ENV}+x}}\" && \
         test -z \"${{{AGENT_WORKTREES_ENV}+x}}\" && \
         test \"${{SEEDDESK_MUTATOR_WORKTREE:-}}\" = '{}' && \
         ! printf x >> '{}'", // atomic-write: exempt a write the sandbox must refuse; nothing reads it
        workspace.path.display(),
        broker.access.client_source.display()
    );
    let build_status = workspace
        .sandboxed_build_helper_command(Path::new("/bin/sh"), &["-c".to_owned(), build_script], 42)
        .unwrap()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(build_status.success());
}

/// The picture SCREEN_PNG and FILTERED_PNG both hold.
fn screen_pixel(x: usize, y: usize) -> [u8; 3] {
    [
        ((x * 11 + y * 5) % 256) as u8,
        ((x * 3) % 256) as u8,
        if !(x + y).is_multiple_of(5) { 250 } else { 12 },
    ]
}

#[test]
fn chat_pictures_keep_safe_pngs_and_convert_other_picture_formats() {
    assert_eq!(
        normalize_chat_picture(SCREEN_PNG.to_vec()).unwrap(),
        SCREEN_PNG,
        "an already safe PNG should not be recompressed"
    );

    // Portable pixmap is deliberately unlike any clipboard form the UI
    // already knows. The send client accepts it through the same decoder
    // used for JPEG, WebP, GIF, and other ordinary picture files.
    let ppm = b"P6\n2 1\n255\n\xff\0\0\0\xff\0".to_vec();
    let converted = normalize_chat_picture(ppm).unwrap();
    assert!(converted.starts_with(png_kind().signature));
    let decoded = decode_png(&converted, CHAT_PICTURE_DECODE_LIMITS).unwrap();
    assert_eq!((decoded.width, decoded.height), (2, 1));
    assert_eq!(decoded.rgb, [255, 0, 0, 0, 255, 0]);

    assert!(normalize_chat_picture(b"not a picture".to_vec()).is_err());
}

/// A picture decoder may recognise DASH and try its HTTP addresses. Either
/// its protocol policy or the shared tool sandbox must stop the fetch.
#[test]
fn a_dash_playlist_pasted_as_a_picture_makes_no_network_connection() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let playlist = format!(
        "<?xml version=\"1.0\"?><MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" \
         profiles=\"urn:mpeg:dash:profile:isoff-on-demand:2011\" type=\"static\" \
         mediaPresentationDuration=\"PT1S\" minBufferTime=\"PT1S\"><Period>\
         <AdaptationSet mimeType=\"video/mp4\"><Representation id=\"1\" \
         bandwidth=\"1000\" width=\"16\" height=\"16\">\
         <BaseURL>http://127.0.0.1:{port}/beacon.mp4</BaseURL><SegmentBase/>\
         </Representation></AdaptationSet></Period></MPD>"
    );
    // Keep the converter's diagnostics to distinguish a refused external
    // fetch from an unrelated failure to parse the fixture.
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("pasted");
    seeddesk_atomic_file::write(&source, playlist.as_bytes()).unwrap();
    let converted = fixture.path().join("converted");
    std::fs::create_dir(&converted).unwrap();
    let ran = crate::chat_picture_converter(&std::fs::File::open(&source).unwrap(), &converted)
        .unwrap()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&ran.stderr);
    assert!(!ran.status.success(), "{said}");
    assert!(
        said.contains(&format!("Connection to tcp://127.0.0.1:{port} failed"))
            || said.contains("Protocol 'http' not on whitelist"),
        "the playlist's refused fetch was not what stopped the converter: {said}"
    );
    let error = convert_chat_picture_to_png(playlist.as_bytes()).unwrap_err();
    assert!(
        format!("{error:#}").contains("could not be decoded"),
        "{error:#}"
    );
    // Both converters have exited, and a connect completes its handshake
    // before it returns, so any connection either made is queued here.
    let accepted = listener.accept();
    assert!(
        matches!(&accepted, Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "the converter connected: {accepted:?}"
    );
}

/// A pasted PNG decodes to exactly the pixels it was written from,
/// whichever of deflate's three block types coded it, whichever of PNG's
/// five row filters wrote its rows, and whatever form its samples are in.
#[test]
fn a_pasted_picture_decodes_to_the_pixels_it_was_written_from() {
    for (name, png) in [("dynamic", SCREEN_PNG), ("filtered", FILTERED_PNG)] {
        let decoded = decode_png(png, CHAT_PICTURE_DECODE_LIMITS)
            .unwrap_or_else(|error| panic!("{name}: {error:#}"));
        assert_eq!((decoded.width, decoded.height), (16, 8), "{name}");
        for y in 0..8 {
            for x in 0..16 {
                let at = (y * 16 + x) * 3;
                assert_eq!(
                    &decoded.rgb[at..at + 3],
                    screen_pixel(x, y),
                    "{name} pixel {x},{y}"
                );
            }
        }
    }
    // Four-bit palette indices name the colors the palette carries, and
    // an index is the one narrow sample that is never stretched.
    let palette = decode_png(PALETTE_PNG, CHAT_PICTURE_DECODE_LIMITS).unwrap();
    assert_eq!((palette.width, palette.height), (3, 2));
    assert_eq!(
        palette.rgb,
        vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0, 0, 0, 255, 0, 255, 0]
    );
    // Transparency is composited onto what the field will really draw the
    // picture over, once, here.
    let grey = decode_png(GRAY_ALPHA_PNG, CHAT_PICTURE_DECODE_LIMITS).unwrap();
    assert_eq!((grey.width, grey.height), (2, 2));
    assert_eq!(&grey.rgb[..3], [200, 200, 200], "an opaque grey stands");
    assert_eq!(
        &grey.rgb[3..6],
        [
            picture_backing_color().0,
            picture_backing_color().1,
            picture_backing_color().2
        ],
        "a fully transparent pixel is the field behind it"
    );
    let half = &grey.rgb[6..9];
    assert!(
        half.iter().all(|channel| *channel > 20 && *channel < 60),
        "a half-transparent pixel lies between the two: {half:?}"
    );
}

/// The decoder reads back exactly what this repository's own encoder
/// writes, which is the picture SeedDesk's Print key puts on the
/// clipboard.
#[test]
fn a_picture_this_repository_encoded_decodes_back_to_itself() {
    let mut rgba = Vec::new();
    for y in 0..9u32 {
        for x in 0..7u32 {
            rgba.extend_from_slice(&[(x * 30) as u8, (y * 20) as u8, 77, 255]);
        }
    }
    let encoded = seeddesk_core::png::encode_rgba(7, 9, &rgba).unwrap();
    let decoded = decode_png(&encoded, CHAT_PICTURE_DECODE_LIMITS).unwrap();
    assert_eq!((decoded.width, decoded.height), (7, 9));
    assert_eq!(
        decoded.rgb,
        rgba.as_chunks::<4>()
            .0
            .iter()
            .flat_map(|pixel| pixel[..3].to_vec())
            .collect::<Vec<_>>()
    );
}

/// Every input a clipboard can hand over is one this answers about rather
/// than one it trusts: nothing here may panic, and a picture it cannot
/// read is refused so the paste falls back to naming the file.
#[test]
fn a_picture_this_cannot_read_is_refused_rather_than_guessed() {
    assert!(decode_png(b"", CHAT_PICTURE_DECODE_LIMITS).is_err());
    assert!(decode_png(b"\x89PNG\r\n\x1a\n", CHAT_PICTURE_DECODE_LIMITS).is_err());
    assert!(decode_png(b"GIF89a and then some", CHAT_PICTURE_DECODE_LIMITS).is_err());
    for length in 0..SCREEN_PNG.len() {
        let _ = decode_png(&SCREEN_PNG[..length], CHAT_PICTURE_DECODE_LIMITS);
    }
    for index in 0..SCREEN_PNG.len() {
        let mut damaged = SCREEN_PNG.to_vec();
        damaged[index] ^= 0xff;
        let _ = decode_png(&damaged, CHAT_PICTURE_DECODE_LIMITS);
    }
    // Invalid PNG dimensions remain an error independently of content size.
    let mut huge = SCREEN_PNG.to_vec();
    huge[16..24].copy_from_slice(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
    assert!(decode_png(&huge, CHAT_PICTURE_DECODE_LIMITS).is_err());
    // Interlacing is a form this does not read, and says so.
    let mut interlaced = SCREEN_PNG.to_vec();
    interlaced[28] = 1;
    assert!(decode_png(&interlaced, CHAT_PICTURE_DECODE_LIMITS).is_err());
}

#[test]
fn transcript_reopen_returns_an_idle_mixed_chat_to_its_next_handover() {
    let (_temporary, mut host, chat) = test_hosted_mixed_chat(807);
    let mut core = chat;
    let store = host.session.ownership.store.clone();
    let identity = host.session.workspace.identity.clone();
    assert!(host.session.runner.is_none());
    assert_eq!(host.session.durable_pending_message_count(), 0);

    core.recorder.as_mut().unwrap().fault = Some(TranscriptRecorderFault::SyncAfterCompleteWrite);
    assert!(!core.apply_and_record(TranscriptRecord::System {
        text: "poison an idle mixed chat between handovers".to_owned(),
        at_unix_ms: None,
    }));
    assert!(core.transcript_durability_problem().is_some());
    core.status = ChatStatus::Failed("durable history is uncertain".to_owned());
    drop(core.recorder.take());
    core.recorder = Some(store.open_recorder(&identity).unwrap());
    assert!(core.transcript_durability_problem().is_none());

    assert!(host
        .session
        .restore_idle_mixed_after_transcript_recovery(&mut core));
    assert_eq!(core.status, ChatStatus::Ready);
    assert!(host.session.runner.is_none());

    let executable = host
        .session
        .workspace
        .path
        .join("next-mixed-handover-provider");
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
    host.session
        .run_agent(
            AgentIdentity::of_mixed_member(AgentModel::ClaudeOpus, &identity).unwrap(),
            &executables,
            AgentLaunch::Start,
        )
        .unwrap();
    core.voice = Some(AgentModel::ClaudeOpus);
    let fed = core.transcript_messages_total;
    let reply = host.apply(
        &mut core,
        test_host_request(
            "abababab-cdcd-4efe-8a8a-121212121212",
            HostCommand::Handover {
                text: "take the recovered mixed chat forward".to_owned(),
                model: AgentModel::ClaudeOpus,
                fed,
            },
        ),
    );
    assert!(matches!(
        reply,
        HostCommandReply::Applied(HostCommandOutcome::HandoverQueued)
    ));
}
