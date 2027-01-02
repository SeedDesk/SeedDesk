use super::chat_interaction::chat_at_worktree_path;
use super::questions::QuestionPanel;
use super::*;

/// The draft item one wishlist reference stands at: a badge drawn to the
/// title captured with it, and no picture of its own to draw.
pub(crate) fn wishlist_reference_draft_item(
    font: &Font,
    mark: char,
    reference: DraftWishlistReference,
) -> DraftPicture {
    let (width, height) = wishlist_badge_size(font, &reference);
    DraftPicture {
        mark,
        widget: None,
        chat: None,
        wishlist: Some(reference),
        path: PathBuf::new(),
        video: false,
        width,
        height,
        image: Thumbnail::new(1, 1, vec![0, 0, 0]),
    }
}

impl Mutator {
    /// Ask the existing worker for fresh decay, completion and live-job budgets.
    /// No filesystem reads or reservation scans run on Wayland's thread.
    pub(super) fn refresh_placement_reservations(&mut self) {
        self.workers.workspace_space.refresh_now();
        self.frames.invalidate();
    }

    pub(super) fn refresh_usage_view_from_cache(&mut self) {
        let Some((reading, listed)) = &self.usage_cache else {
            return;
        };
        let now = now_unix_ms();
        let rows = crate::usage_panel_rows(
            reading,
            listed.clone(),
            &self.settings.enabled_providers,
            crate::usage_row_capacity(self.height, self.settings.maintainer_mode),
            now,
        );
        if rows != self.usage {
            self.usage = rows;
            self.frames.invalidate();
        }
        // Only schedule periodic clock refreshes while the usage panel is shown
        // so an idle window with no visible usage rows takes zero extra wakeups.
        self.next_usage_clock_refresh = (!self.usage.is_empty())
            .then(|| seeddesk_core::clock::behaviour() + Duration::from_secs(30));
        self.refresh_security_offer(now);
    }

    /// One elected window polls providers and publishes capacity/presentation files; other windows
    /// read those two files so opening more windows never multiplies provider requests.
    pub(super) fn poll_usage(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        if self.usage_polling == UsagePolling::Offering && now >= self.next_usage_claim {
            self.next_usage_claim = now + USAGE_POLLER_CLAIM_INTERVAL;
            self.claim_usage_polling();
        }
        if !self.readiness.usage || now < self.next_usage_refresh {
            if self
                .next_usage_clock_refresh
                .is_some_and(|deadline| now >= deadline)
            {
                self.refresh_usage_view_from_cache();
            }
            return;
        }
        if self.workers.filesystem.pending("usage-read") {
            return;
        }
        self.readiness.usage = false;
        self.next_usage_refresh = now + USAGE_VIEW_REFRESH_INTERVAL;
        let settings = self.settings_store.clone();
        let usage = self.usage_store.clone();
        let observed = self.settings.provider_revision;
        let queued = self.filesystem_once(
            "usage-read".to_owned(),
            crate::frontend::filesystem::ProgressLabel::silent(),
            move || {
                let revision = settings.revision();
                let settings = (revision != observed).then(|| settings.load());
                let reading = match usage.read_for_panel() {
                    Ok(reading) => reading,
                    Err(error) => {
                        UsageReading::Unreadable(sanitize_usage_text(&format!("{error:#}")))
                    }
                };

                let accounts = crate::AccountProvider::ALL.map(|provider| {
                    (
                        provider,
                        crate::AccountsStore::discover(provider).and_then(|store| store.read()),
                    )
                });
                (
                    revision,
                    settings,
                    reading,
                    accounts,
                    usage.codex_compatibility_warning(),
                )
            },
            |window, observed| {
                let (revision, settings, reading, accounts_read, warning) = observed;
                if window.codex_warning != warning && window.notice.is_none() {
                    window.codex_warning = warning.clone();
                    if let Some(detail) = warning {
                        window.notice = Some(Notice::navigation_detail(
                            "notice.codex_compatibility",
                            detail,
                        ));
                        window.frames.invalidate();
                    }
                }
                if let Some(settings) =
                    settings.filter(|_| window.settings.provider_revision != revision)
                {
                    match settings {
                        Ok(settings) => {
                            window.settings.provider_revision = revision;
                            if settings.provider_paths != window.settings.provider_paths {
                                window.settings.provider_paths = settings.provider_paths;
                                window.frames.invalidate();
                            }
                            if settings.usage_polling_disabled
                                != window.settings.usage_polling_disabled
                            {
                                window.settings.usage_polling_disabled =
                                    settings.usage_polling_disabled;
                                window.frames.invalidate();
                            }
                            if settings.enabled_providers != window.settings.enabled_providers {
                                window.settings.enabled_providers = settings.enabled_providers;
                                // A picker standing on a model whose backend
                                // was just disabled has no tile for it any
                                // more, so it stands on its first one.
                                if let Some(highlighted) = window.picker {
                                    let grid = window.picker_grid();
                                    if grid.cell(highlighted).is_none() {
                                        window.picker = Some(grid.first());
                                    }
                                }
                                window.frames.invalidate();
                            }
                        }
                        Err(error) => {
                            window.readiness.usage = true;
                            window.settings.error =
                                Some(crate::ui::view::panels_localization::notice(
                                    "field.error.022",
                                    &[],
                                    Some(format!("{:#}", error)),
                                ));
                            window.frames.invalidate();
                        }
                    }
                }
                window.readiness.usage |= matches!(reading, UsageReading::Unreadable(_));
                // The CLI login's banked resets are read with the provider's
                // own reading, which is what its accounts page offers them by.
                let cli_limit_resets = match &reading {
                    UsageReading::Published(_, available, _) => *available,
                    _ => None,
                };
                let codex = window
                    .settings
                    .accounts
                    .get_mut(crate::AccountProvider::Codex);
                if codex.cli_limit_resets != cli_limit_resets {
                    codex.cli_limit_resets = cli_limit_resets;
                    window.frames.invalidate();
                }
                let mut listed = Vec::new();
                for (provider, accounts) in accounts_read {
                    match accounts {
                        Ok(accounts) => {
                            let panel = window.settings.accounts.get_mut(provider);
                            if accounts != panel.accounts {
                                panel.adopt_accounts(accounts.clone());
                                window.frames.invalidate();
                            }
                            listed.push((provider, accounts));
                        }
                        Err(error) => {
                            window.readiness.usage = true;
                            window.settings.error =
                                Some(crate::ui::view::panels_localization::notice_with_heading(
                                    "field.error.023",
                                    &[("value0", provider.label())],
                                    Some(format!("{:#}", error)),
                                    "field.error.023.overflow",
                                ))
                        }
                    }
                }
                window.usage_cache = Some((reading, listed));
                window.refresh_usage_view_from_cache();
            },
        );
        if !matches!(&queued, Ok(true)) {
            self.readiness.usage = true;
        }
        self.disk_error(queued);
    }

    /// Claim provider-reading duty if no living window holds it; losing the race is normal, whereas
    /// an unattemptable claim is reported once and stops future offers while still reading the
    /// holder's output.
    pub(super) fn claim_usage_polling(&mut self) {
        let store = self.usage_store.clone();
        let settings = self.settings_store.clone();
        let executables = self.executables.clone();
        let queued = self.filesystem_once(
            "usage-claim".to_owned(),
            crate::frontend::filesystem::ProgressLabel::silent(),
            move || -> Result<bool> {
                let Some(claim) = store.claim_poller()? else {
                    return Ok(false);
                };
                spawn_usage_poller(store, claim, executables, settings)?;
                Ok(true)
            },
            |window, result| match result {
                Ok(true) => {
                    window.usage_polling = UsagePolling::Reading;
                    let _ = diagnostic_usage_polling();
                }
                Ok(false) => {}
                Err(error) => window.stop_offering_usage_polling(&error),
            },
        );
        self.disk_error(queued);
    }

    /// Report once that this window cannot take the reading duty up, and stop
    /// offering to. Repeating the offer would only repeat the failure; the
    /// panel keeps drawing whatever window does hold the duty publishes.
    pub(super) fn stop_offering_usage_polling(&mut self, error: &anyhow::Error) {
        self.usage_polling = UsagePolling::Stopped;
        self.notice = Some(Notice::navigation_detail(
            "notice.could_not_read_subscription_usage_bb3355",
            format!("{error:#}"),
        ));
        self.frames.invalidate();
    }

    /// Worker owns settings, Git discovery, and filesystem reads; the window thread only projects
    /// current chat reservations and adopts the measured space.
    pub(super) fn poll_workspace_space(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        let Some(measured) = self.workers.workspace_space.poll(now) else {
            if self.workers.workspace_space.is_due(now) {
                let settings = self.settings_store.clone();
                let chat_store = self.chat_store.clone();
                let root = self.project_root.clone();
                if let Err(error) = self.workers.workspace_space.request(move || {
                    let bases = settings.validated_worktree_storage_bases()?;
                    crate::workspace::worktree_storage_locations_with_store(
                        &root,
                        &bases,
                        &chat_store,
                    )
                }) {
                    self.stop_measuring_workspace_space(&error);
                }
            }
            return;
        };
        let measured = (|| -> Result<u64> {
            let locations = measured?;
            let selected_available = best_worktree_storage_location(&locations)
                .and_then(|location| location.projected_available_bytes)
                .map(|available| u64::try_from(available.max(0)).unwrap_or(u64::MAX))
                .context("none of the configured worktree storage locations is available")?;
            let available = locations
                .iter()
                .filter(|l| !l.placement_candidate)
                .filter_map(|l| l.projected_available_bytes)
                .map(|b| u64::try_from(b.max(0)).unwrap_or(u64::MAX))
                .fold(selected_available, u64::min);
            if self.settings_open
                && self.settings.page == SettingsPage::Storage
                && locations != self.settings.worktree_storage
            {
                self.settings.worktree_storage = locations;
                self.frames.invalidate();
            }
            Ok(available)
        })();
        match measured {
            Ok(available) => {
                let warning = WorkspaceSpaceWarning::of(available);
                if warning != self.workspace_space {
                    self.workspace_space = warning;
                    self.frames.invalidate();
                }
            }
            Err(error) => self.stop_measuring_workspace_space(&error),
        }
    }

    /// Report once and stop polling after a workspace measurement failure; clear `workspace_space`
    /// so a stale reading is not shown for a filesystem that failed.
    pub(super) fn stop_measuring_workspace_space(&mut self, error: &anyhow::Error) {
        self.workers.workspace_space.stop();
        self.workspace_space = None;
        self.notice = Some(Notice::navigation_detail(
            "notice.could_not_measure_the_room_left_for_a_new_chat_s_b4bd01",
            format!("{error:#}"),
        ));
        self.frames.invalidate();
        let _ = diagnostic_line(format!(
            "mutator_workspace_space_unreadable reason={}\n",
            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
        ));
    }

    /// Measure the open chat first, then visible rows, then a rotating hidden entry; all filesystem
    /// traversal remains on the single worker.
    pub(super) fn poll_chat_storage(&mut self) {
        if std::mem::take(&mut self.readiness.storage_dirty) {
            self.refresh_storage_deadline();
        }
        if let Ok(result) = self.workers.chat_storage_receiver.try_recv() {
            if self
                .workers
                .chat_storage_pending
                .as_ref()
                .is_some_and(|pending| {
                    pending.serial == result.serial && pending.identity == result.identity
                })
            {
                let pending = self
                    .workers
                    .chat_storage_pending
                    .take()
                    .expect("matched pending chat storage walk");
                if let Some(index) = self.chats.index_of(&result.identity) {
                    if self.chats[index].shared.directory == result.workspace_path
                        && self.chats[index].shared.storage.generation() == result.generation
                    {
                        let now = seeddesk_core::clock::behaviour();
                        match result.outcome {
                            Ok(reading) => {
                                let bytes = reading.allocated_bytes;
                                let projection_changed =
                                    self.chats[index].shared.storage.placement_changed(&reading);
                                let (changed, recovered) =
                                    self.chats[index].shared.storage.record(reading, now);
                                if !chat_storage_may_change(&self.chats[index])
                                    && !pending.may_be_stale
                                {
                                    self.chats[index].shared.storage.rest();
                                }
                                if changed {
                                    self.frames.invalidate();
                                }
                                if projection_changed {
                                    self.workers.workspace_space.check_soon();
                                }
                                if recovered {
                                    let _ = diagnostic_line(format!(
                                        "mutator_chat_storage_recovered chat={} bytes={bytes}\n",
                                        result.identity
                                    ));
                                }
                            }
                            Err(error) => {
                                // Skip per-chat failure logging for chats without a workspace
                                // (archived, reaped, or unstarted) to avoid a line per archived
                                // chat on every window open; the store traversal summary counts
                                // them instead.
                                if self.chats[index]
                                    .shared
                                    .storage
                                    .record_failure(error.clone(), now)
                                    && self.chats[index].shared.workspace_present
                                {
                                    let _ = diagnostic_line(format!(
                                        "mutator_chat_storage_unavailable chat={} reason={}\n",
                                        result.identity,
                                        serde_json::to_string(&error).unwrap_or_default()
                                    ));
                                }
                            }
                        }
                    }
                    if !self.chats[index].shared.workspace_present {
                        self.chats[index].shared.storage.stop_refreshing();
                    }
                    self.refresh_storage_deadline();
                }
            }
        }
        // Indexed in `ChatCollection`: resting chats whose provider/gate state
        // became active are resumed without walking every maintained chat on
        // idle turns.
        let mut resumed = false;
        if self.chats.has_resting_active_storage() {
            for index in self.chats.resting_active_storage_indices() {
                let entry = &self.chats[index];
                if entry.shared.storage.is_resting() && chat_storage_may_change(entry) {
                    self.chats[index].shared.storage.resume();
                    resumed = true;
                }
            }
        }
        if resumed {
            self.refresh_storage_deadline();
        }
        if self.workers.chat_storage_pending.is_some() || self.workers.chat_storage_sender.is_none()
        {
            return;
        }
        let now = seeddesk_core::clock::behaviour();
        if self.readiness.storage_next.is_none_or(|next| now < next)
            || now < self.next_chat_storage_schedule
        {
            return;
        }
        let Some(index) = self.next_chat_storage_candidate(now) else {
            self.next_chat_storage_schedule = now + CHAT_STORAGE_IDLE_RECHECK_INTERVAL;
            return;
        };
        let serial = self.workers.next_chat_storage_serial;
        self.workers.next_chat_storage_serial =
            self.workers.next_chat_storage_serial.wrapping_add(1).max(1);
        self.chat_storage_cursor = (index + 1) % self.chats.len().max(1);
        let identity = self.chats[index].identity().to_owned();
        let may_be_stale = chat_storage_may_change(&self.chats[index]);
        let request = ChatStorageRequest {
            serial,
            identity: identity.clone(),
            workspace_path: self.chats[index].shared.directory.clone(),
            generation: self.chats[index].shared.storage.generation(),
        };
        let sender = self
            .workers
            .chat_storage_sender
            .as_ref()
            .expect("storage sender checked above")
            .clone();
        match sender.try_send(request) {
            Ok(()) => {
                self.workers.chat_storage_pending = Some(super::state::PendingChatStorage {
                    serial,
                    identity,
                    may_be_stale,
                });
            }
            Err(TrySendError::Full(_)) => {
                self.next_chat_storage_schedule = now + CHAT_STORAGE_IDLE_RECHECK_INTERVAL;
            }
            Err(TrySendError::Disconnected(_)) => {
                self.workers.chat_storage_sender = None;
                let _ = diagnostic_line("mutator_chat_storage_worker_stopped\n".to_owned());
            }
        }
    }

