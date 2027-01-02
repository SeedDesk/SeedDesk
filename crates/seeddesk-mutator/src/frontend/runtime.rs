use super::*;
use seeddesk_core::performance::stall_watch;
use smithay_client_toolkit::reexports::protocols::wp::presentation_time::client::wp_presentation::WpPresentation;
use wayland_client::{globals::GlobalList, EventQueue};

#[cfg(feature = "fault-injection")]
pub(crate) static MUTATOR_FRONTEND_FAULT_REQUESTED: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "fault-injection")]
extern "C" fn request_mutator_frontend_fault(_signal: libc::c_int) {
    MUTATOR_FRONTEND_FAULT_REQUESTED.store(true, Ordering::Release);
    crate::events::children::wake_from_signal();
}

#[cfg(feature = "fault-injection")]
pub(crate) fn install_mutator_fault_handler() -> Result<()> {
    let previous = unsafe {
        libc::signal(
            libc::SIGUSR1,
            request_mutator_frontend_fault as *const () as libc::sighandler_t,
        )
    };
    if previous == libc::SIG_ERR {
        return Err(io::Error::last_os_error()).context("install Mutator frontend fault signal");
    }
    let previous = unsafe {
        libc::signal(
            libc::SIGUSR2,
            toggle_mutator_slow_observation as *const () as libc::sighandler_t,
        )
    };
    if previous == libc::SIG_ERR {
        return Err(io::Error::last_os_error())
            .context("install Mutator slow-observation fault signal");
    }
    Ok(())
}

/// Everything tied to one Wayland connection; chat store, worktrees, agents, and merge-manager
/// client deliberately live outside so replacing this bundle never drops ongoing work.
pub(crate) struct MutatorFrontend {
    pub(super) event_loop: EventLoop<'static, Mutator>,
    pub(super) registry_state: RegistryState,
    pub(super) seat_state: SeatState,
    pub(super) text_input: seeddesk_protocol_clients::text_input::TextInput,
    pub(super) output_state: OutputState,
    pub(super) stall_monitor: FrameMonitor,
    pub(super) shm: Shm,
    pub(super) gpu: Option<crate::gpu::Renderer>,
    pub(super) window: Window,
    pub(super) window_menu: WindowMenu,
    pub(super) point_trigger: Option<PressTrigger>,
    pub(super) host_card: Option<HostCard>,
    pub(super) widget_inspector_manager: WidgetInspectorManager,
    pub(super) widget_inspector: WidgetInspector,
    pub(super) application_performance: Option<ApplicationPerformanceRecorder>,
    pub(super) presentation: Option<WpPresentation>,
    pub(super) pool: SlotPool,
    pub(super) viewport: WpViewport,
    pub(super) fractional_scale: WpFractionalScaleV1,
    pub(super) queue_handle: QueueHandle<Mutator>,
    pub(super) data_device_manager: DataDeviceManagerState,
    pub(super) cursor_shape_manager: CursorShapeManager,
    /// The desktop's activation global, when it offers one: the first
    /// frontend and every separate window redeem their proof through it, and
    /// the chat window asks it for the proofs its separate windows redeem.
    pub(super) activation: Option<ActivationState>,
    /// Holds the guardian's one-use launch proof (or press-issued proof for separate windows) so
    /// setup can retry without putting the proof back into the process environment.
    pub(super) launch_activation_token: Option<String>,
}

impl MutatorFrontend {
    pub(super) fn connect(
        vm_screen_window: bool,
        launch_activation_token: Option<&str>,
    ) -> Result<Self> {
        let connection =
            Connection::connect_to_env().context("connect Mutator to SeedDesk Wayland")?;
        // Duplicate close-on-exec fd lets the 250 ms watchdog cancel a frozen registry_queue_init
        // round trip if the peer goes silent. Must stay close-on-exec because spawning the
        // persistent merge manager during setup would otherwise inherit the display socket and keep
        // a dead frontend's window alive after a crash.
        let watchdog_fd = duplicate_close_on_exec(connection.as_fd().as_raw_fd())
            .context("duplicate Wayland setup socket")?;
        let setup_finished =
            Arc::new(seeddesk_wait::Flag::new().context("prepare the Wayland setup watchdog")?);
        let watchdog_finished = setup_finished.clone();
        let watched = WAYLAND_SETUP.within(WAYLAND_CONNECT_ATTEMPT_TIMEOUT);
        thread::Builder::new()
            .name("mutator-wayland-connect-watchdog".to_owned())
            .spawn(move || {
                let finished = seeddesk_wait::ready(
                    &*watchdog_finished,
                    seeddesk_wait::Interest::Readable,
                    &watched,
                )
                .unwrap_or(false);
                if !finished {
                    unsafe {
                        libc::shutdown(watchdog_fd.as_raw_fd(), libc::SHUT_RDWR);
                    }
                }
            })
            .context("start Wayland setup watchdog")?;
        let initialized = registry_queue_init(&connection);
        setup_finished.raise();
        let (globals, event_queue) = initialized.context("enumerate SeedDesk Wayland globals")?;
        let mut frontend = Self::bind(
            connection.clone(),
            globals,
            event_queue,
            vm_screen_window,
            launch_activation_token,
        )?;
        frontend.gpu = match crate::gpu::new_renderer(&connection, frontend.window.wl_surface()) {
            Ok(renderer) => Some(renderer),
            Err(error) => {
                eprintln!("mutator_renderer backend=software reason={error:#}");
                None
            }
        };
        Ok(frontend)
    }

