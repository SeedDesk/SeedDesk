//! Tests the real out-of-process guardian supervising its window and chat hosts across
//! window/guardian kills over the same repository (harness in frontend/headless/guardian.rs).
//! Covers the VM lifecycle and mutator-continuity scenarios without needing a VM.

use super::hosted::{codex_answer, parent_of};
use super::*;
use crate::frontend::headless::guardian::{
    children_of, descendants_of, process_runs, GuardedRepository, GuardianProcess, RemoteWindow,
    WindowCondition,
};
use crate::frontend::headless::{newest_exchanged, HeadlessMutator};

fn claude_answer(said: &str) -> String {
    format!("Hello from Claude. You sent {said}.")
}

fn gemini_answer(said: &str) -> String {
    format!("Hello from Gemini. You sent {said}.")
}

fn diagnostics(guardian: &GuardianProcess) -> String {
    format!("{}{}", guardian.log(), guardian.host_log())
}

fn frontend_lines(guardian: &GuardianProcess, event: &str) -> Vec<String> {
    guardian.log_lines(&format!(
        "mutator_frontend_{event} guardian_pid={}",
        guardian.pid
    ))
}

fn announced_restart(guardian: &GuardianProcess, crashes: usize) -> Duration {
    guardian.await_log("a window's death", |log| {
        log.matches(&format!(
            "mutator_frontend_crashed guardian_pid={}",
            guardian.pid
        ))
        .count()
            == crashes
    });
    let line = frontend_lines(guardian, "crashed")
        .pop()
        .expect("the crash line");
    assert!(
        line.contains(" status=signal: 9 (SIGKILL) "),
        "the guardian did not see its window killed: {line}"
    );
    let milliseconds = line
        .rsplit_once(" restart_ms=")
        .and_then(|(_, delay)| delay.trim().parse::<u64>().ok())
        .unwrap_or_else(|| panic!("the crash line names no delay: {line}"));
    Duration::from_millis(milliseconds)
}

fn await_forest_gone(forest: &[u32], guard: std::time::Instant) {
    for pid in forest {
        if let Ok(Some(process)) = seeddesk_wait::Process::pin(*pid) {
            let _ = process.wait(&|| seeddesk_test_seal::hang_guard::remaining(guard));
        }
    }
}

/// Kills window and returns its replacement only after advancing behaviour time by the announced
/// backoff delay. Nudging the session clock before advancing proves the guardian is waiting on
/// behaviour time rather than real time or having spawned early.
fn kill_and_replace(
    repository: &GuardedRepository,
    guardian: &mut GuardianProcess,
    window: RemoteWindow,
    crashes: usize,
) -> (Duration, RemoteWindow) {
    let killed = window.pid;
    let started = frontend_lines(guardian, "started").len();
    window.kill();
    let delay = announced_restart(guardian, crashes);
    assert!(!process_runs(killed), "the killed window is still running");
    // Nudging the session's clock wakes the guardian's backoff, which looks
    // again and goes on waiting; a guardian that waited out real time would
    // never look at the session's clock at all.
    let watch = crate::tests_prelude::test_deadline(Duration::from_secs(60));
    assert!(
        repository
            .clock()
            .still_waiting_on(crate::guardian::FRONTEND_RESTART_BACKOFF, &|| {
                seeddesk_test_seal::hang_guard::remaining(watch)
            }),
        "the guardian does not wait out its restart backoff on the session's clock"
    );
    assert!(
        frontend_lines(guardian, "started").len() == started && !guardian.window_waiting(),
        "the guardian started a replacement before its restart delay had passed on the \
         session's clock"
    );
    repository.advance(delay);
    let replacement = guardian.window();
    assert_ne!(replacement.pid, killed);
    assert_eq!(
        parent_of(replacement.pid),
        guardian.pid,
        "the replacement is not the guardian's own child"
    );
    assert!(guardian.runs(), "losing its window took the guardian");
    // The guardian writes its lines on a thread of its own, so its account
    // of the start may trail the window it started.
    guardian.await_log("the replacement's start", |log| {
        log.contains(&format!(
            "mutator_frontend_started guardian_pid={} frontend_pid={}",
            guardian.pid, replacement.pid
        ))
    });
    assert_eq!(
        frontend_lines(guardian, "started").len(),
        started + 1,
        "the guardian did not start exactly one replacement"
    );
    (delay, replacement)
}

