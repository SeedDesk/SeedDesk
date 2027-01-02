//! The Mutator window with no display at all.
//!
//! [`HeadlessMutator`] holds the frontend struct a session runs, built by the
//! same [`Mutator::assemble`] out of the same stores. Only what the window
//! reaches outside this process is different:
//!
//! - the compositor is [`HeadlessDesk`], a stub that answers the Wayland
//!   protocol just far enough for the window to connect, map and draw;
//! - every store lives under a temporary repository the harness owns;
//! - the test stands in for every chat host: whatever the window asks a host
//!   to do waits in [`HeadlessMutator::host_request`], and
//!   [`HeadlessMutator::answer_host`] replies the way the host would;
//! - there is no guardian, no merge-manager daemon and no attention feed, and
//!   every provider executable names a file that does not exist: whatever
//!   the window asks a guardian waits in [`HeadlessMutator::guardian_request`],
//!   and [`HeadlessMutator::answer_guardian`] replies as the guardian would;
//! - time is the harness's mocked clock (`seeddesk_core::clock::harness`), which
//!   the window, and every chat host and guardian of a hosted window, read
//!   alike: it stands still until [`HeadlessMutator::advance`] moves it, wall
//!   time starts at `2026-01-01 12:00:00 UTC`, and every watchdog is switched
//!   off;
//! - the test runs sealed off from the host (the `seeddesk_test_seal`
//!   dev-dependency, which every test that opens a window enters with
//!   `seeddesk_test_seal::seal_test!()`): the window, and every host, sandbox
//!   and provider a hosted window starts, reach nothing of a live desktop session on the same machine —
//!   not its buses, its Task Manager, its broker, its Mutator's state or the
//!   account's provider credentials.
//!
//! [`HeadlessMutator::open_hosted`] replaces the test answering for hosts
//! and the guardian with real ones; `hosted.rs` describes it.
//!
//! Input enters where the toolkit hands it to the window. The keyboard and
//! pointer helpers call the window's own `KeyboardHandler` and
//! `PointerHandler` with the seat, surface and serials the desk gave it, so
//! everything from there inward is the production path; translating raw
//! keycodes through a keymap, in front of it, is not exercised. A file a
//! person drags over the window arrives from the desk
//! ([`HeadlessMutator::drag_over`]), through the window's own data-device
//! handlers.
//!
//! What the window presents can be looked at as well as measured:
//! [`HeadlessMutator::keep_frame`] keeps it as a PNG named after the test
//! when the person running the tests names a directory for pictures;
//! `frames.rs` says where.
//!
//! A test calls the frontend methods it is about, in the order a turn would
//! call them, or runs the whole turn a session's loop runs
//! ([`HeadlessMutator::whole_turn`]), or the partial turn `run_until` and its
//! siblings drive ([`HeadlessMutator::turn`]): a turn's polls less what
//! reads the live host. What the window's workers do while a test looks at
//! it is the test's to say: a whole turn holds every job until the test runs
//! and delivers it by name, a partial turn has every job handed over before
//! it answered where it polls. `lanes.rs` describes how, and lists what still
//! runs by itself.

mod desk;
mod filesystem_watch;
pub(super) mod footage;
mod footage_manager;
mod footage_pool;
pub(crate) mod frames;
pub(crate) mod guardian;
pub(crate) mod hosted;
mod lanes;
pub(crate) mod merge_manager;

pub(crate) use desk::{
    colors_match, DeskDrag, DeskFrame, DeskWidgetInspection, HeadlessDesk, IssuedActivationToken,
    DESK_WINDOW_SIZE, URI_LIST_MIME_TYPE,
};
pub(crate) use hosted::ProviderDoubles;
pub(crate) use lanes::{Lane, Queued};

use super::runtime::{
    AssembledMutator, MutatorFoundation, MutatorFrontend, MutatorStores, OperationEnds,
};
use super::*;
use crate::tests_prelude::{key, test_created_record, test_font, test_host_descriptor};
use smithay_client_toolkit::{
    dispatch2::Dispatch2,
    reexports::calloop::ping::{make_ping, Ping},
    seat::{
        keyboard::KeyboardHandler,
        pointer::{
            AxisScroll, PointerEvent, PointerEventKind, PointerHandler, BTN_LEFT, BTN_RIGHT,
        },
    },
};
use std::os::unix::net::UnixStream;
use tempfile::TempDir;
use wayland_client::protocol::wl_callback;

/// Milliseconds the harness's input clock moves between two presses. Far
/// longer than any double-click interval, so two clicks a test makes in a
/// row are never read as one double click unless it asks for that.
const INPUT_TIME_STEP: u32 = 10_000;

pub(crate) struct HeadlessMutator {
    /// The window itself. Fields are dropped in order, so the window closes
    /// its Wayland objects and its workers before the desk is stopped. Boxed
    /// because one test opens many windows, and each would otherwise take its
    /// whole size of that test's stack several times over.
    pub(crate) mutator: Box<Mutator>,
    event_loop: EventLoop<'static, Mutator>,
    /// The loop a whole turn runs on ([`Self::whole_turn`]): it holds nothing
    /// of the window's, only the wake that ends its first wait.
    turn_loop: EventLoop<'static, Mutator>,
    turn_wake: Ping,
    /// The window's workers, which run when the test says so (`lanes.rs`).
    /// They end here, before the repository they work in is removed.
    lanes: lanes::Lanes,
    pub(super) connection: Connection,
    /// Host requests intercepted for the test; `None` once production lanes serve them (hosted
    /// window or `Self::serve_host_operations`).
    host_requests: Option<HostOperationIntake>,
    host_results: SyncSender<FrontendHostOperationResult>,
    directory_operations: OperationEnds<
        super::directory_open::DirectoryIntake,
        super::directory_open::DirectoryResult,
    >,
    /// Held so admitting a lifecycle operation behaves as it does in an
    /// auxiliary window, whose queue has nobody serving it.
    _guardian_operations: Option<
        OperationEnds<Receiver<FrontendGuardianOperationRequest>, FrontendGuardianOperationResult>,
    >,
    desk: HeadlessDesk,
    input_serial: u32,
    input_time: u32,
    /// The key a test holds down: what it is, the input time its press
    /// carried, and the behaviour instant it was pressed at.
    held: Option<(Keysym, u32, Instant)>,
    /// The guardian half of a hosted window: its hosts die with it, before
    /// the temporary repository they work in is removed.
    hosted: Option<hosted::HostedChats>,
    /// `None` only while a hosted window is being replaced.
    temporary: Option<TempDir>,
    _frontend_thread: super::filesystem::FrontendThread,
    history_reads: super::chat_catalog::HeldHistoryReads,
    /// The guardian's end of the window's guardian capability, when it has
    /// one; nothing is ever asked on it, since the test answers for the
    /// guardian through [`HeadlessMutator::answer_guardian`].
    _guardian_peer: Option<UnixStream>,
}

impl HeadlessMutator {
    pub(crate) fn open() -> Self {
        seeddesk_test_seal::assert_sealed("a headless Mutator window");
        let (temporary, repository) = crate::tests_prelude::test_repository();
        Self::open_in(temporary, repository)
    }

    pub(crate) fn open_in(temporary: TempDir, repository: PathBuf) -> Self {
        Self::open_with(temporary, repository, None)
    }

    #[track_caller]
    pub(crate) fn open_with_providers() -> Self {
        let (temporary, repository) = crate::tests_prelude::test_repository_with_providers();
        Self::open_in(temporary, repository)
    }

    #[track_caller]
    pub(crate) fn open_hosted_with_providers() -> Self {
        let (temporary, repository) = crate::tests_prelude::test_repository_with_providers();
        Self::open_hosted(temporary, repository)
    }

    #[track_caller]
    pub(crate) fn open_live_chat(identity: &str) -> (Self, usize) {
        let mut window = Self::open();
        let index = window.store_chat(identity);
        window.mutator.select_chat(index);
        window.attach_host(index);
        window.focus();
        (window, index)
    }

    pub(crate) fn turn_on_maintainer_mode(&mut self) {
        self.mutator
            .settings_store
            .set_maintainer_mode(true)
            .expect("save Maintainer Mode");
        self.mutator.next_settings_poll = seeddesk_core::clock::behaviour();
        self.mutator.poll_shared_settings();
        self.settle_filesystem();
        assert!(self.mutator.settings.maintainer_mode);
    }