    /// Bind already-enumerated globals over connection and create the window; split out because
    /// tests enumerate globals on a private desk without the session socket's silent-peer watchdog.
    pub(super) fn bind(
        connection: Connection,
        globals: GlobalList,
        event_queue: EventQueue<Mutator>,
        vm_screen_window: bool,
        launch_activation_token: Option<&str>,
    ) -> Result<Self> {
        let queue_handle = event_queue.handle();
        let event_loop: EventLoop<Mutator> =
            EventLoop::try_new().context("create Mutator event loop")?;
        event_loop
            .handle()
            .insert_source(
                super::operation_performance::ObservedSource(WaylandSource::new(
                    connection,
                    event_queue,
                )),
                |_, queue, data| queue.dispatch_pending(data),
            )
            .map_err(|error| {
                anyhow::anyhow!("connect Wayland source to Mutator event loop: {error}")
            })?;

        let compositor = CompositorState::bind(&globals, &queue_handle)
            .context("SeedDesk does not advertise wl_compositor")?;
        let xdg_shell = XdgShell::bind(&globals, &queue_handle)
            .context("SeedDesk does not advertise xdg-shell")?;
        let shm = Shm::bind(&globals, &queue_handle)
            .context("SeedDesk does not advertise the mandatory wl_shm interface")?;
        let data_device_manager = DataDeviceManagerState::bind(&globals, &queue_handle)
            .context("SeedDesk does not advertise wl_data_device_manager")?;
        let activation = ActivationState::bind(&globals, &queue_handle).ok();
        // Every cursor this window asks for is asked for by name through this
        // one global. SeedDesk offers it and draws each name itself, so a
        // window that could not bind it could not say that its divider moves.
        let cursor_shape_manager = CursorShapeManager::bind(&globals, &queue_handle)
            .context("SeedDesk does not advertise wp_cursor_shape_manager_v1")?;
        let surface = compositor.create_surface(&queue_handle);
        let viewporter = globals
            .bind::<WpViewporter, _, _>(&queue_handle, 1..=1, ())
            .context("SeedDesk does not advertise wp_viewporter")?;
        let viewport = viewporter.get_viewport(&surface, &queue_handle, ());
        let fractional_scale_manager = globals
            .bind::<WpFractionalScaleManagerV1, _, _>(&queue_handle, 1..=1, ())
            .context("SeedDesk does not advertise wp_fractional_scale_manager_v1")?;
        let fractional_scale =
            fractional_scale_manager.get_fractional_scale(&surface, &queue_handle, ());
        let window_menu_manager = globals
            .bind::<WindowMenuManager, _, _>(&queue_handle, 1..=1, ())
            .context("SeedDesk does not advertise seeddesk_window_menu_manager_v1")?;
        let window_menu = window_menu_manager.get_window_menu(&surface, &queue_handle, ());
        // Press triggers were added after the Mutator itself. Against a
        // standing older broker, Point at… keeps its ordinary click and the
        // window still starts.
        let point_trigger = globals
            .bind::<PressTriggerManager, _, _>(&queue_handle, 1..=1, ())
            .ok()
            .map(|manager| {
                let trigger = manager.get_press_trigger(&surface, &queue_handle, ());
                manager.destroy();
                trigger
            });
        // Card markers were added after the Mutator itself; a standing older
        // broker offers none, and the window works unchanged.
        let host_card = globals
            .bind::<HostCardManager, _, _>(&queue_handle, 1..=1, ())
            .ok()
            .map(|manager| {
                let card = manager.get_host_card(&surface, &queue_handle, ());
                manager.destroy();
                card
            });
        let widget_inspector_manager = globals
            .bind::<WidgetInspectorManager, _, _>(&queue_handle, 1..=4, ())
            .context("SeedDesk does not advertise seeddesk_widget_inspector_manager_v1")?;
        let widget_inspector =
            widget_inspector_manager.inspect_surface(&surface, &queue_handle, ());
        // This diagnostic extension was added after the Mutator itself. Keep
        // the client compatible with a standing older broker; samples begin
        // automatically after SeedDesk is restarted into a supporting build.
        let application_performance = globals
            .bind::<ApplicationPerformanceManager, _, _>(
                &queue_handle,
                1..=APPLICATION_PERFORMANCE_PROTOCOL_VERSION,
                (),
            )
            .ok()
            .map(|manager| {
                let recorder = manager.get_recorder(&queue_handle, ());
                manager.destroy();
                recorder
            });
        let window = xdg_shell.create_window(surface, WindowDecorations::None, &queue_handle);
        let presentation = globals
            .bind::<WpPresentation, _, _>(&queue_handle, 1..=1, ())
            .ok();
        window.set_title(if vm_screen_window {
            "VM viewer · Mutator"
        } else {
            "Mutator"
        });
        window.set_app_id(MUTATOR_CLIENT_APP_ID);
        window.set_min_size(Some(MINIMUM_WINDOW));

        let pool_size = usize::try_from(INITIAL_WIDTH * INITIAL_HEIGHT * 4)
            .context("initial Mutator pool size overflowed usize")?;
        let pool = SlotPool::new(pool_size, &shm).context("create Mutator shared-memory pool")?;
        Ok(Self {
            event_loop,
            registry_state: RegistryState::new(&globals),
            seat_state: SeatState::new(&globals, &queue_handle),
            text_input: seeddesk_protocol_clients::text_input::TextInput::bind(
                &globals,
                &queue_handle,
            ),
            output_state: OutputState::new(&globals, &queue_handle),
            stall_monitor: FrameMonitor::new(),
            shm,
            gpu: None,
            window,
            window_menu,
            point_trigger,
            host_card,
            widget_inspector_manager,
            widget_inspector,
            application_performance,
            presentation,
            pool,
            viewport,
            fractional_scale,
            queue_handle,
            data_device_manager,
            cursor_shape_manager,
            activation,
            launch_activation_token: launch_activation_token.map(str::to_owned),
        })
    }
}

pub(crate) fn duplicate_close_on_exec(descriptor: RawFd) -> io::Result<OwnedFd> {
    let duplicate = unsafe { libc::fcntl(descriptor, libc::F_DUPFD_CLOEXEC, 0) };
    if duplicate < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(duplicate) })
    }
}

pub(crate) const WAYLAND_CONNECT_ATTEMPT_TIMEOUT: Duration = Duration::from_millis(250);

/// Retry initial compositor attachment as patiently as later reconnects: even before any agent
/// runs, exiting here would turn a transient desktop restart into an apparent crash.
pub(crate) fn connect_initial_mutator_frontend(
    vm_screen_window: bool,
    launch_activation_token: Option<String>,
) -> MutatorFrontend {
    let mut attempts = 0_u64;
    loop {
        attempts = attempts.saturating_add(1);
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            MutatorFrontend::connect(vm_screen_window, launch_activation_token.as_deref())
        })) {
            Ok(Ok(mut frontend)) => {
                frontend.window.commit();
                if let (Some(activation), Some(token)) = (
                    frontend.activation.as_ref(),
                    frontend.launch_activation_token.take(),
                ) {
                    activation.activate::<()>(frontend.window.wl_surface(), token);
                }
                if attempts > 1 {
                    let _ = diagnostic_line(format!(
                        "mutator_initial_wayland_connected attempts={attempts}\n"
                    ));
                }
                return frontend;
            }
            Ok(Err(error)) => {
                if attempts == 1 || attempts.is_multiple_of(20) {
                    let _ = diagnostic_line(format!(
                        "mutator_initial_wayland_waiting attempts={attempts} reason={}\n",
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                }
            }
            Err(payload) => {
                if attempts == 1 || attempts.is_multiple_of(20) {
                    let _ = diagnostic_line(format!(
                        "mutator_initial_wayland_panicked attempts={attempts} reason={}\n",
                        serde_json::to_string(mutator_panic_detail(payload.as_ref()))
                            .unwrap_or_default()
                    ));
                }
            }
        }
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt a compositor not yet accepting this client announces nothing
        // to a process outside it; the next attempt asks again
        thread::sleep(WAYLAND_CONNECT_ATTEMPT_TIMEOUT);
    }
}

/// The compositor answering a new client's first round trip.
const WAYLAND_SETUP: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.wayland_setup");

/// Run one pass over event sources and resolve hover only for the newest delivered pointer motion,
/// so a pointer backlog costs one hit test before paint rather than one per frame.
fn dispatch_events(
    event_loop: &mut EventLoop<'static, Mutator>,
    timeout: impl Into<Option<Duration>>,
    mutator: &mut Mutator,
) -> smithay_client_toolkit::reexports::calloop::Result<()> {
    let result = super::operation_performance::dispatch(event_loop, timeout, mutator);
    mutator.drain_pointer_motion();
    result
}

