//! The Release Gate page's window side: reading the checks and their runs
//! while the page is open, starting, looping and stopping a check, keeping a
//! running check's asset repositories current, and preparing a chat about
//! failed runs.

use super::*;
use crate::hardware_evidence;
use crate::release_checks::{self, ReleaseGateView, Run, Standing};
use crate::{ReleaseGateAction, ReleaseGateControl, ReleaseGatePanel};

const READ_INTERVAL: Duration = Duration::from_secs(3);
/// How often a window that knows of a running check brings the check's list of
/// asset repositories in line with the person's configuration, with the page
/// open or not: a loop runs for days on a list written when it started.
const CLONES_INTERVAL: Duration = Duration::from_secs(60);
/// The failure lines an opening quotes of one run.
const OPENING_FAILURES: usize = 12;
/// The failed runs an opening lists; its command lists every one.
const OPENING_RUNS: usize = 20;

#[derive(Default)]
pub(crate) struct ReleaseGateState {
    pub(crate) panel: ReleaseGatePanel,
    pub(crate) view: Option<ReleaseGateView>,
    pub(crate) problem: Option<String>,
    /// A reading that would move the page's controls, until the pointer
    /// leaves them.
    held: seeddesk_ui::StableList<Result<ReleaseGateView, String>>,
    /// The person pressed a control since the last reading began, so the next
    /// one answers them and shows under a resting pointer.
    answer_owed: bool,
    read_answers: bool,
    read: Option<Receiver<Result<ReleaseGateView>>>,
    /// Reads what this computer's hardware showed, for an open page only. One
    /// reading thread runs at a time, so nothing waits for this lock.
    pub(crate) hardware: Arc<Mutex<hardware_evidence::Reader>>,
    next_read: Option<Instant>,
    /// When running checks' asset repositories are next refreshed; `None`
    /// while this window knows of no running check.
    next_clones: Option<Instant>,
    /// The press under way for each check.
    pub(crate) control: BTreeMap<String, ReleaseGateControl>,
    /// The runs a stop was asked of that have not ended yet.
    pub(crate) stopping: BTreeSet<String>,
    /// The chat the open picker prepares: its name and its opening.
    pub(crate) chat: Option<(String, String)>,
}