    fn refresh_storage_deadline(&mut self) {
        self.readiness.storage_next = self
            .chats
            .maintained()
            .filter_map(|entry| entry.shared.storage.deadline())
            .min();
    }

    pub(super) fn next_chat_storage_candidate(&self, now: Instant) -> Option<usize> {
        let due = |index: usize| self.chats[index].shared.storage.is_due(now);
        if let Some(active) = self.active_chat.filter(|&index| due(index)) {
            return Some(active);
        }
        let capacity = sidebar_chat_capacity(
            usage_adjusted_height(self.height, self.usage.len(), self.settings.maintainer_mode),
            self.settings.maintainer_mode,
        );
        let visible = self.visible_chats();
        if let Some(index) = visible
            .into_iter()
            .skip(self.sidebar_first_visible)
            .take(capacity)
            .find(|&index| due(index))
        {
            return Some(index);
        }
        let indices = self.chats.maintenance_indices();
        indices
            .iter()
            .copied()
            .filter(|&index| index >= self.chat_storage_cursor)
            .chain(
                indices
                    .iter()
                    .copied()
                    .filter(|&index| index < self.chat_storage_cursor),
            )
            .find(|&index| due(index))
    }

    pub(super) fn show_restored_draft_notice(&mut self, index: usize) {
        if self.content_panel_open()
            || !self.shown_chat_indices().contains(&index)
            || self.notice.is_some()
        {
            return;
        }
        if let Some(notice) = self
            .restored_draft_notices
            .remove(self.chats[index].identity())
        {
            self.notice = Some(notice);
            self.frames.invalidate();
        }
    }

    pub(super) fn apply_restored_drafts(&mut self) {
        let provisional = self
            .restored_drafts
            .iter()
            .filter_map(|(identity, draft)| {
                draft
                    .provisional
                    .as_ref()
                    .filter(|_| {
                        !self
                            .chats
                            .iter()
                            .any(|entry| entry.identity() == identity.as_str())
                    })
                    .map(|creation| (identity.clone(), creation.clone()))
            })
            .collect::<Vec<_>>();
        if !provisional.is_empty() {
            let storage = match worktree_storage_names(&self.project_root) {
                Ok((base, repository)) => worktree_storage_path_at_base(base, repository),
                Err(error) => {
                    self.notice = Some(Notice::navigation_detail(
                        "notice.could_not_restore_provisional_chats_91187e",
                        format!("{error:#}"),
                    ));
                    return;
                }
            };
            for (identity, creation) in provisional {
                let mut entry = new_chat_placeholder_entry(
                    &self.chat_store,
                    &storage,
                    &identity,
                    creation.number,
                    creation.agent,
                );
                entry.shared.liveness = SharedLiveness::NewChatFailed {
                    problem: "Creation was interrupted before its durable record was confirmed"
                        .to_owned(),
                };
                self.next_chat_id = self.next_chat_id.max(creation.number.saturating_add(1));
                self.note_person_created_chat(&identity);
                self.chats.push(entry);
            }
        }
        for index in self.shown_chat_indices() {
            self.show_restored_draft_notice(index);
        }
        let identities = self
            .restored_drafts
            .keys()
            .filter(|identity| {
                self.chats
                    .iter()
                    .any(|entry| entry.identity() == identity.as_str())
            })
            .cloned()
            .collect::<Vec<_>>();
        for identity in identities {
            let Some(restored) = self.restored_drafts.remove(&identity) else {
                continue;
            };
            let Some(entry) = self.chats.by_identity_mut(&identity) else {
                continue;
            };
            let personal_opening = restored.personal_opening;
            // A recovered projection is applied once, before this frontend
            // can have edited the lazily discovered chat.
            if entry.chat.input.text().is_empty() && entry.chat.pictures.is_empty() {
                entry.chat.dispatch_draft_claim = None;
                entry.chat.input = restored.input;
                entry.chat.pictures = restored.pictures;
                if let Some(notice) = restored.notice {
                    self.restored_draft_notices.insert(identity.clone(), notice);
                }
                {
                    let shared = &mut entry.shared;
                    shared.pending_submission = restored.pending_submit;
                }
                entry.chat.input_history = EditHistory::default();
                entry.chat.input_scroll = 0;
                let _ = diagnostic_line(format!(
                    "mutator_frontend_draft_restored chat={} bytes={} pictures={}\n",
                    identity,
                    entry.chat.input.text().len(),
                    entry.chat.pictures.len()
                ));
                self.frames.invalidate();
            }
            // A submission recovered with the draft is still on its way, and a
            // replacement frontend must stand it where the last one did rather
            // than leave the reader a checkpoint they cannot see.
            if let Some(index) = self.chats.index_of(&identity) {
                if personal_opening {
                    self.restore_personal_opening(index);
                }
                self.refresh_queued_projection(index);
                self.show_restored_draft_notice(index);
            }
        }
        let Some(identity) = self.restored_active_chat.clone() else {
            return;
        };
        let resolution = resolve_restored_active_chat(
            &identity,
            self.active_chat,
            self.chats
                .iter()
                .enumerate()
                .map(|(index, entry)| (index, entry.identity())),
        );
        match resolution {
            RestoredActiveChatResolution::Pending => {}
            RestoredActiveChatResolution::Discard => {
                self.restored_active_chat = None;
            }
            RestoredActiveChatResolution::Select(index) => {
                // Restore the active chat underneath Manager, Settings, Archive, or picker views so
                // late sliced discovery never closes what the user opened meanwhile.
                if !self.restore_active_chat(index) {
                    return;
                }
                self.restored_active_chat = None;
                self.show_restored_draft_notice(index);
                let shared = &mut self.chats[index].shared;
                shared.probe_requested = true;
                self.ensure_active_chat_visible();
                self.restart_caret();
                self.frames.invalidate();
                let _ = diagnostic_line(format!(
                    "mutator_frontend_active_chat_restored chat={} frontend_pid={}\n",
                    identity,
                    std::process::id()
                ));
            }
        }
    }

    pub(super) fn current_draft_checkpoint(&self) -> Result<DurableFrontendDraftFile> {
        let mut checkpoint = DurableFrontendDraftFile::empty(&self.draft_checkpoint.frontend);
        checkpoint.revision = self.draft_checkpoint.revision;
        // Only not-yet-discovered rows need copying from the old projection.
        // Live editors below each make one fallible text snapshot; replacing
        // broadcast/questions never first clones the obsolete whole bodies.
        for identity in self.restored_drafts.keys() {
            if let Some(saved) = self.draft_checkpoint.chats.get(identity) {
                let mut text = String::new();
                text.try_reserve_exact(saved.text.len())?;
                text.push_str(&saved.text);
                checkpoint.chats.insert(
                    identity.clone(),
                    DurableChatDraft {
                        personal_opening: saved.personal_opening,
                        provisional: saved.provisional.clone(),
                        pending_submit: saved.pending_submit.clone(),
                        editor: crate::DurableEditorDraft {
                            text,
                            caret: saved.caret,
                            anchor: saved.anchor,
                            pictures: saved.pictures.clone(),
                            stages: saved.stages.clone(),
                        },
                    },
                );
            }
        }
        checkpoint.active_chat = checkpoint_active_chat_identity(
            self.active_chat,
            self.active_chat
                .and_then(|index| self.chats.get(index).map(|entry| (index, entry.identity())))
                .into_iter(),
            self.restored_active_chat.as_deref(),
        );
        let stages = self
            .staged_attachments
            .iter()
            .map(|(prepared, _)| prepared.reference().clone())
            .chain(self.deferred_attachment_stages.iter().cloned())
            .chain(self.draft_checkpoint.stage_references())
            .map(|reference| (reference.transaction_id.clone(), reference))
            .collect::<BTreeMap<_, _>>()
            .into_values()
            .collect::<Vec<_>>();
        for entry in self.chats.draft_entries() {
            let identity = entry.identity().to_owned();
            let shared = &entry.shared;
            let pending_submit = shared.pending_submission.clone();
            let personal_opening = self.has_personal_opening(&identity)
                && (!entry.conversation_has_begun()
                    || pending_submit
                        .as_ref()
                        .is_some_and(|pending| pending.opening.is_some()));
            if entry.chat.input.text().is_empty()
                && entry.chat.pictures.is_empty()
                && entry.chat.prepared.is_empty()
                && pending_submit.is_none()
                && !personal_opening
            {
                checkpoint.chats.remove(&identity);
                continue;
            }
            let provisional =
                if shared.liveness.is_provisional() && !self.wishlist_rows.contains(&identity) {
                    checkpoint.include_provisional_creation();
                    Some(DurableProvisionalCreation {
                        number: entry.provisional_chat_number()?,
                        agent: entry.chat.agent,
                    })
                } else {
                    None
                };
            if entry.chat.input.text().is_empty()
                && entry.chat.pictures.is_empty()
                && pending_submit.is_none()
                && provisional.is_none()
                && !personal_opening
            {
                checkpoint.chats.remove(&identity);
                continue;
            }
            checkpoint.chats.insert(
                identity.clone(),
                DurableChatDraft {
                    personal_opening,
                    provisional,
                    pending_submit,
                    editor: durable_editor_projection(&entry.chat, Some(&identity), &stages)?,
                },
            );
        }
        checkpoint.broadcast = (!self.broadcast.input.text().is_empty()
            || !self.broadcast.pictures.is_empty())
        .then(|| durable_editor_projection(&self.broadcast, None, &stages))
        .transpose()?;
        checkpoint.questions.clear();
        for panel in &self.question_panels {
            if !panel.has_recovery_content() {
                continue;
            }
            let mut answers = Vec::new();
            answers.try_reserve_exact(panel.answers.len())?;
            for answer in &panel.answers {
                answers.push(crate::DurableQuestionAnswer {
                    choice: answer.choice,
                    editor: durable_editor_projection(&answer.draft, Some(&panel.chat), &stages)?,
                });
            }
            let key = panel.recovery_key();
            checkpoint.questions.insert(
                key,
                crate::DurableQuestionDraft {
                    recovery_id: panel.recovery_id.clone(),
                    chat: panel.chat.clone(),
                    card: panel.card.clone(),
                    agent: panel.field().agent,
                    page: panel.page,
                    answers,
                    unconfirmed: panel.submitted || panel.recovery_unconfirmed,
                },
            );
        }
        if checkpoint.broadcast.is_some() || !checkpoint.questions.is_empty() {
            checkpoint.include_unsent_surfaces();
        } else if checkpoint
            .chats
            .values()
            .any(|draft| draft.provisional.is_some())
        {
            checkpoint.include_provisional_creation();
        }
        checkpoint.validate(&checkpoint.frontend)?;
        Ok(checkpoint)
    }

    pub(super) fn draft_references_prepared_attachment(
        &self,
        prepared: &PreparedAttachment,
    ) -> bool {
        let reference = prepared.reference();
        self.chats
            .by_identity(&reference.chat_identity)
            .is_some_and(|entry| {
                entry.chat.pictures.iter().any(|picture| {
                    picture.widget.is_none()
                        && picture.chat.is_none()
                        && picture.wishlist.is_none()
                        && picture.path.file_name().and_then(OsStr::to_str)
                            == Some(reference.leaf.as_str())
                        && entry.chat.input.text().contains(picture.mark)
                }) || entry
                    .chat
                    .input
                    .text()
                    .contains(&prepared.final_path().display().to_string())
            })
            || self.broadcast.pictures.iter().any(|picture| {
                picture.path == prepared.final_path()
                    && self.broadcast.input.text().contains(picture.mark)
            })
            || self
                .broadcast
                .input
                .text()
                .contains(&prepared.final_path().display().to_string())
            || self.question_answers_hold_attachment(
                &reference.chat_identity,
                &reference.leaf,
                &prepared.final_path().display().to_string(),
            )
    }

