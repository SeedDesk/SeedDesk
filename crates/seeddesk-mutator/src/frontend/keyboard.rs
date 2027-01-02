use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EverydayShortcut {
    NewChat,
    Settings,
    NextWaitingChat,
}

impl EverydayShortcut {
    fn of(keysym: Keysym, modifiers: Modifiers) -> Option<Self> {
        if modifiers.shift || modifiers.logo {
            return None;
        }
        match (modifiers.ctrl, modifiers.alt, keysym) {
            (true, false, Keysym::n | Keysym::N) => Some(Self::NewChat),
            (true, false, Keysym::comma) => Some(Self::Settings),
            (false, true, Keysym::a | Keysym::A) => Some(Self::NextWaitingChat),
            _ => None,
        }
    }
}

/// The Menu key, and Shift+F10 for keyboards without one.
fn opens_chat_menu(keysym: Keysym, modifiers: Modifiers) -> bool {
    !modifiers.ctrl
        && !modifiers.alt
        && !modifiers.logo
        && (keysym == Keysym::Menu || (keysym == Keysym::F10 && modifiers.shift))
}

/// The page Tab, or Shift+Tab, leads to from `page`, round in the order the tabs stand.
fn settings_page_after(page: SettingsPage, backwards: bool) -> SettingsPage {
    const ORDER: [SettingsPage; 5] = [
        SettingsPage::General,
        SettingsPage::Storage,
        SettingsPage::Providers,
        SettingsPage::Backup,
        SettingsPage::Servers,
    ];
    let place = ORDER.iter().position(|at| *at == page).unwrap_or(0);
    let step = if backwards { ORDER.len() - 1 } else { 1 };
    ORDER[(place + step) % ORDER.len()]
}

impl Mutator {
    pub(super) fn repeat_place(&self) -> Option<RepeatPlace> {
        if self.keep_going_dialog.is_some() {
            return Some(RepeatPlace::KeepGoingGoal);
        }
        if self.template_dialog.is_some() {
            return Some(RepeatPlace::TemplateDialog);
        }
        if self.chat_search.is_some()
            && self.picker.is_none()
            && self.new_app.is_none()
            && self.rename.is_none()
        {
            return Some(RepeatPlace::ChatSearchQuery);
        }
        key_repeat_place(
            self.picker.is_some(),
            self.new_app.as_ref().map(|form| form.focus),
            self.find.is_some(),
        )
    }

    /// A new press replaces any active repeat, and pressing a non-repeating key stops the previous
    /// repeat rather than letting it continue underneath.
    pub(crate) fn hold_key(&mut self, event: &KeyEvent) {
        self.held_key = self
            .repeat_place()
            .filter(|_| key_repeats(event))
            .map(|place| HeldKey {
                event: event.clone(),
                place,
                pressed: seeddesk_core::clock::behaviour(),
                delivered: 0,
            });
    }

    /// Wayland sends one press per key; count from press time and drop repeats if focus leaves the
    /// original field.
    pub(super) fn repeat_held_key(&mut self) {
        // Enter held on a granting button fills on the same turns a held key
        // repeats on.
        self.settle_key_ring_hold();
        let _operation = self.operation_span(Operation::KeyRepeat);
        let Some(held_for) = self
            .held_key
            .as_ref()
            .map(|held| seeddesk_core::clock::behaviour_since(held.pressed))
        else {
            return;
        };
        self.repeat_held_key_for(held_for);
    }

    fn repeat_held_key_for(&mut self, held_for: Duration) {
        let (Some(schedule), Some(held)) = (self.repeat_schedule, self.held_key.as_ref()) else {
            return;
        };
        if self.repeat_place() != Some(held.place) {
            self.held_key = None;
            return;
        }
        let owed = repetitions_owed(schedule, held_for);
        if let Some(held) = self.held_key.as_mut() {
            // Repetitions are interactive convenience, not an event log. If
            // the process was suspended, discard ancient debt and deliver at
            // most one small burst this turn.
            held.delivered = coalesced_repeat_start(held.delivered, owed);
        }
        if self
            .held_key
            .as_ref()
            .is_some_and(|held| held.delivered < owed)
        {
            self.stall_monitor
                .note_window_trigger(crate::stall_client::FrameTrigger::Keyboard);
        }
        while let Some(held) = self.held_key.as_mut() {
            if held.delivered >= owed {
                break;
            }
            held.delivered += 1;
            let event = held.event.clone();
            self.handle_key(event);
        }
    }

    /// Deliver owed repeat burst from protocol timestamps before disarming in case the release
    /// arrived behind load.
    pub(crate) fn release_held_key(&mut self, event: &KeyEvent) {
        let held_for = self
            .held_key
            .as_ref()
            .and_then(|held| held.release_duration(event));
        if let Some(held_for) = held_for {
            self.repeat_held_key_for(held_for);
            self.held_key = None;
        }
    }

    pub(crate) fn handle_key(&mut self, event: KeyEvent) {
        let _appearance = self.card_appearance();
        let _operation = self.operation_span(Operation::Key);
        self.models_changed();
        self.readiness.drafts = true;
        if seeddesk_ui::appearance::settling() {
            return;
        }
        if !self.keyboard_focus {
            return;
        }
        // Ctrl+C copies text selected anywhere in the window, and any other
        // key puts that selection away first.
        if self.shown_text_key(&event) {
            return;
        }
        if event.keysym == Keysym::Escape && self.close_text_menu() {
            return;
        }
        let committed = self.drain_international_input();
        if !committed
            && self.composition.preedit.is_some()
            && matches!(event.keysym, Keysym::Return | Keysym::KP_Enter)
        {
            // An unconsumed Enter must never submit transient candidate text.
            return;
        }
        self.cancel_local_composition();
        if self.handle_pi_model_list_key(&event) {
            return;
        }
        if self.active_chat_settings_menu().is_some() {
            let step = match event.keysym {
                Keysym::Page_Down => Some(self.height as i32 / 2),
                Keysym::Page_Up => Some(-(self.height as i32 / 2)),
                Keysym::Home => Some(-i32::MAX),
                Keysym::End => Some(i32::MAX),
                _ => None,
            };
            if let Some(step) = step {
                self.scroll_chat_settings(step);
                return;
            }
        }
        if opens_chat_menu(event.keysym, self.modifiers) && self.vm_screen_window.is_none() {
            self.held_key = None;
            self.open_chat_menu_from_keyboard();
            return;
        }
        // The keyboard ring answers before anything else the window does with
        // a key, the cards included: it is how a card is answered from the
        // keyboard at all.
        if self.vm_screen_window.is_none() && self.handle_key_ring(&event) {
            return;
        }
        if event.keysym == Keysym::Escape && self.escape_header_panel() {
            self.held_key = None;
            return;
        }
        if matches!(event.keysym, Keysym::Left | Keysym::Right)
            && !self.modifiers.ctrl
            && !self.modifiers.alt
            && !self.modifiers.logo
            && self.move_international_caret(event.keysym == Keysym::Right, self.modifiers.shift)
        {
            return;
        }
        if self.vm_screen_window.is_some() {
            self.held_key = None;
            if event.keysym == Keysym::Escape {
                self.close_window();
            }
            return;
        }
        if self.everyday_shortcut(event.keysym) {
            return;
        }
        if self.active_pending_diagnostic().is_some() {
            self.held_key = None;
            match diagnostic_consent_key_target(event.keysym) {
                Some(ClickTarget::ReviewDiagnostic) => self.review_active_diagnostic(),
                Some(ClickTarget::DenyDiagnostic) => self.deny_active_diagnostic(),
                _ => {}
            }
            return;
        }
        if self.active_pending_soak().is_some() {
            self.held_key = None;
            if let Some(ClickTarget::DenySoak) = soak_consent_key_target(event.keysym) {
                self.deny_active_soak();
            }
            return;
        }
        // While pending_flake_sign_off stands, only cancellation is bound to keys so a reflexive
        // keypress cannot sign off a test without running it.
        if self.pending_flake_sign_off.is_some() {
            self.held_key = None;
            self.scroll_band_key(ScrollBand::FlakeSignOff, event.keysym);
            if let Some(ClickTarget::CancelFlakeSignOff) = flake_sign_off_key_target(event.keysym) {
                self.cancel_flake_sign_off();
            }
            return;
        }
        if self.active_pending_prepared_chat().is_some() {
            self.held_key = None;
            self.scroll_band_key(ScrollBand::PreparedChat, event.keysym);
            if let Some(ClickTarget::CancelPreparedChat) =
                prepared_chat_consent_key_target(event.keysym)
            {
                self.cancel_active_prepared_chat();
            }
            return;
        }
        // The archive question owns the keyboard while it stands, and offers
        // it only the answer that keeps the chat. Archiving is the answer
        // with a consequence, and a key pressed by reflex — into a field the
        // card took the caret from, or held down from before it appeared —
        // must not be able to give it.
        if self.window_question.is_some() {
            self.held_key = None;
            self.scroll_band_key(ScrollBand::WindowQuestion, event.keysym);
            if event.keysym == Keysym::Escape {
                self.decline_window_question();
            }
            return;
        }
        if self.review_pr.is_some() {
            self.handle_review_pr_key(event);
            return;
        }
        if self.keep_going_dialog.is_some() {
            self.handle_keep_going_key(event);
            return;
        }
        // Question panels preempt chat panels, except an active rename: question cards only open
        // via click, so an active rename was opened afterwards and keeps keys until saved.
        if self.rename.is_none() && self.active_question_panel().is_some() {
            self.handle_question_key(event);
            return;
        }
        if self.window_control_panel_is_open() {
            self.held_key = None;
            if event.keysym == Keysym::Escape {
                let pending = self
                    .active_entry()
                    .and_then(|entry| entry.shared.window_control.as_ref())
                    .is_some_and(|state| state.pending.is_some());
                self.press_takeover_action(if pending {
                    TakeoverAction::Dismiss
                } else {
                    TakeoverAction::Close
                });
            }
            return;
        }
        // Every key takes a pending restart back: reaching for the keyboard
        // at all is reaching for something else this window has to do.
        // Escape is then resolved here, once, instead of in each mode below.
        self.cancel_restart_confirmation();
        // Global chat search (Ctrl+Shift+F) yields to modal cards above and active text-entry forms
        // (picker, template_dialog, rename) so a stray chord does not discard typed input.
        if super::chat_search::is_chat_search_shortcut(event.keysym, self.modifiers)
            && self.picker.is_none()
            && self.template_dialog.is_none()
            && self.rename.is_none()
        {
            self.held_key = None;
            self.open_chat_search();
            return;
        }
        // Flake Gate panel intentionally omits Enter on rows (unlike normal lists): panel buttons
        // are reached only via the F6 ring, and sign-off requires held Enter on the card's button.
        if self.flake_gate_panel.is_some() {
            self.held_key = None;
            match event.keysym {
                Keysym::Escape => self.close_flake_gate(),
                Keysym::Up => self.move_flake_gate_highlight(-1),
                Keysym::Down => self.move_flake_gate_highlight(1),
                Keysym::Page_Up => self.scroll_flake_gate(-FLAKE_GATE_PAGE_ROWS),
                Keysym::Page_Down => self.scroll_flake_gate(FLAKE_GATE_PAGE_ROWS),
                _ => {}
            }
            return;
        }
        if self.plan_view_open() {
            self.held_key = None;
            self.handle_plan_view_key(event);
            return;
        }
        if event.keysym == Keysym::Escape {
            // A rename typed beside the panel is given up before the panel.
            if self.chat_search.is_some() && self.picker.is_none() && self.rename.is_none() {
                self.close_chat_search();
                return;
            }
            if self.flake_hunt.is_some() && self.picker.is_none() {
                self.close_flake_hunt();
                return;
            }
            if self.release_gate_open && self.picker.is_none() && self.rename.is_none() {
                self.close_release_gate();
                return;
            }
            if self.test_jobs.is_some() && self.picker.is_none() {
                self.close_test_jobs();
                return;
            }
            if self.wishlist.is_some() && self.picker.is_none() {
                if self
                    .wishlist
                    .as_ref()
                    .is_some_and(|panel| panel.menu.is_some())
                {
                    self.close_wishlist_menu();
                    return;
                }
                if let Some(panel) = self.wishlist.as_mut() {
                    if panel.comment_focused {
                        panel.comment_focused = false;
                        self.frames.invalidate();
                        return;
                    }
                }
                self.close_wishlist();
                self.frames.invalidate();
                return;
            }
            if self.template_dialog.is_some() {
                self.close_template_dialog();
                return;
            }
            if self.candidate_advisory_open {
                self.candidate_advisory_open = false;
                self.frames.invalidate();
                return;
            }
            self.escape();
            return;
        }
        if self.candidate_advisory_open {
            self.candidate_advisory_open = false;
            self.frames.invalidate();
        }
        // Context menus are pointer-opened, so any non-Escape key closes them without consuming the
        // event and falls through to normal key handling.
        self.close_chat_menu();
        self.close_picture_menu();
        self.close_handover_menu();
        self.close_usage_menu();
        self.close_account_menu();
        self.close_chat_settings_menu();
        // The full-picture card has no controls of its own. Escape above
        // closes it; every other key leaves both it and the transcript behind
        // it unchanged.
        if self.picture_viewer_open() {
            self.held_key = None;
            return;
        }
        if self.template_dialog.is_some() {
            self.handle_template_key(event);
            return;
        }
        if self.changed_files_open() {
            let page = i32::try_from(self.changed_files_card_layout().visible_rows())
                .unwrap_or(1)
                .max(1);
            let ctrl_shortcut = self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo;
            match event.keysym {
                Keysym::Up => self.move_changed_files_highlight(-1),
                Keysym::Down => self.move_changed_files_highlight(1),
                Keysym::Page_Up => self.move_changed_files_highlight(-page),
                Keysym::Page_Down => self.move_changed_files_highlight(page),
                Keysym::Home => self.move_changed_files_highlight(i32::MIN),
                Keysym::End => self.move_changed_files_highlight(i32::MAX),
                Keysym::Return | Keysym::KP_Enter | Keysym::space => {
                    self.open_highlighted_changed_file();
                }
                Keysym::a | Keysym::A if ctrl_shortcut => self.select_all_changed_files(),
                Keysym::c | Keysym::C if ctrl_shortcut => self.copy_changed_files_selection(),
                _ => {}
            }
            return;
        }
        if let Some(highlighted) = self.picker {
            if self.handle_picker_pi_field_key(&event) {
                return;
            }
            if self.new_app.is_some() {
                self.handle_new_app_key(event, highlighted);
                return;
            }
            let grid = self.picker_grid();
            match event.keysym {
                Keysym::Left => self.highlight_agent(grid.moved(highlighted, -1, 0)),
                Keysym::Right => self.highlight_agent(grid.moved(highlighted, 1, 0)),
                Keysym::Up => self.highlight_agent(grid.moved(highlighted, 0, -1)),
                Keysym::Down => self.highlight_agent(grid.moved(highlighted, 0, 1)),
                Keysym::Return | Keysym::KP_Enter | Keysym::space => self.choose_agent(highlighted),
                _ => {}
            }
            return;
        }
        if self.flake_hunt.is_some() {
            self.handle_flake_hunt_key(event);
            return;
        }
        if self.wishlist.is_some() {
            self.handle_wishlist_key(event);
            return;
        }
        if self.test_jobs.is_some() {
            self.handle_test_jobs_key(event);
            return;
        }
        if self.rename.is_some() {
            self.handle_rename_key(event);
            return;
        }
        if self.release_gate_open {
            self.held_key = None;
            self.handle_release_gate_key(event);
            return;
        }
        if self.chat_search.is_some() {
            self.handle_chat_search_key(event);
            return;
        }
        if self.settings_open {
            self.handle_settings_key(event);
            return;
        }
        if self.manager_open {
            if self.manager_detail.is_some() {
                let ctrl_shortcut =
                    self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo;
                match event.keysym {
                    Keysym::a | Keysym::A if ctrl_shortcut => self.select_all_manager_entry(),
                    Keysym::c | Keysym::C if ctrl_shortcut => self.copy_manager_selection(),
                    Keysym::Escape => {
                        self.close_manager_event();
                    }
                    Keysym::Up => self.scroll_manager_detail(-1),
                    Keysym::Down => self.scroll_manager_detail(1),
                    Keysym::Page_Up => {
                        let page = self.manager_detail_page();
                        self.scroll_manager_detail(-page);
                    }
                    Keysym::Page_Down => {
                        let page = self.manager_detail_page();
                        self.scroll_manager_detail(page);
                    }
                    Keysym::Home => self.scroll_manager_detail(i32::MIN),
                    Keysym::End => self.scroll_manager_detail(i32::MAX),
                    _ => {}
                }
                return;
            }
            match event.keysym {
                Keysym::Up => self.scroll_manager_page(-1),
                Keysym::Page_Up => self.scroll_manager_page(-8),
                Keysym::Down => self.scroll_manager_page(1),
                Keysym::Page_Down => self.scroll_manager_page(8),
                _ => {}
            }
            return;
        }
        if self.find.is_some() {
            self.handle_find_key(event);
            return;
        }
        if self.multi_selection_shown() {
            self.handle_broadcast_key(event);
            return;
        }
        let ctrl_shortcut = self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo;
        let alt_shortcut = self.modifiers.alt && !self.modifiers.ctrl && !self.modifiers.logo;
        let command = mutator_text_field_command(event.keysym, self.modifiers);
        match event.keysym {
            Keysym::F2 => self.begin_chat_rename(),
            Keysym::f | Keysym::F if ctrl_shortcut => self.open_find(),
            Keysym::Return | Keysym::KP_Enter if self.active_chat.is_none() => self.open_picker(),
            _ if matches!(
                command,
                Some(TextFieldCommand::Edit(edit)) if edit.changes_text()
            ) =>
            {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                if let Some(index) = self.active_chat {
                    let Some(before) = self.begin_projection_mutation(index, "Edit") else {
                        return;
                    };
                    let chat = &mut self.chats[index].chat;
                    if let Err(error) = chat.input_history.try_apply(&mut chat.input, edit) {
                        self.abort_projection_mutation(index, before, "Edit", error);
                        return;
                    }
                    if self.finish_projection_mutation(index, before, "Edit") {
                        self.restart_caret();
                    }
                }
            }
            Keysym::Return | Keysym::KP_Enter if self.modifiers.shift => {
                if let Some(index) = self.active_chat {
                    let Some(before) = self.begin_projection_mutation(index, "New line") else {
                        return;
                    };
                    let chat = &mut self.chats[index].chat;
                    if let Err(error) = chat.input_history.try_insert(&mut chat.input, '\n') {
                        self.abort_projection_mutation(index, before, "New line", error);
                        return;
                    }
                    if self.finish_projection_mutation(index, before, "New line") {
                        self.restart_caret();
                    }
                }
            }
            Keysym::Return | Keysym::KP_Enter => self.submit_input(),
            Keysym::Right | Keysym::Tab
                if arrows_walk_the_message_history(self.modifiers)
                    && self.take_prompt_suggestion() => {}
            Keysym::Up | Keysym::Down if alt_shortcut => {
                self.step_chat_selection(event.keysym == Keysym::Down)
            }
            Keysym::Up | Keysym::Down => {
                let up = event.keysym == Keysym::Up;
                if !arrows_walk_the_message_history(self.modifiers) || !self.recall_draft(up) {
                    self.move_input_caret_by_line(up, self.modifiers.shift);
                }
            }
            Keysym::Page_Up | Keysym::Page_Down => {
                let height = self.question_transcript_height();
                let page = transcript_page(
                    height,
                    self.transcript_top(),
                    self.active_chat_is_mixed(),
                    self.field_rows(),
                );
                self.scroll_transcript(if event.keysym == Keysym::Page_Up {
                    -page
                } else {
                    page
                });
            }
            _ if matches!(
                command,
                Some(TextFieldCommand::Edit(TextFieldEdit::Move { .. }))
            ) =>
            {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                if let Some(index) = self.active_chat {
                    // Extending in the field is choosing a new selection, and
                    // at most one selection exists at a time.
                    if self.modifiers.shift {
                        self.worktree_path_selection = None;
                        self.chats[index].chat.selection = None;
                        self.chats[index].chat.plan_selection = None;
                    }
                    let draft = &mut self.chats[index].chat.input;
                    draft.apply(edit);
                    self.restart_caret();
                }
            }
            Keysym::Home | Keysym::End => {
                let extend = self.modifiers.shift;
                let start = event.keysym == Keysym::Home;
                let whole_draft = self.modifiers.ctrl;
                let line = self.caret_line_bounds();
                if let Some(index) = self.active_chat {
                    if extend {
                        self.worktree_path_selection = None;
                        self.chats[index].chat.selection = None;
                        self.chats[index].chat.plan_selection = None;
                    }
                    let draft = &mut self.chats[index].chat.input;
                    match (start, whole_draft) {
                        (true, true) => draft.move_to_start(extend),
                        (false, true) => draft.move_to_end(extend),
                        (true, false) => draft.place_caret_position(
                            seeddesk_ui::text_layout::Caret {
                                byte: line.start,
                                affinity: seeddesk_ui::text_layout::Affinity::Leading,
                            },
                            extend,
                        ),
                        (false, false) => draft.place_caret_position(
                            seeddesk_ui::text_layout::Caret {
                                byte: line.end,
                                affinity: seeddesk_ui::text_layout::Affinity::Trailing,
                            },
                            extend,
                        ),
                    }
                    self.restart_caret();
                }
            }
            _ if command == Some(TextFieldCommand::Edit(TextFieldEdit::SelectAll)) => {
                self.select_all_input()
            }
            _ if command == Some(TextFieldCommand::Copy) => self.copy_selection(),
            _ if command == Some(TextFieldCommand::Cut) => self.cut_selection(),
            _ if command == Some(TextFieldCommand::Paste) => self.paste_clipboard(),
            _ if command == Some(TextFieldCommand::Undo) => self.undo_input(),
            _ if command == Some(TextFieldCommand::Redo) => self.redo_input(),
            _ if !self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo => {
                let Some(text) = event.utf8 else {
                    return;
                };
                let Some(index) = self.active_chat else {
                    return;
                };
                let Some(before) = self.begin_projection_mutation(index, "Typing") else {
                    return;
                };
                let chat = &mut self.chats[index].chat;
                for character in text.chars().filter(|character| !character.is_control()) {
                    if let Err(error) = chat.input_history.try_insert(&mut chat.input, character) {
                        self.abort_projection_mutation(index, before, "Typing", error);
                        return;
                    }
                }
                if self.finish_projection_mutation(index, before, "Typing") {
                    self.restart_caret();
                }
            }
            _ => {}
        }
    }

