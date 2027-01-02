//! The flake hunt panel and the automation that runs its repair chats.
//!
//! Every window subscribes to the hunt's records, draws it, and ends a repair
//! chat's automatic mode the moment the person writes into it. Exactly one
//! window at a time acts on what it reads: the one holding the coordinator
//! lease, which the kernel hands to another window the moment its holder
//! exits. That window starts one repair chat on the hunt's first report,
//! delivers every later report to it, and merges successive repairs once
//! their gates accept the exact commits. The chat remains available after
//! landing. The window leaves it to the person whenever
//! it reaches something only the person can settle.

use super::*;
use crate::flake_hunt::{
    self as hunt, ClaimState, CoordinatorLease, HuntView, ReportDisposition, ReportKind,
};
use crate::{FlakeHuntAction, FlakeHuntPanel};

/// Read-error retry and active supervisor liveness reconciliation. The pid
/// record can remain unchanged when its process crashes. Historical hunts
/// have no scheduled read.
const READ_INTERVAL: Duration = Duration::from_secs(5);
/// How often the window holding the coordinator lease brings the running
/// hunt's list of asset repositories in line with the person's configuration.
const HOST_INPUT_INTERVAL: Duration = Duration::from_secs(60);
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// How long a merge the automation asked a chat host for may stand unanswered
/// before it is asked again. An accepted merge takes the offer away within a
/// snapshot or two; one that is still offered after this was refused.
const MERGE_ASKED_AGAIN_AFTER: Duration = Duration::from_secs(120);

struct ReadJob {
    serial: u64,
    receiver: Receiver<Result<HuntView>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ResolvedFlakeHuntAction {
    ResetJob(String),
    OpenChat(String),
}

type HuntMovedControls = seeddesk_ui::moved_controls::MovedControls<
    Option<FlakeHuntAction>,
    Area,
    Option<(u64, String)>,
>;

#[derive(Default)]
pub(crate) struct FlakeHuntAutomation {
    freshness: crate::FlakeHuntFreshness,
    moved_controls: RefCell<HuntMovedControls>,
    drawn: RefCell<Vec<(ClickTarget, Area, ResolvedFlakeHuntAction)>>,
    pressed: Option<(ClickTarget, Option<ResolvedFlakeHuntAction>)>,
    read: Option<ReadJob>,
    next_read: Option<Instant>,
    /// When the coordinating window next tends the hunt's asset repositories.
    next_host_input: Option<Instant>,
    lease: Option<CoordinatorLease>,
    next_lease_attempt: Option<Instant>,
    /// Steps queued and not answered yet, by what they are about: a report
    /// key, or a chat identity. Nothing starts a second step about the same
    /// thing while one stands.
    in_flight: BTreeSet<String>,
    instructions: BTreeMap<String, (String, String, String)>,
    /// When a step about one thing last failed, so it is not repeated on
    /// every pass.
    failed_at: BTreeMap<String, Instant>,
    /// Since when each automatic chat has stood settled with nothing to merge.
    settled_since: BTreeMap<String, Instant>,
    /// The commit each automatic chat's merge was last asked for, and when.
    merge_requested: BTreeMap<String, (String, Instant)>,
    /// Whether this window has already looked for a hunt an earlier SeedDesk
    /// session left running.
    foreign_checked: bool,
    /// A takeover survives older successful reads for this window's life.
    manual_overrides: BTreeSet<String>,
    /// First listing or repair creation stays uncertain until a later-started
    /// read is adopted. A read already in flight cannot exclude its claim.
    /// A machine opening still carries no personal intent.
    created_since_read: BTreeMap<String, u64>,
    listed_chats: BTreeSet<String>,
    /// Chats this window created for the person. Claim identities are made
    /// only when a repair chat is prepared, so none of these can carry one.
    person_created: BTreeSet<String>,
    read_serial: u64,
    adopted_read_serial: u64,
    takeover_notice_chat: Option<String>,
    personal_openings: BTreeSet<String>,
    pending_takeovers: BTreeMap<String, PendingTakeover>,
    /// The control press being carried out: start, stop or reset.
    pub(crate) control: Option<&'static str>,
}

struct PendingTakeover {
    reason: Option<String>,
    next: Option<Instant>,
    notice: Option<Notice>,
}
impl FlakeHuntAutomation {
    fn may_try(&self, key: &str, now: Instant) -> bool {
        !self.in_flight.contains(key)
            && self
                .failed_at
                .get(key)
                .is_none_or(|at| now.duration_since(*at) >= RETRY_AFTER)
    }
}

/// Returns the merge request for the chat's published offer. Every automatic merge names its origin
/// (even ordinary offers without preview); the host grants it only while the claim or Auto merge
/// mode still authorizes automation.
pub(crate) fn automatic_merge_request(
    ordinary: Option<CandidateAction>,
    unreviewed: Option<CandidateAction>,
) -> Option<(CandidateAction, CandidateRequest)> {
    match (ordinary, unreviewed) {
        (Some(CandidateAction::MergeUnreviewed), _) => Some((
            CandidateAction::MergeUnreviewed,
            CandidateRequest::AutomaticMerge,
        )),
        (Some(CandidateAction::MergeDocumentation), _) => Some((
            CandidateAction::MergeDocumentation,
            CandidateRequest::AutomaticMerge,
        )),
        (Some(CandidateAction::Try), _) | (None, Some(CandidateAction::MergeUnreviewed)) => Some((
            CandidateAction::MergeUnreviewed,
            CandidateRequest::AutomaticMerge,
        )),
        _ => None,
    }
}

fn flake_report_request_id(chat: &str, report: &str, join: bool) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for part in [chat, report, if join { "join" } else { "forward" }] {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part.as_bytes());
    }
    let hash = digest.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&hash[..16]);
    uuid::Builder::from_random_bytes(bytes)
        .into_uuid()
        .hyphenated()
        .to_string()
}

fn flake_hunt_read_reason(error: &anyhow::Error) -> String {
    let contexts = error.chain().map(ToString::to_string).collect::<Vec<_>>();
    let file = if contexts.iter().any(|s| s.contains("claim")) {
        "A repair claim file"
    } else if contexts.iter().any(|s| s.contains("repair model")) {
        "The selected repair model file"
    } else {
        "The hunt's state file"
    };
    let malformed = error.chain().any(|cause| cause.is::<serde_json::Error>())
        || contexts
            .iter()
            .any(|s| s.contains("decode") || s.contains("malformed") || s.contains("size limit"));
    format!(
        "{file} {}.",
        if malformed {
            "is malformed"
        } else {
            "could not be read"
        }
    )
}

impl Mutator {
    pub(super) fn hunt_presentation_deadline(&self) -> Option<Instant> {
        self.flake_hunt_automation
            .moved_controls
            .borrow()
            .next_deadline()
    }

    pub(super) fn invalidate_hunt_input(&mut self) {
        self.readiness.hunt = true;
        self.flake_hunt_automation.next_read = None;
    }

    pub(super) fn hunt_input_deadline(&self) -> Option<Instant> {
        if self.flake_hunt_automation.read.is_some() {
            return None;
        }
        if self.readiness.hunt {
            return Some(seeddesk_core::clock::behaviour());
        }
        self.flake_hunt_automation.next_read
    }

    fn next_hunt_action(&self, now: Instant) -> Option<Instant> {
        let automation = &self.flake_hunt_automation;
        let running = self
            .flake_hunt_view
            .as_ref()
            .is_some_and(|view| view.status.is_running());
        automation
            .failed_at
            .values()
            .map(|at| *at + RETRY_AFTER)
            .chain(
                automation
                    .settled_since
                    .values()
                    .map(|at| *at + AGENT_REST_SETTLES_AFTER),
            )
            .chain(
                automation
                    .merge_requested
                    .values()
                    .map(|(_, at)| *at + MERGE_ASKED_AGAIN_AFTER),
            )
            .chain(
                automation
                    .pending_takeovers
                    .values()
                    .filter_map(|pending| pending.next),
            )
            .chain(
                automation
                    .next_lease_attempt
                    .filter(|_| automation.lease.is_none()),
            )
            .chain(
                automation
                    .next_host_input
                    .filter(|_| running && automation.lease.is_some()),
            )
            .chain(running.then_some(now + READ_INTERVAL))
            .filter(|at| *at > now)
            .min()
    }

    pub(super) fn open_flake_hunt(&mut self) {
        self.close_picker();
        self.close_template_dialog();
        self.close_chat_menu();
        self.close_changed_files();
        self.close_picture_viewer();
        self.close_find();
        self.cancel_chat_rename();
        self.manager_open = false;
        self.manager_detail = None;
        self.settings_open = false;
        self.close_wishlist();
        *self.test_jobs = None;
        self.close_release_gate();
        self.close_chat_search();
        self.flake_hunt_automation.moved_controls.get_mut().reset();
        self.flake_hunt = Some(FlakeHuntPanel::default());
        // Show what the hunt is doing now rather than up to a read ago.
        self.flake_hunt_automation.next_read = None;
        self.readiness.hunt = true;
        self.held_key = None;
        let _ = diagnostic_line("mutator_flake_hunt_selected\n".to_owned());
        self.frames.invalidate();
    }

    pub(super) fn close_flake_hunt(&mut self) {
        self.cancel_flake_hunt_press();
        self.flake_hunt_automation.moved_controls.get_mut().reset();
        if self.flake_hunt.take().is_some() {
            self.frames.invalidate();
        }
    }

    pub(super) fn flake_hunt_layout(&self) -> Option<crate::FlakeHuntLayout> {
        self.flake_hunt.as_ref().map(|panel| {
            let mut layout = crate::flake_hunt_layout(
                panel,
                self.flake_hunt_view.as_ref(),
                &self.flake_hunt_automation.freshness,
                &self.flake_hunt_chat_names(),
                self.flake_hunt_automation.control,
                self.sidebar_width,
                self.width,
                self.content_page_height(),
                self.content_top(),
            );
            let now = seeddesk_core::clock::behaviour();
            let mut guard = self.flake_hunt_automation.moved_controls.borrow_mut();
            guard.observe(
                self.flake_hunt_automation.freshness.failure.clone(),
                layout
                    .buttons
                    .iter()
                    .map(|(action, area, _)| (Some(*action), *area))
                    .chain(
                        (layout.scrollbar.total > layout.scrollbar.visible).then_some((
                            None,
                            Area {
                                x: layout.scrollbar.x,
                                y: layout.scrollbar.track_top,
                                width: crate::scrollbar_width(),
                                height: layout.scrollbar.track_height,
                            },
                        )),
                    ),
                now,
            );
            layout.inactive = guard.inactive_rects(now).copied().collect();
            layout
        })
    }

    /// The models a repair may run on, whether or not their picker stands.
    fn flake_hunt_models(&self) -> Vec<AgentModel> {
        crate::repair_picker_grid(&self.settings.enabled_providers, self.security_offer)
            .choices()
            .filter_map(|choice| match choice {
                PickerChoice::Single(model) => Some(model),
                PickerChoice::Mixed => None,
            })
            .collect()
    }

    fn open_flake_hunt_model_picker(&mut self) {
        // With no provider at all, opening the picker leads to Settings
        // instead; here there is one, but none a repair can run on.
        if self.flake_hunt_models().is_empty() && !self.settings.enabled_providers.is_empty() {
            self.notice = Some(Notice::navigation_text("notice.no_repair_provider"));
            self.frames.invalidate();
            return;
        }
        self.open_picker();
        if self.picker.is_none() {
            return;
        }
        self.flake_hunt_picker = true;
        let grid = self.picker_grid();
        let current = self
            .flake_hunt
            .as_ref()
            .and_then(|panel| panel.repair_model)
            .map(PickerChoice::Single)
            .filter(|choice| grid.cell(*choice).is_some());
        self.picker = Some(current.unwrap_or_else(|| grid.first()));
        self.frames.invalidate();
    }

    /// The picker's answer: the model the next hunt repairs with. Choosing
    /// never starts a hunt.
    pub(super) fn choose_flake_hunt_model(&mut self, model: AgentModel) {
        if !self.flake_hunt_models().contains(&model) {
            return;
        }
        if let Some(panel) = &mut self.flake_hunt {
            panel.repair_model = Some(model);
            panel.selection_initialized = true;
            self.frames.invalidate();
        }
    }

    /// Record semantic targets only when a frame is actually painted.
    pub(super) fn record_drawn_flake_hunt_actions(&self) {
        let mut drawn = self.flake_hunt_automation.drawn.borrow_mut();
        drawn.clear();
        if let Some(layout) = self.flake_hunt_layout() {
            for (action, area, _) in &layout.buttons {
                let resolved = match *action {
                    FlakeHuntAction::ResetJob(index) => {
                        layout.job(index).map(ResolvedFlakeHuntAction::ResetJob)
                    }
                    FlakeHuntAction::OpenChat(index) => {
                        layout.chat(index).map(ResolvedFlakeHuntAction::OpenChat)
                    }
                    _ => None,
                };
                if let Some(resolved) = resolved {
                    drawn.push((ClickTarget::FlakeHunt(*action), *area, resolved));
                }
            }
        }
    }

    fn drawn_flake_hunt_action(
        &self,
        target: ClickTarget,
        at: (f64, f64),
    ) -> Option<ResolvedFlakeHuntAction> {
        self.flake_hunt.as_ref()?;
        self.flake_hunt_automation
            .drawn
            .borrow()
            .iter()
            .find(|(drawn, area, _)| *drawn == target && area.contains(at.0, at.1))
            .map(|(_, _, action)| action.clone())
    }

    pub(super) fn capture_flake_hunt_press(&mut self, target: Option<ClickTarget>, at: (f64, f64)) {
        let key = target.and_then(|target| {
            if let ClickTarget::FlakeHunt(action) = target {
                Some(Some(action))
            } else {
                None
            }
        });
        self.flake_hunt_automation
            .moved_controls
            .get_mut()
            .press(key.as_ref(), seeddesk_core::clock::behaviour());
        self.flake_hunt_automation.pressed = target
            .filter(|target| {
                matches!(
                    target,
                    ClickTarget::FlakeHunt(
                        FlakeHuntAction::ResetJob(_) | FlakeHuntAction::OpenChat(_)
                    )
                )
            })
            .map(|target| (target, self.drawn_flake_hunt_action(target, at)));
    }

    pub(super) fn cancel_flake_hunt_press(&mut self) {
        self.flake_hunt_automation.pressed = None;
    }

    /// Consume a captured gesture even if its row changed underneath it.
    pub(super) fn release_flake_hunt_press(
        &mut self,
        activated: Option<ClickTarget>,
        at: (f64, f64),
    ) -> bool {
        if let Some(ClickTarget::FlakeHunt(action)) = activated {
            if !self
                .flake_hunt_automation
                .moved_controls
                .get_mut()
                .release(&Some(action), seeddesk_core::clock::behaviour())
            {
                self.flake_hunt_automation.pressed = None;
                return true;
            }
        }
        let Some((target, captured)) = self.flake_hunt_automation.pressed.take() else {
            return false;
        };
        if activated == Some(target) {
            if let Some(action) = captured
                .filter(|action| self.drawn_flake_hunt_action(target, at).as_ref() == Some(action))
            {
                self.act_on_resolved_flake_hunt(action);
                self.frames.invalidate();
            }
        }
        true
    }

    fn act_on_resolved_flake_hunt(&mut self, action: ResolvedFlakeHuntAction) {
        if self.flake_hunt.is_none() {
            return;
        }
        match action {
            ResolvedFlakeHuntAction::ResetJob(job) => {
                if self.flake_hunt_automation.control.is_some()
                    || !self.flake_hunt_view.as_ref().is_some_and(|view| {
                        view.status == hunt::HuntStatus::Running
                            && view
                                .state
                                .as_ref()
                                .is_some_and(|state| state.lanes.contains_key(&job))
                    })
                {
                    return;
                }
                let shared = self.chat_store.shared_state_directory.clone();
                let target = job.clone();
                let queued = self.filesystem(
                    format!("flake-hunt-reset:{job}"),
                    crate::frontend::filesystem::ProgressLabel::navigation(
                        "progress.Resetting the job…",
                    ),
                    move || hunt::request_job_reset(&shared, &target),
                    move |window, result| {
                        if let Err(error) = result {
                            window.notice = Some(Notice::navigation_detail(
                                "notice.reset_job_failed",
                                format!("{job}: {error:#}"),
                            ));
                        }
                        window.flake_hunt_automation.next_read = None;
                        window.readiness.hunt = true;
                    },
                );
                self.disk_error(queued);
            }
            ResolvedFlakeHuntAction::OpenChat(identity) => {
                if let Err(error) = self.select_linked_chat(&identity) {
                    self.notice = Some(Notice::raw(error.to_string()));
                }
            }
        }
    }