    pub(super) fn poll_frontend_drafts(&mut self) {
        self.poll_recovery_records();
        self.apply_restored_drafts();
        if self.multi_selection_shown() {
            if let Some(notice) = self.restored_broadcast_notice.take() {
                self.notice = Some(notice);
            }
        }
        if let Some(panel) = self.active_question_panel_mut() {
            if let Some(notice) = panel.answers[panel.page].recovery_notice.take() {
                self.notice = Some(notice);
            }
        }
        for _ in 0..MAX_AUXILIARY_EVENTS_PER_LOOP {
            let result = match self.workers.draft_operation_receiver.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if self.draft_checkpoint_pending || self.workers.filesystem.close_requested {
                        self.draft_checkpoint_pending = false;
                        self.draft_projection_fingerprint = None;
                        self.workers.filesystem.close_requested = false;
                        self.notice = Some(Notice::navigation_text(
                            "notice.mutator_s_draft_saver_stopped_the_unsent_text_st_09d06a",
                        ));
                        self.frames.invalidate();
                    }
                    return;
                }
            };
            match result {
                FrontendDraftOperationResult::RecoveryOwnershipBusy => {
                    // This request met another lifecycle exchange. Keep it
                    // quiet and wait for the next edit or explicit Close.
                    self.draft_checkpoint_pending = false;
                    self.draft_ownership_attempted_fingerprint =
                        self.draft_projection_fingerprint.take();
                    self.workers.filesystem.close_requested = false;
                    self.frames.invalidate();
                }
                FrontendDraftOperationResult::RecoveryOwnership { error } => {
                    if let Some(error) = error {
                        self.draft_ownership_attempted_fingerprint =
                            self.draft_projection_fingerprint.take();
                        self.draft_directory_fenced = false;
                        self.draft_checkpoint_pending = false;
                        if self.workers.filesystem.close_requested {
                            self.notice = Some(Notice::navigation_detail(
                                "notice.could_not_save_the_unsent_drafts_the_window_stay_de6958",
                                error.to_string(),
                            ));
                            self.workers.filesystem.close_requested = false;
                        }
                    } else {
                        self.draft_ownership_ready = true;
                        self.draft_ownership_attempted_fingerprint = None;
                        if self.notice.as_ref().is_some_and(|notice| {
                            notice.is_navigation("notice.draft_recovery_unavailable")
                                || notice.is_navigation("notice.could_not_save_the_unsent_drafts_the_window_stay_de6958")
                                || notice.raw_text().is_some_and(|raw| {
                                    raw.starts_with("Unsent text cannot be kept for recovery yet:")
                                        || raw.starts_with("Could not save the unsent drafts; the window stays open. Retry closing:")
                                })
                        }) {
                            self.notice = None;
                        }
                    }
                    self.frames.invalidate();
                }
                FrontendDraftOperationResult::RecoveryFenced { revision, error } => {
                    self.draft_checkpoint_pending = false;
                    self.draft_directory_fenced =
                        error.is_none() && revision == self.draft_checkpoint.revision;
                    if let Some(error) = error {
                        self.workers.filesystem.close_requested = false;
                        self.notice = Some(Notice::navigation_detail(
                            "notice.could_not_finish_saving_the_unsent_drafts_the_wi_9538da",
                            error.to_string(),
                        ));
                    }
                }
                FrontendDraftOperationResult::WishlistCheckpointed { revision, error } => {
                    self.draft_checkpoint_pending = false;
                    self.draft_directory_fenced = false;
                    if let Some(error) = error {
                        self.workers.filesystem.close_requested = false;
                        self.readiness.drafts = true;
                        self.next_draft_retry =
                            seeddesk_core::clock::behaviour() + Duration::from_secs(1);
                        self.notice = Some(Notice::navigation_detail(
                            "notice.could_not_save_wishlist_comment_recovery_the_com_5c7130",
                            error.to_string(),
                        ));
                    } else {
                        self.wishlist_saved_revision = revision;
                    }
                    self.progress_window_close();
                    self.frames.invalidate();
                }
                FrontendDraftOperationResult::AttachmentStaged {
                    prepared,
                    presentation,
                } => {
                    let identity = prepared.reference().chat_identity.clone();
                    if self.insert_staged_attachment(&identity, &prepared, presentation) {
                        self.staged_attachments.push_back((prepared, None));
                    } else {
                        self.settle_attachment(&identity);
                        self.abandoned_attachments.push_back(prepared);
                    }
                }
                FrontendDraftOperationResult::Checkpointed {
                    checkpoint,
                    publication,
                } => {
                    self.draft_checkpoint = checkpoint;
                    self.draft_directory_fenced = false;
                    self.draft_checkpoint_pending = false;
                    if let Some((reference, error)) = publication {
                        if let Some(error) = error {
                            self.workers.filesystem.close_requested = false;
                            let index = self.chats.index_of(&reference.chat_identity);
                            self.deferred_attachment_stages.push_back(reference);
                            let text = format!(
                                "The attachment and draft are safely staged, but publication is being retried: {error}"
                            );
                            match index {
                                Some(index) => self.report_chat_failure(index, text),
                                None => self.notice = Some(Notice::raw(text)),
                            }
                            self.frames.invalidate();
                        } else {
                            self.settle_attachment(&reference.chat_identity);
                            let _ = diagnostic_line(format!(
                                "mutator_frontend_attachment_checkpointed chat={} transaction={}\n",
                                reference.chat_identity, reference.transaction_id
                            ));
                        }
                    }
                }
                FrontendDraftOperationResult::AttachmentRecovered(reference) => {
                    self.draft_checkpoint_pending = false;
                    self.settle_attachment(&reference.chat_identity);
                    self.deferred_attachment_stages
                        .retain(|candidate| candidate.transaction_id != reference.transaction_id);
                }
                FrontendDraftOperationResult::AttachmentAbandoned => {}
                FrontendDraftOperationResult::OpeningCopiesFenced {
                    chat_identity,
                    request_id,
                    error,
                } => {
                    let Some(index) = self.chats.index_of(&chat_identity) else {
                        continue;
                    };
                    let shared = &mut self.chats[index].shared;
                    if !finish_opening_copies_fence(
                        &mut shared.accepted_opening_copies,
                        &request_id,
                        error.is_none(),
                    ) {
                        continue;
                    }
                    if let Some(detail) = error {
                        self.readiness.drafts = true;
                        self.next_draft_retry =
                            seeddesk_core::clock::behaviour() + Duration::from_secs(1);
                        let _ = diagnostic_line(format!(
                            "mutator_opening_fanout_durability_deferred chat={} reason={}\n",
                            chat_identity,
                            serde_json::to_string(&detail).unwrap_or_default()
                        ));
                        self.report_chat_failure(
                            index,
                            format!(
                                "Mutator is holding this opening's further chats back until the sent draft is safely put away: {detail}"
                            ),
                        );
                        self.frames.invalidate();
                    }
                }
                FrontendDraftOperationResult::Failed {
                    operation,
                    error,
                    prepared,
                    chat_identity,
                } => {
                    self.draft_checkpoint_pending = false;
                    self.draft_projection_fingerprint = None;
                    self.workers.filesystem.close_requested = false;
                    self.readiness.drafts = true;
                    self.next_draft_retry =
                        seeddesk_core::clock::behaviour() + Duration::from_secs(1);
                    if let Some(prepared) = prepared {
                        self.staged_attachments.push_front((prepared, None));
                    }
                    let mut dropped = false;
                    let index = if let Some(identity) = chat_identity {
                        self.question_attachments.remove(&identity);
                        if let Some(files) = self
                            .dropped_files
                            .get_mut(&identity)
                            .filter(|files| files.staging.is_some())
                        {
                            files.refuse(&error);
                            dropped = true;
                        }
                        self.settle_attachment(&identity);
                        self.chats.index_of(&identity)
                    } else {
                        None
                    };
                    let _ = diagnostic_line(format!(
                        "mutator_frontend_draft_operation_failed operation={} reason={}\n",
                        operation,
                        serde_json::to_string(&error).unwrap_or_default()
                    ));
                    // A drop tells what it could not attach when its last file is
                    // through.
                    if dropped {
                        continue;
                    }
                    let text = if operation == "file attachment staging" {
                        format!(
                            "The dropped file was not attached; fix the problem and drop it again: {error}"
                        )
                    } else if operation == "attachment staging" {
                        format!("The picture was not attached; paste it again: {error}")
                    } else {
                        format!(
                            "Mutator could not finish {operation}; the unsent field remains visible and will be retried: {error}"
                        )
                    };
                    match index {
                        Some(index) => self.report_chat_failure(index, text),
                        None => self.notice = Some(Notice::raw(text)),
                    }
                    self.frames.invalidate();
                }
            }
        }
        self.stage_dropped_files();
        self.start_fenced_opening_copies();
        self.request_checkpointed_opening_copies_fence();
        self.dispatch_durable_submissions();
        if self.draft_checkpoint_pending {
            return;
        }
        if !self.workers.filesystem.close_requested
            && seeddesk_core::clock::behaviour() < self.next_draft_retry
        {
            return;
        }
        if self.draft_recovery_unreadable {
            self.progress_window_close();
            return;
        }
        if !self.draft_ownership_ready
            && !self.workers.filesystem.close_requested
            && self.draft_ownership_attempted_fingerprint.as_ref()
                == Some(&self.frontend_draft_fingerprint())
        {
            self.request_wishlist_checkpoint();
            return;
        }
        if let Some(prepared) = self.abandoned_attachments.pop_front() {
            match self
                .workers
                .draft_operation_sender
                .try_send(FrontendDraftOperation::AbandonAttachment(prepared))
            {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(FrontendDraftOperation::AbandonAttachment(
                    prepared,
                )))
                | Err(mpsc::TrySendError::Disconnected(
                    FrontendDraftOperation::AbandonAttachment(prepared),
                )) => self.abandoned_attachments.push_front(prepared),
                Err(_) => unreachable!(),
            }
            return;
        }
        if let Some(reference) = self.deferred_attachment_stages.front().cloned() {
            match self
                .workers
                .draft_operation_sender
                .try_send(FrontendDraftOperation::RecoverAttachment(reference))
            {
                Ok(()) => self.draft_checkpoint_pending = true,
                Err(mpsc::TrySendError::Full(_)) => {}
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    self.notice = Some(Notice::navigation_text(
                        "notice.mutator_s_draft_worker_stopped_before_publishing_341ecc",
                    ));
                    self.frames.invalidate();
                }
            }
            return;
        }
        let mut retained = VecDeque::new();
        while let Some((prepared, drawn)) = self.staged_attachments.pop_front() {
            if self.draft_references_prepared_attachment(&prepared) {
                retained.push_back((prepared, drawn));
            } else {
                self.settle_attachment(&prepared.reference().chat_identity);
                self.abandoned_attachments.push_back(prepared);
            }
        }
        self.staged_attachments = retained;
        if !self.abandoned_attachments.is_empty() {
            return;
        }
        let fingerprint = self.frontend_draft_fingerprint();
        if self.draft_projection_fingerprint.as_ref() == Some(&fingerprint)
            && self.staged_attachments.is_empty()
        {
            self.request_wishlist_checkpoint();
            self.progress_window_close();
            return;
        }
        let mut desired = match self.current_draft_checkpoint() {
            Ok(desired) => desired,
            Err(error) => {
                self.notice = Some(Notice::navigation_detail(
                    "notice.mutator_could_not_save_this_draft_it_stays_in_th_6f4139",
                    format!("{error:#}"),
                ));
                self.workers.filesystem.close_requested = false;
                self.frames.invalidate();
                return;
            }
        };
        desired.revision = self.draft_checkpoint.revision;
        // An attachment only a question's answer names leaves the chat's own
        // draft as it was, and is still published with the next checkpoint.
        if desired == self.draft_checkpoint && self.staged_attachments.is_empty() {
            self.draft_projection_fingerprint = Some(fingerprint);
            self.request_wishlist_checkpoint();
            self.progress_window_close();
            return;
        }
        let expected_revision = self.draft_checkpoint.revision;
        desired.revision = expected_revision.saturating_add(1);
        let prepared = self
            .staged_attachments
            .pop_front()
            .map(|(prepared, _)| prepared);
        match self
            .workers
            .draft_operation_sender
            .try_send(FrontendDraftOperation::Checkpoint {
                expected_revision,
                checkpoint: Box::new(desired),
                prepared,
            }) {
            Ok(()) => {
                self.draft_checkpoint_pending = true;
                self.draft_projection_fingerprint = Some(fingerprint);
            }
            Err(mpsc::TrySendError::Full(FrontendDraftOperation::Checkpoint {
                prepared, ..
            })) => {
                if let Some(prepared) = prepared {
                    self.staged_attachments.push_front((prepared, None));
                }
            }
            Err(mpsc::TrySendError::Disconnected(FrontendDraftOperation::Checkpoint {
                prepared,
                ..
            })) => {
                if let Some(prepared) = prepared {
                    self.staged_attachments.push_front((prepared, None));
                }
                self.workers.filesystem.close_requested = false;
                self.notice = Some(Notice::navigation_text(
                    "notice.mutator_s_draft_saver_stopped_the_unsent_text_st_09d06a",
                ));
            }
            Err(_) => unreachable!(),
        }
    }

    /// Ask the bounded draft worker to durably fence at most one accepted opening in the
    /// acknowledged checkpoint; directory fsync can stall and must stay off the Wayland thread.
    pub(super) fn request_checkpointed_opening_copies_fence(&mut self) {
        if seeddesk_core::clock::behaviour() < self.next_draft_retry {
            return;
        }
        let mut request = None;
        for mut entry in self.chats.maintained_mut() {
            if entry.shared.accepted_opening_copies.is_none() {
                continue;
            }
            let shared = &mut entry.shared;
            let Some(request_id) = request_opening_copies_fence(
                &mut shared.accepted_opening_copies,
                &self.draft_checkpoint,
                &shared.identity,
            ) else {
                continue;
            };
            request = Some((shared.identity.clone(), request_id));
            break;
        }
        let Some((chat_identity, request_id)) = request else {
            return;
        };
        let operation = FrontendDraftOperation::FenceOpeningCopies {
            chat_identity: chat_identity.clone(),
            request_id: request_id.clone(),
        };
        let disconnected = match self.workers.draft_operation_sender.try_send(operation) {
            Ok(()) => return,
            Err(mpsc::TrySendError::Full(_)) => false,
            Err(mpsc::TrySendError::Disconnected(_)) => true,
        };
        if let Some(entry) = self.chats.by_identity_mut(&chat_identity) {
            {
                let shared = &mut entry.shared;
                finish_opening_copies_fence(
                    &mut shared.accepted_opening_copies,
                    &request_id,
                    false,
                );
            }
        }
        if disconnected {
            self.notice = Some(Notice::navigation_text(
                "notice.mutator_s_draft_worker_stopped_before_it_finishe_4492b2",
            ));
            self.frames.invalidate();
        }
    }

    /// Start at most one sibling set after the draft worker established the
    /// power-loss fence. Resolving the origin by identity avoids retaining a
    /// vector index across any intervening sidebar mutation.
    pub(super) fn start_fenced_opening_copies(&mut self) {
        let Some(identity) = self.chats.iter().find_map(|entry| {
            let shared = &entry.shared;
            shared
                .accepted_opening_copies
                .as_ref()
                .is_some_and(|copies| {
                    copies.fence == OpeningCopiesFence::Fenced
                        && opening_copies_checkpointed(
                            &self.draft_checkpoint,
                            &shared.identity,
                            &copies.request_id,
                        )
                })
                .then(|| shared.identity.clone())
        }) else {
            return;
        };
        let Some(index) = self.chats.index_of(&identity) else {
            return;
        };
        let copies = {
            let shared = &mut self.chats[index].shared;
            take_fenced_opening_copies(
                &mut shared.accepted_opening_copies,
                &self.draft_checkpoint,
                &shared.identity,
            )
        };
        let Some(copies) = copies else {
            return;
        };
        let origin_agent = copies.origin.unwrap_or(self.chats[index].chat.agent);
        self.start_opening_copies(index, &copies.prepared, origin_agent, &copies.fleet);
    }

    /// Change-detection snapshot of all state governing pending-message dispatch (host location,
    /// queue hold, in-flight state, retry, checkpoint, child start record, and Stop).
    fn submission_dispatch_inputs(&self) -> Vec<SubmissionDispatchInputs> {
        if !self.chats.has_retry_candidates() {
            return Vec::new();
        }
        let now = seeddesk_core::clock::behaviour();
        self.chats
            .retry_candidate_indices()
            .into_iter()
            .filter_map(|index| {
                let shared = &self.chats[index].shared;
                let pending = shared.pending_submission.as_ref()?;
                Some(SubmissionDispatchInputs {
                    index,
                    request_id: pending.request_id.clone(),
                    host_pid: shared.host.as_ref().map(|host| host.host_pid),
                    owner_active: shared.owner_active,
                    liveness: std::mem::discriminant(&shared.liveness),
                    fenced: matches!(
                        shared.liveness,
                        SharedLiveness::Live {
                            submission_fenced: true,
                            ..
                        }
                    ),
                    in_flight: shared.pending_submission_in_flight,
                    checkpointed: self
                        .draft_checkpoint
                        .chats
                        .get(&shared.identity)
                        .and_then(|draft| draft.pending_submit.as_ref())
                        == Some(pending),
                    retry_due: shared.pending_submission_retry.ready(now),
                    stopping: shared.stop_after_start
                        || shared
                            .pending_host_operations
                            .contains_key(&FrontendHostOperationKind::Stop),
                    startup_refused: shared.startup_refusal.is_some(),
                    after_latest_stop: pending.after_explicit_stop == shared.observed_explicit_stop,
                    child_start_permitted: self
                        .child_follower
                        .permits_submission(&shared.identity, &pending.request_id),
                })
            })
            .collect()
    }

    /// Re-runs only when decisive dispatch inputs change, preventing probe loops on unchanged host
    /// replies.
    pub(super) fn dispatch_submissions_when_ready(&mut self) {
        if !self.readiness.submissions
            && self.submission_dispatch_inputs() == self.readiness.submission_inputs
        {
            return;
        }
        self.dispatch_durable_submissions();
    }

    pub(super) fn dispatch_durable_submissions(&mut self) {
        self.readiness.submissions = false;
        let before = self.submission_dispatch_inputs();
        self.send_durable_submissions();
        let after = self.submission_dispatch_inputs();
        if after != before {
            // What it did moved a deadline, a retry after a failed start
            // among them, so the next one is registered.
            self.readiness.retries = true;
        }
        self.readiness.submission_inputs = after;
    }

    fn send_durable_submissions(&mut self) {
        for index in self.chats.maintenance_indices() {
            let canceled = {
                let shared = &self.chats[index].shared;
                shared
                    .pending_submission
                    .as_ref()
                    .filter(|pending| {
                        !shared.stop_after_start
                            && !shared
                                .pending_host_operations
                                .contains_key(&FrontendHostOperationKind::Stop)
                            && pending.after_explicit_stop != shared.observed_explicit_stop
                    })
                    .cloned()
            };
            if let Some(pending) = canceled {
                if let Some(root) = pending
                    .opening
                    .as_ref()
                    .and_then(|opening| opening.child_start.clone())
                {
                    self.cancel_child_start(index, root);
                }
                let returned = take_back_pending_submission(&mut self.chats[index], &pending);
                if returned.restored_an_opening() {
                    self.store_prepared_messages(index);
                }
                self.refresh_queued_projection(index);
                self.notice = Some(Notice::navigation_text(match returned {
                    super::chat_state::ReturnedSubmission::ToTheField => {
                        "notice.stop_returns_field"
                    }
                    super::chat_state::ReturnedSubmission::ToItsOpening => {
                        "notice.stop_returns_opening"
                    }
                }));
                self.frames.invalidate();
                continue;
            }
            let now = seeddesk_core::clock::behaviour();
            let action = {
                let shared = &self.chats[index].shared;
                if shared.stop_after_start
                    || shared.startup_refusal.is_some()
                    || shared
                        .pending_host_operations
                        .contains_key(&FrontendHostOperationKind::Stop)
                {
                    continue;
                }
                let Some(pending) = shared.pending_submission.clone() else {
                    continue;
                };
                // The start this message causes reads the chosen model, so a
                // choice still on its way to the disk goes first.
                if self
                    .workers
                    .filesystem
                    .pending(&super::pi_models::pi_model_save_key(&shared.identity))
                {
                    continue;
                }
                let checkpoint_matches = self
                    .draft_checkpoint
                    .chats
                    .get(&shared.identity)
                    .and_then(|draft| draft.pending_submit.as_ref())
                    == Some(&pending);
                shared_submission_action(
                    shared.host.is_some(),
                    shared.owner_active,
                    &shared.liveness,
                    shared.pending_submission_in_flight,
                    checkpoint_matches,
                    shared.pending_submission_retry.ready(now),
                )
            };
            if action != SharedSubmissionAction::Wait && !self.guard_child_submission(index) {
                continue;
            }
            match action {
                SharedSubmissionAction::Wait => continue,
                SharedSubmissionAction::ProbeOwner => {
                    // Probe restored descriptor read-only before submitting; replacement host
                    // startup fences may still be settling.
                    self.probe_shared_chat_at(index);
                    continue;
                }
                SharedSubmissionAction::ResumeLocally => {
                    if let Err(error) = self.start_submission_host(index) {
                        let (identity, retry_delay) = {
                            let shared = &mut self.chats[index].shared;
                            (
                                shared.identity.clone(),
                                shared
                                    .pending_submission_retry
                                    .failed(seeddesk_core::clock::behaviour()),
                            )
                        };
                        let detail = format!("{error:#}");
                        let _ = diagnostic_line(format!(
                            "mutator_durable_submit_resume_deferred chat={identity} retry_ms={} reason={}\n",
                            retry_delay.as_millis(),
                            serde_json::to_string(&detail).unwrap_or_default()
                        ));
                        self.frames.invalidate();
                        continue;
                    }
                    // Do not dispatch while startup is pending; any descriptor present is the dead
                    // prior owner being replaced.
                    continue;
                }
                SharedSubmissionAction::DispatchPrivate => {}
            }
            let (identity, pending, host) = {
                let shared = &self.chats[index].shared;
                if shared.stop_after_start
                    || shared
                        .pending_host_operations
                        .contains_key(&FrontendHostOperationKind::Stop)
                {
                    continue;
                }
                let Some(pending) = shared.pending_submission.clone() else {
                    continue;
                };
                let Some(host) = shared.host.clone() else {
                    continue;
                };
                (shared.identity.clone(), pending, host)
            };
            let request = FrontendHostOperationRequest {
                personal_takeover: pending.personal_takeover.clone(),
                window_control_token: None,
                submission_stop_fence: pending.after_explicit_stop.clone(),
                identity: identity.clone(),
                host,
                request_id: pending.request_id.clone(),
                command: ChatHostWireCommand::Submit {
                    text: pending.text.clone(),
                    agent: pending.opening.as_ref().and_then(|opening| opening.origin),
                },
                admitted_at: seeddesk_core::clock::measurement(),
            };
            match self.workers.host_operation_sender.try_send(request) {
                Ok(()) => {
                    {
                        let shared = &mut self.chats[index].shared;
                        shared.pending_submission_in_flight = true;
                    }
                    let _ = diagnostic_line(format!(
                        "mutator_durable_submit_dispatched chat={} request={}\n",
                        identity, pending.request_id
                    ));
                }
                Err(TrySendError::Full(_)) => {
                    self.readiness.submissions = true;
                    break;
                }
                Err(TrySendError::Disconnected(_)) => {
                    self.notice = Some(Notice::navigation_text(
                        "notice.seeddesk_s_background_sender_for_this_chat_stopp_44a30f",
                    ));
                    self.frames.invalidate();
                    break;
                }
            }
        }
    }

    /// Insert pasted text into the message field of the chat it was aimed
    /// at, which may since have left the screen but still composes its own
    /// draft.
    pub(super) fn deliver_paste(&mut self, chat_identity: &str, text: &str) {
        let destination = self.paste_destination(chat_identity);
        if self.settings.maintainer_mode
            && matches!(destination, PasteDestination::Draft(_))
            && !legacy_wishlist_ids(text).is_empty()
        {
            self.prepare_own_wishlist_paste(chat_identity, destination, Arc::new(text.to_owned()));
            return;
        }
        self.deliver_prepared_paste(chat_identity, text, &[]);
    }
    pub(super) fn deliver_prepared_paste(
        &mut self,
        chat_identity: &str,
        text: &str,
        snapshots: &[DraftWishlistReference],
    ) {
        // Route paste to the open rename field instead of the draft behind it, sanitized as a
        // single-line chat name.
        let renaming = self
            .rename
            .as_ref()
            .is_some_and(|rename| self.chats[rename.index].identity() == chat_identity);
        let finding = self.find.is_some()
            && self
                .active_entry()
                .is_some_and(|entry| entry.identity() == chat_identity);
        if self
            .active_plan_view()
            .is_some_and(|panel| panel.find.is_some() && panel.chat == chat_identity)
        {
            if let Ok(text) = crate::try_sanitize_clipboard_text(text, false) {
                self.insert_plan_view_query_text(&text);
            }
            return;
        }
        let searching = self.chat_search.is_some() && !renaming;
        if searching {
            let text = sanitize_clipboard_text(text);
            if !text.is_empty() && self.insert_chat_search_text(&text) {
                let _ = diagnostic_line(format!(
                    "mutator_clipboard_paste chat={chat_identity} bytes={}\n",
                    text.len()
                ));
            }
            return;
        }
        let text = match crate::try_sanitize_clipboard_text(text, !(renaming || finding)) {
            Ok(text) => text,
            Err(error) => {
                self.notice = Some(Notice::navigation_detail(
                    "notice.not_enough_memory_to_paste_this_text_your_draft_6f816e",
                    error.to_string(),
                ));
                self.frames.invalidate();
                return;
            }
        };
        if text.is_empty() {
            let _ = diagnostic_paste_stopped("empty_text", chat_identity);
            return;
        }
        if finding {
            let Some(find) = self.find.as_mut() else {
                return;
            };
            if editor_bytes_after_replacement(&find.query, text.len()) > MAX_TRANSCRIPT_FIND_BYTES
                || find.query.try_insert_str(&text).is_err()
            {
                let _ = diagnostic_line(format!(
                    "mutator_find_query_refused limit={MAX_TRANSCRIPT_FIND_BYTES}\n"
                ));
                return;
            }
            let _ = diagnostic_line(format!(
                "mutator_clipboard_paste chat={chat_identity} bytes={}\n",
                text.len()
            ));
            self.find_query_changed();
            return;
        }
        if renaming {
            let Some(rename) = self.rename.as_mut() else {
                return;
            };
            let index = rename.index;
            if editor_bytes_after_replacement(&rename.editor, text.len()) > MAX_CHAT_RENAME_BYTES {
                self.report_chat_failure(index, CHAT_NAME_TOO_LONG_PASTED.to_owned());
                self.frames.invalidate();
                return;
            }
            if let Err(error) = rename.history.try_paste(&mut rename.editor, &text) {
                self.report_chat_failure(
                    index,
                    format!(
                        "Paste was refused because Mutator could not reserve the bounded rename field: {error:#}"
                    ),
                );
                self.frames.invalidate();
                return;
            }
            let _ = diagnostic_line(format!(
                "mutator_clipboard_paste chat={chat_identity} bytes={}\n",
                text.len()
            ));
            self.restart_caret();
            return;
        }
        let Some(index) = self.chats.index_of(chat_identity) else {
            let _ = diagnostic_paste_stopped("chat_is_gone", chat_identity);
            return;
        };
        let Some(before) = self.begin_projection_mutation(index, "Paste") else {
            return;
        };
        let (text, links, entries) = match self.pasted_draft_references(index, &text, snapshots) {
            Ok(Some(composed)) => (
                std::borrow::Cow::Owned(composed.text),
                composed.links,
                composed.entries,
            ),
            Ok(None) => (text, Vec::new(), Vec::new()),
            Err(error) => {
                self.abort_projection_mutation(index, before, "Paste", error);
                return;
            }
        };
        let entry = &mut self.chats[index];
        if let Err(error) = entry
            .chat
            .input_history
            .try_paste(&mut entry.chat.input, &text)
        {
            self.abort_projection_mutation(index, before, "Paste", error);
            return;
        }
        // Rich references are attached only after their marks entered the field.
        for (mark, reference) in links {
            if !self.chats[index].chat.input.text().contains(mark) {
                continue;
            }
            let attached = match reference {
                PastedReference::Chat(source) => self.attach_pasted_chat_link(index, source, mark),
                PastedReference::Wishlist(position) => match entries.get(position) {
                    Some(entry) => self.attach_pasted_wishlist_reference(index, entry, mark),
                    None => Ok(()),
                },
            };
            if let Err(error) = attached {
                self.abort_projection_mutation(index, before, "Paste", error);
                return;
            }
        }
        if !self.finish_projection_mutation(index, before, "Paste") {
            return;
        }
        let _ = diagnostic_line(format!(
            "mutator_clipboard_paste chat={chat_identity} bytes={}\n",
            text.len()
        ));
        self.restart_caret();
    }

    /// Rewrite pasted worktree paths and wishlist references into draft marks (`None` fast path for
    /// ordinary text); items are attached only after those marks enter the field.
    fn pasted_draft_references(
        &self,
        index: usize,
        text: &str,
        snapshots: &[DraftWishlistReference],
    ) -> Result<Option<PastedDraftReferences>> {
        // Wishlist snapshots come from copy-time clipboard context, or one
        // live-store read on the clipboard reader for plain references.
        if !text.contains('/') && !text.contains(crate::harness_wishlist::REFERENCE_PREFIX) {
            return Ok(None);
        }
        let mut entries: Vec<DraftWishlistReference> = Vec::new();
        let runs = split_pasted_references(text, |word| {
            if let Some(id) = crate::harness_wishlist::referenced_id(word) {
                // Outside Maintainer Mode a reference stays the words it is.
                if !self.settings.maintainer_mode {
                    return None;
                }
                let entry = snapshots.iter().find(|entry| entry.id == id)?.clone();
                if let Some(known) = entries.iter().position(|known| *known == entry) {
                    return Some(PastedReference::Wishlist(known));
                }
                entries.push(entry);
                return Some(PastedReference::Wishlist(entries.len().saturating_sub(1)));
            }
            self.chat_of_worktree_path(word).map(PastedReference::Chat)
        });
        if !runs
            .iter()
            .any(|run| matches!(run, PastedRun::Reference { .. }))
        {
            return Ok(None);
        }
        let mut taken = Vec::new();
        let composed = composed_pasted_draft(&runs, || {
            let mark = next_picture_mark_after(&self.chats[index].chat.pictures, &taken)?;
            taken.push(mark);
            Some(mark)
        })?;
        Ok(Some(PastedDraftReferences {
            text: composed.text,
            links: composed.links,
            entries,
        }))
    }

    fn chat_of_worktree_path(&self, candidate: &str) -> Option<usize> {
        if !Path::new(candidate).is_absolute() {
            return None;
        }
        chat_at_worktree_path(
            self.chats
                .iter()
                .map(|entry| (entry.identity(), entry.chat.archived, entry.chat.deleting)),
            |index| self.chats.get(index).map(ChatEntry::worktree),
            Path::new(candidate),
        )
    }

    /// Stand one pasted wishlist entry at the mark the draft already carries
    /// for it. The badge is drawn to the title, and the message the draft
    /// becomes says the whole entry in its place.
    fn attach_pasted_wishlist_reference(
        &mut self,
        index: usize,
        entry: &DraftWishlistReference,
        mark: char,
    ) -> Result<()> {
        let reference = entry.clone();
        let attached = format!(
            "mutator_wishlist_reference_attached entry={} target={}\n",
            reference.id,
            self.chats[index].identity()
        );
        let item = wishlist_reference_draft_item(&self.font, mark, reference);
        self.chats[index]
            .chat
            .pictures
            .try_reserve(1)
            .context("reserve pasted wishlist reference")?;
        self.chats[index].chat.pictures.push(item);
        let _ = diagnostic_line(attached);
        Ok(())
    }

    /// Attach a pasted chat at its mark using the same `DraftChatLink` item (and captured title) as
    /// a dragged sidebar row, keeping both representations identical.
    fn attach_pasted_chat_link(&mut self, index: usize, source: usize, mark: char) -> Result<()> {
        let link = DraftChatLink {
            identity: self.chats[source].identity().to_owned(),
            title: chat_title_text(&self.chats[source].chat.title()),
        };
        let attached = format!(
            "mutator_chat_link_attached source={} target={}\n",
            link.identity,
            self.chats[index].identity()
        );
        let item = self.chat_link_draft_item(mark, link);
        self.chats[index]
            .chat
            .pictures
            .try_reserve(1)
            .context("reserve pasted chat link")?;
        self.chats[index].chat.pictures.push(item);
        let _ = diagnostic_line(attached);
        Ok(())
    }

    /// The draft item one chat reference stands at, wherever that reference
    /// came from: a badge drawn to the title captured with it, and no picture
    /// of its own to draw.
    pub(super) fn chat_link_draft_item(&self, mark: char, link: DraftChatLink) -> DraftPicture {
        let (width, height) = chat_badge_size(&self.font, &link);
        DraftPicture {
            mark,
            widget: None,
            chat: Some(link),
            wishlist: None,
            path: PathBuf::new(),
            video: false,
            width,
            height,
            image: Thumbnail::new(1, 1, vec![0, 0, 0]),
        }
    }

    /// Write pasted images next to chat history and insert a thumbnail mark in the draft (or raw
    /// path if unreadable); submitted messages pass file paths so every backend sandbox and
    /// transcript replay works identically.
    pub(super) fn deliver_attachment(
        &mut self,
        chat_identity: &str,
        kind: &'static ClipboardImageKind,
        bytes: Vec<u8>,
        drawn: Option<DrawnPicture>,
        answer: Option<super::questions::QuestionAttachment>,
    ) {
        if !bytes.starts_with(kind.signature) {
            let _ = diagnostic_line(format!(
                "mutator_clipboard_attachment_malformed chat={chat_identity} offered={} bytes={}\n",
                kind.mime_type,
                bytes.len()
            ));
            let text = format!(
                "The clipboard offered {}, but what it handed over is not one.",
                kind.mime_type
            );
            let target = self.chats.index_of(chat_identity);
            match target {
                Some(index) => self.report_chat_failure(index, text),
                None => self.notice = Some(Notice::raw(text)),
            }
            self.frames.invalidate();
            return;
        }
        // A chat name is typed, not attached: a picture pasted into the open
        // rename field would have nowhere to go.
        let renaming = self
            .rename
            .as_ref()
            .map(|rename| rename.index)
            .filter(|index| self.chats[*index].identity() == chat_identity);
        if let Some(index) = renaming {
            let _ = diagnostic_paste_stopped("chat_name_is_being_typed", chat_identity);
            self.report_chat_failure(
                index,
                "A chat name takes text; attach the picture to a message instead.".to_owned(),
            );
            self.frames.invalidate();
            return;
        }
        let Some(index) = self.chats.index_of(chat_identity) else {
            let _ = diagnostic_paste_stopped("chat_is_gone", chat_identity);
            return;
        };
        if !self
            .pending_attachment_chats
            .insert(chat_identity.to_owned())
        {
            self.report_chat_failure(
                index,
                "This chat is still saving its previous attachment; try this paste again when it finishes."
                    .to_owned(),
            );
            self.frames.invalidate();
            return;
        }
        match answer {
            Some(answer) => {
                self.question_attachments
                    .insert(chat_identity.to_owned(), answer);
            }
            None => {
                self.question_attachments.remove(chat_identity);
            }
        }
        let request = FrontendDraftOperation::StageAttachment {
            chat_identity: chat_identity.to_owned(),
            kind,
            bytes,
            drawn,
        };
        match self.workers.draft_operation_sender.try_send(request) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => {
                self.question_attachments.remove(chat_identity);
                self.pending_attachment_chats.remove(chat_identity);
                self.report_chat_failure(
                    index,
                    "Mutator is still saving another unsent edit; try this paste again in a moment."
                        .to_owned(),
                );
                self.frames.invalidate();
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.question_attachments.remove(chat_identity);
                self.pending_attachment_chats.remove(chat_identity);
                self.report_chat_failure(
                    index,
                    "Mutator's draft worker is unavailable; the picture was not attached."
                        .to_owned(),
                );
                self.frames.invalidate();
            }
        }
    }

    /// Insert a worker-staged attachment into editor state without disk I/O (published on the next
    /// atomic checkpoint); routes to an open question card's answer rather than the chat draft.
    pub(super) fn insert_staged_attachment(
        &mut self,
        chat_identity: &str,
        prepared: &PreparedAttachment,
        presentation: StagedAttachmentPresentation,
    ) -> bool {
        let path = prepared.final_path();
        let (operation, drawn, dropped_file, video) = match presentation {
            StagedAttachmentPresentation::Picture(drawn) => {
                ("Picture attachment", drawn, false, false)
            }
            StagedAttachmentPresentation::File { video, thumbnail } => {
                ("File attachment", thumbnail, true, video)
            }
        };
        let staged = StagedDraftItem {
            chat_identity,
            prepared,
            path: &path,
            dropped_file,
            video,
        };
        if let Some(destination) = self.question_attachments.remove(chat_identity) {
            let Some(draft) = self.question_attachment_draft(chat_identity, &destination) else {
                self.report_file_drop_failure(
                    chat_identity,
                    "The question was answered or closed before the attachment arrived, so it was not attached."
                        .to_owned(),
                );
                return false;
            };
            let written =
                draft
                    .begin_draft_mutation()
                    .and_then(|before| match staged.write(draft, drawn) {
                        Ok(()) => Ok(()),
                        Err(error) => {
                            draft.restore_draft_projection(before);
                            Err(error)
                        }
                    });
            if let Err(error) = written {
                self.report_file_drop_failure(
                    chat_identity,
                    format!("The answer could not take the attachment: {error:#}"),
                );
                return false;
            }
            self.frames.invalidate();
            self.restart_caret();
            return true;
        }
        let Some(index) = self.chats.index_of(chat_identity) else {
            return false;
        };
        let Some(before) = self.begin_projection_mutation(index, operation) else {
            return false;
        };
        if let Err(error) = staged.write(&mut self.chats[index].chat, drawn) {
            self.abort_projection_mutation(index, before, operation, error);
            return false;
        }
        if !self.finish_projection_mutation(index, before, operation) {
            return false;
        }
        self.frames.invalidate();
        self.restart_caret();
        true
    }

    pub(super) fn queue_hosted_candidate(
        &mut self,
        index: usize,
        action: CandidateAction,
        request: CandidateRequest,
    ) {
        let manager = matches!(
            action,
            CandidateAction::Approve
                | CandidateAction::MergeDocumentation
                | CandidateAction::MergeUnreviewed
                | CandidateAction::UseAsMergeRepair
        )
        .then(|| self.merge_manager.socket_path.clone())
        .flatten();
        let repair_operation = (action == CandidateAction::UseAsMergeRepair)
            .then(|| self.merge_repair_operation_of(index))
            .flatten();
        match self.request_private_chat_host(
            index,
            ChatHostWireCommand::Candidate {
                action,
                merge_manager_socket: manager,
                request,
                repair_operation,
            },
        ) {
            Ok(()) => {}
            Err(error) => {
                let report = format!("Could not queue {}: {error:#}", action.label());
                if action == CandidateAction::UseAsMergeRepair {
                    self.notice = Some(Notice::raw(report));
                } else {
                    self.report_chat_failure(index, report);
                }
            }
        }
        self.frames.invalidate();
    }

    pub(super) fn try_active_candidate(&mut self) {
        if let Some(index) = self.active_chat {
            self.queue_hosted_candidate(index, CandidateAction::Try, CandidateRequest::Ordinary);
        }
    }

    pub(super) fn approve_active_candidate(&mut self) {
        if let Some(index) = self.active_chat {
            self.queue_hosted_candidate(
                index,
                CandidateAction::Approve,
                CandidateRequest::Ordinary,
            );
        }
    }

    pub(super) fn merge_documentation_candidate(&mut self) {
        if let Some(index) = self.active_chat {
            self.queue_hosted_candidate(
                index,
                CandidateAction::MergeDocumentation,
                CandidateRequest::Ordinary,
            );
        }
    }

    /// Hand the exact broker-gated commit from a manager-created repair chat
    /// back to the stopped operation.
    pub(super) fn use_active_merge_repair(&mut self) {
        if let Some(index) = self.active_chat {
            self.queue_hosted_candidate(
                index,
                CandidateAction::UseAsMergeRepair,
                CandidateRequest::Ordinary,
            );
        }
    }

    /// Queue a broker-gated commit without preview (applied on next full restart): stable-boundary
    /// changes offer this directly, while previewable chats require held-Shift override and
    /// separate host authorization.
    pub(super) fn merge_unreviewed_candidate(&mut self) {
        if let Some(index) = self.active_chat {
            let request = if self.active_entry().and_then(ChatEntry::candidate_action)
                == Some(CandidateAction::MergeUnreviewed)
            {
                CandidateRequest::Ordinary
            } else {
                CandidateRequest::UnreviewedMerge
            };
            self.queue_hosted_candidate(index, CandidateAction::MergeUnreviewed, request);
        }
    }

    /// The person's press on Merge submitted work: approve the accepted work
    /// the open Keep Going chat submitted while its agent went on working.
    pub(super) fn merge_active_kept_submission(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        let Some(kept) = self.chats[index].shared.kept_submission.clone() else {
            return;
        };
        let Some(manager) = self.merge_manager.socket_path.clone() else {
            self.report_chat_failure(
                index,
                "Could not merge the submitted work: the Merge Manager cannot be reached yet."
                    .to_owned(),
            );
            return;
        };
        match self.request_private_chat_host(
            index,
            ChatHostWireCommand::KeepGoingMerge {
                step: seeddesk_mutator_backend::keep_going::KeepGoingMergeStep::ApproveKept {
                    proposal_id: kept.proposal_id,
                },
                merge_manager_socket: Some(manager),
            },
        ) {
            Ok(()) => self.chats[index].shared.kept_submission_press_in_flight = true,
            Err(error) => self.report_chat_failure(
                index,
                format!("Could not merge the submitted work: {error:#}"),
            ),
        }
        self.frames.invalidate();
    }

    /// Auto-merge each eligible chat identically to a manual Merge press; each commit is requested
    /// once unless the host is busy (waits quietly for a fresh offer), while other refusals surface
    /// normally.
    pub(super) fn dispatch_due_auto_merges(&mut self) {
        self.follow_auto_merge_holds();
        if self.merge_manager.socket_path.is_none() {
            // Nothing could take the merge yet, so nothing is spent on it:
            // the same commit is asked for once the manager is reachable.
            return;
        }
        for index in self.chats.retry_candidate_indices() {
            let Some((action, request)) =
                self.chats[index].auto_merge_press(self.merge_manager_model.snapshot.as_deref())
            else {
                continue;
            };
            if let Some(reason) = self.chats[index]
                .shared
                .root_code_changes
                .automatic_merge_refusal(self.settings.root_code_stops_automatic_merges)
            {
                self.leave_flake_automatic(index, reason);
                continue;
            }
            let entry = &mut self.chats[index];
            let revision = entry.shared.workspace_head_oid.clone();
            let mut app_heads = entry.shared.workspace_app_heads.clone();
            app_heads.sort();
            let _ = diagnostic_line(format!(
                "mutator_auto_merge_requested chat={} revision={revision} action={action:?}\n",
                entry.identity(),
            ));
            entry.shared.auto_merge_requested = Some(AutoMergeRequest {
                revision,
                app_heads,
                accepted: false,
            });
            self.queue_hosted_candidate(index, action, request);
        }
    }

    /// Take back the open chat's still-queued proposal. The manager is the
    /// authority; a running host is only told afterwards so its local
    /// approved claim does not keep hiding Merge.
    pub(super) fn cancel_active_queued_merge(&mut self) {
        self.queue_manager_action(ClickTarget::Candidate(CandidateAction::CancelMerge));
    }

    /// Admit one private host mutation without performing any socket I/O on
    /// the Wayland turn. Ambiguous outcomes remain in the per-action ledger
    /// and reuse their UUID when the same action is retried.
    pub(crate) fn request_private_chat_host(
        &mut self,
        index: usize,
        command: ChatHostWireCommand,
    ) -> Result<()> {
        self.request_private_chat_host_with_origin(index, command, false)
    }

    pub(super) fn request_private_chat_host_with_origin(
        &mut self,
        index: usize,
        command: ChatHostWireCommand,
        editor_origin: bool,
    ) -> Result<()> {
        let token = matches!(command, ChatHostWireCommand::WindowControl { .. })
            .then(|| self.begin_window_control_decision(index));
        let host = {
            let shared = &self.chats[index].shared;
            shared
                .host
                .as_ref()
                .context("chat has no private host descriptor")?
                .clone()
        };
        self.request_chat_host_operation_with_context(
            index,
            host,
            command,
            None,
            editor_origin,
            token,
        )
    }

    pub(super) fn request_private_chat_host_with_id(
        &mut self,
        index: usize,
        command: ChatHostWireCommand,
        request_id: &str,
    ) -> Result<()> {
        let host = {
            let shared = &self.chats[index].shared;
            shared
                .host
                .as_ref()
                .context("chat has no private host descriptor")?
                .clone()
        };
        self.request_chat_host_operation_with_id(index, host, command, Some(request_id))
    }

    pub(super) fn request_chat_host_operation_with_id(
        &mut self,
        index: usize,
        host: GuardianHostedChatDescriptor,
        command: ChatHostWireCommand,
        requested_id: Option<&str>,
    ) -> Result<()> {
        self.request_chat_host_operation_with_origin(index, host, command, requested_id, false)
    }

    pub(super) fn request_private_chat_host_with_window_token(
        &mut self,
        index: usize,
        command: ChatHostWireCommand,
        token: Option<u64>,
    ) -> Result<()> {
        let host = self.chats[index]
            .shared
            .host
            .as_ref()
            .context("chat has no private host descriptor")?
            .clone();
        self.request_chat_host_operation_with_context(index, host, command, None, false, token)
    }

    fn request_chat_host_operation_with_origin(
        &mut self,
        index: usize,
        host: GuardianHostedChatDescriptor,
        command: ChatHostWireCommand,
        requested_id: Option<&str>,
        editor_origin: bool,
    ) -> Result<()> {
        self.request_chat_host_operation_with_context(
            index,
            host,
            command,
            requested_id,
            editor_origin,
            None,
        )
    }

    fn request_chat_host_operation_with_context(
        &mut self,
        index: usize,
        host: GuardianHostedChatDescriptor,
        command: ChatHostWireCommand,
        requested_id: Option<&str>,
        editor_origin: bool,
        token: Option<u64>,
    ) -> Result<()> {
        let window_control_token = if matches!(command, ChatHostWireCommand::WindowControl { .. }) {
            Some(token.unwrap_or_else(|| self.begin_window_control_decision(index)))
        } else {
            None
        };
        let personal_takeover = (self.chat_may_carry_hunt_claims(index)
            && matches!(
                command,
                ChatHostWireCommand::QuestionReply { .. }
                    | ChatHostWireCommand::Dispatch { .. }
                    | ChatHostWireCommand::Submit { .. }
            ))
        .then(|| self.chats[index].identity().to_owned());
        let may_claim = editor_origin
            && matches!(command, ChatHostWireCommand::Dispatch { .. })
            && !self.chats[index]
                .shared
                .pending_host_operations
                .contains_key(&FrontendHostOperationKind::Dispatch);
        let request = {
            let shared = &mut self.chats[index].shared;
            let request_id = match frontend_host_operation_kind(&command) {
                Some(_) => match requested_id {
                    Some(requested_id) => reserve_frontend_host_operation_with_id(
                        &mut shared.pending_host_operations,
                        &command,
                        Some(requested_id),
                    )?,
                    None => reserve_frontend_host_operation(
                        &mut shared.pending_host_operations,
                        &command,
                    )?,
                },
                // Unledgered: a fresh identity every time, so two reports in a
                // row are two reports rather than one admission conflict.
                None => uuid::Uuid::new_v4().hyphenated().to_string(),
            };
            FrontendHostOperationRequest {
                personal_takeover,
                window_control_token,
                submission_stop_fence: None,
                identity: shared.identity.clone(),
                host,
                request_id,
                command,
                admitted_at: seeddesk_core::clock::measurement(),
            }
        };
        let claim = may_claim
            .then(|| uuid::Uuid::parse_str(&request.request_id).expect("frontend operation UUID"));
        if let Err(error) = self.workers.host_operation_sender.try_send(request) {
            let error = match error {
                // A person's decision the queue has no room for is what they
                // meant all the same, and the worker never saw it: it waits
                // to be offered again as a busy chat's refusal would.
                TrySendError::Full(request) => match hold_unsent_decision(
                    &mut self.chats[index].shared.busy_decisions,
                    &request.command,
                    seeddesk_core::clock::behaviour(),
                ) {
                    BusyDecisionStep::RetryAt(_) => {
                        if let Some(retry) = self.chats[index]
                            .shared
                            .busy_decisions
                            .iter_mut()
                            .find(|retry| retry.command == request.command)
                        {
                            retry.window_control_token = request.window_control_token;
                        }
                        let _ = diagnostic_line(format!(
                            "mutator_person_decision_held chat={} action={} reason=queue_full\n",
                            request.identity,
                            decision_diagnostic_name(&request.command)
                        ));
                        return Ok(());
                    }
                    BusyDecisionStep::Settled | BusyDecisionStep::GaveUp => {
                        TrySendError::Full(request)
                    }
                },
                error => error,
            };
            let (request, detail) = match error {
                TrySendError::Full(request) => {
                    (request, "the bounded host-operation queue is full")
                }
                TrySendError::Disconnected(request) => {
                    (request, "the host-operation worker stopped")
                }
            };
            let response = Err(anyhow::anyhow!(detail));
            let shared = &mut self.chats[index].shared;
            settle_frontend_host_operation(
                &mut shared.pending_host_operations,
                &request.command,
                &request.request_id,
                &response,
            );
            if matches!(
                request.command,
                ChatHostWireCommand::DiagnosticDecision { .. }
            ) {
                // The bounded worker never received this request, so no
                // transport ambiguity exists and a fresh press may safely
                // send the decision again.
                shared
                    .pending_host_operations
                    .remove(&FrontendHostOperationKind::DiagnosticDecision);
            }
            schedule_frontend_handover_retry(
                &mut shared.pending_host_operations,
                &request.command,
                &request.request_id,
                &response,
                seeddesk_core::clock::behaviour(),
            );
            schedule_frontend_held_retry(
                &mut shared.pending_host_operations,
                &request.command,
                &request.request_id,
                &response,
                seeddesk_core::clock::behaviour(),
            );
            bail!("{detail}");
        }
        if let Some(claim) = claim {
            self.chats[index].chat.dispatch_draft_claim = Some(claim);
        }
        Ok(())
    }

    pub(super) fn stop_active_agent(&mut self) {
        if self.multi_selection_shown() {
            for index in self.selected_chat_indices() {
                if self.chats[index].agent_is_running() {
                    self.stop_chat_agent(index);
                }
            }
            return;
        }
        if let Some(index) = self.active_chat {
            self.stop_chat_agent(index);
        }
    }

    /// Stop chat `index`'s agent, and with it every process that agent
    /// launched. The durable history and worktree remain available after the
    /// isolated host confirms the stop on a later UI turn.
    fn stop_chat_agent(&mut self, index: usize) {
        // Cancel only the submission preceding this press. Anything written
        // after it waits for Stop to settle and belongs to the next turn.
        if let Some(waiting) = self.chats[index].shared.pending_submission.clone() {
            let returned = take_back_pending_submission(&mut self.chats[index], &waiting);
            if returned.restored_an_opening() {
                self.store_prepared_messages(index);
            }
            self.refresh_queued_projection(index);
        }
        let shared = &mut self.chats[index].shared;
        if shared.host_start_pending {
            shared.stop_after_start = true;
            self.frames.invalidate();
            return;
        }
        if shared.host.is_none() {
            self.frames.invalidate();
            return;
        }
        if let Err(error) = self.request_private_chat_host(index, ChatHostWireCommand::Stop) {
            self.report_chat_failure(
                index,
                format!(
                    "Stop could not be queued; no host I/O ran on the window thread: {error:#}"
                ),
            );
            self.frames.invalidate();
            return;
        }
        self.frames.invalidate();
    }

    pub(super) fn delete_queued_message(&mut self, block: usize) {
        let Some(index) = self.active_chat else {
            return;
        };
        let message = {
            let entry = &self.chats[index];
            let width = self.transcript_width();
            let height = self.question_transcript_height();
            let layout = layout_transcript(
                &self.font,
                &entry.chat,
                self.sidebar_width,
                width,
                height,
                self.transcript_top(),
                self.thinking_step.is_some(),
                chat_background_tasks_block(entry),
                self.field_rows(),
                self.scale,
            );
            let Some(laid) = layout
                .blocks
                .get(block)
                .filter(|laid| laid.standing == MessageStanding::Queued)
            else {
                return;
            };
            let _ = laid;
            let queued_index = block.saturating_sub(layout.recorded_blocks());
            entry.chat.queued_to_show().get(queued_index).cloned()
        };
        let Some(message) = message else {
            return;
        };
        if self.chats[index].shared.host.is_none() {
            self.report_chat_failure(
                index,
                "This chat is owned by another window; delete the queued message there.".to_owned(),
            );
            self.frames.invalidate();
            return;
        }
        let origin = message.origin().to_owned();
        {
            let shared = &mut self.chats[index].shared;
            shared
                .withdrawn_messages
                .insert(origin.clone(), message.clone());
            if !shared.withdrawn_origins.iter().any(|held| held == &origin) {
                shared.withdrawn_origins.push(origin.clone());
            }
            shared
                .accepted_submissions
                .retain(|(_, accepted)| accepted.origin() != origin);
            if shared
                .pending_submission
                .as_ref()
                .is_some_and(|pending| submitted_item_prefix(&pending.request_id) == origin)
            {
                shared.pending_submission = None;
                shared.pending_submission_in_flight = false;
            }
        }
        self.refresh_queued_projection(index);
        if let Err(error) = self.request_private_chat_host(
            index,
            ChatHostWireCommand::WithdrawQueued { item: message.item },
        ) {
            self.restore_withdrawn_queued_message(index, &origin);
            self.report_chat_failure(
                index,
                format!("The queued message could not be deleted: {error:#}"),
            );
        }
        self.frames.invalidate();
    }

    pub(super) fn open_active_worktree(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        let Some(entry) = self.chats.get(index) else {
            return;
        };
        let path = entry.worktree_path().to_path_buf();
        if path.as_os_str().is_empty() {
            return;
        }
        self.enqueue_directory_open(directory_open::DirectoryOrigin::Worktree {
            chat: entry.identity().to_owned(),
            path,
        });
    }

    /// Offer Watch VM only once the guest is up (booting/waiting states are shown by the adjacent
    /// VM control, avoiding an empty viewer).
    pub(super) fn vm_screen_control_is_offered(&self) -> bool {
        vm_screen_control_is_offered_for(
            self.vm_control_is_offered(),
            self.active_entry()
                .and_then(|entry| entry.shared.vm.as_ref())
                .map_or("off", |vm| vm.phase.as_str()),
        )
    }

    /// Spawn an independent Wayland client/process for the guest screen using the attached host's
    /// capability, keeping its lifecycle decoupled from the Mutator window.
    pub(super) fn open_vm_screen_window(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        let request = self.chats.get(index).and_then(|entry| {
            Some(VmScreenWindowRequest {
                chat: entry.identity().to_owned(),
                title: entry.chat.title(),
                host: entry.shared.host.clone()?,
            })
        });
        let Some(request) = request else {
            self.report_chat_failure(
                index,
                "Could not open the VM viewer because this chat's host is not available."
                    .to_owned(),
            );
            return;
        };
        self.close_chat_menu();
        let chat = request.chat.clone();
        self.open_auxiliary_window(
            move |token| spawn_vm_screen_window(&request, token),
            move |this, result| match result {
                Ok(()) => {
                    let _ =
                        diagnostic_line(format!("mutator_vm_screen_window_opened chat={chat}\n"));
                }
                Err(error) => {
                    this.report_failure_for_chat(
                        &chat,
                        format!("Could not open the VM viewer: {error:#}"),
                    );
                    let _ = diagnostic_line(format!(
                        "mutator_vm_screen_window_open_failed chat={chat} error={error:#}\n"
                    ));
                }
            },
        );
    }

    pub(super) fn active_picture_viewer(&self) -> Option<&PictureViewer> {
        let viewer = self.picture_viewer.as_ref()?;
        (!self.content_panel_open()
            && self.picker.is_none()
            && self.template_dialog.is_none()
            && !self.modal_consent_open()
            && self.active_entry()?.identity() == viewer.chat)
            .then_some(viewer)
    }

    pub(crate) fn picture_viewer_open(&self) -> bool {
        self.active_picture_viewer().is_some() || self.workers.filesystem.pending("picture-viewer")
    }

    /// Close the picture menu alongside the viewer, as both share the same conversation-scoped
    /// overlay lifecycle.
    pub(super) fn close_picture_viewer(&mut self) {
        self.close_picture_menu();
        self.picture_viewer_epoch = self.picture_viewer_epoch.wrapping_add(1);
        if self.picture_viewer.take().is_some() {
            self.frames.invalidate();
            let _ = diagnostic_line("mutator_picture_closed\n".to_owned());
        }
    }

    pub(super) fn poll_vm_screen(&mut self) {
        loop {
            match self.workers.vm_screen_receiver.try_recv() {
                Ok(result) => self.adopt_vm_screen(result),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if let Some(window) = self.vm_screen_window.as_mut() {
                        window.panel.in_flight = None;
                        window.panel.failure =
                            Some("This window can no longer read a VM's screen.".to_owned());
                    }
                    break;
                }
            }
        }
        let now = seeddesk_core::clock::behaviour();
        if let Some(window) = self.vm_screen_window.as_mut() {
            let status = window.panel.derived_status(now);
            if window.panel.status != status {
                window.panel.status = status;
                self.frames.invalidate();
            }
        }
        self.request_vm_screen_frame(now);
    }

    pub(super) fn request_vm_screen_frame(&mut self, now: Instant) {
        let Some(window) = self.vm_screen_window.as_ref() else {
            return;
        };
        if window.panel.in_flight.is_some() || now < window.panel.next_request {
            return;
        }
        let chat = window.panel.chat.clone();
        let host = window.host.clone();
        let serial = self.workers.next_vm_screen_serial;
        self.workers.next_vm_screen_serial =
            self.workers.next_vm_screen_serial.wrapping_add(1).max(1);
        match self.workers.vm_screen_sender.try_send(VmScreenRequest {
            serial,
            chat,
            host,
            appearance: WindowAppearance::of_this_thread(),
        }) {
            Ok(()) => {
                if let Some(window) = self.vm_screen_window.as_mut() {
                    window.panel.in_flight = Some(serial);
                }
            }
            // The worker is still finishing the last one it was given. Ask
            // again on the next turn rather than reporting a failure that has
            // not happened.
            Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => {
                if let Some(window) = self.vm_screen_window.as_mut() {
                    window.panel.failure =
                        Some("This window can no longer read a VM's screen.".to_owned());
                }
            }
        }
    }

    pub(super) fn adopt_vm_screen(&mut self, result: VmScreenResult) {
        let Some(window) = self.vm_screen_window.as_mut() else {
            return;
        };
        let panel = &mut window.panel;
        if panel.chat != result.chat || panel.in_flight != Some(result.serial) {
            return;
        }
        panel.in_flight = None;
        panel.next_request = seeddesk_core::clock::behaviour() + VM_SCREEN_REFRESH_INTERVAL;
        match result.picture {
            Ok(picture) => {
                panel.picture = Some((picture, seeddesk_core::clock::behaviour()));
                panel.failure = None;
            }
            // The last picture stays: a guest busy with the agent's work is
            // still worth looking at as it last was, and the line under it
            // says what the newest attempt came back with.
            Err(error) => {
                panel.failure = Some(bounded_chat_control_text(&format!("{error:#}"), 512));
            }
        }
        self.frames.invalidate();
    }

    /// Return the changed-files panel only while its owning chat is active (bound by chat identity
    /// rather than sidebar index so switching chats hides it).
    pub(super) fn active_changed_files(&self) -> Option<&ChangedFilesPanel> {
        let panel = self.changed_files.as_ref()?;
        (!self.content_panel_open()
            && self.picker.is_none()
            && self.template_dialog.is_none()
            && !self.modal_consent_open()
            && self.active_entry()?.identity() == panel.chat)
            .then_some(panel)
    }

    pub(crate) fn changed_files_open(&self) -> bool {
        self.active_changed_files().is_some()
    }

    /// Diff the chat's worktree against its proposal target (falling back to creation base OID if
    /// missing) via the bounded read-only Git worker to keep Wayland input and rendering live.
    pub(super) fn open_changed_files(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        // The chat-row menu holds every press while it stands, so a card
        // raised under it could never be reached or put away.
        self.close_chat_menu();
        self.close_picture_viewer();
        let Some(entry) = self.chats.get(index) else {
            return;
        };
        let chat = entry.identity().to_owned();
        // Chats without agent input may be official updates read from canonical even with no
        // worktree.
        if !entry.shared.worktree_open
            && entry.shared.app_worktrees.is_empty()
            && entry.chat.has_agent_input()
        {
            self.changed_files = Some(ChangedFilesPanel::no_worktree(chat));
            self.frames.invalidate();
            return;
        }
        let worktree = entry
            .shared
            .worktree_open
            .then(|| entry.worktree().to_path_buf());
        let app_worktrees = entry.shared.app_worktrees.clone();
        let recorded_base = entry.shared.base_oid.clone();
        let base_branch = entry.shared.base_branch.clone();
        if let Some(pending) = self.workers.changed_files_operation_pending.as_mut() {
            if pending.chat == chat {
                if let PendingChangedFilesOperationKind::List { visible } = &mut pending.kind {
                    *visible = true;
                    self.workers
                        .changed_files_authors
                        .want(&chat, pending.serial);
                    self.changed_files = Some(ChangedFilesPanel::loading(chat));
                    self.frames.invalidate();
                }
            }
            return;
        }
        let serial = self.workers.next_changed_files_operation_serial;
        self.workers.next_changed_files_operation_serial = self
            .workers
            .next_changed_files_operation_serial
            .wrapping_add(1)
            .max(1);
        let request = ChangedFilesOperationRequest {
            serial,
            chat: chat.clone(),
            operation: ChangedFilesOperation::List {
                worktree,
                recorded_base,
                base_branch,
                app_worktrees,
                chat_store: Some(self.chat_store.clone()),
                canonical_root: self.project_root.clone(),
            },
            requested_at: super::operation_performance::BackgroundQueue::start(),
        };
        self.workers.changed_files_authors.want(&chat, serial);
        match self
            .workers
            .changed_files_operation_sender
            .try_send(request)
        {
            Ok(()) => {
                self.workers.changed_files_operation_pending = Some(PendingChangedFilesOperation {
                    serial,
                    chat: chat.clone(),
                    kind: PendingChangedFilesOperationKind::List { visible: true },
                });
                self.changed_files = Some(ChangedFilesPanel::loading(chat));
                self.frames.invalidate();
                let _ = diagnostic_line("mutator_changed_files_requested\n".to_owned());
            }
            Err(TrySendError::Full(_)) => {
                self.workers.changed_files_authors.clear();
                self.report_chat_failure(
                    index,
                    "Could not list changed files: the changed-files worker is busy".to_owned(),
                );
                self.frames.invalidate();
            }
            Err(TrySendError::Disconnected(_)) => {
                self.workers.changed_files_authors.clear();
                self.report_chat_failure(
                    index,
                    "Could not list changed files: the changed-files worker stopped".to_owned(),
                );
                self.frames.invalidate();
            }
        }
    }

    /// Where the changed-file card stands, with rows as tall as the card
    /// it is showing needs: a coordinator's card names under each file who
    /// wrote it.
    pub(super) fn changed_files_card_layout(&self) -> crate::ChangedFilesLayout {
        let layout = changed_files_layout(self.sidebar_width, self.width, self.height);
        match self.changed_files.as_ref() {
            Some(panel) => layout.for_panel(panel),
            None => layout,
        }
    }

    pub(super) fn close_changed_files(&mut self) {
        self.workers.changed_files_authors.clear();
        let mut closed = self.changed_files.take().is_some();
        if let Some(PendingChangedFilesOperation {
            kind: PendingChangedFilesOperationKind::List { visible },
            ..
        }) = self.workers.changed_files_operation_pending.as_mut()
        {
            closed |= *visible;
            *visible = false;
        }
        if closed {
            self.frames.invalidate();
            let _ = diagnostic_line("mutator_changed_files_closed\n".to_owned());
        }
    }

    pub(super) fn poll_changed_files_operations(&mut self) {
        let result = match self.workers.changed_files_operation_receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                self.poll_changed_files_authors();
                return;
            }
            Err(TryRecvError::Disconnected) => {
                let Some(pending) = self.workers.changed_files_operation_pending.take() else {
                    return;
                };
                if matches!(
                    pending.kind,
                    PendingChangedFilesOperationKind::List { visible: true }
                ) {
                    self.changed_files = None;
                }
                if let Some(index) = self.chats.index_of(&pending.chat) {
                    self.report_chat_failure(
                        index,
                        "The changed-files worker stopped before answering.".to_owned(),
                    );
                }
                self.frames.invalidate();
                return;
            }
        };
        super::operation_performance::merge(&result.observations);
        // Who wrote what on a coordinator's card follows its list as a second
        // answer to the same request, after the worker moved on.
        let result = match result.outcome {
            Ok(ChangedFilesOperationOutput::Authors(authors)) => {
                self.adopt_changed_files_authors(result.serial, &result.chat, authors);
                return;
            }
            outcome => ChangedFilesOperationResult { outcome, ..result },
        };
        let Some(pending) = self.workers.changed_files_operation_pending.take() else {
            let _ = diagnostic_line(format!(
                "mutator_changed_files_result_unexpected serial={}\n",
                result.serial
            ));
            return;
        };
        if pending.serial != result.serial || pending.chat != result.chat {
            let _ = diagnostic_line(format!(
                "mutator_changed_files_result_mismatched expected={} received={}\n",
                pending.serial, result.serial
            ));
            self.changed_files = None;
            self.frames.invalidate();
            return;
        }
        let report_failure = |this: &mut Self, message: String| {
            if let Some(index) = this
                .chats
                .iter()
                .position(|entry| entry.identity() == pending.chat)
            {
                this.report_chat_failure(index, message);
                this.frames.invalidate();
            }
        };
        match (pending.kind, result.outcome) {
            (
                PendingChangedFilesOperationKind::List { visible },
                Ok(ChangedFilesOperationOutput::List(panel)),
            ) => {
                let still_active = self
                    .active_entry()
                    .is_some_and(|entry| entry.identity() == pending.chat);
                if visible && still_active {
                    let _ = diagnostic_line(format!(
                        "mutator_changed_files_opened files={} commits={}\n",
                        panel.files.len(),
                        panel.commits
                    ));
                    self.changed_files = Some(*panel);
                    self.frames.invalidate();
                }
            }
            (
                PendingChangedFilesOperationKind::Diff,
                Ok(ChangedFilesOperationOutput::Diff { request, status }),
            ) => {
                let chat = pending.chat.clone();
                self.open_auxiliary_window_for(
                    Some("notepad"),
                    move |token| spawn_diff_review(request, token),
                    move |this, result| match result {
                        Ok(()) => {
                            let _ = diagnostic_line(format!(
                                "mutator_diff_review_opened status={}\n",
                                status.label()
                            ));
                        }
                        Err(error) => this.report_failure_for_chat(
                            &chat,
                            format!("Could not open that diff: {error:#}"),
                        ),
                    },
                );
            }
            (kind, Err(error)) => {
                let list_visible = matches!(
                    kind,
                    PendingChangedFilesOperationKind::List { visible: true }
                );
                if list_visible {
                    self.changed_files = None;
                    self.frames.invalidate();
                }
                let _ = diagnostic_line(format!(
                    "mutator_changed_files_operation_failed error={error:#}\n"
                ));
                if list_visible || kind == PendingChangedFilesOperationKind::Diff {
                    report_failure(
                        self,
                        if matches!(kind, PendingChangedFilesOperationKind::List { .. }) {
                            format!("Could not list changed files: {error:#}")
                        } else {
                            format!("Could not open that diff: {error:#}")
                        },
                    );
                }
            }
            (kind, Ok(_)) => {
                let _ = diagnostic_line(format!(
                    "mutator_changed_files_result_wrong_kind pending={kind:?}\n"
                ));
                if matches!(
                    kind,
                    PendingChangedFilesOperationKind::List { visible: true }
                ) {
                    self.changed_files = None;
                    self.frames.invalidate();
                }
            }
        }
        self.poll_changed_files_authors();
    }

    fn poll_changed_files_authors(&mut self) {
        if let Some(result) = self.workers.changed_files_authors.take_result() {
            super::operation_performance::merge(&result.observations);
            if let Ok(ChangedFilesOperationOutput::Authors(authors)) = result.outcome {
                self.adopt_changed_files_authors(result.serial, &result.chat, authors);
            }
        }
    }

    /// Fill in who wrote each file on the open card, when it is the card the
    /// request `serial` listed and is still waiting for that. A card closed
    /// or opened again meanwhile waits for its own request's answer.
    pub(super) fn adopt_changed_files_authors(
        &mut self,
        serial: u64,
        chat: &str,
        authors: ChangedFilesAuthors,
    ) {
        let Some(panel) = self.changed_files.as_mut() else {
            return;
        };
        if panel.chat != chat
            || panel.authors != Some(ChangedFilesAuthors::Reading { request: serial })
        {
            return;
        }
        if matches!(self.pointer_drag, Some(DragTarget::ChangedFilesText(_))) {
            panel.pending_authors = Some(authors);
            return;
        }
        panel.authors = Some(authors);
        // Retain selection: LineSelection clamps bytes on read, keeping selections on original file
        // rows.
        self.frames.invalidate();
    }

    pub(super) fn adopt_pending_changed_files_authors(&mut self) {
        let Some(panel) = self.changed_files.as_mut() else {
            return;
        };
        if let Some(authors) = panel.pending_authors.take() {
            panel.authors = Some(authors);
            self.frames.invalidate();
        }
    }

    /// Open one listed file's diff in a window of its own, exactly as a
    /// transcript source link opens one file's text.
    pub(super) fn open_changed_file(&mut self, position: usize) {
        let Some(index) = self.active_chat else {
            return;
        };
        let Some(panel) = self.active_changed_files() else {
            return;
        };
        if panel.loading || self.workers.changed_files_operation_pending.is_some() {
            return;
        }
        let Some(file) = panel.files.get(position).cloned() else {
            return;
        };
        let chat = panel.chat.clone();
        // A file in an asset repository is read from that repository's
        // worktree, against what the chat's work there is counted from.
        let (worktree, floor) = match &file.repository {
            Some(repository) => {
                let Some(listed) = panel
                    .repositories
                    .iter()
                    .find(|listed| listed.name == *repository)
                else {
                    return;
                };
                (listed.worktree.clone(), listed.floor.clone())
            }
            None => (
                panel
                    .source
                    .clone()
                    .unwrap_or_else(|| self.chats[index].worktree().to_path_buf()),
                panel.floor.clone(),
            ),
        };
        let serial = self.workers.next_changed_files_operation_serial;
        self.workers.next_changed_files_operation_serial = self
            .workers
            .next_changed_files_operation_serial
            .wrapping_add(1)
            .max(1);
        let request = ChangedFilesOperationRequest {
            serial,
            chat: chat.clone(),
            operation: ChangedFilesOperation::Diff {
                worktree,
                floor,
                file,
                canonical_root: self.project_root.clone(),
            },
            requested_at: super::operation_performance::BackgroundQueue::start(),
        };
        match self
            .workers
            .changed_files_operation_sender
            .try_send(request)
        {
            Ok(()) => {
                self.workers.changed_files_operation_pending = Some(PendingChangedFilesOperation {
                    serial,
                    chat,
                    kind: PendingChangedFilesOperationKind::Diff,
                });
                let _ = diagnostic_line("mutator_diff_review_requested\n".to_owned());
            }
            Err(TrySendError::Full(_)) => {
                self.report_chat_failure(
                    index,
                    "Could not open that diff: the changed-files worker is busy".to_owned(),
                );
                self.frames.invalidate();
            }
            Err(TrySendError::Disconnected(_)) => {
                self.report_chat_failure(
                    index,
                    "Could not open that diff: the changed-files worker stopped".to_owned(),
                );
                self.frames.invalidate();
            }
        }
    }

    pub(super) fn open_highlighted_changed_file(&mut self) {
        let Some(panel) = self.active_changed_files() else {
            return;
        };
        let highlighted = panel.highlighted;
        if highlighted < panel.files.len() {
            self.open_changed_file(highlighted);
        }
    }

    /// Start a text selection sweep on press; `file` is recorded for release so dragging to select
    /// does not prematurely open the row.
    pub(super) fn begin_changed_files_selection(
        &mut self,
        position: (f64, f64),
        file: Option<usize>,
    ) {
        // Pass `reaching = true` to clamp presses below the last row to the nearest line, allowing
        // upward sweeps from empty card space.
        let at = self.changed_files_position(position, true);
        let Some(panel) = self.changed_files.as_mut() else {
            return;
        };
        // Reaching for a row with the pointer is also where the keyboard now
        // stands, so Enter opens what was last pressed and Ctrl+C with nothing
        // swept answers for it.
        if let Some(file) = file.filter(|file| *file < panel.files.len()) {
            panel.highlighted = file;
        }
        panel.selection = at.map(LineSelection::begin);
        self.pointer_drag = Some(DragTarget::ChangedFilesText(file));
        self.frames.invalidate();
    }

    pub(super) fn drag_changed_files_selection(&mut self, position: (f64, f64)) {
        let Some(at) = self.changed_files_position(position, true) else {
            return;
        };
        let Some(panel) = self.changed_files.as_mut() else {
            return;
        };
        if let Some(selection) = panel.selection.as_mut() {
            if selection.drag_to(at) {
                self.frames.invalidate();
            }
        }
    }

    pub(super) fn changed_files_position(
        &self,
        position: (f64, f64),
        reaching: bool,
    ) -> Option<TextPosition> {
        let panel = self.active_changed_files()?;
        changed_files_position_at(
            &self.font,
            self.changed_files_card_layout(),
            panel,
            position,
            reaching,
        )
    }

    pub(super) fn select_all_changed_files(&mut self) {
        let Some(panel) = self.active_changed_files() else {
            return;
        };
        let Some(last) = panel.text_lines().checked_sub(1) else {
            return;
        };
        let end = changed_files_line_text(panel, last).map_or(0, |text| text.len());
        let Some(panel) = self.changed_files.as_mut() else {
            return;
        };
        let mut selection = LineSelection::begin(TextPosition { line: 0, byte: 0 });
        selection.drag_to(TextPosition {
            line: last,
            byte: end,
        });
        panel.selection = Some(selection);
        self.frames.invalidate();
    }

    /// Copy selected text using full untruncated paths, or copy the highlighted row's full path
    /// when nothing is selected.
    pub(super) fn copy_changed_files_selection(&mut self) {
        let Some(panel) = self.active_changed_files() else {
            return;
        };
        let text = match try_selected_changed_files_text(panel, usize::MAX) {
            Ok(text) => text,
            Err(error) => {
                self.notice = Some(Notice::navigation_detail(
                    "notice.could_not_copy_the_changed_file_card_182204",
                    format!("{error:#}"),
                ));
                self.frames.invalidate();
                return;
            }
        };
        let text = if text.is_empty() {
            match panel.files.get(panel.highlighted) {
                Some(file) => file.label(),
                None => return,
            }
        } else {
            text
        };
        let _ = diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
        self.set_clipboard(text);
    }

    pub(super) fn move_changed_files_highlight(&mut self, rows: i32) {
        let visible = self.changed_files_card_layout().visible_rows();
        let Some(panel) = self.changed_files.as_mut() else {
            return;
        };
        if panel.files.is_empty() {
            return;
        }
        let last = panel.files.len() - 1;
        let before = (panel.highlighted, panel.scroll);
        panel.highlighted = if rows.is_negative() {
            panel
                .highlighted
                .saturating_sub(rows.unsigned_abs() as usize)
        } else {
            panel.highlighted.saturating_add(rows as usize).min(last)
        };
        panel.reveal_highlighted(visible);
        if (panel.highlighted, panel.scroll) != before {
            self.frames.invalidate();
        }
    }

    pub(crate) fn scroll_changed_files(&mut self, rows: i32) {
        let visible = self.changed_files_card_layout().visible_rows();
        let Some(panel) = self.changed_files.as_mut() else {
            return;
        };
        let maximum = panel.files.len().saturating_sub(visible);
        let next = if rows.is_negative() {
            panel.scroll.saturating_sub(rows.unsigned_abs() as usize)
        } else {
            panel.scroll.saturating_add(rows as usize).min(maximum)
        };
        if next != panel.scroll {
            panel.scroll = next;
            self.frames.invalidate();
        }
    }

    pub(crate) fn clamp_changed_files_scroll(&mut self) {
        let visible = self.changed_files_card_layout().visible_rows();
        if let Some(panel) = self.changed_files.as_mut() {
            panel.scroll = panel.scroll.min(panel.files.len().saturating_sub(visible));
        }
    }
}