    /// Ctrl+N, Ctrl+comma and Alt+A: the New chat button, Settings and the attention sign from
    /// anywhere in the window. A card over the whole window and a field holding text its
    /// closing would drop keep the keys; a chat's own card keeps all but Alt+A, which leaves
    /// that chat for the next waiting one as the sign does.
    fn everyday_shortcut(&mut self, keysym: Keysym) -> bool {
        let Some(shortcut) = EverydayShortcut::of(keysym, self.modifiers) else {
            return false;
        };
        if self.window_question.is_some()
            || self.pending_flake_sign_off.is_some()
            || self.review_pr.is_some()
            || self.keep_going_dialog.is_some()
            || self.picker.is_some()
            || self.template_dialog.is_some()
            || self.rename.is_some()
            || (shortcut != EverydayShortcut::NextWaitingChat
                && (self.modal_consent_open() || self.window_control_panel_is_open()))
        {
            return false;
        }
        self.held_key = None;
        if shortcut == EverydayShortcut::NextWaitingChat && self.attention_chats().is_empty() {
            return true;
        }
        self.cancel_restart_confirmation();
        self.close_chat_menu();
        self.close_picture_menu();
        self.close_handover_menu();
        self.close_usage_menu();
        self.close_account_menu();
        self.close_chat_settings_menu();
        self.close_changed_files();
        self.close_picture_viewer();
        self.close_flake_gate();
        self.close_plan_view();
        match shortcut {
            EverydayShortcut::NewChat => self.open_picker(),
            EverydayShortcut::Settings => self.select_settings(),
            EverydayShortcut::NextWaitingChat => self.cycle_attention_chat(),
        }
        true
    }

    pub(super) fn caret_line_bounds(&self) -> Range<usize> {
        let Some(chat) = self.field_chat() else {
            return 0..0;
        };
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        let geometry = chat.message_field_layout_with_rows(
            &self.font,
            self.sidebar_width,
            width,
            self.field_row_limit().min(crate::PICTURE_ROWS),
        );
        geometry
            .lines
            .get(geometry.caret_line(chat.input.caret_position()))
            .cloned()
            .unwrap_or(0..0)
    }

    /// Step active chat's draft through sent-message history (back: older/newer). Returns false so
    /// caller moves caret instead when history is empty or the field has user text, preventing
    /// draft loss.
    pub(super) fn recall_draft(&mut self, back: bool) -> bool {
        let Some(index) = self.active_chat else {
            return false;
        };
        // Check recall_step before begin_projection_mutation so a no-op does not spend a rollback
        // snapshot.
        let Some(step) = self.chats[index].chat.recall_step(back) else {
            return false;
        };
        let Some(before) = self.begin_projection_mutation(index, "Message recall") else {
            return true;
        };
        if let Err(error) = self.chats[index].chat.try_recall(step) {
            self.abort_projection_mutation(index, before, "Message recall", error);
            return true;
        }
        if self.finish_projection_mutation(index, before, "Message recall") {
            self.restart_caret();
        }
        true
    }

    /// Commit the active chat's prompt suggestion as a single undo step with the caret at the end;
    /// returns false when no suggestion is available so the key retains its normal behavior.
    pub(super) fn take_prompt_suggestion(&mut self) -> bool {
        let Some(index) = self.active_chat else {
            return false;
        };
        let Some(suggestion) = self.chats[index]
            .offered_prompt_suggestion()
            .map(str::to_owned)
        else {
            return false;
        };
        let Some(before) = self.begin_projection_mutation(index, "Suggestion") else {
            return true;
        };
        let chat = &mut self.chats[index].chat;
        if let Err(error) = chat.input_history.try_paste(&mut chat.input, &suggestion) {
            self.abort_projection_mutation(index, before, "Suggestion", error);
            return true;
        }
        if self.finish_projection_mutation(index, before, "Suggestion") {
            self.restart_caret();
        }
        true
    }

    /// Move input caret by one line while preserving desired column; clamps to draft start or end
    /// when moving past the first or last line.
    pub(super) fn move_input_caret_by_line(&mut self, up: bool, extend: bool) {
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        let placed = {
            let Some(chat) = self.field_chat() else {
                return;
            };
            let text = chat.input.text();
            let caret = chat.input.caret_position();
            let geometry = chat.message_field_layout_with_rows(
                &self.font,
                self.sidebar_width,
                width,
                self.field_row_limit().min(crate::PICTURE_ROWS),
            );
            let lines = &geometry.lines;
            if lines.is_empty() {
                return;
            }
            let line = geometry.caret_line(caret);
            let column = geometry.caret_x(&lines[line], caret);
            let moved = if up {
                line.checked_sub(1)
            } else {
                line.checked_add(1)
            };
            match moved.filter(|line| *line < lines.len()) {
                Some(line) => {
                    let line = &lines[line];
                    geometry.caret_at_x(line, column)
                }
                None if up => seeddesk_ui::text_layout::Caret::default(),
                None => seeddesk_ui::text_layout::Caret {
                    byte: text.len(),
                    affinity: seeddesk_ui::text_layout::Affinity::Trailing,
                },
            }
        };
        // Extending in the field is choosing a new selection, and at most one
        // selection exists at a time.
        let Some(chat) = self.field_chat_mut() else {
            return;
        };
        if extend {
            chat.selection = None;
        }
        chat.input.place_caret_position(placed, extend);
        self.restart_caret();
    }

    pub(super) fn undo_input(&mut self) {
        if let Some(index) = self.active_chat {
            let Some(before) = self.begin_projection_mutation(index, "Undo") else {
                return;
            };
            let changed = {
                let chat = &mut self.chats[index].chat;
                chat.input_history.try_undo(&mut chat.input)
            };
            let changed = match changed {
                Ok(changed) => changed,
                Err(error) => {
                    self.abort_projection_mutation(index, before, "Undo", error);
                    return;
                }
            };
            if changed {
                if !self.finish_projection_mutation(index, before, "Undo") {
                    return;
                }
                self.restart_caret();
            }
        }
    }

    pub(super) fn redo_input(&mut self) {
        if let Some(index) = self.active_chat {
            let Some(before) = self.begin_projection_mutation(index, "Redo") else {
                return;
            };
            let changed = {
                let chat = &mut self.chats[index].chat;
                chat.input_history.try_redo(&mut chat.input)
            };
            let changed = match changed {
                Ok(changed) => changed,
                Err(error) => {
                    self.abort_projection_mutation(index, before, "Redo", error);
                    return;
                }
            };
            if changed {
                if !self.finish_projection_mutation(index, before, "Redo") {
                    return;
                }
                self.restart_caret();
            }
        }
    }

    pub(super) fn handle_settings_key(&mut self, event: KeyEvent) {
        // Shift+Tab arrives as a keysym of its own from most layouts.
        let backwards = event.keysym == Keysym::ISO_Left_Tab || self.modifiers.shift;
        let keysym = if event.keysym == Keysym::ISO_Left_Tab {
            Keysym::Tab
        } else {
            event.keysym
        };
        let next_page = settings_page_after(self.settings.page, backwards);
        if self.settings.page == SettingsPage::Backup {
            match keysym {
                Keysym::Return | Keysym::KP_Enter => self.start_backup(),
                Keysym::Tab => self.select_settings_page(next_page),
                Keysym::Down | Keysym::Page_Down => self.scroll_settings(1),
                Keysym::Up | Keysym::Page_Up => self.scroll_settings(-1),
                _ => {}
            }
            return;
        }
        if self.settings.page == SettingsPage::Providers {
            match self.settings.providers_key(keysym) {
                ProvidersKey::ExecutablePath => {}
                // Tab leads from the name to the email, and Shift+Tab back;
                // from there it leaves the page as it does from every field
                // here.
                ProvidersKey::GitIdentity
                    if keysym == Keysym::Tab
                        && self.settings.git_identity_field()
                            == Some(if backwards {
                                GitIdentityField::Email
                            } else {
                                GitIdentityField::Name
                            }) =>
                {
                    self.focus_git_identity_field(if backwards {
                        GitIdentityField::Name
                    } else {
                        GitIdentityField::Email
                    });
                    return;
                }
                ProvidersKey::GitIdentity => {}
                ProvidersKey::AccountName => {
                    self.handle_account_rename_key(event);
                    return;
                }
                ProvidersKey::SignInCode => {
                    self.handle_sign_in_code_key(event);
                    return;
                }
                ProvidersKey::Page => {}
            }
            if self.settings.provider_path_edit.is_none()
                && self.settings.git_identity_field().is_none()
            {
                match keysym {
                    Keysym::Tab => self.select_settings_page(next_page),
                    Keysym::Down | Keysym::Page_Down => self.scroll_settings(1),
                    Keysym::Up | Keysym::Page_Up => self.scroll_settings(-1),
                    _ => {}
                }
                return;
            }
        }
        let band = match self.settings.page {
            SettingsPage::General => Some(ScrollBand::SettingsGeneral),
            SettingsPage::Storage => Some(ScrollBand::SettingsStorage),
            _ => None,
        };
        if let Some(band) = band {
            if matches!(
                event.keysym,
                Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down
            ) && self.scroll_band_key(band, event.keysym)
            {
                return;
            }
        }
        let command = mutator_text_field_command(event.keysym, self.modifiers);
        match keysym {
            Keysym::Return | Keysym::KP_Enter => match self.settings.page {
                SettingsPage::Providers if self.settings.git_identity_field().is_some() => {
                    self.save_git_identity()
                }
                SettingsPage::Providers => self.save_provider_path(),
                SettingsPage::General => self.add_settings_mount(),
                SettingsPage::Storage => self.add_settings_worktree_storage(),
                SettingsPage::Backup => self.start_backup(),
                SettingsPage::Servers => self.submit_servers_field(),
            },
            Keysym::Tab => self.select_settings_page(next_page),
            Keysym::Up => self.scroll_settings(-1),
            Keysym::Down => self.scroll_settings(1),
            Keysym::Page_Up if self.settings.page == SettingsPage::Servers => self.page_servers(-1),
            Keysym::Page_Down if self.settings.page == SettingsPage::Servers => {
                self.page_servers(1)
            }
            Keysym::Page_Up => self.scroll_settings(-8),
            Keysym::Page_Down => self.scroll_settings(8),
            _ if matches!(command, Some(TextFieldCommand::Edit(_))) => {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                if edit == TextFieldEdit::SelectAll {
                    self.settings.selection = None;
                }
                self.give_the_field_the_selection();
                if let Some(editor) = self.settings.settings_path_editor_mut() {
                    editor.apply(edit);
                }
                self.restart_caret();
            }
            _ if command == Some(TextFieldCommand::Copy) => self.copy_settings_path_selection(),
            _ if command == Some(TextFieldCommand::Cut) => {
                self.give_the_field_the_selection();
                self.cut_settings_path_selection();
            }
            _ if command == Some(TextFieldCommand::Paste) => {
                self.give_the_field_the_selection();
                self.paste_settings_path();
            }
            _ if !self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo => {
                if event.utf8.is_some() {
                    self.give_the_field_the_selection();
                }
                let Some(text) = event.utf8 else {
                    return;
                };
                let filtered = match bounded_settings_path_text(&text, false) {
                    Ok(filtered) => filtered,
                    Err(error) => {
                        self.settings.error = Some(crate::ui::view::panels_localization::notice(
                            "field.error.000",
                            &[],
                            Some(format!("{:#}", error)),
                        ));
                        self.frames.invalidate();
                        return;
                    }
                };
                let Some(editor) = self.settings.settings_path_editor_mut() else {
                    return;
                };
                if editor_bytes_after_replacement(editor, filtered.len())
                    > MAX_AGENT_READ_ONLY_MOUNT_BYTES
                {
                    self.settings.error = Some(crate::ui::view::panels_localization::notice(
                        "field.error.001",
                        &[],
                        None,
                    ));
                    self.frames.invalidate();
                    return;
                }
                if let Err(error) = editor.try_insert_str(&filtered) {
                    self.settings.error = Some(crate::ui::view::panels_localization::notice(
                        "field.error.002",
                        &[],
                        Some(format!("{}", error)),
                    ));
                    self.frames.invalidate();
                    return;
                }
                self.restart_caret();
            }
            _ => {}
        }
    }