fn await_restored(guardian: &GuardianProcess, window: &RemoteWindow, identity: &str) -> usize {
    let line = format!(
        "mutator_frontend_active_chat_restored chat={identity} frontend_pid={}",
        window.pid
    );
    guardian.await_log("the replacement's reopened chat", |log| log.contains(&line));
    let restored = guardian.log_lines(&format!(
        "mutator_frontend_active_chat_restored chat={identity}"
    ));
    assert_eq!(
        restored.iter().filter(|said| **said == line).count(),
        1,
        "the window reopened the chat more than once"
    );
    restored.len()
}

/// A window-controlling chat keeps its host when the Mutator closes and exits with its grant; badge
/// presses open it immediately when open or once on the next window when closed (never replayed),
/// and renames update the badge.
#[test]
fn a_kept_chats_badge_opens_it_once_in_a_new_window_and_its_host_ends_with_the_grant() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut repository = GuardedRepository::new(temporary, repository, &[Backend::Codex]);
    let broker = repository.share_windows();
    let mut first = repository.start_guardian();
    let mut window = first.window();
    let [other, shared] = ["One", "Two"].map(|said| {
        chat_with_a_first_turn(
            &mut window,
            &repository,
            AgentModel::first_offered(Backend::Codex),
            said,
            codex_answer(said),
        )
    });
    let step = Duration::from_millis(500);
    let controls = || WindowCondition::Controls {
        identity: shared.clone(),
    };
    let open = || WindowCondition::Open {
        identity: shared.clone(),
        draft: String::new(),
    };
    window.take_over(&repository);
    window.run_until_time_passes(&repository, "the grant to stand", step, controls);
    window.rename("Scene film");
    window.run_until_time_passes(&repository, "the new name on the badge", step, controls);

    window.select(&other);
    broker.press_badge();
    window.run_until_time_passes(&repository, "the pressed chat", step, open);
    await_answered_badge(&first, &shared, 1);
    window.select(&other);

    drop(window);
    first.await_log("the window's end", |log| {
        log.contains(&format!(
            "mutator_frontend_detached guardian_pid={}",
            first.pid
        ))
    });
    let retired =
        |identity: &str| format!("mutator_chat_host_detached_retirement_requested chat={identity}");

    broker.press_badge();
    broker.await_polled(&repository);
    let mut second = repository.start_guardian();
    let mut window = second.window();
    window.run_until_time_passes(&repository, "the pressed chat", step, open);
    await_answered_badge(&first, &shared, 2);
    window.select(&other);
    drop(window);

    let mut third = repository.start_guardian();
    let mut window = third.window();
    window.run_until_time_passes(&repository, "the grant to be seen", step, controls);
    assert_ne!(
        window.status().active.as_deref(),
        Some(shared.as_str()),
        "a press that was answered opened the chat again"
    );
    assert!(
        !first.log().contains(&retired(&shared)),
        "the controlling chat's host did not outlive the window"
    );
    broker.close_shared_window();
    window.pass_time_until(&repository, "the kept host's end", step, || {
        first.log().contains(&format!(
            "mutator_guardian_quiescent guardian_pid={}",
            first.pid
        ))
    });
    let log = first.log();
    for identity in [&other, &shared] {
        assert!(
            log.contains(&retired(identity)),
            "the guardian ended without retiring a host it kept: {log}"
        );
    }
    assert_ne!(
        window.status().active.as_deref(),
        Some(shared.as_str()),
        "a grant that ended opened its chat"
    );
}

