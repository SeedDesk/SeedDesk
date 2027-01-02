use super::*;

impl Mutator {
    pub(super) fn chat_settings_is_offered(&self) -> bool {
        // A Quarantine chat is never made a coordinator, and none of the
        // card's choices apply to its sealed review.
        (self.changes_control_is_offered() || self.selection_controls_offered())
            && !self
                .shown_chat_indices()
                .into_iter()
                .any(|index| self.chats[index].is_quarantined())
    }

    pub(super) fn chat_settings_control_area(&self) -> Area {
        crate::header_settings_area(
            self.sidebar_width,
            self.width,
            self.active_candidate_control_is_visible(),
            self.header_stop_is_offered(),
            self.changes_control_is_offered(),
            self.vm_control_is_offered(),
            self.vm_screen_control_is_offered(),
        )
    }

    /// The identities of the chats the Settings control acts on now: the open
    /// chat, or every selected chat while several are shown, sorted so that a
    /// list moving under the card does not change which chats it stands for.
    pub(super) fn settings_chat_identities(&self) -> Vec<String> {
        let mut chats: Vec<String> = self
            .shown_chat_indices()
            .into_iter()
            .map(|index| self.chats[index].identity().to_owned())
            .collect();
        chats.sort_unstable();
        chats
    }

    fn settings_menu_indices(&self, menu: &crate::ChatSettingsMenu) -> Vec<usize> {
        menu.chats
            .iter()
            .filter_map(|identity| {
                self.chats
                    .iter()
                    .position(|entry| entry.identity() == identity)
            })
            .collect()
    }

    /// Anchored dynamically to the header control (which moves as Stop and Try appear/disappear)
    /// and stays open only while the header still targets the same chats. Coordinator model toggles
    /// must match `PickerGrid::offering` for enabled providers and nothing else.
    pub(super) fn active_chat_settings_menu(&self) -> Option<crate::ChatSettingsMenu> {
        if matches!(self.window_question, Some(WindowQuestion::LetWrite(_))) {
            return None;
        }
        let chats = self.chat_settings_menu.as_ref()?;
        if !self.chat_settings_is_offered() || chats.is_empty() {
            return None;
        }
        if self.settings_chat_identities() != *chats {
            return None;
        }
        let entries: Vec<&ChatEntry> = chats
            .iter()
            .filter_map(|identity| self.chats.iter().find(|entry| entry.identity() == identity))
            .collect();
        let mut shown = crate::ChatSettingsShown::of(&entries);
        if let [entry] = entries.as_slice() {
            shown.pi_model = self.chat_pi_model_shown(entry);
        }
        let control = self.question_screen_area(self.chat_settings_control_area());
        Some(crate::ChatSettingsMenu {
            chats: chats.clone(),
            scroll: self.chat_settings_scroll,
            pi_model_list: self
                .chat_settings_pi_model_list
                .filter(|_| shown.pi_model.is_some()),
            at: (control.x, control.y + control.height),
            subagent_choices: entries
                .iter()
                .any(|entry| crate::subagent_limit_applies(entry.chat.agent)),
            models: shown.models_offered().then(|| self.picker_grid()),
            pressed: self
                .coordinator_press
                .as_ref()
                .filter(|press| press.chats.iter().any(|chat| chats.contains(chat)))
                .map(|press| press.decision.clone()),
            shown,
        })
    }

    pub(super) fn open_chat_settings_menu(&mut self) {
        if !self.chat_settings_is_offered() {
            return;
        }
        self.close_account_menu();
        self.close_chat_menu();
        self.close_picture_menu();
        self.close_handover_menu();
        self.close_usage_menu();
        let chats = self.settings_chat_identities();
        if !chats.is_empty() {
            self.adopt_security_offer();
        }
        self.chat_settings_menu = (!chats.is_empty()).then_some(chats);
        self.chat_settings_scroll = 0;
        self.chat_settings_pi_model_list = None;
        self.read_opened_card_pi_model();
        self.frames.invalidate();
    }

