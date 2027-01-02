use super::*;

/// Dims only the damaged regions repainted in this pass; undamaged pixels were already dimmed when
/// drawn, preventing cumulative darkening across incremental frames.
fn dim_settling_rows(canvas: &mut Canvas<'_>, bounds: DeviceRect) {
    // The GPU pass draws what `appearance::dim_settling_pixels` does to the
    // pixels below, so its grey and opacity are that function's and no theme
    // role: a theme reaching only one of the two would dim them differently.
    if canvas.gpu_rect(bounds, bounds, Color(28, 28, 28), 128, 0.0) {
        return;
    }
    let Ok(stride) = usize::try_from(canvas.device_width.saturating_mul(4)) else {
        return;
    };
    for y in bounds.top..bounds.bottom {
        let Ok(row) = usize::try_from(y) else {
            continue;
        };
        for (left, right) in canvas.row_spans(y).iter() {
            let left = left.clamp(bounds.left, bounds.right);
            let right = right.clamp(left, bounds.right);
            let (Ok(left), Ok(right)) = (usize::try_from(left), usize::try_from(right)) else {
                continue;
            };
            let start = row.saturating_mul(stride).saturating_add(left * 4);
            let end = start.saturating_add((right - left) * 4);
            let Some(span) = canvas.pixels.get_mut(start..end) else {
                continue;
            };
            seeddesk_ui::appearance::dim_settling_pixels(span);
            if let Some(mask) = canvas.trusted_mask.as_deref_mut() {
                if let Some(mask_span) = mask.get_mut(start / 4..end / 4) {
                    mask_span.fill(u8::from(seeddesk_ui::appearance::TrustedSurface::active()));
                }
            }
        }
    }
}

/// The exact scene identity that may become a frame; pixel completion never borrows action
/// authority from a later view of the window.
#[derive(Clone, PartialEq, Eq)]
struct GpuFrameEnvelope {
    incarnation: String,
    revision: u64,
    host_card: bool,
    header: Option<Box<super::consent::HeaderDecisions>>,
    review: Option<Box<crate::quarantine::ApproveExternalAssetRepoCommitRequest>>,
    geometry: (u32, u32, i32, i32, u64),
    diagnostic: Option<DiagnosticConsentIdentity>,
    window_control: Option<(String, u64, bool, u64)>,
    soak: Option<SoakConsentIdentity>,
    sign_off: Option<String>,
    prepared: Option<PreparedChatConsentIdentity>,
}
pub(crate) struct PendingGpuFrame {
    envelope: GpuFrameEnvelope,
    pixels: crate::gpu::PendingPixels,
    started: std::time::Instant,
    ready: bool,
}

impl Mutator {
    pub(super) fn flush_application_performance(&mut self) {
        const INTERVAL: Duration = Duration::from_secs(1);
        let Some(samples) =
            seeddesk_ui::take_application_performance(seeddesk_core::clock::behaviour(), INTERVAL)
        else {
            return;
        };
        let Some(recorder) = &self.application_performance else {
            return;
        };
        let operations = super::operation_performance::take();
        if recorder.version() >= 4 {
            for batch in super::operation_performance::batches(operations) {
                if let Some(encoded) = batch.encode() {
                    recorder.operation(encoded);
                }
            }
        }
        let interactions = self
            .selection_performance
            .take(super::selection_performance::monotonic_us());
        if recorder.version() >= 3 {
            if let Some(requests) = interactions.encode_requests() {
                for encoded in requests {
                    recorder.interaction(encoded);
                }
            }
        }
        if recorder.version() >= 2 && self.guardian_hosts.is_some() {
            if let Some(encoded) = encode_process_role_roots(&self.process_role_roots()) {
                recorder.set_process_roles(encoded);
            }
        }
        for sample in samples {
            let phase = match sample.phase {
                seeddesk_ui::ApplicationPhase::Event => {
                    seeddesk_application_performance_recorder_v1::Phase::Event
                }
                seeddesk_ui::ApplicationPhase::Layout => {
                    seeddesk_application_performance_recorder_v1::Phase::Layout
                }
                seeddesk_ui::ApplicationPhase::Paint => {
                    seeddesk_application_performance_recorder_v1::Phase::Paint
                }
                seeddesk_ui::ApplicationPhase::Present => {
                    seeddesk_application_performance_recorder_v1::Phase::Present
                }
            };
            let total_us = u32::try_from(sample.total.as_micros()).unwrap_or(u32::MAX);
            let max_us = u32::try_from(sample.maximum.as_micros())
                .unwrap_or(u32::MAX)
                .min(total_us);
            recorder.sample(phase, sample.count, total_us, max_us);
        }
    }

    /// Collects kernel identities solely from inherited guardian capability and authenticated host
    /// snapshots, prioritizing sandbox roots before host roots at the bound so omitted roots become
    /// unknown rather than misattributing work to a host bucket.
    fn process_role_roots(&self) -> Vec<ApplicationProcessRoleRoot> {
        let Some(guardian) = &self.guardian_hosts else {
            return Vec::new();
        };
        let mut roots = Vec::with_capacity(MAX_APPLICATION_PROCESS_ROLE_ROOTS);
        let mut seen = BTreeSet::new();
        let mut push = |root: ApplicationProcessRoleRoot| {
            if roots.len() < MAX_APPLICATION_PROCESS_ROLE_ROOTS && seen.insert(root.pid) {
                roots.push(root);
            }
        };
        let frontend_pid = std::process::id();
        if let Some(start_ticks) = crate::vm_controller::process_start_ticks(frontend_pid) {
            push(ApplicationProcessRoleRoot {
                role: ApplicationProcessRole::Frontend,
                pid: frontend_pid,
                start_ticks,
            });
        }
        if let Some(process) = &guardian.guardian_process {
            push(ApplicationProcessRoleRoot {
                role: ApplicationProcessRole::GuardianChatHost,
                pid: process.pid,
                start_ticks: process.start_ticks,
            });
        }
        for role in [
            ApplicationProcessRole::AuthoritativeGate,
            ApplicationProcessRole::DiagnosticGate,
            ApplicationProcessRole::Provider,
            ApplicationProcessRole::GuardianChatHost,
        ] {
            for declared in self
                .chats
                .maintained()
                .flat_map(|chat| chat.shared.process_roles.iter())
                .filter(|declared| declared.role == role)
            {
                push(ApplicationProcessRoleRoot {
                    role,
                    pid: declared.process.pid,
                    start_ticks: declared.process.start_ticks,
                });
            }
        }
        roots
    }