pub(crate) enum MutatorTurn {
    Continue,
    Reconnect { phase: &'static str, reason: String },
}

#[cfg(test)]
pub(crate) fn mutator_ui_turn(
    event_loop: &mut EventLoop<'static, Mutator>,
    mutator: &mut Mutator,
) -> MutatorTurn {
    observed_ui_turn(event_loop, mutator, None)
}

fn observed_ui_turn(
    event_loop: &mut EventLoop<'static, Mutator>,
    mutator: &mut Mutator,
    draw_watch: Option<&stall_watch::Watch>,
) -> MutatorTurn {
    let selection_context = mutator.selection_context();
    mutator.selection_performance.turn(
        super::selection_performance::monotonic_us(),
        selection_context.as_ref(),
    );
    #[cfg(feature = "fault-injection")]
    if MUTATOR_FRONTEND_FAULT_REQUESTED.swap(false, Ordering::AcqRel) {
        return MutatorTurn::Reconnect {
            phase: "fault-injection",
            reason: "SIGUSR1 requested replacement of the Wayland frontend".to_owned(),
        };
    }
    if mutator.vm_screen_window.is_none() {
        let _operation = mutator.operation_span(Operation::WindowMenu);
        mutator.declare_window_menu();
    }
    if let Err(error) = dispatch_events(event_loop, mutator.next_dispatch_timeout(), mutator) {
        return MutatorTurn::Reconnect {
            phase: "dispatch",
            reason: error.to_string(),
        };
    }
    mutator.poll_filesystem();
    mutator.poll_directory_open();
    mutator.poll_review_pr();
    if mutator.workers.filesystem.close_requested {
        // Closing waits for the durable checkpoint and its final directory
        // fence. Their replies must still be consumed while ordinary chat
        // and panel work is paused below.
        let _operation = mutator.operation_span(Operation::DraftPoll);
        mutator.poll_file_drops();
        mutator.poll_frontend_drafts();
    }
    if mutator.exit {
        return MutatorTurn::Continue;
    }
    if !mutator.workers.filesystem.close_requested {
        mutator.repeat_held_key();
        mutator.scroll_held_chat_stack();
        mutator.serve_screen_reader();
    }
    if !mutator.workers.filesystem.close_requested && mutator.vm_screen_window.is_none() {
        // Agent output can be continuously ready. Give server events a
        // second, non-blocking service point before any store scan or Git
        // inspection, rather than waiting for the next nominal frame.
        if let Err(error) = dispatch_events(event_loop, Duration::ZERO, mutator) {
            return MutatorTurn::Reconnect {
                phase: "post-agent-dispatch",
                reason: error.to_string(),
            };
        }
        let was_dirty = mutator.frames.is_dirty();
        let selection_poll_started = super::selection_performance::monotonic_us();
        let selection_context = mutator.selection_context();
        if mutator
            .readiness
            .waits_next
            .is_some_and(|deadline| seeddesk_core::clock::behaviour() >= deadline)
        {
            mutator.models_changed();
        }
        mutator.run_host_poll();
        mutator.run_shared_chat_poll();

        {
            let _operation = mutator.operation_span(Operation::DialogReconcile);
            if mutator.readiness.dialogs {
                mutator.reconcile_template_dialog();
            }
        }
        {
            let _operation = mutator.operation_span(Operation::DialogReconcile);
            if mutator.readiness.dialogs {
                mutator.reconcile_window_question();
            }
        }
        {
            let _operation = mutator.operation_span(Operation::ClipboardDropPoll);
            mutator.poll_pastes();
        }
        {
            let _operation = mutator.operation_span(Operation::DialogReconcile);
            mutator.advance_question_presentation();
        }
        {
            let _operation = mutator.operation_span(Operation::DialogReconcile);
            if std::mem::take(&mut mutator.readiness.dialogs) {
                mutator.reconcile_question_panel();
                mutator.reconcile_wishlist_requests();
            }
        }
        {
            let _operation = mutator.operation_span(Operation::ClipboardDropPoll);
            mutator.poll_file_drops();
        }
        {
            let _operation = mutator.operation_span(Operation::DraftPoll);
            if (mutator.readiness.drafts
                && seeddesk_core::clock::behaviour() >= mutator.next_draft_retry)
                || mutator.workers.draft_operation_receiver.is_ready()
                || mutator.workers.filesystem.close_requested
            {
                mutator.readiness.drafts = false;
                mutator.poll_frontend_drafts();
            }
        }
        {
            let _operation = mutator.operation_span(Operation::ThumbnailPoll);
            mutator.poll_video_thumbnails();
        }
        {
            let _operation = mutator.operation_span(Operation::SettingsUsagePoll);
            mutator.poll_provider_setup();
        }
        {
            let _operation = mutator.operation_span(Operation::SettingsUsagePoll);
            mutator.poll_backup();
        }
        {
            let _operation = mutator.operation_span(Operation::SettingsUsagePoll);
            mutator.poll_usage();
        }
        {
            let _operation = mutator.operation_span(Operation::SettingsUsagePoll);
            mutator.poll_shared_settings();
        }
        {
            let _operation = mutator.operation_span(Operation::SettingsUsagePoll);
            mutator.poll_template_message_save();
            mutator.poll_templates();
        }
        mutator.run_storage_poll();
        {
            let _operation = mutator.operation_span(Operation::RestartPoll);
            mutator.poll_restart_build();
        }
        {
            let _operation = mutator.operation_span(Operation::RestartPoll);
            mutator.poll_restart_request();
        }
        {
            let _operation = mutator.operation_span(Operation::RestartPoll);
            mutator.poll_restart_notices();
            mutator.poll_usage_limited_chats();
        }
        mutator.run_workspace_manager_poll();
        {
            let _operation = mutator.operation_span(Operation::ChangedFilesPoll);
            mutator.poll_changed_files_operations();
        }
        {
            // After every poll that can make a waiting message sendable,
            // whether or not the drafts were due this turn.
            let _operation = mutator.operation_span(Operation::DraftPoll);
            mutator.dispatch_submissions_when_ready();
        }
        mutator.selection_performance.background_work(
            selection_poll_started,
            super::selection_performance::monotonic_us(),
            selection_context.as_ref(),
        );
        if !was_dirty && mutator.frames.is_dirty() {
            mutator
                .stall_monitor
                .note_window_trigger(crate::stall_client::FrameTrigger::Application);
        }
        let was_dirty = mutator.frames.is_dirty();
        {
            let _operation = mutator.operation_span(Operation::Animation);
            mutator.blink_caret();
        }
        {
            let _operation = mutator.operation_span(Operation::Animation);
            mutator.animate_thinking();
        }
        {
            let _operation = mutator.operation_span(Operation::Animation);
            mutator.dwell_on_chat_row();
        }
        {
            let _operation = mutator.operation_span(Operation::Animation);
            mutator.ease_faces();
        }
        {
            let _operation = mutator.operation_span(Operation::Animation);
            mutator.settle_dropped_chats();
        }
        {
            let _operation = mutator.operation_span(Operation::Animation);
            mutator.react_to_chats();
        }
        if !was_dirty && mutator.frames.is_dirty() {
            mutator
                .stall_monitor
                .note_window_trigger(crate::stall_client::FrameTrigger::Animation);
        }
    }
    if mutator.vm_screen_window.is_some() {
        let was_dirty = mutator.frames.is_dirty();
        {
            let _operation = mutator.operation_span(Operation::VmScreenPoll);
            mutator.poll_vm_screen();
        }
        if !was_dirty && mutator.frames.is_dirty() {
            mutator
                .stall_monitor
                .note_window_trigger(crate::stall_client::FrameTrigger::Capture);
        }
    }
    if let Err(error) = dispatch_events(event_loop, Duration::ZERO, mutator) {
        return MutatorTurn::Reconnect {
            phase: "pre-render-dispatch",
            reason: error.to_string(),
        };
    }
    {
        mutator.settle_international_input();
        let _operation = mutator.operation_span(Operation::AuxiliaryReap);
        mutator.reap_auxiliary_windows();
    }
    {
        let _operation = mutator.operation_span(Operation::PerformanceFlush);
        mutator.flush_application_performance();
    }
    {
        let _operation = mutator.operation_span(Operation::GraphicsCheck);
        mutator.check_graphics_device();
    }
    if mutator.frames.should_draw(!mutator.first_configure) {
        // State may have changed beneath a stationary pointer. Resolve its
        // visual meaning once for the frame that can actually be submitted;
        // while a callback is outstanding, repeated UI turns stay cheap.
        mutator.refresh_hover_marks();
        let _draw = mutator.operation_span(Operation::Draw);
        let _observed = draw_watch.map(stall_watch::Watch::begin);
        mutator.mark_reader_changed();
        match mutator.draw() {
            Ok(()) => {
                if mutator.last_render_error.take().is_some() {
                    let _ = diagnostic_line("mutator_window_render_recovered\n".to_owned());
                }
            }
            Err(error) => {
                let detail = format!("{error:#}");
                if mutator.last_render_error.as_deref() != Some(&detail) {
                    let _ = diagnostic_line(format!(
                        "mutator_window_render_failed reason={}\n",
                        serde_json::to_string(&detail).unwrap_or_default()
                    ));
                    mutator.last_render_error = Some(detail);
                }
                mutator.frames.clear();
                mutator.buffers.clear();
            }
        }
    }
    mutator.readiness.panels_next = seeddesk_core::clock::behaviour() + Duration::from_secs(1);
    mutator.publish_input_geometry();
    MutatorTurn::Continue
}

pub(crate) use seeddesk_mutator_paint::mutator_panic_detail;

pub(crate) fn run(
    vm_screen_request: Option<VmScreenWindowRequest>,
    launch_activation_token: Option<String>,
) -> Result<()> {
    #[cfg(feature = "fault-injection")]
    install_mutator_fault_handler()?;
    let is_auxiliary = vm_screen_request.is_some();
    if !is_auxiliary {
        if let Err(error) = seeddesk_core::resource_control::join_frontend_memory_group() {
            eprintln!("mutator_frontend_memory_protection_unavailable error={error}");
        }
    }
    let guardian_hosts = if is_auxiliary {
        None
    } else {
        Some(Arc::new(GuardianHostClient::from_environment()?))
    };
    let executables = AgentExecutables {
        codex: crate::agents::configured_provider_path(Backend::Codex)?,
        claude: crate::agents::configured_provider_path(Backend::Claude)?,
        gemini: crate::agents::configured_provider_path(Backend::Gemini)?,
        pi: crate::agents::configured_provider_path(Backend::Pi)?,
        rediscover: true,
    };
    let project_root = required_directory("SEEDDESK_PROJECT_ROOT")?;
    let chat_store = ChatStore::open(&project_root)?;
    // Auxiliary VM viewers publish no chat state. Ordinary windows elect
    // one source for their shared store; subscribers cannot block this UI.
    let attention_events = if is_auxiliary {
        attention_events::AttentionEvents::inert()
    } else {
        attention_events::AttentionEvents::start(&chat_store.shared_state_directory)
    };
    // An auxiliary VM viewer shows no gate.
    let scheduler_feed = if is_auxiliary {
        super::scheduler_feed::SchedulerFeed::inert()
    } else {
        super::scheduler_feed::SchedulerFeed::subscribing(&chat_store.shared_state_directory)
    };
    let frontend_draft_identity = guardian_hosts
        .as_ref()
        .map(|guardian| guardian.frontend_draft_identity().to_owned())
        .unwrap_or_else(|| uuid::Uuid::new_v4().hyphenated().to_string());
    // Recovery draws what it recovers, so the face the field writes with is
    // read before it rather than beside the frontend it belongs to.
    seeddesk_locale::presentation::initialize();
    let mut locale_session = seeddesk_locale::presentation::Session::notifying(
        seeddesk_core::clock::behaviour(),
        crate::localization::read_preferences,
        Arc::new(crate::events::notify),
    );
    let mut appearance = seeddesk_ui::appearance::Client::notifying(
        seeddesk_ui::appearance::Store::for_session().map_err(anyhow::Error::msg)?,
        Arc::new(crate::events::notify),
    )
    .map_err(anyhow::Error::msg)?;
    // A desktop launch hands us its selected face. Without that handoff,
    // discover the same system face; an explicit invalid handoff still fails.
    let font_path = if std::env::var_os("SEEDDESK_FONT_PATH").is_some() {
        required_file("SEEDDESK_FONT_PATH")?
    } else {
        seeddesk_core::system_fonts::SystemFont::Sans.path()
    };
    let font_file = File::open(&font_path)
        .with_context(|| format!("open exact Mutator font {}", font_path.display()))?;
    let font_metadata = font_file
        .metadata()
        .with_context(|| format!("inspect exact Mutator font {}", font_path.display()))?;
    if !font_metadata.is_file() || font_metadata.len() > MAX_MUTATOR_FONT_BYTES {
        bail!(
            "Mutator font {} must be a regular file of at most {MAX_MUTATOR_FONT_BYTES} bytes",
            font_path.display()
        );
    }
    let mut font_bytes = Vec::new();
    font_file
        .take(MAX_MUTATOR_FONT_BYTES + 1)
        .read_to_end(&mut font_bytes)
        .with_context(|| format!("read exact Mutator font {}", font_path.display()))?;
    if font_bytes.len() as u64 > MAX_MUTATOR_FONT_BYTES {
        bail!("Mutator font grew past its byte limit while it was read");
    }
    let font = Font::from_bytes(font_bytes)
        .map_err(|error| anyhow::anyhow!("parse exact Mutator font: {error}"))?;
    // Pre-parse bundled serif, emoji, mathematics, and CJK fallback faces on a background thread so
    // first draw never blocks the event thread; spawn failure safely defers parsing to first use.
    let _ = thread::Builder::new()
        .name("mutator-faces".to_owned())
        .spawn(crate::ui::paint::warm_fallback_faces);
    // Decode recovered draft PNGs on a scoped worker before creating the Wayland frontend so
    // startup I/O stays off the event thread; relies on WindowAppearance already being adopted on
    // this thread.
    let window_appearance = WindowAppearance::of_this_thread();
    let restored_frontend_drafts = thread::scope(|scope| -> Result<RestoredFrontendDrafts> {
        thread::Builder::new()
            .name("mutator-draft-restore".to_owned())
            .spawn_scoped(scope, || {
                window_appearance.draw(|| {
                    super::state::restore_frontend_drafts_for_window(
                        &chat_store,
                        &frontend_draft_identity,
                        &font,
                        guardian_hosts
                            .as_ref()
                            .is_none_or(|owner| owner.recovery_problem.is_none()),
                        video_thumbnail,
                    )
                })
            })
            .context("start frontend draft recovery")?
            .join()
            .map_err(|_| anyhow::anyhow!("frontend draft recovery panicked"))?
    })?;
    let stores = MutatorStores::open(&project_root, &chat_store)?;
    let merge_manager = if is_auxiliary {
        MergeManagerAdapter::start(None, &project_root)
    } else {
        let executable = merge_manager_executable()?;
        MergeManagerAdapter::start(executable.as_deref(), &project_root)
    };
    let frontend =
        connect_initial_mutator_frontend(vm_screen_request.is_some(), launch_activation_token);
    // Outlive the window value, including its attachment destructors.
    let _frontend_thread = super::filesystem::FrontendThread::enter();
    let AssembledMutator {
        mut event_loop,
        mut mutator,
        host_operations,
        guardian_operations,
        directory_operations,
        directory_ping,
    } = Mutator::assemble(
        MutatorFoundation {
            vm_screen_request,
            guardian_hosts,
            executables,
            project_root,
            chat_store,
            attention_events,
            scheduler_feed,
            font,
            restored_frontend_drafts,
            stores,
            merge_manager,
            opening_notice: None,
        },
        frontend,
    )?;
    super::directory_open::start(directory_operations, directory_ping)?;
    // Settings and the desktop's update warnings learn Maintainer Mode from
    // the session home, so a window brings it up to date as it opens.
    mutator.settings.maintainer_mode_home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from);
    mutator.publish_maintainer_mode();
    spawn_frontend_host_operation_pump(
        mutator.chat_store.clone(),
        host_operations.requests,
        host_operations.results,
    )?;
    // An auxiliary window has no guardian to hand lifecycle operations to.
    // Its queue keeps both ends all the same, so admitting one behaves
    // exactly as it does beside a worker that is merely busy.
    let _unserved_guardian_operations = match mutator.guardian_hosts.as_ref() {
        Some(guardian) => {
            spawn_frontend_guardian_operation_pump(
                Arc::clone(guardian),
                mutator.chat_store.clone(),
                guardian_operations.requests,
                guardian_operations.results,
            )?;
            None
        }
        None => Some(guardian_operations),
    };