impl ReleaseGateState {
    /// A check's supervisor outlives the window that started it, so a window
    /// opening where a check ever ran looks once for one still running.
    pub(crate) fn over(shared: &Path) -> Self {
        let ran = shared
            .join(release_checks::HOME_DIRECTORY)
            .join(release_checks::LOOPS_DIRECTORY)
            .is_dir();
        Self {
            next_clones: ran.then(seeddesk_core::clock::behaviour),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(crate) fn looks_for_running_checks(&self) -> bool {
        self.next_clones.is_some()
    }
}

impl Mutator {
    fn release_gate_language(&self) -> &'static str {
        seeddesk_locale::presentation::preferences().language.tag()
    }

    pub(super) fn release_gate_layout(&self) -> Option<crate::ReleaseGateLayout> {
        if !self.release_gate_open {
            return None;
        }
        let state = &self.release_gate;
        Some(self.release_gate_layout_of(
            state.view.as_ref(),
            state.problem.as_deref(),
            &state.stopping,
        ))
    }

    fn release_gate_layout_of(
        &self,
        view: Option<&ReleaseGateView>,
        problem: Option<&str>,
        stopping: &BTreeSet<String>,
    ) -> crate::ReleaseGateLayout {
        crate::release_gate_layout(
            &self.release_gate.panel,
            &crate::ReleaseGateInput {
                view,
                problem,
                control: &self.release_gate.control,
                stopping,
                language: self.release_gate_language(),
            },
            self.sidebar_width,
            self.width,
            self.content_page_height(),
            self.content_top(),
        )
    }

    /// Whether showing `reading` would move, add, remove or rename anything
    /// on the page that answers a press.
    fn release_gate_reading_moves(&self, reading: &Result<ReleaseGateView, String>) -> bool {
        use super::held_lists::release_gate_targets;
        let state = &self.release_gate;
        // Nothing can be aimed at before the first reading.
        if state.view.is_none() {
            return false;
        }
        let Some(shown) = self.release_gate_layout() else {
            return false;
        };
        let next = match reading {
            Ok(view) => self.release_gate_layout_of(
                Some(view),
                None,
                &still_stopping(&state.stopping, view),
            ),
            Err(problem) => {
                self.release_gate_layout_of(state.view.as_ref(), Some(problem), &state.stopping)
            }
        };
        release_gate_targets(&shown) != release_gate_targets(&next)
    }

    /// Follow the pointer and the buttons, and show a reading that waited for
    /// them.
    pub(super) fn settle_held_release_gate(&mut self) {
        let (over, pressed) = self.release_gate_use();
        let held = &mut self.release_gate.held;
        let left = held.pointer(over);
        if pressed {
            held.press(());
        } else {
            held.release();
        }
        if let Some(reading) = left.or_else(|| held.take_ready()) {
            self.show_release_gate_reading(reading);
        }
    }

    fn show_release_gate_reading(&mut self, reading: Result<ReleaseGateView, String>) {
        let state = &mut self.release_gate;
        let changed = match reading {
            Ok(view) => {
                state.stopping = still_stopping(&state.stopping, &view);
                let changed = state.view.as_ref() != Some(&view) || state.problem.is_some();
                state.view = Some(view);
                state.problem = None;
                changed
            }
            Err(problem) => {
                let changed = state.problem.as_deref() != Some(problem.as_str());
                state.problem = Some(problem);
                changed
            }
        };
        if changed && self.release_gate_open {
            self.frames.invalidate();
        }
    }

    /// The page's layout where nothing stands over it at `position`.
    pub(super) fn release_gate_page_at(
        &self,
        position: (f64, f64),
    ) -> Option<crate::ReleaseGateLayout> {
        if !self.release_gate_open
            || self.vm_screen_window.is_some()
            || self.picker.is_some()
            || self.template_dialog.is_some()
            || self.review_pr.is_some()
            || self.card_stands()
            || position.0 < f64::from(self.sidebar_width)
        {
            return None;
        }
        self.release_gate_layout()
    }

    pub(super) fn invalidate_release_gate(&mut self) {
        self.release_gate.next_read = Some(seeddesk_core::clock::behaviour());
    }

    pub(super) fn release_gate_read_is_ready(&self) -> bool {
        self.release_gate
            .read
            .as_ref()
            .is_some_and(Receiver::is_ready)
    }

    pub(super) fn release_gate_deadline(&self) -> Option<Instant> {
        let state = &self.release_gate;
        if state.read.is_some() {
            return None;
        }
        state
            .next_read
            .filter(|_| self.release_gate_open)
            .into_iter()
            .chain(state.next_clones)
            .min()
    }

    fn release_gate_clones_due(&self, now: Instant) -> bool {
        self.release_gate
            .next_clones
            .is_some_and(|next| now >= next)
    }

    pub(super) fn release_gate_poll_needed(&self, now: Instant) -> bool {
        self.release_gate_read_is_ready()
            || (self.release_gate.read.is_none()
                && (self.release_gate_clones_due(now)
                    || (self.release_gate_open
                        && self.release_gate.next_read.is_none_or(|next| now >= next))))
    }

    pub(super) fn poll_release_gate(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        if let Some(receiver) = &self.release_gate.read {
            match receiver.try_recv() {
                Ok(result) => {
                    self.release_gate.read = None;
                    self.adopt_release_gate_read(result, now);
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.release_gate.read = None;
                    self.adopt_release_gate_read(
                        Err(anyhow::anyhow!(
                            "the Release Gate's reader ended without an answer"
                        )),
                        now,
                    );
                }
            }
        }
        let refresh_clones = self.release_gate_clones_due(now);
        let page_due =
            self.release_gate_open && self.release_gate.next_read.is_none_or(|next| now >= next);
        if !refresh_clones && !page_due {
            return;
        }
        self.release_gate.next_read = None;
        self.release_gate.read_answers |= std::mem::take(&mut self.release_gate.answer_owed);
        if refresh_clones {
            self.release_gate.next_clones = Some(now + CLONES_INTERVAL);
        }
        let project = self.project_root.clone();
        let shared = self.chat_store.shared_state_directory.clone();
        let hardware = self
            .release_gate_open
            .then(|| self.release_gate.hardware.clone());
        let (sender, receiver) = mpsc::sync_channel(1);
        let spawned = thread::Builder::new()
            .name("mutator-release-gate-read".to_owned())
            .spawn(move || {
                let view = read_page(&project, &shared, hardware.as_deref());
                if let (true, Ok(view)) = (refresh_clones, &view) {
                    release_checks::refresh_live_asset_repositories(&shared, view);
                }
                let _ = sender.send(view);
            });
        match spawned {
            Ok(_) => self.release_gate.read = Some(receiver),
            Err(error) => self.adopt_release_gate_read(
                Err(anyhow::anyhow!(
                    "the Release Gate's reader could not start: {error}"
                )),
                now,
            ),
        }
    }

    fn adopt_release_gate_read(&mut self, result: Result<ReleaseGateView>, now: Instant) {
        self.release_gate.next_read = Some(now + READ_INTERVAL);
        let reading = result.map_err(|error| format!("{error:#}"));
        if let Ok(view) = &reading {
            let live = view
                .checks
                .iter()
                .any(|standing| standing.active.is_some() || standing.loop_status.is_active());
            let next_clones = self.release_gate.next_clones;
            self.release_gate.next_clones =
                live.then(|| next_clones.unwrap_or(now + CLONES_INTERVAL));
        }
        self.settle_held_release_gate();
        let answers = std::mem::take(&mut self.release_gate.read_answers);
        let (_, pressed) = self.release_gate_use();
        if (answers && !pressed) || !self.release_gate_reading_moves(&reading) {
            self.release_gate.held.discard_pending();
            self.show_release_gate_reading(reading);
        } else if let Some(reading) = self.release_gate.held.offer(reading) {
            self.show_release_gate_reading(reading);
        }
    }

    /// Read the page on this thread and adopt it, in place of the read the
    /// cadence would start: a test then sees exactly one read's outcome.
    #[cfg(test)]
    pub(crate) fn read_release_gate_now(&mut self) {
        self.release_gate.read = None;
        self.release_gate.read_answers |= std::mem::take(&mut self.release_gate.answer_owed);
        let result = read_page(
            &self.project_root,
            &self.chat_store.shared_state_directory,
            Some(&self.release_gate.hardware),
        );
        self.adopt_release_gate_read(result, seeddesk_core::clock::behaviour());
    }

    /// Show `view` as the page's latest reading, with no read following it.
    #[cfg(test)]
    pub(crate) fn show_release_gate_fixture(&mut self, view: ReleaseGateView) {
        let now = seeddesk_core::clock::behaviour();
        self.release_gate.read = None;
        self.adopt_release_gate_read(Ok(view), now);
        self.release_gate.next_read = Some(now + Duration::from_secs(86_400));
    }

    pub(super) fn act_on_release_gate(&mut self, action: ReleaseGateAction) {
        let Some(layout) = self.release_gate_layout() else {
            return;
        };
        match action {
            ReleaseGateAction::Start(index)
            | ReleaseGateAction::Stop(index)
            | ReleaseGateAction::Loop(index)
            | ReleaseGateAction::RunNow(index) => {
                let Some(check) = layout.check(index).map(str::to_owned) else {
                    return;
                };
                let control = match action {
                    ReleaseGateAction::Start(_) => ReleaseGateControl::Start,
                    ReleaseGateAction::Stop(_) => ReleaseGateControl::Stop,
                    ReleaseGateAction::RunNow(_) => ReleaseGateControl::RunNow,
                    _ if layout.switched_on(action) == Some(true) => ReleaseGateControl::LoopOff,
                    _ => ReleaseGateControl::LoopOn,
                };
                self.control_release_gate(check, control);
            }
            ReleaseGateAction::Fewer(index) | ReleaseGateAction::More(index) => {
                let Some(check) = layout.check(index).map(str::to_owned) else {
                    return;
                };
                let panel = &mut self.release_gate.panel;
                let runs = panel.runs_for(&check);
                let runs = if matches!(action, ReleaseGateAction::More(_)) {
                    (runs + 1).min(release_checks::MAX_RUNS)
                } else {
                    runs.saturating_sub(1).max(1)
                };
                panel.runs.insert(check, runs);
                self.frames.invalidate();
            }
            ReleaseGateAction::Runs(index) => {
                let Some(check) = layout.check(index).map(str::to_owned) else {
                    return;
                };
                let panel = &mut self.release_gate.panel;
                panel.open_runs = if panel.open_runs.as_deref() == Some(check.as_str()) {
                    None
                } else {
                    Some(check)
                };
                self.frames.invalidate();
            }
            ReleaseGateAction::AskFailures(index) => {
                let Some(check) = layout.check(index).map(str::to_owned) else {
                    return;
                };
                self.ask_chat_about_release_failures(&check);
            }
            ReleaseGateAction::AskChat(index) => {
                let Some(run) = layout.run(index).cloned() else {
                    return;
                };
                self.ask_chat_about_release_run(&run);
            }
        }
    }

    fn control_release_gate(&mut self, check: String, control: ReleaseGateControl) {
        if self.release_gate.control.contains_key(&check) {
            return;
        }
        let runs = self.release_gate.panel.runs_for(&check);
        let active = self
            .release_gate
            .view
            .as_ref()
            .and_then(|view| view.standing(&check))
            .and_then(|standing| standing.active.as_ref())
            .map(|run| run.run_id.clone());
        // A run being stopped ends its loop too; a press meanwhile would
        // bring back a loop nobody sees running.
        if control != ReleaseGateControl::Stop
            && active
                .as_ref()
                .is_some_and(|run| self.release_gate.stopping.contains(run))
        {
            return;
        }
        let project = self.project_root.clone();
        let shared = self.chat_store.shared_state_directory.clone();
        let target = check.clone();
        let target_name = check.clone();
        self.release_gate.control.insert(check.clone(), control);
        let (progress, failure) = match control {
            ReleaseGateControl::Start => {
                ("progress.Starting the check…", "release_gate.start_failed")
            }
            ReleaseGateControl::Stop => {
                ("progress.Stopping the check…", "release_gate.stop_failed")
            }
            ReleaseGateControl::LoopOn => (
                "progress.Switching the loop on…",
                "release_gate.loop_on_failed",
            ),
            ReleaseGateControl::LoopOff => (
                "progress.Switching the loop off…",
                "release_gate.loop_off_failed",
            ),
            ReleaseGateControl::RunNow => (
                "progress.Starting the next run…",
                "release_gate.run_now_failed",
            ),
        };
        let queued = self.filesystem(
            format!("release-gate:{check}"),
            crate::frontend::filesystem::ProgressLabel::navigation(progress),
            move || match control {
                ReleaseGateControl::Start => {
                    release_checks::start(&project, &shared, &target, runs)
                }
                ReleaseGateControl::Stop => release_checks::cancel(&project, &shared, &target),
                ReleaseGateControl::LoopOn => {
                    release_checks::set_loop(&project, &shared, &target, true)
                }
                ReleaseGateControl::LoopOff => {
                    release_checks::set_loop(&project, &shared, &target, false)
                }
                ReleaseGateControl::RunNow => release_checks::run_now(&project, &shared, &target),
            },
            move |window, result| {
                window.release_gate.control.remove(&target_name);
                if let (ReleaseGateControl::Stop, Ok(()), Some(run)) = (control, &result, active) {
                    window.release_gate.stopping.insert(run);
                }
                // The page may be closed before it reads what this started.
                window
                    .release_gate
                    .next_clones
                    .get_or_insert_with(|| seeddesk_core::clock::behaviour() + CLONES_INTERVAL);
                if let Err(error) = result {
                    window.notice = Some(crate::ui::view::panels_localization::notice(
                        failure,
                        &[],
                        Some(format!("{error:#}")),
                    ));
                }
                window.release_gate.answer_owed = true;
                window.invalidate_release_gate();
                window.frames.invalidate();
            },
        );
        if queued.is_err() {
            self.release_gate.control.remove(&check);
        }
        self.disk_error(queued);
        self.frames.invalidate();
    }

    fn ask_chat_about_release_run(&mut self, run: &Run) {
        let Some(view) = self.release_gate.view.as_ref() else {
            return;
        };
        let language = self.release_gate_language();
        let check = view
            .standing(&run.check)
            .map_or(run.check.clone(), |standing| {
                standing.check.name(language).to_owned()
            });
        let opening = release_gate_chat_opening(&check, run, &view.home, &view.run_directory(run));
        self.offer_release_gate_chat(&check, opening);
    }

    /// Ask about every failed run on canonical's newest commit, or about the
    /// last run where the failure the card shows is an older commit's.
    fn ask_chat_about_release_failures(&mut self, check: &str) {
        let language = self.release_gate_language();
        let Some(view) = self.release_gate.view.as_ref() else {
            return;
        };
        let Some(standing) = view.standing(check) else {
            return;
        };
        if standing.failed_on_head.len() < 2 {
            if let Some(run) = crate::release_gate_shown_failure(standing).cloned() {
                self.ask_chat_about_release_run(&run);
            }
            return;
        }
        let name = standing.check.name(language).to_owned();
        let opening = release_gate_failures_opening(&name, standing, &view.home);
        self.offer_release_gate_chat(&name, opening);
    }

    fn offer_release_gate_chat(&mut self, check: &str, opening: String) {
        let name = crate::ui::view::panels_localization::format(
            "release_gate.chat_name",
            &[("check", check)],
        );
        self.open_picker();
        if self.picker.is_some() {
            self.release_gate.chat = Some((name, opening));
        }
    }

    /// The picker's answer for a chat about a run: start it on `agent` with
    /// the opening prepared, which waits for the person to send it.
    pub(super) fn create_release_gate_chat(
        &mut self,
        name: String,
        opening: String,
        agent: ChatAgent,
        initial_pi_model: Option<crate::ChatHostPiModelWire>,
    ) {
        if self.workers.filesystem.pending("new-chat") {
            return;
        }
        let queued =
            self.create_new_chat(
                agent,
                initial_pi_model,
                move |window, result| match result {
                    Ok(entry) => {
                        if let Some(index) = window.adopt_created_chat(entry, true, false) {
                            window.name_chat_after_app(index, &name);
                            window.chats[index].chat.input = Editor::with_text(opening.clone());
                            window.prepare_message(index, opening);
                        }
                    }
                    Err(error) => {
                        window.notice = Some(crate::ui::view::panels_localization::notice(
                            "release_gate.chat_failed",
                            &[],
                            Some(format!("{error:#}")),
                        ));
                        window.frames.invalidate();
                    }
                },
            );
        if let Err(error) = queued {
            self.notice = Some(crate::ui::view::panels_localization::notice(
                "release_gate.chat_failed",
                &[],
                Some(format!("{error:#}")),
            ));
            self.frames.invalidate();
        }
    }

    pub(super) fn scroll_release_gate(&mut self, blocks: i32) {
        let Some(layout) = self.release_gate_layout() else {
            return;
        };
        let panel = &mut self.release_gate.panel;
        let next = panel
            .scroll
            .min(layout.max_scroll)
            .saturating_add_signed(blocks as isize)
            .min(layout.max_scroll);
        if next != panel.scroll {
            panel.scroll = next;
            self.frames.invalidate();
        }
    }

    pub(super) fn handle_release_gate_key(&mut self, event: KeyEvent) {
        let page = self
            .release_gate_layout()
            .map_or(1, |layout| layout.capacity) as i32;
        match event.keysym {
            Keysym::Up => self.scroll_release_gate(-1),
            Keysym::Down => self.scroll_release_gate(1),
            Keysym::Page_Up => self.scroll_release_gate(-page),
            Keysym::Page_Down => self.scroll_release_gate(page),
            Keysym::Home => self.scroll_release_gate(i32::MIN),
            Keysym::End => self.scroll_release_gate(i32::MAX),
            _ => {}
        }
    }
}

/// The runs a stop was asked of that `view` still shows running.
fn still_stopping(stopping: &BTreeSet<String>, view: &ReleaseGateView) -> BTreeSet<String> {
    view.checks
        .iter()
        .filter_map(|standing| standing.active.as_ref())
        .filter(|run| stopping.contains(&run.run_id))
        .map(|run| run.run_id.clone())
        .collect()
}

/// The checks, and beside them what `hardware` reads of this computer.
fn read_page(
    project: &Path,
    shared: &Path,
    hardware: Option<&Mutex<hardware_evidence::Reader>>,
) -> Result<ReleaseGateView> {
    let mut view = release_checks::read_view(project, shared)?;
    if let Some(hardware) = hardware {
        // A reader that panicked left at worst a file it reads again.
        view.hardware = Some(
            hardware
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .read(project, view.canonical.as_deref()),
        );
    }
    Ok(view)
}

fn shell_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// The command that reads the Release Gate's records at `home` from a chat.
fn release_checks_command(home: &Path, arguments: &str) -> String {
    format!(
        "python3 \"$SEEDDESK_MUTATOR_CANONICAL_SOURCE/scripts/release_checks.py\" --home {} {arguments}",
        shell_quoted(&home.display().to_string()),
    )
}

/// The opening of a chat about every failed run of a check on canonical's
/// newest commit.
pub(crate) fn release_gate_failures_opening(
    check: &str,
    standing: &Standing,
    home: &Path,
) -> String {
    use crate::ui::view::panels_localization as localized;
    let runs = &standing.failed_on_head;
    let commit = runs.first().map_or("", |run| run.commit.as_str());
    let mut opening = localized::format(
        "release_gate.chat_opening_failures",
        &[
            ("check", check),
            ("commit", commit),
            ("passed", &standing.head_counts.passed.to_string()),
            ("failed", &standing.head_counts.failed.to_string()),
        ],
    );
    opening.push_str("\n\n");
    opening.push_str(&release_checks_command(
        home,
        &format!("failures {} --commit {commit}", standing.check.id),
    ));
    opening.push_str("\n\n");
    opening.push_str(localized::text("release_gate.chat_failed_runs"));
    opening.push('\n');
    for run in runs.iter().take(OPENING_RUNS) {
        opening.push_str(&format!(
            "\n- {} · {}\n",
            crate::release_gate_time(run.when_unix_ms()),
            run.run_id
        ));
        let failures = run.all_failures();
        if failures.is_empty() {
            opening.push_str(&format!(
                "  - {}\n",
                localized::text("release_gate.no_failure_line")
            ));
        }
        for line in failures.iter().take(OPENING_FAILURES) {
            opening.push_str(&format!("  - {line}\n"));
        }
        if failures.len() > OPENING_FAILURES {
            opening.push_str("  - …\n");
        }
    }
    let more = runs.len().saturating_sub(OPENING_RUNS);
    if more > 0 {
        opening.push_str(&format!(
            "\n- {}\n",
            localized::plural(
                "release_gate.chat_more_runs",
                u64::try_from(more).unwrap_or(u64::MAX),
                &[("count", &more.to_string())],
            )
        ));
    }
    opening
}

pub(crate) fn release_gate_chat_opening(
    check: &str,
    run: &Run,
    home: &Path,
    directory: &Path,
) -> String {
    let when = crate::release_gate_time(run.when_unix_ms());
    let key = if run.state == release_checks::RunState::Interrupted {
        "release_gate.chat_opening_interrupted"
    } else {
        "release_gate.chat_opening_failed"
    };
    let mut opening = crate::ui::view::panels_localization::format(
        key,
        &[("check", check), ("commit", &run.commit), ("when", &when)],
    );
    opening.push_str("\n\n");
    opening.push_str(&format!(
        "{}\n{}\n",
        release_checks_command(home, &format!("show {}", run.run_id)),
        directory.display()
    ));
    let failures = run
        .attempts
        .iter()
        .flat_map(|attempt| &attempt.steps)
        .flat_map(|step| &step.failures)
        .take(OPENING_FAILURES)
        .collect::<Vec<_>>();
    if !failures.is_empty() || run.detail.is_some() {
        opening.push('\n');
        for line in run.detail.iter().chain(failures) {
            opening.push_str(&format!("- {line}\n"));
        }
    }
    opening
}