    pub(super) fn draw(&mut self) -> Result<()> {
        let _appearance = self.card_appearance();
        self.font.begin_editor_frame(self.input_source_key());
        let now = seeddesk_core::clock::behaviour();
        self.chat_reactions.draw_at(now);
        crate::ui::skins::motion::drawing(now, || self.draw_frame())?;
        self.font.end_editor_frame();
        if let Some(error) = self.font.take_editor_error() {
            self.notice = Some(Notice::navigation_block(
                "notice.field_display_failed",
                &[],
                Some(error.to_string()),
            ));
            self.frames.invalidate();
        }
        // A conversation this frame showed with placeholders still in it gets
        // its next loading pass in the next frame, one bounded pass per frame
        // until every message it holds is laid out.
        let mut loading = false;
        for index in self.shown_chat_indices() {
            if let Some(entry) = self.chats.get(index) {
                loading |= entry.chat.continue_transcript_loading();
                if let Some(error) = entry.chat.markdown_cache.borrow_mut().active.error.take() {
                    self.notice = Some(Notice::navigation_block(
                        "notice.chat_display_failed",
                        &[],
                        Some(error.to_string()),
                    ));
                    self.frames.invalidate();
                }
            }
        }
        let mut draft_loading = false;
        let mut draft_finished = false;
        if let Some(chat) = self.field_chat() {
            draft_loading = chat.continue_draft_loading(&self.font);
            draft_finished = draft_loading && !chat.draft_geometry.borrow().geometry.loading;
        }
        if draft_finished {
            self.reveal_message_field_caret();
        }
        let form_loading = self
            .new_app
            .as_ref()
            .is_some_and(|form| form.continue_description_loading(&self.font));
        let form_finished = form_loading
            && self
                .new_app
                .as_ref()
                .is_some_and(|form| !form.description_geometry.borrow().geometry.loading);
        if form_finished {
            self.reveal_new_app_description_caret();
        }
        let template_loading = self.continue_template_message_loading();
        if template_loading {
            self.reveal_template_message_caret();
        }
        let goal_loading = self.continue_keep_going_goal_loading();
        if goal_loading {
            self.reveal_keep_going_caret();
        }
        self.advance_composition_layout();
        if loading
            || draft_loading
            || form_loading
            || template_loading
            || goal_loading
            || self.composition.layout_pending()
            || self.font.editor_layout_pending()
        {
            self.frames.invalidate();
        }
        Ok(())
    }