    diagnostic_line(format!("mutator_started build_id={}\n", build_id()))?;
    let draw_watch = if is_auxiliary {
        None
    } else {
        stall_watch::Watch::start(stall_watch::Site::MutatorDraw)
    };
    while !mutator.exit {
        let turn = super::operation_performance::begin_turn(
            mutator.operation_context(),
            mutator
                .application_performance
                .as_ref()
                .is_some_and(|recorder| recorder.version() >= 4),
        );
        {
            let _appearance = mutator.operation_span(Operation::Appearance);
            if appearance.poll(seeddesk_core::clock::behaviour()) {
                if appearance.layout_changed() {
                    mutator.locale_changed();
                }
                mutator.frames.invalidate();
            }
        }
        if locale_session.poll(seeddesk_core::clock::behaviour()) {
            mutator.locale_changed();
        }
        let locale_wait = locale_session.wait(seeddesk_core::clock::behaviour());
        mutator.readiness.external_deadline =
            (locale_wait != Duration::MAX).then(|| seeddesk_core::clock::behaviour() + locale_wait);
        if let Some(deadline) = appearance.deadline() {
            mutator.readiness.external_deadline = Some(
                mutator
                    .readiness
                    .external_deadline
                    .map_or(deadline, |current| current.min(deadline)),
            );
        }
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            observed_ui_turn(&mut event_loop, &mut mutator, draw_watch.as_ref())
        })) {
            Ok(MutatorTurn::Continue) => {
                drop(turn);
            }
            Ok(MutatorTurn::Reconnect { phase, reason }) => {
                drop(turn);
                let _ = diagnostic_line(format!(
                    "mutator_wayland_disconnected phase={phase} reason={}\n",
                    serde_json::to_string(&reason).unwrap_or_default()
                ));
                return Err(anyhow::anyhow!(
                    "fatal Wayland frontend failure during {phase}: {reason}"
                ));
            }
            Err(payload) => {
                drop(turn);
                let detail = mutator_panic_detail(payload.as_ref());
                let _ = diagnostic_line(format!(
                    "mutator_ui_turn_panicked reason={}\n",
                    serde_json::to_string(detail).unwrap_or_default()
                ));
                // Do not recover after a turn panic because the unwind may have crossed core state
                // mutations; exit the replaceable frontend so the guardian rebuilds active chats
                // from validated durable boundaries.
                return Err(anyhow::anyhow!(
                    "Mutator frontend turn panicked after containment: {detail}"
                ));
            }
        }
    }
    Ok(())
}