    /// A window over a repository the test prepared, which may ask a guardian
    /// to start its chats' hosts: its start requests wait in
    /// [`HeadlessMutator::guardian_request`] for the test to answer.
    pub(crate) fn open_with_guardian(temporary: TempDir, repository: PathBuf) -> Self {
        Self::open_with_recovery(temporary, repository, None, None)
    }

    #[track_caller]
    pub(crate) fn open_with_guardian_and_providers() -> Self {
        let (temporary, repository) = crate::tests_prelude::test_repository_with_providers();
        Self::open_with_guardian(temporary, repository)
    }

    pub(crate) fn open_with_recovery(
        temporary: TempDir,
        repository: PathBuf,
        identity: Option<String>,
        problem: Option<String>,
    ) -> Self {
        let (window_end, guardian_end) = UnixStream::pair().expect("a guardian channel");
        let reader = std::io::BufReader::new(window_end.try_clone().expect("a guardian reader"));
        let guardian = Arc::new(crate::guardian::GuardianHostClient {
            connection: Mutex::new(crate::guardian::GuardianHostConnection {
                writer: window_end,
                reader,
            }),
            guardian_epoch: "11111111-2222-4333-8444-555555555555".to_owned(),
            recovery_identity: identity,
            recovery_problem: problem,
            guardian_process: None,
        });
        let mut headless = Self::open_with(temporary, repository, Some(guardian));
        headless._guardian_peer = Some(guardian_end);
        headless
    }

    fn open_with(
        temporary: TempDir,
        repository: PathBuf,
        guardian_hosts: Option<Arc<crate::guardian::GuardianHostClient>>,
    ) -> Self {
        let absent = temporary.path().join("no-providers");
        Self::assemble(
            temporary,
            repository,
            guardian_hosts,
            AgentExecutables {
                codex: absent.join("codex"),
                claude: absent.join("claude"),
                gemini: absent.join("agy"),
                pi: absent.join("pi"),
                rediscover: false,
            },
        )
    }

    /// Runs the named provider executables (such as `ProviderDoubles` or missing paths) directly as
    /// for setup; chat hosts remain test-driven.
    pub(crate) fn open_with_executables(
        temporary: TempDir,
        repository: PathBuf,
        executables: AgentExecutables,
    ) -> Self {
        Self::assemble(temporary, repository, None, executables)
    }

    fn assemble(
        temporary: TempDir,
        repository: PathBuf,
        guardian_hosts: Option<Arc<crate::guardian::GuardianHostClient>>,
        executables: AgentExecutables,
    ) -> Self {
        Self::assemble_window(
            Some(temporary),
            repository,
            guardian_hosts,
            executables,
            None,
        )
    }