    fn draw_frame(&mut self) -> Result<()> {
        if self.settings_open {
            match self.settings.page {
                SettingsPage::General => {
                    self.settings.scroll = self.settings_layout_now().scrollbar.offset as usize
                }
                SettingsPage::Storage => {
                    let layout = worktree_storage_layout(
                        self.sidebar_width,
                        self.width as i32,
                        self.content_page_height() as i32,
                        self.settings_page_top(),
                    );
                    self.settings.storage_scroll = layout.first_visible(
                        self.settings.storage_scroll,
                        self.settings.worktree_storage.len(),
                    );
                }
                _ => {}
            }
        }

        let current_consent = self.active_prepared_chat_consent_identity();
        if self
            .prepared_chat_body_scroll
            .as_ref()
            .is_some_and(|(known, _)| current_consent.as_ref() != Some(known))
        {
            self.prepared_chat_body_scroll = None;
        }
        if self.pending_flake_sign_off.is_none() {
            self.flake_sign_off_scroll = None;
        }
        // A snapshot or a failed/unknown delivery can bring a card back.
        // Never paint its temporary creation rows beside that open card.
        if let Some(consent) = self.active_prepared_chat_consent_identity() {
            self.remove_prepared_chat_placeholders(&consent.chat_identity, &consent.request_id);
        }
        let selection_paint_started = super::selection_performance::monotonic_us();
        let view = if self.vm_screen_window.is_some() {
            crate::stall_client::FrameView::VirtualMachine
        } else {
            crate::stall_client::FrameView::Primary
        };
        let stall = self.stall_monitor.frame(
            FrameSite::WindowFrame,
            crate::stall_client::FrameTrigger::Update,
            view,
            self.width,
            self.height,
            self.scale,
        );
        let _paint = seeddesk_ui::application_phase_span(seeddesk_ui::ApplicationPhase::Paint);
        {
            let _stage = stall.stage(crate::stall_client::FrameStage::Prepare);
            let mut indices = self.chats.maintenance_indices();
            indices.extend(self.shown_chat_indices());
            indices.sort_unstable();
            indices.dedup();
            for index in indices {
                if self.chats[index].chat.core.transcript_selection_invalidated {
                    self.chats[index].chat.reconcile_core_projection();
                }
            }
            // An advisory card belongs to one exact actionable receipt. If a
            // new workspace observation retires that receipt, retire the open
            // state too so a later unrelated warning never opens by itself.
            if self.candidate_advisory_open && self.active_candidate_advisory().is_none() {
                self.candidate_advisory_open = false;
            }
            // Refreshes find matches against the conversation rendered in this frame so streaming
            // agent output updates the match counter in the same frame.
            self.refresh_find();
            // The press trigger follows what this frame shows, so a press is
            // held back exactly where the reader sees the control.
            self.declare_point_trigger();
        }
        // A changed chat or cleared selection is not a displayed drag update.
        if self.selection_performance.pending_signature != self.selection_signature() {
            self.selection_performance.abandon_pending();
        }
        // The window is laid out in logical pixels and drawn in the display's
        // own ones, so the buffer is as large as the compositor said the
        // window really is and the layout never changes with the scale.
        let layout = stall.measure(crate::stall_client::FrameStage::Layout, || {
            mutator_frame_layout(self.width, self.height, self.scale)
        })?;
        self.prepare_question_frame();
        if self
            .gpu
            .as_ref()
            .is_some_and(|gpu| !gpu.needs_shared_memory())
            && self.draw_gpu(&layout, selection_paint_started, &stall)
        {
            return Ok(());
        }
        // Submission owns no wl_shm slot or presentation receipt. The same
        // snapshot waits cheaply; newer changes use software while it maps.
        if let Some(pending) = &self.pending_gpu_frame {
            if pending.envelope == self.gpu_frame_envelope(&layout) && !pending.ready {
                return Ok(());
            }
        } else if self.shared_memory_gpu() && self.gpu_skip_revision != Some(self.frames.revision())
        {
            let mut scene = crate::ui::paint::gpu_scene::Scene::default();
            let now = self.shown_text.paint_now(now_unix_ms());
            let ((), recorded) =
                crate::ui::paint::shown_text::recording(self.shown_text.highlights(), || {
                    self.paint_frame_calls(
                        &mut Canvas::gpu(layout.width, layout.height, self.scale, &mut scene),
                        now,
                    )
                });
            if !self.take_shown_text(recorded) {
                self.frames.clear();
                return Ok(());
            }
            let envelope = self.gpu_frame_envelope(&layout);
            let pixels = self.begin_gpu_pixels(&scene, &layout);
            match pixels {
                Ok(pixels) => {
                    self.pending_gpu_frame = Some(PendingGpuFrame {
                        envelope,
                        pixels,
                        started: seeddesk_core::clock::behaviour(),
                        ready: false,
                    })
                }
                Err(error) => {
                    eprintln!("mutator_renderer backend=software reason={error:#}");
                    self.return_to_software();
                }
            }
            if self.pending_gpu_frame.is_some() {
                return Ok(());
            }
        }
        let (width, height, stride) = (layout.width, layout.height, layout.stride);
        let buffer_stage = stall.stage(crate::stall_client::FrameStage::Buffer);
        let initial_pool = usize::try_from(INITIAL_WIDTH * INITIAL_HEIGHT * 4)
            .context("initial Mutator pool size fits usize")?;
        let desired_pool = initial_pool.max(layout.bytes.saturating_mul(MAX_MUTATOR_FRAME_BUFFERS));
        self.retired_pools.retain_mut(|retired| {
            !retired
                .buffers
                .iter()
                .all(|slot| retired.pool.canvas(&slot.buffer).is_some())
        });
        let matching = self.buffers.iter().position(|slot| {
            slot.matches(width, height, stride)
                && self.pool.borrow_mut().canvas(&slot.buffer).is_some()
        });
        let buffer_index = match matching {
            Some(index) => index,
            None => {
                let mut recyclable = self
                    .buffers
                    .iter()
                    .position(|slot| self.pool.borrow_mut().canvas(&slot.buffer).is_some());
                if recyclable.is_some() && self.pool_high_water > desired_pool.saturating_mul(4) {
                    let all_released = self
                        .buffers
                        .iter()
                        .all(|slot| self.pool.borrow_mut().canvas(&slot.buffer).is_some());
                    let surviving_current = if all_released {
                        0
                    } else {
                        self.pool_high_water
                    };
                    if !pool_allocation_fits(
                        surviving_current,
                        self.retired_pools
                            .iter()
                            .map(|retired| retired.allocated_bytes),
                        desired_pool,
                        MAX_MUTATOR_POOL_RETAINED_BYTES,
                    ) {
                        return Ok(());
                    }
                    if !all_released && self.retired_pools.len() >= 2 {
                        // A compositor withholding releases bounds both pool
                        // generations and buffers. Try again after an old
                        // generation becomes wholly releasable.
                        return Ok(());
                    }
                    if !all_released && self.retired_pools.try_reserve(1).is_err() {
                        // Do not create a replacement pool unless its old
                        // generation can first be retained and tracked.
                        return Ok(());
                    }
                    let replacement = SlotPool::new(desired_pool, &self.shm)
                        .context("replace churned Mutator shared-memory pool")?;
                    if all_released {
                        self.buffers.clear();
                        *self.pool.borrow_mut() = replacement;
                    } else {
                        let retired_pool = mem::replace(&mut *self.pool.borrow_mut(), replacement);
                        let retired_buffers = mem::take(&mut self.buffers);
                        self.retired_pools.push(RetiredBufferPool {
                            pool: retired_pool,
                            buffers: retired_buffers,
                            allocated_bytes: self.pool_high_water,
                        });
                    }
                    self.pool_high_water = desired_pool;
                    recyclable = None;
                }
                if !mutator_buffer_slot_available(self.buffers.len(), recyclable.is_some()) {
                    // Backpressure is checked before rasterization. A server
                    // withholding releases therefore costs neither another
                    // shared allocation nor a full software redraw per frame.
                    return Ok(());
                }
                if let Some(index) = recyclable {
                    self.buffers.remove(index);
                }
                let allocation = buffer_allocation_bytes(width, height, stride);
                if !pool_allocation_fits(
                    self.pool_high_water,
                    self.retired_pools
                        .iter()
                        .map(|retired| retired.allocated_bytes),
                    allocation,
                    MAX_MUTATOR_POOL_RETAINED_BYTES,
                ) {
                    return Ok(());
                }
                if self.buffers.try_reserve(1).is_err() {
                    // Create no shared-memory object the process cannot then
                    // track and release.
                    return Ok(());
                }
                let (buffer, _) = self
                    .pool
                    .borrow_mut()
                    .create_buffer(width, height, stride, wl_shm::Format::Argb8888)
                    .context("create bounded Mutator buffer")?;
                self.buffers
                    .push(MutatorBuffer::fresh(buffer, width, height, stride));
                self.pool_high_water = self.pool_high_water.saturating_add(allocation);
                self.buffers.len() - 1
            }
        };
        drop(buffer_stage);
        let raster_stage = stall.stage(crate::stall_client::FrameStage::Raster);
        let submitted_diagnostic_consent = self.active_diagnostic_consent_identity();
        let submitted_window_control = self.window_control_identity();
        let submitted_soak_consent = self.active_soak_consent_identity();
        let submitted_flake_sign_off = self
            .pending_flake_sign_off
            .as_ref()
            .map(|request| request.digest.clone());
        let submitted_prepared_chat_consent = self.active_prepared_chat_consent_identity();
        // Freeze one timestamp across both plan and paint passes so labels and damage regions
        // cannot diverge between passes.
        let now = self.shown_text.paint_now(now_unix_ms());
        let highlights = self.shown_text.highlights();

        // Plan draw calls, device pixel bounds, and signatures without rasterizing (saving ~8M
        // pixel work), while recording visible text lines for selection in shown_text.rs.
        let mut plan = mem::take(&mut self.spare_plan);
        let ((), recorded) = crate::ui::paint::shown_text::recording(highlights.clone(), || {
            let mut canvas = Canvas::planning(layout.width, layout.height, self.scale, &mut plan);
            self.paint_frame(&mut canvas, now);
        });
        if !self.take_shown_text(recorded) {
            // Selected text holds still while the button is down: this frame
            // waits for the release, and the buffers keep the last one.
            self.spare_plan = plan;
            self.frames.clear();
            return Ok(());
        }
        let whole = DeviceRect::new(0, 0, layout.width, layout.height);
        // A changed trust boundary retires the previous buffer in full,
        // even for calls whose drawing signatures are unchanged.
        let frame_damage = if self.declared_host_card == self.shows_host_card() {
            plan.damage_since(&self.plan)
        } else {
            None
        };
        // Accumulate current frame damage onto this buffer's unpainted backlog; up to 3 Wayland
        // buffers rotate while held by the compositor, so recycled buffers lag by 1-2 frames.
        let mut painted = match frame_damage {
            Some(damage) => {
                let mut painted = self.buffers[buffer_index].unpainted;
                painted.merge(damage);
                painted
            }
            None => Damage::whole(whole),
        };
        // Even when painting the whole window with no prior plan, paint against the new plan to
        // verify it matches the pixels before trusting it for next frame's incremental damage.
        let mut trusted = true;
        let gpu_envelope = self
            .pending_gpu_frame
            .as_ref()
            .filter(|frame| frame.ready && frame.envelope == self.gpu_frame_envelope(&layout))
            .map(|frame| frame.envelope.clone());
        if gpu_envelope.is_some() {
            let pending = self
                .pending_gpu_frame
                .take()
                .expect("ready GPU frame exists");
            let mut copy_error = None;
            self.with_buffer(buffer_index, &layout, |_, rows, _| {
                copy_error = pending.pixels.copy_bgra(rows).err();
            })?;
            if let Some(error) = copy_error {
                eprintln!("mutator_renderer backend=software reason={error:#}");
                self.return_to_software();
                crate::ui::paint::shown_text::highlighting(highlights.clone(), || {
                    self.paint_whole_into(buffer_index, &layout, now)
                })?;
            }
            trusted = false;
            painted = Damage::whole(whole);
        } else if !painted.is_empty()
            && crate::ui::paint::shown_text::highlighting(highlights.clone(), || {
                self.paint_into(buffer_index, &layout, &plan, painted, now)
            })?
        {
            // Plan and paint diverged on the same view, so repaint the whole window unmeasured and
            // discard the plan to avoid corrupting future incremental frames.
            crate::ui::paint::shown_text::highlighting(highlights, || {
                self.paint_whole_into(buffer_index, &layout, now)
            })?;
            painted = Damage::whole(whole);
            trusted = false;
        }
        drop(raster_stage);
        // Every other buffer now lags this frame's change by one more frame.
        let spread = match (trusted, frame_damage) {
            (true, Some(damage)) => damage,
            _ => Damage::whole(whole),
        };
        for (index, slot) in self.buffers.iter_mut().enumerate() {
            if index == buffer_index {
                slot.unpainted = Damage::none();
            } else if slot.width == layout.width && slot.height == layout.height {
                slot.unpainted.merge(spread);
            } else {
                // A buffer of another size holds a window that no longer
                // exists, so all of it is stale whatever it shows.
                slot.unpainted = Damage::whole(DeviceRect::new(0, 0, slot.width, slot.height));
            }
        }
        if !trusted {
            plan.forget();
        }
        self.spare_plan = mem::replace(&mut self.plan, plan);

        let buffer = &self.buffers[buffer_index].buffer;
        // The viewport says how much logical room that buffer fills, which is
        // what keeps the window the size the desktop gave it whatever
        // resolution it drew at.
        {
            let _stage = stall.stage(crate::stall_client::FrameStage::Submit);
            self.viewport.set_destination(
                i32::try_from(self.width).context("Mutator width exceeds i32")?,
                i32::try_from(self.height).context("Mutator height exceeds i32")?,
            );
            for rect in painted.rects() {
                self.window.wl_surface().damage_buffer(
                    rect.left,
                    rect.top,
                    rect.width(),
                    rect.height(),
                );
            }
            buffer
                .attach_to(self.window.wl_surface())
                .context("attach Mutator buffer")?;
            self.request_frame_feedback(selection_paint_started);
            self.window.commit();
            #[cfg(test)]
            {
                let mask = self.buffers[buffer_index].trusted_mask.borrow();
                self.last_presented_trusted_mask = if mask.is_empty() {
                    None
                } else {
                    Some((layout.width as u32, layout.height as u32, mask.clone()))
                };
            }
            self.record_drawn_manager_actions();
            self.record_drawn_flake_hunt_actions();
        }
        if let Some(envelope) = gpu_envelope {
            self.submitted_diagnostic_consent = envelope.diagnostic;
            self.submitted_window_control = envelope.window_control;
            self.submitted_soak_consent = envelope.soak;
            self.submitted_flake_sign_off = envelope.sign_off;
            self.submitted_prepared_chat_consent = envelope.prepared;
        } else {
            self.submitted_diagnostic_consent = submitted_diagnostic_consent;
            self.submitted_window_control = submitted_window_control;
            self.submitted_soak_consent = submitted_soak_consent;
            self.submitted_flake_sign_off = submitted_flake_sign_off;
            self.submitted_prepared_chat_consent = submitted_prepared_chat_consent;
        }
        self.frames.submitted(seeddesk_core::clock::measurement());
        self.publish_input_geometry();
        Ok(())
    }