    pub(super) fn scroll_chat_settings(&mut self, pixels: i32) {
        let Some(menu) = self.active_chat_settings_menu() else {
            return;
        };
        let layout = crate::chat_settings_menu_layout(&menu, self.width, self.height);
        self.chat_settings_scroll = (layout.scrollbar.offset as i32)
            .saturating_add(pixels)
            .clamp(
                0,
                (layout.scrollbar.total - layout.scrollbar.visible).max(0) as i32,
            );
        self.frames.invalidate();
    }

    pub(super) fn close_chat_settings_menu(&mut self) {
        self.chat_settings_pi_model_list = None;
        if self.chat_settings_menu.take().is_some() {
            self.frames.invalidate();
        }
    }

    fn is_coordinator(&self, index: usize) -> bool {
        self.chats[index]
            .chat
            .coordinator
            .as_ref()
            .is_some_and(|setting| setting.enabled)
    }

    /// Turns coordinator mode off immediately when all targeted chats are coordinators; otherwise
    /// asks each non-coordinator chat's own host to enable it.
    pub(super) fn press_coordinator_switch(&mut self) {
        let Some(menu) = self.active_chat_settings_menu() else {
            return;
        };
        let chats = self.settings_menu_indices(&menu);
        if menu.shown.switched_on() {
            for index in chats {
                if self.is_coordinator(index) {
                    self.save_coordinator_setting(index, crate::CoordinatorChange::SwitchOff);
                }
            }
        } else {
            let off: Vec<usize> = chats
                .into_iter()
                .filter(|&index| !self.is_coordinator(index))
                .collect();
            self.widen_coordinators(&menu, &off, CoordinatorDecisionWire::SwitchOn);
        }
    }

    /// Disallows `choice` immediately if every targeted coordinator allows it; otherwise asks each
    /// coordinator's own host to allow it.
    pub(super) fn press_coordinator_model(&mut self, choice: PickerChoice) {
        let Some(menu) = self.active_chat_settings_menu() else {
            return;
        };
        if !menu
            .models
            .as_ref()
            .is_some_and(|models| models.choices().any(|offered| offered == choice))
        {
            return;
        }
        let key = choice.key().to_owned();
        let coordinators: Vec<usize> = self
            .settings_menu_indices(&menu)
            .into_iter()
            .filter(|&index| self.is_coordinator(index))
            .collect();
        let allows = |window: &Self, index: usize| {
            window.chats[index]
                .chat
                .coordinator
                .as_ref()
                .is_some_and(|setting| setting.allows(&key))
        };
        if menu.shown.allows(&key) {
            for index in coordinators {
                if allows(self, index) {
                    self.save_coordinator_setting(
                        index,
                        crate::CoordinatorChange::Disallow { key: key.clone() },
                    );
                }
            }
        } else {
            let missing: Vec<usize> = coordinators
                .into_iter()
                .filter(|&index| !allows(self, index))
                .collect();
            self.widen_coordinators(&menu, &missing, CoordinatorDecisionWire::Allow { key });
        }
    }

    pub(super) fn press_inherit_subagent_limits(&mut self) {
        let Some(menu) = self.active_chat_settings_menu() else {
            return;
        };
        let enabled = !menu.shown.inherits_subagent_limits();
        for index in self.settings_menu_indices(&menu) {
            if self.is_coordinator(index) {
                self.save_coordinator_setting(
                    index,
                    crate::CoordinatorChange::InheritSubagentLimits { enabled },
                );
            }
        }
    }

    /// Turns Keep Going off immediately for all targeted chats while preserving each chat's stored
    /// goal; otherwise opens the goal card pre-filled with their last goal.
    pub(super) fn press_keep_going_switch(&mut self) {
        let Some(menu) = self.active_chat_settings_menu() else {
            return;
        };
        if !menu.shown.keeps_going() {
            let goal = menu.shown.keep_going_goal.clone().unwrap_or_default();
            self.open_keep_going_dialog(menu.chats, &goal, false);
            return;
        }
        for index in self.settings_menu_indices(&menu) {
            if self.chats[index].chat.keep_going.enabled {
                let queued = self
                    .write_keep_going(index, crate::KeepGoingChange::SwitchOff, None)
                    .map(|()| true);
                self.disk_error(queued);
            }
        }
    }