    /// With `temporary`, the test owns the repo and clock; without it, a guardian-started child
    /// reads the clock from its env. `merge_manager` starts/watches that daemon when `Some`.
    pub(super) fn assemble_window(
        temporary: Option<TempDir>,
        repository: PathBuf,
        guardian_hosts: Option<Arc<crate::guardian::GuardianHostClient>>,
        executables: AgentExecutables,
        merge_manager: Option<&Path>,
    ) -> Self {
        seeddesk_test_seal::assert_sealed("a headless Mutator window");
        match &temporary {
            Some(temporary) => {
                harness_clock(temporary.path());
            }
            None => assert!(
                std::env::var_os(seeddesk_core::clock::HARNESS_CLOCK_VARIABLE).is_some()
                    || !seeddesk_core::clock::behaviour_is_real(),
                "a window that does not own its repository reads the clock of the test that does"
            ),
        }
        let chat_store = ChatStore::open(&repository).expect("open the test chat store");
        let font = test_font();
        // A window started by a guardian keeps its drafts under the
        // guardian's identity, so a replacement window finds them; any other
        // window starts empty under an identity of its own.
        let frontend_draft_identity = guardian_hosts.as_ref().map_or_else(
            || uuid::Uuid::new_v4().hyphenated().to_string(),
            |guardian| guardian.frontend_draft_identity().to_owned(),
        );
        let restored_frontend_drafts = super::state::restore_frontend_drafts_for_window(
            &chat_store,
            &frontend_draft_identity,
            &font,
            guardian_hosts
                .as_ref()
                .is_none_or(|owner| owner.recovery_problem.is_none()),
            video_thumbnail,
        )
        .expect("read this window's draft checkpoint");
        let stores =
            MutatorStores::open(&repository, &chat_store).expect("open the shared test stores");
        let (desk, socket) = HeadlessDesk::start().expect("start the test desk");
        let connection = Connection::from_socket(socket).expect("connect to the test desk");
        let (globals, event_queue) =
            registry_queue_init::<Mutator>(&connection).expect("enumerate the desk's globals");
        let frontend = MutatorFrontend::bind(connection.clone(), globals, event_queue, false, None)
            .expect("bind the window to the test desk");
        // What a session's first connection does before anything else, and
        // what asks the desk to configure the window.
        frontend.window.commit();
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
                guardian_hosts,
                executables,
                project_root: repository.clone(),
                chat_store,
                attention_events: crate::attention_events::AttentionEvents::inert(),
                // A test shows the scheduler statuses it chooses
                // (`SchedulerFeed::show_for_test`).
                scheduler_feed: super::scheduler_feed::SchedulerFeed::inert(),
                font,
                restored_frontend_drafts,
                stores,
                merge_manager: MergeManagerAdapter::start(merge_manager, &repository),
                opening_notice: None,
            },
            frontend,
        )
        .expect("assemble the window");
        // Before the window has asked its workers anything.
        let lanes = lanes::Lanes::of(&mut mutator);
        let turn_loop: EventLoop<'static, Mutator> =
            EventLoop::try_new().expect("a loop for whole turns");
        let (turn_wake, woken) = make_ping().expect("a wake for whole turns");
        turn_loop
            .handle()
            .insert_source(woken, |_, _, _| {})
            .map_err(|error| error.to_string())
            .expect("give the loop of whole turns its wake");
        let mut headless = Self {
            mutator: Box::new(mutator),
            event_loop,
            turn_loop,
            turn_wake,
            lanes,
            connection,
            host_requests: Some(host_operations.requests),
            host_results: host_operations.results,
            directory_operations,
            _guardian_operations: Some(guardian_operations),
            desk,
            input_serial: 0,
            input_time: 0,
            held: None,
            temporary,
            _frontend_thread: super::filesystem::FrontendThread::enter(),
            history_reads: super::chat_catalog::HeldHistoryReads::enter(),
            _guardian_peer: None,
            hosted: None,
        };
        // One round trip carries the seat's capabilities to the window, and
        // a second what the desk told the keyboard and pointer it asked for
        // then, such as the repeat schedule.
        headless.settle();
        headless.settle();
        assert!(
            !headless.mutator.first_configure,
            "the desk configures the window as soon as it is mapped"
        );
        assert!(
            headless.mutator.keyboard.is_some() && headless.mutator.pointer.is_some(),
            "the desk's seat gives the window a keyboard and a pointer"
        );
        headless
    }

    /// History work stays held until the test explicitly delivers its result.
    pub(crate) fn history_read(&self) -> Option<super::chat_catalog::HistoryReadRequest> {
        self.history_reads.try_take()
    }

    /// Drives the window's event loop for one round trip. A bare connection round trip would read
    /// replies behind the loop's back, making dispatch timing-dependent on socket readability.
    pub(crate) fn dispatch_notifications(&mut self) {
        self.event_loop
            .dispatch(Duration::ZERO, &mut self.mutator)
            .expect("dispatch readiness");
    }

    pub(crate) fn settle(&mut self) {
        self.dispatch_wire(true);
    }

    fn dispatch_wire(&mut self, settle_composition: bool) {
        let answered = Arc::new(AtomicBool::new(false));
        self.connection
            .display()
            .sync(&self.mutator.queue_handle, RoundTrip(Arc::clone(&answered)));
        let deadline = crate::tests_prelude::test_deadline(Duration::from_secs(10));
        while !answered.load(Ordering::Acquire) {
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "the test desk never answered a round trip\n{}",
                seeddesk_core::clock::harness::watchdog_report()
            );
            self.event_loop
                .dispatch(Duration::from_millis(50), &mut self.mutator)
                .expect("dispatch the test desk's events");
            // As every pass of a session's event loop ends
            // (`runtime::dispatch_events`).
            self.mutator.drain_pointer_motion();
        }
        if settle_composition {
            self.mutator.settle_international_input();
        }
        let problems = self.desk.problems();
        assert!(
            problems.is_empty(),
            "the test desk could not account for what the window asked of it: {problems:#?}"
        );
    }

    pub(crate) fn inspect_widget(&mut self, position: (f64, f64)) -> DeskWidgetInspection {
        let before = self.desk.widget_inspections().len();
        self.desk.inspect_widget(position);
        self.settle_answers();
        let answers = self.desk.widget_inspections();
        assert_eq!(
            answers.len(),
            before + 1,
            "the Mutator did not answer its widget query"
        );
        answers.last().unwrap().clone()
    }

    pub(crate) fn complete_widget_pick(&mut self, selection: Option<WidgetSelection>) {
        self.settle();
        let pick = self
            .mutator
            .widget_pick
            .as_ref()
            .expect("the window requested a picker")
            .id()
            .protocol_id();
        self.desk.complete_widget_pick(pick, selection);
        self.settle_answers();
    }

    pub(crate) fn issued_activation_tokens(&self) -> Vec<IssuedActivationToken> {
        self.desk.issued_activation_tokens()
    }

    pub(crate) fn drag_over(&mut self, uri_list: &[u8], position: (f64, f64)) {
        self.desk.drag_over(uri_list, position);
        self.settle_answers();
    }

    /// Release the drag over the window: the desk drops it only if the
    /// window accepted it as a copy.
    pub(crate) fn release_drag(&mut self) {
        self.desk.release_drag();
        self.settle_answers();
    }

    /// Runs two round trips: the first delivers desk events whose handlers only queue replies, and
    /// the second flushes those replies to the desk before returning.
    fn settle_answers(&mut self) {
        self.settle();
        self.settle();
    }

    pub(crate) fn drags(&self) -> Vec<DeskDrag> {
        self.desk.drags()
    }

    pub(crate) fn window_requests(&self) -> Vec<&'static str> {
        self.desk.window_requests()
    }

    pub(crate) fn window_title(&mut self) -> String {
        self.settle_answers();
        self.desk.title()
    }

    pub(crate) fn configure_maximized(&mut self, maximized: bool) {
        self.desk
            .configure(self.mutator.width, self.mutator.height, maximized);
        self.settle();
    }

    pub(crate) fn suspend(&mut self, suspended: bool) {
        self.desk.suspend(suspended);
        self.settle();
    }

    pub(crate) fn settle_filesystem(&mut self) {
        self.finish(Lane::Filesystem);
    }

    /// Polls manager storage and drains the filesystem lane; retries after a failed write only
    /// become due once `Self::advance` moves the mocked clock to them.
    pub(crate) fn finish_manager_storage(&mut self) {
        self.mutator.poll_manager_storage();
        self.settle_filesystem();
    }

    pub(crate) fn resize(&mut self, width: u32, height: u32) {
        self.desk.configure(width, height, false);
        self.settle();
        assert_eq!((self.mutator.width, self.mutator.height), (width, height));
    }

    /// Draw the frame the window owes, if it owes one, and let the desk
    /// present it. This is the whole production drawing path, into real
    /// shared memory; only the pixels are never shown.
    pub(crate) fn draw(&mut self) {
        self.settle();
        self.mutator.check_graphics_device();
        if self
            .mutator
            .frames
            .should_draw(!self.mutator.first_configure)
        {
            self.mutator.refresh_hover_marks();
            self.mutator.draw().expect("draw the window");
        }
        self.settle();
    }

    /// Observe the exact payload sent to a message-review window, without
    /// starting a second native window in the headless desk.
    pub(crate) fn observe_message_reviews(
        &mut self,
    ) -> crate::events::mpsc::Receiver<MessageReviewRequest> {
        let (sender, receiver) = crate::events::mpsc::sync_channel(4);
        self.mutator.message_review_observer = Some(sender);
        receiver
    }

    pub(crate) fn window_frame(&self) -> DeskFrame {
        self.desk
            .window_frame()
            .expect("the window has presented a frame")
    }

    /// Draws the pending frame and saves it under `label` if frame capture is enabled
    /// (`frames.rs`). Always calls `draw()` either way so test behavior does not diverge.
    pub(crate) fn keep_frame(&mut self, label: &str) -> Option<PathBuf> {
        self.draw();
        let path = self.window_frame().keep(label)?;
        if let Some((width, height, mask)) = self.mutator.last_presented_trusted_mask.as_ref() {
            frames::keep_trusted_mask(&path, *width, *height, mask);
        } else {
            frames::remove_trusted_mask(&path);
        }
        Some(path)
    }

    pub(crate) fn set_scale(&mut self, scale: f64) {
        self.desk.set_scale(scale);
        self.settle();
    }

    pub(crate) fn offer_selection(&mut self, forms: &[(&str, &[u8])]) {
        self.desk.offer_selection(
            forms
                .iter()
                .map(|(mime, data)| ((*mime).to_owned(), data.to_vec()))
                .collect(),
        );
        self.settle();
    }

    pub(crate) fn selection_reads(&self) -> Vec<String> {
        self.desk.selection_reads()
    }

    pub(crate) fn window_selection(&self) -> Option<Vec<String>> {
        self.desk.window_selection()
    }

    /// Flushes pending selection changes via `settle()`, then reads `mime` from the window's
    /// clipboard pipe while driving the event loop to avoid blocking; returns `None` if unheld.
    pub(crate) fn paste_window_selection(&mut self, mime: &str) -> Option<Vec<u8>> {
        use std::io::Read;

        self.settle();
        let mut pipe = std::fs::File::from(self.desk.paste_window_selection(mime)?);
        // SAFETY: an fcntl on the descriptor `pipe` owns, which only changes
        // whether its reads wait.
        let nonblocking = unsafe {
            let flags = libc::fcntl(pipe.as_raw_fd(), libc::F_GETFL);
            flags >= 0
                && libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) == 0
        };
        assert!(
            nonblocking,
            "make the pasted pipe nonblocking: {}",
            io::Error::last_os_error()
        );
        let deadline = crate::tests_prelude::test_deadline(Duration::from_secs(10));
        let mut pasted = Vec::new();
        let mut chunk = [0_u8; 64 * 1024];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => return Some(pasted),
                Ok(read) => pasted.extend_from_slice(&chunk[..read]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(
                        !seeddesk_test_seal::hang_guard::passed(deadline),
                        "the window never finished writing its selection as {mime}\n{}",
                        seeddesk_core::clock::harness::watchdog_report()
                    );
                    self.event_loop
                        .dispatch(Duration::from_millis(20), &mut self.mutator)
                        .expect("dispatch the test desk's events");
                }
                Err(error) => panic!("read the window's selection as {mime}: {error}"),
            }
        }
    }

    fn next_serial(&mut self) -> u32 {
        self.input_serial = self.input_serial.wrapping_add(1);
        self.input_serial
    }

    fn next_time(&mut self) -> u32 {
        self.input_time = self.input_time.wrapping_add(INPUT_TIME_STEP);
        self.input_time
    }

    pub(crate) fn focus(&mut self) {
        let keyboard = self.keyboard();
        let surface = self.mutator.window.wl_surface().clone();
        let serial = self.next_serial();
        let queue = self.mutator.queue_handle.clone();
        KeyboardHandler::enter(
            &mut *self.mutator,
            &self.connection,
            &queue,
            &keyboard,
            &surface,
            serial,
            &[],
            &[],
        );
        self.settle();
    }

    pub(crate) fn blur(&mut self) {
        let keyboard = self.keyboard();
        let surface = self.mutator.window.wl_surface().clone();
        let serial = self.next_serial();
        let queue = self.mutator.queue_handle.clone();
        KeyboardHandler::leave(
            &mut *self.mutator,
            &self.connection,
            &queue,
            &keyboard,
            &surface,
            serial,
        );
        self.settle();
    }

    pub(crate) fn window_menu_declarations(&mut self) -> Vec<desk::DeskWindowMenu> {
        self.mutator.declare_window_menu();
        self.settle();
        self.desk.window_menu_declarations()
    }

    /// Pick one entry of the menu the desktop draws for this window. The
    /// window declares its entries first, exactly as each UI turn does.
    pub(crate) fn pick_window_menu(&mut self, entry: WindowMenuEntry) {
        self.mutator.declare_window_menu();
        self.settle();
        self.desk.activate_window_menu(entry.tag());
        self.settle();
    }

    pub(crate) fn press_trigger_declarations(&mut self) -> Vec<desk::DeskPressTrigger> {
        self.draw();
        self.desk.press_trigger_declarations()
    }

    /// Draw the frame the window owes, then read, commit by commit, whether
    /// its surface showed a card as the desk applied what it was told.
    pub(crate) fn host_card_commits(&mut self) -> Vec<bool> {
        self.draw();
        self.desk.host_card_commits()
    }

    /// Press the window's press trigger as the desktop reports it: the press
    /// itself reaches no surface, and the window is told through the trigger.
    pub(crate) fn press_trigger(&mut self) {
        self.desk.press_trigger();
        self.settle();
    }

    pub(crate) fn compose(&mut self, update: seeddesk_ui::composition::Update) {
        self.settle();
        self.settle();
        self.desk.compose(update, None);
        self.settle();
        self.settle();
    }
    /// Receive a real protocol batch without the loop's model/ack phase, so
    /// another input in the same dispatch can drain or reject it in order.
    pub(crate) fn queue_composition(&mut self, update: seeddesk_ui::composition::Update) {
        self.settle();
        self.settle();
        self.desk.compose(update, None);
        self.dispatch_wire(false);
    }
    /// Deliver a real done batch, then its returned key before the loop's
    /// settled model/ack phase. This preserves the protocol callback order.
    pub(crate) fn compose_then_key(
        &mut self,
        update: seeddesk_ui::composition::Update,
        keysym: Keysym,
        text: Option<&str>,
    ) {
        self.queue_composition(update);
        self.press_key(keysym, text);
    }
    pub(crate) fn composition_leave(&mut self) {
        self.desk.composition_leave();
        self.settle();
    }
    pub(crate) fn composition_commits(&mut self) -> u64 {
        self.settle_answers();
        self.desk.input_commits()
    }
    /// Every text cursor the window committed to the desk's text input,
    /// oldest first, as `[x, y, width, height]`.
    pub(crate) fn composition_carets(&mut self) -> Vec<[i32; 4]> {
        self.settle_answers();
        self.desk.input_carets()
    }
    pub(crate) fn type_text(&mut self, text: &str) {
        for character in text.chars() {
            self.press_key(Keysym::from_char(character), Some(&character.to_string()));
        }
    }

    pub(crate) fn press_key(&mut self, keysym: Keysym, text: Option<&str>) {
        let keyboard = self.keyboard();
        let queue = self.mutator.queue_handle.clone();
        let time = self.next_time();
        let serial = self.next_serial();
        let mut pressed = key(keysym, text);
        pressed.time = time;
        KeyboardHandler::press_key(
            &mut *self.mutator,
            &self.connection,
            &queue,
            &keyboard,
            serial,
            pressed,
        );
        let mut released = key(keysym, None);
        released.time = time.wrapping_add(1);
        let serial = self.next_serial();
        KeyboardHandler::release_key(
            &mut *self.mutator,
            &self.connection,
            &queue,
            &keyboard,
            serial,
            released,
        );
        self.settle();
    }

    /// Press `keysym` and keep it down, carrying `text` as the toolkit would.
    /// Nothing repeats until behaviour time passes: [`Self::hold_for`].
    pub(crate) fn hold_key(&mut self, keysym: Keysym, text: Option<&str>) {
        assert!(self.held.is_none(), "a key is already held down");
        let keyboard = self.keyboard();
        let queue = self.mutator.queue_handle.clone();
        let time = self.next_time();
        let serial = self.next_serial();
        let mut pressed = key(keysym, text);
        pressed.time = time;
        KeyboardHandler::press_key(
            &mut *self.mutator,
            &self.connection,
            &queue,
            &keyboard,
            serial,
            pressed,
        );
        self.held = Some((keysym, time, seeddesk_core::clock::behaviour()));
        self.settle();
    }

    /// Keep the held key down for `held` more behaviour time, turning the
    /// window's loop every `step` of it as a session's loop turns, so each
    /// repetition falls due on the turn it would.
    pub(crate) fn hold_for(&mut self, held: Duration, step: Duration) {
        assert!(self.held.is_some(), "no key is held down");
        assert!(!step.is_zero(), "a loop that never turns holds nothing");
        let mut passed = Duration::ZERO;
        while passed < held {
            let this_step = step.min(held - passed);
            self.advance(this_step);
            passed += this_step;
            self.mutator.repeat_held_key();
            self.settle();
        }
    }

    /// Let the held key go. The release carries the input time a keyboard
    /// stamps it with: the press's, plus how long it was held.
    pub(crate) fn release_key(&mut self) {
        let (keysym, pressed_at, since) = self.held.take().expect("a key is held down");
        let keyboard = self.keyboard();
        let queue = self.mutator.queue_handle.clone();
        let held_ms = u32::try_from(seeddesk_core::clock::behaviour_since(since).as_millis())
            .expect("a key is held for less than fifty days");
        let mut released = key(keysym, None);
        released.time = pressed_at.wrapping_add(held_ms);
        self.input_time = self.input_time.max(released.time);
        let serial = self.next_serial();
        KeyboardHandler::release_key(
            &mut *self.mutator,
            &self.connection,
            &queue,
            &keyboard,
            serial,
            released,
        );
        self.settle();
    }

    #[track_caller]
    fn pointer_frame(&mut self, events: &[PointerEvent]) {
        let pointer = self
            .mutator
            .pointer
            .clone()
            .expect("the desk's seat gave the window a pointer");
        let queue = self.mutator.queue_handle.clone();
        PointerHandler::pointer_frame(
            &mut *self.mutator,
            &self.connection,
            &queue,
            &pointer,
            events,
        );
    }

    fn pointer_enter_and_motion(
        &mut self,
        surface: &wayland_client::protocol::wl_surface::WlSurface,
        position: (f64, f64),
        time: u32,
    ) -> Vec<PointerEvent> {
        let mut events = Vec::new();
        if self.mutator.pointer_enter_serial.is_none() {
            events.push(PointerEvent {
                surface: surface.clone(),
                position,
                kind: PointerEventKind::Enter {
                    serial: self.next_serial(),
                },
            });
        }
        events.push(PointerEvent {
            surface: surface.clone(),
            position,
            kind: PointerEventKind::Motion { time },
        });
        events
    }

    pub(crate) fn point_at(&mut self, position: (f64, f64)) {
        let surface = self.mutator.window.wl_surface().clone();
        let time = self.next_time();
        let events = self.pointer_enter_and_motion(&surface, position, time);
        self.pointer_frame(&events);
        self.settle();
    }

    /// The pointer goes to another window, as the desktop tells this one.
    pub(crate) fn point_away(&mut self) {
        let surface = self.mutator.window.wl_surface().clone();
        let serial = self.next_serial();
        self.pointer_frame(&[PointerEvent {
            surface,
            position: (0.0, 0.0),
            kind: PointerEventKind::Leave { serial },
        }]);
        self.settle();
    }

    /// Queues all `positions` as separate pointer frames at once and processes them in a single
    /// event-loop pass, simulating a window catching up on buffered socket motion.
    pub(crate) fn move_pointer_through(&mut self, positions: &[(f64, f64)]) {
        let surface = self.mutator.window.wl_surface().clone();
        for &position in positions {
            let time = self.next_time();
            let events = self.pointer_enter_and_motion(&surface, position, time);
            self.pointer_frame(&events);
        }
        self.settle();
    }

    /// Turn the wheel `steps` notches at `position` (positive moves the view
    /// down), one pointer frame a notch, as a physical wheel reports them.
    pub(crate) fn wheel(&mut self, position: (f64, f64), steps: i32) {
        debug_assert!(
            steps.unsigned_abs() <= 1024,
            "HeadlessMutator::wheel emits one pointer frame per notch; request at most 1024 notches"
        );
        let surface = self.mutator.window.wl_surface().clone();
        let time = self.next_time();
        let events = self.pointer_enter_and_motion(&surface, position, time);
        self.pointer_frame(&events);
        let notch = steps.signum();
        for _ in 0..steps.unsigned_abs() {
            let time = self.next_time();
            self.pointer_frame(&[PointerEvent {
                surface: surface.clone(),
                position,
                kind: PointerEventKind::Axis {
                    time,
                    horizontal: AxisScroll::default(),
                    vertical: AxisScroll {
                        absolute: 15.0 * f64::from(notch),
                        discrete: notch,
                        value120: 120 * notch,
                        relative_direction: None,
                        stop: false,
                    },
                    source: Some(wl_pointer::AxisSource::Wheel),
                },
            }]);
        }
        self.settle();
    }

    pub(crate) fn hold_modifiers(&mut self, modifiers: Modifiers) {
        let keyboard = self.keyboard();
        let queue = self.mutator.queue_handle.clone();
        let serial = self.next_serial();
        KeyboardHandler::update_modifiers(
            &mut *self.mutator,
            &self.connection,
            &queue,
            &keyboard,
            serial,
            modifiers,
            smithay_client_toolkit::seat::keyboard::RawModifiers {
                depressed: 0,
                latched: 0,
                locked: 0,
            },
            0,
        );
        self.settle();
    }

    pub(crate) fn shortcut_with(&mut self, keysym: Keysym, modifiers: Modifiers) {
        self.hold_modifiers(modifiers);
        self.press_key(keysym, None);
        self.hold_modifiers(Modifiers::default());
    }

    pub(crate) fn ctrl_shift_key(&mut self, keysym: Keysym, shift: bool) {
        self.shortcut_with(
            keysym,
            Modifiers {
                ctrl: true,
                shift,
                ..Modifiers::default()
            },
        );
    }

    pub(crate) fn ctrl_key(&mut self, keysym: Keysym) {
        self.ctrl_shift_key(keysym, false);
    }

    pub(crate) fn click(&mut self, position: (f64, f64)) {
        let surface = self.mutator.window.wl_surface().clone();
        let time = self.next_time();
        let mut pressed = self.pointer_enter_and_motion(&surface, position, time);
        pressed.push(PointerEvent {
            surface: surface.clone(),
            position,
            kind: PointerEventKind::Press {
                time,
                button: BTN_LEFT,
                serial: self.next_serial(),
            },
        });
        self.pointer_frame(&pressed);
        let release_serial = self.next_serial();
        self.pointer_frame(&[PointerEvent {
            surface,
            position,
            kind: PointerEventKind::Release {
                time: time.wrapping_add(1),
                button: BTN_LEFT,
                serial: release_serial,
            },
        }]);
        self.settle();
    }

    pub(crate) fn secondary_click(&mut self, position: (f64, f64)) {
        let surface = self.mutator.window.wl_surface().clone();
        let time = self.next_time();
        let mut events = self.pointer_enter_and_motion(&surface, position, time);
        events.push(PointerEvent {
            surface: surface.clone(),
            position,
            kind: PointerEventKind::Press {
                time,
                button: BTN_RIGHT,
                serial: self.next_serial(),
            },
        });
        events.push(PointerEvent {
            surface,
            position,
            kind: PointerEventKind::Release {
                time: time.wrapping_add(1),
                button: BTN_RIGHT,
                serial: self.next_serial(),
            },
        });
        self.pointer_frame(&events);
        self.settle();
    }

    pub(crate) fn double_click(&mut self, position: (f64, f64)) {
        self.click(position);
        self.input_time = self.input_time.wrapping_sub(INPUT_TIME_STEP - 100);
        self.click(position);
    }

    pub(crate) fn double_sweep(&mut self, from: (f64, f64), to: (f64, f64)) {
        self.click(from);
        self.input_time = self.input_time.wrapping_sub(INPUT_TIME_STEP - 100);
        self.sweep(from, to);
    }

    pub(crate) fn sweep(&mut self, from: (f64, f64), to: (f64, f64)) {
        self.press_and_hold(from);
        self.carry(from, to);
        self.let_go(to);
    }

    pub(crate) fn press_and_hold(&mut self, position: (f64, f64)) {
        let surface = self.mutator.window.wl_surface().clone();
        let time = self.next_time();
        let mut events = self.pointer_enter_and_motion(&surface, position, time);
        events.push(PointerEvent {
            surface,
            position,
            kind: PointerEventKind::Press {
                time,
                button: BTN_LEFT,
                serial: self.next_serial(),
            },
        });
        self.pointer_frame(&events);
    }

    pub(crate) fn carry(&mut self, from: (f64, f64), to: (f64, f64)) {
        let surface = self.mutator.window.wl_surface().clone();
        // Each frame carries one motion, the way a hand moving across text
        // arrives: the sweep has to follow the pointer rather than jump.
        for step in 1..=4 {
            let fraction = f64::from(step) / 4.0;
            let position = (
                from.0 + (to.0 - from.0) * fraction,
                from.1 + (to.1 - from.1) * fraction,
            );
            let time = self.next_time();
            self.pointer_frame(&[PointerEvent {
                surface: surface.clone(),
                position,
                kind: PointerEventKind::Motion { time },
            }]);
            self.settle();
        }
    }

    pub(crate) fn let_go(&mut self, position: (f64, f64)) {
        let surface = self.mutator.window.wl_surface().clone();
        let time = self.next_time();
        let serial = self.next_serial();
        self.pointer_frame(&[PointerEvent {
            surface,
            position,
            kind: PointerEventKind::Release {
                time,
                button: BTN_LEFT,
                serial,
            },
        }]);
        self.settle();
    }

    pub(crate) fn click_area(&mut self, area: Area) {
        self.click(area_center(area));
    }

    #[track_caller]
    pub(crate) fn chat_index_of(&self, identity: &str) -> usize {
        self.mutator
            .chats
            .iter()
            .position(|entry| entry.identity() == identity)
            .unwrap_or_else(|| panic!("the window lists chat {identity}"))
    }

    pub(crate) fn visible_chat_identities(&self) -> Vec<String> {
        self.mutator
            .visible_chats()
            .into_iter()
            .map(|index| self.mutator.chats[index].identity().to_owned())
            .collect()
    }

    fn chat_row_point(&self, row: usize) -> (f64, f64) {
        (
            f64::from(self.mutator.sidebar_width / 2),
            f64::from(
                crate::chat_list_row_top(
                    row,
                    self.mutator.sidebar_first_visible,
                    self.mutator.settings.maintainer_mode,
                ) + crate::chat_row_height() / 2,
            ),
        )
    }

    #[track_caller]
    pub(crate) fn chat_row_center(&self, index: usize) -> (f64, f64) {
        let row = self
            .mutator
            .visible_chats()
            .iter()
            .position(|&entry| entry == index)
            .expect("the chat is listed in the sidebar");
        self.chat_row_point(row)
    }

    pub(crate) fn copied_text(&self) -> Option<String> {
        self.mutator
            .copy_source
            .as_ref()
            .and_then(|(_, source)| source.text())
            .map(|text| text.to_string())
    }

    #[track_caller]
    pub(crate) fn take_chat_menu_item(&mut self, position: (f64, f64), item: ChatMenuItem) {
        self.secondary_click(position);
        self.settle_filesystem();
        let menu = self
            .mutator
            .chat_menu
            .clone()
            .expect("a secondary press on a chat row opens its menu");
        let area = chat_menu_layout(&menu, self.mutator.width, self.mutator.height)
            .area_of(item)
            .unwrap_or_else(|| panic!("the menu offers {item:?}: {:?}", menu.items));
        self.click_area(area);
        self.settle_filesystem();
    }

    #[track_caller]
    pub(crate) fn snapshot_questions(
        &mut self,
        index: usize,
        cards: Vec<crate::questions::QuestionCard>,
    ) {
        self.mutator
            .request_private_chat_host(
                index,
                ChatHostWireCommand::Snapshot {
                    since_revision: None,
                    after_transcript_ordinal: None,
                    merge_manager_hold: None,
                    question_routing: None,
                    merge_manager_socket: None,
                },
            )
            .unwrap();
        let request = self
            .host_request()
            .expect("frontend asks its host for a snapshot");
        let mut response =
            crate::tests_prelude::test_snapshot_response("Independent work continues".into());
        let revision = self.mutator.chats[index].shared.host_revision + 1;
        response.revision = revision;
        response.request_id = Some(request.request_id.clone());
        response
            .guardian_epoch
            .clone_from(&request.host.guardian_epoch);
        let Some(ChatHostWirePayload::Snapshot { snapshot }) = response.payload.as_mut() else {
            unreachable!()
        };
        snapshot.identity.clone_from(&request.identity);
        snapshot.host_pid = request.host.host_pid;
        snapshot.revision = revision;
        snapshot.questions = cards;
        self.answer_host(request, response);
        self.mutator.poll_frontend_host_operations();
        self.mutator.reconcile_question_panel();
    }

    /// Present question controls past their guard and click `control`.
    #[track_caller]
    pub(crate) fn click_question(&mut self, control: super::questions::QuestionControl) {
        self.present_questions();
        let (_, _, area) = self.mutator.question_geometry(control);
        self.click_area(area);
    }

    fn keyboard(&self) -> wl_keyboard::WlKeyboard {
        self.mutator
            .keyboard
            .clone()
            .expect("the desk's seat gave the window a keyboard")
    }

    /// Closes this window and opens a fresh one over the same repository and stores; the new window
    /// lists no chats until `Self::observe_store` discovers them.
    pub(crate) fn reopen(mut self) -> Self {
        let temporary = self
            .temporary
            .take()
            .expect("a window this test opened over its own repository");
        let repository = self.mutator.project_root.clone();
        drop(self);
        Self::open_in(temporary, repository)
    }

    pub(crate) fn observe_store(&mut self) {
        let deadline = crate::tests_prelude::test_deadline(Duration::from_secs(30));
        loop {
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "the store's chats were never all discovered\n{}",
                seeddesk_core::clock::harness::watchdog_report()
            );
            if self.observe_store_once() {
                return;
            }
        }
    }

    /// Runs one store observation pass on the window's observation thread and waits on the lane for
    /// its result; returns whether traversal reached the end.
    pub(crate) fn observe_store_once(&mut self) -> bool {
        let serial = self.mutator.workers.next_chat_store_observation_serial;
        self.mutator.workers.next_chat_store_observation_serial = serial.wrapping_add(1).max(1);
        let known: BTreeSet<String> = self
            .mutator
            .chats
            .iter()
            .map(|entry| entry.identity().to_owned())
            .collect();
        let queries = (0..self.mutator.chats.len())
            .map(|index| self.mutator.chat_sidecar_query(index))
            .collect();
        crate::spawn_chat_store_observation(
            serial,
            self.mutator.chat_store.clone(),
            queries,
            Vec::new(),
            known.into(),
            true,
            self.mutator.chat_store.take_chat_changes(),
            BTreeSet::new(),
            self.mutator.chat_discovery_cursor.clone(),
            None,
            self.mutator.workers.chat_store_observation_sender.clone(),
        )
        .expect("start an observation of the test store");
        self.mutator.workers.chat_store_observation_pending = Some(serial);
        self.wait_out(Lane::StoreObservation);
        let finished = self
            .kept_observation_finished(serial)
            .expect("the observation of the test store answers");
        while self.deliver_reply(Lane::StoreObservation).is_some() {
            self.mutator.poll_chat_store_observation();
        }
        finished
    }

    /// Delivers any already-in-flight store observation first, then requests and waits for a read
    /// of the chats this window is waiting on.
    pub(crate) fn read_awaited_chats(&mut self) {
        self.mutator.poll_awaited_chats();
        if self.mutator.awaited_chat_reads().is_empty() {
            return;
        }
        if self
            .mutator
            .workers
            .chat_store_observation_pending
            .is_some()
        {
            self.wait_out(Lane::StoreObservation);
            while self.deliver_reply(Lane::StoreObservation).is_some() {
                self.mutator.poll_chat_store_observation();
            }
        }
        self.mutator.request_chat_store_observation();
        assert!(
            self.mutator
                .workers
                .chat_store_observation_pending
                .is_some(),
            "a window waiting for a chat by name asks for a store observation"
        );
        self.wait_out(Lane::StoreObservation);
        while self.deliver_reply(Lane::StoreObservation).is_some() {
            self.mutator.poll_chat_store_observation();
        }
        self.mutator.poll_awaited_chats();
    }

    pub(crate) fn store_chat(&mut self, identity: &str) -> usize {
        self.store_chat_spoken_to(identity, None)
    }

    pub(crate) fn store_mixed_chat(&mut self, identity: &str) -> usize {
        self.store_chat_with(identity, Some(ChatAgent::Mixed), None)
    }

    pub(crate) fn store_started_chat(&mut self, identity: &str, message: &str) -> usize {
        self.store_chat_spoken_to(identity, Some(message))
    }

    fn store_chat_spoken_to(&mut self, identity: &str, message: Option<&str>) -> usize {
        self.store_chat_with(identity, None, message)
    }

    fn store_chat_with(
        &mut self,
        identity: &str,
        agent: Option<ChatAgent>,
        message: Option<&str>,
    ) -> usize {
        let mut created = test_created_record(identity, now_unix_ms());
        if let Some(agent) = agent {
            let TranscriptRecord::Created {
                agent: recorded, ..
            } = &mut created
            else {
                unreachable!("a created record describes the chat's agent")
            };
            *recorded = Some(agent);
        }
        let records = message
            .map(|text| TranscriptRecord::User {
                item: Some("user:opening".to_owned()),
                text: text.to_owned(),
                at_unix_ms: Some(now_unix_ms()),
            })
            .into_iter()
            .collect::<Vec<_>>();
        self.store_recorded_chat(&created, &records)
    }

    pub(crate) fn store_recorded_chat(
        &mut self,
        created: &TranscriptRecord,
        records: &[TranscriptRecord],
    ) -> usize {
        let TranscriptRecord::Created { uuid, .. } = created else {
            panic!("a chat log begins with its identity line");
        };
        let identity = uuid.as_str();
        let store = &self.mutator.chat_store;
        let mut recorder = store
            .create_recorder(created)
            .expect("record the test chat");
        for record in records {
            recorder.record(record).expect("record the test chat's log");
        }
        drop(recorder);
        let loaded = open_chat_log(&store.log_path(identity))
            .expect("read the test chat back")
            .expect("the test chat was recorded");
        let entry = shared_entry_from_log(store, loaded);
        assert!(
            self.mutator.adopt_discovered_chat(identity, entry),
            "the window did not know the test chat yet"
        );
        self.mutator
            .chats
            .iter()
            .position(|entry| entry.identity() == identity)
            .expect("the window lists the chat it adopted")
    }

    pub(crate) fn attach_host(&mut self, index: usize) -> GuardianHostedChatDescriptor {
        let entry = &mut self.mutator.chats[index];
        let descriptor =
            test_host_descriptor(entry.identity(), "headless-host", std::process::id());
        entry.shared.host = Some(descriptor.clone());
        entry.shared.host_revision = 1;
        entry.shared.host_snapshot_answered = true;
        entry.shared.liveness = SharedLiveness::Live {
            status: "ready".to_owned(),
            accepts_handover: true,
            submission_fenced: false,
        };
        descriptor
    }

    pub(crate) fn directory_request(&self) -> Option<super::directory_open::DirectoryRequest> {
        self.directory_operations.requests.take_pending()
    }
    pub(crate) fn answer_directory(
        &mut self,
        request: super::directory_open::DirectoryRequest,
        outcome: Result<()>,
    ) {
        self.directory_operations
            .results
            .try_send(super::directory_open::DirectoryResult { request, outcome })
            .unwrap();
        self.mutator.poll_directory_open();
    }

    pub(crate) fn host_request(&mut self) -> Option<FrontendHostOperationRequest> {
        self.settle();
        self.host_requests
            .as_ref()
            .expect("the test answers this window's hosts")
            .try_recv()
    }

    /// Hands host requests to production lanes against test-stood-up chat sockets, returning
    /// results for the test to forward via `Self::finish_host_operation`.
    pub(crate) fn serve_host_operations(&mut self) -> Receiver<FrontendHostOperationResult> {
        let requests = self
            .host_requests
            .take()
            .expect("the test still answers this window's hosts");
        let (results, received) = mpsc::sync_channel(MAX_FRONTEND_HOST_OPERATIONS);
        spawn_frontend_host_operation_pump(self.mutator.chat_store.clone(), requests, results)
            .expect("serve the window's host operations");
        received
    }

    /// Checks for bytes on `_guardian_peer`; because nothing serves the worker in this mode, any
    /// byte proves the window wrote to the guardian directly around the worker.
    pub(crate) fn guardian_was_asked_directly(&self) -> bool {
        use std::io::Read as _;
        let peer = self
            ._guardian_peer
            .as_ref()
            .expect("a window opened with a guardian");
        peer.set_nonblocking(true)
            .expect("look at the guardian's end without waiting");
        let mut byte = [0_u8; 1];
        let asked = !matches!(
            (&*peer).read(&mut byte),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
        );
        peer.set_nonblocking(false)
            .expect("put the guardian's end back as it was");
        asked
    }

    pub(crate) fn guardian_request(&mut self) -> Option<FrontendGuardianOperationRequest> {
        self._guardian_operations
            .as_ref()
            .expect("the test answers this window's guardian")
            .requests
            .try_recv()
            .ok()
    }

    #[track_caller]
    fn finish_guardian_operation(
        &mut self,
        request: FrontendGuardianOperationRequest,
        restarted: bool,
        stale: bool,
        descriptor: Result<GuardianHostedChatDescriptor>,
    ) {
        self.send_guardian_result(request, restarted, stale, descriptor);
        self.mutator.poll_guardian_operation_results();
    }

    /// Reply to one guardian request the way the guardian does once the host
    /// it started is running, and leave the reply where the window's own next
    /// turn ([`Self::whole_turn`]) finds it, as a session's worker does.
    #[track_caller]
    pub(crate) fn queue_guardian_answer(
        &mut self,
        request: FrontendGuardianOperationRequest,
        descriptor: GuardianHostedChatDescriptor,
    ) {
        self.send_guardian_result(request, false, false, Ok(descriptor));
    }

    #[track_caller]
    fn send_guardian_result(
        &mut self,
        request: FrontendGuardianOperationRequest,
        restarted: bool,
        stale: bool,
        descriptor: Result<GuardianHostedChatDescriptor>,
    ) {
        self._guardian_operations
            .as_ref()
            .expect("the test answers this window's guardian")
            .results
            .try_send(FrontendGuardianOperationResult {
                identity: request.identity,
                operation: request.operation,
                admitted_at: request.admitted_at,
                restarted,
                stale,
                descriptor,
            })
            .expect("the window's guardian results have room");
    }

    #[track_caller]
    pub(crate) fn answer_guardian(
        &mut self,
        request: FrontendGuardianOperationRequest,
        descriptor: GuardianHostedChatDescriptor,
    ) {
        self.finish_guardian_operation(request, false, false, Ok(descriptor));
    }

    /// Reply to one guardian request the way the guardian does when the host
    /// it started exited before it was running, and let the window read it.
    #[track_caller]
    pub(crate) fn refuse_guardian(&mut self, request: FrontendGuardianOperationRequest) {
        self.finish_guardian_operation(
            request,
            false,
            false,
            Err(anyhow::anyhow!(
                "spawn chat host: chat host exited during startup with exit status: 1"
            )),
        );
    }

    /// Simulates guardian recovery finding no host and declining to start one; `stale` indicates
    /// whether the durable owner record had already moved past the queried host.
    #[track_caller]
    pub(crate) fn fail_guardian_recovery(
        &mut self,
        request: FrontendGuardianOperationRequest,
        stale: bool,
    ) {
        let refusal = format!(
            "recover chat host: {}",
            crate::guardian::GUARDIAN_UNOBSERVED_HOST_EXIT
        );
        self.fail_guardian_recovery_with(
            request,
            stale,
            anyhow::Error::new(crate::guardian::GuardianRequestError::refusal(&refusal)).context(
                format!(
                    "locate the retained chat host first: {}",
                    crate::guardian::GUARDIAN_NO_LIVE_HOST
                ),
            ),
        );
    }

    #[track_caller]
    pub(crate) fn fail_guardian_recovery_with(
        &mut self,
        request: FrontendGuardianOperationRequest,
        stale: bool,
        error: anyhow::Error,
    ) {
        self.finish_guardian_operation(request, true, stale, Err(error));
    }

    /// Delivers an empty merge-manager snapshot on the adapter feed so the window reports chat
    /// merge stages for auto-continue without running a manager daemon.
    pub(crate) fn report_idle_merge_manager(&mut self) {
        self.report_merge_manager_holding(Vec::new());
    }

    pub(crate) fn report_merge_manager_holding(
        &mut self,
        proposals: Vec<seeddesk_workflow::merge_manager_protocol::ProposalRecord>,
    ) {
        let mut snapshot = crate::tests_prelude::test_manager_snapshot(
            seeddesk_workflow::merge_manager_protocol::ManagerPhase::Idle,
        );
        snapshot.repository_root = self.mutator.project_root.clone();
        snapshot.proposals = proposals;
        self.mutator
            .merge_manager
            .feed_sender
            .try_send(ManagerFeedMessage::Payload(ManagerResponse::Snapshot {
                snapshot: Box::new(snapshot),
            }))
            .expect("the merge manager feed has room");
        self.mutator.poll_workspaces_and_manager();
        assert!(
            self.mutator.merge_manager_model.snapshot.is_some(),
            "the window did not take the manager's snapshot"
        );
    }

    /// Moves the session's mocked clock, for the window and every host of a
    /// hosted window at once.
    pub(crate) fn advance(&mut self, by: Duration) {
        harness_clock(self.temporary_path()).advance(by);
        self.mutator.poll_window_control_readiness();
    }

    /// Let every chat now waiting for its person wait out
    /// [`crate::ATTENTION_SETTLE`], watched by the window as a session's turns
    /// watch it, so the sign, its walk and subscribers count it.
    pub(crate) fn settle_attention(&mut self) {
        self.mutator.settle_attention();
        self.advance(crate::ATTENTION_SETTLE);
        self.mutator.settle_attention();
    }

    /// The harness's hand on the session clock, for a test that opts a
    /// watchdog into mocked time or its measurements into real time.
    pub(crate) fn clock(&self) -> &'static seeddesk_core::clock::harness::HarnessClock {
        harness_clock(self.temporary_path())
    }

    fn temporary_path(&self) -> &Path {
        self.temporary
            .as_ref()
            .map_or_else(|| Path::new("/tmp"), TempDir::path)
    }

    pub(crate) fn finish_host_operation(&mut self, result: FrontendHostOperationResult) {
        self.host_results
            .try_send(result)
            .expect("room for the host result");
        self.mutator.poll_frontend_host_operations();
    }

    pub(crate) fn execute_host_operation(&mut self, request: FrontendHostOperationRequest) {
        let result =
            super::chat_catalog::execute_frontend_host_operation(&self.mutator.chat_store, request);
        self.finish_host_operation(result);
    }

    pub(crate) fn deliver_window_control(
        &mut self,
        index: usize,
        window_control: Option<seeddesk_core::window_access::WindowSessionStatus>,
        window_badge_answered: Option<u64>,
    ) {
        while self.host_request().is_some() {}
        self.mutator.chats[index].shared.owner_active = true;
        self.mutator.chats[index].shared.pending_host_snapshot = false;
        self.mutator.probe_shared_chat_at(index);
        let request = std::iter::from_fn(|| self.host_request())
            .find(|request| matches!(request.command, ChatHostWireCommand::Snapshot { .. }))
            .expect("the window asks the host how the chat stands");
        let mut response = crate::tests_prelude::test_snapshot_response(String::new());
        response.request_id = Some(request.request_id.clone());
        response.revision = self.mutator.chats[index].shared.host_revision + 1;
        let Some(ChatHostWirePayload::Snapshot { snapshot }) = response.payload.as_mut() else {
            unreachable!()
        };
        snapshot.identity = request.identity.clone();
        snapshot.host_pid = request.host.host_pid;
        snapshot.revision = response.revision;
        snapshot.status = "ready".to_owned();
        snapshot.window_control = window_control;
        snapshot.window_badge_answered = window_badge_answered;
        self.answer_host(request, response);
        self.mutator.poll_frontend_host_operations();
    }

    /// Reply to one host request the way its host would. The window reads
    /// the reply the next time it polls its host operations.
    pub(crate) fn answer_host(
        &mut self,
        request: FrontendHostOperationRequest,
        response: ChatHostWireResponse,
    ) {
        self.host_results
            .try_send(FrontendHostOperationResult {
                identity: request.identity,
                host: request.host,
                window_control_token: request.window_control_token,
                connect_unreachable: false,
                request_id: request.request_id,
                command: request.command,
                response: Ok(response),
            })
            .expect("the window's host-operation results have room");
    }
}