    fn handle_account_rename_key(&mut self, event: KeyEvent) {
        let command = mutator_text_field_command(event.keysym, self.modifiers);
        match event.keysym {
            Keysym::Return | Keysym::KP_Enter => self.keep_account_rename(),
            _ if matches!(command, Some(TextFieldCommand::Edit(_))) => {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                if let Some(rename) = self.settings.account_rename_mut() {
                    rename.editor.apply(edit);
                    self.restart_caret();
                }
            }
            _ if command == Some(TextFieldCommand::Copy) => self.copy_account_field(false),
            _ if command == Some(TextFieldCommand::Cut) => self.copy_account_field(true),
            _ if command == Some(TextFieldCommand::Paste) => self.paste_settings_path(),
            _ if !self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo => {
                let Some(text) = event.utf8 else {
                    return;
                };
                // A typed control key adds nothing to a name; only a paste
                // turns the line breaks it carries into spacing.
                self.insert_account_name(&text);
            }
            _ => {}
        }
    }

    fn handle_sign_in_code_key(&mut self, event: KeyEvent) {
        let command = mutator_text_field_command(event.keysym, self.modifiers);
        match event.keysym {
            Keysym::Return | Keysym::KP_Enter => self.submit_sign_in_code(),
            _ if matches!(command, Some(TextFieldCommand::Edit(_))) => {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                if let Some(code) = self.settings.sign_in_code_mut() {
                    code.apply(edit);
                    self.restart_caret();
                }
            }
            _ if command == Some(TextFieldCommand::Copy) => self.copy_account_field(false),
            _ if command == Some(TextFieldCommand::Cut) => self.copy_account_field(true),
            _ if command == Some(TextFieldCommand::Paste) => self.paste_settings_path(),
            _ if !self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo => {
                let Some(text) = event.utf8 else {
                    return;
                };
                self.insert_sign_in_code(&text);
            }
            _ => {}
        }
    }

    /// Insert text into the open account name up to its length limit; explicitly reports refusal
    /// rather than silently truncating so an account is never misnamed.
    pub(super) fn insert_account_name(&mut self, text: &str) {
        let text: String = text
            .chars()
            .filter(|character| !character.is_control())
            .collect();
        if text.is_empty() {
            return;
        }
        let Some(rename) = self.settings.account_rename_mut() else {
            return;
        };
        let selected = rename
            .editor
            .selected_text()
            .map_or(0, |text| text.chars().count());
        let characters = rename.editor.text().chars().count() - selected + text.chars().count();
        if characters > crate::MAX_ACCOUNT_NAME_CHARACTERS {
            self.settings.error = Some(crate::ui::view::panels_localization::notice_with_heading(
                "field.error.003",
                &[("value0", &format!("{}", crate::MAX_ACCOUNT_NAME_CHARACTERS))],
                None,
                "field.error.003.overflow",
            ));
            self.frames.invalidate();
            return;
        }
        if let Err(error) = rename.editor.try_insert_str(&text) {
            self.settings.error = Some(crate::ui::view::panels_localization::notice(
                "field.error.004",
                &[],
                Some(format!("{}", error)),
            ));
            self.frames.invalidate();
            return;
        }
        self.restart_caret();
    }

    pub(super) fn insert_sign_in_code(&mut self, text: &str) {
        let text: String = text
            .chars()
            .filter(|character| !character.is_control() && !character.is_whitespace())
            .collect();
        if text.is_empty() {
            return;
        }
        let Some((provider, _)) = self.settings.sign_in_code() else {
            return;
        };
        let max_bytes = match provider {
            crate::AccountProvider::Gemini => crate::MAX_GEMINI_SIGN_IN_CODE_BYTES,
            _ => crate::MAX_SIGN_IN_CODE_BYTES,
        };
        let Some(code) = self.settings.sign_in_code_mut() else {
            return;
        };
        let selected = code.selected_text().map_or(0, str::len);
        if code.text().len() - selected + text.len() > max_bytes {
            self.settings.error = Some(crate::ui::view::panels_localization::notice(
                "field.error.005",
                &[],
                None,
            ));
            self.frames.invalidate();
            return;
        }
        if let Err(error) = code.try_insert_str(&text) {
            self.settings.error = Some(crate::ui::view::panels_localization::notice(
                "field.error.006",
                &[],
                Some(format!("{}", error)),
            ));
            self.frames.invalidate();
            return;
        }
        self.restart_caret();
    }

    /// Copy the selection of the open account field — a name being typed, or
    /// the code a sign-in waits for — and take it out of the field first only
    /// once the clipboard has it.
    fn copy_account_field(&mut self, cut: bool) {
        let selected = if let Some((_, rename)) = self.settings.account_rename() {
            rename.editor.selected_text()
        } else {
            self.settings
                .sign_in_code()
                .and_then(|(_, code)| code.selected_text())
        };
        let Some(text) = selected.filter(|text| !text.is_empty()).map(str::to_owned) else {
            return;
        };
        let bytes = text.len();
        if !self.set_clipboard(text) {
            return;
        }
        let _ = diagnostic_line(format!(
            "mutator_clipboard_{} bytes={bytes}\n",
            if cut { "cut" } else { "copy" }
        ));
        if cut {
            if let Some(rename) = self.settings.account_rename_mut() {
                rename.editor.delete_selection();
            } else if let Some(code) = self.settings.sign_in_code_mut() {
                code.delete_selection();
            }
            self.restart_caret();
        }
    }

    pub(super) fn selected_settings_mounts(&self) -> Option<Result<String>> {
        let selection = self
            .settings
            .selection
            .filter(|selection| !selection.is_empty())?;
        let lines: Vec<_> = self
            .settings
            .mounts
            .iter()
            .map(|path| path.to_string_lossy())
            .collect();
        Some(try_selected_lines_text(
            selection,
            lines.iter().map(|line| &**line),
            usize::MAX,
        ))
    }

    /// Keys into a settings field take the page's one selection: on the
    /// Servers page a root command selected beside the alias field gives it
    /// up, and the field stays in view while it is typed into.
    fn give_the_field_the_selection(&mut self) {
        if self.settings.page == SettingsPage::Servers {
            if self.settings.servers.selected_command.take().is_some() {
                self.frames.invalidate();
            }
            self.reveal_server_field();
        }
    }

    /// Copy settings selection; a path-list sweep takes precedence if both it and a field selection
    /// exist, since either clears the other on creation.
    pub(super) fn copy_settings_path_selection(&mut self) {
        if self.settings.page == SettingsPage::Servers {
            if let Some(command) = self.selected_root_command() {
                let _ =
                    diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", command.len()));
                self.set_clipboard(command);
                return;
            }
        }
        let listed = (self.settings.page == SettingsPage::General)
            .then(|| self.selected_settings_mounts())
            .flatten();
        let text = match listed {
            Some(Ok(text)) => text,
            Some(Err(error)) => {
                self.settings.error = Some(crate::ui::view::panels_localization::notice(
                    "field.error.007",
                    &[],
                    Some(format!("{:#}", error)),
                ));
                self.frames.invalidate();
                return;
            }
            None => match self
                .settings
                .settings_path_editor()
                .and_then(Editor::selected_text)
            {
                Some(text) => text.to_owned(),
                None => return,
            },
        };
        if text.is_empty() {
            return;
        }
        let _ = diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
        self.set_clipboard(text);
    }

    /// Like renaming a chat, the selection leaves the path field only once
    /// the clipboard has taken it.
    pub(super) fn cut_settings_path_selection(&mut self) {
        let selected = self
            .settings
            .settings_path_editor()
            .and_then(Editor::selected_text);
        let Some(text) = selected.filter(|text| !text.is_empty()).map(str::to_owned) else {
            return;
        };
        let bytes = text.len();
        if !self.set_clipboard(text) {
            return;
        }
        let _ = diagnostic_line(format!("mutator_clipboard_cut bytes={bytes}\n"));
        if let Some(editor) = self.settings.settings_path_editor_mut() {
            editor.delete_selection();
        }
        self.restart_caret();
    }

    /// Paste clipboard text into the settings path field. Only text is useful
    /// there; a picture on the clipboard is refused with a notice.
    pub(super) fn paste_settings_path(&mut self) {
        if let Some(text) = self.owned_clipboard_text() {
            self.insert_settings_path_paste(&text);
            return;
        }
        let subject = if self.settings.account_rename().is_some() {
            "name"
        } else if self.settings.sign_in_code().is_some() {
            "code"
        } else {
            "path"
        };
        if let Err(PanelPasteRefusal::Reported(message)) =
            self.request_panel_clipboard_text("mutator-settings-clipboard-reader", subject, "")
        {
            self.settings.error = Some(message);
            self.frames.invalidate();
        }
    }

    /// The text this window serves as the clipboard, while what it owns is
    /// text. A text field takes it directly, without a round trip; a picture
    /// this window copied is answered by [`Self::request_panel_clipboard_text`].
    pub(super) fn owned_clipboard_text(&self) -> Option<Arc<String>> {
        self.copy_source
            .as_ref()
            .and_then(|(_, source)| source.text())
            .cloned()
    }

    /// Request clipboard text for a window panel (target: "" for Settings, form id otherwise;
    /// _subject is an unused legacy label). Silently no-ops if no seat exists; refuses otherwise.
    pub(super) fn request_panel_clipboard_text(
        &mut self,
        thread_name: &str,
        _subject: &str,
        target: &str,
    ) -> Result<(), PanelPasteRefusal> {
        // A picture this window copied is refused here exactly as one another
        // program copied is below, without asking anyone for it.
        if self
            .copy_source
            .as_ref()
            .is_some_and(|(_, source)| source.text().is_none())
        {
            return Err(PanelPasteRefusal::Reported(Notice::navigation_text(
                "notice.this_field_takes_text_the_clipboard_holds_a_pict_697feb",
            )));
        }
        let Some(device) = &self.data_device else {
            return Err(PanelPasteRefusal::Silent);
        };
        let Some(offer) = device.data().selection_offer() else {
            return Err(PanelPasteRefusal::Reported(Notice::navigation_text(
                "notice.panel_clipboard_empty",
            )));
        };
        let Some(form) = offer.with_mime_types(preferred_paste_form) else {
            return Err(PanelPasteRefusal::Reported(Notice::navigation_text(
                "notice.panel_clipboard_other",
            )));
        };
        if !matches!(form, PasteForm::Text(_)) {
            return Err(PanelPasteRefusal::Reported(Notice::navigation_text(
                "notice.this_field_takes_text_the_clipboard_holds_a_pict_697feb",
            )));
        }
        let destination = self.paste_destination(target);
        if destination == PasteDestination::Gone {
            return Err(PanelPasteRefusal::Silent);
        }
        let mime_type = form.mime_type();
        if !self.reserve_pending_paste(target) {
            return Err(PanelPasteRefusal::Reported(Notice::navigation_text(
                "notice.panel_clipboard_busy",
            )));
        }
        match offer.receive(mime_type.to_owned()) {
            Ok(pipe) => {
                let sender = self.workers.paste_sender.clone();
                let delivery_target = target.to_owned();
                let spawned =
                    thread::Builder::new()
                        .name(thread_name.to_owned())
                        .spawn(move || {
                            let content = read_clipboard_content(pipe, form);
                            let _ = sender.send(ClipboardPaste {
                                wishlist: None,
                                destination,
                                chat_identity: delivery_target,
                                content,
                            });
                        });
                if let Err(error) = spawned {
                    self.pending_pastes.remove(target);
                    return Err(PanelPasteRefusal::Reported(Notice::navigation_detail(
                        "notice.could_not_start_the_clipboard_reader_c49eb7",
                        error.to_string(),
                    )));
                }
                Ok(())
            }
            Err(error) => {
                self.pending_pastes.remove(target);
                Err(PanelPasteRefusal::Reported(Notice::navigation_detail(
                    "notice.could_not_read_the_clipboard_e2b5ff",
                    error.to_string(),
                )))
            }
        }
    }

    /// Paste clipboard text into the focused New App field. Only text belongs
    /// in either of them; a picture is refused in the form's own error line.
    pub(super) fn paste_new_app_field(&mut self) {
        let Some(focus) = self.new_app.as_ref().map(|form| form.focus) else {
            return;
        };
        if !focus.is_text() {
            return;
        }
        if let Some(text) = self.owned_clipboard_text() {
            self.insert_new_app_text(&text);
            return;
        }
        let target = self
            .new_app
            .as_ref()
            .expect("open form")
            .paste_target(focus);
        if let Err(PanelPasteRefusal::Reported(message)) = self.request_panel_clipboard_text(
            "mutator-new-app-clipboard-reader",
            match focus {
                NewAppField::Title => "title",
                _ => "description",
            },
            &target,
        ) {
            if let Some(form) = self.new_app.as_mut() {
                form.error = Some(message);
            }
            self.frames.invalidate();
        }
    }

    pub(super) fn apply_new_app_paste(&mut self, target: &str, content: io::Result<PastedContent>) {
        let Some(field) = self.new_app.as_ref().and_then(|form| {
            [NewAppField::Title, NewAppField::Description]
                .into_iter()
                .find(|field| form.paste_target(*field) == target)
        }) else {
            return;
        };
        match content {
            Ok(PastedContent::Text(text)) => self.insert_new_app_text_in(field, &text, false),
            other => {
                if let Some(form) = self.new_app.as_mut() {
                    form.error = Some(match other {
                        Err(error) => crate::ui::view::panels_localization::notice_with_heading(
                            "dialog.error.read_clipboard",
                            &[("error", &error.to_string())],
                            None,
                            "dialog.error.read_clipboard.overflow",
                        ),
                        _ => crate::ui::view::panels_localization::notice(
                            "dialog.error.picture_field",
                            &[],
                            None,
                        ),
                    });
                }
                self.frames.invalidate();
            }
        }
    }

    pub(super) fn insert_settings_path_paste(&mut self, text: &str) {
        // An open account name is the field the panel's keyboard is in, so a
        // paste asked for there lands in it rather than in a path field on
        // another page.
        if self.settings.account_rename().is_some() {
            let cleaned = crate::sanitize_clipboard_text(text);
            self.insert_account_name(cleaned.trim());
            return;
        }
        if self.settings.sign_in_code().is_some() {
            self.insert_sign_in_code(text);
            return;
        }
        let cleaned = match bounded_settings_path_text(text, true) {
            Ok(cleaned) => cleaned,
            Err(error) => {
                self.settings.error = Some(crate::ui::view::panels_localization::notice(
                    "field.error.008",
                    &[],
                    Some(format!("{:#}", error)),
                ));
                self.frames.invalidate();
                return;
            }
        };
        let cleaned = cleaned.trim();
        if cleaned.is_empty() {
            return;
        }
        let Some(editor) = self.settings.settings_path_editor_mut() else {
            return;
        };
        if editor_bytes_after_replacement(editor, cleaned.len()) > MAX_AGENT_READ_ONLY_MOUNT_BYTES {
            self.settings.error = Some(crate::ui::view::panels_localization::notice(
                "field.error.009",
                &[],
                None,
            ));
            self.frames.invalidate();
            return;
        }
        if let Err(error) = editor.try_insert_str(cleaned) {
            self.settings.error = Some(crate::ui::view::panels_localization::notice(
                "field.error.010",
                &[],
                Some(format!("{}", error)),
            ));
            self.frames.invalidate();
            return;
        }
        self.settings.error = None;
        self.restart_caret();
    }