    /// Drawing uses the same view and geometry as software. A failed GPU
    /// frame submits no consent state; the software frame below replaces it.
    fn draw_gpu(
        &mut self,
        layout: &MutatorFrameLayout,
        selection_paint_started: u64,
        stall: &crate::stall_client::FrameGuard,
    ) -> bool {
        let Some(mut gpu) = self.gpu.take() else {
            return false;
        };
        let raster = stall.stage(crate::stall_client::FrameStage::Raster);
        let size = (layout.width, layout.height, self.scale.to_bits());
        // The thinking indicator's next step is all this frame changes: it
        // is drawn into the last frame's scene, which already shows the rest
        // of the window exactly, instead of walking the whole window again.
        let restep = self
            .thinking_restep
            .take()
            .filter(|_| !self.declared_host_card && !self.shows_host_card())
            .filter(|revision| *revision == self.frames.revision())
            .and(self.thinking_step);
        let kept = self
            .retained_gpu_scene
            .take()
            .and_then(|(mut scene, drawn)| {
                let step = restep.filter(|_| drawn == size)?;
                scene
                    .restep_thinking(layout.width, layout.height, self.scale, step)
                    .then_some(scene)
            });
        let scene = match kept {
            Some(scene) => scene,
            None => {
                let mut scene = crate::ui::paint::gpu_scene::Scene::default();
                let mut canvas = Canvas::gpu(layout.width, layout.height, self.scale, &mut scene);
                let now = self.shown_text.paint_now(now_unix_ms());
                let ((), recorded) =
                    crate::ui::paint::shown_text::recording(self.shown_text.highlights(), || {
                        self.paint_frame_calls(&mut canvas, now)
                    });
                if !self.take_shown_text(recorded) {
                    // Selected text holds still while the button is down:
                    // this frame waits for the release.
                    drop(raster);
                    self.gpu.put(gpu);
                    self.frames.clear();
                    return true;
                }
                scene
            }
        };
        let prepared = gpu.prepare(&scene, layout.width as u32, layout.height as u32);
        drop(raster);
        if prepared.is_ok() && scene.thinking.len() == 1 && !self.shows_host_card() {
            self.retained_gpu_scene = Some((scene, size));
        }
        match prepared {
            Ok(frame) => {
                let _submit = stall.stage(crate::stall_client::FrameStage::Submit);
                self.viewport
                    .set_destination(self.width as i32, self.height as i32);
                self.window
                    .wl_surface()
                    .damage_buffer(0, 0, layout.width, layout.height);
                self.request_frame_feedback(selection_paint_started);
                gpu.present(frame);
                self.gpu.put(gpu);
                self.record_drawn_manager_actions();
                self.record_drawn_flake_hunt_actions();
                self.submitted_diagnostic_consent = self.active_diagnostic_consent_identity();
                self.submitted_window_control = self.window_control_identity();
                self.submitted_soak_consent = self.active_soak_consent_identity();
                self.submitted_flake_sign_off = self
                    .pending_flake_sign_off
                    .as_ref()
                    .map(|request| request.digest.clone());
                self.submitted_prepared_chat_consent = self.active_prepared_chat_consent_identity();
                self.frames.submitted(seeddesk_core::clock::measurement());
                true
            }
            Err(error) => {
                if !gpu.failed() {
                    eprintln!("mutator_renderer presentation=shared-memory reason={error:#}");
                    gpu.use_shared_memory();
                    self.gpu.put(gpu);
                    return false;
                }
                eprintln!("mutator_renderer backend=software reason={error:#}");
                self.gpu.put(gpu);
                self.return_to_software();
                false
            }
        }
    }