/// Non-Wayland inputs to [`Mutator::assemble`]: sessions read them from the guardian environment,
/// while tests supply temporary stores and inert feeds to build the same window.
pub(crate) struct MutatorFoundation {
    pub(crate) vm_screen_request: Option<VmScreenWindowRequest>,
    pub(crate) guardian_hosts: Option<Arc<GuardianHostClient>>,
    pub(crate) executables: AgentExecutables,
    pub(crate) project_root: PathBuf,
    pub(crate) chat_store: ChatStore,
    pub(crate) attention_events: attention_events::AttentionEvents,
    pub(crate) scheduler_feed: super::scheduler_feed::SchedulerFeed,
    pub(crate) font: Font,
    pub(crate) restored_frontend_drafts: RestoredFrontendDrafts,
    pub(crate) stores: MutatorStores,
    pub(crate) merge_manager: MergeManagerAdapter,
    pub(crate) opening_notice: Option<String>,
}

pub(crate) struct MutatorStores {
    settings_store: MutatorSettingsStore,
    template_store: ChatTemplateStore,
    templates: Vec<ChatTemplate>,
    template_notice: Option<Notice>,
    template_store_revision: Option<ChatTemplateRevision>,
    template_store_retry: bool,
    shared_settings_revision: Option<SettingsRevision>,
    attention_silence: AttentionSilence,
    usage_store: UsageStore,
    restart_notices: RestartNotices,
    initial_settings: SettingsPanel,
}

impl MutatorStores {
    pub(crate) fn open(project_root: &Path, chat_store: &ChatStore) -> Result<Self> {
        let settings_store = MutatorSettingsStore::open(project_root)?;
        let template_store = ChatTemplateStore::open(&chat_store.shared_state_directory)?;
        let template_store_revision = template_store.revision();
        let (templates, template_notice, template_store_retry) = match template_store.load_catalog()
        {
            Ok(catalog) => {
                let notice =
                    crate::ui::view::panels_localization::template_catalog_notice(&catalog);
                (catalog.templates, notice, catalog.transient)
            }
            Err(error) => {
                let retry = !super::template_message::permanent_template_failure(&error);
                let detail = format!("{error:#}");
                let _ = diagnostic_line("mutator_templates_unreadable\n".to_owned());
                (
                    Vec::new(),
                    Some(crate::ui::view::panels_localization::notice_with_heading(
                        "dialog.error.read_templates",
                        &[("detail", &detail)],
                        None,
                        "dialog.error.read_templates.overflow",
                    )),
                    retry,
                )
            }
        };
        // Follow shared settings changes without repeatedly reading unchanged data.
        let shared_settings_revision = settings_store.revision();
        let mut initial_settings = SettingsPanel::default();
        let provider_revision = settings_store.revision();
        // A silence another window chose stands in a new window as well.
        let mut attention_silence = AttentionSilence::Enabled;
        match settings_store.load() {
            Ok(settings) => {
                attention_silence = settings.attention_silence();
                crate::load_general_settings(&mut initial_settings, &settings);
                initial_settings.enabled_providers = settings.enabled_providers;
                initial_settings.provider_paths = settings.provider_paths;
                initial_settings.usage_polling_disabled = settings.usage_polling_disabled;
                initial_settings.provider_revision = provider_revision;
            }
            Err(error) => {
                initial_settings.error = Some(crate::ui::view::panels_localization::notice(
                    "field.error.022",
                    &[],
                    Some(format!("{error:#}")),
                ))
            }
        }
        let usage_store = UsageStore::open(project_root)?;
        // Load restart notices before listing chats so the first returning window learns which
        // chats were active when restart was requested (no other source records this).
        let restart_notices =
            RestartNotices::load(chat_store, current_seeddesk_session().as_deref());
        Ok(Self {
            settings_store,
            template_store,
            templates,
            template_notice,
            template_store_revision,
            template_store_retry,
            shared_settings_revision,
            attention_silence,
            usage_store,
            restart_notices,
            initial_settings,
        })
    }
}

/// The private ends of one bounded operation queue the window hands work to.
/// A session gives them to the worker that carries the exchange out; a test
/// keeps them and answers in that worker's place.
pub(crate) struct OperationEnds<Requests, Outcome> {
    pub(crate) requests: Requests,
    pub(crate) results: SyncSender<Outcome>,
}

pub(crate) struct AssembledMutator {
    pub(crate) event_loop: EventLoop<'static, Mutator>,
    pub(crate) mutator: Mutator,
    pub(crate) directory_operations: OperationEnds<
        super::directory_open::DirectoryIntake,
        super::directory_open::DirectoryResult,
    >,
    pub(crate) directory_ping: smithay_client_toolkit::reexports::calloop::ping::Ping,
    pub(crate) host_operations: OperationEnds<HostOperationIntake, FrontendHostOperationResult>,
    pub(crate) guardian_operations:
        OperationEnds<Receiver<FrontendGuardianOperationRequest>, FrontendGuardianOperationResult>,
}

impl Mutator {
    pub(crate) fn run_host_poll(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        if !self.host_poll_needed(now) {
            return;
        }
        #[cfg(test)]
        {
            self.readiness.host_polls += 1;
        }
        let _operation = self.operation_span(Operation::HostPoll);
        self.poll_frontend_host_operations();
    }

    pub(crate) fn run_shared_chat_poll(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        if !self.shared_chat_poll_needed(now) {
            return;
        }
        #[cfg(test)]
        {
            self.readiness.shared_chat_polls += 1;
        }
        let _operation = self.operation_span(Operation::SharedChatPoll);
        self.poll_shared_chats();
        let models_changed = self.readiness.models;
        let deferred = self.reconcile_after_frame();
        if !deferred {
            self.reconcile_changed_chat_models();
        }
        if !models_changed && !deferred {
            self.settle_attention_if_changed(false);
        }
    }

    pub(crate) fn run_storage_poll(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        let space_needed = self.workspace_space_poll_needed(now);
        let chat_storage_needed = self.chat_storage_poll_needed(now);
        if !space_needed && !chat_storage_needed {
            return;
        }
        #[cfg(test)]
        {
            self.readiness.storage_polls += 1;
        }
        if space_needed {
            let _operation = self.operation_span(Operation::StoragePoll);
            self.poll_workspace_space();
        }
        if chat_storage_needed {
            let _operation = self.operation_span(Operation::StoragePoll);
            self.poll_chat_storage();
        }
    }

    pub(crate) fn run_workspace_manager_poll(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        let manager_needed = self.workspaces_and_manager_poll_needed(now);
        let panels_needed = self.workspace_panels_poll_needed(now);
        if !manager_needed && !panels_needed {
            return;
        }
        #[cfg(test)]
        {
            self.readiness.workspace_manager_polls += 1;
        }
        if manager_needed {
            let _operation = self.operation_span(Operation::WorkspaceManagerPoll);
            self.poll_workspaces_and_manager();
        }
        if panels_needed {
            let _operation = self.operation_span(Operation::WorkspaceManagerPoll);
            let now = seeddesk_core::clock::behaviour();
            if self.flake_hunt_poll_needed(now) {
                self.poll_flake_hunt();
            }
            if self.release_gate_poll_needed(now) {
                self.poll_release_gate();
            }
            if self.maintainer_mode_poll_needed() {
                self.poll_maintainer_mode();
            }
            if self.scheduler_feed_poll_needed() {
                self.poll_scheduler_feed();
            }
            if self.test_jobs_poll_needed(now) {
                self.poll_test_jobs();
            }
            if self.servers_settings_poll_needed(now) {
                self.poll_servers_settings();
            }
            if self.chat_search_poll_needed(now) {
                self.poll_chat_search();
            }
        }
    }