/// The session's mocked clock, kept beside the window's temporary repository
/// by whichever window of this test process opened first.
pub(crate) use seeddesk_mutator_backend::hosted_hooks::harness_clock;

struct RoundTrip(Arc<AtomicBool>);

impl Dispatch2<wl_callback::WlCallback, Mutator> for RoundTrip {
    fn event(
        &self,
        _mutator: &mut Mutator,
        _callback: &wl_callback::WlCallback,
        _event: wl_callback::Event,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Mutator>,
    ) {
        self.0.store(true, Ordering::Release);
    }
}

pub(crate) fn area_center(area: Area) -> (f64, f64) {
    (
        f64::from(area.x) + f64::from(area.width) / 2.0,
        f64::from(area.y) + f64::from(area.height) / 2.0,
    )
}

pub(crate) fn accepted_host_command(
    request: &FrontendHostOperationRequest,
    outcome: &str,
) -> ChatHostWireResponse {
    ChatHostWireResponse {
        version: crate::CHAT_HOST_PROTOCOL_VERSION,
        request_id: Some(request.request_id.clone()),
        guardian_epoch: request.host.guardian_epoch.clone(),
        revision: 1,
        ok: true,
        retryable: false,
        error: None,
        payload: Some(ChatHostWirePayload::Command {
            outcome: outcome.to_owned(),
            accepted: true,
        }),
    }
}