    pub(super) fn flake_hunt_chat_names(&self) -> BTreeMap<String, String> {
        let Some(view) = self.flake_hunt_view.as_ref() else {
            return BTreeMap::new();
        };
        view.claims
            .iter()
            .flat_map(|claim| claim.attempts.iter().map(|attempt| attempt.chat.as_str()))
            .filter_map(|identity| {
                self.chats
                    .iter()
                    .find(|entry| entry.identity() == identity)
                    .map(|entry| (identity.to_owned(), entry.chat.title()))
            })
            .collect()
    }

    pub(super) fn scroll_flake_hunt(&mut self, rows: i32) {
        let Some(layout) = self.flake_hunt_layout() else {
            return;
        };
        if let Some(panel) = &mut self.flake_hunt {
            let next = panel
                .scroll
                .min(layout.max_scroll)
                .saturating_add_signed(rows as isize)
                .min(layout.max_scroll);
            if next != panel.scroll {
                panel.scroll = next;
                self.frames.invalidate();
            }
        }
    }

    pub(super) fn wheel_flake_hunt(&mut self, rows: i32, at: (f64, f64)) {
        let _ = self.flake_hunt_layout();
        if self
            .flake_hunt_automation
            .moved_controls
            .borrow()
            .blocked_at(seeddesk_core::clock::behaviour(), |area| {
                area.contains(at.0, at.1)
            })
        {
            return;
        }
        self.scroll_flake_hunt(rows);
    }

    pub(super) fn handle_flake_hunt_key(&mut self, event: KeyEvent) {
        let page = self.flake_hunt_layout().map_or(1, |layout| layout.capacity) as i32;
        match event.keysym {
            Keysym::Up => self.scroll_flake_hunt(-1),
            Keysym::Down => self.scroll_flake_hunt(1),
            Keysym::Page_Up => self.scroll_flake_hunt(-page),
            Keysym::Page_Down => self.scroll_flake_hunt(page),
            Keysym::Home => self.scroll_flake_hunt(i32::MIN),
            Keysym::End => self.scroll_flake_hunt(i32::MAX),
            _ => {}
        }
    }

    pub(super) fn act_on_flake_hunt(&mut self, action: FlakeHuntAction) {
        match action {
            FlakeHuntAction::Start => {
                // A hunt that repairs needs its model: without one chosen,
                // Start asks for it first.
                if self
                    .flake_hunt
                    .as_ref()
                    .is_some_and(|panel| panel.repair_model.is_none())
                {
                    self.open_flake_hunt_model_picker();
                } else {
                    self.control_flake_hunt("start");
                }
            }
            FlakeHuntAction::StartWithoutRepairs => self.control_flake_hunt("explore"),
            FlakeHuntAction::ChooseModel => {
                if self.flake_hunt_automation.control.is_some()
                    || self.flake_hunt_view.as_ref().is_none_or(|view| {
                        matches!(
                            view.status,
                            hunt::HuntStatus::Running | hunt::HuntStatus::Stopping
                        )
                    })
                {
                    return;
                }
                self.open_flake_hunt_model_picker();
            }
            FlakeHuntAction::Stop => self.control_flake_hunt("stop"),
            FlakeHuntAction::ResetStreaks => self.control_flake_hunt("reset"),
            FlakeHuntAction::ResetJob(job) => {
                let Some(job) = self.flake_hunt_layout().and_then(|layout| layout.job(job)) else {
                    return;
                };
                self.act_on_resolved_flake_hunt(ResolvedFlakeHuntAction::ResetJob(job));
            }
            FlakeHuntAction::OpenChat(index) => {
                let Some(identity) = self
                    .flake_hunt_layout()
                    .and_then(|layout| layout.chat(index))
                else {
                    return;
                };
                self.act_on_resolved_flake_hunt(ResolvedFlakeHuntAction::OpenChat(identity));
            }
        }
        self.frames.invalidate();
    }