    /// Opens the goal card pre-filled with the shared goal (offered only while every targeted chat
    /// has Keep Going enabled).
    pub(super) fn press_change_keep_going_goal(&mut self) {
        let Some(menu) = self.active_chat_settings_menu() else {
            return;
        };
        if !menu.shown.keeps_going() {
            return;
        }
        let goal = menu.shown.keep_going_goal.clone().unwrap_or_default();
        self.open_keep_going_dialog(menu.chats, &goal, true);
    }

    /// Save a change that does not widen coordinator authority, under the
    /// chat's lifecycle claim. Every window adopts the saved setting.
    fn save_coordinator_setting(&mut self, index: usize, change: crate::CoordinatorChange) {
        debug_assert!(
            !change.widens(),
            "a window cannot widen coordinator authority"
        );
        let store = self.chat_store.clone();
        let identity = self.chats[index].identity().to_owned();
        let target = identity.clone();
        let queued = self.filesystem(
            format!("coordinator:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Saving coordinator setting…",
            ),
            move || store.change_coordinator_setting(&target, &change),
            move |window, result| {
                let Some(index) = window
                    .chats
                    .iter()
                    .position(|entry| entry.identity() == identity)
                else {
                    return;
                };
                match result {
                    Ok(setting) => {
                        window.chats[index].chat.coordinator = setting;
                        window.chats[index].chat.bump_sidecar_revision();
                        window.frames.invalidate();
                    }
                    Err(error) => window.report_chat_failure(
                        index,
                        format!("Could not save the coordinator setting: {error:#}"),
                    ),
                }
            },
        );
        self.disk_error(queued);
        self.frames.invalidate();
    }

    /// Forwards coordinator-widening actions to each chat's host without mutating local state; the
    /// window reads changes back once the host answers.
    fn widen_coordinators(
        &mut self,
        menu: &crate::ChatSettingsMenu,
        chats: &[usize],
        decision: CoordinatorDecisionWire,
    ) {
        if menu.pressed.is_some() {
            // The card already says the last press is being carried out; that
            // is the answer to a second one, not a failure.
            return;
        }
        if chats.is_empty() {
            return;
        }
        // The card marks the pressed control in this frame; the host round
        // trip takes longer than a person waits before deciding nothing
        // happened.
        self.notice = None;
        self.coordinator_press = Some(CoordinatorPress {
            chats: chats
                .iter()
                .map(|&index| self.chats[index].identity().to_owned())
                .collect(),
            decision: decision.clone(),
        });
        for &index in chats {
            self.deliver_coordinator_decision(
                index,
                ChatHostWireCommand::CoordinatorDecision {
                    decision: decision.clone(),
                },
            );
        }
        self.frames.invalidate();
    }

    /// Hand one coordinator decision the person pressed to chat `index`'s host,
    /// starting one for it without a provider when the chat has none, as a
    /// VM decision is.
    pub(super) fn deliver_coordinator_decision(
        &mut self,
        index: usize,
        command: ChatHostWireCommand,
    ) {
        let shared = &self.chats[index].shared;
        if shared.host_start_pending
            || chat_operation_route(shared.host.is_some(), shared.owner_active, &shared.liveness)
                == ChatOperationRoute::ResumeLocally
        {
            if let Err(error) =
                self.start_chat_host(index, FrontendHostStartPurpose::CoordinatorDecision)
            {
                self.forget_coordinator_press(index);
                self.report_chat_failure(
                    index,
                    unstarted_chat_press_notice(PressedControl::Coordinator, &error),
                );
                return;
            }
            self.chats[index].shared.coordinator_decision_awaiting_host = Some(command);
            self.notice = None;
            return;
        }
        if let Err(error) = self.request_private_chat_host(index, command) {
            self.forget_coordinator_press(index);
            self.report_chat_failure(
                index,
                format!("The coordinator press could not reach the chat host: {error:#}"),
            );
        }
    }