pub(crate) trait Spoken {
    fn speaker(&self) -> Speaker;
}

impl Spoken for ChatMessage {
    fn speaker(&self) -> Speaker {
        self.speaker
    }
}

impl Spoken for (Speaker, String) {
    fn speaker(&self) -> Speaker {
        self.0
    }
}

/// Newest person/agent message, skipping Mutator notices; callers must not use `.last()` because on
/// loaded hosts a broker `passed` notice can land after a scripted reply, while failures stay
/// newest.
pub(crate) fn newest_exchanged<M: Spoken>(messages: &[M]) -> Option<&M> {
    messages
        .iter()
        .rev()
        .find(|message| message.speaker() != Speaker::System)
}

/// Joins a stopped harness thread up to `nominal` (scaled); a plain `join` on a wedged thread would
/// hang the job hiding the real failure, so timeouts leak/name it and preserve existing panics.
pub(super) fn join_within(
    handle: seeddesk_wait::Thread<()>,
    what: &str,
    nominal: Duration,
) -> bool {
    let deadline = crate::tests_prelude::test_deadline(nominal);
    if !handle
        .wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
        .unwrap_or(false)
    {
        let report = format!(
            "{what} did not stop within its budget and was left running\n{}",
            seeddesk_core::clock::harness::watchdog_report()
        );
        if std::thread::panicking() {
            eprintln!("{report}");
            return false;
        }
        panic!("{report}");
    }
    handle.join().is_ok()
}

