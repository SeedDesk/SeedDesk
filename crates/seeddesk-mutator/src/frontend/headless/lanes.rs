//! Lanes intercept worker/disk threads so tests step them deterministically (`run`, `deliver`,
//! `finish`, `queued`) instead of racing real-time completion; `whole_turn` holds jobs in lanes
//! while `turn` drains pre-turn jobs oldest-first before polling (applying answers on the next
//! turn).
//! Manual queue takeover (`take_disk_queue`, `ManualDraftWorker`) is refused while a lane holds
//! work; `FREE` lists the only threads still running asynchronously.

use super::*;
use crate::events::mpsc;
use crate::frontend::auxiliary::{VmScreenRequest, VmScreenResult};
use crate::frontend::changed_files::{
    ChangedFilesOperation, ChangedFilesOperationRequest, ChangedFilesOperationResult,
};
use crate::frontend::filesystem::{Completion, Filesystem, FilesystemExecutor};
use crate::frontend::pi_models::PiModelsRead;
use crate::frontend::restart::{RestartBuildResult, RestartRequestResult};
use crate::frontend::runtime::{mutator_ui_turn, MutatorTurn};
use crate::frontend::state::{
    ClipboardPaste, FileDropTransfer, FrontendDraftOperation, FrontendDraftOperationResult,
    FrontendWorkers, VideoThumbnailRequest, VideoThumbnailResult,
};
use crate::storage::{ChatStorageRequest, ChatStorageResult};
use crate::{
    ActiveGenerationProbeResult, ChatStoreObservationResult, RestartProbeResult,
    WorkspaceCleanupResult, WorkspaceObservationResult,
};