    /// Stop the card marking a press on chat `index` as on its way. A press
    /// taken for several chats stands until the last of them has answered.
    pub(super) fn forget_coordinator_press(&mut self, index: usize) {
        let identity = self.chats[index].identity();
        let Some(press) = self.coordinator_press.as_mut() else {
            return;
        };
        let before = press.chats.len();
        press.chats.retain(|chat| chat != identity);
        if press.chats.len() == before {
            return;
        }
        if press.chats.is_empty() {
            self.coordinator_press = None;
        }
        self.frames.invalidate();
    }

    /// Take in the chat's answer to a coordinator decision: the setting it
    /// wrote is read back at once, rather than waiting for the store's
    /// notice to come round, and a refusal is said where the person pressed.
    pub(super) fn settle_coordinator_decision(&mut self, result: &FrontendHostOperationResult) {
        let Some(index) = self
            .chats
            .iter()
            .position(|entry| entry.identity() == result.identity)
        else {
            return;
        };
        if result.connect_unreachable {
            // Guard against a predecessor host's late failure marking its replacement dormant.
            let shared = &mut self.chats[index].shared;
            if shared.host.as_ref() == Some(&result.host) {
                shared.liveness = SharedLiveness::Dormant;
            }
            self.deliver_coordinator_decision(index, result.command.clone());
            return;
        }
        self.forget_coordinator_press(index);
        match &result.response {
            Ok(response) if response.ok => {
                let store = self.chat_store.clone();
                let identity = result.identity.clone();
                let target = identity.clone();
                let queued = self.filesystem(
                    format!("coordinator-read:{identity}"),
                    crate::frontend::filesystem::ProgressLabel::navigation(
                        "progress.Reading coordinator setting…",
                    ),
                    move || store.read_coordinator_setting(&target),
                    move |window, read| {
                        let Some(index) = window
                            .chats
                            .iter()
                            .position(|entry| entry.identity() == identity)
                        else {
                            return;
                        };
                        if let Ok(setting) = read {
                            window.chats[index].chat.coordinator = setting;
                            window.chats[index].chat.bump_sidecar_revision();
                            window.frames.invalidate();
                        }
                    },
                );
                self.disk_error(queued);
            }
            refused => {
                let detail = match refused {
                    Ok(response) => response
                        .error
                        .clone()
                        .unwrap_or_else(|| "the chat gave no reason".to_owned()),
                    Err(error) => format!("{error:#}"),
                };
                let _ = diagnostic_line(format!(
                    "mutator_chat_host_operation_unapplied chat={} action=\"coordinator decision\" detail={}\n",
                    result.identity,
                    serde_json::to_string(&detail).unwrap_or_default()
                ));
                // The band is where every trusted control's refusal is said.
                self.notice = Some(Notice::navigation_detail(
                    "notice.coordinator_mode_was_not_changed_909ea4",
                    detail.to_string(),
                ));
            }
        }
        self.frames.invalidate();
    }

    pub(super) fn press_add_chat_path(&mut self) {
        let Some(menu) = self.active_chat_settings_menu() else {
            return;
        };
        self.open_path_dialog(menu.chats);
    }