/// Intercepts draft-store requests so tests can reorder or fake completions (use `lanes.rs` for
/// in-order runs); adds no alternate serializer or successful-write shortcut.
pub(crate) struct ManualDraftWorker {
    pub(crate) requests: Receiver<FrontendDraftOperation>,
    pub(crate) results: SyncSender<FrontendDraftOperationResult>,
}

impl ManualDraftWorker {
    /// Takes the window's draft queues over from its draft lane, refused
    /// while the lane holds a request the window waits for.
    pub(crate) fn install(window: &mut HeadlessMutator) -> Self {
        if window.mutator.workers.draft_operation_receiver.is_ready() {
            window.refuse(
                "the test takes lane mutator-draft-store over while the lane has delivered an \
                 answer the window has not polled; the window polls it first \
                 (`poll_frontend_drafts`)",
            );
        }
        if let Err(words) = window.lanes.take_drafts() {
            window.refuse(&words);
        }
        assert!(!window.mutator.draft_checkpoint_pending);
        let (sender, requests) = mpsc::sync_channel(8);
        let (results, receiver) = mpsc::sync_channel(8);
        window.mutator.workers.draft_operation_sender = sender;
        window.mutator.workers.draft_operation_receiver = receiver;
        Self { requests, results }
    }

    pub(crate) fn execute_next(
        &self,
        window: &HeadlessMutator,
    ) -> Option<FrontendDraftOperationResult> {
        self.requests.try_recv().ok().map(|request| {
            super::state::execute_frontend_draft_operation(
                &window.mutator.chat_store,
                request,
                Duration::ZERO,
            )
        })
    }