    /// Start, stop, or reset the hunt. Each takes up to a couple of minutes —
    /// stopping waits for the hunt to stop the jobs it started — so it runs
    /// on the filesystem worker and the panel says what it is doing.
    fn control_flake_hunt(&mut self, control: &'static str) {
        if self.flake_hunt_automation.control.is_some() {
            return;
        }
        let project = self.project_root.clone();
        let shared = self.chat_store.shared_state_directory.clone();
        let session = hunt::current_session();
        let repair_model = self
            .flake_hunt
            .as_ref()
            .and_then(|panel| panel.repair_model)
            .filter(|_| control == "start");
        if repair_model.is_some_and(|model| !self.flake_hunt_models().contains(&model)) {
            self.notice = Some(Notice::navigation_text(
                "notice.no_hunt_was_started_the_selected_model_s_provide_5f13da",
            ));
            return;
        }
        let options = hunt::HuntOptions {
            mode: if repair_model.is_some() {
                hunt::HuntMode::Repair
            } else {
                hunt::HuntMode::ExploreOnly
            },
            repair_model,
        };
        let label = match control {
            "start" | "explore" => crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Starting the flake hunt…",
            ),
            "stop" => crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Stopping the flake hunt…",
            ),
            _ => crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Resetting the flake hunt's streaks…",
            ),
        };
        let queued = self.filesystem(
            "flake-hunt-control".to_owned(),
            label,
            move || match control {
                "start" | "explore" => hunt::start(&project, &shared, &session, options),
                "stop" => hunt::stop(&shared),
                _ => hunt::reset_streaks(&project, &shared, &session),
            },
            move |window, result| {
                window.flake_hunt_automation.control = None;
                window.flake_hunt_automation.next_read = None;
                window.readiness.hunt = true;
                if let Err(error) = result {
                    window.notice = Some(Notice::navigation_detail(
                        match control {
                            "start" | "explore" => "notice.start_hunt_failed",
                            "stop" => "notice.stop_hunt_failed",
                            _ => "notice.reset_hunt_failed",
                        },
                        format!("{error:#}"),
                    ));
                }
                window.frames.invalidate();
            },
        );
        if matches!(queued, Ok(true)) {
            self.flake_hunt_automation.control = Some(control);
        }
        self.disk_error(queued);
    }

    pub(super) fn flake_hunt_read_is_ready(&self) -> bool {
        self.flake_hunt_automation
            .read
            .as_ref()
            .is_some_and(|job| job.receiver.is_ready())
    }

    pub(super) fn flake_hunt_poll_needed(&self, now: Instant) -> bool {
        let has_due_takeover =
            self.flake_hunt_automation
                .pending_takeovers
                .iter()
                .any(|(chat, pending)| {
                    self.chats.index_of(chat).is_some() && pending.next.is_none_or(|at| now >= at)
                });
        let moved_due = self
            .flake_hunt_automation
            .moved_controls
            .borrow()
            .next_deadline()
            .is_some_and(|at| now >= at);
        let read_ready = self
            .flake_hunt_automation
            .read
            .as_ref()
            .is_some_and(|job| job.receiver.is_ready());
        let read_due = self.flake_hunt_automation.read.is_none()
            && (self.readiness.hunt
                || self
                    .flake_hunt_automation
                    .next_read
                    .is_some_and(|next| now >= next));
        has_due_takeover || moved_due || read_ready || read_due
    }

    pub(super) fn poll_flake_hunt(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        self.retry_flake_takeovers(now);
        if self
            .flake_hunt_automation
            .moved_controls
            .get_mut()
            .expire(now)
        {
            self.frames.invalidate();
        }
        if let Some(job) = &self.flake_hunt_automation.read {
            let serial = job.serial;
            match job.receiver.try_recv() {
                Ok(result) => {
                    self.flake_hunt_automation.read = None;
                    self.adopt_flake_hunt_read_at(serial, result, now);
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.flake_hunt_automation.read = None;
                    self.adopt_flake_hunt_read_at(
                        serial,
                        Err(anyhow::anyhow!(
                            "The flake hunt read worker disconnected without a reply"
                        )),
                        now,
                    );
                }
            }
        }
        if !self.readiness.hunt
            && self
                .flake_hunt_automation
                .next_read
                .is_none_or(|next| now < next)
        {
            return;
        }
        self.readiness.hunt = false;
        self.flake_hunt_automation.next_read = None;
        #[cfg(test)]
        {
            self.readiness.controller_reads[0] += 1;
        }
        let serial = self.begin_hunt_read();
        let shared = self.chat_store.shared_state_directory.clone();
        let session = hunt::current_session();
        let automation = &mut self.flake_hunt_automation;
        let tend = automation.lease.is_some()
            && self
                .flake_hunt_view
                .as_ref()
                .is_some_and(|view| view.status.is_running())
            && automation.next_host_input.is_none_or(|next| now >= next);
        if tend {
            automation.next_host_input = Some(now + HOST_INPUT_INTERVAL);
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        let spawned = thread::Builder::new()
            .name("mutator-flake-hunt-read".to_owned())
            .spawn(move || {
                if tend {
                    if let Err(error) = hunt::tend_host_input(&shared) {
                        let _ = diagnostic_line(format!(
                            "mutator_flake_hunt_asset_repositories_failed reason={}\n",
                            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                        ));
                    }
                }
                let _ = sender.send(hunt::read_view(&shared, &session));
            });
        match spawned {
            Ok(_) => self.flake_hunt_automation.read = Some(ReadJob { serial, receiver }),
            Err(error) => self.adopt_flake_hunt_read_at(
                serial,
                Err(anyhow::anyhow!(
                    "Could not start the flake hunt read worker: {error}"
                )),
                now,
            ),
        }
    }

    fn adopt_flake_hunt_read_at(&mut self, serial: u64, result: Result<HuntView>, now: Instant) {
        if serial < self.flake_hunt_automation.adopted_read_serial {
            return;
        }
        self.remember_listed_hunt_chats();
        match result {
            Ok(mut view) => {
                self.flake_hunt_automation.adopted_read_serial = serial;
                self.flake_hunt_automation
                    .created_since_read
                    .retain(|_, listed| *listed >= serial);
                for claim in &mut view.claims {
                    if self
                        .flake_hunt_automation
                        .manual_overrides
                        .iter()
                        .any(|chat| claim.names_chat(chat))
                    {
                        claim.automatic = false;
                    }
                }
                // The next hunt repairs with what the last one did, or with
                // the picker's first model.
                let offered = self.flake_hunt_models();
                if let Some(panel) = self
                    .flake_hunt
                    .as_mut()
                    .filter(|panel| !panel.selection_initialized)
                {
                    panel.repair_model = view
                        .state
                        .as_ref()
                        .and_then(|state| state.options.repair_model)
                        .filter(|model| offered.contains(model))
                        .or_else(|| offered.first().copied());
                    panel.selection_initialized = true;
                }
                let freshness_changed = self
                    .flake_hunt_automation
                    .freshness
                    .success(crate::now_unix_ms());
                let changed = self.flake_hunt_view.as_ref() != Some(&view) || freshness_changed;
                self.flake_hunt_view = Some(view);
                if changed {
                    self.frames.invalidate();
                }
                self.automate_flake_hunt(now);
                self.flake_hunt_automation.next_read = self.next_hunt_action(now);
            }
            Err(error) => {
                self.flake_hunt_automation.next_read = Some(now + READ_INTERVAL);
                if self
                    .flake_hunt_automation
                    .freshness
                    .failed(crate::now_unix_ms(), &flake_hunt_read_reason(&error))
                {
                    self.frames.invalidate();
                }
                let _ = diagnostic_line(format!(
                    "mutator_flake_hunt_read_failed reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
    }

    /// Read the hunt on this thread and adopt it, in place of the read the
    /// cadence would start: a test then sees exactly one read's outcome
    /// instead of waiting for a background one.
    #[cfg(test)]
    pub(crate) fn read_flake_hunt_now(&mut self) {
        self.readiness.hunt = false;
        self.flake_hunt_automation.read = None;
        let serial = self.begin_hunt_read();
        let result = hunt::read_view(
            &self.chat_store.shared_state_directory,
            &hunt::current_session(),
        );
        self.adopt_flake_hunt_read_at(serial, result, seeddesk_core::clock::behaviour());
    }

    /// Show `view` as the hunt this window read, and read nothing more for an
    /// hour: a fixed page for the style gallery, which no coordinator acts on.
    #[cfg(test)]
    pub(crate) fn show_flake_hunt_fixture(&mut self, view: HuntView) {
        let now = seeddesk_core::clock::behaviour();
        let later = now + Duration::from_secs(3600);
        self.flake_hunt_automation.next_lease_attempt = Some(later);
        self.adopt_flake_hunt_read(Ok(view), now);
        self.readiness.hunt = false;
        self.flake_hunt_automation.next_read = Some(later);
        self.frames.invalidate();
    }

    #[cfg(test)]
    fn adopt_flake_hunt_read(&mut self, result: Result<HuntView>, now: Instant) {
        let serial = self.begin_hunt_read();
        self.adopt_flake_hunt_read_at(serial, result, now);
    }

    fn begin_hunt_read(&mut self) -> u64 {
        self.remember_listed_hunt_chats();
        let automation = &mut self.flake_hunt_automation;
        automation.read_serial = automation.read_serial.saturating_add(1);
        automation.read_serial
    }
    pub(super) fn note_hunt_chat_listed(&mut self, identity: &str) {
        let automation = &mut self.flake_hunt_automation;
        if !automation.listed_chats.contains(identity) {
            automation.listed_chats.insert(identity.to_owned());
            automation
                .created_since_read
                .insert(identity.to_owned(), automation.read_serial);
        }
    }
    /// A chat the person creates, or one restored from an interrupted new-chat
    /// creation, is listed without a claim window: its first message is the
    /// person's own and takes nothing over.
    pub(super) fn note_person_created_chat(&mut self, identity: &str) {
        let automation = &mut self.flake_hunt_automation;
        automation.listed_chats.insert(identity.to_owned());
        automation.person_created.insert(identity.to_owned());
    }
    fn note_flake_repair_chat_created(&mut self, identity: &str) {
        self.note_hunt_chat_listed(identity);
        let automation = &mut self.flake_hunt_automation;
        automation
            .created_since_read
            .insert(identity.to_owned(), automation.read_serial);
    }
    fn remember_listed_hunt_chats(&mut self) {
        let automation = &mut self.flake_hunt_automation;
        for entry in &self.chats {
            let identity = entry.identity();
            if !automation.listed_chats.contains(identity) {
                automation.listed_chats.insert(identity.to_owned());
                automation
                    .created_since_read
                    .insert(identity.to_owned(), automation.read_serial);
            }
        }
        if automation.listed_chats.len() > self.chats.len() {
            let present = self
                .chats
                .iter()
                .map(ChatEntry::identity)
                .collect::<BTreeSet<_>>();
            automation
                .listed_chats
                .retain(|identity| present.contains(identity.as_str()));
            automation
                .created_since_read
                .retain(|identity, _| present.contains(identity.as_str()));
            automation
                .person_created
                .retain(|identity| present.contains(identity.as_str()));
        }
    }

    fn automate_flake_hunt(&mut self, now: Instant) {
        let Some(view) = self.flake_hunt_view.clone() else {
            return;
        };
        // A window that has never seen a hunt or a claim has nothing to
        // coordinate, and takes no lease: the store is not even created.
        if view.claims.is_empty() && !view.supervisor_alive && view.reports.is_empty() {
            return;
        }
        if !self.take_flake_hunt_lease(now) {
            return;
        }
        if !self.flake_hunt_automation.foreign_checked {
            self.flake_hunt_automation.foreign_checked = true;
            if view.status == hunt::HuntStatus::EndedWithSession && view.supervisor_alive {
                self.end_foreign_flake_hunt();
            }
        }
        // Oldest first: the hunt's first report starts its sole chat.
        for report in view.pending_reports() {
            self.dispose_of_flake_report(&view, report, now);
        }
        // A chat carrying several jobs' claims is tended once: every step
        // below settles all of them together.
        let mut tended = BTreeSet::new();
        for claim in &view.claims {
            if claim.state == ClaimState::Released {
                continue;
            }
            let Some(chat) = claim.chat.clone() else {
                continue;
            };
            if !tended.insert(chat.clone()) {
                continue;
            }
            if claim.hunt_id.is_none() && claim.state == ClaimState::Landed && claim.automatic {
                self.put_landed_repair_away(&chat, now);
                continue;
            }
            if claim.state != ClaimState::Investigating && claim.hunt_id.is_none() {
                continue;
            }
            // A chat the person deleted carries nothing any more, whether or
            // not this window ever listed it.
            if view.chat_presence(&chat) == Some(hunt::ChatPresence::Missing)
                && self.flake_hunt_automation.may_try(&chat, now)
            {
                self.settle_flake_claim(
                    &chat,
                    "Deleted before its work landed",
                    |shared, chat, reason| hunt::release(shared, chat, reason).map(|_| ()),
                );
                continue;
            }
            self.tend_repair_chat(&chat, claim.automatic, now);
        }
    }

    fn take_flake_hunt_lease(&mut self, now: Instant) -> bool {
        if self.flake_hunt_automation.lease.is_some() {
            return true;
        }
        if self
            .flake_hunt_automation
            .next_lease_attempt
            .is_some_and(|next| now < next)
        {
            return false;
        }
        self.flake_hunt_automation.next_lease_attempt = Some(now + READ_INTERVAL);
        match hunt::claim_coordination(&self.chat_store.shared_state_directory) {
            Ok(Some(lease)) => {
                let _ = diagnostic_line("mutator_flake_hunt_coordinating\n".to_owned());
                self.flake_hunt_automation.lease = Some(lease);
                true
            }
            Ok(None) => false,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_flake_hunt_lease_failed reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                false
            }
        }
    }

    fn end_foreign_flake_hunt(&mut self) {
        let shared = self.chat_store.shared_state_directory.clone();
        let session = hunt::current_session();
        let queued = self.filesystem_once(
            "flake-hunt-foreign".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Ending the earlier session's flake hunt…",
            ),
            move || hunt::end_foreign_hunt(&shared, &session),
            |window, result| {
                if let Err(error) = result {
                    let _ = diagnostic_line(format!(
                        "mutator_flake_hunt_foreign_end_failed reason={}\n",
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                }
                window.flake_hunt_automation.next_read = None;
                window.readiness.hunt = true;
            },
        );
        self.disk_error(queued);
    }

    fn chat_index(&self, identity: &str) -> Option<usize> {
        self.chats
            .iter()
            .position(|entry| entry.identity() == identity)
    }

    fn dispose_of_flake_report(&mut self, view: &HuntView, report: &hunt::Report, now: Instant) {
        if report.kind == ReportKind::Host || report.mode == hunt::HuntMode::ExploreOnly {
            return;
        }
        let Some(job) = report.job.clone() else {
            return;
        };
        if !self.flake_hunt_automation.may_try(&report.key, now)
            || self.flake_hunt_automation.in_flight.contains(&job)
        {
            return;
        }
        let disposition = hunt::report_disposition(
            report,
            view.claim_of_job(&job).filter(|claim| {
                claim.hunt_id.as_deref() == report.key.split_once('#').map(|(hunt, _)| hunt)
            }),
            view.claim_of_hunt(report),
            |chat| view.chat_presence(chat) == Some(hunt::ChatPresence::Working),
        );
        match disposition {
            ReportDisposition::Nothing => {}
            // A chat this window has not discovered yet is given the report on
            // a later pass, once it is listed here.
            ReportDisposition::Forward { chat } | ReportDisposition::Join { chat }
                if self.chat_index(&chat).is_none() => {}
            ReportDisposition::Forward { chat } => self.forward_flake_report(&job, report, &chat),
            ReportDisposition::Join { chat } => self.join_flake_report(&job, report, &chat),
            ReportDisposition::NewChat => {
                // One creation at a time: chat numbers are handed out as
                // each is queued.
                if self
                    .flake_hunt_automation
                    .in_flight
                    .iter()
                    .any(|key| key.starts_with("create:"))
                {
                    return;
                }
                self.start_flake_repair_chat(&job, report);
            }
        }
    }

    fn forward_flake_report(&mut self, job: &str, report: &hunt::Report, chat: &str) {
        self.send_flake_report(job, report, chat, false);
    }

    fn join_flake_report(&mut self, job: &str, report: &hunt::Report, chat: &str) {
        self.send_flake_report(job, report, chat, true);
    }

    fn release_flake_report(&mut self, job: &str, key: &str, chat: &str, failure: Option<String>) {
        for item in [job, key, chat] {
            self.flake_hunt_automation.in_flight.remove(item);
        }
        self.flake_hunt_automation.next_read = None;
        self.readiness.hunt = true;
        if let Some(detail) = failure {
            self.flake_hunt_automation
                .failed_at
                .insert(key.to_owned(), seeddesk_core::clock::behaviour());
            if let Some(index) = self.chat_index(chat) {
                self.report_chat_failure(
                    index,
                    format!(
                        "The Mutator's own message could not be queued for this chat: {detail}"
                    ),
                );
            }
        }
    }

    fn send_flake_report(&mut self, job: &str, report: &hunt::Report, chat: &str, join: bool) {
        if !self
            .flake_hunt_automation
            .may_try(chat, seeddesk_core::clock::behaviour())
        {
            return;
        }
        let key = report.key.clone();
        for item in [job, key.as_str(), chat] {
            self.flake_hunt_automation.in_flight.insert(item.to_owned());
        }
        let shared = self.chat_store.shared_state_directory.clone();
        let report = report.clone();
        let job = job.to_owned();
        let chat = chat.to_owned();
        let refused = (job.clone(), key.clone(), chat.clone());
        let target = chat.clone();
        let job_read = job.clone();
        let queued = self.filesystem(
            format!("flake-hunt-report:{key}"),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Handing a report to its repair chat…",
            ),
            move || -> Result<Option<String>> {
                let text = hunt::report_text(&report)?;
                if join {
                    Ok(hunt::join_group(&shared, &job_read, &report.key, &target)?
                        .then(|| hunt::joined_report(&job_read, &text, report.runner.as_deref())))
                } else {
                    hunt::reserve_report(&shared, &job_read, &report.key)?;
                    Ok(Some(hunt::forwarded_report(
                        report.kind,
                        &text,
                        report.runner.as_deref(),
                    )))
                }
            },
            move |window, result| match result {
                Ok(Some(text)) => {
                    let id = flake_report_request_id(&chat, &key, join);
                    let result = window
                        .chat_index(&chat)
                        .context("repair chat is no longer listed")
                        .and_then(|index| {
                            window.request_private_chat_host_with_id(
                                index,
                                ChatHostWireCommand::Instruction { text },
                                &id,
                            )
                        });
                    match result {
                        Ok(()) => {
                            window
                                .flake_hunt_automation
                                .instructions
                                .insert(id, (job, key, chat));
                        }
                        Err(error) => window.release_flake_report(
                            &job,
                            &key,
                            &chat,
                            Some(format!("{error:#}")),
                        ),
                    }
                }
                Ok(None) => window.release_flake_report(&job, &key, &chat, None),
                Err(error) => {
                    window.release_flake_report(&job, &key, &chat, Some(format!("{error:#}")))
                }
            },
        );
        if !matches!(queued, Ok(true)) {
            self.release_flake_report(
                &refused.0,
                &refused.1,
                &refused.2,
                Some("the filesystem worker could not take the report".into()),
            );
        }
    }

    /// A report is handled only after the host has durably accepted its exact
    /// UUID. A coordinator crash before this acknowledgement simply replays it.
    pub(super) fn settle_flake_report_instruction(
        &mut self,
        result: &FrontendHostOperationResult,
    ) -> bool {
        if !matches!(result.command, ChatHostWireCommand::Instruction { .. }) {
            return false;
        }
        let Some((job, key, chat)) = self
            .flake_hunt_automation
            .instructions
            .get(&result.request_id)
            .filter(|(_, _, chat)| *chat == result.identity)
            .cloned()
        else {
            return false;
        };
        self.flake_hunt_automation
            .instructions
            .remove(&result.request_id);
        let accepted = result.response.as_ref().is_ok_and(|response| {
            response.ok
                && matches!(
                    response.payload,
                    Some(ChatHostWirePayload::Command { accepted: true, .. })
                )
        });
        if !accepted {
            if let Some(index) = self.chat_index(&chat) {
                self.chats[index]
                    .shared
                    .pending_host_operations
                    .remove(&FrontendHostOperationKind::Instruction);
            }
            let detail = result.response.as_ref().map_or_else(
                |error| format!("{error:#}"),
                |response| {
                    response
                        .error
                        .clone()
                        .unwrap_or_else(|| "the host refused the instruction".into())
                },
            );
            self.release_flake_report(&job, &key, &chat, Some(detail));
            return true;
        }
        let shared = self.chat_store.shared_state_directory.clone();
        let saved_job = job.clone();
        let saved_key = key.clone();
        let refused = (job.clone(), key.clone(), chat.clone());
        let queued = self.filesystem(
            format!("flake-hunt-ack:{key}"),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Recording delivery of the report…",
            ),
            move || hunt::note_forwarded(&shared, &saved_job, &saved_key),
            move |window, result| {
                window.release_flake_report(
                    &job,
                    &key,
                    &chat,
                    result.err().map(|error| format!("{error:#}")),
                )
            },
        );
        if !matches!(queued, Ok(true)) {
            self.release_flake_report(
                &refused.0,
                &refused.1,
                &refused.2,
                Some("the filesystem worker could not record delivery".into()),
            );
        }
        false
    }

    fn start_flake_repair_chat(&mut self, job: &str, report: &hunt::Report) {
        let key = format!("create:{}", report.key);
        self.flake_hunt_automation.in_flight.insert(key.clone());
        self.flake_hunt_automation.in_flight.insert(job.to_owned());
        let shared = self.chat_store.shared_state_directory.clone();
        let chats = self.chat_store.clone();
        let settings = self.settings_store.clone();
        let root = self.project_root.clone();
        let next_id = self.next_chat_id;
        let report = report.clone();
        let refused = (key.clone(), job.to_owned());
        let job = job.to_owned();
        let job_key = job.clone();
        let queued = self.filesystem(
            key.clone(),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Starting a repair chat…",
            ),
            move || -> Result<Option<(u64, ChatEntry)>> {
                let now = crate::now_unix_ms();
                let snapshot = UsageStore::open(&root)
                    .and_then(|store| store.read())
                    .ok()
                    .flatten();
                let snapshot = snapshot.unwrap_or_default();
                // Model choice reads every connected account like normal chat and the merge manager
                // (Mutator account list, falling back to shared snapshot login); reading these
                // lists makes no provider request.
                let lists = [
                    crate::AccountProvider::Codex,
                    crate::AccountProvider::Claude,
                    crate::AccountProvider::Gemini,
                ]
                .map(|provider| {
                    let listed = crate::AccountsStore::discover(provider)
                        .ok()
                        .and_then(|store| {
                            seeddesk_workflow::provider_accounts::read_provider_accounts(
                                &store.default_home,
                                provider.diagnostic_name(),
                            )
                            .ok()
                            .flatten()
                        });
                    (provider.backend(), listed)
                });
                let capacity = |model: seeddesk_workflow::merge_manager_protocol::RepairModel| {
                    let listed = lists.iter().find_map(|(backend, listed)| {
                        model
                            .backend()
                            .is_some_and(|model_backend| {
                                crate::Backend::from_repair_backend(model_backend) == *backend
                            })
                            .then_some(listed.as_ref())
                            .flatten()
                    });
                    listed.map_or_else(
                        || snapshot.capacity(model, now),
                        |listed| listed.capacity(model, now),
                    )
                };
                let enabled = settings.load().map(|file| file.enabled_providers).ok();
                let Some(model) = hunt::choose_model(
                    report.repair_model,
                    capacity,
                    |backend| {
                        enabled
                            .as_ref()
                            .is_some_and(|enabled| enabled.contains(&backend))
                    },
                    &mut seeddesk_workflow::repair_model_choice::random_index,
                ) else {
                    // The selected provider has no capacity or is disabled, or
                    // no model can take the report; it waits instead of
                    // changing its chosen model.
                    return Ok(None);
                };
                let text = hunt::report_text(&report)?;
                let identity = hunt::prepare_repair_chat(
                    &shared, &root, &chats, &job, &report, &text, model, next_id,
                )?;
                let loaded = open_chat_log(&chats.log_path(&identity))?
                    .context("The repair chat could not be read back")?;
                let next_id = loaded.header.chat.saturating_add(1);
                Ok(Some((next_id, shared_entry_from_log(&chats, loaded))))
            },
            move |window, result| {
                window.flake_hunt_automation.in_flight.remove(&key);
                window.flake_hunt_automation.in_flight.remove(&job_key);
                window.flake_hunt_automation.next_read = None;
                window.readiness.hunt = true;
                match result {
                    Ok(Some((next_id, entry))) => {
                        window.next_chat_id = window.next_chat_id.max(next_id);
                        let identity = entry.identity().to_owned();
                        window.note_flake_repair_chat_created(&identity);
                        let _ = diagnostic_line(format!(
                            "mutator_flake_hunt_chat_created chat={identity} job={job_key}\n"
                        ));
                        let Some(index) = window.adopt_created_chat(entry, false, false) else {
                            return;
                        };
                        // Nobody is here to press Enter: the hunt's Start was
                        // the person's decision to have its failures repaired.
                        window.start_prepared_conversation(index);
                    }
                    Ok(None) => {
                        window
                            .flake_hunt_automation
                            .failed_at
                            .insert(key, seeddesk_core::clock::behaviour());
                    }
                    Err(error) => {
                        window
                            .flake_hunt_automation
                            .failed_at
                            .insert(key, seeddesk_core::clock::behaviour());
                        let _ = diagnostic_line(format!(
                            "mutator_flake_hunt_chat_failed job={job_key} reason={}\n",
                            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                        ));
                    }
                }
            },
        );
        match queued {
            Ok(true) => self.next_chat_id = self.next_chat_id.saturating_add(1),
            _ => {
                self.flake_hunt_automation.in_flight.remove(&refused.0);
                self.flake_hunt_automation.in_flight.remove(&refused.1);
            }
        }
    }

    fn tend_repair_chat(&mut self, chat: &str, automatic: bool, now: Instant) {
        if !self.flake_hunt_automation.may_try(chat, now) {
            return;
        }
        let Some(index) = self.chat_index(chat) else {
            return;
        };
        let snapshot = self.merge_manager_model.snapshot.clone();
        let claims = self
            .flake_hunt_view
            .as_ref()
            .map(|view| {
                view.claims
                    .iter()
                    .filter(|claim| claim.names_chat(chat))
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let shared_hunt = claims.iter().any(|claim| claim.hunt_id.is_some());
        if shared_hunt {
            if let Some((source, key)) = snapshot.as_deref().and_then(|snapshot| {
                snapshot.proposals.iter().find_map(|proposal| {
                    if chat_identity_in_proposal(&proposal.chat_id) != Some(chat) {
                        return None;
                    }
                    let parts = proposal
                        .repositories
                        .iter()
                        .map(|part| (part.name.clone(), part.commit_oid.clone()))
                        .collect::<Vec<_>>();
                    let source = hunt::repair_source_key(&proposal.commit_oid, &parts);
                    claims
                        .iter()
                        .any(|claim| claim.proposed_source.as_deref() == Some(source.as_str()))
                        .then(|| (source, format!("proposal:{}", proposal.proposal_id)))
                })
            }) {
                self.settle_flake_claim(chat, "", move |shared, chat, _| {
                    hunt::bind_proposal(shared, chat, &source, &key)
                });
                return;
            }
            if let Some((revision, oid)) = snapshot.as_deref().and_then(|snapshot| {
                snapshot.proposals.iter().find_map(|proposal| {
                    let ProposalStatus::Landed { canonical_oid } = &proposal.status else {
                        return None;
                    };
                    let source = format!("proposal:{}", proposal.proposal_id);
                    (chat_identity_in_proposal(&proposal.chat_id) == Some(chat)
                        && claims
                            .iter()
                            .any(|claim| claim.proposed_source.as_deref() == Some(source.as_str())))
                    .then(|| (source, canonical_oid.clone()))
                })
            }) {
                self.settle_flake_claim(chat, "", move |shared, chat, _| {
                    hunt::settle_landed_revision(shared, chat, Some(&revision), &oid).map(|_| ())
                });
                return;
            }
        }
        let landed = snapshot
            .as_deref()
            .and_then(|snapshot| {
                landed_chat_identities(snapshot)
                    .into_iter()
                    .find(|(identity, _)| *identity == chat)
                    .map(|(_, oid)| oid.to_owned())
            })
            .or_else(|| self.chats[index].chat.merged.clone());
        if let Some(oid) = landed.filter(|_| !shared_hunt) {
            self.settle_flake_landing(chat, &oid);
            return;
        }
        if self.chats[index].chat.archived || self.chats[index].chat.deleting {
            self.settle_flake_claim(
                chat,
                "Archived before its work landed",
                |shared, chat, reason| hunt::release(shared, chat, reason).map(|_| ()),
            );
            return;
        }
        if !automatic || self.flake_hunt_automation.manual_overrides.contains(chat) {
            return;
        }
        if shared_hunt
            && claims
                .iter()
                .all(|claim| claim.state != ClaimState::Investigating)
        {
            // The hunt is quiet. Keep its chat available for the next report.
            self.flake_hunt_automation.settled_since.remove(chat);
            return;
        }
        if let Some(reason) = snapshot.as_deref().and_then(|snapshot| {
            snapshot
                .proposals
                .iter()
                .find_map(|proposal| match &proposal.status {
                    ProposalStatus::Blocked { reason }
                        if chat_identity_in_proposal(&proposal.chat_id) == Some(chat) =>
                    {
                        Some(reason.clone())
                    }
                    _ => None,
                })
        }) {
            self.leave_flake_automatic(
                index,
                format!("The Merge Manager stopped this repair: {reason}"),
            );
            return;
        }
        let entry = &self.chats[index];
        // A question goes to the person only once no chat above can answer
        // it; while one holds it, the chat still runs by itself.
        if entry
            .shared
            .questions
            .iter()
            .any(crate::questions::QuestionCard::waits_for_person)
        {
            self.leave_flake_automatic(index, "The agent asked you a question.".to_owned());
            return;
        }
        if entry.awaits_trusted_decision() {
            self.leave_flake_automatic(
                index,
                "The agent is waiting for a decision on a card only you can answer.".to_owned(),
            );
            return;
        }
        if snapshot
            .as_deref()
            .is_some_and(|snapshot| crate::chat_has_queued_merge(snapshot, chat))
        {
            self.flake_hunt_automation.settled_since.remove(chat);
            return;
        }
        let entry = &self.chats[index];
        if !entry.agent_has_come_to_rest() {
            self.flake_hunt_automation.settled_since.remove(chat);
            return;
        }
        if let Some((action, request)) = automatic_merge_request(
            entry.candidate_action(),
            entry.unreviewed_candidate_action(),
        ) {
            self.flake_hunt_automation.settled_since.remove(chat);
            if let Some(reason) = entry
                .shared
                .root_code_changes
                .automatic_merge_refusal(self.settings.root_code_stops_automatic_merges)
            {
                self.leave_flake_automatic(index, reason);
                return;
            }
            self.merge_repair_chat(index, action, request);
            return;
        }
        let since = *self
            .flake_hunt_automation
            .settled_since
            .entry(chat.to_owned())
            .or_insert(now);
        if now.duration_since(since) >= AGENT_REST_SETTLES_AFTER {
            self.flake_hunt_automation.settled_since.remove(chat);
            self.leave_flake_automatic(
                index,
                "The agent stopped without a commit its gate accepted.".to_owned(),
            );
        }
    }

    fn settle_flake_landing(&mut self, chat: &str, oid: &str) {
        let target = oid.to_owned();
        self.settle_flake_claim(chat, "", move |shared, chat, _| {
            hunt::settle_landed_revision(shared, chat, None, &target).map(|_| ())
        });
    }

    /// Archive a repair chat whose work landed while nobody wrote to it: it
    /// has done everything it was started for. It happens once; the claim
    /// then stops calling the chat automatic.
    fn put_landed_repair_away(&mut self, chat: &str, now: Instant) {
        if self.flake_hunt_automation.manual_overrides.contains(chat) {
            return;
        }
        if !self.flake_hunt_automation.may_try(chat, now) {
            return;
        }
        let Some(index) = self.chat_index(chat) else {
            return;
        };
        if self.chats[index].agent_is_running() {
            return;
        }
        if !self.chats[index].chat.archived {
            let _ = diagnostic_line(format!("mutator_flake_hunt_chat_archived chat={chat}\n"));
            self.change_sidebar_unasked(|window| window.set_chat_archived(index, true));
        }
        self.settle_flake_claim(chat, "", |shared, chat, _| {
            hunt::retire_automatic(shared, chat).map(|_| ())
        });
    }

    fn settle_flake_claim(
        &mut self,
        chat: &str,
        reason: &'static str,
        settle: impl FnOnce(&Path, &str, &str) -> Result<()> + Send + 'static,
    ) {
        let key = chat.to_owned();
        self.flake_hunt_automation.in_flight.insert(key.clone());
        let shared = self.chat_store.shared_state_directory.clone();
        let target = chat.to_owned();
        let queued = self.filesystem(
            format!("flake-hunt-settle:{chat}"),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Recording a repair…"),
            move || settle(&shared, &target, reason),
            move |window, result| {
                window.flake_hunt_automation.in_flight.remove(&key);
                window.flake_hunt_automation.next_read = None;
                window.readiness.hunt = true;
                if let Err(error) = result {
                    window
                        .flake_hunt_automation
                        .failed_at
                        .insert(key, seeddesk_core::clock::behaviour());
                    let _ = diagnostic_line(format!(
                        "mutator_flake_hunt_settle_failed reason={}\n",
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                }
            },
        );
        if !matches!(queued, Ok(true)) {
            self.flake_hunt_automation.in_flight.remove(chat);
        }
    }

    /// Busy-refused automatic merges applied nothing; both automatic modes may reconsider after a
    /// fresh host account (even with a new commit or offer). Never replay a stale offer or turn a
    /// temporary fence into a call for the person.
    pub(super) fn reconsider_automatic_merge(&mut self, index: usize) {
        let entry = &mut self.chats[index];
        self.flake_hunt_automation
            .merge_requested
            .remove(entry.identity());
        let shared = &mut entry.shared;
        shared.auto_merge_requested = None;
        shared.candidate_action = None;
        shared.unreviewed_candidate_action = None;
        shared.preview_build_required = false;
        // The refusal itself reports the host's fence. Keep that observation
        // until its next account says the update has finished.
        if let SharedLiveness::Live {
            accepts_handover,
            submission_fenced,
            ..
        } = &mut shared.liveness
        {
            *accepts_handover = false;
            *submission_fenced = true;
        }
        reread_whole_host_account(shared);
        shared.probe_requested = true;
    }

    /// Merge a repair chat's accepted commit, once the range has been read
    /// for widened test budgets.
    fn merge_repair_chat(
        &mut self,
        index: usize,
        action: CandidateAction,
        request: CandidateRequest,
    ) {
        let entry = &self.chats[index];
        let identity = entry.identity().to_owned();
        let project_root = self.project_root.clone();
        let base_branch = entry.shared.base_branch.clone();
        let shared = self.chat_store.shared_state_directory.clone();
        let observed = self
            .flake_hunt_view
            .as_ref()
            .map(|view| {
                view.claims
                    .iter()
                    .filter(|claim| claim.names_chat(&identity))
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let submitting_chat = identity.clone();
        let head = entry.shared.workspace_head_oid.clone();
        let app_heads = entry.shared.workspace_app_heads.clone();
        self.flake_hunt_automation
            .in_flight
            .insert(identity.clone());
        let key = identity.clone();
        let queued = self.filesystem(
            format!("flake-hunt-merge:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Checking a repair before merging it…"),
            move || -> Result<(String, String, Vec<String>)> {
                ensure!(
                    changed_files::is_full_oid(&head),
                    "the repair's commit is not a full object id"
                );
                let base = crate::base_branch_merge_base(&project_root, &base_branch, &head)?
                    .context("the repair shares no history with its base branch")?;
                let widened = hunt::widened_budgets(&shared, &base, &head)?;
                let source = hunt::repair_source_key(&head, &app_heads);
                if widened.is_empty() {
                    hunt::record_submission(&shared, &submitting_chat, &source, &observed)?;
                }
                Ok((head, source, widened))
            },
            move |window, result| {
                window.flake_hunt_automation.in_flight.remove(&key);
                if window.flake_hunt_automation.manual_overrides.contains(&key) { return; }
                let Some(index) = window.chat_index(&key) else {
                    return;
                };
                match result {
                    Ok((head, source, widened)) if widened.is_empty() => {
                        let now = seeddesk_core::clock::behaviour();
                        if window
                            .flake_hunt_automation
                            .merge_requested
                            .get(&key)
                            .is_some_and(|(asked, at)| {
                                *asked == source
                                    && now.duration_since(*at) < MERGE_ASKED_AGAIN_AFTER
                            })
                        {
                            return;
                        }
                        window
                            .flake_hunt_automation
                            .merge_requested
                            .insert(key.clone(), (source, now));
                        let _ = diagnostic_line(format!(
                            "mutator_flake_hunt_merge_requested chat={key} head={head}\n"
                        ));
                        window.queue_hosted_candidate(index, action, request);
                    }
                    Ok((_, _, widened)) => {
                        window.leave_flake_automatic(
                            index,
                            format!(
                                "The repair makes these test budgets larger, which needs a person to read it: {}",
                                widened.join(" ")
                            ),
                        );
                    }
                    Err(error) => {
                        window
                            .flake_hunt_automation
                            .failed_at
                            .insert(key, seeddesk_core::clock::behaviour());
                        let _ = diagnostic_line(format!(
                            "mutator_flake_hunt_merge_check_failed reason={}\n",
                            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                        ));
                    }
                }
            },
        );
        if !matches!(queued, Ok(true)) {
            self.flake_hunt_automation.in_flight.remove(&identity);
        }
    }

    pub(super) fn leave_flake_automatic(&mut self, index: usize, reason: String) {
        let identity = self.chats[index].identity().to_owned();
        let _ = diagnostic_line(format!(
            "mutator_flake_hunt_chat_left_for_the_person chat={identity}\n"
        ));
        let message = if self.chats[index].chat.auto_merge {
            self.set_chat_auto_merge(index, false);
            // Withdraw authority locally before the asynchronous store write.
            self.chats[index].chat.auto_merge = false;
            format!("Auto merge stopped. {reason}")
        } else {
            format!("The flake hunt left this repair for you. {reason}")
        };
        if let Some(view) = self.flake_hunt_view.as_mut() {
            for claim in &mut view.claims {
                if claim.names_chat(&identity) {
                    claim.automatic = false;
                }
            }
        }
        self.report_chat_failure(index, message);
        self.write_flake_automatic_off(&identity, Some(reason));
    }

    /// The person wrote into this chat: if it is a repair chat still running
    /// by itself, it stops doing so, for good.
    pub(super) fn note_person_wrote_to_chat(&mut self, index: usize) {
        if !self.chat_may_carry_hunt_claims(index) {
            return;
        }
        let identity = self.chats[index].identity().to_owned();
        if !self.chats[index].conversation_has_begun() {
            self.flake_hunt_automation
                .personal_openings
                .insert(identity.clone());
        }
        self.write_flake_automatic_off(&identity, None);
    }
    pub(super) fn restore_personal_opening(&mut self, index: usize) {
        // This intent was already recorded before the window was replaced.
        // Current claim eligibility governs takeover, never retention of it.
        self.flake_hunt_automation
            .personal_openings
            .insert(self.chats[index].identity().to_owned());
        self.note_person_wrote_to_chat(index);
    }
    pub(super) fn chat_may_carry_hunt_claims(&self, index: usize) -> bool {
        let identity = self.chats[index].identity();
        if self.flake_hunt_automation.person_created.contains(identity) {
            return false;
        }
        self.flake_hunt_view
            .as_ref()
            .is_none_or(|view| view.claims.iter().any(|claim| claim.names_chat(identity)))
            || self
                .flake_hunt_automation
                .created_since_read
                .contains_key(identity)
    }
    #[cfg(test)]
    pub(super) fn chat_has_manual_hunt_override(&self, identity: &str) -> bool {
        self.flake_hunt_automation
            .manual_overrides
            .contains(identity)
    }
    pub(super) fn has_personal_opening(&self, identity: &str) -> bool {
        self.flake_hunt_automation
            .personal_openings
            .contains(identity)
    }
    fn write_flake_automatic_off(&mut self, identity: &str, reason: Option<String>) {
        if self
            .flake_hunt_automation
            .manual_overrides
            .insert(identity.to_owned())
        {
            self.flake_hunt_automation.pending_takeovers.insert(
                identity.to_owned(),
                PendingTakeover {
                    reason,
                    next: None,
                    notice: None,
                },
            );
        }
        if let Some(view) = self.flake_hunt_view.as_mut() {
            for claim in &mut view.claims {
                if claim.names_chat(identity) {
                    claim.automatic = false;
                }
            }
        }
        self.retry_flake_takeovers(seeddesk_core::clock::behaviour());
    }
    fn retry_flake_takeovers(&mut self, now: Instant) {
        let due = self
            .flake_hunt_automation
            .pending_takeovers
            .iter()
            .filter(|(chat, pending)| {
                self.chat_index(chat).is_some() && pending.next.is_none_or(|at| now >= at)
            })
            .map(|(chat, pending)| (chat.clone(), pending.reason.clone()))
            .collect::<Vec<_>>();
        for (identity, reason) in due {
            let shared = self.chat_store.shared_state_directory.clone();
            let target = identity.clone();
            let callback_identity = identity.clone();
            let queued = self.filesystem_once(
                format!("flake-hunt-manual:{identity}"),
                crate::frontend::filesystem::ProgressLabel::navigation(
                    "progress.Recording that this chat is yours…",
                ),
                move || hunt::leave_automatic(&shared, &target, reason).map(|_| ()),
                move |window, result| window.finish_flake_takeover(&callback_identity, result),
            );
            if let Err(error) = queued {
                self.finish_flake_takeover(&identity, Err(error));
            }
        }
    }
    fn finish_flake_takeover(&mut self, identity: &str, result: Result<()>) {
        self.flake_hunt_automation.next_read = None;
        self.readiness.hunt = true;
        match result {
            Ok(()) => {
                if let Some(pending) = self
                    .flake_hunt_automation
                    .pending_takeovers
                    .remove(identity)
                {
                    if self.flake_hunt_automation.takeover_notice_chat.as_deref() == Some(identity)
                        && pending.notice.is_some()
                        && self.notice == pending.notice
                    {
                        let remaining = self
                            .flake_hunt_automation
                            .pending_takeovers
                            .iter()
                            .find_map(|(chat, pending)| {
                                pending
                                    .notice
                                    .as_ref()
                                    .map(|notice| (chat.clone(), notice.clone()))
                            });
                        self.flake_hunt_automation.takeover_notice_chat =
                            remaining.as_ref().map(|(chat, _)| chat.clone());
                        self.notice = remaining.map(|(_, notice)| notice);
                        self.frames.invalidate();
                    }
                }
            }
            Err(error) => {
                let title = self
                    .chat_index(identity)
                    .map(|index| self.chats[index].chat.title());
                let Some(pending) = self
                    .flake_hunt_automation
                    .pending_takeovers
                    .get_mut(identity)
                else {
                    return;
                };
                pending.next = Some(seeddesk_core::clock::behaviour() + RETRY_AFTER);
                if pending.notice.is_none() {
                    // SeedDesk retries by itself, so an admission refusal's own
                    // instruction to try again would contradict this notice.
                    let reason = format!("{error:#}");
                    let reason = reason
                        .strip_suffix(super::filesystem::ADMISSION_RETRY_INSTRUCTION)
                        .unwrap_or(&reason)
                        .trim_end()
                        .trim_end_matches('.');
                    let notice = match title {
                        Some(title) => Notice::navigation_block(
                            "notice.takeover_pending_named",
                            &[("title", &title)],
                            Some(reason.to_owned()),
                        ),
                        None => Notice::navigation_block(
                            "notice.takeover_pending",
                            &[],
                            Some(reason.to_owned()),
                        ),
                    };
                    pending.notice = Some(notice.clone());
                    self.flake_hunt_automation.takeover_notice_chat = Some(identity.to_owned());
                    self.notice = Some(notice);
                    self.frames.invalidate();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_refreshes_remain_visible_and_an_identical_success_clears_them() {
        seeddesk_test_seal::seal_test!();
        let mut window = crate::frontend::headless::HeadlessMutator::open();
        window.focus();
        window.resize(1000, 720);
        window.mutator.open_flake_hunt();
        let _ = window.mutator.flake_hunt_layout();
        let now = seeddesk_core::clock::behaviour();
        let home = hunt::open_home(&window.mutator.chat_store.shared_state_directory).unwrap();
        let directory = home.join("hunts").join("malformed");
        fs::create_dir_all(&directory).unwrap();
        std::os::unix::fs::symlink("hunts/malformed", home.join("current")).unwrap();
        seeddesk_atomic_file::write(directory.join("state.json"), "{malformed").unwrap();
        window.mutator.read_flake_hunt_now();
        let rows = window.mutator.flake_hunt_layout().unwrap().rows;
        assert_eq!(rows[0].text, "Could not read the flake hunt.");
        assert_eq!(
            rows[1].text,
            "The hunt's state file is malformed. Trying again by itself."
        );

        // A successful earlier view leaves real Reset controls below the
        // warning, and enough jobs for both pointer and keyboard scrolling.
        let mut state = hunt::HuntState::default();
        for index in 0..20 {
            state.lanes.insert(
                format!("tests-fixture-{index:02}"),
                hunt::LaneState {
                    status: "parked".into(),
                    failures: 1,
                    family: "tests".into(),
                    ..hunt::LaneState::default()
                },
            );
        }
        window.mutator.adopt_flake_hunt_read(
            Ok(HuntView {
                status: hunt::HuntStatus::Running,
                state: Some(state),
                reports: Vec::new(),
                claims: Vec::new(),
                supervisor_alive: false,
                chats: BTreeMap::new(),
            }),
            now,
        );
        let _ = window.mutator.flake_hunt_layout();
        window.mutator.read_flake_hunt_now();
        let moved = window.mutator.flake_hunt_layout().unwrap();
        let protected = moved
            .buttons
            .iter()
            .find(|(action, _, _)| *action == FlakeHuntAction::ResetJob(0))
            .expect("the saved hunt shows the first job's Reset control")
            .1;
        assert!(moved.inactive.contains(&protected));
        let point = (
            f64::from(protected.x) + f64::from(protected.width) / 2.0,
            f64::from(protected.y) + f64::from(protected.height) / 2.0,
        );
        assert_eq!(moved.action_at(point), None);
        window.click_area(protected);
        assert!(!window
            .mutator
            .workers
            .filesystem
            .pending("flake-hunt-reset:tests-fixture-00"));
        let scroll = window.mutator.flake_hunt.as_ref().unwrap().scroll;
        window.mutator.wheel_flake_hunt(1, point);
        assert_eq!(window.mutator.flake_hunt.as_ref().unwrap().scroll, scroll);
        window.press_key(Keysym::End, None);
        assert!(window.mutator.flake_hunt.as_ref().unwrap().scroll > scroll);
        window.mutator.scroll_flake_hunt(i32::MIN);
        let view = HuntView {
            status: hunt::HuntStatus::NeverStarted,
            state: None,
            reports: Vec::new(),
            claims: Vec::new(),
            supervisor_alive: false,
            chats: BTreeMap::new(),
        };
        window.mutator.adopt_flake_hunt_read(Ok(view.clone()), now);
        assert!(window
            .mutator
            .flake_hunt_automation
            .freshness
            .failure
            .is_none());
        let observed = window.mutator.flake_hunt_automation.freshness.last_success;
        window.mutator.adopt_flake_hunt_read(
            Err(anyhow::anyhow!("The claim file could not be read")),
            now,
        );
        let since = window
            .mutator
            .flake_hunt_automation
            .freshness
            .failure
            .as_ref()
            .unwrap()
            .0;
        window
            .mutator
            .adopt_flake_hunt_read(Err(anyhow::anyhow!("The claim file is malformed")), now);
        assert_eq!(
            window
                .mutator
                .flake_hunt_automation
                .freshness
                .failure
                .as_ref()
                .unwrap()
                .0,
            since
        );
        assert_eq!(
            window.mutator.flake_hunt_automation.freshness.last_success,
            observed
        );
        assert_eq!(window.mutator.flake_hunt_view.as_ref(), Some(&view));
        window.mutator.adopt_flake_hunt_read(Ok(view), now);
        assert!(window
            .mutator
            .flake_hunt_automation
            .freshness
            .failure
            .is_none());
        assert!(!window
            .mutator
            .flake_hunt_layout()
            .unwrap()
            .rows
            .iter()
            .any(|row| row.text.contains("Could not check")));
    }

    fn hunt_control(
        window: &crate::frontend::headless::HeadlessMutator,
        action: FlakeHuntAction,
    ) -> Area {
        window
            .mutator
            .flake_hunt_layout()
            .unwrap()
            .buttons
            .into_iter()
            .find(|(candidate, _, _)| *candidate == action)
            .unwrap()
            .1
    }

    fn press_picker_tile(
        window: &mut crate::frontend::headless::HeadlessMutator,
        model: AgentModel,
    ) {
        let area = window
            .mutator
            .picker_layout()
            .options
            .into_iter()
            .find(|(choice, _)| *choice == PickerChoice::Single(model))
            .unwrap()
            .1;
        window.click_area(area);
    }

    #[test]
    fn the_hunt_chooses_its_model_in_new_chats_picker_and_choosing_never_starts_a_hunt() {
        seeddesk_test_seal::seal_test!();
        let mut window = crate::frontend::headless::HeadlessMutator::open();
        window.focus();
        window.resize(1400, 1000);
        window.mutator.settings.enabled_providers = Backend::ALL.into();
        window.mutator.open_flake_hunt();
        window.mutator.read_flake_hunt_now();
        window.draw();
        assert_eq!(
            window.mutator.flake_hunt.as_ref().unwrap().repair_model,
            window.mutator.flake_hunt_models().first().copied(),
            "a hunt nobody started repairs with the picker's first model"
        );
        window.click_area(hunt_control(&window, FlakeHuntAction::ChooseModel));
        assert!(window.mutator.picker.is_some() && window.mutator.flake_hunt_picker);
        assert!(
            window.mutator.flake_hunt.is_some(),
            "the page stays under the picker"
        );
        // The picker offers exactly New Chat's single models a repair can run
        // on, so none of Pi's, and no mixed chat: a repair runs on one model.
        let offered = window
            .mutator
            .picker_layout()
            .options
            .into_iter()
            .map(|(choice, _)| choice)
            .collect::<Vec<_>>();
        let expected = PickerGrid::offering_with_security(
            &window.mutator.settings.enabled_providers,
            window.mutator.security_offer,
        )
        .choices()
        .filter(|choice| match choice {
            PickerChoice::Single(model) => model.backend() != Some(Backend::Pi),
            PickerChoice::Mixed => false,
        })
        .collect::<Vec<_>>();
        assert_eq!(offered, expected);
        window.keep_frame("flake-model-picker");
        let PickerChoice::Single(model) = *offered.last().unwrap() else {
            unreachable!()
        };
        let chats = window.mutator.chats.len();
        press_picker_tile(&mut window, model);
        assert!(window.mutator.picker.is_none() && !window.mutator.flake_hunt_picker);
        let panel = window.mutator.flake_hunt.as_ref().unwrap();
        assert_eq!(panel.repair_model, Some(model));
        assert!(window.mutator.flake_hunt_automation.control.is_none());
        assert_eq!(window.mutator.chats.len(), chats, "choosing starts no chat");
        assert!(!window
            .mutator
            .chat_store
            .shared_state_directory
            .join(hunt::HUNT_DIRECTORY)
            .exists());
        assert!(window
            .mutator
            .flake_hunt_layout()
            .unwrap()
            .buttons
            .iter()
            .any(|(action, _, label)| *action == FlakeHuntAction::ChooseModel
                && label.contains(&model.full_label())));

        window.click_area(hunt_control(&window, FlakeHuntAction::ChooseModel));
        window.press_key(Keysym::Escape, None);
        assert!(window.mutator.picker.is_none() && !window.mutator.flake_hunt_picker);
        assert!(window.mutator.flake_hunt.is_some());
        assert_eq!(
            window.mutator.flake_hunt.as_ref().unwrap().repair_model,
            Some(model)
        );
        window.mutator.open_picker();
        assert!(window
            .mutator
            .picker_layout()
            .options
            .iter()
            .any(|(choice, _)| *choice == PickerChoice::Mixed));
        window.mutator.close_picker();

        // A stale answer cannot choose a provider that is no longer offered.
        let first = window.mutator.flake_hunt_models()[0];
        window
            .mutator
            .settings
            .enabled_providers
            .remove(&first.backend().unwrap());
        window.mutator.choose_flake_hunt_model(first);
        assert_eq!(
            window.mutator.flake_hunt.as_ref().unwrap().repair_model,
            Some(model)
        );
    }

    #[test]
    fn a_hunt_with_only_pi_set_up_says_what_repairs_need_instead_of_offering_pi() {
        seeddesk_test_seal::seal_test!();
        let mut window = crate::frontend::headless::HeadlessMutator::open();
        window.focus();
        window.resize(1400, 1000);
        window.mutator.settings.enabled_providers = [Backend::Pi].into();
        window.mutator.open_flake_hunt();
        window.mutator.read_flake_hunt_now();
        window.draw();
        assert_eq!(
            window.mutator.flake_hunt.as_ref().unwrap().repair_model,
            None,
            "Pi is no default a hunt could repair with"
        );
        window.click_area(hunt_control(&window, FlakeHuntAction::Start));
        assert!(window.mutator.picker.is_none());
        assert!(window
            .mutator
            .notice
            .as_ref()
            .unwrap()
            .starts_with("Repairs need Codex, Claude or Gemini."));
        assert!(window.mutator.flake_hunt_automation.control.is_none());
    }

    #[test]
    fn start_holds_if_its_provider_was_disabled_and_start_without_repairs_needs_no_model() {
        seeddesk_test_seal::seal_test!();
        let mut window = crate::frontend::headless::HeadlessMutator::open();
        window.focus();
        window.resize(1400, 1000);
        window.mutator.settings.enabled_providers = Backend::ALL.into();
        window.mutator.open_flake_hunt();
        window.mutator.read_flake_hunt_now();
        window.draw();
        let model = window.mutator.flake_hunt_models().last().copied().unwrap();
        window.click_area(hunt_control(&window, FlakeHuntAction::ChooseModel));
        press_picker_tile(&mut window, model);
        window
            .mutator
            .settings
            .enabled_providers
            .remove(&model.backend().unwrap());
        window.click_area(hunt_control(&window, FlakeHuntAction::Start));
        assert!(window
            .mutator
            .notice
            .as_ref()
            .unwrap()
            .starts_with("No hunt was started:"));
        assert!(window.mutator.flake_hunt_automation.control.is_none());

        window.mutator.notice = None;
        window.draw();
        window.click_area(hunt_control(&window, FlakeHuntAction::StartWithoutRepairs));
        assert!(window.mutator.notice.is_none());
        assert_eq!(
            window.mutator.flake_hunt_automation.control,
            Some("explore")
        );
        assert!(window
            .mutator
            .flake_hunt_layout()
            .unwrap()
            .rows
            .iter()
            .any(|row| row.text == "Starting an Explore-only hunt…"));
    }

    #[test]
    fn reopening_the_hunt_restores_its_model_without_overwriting_a_new_choice() {
        seeddesk_test_seal::seal_test!();
        let mut window = crate::frontend::headless::HeadlessMutator::open();
        window.mutator.settings.enabled_providers = Backend::ALL.into();
        window.mutator.open_flake_hunt();
        window.mutator.read_flake_hunt_now();
        let mut view = window.mutator.flake_hunt_view.clone().unwrap();
        let models = window.mutator.flake_hunt_models();
        let (model, other) = (models[1], models[0]);
        view.status = hunt::HuntStatus::Stopped;
        view.state = Some(hunt::HuntState {
            options: hunt::HuntOptions {
                mode: hunt::HuntMode::Repair,
                repair_model: Some(model),
            },
            ..hunt::HuntState::default()
        });
        window.mutator.close_flake_hunt();
        window.mutator.open_flake_hunt();
        window
            .mutator
            .adopt_flake_hunt_read(Ok(view.clone()), seeddesk_core::clock::behaviour());
        assert_eq!(
            window.mutator.flake_hunt.as_ref().unwrap().repair_model,
            Some(model)
        );
        window.mutator.choose_flake_hunt_model(other);
        window
            .mutator
            .adopt_flake_hunt_read(Ok(view.clone()), seeddesk_core::clock::behaviour());
        assert_eq!(
            window.mutator.flake_hunt.as_ref().unwrap().repair_model,
            Some(other),
            "a later read leaves the person's choice alone"
        );
        // A hunt that repaired nothing leaves the next one the picker's
        // first model.
        view.state.as_mut().unwrap().options = hunt::HuntOptions {
            mode: hunt::HuntMode::ExploreOnly,
            repair_model: None,
        };
        window.mutator.close_flake_hunt();
        window.mutator.open_flake_hunt();
        window
            .mutator
            .adopt_flake_hunt_read(Ok(view), seeddesk_core::clock::behaviour());
        assert_eq!(
            window.mutator.flake_hunt.as_ref().unwrap().repair_model,
            Some(other)
        );
    }

    fn report_fixture() -> (
        crate::frontend::headless::HeadlessMutator,
        usize,
        hunt::Report,
        super::super::filesystem::FilesystemExecutor,
    ) {
        use crate::tests_prelude::*;
        let mut window = crate::frontend::headless::HeadlessMutator::open();
        let identity = "e".repeat(32);
        let index = window.store_recorded_chat(&test_created_record(&identity, 1), &[]);
        window.attach_host(index);
        window.settle_filesystem();
        let home = hunt::open_home(&window.mutator.chat_store.shared_state_directory).unwrap();
        let claim = hunt::Claim {
            schema: 1,
            job: "tests-fixture".into(),
            hunt_id: Some("hunt".into()),
            proposed_source: None,
            handled_through: 0,
            state: ClaimState::Investigating,
            chat: Some(identity),
            automatic: true,
            landed_oid: None,
            settled_unix_ms: 0,
            attention: None,
            attempts: Vec::new(),
            handled: Vec::new(),
            preparation: None,
        };
        seeddesk_atomic_file::write(
            home.join("claims/tests-fixture.json"),
            serde_json::to_vec(&claim).unwrap(),
        )
        .unwrap();
        let text_path = home.join("report.txt");
        seeddesk_atomic_file::write(&text_path, "The immutable report").unwrap();
        let report = hunt::Report {
            mode: hunt::HuntMode::Repair,
            repair_model: None,
            key: "hunt#0001".into(),
            number: 1,
            kind: ReportKind::Failure,
            job: Some("tests-fixture".into()),
            reason: "failure".into(),
            commit: "a".repeat(40),
            check_names: Vec::new(),
            queued_unix_ms: 1,
            text_path,
            runner: Some("local".into()),
            group: "same-check".into(),
        };
        let (manual, executor) = super::super::filesystem::Filesystem::manual();
        window.mutator.workers.filesystem = manual;
        (window, index, report, executor)
    }

    fn finish_disk(
        window: &mut crate::frontend::headless::HeadlessMutator,
        executor: &super::super::filesystem::FilesystemExecutor,
    ) {
        executor.deliver(
            executor
                .execute_next()
                .expect("one admitted disk operation"),
        );
        window.mutator.poll_filesystem();
    }

    fn claim_handled(
        window: &crate::frontend::headless::HeadlessMutator,
        job: &str,
        key: &str,
    ) -> bool {
        let home = hunt::open_home(&window.mutator.chat_store.shared_state_directory).unwrap();
        let claim: hunt::Claim = serde_json::from_slice(
            &std::fs::read(home.join(format!("claims/{job}.json"))).unwrap(),
        )
        .unwrap();
        claim.handled(key)
    }

    #[test]
    fn explore_reports_never_start_or_forward_to_chats_but_later_repair_reports_do() {
        seeddesk_test_seal::seal_test!();
        let (mut window, _, mut report, executor) = report_fixture();
        let mut view = hunt::read_view(
            &window.mutator.chat_store.shared_state_directory,
            "new-session",
        )
        .unwrap();
        // Even a later repair-mode hunt cannot authorize an Explore report.
        view.state = Some(hunt::HuntState::default());
        report.mode = hunt::HuntMode::ExploreOnly;
        for kind in [ReportKind::Failure, ReportKind::Build, ReportKind::Stuck] {
            report.kind = kind;
            window.mutator.dispose_of_flake_report(
                &view,
                &report,
                seeddesk_core::clock::behaviour(),
            );
        }
        assert!(executor.execute_next().is_none());
        assert!(window.host_request().is_none());
        assert!(!claim_handled(&window, "tests-fixture", &report.key));
        // Suppression belongs to this report's hunt, rather than the window.
        report.mode = hunt::HuntMode::Repair;
        report.kind = ReportKind::Failure;
        window
            .mutator
            .dispose_of_flake_report(&view, &report, seeddesk_core::clock::behaviour());
        finish_disk(&mut window, &executor);
        assert!(window.host_request().is_some());
    }

    #[test]
    fn flake_reports_wait_for_host_acceptance_and_serialize_by_target_chat() {
        use crate::frontend::headless::accepted_host_command;
        seeddesk_test_seal::seal_test!();
        let (mut window, index, report, executor) = report_fixture();
        let chat = window.mutator.chats[index].identity().to_owned();
        let mut second = report.clone();
        second.key = "hunt#0002".into();
        window
            .mutator
            .forward_flake_report("tests-fixture", &report, &chat);
        window
            .mutator
            .forward_flake_report("tests-fixture", &second, &chat);
        window
            .mutator
            .join_flake_report("tests-grouped", &second, &chat);
        finish_disk(&mut window, &executor);
        assert!(
            executor.execute_next().is_none(),
            "one read queues only one instruction for the target"
        );
        let request = window.host_request().unwrap();
        assert_eq!(
            request.request_id,
            flake_report_request_id(&chat, &report.key, false)
        );
        assert!(!claim_handled(&window, "tests-fixture", &report.key));
        let accepted = accepted_host_command(&request, "recorded");
        window.answer_host(request, accepted);
        window.mutator.poll_frontend_host_operations();
        assert!(
            !claim_handled(&window, "tests-fixture", &report.key),
            "acknowledgement still awaits its disk step"
        );
        finish_disk(&mut window, &executor);
        assert!(claim_handled(&window, "tests-fixture", &report.key));
        window
            .mutator
            .forward_flake_report("tests-fixture", &second, &chat);
        finish_disk(&mut window, &executor);
        let forwarded_second = window.host_request().unwrap();
        window.answer_host(
            forwarded_second.clone(),
            accepted_host_command(&forwarded_second, "recorded"),
        );
        window.mutator.poll_frontend_host_operations();
        finish_disk(&mut window, &executor);
        assert!(claim_handled(&window, "tests-fixture", &second.key));
        let mut third = report.clone();
        third.key = "hunt#0003".into();
        window
            .mutator
            .join_flake_report("tests-grouped", &second, &chat);
        window
            .mutator
            .join_flake_report("tests-other-group", &third, &chat);
        finish_disk(&mut window, &executor);
        let joined = window.host_request().unwrap();
        assert_eq!(
            joined.request_id,
            flake_report_request_id(&chat, &second.key, true)
        );
        assert!(!claim_handled(&window, "tests-grouped", &second.key));
        window.answer_host(joined.clone(), accepted_host_command(&joined, "recorded"));
        window.mutator.poll_frontend_host_operations();
        finish_disk(&mut window, &executor);
        assert!(claim_handled(&window, "tests-grouped", &second.key));
        window
            .mutator
            .join_flake_report("tests-other-group", &third, &chat);
        finish_disk(&mut window, &executor);
        let other_join = window.host_request().unwrap();
        assert!(!claim_handled(&window, "tests-other-group", &third.key));
        window.answer_host(
            other_join.clone(),
            accepted_host_command(&other_join, "recorded"),
        );
        window.mutator.poll_frontend_host_operations();
        finish_disk(&mut window, &executor);
        assert!(claim_handled(&window, "tests-other-group", &third.key));
    }

    #[test]
    fn an_unadmitted_flake_report_keeps_its_exact_uuid_across_retries_and_coordinator_restart() {
        use crate::frontend::headless::accepted_host_command;
        seeddesk_test_seal::seal_test!();
        let (mut window, index, report, executor) = report_fixture();
        let chat = window.mutator.chats[index].identity().to_owned();
        let host = window.mutator.chats[index].shared.host.take();
        window
            .mutator
            .forward_flake_report("tests-fixture", &report, &chat);
        finish_disk(&mut window, &executor);
        assert!(window.host_request().is_none());
        assert!(!claim_handled(&window, "tests-fixture", &report.key));
        window.mutator.chats[index].shared.host = host;
        window.advance(RETRY_AFTER);
        window
            .mutator
            .forward_flake_report("tests-fixture", &report, &chat);
        finish_disk(&mut window, &executor);
        let first = window.host_request().unwrap();
        let mut retryable = accepted_host_command(&first, "pending");
        retryable.ok = false;
        retryable.retryable = true;
        retryable.error = Some("temporary refusal".into());
        retryable.payload = None;
        window.answer_host(first.clone(), retryable);
        window.mutator.poll_frontend_host_operations();
        assert!(!claim_handled(&window, "tests-fixture", &report.key));
        window.advance(RETRY_AFTER);
        window
            .mutator
            .forward_flake_report("tests-fixture", &report, &chat);
        finish_disk(&mut window, &executor);
        let retried = window.host_request().unwrap();
        assert_eq!(retried.request_id, first.request_id);
        assert_eq!(retried.command, first.command);
        // The host accepted, but this coordinator disappeared before applying
        // its reply. A replacement reads the same unhandled report.
        window.mutator.flake_hunt_automation = FlakeHuntAutomation::default();
        window.mutator.chats[index]
            .shared
            .pending_host_operations
            .clear();
        window
            .mutator
            .forward_flake_report("tests-fixture", &report, &chat);
        finish_disk(&mut window, &executor);
        let replacement = window.host_request().unwrap();
        assert_eq!(replacement.request_id, retried.request_id);
        assert_eq!(replacement.command, retried.command);
        window.answer_host(
            replacement.clone(),
            accepted_host_command(&replacement, "durable replay"),
        );
        window.mutator.poll_frontend_host_operations();
        finish_disk(&mut window, &executor);
        assert!(claim_handled(&window, "tests-fixture", &report.key));
    }

    #[test]
    fn a_flake_report_remains_unhandled_when_the_instruction_slot_or_worker_queue_is_full() {
        use crate::frontend::headless::accepted_host_command;
        seeddesk_test_seal::seal_test!();
        for occupied_slot in [true, false] {
            let (mut window, index, report, executor) = report_fixture();
            let chat = window.mutator.chats[index].identity().to_owned();
            let host = window.mutator.chats[index].shared.host.clone().unwrap();
            let filler = FrontendHostOperationRequest {
                personal_takeover: None,
                identity: chat.clone(),
                host,
                request_id: "18181818-2323-4545-8787-515151515151".into(),
                window_control_token: None,
                submission_stop_fence: None,
                command: ChatHostWireCommand::Instruction {
                    text: "another outstanding instruction".into(),
                },
                admitted_at: seeddesk_core::clock::measurement(),
            };
            if occupied_slot {
                window
                    .mutator
                    .request_private_chat_host_with_id(
                        index,
                        filler.command.clone(),
                        &filler.request_id,
                    )
                    .unwrap();
            } else {
                while window
                    .mutator
                    .workers
                    .host_operation_sender
                    .try_send(filler.clone())
                    .is_ok()
                {}
            }
            window
                .mutator
                .forward_flake_report("tests-fixture", &report, &chat);
            finish_disk(&mut window, &executor);
            assert!(!claim_handled(&window, "tests-fixture", &report.key));
            assert!(
                window.mutator.notice.is_some()
                    || window.mutator.chats[index]
                        .chat
                        .messages
                        .iter()
                        .any(|message| message.speaker == Speaker::Failure)
            );
            while let Some(request) = window.host_request() {
                if occupied_slot {
                    window
                        .answer_host(request.clone(), accepted_host_command(&request, "recorded"));
                } else {
                    assert_eq!(request.request_id, filler.request_id);
                }
            }
            window.mutator.poll_frontend_host_operations();
            window.advance(RETRY_AFTER);
            window
                .mutator
                .forward_flake_report("tests-fixture", &report, &chat);
            finish_disk(&mut window, &executor);
            let admitted = window.host_request().unwrap();
            assert_eq!(
                admitted.request_id,
                flake_report_request_id(&chat, &report.key, false)
            );
            window.answer_host(
                admitted.clone(),
                accepted_host_command(&admitted, "recorded"),
            );
            window.mutator.poll_frontend_host_operations();
            finish_disk(&mut window, &executor);
            assert!(claim_handled(&window, "tests-fixture", &report.key));
        }
    }

    #[test]
    fn a_reset_press_cannot_follow_a_reordered_flake_hunt_row() {
        use crate::frontend::headless::HeadlessMutator;
        seeddesk_test_seal::seal_test!();
        let mut window = HeadlessMutator::open();
        window.focus();
        window.mutator.open_flake_hunt();
        // This test supplies the reads; it does not coordinate a real hunt.
        let now = seeddesk_core::clock::behaviour();
        window.mutator.flake_hunt_automation.next_lease_attempt =
            Some(now + Duration::from_secs(60));
        let mut state = hunt::HuntState {
            head: Some("b".repeat(40)),
            phase: "hunting".to_owned(),
            ..hunt::HuntState::default()
        };
        for job in ["tests-a", "tests-b"] {
            state.lanes.insert(
                job.to_owned(),
                hunt::LaneState {
                    status: "parked".to_owned(),
                    failures: 1,
                    family: "tests".to_owned(),
                    ..hunt::LaneState::default()
                },
            );
        }
        let mut view = HuntView {
            status: hunt::HuntStatus::Running,
            state: Some(state),
            reports: Vec::new(),
            claims: Vec::new(),
            supervisor_alive: true,
            chats: BTreeMap::new(),
        };
        window.mutator.adopt_flake_hunt_read(Ok(view.clone()), now);
        window.draw();
        let layout = window.mutator.flake_hunt_layout().unwrap();
        let target = FlakeHuntAction::ResetJob(0);
        assert_eq!(layout.job(0).as_deref(), Some("tests-a"));
        let area = layout
            .buttons
            .iter()
            .find(|(action, _, _)| *action == target)
            .unwrap()
            .1;
        let at = (
            f64::from(area.x + area.width / 2),
            f64::from(area.y + area.height / 2),
        );
        window.press_and_hold(at);

        view.state
            .as_mut()
            .unwrap()
            .lanes
            .get_mut("tests-a")
            .unwrap()
            .streak = 1;
        window.mutator.adopt_flake_hunt_read(Ok(view), now);
        window.draw();
        let layout = window.mutator.flake_hunt_layout().unwrap();
        assert_eq!(layout.job(0).as_deref(), Some("tests-b"));
        assert_eq!(
            layout
                .buttons
                .iter()
                .find(|(action, _, _)| *action == target)
                .unwrap()
                .1,
            area
        );
        window.let_go(at);
        assert!(!window
            .mutator
            .workers
            .filesystem
            .pending("flake-hunt-reset:tests-b"));
        assert!(!window
            .mutator
            .workers
            .filesystem
            .pending("flake-hunt-reset:tests-a"));
        window.settle_filesystem();
        assert!(
            window.mutator.notice.is_none(),
            "a mismatched release tried a reset"
        );

        // A new gesture on the unchanged drawn job still dispatches its reset.
        // This fixture supplies the view without a running supervisor, so
        // wait for the settled refusal rather than racing its pending entry.
        window.click(at);
        window.settle_filesystem();
        assert!(window
            .mutator
            .notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with("Could not reset the test job: tests-b:")));
    }

    #[test]
    fn a_repair_chat_is_merged_through_the_offer_its_host_publishes() {
        use CandidateAction::{Approve, MergeDocumentation, MergeUnreviewed, Try};
        use CandidateRequest::AutomaticMerge;
        assert_eq!(
            automatic_merge_request(Some(Try), None),
            Some((MergeUnreviewed, AutomaticMerge)),
            "a previewable commit is merged without its preview"
        );
        assert_eq!(
            automatic_merge_request(None, Some(MergeUnreviewed)),
            Some((MergeUnreviewed, AutomaticMerge)),
            "and so is one this session could never preview"
        );
        assert_eq!(
            automatic_merge_request(Some(MergeUnreviewed), None),
            Some((MergeUnreviewed, AutomaticMerge))
        );
        assert_eq!(
            automatic_merge_request(Some(MergeDocumentation), None),
            Some((MergeDocumentation, AutomaticMerge))
        );
        assert_eq!(automatic_merge_request(None, None), None);
        assert_eq!(
            automatic_merge_request(Some(Approve), None),
            None,
            "a preview somebody is looking at is theirs to approve"
        );
    }
    fn accepted_automatic_chat(
        path: &str,
        auto_mode: bool,
    ) -> (crate::frontend::headless::HeadlessMutator, usize, String) {
        use crate::tests_prelude::*;
        let mut window = crate::frontend::headless::HeadlessMutator::open();
        let workspace = ChatWorkspace::create(&window.mutator.project_root, 1).unwrap();
        let content = if path.ends_with("seeddesk-merge-manager.rs") {
            "fn main() { /* changed daemon */ }\n"
        } else if path == "Makefile" {
            "run-fast:\n\t@:\n"
        } else {
            "// changed input\n"
        };
        seeddesk_atomic_file::write(workspace.path.join(path), content).unwrap();
        run_git(&workspace.path, &["add", "."]);
        run_git(&workspace.path, &["commit", "-q", "-m", "accepted fixture"]);
        let assessment = workspace.inspect().unwrap();
        let mut created = test_created_record(&workspace.identity, now_unix_ms());
        let TranscriptRecord::Created {
            worktree,
            base_oid,
            branch,
            ..
        } = &mut created
        else {
            unreachable!()
        };
        *worktree = workspace.path.clone();
        *base_oid = workspace.base_oid.clone();
        *branch = workspace.branch.clone();
        let chat = window.store_recorded_chat(
            &created,
            &[TranscriptRecord::User {
                item: Some("user:opening".to_owned()),
                text: "repair it".to_owned(),
                at_unix_ms: None,
            }],
        );
        window.mutator.select_chat(chat);
        window.settle_filesystem();
        window.attach_host(chat);
        window.mutator.merge_manager.socket_path = Some(PathBuf::from("/manager.sock"));
        let entry = &mut window.mutator.chats[chat];
        entry.chat.status = ChatStatus::Ready;
        entry.shared.workspace_head_oid = assessment.head_oid;
        entry.shared.root_code_changes = assessment.root_code_changes;
        entry.shared.build_ready = true;
        entry.shared.candidate_action = Some(match assessment.eligibility {
            HotReloadEligibility::HotReloadable => CandidateAction::Try,
            HotReloadEligibility::MergeWithoutPreview { .. } => CandidateAction::MergeUnreviewed,
            other => panic!("unexpected fixture eligibility: {other:?}"),
        });
        if auto_mode {
            window.mutator.set_chat_auto_merge(chat, true);
            window.settle_filesystem();
        }
        let identity = workspace.identity;
        let home = hunt::open_home(&window.mutator.chat_store.shared_state_directory).unwrap();
        let script = home.join("worktree/scripts/flake_hunt.py");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        // This test owns the budget-reader transport; closure classification
        // above and the merge paths below are production code.
        seeddesk_atomic_file::write(script, "print('[]')\n").unwrap();
        if !auto_mode {
            let claim = hunt::Claim {
                schema: 1,
                job: "tests-fixture".to_owned(),
                hunt_id: None,
                proposed_source: None,
                handled_through: 0,
                state: ClaimState::Investigating,
                chat: Some(identity.clone()),
                automatic: true,
                landed_oid: None,
                settled_unix_ms: 0,
                attention: None,
                attempts: Vec::new(),
                handled: Vec::new(),
                preparation: None,
            };
            seeddesk_atomic_file::write(
                home.join("claims/tests-fixture.json"),
                serde_json::to_vec(&claim).unwrap(),
            )
            .unwrap();
            window.mutator.flake_hunt_view = Some(hunt::HuntView {
                status: hunt::HuntStatus::Stopped,
                state: None,
                reports: Vec::new(),
                claims: vec![claim],
                supervisor_alive: false,
                chats: BTreeMap::from([(identity.clone(), hunt::ChatPresence::Working)]),
            });
        }
        (window, chat, identity)
    }

    /// Verifies root-code stop gating: sudo changes are gated (leaving both automatic modes when
    /// enabled), while the account-mode broker is excluded and keeps the automatic route either
    /// way.
    #[test]
    fn accepted_changes_merge_themselves_unless_the_root_code_stop_holds_them() {
        seeddesk_test_seal::seal_test!();
        for root_code_stop in [false, true] {
            for auto_mode in [false, true] {
                for path in [
                    "src/notepad.rs",
                    "src/bin/seeddesk-merge-manager.rs",
                    "src/compositor.rs",
                    "Makefile",
                ] {
                    let (mut window, chat, identity) = accepted_automatic_chat(path, auto_mode);
                    assert!(
                        window.mutator.settings.root_code_stops_automatic_merges,
                        "a window that read no choice keeps the stop on"
                    );
                    window.mutator.settings.root_code_stops_automatic_merges = root_code_stop;
                    let root_code_changes = &window.mutator.chats[chat].shared.root_code_changes;
                    let root = path == "Makefile";
                    assert_eq!(
                        root_code_changes,
                        &seeddesk_workflow::preview_closure::RootCodeChanges::Known {
                            paths: if root {
                                vec![path.to_owned()]
                            } else {
                                Vec::new()
                            }
                        }
                    );
                    let held = root && root_code_stop;
                    assert_eq!(
                        root_code_changes
                            .automatic_merge_refusal(root_code_stop)
                            .is_some(),
                        held
                    );
                    if auto_mode {
                        window.mutator.dispatch_due_auto_merges();
                    } else {
                        window.mutator.tend_repair_chat(
                            &identity,
                            true,
                            seeddesk_core::clock::behaviour(),
                        );
                    }
                    window.settle_filesystem();
                    if held {
                        while let Some(request) = window.host_request() {
                            assert!(
                                !matches!(request.command, ChatHostWireCommand::Candidate { .. }),
                                "root code waits for the person: {:?}",
                                request.command
                            );
                        }
                        assert!(!window.mutator.chats[chat].chat.auto_merge);
                        assert!(!hunt::chat_is_automatic(
                            &window.mutator.chat_store.shared_state_directory,
                            &identity
                        ));
                        continue;
                    }
                    let request = window
                        .host_request()
                        .expect("the accepted commit merges itself");
                    assert!(
                        matches!(
                            request.command,
                            ChatHostWireCommand::Candidate {
                                action: CandidateAction::MergeUnreviewed,
                                request: CandidateRequest::AutomaticMerge,
                                ..
                            }
                        ),
                        "{:?}",
                        request.command
                    );
                    assert_eq!(window.mutator.chats[chat].chat.auto_merge, auto_mode);
                    if !auto_mode {
                        assert!(hunt::chat_is_automatic(
                            &window.mutator.chat_store.shared_state_directory,
                            &identity
                        ));
                    }
                }
            }
        }
    }

    #[test]
    fn a_busy_repair_host_does_not_spend_its_automatic_merge_attempt() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index, identity) = accepted_automatic_chat("src/notepad.rs", false);
        window
            .mutator
            .tend_repair_chat(&identity, true, seeddesk_core::clock::behaviour());
        window.settle_filesystem();
        let request = window.host_request().expect("the repair asks to merge");
        assert!(window
            .mutator
            .flake_hunt_automation
            .merge_requested
            .contains_key(&identity));
        let mut response = crate::chat_host_error_response(
            Some(request.request_id.clone()),
            &request.host.guardian_epoch,
            1,
            "this chat is busy bringing in the latest project changes",
        );
        response.retryable = true;
        response.mark_not_executed();
        window.answer_host(request, response);
        window.mutator.poll_frontend_host_operations();
        assert!(!window
            .mutator
            .flake_hunt_automation
            .merge_requested
            .contains_key(&identity));
        assert!(window.mutator.notice.is_none());
        assert!(window.mutator.chats[index]
            .shared
            .reported_failure
            .is_none());
        assert!(hunt::chat_is_automatic(
            &window.mutator.chat_store.shared_state_directory,
            &identity
        ));
        assert!(window.mutator.chats[index].candidate_action().is_none());
    }

    #[test]
    fn a_shared_hunt_keeps_its_chat_after_landing_and_merges_the_next_repair() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index, identity) = accepted_automatic_chat("src/notepad.rs", false);
        let shared = window.mutator.chat_store.shared_state_directory.clone();
        let home = hunt::open_home(&shared).unwrap();
        let mut view = window.mutator.flake_hunt_view.clone().unwrap();
        view.claims[0].hunt_id = Some("hunt".into());
        view.claims[0].state = ClaimState::Landed;
        view.claims[0].landed_oid = Some("a".repeat(40));
        seeddesk_atomic_file::write(
            home.join("claims/tests-fixture.json"),
            serde_json::to_vec(&view.claims[0]).unwrap(),
        )
        .unwrap();
        window.mutator.flake_hunt_view = Some(view);
        window.mutator.chats[index].chat.merged = Some("a".repeat(40));
        window
            .mutator
            .automate_flake_hunt(seeddesk_core::clock::behaviour());
        window.settle_filesystem();
        assert!(!window.mutator.chats[index].chat.archived);
        assert!(hunt::chat_is_automatic(&shared, &identity));
        assert!(
            window.host_request().is_none(),
            "a quiet hunt needs no agent or merge"
        );

        hunt::note_forwarded(&shared, "tests-fixture", "hunt#0002").unwrap();
        window.mutator.flake_hunt_view = Some(hunt::read_view(&shared, "session").unwrap());
        window
            .mutator
            .tend_repair_chat(&identity, true, seeddesk_core::clock::behaviour());
        window.settle_filesystem();
        let request = window
            .host_request()
            .expect("the next accepted repair merges despite an old landing");
        assert!(matches!(
            request.command,
            ChatHostWireCommand::Candidate {
                request: CandidateRequest::AutomaticMerge,
                ..
            }
        ));
        let fresh = hunt::read_view(&shared, "session").unwrap();
        assert!(fresh.claims[0].proposed_source.is_some());
        assert!(!window.mutator.chats[index].chat.archived);
    }
    #[test]
    fn automatic_merges_distinguish_app_heads_at_the_same_seeddesk_commit() {
        use crate::frontend::headless::accepted_host_command;
        seeddesk_test_seal::seal_test!();
        let (mut window, chat, _) = accepted_automatic_chat("src/notepad.rs", true);
        window.mutator.chats[chat].shared.workspace_app_heads = vec![
            ("second".to_owned(), "b".repeat(40)),
            ("first".to_owned(), "a".repeat(40)),
        ];
        let revision = window.mutator.chats[chat].shared.workspace_head_oid.clone();
        window.mutator.dispatch_due_auto_merges();
        window.settle_filesystem();
        let request = window.host_request().unwrap();
        let response = accepted_host_command(&request, "merged");
        window.answer_host(request, response);
        window.mutator.poll_frontend_host_operations();
        let shared = &mut window.mutator.chats[chat].shared;
        shared.candidate_action = Some(CandidateAction::Try);
        shared.workspace_app_heads.reverse();
        assert!(
            window.mutator.chats[chat].auto_merge_press(None).is_none(),
            "order alone is unchanged"
        );
        window.mutator.dispatch_due_auto_merges();
        assert!(
            window.host_request().is_none(),
            "the identical workspace is requested once"
        );
        window.mutator.chats[chat].shared.workspace_app_heads[0].1 = "c".repeat(40);
        assert!(window.mutator.chats[chat].auto_merge_press(None).is_some());
        window.mutator.dispatch_due_auto_merges();
        window.settle_filesystem();
        assert!(
            window.host_request().is_some(),
            "a later app commit is requested"
        );
        let shared = &window.mutator.chats[chat].shared;
        assert_eq!(shared.workspace_head_oid, revision);
        let asked = shared.auto_merge_requested.as_ref().unwrap();
        assert_eq!(asked.app_heads, shared.workspace_app_heads);
    }
    #[test]
    fn personal_send_and_selected_send_mark_takeover_but_openings_and_reports_do_not() {
        seeddesk_test_seal::seal_test!();
        for selected in [false, true] {
            let (mut window, index, identity) = accepted_automatic_chat("src/notepad.rs", false);
            window.mutator.chats[index].shared.owner_active = true;
            if selected {
                let other = window.store_chat("0000000000000000000000000000f613");
                window.mutator.chat_selection.chats = vec![
                    identity.clone(),
                    window.mutator.chats[other].identity().to_owned(),
                ];
                window.mutator.broadcast.input =
                    Editor::with_text("the person's selected message".into());
                window.mutator.send_to_selected_chats();
            } else {
                window.mutator.chats[index].chat.input =
                    Editor::with_text("the person's message".into());
                window.mutator.submit_input();
            }
            let pending = window.mutator.chats[index]
                .shared
                .pending_submission
                .as_ref()
                .unwrap();
            assert_eq!(
                pending.personal_takeover.as_deref(),
                Some(identity.as_str())
            );
            assert!(window.mutator.chat_has_manual_hunt_override(&identity));
            window.settle_filesystem();
            window.settle_draft_store();
            window.mutator.dispatch_durable_submissions();
            let request = std::iter::from_fn(|| window.host_request())
                .find(|request| {
                    request.identity == identity
                        && matches!(request.command, ChatHostWireCommand::Submit { .. })
                })
                .unwrap();
            assert_eq!(
                request.personal_takeover.as_deref(),
                Some(identity.as_str())
            );
        }
        let (mut window, index, report, executor) = report_fixture();
        let identity = window.mutator.chats[index].identity().to_owned();
        let (text, opening) = crate::begin_pending_shared_opening(
            vec!["a machine repair opening".into()],
            false,
            &PreparedFleet::default(),
            ChatAgent::chosen(AgentModel::CodexSol),
        )
        .unwrap();
        assert!(window
            .mutator
            .submit_shared_input_with_opening(index, text, Some(opening)));
        assert!(window.mutator.chats[index]
            .shared
            .pending_submission
            .as_ref()
            .unwrap()
            .personal_takeover
            .is_none());
        window
            .mutator
            .forward_flake_report("tests-fixture", &report, &identity);
        while let Some(completion) = executor.execute_next() {
            executor.deliver(completion);
            window.mutator.poll_filesystem();
        }
        let report = std::iter::from_fn(|| window.host_request())
            .find(|request| matches!(request.command, ChatHostWireCommand::Instruction { .. }))
            .unwrap();
        assert!(report.personal_takeover.is_none());
        assert!(!window.mutator.chat_has_manual_hunt_override(&identity));
    }

    #[test]
    fn a_read_started_before_chat_listing_or_creation_cannot_exclude_its_claim() {
        seeddesk_test_seal::seal_test!();
        for created_here in [false, true] {
            let mut window = crate::frontend::headless::HeadlessMutator::open();
            let existing =
                window.store_started_chat("0000000000000000000000000000fa01", "ordinary");
            window.mutator.read_flake_hunt_now();
            assert!(!window.mutator.chat_may_carry_hunt_claims(existing));
            let stale = window.mutator.flake_hunt_view.clone().unwrap();
            let read_serial = window.mutator.begin_hunt_read();
            let identity = "0000000000000000000000000000fa02";
            let index = window.store_started_chat(identity, "repair opening");
            if created_here {
                window.mutator.note_flake_repair_chat_created(identity);
            }
            window.mutator.adopt_flake_hunt_read_at(
                read_serial,
                Ok(stale.clone()),
                seeddesk_core::clock::behaviour(),
            );
            assert!(window.mutator.chat_may_carry_hunt_claims(index));
            window.mutator.select_chat(index);
            window.settle_filesystem();
            window.attach_host(index);
            window.mutator.chats[index].shared.owner_active = true;
            window.mutator.chats[index].chat.input = Editor::with_text("a personal message".into());
            window.mutator.submit_input();
            assert_eq!(
                window.mutator.chats[index]
                    .shared
                    .pending_submission
                    .as_ref()
                    .unwrap()
                    .personal_takeover
                    .as_deref(),
                Some(identity)
            );
            assert!(window.mutator.chat_has_manual_hunt_override(identity));
            let fresh = window.mutator.begin_hunt_read();
            window.mutator.adopt_flake_hunt_read_at(
                fresh,
                Ok(stale),
                seeddesk_core::clock::behaviour(),
            );
            assert!(
                !window.mutator.chat_may_carry_hunt_claims(index),
                "a later-started read retires creation/listing uncertainty"
            );
        }
    }

    #[test]
    fn preparing_identity_marks_personal_input_before_the_settled_chat_field() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index, identity) = accepted_automatic_chat("src/notepad.rs", false);
        let mut preparing = window.mutator.flake_hunt_view.clone().unwrap();
        let claim = &mut preparing.claims[0];
        claim.chat = None;
        claim.preparation = Some(hunt::Preparation {
            identity: identity.clone(),
            chat_number: 1,
            agent: window.mutator.chats[index].chat.agent,
            base_oid: "a".repeat(40),
            base_branch: "fixture".into(),
            created: false,
        });
        window
            .mutator
            .adopt_flake_hunt_read(Ok(preparing.clone()), seeddesk_core::clock::behaviour());
        assert!(window.mutator.chat_may_carry_hunt_claims(index));
        window.mutator.chats[index].shared.owner_active = true;
        window.mutator.chats[index].chat.input = Editor::with_text("mine now".into());
        window.mutator.submit_input();
        assert_eq!(
            window.mutator.chats[index]
                .shared
                .pending_submission
                .as_ref()
                .unwrap()
                .personal_takeover
                .as_deref(),
            Some(identity.as_str())
        );
        window
            .mutator
            .adopt_flake_hunt_read(Ok(preparing), seeddesk_core::clock::behaviour());
        assert!(
            !window.mutator.flake_hunt_view.as_ref().unwrap().claims[0].automatic,
            "the preparation identity receives the manual overlay too"
        );
    }

    #[test]
    fn settling_one_takeover_keeps_the_other_chats_identical_notice() {
        seeddesk_test_seal::seal_test!();
        for first_settles in [true, false] {
            let mut window = crate::frontend::headless::HeadlessMutator::open();
            let first = "0000000000000000000000000000fb01";
            let second = "0000000000000000000000000000fb02";
            let a = window.store_started_chat(first, "same repair");
            let b = window.store_started_chat(second, "same repair");
            assert_eq!(
                window.mutator.chats[a].chat.title(),
                window.mutator.chats[b].chat.title()
            );
            for identity in [first, second] {
                window
                    .mutator
                    .flake_hunt_automation
                    .pending_takeovers
                    .insert(
                        identity.to_owned(),
                        PendingTakeover {
                            reason: None,
                            next: None,
                            notice: None,
                        },
                    );
                window
                    .mutator
                    .finish_flake_takeover(identity, Err(anyhow::anyhow!("same write failure")));
            }
            let notice = window.mutator.notice.clone().unwrap();
            assert!(notice.contains(&window.mutator.chats[a].chat.title()));
            assert_eq!(
                window.mutator.flake_hunt_automation.pending_takeovers[first]
                    .notice
                    .as_deref(),
                Some(notice.as_str())
            );
            let (settled, remaining) = if first_settles {
                (first, second)
            } else {
                (second, first)
            };
            window.mutator.finish_flake_takeover(settled, Ok(()));
            assert_eq!(
                window
                    .mutator
                    .flake_hunt_automation
                    .takeover_notice_chat
                    .as_deref(),
                Some(remaining)
            );
            assert_eq!(window.mutator.notice.as_deref(), Some(notice.as_str()));
            window.mutator.finish_flake_takeover(remaining, Ok(()));
            assert!(window.mutator.notice.is_none());
        }
    }

    #[test]
    fn a_refused_takeover_record_says_once_that_seeddesk_keeps_trying() {
        seeddesk_test_seal::seal_test!();
        let mut window = crate::frontend::headless::HeadlessMutator::open();
        let listed = "0000000000000000000000000000fb11";
        let index = window.store_started_chat(listed, "busy repair");
        let unlisted = "0000000000000000000000000000fb12";
        for identity in [listed, unlisted] {
            window
                .mutator
                .flake_hunt_automation
                .pending_takeovers
                .insert(
                    identity.to_owned(),
                    PendingTakeover {
                        reason: None,
                        next: None,
                        notice: None,
                    },
                );
            window.mutator.finish_flake_takeover(
                identity,
                Err(anyhow::anyhow!(
                    "Mutator is still saving earlier changes. {}",
                    super::super::filesystem::ADMISSION_RETRY_INSTRUCTION
                )),
            );
        }
        let notice = |identity: &str| {
            window.mutator.flake_hunt_automation.pending_takeovers[identity]
                .notice
                .clone()
                .unwrap()
        };
        assert_eq!(
            notice(listed).as_str(),
            format!(
                "The repair chat \"{}\" stays yours. Recording the takeover is pending. SeedDesk keeps trying.\n\nMutator is still saving earlier changes",
                window.mutator.chats[index].chat.title()
            )
        );
        assert_eq!(
            notice(unlisted).as_str(),
            "A repair chat stays yours. Recording the takeover is pending. SeedDesk keeps trying.\n\nMutator is still saving earlier changes"
        );
    }

    #[test]
    fn a_chat_the_person_creates_never_carries_a_hunt_claim() {
        seeddesk_test_seal::seal_test!();
        let (temporary, root) = crate::tests_prelude::test_repository_with_providers();
        let mut window = crate::frontend::headless::HeadlessMutator::open_in(temporary, root);
        window.settle_filesystem();
        window.mutator.flake_hunt_view = None;
        let discovered =
            window.store_started_chat("0000000000000000000000000000fb21", "found here");
        // Before any hunt read, a chat found in the store may still carry one.
        assert!(window.mutator.chat_may_carry_hunt_claims(discovered));
        window
            .mutator
            .start_new_chat(crate::PickerChoice::ALL[0].agent())
            .unwrap();
        let created = window.mutator.active_chat.unwrap();
        let identity = window.mutator.chats[created].identity().to_owned();
        assert!(!window.mutator.chat_may_carry_hunt_claims(created));
        window.mutator.note_person_wrote_to_chat(created);
        assert!(!window.mutator.chat_has_manual_hunt_override(&identity));
        assert!(!window.mutator.has_personal_opening(&identity));
        assert!(window
            .mutator
            .flake_hunt_automation
            .pending_takeovers
            .is_empty());
        // Its durable record arriving lists it again without a claim window.
        window.settle_filesystem();
        let created = window.mutator.chat_index(&identity).unwrap();
        assert!(!window.mutator.chat_may_carry_hunt_claims(created));
    }

    #[test]
    fn ordinary_input_does_not_take_over_unrelated_hunt_claims() {
        seeddesk_test_seal::seal_test!();
        for action in ["send", "answer", "dispatch"] {
            let (mut window, index, identity) = accepted_automatic_chat("src/notepad.rs", false);
            let mut unrelated = window.mutator.flake_hunt_view.clone().unwrap();
            unrelated.claims[0].chat = Some("0000000000000000000000000000f999".into());
            unrelated.claims[0].state = ClaimState::Released;
            window
                .mutator
                .adopt_flake_hunt_read(Ok(unrelated), seeddesk_core::clock::behaviour());
            window.mutator.chats[index].shared.owner_active = true;
            while window.host_request().is_some() {}
            match action {
                "send" => {
                    window.mutator.chats[index].chat.input =
                        Editor::with_text("ordinary message".into());
                    window.mutator.submit_input();
                    assert!(window.mutator.chats[index]
                        .shared
                        .pending_submission
                        .as_ref()
                        .unwrap()
                        .personal_takeover
                        .is_none());
                }
                "answer" => {
                    window.mutator.chats[index].shared.questions =
                        vec![crate::questions::QuestionCard {
                            key: "ordinary-question".into(),
                            connection: "connection".into(),
                            thread: "root".into(),
                            turn: "turn".into(),
                            item: "question".into(),
                            delegated: false,
                            origin: crate::questions::QuestionOrigin::AsyncMessage,
                            state: crate::questions::QuestionState::Pending,
                            reply: None,
                            replied_at_unix_ms: None,
                            routing: Default::default(),
                            wishlist: None,
                            dependency_approval: None,
                            questions: vec![crate::questions::Question {
                                id: "q".into(),
                                header: "Direction".into(),
                                text: "Which direction?".into(),
                                options: Vec::new(),
                            }],
                        }];
                    window
                        .mutator
                        .answer_question_card(
                            &identity,
                            "ordinary-question",
                            Some(vec!["Left".into()]),
                        )
                        .unwrap();
                }
                "dispatch" => {
                    window.mutator.chats[index].chat.input =
                        Editor::with_text("/dispatch inspect".into());
                    window.mutator.submit_input();
                }
                _ => unreachable!(),
            }
            assert!(!window.mutator.chat_has_manual_hunt_override(&identity));
            assert!(!window
                .mutator
                .workers
                .filesystem
                .pending(&format!("flake-hunt-manual:{identity}")));
            window.settle_filesystem();
            window.settle_draft_store();
            window.mutator.dispatch_durable_submissions();
            let request = std::iter::from_fn(|| window.host_request())
                .find(|request| {
                    matches!(
                        (&request.command, action),
                        (ChatHostWireCommand::Submit { .. }, "send")
                            | (ChatHostWireCommand::QuestionReply { .. }, "answer")
                            | (ChatHostWireCommand::Dispatch { .. }, "dispatch")
                    )
                })
                .expect("ordinary input reaches its host");
            assert!(
                request.personal_takeover.is_none(),
                "{action} must remain compatible with ordinary chat hosts"
            );
        }
    }

    #[test]
    fn recovered_personal_opening_survives_an_unrelated_hunt_read_without_takeover() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index, _, _executor) = report_fixture();
        let identity = window.mutator.chats[index].identity().to_owned();
        let other = "0000000000000000000000000000f999".to_owned();
        window.mutator.adopt_flake_hunt_read(
            Ok(HuntView {
                status: hunt::HuntStatus::Stopped,
                state: None,
                reports: Vec::new(),
                claims: vec![hunt::Claim {
                    schema: 1,
                    job: "tests-other".into(),
                    hunt_id: None,
                    proposed_source: None,
                    handled_through: 0,
                    state: ClaimState::Released,
                    chat: Some(other),
                    automatic: false,
                    landed_oid: None,
                    settled_unix_ms: 0,
                    attention: None,
                    attempts: Vec::new(),
                    handled: Vec::new(),
                    preparation: None,
                }],
                supervisor_alive: false,
                chats: BTreeMap::new(),
            }),
            seeddesk_core::clock::behaviour(),
        );
        assert!(!window.mutator.chat_may_carry_hunt_claims(index));
        window.mutator.restored_drafts.insert(
            identity.clone(),
            super::super::state::RestoredChatDraft {
                personal_opening: true,
                provisional: None,
                notice: None,
                input: Editor::with_text("personal opening".into()),
                pictures: Vec::new(),
                pending_submit: None,
            },
        );
        window.mutator.apply_restored_drafts();
        assert!(window.mutator.has_personal_opening(&identity));
        assert!(
            window.mutator.current_draft_checkpoint().unwrap().chats[&identity].personal_opening
        );
        assert!(!window.mutator.chat_has_manual_hunt_override(&identity));
        assert!(!window
            .mutator
            .workers
            .filesystem
            .pending(&format!("flake-hunt-manual:{identity}")));
        window.mutator.chats[index].shared.owner_active = true;
        while window.host_request().is_some() {}
        assert!(window
            .mutator
            .submit_shared_input(index, "personal opening".into()));
        assert!(window.mutator.chats[index]
            .shared
            .pending_submission
            .as_ref()
            .unwrap()
            .personal_takeover
            .is_none());
        window.settle_draft_store();
        window.mutator.dispatch_durable_submissions();
        let request = std::iter::from_fn(|| window.host_request())
            .find(|request| matches!(request.command, ChatHostWireCommand::Submit { .. }))
            .expect("the recovered opening reaches its host");
        assert!(request.personal_takeover.is_none());
    }

    #[test]
    fn a_personal_dispatch_decision_carries_takeover_intent() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index, identity) = accepted_automatic_chat("src/notepad.rs", false);
        window.mutator.chats[index].chat.input = Editor::with_text("/dispatch inspect".into());
        window.mutator.submit_input();
        let request = std::iter::from_fn(|| window.host_request())
            .find(|request| matches!(request.command, ChatHostWireCommand::Dispatch { .. }))
            .unwrap();
        assert_eq!(
            request.personal_takeover.as_deref(),
            Some(identity.as_str())
        );
        assert!(window.mutator.chat_has_manual_hunt_override(&identity));
    }

    #[test]
    fn a_replacement_window_keeps_personal_intent_after_a_prepared_takeover_write_failed() {
        seeddesk_test_seal::seal_test!();
        let (mut window, index, _, executor) = report_fixture();
        let identity = window.mutator.chats[index].identity().to_owned();
        let store = window.mutator.chat_store.clone();
        let home = hunt::open_home(&store.shared_state_directory).unwrap();
        let stale = hunt::read_view(&store.shared_state_directory, "stale-coordinator").unwrap();
        let claims = home.join("claims");
        let saved = home.join("held-claims");
        std::fs::rename(&claims, &saved).unwrap();
        seeddesk_atomic_file::write(&claims, b"prepublication failure").unwrap();
        window.mutator.chats[index].chat.input = Editor::with_text("a personal addition".into());
        window.mutator.note_person_wrote_to_chat(index);
        window
            .mutator
            .prepare_message(index, "a personal addition".into());
        while let Some(completion) = executor.execute_next() {
            executor.deliver(completion);
            window.mutator.poll_filesystem();
        }
        assert!(window.mutator.chats[index].chat.input.text().is_empty());
        assert_eq!(
            window.mutator.chats[index].chat.prepared,
            ["a personal addition"]
        );
        let mut checkpoint = window.mutator.current_draft_checkpoint().unwrap();
        assert!(
            checkpoint.chats[&identity].personal_opening,
            "an empty editor does not retire unsent personal opening intent"
        );
        let current = crate::read_frontend_draft_file(&store, &checkpoint.frontend).unwrap();
        checkpoint.revision = current.revision + 1;
        crate::replace_frontend_draft_file(&store, current.revision, &checkpoint).unwrap();
        let recovered = crate::restore_frontend_drafts(
            &store,
            &checkpoint.frontend,
            &crate::tests_prelude::test_font(),
            video_thumbnail,
        )
        .unwrap();
        window.mutator.flake_hunt_automation = FlakeHuntAutomation::default();
        window.mutator.draft_checkpoint = recovered.checkpoint;
        window.mutator.restored_drafts = recovered.chats;
        window.mutator.apply_restored_drafts();
        window
            .mutator
            .adopt_flake_hunt_read(Ok(stale), seeddesk_core::clock::behaviour());
        assert!(!window
            .mutator
            .flake_hunt_view
            .as_ref()
            .unwrap()
            .chat_is_automatic(&identity));
        std::fs::remove_file(&claims).unwrap();
        std::fs::rename(&saved, &claims).unwrap();
        window.mutator.start_prepared_conversation(index);
        assert_eq!(
            window.mutator.chats[index]
                .shared
                .pending_submission
                .as_ref()
                .unwrap()
                .personal_takeover
                .as_deref(),
            Some(identity.as_str())
        );
    }

    #[test]
    fn personal_takeover_survives_capacity_failure_and_stale_reads() {
        seeddesk_test_seal::seal_test!();
        let (mut window, at, identity) = accepted_automatic_chat("src/notepad.rs", false);
        let stale = window.mutator.flake_hunt_view.clone().unwrap();
        let (filesystem, executor) = crate::frontend::filesystem::Filesystem::manual();
        window.mutator.workers.filesystem = filesystem;
        for n in 0..128 {
            window
                .mutator
                .filesystem(
                    format!("hold:{n}"),
                    crate::frontend::filesystem::ProgressLabel::silent(),
                    || (),
                    |_, _| {},
                )
                .unwrap();
        }
        window.mutator.note_person_wrote_to_chat(at);
        assert!(window
            .mutator
            .flake_hunt_automation
            .pending_takeovers
            .contains_key(&identity));
        assert!(window
            .mutator
            .notice
            .as_deref()
            .unwrap()
            .contains("takeover is pending"));
        window
            .mutator
            .adopt_flake_hunt_read(Ok(stale.clone()), seeddesk_core::clock::behaviour());
        assert!(!window
            .mutator
            .flake_hunt_view
            .as_ref()
            .unwrap()
            .chat_is_automatic(&identity));
        // Capacity is available while the takeover write remains on its retry
        // delay. The veto itself must stop both automatic merge and archive.
        for _ in 0..128 {
            executor.deliver(executor.execute_next().unwrap());
        }
        window.mutator.poll_filesystem();
        window
            .mutator
            .tend_repair_chat(&identity, true, seeddesk_core::clock::behaviour());
        let mut landed = stale.clone();
        landed.claims[0].state = ClaimState::Landed;
        window
            .mutator
            .adopt_flake_hunt_read(Ok(landed), seeddesk_core::clock::behaviour());
        window
            .mutator
            .put_landed_repair_away(&identity, seeddesk_core::clock::behaviour());
        assert!(!window.mutator.chats[at].chat.archived);
        assert!(!window
            .mutator
            .workers
            .filesystem
            .pending(&format!("flake-hunt-merge:{identity}")));
        assert!(executor.execute_next().is_none());
        assert!(!std::iter::from_fn(|| window.host_request())
            .any(|request| matches!(request.command, ChatHostWireCommand::Candidate { .. })));
        window.advance(RETRY_AFTER - Duration::from_millis(1));
        window
            .mutator
            .retry_flake_takeovers(seeddesk_core::clock::behaviour());
        assert!(executor.execute_next().is_none());
        window.advance(Duration::from_millis(1));
        window
            .mutator
            .retry_flake_takeovers(seeddesk_core::clock::behaviour());
        let completion = executor.execute_next().unwrap();
        assert!(executor.execute_next().is_none());
        executor.deliver(completion);
        window.mutator.poll_filesystem();
        assert!(!window
            .mutator
            .flake_hunt_automation
            .pending_takeovers
            .contains_key(&identity));
        assert!(
            window.mutator.notice.is_none(),
            "the settled takeover clears its own pending notice"
        );
        assert!(!hunt::chat_is_automatic(
            &window.mutator.chat_store.shared_state_directory,
            &identity
        ));
        window
            .mutator
            .adopt_flake_hunt_read(Ok(stale), seeddesk_core::clock::behaviour());
        assert!(!window
            .mutator
            .flake_hunt_view
            .as_ref()
            .unwrap()
            .chat_is_automatic(&identity));
    }
    #[test]
    fn an_older_merge_check_cannot_merge_after_personal_takeover() {
        seeddesk_test_seal::seal_test!();
        let (mut window, at, identity) = accepted_automatic_chat("src/notepad.rs", false);
        let (filesystem, executor) = crate::frontend::filesystem::Filesystem::manual();
        window.mutator.workers.filesystem = filesystem;
        window.mutator.merge_repair_chat(
            at,
            CandidateAction::Try,
            CandidateRequest::AutomaticMerge,
        );
        let completion = executor.execute_next().unwrap();
        window.mutator.note_person_wrote_to_chat(at);
        executor.deliver(completion);
        window.mutator.poll_filesystem();
        assert!(!window
            .mutator
            .flake_hunt_automation
            .merge_requested
            .contains_key(&identity));
        assert!(!std::iter::from_fn(|| window.host_request())
            .any(|request| matches!(request.command, ChatHostWireCommand::Candidate { .. })));
    }

    #[test]
    fn merge_repair_chat_ignores_nested_and_replaced_worktree_markers_and_passes_hunt_root() {
        use crate::tests_prelude::*;

        seeddesk_test_seal::seal_test!();
        let guard = WorktreeMarkerGuard::new();

        // Shape 1: chat worktree holds a staged nested repository with markers.
        let (mut window, at, identity) = accepted_automatic_chat("src/notepad.rs", false);
        let worktree = window.mutator.chats[at].shared.worktree.clone();
        guard.plant_staged_nested_repo(&worktree);
        // Record the --root argument widened_budgets hands to scripts/flake_hunt.py.
        let home = hunt::open_home(&window.mutator.chat_store.shared_state_directory).unwrap();
        let recorded_root = home.join("recorded-root.txt");
        let script = home.join("worktree/scripts/flake_hunt.py");
        seeddesk_atomic_file::write(
            &script,
            format!(
                "import pathlib, sys\nroot = sys.argv[sys.argv.index('--root') + 1]\np = pathlib.Path({:?})\nt = p.with_name(p.name + '.new')\nt.write_text(root)\nt.replace(p)\nprint('[]')\n",
                recorded_root.to_str().unwrap()
            ),
        )
        .unwrap();
        let (filesystem, executor) = crate::frontend::filesystem::Filesystem::manual();
        window.mutator.workers.filesystem = filesystem;
        window.mutator.merge_repair_chat(
            at,
            CandidateAction::Try,
            CandidateRequest::AutomaticMerge,
        );
        let completion = executor.execute_next().unwrap();
        executor.deliver(completion);
        window.mutator.poll_filesystem();
        assert!(window
            .mutator
            .flake_hunt_automation
            .merge_requested
            .contains_key(&identity));
        assert!(std::iter::from_fn(|| window.host_request())
            .any(|request| matches!(request.command, ChatHostWireCommand::Candidate { .. })));
        assert_eq!(
            fs::read_to_string(&recorded_root).unwrap().trim(),
            home.join("worktree").to_str().unwrap(),
            "widened_budgets must pass the hunt worktree, never the chat worktree"
        );
        guard.assert_no_marker("merge_repair_chat with staged nested repo");

        // Shape 2: chat worktree .git replaced to point to a test-made rogue repo.
        let (mut window2, at2, identity2) = accepted_automatic_chat("src/notepad.rs", false);
        let worktree2 = window2.mutator.chats[at2].shared.worktree.clone();
        let rogue = guard.make_rogue_repo("rogue-flake-repair");
        guard.replace_pointer(&worktree2, &rogue);
        let (filesystem2, executor2) = crate::frontend::filesystem::Filesystem::manual();
        window2.mutator.workers.filesystem = filesystem2;
        window2.mutator.merge_repair_chat(
            at2,
            CandidateAction::Try,
            CandidateRequest::AutomaticMerge,
        );
        let completion2 = executor2.execute_next().unwrap();
        executor2.deliver(completion2);
        window2.mutator.poll_filesystem();
        assert!(window2
            .mutator
            .flake_hunt_automation
            .merge_requested
            .contains_key(&identity2));
        guard.assert_no_marker("merge_repair_chat with replaced .git");
    }
}