    /// New App modal key handler: Enter submits from any control (Shift+Enter adds a newline in
    /// description); Space toggles checkboxes, opens location list, or submits from the model grid.
    pub(super) fn handle_new_app_key(&mut self, event: KeyEvent, highlighted: PickerChoice) {
        let command = mutator_text_field_command(event.keysym, self.modifiers);
        let extend = self.modifiers.shift;
        let Some(focus) = self.new_app.as_ref().map(|form| form.focus) else {
            return;
        };
        let list_open = self
            .new_app
            .as_ref()
            .is_some_and(|form| form.location_list.is_some());
        if list_open {
            let page = isize::try_from(self.new_app_location_list_visible_rows()).unwrap_or(1);
            match event.keysym {
                Keysym::Up => self.move_new_app_location_highlight(-1),
                Keysym::Down => self.move_new_app_location_highlight(1),
                Keysym::Page_Up => self.move_new_app_location_highlight(-page),
                Keysym::Page_Down => self.move_new_app_location_highlight(page),
                Keysym::Home => self.move_new_app_location_highlight(isize::MIN),
                Keysym::End => self.move_new_app_location_highlight(isize::MAX),
                Keysym::Return | Keysym::KP_Enter | Keysym::space => {
                    if let Some(list) = self.new_app.as_ref().and_then(|form| form.location_list) {
                        self.choose_new_app_location(list.highlighted);
                    }
                }
                Keysym::Tab | Keysym::ISO_Left_Tab => {
                    self.close_new_app_location_list();
                    if let Some(form) = self.new_app.as_mut() {
                        let steps = if self.modifiers.shift || event.keysym == Keysym::ISO_Left_Tab
                        {
                            -1
                        } else {
                            1
                        };
                        form.focus = form.focus.moved(steps);
                    }
                    self.restart_caret();
                }
                _ => {}
            }
            return;
        }
        let navigation = !self.modifiers.alt && !self.modifiers.logo;
        let vertical = navigation
            && matches!(
                event.keysym,
                Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down
            );
        if let Some(form) = self.new_app.as_mut() {
            if !vertical {
                form.description_column = None;
            }
        }
        match event.keysym {
            Keysym::Tab | Keysym::ISO_Left_Tab => {
                let steps = if self.modifiers.shift || event.keysym == Keysym::ISO_Left_Tab {
                    -1
                } else {
                    1
                };
                if let Some(form) = self.new_app.as_mut() {
                    if let Some((_, history)) = form.editing_parts(focus) {
                        history.run = None;
                    }
                    form.focus = form.focus.moved(steps);
                }
                self.restart_caret();
            }
            Keysym::Return | Keysym::KP_Enter if extend && focus == NewAppField::Description => {
                self.insert_new_app_text_in(focus, "\n", true);
            }
            Keysym::Return | Keysym::KP_Enter => self.create_app_chat(),
            Keysym::space if focus == NewAppField::Location => {
                self.toggle_new_app_location_list();
            }
            Keysym::Up if focus == NewAppField::Location => self.step_new_app_location(-1),
            Keysym::Down if focus == NewAppField::Location => self.step_new_app_location(1),
            Keysym::space if focus == NewAppField::Interactive => {
                self.toggle_new_app_interactive();
            }
            Keysym::space if focus == NewAppField::Models => self.create_app_chat(),
            Keysym::Left if focus == NewAppField::Models => {
                self.highlight_agent(self.picker_grid().moved(highlighted, -1, 0));
            }
            Keysym::Right if focus == NewAppField::Models => {
                self.highlight_agent(self.picker_grid().moved(highlighted, 1, 0));
            }
            Keysym::Up if focus == NewAppField::Models => {
                self.highlight_agent(self.picker_grid().moved(highlighted, 0, -1));
            }
            Keysym::Down if focus == NewAppField::Models => {
                self.highlight_agent(self.picker_grid().moved(highlighted, 0, 1));
            }
            Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down
                if focus == NewAppField::Description && navigation =>
            {
                self.move_new_app_caret_by_line(event.keysym, extend);
            }
            Keysym::Home | Keysym::End
                if focus == NewAppField::Description && navigation && !self.modifiers.ctrl =>
            {
                self.move_new_app_caret_to_line_edge(event.keysym == Keysym::Home, extend);
            }
            _ if matches!(command, Some(TextFieldCommand::Edit(_))) => {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                if edit.changes_text() {
                    self.edit_new_app_field(focus, |editor, history| {
                        history.try_apply(editor, edit)
                    });
                } else if let Some(form) = self.new_app.as_mut() {
                    if focus == NewAppField::Description {
                        form.description_line_start = None;
                    }
                    if let Some((editor, history)) = form.editing_parts(focus) {
                        history.run = None;
                        editor.apply(edit);
                        self.restart_caret();
                    }
                }
            }
            _ if command == Some(TextFieldCommand::Copy) => self.copy_new_app_selection(false),
            _ if command == Some(TextFieldCommand::Cut) => self.copy_new_app_selection(true),
            _ if command == Some(TextFieldCommand::Paste) => self.paste_new_app_field(),
            _ if command == Some(TextFieldCommand::Undo) => {
                if focus == NewAppField::Description {
                    if let Some(form) = &self.new_app {
                        form.invalidate_description(0);
                    }
                }
                self.edit_new_app_field(focus, |editor, history| history.try_undo(editor));
            }
            _ if command == Some(TextFieldCommand::Redo) => {
                if focus == NewAppField::Description {
                    if let Some(form) = &self.new_app {
                        form.invalidate_description(0);
                    }
                }
                self.edit_new_app_field(focus, |editor, history| history.try_redo(editor));
            }
            _ if !self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo => {
                let Some(text) = event.utf8 else {
                    return;
                };
                self.insert_new_app_text_in(focus, &text, true);
            }
            _ => {}
        }
    }

    pub(super) fn edit_new_app_field(
        &mut self,
        field: NewAppField,
        operation: impl FnOnce(&mut Editor, &mut EditHistory) -> Result<bool>,
    ) {
        let Some(form) = self.new_app.as_mut() else {
            return;
        };
        form.description_column = None;
        if field == NewAppField::Description {
            form.description_line_start = None;
        }
        let Some((editor, history)) = form.editing_parts(field) else {
            return;
        };
        let before = editor
            .selection()
            .map_or(editor.caret(), |range| range.start);
        match operation(editor, history) {
            Ok(true) => {
                let changed_from = before.min(editor.caret());
                if field == NewAppField::Description {
                    form.invalidate_description(changed_from);
                }
                form.error = None;
                self.restart_caret();
            }
            Ok(false) => {}
            Err(error) => {
                form.error = Some(crate::ui::view::panels_localization::notice_with_heading(
                    "dialog.error.edit_field",
                    &[("error", &format!("{:#}", error))],
                    None,
                    "dialog.error.edit_field.overflow",
                ));
                self.frames.invalidate();
            }
        }
    }

    /// Paste as one undo step; typing coalesces into words instead.
    pub(super) fn insert_new_app_text(&mut self, text: &str) {
        let Some(focus) = self.new_app.as_ref().map(|form| form.focus) else {
            return;
        };
        self.insert_new_app_text_in(focus, text, false);
    }

    pub(super) fn insert_new_app_text_in(&mut self, field: NewAppField, text: &str, typing: bool) {
        if !field.is_text() {
            return;
        }
        let cleaned = collapse_control_runs(text, field == NewAppField::Description);
        if cleaned.is_empty() {
            return;
        }
        let limit = NewAppForm::field_limit(field);
        let Some(form) = self.new_app.as_mut() else {
            return;
        };
        let Some(editor) = form.editor(field) else {
            return;
        };
        if editor_bytes_after_replacement(editor, cleaned.len()) > limit {
            form.error = Some(match field {
                NewAppField::Title => crate::ui::view::panels_localization::notice(
                    "dialog.error.app_title_limit",
                    &[],
                    None,
                ),
                _ => crate::ui::view::panels_localization::notice(
                    "dialog.error.app_description_limit",
                    &[],
                    None,
                ),
            });
            self.frames.invalidate();
            return;
        }
        self.edit_new_app_field(field, |editor, history| {
            let mut characters = cleaned.chars();
            let first = characters.next().expect("nonempty insertion");
            if typing && characters.next().is_none() {
                history.try_insert(editor, first)
            } else {
                history.try_paste(editor, &cleaned)
            }
        });
    }

    /// Keep the desired column across short lines and page movement.
    pub(super) fn move_new_app_caret_by_line(&mut self, key: Keysym, extend: bool) {
        let Some(area) = self.picker_layout().form.map(|form| form.description) else {
            return;
        };
        let Some(form) = self.new_app.as_ref() else {
            return;
        };
        let text = form.description.text();
        let geometry = form.description_layout(
            &self.font,
            new_app_field_text_width(area, NewAppField::Description),
        );
        let lines = &geometry.lines;
        if lines.is_empty() {
            return;
        }
        let line = form.description_caret_line(lines);
        let column = form
            .description_column
            .unwrap_or_else(|| geometry.caret_x(&lines[line], form.description.caret_position()));
        let steps = if matches!(key, Keysym::Page_Up | Keysym::Page_Down) {
            new_app_description_rows(area.height)
                .saturating_sub(1)
                .max(1)
        } else {
            1
        };
        let (target, _placed) = crate::wrapped_vertical_caret(
            text,
            lines,
            line,
            column,
            steps,
            matches!(key, Keysym::Up | Keysym::Page_Up),
            |range, x| geometry.byte_at_x(range, x),
        );
        let placed = geometry.caret_at_x(&lines[target], column);
        let line_start = lines[target].start;
        drop(geometry);
        if let Some(form) = self.new_app.as_mut() {
            form.description_column = Some(column);
            form.description_line_start = Some(line_start);
            form.description_history.run = None;
            form.description.place_caret_position(placed, extend);
        }
        self.restart_caret();
    }

    /// Home and End address the displayed line; Control addresses the field.
    pub(super) fn move_new_app_caret_to_line_edge(&mut self, start: bool, extend: bool) {
        let Some(area) = self.picker_layout().form.map(|form| form.description) else {
            return;
        };
        let Some(form) = self.new_app.as_mut() else {
            return;
        };
        let geometry = form.description_layout(
            &self.font,
            new_app_field_text_width(area, NewAppField::Description),
        );
        let lines = &geometry.lines;
        let Some(line) = lines.get(form.description_caret_line(lines)).cloned() else {
            return;
        };
        drop(geometry);
        form.description_line_start = Some(line.start);
        form.description_history.run = None;
        form.description.place_caret_position(
            seeddesk_ui::text_layout::Caret {
                byte: if start { line.start } else { line.end },
                affinity: if start {
                    seeddesk_ui::text_layout::Affinity::Leading
                } else {
                    seeddesk_ui::text_layout::Affinity::Trailing
                },
            },
            extend,
        );
        self.restart_caret();
    }

    /// Copy the focused New App field's selection, and cut it once the
    /// clipboard has taken it — the order every other field here uses.
    pub(super) fn copy_new_app_selection(&mut self, cut: bool) {
        let Some(text) = self
            .new_app
            .as_ref()
            .and_then(|form| form.editor(form.focus))
            .and_then(Editor::selected_text)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
        else {
            return;
        };
        let bytes = text.len();
        if !self.set_clipboard(text) {
            return;
        }
        let _ = diagnostic_line(format!(
            "{} bytes={bytes}\n",
            if cut {
                "mutator_clipboard_cut"
            } else {
                "mutator_clipboard_copy"
            }
        ));
        if cut {
            if let Some(field) = self.new_app.as_ref().map(|form| form.focus) {
                self.edit_new_app_field(field, |editor, history| {
                    history.try_take_selection(editor)
                });
            }
        }
    }

    /// Find bar key handler: Enter/Up/Down step matches; PageUp/PageDown intentionally scroll the
    /// underlying conversation so context can be read without dismissing search.
    pub(super) fn handle_find_key(&mut self, event: KeyEvent) {
        let ctrl_shortcut = self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo;
        let command = mutator_text_field_command(event.keysym, self.modifiers);
        match event.keysym {
            Keysym::Return | Keysym::KP_Enter | Keysym::F3 => self.step_find(!self.modifiers.shift),
            Keysym::Down => self.step_find(true),
            Keysym::Up => self.step_find(false),
            Keysym::Page_Up | Keysym::Page_Down => {
                let height = self.question_transcript_height();
                let page = transcript_page(
                    height,
                    self.transcript_top(),
                    self.active_chat_is_mixed(),
                    self.field_rows(),
                );
                self.scroll_transcript(if event.keysym == Keysym::Page_Up {
                    -page
                } else {
                    page
                });
            }
            // Pressing the key that opened the bar again takes the whole
            // query, which is how a second search is started without reaching
            // for Backspace.
            Keysym::f | Keysym::F if ctrl_shortcut => self.open_find(),
            _ if matches!(command, Some(TextFieldCommand::Edit(_))) => {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                let Some(find) = self.find.as_mut() else {
                    return;
                };
                find.query.apply(edit);
                if edit.changes_text() {
                    self.find_query_changed();
                } else {
                    self.restart_caret();
                }
            }
            _ if command == Some(TextFieldCommand::Copy) => self.copy_find_selection(),
            _ if command == Some(TextFieldCommand::Cut) => self.cut_find_selection(),
            _ if command == Some(TextFieldCommand::Paste) => self.paste_clipboard(),
            _ if !self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo => {
                let Some(text) = event.utf8 else {
                    return;
                };
                let typed = text
                    .chars()
                    .filter(|character| !character.is_control())
                    .collect::<String>();
                if typed.is_empty() {
                    return;
                }
                let Some(find) = self.find.as_mut() else {
                    return;
                };
                // Exceeding MAX_TRANSCRIPT_FIND_BYTES refuses input without a UI banner (logging
                // only a diagnostic line) because dropped typing in a 1-line field is self-evident.
                if editor_bytes_after_replacement(&find.query, typed.len())
                    > MAX_TRANSCRIPT_FIND_BYTES
                {
                    let _ = diagnostic_line(format!(
                        "mutator_find_query_refused limit={MAX_TRANSCRIPT_FIND_BYTES}\n"
                    ));
                    return;
                }
                if find.query.try_insert_str(&typed).is_err() {
                    let _ = diagnostic_line("mutator_find_query_refused limit=memory\n".to_owned());
                    return;
                }
                self.find_query_changed();
            }
            _ => {}
        }
    }

    /// Copy the find query selection if non-empty; otherwise fall back to copying any active
    /// selection in the underlying conversation.
    pub(super) fn copy_find_selection(&mut self) {
        let Some(text) = self
            .find
            .as_ref()
            .and_then(|find| find.query.selected_text())
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
        else {
            self.copy_selection();
            return;
        };
        let _ = diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
        self.set_clipboard(text);
    }

    /// Like every other field here, the selection leaves the query only once
    /// the clipboard has taken it.
    pub(super) fn cut_find_selection(&mut self) {
        let Some(text) = self
            .find
            .as_ref()
            .and_then(|find| find.query.selected_text())
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
        else {
            return;
        };
        let bytes = text.len();
        if !self.set_clipboard(text) {
            return;
        }
        let _ = diagnostic_line(format!("mutator_clipboard_cut bytes={bytes}\n"));
        if let Some(find) = self.find.as_mut() {
            find.query.delete_selection();
        }
        self.find_query_changed();
    }

    pub(super) fn click_find_field(&mut self, x: f64, double: bool) {
        let extend = self.modifiers.shift;
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        let field = find_bar_layout(self.sidebar_width, width, self.find_bar_top()).field;
        {
            let Some(find) = self.find.as_mut() else {
                return;
            };
            let room = (field.width - FIND_FIELD_TEXT_INSET * 2).max(1) as f32;
            let caret = crate::ui::paint::text_layout::editor_hit(
                &self.font,
                &find.query,
                find_text_size(),
                room,
                (x - f64::from(field.x + FIND_FIELD_TEXT_INSET)) as f32,
            );
            if double {
                find.query.select_word_at(caret.byte);
            } else {
                find.query.place_caret_position(caret, extend);
            }
        }
        self.restart_caret();
    }