    pub(crate) fn deliver(
        &self,
        window: &mut HeadlessMutator,
        result: FrontendDraftOperationResult,
    ) {
        self.results.send(result).unwrap();
        window.mutator.poll_frontend_drafts();
    }

    pub(crate) fn finish_all(&self, window: &mut HeadlessMutator) {
        window.mutator.poll_frontend_drafts();
        while let Some(result) = self.execute_next(window) {
            self.deliver(window, result);
        }
        assert!(!window.mutator.draft_checkpoint_pending);
    }
}

impl HeadlessMutator {
    /// Checkpoints unsent drafts and fences close requests by draining the draft lane until
    /// settled; tests using `ManualDraftWorker` call this after answering its requests.
    pub(crate) fn settle_draft_store(&mut self) {
        loop {
            self.mutator.poll_frontend_drafts();
            let current = self.mutator.frontend_draft_fingerprint();
            if !self.mutator.draft_checkpoint_pending
                && self.mutator.draft_projection_fingerprint.as_ref() == Some(&current)
                && self.mutator.wishlist_saved_revision == self.mutator.wishlist_draft_revision
                && (!self.mutator.workers.filesystem.close_requested || self.mutator.exit)
            {
                return;
            }
            let holds = self
                .queued()
                .iter()
                .any(|queued| queued.lane == Lane::Drafts && queued.unapplied > 0);
            if !holds {
                self.refuse(&format!(
                    "the draft store cannot settle: its lane holds nothing the window waits \
                     for (checkpoint pending: {}, projection current: {}, wishlist saved: {}, \
                     close asked: {}, exit: {})",
                    self.mutator.draft_checkpoint_pending,
                    self.mutator.draft_projection_fingerprint.as_ref() == Some(&current),
                    self.mutator.wishlist_saved_revision == self.mutator.wishlist_draft_revision,
                    self.mutator.workers.filesystem.close_requested,
                    self.mutator.exit
                ));
            }
            self.finish(Lane::Drafts);
        }
    }
}