fn await_answered_badge(guardian: &GuardianProcess, identity: &str, presses: u64) {
    let line = format!("mutator_window_badge_answered chat={identity} presses={presses}");
    guardian.await_host_log("that the badge press was answered", |log| {
        log.contains(&line)
    });
}

/// Killing the window replaces only the window (keeping the guardian), reopening the active chat
/// and its checkpointed draft without starting it. Replacement waits on a behaviour-time backoff:
/// lifetimes under 30s double the delay, while 30s+ resets it.
#[test]
fn a_window_killed_under_its_guardian_is_replaced_and_reopens_its_chat() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut repository = GuardedRepository::new(temporary, repository, &[Backend::Codex]);
    let store = repository.store();
    let mut guardian = repository.start_guardian();
    let guardian = &mut guardian;
    let mut window = guardian.window();
    assert_eq!(parent_of(window.pid), guardian.pid);
    guardian.await_log("the first window's start", |log| {
        log.contains(&format!(
            "mutator_frontend_started guardian_pid={} frontend_pid={}",
            guardian.pid, window.pid
        ))
    });

    let identity = window.new_chat(AgentModel::first_offered(Backend::Codex));
    window.type_text("Survived");
    window.run_until(WindowCondition::DraftCheckpointed {
        identity: identity.clone(),
        text: "Survived".to_owned(),
    });
    let unstarted = || {
        !store.read_chat_workspace_materialized(&identity).unwrap()
            && store.read_chat_prepared(&identity).is_empty()
    };
    assert!(unstarted(), "writing a draft started the chat");

    let first = window.pid;
    let (delay, mut window) = kill_and_replace(&repository, guardian, window, 1);
    assert_eq!(delay, Duration::from_millis(100));
    window.run_until(WindowCondition::Open {
        identity: identity.clone(),
        draft: "Survived".to_owned(),
    });
    assert_eq!(
        await_restored(guardian, &window, &identity),
        1,
        "the dead window reopened a chat too"
    );
    assert!(!process_runs(first));
    let status = window.status();
    assert_eq!(
        (
            status.active.as_deref(),
            status.draft.as_str(),
            status.notice
        ),
        (Some(identity.as_str()), "Survived", None),
        "the replacement did not stand where the dead window stood"
    );
    assert_eq!(status.listed, std::slice::from_ref(&identity));
    assert_eq!(frontend_lines(guardian, "crashed").len(), 1);
    assert!(unstarted(), "replacing the window started the chat");

    let (delay, mut window) = kill_and_replace(&repository, guardian, window, 2);
    assert_eq!(delay, Duration::from_millis(200));
    window.run_until(WindowCondition::Open {
        identity: identity.clone(),
        draft: "Survived".to_owned(),
    });
    assert_eq!(await_restored(guardian, &window, &identity), 2);
    repository.advance(Duration::from_secs(30));
    let (delay, mut window) = kill_and_replace(&repository, guardian, window, 3);
    assert_eq!(delay, Duration::from_millis(100));
    window.run_until(WindowCondition::Open {
        identity: identity.clone(),
        draft: "Survived".to_owned(),
    });
    assert_eq!(await_restored(guardian, &window, &identity), 3);
    assert!(guardian.runs());
    assert!(unstarted(), "replacing the window started the chat");
}

fn records(store: &ChatStore, identity: &str) -> Vec<serde_json::Value> {
    let path = store.log_path(identity);
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("a transcript record"))
        .collect()
}

fn users(store: &ChatStore, identity: &str) -> usize {
    records(store, identity)
        .iter()
        .filter(|record| record["kind"] == "user")
        .count()
}

fn owner(store: &ChatStore, identity: &str) -> serde_json::Value {
    let path = store.directory.join(format!("{identity}.owner"));
    serde_json::from_slice(
        &fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display())),
    )
    .expect("an owner record")
}