/// The ordinary no-thumbnail representation shared by staging and recovery.
pub(crate) fn draft_attachment_path_text(path: &Path) -> Result<String> {
    let mut text = String::new();
    // Display replaces each invalid OS byte with at most three UTF-8 bytes.
    let capacity = path
        .as_os_str()
        .len()
        .checked_mul(3)
        .context("attachment path text is too large")?;
    text.try_reserve_exact(capacity)
        .context("reserve attachment path text")?;
    std::fmt::write(&mut text, format_args!("{}", path.display()))?;
    Ok(text)
}

/// One staged attachment about to be written into a draft: the chat's own,
/// or an answer a question card is writing.
struct StagedDraftItem<'a> {
    chat_identity: &'a str,
    prepared: &'a PreparedAttachment,
    path: &'a Path,
    dropped_file: bool,
    video: bool,
}

impl StagedDraftItem<'_> {
    fn write(&self, chat: &mut Chat, drawn: Option<DrawnPicture>) -> Result<()> {
        let path = self.path;
        // Scaling already used the pasted bytes; here we only assign a mark, falling back to the
        // raw file path if the draft runs out of picture marks or the image could not be decoded.
        let drawn = match next_picture_mark(&chat.pictures).zip(drawn) {
            Some((mark, drawn)) => {
                let mut picture_path = PathBuf::new();
                picture_path.try_reserve(path.as_os_str().len())?;
                picture_path.push(path);
                Some(DraftPicture {
                    mark,
                    widget: None,
                    chat: None,
                    wishlist: None,
                    path: picture_path,
                    video: self.video,
                    width: drawn.width,
                    height: drawn.height,
                    image: drawn.image,
                })
            }
            None => None,
        };
        // Diagnostic logs whether a thumbnail was drawn and its layout size, which exposes no user
        // image content beyond the attachment path already logged.
        let chat_identity = self.chat_identity;
        let _ = diagnostic_line(if self.dropped_file {
            format!(
                "mutator_file_attachment chat={chat_identity} bytes={} path={}\n",
                self.prepared.reference().bytes,
                path.display()
            )
        } else {
            format!(
                "mutator_clipboard_attachment chat={chat_identity} bytes={} path={} drawn={}\n",
                self.prepared.reference().bytes,
                path.display(),
                match &drawn {
                    Some(picture) => format!("{}x{}", picture.width, picture.height),
                    None => "no".to_owned(),
                }
            )
        });
        let named = match &drawn {
            Some(picture) => picture.mark.to_string(),
            None => draft_attachment_path_text(path)?,
        };
        let named = try_attachment_message_text(&chat.input, &named)?;
        if drawn.is_some() {
            chat.pictures.try_reserve(1)?;
        }
        let inserted = chat
            .input_history
            .try_paste(&mut chat.input, &named)
            .context("reserve attachment draft insertion")?;
        anyhow::ensure!(inserted, "draft has no room for the attachment name");
        if let Some(picture) = drawn {
            chat.pictures.push(picture);
        }
        Ok(())
    }
}