    pub(super) fn click_template_name_field(&mut self, x: f64, double: bool) {
        let layout = crate::template_name_layout(self.sidebar_width, self.width, self.height);
        let extend = self.modifiers.shift;
        let caret = {
            let Some(TemplateDialog::Naming { name, .. }) = self.template_dialog.as_ref() else {
                return;
            };
            let room = (layout.field.width - 26).max(1) as f32;
            crate::ui::paint::text_layout::editor_hit(
                &self.font,
                name,
                crate::template_name_text_size(),
                room,
                (x - f64::from(layout.field.x + 13)) as f32,
            )
        };
        if let Some(TemplateDialog::Naming { name, .. }) = self.template_dialog.as_mut() {
            if double {
                name.select_word_at(caret.byte);
            } else {
                name.place_caret_position(caret, extend);
            }
        }
        self.restart_caret();
    }

    pub(super) fn handle_template_key(&mut self, event: KeyEvent) {
        if self.writing_template_message() {
            self.handle_template_message_key(event);
            return;
        }
        if let Some(TemplateDialog::Choosing { highlighted, .. }) = self.template_dialog.as_ref() {
            let highlighted = *highlighted;
            // On the rows, Tab goes into the message pane to write in it and
            // Ctrl+A goes there holding the whole message, while Ctrl+C hands
            // the whole shown message to the clipboard without leaving.
            let ctrl_shortcut = self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo;
            match event.keysym {
                Keysym::Up => self.move_template_choice(-1),
                Keysym::Down => self.move_template_choice(1),
                Keysym::Page_Up => self.move_template_choice(-8),
                Keysym::Page_Down => self.move_template_choice(8),
                Keysym::Home => self.move_template_choice(i32::MIN),
                Keysym::End => self.move_template_choice(i32::MAX),
                Keysym::Return | Keysym::KP_Enter | Keysym::space => {
                    if let Some(index) = highlighted {
                        self.use_template(index);
                    }
                }
                Keysym::Delete => {
                    if let Some(index) = highlighted {
                        self.delete_template(index);
                    }
                }
                Keysym::Tab | Keysym::ISO_Left_Tab => self.begin_template_message_writing(),
                Keysym::a | Keysym::A if ctrl_shortcut => {
                    self.begin_template_message_writing();
                    if let Some(TemplateDialog::Choosing {
                        message: Some(field),
                        writing: true,
                        ..
                    }) = self.template_dialog.as_mut()
                    {
                        field.editor.select_all();
                        field.line_start = None;
                        self.restart_caret();
                    }
                }
                Keysym::c | Keysym::C if ctrl_shortcut => self.copy_template_preview(),
                _ => {}
            }
            return;
        }
        let command = mutator_text_field_command(event.keysym, self.modifiers);
        match event.keysym {
            Keysym::Return | Keysym::KP_Enter => self.save_named_template(),
            _ if matches!(command, Some(TextFieldCommand::Edit(_))) => {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                if let Some(TemplateDialog::Naming {
                    name,
                    history,
                    error,
                    ..
                }) = self.template_dialog.as_mut()
                {
                    match history.try_apply(name, edit) {
                        Ok(_) => *error = None,
                        Err(problem) => {
                            *error = Some(Notice::navigation_detail(
                                "notice.template_name_edit",
                                format!("{problem:#}"),
                            ));
                        }
                    }
                    self.restart_caret();
                }
            }
            _ if command == Some(TextFieldCommand::Copy) => self.copy_template_name(),
            _ if command == Some(TextFieldCommand::Cut) => self.cut_template_name(),
            _ if command == Some(TextFieldCommand::Paste) => self.paste_template_name(),
            _ if command == Some(TextFieldCommand::Undo) => self.undo_template_name(false),
            _ if command == Some(TextFieldCommand::Redo) => self.undo_template_name(true),
            _ if !self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo => {
                let Some(text) = event.utf8 else {
                    return;
                };
                self.insert_template_name(&text);
            }
            _ => {}
        }
    }

    pub(super) fn insert_template_name(&mut self, text: &str) {
        let filtered = text
            .chars()
            .filter(|character| !character.is_control())
            .collect::<String>();
        if filtered.is_empty() {
            return;
        }
        let Some(TemplateDialog::Naming {
            name,
            history,
            error,
            ..
        }) = self.template_dialog.as_mut()
        else {
            return;
        };
        let selected = name
            .selection()
            .map_or(0, |range| name.text()[range].chars().count());
        let characters = name
            .text()
            .chars()
            .count()
            .saturating_sub(selected)
            .saturating_add(filtered.chars().count());
        if editor_bytes_after_replacement(name, filtered.len())
            > crate::MAX_CHAT_TEMPLATE_NAME_BYTES
            || characters > crate::MAX_CHAT_TEMPLATE_NAME_CHARACTERS
        {
            *error = Some(Notice::navigation(
                "notice.template_name_limit",
                &[(
                    "limit",
                    &crate::MAX_CHAT_TEMPLATE_NAME_CHARACTERS.to_string(),
                )],
                None,
            ));
            self.frames.invalidate();
            return;
        }
        match history.try_paste(name, &filtered) {
            Ok(_) => {
                *error = None;
                self.restart_caret();
            }
            Err(problem) => {
                *error = Some(Notice::navigation_detail(
                    "notice.template_name_type",
                    format!("{problem:#}"),
                ));
                self.frames.invalidate();
            }
        }
    }

    pub(super) fn copy_template_name(&mut self) {
        let Some(text) = self
            .template_dialog
            .as_ref()
            .and_then(|dialog| match dialog {
                TemplateDialog::Naming { name, .. } => name.selected_text(),
                TemplateDialog::Choosing { .. } => None,
            })
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
        else {
            return;
        };
        let _ = diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
        if !self.set_clipboard(text) {
            if let Some(TemplateDialog::Naming { error, .. }) = self.template_dialog.as_mut() {
                *error = Some(Notice::navigation_text(
                    "notice.template_clipboard_unavailable",
                ));
            }
        }
    }

    pub(super) fn cut_template_name(&mut self) {
        let Some(text) = self
            .template_dialog
            .as_ref()
            .and_then(|dialog| match dialog {
                TemplateDialog::Naming { name, .. } => name.selected_text(),
                TemplateDialog::Choosing { .. } => None,
            })
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
        else {
            return;
        };
        let bytes = text.len();
        if !self.set_clipboard(text) {
            if let Some(TemplateDialog::Naming { error, .. }) = self.template_dialog.as_mut() {
                *error = Some(Notice::navigation_text(
                    "notice.template_clipboard_unavailable",
                ));
            }
            return;
        }
        if let Some(TemplateDialog::Naming {
            name,
            history,
            error,
            ..
        }) = self.template_dialog.as_mut()
        {
            match history.try_take_selection(name) {
                Ok(_) => {
                    *error = None;
                    self.restart_caret();
                    let _ = diagnostic_line(format!("mutator_clipboard_cut bytes={bytes}\n"));
                }
                Err(problem) => {
                    *error = Some(Notice::navigation_detail(
                        "notice.template_name_cut",
                        format!("{problem:#}"),
                    ));
                    self.frames.invalidate();
                }
            }
        }
    }

    pub(super) fn undo_template_name(&mut self, redo: bool) {
        let Some(TemplateDialog::Naming {
            name,
            history,
            error,
            ..
        }) = self.template_dialog.as_mut()
        else {
            return;
        };
        let outcome = if redo {
            history.try_redo(name)
        } else {
            history.try_undo(name)
        };
        match outcome {
            Ok(true) => {
                *error = None;
                self.restart_caret();
            }
            Ok(false) => {}
            Err(problem) => {
                *error = Some(Notice::navigation_detail(
                    if redo {
                        "notice.template_name_redo"
                    } else {
                        "notice.template_name_undo"
                    },
                    format!("{problem:#}"),
                ));
                self.frames.invalidate();
            }
        }
    }

    pub(super) fn paste_template_name(&mut self) {
        if let Some(text) = self.owned_clipboard_text() {
            self.insert_template_name(&text);
            return;
        }
        let Some(target) = self
            .template_dialog
            .as_ref()
            .and_then(|dialog| match dialog {
                TemplateDialog::Naming { paste_target, .. } => Some(paste_target.clone()),
                TemplateDialog::Choosing { .. } => None,
            })
        else {
            return;
        };
        if let Err(PanelPasteRefusal::Reported(message)) = self.request_panel_clipboard_text(
            "mutator-template-name-clipboard-reader",
            "template name",
            &target,
        ) {
            if let Some(TemplateDialog::Naming { error, .. }) = self.template_dialog.as_mut() {
                *error = Some(message);
            }
            self.frames.invalidate();
        }
    }

    pub(super) fn handle_rename_key(&mut self, event: KeyEvent) {
        let command = mutator_text_field_command(event.keysym, self.modifiers);
        match event.keysym {
            Keysym::Return | Keysym::KP_Enter | Keysym::F2 => self.commit_chat_rename(),
            _ if matches!(command, Some(TextFieldCommand::Edit(_))) => {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                if let Some(rename) = self.rename.as_mut() {
                    let index = rename.index;
                    if let Err(error) = rename.history.try_apply(&mut rename.editor, edit) {
                        self.report_chat_failure(
                            index,
                            format!(
                                "Editing was refused because Mutator could not reserve rename undo state: {error:#}"
                            ),
                        );
                        self.frames.invalidate();
                        return;
                    }
                    self.restart_caret();
                }
            }
            _ if command == Some(TextFieldCommand::Copy) => self.copy_rename_selection(),
            _ if command == Some(TextFieldCommand::Cut) => self.cut_rename_selection(),
            _ if command == Some(TextFieldCommand::Paste) => self.paste_clipboard(),
            _ if command == Some(TextFieldCommand::Undo) => self.undo_rename(),
            _ if command == Some(TextFieldCommand::Redo) => self.redo_rename(),
            _ if !self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo => {
                let Some(text) = event.utf8 else {
                    return;
                };
                let inserted_bytes = text
                    .chars()
                    .filter(|character| !character.is_control())
                    .map(char::len_utf8)
                    .sum();
                let Some(rename) = self.rename.as_mut() else {
                    return;
                };
                let index = rename.index;
                if editor_bytes_after_replacement(&rename.editor, inserted_bytes)
                    > MAX_CHAT_RENAME_BYTES
                {
                    self.report_chat_failure(index, CHAT_NAME_TOO_LONG_TYPED.to_owned());
                    self.frames.invalidate();
                    return;
                }
                let before_editor = match rename.editor.try_clone() {
                    Ok(editor) => editor,
                    Err(error) => {
                        self.report_chat_failure(index, format!(
                            "Typing was refused because Mutator could not reserve rename rollback state: {error}"
                        ));
                        self.frames.invalidate();
                        return;
                    }
                };
                let before_history = match rename.history.try_clone() {
                    Ok(history) => history,
                    Err(error) => {
                        self.report_chat_failure(index, format!(
                            "Typing was refused because Mutator could not reserve rename rollback state: {error:#}"
                        ));
                        self.frames.invalidate();
                        return;
                    }
                };
                for character in text.chars().filter(|character| !character.is_control()) {
                    if let Err(error) = rename.history.try_insert(&mut rename.editor, character) {
                        rename.editor = before_editor;
                        rename.history = before_history;
                        self.report_chat_failure(index, format!(
                            "Typing was refused because Mutator could not reserve rename undo state: {error:#}"
                        ));
                        self.frames.invalidate();
                        return;
                    }
                }
                self.restart_caret();
            }
            _ => {}
        }
    }

    pub(super) fn undo_rename(&mut self) {
        if let Some(rename) = self.rename.as_mut() {
            let index = rename.index;
            match rename.history.try_undo(&mut rename.editor) {
                Ok(true) => self.restart_caret(),
                Ok(false) => {}
                Err(error) => {
                    self.report_chat_failure(index, format!(
                        "Undo was refused because Mutator could not reserve rename redo state: {error:#}"
                    ));
                    self.frames.invalidate();
                }
            }
        }
    }

    pub(super) fn redo_rename(&mut self) {
        if let Some(rename) = self.rename.as_mut() {
            let index = rename.index;
            match rename.history.try_redo(&mut rename.editor) {
                Ok(true) => self.restart_caret(),
                Ok(false) => {}
                Err(error) => {
                    self.report_chat_failure(index, format!(
                        "Redo was refused because Mutator could not reserve rename undo state: {error:#}"
                    ));
                    self.frames.invalidate();
                }
            }
        }
    }

    pub(super) fn copy_rename_selection(&mut self) {
        let Some(text) = self
            .rename
            .as_ref()
            .and_then(|rename| rename.editor.selected_text())
            .map(str::to_owned)
        else {
            return;
        };
        let _ = diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
        self.set_clipboard(text);
    }

    /// Like [`Self::cut_selection`], the text leaves the field only once the
    /// clipboard has taken it.
    pub(super) fn cut_rename_selection(&mut self) {
        let Some(text) = self
            .rename
            .as_ref()
            .and_then(|rename| rename.editor.selected_text())
            .map(str::to_owned)
        else {
            return;
        };
        let bytes = text.len();
        if !self.set_clipboard(text) {
            return;
        }
        let _ = diagnostic_line(format!("mutator_clipboard_cut bytes={bytes}\n"));
        if let Some(rename) = self.rename.as_mut() {
            let index = rename.index;
            if let Err(error) = rename.history.try_take_selection(&mut rename.editor) {
                let refusal = format!(
                    "Cut was refused because Mutator could not reserve rename undo state: {error:#}"
                );
                self.report_chat_failure(index, refusal);
                self.frames.invalidate();
                return;
            }
        }
        self.restart_caret();
    }

    pub(super) fn submit_input(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        if matches!(
            self.chats[index].shared.liveness,
            SharedLiveness::NewChatFailed { .. }
        ) {
            self.retry_provisional_chat(index);
            return;
        }
        if self
            .pending_attachment_chats
            .contains(self.chats[index].identity())
        {
            self.report_chat_failure(
                index,
                "Wait for the attachment to finish saving before sending this message.".to_owned(),
            );
            self.frames.invalidate();
            return;
        }
        if self.chats[index].prepared_deferred {
            self.report_chat_failure(
                index,
                "This chat's saved opening could not be read. Nothing was sent or replaced; reopen the chat to try again."
                    .to_owned(),
            );
            self.frames.invalidate();
            return;
        }
        // Every rich mark standing in the draft becomes the plain text it
        // names — an attachment path, widget description, or durable chat
        // link — so the conversation and agent receive no private UI object.
        let text = match self.chats[index].chat.try_draft_message() {
            Ok(text) => text,
            Err(error) => {
                self.report_chat_failure(
                    index,
                    format!(
                        "The message remains unsent and editable: {error:#}. Press Enter to retry."
                    ),
                );
                self.frames.invalidate();
                return;
            }
        };
        let linked = self.chats[index].chat.draft_chat_links();
        let step = self.chats[index].enter_step();
        if !text.is_empty() && matches!(step, EnterStep::Prepare | EnterStep::Send) {
            let identity = self.chats[index].identity().to_owned();
            self.record_person_links(&identity, linked, &text);
        }
        match step {
            // Messages written before a conversation starts are staged into its pending opening
            // rather than sent on Enter, so they can be reviewed and appended to.
            EnterStep::Prepare => {
                if !text.is_empty() {
                    self.prime_draft_thumbnails(index);
                    self.follow_newest_if_at_bottom(index);
                    // A line the person adds to a coordinator's child before
                    // it started makes it theirs as much as a message does.
                    self.note_person_wrote_to_child(index);
                    self.note_person_wrote_to_chat(index);
                    self.prepare_message(index, text);
                }
            }
            EnterStep::Start => {
                self.follow_newest_if_at_bottom(index);
                self.start_prepared_conversation(index);
            }
            EnterStep::Send => {
                if !text.is_empty() {
                    self.prime_draft_thumbnails(index);
                    self.follow_newest_if_at_bottom(index);
                    // Whatever the person writes into a repair chat the
                    // flake hunt runs by itself, or into a coordinator's
                    // child, makes it theirs, for good.
                    self.note_person_wrote_to_chat(index);
                    self.note_person_wrote_to_child(index);
                    self.send_message_from_editor(index, text);
                }
            }
        }
    }