    /// Validates the entered path and grants read access to each targeted chat while preserving
    /// existing access levels; keeps the card open with an error until saved.
    pub(super) fn confirm_chat_path(&mut self) {
        let Some(dialog) = self.keep_going_dialog.as_mut() else {
            return;
        };
        let typed = dialog.editor.text().trim().to_owned();
        let session = dialog.paste_target.clone();
        let chats = dialog.chats.clone();
        dialog.error = None;
        dialog.saving += 1;
        let store = self.chat_store.clone();
        let settings = self.settings_store.clone();
        let queued = self.filesystem(
            format!("path-access-add:{session}"),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Saving file and folder access…",
            ),
            move || -> Result<Vec<(String, crate::ChatPathAccess)>> {
                let (path, kind) = crate::resolve_chat_path_grant(
                    &typed,
                    crate::PathAccess::Read,
                    &settings.canonical_root,
                    &settings.common_git_directory,
                )?;
                let mut written = Vec::with_capacity(chats.len());
                for chat in &chats {
                    if store
                        .read_path_access(chat)
                        .is_ok_and(|listed| listed.grant(&path).is_some())
                    {
                        continue;
                    }
                    let grant = crate::PathGrant {
                        path: path.clone(),
                        kind,
                        access: crate::PathAccess::Read,
                        granted_by: crate::PathGrantSetter::Person,
                    };
                    written.push((
                        chat.clone(),
                        store.change_path_access(chat, &crate::PathAccessChange::Add(grant))?,
                    ));
                }
                Ok(written)
            },
            move |window, result| {
                let failure = match result {
                    Ok(written) => {
                        for (chat, listed) in written {
                            window.adopt_path_access(&chat, listed);
                        }
                        None
                    }
                    Err(error) => Some(format!("{error:#}")),
                };
                let _ = diagnostic_line(format!(
                    "mutator_chat_path_added ok={}\n",
                    failure.is_none()
                ));
                window.finish_keep_going_dialog_write(&session, failure);
            },
        );
        if let Err(error) = &queued {
            if let Some(dialog) = self.keep_going_dialog.as_mut() {
                dialog.saving = dialog.saving.saturating_sub(1);
                dialog.error = Some(crate::ui::view::panels_localization::notice(
                    dialog.purpose.words().save_failed,
                    &[],
                    Some(format!("{error:#}")),
                ));
            }
        }
        self.frames.invalidate();
    }

    /// The press on a listed entry's access control: read only becomes read
    /// and write, which is checked first and may raise a write question, and
    /// read and write becomes read only directly.
    pub(super) fn press_chat_path_access(&mut self, index: usize) {
        let Some(menu) = self.active_chat_settings_menu() else {
            return;
        };
        let (Some(grant), [chat]) = (menu.shown.path_grants().get(index), menu.chats.as_slice())
        else {
            return;
        };
        let path = grant.path.clone();
        let settings = self.settings_store.clone();
        if grant.access == crate::PathAccess::ReadWrite {
            self.change_chat_path_access(
                chat.clone(),
                crate::PathAccessChange::SetAccess {
                    path: path.clone(),
                    access: crate::PathAccess::Read,
                },
                move || {
                    crate::refuse_chat_path_grant(
                        &path,
                        crate::PathAccess::Read,
                        &settings.canonical_root,
                        &settings.common_git_directory,
                    )
                },
            );
            return;
        }
        enum WritePressOutcome {
            Changed(crate::ChatPathAccess),
            Ask(crate::PathWriteQuestion),
        }
        let identity = chat.clone();
        let target = identity.clone();
        let store = self.chat_store.clone();
        let executables = self.executables.clone();
        let path_for_question = path.clone();
        let queued = self.filesystem(
            format!("path-access:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Saving file and folder access…",
            ),
            move || -> Result<WritePressOutcome> {
                crate::refuse_chat_path_grant(
                    &path,
                    crate::PathAccess::ReadWrite,
                    &settings.canonical_root,
                    &settings.common_git_directory,
                )?;
                let agents = executables.selected(&settings)?;
                if let Some(question) = crate::chat_path_write_question(&path, &agents)? {
                    return Ok(WritePressOutcome::Ask(question));
                }
                let listed = store.change_path_access(
                    &target,
                    &crate::PathAccessChange::SetAccess {
                        path,
                        access: crate::PathAccess::ReadWrite,
                    },
                )?;
                Ok(WritePressOutcome::Changed(listed))
            },
            move |window, result| match result {
                Ok(WritePressOutcome::Changed(listed)) => {
                    window.adopt_path_access(&identity, listed);
                }
                Ok(WritePressOutcome::Ask(question)) => {
                    let still_on_chat = window.window_question.is_none()
                        && !window.modal_consent_open()
                        && window
                            .active_chat_settings_menu()
                            .is_some_and(|menu| menu.chats.as_slice() == [identity.as_str()]);
                    let Some(title) = still_on_chat
                        .then(|| {
                            window
                                .chats
                                .iter()
                                .find(|entry| entry.identity() == identity && !entry.chat.archived)
                                .map(|entry| entry.chat.title())
                        })
                        .flatten()
                    else {
                        return;
                    };
                    let _ = diagnostic_line(format!(
                        "mutator_path_write_question chat={identity} link={}\n",
                        question.link.is_some()
                    ));
                    window.window_question = Some(WindowQuestion::LetWrite(WriteConfirmation {
                        chat: identity,
                        title,
                        path: path_for_question,
                        link: question.link,
                        scroll: 0,
                    }));
                    window.frames.invalidate();
                }
                Err(error) => {
                    window.notice = Some(Notice::navigation_detail(
                        "notice.path_access_was_not_changed",
                        format!("{error:#}"),
                    ));
                    window.frames.invalidate();
                }
            },
        );
        self.disk_error(queued);
        self.frames.invalidate();
    }

    /// Allow writing to the path the standing write question named, without
    /// asking again.
    pub(super) fn allow_path_writing(&mut self) {
        if !matches!(self.window_question, Some(WindowQuestion::LetWrite(_))) {
            return;
        }
        let Some(WindowQuestion::LetWrite(confirmation)) = self.window_question.take() else {
            return;
        };
        self.frames.invalidate();
        let _ = diagnostic_line(format!(
            "mutator_path_write_answer chat={} allowed=true\n",
            confirmation.chat
        ));
        let path = confirmation.path;
        let settings = self.settings_store.clone();
        self.change_chat_path_access(
            confirmation.chat,
            crate::PathAccessChange::SetAccess {
                path: path.clone(),
                access: crate::PathAccess::ReadWrite,
            },
            move || {
                crate::refuse_chat_path_grant(
                    &path,
                    crate::PathAccess::ReadWrite,
                    &settings.canonical_root,
                    &settings.common_git_directory,
                )
            },
        );
    }

    pub(super) fn press_remove_chat_path(&mut self, index: usize) {
        let Some(menu) = self.active_chat_settings_menu() else {
            return;
        };
        let (Some(grant), [chat]) = (menu.shown.path_grants().get(index), menu.chats.as_slice())
        else {
            return;
        };
        self.change_chat_path_access(
            chat.clone(),
            crate::PathAccessChange::Remove {
                path: grant.path.clone(),
            },
            || Ok(()),
        );
    }

    /// Make `change` to chat `identity`'s entries off the window's thread,
    /// once `check` accepts it, and take the list it leaves into the chat.
    /// A refusal is said in the band.
    fn change_chat_path_access(
        &mut self,
        identity: String,
        change: crate::PathAccessChange,
        check: impl FnOnce() -> Result<()> + Send + 'static,
    ) {
        let store = self.chat_store.clone();
        let target = identity.clone();
        let queued = self.filesystem(
            format!("path-access:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Saving file and folder access…",
            ),
            move || {
                check()?;
                store.change_path_access(&target, &change)
            },
            move |window, result| match result {
                Ok(listed) => window.adopt_path_access(&identity, listed),
                Err(error) => {
                    window.notice = Some(Notice::navigation_detail(
                        "notice.path_access_was_not_changed",
                        format!("{error:#}"),
                    ));
                    window.frames.invalidate();
                }
            },
        );
        self.disk_error(queued);
        self.frames.invalidate();
    }

    fn adopt_path_access(&mut self, identity: &str, listed: crate::ChatPathAccess) {
        let Some(index) = self
            .chats
            .iter()
            .position(|entry| entry.identity() == identity)
        else {
            return;
        };
        self.chats[index].chat.path_access = listed;
        self.chats[index].chat.bump_sidecar_revision();
        self.frames.invalidate();
    }
}