pub(super) fn durable_editor_projection(
    chat: &Chat,
    identity: Option<&str>,
    stages: &[AttachmentStageReference],
) -> Result<crate::DurableEditorDraft> {
    let mut text = String::new();
    text.try_reserve_exact(chat.input.text().len())?;
    text.push_str(chat.input.text());
    let anchor = chat
        .input
        .selection()
        .map_or(chat.input.caret(), |selection| {
            if selection.start == chat.input.caret() {
                selection.end
            } else {
                selection.start
            }
        });
    let mut pictures = Vec::new();
    pictures.try_reserve_exact(chat.pictures.len())?;
    for picture in chat
        .pictures
        .iter()
        .filter(|picture| text.contains(picture.mark))
    {
        let (leaf, widget, linked_chat, wishlist) = if let Some(widget) = &picture.widget {
            (None, Some(widget.clone()), None, None)
        } else if let Some(linked_chat) = &picture.chat {
            (None, None, Some(linked_chat.clone()), None)
        } else if let Some(entry) = &picture.wishlist {
            (None, None, None, Some(entry.clone()))
        } else {
            let leaf = picture
                .path
                .file_name()
                .and_then(OsStr::to_str)
                .context("draft attachment has no UTF-8 leaf")?
                .to_owned();
            validate_attachment_leaf(&leaf)?;
            (Some(leaf), None, None, None)
        };
        let attachment_chat = if leaf.is_some() && identity.is_none() {
            Some(
                picture
                    .path
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(OsStr::to_str)
                    .filter(|owner| crate::is_chat_identity(owner))
                    .context("shared picture has no owning chat")?
                    .to_owned(),
            )
        } else {
            None
        };
        pictures.push(DurableDraftPicture {
            mark: picture.mark,
            attachment_chat,
            leaf,
            stage: None,
            widget,
            chat: linked_chat,
            wishlist,
        });
    }
    let mut retained_stages = Vec::new();
    for reference in stages {
        if identity.is_some_and(|owner| owner != reference.chat_identity) {
            continue;
        }
        let rich = pictures.iter().any(|picture| {
            picture.leaf.as_deref() == Some(reference.leaf.as_str())
                && picture.attachment_chat.as_deref().or(identity)
                    == Some(reference.chat_identity.as_str())
        });
        // Paths are complete and immutable in the text, including files for
        // which there was no thumbnail. Their stages fence publication too.
        let plain = text.contains(&reference.leaf);
        if rich || plain {
            retained_stages.try_reserve(1)?;
            retained_stages.push(reference.clone());
        }
    }
    Ok(crate::DurableEditorDraft {
        text,
        caret: chat.input.caret(),
        anchor,
        pictures,
        stages: retained_stages,
    })
}

