//! Production Mutator frontend role for `FOOTAGE.md` recordings: runs deterministically on
//! `seeddesk-footage-clock-v1` (one draw per time, answering `settled` after `super::lanes`
//! finish), mocks host/guardian/manager/pool/usage and offline `review-pr`
//! (`offline_review_runner_identified`) on-thread, records loaded previews to `PREVIEWS_FILE`, ends
//! on second Restart SeedDesk press, and reports script errors via `SEEDDESK_FOOTAGE_FAILURE`.

use super::lanes::{self, Lanes};
use super::*;
use crate::TranscriptRecorder;
use seeddesk_protocol_clients::footage_clock::seeddesk_footage_clock_v1::{
    self, SeeddeskFootageClockV1,
};
use seeddesk_workflow::merge_manager_protocol::ProposalStatus;
use serde::Deserialize;
use std::sync::PoisonError;
use wayland_client::globals::registry_queue_init;
use wayland_client::{Dispatch, EventQueue};

/// The time the recorder started this window at, as a toolkit footage build
/// reads it: `<nanoseconds since the session began> <nanoseconds since the
/// epoch>`.
const TIME_VARIABLE: &str = "SEEDDESK_FOOTAGE_TIME";
/// JSON scene payload for `recorded_window` (`chats`, `new_chats`, `reviews`, `maintainer_mode`,
/// `manager`, `pool`): model/member keys come from `src/agent_models.json`, `parent`/`pair`
/// reference chat titles, and `quarantine` is `code-review` or `security`.
const SCENE_VARIABLE: &str = "SEEDDESK_FOOTAGE_MUTATOR_SCENE";
/// Where this role writes why it cannot go on, for the recorder to fail the
/// script line with.
const FAILURE_VARIABLE: &str = "SEEDDESK_FOOTAGE_FAILURE";
/// The recording's own directory, the same path in every recording, and
/// removed with it, which the window's repository is made in.
const DIRECTORY_VARIABLE: &str = "SEEDDESK_FOOTAGE_DIRECTORY";
const REPOSITORY_DIRECTORY: &str = "mutator";
/// Where, in the recording's directory, this role writes the script names
/// of the chats whose preview the hand loaded with Try this version, as a
/// JSON list, for the recorder to start their changed apps from then on.
const PREVIEWS_FILE: &str = "footage-previews.json";

/// Whether this process is the footage window, whose new chats are numbered
/// rather than given a random identity: the identity shows in the path and
/// branch a chat's header names, which must be the same in every recording.
static NUMBERED_IDENTITIES: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static NEXT_IDENTITY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(in crate::frontend) fn numbered_identity() -> Option<String> {
    NUMBERED_IDENTITIES
        .load(std::sync::atomic::Ordering::Acquire)
        .then(|| {
            let number = NEXT_IDENTITY.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            format!("{:032x}", 0xf007_c4a7_0000_u64 + number)
        })
}

#[derive(Deserialize)]
struct Scene {
    chats: Vec<SceneChat>,
    #[serde(default)]
    new_chats: Vec<SceneNewChat>,
    /// The reviews the hand starts with Review PR…, in order.
    #[serde(default)]
    reviews: Vec<SceneReview>,
    #[serde(default)]
    maintainer_mode: bool,
    /// What the merge manager did before the recording, oldest first.
    #[serde(default)]
    manager: Vec<super::footage_manager::ManagerLine>,
    /// What the Test Worker Pool holds and finished, in script order.
    #[serde(default)]
    pool: Vec<super::footage_pool::PoolLine>,
}

#[derive(Deserialize)]
struct SceneChat {
    title: String,
    #[serde(default)]
    model: Option<String>,
    /// A mixed chat: each answer names the model that wrote it.
    #[serde(default)]
    mixed: bool,
    #[serde(default)]
    members: Vec<String>,
    /// The coordinator chat that started this one, by its title.
    #[serde(default)]
    parent: Option<String>,
    /// A Quarantine chat's lens: `code-review` or `security`.
    #[serde(default)]
    quarantine: Option<String>,
    /// The Quarantine chat whose review this one shares, by its title.
    #[serde(default)]
    pair: Option<String>,
    messages: Vec<SceneMessage>,
    #[serde(default)]
    line: usize,
}

#[derive(Deserialize)]
struct SceneNewChat {
    title: String,
    model: String,
    line: usize,
}

/// A review the script's hand starts with Review PR…: the names of the
/// code review and of its security lens, when the hand leaves one on.
#[derive(Deserialize)]
struct SceneReview {
    code: String,
    #[serde(default)]
    lens: Option<String>,
    line: usize,
}

#[derive(Deserialize)]
struct SceneMessage {
    from: String,
    #[serde(default)]
    model: Option<String>,
    text: String,
}

/// One line of the script the window plays. A cue naming nothing this role
/// plays is another program's.
#[derive(Deserialize)]
struct Cue {
    /// The chat the line is about, by its script name.
    #[serde(default)]
    chat: Option<String>,
    #[serde(default)]
    ask: Option<String>,
    #[serde(default)]
    delta: Option<String>,
    #[serde(default)]
    done: bool,
    #[serde(default)]
    model: Option<String>,
    /// A progress line of the agent's, or with `update` the newest one's
    /// text again.
    #[serde(default)]
    progress: Option<String>,
    #[serde(default)]
    update: bool,
    /// The saved appearance changed, to this revision.
    #[serde(default)]
    appearance: Option<u64>,
    #[serde(default)]
    window_control: Option<seeddesk_core::window_access::WindowSessionStatus>,
    /// What the chat's header offers from now on: `try`, `approve`,
    /// `untested` or `none`.
    #[serde(default)]
    offer: Option<String>,
    /// With `untested`, the first stable file the work changes.
    #[serde(default)]
    path: Option<String>,
    /// The chat's authoritative gate: `running`, `passed` or `failed`.
    #[serde(default)]
    gate: Option<String>,
    /// A running gate's jobs: passed, total and running now.
    #[serde(default)]
    jobs: Option<[u32; 3]>,
    #[serde(default)]
    queued: bool,
    #[serde(default)]
    landed: bool,
    #[serde(default)]
    restart: bool,
    #[serde(default)]
    finish_review: bool,
    #[serde(default)]
    line: usize,
}

/// Recorded script state driven on the window's queue so time ticks, cues, and input events execute
/// in script send order regardless of real-time arrival.
struct Recorder {
    clock: &'static seeddesk_core::clock::harness::HarnessClock,
    chats: Vec<ScriptedChat>,
    unmade: Vec<UnmadeChat>,
    unstarted: std::collections::VecDeque<SceneReview>,
    /// The security lens each started review's code review was bound with,
    /// by their review group: its name and its `review-pr` line.
    lenses: std::collections::BTreeMap<String, (String, usize)>,
    /// The newest time not answered yet.
    newest: Option<u32>,
    /// The person's saved appearance, which the window draws with: read
    /// when the window starts and again on every `appearance` cue, never
    /// when the reader thread happens to deliver it.
    appearance: seeddesk_ui::appearance::Client,
    failure: PathBuf,
    /// The script names of the chats whose preview the hand loaded, in the
    /// order it loaded them ([`PREVIEWS_FILE`]).
    previews: Vec<String>,
    /// What the script said of each chat's work beyond its conversation, by
    /// the chat's identity.
    work: std::collections::BTreeMap<String, ChatWork>,
    restart: bool,
}

#[derive(Default)]
struct ChatWork {
    gate: Option<RunningGate>,
    attempts: u32,
    failures: u32,
    /// Its header offered Merge untested last: approved, the work lands
    /// untested and asks for a restart.
    untested: bool,
}

struct RunningGate {
    attempt: String,
    /// When it started, on the recorder's clock.
    started: std::time::Instant,
    jobs: Option<seeddesk_workflow::live_gate::GateJobCounts>,
    /// The whole second of its time the window last drew.
    drawn: u64,
}

struct UnmadeChat {
    title: String,
    model: AgentModel,
    line: usize,
}

type Shared = Arc<Mutex<Recorder>>;