    /// Rebuild only presentation caches. Editors, selections, transcript bytes
    /// and stable command targets survive a language or region change.
    pub(crate) fn locale_changed(&mut self) {
        crate::localization::prepare_controls(&self.font);
        for entry in &mut self.chats {
            entry.chat.invalidate_layout();
        }
        self.broadcast.invalidate_layout();
        self.question_sheet_cache.borrow_mut().take();
        self.declared_window_menu.clear();
        self.refresh_key_ring_presentation();
        if let Some(notice) = &mut self.notice {
            // The last valid text stays visible if a descriptor cannot render.
            if let Err(error) = notice.refresh() {
                let _ = diagnostic_line(format!("mutator_notice_locale_refresh_failed {error}\n"));
            }
        }
        for notice in self
            .restored_drafts
            .values_mut()
            .filter_map(|draft| draft.notice.as_mut())
            .chain(self.restored_draft_notices.values_mut())
            .chain(self.restored_broadcast_notice.iter_mut())
            .chain(
                self.question_panels
                    .iter_mut()
                    .flat_map(|panel| panel.answers.iter_mut())
                    .filter_map(|answer| answer.recovery_notice.as_mut()),
            )
        {
            if let Err(error) = notice.refresh() {
                let _ = diagnostic_line(format!(
                    "mutator_recovery_notice_locale_refresh_failed {error}\n"
                ));
            }
        }
        if let Some(notice) = self
            .chat_search
            .as_mut()
            .and_then(|panel| panel.stopped.as_mut())
        {
            if let Err(error) = notice.refresh() {
                let _ = diagnostic_line(format!(
                    "mutator_search_notice_locale_refresh_failed {error}\n"
                ));
            }
        }
        crate::ui::view::panels_localization::refresh_retained_panels(self);
        self.refresh_recovery_presentation();
        self.frames.invalidate();
    }