impl HeadlessMutator {
    /// Reassemble a closed window over its durable record, under a fresh
    /// guardian epoch. The original fixture keeps ownership of its repository.
    pub(crate) fn reopen_recovery(&self) -> Self {
        assert!(self.mutator.exit);
        let (window_end, guardian_end) = UnixStream::pair().unwrap();
        let reader = std::io::BufReader::new(window_end.try_clone().unwrap());
        let guardian = Arc::new(crate::guardian::GuardianHostClient {
            connection: Mutex::new(crate::guardian::GuardianHostConnection {
                writer: window_end,
                reader,
            }),
            guardian_epoch: uuid::Uuid::new_v4().hyphenated().to_string(),
            recovery_identity: Some(self.mutator.draft_checkpoint.frontend.clone()),
            recovery_problem: None,
            guardian_process: None,
        });
        let mut reopened = Self::assemble_window(
            None,
            self.mutator.project_root.clone(),
            Some(guardian),
            self.mutator.executables.clone(),
            None,
        );
        reopened._guardian_peer = Some(guardian_end);
        reopened
    }
}

pub(crate) struct RestoreAppearance(seeddesk_ui::appearance::Snapshot);

impl RestoreAppearance {
    pub(crate) fn capture() -> Self {
        Self(seeddesk_ui::appearance::current())
    }

    pub(crate) fn with_text_size(size: seeddesk_ui::appearance::TextSize) -> Self {
        let guard = Self::capture();
        let mut snapshot = guard.0.clone();
        snapshot.preferences.text_size = size;
        seeddesk_ui::appearance::adopt(snapshot);
        guard
    }

    pub(crate) fn with_default() -> Self {
        let guard = Self::capture();
        seeddesk_ui::appearance::adopt(seeddesk_ui::appearance::Snapshot::default());
        guard
    }
}

impl Drop for RestoreAppearance {
    fn drop(&mut self) {
        seeddesk_ui::appearance::adopt(self.0.clone());
    }
}