    /// Whether the chat at `index` is already shown at the very bottom of its
    /// conversation, with no unread history or overflow below the viewport.
    fn transcript_is_at_bottom(&self, index: usize) -> bool {
        let Some(entry) = self.chats.get(index) else {
            return false;
        };
        let chat = &entry.chat;
        let TranscriptScroll::Held { message, .. } = chat.scroll else {
            return true;
        };
        if chat.history_request.is_some()
            || transcript_projection_is_behind(&entry.shared, &chat.core)
        {
            return false;
        }
        if let Some(window) = &chat.history_window {
            if window.next().is_some()
                || window.horizon < entry.shared.tail.committed_position
                || window.total < chat.core.transcript_messages_total
            {
                return false;
            }
        }
        if let Some((base, held)) = &chat.history_waiting_view {
            if base.saturating_add(held.len())
                != chat
                    .core
                    .transcript_base
                    .saturating_add(chat.core.messages.len())
                || held.last() != chat.core.messages.last()
            {
                return false;
            }
        }
        if self.active_chat == Some(index) && !self.multi_selection_shown() {
            let layout = layout_transcript(
                &self.font,
                chat,
                self.sidebar_width,
                self.transcript_width(),
                self.question_transcript_height(),
                self.transcript_top(),
                self.thinking_step.is_some(),
                chat_background_tasks_block(entry),
                self.field_rows(),
                self.scale,
            );
            message >= layout.base && layout.offset_from_end(chat.scroll) == 0
        } else if let Some((density, pane)) = self.chat_pane(index) {
            with_pane_density(density, || {
                let layout = self.pane_transcript_layout(&pane);
                message >= layout.base && layout.offset_from_end(chat.scroll) == 0
            })
        } else {
            false
        }
    }

    pub(super) fn follow_newest_if_at_bottom(&mut self, index: usize) {
        if self.transcript_is_at_bottom(index) {
            self.chats[index].chat.follow_newest_after_reader_action();
        }
    }

    /// Carry already-decoded draft miniatures into the recomputable
    /// transcript cache before clearing the field. The sent text has already
    /// been resolved above and retains only each item's plain expansion.
    pub(super) fn prime_draft_thumbnails(&mut self, index: usize) {
        let chat = &self.chats[index].chat;
        let draft = chat.input.text();
        let mut cache = chat.picture_cache.borrow_mut();
        for picture in chat.pictures.iter().filter(|picture| {
            picture.video && draft.contains(picture.mark) && !picture.path.as_os_str().is_empty()
        }) {
            cache.prime(
                &picture.path,
                DrawnPicture {
                    width: picture.width,
                    height: picture.height,
                    image: picture.image.clone(),
                },
            );
        }
    }

    /// Sends one message and returns whether it was accepted; `false` means the agent is gone or
    /// transport broke, halting any remaining prepared opening until resolved.
    #[cfg(test)]
    pub(super) fn send_message(&mut self, index: usize, text: String) -> bool {
        self.send_message_with_origin(index, text, false)
    }

    fn send_message_from_editor(&mut self, index: usize, text: String) -> bool {
        self.send_message_with_origin(index, text, true)
    }

    fn send_message_with_origin(
        &mut self,
        index: usize,
        text: String,
        editor_origin: bool,
    ) -> bool {
        if let Some(resolved) =
            self.resolve_unknown_dispatch_command_with_origin(index, &text, editor_origin)
        {
            return resolved;
        }
        self.submit_shared_input(index, text)
    }

    /// Forwards a `/dispatch` decision to the chat host, where a bare verb targets the single
    /// paused operation and an optional ID must match it; syntax and state rules live in the host.
    pub(super) fn resolve_unknown_dispatch_command(
        &mut self,
        index: usize,
        text: &str,
    ) -> Option<bool> {
        self.resolve_unknown_dispatch_command_with_origin(index, text, false)
    }

    fn resolve_unknown_dispatch_command_with_origin(
        &mut self,
        index: usize,
        text: &str,
        editor_origin: bool,
    ) -> Option<bool> {
        if !text.trim().starts_with("/dispatch ") {
            return None;
        }
        let shared = &self.chats[index].shared;
        shared.host.as_ref()?;
        Some(
            match self.request_private_chat_host_with_origin(
                index,
                ChatHostWireCommand::Dispatch {
                    text: text.trim().to_owned(),
                },
                editor_origin,
            ) {
                Ok(()) => {
                    self.frames.invalidate();
                    true
                }
                Err(error) => {
                    self.report_chat_failure(
                        index,
                        format!("The dispatch decision remains in the field: {error:#}"),
                    );
                    self.frames.invalidate();
                    false
                }
            },
        )
    }

    /// Stages the draft into the chat's durable prepared opening without sending it, persisted
    /// beside the chat log across restarts. Failed durable writes keep the draft in the field, and
    /// completion clears only the exact submitted draft.
    pub(super) fn prepare_message(&mut self, index: usize, text: String) {
        let projection = match self.chats[index].chat.draft_content_snapshot() {
            Ok(projection) => projection,
            Err(error) => {
                self.report_chat_failure(index, format!("The opening remains unsaved in its field: {error:#}. Press Enter to retry."));
                return;
            }
        };
        let revision = self.chats[index].chat.draft_revision.get();
        self.prepare_text(index, text, Some((revision, projection)), None);
    }

    /// Shared text owns no part of the destination's private editor.
    pub(super) fn prepare_shared_text_keeping_draft(
        &mut self,
        index: usize,
        text: String,
        attempt: uuid::Uuid,
    ) -> super::broadcast::PreparationAdmission {
        self.prepare_text(index, text, None, Some(attempt))
    }

    fn prepare_text(
        &mut self,
        index: usize,
        text: String,
        private_projection: Option<(u64, crate::DraftContentSnapshot)>,
        broadcast_attempt: Option<uuid::Uuid>,
    ) -> super::broadcast::PreparationAdmission {
        use super::broadcast::{PreparationAdmission, PreparationCompletion};
        let identity = self.chats[index].identity().to_owned();
        if self
            .workers
            .filesystem
            .pending(&format!("prepared:{identity}"))
        {
            return PreparationAdmission::Deferred;
        }
        if self.chats[index].prepared_deferred {
            self.report_chat_failure(index,
                "This chat's complete prepared opening is still preserved on disk and has not been loaded safely. The new text remains in the field and nothing was replaced.".to_owned());
            self.frames.invalidate();
            return PreparationAdmission::Refused;
        }
        let held = &self.chats[index].chat;
        let copy = (|| -> Result<Vec<String>> {
            let mut prepared = Vec::new();
            prepared
                .try_reserve(held.prepared.len() + 1)
                .context("reserve saved opening messages")?;
            for message in &held.prepared {
                let mut copied = String::new();
                copied
                    .try_reserve_exact(message.len())
                    .context("reserve saved opening text")?;
                copied.push_str(message);
                prepared.push(copied);
            }
            Ok(prepared)
        })();
        let mut prepared = match copy {
            Ok(prepared) => prepared,
            Err(error) => {
                self.report_chat_failure(index, format!("The opening remains unsaved in its field: {error:#}. Press Enter to retry."));
                self.frames.invalidate();
                return PreparationAdmission::Refused;
            }
        };
        prepared.push(text);
        let store = self.chat_store.clone();
        let target = identity.clone();
        let completion_identity = identity.clone();
        let queued = self.filesystem(
            format!("prepared:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving opening…"),
            move || -> Result<Vec<String>> {
                store.write_chat_prepared(&target, &prepared)?;
                Ok(prepared)
            },
            move |window, result| {
                let index = window.chats.iter().position(|entry| entry.identity() == completion_identity);
                let completion = match result {
                    Ok(prepared) => {
                        let _ = diagnostic_line(format!("mutator_chat_prepared chat={completion_identity} messages={} bytes={}\n",
                            prepared.len(), prepared.iter().map(String::len).sum::<usize>()));
                        if let Some(index) = index {
                            let entry = &mut window.chats[index];
                            entry.chat.prepared_unstored = false;
                            if !entry.chat.has_spoken() {
                                entry.chat.prepared = prepared;
                                entry.chat.bump_sidecar_revision();
                                if private_projection.as_ref().is_some_and(|(revision, projection)|
                                    *revision == entry.chat.draft_revision.get()
                                        && entry.chat.matches_draft_content(projection)) {
                                    entry.chat.clear_draft();
                                }
                            }
                        }
                        PreparationCompletion::Durable
                    }
                    Err(error) => {
                        if let Some(index) = index {
                            window.report_chat_failure(index, format!(
                                "This message could not be stored as part of the opening, so it remains in the field and nothing was moved: {error:#}"));
                        }
                        PreparationCompletion::Failed
                    }
                };
                if let Some(attempt) = broadcast_attempt {
                    window.finish_broadcast_preparation(attempt, &completion_identity, completion);
                }
                window.frames.invalidate();
                window.restart_caret();
            },
        );
        match queued {
            Ok(true) => PreparationAdmission::Queued,
            Ok(false) => PreparationAdmission::Deferred,
            Err(error) => {
                self.report_chat_failure(
                    index,
                    format!("The opening remains in its field: {error:#}. Press Enter to retry."),
                );
                self.frames.invalidate();
                PreparationAdmission::Refused
            }
        }
    }

    /// The Start button under an opening: what Enter in an empty message field does. A draft
    /// standing in the field is not part of the opening, so it stays there unsent.
    pub(super) fn start_prepared_opening(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        if !self.chats[index].chat.opening_awaits_start() {
            return;
        }
        if matches!(
            self.chats[index].shared.liveness,
            SharedLiveness::NewChatFailed { .. }
        ) {
            self.retry_provisional_chat(index);
            return;
        }
        self.follow_newest_if_at_bottom(index);
        self.start_prepared_conversation(index);
    }

    /// The prepared message standing as `block`, while it can still be taken back. A message
    /// still being saved is refused: its completion would put back what was removed meanwhile.
    fn prepared_message_to_take(&mut self, block: usize) -> Option<(usize, usize)> {
        let index = self.active_chat?;
        let message = self.prepared_message_of_block(block)?;
        let identity = self.chats[index].identity();
        if self
            .workers
            .filesystem
            .pending(&format!("prepared:{identity}"))
        {
            self.notice = Some(crate::ui::view::panels_localization::notice(
                "prepared.still_saving",
                &[],
                None,
            ));
            self.frames.invalidate();
            return None;
        }
        (message < self.chats[index].chat.prepared.len()).then_some((index, message))
    }

    fn remove_prepared_message(&mut self, index: usize, message: usize) {
        // Taking a line out of a coordinator's child or an automatic repair
        // before it starts makes it the person's, as adding one does.
        self.note_person_wrote_to_child(index);
        self.note_person_wrote_to_chat(index);
        self.chats[index].chat.prepared.remove(message);
        self.store_prepared_messages(index);
        self.frames.invalidate();
    }

    pub(super) fn delete_prepared_message(&mut self, block: usize) {
        if let Some((index, message)) = self.prepared_message_to_take(block) {
            self.remove_prepared_message(index, message);
        }
    }

    /// Take a prepared message back into the message field. What the field already holds stays
    /// below it, and the bubble goes only once its whole text stands in the field.
    pub(super) fn edit_prepared_message(&mut self, block: usize) {
        let Some((index, message)) = self.prepared_message_to_take(block) else {
            return;
        };
        let Some(before) = self.begin_projection_mutation(index, "Edit message") else {
            return;
        };
        let chat = &mut self.chats[index].chat;
        let text = &chat.prepared[message];
        let caret = text.len();
        let placed = if chat.input.text().trim().is_empty() {
            chat.input.select_all();
            chat.input_history.try_paste(&mut chat.input, text)
        } else {
            chat.input.move_to_start(false);
            chat.input_history
                .try_paste(&mut chat.input, &format!("{text}\n\n"))
        };
        if let Err(error) = placed {
            self.abort_projection_mutation(index, before, "Edit message", error);
            return;
        }
        chat.input.place_caret(caret, false);
        if self.finish_projection_mutation(index, before, "Edit message") {
            self.remove_prepared_message(index, message);
            self.restart_caret();
        }
    }

    /// Hosted fan-out waits until the final request is durably retired so replaying a lost
    /// acceptance cannot fan out twice.
    pub(super) fn start_prepared_conversation(
        &mut self,
        index: usize,
    ) -> super::children::PreparedStartAdmission {
        self.start_prepared_conversation_for_child(index, None)
    }

    pub(super) fn start_prepared_conversation_for_child(
        &mut self,
        index: usize,
        obligation: Option<&crate::ChildStartObligation>,
    ) -> super::children::PreparedStartAdmission {
        let identity = self.chats[index].identity().to_owned();
        if self
            .workers
            .filesystem
            .pending(&format!("prepared:{identity}"))
            || self
                .workers
                .filesystem
                .pending(&format!("fleet:{identity}"))
            || self
                .workers
                .filesystem
                .pending(&format!("start-accounts:{identity}"))
        {
            // The pending header explains why this press waits. Nothing has
            // been removed from the field or sent to the host yet.
            return super::children::PreparedStartAdmission::Deferred;
        }
        if matches!(
            self.chats[index].shared.liveness,
            SharedLiveness::PreparedChatPending { .. }
        ) {
            self.notice = Some(Notice::navigation_text(
                "notice.this_requested_chat_is_still_being_prepared_it_w_9b5cea",
            ));
            self.frames.invalidate();
            return super::children::PreparedStartAdmission::Deferred;
        }
        // A chat made from a wishlist entry stands open with its opening
        // while this window saves it, and keeps that opening until it can go.
        if matches!(
            self.chats[index].shared.liveness,
            SharedLiveness::NewChatPending
        ) {
            self.notice = Some(Notice::navigation_text(
                "notice.this_chat_is_still_being_saved_it_will_accept_it_530bf5",
            ));
            self.frames.invalidate();
            return super::children::PreparedStartAdmission::Deferred;
        }
        let current = obligation
            .map(|record| record.agent)
            .unwrap_or(self.chats[index].chat.agent);
        let selected = if obligation.is_some() {
            PreparedFleet::default()
        } else {
            self.chats[index].chat.fleet_to_send()
        };
        let Some((agent, fleet)) = selected.with_origin(current) else {
            self.report_chat_failure(index, PREPARED_WITHOUT_MODEL.to_owned());
            self.frames.invalidate();
            return super::children::PreparedStartAdmission::Refused;
        };
        let prepared = self.chats[index].chat.prepared.clone();
        let _ = diagnostic_line(format!(
            "mutator_chat_prepared_sent chat={identity} messages={} chats={} models={}\n",
            prepared.len(),
            selected.total(),
            selected.diagnostic(current)
        ));
        let mixed = agent.is_mixed();
        let Some((first, mut opening)) =
            begin_pending_shared_opening(prepared, mixed, &fleet, agent)
        else {
            return super::children::PreparedStartAdmission::Deferred;
        };
        opening.child_start = obligation.map(|record| record.request_id.clone());
        if self.submit_shared_text(
            index,
            first,
            Some(opening),
            &mut None,
            true,
            obligation.map(|record| record.request_id.clone()),
        ) {
            super::children::PreparedStartAdmission::Admitted
        } else {
            super::children::PreparedStartAdmission::Refused
        }
    }

