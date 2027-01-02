use super::notice::Notice;
use super::pi_models::PiModelPlace;
use super::Operation;
use crate::completes_double_click;
use crate::diagnostic_detail;
use crate::diagnostic_line;
use crate::encode_widget_inspection_payload;
use crate::header_drag_area;
use crate::message_line_height;
use crate::mutator_frame_layout;
use crate::press_outcome;
use crate::scroll_rows;
use crate::secondary_press_action;
use crate::vm_screen_header_drag_area;
use crate::ChatDrag;
use crate::ChatDragAction;
use crate::ClickTarget;
use crate::ClipboardSource;
use crate::DragTarget;
use crate::Mutator;
use crate::PointerPress;
use crate::PressOutcome;
use crate::PressPlace;
use crate::RepeatSchedule;
use crate::SecondaryPress;
use crate::TemplateDialog;
use crate::FLAKE_GATE_WHEEL_ROWS;
use crate::{clamped_sidebar_width, ScrollBand};
use anyhow::{Context, Result};
use seeddesk_core::widget_inspection::{
    validate_widget_selection, widget_payload_parts, WidgetSelection, MAX_WIDGET_INSPECTION_BYTES,
};
use seeddesk_protocol_clients::{
    application_performance::{
        seeddesk_application_performance_manager_v1::SeeddeskApplicationPerformanceManagerV1 as ApplicationPerformanceManager,
        seeddesk_application_performance_recorder_v1::SeeddeskApplicationPerformanceRecorderV1 as ApplicationPerformanceRecorder,
    },
    host_card::{
        seeddesk_host_card_manager_v1::SeeddeskHostCardManagerV1 as HostCardManager,
        seeddesk_host_card_v1::SeeddeskHostCardV1 as HostCard,
    },
    press_trigger::{
        seeddesk_press_trigger_manager_v1::SeeddeskPressTriggerManagerV1 as PressTriggerManager,
        seeddesk_press_trigger_v1::{self, SeeddeskPressTriggerV1 as PressTrigger},
    },
    widget_inspector::{
        seeddesk_widget_inspector_manager_v1::SeeddeskWidgetInspectorManagerV1 as WidgetInspectorManager,
        seeddesk_widget_inspector_v1::{self, SeeddeskWidgetInspectorV1 as WidgetInspector},
        seeddesk_widget_pick_v1::{self, SeeddeskWidgetPickV1 as WidgetPick},
    },
    window_menu::{
        seeddesk_window_menu_manager_v1::SeeddeskWindowMenuManagerV1 as WindowMenuManager,
        seeddesk_window_menu_v1::{self, SeeddeskWindowMenuV1 as WindowMenu},
    },
};
use smithay_client_toolkit::{
    activation::{ActivationHandler, RequestData as ActivationRequestData},
    compositor::CompositorHandler,
    data_device_manager::{
        data_device::DataDeviceHandler,
        data_offer::{DataOfferHandler, DragOffer},
        data_source::DataSourceHandler,
        WritePipe,
    },
    delegate_registry,
    output::{OutputHandler, OutputState},
    reexports::csd_frame::WindowState,
    reexports::protocols::wp::{
        fractional_scale::v1::client::{
            wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
            wp_fractional_scale_v1::{self, WpFractionalScaleV1},
        },
        viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardData, KeyboardHandler, Keysym, Modifiers, RepeatInfo},
        pointer::{
            PointerData, PointerEvent, PointerEventKind, PointerHandler, BTN_LEFT, BTN_RIGHT,
        },
        Capability, SeatHandler, SeatState,
    },
    shell::{
        xdg::window::{Window, WindowConfigure, WindowHandler},
        WaylandSurface,
    },
    shm::{Shm, ShmHandler},
};
use std::io;
use std::{fs::File, io::Write, os::fd::OwnedFd, thread};
use wayland_client::{
    protocol::{
        wl_callback, wl_data_device::WlDataDevice, wl_data_device_manager::DndAction,
        wl_data_source::WlDataSource, wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface,
    },
    Connection, Dispatch, Proxy, QueueHandle,
};

pub(crate) const INITIAL_WIDTH: u32 = 980;
pub(crate) const INITIAL_HEIGHT: u32 = 720;
pub(crate) const CHANGED_FILES_WHEEL_ROWS: i32 = 3;
pub(crate) fn transcript_wheel_step() -> i32 {
    message_line_height() * 3
}
pub(crate) const INPUT_WHEEL_ROWS: i32 = 2;
pub(crate) const NEW_APP_DESCRIPTION_WHEEL_LINES: i32 = 2;
pub(crate) const QUARANTINE_DETAILS_WHEEL_ROWS: i32 = 3;
/// The lines of an opened event one wheel notch moves, matching the three
/// lines a notch moves a conversation by.
pub(crate) const MANAGER_DETAIL_WHEEL_LINES: i32 = 3;

/// Keep the semantic target name stable for VM hit-test matching; emit the internal ordinal
/// separately as content-free evidence distinguishing activity runs.
fn pointer_target_diagnostic(target: Option<ClickTarget>) -> String {
    match target {
        Some(ClickTarget::ToggleProviderActivity(key)) => format!(
            "Some(ToggleProviderActivity) activity_after_transcript_ordinal={}",
            key.after_transcript_ordinal
        ),
        _ => format!("{target:?}"),
    }
}

/// Slice exact frame bytes from the SHM canvas: newly allocated SCTK pool buffers are rounded up to
/// 64 bytes, unlike released ones; writing the whole canvas aborts.
pub(crate) fn frame_rows(canvas: &mut [u8], bytes: usize) -> Result<&mut [u8]> {
    let available = canvas.len();
    canvas.get_mut(..bytes).with_context(|| {
        format!("Mutator canvas of {available} bytes cannot hold a frame of {bytes}")
    })
}