    fn shared_memory_gpu(&self) -> bool {
        #[cfg(test)]
        if self.injected_gpu_readback.is_some() {
            return true;
        }
        self.gpu
            .as_ref()
            .is_some_and(crate::gpu::Renderer::needs_shared_memory)
    }
    fn begin_gpu_pixels(
        &mut self,
        scene: &crate::ui::paint::gpu_scene::Scene,
        layout: &MutatorFrameLayout,
    ) -> Result<crate::gpu::PendingPixels> {
        #[cfg(test)]
        if let Some(source) = &self.injected_gpu_readback {
            return Ok(source.begin(layout.width as usize, layout.height as usize));
        }
        self.gpu
            .as_mut()
            .context("shared-memory renderer missing")?
            .begin_pixels(scene, layout.width as u32, layout.height as u32)
    }
    fn gpu_frame_envelope(&self, layout: &MutatorFrameLayout) -> GpuFrameEnvelope {
        GpuFrameEnvelope {
            incarnation: self.gpu_frame_incarnation.clone(),
            revision: self.frames.revision(),
            host_card: self.shows_host_card(),
            header: self.header_decisions(),
            review: self.current_review().map(Box::new),
            geometry: (
                self.width,
                self.height,
                layout.width,
                layout.height,
                u64::from(self.scale.to_bits()),
            ),
            diagnostic: self.active_diagnostic_consent_identity(),
            window_control: self.window_control_identity(),
            soak: self.active_soak_consent_identity(),
            sign_off: self
                .pending_flake_sign_off
                .as_ref()
                .map(|request| request.digest.clone()),
            prepared: self.active_prepared_chat_consent_identity(),
        }
    }
    pub(super) fn check_graphics_device(&mut self) {
        self.poll_retired_graphics();
        // This is the one existing nonblocking device poll in each UI turn,
        // including file-review and VM-screen windows. Completion never waits.
        if self.gpu.as_ref().is_some_and(crate::gpu::Renderer::failed) {
            eprintln!("mutator_renderer backend=software reason=device_lost");
            self.return_to_software();
            return;
        }
        let result = self.pending_gpu_frame.as_mut().map(|pending| {
            anyhow::ensure!(
                seeddesk_core::clock::behaviour_since(pending.started) < Duration::from_secs(60),
                "graphics readback deadline expired"
            );
            pending.ready = pending.pixels.poll_ready()?;
            Ok(pending.ready)
        });
        match result {
            Some(Err(error)) => {
                eprintln!("mutator_renderer backend=software reason={error:#}");
                self.return_to_software();
            }
            Some(Ok(true)) => {
                let matches = mutator_frame_layout(self.width, self.height, self.scale)
                    .ok()
                    .is_some_and(|layout| {
                        self.pending_gpu_frame.as_ref().is_some_and(|pending| {
                            pending.envelope == self.gpu_frame_envelope(&layout)
                        })
                    });
                if !matches {
                    self.pending_gpu_frame = None;
                    self.gpu_skip_revision = Some(self.frames.revision());
                }
            }
            _ => {}
        }
    }