    /// Starts fan-out copies sequentially (origin's model first, then added models so failures
    /// truncate the tail), keeping focus on the origin and grouping all chats under the origin's ID
    /// when >1 starts. Each copy's worktrees fork from a single up-front snapshot of the origin's
    /// commit (not canonical HEAD) so origin commits during startup cannot race.
    pub(super) fn start_opening_copies(
        &mut self,
        index: usize,
        prepared: &[String],
        origin_agent: ChatAgent,
        fleet: &PreparedFleet,
    ) {
        let origin = self.chats[index].identity().to_owned();
        let owed = fleet.copies(origin_agent);
        let copies = owed.iter().map(|entry| entry.chats).sum::<usize>();
        if copies == 0 {
            return;
        }
        self.join_chat_group(index, &origin);
        let shared = &self.chats[index].shared;
        let branch = shared.branch.clone();
        let base_branch = shared.base_branch.clone();
        let base_oid = shared.base_oid.clone();
        let root = self.project_root.clone();
        let store = self.chat_store.clone();
        let prepared = prepared.to_vec();
        let start_accounts = self.chats[index].chat.start_accounts.clone();
        let first_id = self.next_chat_id;
        let target = origin.clone();
        let queued = self.filesystem(format!("copies:{origin}"), crate::frontend::filesystem::ProgressLabel::navigation("progress.Creating opening copies…"), move || {
            let mut created = Vec::new();
            let result = (|| -> Result<()> {
                ensure!(branch.starts_with(&format!("mutator/{target}/")), "the source branch does not belong to this chat");
                // A chat that never opened a worktree has no branch yet, and
                // its further chats start without a worktree as well.
                let start_oid = crate::existing_commit(&root, &format!("refs/heads/{branch}"))?;
                let app_starts = crate::app_worktree_starts(
                    &branch,
                    &store.read_chat_worktrees(&target)?.worktrees,
                )?;
                for fleet_entry in owed {
                    for _ in 0..fleet_entry.chats {
                        let id = first_id.saturating_add(created.len() as u64);
                        let workspace = ChatWorkspace::create_forked(&root, id, start_oid.as_deref(), &base_branch, &base_oid, &app_starts)?;
                        let (messages, bundle) = duplicate_chat_attachments_for_messages(&store, &target, &workspace.identity, &prepared)?;
                        let mut entry = super::filesystem::create_retained_chat(&store, fleet_entry.agent, id, workspace, None, Some(bundle))?;
                        let group_problem = store.write_chat_group(entry.identity(), &target).err();
                        // A copy starts on the account its own model was set
                        // to, written before its opening can reach its host.
                        let accounts = fleet_entry.agent.model().map(|model| start_accounts.only(model)).unwrap_or_default();
                        entry.chat.start_accounts = accounts.clone();
                        let accounts_problem = store.write_chat_start_accounts(entry.identity(), &accounts).err();
                        let opening_problem = store.write_chat_prepared(entry.identity(), &messages).err();
                        entry.chat.group = Some(target.clone());
                        entry.chat.prepared_unstored = opening_problem.is_some();
                        entry.chat.prepared = messages;
                        let _ = diagnostic_line(format!(
                            "mutator_chat_opening_copied from={target} chat={} messages={} model={} start={start_oid}\n",
                            entry.identity(), entry.chat.prepared.len(), fleet_entry.agent.diagnostic_model(),
                            start_oid = start_oid.as_deref().unwrap_or("none"),
                        ));
                        let problem = opening_problem.or(group_problem).map(|error| format!("The chat was created, but its opening or group could not be stored: {error:#}"))
                            .or_else(|| accounts_problem.map(|error| format!("The chat was created, but the account chosen for it could not be stored, so it may start on whichever account the Mutator picks: {error:#}")));
                        created.push((entry, problem));
                    }
                }
                Ok(())
            })();
            (created, result)
        }, move |window, (created, result)| {
            let mut started = 0;
            let mut failure = result.err().map(|error| format!("{error:#}"));
            let mut submission_failed = false;
            for (entry, problem) in created {
                let agent = entry.chat.agent;
                let messages = entry.chat.prepared.clone();
                let Some(copy) = window.adopt_created_chat(entry, false, true) else {
                    failure = Some("the window reached its chat limit; the copies remain saved".to_owned());
                    submission_failed = true;
                    continue;
                };
                if let Some(problem) = problem { window.report_chat_failure(copy, problem); }
                if submission_failed { continue; }
                if let Some((first, opening)) = begin_pending_shared_opening(messages, agent.is_mixed(), &PreparedFleet::default(), agent) {
                    let mut refusal = None;
                    window.submit_shared_input_reporting(copy, first, Some(opening), &mut refusal);
                    if window.chats[copy].shared.pending_submission.is_none() {
                        failure = Some(refusal.unwrap_or_else(|| "a further chat could not durably admit its prepared opening".to_owned()));
                        submission_failed = true;
                        continue;
                    }
                }
                started += 1;
            }
            window.rearrange_chats(arrange_chats);
            window.store_chat_order();
            window.ensure_active_chat_visible();
            if let Some(error) = failure {
                if let Some(index) = window.chats.iter().position(|entry| entry.identity() == origin) {
                    window.report_chat_failure(index, format!("This task started in {} of the {} chats it was set to start: {error}", started + 1, copies + 1));
                }
            }
        });
        if matches!(queued, Ok(true)) {
            self.next_chat_id = self.next_chat_id.saturating_add(copies as u64);
        }
        self.disk_error(queued);
    }