impl Dispatch<WpFractionalScaleV1, ()> for Mutator {
    fn event(
        mutator: &mut Self,
        _proxy: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
        let wp_fractional_scale_v1::Event::PreferredScale { scale } = event else {
            return;
        };
        // The protocol carries the scale in 120ths.
        let scale = scale as f32 / 120.0;
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        match mutator_frame_layout(mutator.width, mutator.height, scale) {
            Ok(layout) => {
                if (scale - mutator.scale).abs() >= f32::EPSILON {
                    mutator.composition.retire_geometry();
                    mutator.scale = scale;
                    // The buffer holds device pixels, so a display drawing at another
                    // resolution needs a new one.
                    mutator.frames.invalidate();
                }
                // Reported on every announcement, not only on a change, so the VM
                // layer can prove the window learned a scale at all.
                let _ = diagnostic_line(format!(
                    "mutator_window_scale scale={scale} device={}x{}\n",
                    layout.device_width, layout.device_height
                ));
            }
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_window_scale_refused scale={scale} reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
    }
}

impl Dispatch<WpViewporter, ()> for Mutator {
    fn event(
        _mutator: &mut Self,
        _proxy: &WpViewporter,
        _event: <WpViewporter as Proxy>::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpViewport, ()> for Mutator {
    fn event(
        _mutator: &mut Self,
        _proxy: &WpViewport,
        _event: <WpViewport as Proxy>::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WindowMenuManager, ()> for Mutator {
    fn event(
        _mutator: &mut Self,
        _proxy: &WindowMenuManager,
        _event: <WindowMenuManager as Proxy>::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WindowMenu, ()> for Mutator {
    fn event(
        mutator: &mut Self,
        _proxy: &WindowMenu,
        event: seeddesk_window_menu_v1::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
        let seeddesk_window_menu_v1::Event::Activated { tag } = event else {
            return;
        };
        mutator.activate_window_menu_entry(tag);
    }
}

impl Dispatch<PressTriggerManager, ()> for Mutator {
    fn event(
        _mutator: &mut Self,
        _proxy: &PressTriggerManager,
        _event: <PressTriggerManager as Proxy>::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<HostCardManager, ()> for Mutator {
    fn event(
        _mutator: &mut Self,
        _proxy: &HostCardManager,
        _event: <HostCardManager as Proxy>::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<HostCard, ()> for Mutator {
    fn event(
        _mutator: &mut Self,
        _proxy: &HostCard,
        _event: <HostCard as Proxy>::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<PressTrigger, ()> for Mutator {
    fn event(
        mutator: &mut Self,
        _proxy: &PressTrigger,
        event: seeddesk_press_trigger_v1::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
        let seeddesk_press_trigger_v1::Event::Triggered = event else {
            return;
        };
        mutator.press_point_trigger();
    }
}

impl Dispatch<ApplicationPerformanceManager, ()> for Mutator {
    fn event(
        _mutator: &mut Self,
        _proxy: &ApplicationPerformanceManager,
        _event: <ApplicationPerformanceManager as Proxy>::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ApplicationPerformanceRecorder, ()> for Mutator {
    fn event(
        _mutator: &mut Self,
        _proxy: &ApplicationPerformanceRecorder,
        _event: <ApplicationPerformanceRecorder as Proxy>::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WidgetInspectorManager, ()> for Mutator {
    fn event(
        _mutator: &mut Self,
        _proxy: &WidgetInspectorManager,
        _event: <WidgetInspectorManager as Proxy>::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WidgetInspector, ()> for Mutator {
    fn event(
        mutator: &mut Self,
        proxy: &WidgetInspector,
        event: seeddesk_widget_inspector_v1::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
        let (query, x, y) = match event {
            seeddesk_widget_inspector_v1::Event::Inspect { query, x, y } => (query, x, y),
            seeddesk_widget_inspector_v1::Event::Inventory { query, max_nodes } => {
                let max_nodes = usize::try_from(max_nodes).unwrap_or(usize::MAX);
                match mutator.widget_inventory_payload(max_nodes) {
                    Some(payload) => {
                        let parts = widget_payload_parts(&payload);
                        if let Some((last, earlier)) = parts.split_last() {
                            for part in earlier {
                                proxy.inventory_result_chunk(query, (*part).to_owned());
                            }
                            proxy.inventory_result(query, (*last).to_owned());
                        } else {
                            proxy.inventory_unavailable(query);
                        }
                    }
                    None => proxy.inventory_unavailable(query),
                }
                return;
            }
            _ => return,
        };
        let payload = mutator.widget_inspection_payload((x, y));
        match encode_widget_inspection_payload(&payload, (x, y)) {
            Ok(payload) => send_widget_inspection(proxy, query, &payload),
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_widget_inspection_rejected error={}\n",
                    diagnostic_detail(&error)
                ));
                proxy.unavailable(query);
            }
        }
    }
}

/// Wayland messages >4 KiB fail the connection, so large payloads are chunked; protocol <v2 lacks
/// chunks and must refuse.
pub(crate) fn send_widget_inspection(proxy: &WidgetInspector, query: u32, payload: &str) {
    let parts = widget_payload_parts(payload);
    let Some((last, earlier)) = parts.split_last() else {
        proxy.unavailable(query);
        return;
    };
    if !earlier.is_empty() && proxy.version() < 2 {
        let _ = diagnostic_line(format!(
            "mutator_widget_inspection_rejected error=longer_than_one_message bytes={}\n",
            payload.len()
        ));
        proxy.unavailable(query);
        return;
    }
    for part in earlier {
        proxy.result_chunk(query, (*part).to_owned());
    }
    proxy.result(query, (*last).to_owned());
}

impl Dispatch<WidgetPick, ()> for Mutator {
    fn event(
        mutator: &mut Self,
        proxy: &WidgetPick,
        event: seeddesk_widget_pick_v1::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
        if !mutator
            .widget_pick
            .as_ref()
            .is_some_and(|active| active == proxy)
        {
            return;
        }
        // An earlier part of a long selection: keep it and wait for the one
        // that completes it. The pick is not over until then.
        if let seeddesk_widget_pick_v1::Event::PickedChunk { part } = &event {
            if mutator.widget_pick_parts.len().saturating_add(part.len())
                <= MAX_WIDGET_INSPECTION_BYTES
            {
                mutator.widget_pick_parts.push_str(part);
            }
            return;
        }
        proxy.destroy();
        mutator.widget_pick = None;
        mutator.frames.invalidate();
        let carried = std::mem::take(&mut mutator.widget_pick_parts);
        match event {
            seeddesk_widget_pick_v1::Event::Picked { payload } => {
                let payload = carried + &payload;
                match serde_json::from_str::<WidgetSelection>(&payload)
                    .context("decode the desktop's widget selection")
                    .and_then(|selection| {
                        validate_widget_selection(&selection)?;
                        Ok(selection)
                    }) {
                    Ok(selection) => mutator.attach_widget_selection(selection),
                    Err(error) => {
                        mutator.notice = Some(Notice::navigation_detail(
                            "notice.the_desktop_returned_an_invalid_widget_pointer_13cdb6",
                            format!("{error:#}"),
                        ));
                        let _ = diagnostic_line(format!(
                            "mutator_widget_pick_rejected error={}\n",
                            diagnostic_detail(&error)
                        ));
                    }
                }
            }
            seeddesk_widget_pick_v1::Event::Cancelled { reason } => {
                let _ = diagnostic_line(format!(
                    "mutator_widget_pick_cancelled reason={}\n",
                    diagnostic_detail(&reason)
                ));
            }
            _ => {}
        }
    }
}

impl Dispatch<WpFractionalScaleManagerV1, ()> for Mutator {
    fn event(
        _mutator: &mut Self,
        _proxy: &WpFractionalScaleManagerV1,
        _event: <WpFractionalScaleManagerV1 as Proxy>::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
    }
}

#[derive(Clone, Copy)]
pub(super) struct FrameReceipt(pub u64);

impl Dispatch<wl_callback::WlCallback, FrameReceipt> for Mutator {
    fn event(
        state: &mut Self,
        _proxy: &wl_callback::WlCallback,
        event: wl_callback::Event,
        receipt: &FrameReceipt,
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            state.complete_frame_receipt(receipt.0);
        }
    }
}

impl Mutator {
    pub(super) fn complete_frame_receipt(&mut self, receipt: u64) {
        self.check_graphics_device();
        if self.pending_frame_receipt != Some(receipt) {
            return;
        }
        self.pending_frame_receipt = None;
        self.presented_host_card = self.declared_host_card;
        self.header_presented = self.submitted_header.is_some();
        self.selection_performance
            .callback(super::selection_performance::monotonic_us());
        if let Some(elapsed) = self.frames.presented(seeddesk_core::clock::measurement()) {
            seeddesk_ui::record_application_phase(seeddesk_ui::ApplicationPhase::Present, elapsed);
        }
        self.question_presentation.presented();
        let presented = self.submitted_diagnostic_consent.clone();
        if self.presented_window_control != self.submitted_window_control {
            self.presented_window_control = self.submitted_window_control.clone();
            self.window_control_ready_at =
                Some(seeddesk_core::clock::behaviour() + std::time::Duration::from_millis(500));
            self.frames.invalidate();
        }
        if self.presented_diagnostic_consent != presented {
            if presented.is_some() {
                let _ = diagnostic_line("mutator_diagnostic_consent_presented\n".to_owned());
            }
            self.presented_diagnostic_consent = presented;
            // Redraw once so the Share button visibly changes from its
            // preparing state only after this card has been presented.
            self.frames.invalidate();
        }
        let presented_soak = self.submitted_soak_consent.clone();
        if self.presented_soak_consent != presented_soak {
            if presented_soak.is_some() {
                let _ = diagnostic_line("mutator_soak_consent_presented\n".to_owned());
            }
            self.presented_soak_consent = presented_soak;
            self.frames.invalidate();
        }
        let presented_prepared_chat = self.submitted_prepared_chat_consent.clone();
        if self.presented_prepared_chat_consent != presented_prepared_chat {
            if presented_prepared_chat.is_some() {
                let _ = diagnostic_line("mutator_prepared_chat_consent_presented\n".to_owned());
            }
            self.presented_prepared_chat_consent = presented_prepared_chat;
            self.frames.invalidate();
        }
        let presented_flake_sign_off = self.submitted_flake_sign_off.clone();
        if self.presented_flake_sign_off != presented_flake_sign_off {
            if presented_flake_sign_off.is_some() {
                let _ = diagnostic_line("mutator_flake_sign_off_presented\n".to_owned());
            }
            self.presented_flake_sign_off = presented_flake_sign_off;
            // Redraw once so the Sign off control visibly leaves its
            // preparing state only after the card has been presented.
            self.frames.invalidate();
        }
    }
}

impl CompositorHandler for Mutator {
    fn scale_factor_changed(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_factor: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        // Main-window callbacks carry FrameReceipt, so retired GPU submissions
        // cannot complete a replacement software frame.
        let _ = surface;
    }

    fn surface_enter(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        self.stall_monitor.surface_entered(
            &self.output_state,
            surface,
            self.window.wl_surface(),
            output,
        );
        self.adopt_window_refresh();
    }

    fn surface_leave(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        self.stall_monitor
            .surface_left(surface, self.window.wl_surface(), output);
        self.adopt_window_refresh();
    }
}

impl WindowHandler for Mutator {
    fn request_close(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _window: &Window,
    ) {
        self.cancel_directory_open();
        self.close_window();
    }

    fn configure(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _window: &Window,
        configure: WindowConfigure,
        _serial: u32,
    ) {
        self.stall_monitor
            .note_window_trigger(crate::stall_client::FrameTrigger::Window);
        let width = configure
            .new_size
            .0
            .map_or(INITIAL_WIDTH, |value| value.get());
        let height = configure
            .new_size
            .1
            .map_or(INITIAL_HEIGHT, |value| value.get());
        // The dimensions let the VM layer aim at bottom-anchored controls
        // like the sidebar's Archive row without guessing the window size.
        let _ = diagnostic_line(format!(
            "mutator_window_configure activated={} width={width} height={height} \
             maximized={} fullscreen={}\n",
            configure.is_activated(),
            configure.is_maximized(),
            configure.is_fullscreen()
        ));
        if self.width != width || self.height != height {
            let height_changed = self.height != height;
            self.composition.retire_geometry();
            self.width = width;
            self.height = height;
            if height_changed {
                // Usage row folding depends on window height; re-derive the
                // usage panel immediately when height changes.
                if self.usage_cache.is_some() {
                    self.refresh_usage_view_from_cache();
                } else {
                    self.readiness.usage = true;
                    self.next_usage_refresh = seeddesk_core::clock::behaviour();
                }
            }
            self.sidebar_width = clamped_sidebar_width(self.preferred_sidebar_width, width);
            if let (Some(DragTarget::SidebarDivider(drag)), Some(position)) =
                (&mut self.pointer_drag, self.pointer_position)
            {
                if position.0.is_finite() {
                    drag.grab = position.0 - f64::from(self.sidebar_width);
                }
            }
            self.clamp_changed_files_scroll();
            self.clamp_plan_view_scroll();
            self.clamp_template_choice();
            // Capacity follows height: a maximize after scrolling to the
            // bottom would otherwise keep the old first visible row and leave
            // blank space where more chats should appear.
            self.clamp_sidebar_scroll();
            self.ensure_active_chat_visible();
        }
        // The middle control draws the way out of the state the window is in,
        // so a state change repaints even when the size did not move.
        self.maximized = configure.is_maximized();
        self.readiness.suspended = configure.state.contains(WindowState::SUSPENDED);
        self.first_configure = false;
        self.refresh_picture_viewer_area();
        self.frames.invalidate();
    }
}

impl OutputHandler for Mutator {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        self.stall_monitor
            .output_changed(&self.output_state, &output);
        self.adopt_window_refresh();
        self.refresh_picture_viewer_area();
    }

    fn update_output(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        self.stall_monitor
            .output_changed(&self.output_state, &output);
        self.adopt_window_refresh();
        self.refresh_picture_viewer_area();
    }

    fn output_destroyed(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        self.stall_monitor.output_destroyed(&output);
        self.adopt_window_refresh();
    }
}

impl Mutator {
    /// Whatever moves in the window steps at the refresh of the fastest
    /// display it is on, at 144 Hz as at 60 Hz; a window on no display that
    /// reports its rate steps as the broker assumes such a display runs.
    fn adopt_window_refresh(&self) {
        seeddesk_ui::appearance::motion::adopt_refresh(Some(
            self.stall_monitor.window_refresh_millihertz(),
        ));
    }
}

impl SeatHandler for Mutator {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(
        &mut self,
        _connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
    ) {
        self.text_input.add_seat(queue_handle, &seat);
        if self.data_device.is_none() {
            self.data_device = Some(
                self.data_device_manager
                    .get_data_device(queue_handle, &seat),
            );
        }
    }

    fn new_capability(
        &mut self,
        _connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        self.text_input.add_seat(queue_handle, &seat);
        // SCTK does not call new_seat for seats present at connect, so create the data device on
        // first capability too.
        if self.data_device.is_none() {
            self.data_device = Some(
                self.data_device_manager
                    .get_data_device(queue_handle, &seat),
            );
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            // The broker deliberately replaces wl_keyboard when a generation
            // activates a new XKB policy. SCTK's optional calloop repeat timer
            // cannot unregister itself safely from inside that Wayland
            // capability callback, so Mutator uses the one timer-free binding.
            match self.seat_state.get_keyboard(queue_handle, &seat, None) {
                Ok(keyboard) => self.keyboard = Some(keyboard),
                Err(error) => self.report_seat_failure(format!("create Mutator keyboard: {error}")),
            }
        }
        if capability == Capability::Touch {
            self.touch.acquire(queue_handle, &seat);
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            match self.seat_state.get_pointer(queue_handle, &seat) {
                Ok(pointer) => {
                    // The naming end belongs to this pointer alone, so it is
                    // made with it and released with it.
                    self.cursor_shape = Some(
                        self.cursor_shape_manager
                            .get_shape_device(&pointer, queue_handle),
                    );
                    self.pointer = Some(pointer);
                }
                Err(error) => self.report_seat_failure(format!("create Mutator pointer: {error}")),
            }
        }
    }

    fn remove_capability(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Touch {
            self.touch_seat_removed(&_seat);
        }
        if capability == Capability::Keyboard {
            self.keyboard_focus_lost();
            if let Some(keyboard) = self.keyboard.take() {
                keyboard.release();
            }
        }
        if capability == Capability::Pointer {
            self.touch_mouse_removed();
            if let Some(device) = self.cursor_shape.take() {
                device.destroy();
            }
            self.pointer_enter_serial = None;
            self.standing_cursor = None;
            if let Some(pointer) = self.pointer.take() {
                pointer.release();
            }
        }
    }

    fn remove_seat(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
    ) {
        if self.keyboard.as_ref().is_some_and(|keyboard| {
            keyboard
                .data::<KeyboardData<Self, ()>>()
                .is_some_and(|data| data.seat() == &_seat)
        }) {
            self.keyboard_focus_lost();
        }
        self.touch_seat_removed(&_seat);
        self.text_input.remove_seat(&_seat);
        self.reset_composition();
        // A removed seat takes its data device, and with it any selection
        // this window owned, along.
        self.data_device = None;
        self.copy_source = None;
        self.pending_picture_copy = None;
    }
}

impl Mutator {
    fn keyboard_focus_lost(&mut self) {
        self.drain_pointer_motion();
        self.stall_monitor
            .note_window_trigger(crate::stall_client::FrameTrigger::Keyboard);
        self.drain_international_input();
        self.cancel_touch();
        self.keyboard_focus = false;
        self.reset_composition();
        let _ = diagnostic_line("mutator_keyboard_focus focused=false\n".to_owned());
        // Focus loss stops delivering key releases to this window, so clear held keys and any
        // pending restart confirmation.
        self.held_key = None;
        if let Some(ring) = self.key_ring.as_mut() {
            ring.hold = None;
        }
        self.buttons.cancel();
        self.release_wishlist_press(true);
        self.cancel_flake_hunt_press();
        self.cancel_restart_confirmation();
        self.frames.invalidate();
    }
}

impl KeyboardHandler for Mutator {
    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &smithay_client_toolkit::reexports::client::protocol::wl_keyboard::WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }

    fn enter(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _serial: u32,
        _raw: &[u32],
        _keysyms: &[Keysym],
    ) {
        self.drain_pointer_motion();
        if self.window.wl_surface() == surface {
            self.stall_monitor
                .note_window_trigger(crate::stall_client::FrameTrigger::Keyboard);
            self.keyboard_focus = true;
            let _ = diagnostic_line("mutator_keyboard_focus focused=true\n".to_owned());
            // A window that has just taken the keyboard shows a solid caret
            // rather than whatever phase the blink happened to be in.
            self.restart_caret();
        }
    }

    fn leave(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _serial: u32,
    ) {
        if self.window.wl_surface() == surface {
            self.keyboard_focus_lost();
        }
    }

    fn press_key(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        let _event = seeddesk_ui::application_phase_span(seeddesk_ui::ApplicationPhase::Event);
        // A key acts on where the pointer is now, a selection swept so far
        // included, as it did when every pointer frame was handled at once.
        self.drain_pointer_motion();
        self.stall_monitor
            .note_window_trigger(crate::stall_client::FrameTrigger::Keyboard);
        self.last_input_serial = serial;
        self.last_input_seat = keyboard
            .data::<KeyboardData<Self, ()>>()
            .map(|data| data.seat().clone());
        self.hold_key(&event);
        self.handle_key(event);
    }

    fn release_key(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        let _operation = self.operation_span(Operation::KeyRelease);
        self.drain_pointer_motion();
        self.release_key_ring(&event);
        // Only the key that armed repeat ends it (other held keys may release first); flush due
        // repeats from the last UI turn before clearing it.
        self.release_held_key(&event);
    }

    fn update_modifiers(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        modifiers: Modifiers,
        _raw_modifiers: smithay_client_toolkit::seat::keyboard::RawModifiers,
        _layout: u32,
    ) {
        let _operation = self.operation_span(Operation::Modifiers);
        self.drain_pointer_motion();
        let held_before = self.modifiers.shift;
        self.modifiers = modifiers;
        // Cancel key repeat on modifier change so a held key never replays stale text from before
        // the modifier changed.
        self.held_key = None;
        // Shift toggles the Merge untested override, so redraw on Shift changes only when an
        // unreviewed candidate action is active (avoiding repaints while typing).
        if self.modifiers.shift != held_before
            && self.active_unreviewed_candidate_action().is_some()
        {
            self.frames.invalidate();
        }
    }

    fn update_repeat_info(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        info: RepeatInfo,
    ) {
        self.repeat_schedule = RepeatSchedule::from_info(info);
    }
}

impl PointerHandler for Mutator {
    fn pointer_frame(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let seat = pointer
            .data::<PointerData<()>>()
            .map(|data| data.seat().clone());
        self.native_pointer_input(seat, events);
    }
}

impl Mutator {
    pub(super) fn deliver_pointer_events(
        &mut self,
        seat: Option<wl_seat::WlSeat>,
        events: &[PointerEvent],
        native_pointer: bool,
    ) {
        let cursor_serial = self.pointer_enter_serial;
        if !native_pointer {
            self.pointer_enter_serial = None;
        }
        let _operation = self.operation_span(Operation::PointerFrame);
        let _event = seeddesk_ui::application_phase_span(seeddesk_ui::ApplicationPhase::Event);
        self.stall_monitor
            .note_window_trigger(crate::stall_client::FrameTrigger::Pointer);
        for event in events {
            let _appearance = self.card_appearance();
            let operation = match &event.kind {
                PointerEventKind::Motion { .. } => Operation::PointerMotion,
                PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => {
                    Operation::PointerButton
                }
                PointerEventKind::Axis { .. } => Operation::PointerScroll,
                _ => Operation::PointerFocus,
            };
            let _operation = self.operation_span(operation);
            if !seeddesk_ui::appearance::pointer_input(match &event.kind {
                PointerEventKind::Press { .. } => Some(true),
                PointerEventKind::Release { .. } => Some(false),
                _ => None,
            }) {
                continue;
            }
            if &event.surface != self.window.wl_surface() {
                continue;
            }
            // Any pointer press dismisses the hover chat-row card until the pointer rests on a row
            // again.
            if matches!(event.kind, PointerEventKind::Press { .. }) {
                self.dismiss_chat_row_card();
            }
            let mut event = event.clone();
            if let PointerEventKind::Axis {
                horizontal,
                vertical,
                ..
            } = &mut event.kind
            {
                (horizontal.discrete, horizontal.absolute) = self.wheel_scroll.horizontal(
                    horizontal.discrete,
                    horizontal.value120,
                    horizontal.absolute,
                );
                (vertical.discrete, vertical.absolute) = self.wheel_scroll.vertical(
                    vertical.discrete,
                    vertical.value120,
                    vertical.absolute,
                );
            }
            if self.question_pointer_blocked(event.position)
                && matches!(
                    event.kind,
                    PointerEventKind::Press { .. }
                        | PointerEventKind::Release { .. }
                        | PointerEventKind::Motion { .. }
                        | PointerEventKind::Axis { .. }
                )
            {
                self.buttons.cancel();
                self.end_pointer_drag(false);
                continue;
            }
            if !matches!(&event.kind, PointerEventKind::Motion { .. }) {
                self.drain_pointer_motion();
            }
            match &event.kind {
                PointerEventKind::Enter { serial } => {
                    // Wayland cursor naming requires the desktop's native enter serial and prior
                    // cursor asks do not survive Leave, so reset standing_cursor here.
                    if native_pointer {
                        self.pointer_enter_serial = Some(*serial);
                    }
                    self.standing_cursor = None;
                    self.update_pointer_position(Some(event.position));
                    let _ = diagnostic_line(format!(
                        "mutator_pointer_enter x={:.1} y={:.1}\n",
                        event.position.0, event.position.1
                    ));
                }
                PointerEventKind::Leave { .. } => {
                    // Clear pointer_enter_serial before subsequent Leave handling can request a
                    // cursor, as the desktop has already revoked pointer ownership.
                    self.pointer_enter_serial = None;
                    // The release ending a drag goes to whichever window gained focus, so end the
                    // drag here while preserving any swept selection or dropped chat.
                    self.end_pointer_drag(false);
                    self.buttons.cancel();
                    self.release_wishlist_press(true);
                    self.cancel_flake_hunt_press();
                    self.update_pointer_position(None);
                    let _ = diagnostic_line("mutator_pointer_leave\n".to_owned());
                }
                PointerEventKind::Motion { .. } => {
                    self.queue_pointer_motion(event.position);
                }
                PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                    self.update_pointer_position(Some(event.position));
                    // A press only the text selection had ends there: the
                    // window never saw it, so it sees no release either.
                    if self.shown_text_holds_undelivered_press() {
                        self.end_pointer_drag(true);
                        continue;
                    }
                    // Settle chat-row drag against the release's exact coordinate before
                    // hit-testing, as the last coalesced motion may still lie on the other side of
                    // a boundary.
                    if matches!(self.pointer_drag, Some(DragTarget::ChatRow(_))) {
                        self.handle_pointer_drag(event.position);
                    }
                    let target = self.click_target(event.position);
                    let released_over = self
                        .button_at(event.position)
                        .map(|target| self.named_press(target));
                    let link_drop = matches!(
                        self.pointer_drag,
                        Some(DragTarget::ChatRow(ChatDrag {
                            action: ChatDragAction::Link,
                            ..
                        }))
                    );
                    let accepted = target.is_none_or(|target| {
                        let guard = self.question_moved.get_mut();
                        let now = seeddesk_core::clock::behaviour();
                        // A link is picked up in the sidebar, so its drop
                        // need not match a press on the destination field.
                        // A recently displaced destination remains blocked.
                        guard.release(&target, now) || (link_drop && guard.enabled(&target, now))
                    });
                    if !accepted {
                        self.buttons.cancel();
                    }
                    // A press and a release on one chat's row are one click
                    // on that chat wherever the list has moved it since, so
                    // what it activates is found again by that chat.
                    let activated = self
                        .buttons
                        .release(released_over.as_ref())
                        .and_then(|pressed| self.pressed_target(&pressed));
                    self.end_pointer_drag(accepted);
                    if !self.release_flake_hunt_press(activated, event.position) {
                        if let Some(target) = activated {
                            self.handle_pointer_target(event.position, Some(target), false);
                        }
                    }
                    self.release_wishlist_press(false);
                    self.workers.manager_operations.pressed = None;
                    self.settle_held_lists();
                    // Emit mutator_pointer_release after all release work so the VM click primitive
                    // can fence gesture completion (kernel BTN_LEFT up does not prove client
                    // processing finished under host load).
                    let target_diagnostic = pointer_target_diagnostic(target);
                    let _ = diagnostic_line(format!(
                        "mutator_pointer_release x={:.1} y={:.1} target={target_diagnostic}\n",
                        event.position.0, event.position.1,
                    ));
                }
                PointerEventKind::Press {
                    button,
                    serial,
                    time,
                } if *button == BTN_LEFT => {
                    self.last_input_serial = *serial;
                    self.last_input_seat = seat.clone();
                    // Clear any prior text selection on press; with Alt held, a press on text
                    // belongs solely to selection and reaches no underlying control.
                    self.clear_shown_text_selection();
                    if self.press_shown_text_with_alt(event.position, *time) {
                        continue;
                    }
                    let target = self.click_target(event.position);
                    if target.is_some_and(|target| {
                        !self.header_allows(target)
                            || (super::accessibility::answers_a_marked_card(target)
                                && !self.card_presented())
                    }) {
                        self.buttons.cancel();
                        continue;
                    }
                    if !self
                        .question_moved
                        .get_mut()
                        .press(target.as_ref(), seeddesk_core::clock::behaviour())
                    {
                        self.buttons.cancel();
                        continue;
                    }
                    let target_diagnostic = pointer_target_diagnostic(target);
                    let _ = diagnostic_line(format!(
                        "mutator_pointer_press x={:.1} y={:.1} target={target_diagnostic}\n",
                        event.position.0, event.position.1,
                    ));
                    let draggable = if self.vm_screen_window.is_some() {
                        vm_screen_header_drag_area(self.width)
                            .contains(event.position.0, event.position.1)
                    } else {
                        header_drag_area(self.sidebar_width, self.width)
                            .contains(event.position.0, event.position.1)
                    };
                    let outcome = press_outcome(target, draggable);
                    let place = match outcome {
                        PressOutcome::TitleBar { .. } => PressPlace::TitleBar,
                        PressOutcome::Click => {
                            PressPlace::Target(target.map(|target| self.named_press(target)))
                        }
                    };
                    let double = completes_double_click(
                        self.last_press.as_ref(),
                        *time,
                        event.position,
                        &place,
                    );
                    // The first press of a double click here may have moved one of these
                    // under the pointer, so the second one presses none of them.
                    if matches!(
                        target,
                        Some(
                            ClickTarget::PreparedFleet(crate::PreparedControl::Start)
                                | ClickTarget::EditPrepared(_)
                                | ClickTarget::DeletePrepared(_)
                        )
                    ) && self.last_press.as_ref().is_some_and(|last| {
                        completes_double_click(Some(last), *time, event.position, &last.place)
                    }) {
                        self.last_press = None;
                        self.buttons.cancel();
                        continue;
                    }
                    // Reset last_press after a double-click so a third press starts a new gesture
                    // instead of re-completing or undoing the double-click.
                    self.last_press = (!double).then_some(PointerPress {
                        time: *time,
                        position: event.position,
                        place,
                    });
                    let button_target = target.filter(|target| target.is_button());
                    self.capture_flake_hunt_press(button_target, event.position);
                    self.workers.manager_operations.pressed =
                        button_target.map(|target| (target, self.drawn_manager_action(target)));
                    self.hold_wishlist_press(event.position);
                    let pressed = button_target.map(|target| self.named_press(target));
                    self.buttons.press(pressed);
                    if button_target.is_none() {
                        match outcome {
                            PressOutcome::TitleBar { cancels_picker } => {
                                if cancels_picker {
                                    self.close_picker();
                                }
                                self.press_title_bar(*serial, event.position, double);
                            }
                            PressOutcome::Click => {
                                let revision = self.frames.revision();
                                self.handle_pointer_target(event.position, target, double);
                                // What the window left alone selects text.
                                self.select_after_press(event.position, *time, target, revision);
                            }
                        }
                    }
                }
                PointerEventKind::Press { button, .. } => {
                    self.close_text_menu();
                    self.clear_shown_text_selection();
                    // Emit coordinates on every press so the VM layer can close the pointer loop
                    // over relative libinput adaptive acceleration.
                    let target = self.click_target(event.position);
                    let target_diagnostic = pointer_target_diagnostic(target);
                    let _ = diagnostic_line(format!(
                        "mutator_pointer_probe button={button} x={:.1} y={:.1} target={target_diagnostic}\n",
                        event.position.0, event.position.1
                    ));
                    if *button == BTN_RIGHT && self.vm_screen_window.is_none() {
                        // Account dropdowns only respond to primary clicks; any right-click
                        // dismisses them.
                        self.close_account_menu();
                        match secondary_press_action(target) {
                            SecondaryPress::CycleAttentionSilence => {
                                self.cycle_attention_silence();
                            }
                            SecondaryPress::Chat => {
                                self.close_wishlist_menu();
                                self.put_picture_menu_away_from(event.position);
                                self.put_handover_menu_away_from(event.position);
                                self.put_usage_menu_away_from(event.position);
                                if !self.open_usage_menu(event.position) {
                                    self.open_chat_menu(event.position);
                                }
                                if self.chat_menu.is_none() && self.active_usage_menu().is_none() {
                                    if let Some(text) = self.control_text_at(event.position) {
                                        self.open_text_menu(text, event.position);
                                    }
                                }
                            }
                            SecondaryPress::Wishlist(index) => {
                                self.open_wishlist_menu(index, event.position);
                            }
                            SecondaryPress::TranscriptPicture(key) => {
                                self.open_picture_menu(Some(key), event.position);
                            }
                            SecondaryPress::PictureViewer => {
                                self.open_picture_menu(None, event.position);
                            }
                            SecondaryPress::Handover(model) => {
                                self.open_handover_menu(model, event.position);
                            }
                        }
                    }
                }
                PointerEventKind::Axis {
                    horizontal,
                    vertical,
                    ..
                } => {
                    let rows = scroll_rows(vertical.discrete, vertical.absolute, vertical.stop);
                    let columns =
                        scroll_rows(horizontal.discrete, horizontal.absolute, horizontal.stop);
                    // Emit axis diagnostics so the VM layer can prove real wheel input reached the
                    // client even when a scroll causes no visual change or silent focus loss.
                    let _ = diagnostic_line(format!(
                        "mutator_pointer_axis rows={rows} columns={columns} x={:.1} y={:.1}\n",
                        event.position.0, event.position.1
                    ));
                    if self.vm_screen_window.is_some() {
                        // The guest picture is deliberately not an input
                        // surface. A wheel here is as inert as a click there.
                    } else if self.active_pending_prepared_chat().is_some()
                        && event.position.0 >= f64::from(self.sidebar_width)
                    {
                        self.scroll_band(
                            ScrollBand::PreparedChat,
                            i64::from(rows.saturating_mul(seeddesk_ui::appearance::metric(36))),
                        );
                    } else if self.pending_flake_sign_off.is_some() {
                        self.scroll_band(
                            ScrollBand::FlakeSignOff,
                            i64::from(rows.saturating_mul(seeddesk_ui::appearance::metric(36))),
                        );
                    } else if self.window_question.is_some() {
                        self.scroll_band(
                            ScrollBand::WindowQuestion,
                            i64::from(rows.saturating_mul(seeddesk_ui::appearance::metric(36))),
                        );
                    } else if self.keep_going_dialog.is_some() {
                        // The modal goal card blocks background scrolling; only wheel events over
                        // its goal field scroll.
                        self.wheel_keep_going_goal(event.position, rows);
                    } else if self
                        .chat_settings_pi_model_list_layout()
                        .is_some_and(|layout| {
                            layout.card.contains(event.position.0, event.position.1)
                        })
                    {
                        self.scroll_pi_model_list(
                            PiModelPlace::ChatSettings,
                            isize::try_from(rows).unwrap_or(0),
                        );
                    } else if self.active_chat_settings_menu().is_some() {
                        self.scroll_chat_settings(
                            rows.saturating_mul(seeddesk_ui::appearance::metric(36)),
                        );
                    } else if self.picker_pi_model_list_layout().is_some_and(|layout| {
                        layout.card.contains(event.position.0, event.position.1)
                    }) {
                        self.scroll_pi_model_list(
                            PiModelPlace::Picker,
                            isize::try_from(rows).unwrap_or(0),
                        );
                    } else if event.position.0 < f64::from(self.sidebar_width) {
                        // Keep sidebar scrolling active while a picker is open (placed before
                        // picker.is_none() to match sidebar clickability).
                        self.scroll_sidebar(rows);
                    } else if matches!(
                        self.template_dialog.as_ref(),
                        Some(TemplateDialog::Choosing { .. })
                    ) {
                        if self
                            .template_message_scrollbar()
                            .is_some_and(|bar| bar.thumb().is_some())
                            && self.template_message_layout().is_some_and(|layout| {
                                layout.pane.contains(event.position.0, event.position.1)
                            })
                        {
                            self.scroll_template_message(rows);
                        } else {
                            self.move_template_choice(rows);
                        }
                    } else if self.content_viewport().is_some()
                        && self.chat_search_layout().is_some_and(|layout| {
                            layout.list.contains(event.position.0, event.position.1)
                        })
                    {
                        self.wheel_chat_search(rows);
                    } else if self.content_viewport().is_some_and(|layout| {
                        layout.viewport.contains(event.position.0, event.position.1)
                    }) {
                        let before = self.content_surface_scroll;
                        self.scroll_content_surface(
                            rows.saturating_mul(seeddesk_ui::appearance::metric(36)),
                        );
                        if before == self.content_surface_scroll {
                            if self.settings_open {
                                self.scroll_settings(rows);
                            } else if self.chat_search.is_some() {
                                self.wheel_chat_search(rows);
                            } else if self.flake_hunt.is_some() {
                                self.wheel_flake_hunt(rows, event.position);
                            } else if self.test_jobs.is_some() {
                                self.scroll_test_jobs(rows);
                            } else if self.wishlist.is_some() {
                                self.scroll_wishlist(rows);
                            } else if self.manager_open {
                                self.wheel_merge_manager(event.position, rows);
                            }
                        }
                    } else if self.chat_search.is_some()
                        && self.picker.is_none()
                        && event.position.0 >= f64::from(self.sidebar_width)
                    {
                        self.wheel_chat_search(rows);
                    } else if self.flake_hunt.is_some()
                        && self.picker.is_none()
                        && event.position.0 >= f64::from(self.sidebar_width)
                    {
                        self.wheel_flake_hunt(rows, event.position);
                    } else if self.release_gate_open
                        && self.picker.is_none()
                        && event.position.0 >= f64::from(self.sidebar_width)
                    {
                        self.scroll_release_gate(rows);
                    } else if self.wishlist.is_some()
                        && self.picker.is_none()
                        && event.position.0 >= f64::from(self.sidebar_width)
                    {
                        self.scroll_wishlist(rows);
                    } else if self.test_jobs.is_some()
                        && self.picker.is_none()
                        && event.position.0 >= f64::from(self.sidebar_width)
                    {
                        self.scroll_test_jobs(rows);
                    } else if self.template_dialog.is_some() {
                        // The save-name card has one field and no scrolling
                        // content; its shade keeps the conversation still.
                    } else if self.review_pr.is_none()
                        && self.over_quarantine_details(event.position)
                    {
                        self.scroll_quarantine_details(
                            rows.saturating_mul(QUARANTINE_DETAILS_WHEEL_ROWS),
                        );
                    } else if self
                        .plain_transcript_band()
                        .is_some_and(|area| area.contains(event.position.0, event.position.1))
                    {
                        self.scroll_transcript(rows);
                    } else if self.question_viewport().is_some_and(|layout| {
                        layout.extra > 0
                            && layout.viewport.contains(event.position.0, event.position.1)
                    }) {
                        let before = self.question_upper_scroll;
                        self.scroll_question_upper(
                            rows.saturating_mul(seeddesk_ui::appearance::metric(36)),
                        );
                        if self.question_upper_scroll == before {
                            if self.question_sheet_at(event.position) {
                                self.scroll_questions(rows);
                            } else if self.question_footer_at(event.position) {
                                self.scroll_question_footer(rows);
                            }
                        }
                    } else if self.question_sheet_at(event.position) {
                        self.scroll_questions(rows);
                    } else if self.question_footer_at(event.position) {
                        self.scroll_question_footer(rows);
                    } else if self.active_flake_gate().is_some() {
                        self.scroll_flake_gate(rows.saturating_mul(FLAKE_GATE_WHEEL_ROWS));
                    } else if self.plan_view_open() {
                        self.scroll_plan_view(rows.saturating_mul(crate::PLAN_VIEW_WHEEL_ROWS));
                    } else if self.changed_files_open() {
                        self.scroll_changed_files(rows.saturating_mul(CHANGED_FILES_WHEEL_ROWS));
                    } else if self.picture_viewer_open() {
                        // The complete image is fitted whole, so there is
                        // nothing in this card for a wheel to move.
                    } else if self.review_pr.is_some() {
                        // The Review PR… card shades the whole window and has
                        // nothing behind its fields for a wheel to move.
                    } else if self.new_app.is_some() {
                        // While new_app is open, wheel events only scroll its location list or
                        // description; elsewhere they are swallowed so background content stays
                        // fixed.
                        if self.new_app_location_list_layout().is_some_and(|layout| {
                            layout.card.contains(event.position.0, event.position.1)
                        }) {
                            self.scroll_new_app_location_list(isize::try_from(rows).unwrap_or(0));
                        } else if self.picker_layout().form.is_some_and(|form| {
                            form.description
                                .contains(event.position.0, event.position.1)
                        }) {
                            self.scroll_new_app_description(
                                rows.saturating_mul(NEW_APP_DESCRIPTION_WHEEL_LINES),
                            );
                        }
                    } else if self.picker.is_none() {
                        // What the picker shades does not scroll underneath it.
                        if self.manager_open {
                            if self.manager_detail.is_some() {
                                self.scroll_manager_detail(
                                    rows.saturating_mul(MANAGER_DETAIL_WHEEL_LINES),
                                );
                            } else {
                                self.wheel_merge_manager(event.position, rows);
                            }
                        } else if self.settings_open {
                            self.scroll_settings(rows);
                        } else if matches!(
                            self.click_target(event.position),
                            Some(ClickTarget::MessageField)
                        ) && self.field_scrolls()
                        {
                            // Scroll an overflowing draft field in place, but pass the wheel
                            // through to the conversation behind it when the field does not scroll.
                            self.scroll_message_field(rows.saturating_mul(INPUT_WHEEL_ROWS));
                        } else if self.multi_selection_shown() {
                            self.scroll_pane(
                                event.position,
                                rows.saturating_mul(transcript_wheel_step()),
                            );
                        } else {
                            self.scroll_transcript(rows.saturating_mul(transcript_wheel_step()));
                        }
                    }
                }
                _ => {}
            }
        }
        if !native_pointer {
            self.pointer_enter_serial = cursor_serial;
        }
        // The newest motion stays queued until the dispatch pass that
        // delivered this frame ends (`dispatch_events`), so the frames a
        // window that fell behind finds waiting cost one hover, not one each.
    }
}

impl ShmHandler for Mutator {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Mutator {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState, SeatState];
}

impl Mutator {
    /// Negotiate one standard local-file drag against the visible chat under
    /// it. Copy is the only action Mutator offers: attaching context must
    /// never move or remove the file in the File Explorer.
    fn negotiate_file_drop(&mut self, data_device: &WlDataDevice, position: (f64, f64)) {
        let Some(offer) = self
            .data_device
            .as_ref()
            .filter(|device| device.inner() == data_device)
            .and_then(|device| device.data().drag_offer())
        else {
            self.file_drop_target = None;
            return;
        };
        let on_main_surface = offer.surface == *self.window.wl_surface();
        let offers_file = offer.with_mime_types(|mime_types| {
            mime_types
                .iter()
                .any(|mime| mime == crate::FILE_DROP_MIME_TYPE)
        });
        // wl_data_offer <v3 has no action event (implicit Copy), so empty source_actions means
        // Copy.
        let source_can_copy =
            offer.source_actions.is_empty() || offer.source_actions.contains(DndAction::Copy);
        let target = if on_main_surface && offers_file && source_can_copy {
            self.file_drop_chat_at(position)
        } else {
            None
        };
        if target.is_some() {
            offer.accept_mime_type(offer.serial, Some(crate::FILE_DROP_MIME_TYPE.to_owned()));
            offer.set_actions(DndAction::Copy, DndAction::Copy);
        } else {
            offer.accept_mime_type(offer.serial, None);
            offer.set_actions(DndAction::empty(), DndAction::empty());
        }
        if target != self.file_drop_target {
            let _ = diagnostic_line(format!(
                "mutator_file_drop_target accepted={}\n",
                target.is_some()
            ));
            self.file_drop_target = target;
        }
    }
}

impl DataDeviceHandler for Mutator {
    // The selection is read lazily when a paste asks for it, while a standard
    // URI-list drag is negotiated as a Copy over the visible conversation.
    fn enter(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        data_device: &WlDataDevice,
        x: f64,
        y: f64,
        _surface: &wl_surface::WlSurface,
    ) {
        self.negotiate_file_drop(data_device, (x, y));
    }

    fn leave(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _data_device: &WlDataDevice,
    ) {
        self.file_drop_target = None;
    }

    fn motion(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        data_device: &WlDataDevice,
        x: f64,
        y: f64,
    ) {
        self.negotiate_file_drop(data_device, (x, y));
    }

    fn selection(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _data_device: &WlDataDevice,
    ) {
    }

    fn drop_performed(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        data_device: &WlDataDevice,
    ) {
        let offer = self
            .data_device
            .as_ref()
            .filter(|device| device.inner() == data_device)
            .and_then(|device| device.data().drag_offer());
        if let Some(offer) = offer {
            self.begin_file_drop(offer);
        } else {
            self.file_drop_target = None;
        }
    }
}

fn spawn_clipboard_writer(
    mut file: impl Write + Send + 'static,
    content: ClipboardSource,
    mime: String,
) -> io::Result<thread::JoinHandle<io::Result<()>>> {
    thread::Builder::new()
        .name("mutator-clipboard-writer".to_owned())
        .spawn(move || file.write_all(content.bytes_for_mime(&mime)))
}

impl DataSourceHandler for Mutator {
    fn accept_mime(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _source: &WlDataSource,
        _mime: Option<String>,
    ) {
    }

    /// Write clipboard bytes on a worker thread so a slow pasting client never stalls the event
    /// loop; drop the pipe fd unserved to decline unowned or unoffered MIME requests per protocol.
    fn send_request(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        source: &WlDataSource,
        mime: String,
        fd: WritePipe,
    ) {
        let Some((owned, content)) = &self.copy_source else {
            return;
        };
        if owned.inner() != source || !content.mime_types().contains(&mime.as_str()) {
            return;
        }
        let content = content.clone();
        let _ = diagnostic_line(format!(
            "mutator_clipboard_serve mime={mime} bytes={}\n",
            content.bytes_for_mime(&mime).len()
        ));
        // The descriptor moves into the file the thread writes and closes,
        // through the same owning conversion a read uses.
        let file = File::from(OwnedFd::from(fd));
        if let Err(error) = spawn_clipboard_writer(file, content, mime) {
            let _ = diagnostic_line(format!(
                "mutator_clipboard_serve_failed reason={}\n",
                serde_json::to_string(&error.to_string()).unwrap_or_default()
            ));
        }
    }

    fn cancelled(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        source: &WlDataSource,
    ) {
        if self
            .copy_source
            .as_ref()
            .is_some_and(|(owned, _)| owned.inner() == source)
        {
            self.copy_source = None;
            self.pending_picture_copy = None;
        }
        source.destroy();
    }

    fn dnd_dropped(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _source: &WlDataSource,
    ) {
    }

    fn dnd_finished(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _source: &WlDataSource,
    ) {
    }

    fn action(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _source: &WlDataSource,
        _action: DndAction,
    ) {
    }
}

impl DataOfferHandler for Mutator {
    fn source_actions(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        offer: &mut DragOffer,
        actions: DndAction,
    ) {
        if !actions.contains(DndAction::Copy) {
            offer.accept_mime_type(offer.serial, None);
            offer.set_actions(DndAction::empty(), DndAction::empty());
            self.file_drop_target = None;
        }
    }

    fn selected_action(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        offer: &mut DragOffer,
        actions: DndAction,
    ) {
        if actions != DndAction::Copy {
            offer.accept_mime_type(offer.serial, None);
            self.file_drop_target = None;
        }
    }
}

impl ActivationHandler for Mutator {
    /// Which pending separate window the token was asked for.
    type RequestUdata = u64;

    fn new_token(&mut self, token: String, data: &ActivationRequestData<Self::RequestUdata>) {
        self.start_pending_launch(data.udata, token);
    }
}

smithay_client_toolkit::delegate_dispatch2!(Mutator);
delegate_registry!(Mutator);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;
    use crate::Color;
    use crate::ProviderActivityBlockKey;

    #[test]
    fn an_activity_target_keeps_its_stable_diagnostic_name_and_exact_ordinal() {
        let target = ClickTarget::ToggleProviderActivity(ProviderActivityBlockKey {
            after_transcript_ordinal: 7,
        });
        assert_eq!(
            pointer_target_diagnostic(Some(target)),
            "Some(ToggleProviderActivity) activity_after_transcript_ordinal=7"
        );
        assert_eq!(
            pointer_target_diagnostic(Some(ClickTarget::NewChat)),
            "Some(NewChat)"
        );
    }

    #[test]
    fn every_advertised_text_format_is_served_while_the_others_are_outstanding() {
        struct HeldWriter {
            gate: Arc<std::sync::Barrier>,
            bytes: Arc<std::sync::Mutex<Vec<u8>>>,
        }
        impl Write for HeldWriter {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.gate.wait();
                self.bytes.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let content = ClipboardSource::Text(Arc::new("retained clipboard text ".repeat(64 * 1024)));
        let gate = Arc::new(std::sync::Barrier::new(content.mime_types().len() + 1));
        let mut transfers = Vec::new();
        for _ in content.mime_types() {
            let bytes = Arc::new(std::sync::Mutex::new(Vec::new()));
            let writer = HeldWriter {
                gate: Arc::clone(&gate),
                bytes: Arc::clone(&bytes),
            };
            transfers.push((
                spawn_clipboard_writer(writer, content.clone(), "text/plain".to_owned()).unwrap(),
                bytes,
            ));
        }
        gate.wait();
        for (writer, bytes) in transfers {
            writer.join().unwrap().unwrap();
            assert_eq!(bytes.lock().unwrap().as_slice(), content.bytes());
        }
    }

    #[test]
    fn a_watched_screen_keeps_its_shape_inside_its_window() {
        let layout = vm_screen_layout(INITIAL_WIDTH, INITIAL_HEIGHT);
        assert!(layout.picture.width > 0 && layout.picture.height > 0);
        assert!(
            layout.picture.y >= vm_screen_header_height(),
            "the picture must start below the title band"
        );
        assert_eq!(
            layout.picture.y + layout.picture.height,
            layout.window.y + layout.window.height - VM_SCREEN_PADDING,
            "no row under the picture is held back for a line about it"
        );

        let guest = Thumbnail::new(1280, 800, Vec::new());
        let drawn = layout.fitted_picture(&guest).unwrap();
        assert!(drawn.width <= layout.picture.width && drawn.height <= layout.picture.height);
        // A desktop stretched to another shape is a desktop whose layout
        // cannot be judged, so the drawn box keeps the guest's own ratio to
        // within the rounding one pixel of it costs.
        let expected_height = drawn.width * 800 / 1280;
        assert!(
            (drawn.height - expected_height).abs() <= 1,
            "{drawn:?} is not the shape of a 1280x800 guest"
        );
        assert!(
            drawn.x >= layout.picture.x
                && drawn.y >= layout.picture.y
                && drawn.x + drawn.width <= layout.picture.x + layout.picture.width
                && drawn.y + drawn.height <= layout.picture.y + layout.picture.height,
            "the drawn picture must stand inside the box the window gives it"
        );
        assert_eq!(
            drawn.x - layout.picture.x,
            layout.picture.x + layout.picture.width - (drawn.x + drawn.width),
        );

        // A window too small to hold anything reports that rather than a
        // negative box.
        let tiny = vm_screen_layout(240, 60);
        assert!(tiny.picture.height == 0 || tiny.fitted_picture(&guest).is_some());
    }

    #[test]
    fn the_vm_viewer_title_band_is_its_independent_drag_handle() {
        let bar = vm_screen_header_drag_area(INITIAL_WIDTH);
        assert!(bar.contains(24.0, 40.0));
        assert!(
            !bar.contains(24.0, f64::from(vm_screen_header_height())),
            "the guest picture must not drag the viewer"
        );
        assert_eq!(
            press_outcome(None, true),
            PressOutcome::TitleBar {
                cancels_picker: false
            }
        );

        // The viewer's own controls stand in that title band but keep their
        // window actions rather than turning into a move gesture.
        let close = window_control_area(INITIAL_WIDTH, WindowControl::Close);
        assert!(bar.contains(f64::from(close.x + 1), f64::from(close.y + 1)));
        assert_eq!(
            press_outcome(Some(ClickTarget::WindowControl(WindowControl::Close)), true),
            PressOutcome::Click
        );
    }

    #[test]
    fn a_notice_stands_over_the_bottom_of_the_picture_without_moving_it() {
        let layout = vm_screen_layout(INITIAL_WIDTH, INITIAL_HEIGHT);
        let short = layout.notice(120).unwrap();
        assert!(short.x > layout.picture.x && short.y > layout.picture.y);
        assert!(short.x + short.width < layout.picture.x + layout.picture.width);
        assert!(short.y + short.height < layout.picture.y + layout.picture.height);
        assert!(
            short.y > layout.picture.y + layout.picture.height / 2,
            "{short:?} does not stand along the bottom of {:?}",
            layout.picture
        );
        assert_eq!(
            short.x - layout.picture.x,
            layout.picture.x + layout.picture.width - (short.x + short.width),
        );
        assert!(short.width < layout.picture.width / 2);
        let long = layout.notice(i32::MAX).unwrap();
        assert!(long.x > layout.picture.x);
        assert!(long.x + long.width < layout.picture.x + layout.picture.width);
        assert_eq!(
            layout.picture,
            vm_screen_layout(INITIAL_WIDTH, INITIAL_HEIGHT).picture
        );
        assert!(vm_screen_layout(240, 60).notice(120).is_none());
    }

    #[test]
    fn a_conversation_that_fits_cannot_be_scrolled() {
        let layout = layout_from(&[120]);

        assert_eq!(layout.maximum_scroll(), 0);
        assert_eq!(layout.offset_from_end(TranscriptScroll::Newest), 0);
        assert_eq!(
            layout.scrolled(TranscriptScroll::Newest, -transcript_wheel_step()),
            TranscriptScroll::Newest,
            "there is nothing above a conversation that fits its band"
        );
    }

    #[test]
    fn scrolling_stops_at_the_first_message_and_resumes_following_at_the_last() {
        let (content_top, chat_bottom) = band();
        let height = 400;
        let layout = layout_from(&[height; 4]);
        let maximum = layout.maximum_scroll();
        assert_eq!(maximum, height * 4 - (chat_bottom - content_top));

        let mut scroll = TranscriptScroll::Newest;
        for _ in 0..1000 {
            scroll = layout.scrolled(scroll, -transcript_wheel_step());
        }
        assert_eq!(
            scroll,
            TranscriptEnd::Top.scroll(),
            "scrolling back must stop at the first message"
        );

        scroll = layout.scrolled(scroll, transcript_wheel_step());
        assert_eq!(
            scroll,
            TranscriptScroll::Held {
                message: 0,
                pixels: transcript_wheel_step()
            }
        );
        for _ in 0..1000 {
            scroll = layout.scrolled(scroll, transcript_wheel_step());
        }
        assert_eq!(
            scroll,
            TranscriptScroll::Newest,
            "scrolling to the end must follow the conversation again"
        );
    }

    #[test]
    fn a_page_is_a_band_of_conversation_with_an_overlap() {
        let (band_top, band_bottom) = band();
        let page = transcript_page(
            i32::try_from(INITIAL_HEIGHT).unwrap(),
            content_top(),
            false,
            1,
        );

        assert!(page > 0 && page < band_bottom - band_top);
        assert_eq!(page, band_bottom - band_top - message_line_height() * 2);
        assert!(
            transcript_page(120, content_top(), false, 1) > 0,
            "even a window with no room for the band must move by a whole line"
        );
    }

    #[test]
    fn the_chat_menu_opens_where_it_was_asked_for_and_never_off_the_window() {
        let menu = |x: i32, y: i32| ChatMenu {
            text: None,
            chat: "the-chat".to_owned(),
            targets: vec!["the-chat".to_owned()],
            disabled: Vec::new(),
            lengths_open: false,
            at: (x, y),
            items: chat_menu_items(
                ChatAgent::chosen(AgentModel::CodexSol),
                false,
                false,
                false,
                false,
                false,
                false,
            ),
        };

        let card = chat_menu_layout(&menu(60, 120), INITIAL_WIDTH, INITIAL_HEIGHT).card;
        assert_eq!((card.x, card.y), (60, 120));
        assert_eq!(card.width, chat_menu_width());

        let width = i32::try_from(INITIAL_WIDTH).unwrap();
        let height = i32::try_from(INITIAL_HEIGHT).unwrap();
        let cornered =
            chat_menu_layout(&menu(width - 2, height - 2), INITIAL_WIDTH, INITIAL_HEIGHT).card;
        assert_eq!(cornered.x + cornered.width, width - CHAT_MENU_MARGIN);
        assert_eq!(cornered.y + cornered.height, height - CHAT_MENU_MARGIN);

        let hugging = chat_menu_layout(&menu(0, 0), INITIAL_WIDTH, INITIAL_HEIGHT).card;
        assert_eq!((hugging.x, hugging.y), (CHAT_MENU_MARGIN, CHAT_MENU_MARGIN));

        // Even on tiny windows, clamp card and item dimensions positive (>= 2) because rounded
        // rectangles with negative width cannot be drawn.
        for (tiny_width, tiny_height) in [(1, 1), (8, 8), (20, 40)] {
            let layout = chat_menu_layout(&menu(400, 400), tiny_width, tiny_height);
            assert!(layout.card.width >= 2 && layout.card.height >= 2);
            for (_, area) in layout.items {
                assert!(area.width >= 1 && area.height >= 1);
            }
        }
    }

    #[test]
    fn the_open_chat_menu_answers_every_press_in_the_window() {
        let menu = ChatMenu {
            text: None,
            chat: "the-chat".to_owned(),
            targets: vec!["the-chat".to_owned()],
            disabled: Vec::new(),
            lengths_open: false,
            at: (60, 120),
            items: chat_menu_items(
                ChatAgent::chosen(AgentModel::CodexSol),
                false,
                false,
                false,
                false,
                false,
                false,
            ),
        };
        let layout = chat_menu_layout(&menu, INITIAL_WIDTH, INITIAL_HEIGHT);
        assert_eq!(
            layout
                .items
                .iter()
                .map(|(item, _)| *item)
                .collect::<Vec<_>>(),
            [
                ChatMenuItem::Rename,
                ChatMenuItem::Duplicate,
                ChatMenuItem::BrowseAsAgent,
                ChatMenuItem::ToMixed,
                ChatMenuItem::Merge(MergeSource::Canonical),
                ChatMenuItem::Merge(MergeSource::Integration),
                ChatMenuItem::Priority(true),
                ChatMenuItem::Queue(true),
                ChatMenuItem::AutoMerge(true),
                ChatMenuItem::KeepWorktree(true),
                ChatMenuItem::Done(true),
                ChatMenuItem::Excuse,
            ],
            "what has landed is offered above what is still on its way, then where the chat \
             stands when the host is busy, and the reader's own note about it below all of it"
        );
        assert_eq!(
            chat_menu_items(ChatAgent::Mixed, false, false, false, false, false, false),
            [
                ChatMenuItem::Rename,
                ChatMenuItem::Duplicate,
                ChatMenuItem::BrowseAsAgent,
                ChatMenuItem::Merge(MergeSource::Canonical),
                ChatMenuItem::Merge(MergeSource::Integration),
                ChatMenuItem::Priority(true),
                ChatMenuItem::Queue(true),
                ChatMenuItem::AutoMerge(true),
                ChatMenuItem::KeepWorktree(true),
                ChatMenuItem::Done(true),
                ChatMenuItem::Excuse,
            ],
            "a chat every model already answers is offered no row that would refuse"
        );

        for (item, area) in layout.items.iter().copied() {
            let middle = (
                f64::from(area.x + area.width / 2),
                f64::from(area.y + area.height / 2),
            );
            assert_eq!(
                chat_menu_press(&menu, middle, INITIAL_WIDTH, INITIAL_HEIGHT),
                ClickTarget::ChatMenu(item)
            );
        }
        let (_, first) = layout.items[0];
        let (_, second) = layout.items[1];
        assert_eq!(second.y, first.y + first.height, "the rows stack flush");
        assert!(
            second.y + second.height + CHAT_MENU_PADDING <= layout.card.y + layout.card.height,
            "the last row ends inside the card it stands in"
        );
        // Card padding is inert; clicks anywhere outside the card (including sidebar rows and the
        // (+) button, unlike other popups) only dismiss the chat menu.
        assert_eq!(
            chat_menu_press(
                &menu,
                (f64::from(layout.card.x + 1), f64::from(layout.card.y + 1)),
                INITIAL_WIDTH,
                INITIAL_HEIGHT,
            ),
            ClickTarget::CloseChatMenu
        );
        assert_eq!(
            chat_menu_press(&menu, (40.0, 30.0), INITIAL_WIDTH, INITIAL_HEIGHT),
            ClickTarget::CloseChatMenu
        );
        assert_eq!(
            chat_menu_press(
                &menu,
                (40.0, f64::from(chat_list_top(false) + 10)),
                INITIAL_WIDTH,
                INITIAL_HEIGHT,
            ),
            ClickTarget::CloseChatMenu
        );
        // Nothing a pointer can report is allowed to index the layout out of
        // its own card.
        assert_eq!(
            chat_menu_press(
                &menu,
                (f64::NAN, f64::INFINITY),
                INITIAL_WIDTH,
                INITIAL_HEIGHT,
            ),
            ClickTarget::CloseChatMenu
        );
    }

    #[test]
    fn a_taller_window_pulls_a_bottom_scrolled_chat_list_back_into_range() {
        let listed: usize = 40;
        let short = INITIAL_HEIGHT;
        let tall = INITIAL_HEIGHT.saturating_mul(2);
        let short_capacity = sidebar_chat_capacity(short, false);
        let tall_capacity = sidebar_chat_capacity(tall, false);
        assert!(
            tall_capacity > short_capacity,
            "doubling the window must admit more chat rows"
        );
        let scrolled_to_end = listed.saturating_sub(short_capacity);
        let after_grow = clamped_sidebar_first_visible(scrolled_to_end, listed, tall, false);
        assert_eq!(
            after_grow,
            listed.saturating_sub(tall_capacity),
            "maximize after an end-scroll must reveal earlier chats instead of blank rows"
        );
        assert!(
            after_grow < scrolled_to_end,
            "the first visible row has to move up when capacity grows"
        );
        assert_eq!(
            clamped_sidebar_first_visible(scrolled_to_end, listed, short, false),
            scrolled_to_end,
            "the same end-scroll stays put while the window stays short"
        );
    }

    #[test]
    fn each_window_control_answers_only_its_own_square() {
        for control in WindowControl::ALL {
            let area = window_control_area(INITIAL_WIDTH, control);
            let center = (
                f64::from(area.x + area.width / 2),
                f64::from(area.y + area.height / 2),
            );
            assert_eq!(window_control_at(center, INITIAL_WIDTH), Some(control));
            assert_eq!(
                window_control_at((f64::from(area.x) - 1.0, center.1), INITIAL_WIDTH),
                None,
                "the gap left of a control belongs to neither of its neighbours"
            );
            assert_eq!(
                window_control_at((f64::from(area.x), center.1), INITIAL_WIDTH),
                Some(control),
                "a control answers from its own left edge on"
            );
            assert_eq!(
                window_control_at(
                    (center.0, f64::from(area.y + area.height) + 1.0),
                    INITIAL_WIDTH
                ),
                None,
                "the title bar beneath a control is the drag handle again"
            );
        }
        assert_eq!(
            window_control_at((f64::NAN, 12.0), INITIAL_WIDTH),
            None,
            "a position that is no position hits nothing"
        );
    }

    #[test]
    fn the_control_glyphs_are_drawn_where_the_control_is() {
        let area = window_control_area(INITIAL_WIDTH, WindowControl::Close);
        let center_x = area.x as f32 + area.width as f32 / 2.0;
        let center_y = area.y as f32 + area.height as f32 / 2.0;
        let half = WINDOW_CONTROL_GLYPH / 2.0;
        let stroke = |x: f32, y: f32| {
            segment_distance(
                x,
                y,
                (center_x - half, center_y - half),
                (center_x + half, center_y + half),
                WINDOW_CONTROL_STROKE,
            )
        };
        assert!(stroke(center_x, center_y) < 0.0);
        assert!(stroke(center_x - half, center_y - half) < 0.0);
        assert!(stroke(center_x + half, center_y + half) < 0.0);
        assert!(
            stroke(center_x - half, center_y + half) > 0.0,
            "one stroke of the cross is not the other"
        );
        assert!(stroke(f64::from(area.x) as f32, center_y) > 0.0);

        let outline = |x: f32, y: f32| {
            outline_distance(x, y, center_x, center_y, half, WINDOW_CONTROL_STROKE)
        };
        assert!(outline(center_x, center_y - half) < 0.0);
        assert!(outline(center_x - half, center_y) < 0.0);
        assert!(
            outline(center_x, center_y) > 0.0,
            "a window outline is not a filled square"
        );
        assert!(outline(center_x, center_y - half * 3.0) > 0.0);
    }

    #[test]
    fn the_attention_sign_is_a_triangle_carrying_an_exclamation_mark() {
        let area = attention_badge_area(INITIAL_WIDTH);
        let center_x = area.x as f32 + area.width as f32 / 2.0;
        let center_y = area.y as f32 + area.height as f32 / 2.0;
        let sign = |x: f32, y: f32| {
            triangle_distance(
                x,
                y,
                [
                    (center_x, center_y - ATTENTION_SIGN_HALF_HEIGHT),
                    (
                        center_x - ATTENTION_SIGN_HALF_WIDTH,
                        center_y + ATTENTION_SIGN_HALF_HEIGHT,
                    ),
                    (
                        center_x + ATTENTION_SIGN_HALF_WIDTH,
                        center_y + ATTENTION_SIGN_HALF_HEIGHT,
                    ),
                ],
            ) - attention_sign_corner()
        };
        let mark = |x: f32, y: f32| {
            segment_distance(
                x,
                y,
                (center_x, center_y + ATTENTION_MARK_TOP),
                (center_x, center_y + ATTENTION_MARK_BOTTOM),
                ATTENTION_MARK_HALF_THICKNESS,
            )
            .min(circle_distance(
                x,
                y,
                center_x,
                center_y + ATTENTION_MARK_DOT_DROP,
                attention_mark_dot_radius(),
            ))
        };
        assert!(sign(center_x, center_y + ATTENTION_SIGN_HALF_HEIGHT) < 0.0);
        assert!(sign(center_x, center_y - ATTENTION_SIGN_HALF_HEIGHT) < 0.0);
        assert!(
            sign(
                center_x - ATTENTION_SIGN_HALF_WIDTH,
                center_y - ATTENTION_SIGN_HALF_HEIGHT
            ) > 0.0,
            "the sign is a triangle, not the square it is drawn in"
        );
        // The whole sign stays inside its square, which is what `blend_shape`
        // is given as the shape's bounds.
        for (x, y) in [
            (f64::from(area.x) as f32, center_y),
            (f64::from(area.x + area.width) as f32, center_y),
            (center_x, f64::from(area.y) as f32),
            (center_x, f64::from(area.y + area.height) as f32),
        ] {
            assert!(sign(x, y) > 0.0, "the sign is drawn inside its own square");
        }
        assert!(mark(center_x, center_y + ATTENTION_MARK_TOP) < 0.0);
        assert!(mark(center_x, center_y + ATTENTION_MARK_BOTTOM) < 0.0);
        assert!(mark(center_x, center_y + ATTENTION_MARK_DOT_DROP) < 0.0);
        assert!(
            mark(
                center_x,
                center_y + (ATTENTION_MARK_BOTTOM + ATTENTION_MARK_DOT_DROP) / 2.0
            ) > 0.0,
            "the dot stands clear of the bar, which is what makes the mark an exclamation"
        );
        for offset in [
            ATTENTION_MARK_TOP,
            ATTENTION_MARK_BOTTOM,
            ATTENTION_MARK_DOT_DROP,
        ] {
            for side in [-1.0, 1.0] {
                let edge = ATTENTION_MARK_HALF_THICKNESS.max(attention_mark_dot_radius());
                assert!(
                    sign(center_x + side * edge, center_y + offset) < 0.0,
                    "every part of the mark is surrounded by the sign it is cut out of"
                );
            }
        }
    }

    fn drawn_attention_badge(sign: AttentionSign) -> Vec<Vec<(u8, u8, u8)>> {
        let width = i32::try_from(INITIAL_WIDTH).unwrap();
        let height = header_height(crate::DEFAULT_SIDEBAR_WIDTH, crate::INITIAL_WIDTH);
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
        fill(&mut canvas, attention_badge_mark_color());
        render_attention_badge(&mut canvas, &test_font(), width, false, sign, 0);

        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| {
                        let index = ((y * width + x) * 4) as usize;
                        (pixels[index + 2], pixels[index + 1], pixels[index])
                    })
                    .collect()
            })
            .collect()
    }
    #[test]
    fn a_silenced_sign_is_that_same_warning_struck_through() {
        let area = attention_badge_area(INITIAL_WIDTH);
        let center_x = area.x as f32 + area.width as f32 / 2.0;
        let center_y = area.y as f32 + area.height as f32 / 2.0;
        let sign = |x: f32, y: f32| {
            triangle_distance(
                x,
                y,
                [
                    (center_x, center_y - ATTENTION_SIGN_HALF_HEIGHT),
                    (
                        center_x - ATTENTION_SIGN_HALF_WIDTH,
                        center_y + ATTENTION_SIGN_HALF_HEIGHT,
                    ),
                    (
                        center_x + ATTENTION_SIGN_HALF_WIDTH,
                        center_y + ATTENTION_SIGN_HALF_HEIGHT,
                    ),
                ],
            ) - attention_sign_corner()
        };
        let stroke = |x: f32, y: f32, half_thickness: f32| {
            segment_distance(
                x,
                y,
                (
                    center_x - ATTENTION_SLASH_REACH,
                    center_y - ATTENTION_SLASH_REACH,
                ),
                (
                    center_x + ATTENTION_SLASH_REACH,
                    center_y + ATTENTION_SLASH_REACH,
                ),
                half_thickness,
            )
        };
        let bar = |x: f32, y: f32| stroke(x, y, ATTENTION_SLASH_HALF_THICKNESS);
        let gap = |x: f32, y: f32| stroke(x, y, ATTENTION_SLASH_GAP_HALF_THICKNESS);

        assert!(
            bar(center_x, center_y) < 0.0 && sign(center_x, center_y) < 0.0,
            "the stroke runs across the middle of the sign rather than beside it"
        );
        // Offset by half a stroke-width inside the round cap to test the drawn slash extent rather
        // than its centerline end (the triangle's rounded base corner extends further).
        let tip = ATTENTION_SLASH_REACH + ATTENTION_SLASH_HALF_THICKNESS / 2.0;
        for side in [-1.0f32, 1.0] {
            let (tip_x, tip_y) = (center_x + side * tip, center_y + side * tip);
            assert!(bar(tip_x, tip_y) < 0.0);
            assert!(
                sign(tip_x, tip_y) > 0.0,
                "and stands clear of the triangle at both of its ends, which is what makes it \
                 something drawn across the sign rather than a crack in it"
            );
        }
        assert!(
            bar(
                center_x - ATTENTION_SLASH_REACH,
                center_y + ATTENTION_SLASH_REACH
            ) > 0.0,
            "one stroke crosses the sign out; two would be the close control"
        );
        const {
            assert!(
                ATTENTION_SLASH_GAP_HALF_THICKNESS > ATTENTION_SLASH_HALF_THICKNESS,
                "the dark cut for the stroke is wider than the stroke, so the yellow it crosses \
                 never touches it"
            );
            assert!(
                ATTENTION_SLASH_REACH + ATTENTION_SLASH_GAP_HALF_THICKNESS
                    <= WINDOW_CONTROL_SIZE as f32 / 2.0,
                "and the whole of it is drawn inside the sign's own square, which is what \
                 `blend_shape` is given as its bounds"
            );
        }
        for (x, y) in [
            (f64::from(area.x) as f32, center_y),
            (center_x, f64::from(area.y) as f32),
        ] {
            assert!(
                gap(x, y) > 0.0,
                "nothing of the stroke reaches the edges of that square"
            );
        }
    }

    #[test]
    fn the_struck_through_sign_is_painted_over_the_warning_rather_than_instead_of_it() {
        let plain = drawn_attention_badge(AttentionSign::Waiting);
        let struck = drawn_attention_badge(AttentionSign::WaitingSilenced);
        let painted = |frame: &[Vec<(u8, u8, u8)>], color: Color| {
            frame
                .iter()
                .flatten()
                .filter(|pixel| **pixel == (color.0, color.1, color.2))
                .count()
        };
        assert_eq!(
            painted(&plain, attention_slash_color()),
            0,
            "a sign nobody crossed out carries nothing but its own yellow"
        );
        assert!(
            painted(&struck, attention_slash_color()) > 0,
            "and a crossed-out one is struck through in the light the controls beside it use"
        );
        assert!(
            painted(&struck, attention_badge_color())
                > painted(&plain, attention_badge_color()) / 2,
            "the warning is marked, not taken away: most of the yellow that says chats are \
             waiting is still there to be read"
        );

        let area = attention_badge_area(INITIAL_WIDTH);
        for (y, (plain_row, struck_row)) in plain.iter().zip(&struck).enumerate() {
            for (x, (before, after)) in plain_row.iter().zip(struck_row).enumerate() {
                if before == after {
                    continue;
                }
                let (x, y) = (i32::try_from(x).unwrap(), i32::try_from(y).unwrap());
                assert!(
                    area.contains(f64::from(x), f64::from(y)),
                    "the stroke changes nothing outside the sign's own square, so crossing the \
                     sign out never reaches the window controls beside it"
                );
            }
        }
    }

    #[test]
    fn a_lasting_silence_draws_an_x_on_both_warning_and_quiet_signs() {
        let area = attention_badge_area(INITIAL_WIDTH);
        let cx = area.x + area.width / 2;
        let cy = area.y + area.height / 2;
        let stroke = (
            attention_slash_color().0,
            attention_slash_color().1,
            attention_slash_color().2,
        );
        for (plain, paused, disabled, fill) in [
            (
                AttentionSign::Waiting,
                AttentionSign::WaitingSilenced,
                AttentionSign::WaitingDisabled,
                attention_badge_color(),
            ),
            (
                AttentionSign::Quiet,
                AttentionSign::Silenced,
                AttentionSign::Disabled,
                attention_sign_quiet_color(),
            ),
        ] {
            let plain = drawn_attention_badge(plain);
            let paused = drawn_attention_badge(paused);
            let disabled = drawn_attention_badge(disabled);
            for (dx, dy) in [(-6, -6), (6, 6), (-7, 6), (6, -7)] {
                let (x, y) = ((cx + dx) as usize, (cy + dy) as usize);
                assert_eq!(disabled[y][x], stroke, "the X reaches all four corners");
                assert_ne!(plain[y][x], stroke);
                assert_eq!(
                    paused[y][x] == stroke,
                    dx == dy,
                    "a temporary pause has only one diagonal"
                );
            }
            assert!(
                disabled
                    .iter()
                    .flatten()
                    .any(|pixel| *pixel == (fill.0, fill.1, fill.2)),
                "the sign retains its warning or quiet colour under the X"
            );
        }
    }

    /// Guards that a lingering silence badge stays visible, clickable, and struck-through without
    /// emitting yellow warning pixels (unlike WaitingSilenced) so it never reads as an active
    /// alert.
    #[test]
    fn the_sign_left_standing_by_a_silence_alone_carries_none_of_the_warning() {
        let struck = drawn_attention_badge(AttentionSign::WaitingSilenced);
        let quiet = drawn_attention_badge(AttentionSign::Silenced);
        let painted = |frame: &[Vec<(u8, u8, u8)>], color: Color| {
            frame
                .iter()
                .flatten()
                .filter(|pixel| **pixel == (color.0, color.1, color.2))
                .count()
        };
        assert_eq!(
            painted(&quiet, attention_badge_color()),
            0,
            "nothing is waiting, so nothing on the sign says anything is"
        );
        assert!(
            painted(&quiet, attention_sign_quiet_color())
                > painted(&struck, attention_badge_color()) / 2,
            "the same shape is still drawn, in the control row's own grey"
        );
        assert!(
            painted(&quiet, attention_slash_color()) > 0,
            "and it keeps the stroke that says attention is silenced"
        );

        let area = attention_badge_area(INITIAL_WIDTH);
        for (y, row) in quiet.iter().enumerate() {
            for (x, pixel) in row.iter().enumerate() {
                if *pixel
                    == (
                        attention_badge_mark_color().0,
                        attention_badge_mark_color().1,
                        attention_badge_mark_color().2,
                    )
                {
                    continue;
                }
                assert!(
                    area.contains(x as f64, y as f64),
                    "the quiet sign is drawn inside the same square as the warning, so a \
                     silence never moves the controls beside it"
                );
            }
        }
    }

    #[test]
    fn a_quiet_attention_badge_does_not_claim_a_waiting_chat() {
        let waiting = drawn_attention_badge(AttentionSign::Waiting);
        let quiet = drawn_attention_badge(AttentionSign::Quiet);
        assert_ne!(waiting, quiet);
        let yellow = attention_badge_color();
        assert!(waiting
            .iter()
            .flatten()
            .any(|pixel| *pixel == (yellow.0, yellow.1, yellow.2)));
        assert!(!quiet
            .iter()
            .flatten()
            .any(|pixel| *pixel == (yellow.0, yellow.1, yellow.2)));
    }
}

impl seeddesk_protocol_clients::text_input::Handler for Mutator {
    fn text_input(&mut self) -> &mut seeddesk_protocol_clients::text_input::TextInput {
        &mut self.text_input
    }
    fn text_input_leave(&mut self, surface: &wl_surface::WlSurface) {
        if surface == self.window.wl_surface() {
            self.drain_international_input();
            self.reset_composition();
        }
    }
    fn text_input_transaction(
        &mut self,
        surface: &wl_surface::WlSurface,
        transaction: seeddesk_ui::composition::Transaction,
    ) {
        if surface == self.window.wl_surface() {
            self.composition.pending.push_back(transaction);
        }
    }
}
seeddesk_protocol_clients::delegate_text_input!(Mutator);