fn owned_by(owner: &serde_json::Value, identity: &str, guardian: u32) -> bool {
    let host = &owner["host"];
    let socket = host["ipc_socket_name"].as_str().unwrap_or_default();
    let token = socket
        .strip_prefix(&format!("i-{guardian}-"))
        .and_then(|rest| rest.strip_suffix(".sock"))
        .unwrap_or_default();
    owner["schema"] == 2
        && owner["active"] == true
        && host["identity"] == identity
        && host["guardian_epoch"]
            .as_str()
            .and_then(|epoch| uuid::Uuid::try_parse(epoch).ok())
            .is_some()
        && host["host_nonce"]
            .as_str()
            .is_some_and(|nonce| !nonce.is_empty() && nonce.chars().all(|c| c.is_ascii_hexdigit()))
        && !token.is_empty()
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && host["host_pid"].as_u64().is_some_and(|pid| pid > 0)
}

fn host_of(store: &ChatStore, identity: &str) -> u32 {
    owner(store, identity)["host"]["host_pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .expect("an owner names its host")
}

fn provider_below(host: u32, script: &str) -> u32 {
    descendants_of(host)
        .into_iter()
        .find(|pid| {
            fs::read(format!("/proc/{pid}/cmdline"))
                .is_ok_and(|cmdline| String::from_utf8_lossy(&cmdline).contains(script))
        })
        .unwrap_or_else(|| panic!("host {host} runs no {script}"))
}

/// Starts a chat on `model` in `window` and has its first exchange: the
/// first Enter prepares what was typed, the empty second one sends it.
fn chat_with_a_first_turn(
    window: &mut RemoteWindow,
    repository: &GuardedRepository,
    model: AgentModel,
    said: &str,
    answer: String,
) -> String {
    let identity = window.new_chat(model);
    window.type_text(said);
    window.enter();
    window.enter();
    window.run_until_time_passes(
        repository,
        "the chat's first answer",
        Duration::from_millis(100),
        || WindowCondition::Answered {
            identity: identity.clone(),
            users: 1,
            answer: answer.clone(),
        },
    );
    identity
}

fn option<'a>(invocation: &'a serde_json::Value, name: &str) -> Option<&'a str> {
    let arguments = invocation["arguments"].as_array()?;
    let at = arguments.iter().position(|argument| argument == name)?;
    arguments.get(at + 1)?.as_str()
}

fn invocations(path: &Path) -> Vec<serde_json::Value> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("an invocation record"))
        .collect()
}

fn files_below(directory: &Path, suffix: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut frontier = vec![directory.to_path_buf()];
    while let Some(directory) = frontier.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                frontier.push(path);
            } else if path.to_string_lossy().ends_with(suffix) {
                found.push(path);
            }
        }
    }
    found
}

const PREPARED_PIECES: [&str; 2] = ["Later", "and the clock too"];