    /// Make the shared store agree with the prepared messages this chat is
    /// showing. A store that refuses is recorded in the chat, and this window
    /// goes on holding what it is showing rather than giving it up.
    pub(super) fn store_prepared_messages(&mut self, index: usize) {
        self.chats[index].chat.prepared_unstored = true;
        self.chats[index].chat.bump_sidecar_revision();
        let identity = self.chats[index].identity().to_owned();
        let prepared = self.chats[index].chat.prepared.clone();
        let store = self.chat_store.clone();
        let target = identity.clone();
        let written = prepared.clone();
        let queued = self.filesystem(format!("prepared:{identity}"), crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving opening…"), move || store.write_chat_prepared(&target, &written), move |window, result| {
            let Some(index) = window.chats.iter().position(|entry| entry.identity() == identity) else { return; };
        match result {
            Ok(()) => {
                if window.chats[index].chat.prepared == prepared {
                    window.chats[index].chat.prepared_unstored = false;
                }
                if prepared.is_empty() && window.chats[index].chat.has_spoken() {
                    let _ = diagnostic_line(format!("mutator_chat_prepared_spent chat={identity}\n"));
                }
            },
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_chat_prepared_unstored chat={identity} reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                window.chats[index].chat.prepared_unstored = true;
                window.report_chat_failure(
                    index,
                    format!(
                        "This chat's prepared messages could not be stored with it, so closing this \
                         window loses them: {error:#}"
                    ),
                );
            }
        }
        });
        self.disk_error(queued);
    }

    /// Adjusts the fleet count for one model on a pending opening and persists it; out-of-range
    /// steps are no-ops, and stepping below an added model's last chat removes that model.
    pub(super) fn step_prepared_fleet(&mut self, line: usize, step: StartsStep) {
        let Some(index) = self.active_chat else {
            return;
        };
        if !self.chats[index].chat.opening_awaits_start() {
            return;
        }
        let mut fleet = self.chats[index].chat.fleet.sanitized();
        if !fleet.step(line, step) {
            return;
        }
        self.chats[index].chat.fleet = fleet;
        self.store_prepared_fleet(index);
        self.frames.invalidate();
    }

    /// Adds one chat for `agent` to the pending opening and persists it; hitting the per-model cap
    /// reports a notice rather than silently ignoring the click because capped tiles look identical
    /// to available ones.
    pub(super) fn add_prepared_fleet_model(&mut self, index: usize, agent: ChatAgent) {
        if !self.chats[index].chat.opening_awaits_start() {
            return;
        }
        let own = self.chats[index].chat.agent;
        let mut fleet = self.chats[index].chat.fleet.sanitized();
        if !fleet.add(agent, own) {
            let count = if fleet.may_add() {
                MAX_PREPARED_STARTS
            } else {
                MAX_PREPARED_FLEET_CHATS
            }
            .to_string();
            let model = agent.full_label();
            let arguments = [("count", count.as_str()), ("model", model.as_str())];
            self.notice = Some(Notice::navigation(
                if fleet.may_add() {
                    "notice.model_fleet_full"
                } else {
                    "notice.fleet_full"
                },
                &arguments[..if fleet.may_add() { 2 } else { 1 }],
                None,
            ));
            self.frames.invalidate();
            return;
        }
        self.chats[index].chat.fleet = fleet;
        self.store_prepared_fleet(index);
        self.frames.invalidate();
    }

    /// Persists the pending opening's fleet to the shared store; on failure, marks the chat
    /// unstored and retains local UI state.
    pub(super) fn store_prepared_fleet(&mut self, index: usize) {
        self.chats[index].chat.fleet_unstored = true;
        self.chats[index].chat.bump_sidecar_revision();
        let identity = self.chats[index].identity().to_owned();
        let agent = self.chats[index].chat.agent;
        let fleet = self.chats[index].chat.fleet.clone();
        let store = self.chat_store.clone();
        let target = identity.clone();
        let written = fleet.clone();
        let queued = self.filesystem(
            format!("fleet:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving opening…"),
            move || store.write_chat_fleet(&target, &written),
            move |window, result| {
                let Some(index) = window
                    .chats
                    .iter()
                    .position(|entry| entry.identity() == identity)
                else {
                    return;
                };
                match result {
                    Ok(()) => {
                        let _ = diagnostic_line(format!(
                            "mutator_chat_starts chat={identity} chats={} models={}\n",
                            fleet.total(),
                            fleet.diagnostic(agent)
                        ));
                        if window.chats[index].chat.fleet == fleet {
                            window.chats[index].chat.fleet_unstored = false;
                        }
                    }
                    Err(error) => {
                        let _ = diagnostic_line(format!(
                            "mutator_chat_starts_unstored chat={identity} reason={}\n",
                            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                        ));
                        window.chats[index].chat.fleet_unstored = true;
                        window.report_chat_failure(
                            index,
                            format!(
                        "This opening still starts {}, but that could not be stored with the chat, \
                         so closing this window forgets it: {error:#}",
                        starts_label(fleet.total())
                    ),
                        );
                    }
                }
            },
        );
        self.disk_error(queued);
    }

    /// Sets or clears (`None` = Mutator auto-choice) the startup account for `model` on a pending
    /// opening and persists it; ignored once the opening has started.
    pub(super) fn choose_prepared_start_account(
        &mut self,
        chat: &str,
        model: AgentModel,
        account: Option<String>,
    ) {
        let Some(index) = self.chats.iter().position(|entry| entry.identity() == chat) else {
            return;
        };
        if !self.chats[index].chat.opening_awaits_start() {
            return;
        }
        if !self.chats[index].chat.start_accounts.choose(model, account) {
            return;
        }
        self.store_start_accounts(index);
        self.frames.invalidate();
    }

    /// Make the shared store agree with the accounts this chat's opening is
    /// set to start its models on, keeping what this window shows when the
    /// store refuses, exactly as [`Self::store_prepared_fleet`] does.
    pub(super) fn store_start_accounts(&mut self, index: usize) {
        self.chats[index].chat.start_accounts_unstored = true;
        self.chats[index].chat.bump_sidecar_revision();
        let identity = self.chats[index].identity().to_owned();
        let accounts = self.chats[index].chat.start_accounts.clone();
        let store = self.chat_store.clone();
        let target = identity.clone();
        let written = accounts.clone();
        let queued = self.filesystem(
            format!("start-accounts:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving opening…"),
            move || store.write_chat_start_accounts(&target, &written),
            move |window, result| {
                let Some(index) = window
                    .chats
                    .iter()
                    .position(|entry| entry.identity() == identity)
                else {
                    return;
                };
                match result {
                    Ok(()) => {
                        // Which account was chosen stays out of the record:
                        // only how many models have one.
                        let _ = diagnostic_line(format!(
                            "mutator_chat_start_accounts chat={identity} chosen={}\n",
                            accounts.accounts.len()
                        ));
                        if window.chats[index].chat.start_accounts == accounts {
                            window.chats[index].chat.start_accounts_unstored = false;
                        }
                    }
                    Err(error) => {
                        let _ = diagnostic_line(format!(
                            "mutator_chat_start_accounts_unstored chat={identity} reason={}\n",
                            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                        ));
                        window.chats[index].chat.start_accounts_unstored = true;
                        window.report_chat_failure(
                            index,
                            format!(
                                "The account chosen for this opening could not be stored with the \
                                 chat, so it may start on whichever account the Mutator picks: \
                                 {error:#}"
                            ),
                        );
                    }
                }
            },
        );
        self.disk_error(queued);
    }

    /// Submits a draft to a chat owned by another window via the shared store, returning whether it
    /// was admitted. Admission clears the draft immediately (in-flight retries block newer sends
    /// and only a permanent refusal restores it).
    pub(super) fn submit_shared_input(&mut self, index: usize, text: String) -> bool {
        self.submit_shared_input_with_opening(index, text, None)
    }

    pub(super) fn submit_shared_input_with_opening(
        &mut self,
        index: usize,
        text: String,
        opening: Option<PendingSharedOpening>,
    ) -> bool {
        self.submit_shared_input_reporting(index, text, opening, &mut None)
    }

    /// Submits shared input and copies any refusal reason into `refusal` for caller-specific
    /// reporting, while still recording the refusal in the chat itself.
    pub(super) fn submit_shared_input_reporting(
        &mut self,
        index: usize,
        text: String,
        opening: Option<PendingSharedOpening>,
        refusal: &mut Option<String>,
    ) -> bool {
        self.submit_shared_text(index, text, opening, refusal, true, None)
    }

    /// Admits `text` from a multi-chat shared input field without clearing `index`'s own private
    /// draft.
    pub(super) fn submit_shared_text_keeping_draft(
        &mut self,
        index: usize,
        text: String,
        refusal: &mut Option<String>,
    ) -> bool {
        self.submit_shared_text(index, text, None, refusal, false, None)
    }

    fn submit_shared_text(
        &mut self,
        index: usize,
        text: String,
        opening: Option<PendingSharedOpening>,
        refusal: &mut Option<String>,
        spends_draft: bool,
        requested_id: Option<String>,
    ) -> bool {
        // Sending to a chat that could not start is the person asking for it
        // again, so the message tries a start of its own.
        self.chats[index].shared.retry_refused_startup();
        let needs_host = self.chats[index].shared.host.is_none();
        if needs_host && self.guardian_hosts.is_none() {
            let reason =
                crate::ui::view::panels_localization::text("chat.start_unavailable").to_owned();
            *refusal = Some(reason.clone());
            self.report_chat_failure(index, reason);
            self.frames.invalidate();
            return false;
        }
        let personal_takeover = (self.chat_may_carry_hunt_claims(index)
            && (opening.is_none() || self.has_personal_opening(self.chats[index].identity())))
        .then(|| self.chats[index].identity().to_owned());
        let shared = &mut self.chats[index].shared;
        let identity = shared.identity.clone();
        if shared
            .pending_submission
            .as_ref()
            .is_some_and(|pending| pending.text != text || pending.opening != opening)
        {
            let reason = "An earlier message to this chat has not been confirmed yet. It stands at the end of the conversation and is still being sent; this one can go once that one has landed."
                .to_owned();
            *refusal = Some(reason.clone());
            self.report_chat_failure(index, reason);
            self.frames.invalidate();
            return false;
        }
        let existing_request_id = shared
            .pending_submission
            .as_ref()
            .filter(|pending| pending.text == text && pending.opening == opening)
            .map(|pending| pending.request_id.clone());
        let newly_admitted = existing_request_id.is_none();
        let ordinary = opening.is_none();
        let request_id = existing_request_id
            .or(requested_id)
            .unwrap_or_else(|| uuid::Uuid::new_v4().hyphenated().to_string());
        if newly_admitted {
            shared.pending_submission = Some(PendingSharedSubmission {
                personal_takeover,
                after_explicit_stop: shared.submission_stop_fence(),
                request_id: request_id.clone(),
                text: text.clone(),
                opening,
            });
            shared.pending_submission_in_flight = false;
            shared.pending_submission_retry.reset();
        }
        self.frames.invalidate();
        if newly_admitted {
            // Its checkpoint is what lets it go: write it whatever admitted
            // the message, a key, a terminal's start or a coordinator.
            self.readiness.drafts = true;
            let _ = diagnostic_line(format!(
                "mutator_durable_submit_admitted chat={identity} request={request_id}\n"
            ));
            // Clear ordinary drafts immediately on admission so in-flight text cannot be
            // double-sent while queued/retrying; permanent refusal restores the draft, whereas
            // prepared openings roll back separately.
            if ordinary && spends_draft {
                self.chats[index].chat.clear_draft();
            }
        }
        self.refresh_queued_projection(index);
        self.chats[index].shared.pending_submission.is_some()
    }

    pub(super) fn refresh_queued_projection(&mut self, index: usize) {
        let entry = &mut self.chats[index];
        if project_queued_messages(&entry.shared, &mut entry.chat) {
            self.frames.invalidate();
        }
    }

    /// Records failures in the chat transcript (via the isolated host when present) so later
    /// notices don't overwrite them; falls back to the window notice band when no host exists or
    /// the transcript is empty so a refusal never opens an unstarted chat.
    pub(crate) fn report_chat_failure(&mut self, index: usize, text: String) {
        self.workers.filesystem.close_requested = false;
        // Deduplicate against the last message so stuck polling retries do not repeatedly append
        // identical failures to the persisted transcript.
        if self.chats[index]
            .chat
            .messages
            .last()
            .is_some_and(|last| last.speaker == Speaker::Failure && last.text == text)
        {
            return;
        }
        // Transcript messages are only current while a chat is open; `shared.reported_failure`
        // bounds poll-retry duplicates for unopened chats too.
        if self.chats[index]
            .shared
            .reported_failure
            .as_ref()
            .is_some_and(|(last, at)| {
                *last == text
                    && seeddesk_core::clock::behaviour_since(*at) < CHAT_FAILURE_REPEAT_INTERVAL
            })
        {
            return;
        }
        self.chats[index].shared.reported_failure =
            Some((text.clone(), seeddesk_core::clock::behaviour()));
        // Keep refusals on empty transcripts (`transcript_messages_total == 0`) in the notice band
        // rather than making an ambiguous first-send retry failure the opening line of an unstarted
        // chat.
        if self.chats[index].chat.transcript_messages_total == 0 {
            self.notice = Some(Notice::raw(text));
            self.frames.invalidate();
            return;
        }
        // A complete re-read clears the cached revision, but an attached host
        // that already answered can still record a failure in its transcript.
        if self.chats[index].shared.host.is_some()
            && (self.chats[index].shared.host_revision > 0
                || self.chats[index].shared.host_snapshot_answered)
            && matches!(
                self.chats[index].shared.liveness,
                SharedLiveness::Live { .. }
            )
            && self
                .request_private_chat_host(
                    index,
                    ChatHostWireCommand::Failure { text: text.clone() },
                )
                .is_ok()
        {
            // Recording the failure changes the conversation, never the
            // place somebody was reading when it happened.
            self.frames.invalidate();
            return;
        }
        self.notice = Some(Notice::raw(text));
        self.frames.invalidate();
    }

    pub(super) fn queue_hosted_merge(&mut self, index: usize, source: MergeSource) {
        match self.request_private_chat_host(index, ChatHostWireCommand::Merge { source }) {
            Ok(()) => {}
            Err(error) => {
                self.report_chat_failure(index, format!("Could not queue the merge: {error:#}"));
            }
        }
        self.frames.invalidate();
    }
    /// Merges a commit in the chat's owning host (sole worktree/transcript writer and conflict
    /// resolver), resuming locally when no live incarnation answers. Dormant guardian forks take
    /// ~2s and would stall the Wayland socket, so startup is offloaded to the background worker and
    /// dispatched by the held-retry poll.
    pub(super) fn merge_into_chat(&mut self, index: usize, source: MergeSource) {
        self.notice = None;
        announce_frontend_hold_again(
            &mut self.chats[index].shared.pending_host_operations,
            FrontendHostOperationKind::Merge,
        );
        if !self.chat_operation_needs_local_resume(index) {
            self.queue_hosted_merge(index, source);
            return;
        }
        self.hold_whole_chat_operation_until_started(index, ChatHostWireCommand::Merge { source });
    }

    /// Record the ledger entry before admitting startup so an unqueued start still retries on poll.
    pub(super) fn hold_whole_chat_operation_until_started(
        &mut self,
        index: usize,
        command: ChatHostWireCommand,
    ) {
        let Some(kind) = frontend_host_operation_kind(&command) else {
            return;
        };
        if let Err(error) = hold_frontend_host_operation_until_started(
            &mut self.chats[index].shared.pending_host_operations,
            &command,
            seeddesk_core::clock::behaviour(),
        ) {
            self.report_chat_failure(
                index,
                format!(
                    "This {} could not be recorded, so nothing was done: {error:#}",
                    kind.description()
                ),
            );
            self.frames.invalidate();
            return;
        }
        if let Err(error) =
            self.start_chat_host(index, FrontendHostStartPurpose::WholeChatOperation(kind))
        {
            let _ = diagnostic_line(format!(
                "mutator_whole_chat_operation_start_deferred chat={} operation={} reason={}\n",
                self.chats[index].shared.identity,
                kind.diagnostic_name(),
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
            self.defer_held_whole_chat_operation(index, kind, &format!("{error:#}"));
            return;
        }
        self.frames.invalidate();
    }

    /// Backs off the startup-retry cadence for a held whole-chat operation after a failed start
    /// without discarding the operation itself, and reports the refusal once.
    pub(super) fn defer_held_whole_chat_operation(
        &mut self,
        index: usize,
        kind: FrontendHostOperationKind,
        detail: &str,
    ) {
        let delay = {
            let shared = &mut self.chats[index].shared;
            let Some(operation) = shared.pending_host_operations.get_mut(&kind) else {
                self.frames.invalidate();
                return;
            };
            operation.retry_failures = operation.retry_failures.saturating_add(1);
            let delay = shared_submission_retry_delay(operation.retry_failures);
            operation.next_retry = Some(seeddesk_core::clock::behaviour() + delay);
            delay
        };
        self.report_chat_failure(
            index,
            format!(
                "The held {} is still waiting while this chat comes back; trying again in {}. ({detail})",
                kind.description(),
                retry_delay_phrase(delay)
            ),
        );
        self.frames.invalidate();
    }

    pub(super) fn chat_operation_needs_local_resume(&self, index: usize) -> bool {
        let shared = &self.chats[index].shared;
        chat_operation_route(shared.host.is_some(), shared.owner_active, &shared.liveness)
            == ChatOperationRoute::ResumeLocally
    }

    pub(super) fn queue_hosted_to_mixed(&mut self, index: usize) {
        self.chats[index].chat.follow_newest_after_reader_action();
        if let Err(error) = self.request_private_chat_host(index, ChatHostWireCommand::ToMixed) {
            self.report_chat_failure(
                index,
                format!("Could not queue the conversion to a mixed chat: {error:#}"),
            );
        }
        self.frames.invalidate();
    }

    /// Converts a chat to mixed mode via its owning host (which owns the provider, transcript, and
    /// model sidecar) over the chat-control socket, or resumes locally when no live incarnation
    /// answers.
    pub(super) fn convert_chat_to_mixed(&mut self, index: usize) {
        self.notice = None;
        // Re-announce the pending hold when clicked again while the agent is busy so repeated
        // clicks do not appear ignored.
        announce_frontend_hold_again(
            &mut self.chats[index].shared.pending_host_operations,
            FrontendHostOperationKind::ToMixed,
        );
        if self.chats[index].chat.agent.is_mixed() {
            // Another window converted it while this menu stood open. Nothing
            // is wrong and nothing is left to do.
            self.notice = Some(Notice::navigation_text(
                "notice.that_chat_is_already_a_mixed_chat_d266c3",
            ));
            self.frames.invalidate();
            return;
        }
        if !self.chat_operation_needs_local_resume(index) {
            self.queue_hosted_to_mixed(index);
            return;
        }
        // Offload guardian host startup via held operation so forking and waiting for the host does
        // not block the window.
        self.chats[index].chat.follow_newest_after_reader_action();
        self.hold_whole_chat_operation_until_started(index, ChatHostWireCommand::ToMixed);
    }

    /// Writes a Mutator instruction to the transcript at write time (before delivery) and sends it
    /// to the chat's agent; in mixed chats it only records the message for whichever model next
    /// receives a turn.
    #[cfg(test)]
    pub(super) fn instruct_chat(&mut self, index: usize, text: String) {
        self.chats[index].chat.follow_newest_after_reader_action();
        let response =
            self.request_private_chat_host(index, ChatHostWireCommand::Instruction { text });
        if let Err(error) = response {
            self.report_chat_failure(
                index,
                format!("The Mutator's own message could not be queued for this chat: {error:#}"),
            );
        }
    }

    pub(super) fn convert_chat_to_solo(&mut self, index: usize, model: AgentModel) {
        self.notice = None;
        announce_frontend_hold_again(
            &mut self.chats[index].shared.pending_host_operations,
            FrontendHostOperationKind::ToSolo,
        );
        if !self.chats[index].chat.agent.is_mixed() {
            // Another window changed it while this menu stood open.
            self.notice = Some(Notice::navigation_text(
                if self.chats[index].chat.agent == ChatAgent::chosen(model) {
                    "notice.already_solo"
                } else {
                    "notice.no_longer_mixed"
                },
            ));
            self.frames.invalidate();
            return;
        }
        if !self.chat_operation_needs_local_resume(index) {
            self.queue_hosted_to_solo(index, model);
            return;
        }
        self.chats[index].chat.follow_newest_after_reader_action();
        self.hold_whole_chat_operation_until_started(index, ChatHostWireCommand::ToSolo { model });
    }

    pub(super) fn queue_hosted_to_solo(&mut self, index: usize, model: AgentModel) {
        self.chats[index].chat.follow_newest_after_reader_action();
        if let Err(error) =
            self.request_private_chat_host(index, ChatHostWireCommand::ToSolo { model })
        {
            self.report_chat_failure(
                index,
                format!("Could not queue the conversion to a solo chat: {error:#}"),
            );
        }
        self.frames.invalidate();
    }

    /// Whether the open chat is one every model answers, which is what puts
    /// the row of handover buttons above its message field and takes that
    /// band from its transcript.
    pub(super) fn active_chat_is_mixed(&self) -> bool {
        self.active_entry()
            .is_some_and(|entry| entry.chat.agent.is_mixed())
    }

    /// At most one of the ten models may hold a mixed chat's shared worktree at a time, so handover
    /// buttons dim while a turn, background task, or queued handover is active. Backend stalls
    /// (quota/auth/capacity/start failure) leave the worktree free
    /// (`ChatStatus::releases_the_worktree`) so buttons stay enabled to switch models.
    pub(super) fn handover_is_offered(&self) -> bool {
        self.active_entry()
            .is_some_and(|entry| entry.chat.agent.is_mixed())
            && self.handover_blocker().is_none()
    }

    /// Single source of truth for `handover_is_offered` and click-refusal notices, ensuring dimmed
    /// handover buttons always match the reported blocker reason.
    pub(super) fn handover_blocker(&self) -> Option<HandoverBlocker> {
        self.handover_blocker_at(self.active_chat?)
    }

    pub(super) fn handover_blocker_at(&self, index: usize) -> Option<HandoverBlocker> {
        let entry = self.chats.get(index)?;
        let shared = &entry.shared;
        if self
            .workers
            .filesystem
            .pending(&format!("handover:{}", entry.identity()))
        {
            return Some(HandoverBlocker::EarlierAction);
        }
        if pending_frontend_operation_blocks_handover(&shared.pending_host_operations) {
            return Some(HandoverBlocker::EarlierAction);
        }
        let action = shared_handover_action(
            shared.host.is_some(),
            shared.owner_active,
            &shared.liveness,
            entry.chat.status.releases_the_worktree()
                && entry.chat.background_tasks == 0
                && entry.chat.live_subordinate_agents == 0,
        );
        handover_blocker_for(
            action,
            shared.liveness.is_settling(),
            &entry.chat.status,
            entry.chat.background_tasks,
            entry.chat.live_subordinate_agents,
        )
    }

    /// Hands a mixed chat's next turn to `model` with all messages since it last spoke. Switching
    /// models replaces the previous model's process so only one owns the worktree; context survives
    /// in the backend and is resumed.
    pub(super) fn hand_turn_to_model(&mut self, model: AgentModel) {
        if self.multi_selection_shown() {
            self.hand_selected_chats_to_model(model);
            return;
        }
        let Some(index) = self.active_chat else {
            return;
        };
        if !self.chats[index].chat.agent.is_mixed() {
            return;
        }
        // Surface the blocker in the notice band on click so a dimmed button never looks like an
        // unresponsive window.
        if let Some(blocker) = self.handover_blocker() {
            self.notice = Some(crate::frontend::notice::handover_notice(
                blocker,
                &self.chats[index].chat.voice_label(),
                self.chats[index].chat.background_tasks,
                self.chats[index].chat.live_subordinate_agents,
            ));
            self.frames.invalidate();
            return;
        }
        self.follow_newest_if_at_bottom(index);
        if let Err(error) = self.begin_handover(index, model) {
            self.report_chat_failure(
                index,
                format!(
                    "{} could not be handed the turn: {error:#}",
                    model.full_label()
                ),
            );
        }
        self.frames.invalidate();
    }

    /// Reconcile durable owner state before admitting a foreign handover so only Stops observed
    /// after this read cancel the new UUID.
    pub(super) fn refresh_shared_owner_before_handover(&mut self, index: usize) -> Result<()> {
        if refresh_shared_owner_entry_before_handover(&self.chat_store, &mut self.chats[index])? {
            self.frames.invalidate();
        }
        Ok(())
    }

    pub(super) fn begin_handover(&mut self, index: usize, model: AgentModel) -> Result<()> {
        self.refresh_shared_owner_before_handover(index)?;
        let identity = self.chats[index].identity().to_owned();
        let store = self.chat_store.clone();
        let target = identity.clone();
        let expected_stop = self.chats[index].shared.observed_explicit_stop.clone();
        // Build prompt and feed boundary from one fresh durable read, never the render cache, since
        // Stop can retire a wait before tailing.
        self.filesystem_once(
            format!("handover:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Preparing handover…"),
            move || prepare_stored_handover(&store, &target, model),
            move |window, result| {
                let Some(index) = window
                    .chats
                    .iter()
                    .position(|entry| entry.identity() == identity)
                else {
                    return;
                };
                let result = result.and_then(|(handed, text)| {
                    window.refresh_shared_owner_before_handover(index)?;
                    if window.chats[index].shared.observed_explicit_stop != expected_stop {
                        return Ok(());
                    }
                    window.dispatch_handover(index, model, handed, text)
                });
                if let Err(error) = result {
                    window.report_chat_failure(
                        index,
                        format!(
                            "{} could not be handed the turn: {error:#}",
                            model.full_label()
                        ),
                    );
                }
            },
        )?;
        Ok(())
    }

    fn dispatch_handover(
        &mut self,
        index: usize,
        model: AgentModel,
        handed: usize,
        text: String,
    ) -> Result<()> {
        let command = ChatHostWireCommand::Handover {
            text,
            model,
            fed: handed,
        };
        let action = {
            let shared = &self.chats[index].shared;
            shared_handover_action(
                shared.host.is_some(),
                shared.owner_active,
                &shared.liveness,
                self.chats[index].chat.status.releases_the_worktree()
                    && self.chats[index].chat.background_tasks == 0
                    && self.chats[index].chat.live_subordinate_agents == 0,
            )
        };
        match action {
            SharedHandoverAction::ResumeLocally => {
                // No window owns this chat; hold the handover while the guardian worker starts the
                // host, then dispatch it from the handover poll once it answers.
                self.notice = None;
                self.hold_whole_chat_operation_until_started(index, command);
            }
            SharedHandoverAction::DispatchPrivate => {
                self.request_private_chat_host(index, command)?;
            }
            SharedHandoverAction::ProbeOwner => {
                self.request_shared_owner_probe(index);
                bail!("this mixed chat's replacement owner is still being checked")
            }
            SharedHandoverAction::Wait => {
                bail!("this mixed chat's owner is not ready for a handover")
            }
        }
        Ok(())
    }
}

fn prepare_stored_handover(
    store: &ChatStore,
    identity: &str,
    model: AgentModel,
) -> Result<(usize, String)> {
    let log = open_chat_log(&store.log_path(identity))?
        .context("This chat's saved conversation could not be read. Try the model switch again.")?;
    anyhow::ensure!(
        log.agent.is_mixed() && !log.tail.corrupt && log.tail.pending.is_empty(),
        "This chat's saved conversation is not ready for a model switch. Try again once it finishes loading."
    );
    let mut core = ConversationCore::new(log.agent);
    core.messages = log.messages;
    core.transcript_base = log.transcript_base;
    core.past_transcript_marks = log.past_transcript_marks;
    core.truncated_transcript_ordinals = log.truncated_transcript_ordinals;
    core.transcript_messages_total = log.transcript_messages_total;
    core.duplicated_from = log
        .header
        .duplicated_from
        .map(|source| crate::DuplicatedFrom {
            source,
            messages: log.header.duplicated_messages.unwrap_or_default(),
        });
    let fed = store.read_mixed_roster(identity)?.fed(model);
    let handed = core.transcript_messages_total;
    let history_gaps = core.mixed_handover_history_gaps(fed, handed);
    let mut text = mixed_handover_prompt(
        &core.messages,
        fed.saturating_sub(core.transcript_base),
        model,
        core.duplicated_message_boundary(),
    );
    if history_gaps > 0 {
        let history = ensure_mixed_history_attachment(store, identity)?;
        text.push_str("\n\n");
        text.push_str(&mixed_history_note(history_gaps, &history));
    }
    Ok((handed, text))
}

impl HeldKey {
    pub(super) fn release_duration(&self, event: &KeyEvent) -> Option<Duration> {
        (self.event.raw_code == event.raw_code)
            .then(|| Duration::from_millis(u64::from(event.time.wrapping_sub(self.event.time))))
    }
}