    /// Build the window and start all in-repo store workers; the two cross-process workers (chat
    /// hosts and guardian) are left to the caller so tests can drive them directly.
    pub(crate) fn assemble(
        foundation: MutatorFoundation,
        frontend: MutatorFrontend,
    ) -> Result<AssembledMutator> {
        let MutatorFoundation {
            vm_screen_request,
            guardian_hosts,
            executables,
            project_root,
            chat_store,
            attention_events,
            scheduler_feed,
            font,
            restored_frontend_drafts,
            stores:
                MutatorStores {
                    settings_store,
                    template_store,
                    templates,
                    template_notice,
                    template_store_revision,
                    template_store_retry,
                    shared_settings_revision,
                    attention_silence,
                    usage_store,
                    restart_notices,
                    mut initial_settings,
                },
            merge_manager,
            opening_notice,
        } = foundation;
        // Hold window_presence for the window's lifetime so terminal launches know a window can
        // continue interrupted chats; VM viewers hold none, and acquisition failure is non-fatal.
        let window_presence = if vm_screen_request.is_some() {
            None
        } else {
            chat_store
                .hold_mutator_window_presence()
                .inspect_err(|error| {
                    let _ = diagnostic_line(format!(
                        "mutator_window_presence_unheld reason={}\n",
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                })
                .ok()
        };
        initial_settings.provider_defaults = Backend::ALL
            .into_iter()
            .map(|backend| (backend, executables.path(backend).to_path_buf()))
            .collect();
        // Do NOT parse all durable transcripts before the Wayland window exists; the bounded store
        // observer discovers them in slices once live so 10,000 old chats only delay sidebar
        // convergence, not startup.
        let restored_chats = Vec::new();
        let unreadable_chat_logs = BTreeSet::new();
        let MutatorFrontend {
            event_loop,
            registry_state,
            seat_state,
            text_input,
            output_state,
            stall_monitor,
            shm,
            gpu,
            window,
            window_menu,
            point_trigger,
            host_card,
            widget_inspector_manager,
            widget_inspector,
            application_performance,
            presentation,
            pool,
            viewport,
            fractional_scale,
            queue_handle,
            data_device_manager,
            cursor_shape_manager,
            activation,
            launch_activation_token: _,
        } = frontend;
        let (paste_sender, paste_receiver) = mpsc::channel();
        let (file_drop_sender, file_drop_receiver) = mpsc::sync_channel(MAX_PENDING_FILE_DROPS);
        let (restart_probe_sender, restart_probe_receiver) = mpsc::channel();
        let (restart_request_sender, restart_request_receiver) = mpsc::channel();
        let (restart_build_sender, restart_build_receiver) = mpsc::channel();
        let (active_generation_sender, active_generation_receiver) = mpsc::channel();
        let (pi_models_sender, pi_models_receiver) = mpsc::channel();
        let (workspace_observation_sender, workspace_observation_receiver) = mpsc::sync_channel(1);
        let (chat_storage_sender, chat_storage_requests) = mpsc::sync_channel(1);
        let (chat_storage_results, chat_storage_receiver) = mpsc::sync_channel(1);
        spawn_chat_storage_worker(
            chat_store.clone(),
            settings_store.common_git_directory.clone(),
            chat_storage_requests,
            chat_storage_results,
        )?;
        let (chat_store_observation_sender, chat_store_observation_receiver) =
            mpsc::sync_channel(1);
        let (changed_files_operation_sender, changed_files_operation_requests) =
            mpsc::sync_channel(1);
        let (changed_files_operation_results, changed_files_operation_receiver) =
            mpsc::sync_channel(1);
        let changed_files_authors = super::changed_files::AuthorsWorker::new();
        changed_files_authors.spawn()?;
        super::changed_files::spawn_changed_files_operation_worker_with_authors(
            changed_files_operation_requests,
            changed_files_operation_results,
            changed_files_authors.clone(),
        )?;
        let (vm_screen_sender, vm_screen_requests) = mpsc::sync_channel(1);
        let (vm_screen_results, vm_screen_receiver) = mpsc::sync_channel(1);
        spawn_vm_screen_worker(chat_store.clone(), vm_screen_requests, vm_screen_results)?;
        let (workspace_cleanup_sender, workspace_cleanup_receiver) = mpsc::channel();
        let (host_operation_sender, host_operation_requests) = host_operation_queue();
        let (host_operation_results, host_operation_receiver) =
            mpsc::sync_channel(MAX_FRONTEND_HOST_OPERATIONS);
        let (guardian_operation_sender, guardian_operation_requests) =
            mpsc::sync_channel(MAX_FRONTEND_GUARDIAN_OPERATIONS);
        let (guardian_operation_results, guardian_operation_receiver) =
            mpsc::sync_channel(MAX_FRONTEND_GUARDIAN_OPERATIONS);
        let (draft_operation_sender, draft_operation_requests) =
            mpsc::sync_channel(MAX_FRONTEND_DRAFT_OPERATIONS);
        let (draft_operation_results, draft_operation_receiver) =
            mpsc::sync_channel(MAX_FRONTEND_DRAFT_OPERATIONS);
        spawn_frontend_draft_worker(
            chat_store.clone(),
            draft_operation_requests,
            draft_operation_results,
            guardian_hosts.clone(),
        )?;
        let (video_thumbnail_sender, video_thumbnail_requests) = mpsc::sync_channel(1);
        let (video_thumbnail_results, video_thumbnail_receiver) = mpsc::sync_channel(1);
        spawn_video_thumbnail_worker(video_thumbnail_requests, video_thumbnail_results)?;
        let RestoredFrontendDrafts {
            problem: draft_recovery_notice,
            broadcast: restored_broadcast,
            questions: restored_questions,
            wishlist: wishlist_recovery,
            checkpoint: draft_checkpoint,
            chats: restored_drafts,
        } = restored_frontend_drafts;
        let release_gate =
            super::release_gate::ReleaseGateState::over(&chat_store.shared_state_directory);
        let (wishlist_comment_drafts, wishlist_saved_revision, wishlist_recovery_notice) =
            match wishlist_recovery {
                Ok(recovery) => {
                    let revision = recovery.revision;
                    (
                        super::wishlist_drafts::wishlist_recovery_into_drafts(recovery),
                        revision,
                        None,
                    )
                }
                Err(error) => (
                    BTreeMap::new(),
                    0,
                    Some(Notice::navigation_detail(
                        "notice.wishlist_recovery_unreadable",
                        error.clone(),
                    )),
                ),
            };
        let restored_active_chat = draft_checkpoint.active_chat.clone();
        let ownership_problem = guardian_hosts
            .as_ref()
            .and_then(|owner| owner.recovery_problem.clone());
        let deferred_attachment_stages = draft_checkpoint
            .stage_references()
            .into_iter()
            .collect::<VecDeque<_>>();
        let pending_attachment_chats = deferred_attachment_stages
            .iter()
            .map(|reference| reference.chat_identity.clone())
            .collect();
        let filesystem = super::filesystem::Filesystem::start(&event_loop)?;
        let (directory_open, directory_operations, directory_ping) =
            super::directory_open::DirectoryOpener::connect(&event_loop)?;
        let manager_operations = super::manager_operations::ManagerOperations::start(&event_loop)?;
        // A provider that is not enabled in Settings draws no usage row from
        // the window's first frame on, not only from its first reading.
        let usage = usage_panel_rows(
            &UsageReading::Pending,
            Vec::new(),
            &initial_settings.enabled_providers,
            crate::MAX_USAGE_ROWS,
            now_unix_ms(),
        );
        seeddesk_locale::presentation::initialize();
        crate::localization::prepare_controls(&font);
        let controls = super::readiness::connect(
            &event_loop,
            chat_store.clone(),
            &usage_store,
            &template_store,
        )?;
        let review_pr_runner = super::quarantine::production_review_pr_runner(project_root.clone());
        let mut mutator = Mutator {
            readiness: super::readiness::FrontendReadiness {
                controls: Some(controls),
                ..Default::default()
            },
            wheel_scroll: seeddesk_ui::wheel_scroll::WheelScroll::default(),
            attention_events,
            scheduler_feed,
            registry_state,
            seat_state,
            text_input,
            output_state,
            stall_monitor,
            shm,
            pending_gpu_frame: None,
            gpu_frame_incarnation: uuid::Uuid::new_v4().simple().to_string(),
            gpu_skip_revision: None,
            retired_gpu: None,
            #[cfg(test)]
            injected_gpu_retirement: None,
            #[cfg(test)]
            injected_gpu_readback: None,
            gpu: crate::gpu::RendererSlot::from(gpu),
            window,
            window_menu,
            declared_window_menu: Vec::new(),
            point_trigger,
            declared_point_trigger: None,
            host_card,
            declared_host_card: false,
            presented_host_card: false,
            submitted_header: None,
            header_presented: false,
            submitted_review: None,
            widget_inspector_manager,
            _widget_inspector: widget_inspector,
            application_performance,
            selection_performance: super::selection_performance::SelectionPerformance::new(
                presentation,
            ),
            vm_control_decisions: Vec::new(),
            coordinator_press: None,
            submitted_diagnostic_consent: None,
            presented_diagnostic_consent: None,
            submitted_soak_consent: None,
            presented_soak_consent: None,
            question_presentation: Default::default(),
            question_footer_scroll: Default::default(),
            question_panels: restored_questions,
            question_sheet_cache: Default::default(),
            question_upper_scroll: 0,
            content_surface_scroll: 0,
            question_moved_owner: None,
            question_moved: Default::default(),
            question_attachments: BTreeMap::new(),
            questions_observed: None,
            submitted_prepared_chat_consent: None,
            presented_prepared_chat_consent: None,
            prepared_chat_body_scroll: None,
            #[cfg(test)]
            message_review_observer: None,
            submitted_flake_sign_off: None,
            presented_flake_sign_off: None,
            widget_pick: None,
            submitted_window_control: None,
            presented_window_control: None,
            window_control_ready_at: None,
            window_control_open: false,
            next_window_control_token: 0,
            widget_pick_parts: String::new(),
            pool: RefCell::new(pool),
            pool_high_water: usize::try_from(INITIAL_WIDTH * INITIAL_HEIGHT * 4)
                .unwrap_or(MAX_MUTATOR_FRAME_BYTES),
            retired_pools: Vec::new(),
            buffers: Vec::new(),
            #[cfg(test)]
            record_trusted_mask: std::env::var_os(super::headless::frames::DIRECTORY).is_some(),
            #[cfg(test)]
            last_presented_trusted_mask: None,
            plan: FramePlan::default(),
            spare_plan: FramePlan::default(),
            key_ring: None,
            // The main window joins the accessibility bus; a VM viewer is a
            // picture of something else. Tests never join it.
            screen_reader: (!cfg!(test) && vm_screen_request.is_none())
                .then(ScreenReader::start)
                .flatten(),
            width: INITIAL_WIDTH,
            height: INITIAL_HEIGHT,
            scale: 1.0,
            viewport,
            _fractional_scale: fractional_scale,
            first_configure: true,
            frames: FrameScheduler::new(),
            next_frame_receipt: 0,
            pending_frame_receipt: None,
            last_render_error: None,
            maximized: false,
            keyboard: None,
            pointer: None,
            touch: Default::default(),
            cursor_shape_manager,
            cursor_shape: None,
            pointer_enter_serial: None,
            standing_cursor: None,
            shown_text: Default::default(),
            keyboard_focus: false,
            composition: Default::default(),
            modifiers: Modifiers::default(),
            exit: false,
            font,
            vm_screen_window: vm_screen_request.map(VmScreenWindow::opened),
            executables,
            project_root,
            chat_store,
            guardian_hosts,
            workers: FrontendWorkers {
                manager_operations,
                filesystem,
                directory_open,
                manager_storage: ManagerStorage::default(),
                workspace_space: WorkspaceSpaceProbe::new(),
                host_operation_sender,
                host_operation_receiver,
                guardian_operation_sender,
                guardian_operation_receiver,
                draft_operation_sender,
                draft_operation_receiver,
                video_thumbnail_sender,
                video_thumbnail_receiver,
                video_thumbnail_pending: None,
                chat_store_observation_sender,
                chat_store_observation_receiver,
                chat_store_observation_pending: None,
                next_chat_store_observation_serial: 1,
                workspace_cleanup_sender,
                workspace_cleanup_receiver,
                restart_probe: RestartProbe::new(),
                restart_probe_sender,
                restart_probe_receiver,
                restart_request_sender,
                restart_request_receiver,
                restart_build_sender,
                restart_build_receiver,
                active_generation: ActiveGenerationProbe::new(),
                active_generation_sender,
                active_generation_receiver,
                pi_models_sender,
                pi_models_receiver,
                pi_models_pending: false,
                workspace_observation_sender,
                workspace_observation_receiver,
                workspace_observation_pending: None,
                next_workspace_observation_serial: 1,
                chat_storage_sender: Some(chat_storage_sender),
                chat_storage_receiver,
                chat_storage_pending: None,
                next_chat_storage_serial: 1,
                changed_files_operation_sender,
                changed_files_operation_receiver,
                changed_files_authors,
                vm_screen_sender,
                vm_screen_receiver,
                next_vm_screen_serial: 1,
                changed_files_operation_pending: None,
                next_changed_files_operation_serial: 1,
                paste_sender,
                paste_receiver,
                file_drop_sender,
                file_drop_receiver,
            },
            draft_recovery_unreadable: draft_recovery_notice.is_some(),
            draft_ownership_ready: ownership_problem.is_none(),
            draft_ownership_attempted_fingerprint: None,
            wishlist_ownership_attempted_revision: wishlist_saved_revision,
            draft_projection_fingerprint: None,
            draft_directory_fenced: false,
            draft_checkpoint,
            draft_checkpoint_pending: false,
            next_draft_retry: seeddesk_core::clock::behaviour(),
            restored_drafts,
            restored_draft_notices: BTreeMap::new(),
            restored_broadcast_notice: None,
            restored_active_chat,
            staged_attachments: VecDeque::new(),
            abandoned_attachments: VecDeque::new(),
            deferred_attachment_stages,
            pending_attachment_chats,
            settings_store,
            template_store,
            templates,
            template_store_error: template_notice.clone(),
            template_store_revision,
            template_store_retry,
            next_template_poll: seeddesk_core::clock::behaviour(),
            template_message_save: None,
            unsaved_template_messages: BTreeMap::new(),
            attention_silence,
            attention_settling: AttentionSettling::default(),
            shared_settings_revision,
            next_settings_poll: seeddesk_core::clock::behaviour(),
            next_shared_poll: Some(seeddesk_core::clock::behaviour()),
            awaited_chats: BTreeMap::new(),
            requested_chat_selection: None,
            requested_chat_selection_by_click: false,
            unreadable_chat_logs,
            shared_tail_reservation: None,
            transcript_restore: None,
            transcript_restore_queue: VecDeque::new(),
            noticed_host_probes: VecDeque::new(),
            chat_discovery_cursor: None,
            chat_catalog_pass: ChatCatalogPass::default(),
            guardian_recovery_queue: VecDeque::new(),
            guardian_recovery_attempted: BTreeSet::new(),
            guardian_recovery_backoff: BTreeMap::new(),
            chats: restored_chats.into(),
            active_chat: None,
            chat_selection: ChatSelection::default(),
            broadcast: Chat::new(ChatAgent::Single {
                model: AgentModel::ALL[0],
            }),
            broadcast_attempt: None,
            archive_open: false,
            archive_workspaces_only: false,
            manager_open: false,
            manager_scroll: 0,
            dependency_scroll: None,
            manager_detail: None,
            settings_open: false,
            settings: initial_settings,
            backup: BackupWork::default(),
            merge_manager,
            merge_manager_model: MergeManagerModel::default(),
            dispatched_proposal_conflicts: BTreeMap::new(),
            deferred_proposal_conflicts: BTreeMap::new(),
            merge_repair_driver: MergeRepairDriver::default(),
            conflict_hand_back_driver: ConflictHandBackDriver::default(),
            workspace_cleanup_snapshot_hold: None,
            workspace_cleanup_failures: BTreeMap::new(),
            pending_workspace_cleanups: BTreeSet::new(),
            workspace_cleanup_inputs: BTreeMap::new(),
            workspace_cleanup_cursor: 0,
            usage_store,
            codex_warning: None,
            usage_polling: UsagePolling::Offering,
            next_usage_claim: seeddesk_core::clock::behaviour(),
            next_usage_refresh: seeddesk_core::clock::behaviour(),
            usage_cache: None,
            next_usage_clock_refresh: None,
            usage,
            workspace_space: None,
            next_workspace_refresh: seeddesk_core::clock::behaviour(),
            next_gate_progress_refresh: seeddesk_core::clock::behaviour(),
            chat_storage_cursor: 0,
            next_chat_storage_schedule: seeddesk_core::clock::behaviour(),
            next_chat_id: 1,
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            preferred_sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            dragged_field_rows: 1,
            sidebar_first_visible: 0,
            deferred_chat_arrangement: false,
            deferred_chat_order_store: false,
            picker: None,
            pi_models: crate::PiModelListing::default(),
            picker_pi_model: None,
            picker_pi_model_list: None,
            picker_pi_field_focus: false,
            security_offer: crate::SecurityOffer::default(),
            duplicate_source: None,
            fleet_target: None,
            flake_hunt_picker: false,
            new_app: None,
            wishlist: None,
            wishlist_comment_drafts,
            wishlist_draft_revision: wishlist_saved_revision,
            wishlist_saved_revision,
            wishlist_recovery_unreadable: wishlist_recovery_notice.is_some(),
            wishlist_rows: BTreeSet::new(),
            wishlist_request_tokens: Default::default(),
            flake_hunt: None,
            flake_hunt_view: None,
            flake_hunt_automation: Default::default(),
            release_gate_open: false,
            release_gate,
            wishlist_order: crate::WishlistOrder::default(),
            scheduler_publications: super::metadata_publication::PublicationBook::default(),
            waiting_rings: Default::default(),
            agents_at_rest: Default::default(),
            question_plan: Default::default(),
            child_follower: Default::default(),
            terminal_start_follower: Default::default(),
            review_pr: None,
            review_pr_worker: super::quarantine::ReviewPrWorker::new(review_pr_runner),
            quarantine_starts: Default::default(),
            quarantine_details: BTreeMap::new(),
            quarantine_approvals: BTreeMap::new(),
            quarantine_card_cache: Default::default(),
            placed_children: BTreeSet::new(),
            question_host_starts: BTreeMap::new(),
            question_hosts_unstartable: BTreeSet::new(),
            wishlist_picker_entry: None,
            test_jobs: Default::default(),
            test_jobs_layout_cache: Default::default(),
            test_jobs_read_cache: Default::default(),
            test_jobs_last_snapshot: None,
            test_jobs_health: Vec::new(),
            next_test_jobs_refresh: seeddesk_core::clock::behaviour(),
            servers_read: None,
            next_servers_read: seeddesk_core::clock::behaviour(),
            test_jobs_order: crate::TestJobsOrder::default(),
            test_jobs_tab: crate::TestJobsTab::default(),
            test_jobs_file_order: crate::FileOrder::default(),
            template_dialog: None,
            keep_going_dialog: None,
            changed_files: None,
            flake_gate_panel: None,
            plan_view: None,
            pending_flake_sign_off: None,
            flake_sign_off_scroll: None,
            candidate_advisory_open: false,
            header_reveal: HeaderReveal::default(),
            picture_viewer: None,
            picture_viewer_epoch: 0,
            picture_menu: None,
            handover_menu: None,
            text_menu: None,
            usage_menu: None,
            account_menu: None,
            chat_settings_menu: None,
            chat_settings_scroll: 0,
            chat_settings_pi_model_list: None,
            chat_menu: None,
            window_question: None,
            rename: None,
            find: None,
            chat_search: None,
            chat_search_index: None,
            chat_search_memory: Default::default(),
            find_jump: None,
            notice: draft_recovery_notice
                .or(wishlist_recovery_notice)
                .or_else(|| {
                    ownership_problem.map(|problem| {
                        Notice::navigation_detail(
                            "notice.draft_recovery_unavailable",
                            problem.clone(),
                        )
                    })
                })
                .or(opening_notice.map(Notice::raw))
                .or(template_notice),
            restart_confirmation: false,
            restart_request_pending: false,
            restart_build_started: None,
            restart_build_next_tick: seeddesk_core::clock::behaviour(),
            restart_notices,
            _window_presence: window_presence,
            launch_restart: None,
            usage_wait_hosts: UsageWaitHosts::default(),
            caret_origin: seeddesk_core::clock::behaviour(),
            caret_shown: false,
            chat_row_card: Default::default(),
            chat_reactions: Default::default(),
            thinking_origin: seeddesk_core::clock::behaviour(),
            thinking_step: None,
            repeat_schedule: None,
            held_key: None,
            queue_handle: queue_handle.clone(),
            data_device_manager,
            data_device: None,
            file_drop_target: None,
            copy_source: None,
            pending_picture_copy: None,
            last_input_serial: 0,
            last_input_seat: None,
            worktree_path_selection: None,
            reported_worktree_link: None,
            pointer_drag: None,
            chat_drag_origin: None,
            settling_chat_drop: None,
            buttons: ButtonInteraction::new(),
            last_press: None,
            pointer_position: None,
            pending_pointer_motion: LatestValue::default(),
            hovered: HoverMarks::default(),
            plan_card_hold: Default::default(),
            reader_planning: Default::default(),
            thinking_restep: None,
            thinking_whole_frame_at: None,
            attention_observed: None,
            attention_due: None,
            retained_gpu_scene: None,
            plan_view_cache: Default::default(),
            pending_pastes: BTreeSet::new(),
            pending_file_drops: BTreeSet::new(),
            dropped_files: BTreeMap::new(),
            auxiliary_children: Vec::new(),
            activation,
            pending_auxiliary_windows: Vec::new(),
            pending_web_addresses: Vec::new(),
            next_activation_request: 0,
        };
        if let Some(restored) = restored_broadcast {
            mutator.restored_broadcast_notice = restored.notice;
            mutator.broadcast.input = restored.input;
            mutator.broadcast.pictures = restored.pictures;
        }
        if !mutator.draft_ownership_ready {
            mutator.draft_ownership_attempted_fingerprint =
                Some(mutator.frontend_draft_fingerprint());
        }
        Ok(AssembledMutator {
            event_loop,
            mutator,
            directory_operations,
            directory_ping,
            host_operations: OperationEnds {
                requests: host_operation_requests,
                results: host_operation_results,
            },
            guardian_operations: OperationEnds {
                requests: guardian_operation_requests,
                results: guardian_operation_results,
            },
        })
    }
}