impl Dispatch<SeeddeskFootageClockV1, Shared> for Mutator {
    fn event(
        mutator: &mut Self,
        _: &SeeddeskFootageClockV1,
        event: seeddesk_footage_clock_v1::Event,
        recorder: &Shared,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut recorder = recorder.lock().unwrap_or_else(PoisonError::into_inner);
        match event {
            seeddesk_footage_clock_v1::Event::Time {
                serial,
                elapsed_sec_hi,
                elapsed_sec_lo,
                elapsed_nsec,
                ..
            } => {
                let seconds = (u64::from(elapsed_sec_hi) << 32) | u64::from(elapsed_sec_lo);
                let elapsed = Duration::new(seconds, elapsed_nsec);
                recorder
                    .clock
                    .advance(elapsed.saturating_sub(recorder.clock.elapsed()));
                recorder.newest = Some(serial);
            }
            seeddesk_footage_clock_v1::Event::Cue { text } => {
                let recorder = &mut *recorder;
                if let Err(reason) = play(mutator, recorder, &text) {
                    fail(&recorder.failure, &reason);
                }
            }
            _ => {}
        }
    }
}

struct ScriptedChat {
    title: String,
    identity: String,
    agent: ChatAgent,
    /// Its log, opened when something is first written to it: a chat the
    /// hand creates has one only once the window has saved it.
    recorder: Option<TranscriptRecorder>,
    /// The answer being streamed: its item and its text so far.
    answer: Option<(String, String)>,
    turns: usize,
    /// How many progress lines the agent has shown.
    progress: usize,
}

/// Where this role writes why it cannot go on, once it runs: what the
/// window itself refuses to do in a recording reads it too.
static FAILURE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Ends the recording when the hand confirms Restart SeedDesk in the footage
/// window: the press that would restart SeedDesk, which a recording never
/// does. Every other window goes on to restart.
pub(in crate::frontend) fn refuse_restart() {
    if let Some(failure) = FAILURE.get() {
        fail(
            failure,
            "the hand confirmed Restart SeedDesk, which restarts SeedDesk: a recording shows the \
             control and the confirmation its first press asks for, never a restart",
        );
    }
}

/// Writes why this role cannot go on where the recorder reads it, and ends
/// the process: the recording fails the line it was playing with `reason`.
fn fail(failure: &Path, reason: &str) -> ! {
    let _ = seeddesk_atomic_file::write(failure, reason.as_bytes());
    eprintln!("the Mutator's footage role stopped: {reason}");
    std::process::exit(3)
}