/// What still runs or arrives by itself in a headless window, and why: every
/// thread of a test's process that is not a lane. A test that judges what
/// such a source changes waits for the event itself.
pub(crate) const FREE: &[(&str, &str)] = &[
    (
        "the guardian, hosts, sandboxes and providers of a hosted window",
        "they are real programs that answer in real time; the window's waits turn it until \
         they have, and each of those turns answers the window's own lanes as `turn` says",
    ),
    (
        "headless-guardian, mutator-host-operations, mutator-guardian-operations, \
         preview-broker-fixture",
        "a hosted window's guardian thread, the production pumps that carry its host and \
         guardian operations to those real programs (`hosted.rs`, and \
         `serve_host_operations` in `headless.rs` for a test that stands up hosts of its \
         own), and the stand-in preview broker: they answer as the programs they stand for \
         do, in real time",
    ),
    (
        "mutator-filesystem, the window's own",
        "assembly starts it before the disk lane takes its queue over; the queue the lane \
         installs replaces the one it reads, which ends its loop, and the product keeps no \
         handle to join it by, so it ends by itself, unjoined. It was asked nothing. The \
         lane's own thread is named lane-filesystem",
    ),
    (
        "mutator-draft-store, mutator-chat-storage, mutator-changed-files, mutator-vm-screen, \
         mutator-video-thumbnail, once their lanes are dropped",
        "the window's own workers carry their lanes' jobs; when the lanes are dropped with the \
         window their queues close and they end by themselves, unjoined, because the product \
         keeps no handle to join them by",
    ),
    (
        "mutator-diff-pages",
        "a diff the changed-files lane reads starts it to serve the diff's pages to the \
         review window's socket (`frontend/changed_files.rs`); it delivers nothing into the \
         window",
    ),
    (
        "mutator-change-authors, mutator-manager-operations",
        "the window reaches their queues only through its own code, so the test setup cannot \
         stand between the two",
    ),
    (
        "the threads a poll of the window starts for one answer: \
         mutator-chat-store-observation, mutator-workspace-observation, \
         mutator-shared-workspace-observation, mutator-workspace-cleanup-*, \
         mutator-restart-probe, mutator-generation-probe, mutator-restart-request, \
         mutator-restart-build, mutator-pi-models, mutator-clipboard-reader, \
         mutator-file-drop-reader",
        "they start where the window's own code starts them, which nothing outside that \
         code can hold, and run until they answer. Their answers are lanes: an answer waits \
         in its lane until the test delivers it, and a lane waits its threads out when the \
         test runs or finishes it and when a partial turn answers it. A workspace cleanup, \
         a restart request and a restart build change the disk before their answer is held \
         (worktrees removed, records deleted, restart notices written, a build kept): what \
         they write is deterministic only once their lane has waited them out",
    ),
    (
        "mutator-transcript-restore",
        "the window reads a chat's saved transcript on a thread whose reply queue it makes \
         inside its own code for each read (`frontend/chat_interaction.rs`), so the test \
         setup cannot stand between the thread and the window: its answer reaches the \
         window whenever it arrives",
    ),
    (
        "mutator-clipboard-writer, mutator-history-release",
        "the window writes what it offers on the clipboard to another client's pipe, and \
         drops a released transcript history, on threads of their own that end by themselves \
         and deliver nothing into the window",
    ),
    (
        "mutator-storage-space",
        "the storage-space probe makes the reply queue of each observation inside its own \
         code (`frontend/workspace_space.rs`), so the test setup cannot stand between the \
         thread and the window",
    ),
    (
        "the panels' own readers: Test Jobs history, catalog and export, servers, the Release \
         Gate's read, status, gather, control and page, the Flake hunt, backup, conflict \
         hand-back, the end of a merge repair, chat search, diff pages, account sign-in and \
         its readers, provider setup checks",
        "each panel makes the reply queue of its reader inside its own code for each request, \
         so the test setup cannot stand between the thread and the window",
    ),
    (
        "mutator-paragraph",
        "the text shaping workers the window's layout starts when it first needs them \
         (`seeddesk-mutator-paint`'s `paint/text_layout.rs`, `ui/transcript/cache/active.rs`); their results arrive \
         whenever they are ready, where that code starts them",
    ),
    (
        "mutator-usage",
        "the usage poller a run of the disk job `usage-claim` starts, which lives as long as \
         the process; a test that does not want it switches usage polling off before that job \
         runs",
    ),
    (
        "mutator-gpu-disposal and the graphics driver's threads",
        "a window drawing on a graphics device hands its renderer to a thread of its own to \
         dispose of (`gpu.rs`), and the device's driver runs threads of its own; neither \
         delivers anything into a turn",
    ),
    (
        "mutator-test-desk, mutator-test-desk-selection",
        "the stand-in desktop is a second thread on a real socket, and it writes a selection \
         the window reads on a thread of its own; `settle` orders the desk by a round trip, \
         and a whole turn runs on a loop the desk cannot reach",
    ),
    (
        "mutator-disk-cleanup, mutator-cleanup-overflow",
        "the process's deferred cleanup changes the disk and delivers nothing into the window",
    ),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lane {
    Filesystem,
    Drafts,
    ChatStorage,
    ChangedFiles,
    VmScreen,
    Thumbnails,
    StoreObservation,
    /// `mutator-workspace-observation` and
    /// `mutator-shared-workspace-observation`: a chat's workspace.
    WorkspaceObservation,
    /// `mutator-workspace-cleanup-*`: the removal of a chat's workspace.
    WorkspaceCleanup,
    RestartProbe,
    GenerationProbe,
    RestartRequest,
    RestartBuild,
    /// `mutator-pi-models`: the models Pi lists.
    PiModels,
    Pastes,
    Drops,
}

impl Lane {
    pub(crate) const ALL: [Self; 16] = [
        Self::Filesystem,
        Self::Drafts,
        Self::ChatStorage,
        Self::ChangedFiles,
        Self::VmScreen,
        Self::Thumbnails,
        Self::StoreObservation,
        Self::WorkspaceObservation,
        Self::WorkspaceCleanup,
        Self::RestartProbe,
        Self::GenerationProbe,
        Self::RestartRequest,
        Self::RestartBuild,
        Self::PiModels,
        Self::Pastes,
        Self::Drops,
    ];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Filesystem => "mutator-filesystem",
            Self::Drafts => "mutator-draft-store",
            Self::ChatStorage => "mutator-chat-storage",
            Self::ChangedFiles => "mutator-changed-files",
            Self::VmScreen => "mutator-vm-screen",
            Self::Thumbnails => "mutator-video-thumbnail",
            Self::StoreObservation => "mutator-chat-store-observation",
            Self::WorkspaceObservation => "mutator-workspace-observation",
            Self::WorkspaceCleanup => "mutator-workspace-cleanup",
            Self::RestartProbe => "mutator-restart-probe",
            Self::GenerationProbe => "mutator-generation-probe",
            Self::RestartRequest => "mutator-restart-request",
            Self::RestartBuild => "mutator-restart-build",
            Self::PiModels => "mutator-pi-models",
            Self::Pastes => "mutator-clipboard-reader",
            Self::Drops => "mutator-file-drop-reader",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Queued {
    pub(crate) lane: Lane,
    /// Jobs handed to this lane whose answers the window has not applied: unrun + kept + unpolled
    /// delivered for disk; waiting request + kept for workers (queue cap 1, except drafts cap 2 so
    /// 1 waiting means 1 or 2).
    /// For reply lanes, counts only kept answers; whether a thread is still running is unknown
    /// until waited out.
    pub(crate) unapplied: usize,
    /// The keys of the jobs run whose answers are kept, oldest first.
    pub(crate) kept: Vec<String>,
}

/// Distinct from mutator-filesystem so thread-name counts distinguish the lane thread from the
/// assembly thread.
const DISK_LANE_THREAD: &str = "lane-filesystem";

/// How long one job may take on a machine doing nothing else, before a test
/// waiting for its answer gives the job up as stuck. A hang guard: it
/// decides nothing.
const JOB: Duration = Duration::from_secs(30);

/// Arbitrary bound on pre-poll delivered answers per worker lane (decides nothing, unlike worker
/// request queues which preserve assembly's exact sizes).
const DELIVERED: usize = 16;

enum Order {
    Run,
    Deliver,
}

type SyncReplyLane<T> = ReplyLane<T, mpsc::SyncSender<T>>;

pub(super) struct Lanes {
    disk: DiskLane,
    drafts: WorkerLane<FrontendDraftOperation, FrontendDraftOperationResult>,
    chat_storage: WorkerLane<ChatStorageRequest, ChatStorageResult>,
    changed_files: WorkerLane<ChangedFilesOperationRequest, ChangedFilesOperationResult>,
    vm_screen: WorkerLane<VmScreenRequest, VmScreenResult>,
    thumbnails: WorkerLane<VideoThumbnailRequest, VideoThumbnailResult>,
    store_observation: SyncReplyLane<ChatStoreObservationResult>,
    workspace_observation: SyncReplyLane<WorkspaceObservationResult>,
    workspace_cleanup: ReplyLane<WorkspaceCleanupResult>,
    restart_probe: ReplyLane<RestartProbeResult>,
    generation_probe: ReplyLane<ActiveGenerationProbeResult>,
    restart_request: ReplyLane<RestartRequestResult>,
    restart_build: ReplyLane<RestartBuildResult>,
    pi_models: ReplyLane<PiModelsRead>,
    pastes: ReplyLane<ClipboardPaste>,
    drops: SyncReplyLane<FileDropTransfer>,
}

impl Lanes {
    /// Takes the workers of `mutator` over before it has asked them anything.
    pub(super) fn of(mutator: &mut Mutator) -> Self {
        let disk = DiskLane::install(mutator);
        let w = &mut mutator.workers;
        Self {
            disk,
            store_observation: ReplyLane::install(
                Lane::StoreObservation,
                w,
                Some(1),
                |w| {
                    (
                        &mut w.chat_store_observation_sender,
                        &mut w.chat_store_observation_receiver,
                    )
                },
                |a| format!("observation-{}", a.serial),
            ),
            workspace_observation: ReplyLane::install(
                Lane::WorkspaceObservation,
                w,
                Some(1),
                |w| {
                    (
                        &mut w.workspace_observation_sender,
                        &mut w.workspace_observation_receiver,
                    )
                },
                |a| a.chat_identity.clone(),
            ),
            workspace_cleanup: ReplyLane::install(
                Lane::WorkspaceCleanup,
                w,
                None,
                |w| {
                    (
                        &mut w.workspace_cleanup_sender,
                        &mut w.workspace_cleanup_receiver,
                    )
                },
                |a| a.identity.clone(),
            ),
            restart_probe: ReplyLane::install(
                Lane::RestartProbe,
                w,
                None,
                |w| (&mut w.restart_probe_sender, &mut w.restart_probe_receiver),
                |_| "restart-probe".to_owned(),
            ),
            generation_probe: ReplyLane::install(
                Lane::GenerationProbe,
                w,
                None,
                |w| {
                    (
                        &mut w.active_generation_sender,
                        &mut w.active_generation_receiver,
                    )
                },
                |_| "generation-probe".to_owned(),
            ),
            restart_request: ReplyLane::install(
                Lane::RestartRequest,
                w,
                None,
                |w| {
                    (
                        &mut w.restart_request_sender,
                        &mut w.restart_request_receiver,
                    )
                },
                |_| "restart-request".to_owned(),
            ),
            restart_build: ReplyLane::install(
                Lane::RestartBuild,
                w,
                None,
                |w| (&mut w.restart_build_sender, &mut w.restart_build_receiver),
                |_| "restart-build".to_owned(),
            ),
            pi_models: ReplyLane::install(
                Lane::PiModels,
                w,
                None,
                |w| (&mut w.pi_models_sender, &mut w.pi_models_receiver),
                |_| "pi-models".to_owned(),
            ),
            pastes: ReplyLane::install(
                Lane::Pastes,
                w,
                None,
                |w| (&mut w.paste_sender, &mut w.paste_receiver),
                |a| a.chat_identity.clone(),
            ),
            drops: ReplyLane::install(
                Lane::Drops,
                w,
                Some(crate::frontend::limits::MAX_PENDING_FILE_DROPS),
                |w| (&mut w.file_drop_sender, &mut w.file_drop_receiver),
                |a| a.chat_identity.clone(),
            ),
            drafts: WorkerLane::between(
                Lane::Drafts,
                &mut w.draft_operation_sender,
                &mut w.draft_operation_receiver,
                crate::frontend::limits::MAX_FRONTEND_DRAFT_OPERATIONS,
                draft_key,
                draft_answered_again,
                |request: &FrontendDraftOperation| {
                    matches!(
                        request,
                        FrontendDraftOperation::Checkpoint { .. }
                            | FrontendDraftOperation::WishlistCheckpoint(_)
                    )
                },
            ),
            chat_storage: WorkerLane::single(
                Lane::ChatStorage,
                w.chat_storage_sender
                    .as_mut()
                    .expect("assembly starts the storage worker"),
                &mut w.chat_storage_receiver,
                |request: &ChatStorageRequest| request.identity.clone(),
            ),
            changed_files: WorkerLane::single(
                Lane::ChangedFiles,
                &mut w.changed_files_operation_sender,
                &mut w.changed_files_operation_receiver,
                changed_files_key,
            ),
            vm_screen: WorkerLane::single(
                Lane::VmScreen,
                &mut w.vm_screen_sender,
                &mut w.vm_screen_receiver,
                |request: &VmScreenRequest| request.chat.clone(),
            ),
            thumbnails: WorkerLane::single(
                Lane::Thumbnails,
                &mut w.video_thumbnail_sender,
                &mut w.video_thumbnail_receiver,
                |request: &VideoThumbnailRequest| request.path.display().to_string(),
            ),
        }
    }

    fn worker(&mut self, lane: Lane) -> Option<&mut dyn Stepped> {
        match lane {
            Lane::Drafts => Some(&mut self.drafts),
            Lane::ChatStorage => Some(&mut self.chat_storage),
            Lane::ChangedFiles => Some(&mut self.changed_files),
            Lane::VmScreen => Some(&mut self.vm_screen),
            Lane::Thumbnails => Some(&mut self.thumbnails),
            _ => None,
        }
    }

    fn worker_ref(&self, lane: Lane) -> Option<&dyn Stepped> {
        match lane {
            Lane::Drafts => Some(&self.drafts),
            Lane::ChatStorage => Some(&self.chat_storage),
            Lane::ChangedFiles => Some(&self.changed_files),
            Lane::VmScreen => Some(&self.vm_screen),
            Lane::Thumbnails => Some(&self.thumbnails),
            _ => None,
        }
    }

    fn reply(&mut self, lane: Lane) -> Option<&mut dyn Replied> {
        match lane {
            Lane::StoreObservation => Some(&mut self.store_observation),
            Lane::WorkspaceObservation => Some(&mut self.workspace_observation),
            Lane::WorkspaceCleanup => Some(&mut self.workspace_cleanup),
            Lane::RestartProbe => Some(&mut self.restart_probe),
            Lane::GenerationProbe => Some(&mut self.generation_probe),
            Lane::RestartRequest => Some(&mut self.restart_request),
            Lane::RestartBuild => Some(&mut self.restart_build),
            Lane::PiModels => Some(&mut self.pi_models),
            Lane::Pastes => Some(&mut self.pastes),
            Lane::Drops => Some(&mut self.drops),
            _ => None,
        }
    }

    fn reply_ref(&self, lane: Lane) -> Option<&dyn Replied> {
        match lane {
            Lane::StoreObservation => Some(&self.store_observation),
            Lane::WorkspaceObservation => Some(&self.workspace_observation),
            Lane::WorkspaceCleanup => Some(&self.workspace_cleanup),
            Lane::RestartProbe => Some(&self.restart_probe),
            Lane::GenerationProbe => Some(&self.generation_probe),
            Lane::RestartRequest => Some(&self.restart_request),
            Lane::RestartBuild => Some(&self.restart_build),
            Lane::PiModels => Some(&self.pi_models),
            Lane::Pastes => Some(&self.pastes),
            Lane::Drops => Some(&self.drops),
            _ => None,
        }
    }

    /// Hands the draft lane's queues over to a test that answers the
    /// window's draft requests itself (`ManualDraftWorker`), refused while
    /// the lane holds work.
    pub(super) fn take_drafts(&mut self) -> Result<(), String> {
        self.drafts.take()
    }
}

fn draft_key(request: &FrontendDraftOperation) -> String {
    match request {
        FrontendDraftOperation::FenceRecovery { .. } => "fence-recovery",
        FrontendDraftOperation::WishlistCheckpoint(_) => "wishlist-checkpoint",
        FrontendDraftOperation::StageAttachment { .. } => "stage-attachment",
        FrontendDraftOperation::StageDroppedFile { .. } => "stage-dropped-file",
        FrontendDraftOperation::Checkpoint { .. } => "checkpoint",
        FrontendDraftOperation::RecoverAttachment(_) => "recover-attachment",
        FrontendDraftOperation::AbandonAttachment(_) => "abandon-attachment",
        FrontendDraftOperation::FenceOpeningCopies { .. } => "fence-opening-copies",
    }
    .to_owned()
}

/// First checkpoint with a recovery owner emits RecoveryOwnership before answering the checkpoint
/// itself.
fn draft_answered_again(answer: &FrontendDraftOperationResult) -> bool {
    matches!(
        answer,
        FrontendDraftOperationResult::RecoveryOwnership { error: None }
    )
}

fn changed_files_key(request: &ChangedFilesOperationRequest) -> String {
    let what = match &request.operation {
        ChangedFilesOperation::List { .. } => "list",
        ChangedFilesOperation::Diff { .. } => "diff",
    };
    format!("{what}:{}", request.chat)
}

/// A worker that answers every request exactly once.
fn answered_once<Answer>(_: &Answer) -> bool {
    false
}

fn claims_nothing<Request>(_: &Request) -> bool {
    false
}

trait Stepped {
    fn taken(&self) -> bool;
    /// Whether the window has handed the lane a request it has not run.
    fn waiting(&self) -> bool;
    /// The keys of the jobs run whose answers are kept, oldest first.
    fn kept(&self) -> Vec<String>;
    /// Runs the oldest waiting request and keeps its answers, returning `None` if empty.
    /// If `unclaimed` is true, window recovery ownership is not yet established, so a claiming
    /// request would have the worker query a guardian first.
    fn run(&mut self, unclaimed: bool) -> Result<Option<String>, String>;
    /// Puts the oldest kept answers where the window polls them; `None`
    /// when none is kept.
    fn deliver(&mut self) -> Result<Option<String>, String>;
}

struct WorkerLane<Request, Answer> {
    lane: Lane,
    /// What the window hands over, in the queue it now sends into.
    handed: mpsc::Receiver<Request>,
    /// The worker's own queue, and where it answers.
    worker: mpsc::SyncSender<Request>,
    answers: mpsc::Receiver<Answer>,
    /// Where a delivered answer goes: the queue the window now polls.
    window: mpsc::SyncSender<Answer>,
    /// The answers of each job run, with the job's key, oldest first.
    kept: VecDeque<(String, Vec<Answer>)>,
    key: fn(&Request) -> String,
    /// Whether the worker answers the same request again after this answer.
    answered_again: fn(&Answer) -> bool,
    /// Whether the worker claims the window's recovery ownership from its
    /// guardian before it carries this request out, while it has none.
    claims: fn(&Request) -> bool,
    taken: bool,
}

impl<Request, Answer> WorkerLane<Request, Answer> {
    fn single(
        lane: Lane,
        requests: &mut mpsc::SyncSender<Request>,
        answers: &mut mpsc::Receiver<Answer>,
        key: fn(&Request) -> String,
    ) -> Self {
        Self::between(
            lane,
            requests,
            answers,
            1,
            key,
            answered_once,
            claims_nothing,
        )
    }

    fn between(
        lane: Lane,
        requests: &mut mpsc::SyncSender<Request>,
        answers: &mut mpsc::Receiver<Answer>,
        requests_held: usize,
        key: fn(&Request) -> String,
        answered_again: fn(&Answer) -> bool,
        claims: fn(&Request) -> bool,
    ) -> Self {
        let (handing, handed) = mpsc::sync_channel(requests_held);
        let (window, polled) = mpsc::sync_channel(DELIVERED);
        Self {
            lane,
            handed,
            worker: std::mem::replace(requests, handing),
            answers: std::mem::replace(answers, polled),
            window,
            kept: VecDeque::new(),
            key,
            answered_again,
            claims,
            taken: false,
        }
    }

    fn refuse_if_taken(&self) -> Result<(), String> {
        if self.taken {
            return Err(format!(
                "the test took lane {} over and answers its jobs itself",
                self.lane.name()
            ));
        }
        Ok(())
    }

    fn take(&mut self) -> Result<(), String> {
        self.refuse_if_taken()?;
        if self.waiting() || !self.kept.is_empty() {
            return Err(format!(
                "the test takes lane {} over while it holds work the window waits for; \
                 finish it first",
                self.lane.name()
            ));
        }
        self.taken = true;
        Ok(())
    }
}

impl<Request, Answer> WorkerLane<Request, Answer> {
    /// Transfers the worker queues to the test for manual request handling, preserving assembly's
    /// request queue capacity; refused while the lane holds work.
    fn hand_over(
        &mut self,
        requests: &mut mpsc::SyncSender<Request>,
        answers: &mut mpsc::Receiver<Answer>,
        requests_held: usize,
    ) -> Result<(mpsc::Receiver<Request>, mpsc::SyncSender<Answer>), String> {
        self.take()?;
        let (sender, handed) = mpsc::sync_channel(requests_held);
        let (results, polled) = mpsc::sync_channel(DELIVERED);
        *requests = sender;
        *answers = polled;
        Ok((handed, results))
    }
}

impl<Request, Answer> Stepped for WorkerLane<Request, Answer> {
    fn taken(&self) -> bool {
        self.taken
    }

    fn waiting(&self) -> bool {
        !self.taken && self.handed.is_ready()
    }

    fn kept(&self) -> Vec<String> {
        self.kept.iter().map(|(key, _)| key.clone()).collect()
    }

    fn run(&mut self, unclaimed: bool) -> Result<Option<String>, String> {
        self.refuse_if_taken()?;
        let Ok(request) = self.handed.try_recv() else {
            return Ok(None);
        };
        let lane = self.lane.name();
        let key = (self.key)(&request);
        if unclaimed && (self.claims)(&request) {
            return Err(format!(
                "lane {lane} would run {key} in a window whose recovery ownership is not \
                 established: the worker would first ask the window's guardian, which this \
                 test holds and does not answer. A test of such a window answers the draft \
                 requests itself (`ManualDraftWorker`)"
            ));
        }
        if self.worker.send(request).is_err() {
            return Err(format!(
                "the thread of lane {lane} is gone: a job it ran panicked"
            ));
        }
        let guard =
            seeddesk_test_seal::hang_guard::deadline(crate::tests_prelude::test_budget(JOB));
        let mut answers = Vec::new();
        loop {
            let Some(remaining) = seeddesk_test_seal::hang_guard::remaining(guard) else {
                return Err(format!(
                    "lane {lane} did not answer {key} within its budget: the job it runs is \
                     stuck\n{}",
                    seeddesk_core::clock::harness::watchdog_report()
                ));
            };
            match self.answers.recv_timeout(remaining) {
                Ok(answer) => {
                    let again = (self.answered_again)(&answer);
                    answers.push(answer);
                    if !again {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(format!(
                        "the thread of lane {lane} is gone: a job it ran panicked"
                    ));
                }
            }
        }
        self.kept.push_back((key.clone(), answers));
        Ok(Some(key))
    }

    fn deliver(&mut self) -> Result<Option<String>, String> {
        self.refuse_if_taken()?;
        let Some((key, answers)) = self.kept.pop_front() else {
            return Ok(None);
        };
        for answer in answers {
            match self.window.try_send(answer) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(_)) => {
                    return Err(format!(
                        "lane {} delivered {DELIVERED} answers the window has not polled; \
                         {key} cannot follow them",
                        self.lane.name()
                    ));
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    return Err(format!(
                        "lane {} cannot deliver {key}: the window no longer polls the lane's \
                         queue, because the test gave it a queue of its own after the window \
                         had handed the lane this job",
                        self.lane.name()
                    ));
                }
            }
        }
        Ok(Some(key))
    }
}

trait Replied {
    /// The keys of the answers kept, oldest first.
    fn kept(&self) -> Vec<String>;
    /// Waits for every thread the window has started for this lane so far
    /// to end, keeping what they answered; the keys of those answers.
    fn wait_out(&mut self, mutator: &mut Mutator) -> Result<Vec<String>, String>;
    /// Puts the oldest kept answer where the window polls it; `None` when
    /// none is kept.
    fn deliver(&mut self) -> Result<Option<String>, String>;
    /// Gets the lane out of the way: the threads the window starts from
    /// then on answer it directly, as in a session. Refused while the lane
    /// keeps answers, or a thread started before still answers it.
    #[allow(dead_code)]
    fn take(&mut self, mutator: &mut Mutator) -> Result<(), String>;
}

trait ReplyChannel<Answer>: Sized {
    fn open(capacity: Option<usize>) -> (Self, mpsc::Receiver<Answer>);
}

impl<Answer> ReplyChannel<Answer> for mpsc::Sender<Answer> {
    fn open(capacity: Option<usize>) -> (Self, mpsc::Receiver<Answer>) {
        debug_assert!(capacity.is_none());
        mpsc::channel()
    }
}

impl<Answer> ReplyChannel<Answer> for mpsc::SyncSender<Answer> {
    fn open(capacity: Option<usize>) -> (Self, mpsc::Receiver<Answer>) {
        mpsc::sync_channel(capacity.expect("bounded reply lane capacity"))
    }
}

/// Captures replies from one-shot window-spawned threads by swapping in a fresh window sender and
/// draining the old receiver until all cloned thread senders drop—requiring no window-side
/// bookkeeping.
struct ReplyLane<Answer, S = mpsc::Sender<Answer>> {
    lane: Lane,
    /// Where the threads the window starts now answer.
    answers: mpsc::Receiver<Answer>,
    capacity: Option<usize>,
    endpoints: fn(&mut FrontendWorkers) -> (&mut S, &mut mpsc::Receiver<Answer>),
    /// Where a delivered answer goes: the queue the window polls.
    window: mpsc::SyncSender<Answer>,
    /// The answers the threads gave, with their keys, oldest first.
    kept: VecDeque<(String, Answer)>,
    key: fn(&Answer) -> String,
    taken: bool,
}

impl<Answer, S: ReplyChannel<Answer>> ReplyLane<Answer, S> {
    fn install(
        lane: Lane,
        workers: &mut FrontendWorkers,
        capacity: Option<usize>,
        endpoints: fn(&mut FrontendWorkers) -> (&mut S, &mut mpsc::Receiver<Answer>),
        key: fn(&Answer) -> String,
    ) -> Self {
        let (sender, answers) = S::open(capacity);
        let (window, receiver) = mpsc::sync_channel(DELIVERED);
        let (slot_sender, slot_receiver) = endpoints(workers);
        *slot_sender = sender;
        *slot_receiver = receiver;
        Self {
            lane,
            answers,
            capacity,
            endpoints,
            window,
            kept: VecDeque::new(),
            key,
            taken: false,
        }
    }

    fn renew(&self, workers: &mut FrontendWorkers) -> mpsc::Receiver<Answer> {
        let (sender, answers) = S::open(self.capacity);
        *(self.endpoints)(workers).0 = sender;
        answers
    }
}

impl<Answer, S: ReplyChannel<Answer>> Replied for ReplyLane<Answer, S> {
    fn kept(&self) -> Vec<String> {
        self.kept.iter().map(|(key, _)| key.clone()).collect()
    }

    fn wait_out(&mut self, mutator: &mut Mutator) -> Result<Vec<String>, String> {
        if self.taken {
            return Ok(Vec::new());
        }
        let replacement = self.renew(&mut mutator.workers);
        let old = std::mem::replace(&mut self.answers, replacement);
        let guard =
            seeddesk_test_seal::hang_guard::deadline(crate::tests_prelude::test_budget(JOB));
        let mut batch = Vec::new();
        loop {
            let Some(remaining) = seeddesk_test_seal::hang_guard::remaining(guard) else {
                return Err(format!(
                    "a thread of lane {} still runs after its budget: it is stuck. A clipboard \
                     or drop reader waits for a pipe the desk writes only once the window's \
                     request has reached it, so the window is settled before its readers are \
                     waited out; a restart request waits `RESTART_NOTICE_DISARM_GRACE` of real \
                     time before it answers\n{}",
                    self.lane.name(),
                    seeddesk_core::clock::harness::watchdog_report()
                ));
            };
            match old.recv_timeout(remaining) {
                Ok(answer) => batch.push(((self.key)(&answer), answer)),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        // Sort by key for deterministic delivery order across thread scheduling; duplicate keys
        // would race.
        batch.sort_by(|(left, _), (right, _)| left.cmp(right));
        if let Some(pair) = batch.windows(2).find(|pair| pair[0].0 == pair[1].0) {
            return Err(format!(
                "lane {} has two answers under one key in one wait, {}: which the window takes \
                 first would be the machine's choice",
                self.lane.name(),
                pair[0].0
            ));
        }
        let keys = batch.iter().map(|(key, _)| key.clone()).collect();
        self.kept.extend(batch);
        Ok(keys)
    }

    fn take(&mut self, mutator: &mut Mutator) -> Result<(), String> {
        let lane = self.lane.name();
        if self.taken {
            return Err(format!(
                "lane {lane} is already out of the test setup's way"
            ));
        }
        if (self.endpoints)(&mut mutator.workers).1.is_ready() {
            return Err(format!(
                "the test gets lane {lane} out of the way while the window has answers of it \
                 it has not polled; the window polls them first"
            ));
        }
        let answered = self.wait_out(mutator)?;
        if !self.kept.is_empty() {
            return Err(format!(
                "the test gets lane {lane} out of the way while it keeps answers {answered:?} \
                 the window has not had; it finishes the lane first"
            ));
        }
        let direct = self.renew(&mut mutator.workers);
        *(self.endpoints)(&mut mutator.workers).1 = direct;
        self.taken = true;
        Ok(())
    }

    fn deliver(&mut self) -> Result<Option<String>, String> {
        let Some((key, answer)) = self.kept.pop_front() else {
            return Ok(None);
        };
        match self.window.try_send(answer) {
            Ok(()) => Ok(Some(key)),
            Err(mpsc::TrySendError::Full(_)) => Err(format!(
                "lane {} delivered {DELIVERED} answers the window has not polled; {key} cannot \
                 follow them",
                self.lane.name()
            )),
            Err(mpsc::TrySendError::Disconnected(_)) => Err(format!(
                "lane {} cannot deliver {key}: the window no longer polls the lane's queue, \
                 because the test gave it a queue of its own",
                self.lane.name()
            )),
        }
    }
}

/// The disk lane: the window's transactions wait in the queue of a manual
/// [`Filesystem`], and one thread of the lane's, [`DISK_LANE_THREAD`], runs
/// one of them for each order and keeps its answer.
struct DiskLane {
    /// Dropped to end the lane's thread.
    orders: Option<seeddesk_wait::Sender<Order>>,
    /// The key of the job an order ran or delivered, or `None` when the lane
    /// held nothing for it.
    reports: seeddesk_wait::Receiver<Option<String>>,
    thread: Option<seeddesk_wait::Thread<()>>,
    /// The keys of the answers the thread keeps, oldest first.
    kept: VecDeque<String>,
    /// How many transactions the window admits while none is outstanding.
    capacity: usize,
    taken: bool,
}

impl DiskLane {
    fn install(mutator: &mut Mutator) -> Self {
        let (filesystem, executor) = Filesystem::manual();
        let capacity = filesystem.remaining_capacity();
        // The thread the window started for itself ends with the queue this
        // replaces; it was asked nothing.
        mutator.workers.filesystem = filesystem;
        let (orders, ordered) =
            seeddesk_wait::sync_channel::<Order>(1).expect("the disk lane's orders");
        let (reporting, reports) =
            seeddesk_wait::sync_channel::<Option<String>>(1).expect("the disk lane's reports");
        // Must run off the window thread because transactions assert they are not on it.
        let thread = seeddesk_wait::spawn(
            std::thread::Builder::new().name(DISK_LANE_THREAD.to_owned()),
            move || serve_disk_lane(&executor, &ordered, &reporting),
        )
        .expect("start the disk lane's thread");
        Self {
            orders: Some(orders),
            reports,
            thread: Some(thread),
            kept: VecDeque::new(),
            capacity,
            taken: false,
        }
    }

    fn order(&mut self, order: Order) -> Option<String> {
        let lane = Lane::Filesystem.name();
        if self
            .orders
            .as_ref()
            .expect("a lane loses its orders only as it is dropped")
            .send(order)
            .is_err()
        {
            lane_thread_gone(lane);
        }
        let guard =
            seeddesk_test_seal::hang_guard::deadline(crate::tests_prelude::test_budget(JOB));
        match self
            .reports
            .recv_within(&|| seeddesk_test_seal::hang_guard::remaining(guard))
            .expect("wait for the disk lane's report")
        {
            Ok(Some(report)) => report,
            Ok(None) => panic!(
                "lane {lane} did not report within its budget: the job it runs is stuck\n{}",
                seeddesk_core::clock::harness::watchdog_report()
            ),
            Err(_) => lane_thread_gone(lane),
        }
    }

    fn run(&mut self) -> Option<String> {
        let ran = self.order(Order::Run);
        self.kept.extend(ran.clone());
        ran
    }

    fn deliver(&mut self) -> Option<String> {
        let delivered = self.order(Order::Deliver);
        if delivered.is_some() {
            self.kept.pop_front();
        }
        delivered
    }
}

impl Drop for DiskLane {
    fn drop(&mut self) {
        drop(self.orders.take());
        if let Some(thread) = self.thread.take() {
            if !super::join_within(thread, "the disk lane", Duration::from_secs(10))
                && !std::thread::panicking()
            {
                panic!("the disk lane's thread panicked");
            }
        }
    }
}

fn lane_thread_gone(lane: &str) -> ! {
    panic!("the thread of lane {lane} is gone: a job it ran panicked")
}

/// The disk lane's thread: one job run or one answer delivered for each
/// order, and a report of which. It ends when the lane is dropped, and what
/// it still holds is dropped with it, on this thread.
fn serve_disk_lane(
    executor: &FilesystemExecutor,
    orders: &seeddesk_wait::Receiver<Order>,
    reports: &seeddesk_wait::Sender<Option<String>>,
) {
    let mut kept: VecDeque<(String, Completion)> = VecDeque::new();
    while let Ok(order) = orders.recv() {
        let report = match order {
            Order::Run => executor.execute_next().map(|answer| {
                let key = answer.0.clone();
                kept.push_back(answer);
                key
            }),
            Order::Deliver => kept.pop_front().map(|answer| {
                let key = answer.0.clone();
                executor.deliver(answer);
                key
            }),
        };
        if reports.send(report).is_err() {
            break;
        }
    }
}

/// Runs and delivers all lane jobs and waits out reply threads, polling each answer in a loop until
/// no lane holds work (including cascading jobs); failure names the lane and held items.
/// Used by the footage recorder's window outside `HeadlessMutator` so all async work effects appear
/// at the same instant in recordings.
pub(super) fn settle(
    lanes: &mut Lanes,
    mutator: &mut Mutator,
    event_loop: &mut EventLoop<'static, Mutator>,
) -> Result<(), String> {
    loop {
        let mut moved = false;
        while !mutator.workers.filesystem.is_idle() {
            if lanes.disk.kept.is_empty() && lanes.disk.run().is_none() {
                return Err("the window waits for a disk answer its lane never had".to_owned());
            }
            lanes.disk.deliver();
            // Dispatch watches before polling filesystem so disk changes arrive before job answers.
            let _ = event_loop.dispatch(Duration::ZERO, mutator);
            mutator.poll_filesystem();
            moved = true;
        }
        for lane in Lane::ALL {
            if lane == Lane::Filesystem {
                continue;
            }
            let unclaimed = !mutator.draft_ownership_ready;
            if let Some(worker) = lanes.worker(lane) {
                // Poll after each delivery to avoid filling bounded worker reply channels.
                while worker.deliver()?.is_some() || worker.run(unclaimed)?.is_some() {
                    poll(lane, mutator);
                    moved = true;
                }
            } else if let Some(reply) = lanes.reply(lane) {
                moved |= !reply.wait_out(mutator)?.is_empty();
                while reply.deliver()?.is_some() {
                    poll(lane, mutator);
                }
            }
            poll(lane, mutator);
        }
        if !moved {
            return Ok(());
        }
    }
}

fn poll(lane: Lane, mutator: &mut Mutator) {
    match lane {
        Lane::Filesystem => mutator.poll_filesystem(),
        Lane::Drafts => mutator.poll_frontend_drafts(),
        Lane::ChatStorage => mutator.poll_chat_storage(),
        Lane::ChangedFiles => mutator.poll_changed_files_operations(),
        Lane::VmScreen => mutator.poll_vm_screen(),
        Lane::Thumbnails => mutator.poll_video_thumbnails(),
        Lane::StoreObservation => mutator.poll_chat_store_observation(),
        Lane::WorkspaceObservation => mutator.poll_workspace_observation_result(),
        Lane::WorkspaceCleanup => mutator.poll_workspace_cleanup_results(),
        Lane::RestartProbe => mutator.refresh_restart_requirement(),
        Lane::GenerationProbe => mutator.refresh_active_generation(),
        Lane::RestartRequest => mutator.poll_restart_request(),
        Lane::RestartBuild => mutator.poll_restart_build(),
        Lane::PiModels => mutator.poll_pi_models(),
        Lane::Pastes => mutator.poll_pastes(),
        Lane::Drops => mutator.poll_file_drops(),
    }
}

impl HeadlessMutator {
    pub(crate) fn queued(&self) -> Vec<Queued> {
        Lane::ALL
            .into_iter()
            .map(|lane| {
                if let Some(reply) = self.lanes.reply_ref(lane) {
                    let kept = reply.kept();
                    return Queued {
                        lane,
                        unapplied: kept.len(),
                        kept,
                    };
                }
                self.queued_in(lane)
            })
            .collect()
    }

    fn queued_in(&self, lane: Lane) -> Queued {
        match self.lanes.worker_ref(lane) {
            None => {
                let disk = &self.lanes.disk;
                Queued {
                    lane,
                    unapplied: if disk.taken {
                        0
                    } else {
                        disk.capacity
                            .saturating_sub(self.mutator.workers.filesystem.remaining_capacity())
                    },
                    kept: disk.kept.iter().cloned().collect(),
                }
            }
            Some(worker) => {
                let kept = worker.kept();
                Queued {
                    lane,
                    unapplied: usize::from(worker.waiting()) + kept.len(),
                    kept,
                }
            }
        }
    }

    fn describe_lanes(&self) -> String {
        let mut description = String::new();
        for queued in self.queued() {
            description.push_str(&format!(
                "lane {}: {} handed over and not applied; answers kept: {:?}\n",
                queued.lane.name(),
                queued.unapplied,
                queued.kept
            ));
        }
        if self.lanes.disk.taken {
            description.push_str("the test took the disk lane's queue over\n");
        }
        description.push_str("runs or arrives by itself:\n");
        for (what, why) in FREE {
            description.push_str(&format!("  {what}: {why}\n"));
        }
        description
    }

    pub(super) fn refuse(&self, words: &str) -> ! {
        panic!("{words}\n{}", self.describe_lanes())
    }

    fn refuse_if_disk_taken(&self) {
        if self.lanes.disk.taken {
            self.refuse(
                "the test took the window's disk queue over (`take_disk_queue`) and runs and \
                 delivers its jobs itself",
            );
        }
    }

    /// Refuses rather than delivers a disk job `key` if the test replaced the window's disk queue
    /// after the job was handed over, leaving its answer with nowhere to go.
    fn refuse_unless_the_window_waits_for(&self, key: &str) {
        if !self.mutator.workers.filesystem.pending(key) {
            self.refuse(&format!(
                "the window no longer waits for the disk job {key} its lane holds: the test \
                 gave the window a disk queue of its own (`Filesystem::manual()`) after the \
                 window had handed the lane that job. A test that answers disk jobs itself \
                 takes the queue with `take_disk_queue`, which first makes sure the lane holds \
                 nothing"
            ));
        }
    }

    fn run_disk(&mut self) -> Option<String> {
        self.refuse_if_disk_taken();
        let ran = self.lanes.disk.run();
        if let Some(key) = &ran {
            self.refuse_unless_the_window_waits_for(key);
        }
        ran
    }

    fn deliver_disk(&mut self) -> Option<String> {
        self.refuse_if_disk_taken();
        if let Some(key) = self.lanes.disk.kept.front() {
            self.refuse_unless_the_window_waits_for(key);
        }
        self.lanes.disk.deliver()
    }

    fn run_worker(&mut self, lane: Lane) -> Option<String> {
        let unclaimed = !self.mutator.draft_ownership_ready;
        let worker = self.lanes.worker(lane).expect("a worker lane");
        match worker.run(unclaimed) {
            Ok(ran) => ran,
            Err(words) => self.refuse(&words),
        }
    }

    fn deliver_worker(&mut self, lane: Lane) -> Option<String> {
        let worker = self.lanes.worker(lane).expect("a worker lane");
        match worker.deliver() {
            Ok(delivered) => delivered,
            Err(words) => self.refuse(&words),
        }
    }

    pub(super) fn wait_out(&mut self, lane: Lane) -> Vec<String> {
        let reply = self.lanes.reply(lane).expect("a reply lane");
        match reply.wait_out(&mut self.mutator) {
            Ok(keys) => keys,
            Err(words) => self.refuse(&words),
        }
    }

    pub(super) fn deliver_reply(&mut self, lane: Lane) -> Option<String> {
        let reply = self.lanes.reply(lane).expect("a reply lane");
        match reply.deliver() {
            Ok(delivered) => delivered,
            Err(words) => self.refuse(&words),
        }
    }

    /// Runs `lane`'s oldest job, waits for and keeps its answer, and returns its key.
    /// For reply lanes (whose window-started threads already run), waits all out, keeps answers in
    /// key order, and returns the oldest kept key that `deliver` will hand over next.
    pub(crate) fn run(&mut self, lane: Lane) -> String {
        let ran = match lane {
            Lane::Filesystem => self.run_disk(),
            _ if self.lanes.reply_ref(lane).is_some() => {
                self.wait_out(lane);
                self.lanes
                    .reply_ref(lane)
                    .expect("a reply lane")
                    .kept()
                    .into_iter()
                    .next()
            }
            _ => self.run_worker(lane),
        };
        ran.unwrap_or_else(|| {
            self.refuse(&format!("nothing waits in lane {} to be run", lane.name()))
        })
    }

    /// Puts the oldest answer kept in `lane` where the window's own poll
    /// finds it. The window takes it in with its next turn, or wherever the
    /// test calls that poll. The key of the job answered.
    pub(crate) fn deliver(&mut self, lane: Lane) -> String {
        let delivered = match lane {
            Lane::Filesystem => self.deliver_disk(),
            _ if self.lanes.reply_ref(lane).is_some() => self.deliver_reply(lane),
            _ => self.deliver_worker(lane),
        };
        delivered.unwrap_or_else(|| {
            self.refuse(&format!(
                "no answer is kept in lane {} to be delivered",
                lane.name()
            ))
        })
    }

    /// Runs and delivers the jobs of `lane` one after another, the window
    /// applying each answer with its own poll, until the lane holds nothing:
    /// those queued now and those their answers queue.
    pub(crate) fn finish(&mut self, lane: Lane) {
        match lane {
            Lane::Filesystem => self.finish_disk_lane(),
            _ if self.lanes.reply_ref(lane).is_some() => loop {
                // Answers the test already delivered are applied first.
                poll(lane, &mut self.mutator);
                self.wait_out(lane);
                if self.deliver_reply(lane).is_none() {
                    return;
                }
                while self.deliver_reply(lane).is_some() {}
                poll(lane, &mut self.mutator);
            },
            _ => loop {
                // Answers the test already delivered are applied first, as
                // in the disk lane.
                poll(lane, &mut self.mutator);
                let has_kept = !self
                    .lanes
                    .worker_ref(lane)
                    .expect("a worker lane")
                    .kept()
                    .is_empty();
                if !has_kept && self.run_worker(lane).is_none() {
                    return;
                }
                self.deliver_worker(lane);
                poll(lane, &mut self.mutator);
            },
        }
    }

    fn finish_disk_lane(&mut self) {
        if self.lanes.disk.taken {
            if !self.mutator.workers.filesystem.is_idle() {
                self.refuse(
                    "the window waits for disk jobs of a queue the test took over \
                     (`take_disk_queue`); the test delivers that queue's answers itself",
                );
            }
            return;
        }
        // Answers the test already delivered are applied first, so that
        // every answer the window still waits for afterwards is the lane's
        // to run or deliver.
        self.apply_delivered_disk_answers();
        while !self.mutator.workers.filesystem.is_idle() {
            // An answer the test left kept goes before a job not run yet.
            if self.lanes.disk.kept.is_empty() {
                self.run_disk();
            }
            if self.deliver_disk().is_none() {
                self.refuse(
                    "the window waits for a disk answer no lane holds: a test that answers \
                     disk jobs itself takes the queue with `take_disk_queue` and delivers its \
                     answers itself",
                );
            }
            self.apply_delivered_disk_answers();
        }
    }

    /// Extracts the window's disk `FilesystemExecutor` for out-of-order handling or checking if
    /// anything waits (ignored by partial turns); refused while waiting for a disk job held by the
    /// lane.
    /// Calling again swaps in a fresh queue and leaves anything on the old queue for the test to
    /// abandon.
    pub(in crate::frontend) fn take_disk_queue(&mut self) -> FilesystemExecutor {
        if !self.lanes.disk.taken && !self.mutator.workers.filesystem.is_idle() {
            self.refuse(
                "the test takes the window's disk queue over while the window waits for disk \
                 jobs its lane holds; finish them first (`settle_filesystem`)",
            );
        }
        let (filesystem, executor) = Filesystem::manual();
        self.mutator.workers.filesystem = filesystem;
        self.lanes.disk.taken = true;
        executor
    }

    /// Hands the thumbnail request and poll queues to the test for manual decoding/answering;
    /// refused while the lane holds a request or an unpolled window answer exists.
    pub(crate) fn take_thumbnail_lane(
        &mut self,
    ) -> (
        mpsc::Receiver<VideoThumbnailRequest>,
        mpsc::SyncSender<VideoThumbnailResult>,
    ) {
        self.refuse_if_unpolled(
            Lane::Thumbnails,
            self.mutator.workers.video_thumbnail_receiver.is_ready(),
        );
        let workers = &mut self.mutator.workers;
        let taken = self.lanes.thumbnails.hand_over(
            &mut workers.video_thumbnail_sender,
            &mut workers.video_thumbnail_receiver,
            1,
        );
        taken.unwrap_or_else(|words| self.refuse(&words))
    }

    /// Takes the changed-files lane over for a test that answers the
    /// window's changed-files requests itself, as
    /// [`Self::take_thumbnail_lane`] does for pictures.
    pub(crate) fn take_changed_files_lane(
        &mut self,
    ) -> (
        mpsc::Receiver<ChangedFilesOperationRequest>,
        mpsc::SyncSender<ChangedFilesOperationResult>,
    ) {
        self.refuse_if_unpolled(
            Lane::ChangedFiles,
            self.mutator
                .workers
                .changed_files_operation_receiver
                .is_ready(),
        );
        let workers = &mut self.mutator.workers;
        let taken = self.lanes.changed_files.hand_over(
            &mut workers.changed_files_operation_sender,
            &mut workers.changed_files_operation_receiver,
            1,
        );
        taken.unwrap_or_else(|words| self.refuse(&words))
    }

    fn refuse_if_unpolled(&self, lane: Lane, unpolled: bool) {
        if unpolled {
            self.refuse(&format!(
                "the test takes lane {} over while the lane has delivered an answer the \
                 window has not polled; the window polls it first",
                lane.name()
            ));
        }
    }

    /// Gets the reply lane `lane` out of the test setup's way, for a test
    /// whose subject is such a thread running by itself (a slow one, held
    /// by a fault-injection hook): from then on the threads the window
    /// starts for it answer the window directly, as in a session, and its
    /// turns wait for none of them. Refused while the lane keeps answers or
    /// a thread started before still answers it.
    #[allow(dead_code)]
    pub(crate) fn take_reply_lane(&mut self, lane: Lane) {
        let reply = self.lanes.reply(lane).expect("a reply lane");
        if let Err(words) = reply.take(&mut self.mutator) {
            self.refuse(&words);
        }
    }

    /// Waits out the window's store observation threads and takes the
    /// oldest observation they answered, for a test that looks at what an
    /// observation read; the window never sees it.
    pub(crate) fn take_store_observation(&mut self) -> ChatStoreObservationResult {
        self.wait_out(Lane::StoreObservation);
        match self.lanes.store_observation.kept.pop_front() {
            Some((_, answer)) => answer,
            None => self.refuse("no thread of lane mutator-chat-store-observation answered"),
        }
    }

    /// Waits out the window's workspace cleanup threads and takes the
    /// oldest result they answered, as [`Self::take_store_observation`]
    /// does for observations.
    pub(crate) fn take_workspace_cleanup(&mut self) -> WorkspaceCleanupResult {
        self.wait_out(Lane::WorkspaceCleanup);
        match self.lanes.workspace_cleanup.kept.pop_front() {
            Some((_, answer)) => answer,
            None => self.refuse("no thread of lane mutator-workspace-cleanup answered"),
        }
    }

    /// Whether the kept store observation `serial` reached the end of the
    /// window's traversal of the store's chats, or `None` when no such
    /// answer is kept.
    pub(super) fn kept_observation_finished(&self, serial: u64) -> Option<bool> {
        self.lanes
            .store_observation
            .kept
            .iter()
            .find(|(_, answer)| answer.serial == serial)
            .map(|(_, answer)| answer.discovery_traversal_finished)
    }

    /// The window takes in the disk answers delivered to it. What a job
    /// changed on disk reaches the window's watches before its answer does,
    /// as it does behind a session's worker.
    fn apply_delivered_disk_answers(&mut self) {
        self.event_loop
            .dispatch(Duration::ZERO, &mut self.mutator)
            .expect("dispatch the window's loop");
        self.mutator.poll_filesystem();
    }

    /// Pre-poll phase of partial `turn`: runs every handed job and delivers all answers (new and
    /// kept) oldest-first, waits out reply threads and delivers their answers, and skips test-taken
    /// lanes without waiting on anything else.
    pub(super) fn answer_handed_over(&mut self) {
        if !self.lanes.disk.taken {
            while self.run_disk().is_some() {}
            while self.deliver_disk().is_some() {}
        }
        for lane in Lane::ALL {
            if lane == Lane::Filesystem {
                continue;
            }
            if let Some(worker) = self.lanes.worker_ref(lane) {
                if worker.taken() {
                    continue;
                }
                while self.run_worker(lane).is_some() {}
                while self.deliver_worker(lane).is_some() {}
            } else {
                self.wait_out(lane);
                while self.deliver_reply(lane).is_some() {}
            }
        }
    }

    /// Runs one full session loop turn with every poll on an otherwise empty loop: desk messages
    /// arrive only at `settle` in round-trip order (never mid-turn), and lane work arrives only
    /// when delivered by the test.
    pub(crate) fn whole_turn(&mut self) {
        // Wake the turn loop first so an idle turn does not block on a real-time deadline.
        self.turn_wake.ping();
        if let MutatorTurn::Reconnect { phase, reason } =
            mutator_ui_turn(&mut self.turn_loop, &mut self.mutator)
        {
            panic!("a whole turn lost its loop during {phase}: {reason}");
        }
    }
}