/// Killing a guardian takes its full process forest; a fresh guardian resumes each chat on a new
/// host using the provider's recorded session/model with only the new message, and starts
/// prepared-only tasks as a fresh conversation. Meanwhile a second guardian writes through the
/// first's host without taking its forest down when killed.
#[test]
fn a_guardian_killed_outright_takes_its_forest_and_a_fresh_one_resumes_every_chat() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut repository = GuardedRepository::new(
        temporary,
        repository,
        &[Backend::Codex, Backend::Claude, Backend::Gemini],
    );
    let store = repository.store();
    let mut first = repository.start_guardian();
    let mut window = first.window();

    let codex = chat_with_a_first_turn(
        &mut window,
        &repository,
        AgentModel::first_offered(Backend::Codex),
        "Smoke",
        codex_answer("Smoke"),
    );
    let claude = chat_with_a_first_turn(
        &mut window,
        &repository,
        AgentModel::first_offered(Backend::Claude),
        "Fresh",
        claude_answer("Fresh"),
    );
    let gemini = chat_with_a_first_turn(
        &mut window,
        &repository,
        AgentModel::first_offered(Backend::Gemini),
        "Gemini",
        gemini_answer("Gemini"),
    );
    let prepared = window.new_chat(AgentModel::first_offered(Backend::Claude));
    for piece in PREPARED_PIECES {
        window.type_text(piece);
        window.enter();
    }
    assert_eq!(store.read_chat_prepared(&prepared), PREPARED_PIECES);
    assert!(!store.read_chat_workspace_materialized(&prepared).unwrap());

    let chats = [
        (
            AgentModel::first_offered(Backend::Codex),
            codex.clone(),
            "fake_codex.py",
        ),
        (
            AgentModel::first_offered(Backend::Claude),
            claude.clone(),
            "fake_claude.py",
        ),
        (
            AgentModel::first_offered(Backend::Gemini),
            gemini.clone(),
            "fake_agy.py",
        ),
    ];
    for (_, identity, script) in &chats {
        assert!(
            owned_by(&owner(&store, identity), identity, first.pid),
            "chat {identity} is not run by a host of the first guardian: {}",
            owner(&store, identity)
        );
        let host = host_of(&store, identity);
        assert_eq!(parent_of(host), first.pid, "a host is not the guardian's");
        provider_below(host, script);
    }

    let codex_host = host_of(&store, &codex);
    let codex_provider = provider_below(codex_host, "fake_codex.py");
    let mut reader_guardian = repository.start_guardian();
    let mut reader = reader_guardian.window();
    reader.run_until(WindowCondition::Listed {
        identities: vec![
            codex.clone(),
            claude.clone(),
            gemini.clone(),
            prepared.clone(),
        ],
    });
    reader.select(&codex);
    reader.type_text("Reader");
    reader.enter();
    reader.run_until_time_passes(
        &repository,
        "the owner's host to answer the reader",
        Duration::from_millis(100),
        || WindowCondition::Answered {
            identity: codex.clone(),
            users: 2,
            answer: codex_answer("Reader"),
        },
    );
    assert_eq!(
        repository.provider_input_log_of(Backend::Codex),
        "Smoke\nReader\n",
        "the reader's message did not reach the owner's agent exactly once"
    );
    assert_eq!(
        children_of(reader_guardian.pid),
        [reader.pid],
        "the reader's guardian started a chat host of its own"
    );
    assert_eq!(host_of(&store, &codex), codex_host);
    reader_guardian.kill();
    let reader_forest = [reader.pid];
    drop(reader);
    let guard = crate::tests_prelude::test_deadline(Duration::from_secs(10));
    await_forest_gone(&reader_forest, guard);
    assert!(
        !reader_forest.iter().any(|pid| process_runs(*pid)),
        "the reader's window outlived its guardian"
    );
    assert!(
        first.runs()
            && process_runs(window.pid)
            && process_runs(codex_host)
            && process_runs(codex_provider),
        "killing the reader's guardian took the owner's guardian, window, host or agent"
    );

    let forest = first.forest();
    assert!(forest.contains(&window.pid));
    for (_, identity, script) in &chats {
        let host = host_of(&store, identity);
        assert!(forest.contains(&host));
        assert!(forest.contains(&provider_below(host, script)));
    }
    let dead_guardian = first.pid;
    first.kill();
    drop(window);
    let guard = crate::tests_prelude::test_deadline(Duration::from_secs(10));
    await_forest_gone(&forest, guard);
    let survivors = forest
        .iter()
        .copied()
        .filter(|pid| process_runs(*pid))
        .collect::<Vec<_>>();
    assert!(
        survivors.is_empty(),
        "the killed guardian left {survivors:?} of its forest running"
    );
    // Nothing said anything on its way out: every chat still names the dead
    // guardian's host as its active owner, which the fresh guardian must
    // prove gone before it takes the chat over.
    for (_, identity, _) in &chats {
        assert!(
            owned_by(&owner(&store, identity), identity, dead_guardian),
            "chat {identity} lost its dead owner's record: {}",
            owner(&store, identity)
        );
    }

    let mut second = repository.start_guardian();
    let mut window = second.window();
    window.run_until(WindowCondition::Listed {
        identities: vec![
            codex.clone(),
            claude.clone(),
            gemini.clone(),
            prepared.clone(),
        ],
    });
    for (model, identity, script) in &chats {
        let backend = model.backend().unwrap();
        let inputs_before = repository.provider_input_log_of(backend);
        let users_before = users(&store, identity);
        window.select(identity);
        window.type_text("Continue");
        window.enter();
        let answer = match backend {
            Backend::Codex => codex_answer("Continue"),
            Backend::Claude => claude_answer("Continue"),
            Backend::Gemini => gemini_answer("Continue"),
            Backend::Pi => unreachable!("these guardian chats use the account-backed providers"),
        };
        window.run_until_time_passes(
            &repository,
            "the recorded conversation to be taken up and answered",
            Duration::from_millis(100),
            || WindowCondition::Answered {
                identity: identity.clone(),
                users: users_before + 1,
                answer: answer.clone(),
            },
        );
        let backend_name = backend.diagnostic_name();
        let resumed_line = format!(
            "mutator_chat_resumed chat={identity} backend={} model={} session=",
            backend.diagnostic_name(),
            model.context_key()
        );
        let dispatched_line = format!("mutator_durable_submit_dispatched chat={identity} ");
        second.await_log("the resumption and dispatch to be said", |_| {
            let said = diagnostics(&second);
            said.contains(&resumed_line) && said.contains(&dispatched_line)
        });
        let diagnostics = diagnostics(&second);
        let resumed = diagnostics
            .lines()
            .filter(|line| {
                line.starts_with(&format!(
                    "mutator_chat_resumed chat={identity} backend={backend_name} model={} session=",
                    model.context_key()
                ))
            })
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(resumed.len(), 1, "{resumed:?}\n{diagnostics}");
        let session = resumed[0]
            .split_whitespace()
            .find_map(|field| field.strip_prefix("session="))
            .expect("the resumed conversation's name");
        match backend {
            Backend::Claude => assert_eq!(
                session,
                uuid::Uuid::try_parse(identity)
                    .expect("a chat identity is a UUID")
                    .hyphenated()
                    .to_string(),
                "the Claude chat was not resumed on its own conversation"
            ),
            Backend::Codex => assert!(
                session.starts_with("thread-seeddesk-"),
                "the Codex chat was resumed on {session}, which no app server assigned"
            ),
            Backend::Gemini => assert!(
                uuid::Uuid::try_parse(session).is_ok(),
                "the Gemini chat was resumed on unknown session {session}"
            ),
            Backend::Pi => unreachable!("these guardian chats use the account-backed providers"),
        }
        assert!(
            owned_by(&owner(&store, identity), identity, second.pid),
            "chat {identity} does not name the fresh guardian's host: {}",
            owner(&store, identity)
        );
        let host = host_of(&store, identity);
        assert_eq!(parent_of(host), second.pid);
        assert!(!forest.contains(&host));
        let provider = provider_below(host, script);
        assert!(!forest.contains(&provider));
        assert_eq!(
            &repository.provider_input_log_of(backend)[inputs_before.len()..],
            "Continue\n",
            "the resumed agent was handed more than the new message"
        );
        // One durable submission, tried at most once against the dead owner
        // and once against its replacement.
        let admitted =
            second.log_lines(&format!("mutator_durable_submit_admitted chat={identity} "));
        let dispatched = second.log_lines(&format!(
            "mutator_durable_submit_dispatched chat={identity} "
        ));
        let request = |line: &String| {
            line.split_whitespace()
                .find_map(|field| field.strip_prefix("request="))
                .map(str::to_owned)
        };
        let admitted = admitted.iter().filter_map(request).collect::<BTreeSet<_>>();
        let dispatched_requests = dispatched
            .iter()
            .filter_map(request)
            .collect::<BTreeSet<_>>();
        assert!(
            admitted.len() == 1
                && (1..=2).contains(&dispatched.len())
                && dispatched_requests == admitted,
            "admitted {admitted:?}, dispatched {dispatched:?}"
        );
    }

    let claude_session = uuid::Uuid::try_parse(&claude)
        .unwrap()
        .hyphenated()
        .to_string();
    let claude_invocations = invocations(
        &repository
            .home
            .join(".seeddesk-provider-observations/claude/seeddesk-fake-claude-invocations"),
    );
    assert!(claude_invocations
        .iter()
        .any(|invocation| option(invocation, "--session-id") == Some(&claude_session)));
    assert!(claude_invocations
        .iter()
        .any(|invocation| option(invocation, "--resume") == Some(&claude_session)));
    let claude_launches = claude_invocations
        .iter()
        .filter(|invocation| invocation.to_string().contains(&claude_session))
        .collect::<Vec<_>>();
    assert!(
        claude_launches.len() >= 2
            && claude_launches.iter().all(|invocation| {
                option(invocation, "--model")
                    == Some(AgentModel::first_offered(Backend::Claude).id())
            }),
        "a Claude process ran the chat on another model: {claude_launches:?}"
    );
    let thread_models = files_below(
        &repository
            .home
            .join(".seeddesk-provider-observations/codex/thread-models"),
        ".model",
    )
    .into_iter()
    .map(|path| fs::read_to_string(path).unwrap().trim().to_owned())
    .collect::<BTreeSet<_>>();
    assert_eq!(
        thread_models,
        BTreeSet::from([AgentModel::first_offered(Backend::Codex).id().to_owned()]),
        "a Codex thread ran on another model"
    );

    for (_, identity, _) in &chats {
        let log = fs::read_to_string(store.log_path(identity)).unwrap();
        assert!(
            !log.contains("REPLAY MUST NOT APPEAR"),
            "chat {identity} recorded the provider's replay of its conversation"
        );
        let records = records(&store, identity);
        assert!(records
            .iter()
            .filter(|record| record["kind"] == "user")
            .all(|record| record.get("at_unix_ms").is_some()));
        assert!(records.iter().any(|record| {
            (record["kind"] == "delta" || record["kind"] == "final")
                && record.get("at_unix_ms").is_some()
        }));
    }

    let probes = ["codex", "claude", "gemini"].map(|state| {
        let path = repository
            .home
            .join(".seeddesk-provider-observations")
            .join(state)
            .join("seeddesk-fake-mcp.json");
        let recorded: serde_json::Value = serde_json::from_slice(
            &fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display())),
        )
        .unwrap();
        assert!(recorded.get("error").is_none(), "{recorded}");
        assert_eq!(recorded["name"], "seeddesk_vm", "{recorded}");
        assert_eq!(
            recorded["declared"]["servers"]
                .as_object()
                .map(serde_json::Map::len),
            Some(1),
            "{recorded}"
        );
        recorded
    });
    for probe in &probes[1..] {
        assert_eq!(probe["probe"]["tools"], probes[0]["probe"]["tools"]);
        assert_eq!(probe["probe"]["schemas"], probes[0]["probe"]["schemas"]);
    }
    let tools = probes[0]["probe"]["tools"].to_string();
    for tool in ["prepare_mutator_chat", "vm_status", "vm_boot_current"] {
        assert!(tools.contains(tool), "{tool} is missing from {tools}");
    }

    let opening = PREPARED_PIECES.join("\n\n");
    let sent_before = repository.provider_send_times_of(Backend::Claude).len();
    let inputs_before = repository.provider_input_log_of(Backend::Claude);
    window.select(&prepared);
    window.enter();
    window.run_until_time_passes(
        &repository,
        "the prepared task to be answered",
        Duration::from_millis(100),
        || WindowCondition::Answered {
            identity: prepared.clone(),
            users: 1,
            answer: claude_answer(&opening),
        },
    );
    second.await_log("the prepared chat's start", |_| {
        diagnostics(&second).contains(&format!("mutator_chat_resumed chat={prepared} "))
    });
    assert!(
        diagnostics(&second).lines().any(|line| {
            line.starts_with(&format!(
                "mutator_chat_resumed chat={prepared} backend=claude "
            )) && line.contains("conversation=started")
        }),
        "the prepared chat was not started on a conversation of its own"
    );
    assert!(store.read_chat_workspace_materialized(&prepared).unwrap());
    assert!(store.read_chat_prepared(&prepared).is_empty());
    assert_eq!(
        &repository.provider_input_log_of(Backend::Claude)[inputs_before.len()..],
        format!("{opening}\n")
    );
    assert_eq!(
        repository.provider_send_times_of(Backend::Claude).len(),
        sent_before + 1,
        "the prepared pieces reached the agent as more than one message"
    );
    let kinds = records(&store, &prepared)
        .iter()
        .map(|record| record["kind"].as_str().unwrap_or_default().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(kinds[..2], ["created", "user"]);
    let prepared_session = uuid::Uuid::try_parse(&prepared)
        .unwrap()
        .hyphenated()
        .to_string();
    let claude_invocations = invocations(
        &repository
            .home
            .join(".seeddesk-provider-observations/claude/seeddesk-fake-claude-invocations"),
    );
    assert!(!claude_invocations
        .iter()
        .any(|invocation| option(invocation, "--resume") == Some(&prepared_session)));
    assert_eq!(
        claude_invocations
            .iter()
            .filter(|invocation| option(invocation, "--session-id") == Some(&prepared_session))
            .count(),
        1
    );
}