    pub(super) fn return_to_software(&mut self) {
        self.gpu_frame_incarnation = uuid::Uuid::new_v4().simple().to_string();
        self.pending_gpu_frame = None;
        self.retire_graphics();
        self.gpu_skip_revision = None;
        // A failed submission need not produce a callback. Ignore its receipt
        // even if it arrives after the replacement software frame is submitted.
        self.pending_frame_receipt = None;
        self.selection_performance.retire_frame_callback();
        self.frames = FrameScheduler::new();
        self.invalidate_software_buffers();
    }

    pub(super) fn retire_graphics(&mut self) {
        let retired = self.gpu.take().map(crate::gpu::RetiredRenderer::new);
        #[cfg(test)]
        let retired = {
            self.injected_gpu_readback = None;
            retired.or_else(|| self.injected_gpu_retirement.take())
        };
        if let Some(retired) = retired {
            assert!(
                self.retired_gpu.is_none(),
                "a retired device is never replaced by another device"
            );
            self.retired_gpu = Some(retired);
            self.poll_retired_graphics();
        }
    }

    fn poll_retired_graphics(&mut self) {
        if self
            .retired_gpu
            .as_mut()
            .is_some_and(crate::gpu::RetiredRenderer::poll)
        {
            self.retired_gpu = None;
        }
    }

    pub(super) fn invalidate_software_buffers(&mut self) {
        self.plan.forget();
        for slot in &mut self.buffers {
            slot.unpainted = Damage::whole(DeviceRect::new(0, 0, slot.width, slot.height));
        }
        self.frames.invalidate();
    }

    fn request_frame_feedback(&mut self, selection_paint_started: u64) {
        // Only a real submission reaches here. A held selection, a busy
        // buffer pool or a pending GPU readback leaves the old card intact.
        self.declare_host_card();
        self.next_frame_receipt = self.next_frame_receipt.wrapping_add(1);
        self.pending_frame_receipt = Some(self.next_frame_receipt);
        self.window.wl_surface().frame(
            &self.queue_handle,
            super::wayland::FrameReceipt(self.next_frame_receipt),
        );
        if let Some(id) = self.selection_performance.submitted(
            selection_paint_started,
            super::selection_performance::monotonic_us(),
        ) {
            if let Some(presentation) = &self.selection_performance.presentation {
                presentation.feedback(self.window.wl_surface(), &self.queue_handle, id);
            }
        }
    }

    /// Paint `damage` into the buffer at `buffer_index`, and report whether
    /// the frame drew anything `plan` did not describe.
    fn paint_into(
        &self,
        buffer_index: usize,
        layout: &MutatorFrameLayout,
        plan: &FramePlan,
        damage: Damage,
        now: u64,
    ) -> Result<bool> {
        self.with_buffer(buffer_index, layout, |scale, rows, trusted_mask| {
            let mut canvas =
                Canvas::repainting(rows, layout.width, layout.height, scale, plan, damage);
            if let Some(mask) = trusted_mask {
                canvas = canvas.with_trusted_mask(mask);
            }
            self.paint_frame(&mut canvas, now);
            canvas.diverged()
        })
    }

    fn paint_whole_into(
        &self,
        buffer_index: usize,
        layout: &MutatorFrameLayout,
        now: u64,
    ) -> Result<()> {
        self.with_buffer(buffer_index, layout, |scale, rows, trusted_mask| {
            let mut canvas = Canvas::over(rows, layout.width, layout.height, scale);
            if let Some(mask) = trusted_mask {
                canvas = canvas.with_trusted_mask(mask);
            }
            self.paint_frame(&mut canvas, now);
        })
    }

    /// Temporarily takes the shm pool out of its cell so the frame can rasterize straight into the
    /// compositor-read buffer while paint callbacks borrow the rest of self.
    fn with_buffer<T>(
        &self,
        buffer_index: usize,
        layout: &MutatorFrameLayout,
        draw: impl FnOnce(f32, &mut [u8], Option<&mut [u8]>) -> T,
    ) -> Result<T> {
        let mut pool = self.pool.borrow_mut();
        let canvas = pool
            .canvas(&self.buffers[buffer_index].buffer)
            .context("bounded Mutator buffer remained unavailable")?;
        #[cfg(test)]
        let mut mask_guard = self.buffers[buffer_index].trusted_mask.borrow_mut();
        #[cfg(test)]
        let trusted_mask = if self.record_trusted_mask {
            let pixels = usize::try_from(layout.width)
                .ok()
                .and_then(|width| {
                    usize::try_from(layout.height)
                        .ok()
                        .and_then(|height| width.checked_mul(height))
                })
                .context("Mutator trusted mask dimensions fit usize")?;
            if mask_guard.len() != pixels {
                mask_guard.resize(pixels, 0);
            }
            Some(mask_guard.as_mut_slice())
        } else {
            None
        };
        #[cfg(not(test))]
        let trusted_mask = None;
        Ok(draw(
            self.scale,
            frame_rows(canvas, layout.bytes)?,
            trusted_mask,
        ))
    }

    /// Emits one frame's draw calls; runs for both plan and paint passes, so it must depend solely
    /// on self and the passed clock to keep both passes identical.
    fn paint_frame(&self, canvas: &mut Canvas<'_>, now: u64) {
        self.paint_frame_calls(canvas, now);
    }