/// Only fields affecting dispatch decisions belong here; omit volatile fields like status text or
/// revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SubmissionDispatchInputs {
    index: usize,
    request_id: String,
    host_pid: Option<u32>,
    owner_active: bool,
    liveness: std::mem::Discriminant<SharedLiveness>,
    fenced: bool,
    in_flight: bool,
    checkpointed: bool,
    retry_due: bool,
    stopping: bool,
    startup_refused: bool,
    after_latest_stop: bool,
    child_start_permitted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DraftSurfaceFingerprint {
    key: String,
    revision: u64,
    caret: usize,
    anchor: usize,
    pictures: usize,
    pending: Option<String>,
    provisional: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DraftQuestionFingerprint {
    key: String,
    page: usize,
    choices: Vec<Option<usize>>,
    submitted: bool,
    inactive: bool,
    state: crate::questions::QuestionState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FrontendDraftFingerprint {
    personal_openings: Vec<String>,
    active: Option<String>,
    surfaces: Vec<DraftSurfaceFingerprint>,
    questions: Vec<DraftQuestionFingerprint>,
    stages: Vec<AttachmentStageReference>,
}

impl Mutator {
    pub(super) fn frontend_draft_fingerprint(&self) -> FrontendDraftFingerprint {
        let surface =
            |key: String, chat: &Chat, pending: Option<String>, provisional: Option<u64>| {
                let anchor = chat
                    .input
                    .selection()
                    .map_or(chat.input.caret(), |selection| {
                        if selection.start == chat.input.caret() {
                            selection.end
                        } else {
                            selection.start
                        }
                    });
                DraftSurfaceFingerprint {
                    key,
                    revision: chat.draft_revision.get(),
                    caret: chat.input.caret(),
                    anchor,
                    pictures: chat.pictures.len(),
                    pending,
                    provisional,
                }
            };
        let mut surfaces: Vec<_> = self
            .chats
            .draft_entries()
            .map(|entry| {
                surface(
                    entry.identity().to_owned(),
                    &entry.chat,
                    entry
                        .shared
                        .pending_submission
                        .as_ref()
                        .map(|submit| submit.request_id.clone()),
                    entry
                        .shared
                        .liveness
                        .is_provisional()
                        .then(|| entry.provisional_chat_number().unwrap_or(0)),
                )
            })
            .collect();
        surfaces.push(surface("broadcast".to_owned(), &self.broadcast, None, None));
        let mut questions = Vec::new();
        for panel in &self.question_panels {
            for (page, answer) in panel.answers.iter().enumerate() {
                surfaces.push(surface(
                    format!("{}:{page}", panel.recovery_key()),
                    &answer.draft,
                    None,
                    None,
                ));
            }
            questions.push(DraftQuestionFingerprint {
                key: panel.recovery_key(),
                page: panel.page,
                choices: panel.answers.iter().map(|answer| answer.choice).collect(),
                submitted: panel.submitted,
                inactive: panel.inactive_recovery,
                state: panel.card.state.clone(),
            });
        }
        FrontendDraftFingerprint {
            personal_openings: self
                .chats
                .draft_entries()
                .filter(|entry| {
                    self.has_personal_opening(entry.identity())
                        && (!entry.conversation_has_begun()
                            || entry
                                .shared
                                .pending_submission
                                .as_ref()
                                .is_some_and(|pending| pending.opening.is_some()))
                })
                .map(|entry| entry.identity().to_owned())
                .collect(),
            active: self.active_entry().map(|entry| entry.identity().to_owned()),
            surfaces,
            questions,
            stages: self
                .staged_attachments
                .iter()
                .map(|(prepared, _)| prepared.reference().clone())
                .chain(self.deferred_attachment_stages.iter().cloned())
                .collect(),
        }
    }

    pub(super) fn frontend_drafts_close_fenced(&mut self) -> bool {
        if !self.draft_ownership_ready
            && (!self.broadcast.input.text().is_empty()
                || !self.broadcast.pictures.is_empty()
                || self.chats.draft_entries().any(|entry| {
                    !entry.chat.input.text().is_empty()
                        || !entry.chat.pictures.is_empty()
                        || entry.shared.pending_submission.is_some()
                        || (self.has_personal_opening(entry.identity())
                            && !entry.conversation_has_begun())
                })
                || self
                    .question_panels
                    .iter()
                    .any(QuestionPanel::has_recovery_content))
        {
            return false;
        }
        if self.draft_recovery_unreadable {
            let new_work = self.chats.draft_entries().any(|entry| {
                !entry.chat.input.text().is_empty()
                    || !entry.chat.pictures.is_empty()
                    || entry.shared.pending_submission.is_some()
            }) || !self.broadcast.input.text().is_empty()
                || !self.broadcast.pictures.is_empty()
                || self
                    .question_panels
                    .iter()
                    .any(QuestionPanel::has_recovery_content);
            if new_work {
                self.workers.filesystem.close_requested = false;
                self.notice = Some(Notice::navigation_text(
                    "notice.the_saved_mutator_drafts_are_unreadable_and_have_c4f4a7",
                ));
                return false;
            }
            // An empty new window can leave the unsupported record intact.
            // It still fences the directory; it never rewrites that record.
            self.draft_projection_fingerprint = Some(self.frontend_draft_fingerprint());
        }
        if self.draft_checkpoint_pending
            || !self.pending_attachment_chats.is_empty()
            || !self.staged_attachments.is_empty()
            || !self.deferred_attachment_stages.is_empty()
            || !self.abandoned_attachments.is_empty()
        {
            return false;
        }
        if self.draft_projection_fingerprint.as_ref() != Some(&self.frontend_draft_fingerprint()) {
            return false;
        }
        if !self.draft_directory_fenced {
            match self.workers.draft_operation_sender.try_send(
                FrontendDraftOperation::FenceRecovery {
                    revision: self.draft_checkpoint.revision,
                },
            ) {
                Ok(()) => self.draft_checkpoint_pending = true,
                Err(mpsc::TrySendError::Full(_)) => {}
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    self.workers.filesystem.close_requested = false;
                    self.notice = Some(Notice::navigation_text(
                        "notice.mutator_s_draft_saver_stopped_the_unsent_text_st_2cd770",
                    ));
                }
            }
            return false;
        }
        true
    }
}

/// True only while active provider work, an in-flight turn or host command, or a live
/// build/gate/Flake Gate/soak/VM run can mutate chat storage; idle and parked chats without
/// active work rest after their measurement settles and resume on next activity or notice.
pub(super) fn chat_storage_may_change(entry: &ChatEntry) -> bool {
    let shared = &entry.shared;
    let live_provider_activity = entry.has_live_provider_state()
        && (!entry.chat.status.releases_the_worktree()
            || entry.chat.background_tasks > 0
            || entry.chat.live_subordinate_agents > 0
            || entry.turn_outcome_is_settling()
            || (!shared.provider_parked
                && matches!(entry.chat.status, ChatStatus::Ready)
                && !shared.host_queued.is_empty()));
    let turn_or_command_starting = entry.turn_is_on_its_way()
        || shared
            .pending_host_operations
            .iter()
            .any(|(kind, operation)| {
                operation.in_flight && *kind != FrontendHostOperationKind::Stop
            });
    let live_build_or_gate =
        entry.live_build_progress().is_some() || entry.live_flake_gate_run().is_some();
    let live_vm = shared.host.is_some()
        && matches!(shared.liveness, SharedLiveness::Live { .. })
        && shared.vm.as_ref().is_some_and(|vm| {
            matches!(
                vm.phase.as_str(),
                "booting" | "ready" | "degraded" | "pausing" | "stopping"
            )
        });
    live_provider_activity || turn_or_command_starting || live_build_or_gate || live_vm
}