/// Broker answers make check before recording the gate outcome, so a late pass notice must leave
/// the chat answered.
#[test]
fn a_notice_recorded_after_the_answer_leaves_the_chat_answered() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let answer = codex_answer("Gate it");
    let conversation = |identity: &str, after: TranscriptRecord| {
        (
            test_created_record(identity, now_unix_ms()),
            [
                TranscriptRecord::User {
                    item: Some("user:gate-it".to_owned()),
                    text: "Gate it".to_owned(),
                    at_unix_ms: None,
                },
                TranscriptRecord::Final {
                    item: "answer:gate-it".to_owned(),
                    text: answer.clone(),
                    model: None,
                    at_unix_ms: None,
                },
                after,
            ],
        )
    };
    let answered = |identity: &str| WindowCondition::Answered {
        identity: identity.to_owned(),
        users: 1,
        answer: answer.clone(),
    };

    let noticed = "0000000000000000000000000000a5e1";
    let (created, records) = conversation(
        noticed,
        TranscriptRecord::System {
            text: "The gate passed.".to_owned(),
            at_unix_ms: None,
        },
    );
    let index = headless.store_recorded_chat(&created, &records);
    let messages = &headless.mutator.chats[index].chat.messages;
    assert_eq!(
        messages.last().map(|message| message.speaker),
        Some(Speaker::System),
        "the notice is the conversation's last element"
    );
    let newest = newest_exchanged(messages).expect("an exchanged message");
    assert_eq!(
        (newest.speaker, newest.text.as_str()),
        (Speaker::Agent, answer.as_str())
    );
    let projected = messages
        .iter()
        .map(|message| (message.speaker, message.text.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        newest_exchanged(&projected),
        Some(&(Speaker::Agent, answer.clone()))
    );
    assert!(
        headless.holds(&answered(noticed)),
        "a notice after the answer leaves the chat answered"
    );

    let refused = "0000000000000000000000000000a5e2";
    let (created, records) = conversation(
        refused,
        TranscriptRecord::Failure {
            text: "This chat refused the candidate action.".to_owned(),
            at_unix_ms: None,
        },
    );
    let index = headless.store_recorded_chat(&created, &records);
    assert_eq!(
        newest_exchanged(&headless.mutator.chats[index].chat.messages)
            .map(|message| message.speaker),
        Some(Speaker::Failure)
    );
    assert!(
        !headless.holds(&answered(refused)),
        "a failure after the answer is the newest message"
    );
}