    /// The drawing calls of [`Self::paint_frame`] alone, for a pass that asks
    /// what the window shows without showing it: what a press may act on is
    /// recorded only by a frame that is shown.
    pub(super) fn paint_frame_calls(&self, canvas: &mut Canvas<'_>, now: u64) {
        let _appearance = self.card_appearance();
        // Everything this pass lays out stands under the open chat's plan
        // card, so the pass builds it once.
        super::international::begin_carets();
        self.font.begin_editor_paint();
        let _card = self.hold_plan_card();
        let diagnostic_consent_presented = self.active_diagnostic_consent_is_presented();
        let soak_consent_presented = self.active_soak_consent_is_presented();
        let prepared_chat_consent_presentation = if self.active_prepared_chat_consent_is_presented()
        {
            PreparedChatConsentPresentation::Presented
        } else {
            PreparedChatConsentPresentation::Unpresented
        };
        if let Some(window) = &self.vm_screen_window {
            render_vm_screen_window(
                canvas,
                self.width,
                self.height,
                &self.font,
                &window.panel,
                self.maximized,
                self.hovered_window_control(),
            );
        } else {
            let carried = self.stacked_chat_rows();
            let (attention, waiting_count) = self.attention_shown();
            let selected_chats = if self.multi_selection_shown() {
                self.selected_chat_indices()
            } else {
                Vec::new()
            };
            let multi = self.chat_panes().map(|(density, panes)| MultiChatView {
                density,
                panes,
                broadcast: &self.broadcast,
                busy: self.broadcast_busy(),
                placeholder: self.broadcast_placeholder(),
                handover_offered: self.broadcast_handover_offered(),
                hovered_title: self.hovered.pane_title,
            });
            let chat_link_drag = self.chat_link_drag_view();
            let hovered = self.hovered;
            let restart_progress = self.restart_build_progress();
            let flake_hunt = self.flake_hunt_layout();
            let release_gate = self.release_gate_layout();
            let plan_card = self.plan_card();
            let chat_reactions = self.chat_reaction_frame();
            let plan_card_chrome = self.plan_card_chrome();
            let plan_card_hover = self.plan_card_hover_card();
            let plan_view = self.plan_view_model();
            let test_jobs_layout = self.test_jobs_layout();
            render_mutator(
                canvas,
                self.width,
                self.height,
                &self.font,
                &MutatorView {
                    manager_operations_pending: [
                        self.manager_action_pending(ClickTarget::Candidate(
                            CandidateAction::CancelMerge,
                        )),
                        self.manager_action_pending(ClickTarget::AcceptUnexpectedRepair),
                        self.manager_action_pending(ClickTarget::StopManagerValidation),
                    ],
                    dependency_approvals_pending: self
                        .merge_manager_model
                        .dependency_approval()
                        .map(|question| {
                            (0..question.releases.len())
                                .map(|index| {
                                    self.manager_action_pending(
                                        ClickTarget::ApproveDependencyRelease(index),
                                    )
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                    dependency_decline_pending: self
                        .manager_action_pending(ClickTarget::DeclineDependencyLanding),
                    filesystem_pending: self.workers.filesystem.label(),
                    maintainer_mode: self.settings.maintainer_mode,
                    flake_hunt: flake_hunt.as_ref(),
                    flake_hunt_row_status: crate::flake_hunt_row_status(
                        self.flake_hunt_view.as_ref(),
                    ),
                    release_gate_open: self.release_gate_open,
                    release_gate: release_gate
                        .as_ref()
                        .map(|layout| (layout, hovered.release_gate_mark)),
                    wishlist: self.wishlist.as_ref(),
                    test_jobs: self.test_jobs.as_ref().zip(test_jobs_layout.as_deref()),
                    test_jobs_attention: !self.test_jobs_health.is_empty(),
                    wishlist_menu_item: hovered.wishlist_menu_item,
                    chats: &self.chats,
                    chat_identities: Some(self.chats.identities()),
                    sidebar_rows: Some(
                        self.chats
                            .sidebar_rows(self.archive_open, self.archive_workspaces_only),
                    ),
                    tree_spends: Some(self.chats.tree_spends()),
                    active_chat: if self.wishlist.is_some()
                        || self.flake_hunt.is_some()
                        || self.release_gate_open
                        || self.test_jobs.is_some()
                        || self.chat_search.is_some()
                    {
                        None
                    } else {
                        self.active_chat
                    },
                    selected_chats: &selected_chats,
                    multi,
                    archive_open: self.archive_open,
                    archive_workspaces_only: self.archive_workspaces_only,
                    archive_arriving: self.chat_catalog_pass.archive_arriving(),
                    hovered_chat: hovered.chat_row,
                    carried_chats: carried,
                    chat_link_drag,
                    manager_open: self.manager_open,
                    manager_scroll: self.manager_scroll,
                    dependency_first: self.dependency_first(),
                    manager_detail: self.manager_detail.as_ref(),
                    hovered_manager_event: hovered.manager_event,
                    held_manager_rows: self.readiness.held.manager.as_ref(),
                    merge_manager: &self.merge_manager_model,
                    now_unix_ms: now,
                    settings_open: self.settings_open,
                    settings: &self.settings,
                    usage: &self.usage,
                    hovered_usage_row: hovered.usage_row,
                    chat_row_card: self.shown_chat_row_card(),
                    workspace_space: self.workspace_space,
                    sidebar_width: self.sidebar_width,
                    sidebar_divider_active: sidebar_divider_is_taken(
                        hovered.sidebar_divider,
                        self.pointer_drag,
                    ),
                    dragged_field_rows: self.dragged_field_rows,
                    question_viewport: self.question_viewport(),
                    content_viewport: self.content_viewport(),
                    sidebar_first_visible: self.sidebar_first_visible,
                    picker: self.picker,
                    security_offer: self.security_offer,
                    duplicating: self.duplicate_source.is_some(),
                    flake_hunt_picker: self.flake_hunt_picker,
                    fleet_picker: self.fleet_target.is_some(),
                    new_app: self.new_app.as_ref(),
                    new_app_location_hover: hovered.new_app_location_item,
                    picker_pi_model: self.picker_pi_model_shown().map(|shown| {
                        crate::PickerPiModelView {
                            shown,
                            list: self.picker_pi_model_list,
                            lit: hovered.picker_pi_model_field_hovered
                                || self.picker_pi_field_focused(),
                        }
                    }),
                    pi_model_list_hovered: hovered.pi_model_list_item,
                    review_pr: self.review_pr.as_ref().map(|dialog| crate::ReviewPrView {
                        dialog,
                        layout: self.review_pr_layout(dialog),
                        running: self.review_pr_running(),
                        hovered_item: match hovered.button {
                            Some(ClickTarget::ReviewPr(
                                super::quarantine::ReviewPrControl::ListItem(index),
                            )) => Some(index),
                            _ => None,
                        },
                    }),
                    quarantine_card: self.quarantine_card().map(|card| {
                        (
                            card,
                            crate::ui::view::quarantine::QuarantineCardHover {
                                toggle: hovered.button == Some(ClickTarget::QuarantineDetails),
                                approve: hovered.button == Some(ClickTarget::QuarantineApprove),
                            },
                        )
                    }),
                    template_dialog: self
                        .template_dialog
                        .as_ref()
                        .map(|dialog| dialog.view(&self.templates)),
                    keep_going_dialog: self
                        .keep_going_dialog
                        .as_ref()
                        .zip(self.keep_going_dialog_layout()),
                    vm: self.vm_control_view(),
                    watch_vm: self.vm_screen_control_is_offered(),
                    picture_viewer: self.active_picture_viewer(),
                    changes_offered: self.changes_control_is_offered(),
                    chat_settings_offered: self.chat_settings_is_offered(),
                    changed_files: self
                        .active_changed_files()
                        .map(|panel| (panel, hovered.changed_file)),
                    chat_menu: self
                        .chat_menu
                        .as_ref()
                        .map(|menu| (menu, hovered.chat_menu_item)),
                    picture_menu: self
                        .active_picture_menu()
                        .map(|menu| (menu, hovered.picture_menu_item)),
                    handover_menu: self
                        .active_handover_menu()
                        .map(|menu| (menu, hovered.handover_menu_item)),
                    text_menu: self
                        .text_menu
                        .as_ref()
                        .map(|menu| (menu, hovered.text_menu_item)),
                    usage_menu: self
                        .active_usage_menu()
                        .map(|menu| (menu, hovered.usage_menu_item)),
                    chat_settings_menu: self
                        .active_chat_settings_menu()
                        .map(|menu| (menu, hovered.chat_settings_menu_item)),
                    account_menu: self
                        .active_account_menu()
                        .map(|menu| (menu, hovered.account_menu_item)),
                    window_question: self.window_question.as_ref(),
                    rename: self
                        .rename
                        .as_ref()
                        .map(|rename| (rename.index, &rename.editor)),
                    chat_search: self
                        .chat_search
                        .as_ref()
                        .map(|panel| (panel, hovered.chat_search)),
                    find: self.find.as_ref().map(|find| FindView {
                        find,
                        hovered: hovered.find_control,
                        // A chat row opened for renaming over a standing find
                        // bar takes the keyboard from it, exactly as the bar
                        // takes it from the message field below.
                        caret_visible: self.caret_visible() && self.rename.is_none(),
                    }),
                    notice: self.notice.as_deref(),
                    diagnostic_consent: self.active_pending_diagnostic(),
                    diagnostic_consent_presented,
                    soak_consent: self.active_pending_soak(),
                    soak_consent_presented,
                    flake_gate: self
                        .active_flake_gate()
                        .map(|(panel, gate)| (panel, gate, hovered.flake_gate_row)),
                    plan_view: plan_view
                        .as_ref()
                        .and_then(|model| self.plan_view_paint(model)),
                    flake_sign_off: self.pending_flake_sign_off.as_ref(),
                    flake_sign_off_presented: self.flake_sign_off_is_presented(),
                    flake_sign_off_scroll: self.flake_sign_off_scroll(),
                    prepared_chat_consent: self.active_pending_prepared_chat(),
                    prepared_chat_consent_presentation,
                    prepared_chat_body_scroll: self.prepared_chat_body_scroll(),
                    focused: self.keyboard_focus,
                    caret_visible: self.caret_visible(),
                    thinking_step: self
                        .thinking_step
                        .filter(|_| !self.reader_planning.get())
                        .or(self.thinking_step.map(|_| 0)),
                    chat_reactions: &chat_reactions,
                    restart_control: self.restart_control_state(),
                    running_generation: self.running_generation(),
                    pointing: self.widget_pick.is_some(),
                    header_panel: self.header_panel_shown(),
                    window_control: self
                        .active_entry()
                        .and_then(|entry| entry.shared.window_control.as_ref()),
                    window_control_open: self.window_control_open,
                    window_control_presented: self.window_control_is_presented(),
                    maximized: self.maximized,
                    attention,
                    waiting_count,
                    hovered_attention: hovered.attention_badge,
                    hovered_window_control: hovered.window_control,
                    hovered_button: self.hovered_button(),
                    blocked_try_tooltip: self
                        .active_blocked_try_reason()
                        .filter(|_| hovered.blocked_try),
                    build_preview_tooltip: self.build_preview_tooltip_shown(),
                    restart_tooltip: hovered
                        .restart_control
                        .then(|| self.restart_control_tooltip())
                        .flatten(),
                    restart_progress: restart_progress.as_deref(),
                    unreviewed_merge_held: self.unreviewed_merge_held(),
                    candidate_advisory_details: (self.candidate_advisory_open
                        && !self.content_panel_open())
                    .then(|| self.active_candidate_advisory())
                    .flatten(),
                    hovered_worktree_path: hovered.worktree_path,
                    worktree_opening: self.active_entry().is_some_and(|entry| {
                        self.workers
                            .directory_open
                            .worktree_busy(entry.identity(), entry.worktree_path())
                    }),
                    worktree_path_selection: self.worktree_path_selection,
                    hovered_transcript_jump: hovered.transcript_jump,
                    hovered_transcript_mark: hovered.transcript_mark,
                    hovered_transcript_inlay: hovered.transcript_inlay,
                    code_copy: CodeCopyView {
                        hovered: hovered.code_block,
                        clipboard: self
                            .copy_source
                            .as_ref()
                            .and_then(|(_, source)| source.text())
                            .map(|text| text.as_str()),
                    },
                    handover_offered: self.handover_is_offered(),
                    question_field: self.question_field_view(),
                    plan_card: plan_card
                        .as_ref()
                        .map(|card| (card, plan_card_chrome, plan_card_hover.as_ref())),
                },
            );
        }
        if self.vm_screen_window.is_none() {
            self.render_questions(canvas);
            self.render_question_moved_controls(canvas);
        }
        // Where the keyboard ring stands is drawn over everything it can
        // stand on.
        self.paint_preedit(canvas);
        self.paint_key_ring(canvas);
        // Treating the settling dim as a normal draw call ensures starting or stopping settling
        // repaints the whole window, while steady settling repaints only changed regions.
        let bounds = canvas.bounds();
        let settling = seeddesk_ui::appearance::settling();
        if !canvas.skip(
            bounds,
            Signature::of(call::SETTLING_DIM).bool(settling).value(),
        ) && settling
        {
            dim_settling_rows(canvas, bounds);
        }
    }
}