fn model_named(key: &str, line: usize) -> Result<AgentModel, String> {
    serde_json::from_value(serde_json::Value::String(key.to_owned())).map_err(|_| {
        format!(
            "line {line}: `model {key}` names no model the Mutator knows; it knows {}",
            AgentModel::DURABLE
                .iter()
                .map(|model| model.spec().key)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

#[test]
#[ignore = "subprocess entry: the Mutator window a footage recording starts"]
fn recorded_window() {
    seeddesk_test_seal::seal_test!();
    let failure = PathBuf::from(
        std::env::var_os(FAILURE_VARIABLE)
            .unwrap_or_else(|| panic!("{FAILURE_VARIABLE} names where a failure is written")),
    );
    let _ = FAILURE.set(failure.clone());
    // Whatever stops this role unplanned stops the recording too, saying
    // what it was rather than leaving the recorder waiting for an answer.
    let reported = failure.clone();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        previous(panic);
        let _ = seeddesk_atomic_file::write(
            &reported,
            format!("the Mutator's footage role failed: {panic}").as_bytes(),
        );
    }));
    // How far the session's clock has moved, and the time of day it reads:
    // the window's own clock moves as far and reads the same, whatever date
    // the script starts the session at.
    let (started, wall) = std::env::var(TIME_VARIABLE)
        .ok()
        .and_then(|value| {
            let (elapsed, wall) = value.split_once(' ')?;
            Some((elapsed.parse::<u64>().ok()?, wall.parse::<u64>().ok()?))
        })
        .map(|(elapsed, wall)| (Duration::from_nanos(elapsed), Duration::from_nanos(wall)))
        .unwrap_or_else(|| panic!("{TIME_VARIABLE} names the recorder's time"));
    let scene: Scene = serde_json::from_str(
        &std::env::var(SCENE_VARIABLE)
            .unwrap_or_else(|_| panic!("{SCENE_VARIABLE} names the script's chats")),
    )
    .expect("the script's chats");
    let agents = scene
        .chats
        .iter()
        .map(|chat| match &chat.model {
            _ if chat.mixed => Ok(ChatAgent::Mixed),
            Some(key) => model_named(key, chat.line).map(ChatAgent::chosen),
            None => Ok(ChatAgent::chosen(AgentModel::first_offered(Backend::Codex))),
        })
        .collect::<Result<Vec<_>, _>>()
        .unwrap_or_else(|reason| fail(&failure, &reason));
    let models = scene
        .chats
        .iter()
        .zip(&agents)
        .map(|(chat, agent)| {
            let members = chat
                .members
                .iter()
                .map(|key| model_named(key, chat.line))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(agent.model().into_iter().chain(members).collect::<Vec<_>>())
        })
        .collect::<Result<Vec<_>, String>>()
        .unwrap_or_else(|reason| fail(&failure, &reason))
        .concat();
    let unmade = scene
        .new_chats
        .iter()
        .map(|chat| {
            Ok(UnmadeChat {
                title: chat.title.clone(),
                model: model_named(&chat.model, chat.line)?,
                line: chat.line,
            })
        })
        .collect::<Result<Vec<_>, String>>()
        .unwrap_or_else(|reason| fail(&failure, &reason));
    // The repository the window's chats show the paths of, at the same path
    // in every recording, in the recording's own directory; the recorder
    // dates its commits (`GIT_AUTHOR_DATE`).
    let (temporary, repository) =
        crate::tests_prelude::test_repository_in(
            tempfile::Builder::new()
                .prefix(REPOSITORY_DIRECTORY)
                .rand_bytes(0)
                .tempdir_in(std::env::var_os(DIRECTORY_VARIABLE).unwrap_or_else(|| {
                    panic!("{DIRECTORY_VARIABLE} names the recording's directory")
                }))
                .expect("the footage repository's directory"),
        );
    NUMBERED_IDENTITIES.store(true, std::sync::atomic::Ordering::Release);
    // Every model the script names is one the window may start a chat on,
    // as a person's window may once its provider is enabled in Settings.
    let settings = MutatorSettingsStore::open(&repository).expect("open the footage settings");
    for model in models.iter().chain(unmade.iter().map(|chat| &chat.model)) {
        if let Some(backend) = model.backend() {
            settings
                .set_provider_enabled(backend, true)
                .expect("enable the script's providers");
        }
    }
    // Maintainer Mode, saved before the window opens as Settings' General
    // page saves it: the window reads it as it starts, as a person's does.
    if scene.maintainer_mode {
        settings
            .set_maintainer_mode(true)
            .expect("turn on the footage's Maintainer Mode");
    }
    let clock = harness_clock(temporary.path());
    clock.set_wall_start(wall.saturating_sub(started));
    clock.advance(started.saturating_sub(clock.elapsed()));
    let appearance = seeddesk_ui::appearance::Client::for_session()
        .unwrap_or_else(|reason| fail(&failure, &format!("the appearance: {reason}")));

    let connection = Connection::connect_to_env().expect("connect to the recorder's display");
    let (globals, event_queue) =
        registry_queue_init::<Mutator>(&connection).expect("enumerate the recorder's globals");
    let recorder: Shared = Arc::new(Mutex::new(Recorder {
        clock,
        chats: Vec::new(),
        unmade,
        unstarted: scene.reviews.into(),
        lenses: std::collections::BTreeMap::new(),
        newest: None,
        appearance,
        failure: failure.clone(),
        previews: Vec::new(),
        work: std::collections::BTreeMap::new(),
        restart: false,
    }));
    let footage_clock = globals
        .bind::<SeeddeskFootageClockV1, Mutator, Shared>(
            &event_queue.handle(),
            1..=1,
            Arc::clone(&recorder),
        )
        .expect("the recorder offers its clock");
    let backends: Vec<Backend> = models
        .iter()
        .chain(
            recorder
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .unmade
                .iter()
                .map(|chat| &chat.model),
        )
        .filter_map(|model| model.backend())
        .collect();
    let mut window = Window::assemble(&repository, connection.clone(), globals, event_queue);
    window
        .hear_services(&scene.manager)
        .unwrap_or_else(|reason| fail(&failure, &reason));
    window.hear_usage(&backends);
    // A chat other chats name as their coordinator is one, allowed the
    // models its chats run on.
    let coordinated: Vec<Option<std::collections::BTreeSet<String>>> = scene
        .chats
        .iter()
        .map(|chat| {
            let children = scene
                .chats
                .iter()
                .zip(&agents)
                .filter(|(child, _)| child.parent.as_ref() == Some(&chat.title))
                .map(|(_, agent)| match agent.model() {
                    Some(model) => model.spec().key.to_owned(),
                    None => crate::COORDINATOR_MIXED_KEY.to_owned(),
                })
                .collect::<std::collections::BTreeSet<_>>();
            (!children.is_empty()).then_some(children)
        })
        .collect();
    // A paired Quarantine chat and its partner share one review group,
    // numbered after the partner set up first.
    let groups: Vec<Option<String>> = scene
        .chats
        .iter()
        .enumerate()
        .map(|(index, chat)| {
            let first = match &chat.pair {
                Some(other) => scene.chats.iter().position(|made| &made.title == other),
                None => scene
                    .chats
                    .iter()
                    .any(|later| later.pair.as_ref() == Some(&chat.title))
                    .then_some(index),
            };
            first.map(|first| format!("{:032x}", 0x9a00_0000_u64 + first as u64))
        })
        .collect();
    let mut chats: Vec<ScriptedChat> = Vec::new();
    for (((chat, agent), coordinates), group) in scene
        .chats
        .into_iter()
        .zip(agents)
        .zip(coordinated)
        .zip(groups)
    {
        let parent = chat.parent.as_ref().map(|title| {
            chats
                .iter()
                .find(|made| &made.title == title)
                .map(|made| made.identity.clone())
                .unwrap_or_else(|| {
                    fail(
                        &failure,
                        &format!("line {}: no chat {title:?} before it", chat.line),
                    )
                })
        });
        let made = window
            .store_chat(chat, agent, parent.as_deref(), coordinates, group)
            .unwrap_or_else(|reason| fail(&failure, &reason));
        chats.push(made);
    }
    // The Test Worker Pool the Test Jobs page reads, once the chats whose
    // work it holds are listed.
    let listed: Vec<(String, String)> = chats
        .iter()
        .map(|made| (made.title.clone(), made.identity.clone()))
        .collect();
    window.pool = Some(
        super::footage_pool::Pool::prepare(
            scene.pool,
            &listed,
            &mut window.mutator,
            crate::now_unix_ms(),
        )
        .unwrap_or_else(|reason| fail(&failure, &reason)),
    );
    if let Some(first) = chats.first() {
        let index = index_of(&window.mutator, &first.identity);
        window.mutator.select_chat(index);
    }
    recorder
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .chats = chats;

    let newest = || {
        recorder
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .newest
            .take()
    };
    loop {
        let Some(serial) = newest() else {
            if window
                .event_loop
                .dispatch(None, &mut window.mutator)
                .is_err()
                || window.mutator.exit
            {
                break;
            }
            continue;
        };
        {
            let mut recorder = recorder.lock().unwrap_or_else(PoisonError::into_inner);
            if let Err(reason) = window.catch_up(&mut recorder) {
                fail(&failure, &reason);
            }
        }
        footage_clock.settled(serial);
        if connection.flush().is_err() {
            break;
        }
    }
    drop(window);
    drop(recorder);
    drop(temporary);
}

struct Window {
    mutator: Mutator,
    event_loop: EventLoop<'static, Mutator>,
    _directory_operations: OperationEnds<
        super::super::directory_open::DirectoryIntake,
        super::super::directory_open::DirectoryResult,
    >,
    _frontend_thread: super::super::filesystem::FrontendThread,
    _history_reads: super::super::chat_catalog::HeldHistoryReads,
    /// The guardian's end of the window's guardian connection, held open.
    _guardian_peer: std::os::unix::net::UnixStream,
    /// The window's workers, which run its jobs only when [`Window::catch_up`]
    /// has them run, so their answers arrive at the same instant in every
    /// recording.
    lanes: Lanes,
    host_requests: HostOperationIntake,
    host_results: SyncSender<FrontendHostOperationResult>,
    guardian_operations:
        OperationEnds<Receiver<FrontendGuardianOperationRequest>, FrontendGuardianOperationResult>,
    pool: Option<super::footage_pool::Pool>,
    manager: Option<super::footage_manager::Manager>,
    /// The manager operations the window admits, which this role answers as
    /// the manager's socket would, while the manager asks about dependencies.
    manager_operations: Option<(
        Receiver<super::super::manager_operations::Request>,
        Sender<super::super::manager_operations::Outcome>,
    )>,
}

impl Window {
    fn assemble(
        repository: &Path,
        connection: Connection,
        globals: wayland_client::globals::GlobalList,
        event_queue: EventQueue<Mutator>,
    ) -> Self {
        let chat_store = ChatStore::open(repository).expect("open the footage chat store");
        let font = test_font();
        let restored_frontend_drafts = super::super::state::restore_frontend_drafts_for_window(
            &chat_store,
            &uuid::Uuid::new_v4().hyphenated().to_string(),
            &font,
            true,
            video_thumbnail,
        )
        .expect("read this window's draft checkpoint");
        let stores = MutatorStores::open(repository, &chat_store).expect("open the footage stores");
        let frontend = MutatorFrontend::bind(connection, globals, event_queue, false, None)
            .expect("bind the window to the recorder's display");
        frontend.window.commit();
        let absent = repository.join("no-providers");
        // A window that may start its chats' hosts, as a person's may: its
        // starts reach this role's answers through the window's guardian
        // operations; the connection itself is never spoken over.
        let (window_end, guardian_end) =
            std::os::unix::net::UnixStream::pair().expect("a guardian channel");
        let reader = std::io::BufReader::new(window_end.try_clone().expect("a guardian reader"));
        let guardian = Arc::new(crate::guardian::GuardianHostClient {
            connection: Mutex::new(crate::guardian::GuardianHostConnection {
                writer: window_end,
                reader,
            }),
            guardian_epoch: test_host_descriptor("", "", 0).guardian_epoch,
            recovery_identity: None,
            recovery_problem: None,
            guardian_process: None,
        });
        let AssembledMutator {
            event_loop,
            mut mutator,
            host_operations,
            guardian_operations,
            directory_operations,
            directory_ping: _,
        } = Mutator::assemble(
            MutatorFoundation {
                vm_screen_request: None,
                guardian_hosts: Some(guardian),
                executables: AgentExecutables {
                    codex: absent.join("codex"),
                    claude: absent.join("claude"),
                    gemini: absent.join("agy"),
                    pi: absent.join("pi"),
                    rediscover: false,
                },
                project_root: repository.to_path_buf(),
                chat_store,
                attention_events: crate::attention_events::AttentionEvents::inert(),
                scheduler_feed: super::super::scheduler_feed::SchedulerFeed::inert(),
                font,
                restored_frontend_drafts,
                stores,
                merge_manager: MergeManagerAdapter::start(None, repository),
                opening_notice: None,
            },
            frontend,
        )
        .expect("assemble the window");
        // Before the window has asked its workers anything.
        let lanes = Lanes::of(&mut mutator);
        // Holds `review_pr_worker` so `catch_up` runs it synchronously on this thread using
        // `offline_review_runner_identified` with numbered identities and no network.
        mutator.review_pr_worker.held = Some(std::collections::VecDeque::new());
        mutator.review_pr_worker.set_runner(
            crate::frontend::quarantine::fixtures::offline_review_runner_identified(
                repository.to_path_buf(),
                || numbered_identity().expect("the footage window numbers its chats"),
            ),
        );
        Self {
            mutator,
            event_loop,
            lanes,
            _guardian_peer: guardian_end,
            host_requests: host_operations.requests,
            host_results: host_operations.results,
            guardian_operations,
            _directory_operations: directory_operations,
            _frontend_thread: super::super::filesystem::FrontendThread::enter(),
            _history_reads: super::super::chat_catalog::HeldHistoryReads::enter(),
            pool: None,
            manager: None,
            manager_operations: None,
        }
    }

    /// Feeds the merge manager's initial snapshot (over a clean canonical checkout) and replayed
    /// `manager` history into the window so the sidebar does not show it offline.
    fn hear_services(
        &mut self,
        manager: &[super::footage_manager::ManagerLine],
    ) -> Result<(), String> {
        let (snapshot, events, manager) = super::footage_manager::history(
            &self.mutator.project_root,
            manager,
            crate::now_unix_ms(),
        )?;
        if manager.asks() {
            let (operations, requests, results) =
                super::super::manager_operations::ManagerOperations::answered_by_caller();
            self.mutator.workers.manager_operations = operations;
            self.manager_operations = Some((requests, results));
            self.mutator.merge_manager.socket_path = Some(snapshot.socket_path.clone());
        }
        self.manager = Some(manager);
        let model = &mut self.mutator.merge_manager_model;
        model.apply_feed(ManagerFeedMessage::Payload(ManagerResponse::Snapshot {
            snapshot: Box::new(snapshot),
        }));
        model.apply_feed(ManagerFeedMessage::Events(events));
        Ok(())
    }

    /// Processes pending dependency-card presses by delivering manager feed events to the model
    /// before sending operation outcomes; returns whether any were answered.
    fn answer_manager(&mut self) -> Result<bool, String> {
        let (Some((requests, results)), Some(manager)) =
            (self.manager_operations.as_ref(), self.manager.as_mut())
        else {
            return Ok(false);
        };
        let mut answered = false;
        while let Ok(request) = requests.try_recv() {
            answered = true;
            let result = match manager.answer(&request.action, crate::now_unix_ms())? {
                Ok(events) => {
                    self.mutator
                        .merge_manager_model
                        .apply_feed(ManagerFeedMessage::Events(events));
                    Ok(())
                }
                Err(refusal) => Err(anyhow::anyhow!(refusal)),
            };
            let _ = results.send(super::super::manager_operations::Outcome {
                serial: request.serial,
                action: request.action,
                result,
            });
        }
        if answered {
            self.mutator.poll_manager_operations();
            self.mutator.readiness.manager = true;
            self.mutator.frames.invalidate();
        }
        Ok(answered)
    }

    /// Publishes synthetic provider usage (1/4 week, 1/3 five-hour) for every scripted backend so
    /// UI meters do not stay stuck loading throughout the recording.
    fn hear_usage(&mut self, backends: &[Backend]) {
        use seeddesk_workflow::provider_usage::{UsageSnapshot, UsageWindow};
        let now = crate::now_unix_ms();
        let windows = || {
            vec![
                UsageWindow {
                    label: "weekly".to_owned(),
                    scope: None,
                    used_percent: 25,
                    resets_at_unix_ms: Some(now + 4 * 24 * 3600 * 1000),
                },
                UsageWindow {
                    label: "5h".to_owned(),
                    scope: None,
                    used_percent: 35,
                    resets_at_unix_ms: Some(now + 3 * 3600 * 1000),
                },
            ]
        };
        let mut snapshot = UsageSnapshot::default();
        for backend in backends {
            match backend {
                Backend::Codex => snapshot.codex.record_reading(windows(), now),
                Backend::Claude => snapshot.claude.record_reading(windows(), now),
                Backend::Gemini => snapshot.gemini.record_reading(windows(), now),
                // It has no account, so no usage is ever read for it.
                Backend::Pi => {}
            }
        }
        self.mutator
            .usage_store
            .publish(&snapshot)
            .expect("publish the footage's usage reading");
        // The window takes it up at once, as it would on its first reading,
        // which nothing in a recording makes it take.
        self.mutator.usage_cache = Some((
            crate::UsageReading::Published(Box::new(snapshot), None, None),
            crate::AccountProvider::ALL
                .iter()
                .map(|provider| (*provider, crate::ProviderAccounts::new(provider.label())))
                .collect(),
        ));
        self.mutator.refresh_usage_view_from_cache();
    }

    fn store_chat(
        &mut self,
        chat: SceneChat,
        agent: ChatAgent,
        parent: Option<&str>,
        coordinates: Option<std::collections::BTreeSet<String>>,
        group: Option<String>,
    ) -> Result<ScriptedChat, String> {
        let number = self.mutator.chats.len() + 1;
        let identity = format!("{:032x}", 0xf007_a9e0_u64 + number as u64);
        let at = Some(now_unix_ms());
        let store = &self.mutator.chat_store;
        store
            .write_chat_name(&identity, &chat.title)
            .expect("name the script's chat");
        let mut recorder = store
            .create_recorder(&crate::tests_prelude::test_created_record_for_agent(
                &identity,
                now_unix_ms(),
                agent,
            ))
            .expect("record the script's chat");
        for (turn, message) in chat.messages.iter().enumerate() {
            let record = match message.from.as_str() {
                "you" => TranscriptRecord::User {
                    item: Some(format!("user:scene-{turn}")),
                    text: message.text.clone(),
                    at_unix_ms: at,
                },
                _ => TranscriptRecord::Final {
                    item: format!("agent:scene-{turn}"),
                    text: message.text.clone(),
                    model: message
                        .model
                        .as_deref()
                        .map(|key| model_named(key, chat.line))
                        .transpose()?,
                    at_unix_ms: at,
                },
            };
            recorder.record(&record).expect("record the script's chat");
        }
        // A coordinator, and the chats it started, as the store keeps them
        // before the window lists them: the list shows each tree under its
        // coordinator from the first frame.
        let failed = |what: &str, error: anyhow::Error| {
            format!("line {}: {what} {:?}: {error:#}", chat.line, chat.title)
        };
        if let Some(allowed) = coordinates {
            store
                .write_coordinator_setting(
                    &identity,
                    &crate::CoordinatorSetting {
                        enabled: true,
                        inherit_subagent_limits: false,
                        allowed,
                        set_by: crate::CoordinatorSetter::Person,
                    },
                )
                .map_err(|error| failed("make a coordinator of", error))?;
        }
        if let Some(parent) = parent {
            store
                .write_child_setting(
                    &identity,
                    &crate::ChildSetting::new(parent, crate::ChildGateMode::NoGates, false),
                )
                .map_err(|error| failed("record the coordinator of", error))?;
            store
                .write_chat_spawned_by(&identity, parent)
                .map_err(|error| failed("record who started", error))?;
        }
        // A Quarantine chat is recorded as a review of a pull request
        // starts one: its record first, then its group. What its host would
        // have found in that pull request is the window tests' fixture.
        let quarantine = chat
            .quarantine
            .as_deref()
            .map(|lens| {
                let role = match lens {
                    "code-review" => crate::store::QuarantineRole::CodeReview,
                    "security" => crate::store::QuarantineRole::AdversarialSecurity,
                    _ => return Err(format!("line {}: no Quarantine lens {lens:?}", chat.line)),
                };
                let mut snapshot =
                    crate::frontend::quarantine::fixtures::fixture_snapshot(role, group.as_deref());
                let record = snapshot.record.as_mut().expect("the fixture's record");
                if let Some(model) = agent.model() {
                    model.spec().key.clone_into(&mut record.model);
                }
                store
                    .write_quarantine_record(&identity, record)
                    .map_err(|error| failed("record the Quarantine of", error))?;
                if let Some(group) = &group {
                    store
                        .write_chat_group(&identity, group)
                        .map_err(|error| failed("pair", error))?;
                }
                Ok(snapshot)
            })
            .transpose()?;
        let loaded = open_chat_log(&store.log_path(&identity))
            .expect("read the script's chat back")
            .expect("the script's chat was recorded");
        let entry = shared_entry_from_log(store, loaded);
        assert!(
            self.mutator.adopt_discovered_chat(&identity, entry),
            "the window did not know the script's chat yet"
        );
        let index = index_of(&self.mutator, &identity);
        self.mutator.chats[index].shared.host = Some(test_host_descriptor(
            &identity,
            "footage-host",
            std::process::id(),
        ));
        running(&mut self.mutator, index);
        let shared = &mut self.mutator.chats[index].shared;
        shared.workspace_status = Some("no changes yet".to_owned());
        shared.base_advance = BaseAdvance::Commits(0);
        // Its host's evidence, as a host projects it: nothing in a recording
        // asks a host, so the window keeps it.
        let sealed = quarantine.is_some();
        shared.quarantine = quarantine;
        if sealed && !self.mutator.chats[index].is_quarantined() {
            return Err(format!(
                "line {}: the Mutator does not list {:?} as a Quarantine chat",
                chat.line, chat.title
            ));
        }
        Ok(ScriptedChat {
            title: chat.title,
            identity,
            agent,
            recorder: Some(recorder),
            answer: None,
            turns: 0,
            progress: 0,
        })
    }

    /// Drains held worker lanes, host/guardian/manager requests, and turn state for the current
    /// time tick, drawing at most one frame before answering the recorder.
    fn catch_up(&mut self, recorder: &mut Recorder) -> Result<(), String> {
        let _ = self.event_loop.dispatch(Duration::ZERO, &mut self.mutator);
        loop {
            // A review chat's opening goes once its row is listed, as a
            // turn's poll of the review sends it.
            self.mutator.follow_quarantine_starts();
            lanes::settle(&mut self.lanes, &mut self.mutator, &mut self.event_loop)?;
            let reviewed = self.start_held_reviews()?;
            self.bind_made_chats(recorder)?;
            let managed = self.answer_manager()?;
            if !self.answer_hosts(recorder)? && !reviewed && !managed {
                break;
            }
        }
        // Flush pending pointer motion each pass so dragged rows move continuously instead of
        // jumping on release.
        self.mutator.drain_pointer_motion();
        follow_scripted_work(&mut self.mutator, recorder);
        if let Some(pool) = self.pool.as_mut() {
            pool.show(&mut self.mutator);
        }
        let mutator = &mut self.mutator;
        mutator.repeat_held_key();
        mutator.scroll_held_chat_stack();
        if mutator
            .readiness
            .waits_next
            .is_some_and(|deadline| seeddesk_core::clock::behaviour() >= deadline)
        {
            mutator.models_changed();
        }
        let models_changed = mutator.readiness.models;
        mutator.reconcile_changed_chat_models();
        // Which chats wait for their person, watched every time as a
        // session's turn watches it: a chat this never observed waiting
        // would never have waited long enough to raise the sign.
        mutator.settle_attention_if_changed(models_changed);
        mutator.advance_question_presentation();
        if std::mem::take(&mut mutator.readiness.dialogs) {
            mutator.reconcile_question_panel();
        }
        mutator.blink_caret();
        mutator.animate_thinking();
        mutator.dwell_on_chat_row();
        mutator.ease_faces();
        mutator.settle_dropped_chats();
        mutator.react_to_chats();
        // Synthetic frame completion: recorder only emits wl_surface.frame callbacks for kept
        // frames.
        if mutator.frames.callback_pending() {
            mutator.frames.presented(seeddesk_core::clock::behaviour());
        }
        if mutator.frames.should_draw(!mutator.first_configure) {
            mutator.refresh_hover_marks();
            mutator.mark_reader_changed();
            mutator.draw().expect("draw the window");
        }
        mutator.publish_input_geometry();
        Ok(())
    }

    /// Executes queued held `Review PR…` jobs synchronously, triggers lane store discovery for
    /// their chats, opens the code review with pending openings, and returns whether any review
    /// started.
    fn start_held_reviews(&mut self) -> Result<bool, String> {
        let mut started = false;
        while self.mutator.run_held_review_pr() {
            started = true;
        }
        if !started {
            return Ok(false);
        }
        self.mutator.poll_review_pr();
        // Drain any pre-existing store observation before requesting one for the new review chats.
        lanes::settle(&mut self.lanes, &mut self.mutator, &mut self.event_loop)?;
        self.mutator.poll_awaited_chats();
        if !self.mutator.awaited_chat_reads().is_empty() {
            self.mutator.request_chat_store_observation();
            lanes::settle(&mut self.lanes, &mut self.mutator, &mut self.event_loop)?;
            self.mutator.poll_awaited_chats();
        }
        self.mutator.open_requested_chat();
        Ok(true)
    }

    /// Binds every chat the window made since it last looked — the one the
    /// hand created with New chat to the next `new-chat` of its model, the
    /// ones a review the hand started created to the next `review-pr`.
    fn bind_made_chats(&mut self, recorder: &mut Recorder) -> Result<(), String> {
        let mut made = self
            .mutator
            .chats
            .iter()
            .filter(|entry| {
                !recorder
                    .chats
                    .iter()
                    .any(|chat| chat.identity == entry.identity())
            })
            .map(|entry| (entry.identity().to_owned(), entry.chat.agent))
            .collect::<Vec<_>>();
        // A review's code review is bound before its lens, whose name the
        // code review's `review-pr` gives.
        made.sort_by_key(|(identity, _)| {
            let index = index_of(&self.mutator, identity);
            match &self.mutator.chats[index].chat.quarantine {
                crate::store::QuarantineState::Quarantine(record) => {
                    record.role != crate::store::QuarantineRole::CodeReview
                }
                _ => false,
            }
        });
        for (identity, agent) in made {
            let index = index_of(&self.mutator, &identity);
            if let crate::store::QuarantineState::Quarantine(record) =
                &self.mutator.chats[index].chat.quarantine
            {
                let record = record.clone();
                self.bind_review_chat(recorder, identity, agent, record)?;
                continue;
            }
            let Some(model) = agent.model() else {
                return Err(match recorder.unmade.first() {
                    Some(next) => format!(
                        "line {}: the hand started a mixed chat in New chat, but `new-chat` names {}",
                        next.line,
                        next.model.spec().key
                    ),
                    None => "the hand started a mixed chat in New chat, but no `new-chat` names one".to_owned(),
                });
            };
            let Some(position) = recorder.unmade.iter().position(|chat| chat.model == model) else {
                return Err(match recorder.unmade.first() {
                    Some(next) => format!(
                        "line {}: the hand picked {} in New chat, but `new-chat {:?}` names {}",
                        next.line,
                        model.spec().key,
                        next.title,
                        next.model.spec().key
                    ),
                    None => format!(
                        "the hand created a chat on {} with New chat, but no `new-chat` line names one",
                        model.spec().key
                    ),
                });
            };
            let unmade = recorder.unmade.remove(position);
            recorder.chats.push(ScriptedChat {
                title: unmade.title,
                identity,
                agent: ChatAgent::chosen(model),
                recorder: None,
                answer: None,
                turns: 0,
                progress: 0,
            });
        }
        Ok(())
    }

    /// Binds a created Quarantine chat to the next `review-pr` (or its security lens, falling back
    /// to title if unscripted) and seeds its initial fixture record and fact sheet without blocked
    /// attempts or finished summary.
    fn bind_review_chat(
        &mut self,
        recorder: &mut Recorder,
        identity: String,
        agent: ChatAgent,
        record: crate::store::QuarantineRecord,
    ) -> Result<(), String> {
        let index = index_of(&self.mutator, &identity);
        let group = self.mutator.chats[index].chat.group.clone();
        let named = !recorder.unstarted.is_empty() || !recorder.lenses.is_empty();
        let title = match record.role {
            crate::store::QuarantineRole::CodeReview if named => {
                let Some(review) = recorder.unstarted.pop_front() else {
                    return Err(
                        "the hand started more reviews with Review PR… than `review-pr` lines name"
                            .to_owned(),
                    );
                };
                match (&group, review.lens) {
                    (Some(group), Some(lens)) => {
                        recorder.lenses.insert(group.clone(), (lens, review.line));
                    }
                    (None, None) => {}
                    (Some(_), None) => {
                        return Err(format!(
                            "line {}: the hand's review has a security lens, but `review-pr` names none: add `lens \"NAME\"`",
                            review.line
                        ))
                    }
                    (None, Some(lens)) => {
                        return Err(format!(
                            "line {}: `review-pr` names the security lens {lens:?}, but the hand started the review without one",
                            review.line
                        ))
                    }
                }
                review.code
            }
            crate::store::QuarantineRole::AdversarialSecurity if named => {
                let Some((lens, _)) = group
                    .as_ref()
                    .and_then(|group| recorder.lenses.remove(group))
                else {
                    return Err(
                        "a review's security lens arrived without the code review `review-pr` names"
                            .to_owned(),
                    );
                };
                lens
            }
            _ => self.mutator.chats[index].chat.title(),
        };
        let mut snapshot =
            crate::frontend::quarantine::fixtures::fixture_snapshot(record.role, group.as_deref());
        snapshot.record = Some(record);
        snapshot.blocked_egress = None;
        snapshot.review_summary = None;
        self.mutator.chats[index].shared.quarantine = Some(snapshot);
        self.mutator.readiness.models = true;
        self.mutator.frames.invalidate();
        recorder.chats.push(ScriptedChat {
            title,
            identity,
            agent,
            recorder: None,
            answer: None,
            turns: 0,
            progress: 0,
        });
        Ok(())
    }

    /// Answers guardian `Start` and user-message host requests immediately while intentionally
    /// dropping status/other host requests so scripted cues solely drive chat state; returns
    /// whether anything was answered.
    fn answer_hosts(&mut self, recorder: &mut Recorder) -> Result<bool, String> {
        let mut answered = false;
        while let Ok(request) = self.guardian_operations.requests.try_recv() {
            let FrontendGuardianOperation::Start { .. } = &request.operation else {
                continue;
            };
            let Some(chat) = recorder
                .chats
                .iter()
                .find(|chat| chat.identity == request.identity)
            else {
                return Err(
                    "the window started the host of a chat the script does not know".to_owned(),
                );
            };
            let descriptor =
                test_host_descriptor(&chat.identity, "footage-host", std::process::id());
            self.guardian_operations
                .results
                .try_send(FrontendGuardianOperationResult {
                    identity: request.identity.clone(),
                    operation: request.operation,
                    admitted_at: request.admitted_at,
                    restarted: false,
                    stale: false,
                    descriptor: Ok(descriptor),
                })
                .map_err(|_| "the window's guardian results have no room".to_owned())?;
            self.mutator.poll_guardian_operation_results();
            if let Some(index) = self.mutator.chats.index_of(&request.identity) {
                running(&mut self.mutator, index);
            }
            self.mutator.dispatch_durable_submissions();
            answered = true;
        }
        while let Some(request) = self.host_requests.try_recv() {
            if let ChatHostWireCommand::Candidate { action, .. } = &request.command {
                let action = *action;
                self.answer_candidate(recorder, &request, action)?;
                answered = true;
                continue;
            }
            let ChatHostWireCommand::Submit { text, .. } = &request.command else {
                continue;
            };
            let text = text.clone();
            let Some(chat) = recorder
                .chats
                .iter_mut()
                .find(|chat| chat.identity == request.identity)
            else {
                return Err("the hand sent a message in a chat the script does not know".to_owned());
            };
            let item = format!("{}0001", submitted_item_prefix(&request.request_id));
            let accepted = crate::frontend::headless::accepted_host_command(&request, "accepted");
            self.host_results
                .try_send(FrontendHostOperationResult {
                    identity: request.identity.clone(),
                    host: request.host.clone(),
                    window_control_token: request.window_control_token,
                    connect_unreachable: false,
                    request_id: request.request_id.clone(),
                    command: request.command.clone(),
                    response: Ok(accepted),
                })
                .map_err(|_| "the window's host results have no room".to_owned())?;
            self.mutator.poll_frontend_host_operations();
            chat.turns += 1;
            chat.answer = None;
            let record = TranscriptRecord::User {
                item: Some(item),
                text,
                at_unix_ms: Some(now_unix_ms()),
            };
            write(&mut self.mutator, chat, record, Some(ChatStatus::Waiting))?;
            answered = true;
        }
        Ok(answered)
    }

    /// Handles offer button presses: Try this version records the preview before the tick settles
    /// and offers Approve & merge, while Approve & merge hands work to the queue and clears the
    /// offer.
    fn answer_candidate(
        &mut self,
        recorder: &mut Recorder,
        request: &FrontendHostOperationRequest,
        action: CandidateAction,
    ) -> Result<(), String> {
        let Some(chat) = recorder
            .chats
            .iter()
            .find(|chat| chat.identity == request.identity)
        else {
            return Err(format!(
                "the hand pressed {} in a chat the script does not know",
                action.label()
            ));
        };
        let title = chat.title.clone();
        let identity = chat.identity.clone();
        let accepted = crate::frontend::headless::accepted_host_command(request, "accepted");
        self.host_results
            .try_send(FrontendHostOperationResult {
                identity: request.identity.clone(),
                host: request.host.clone(),
                window_control_token: request.window_control_token,
                connect_unreachable: false,
                request_id: request.request_id.clone(),
                command: request.command.clone(),
                response: Ok(accepted),
            })
            .map_err(|_| "the window's host results have no room".to_owned())?;
        self.mutator.poll_frontend_host_operations();
        match action {
            CandidateAction::Try => {
                load_preview(recorder, title)?;
                offer(&mut self.mutator, &identity, Offered::Approve);
            }
            CandidateAction::Approve | CandidateAction::MergeUnreviewed => {
                let untested = recorder
                    .work
                    .get(&identity)
                    .is_some_and(|work| work.untested);
                queue(&mut self.mutator, &identity, &title, untested);
            }
            _ => offer(
                &mut self.mutator,
                &identity,
                Offered::Handed { untested: false },
            ),
        }
        Ok(())
    }
}

fn load_preview(recorder: &mut Recorder, title: String) -> Result<(), String> {
    if !recorder.previews.contains(&title) {
        recorder.previews.push(title);
    }
    let previews = recorder
        .failure
        .parent()
        .ok_or("the recording has no directory")?
        .join(PREVIEWS_FILE);
    let written = serde_json::to_vec(&recorder.previews)
        .map_err(|error| format!("write the loaded previews: {error}"))?;
    seeddesk_atomic_file::write(&previews, &written)
        .map_err(|error| format!("write {}: {error:#}", previews.display()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Offered {
    Nothing,
    Try,
    Approve,
    /// The gate accepted work that changes SeedDesk's stable boundary, the
    /// first stable file it changes named when the script names one: Merge
    /// untested.
    Untested(Option<String>),
    /// It was approved and handed on, `untested` when without a preview:
    /// nothing to press.
    Handed {
        untested: bool,
    },
}

fn offer(mutator: &mut Mutator, identity: &str, offered: Offered) {
    use crate::host::runtime::{
        merge_untested_status, APPROVED_STATUS, APPROVED_UNTESTED_STATUS, PREVIEW_LOADED_STATUS,
        READY_TO_TRY_STATUS,
    };
    let index = index_of(mutator, identity);
    let shared = &mut mutator.chats[index].shared;
    let (action, preview, status) = match offered {
        Offered::Nothing => (None, false, None),
        Offered::Try => (
            Some(CandidateAction::Try),
            false,
            Some(READY_TO_TRY_STATUS.to_owned()),
        ),
        Offered::Approve => (
            Some(CandidateAction::Approve),
            true,
            Some(PREVIEW_LOADED_STATUS.to_owned()),
        ),
        Offered::Untested(path) => (
            Some(CandidateAction::MergeUnreviewed),
            false,
            Some(merge_untested_status(path.as_deref())),
        ),
        Offered::Handed { untested } => (
            None,
            shared.preview_active,
            Some(
                if untested {
                    APPROVED_UNTESTED_STATUS
                } else {
                    APPROVED_STATUS
                }
                .to_owned(),
            ),
        ),
    };
    shared.candidate_action = action;
    shared.unreviewed_candidate_action = None;
    shared.blocked_try_reason = None;
    shared.preview_build_required = false;
    shared.preview_active = preview;
    if let Some(status) = status {
        shared.workspace_status = Some(status);
    }
    // The account a host gives after its gate or the press, which this role
    // gives in its place: the window reads nothing more from a host.
    shared.host_revision = shared.host_revision.max(1);
    shared.host_snapshot_answered = true;
    mutator.readiness.models = true;
    mutator.frames.invalidate();
}

fn running(mutator: &mut Mutator, index: usize) {
    let entry = &mut mutator.chats[index];
    entry.shared.host_revision = entry.shared.host_revision.max(1);
    entry.shared.host_snapshot_answered = true;
    entry.shared.owner_active = true;
    entry.shared.liveness = SharedLiveness::Live {
        status: "ready".to_owned(),
        accepts_handover: true,
        submission_fenced: false,
    };
    entry.chat.status = ChatStatus::Ready;
}

fn index_of(mutator: &Mutator, identity: &str) -> usize {
    mutator
        .chats
        .iter()
        .position(|entry| entry.identity() == identity)
        .expect("the window lists the script's chat")
}

fn play(mutator: &mut Mutator, recorder: &mut Recorder, cue: &str) -> Result<(), String> {
    let cue: Cue =
        serde_json::from_str(cue).map_err(|error| format!("a cue the recorder wrote: {error}"))?;
    if cue.appearance.is_some() {
        if recorder
            .appearance
            .reread(seeddesk_core::clock::behaviour())
        {
            if recorder.appearance.layout_changed() {
                mutator.locale_changed();
            }
            mutator.frames.invalidate();
        }
        return Ok(());
    }
    let Some(title) = cue.chat else {
        // Another program's line.
        return Ok(());
    };
    let line = cue.line;
    let Some(chat) = recorder.chats.iter_mut().find(|chat| chat.title == title) else {
        let review = recorder
            .unstarted
            .iter()
            .find(|review| review.code == title || review.lens.as_deref() == Some(&title))
            .map(|review| review.line);
        return Err(match recorder.unmade.iter().find(|chat| chat.title == title) {
            Some(unmade) => format!(
                "line {line}: {title:?} is the chat `new-chat` on line {} names, and the hand has not created it with New chat yet",
                unmade.line
            ),
            None => match review {
                Some(review) => format!(
                    "line {line}: {title:?} is a chat of the review `review-pr` on line {review} names, and the hand has not started it with Start review yet"
                ),
                None => format!("line {line}: the Mutator has no chat {title:?}"),
            },
        });
    };
    if let Some(status) = cue.window_control {
        let index = index_of(mutator, &chat.identity);
        mutator.chats[index].shared.window_control = Some(status);
        mutator.frames.invalidate();
        return Ok(());
    }
    if let Some(offered) = cue.offer {
        let offered = match offered.as_str() {
            "try" => Offered::Try,
            "approve" => Offered::Approve,
            "untested" => Offered::Untested(cue.path),
            "none" => Offered::Nothing,
            other => return Err(format!("line {line}: no chat offers {other:?}")),
        };
        let identity = chat.identity.clone();
        recorder.work.entry(identity.clone()).or_default().untested =
            matches!(offered, Offered::Untested(_));
        if offered == Offered::Approve {
            // A chat offering Approve & merge has its preview loaded.
            load_preview(recorder, title)?;
        }
        offer(mutator, &identity, offered);
        return Ok(());
    }
    if let Some(state) = cue.gate.as_deref() {
        let work = recorder.work.entry(chat.identity.clone()).or_default();
        return play_gate(mutator, chat, work, state, cue.jobs, line);
    }
    if cue.queued {
        let untested = recorder
            .work
            .get(&chat.identity)
            .is_some_and(|work| work.untested);
        queue(mutator, &chat.identity, &title, untested);
        return Ok(());
    }
    if cue.landed {
        land(mutator, &chat.identity, &title)?;
        if cue.restart {
            recorder.restart = true;
            require_restart(mutator);
        }
        return Ok(());
    }
    if cue.finish_review {
        let index = index_of(mutator, &chat.identity);
        return finish_review(mutator, index, &title, line);
    }
    let at = Some(now_unix_ms());
    // In a mixed chat the answer names its model, and the chat shows that
    // model as the one answering until it is done.
    let model = cue
        .model
        .as_deref()
        .map(|key| model_named(key, line))
        .transpose()?;
    if model.is_some() {
        let index = index_of(mutator, &chat.identity);
        mutator.chats[index].chat.voice = if cue.done { None } else { model };
    }
    let (record, status) = if let Some(text) = cue.ask {
        chat.turns += 1;
        chat.answer = None;
        (
            TranscriptRecord::User {
                item: Some(format!("user:footage-{}", chat.turns)),
                text,
                at_unix_ms: at,
            },
            ChatStatus::Waiting,
        )
    } else if let Some(text) = cue.progress {
        // A new line, or the newest one's text again, as a host shows the
        // provider's thinking as it grows.
        if !cue.update || chat.progress == 0 {
            chat.progress += 1;
        }
        (
            TranscriptRecord::Notice {
                item: seeddesk_mutator_backend::progress_item(
                    chat.agent.model(),
                    &format!("footage-{}", chat.progress),
                ),
                text,
                at_unix_ms: at,
            },
            ChatStatus::Waiting,
        )
    } else if let Some(words) = cue.delta {
        let turns = chat.turns;
        let (item, text) = chat
            .answer
            .get_or_insert_with(|| (format!("agent:footage-{turns}"), String::new()));
        text.push_str(&words);
        (
            TranscriptRecord::Delta {
                item: item.clone(),
                text: words,
                model,
                at_unix_ms: at,
            },
            ChatStatus::Streaming,
        )
    } else if cue.done {
        let (item, text) = chat.answer.take().unwrap_or_default();
        (
            TranscriptRecord::Final {
                item,
                text,
                model,
                at_unix_ms: at,
            },
            ChatStatus::Ready,
        )
    } else {
        return Err(format!(
            "line {line}: a cue for {title:?} says nothing its agent does"
        ));
    };
    write(mutator, chat, record, Some(status))?;
    if cue.done {
        rested(mutator, &chat.identity);
    }
    Ok(())
}

/// Simulates authoritative gate cues (`running` starts an attempt or advances job counts;
/// `passed`/`failed` emit completion notices, finalize job counts, and set the resulting header
/// offer).
fn play_gate(
    mutator: &mut Mutator,
    chat: &mut ScriptedChat,
    work: &mut ChatWork,
    state: &str,
    jobs: Option<[u32; 3]>,
    line: usize,
) -> Result<(), String> {
    use crate::frontend::chat_state::{project_authoritative_gate_progress, ObservedGate};
    use crate::host::runtime::CHECK_REQUIRED_STATUS;
    use seeddesk_workflow::live_gate::GateJobCounts;
    let now = seeddesk_core::clock::behaviour();
    let identity = chat.identity.clone();
    match state {
        "running" => {
            if work.gate.is_none() {
                work.attempts += 1;
                // An attempt's id, as a broker's are: 32 hexadecimal digits,
                // here the same in every recording.
                let attempt = format!("9a7e{}{:04x}", &identity[8..], work.attempts);
                let started = crate::GateLifecycleEvent::Started {
                    attempt_id: attempt.clone(),
                };
                write(mutator, chat, started.transcript_record(), None)?;
                work.gate = Some(RunningGate {
                    attempt,
                    started: now,
                    jobs: None,
                    drawn: 0,
                });
            }
            let gate = work.gate.as_mut().expect("the gate runs");
            if let Some([passed, total, running]) = jobs {
                gate.jobs = Some(GateJobCounts {
                    pending: total - passed - running,
                    running,
                    passed,
                    proven: 0,
                    failed: 0,
                });
            }
            let index = index_of(mutator, &identity);
            let shared = &mut mutator.chats[index].shared;
            project_authoritative_gate_progress(
                &mut shared.authoritative_gate_progress,
                ObservedGate {
                    running: true,
                    elapsed_millis: Some(
                        u64::try_from(now.saturating_duration_since(gate.started).as_millis())
                            .unwrap_or(u64::MAX),
                    ),
                    authoritative: true,
                    attempt_id: Some(gate.attempt.clone()),
                    failures: (work.failures > 0).then_some(work.failures),
                    diagnostic: None,
                },
                now,
            );
            // What the attempt's record in SDScheduler would show, which a
            // recording scripts rather than runs.
            if let Some(progress) = shared.authoritative_gate_progress.as_mut() {
                progress.show_attempt(Some(&seeddesk_workflow::live_gate::LiveGateState {
                    jobs: gate.jobs,
                    ..Default::default()
                }));
            }
            // A gate tests a commit its host has not accepted yet: nothing
            // is offered while it runs.
            work.untested = false;
            shared.build_ready = false;
            shared.host_revision += 1;
            offer(mutator, &identity, Offered::Nothing);
            let shared = &mut mutator.chats[index].shared;
            shared.workspace_status = Some(CHECK_REQUIRED_STATUS.to_owned());
        }
        "passed" | "failed" => {
            let Some(gate) = work.gate.take() else {
                return Err(format!(
                    "line {line}: no gate of {:?} runs to end",
                    chat.title
                ));
            };
            let succeeded = state == "passed";
            let finished = crate::GateLifecycleEvent::Finished {
                attempt_id: gate.attempt,
                elapsed: now.saturating_duration_since(gate.started),
                succeeded,
                host_unusable: false,
                app_size_advisories: Vec::new(),
                jobs: gate.jobs.map(|jobs| finished_jobs(jobs, succeeded)),
                app_work: Vec::new(),
            };
            write(mutator, chat, finished.transcript_record(), None)?;
            let index = index_of(mutator, &identity);
            let shared = &mut mutator.chats[index].shared;
            shared.authoritative_gate_progress = None;
            shared.build_ready = succeeded;
            shared.host_revision += 1;
            if succeeded {
                offer(mutator, &identity, Offered::Try);
            } else {
                work.failures += 1;
                offer(mutator, &identity, Offered::Nothing);
                mutator.chats[index].shared.workspace_status =
                    Some(CHECK_REQUIRED_STATUS.to_owned());
            }
        }
        other => return Err(format!("line {line}: no gate is {other:?}")),
    }
    mutator.frames.invalidate();
    Ok(())
}

/// A finished gate's jobs, from how far it had got while it ran: every one
/// passed when it `succeeded`; otherwise one failed, the ones that had
/// passed stay passed and the rest never finished.
fn finished_jobs(
    jobs: seeddesk_workflow::live_gate::GateJobCounts,
    succeeded: bool,
) -> seeddesk_workflow::live_gate::GateJobCounts {
    let total = jobs.to_run();
    let (passed, failed) = if succeeded {
        (total, 0)
    } else {
        let failed = total.min(1);
        (jobs.passed.min(total - failed), failed)
    };
    seeddesk_workflow::live_gate::GateJobCounts {
        pending: total - passed - failed,
        running: 0,
        passed,
        proven: jobs.proven,
        failed,
    }
}

fn queue(mutator: &mut Mutator, identity: &str, title: &str, untested: bool) {
    offer(mutator, identity, Offered::Handed { untested });
    propose(mutator, identity, title, ProposalStatus::Queued);
}

fn land(mutator: &mut Mutator, identity: &str, title: &str) -> Result<(), String> {
    use crate::host::runtime::NO_CHANGES_STATUS;
    // The commit it landed as: 40 hexadecimal digits, the same in every
    // recording.
    let landed = format!("1a9ded00{}", identity);
    propose(
        mutator,
        identity,
        title,
        ProposalStatus::Landed {
            canonical_oid: landed.clone(),
        },
    );
    mutator
        .chat_store
        .write_chat_merged(identity, &landed)
        .map_err(|error| format!("record that {title:?} landed: {error:#}"))?;
    let index = index_of(mutator, identity);
    mutator.chats[index].chat.merged = Some(landed);
    offer(mutator, identity, Offered::Nothing);
    let shared = &mut mutator.chats[index].shared;
    shared.build_ready = false;
    shared.workspace_status = Some(NO_CHANGES_STATUS.to_owned());
    shared.host_revision += 1;
    mutator.readiness.models = true;
    mutator.frames.invalidate();
    Ok(())
}

/// Gives the chat's proposal `status` in the merge manager's snapshot, as
/// the manager's next one would, submitting it first when the manager holds
/// none of the chat's: the row's merge badge reads it there.
fn propose(mutator: &mut Mutator, identity: &str, title: &str, status: ProposalStatus) {
    let number = index_of(mutator, identity) + 1;
    let Some(held) = mutator.merge_manager_model.snapshot.as_deref() else {
        return;
    };
    let mut snapshot = held.clone();
    let chat_id = format!("mutator/{identity}/chat-{number}");
    let now = now_unix_ms();
    match snapshot
        .proposals
        .iter_mut()
        .find(|proposal| proposal.chat_id == chat_id)
    {
        Some(proposal) => proposal.status = status,
        None => {
            let mut proposal = crate::tests_prelude::test_proposal(&chat_id, status);
            proposal.proposal_id = format!("f007a11c-0000-4000-9000-{number:012x}");
            title.clone_into(&mut proposal.title);
            proposal.worktree = PathBuf::from(format!("/worktrees/chat-{number}-{identity}"));
            proposal.base_oid = snapshot.canonical.observed_oid.clone().unwrap_or_default();
            proposal.commit_oid = format!("c0331700{identity}");
            proposal.submitted_unix_ms = now;
            proposal.approved_unix_ms = Some(now);
            snapshot.proposals.push(proposal);
        }
    }
    mutator.merge_manager_model.snapshot = Some(Arc::new(snapshot));
    mutator.readiness.manager = true;
    mutator.readiness.models = true;
    mutator.frames.invalidate();
}

/// Marks restart required and pushes `restart_probe.next_check` 24h ahead so the window's own repo
/// probe does not overwrite the scripted restart state.
fn require_restart(mutator: &mut Mutator) {
    let probe = &mut mutator.workers.restart_probe;
    probe.next_check = seeddesk_core::clock::behaviour() + Duration::from_secs(24 * 60 * 60);
    probe.broker_required = true;
    if probe.readiness != Some(crate::RestartReadiness::Kept) {
        probe.readiness = Some(crate::RestartReadiness::Kept);
        mutator.frames.invalidate();
    }
    if !probe.required {
        probe.required = true;
        mutator
            .window
            .set_title(crate::frontend::restart::RESTART_REQUIRED_TITLE);
        mutator.frames.invalidate();
    }
}

/// Advances running gate timers in whole seconds between cues and re-asserts `require_restart` so
/// in-flight restart probes cannot clear the Restart SeedDesk offer.
fn follow_scripted_work(mutator: &mut Mutator, recorder: &mut Recorder) {
    let now = seeddesk_core::clock::behaviour();
    for gate in recorder
        .work
        .values_mut()
        .filter_map(|work| work.gate.as_mut())
    {
        let second = now.saturating_duration_since(gate.started).as_secs();
        if second != gate.drawn {
            gate.drawn = second;
            mutator.frames.invalidate();
        }
    }
    if recorder.restart {
        require_restart(mutator);
    }
}

/// Completes a started review with fixture blocked network attempts and finished summary (rendered
/// as card bands); requires the agent to be resting first.
fn finish_review(
    mutator: &mut Mutator,
    index: usize,
    title: &str,
    line: usize,
) -> Result<(), String> {
    let chat = &mutator.chats[index];
    if chat.chat.status != ChatStatus::Ready {
        return Err(format!(
            "line {line}: {title:?} is still working on its review, which ends with its agent's answer: `reply` in it first"
        ));
    }
    let Some(snapshot) = chat.shared.quarantine.as_ref() else {
        return Err(format!(
            "line {line}: {title:?} is no Quarantine chat a review the hand started created"
        ));
    };
    let Some(role) = snapshot.record.as_ref().map(|record| record.role) else {
        return Err(format!("line {line}: {title:?} has no Quarantine record"));
    };
    let finished =
        crate::frontend::quarantine::fixtures::fixture_snapshot(role, chat.chat.group.as_deref());
    // A host reports new evidence in a status of a newer revision, which is
    // what the card's layout is kept by.
    let shared = &mut mutator.chats[index].shared;
    shared.host_revision += 1;
    let snapshot = shared
        .quarantine
        .as_mut()
        .expect("the snapshot was read above");
    snapshot.blocked_egress = finished.blocked_egress;
    snapshot.review_summary = finished.review_summary;
    mutator.frames.invalidate();
    Ok(())
}

/// Clear submission_described_from so Stop disappears immediately when the scripted agent finishes.
fn rested(mutator: &mut Mutator, identity: &str) {
    let index = index_of(mutator, identity);
    let shared = &mut mutator.chats[index].shared;
    if let Some(revision) = shared.submission_described_from.take() {
        shared.host_revision = shared.host_revision.max(revision);
    }
    shared.agent_input_snapshots_awaited = 0;
    mutator.frames.invalidate();
}

fn write(
    mutator: &mut Mutator,
    chat: &mut ScriptedChat,
    record: TranscriptRecord,
    status: Option<ChatStatus>,
) -> Result<(), String> {
    let log = match &mut chat.recorder {
        Some(log) => log,
        None => chat.recorder.insert(
            mutator
                .chat_store
                .open_recorder(&chat.identity)
                .map_err(|error| format!("open the log of {:?}: {error:#}", chat.title))?,
        ),
    };
    log.record(&record)
        .map_err(|error| format!("record in {:?}: {error:#}", chat.title))?;
    let index = index_of(mutator, &chat.identity);
    if let Some(status) = status {
        mutator.chats[index].chat.status = status;
    }
    mutator.poll_shared_tail_at(index);
    mutator.frames.invalidate();
    Ok(())
}
