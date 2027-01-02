use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChatTransitionCause {
    Navigate,
    Restore,
}

/// Resolve an unambiguous chat identity to (index, archived); deleted entries are absent during
/// reconciliation and duplicate catalog identities return None rather than picking arbitrarily.
pub(crate) fn linked_chat_selection<'a>(
    chats: impl IntoIterator<Item = (&'a str, bool, bool)>,
    target: &str,
) -> Option<(usize, bool)> {
    let mut selected = None;
    let mut seen = false;
    for (index, (identity, archived, deleting)) in chats.into_iter().enumerate() {
        if identity != target {
            continue;
        }
        if seen {
            return None;
        }
        seen = true;
        selected = (!deleting).then_some((index, archived));
    }
    selected
}

/// Resolve a candidate path to its owning chat only on an exact match with the recorded worktree
/// root; subdirectories, unowned checkouts, and deleting chats return None.
pub(crate) fn chat_at_worktree_path<'a>(
    chats: impl IntoIterator<Item = (&'a str, bool, bool)>,
    worktree_of: impl Fn(usize) -> Option<&'a Path>,
    candidate: &Path,
) -> Option<usize> {
    let identity = chat_worktree_leaf_identity(candidate.file_name()?)?;
    let (index, _) = linked_chat_selection(chats, identity)?;
    (worktree_of(index) == Some(candidate)).then_some(index)
}

impl Mutator {
    pub(super) fn open_picker(&mut self) {
        self.open_picker_for(None, None);
    }

    pub(super) fn open_duplicate_picker(&mut self, source: String) {
        self.open_picker_for(Some(source), None);
    }

    pub(super) fn open_picker_for(
        &mut self,
        duplicate_source: Option<String>,
        new_app: Option<NewAppForm>,
    ) {
        if self.picker.is_some() || self.template_dialog.is_some() || self.modal_consent_open() {
            return;
        }
        if self.settings.enabled_providers.is_empty() {
            // select_settings() clears the notice band; set notice after it and before
            // select_settings_page() so button bounds match.
            self.select_settings();
            self.set_navigation_notice(super::panels::NEW_CHAT_NEEDS_PROVIDER, &[]);
            self.select_settings_page(SettingsPage::Providers);
            return;
        }
        self.clear_new_chat_provider_notice();
        self.fleet_target = None;
        self.settings_open = false;
        self.duplicate_source = duplicate_source;
        self.new_app = new_app;
        // Opening the picker is the person's action: it shows the newest
        // confirmed security model offer, and holds it while it stands.
        self.adopt_security_offer();
        self.picker = Some(self.picker_grid().first());
        self.forget_picked_pi_model();
        if self.settings.enabled_providers.contains(&Backend::Pi) && self.duplicate_source.is_none()
        {
            self.read_pi_models();
        }
        self.frames.invalidate();
        let layout = self.picker_layout();
        let _ = diagnostic_line(format!(
            "mutator_picker_opened {}\n",
            layout
                .options
                .iter()
                .map(|(choice, area)| format!(
                    "{}={},{},{},{}",
                    choice.diagnostic_name(),
                    area.x,
                    area.y,
                    area.width,
                    area.height
                ))
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }

    /// Open the agent picker overlaid with the New App form, which creates an ordinary chat seeded
    /// with the standard new-app opening.
    pub(super) fn open_new_app_picker(&mut self) {
        if self.picker.is_some() {
            return;
        }
        self.open_picker_for(None, Some(NewAppForm::default()));
        if self.picker.is_none() {
            return;
        }
        // The keyboard starts in the title, which is the field the whole form
        // depends on: it is the app's name and its directory both.
        self.restart_caret();
        self.read_new_app_locations();
        let layout = self.picker_layout();
        let _ = diagnostic_line(format!(
            "mutator_new_app_picker_opened {}\n",
            layout
                .form
                .map(|form| format!(
                    "title={},{},{},{} description={},{},{},{} create={},{},{},{} interactive={},{},{},{}",
                    form.title.x,
                    form.title.y,
                    form.title.width,
                    form.title.height,
                    form.description.x,
                    form.description.y,
                    form.description.width,
                    form.description.height,
                    form.create.x,
                    form.create.y,
                    form.create.width,
                    form.create.height,
                    form.interactive.x,
                    form.interactive.y,
                    form.interactive.width,
                    form.interactive.height,
                ))
                .unwrap_or_else(|| "form=none".to_owned())
        ));
    }

    /// Load configured asset repositories off the UI thread, including uncloned or empty ones since
    /// worktrees can open in empty repos; stale replies after the form closes or reopens are
    /// ignored.
    pub(super) fn read_new_app_locations(&mut self) {
        let Some(form) = self.new_app.as_ref() else {
            return;
        };
        let identity = form.paste_identity.clone();
        let queued = self.filesystem(
            format!("new-app-locations:{identity}"),
            crate::frontend::filesystem::ProgressLabel::silent(),
            || {
                crate::workspace::asset_repository_locations()
                    .map(|locations| crate::workspace::configured_asset_repositories(&locations))
                    .unwrap_or_default()
                    .into_iter()
                    .map(|repository| repository.name.as_str().to_owned())
                    .collect::<Vec<_>>()
            },
            move |window, repositories| {
                let Some(form) = window
                    .new_app
                    .as_mut()
                    .filter(|form| form.paste_identity == identity)
                else {
                    return;
                };
                let _ = diagnostic_line(format!(
                    "mutator_new_app_locations repositories={}\n",
                    repositories.len()
                ));
                form.offer_repositories(repositories);
                window.frames.invalidate();
            },
        );
        self.disk_error(queued);
    }

    /// Open the picker to add a model to the active chat's prepared fleet opening instead of
    /// starting a separate chat; no-op when no opening exists or the fleet cap is reached (matching
    /// button visibility).
    pub(super) fn open_fleet_picker(&mut self) {
        if self.picker.is_some() {
            return;
        }
        let Some(index) = self.active_chat else {
            return;
        };
        let chat = &self.chats[index].chat;
        if !chat.opening_awaits_start() || !chat.fleet_to_send().may_add() {
            return;
        }
        let identity = self.chats[index].identity().to_owned();
        self.open_picker();
        self.fleet_target = Some(identity.clone());
        self.frames.invalidate();
        let _ = diagnostic_line(format!("mutator_fleet_picker_opened chat={identity}\n"));
    }

    pub(crate) fn close_picker(&mut self) {
        self.fleet_target = None;
        self.wishlist_picker_entry = None;
        self.flake_hunt_picker = false;
        self.release_gate.chat = None;
        self.forget_picked_pi_model();
        if self.picker.take().is_some() {
            self.duplicate_source = None;
            let had_form = self.new_app.take().is_some();
            if matches!(self.pointer_drag, Some(DragTarget::NewAppField { .. })) {
                self.end_pointer_drag(false);
            }
            self.frames.invalidate();
            let _ = diagnostic_line("mutator_picker_closed\n".to_owned());
            if had_form {
                // The caret was in the form; the field it blinked in is gone.
                self.restart_caret();
            }
        }
    }

    pub(super) fn begin_template_naming(&mut self) {
        if self.modal_consent_open() || self.content_panel_open() || self.picker.is_some() {
            return;
        }
        let Some((_, text)) = self
            .active_entry()
            .and_then(|entry| entry.chat.first_user_message())
        else {
            return;
        };
        let mut message = String::new();
        if message.try_reserve_exact(text.len()).is_err() {
            self.notice = Some(Notice::navigation_text(
                "notice.could_not_open_the_template_name_field_because_m_64a29d",
            ));
            self.frames.invalidate();
            return;
        }
        message.push_str(text);
        self.close_chat_menu();
        self.cancel_chat_rename();
        self.close_find();
        self.template_dialog = Some(TemplateDialog::Naming {
            message,
            name: Editor::default(),
            history: EditHistory::default(),
            paste_target: format!(
                "{TEMPLATE_NAME_PASTE_TARGET_PREFIX}{}",
                uuid::Uuid::new_v4().simple()
            ),
            error: None,
        });
        self.notice = None;
        self.restart_caret();
        self.frames.invalidate();
        let _ = diagnostic_line("mutator_template_naming_opened\n".to_owned());
    }

    pub(super) fn open_template_picker(&mut self) {
        if self.modal_consent_open() || self.content_panel_open() || self.picker.is_some() {
            return;
        }
        let Some(entry) = self.active_entry() else {
            return;
        };
        if !entry.chat.has_no_messages() {
            return;
        }
        self.close_chat_menu();
        self.cancel_chat_rename();
        self.close_find();
        self.template_dialog = Some(TemplateDialog::Choosing {
            highlighted: (!self.templates.is_empty()).then_some(0),
            pointed: None,
            first_visible: 0,
            message: None,
            writing: false,
            error: self.template_store_error.clone(),
        });
        self.notice = None;
        self.held_key = None;
        self.sync_template_message();
        self.frames.invalidate();
        let _ = diagnostic_line(format!(
            "mutator_template_picker_opened templates={}\n",
            self.templates.len()
        ));
    }

    pub(super) fn close_template_dialog(&mut self) {
        if !self.template_message_retained() {
            self.retry_template_message_saves();
            if !self.template_message_retained() {
                self.frames.invalidate();
                return;
            }
        }
        // Whatever was written in the chooser reaches the store as it
        // closes, rather than a moment later from a window that may be
        // closing too.
        self.flush_template_message_save();
        if matches!(self.pointer_drag, Some(DragTarget::TemplateMessage(_))) {
            self.pointer_drag = None;
        }
        if self.template_dialog.take().is_some() {
            self.held_key = None;
            self.restart_caret();
            self.frames.invalidate();
            let _ = diagnostic_line("mutator_template_dialog_closed\n".to_owned());
        }
    }

    /// Dismiss the template dialog when superseded by trusted consent or when another window fills
    /// the empty chat a chooser relies on; naming holds an independent message snapshot and stays
    /// open.
    pub(super) fn reconcile_template_dialog(&mut self) {
        let superseded_by_trusted_consent =
            self.template_dialog.is_some() && self.modal_consent_open();
        let chooser_lost_empty_chat =
            matches!(self.template_dialog, Some(TemplateDialog::Choosing { .. }))
                && self
                    .active_entry()
                    .is_none_or(|entry| !entry.chat.has_no_messages());
        if superseded_by_trusted_consent || chooser_lost_empty_chat {
            self.close_template_dialog();
        }
    }

    pub(super) fn clamp_template_choice(&mut self) {
        let Some(TemplateDialog::Choosing {
            highlighted,
            pointed,
            first_visible,
            ..
        }) = self.template_dialog.as_mut()
        else {
            return;
        };
        if self.templates.is_empty() {
            *highlighted = None;
            *pointed = None;
            *first_visible = 0;
            return;
        }
        if pointed.is_some_and(|row| row >= self.templates.len()) {
            *pointed = None;
        }
        let selected = highlighted.unwrap_or(0).min(self.templates.len() - 1);
        *highlighted = Some(selected);
        let visible = crate::template_chooser_layout(
            self.sidebar_width,
            self.width,
            self.height,
            *first_visible,
            self.templates.len(),
        )
        .rows
        .len()
        .max(1);
        let maximum = self.templates.len().saturating_sub(visible);
        *first_visible = (*first_visible).min(maximum);
        if selected < *first_visible {
            *first_visible = selected;
        } else if selected >= (*first_visible).saturating_add(visible) {
            *first_visible = selected.saturating_add(1).saturating_sub(visible);
        }
    }

    pub(super) fn move_template_choice(&mut self, steps: i32) {
        let Some(TemplateDialog::Choosing {
            highlighted,
            pointed,
            writing,
            ..
        }) = self.template_dialog.as_mut()
        else {
            return;
        };
        // The keyboard takes the message pane back from wherever the pointer
        // last rested, and from the field it was writing in: choosing
        // another row is leaving that field.
        *pointed = None;
        *writing = false;
        let Some(last) = self.templates.len().checked_sub(1) else {
            *highlighted = None;
            return;
        };
        let current = highlighted.unwrap_or(0).min(last);
        *highlighted = Some(if steps.is_negative() {
            current.saturating_sub(steps.unsigned_abs() as usize)
        } else {
            current.saturating_add(steps as usize).min(last)
        });
        self.clamp_template_choice();
        self.sync_template_message();
        self.frames.invalidate();
    }

    /// The template the chooser's message pane shows now: the one its field
    /// is writing while the keyboard writes there, else the row the pointer
    /// last rested on, else the keyboard highlight.
    pub(super) fn previewed_template(&self) -> Option<usize> {
        let Some(TemplateDialog::Choosing {
            highlighted,
            pointed,
            message,
            writing,
            ..
        }) = self.template_dialog.as_ref()
        else {
            return None;
        };
        // A written template that has since been deleted leaves the pane to
        // the rows again.
        let written = message.as_ref().filter(|_| *writing).and_then(|field| {
            self.templates
                .iter()
                .position(|template| template.name == field.name)
        });
        written
            .or_else(|| crate::template_preview_index(self.templates.len(), *highlighted, *pointed))
    }

    /// Hovering a chooser row pins its message in the pane even after leaving the row, but ignores
    /// pointer motion during drags or active text editing so the edited template cannot switch
    /// mid-edit.
    pub(super) fn point_template_row(&mut self) {
        if self.pointer_drag.is_some() || self.writing_template_message() {
            return;
        }
        let Some(row) = self.hovered_template_row() else {
            return;
        };
        let Some(TemplateDialog::Choosing { pointed, .. }) = self.template_dialog.as_mut() else {
            return;
        };
        if *pointed == Some(row) {
            return;
        }
        *pointed = Some(row);
        self.sync_template_message();
        self.frames.invalidate();
    }

    /// Copy the entire previewed template when focus is on the chooser rows (letting keyboard users
    /// take template text without altering the draft); field focus copies the selection instead.
    pub(super) fn copy_template_preview(&mut self) {
        let Some(template) = self
            .previewed_template()
            .and_then(|index| self.templates.get(index))
        else {
            return;
        };
        let copied = {
            let mut whole = String::new();
            whole
                .try_reserve_exact(template.text.len())
                .context("reserve the template message")
                .map(|()| {
                    whole.push_str(&template.text);
                    whole
                })
        };
        let text = match copied {
            Ok(text) => text,
            Err(error) => {
                if let Some(TemplateDialog::Choosing { error: shown, .. }) =
                    self.template_dialog.as_mut()
                {
                    *shown = Some(crate::ui::view::panels_localization::notice_with_heading(
                        "dialog.error.copy_template",
                        &[("error", &format!("{:#}", error))],
                        None,
                        "dialog.error.copy_template.overflow",
                    ));
                }
                self.frames.invalidate();
                return;
            }
        };
        if text.is_empty() {
            return;
        }
        let _ = diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
        if !self.set_clipboard(text) {
            if let Some(TemplateDialog::Choosing { error, .. }) = self.template_dialog.as_mut() {
                *error = Some(crate::ui::view::panels_localization::notice(
                    "dialog.error.clipboard",
                    &[],
                    None,
                ));
            }
            self.frames.invalidate();
        }
    }

    pub(super) fn save_named_template(&mut self) {
        let (name, message) = match self.template_dialog.as_ref() {
            Some(TemplateDialog::Naming { name, message, .. }) => {
                (name.text().to_owned(), message.clone())
            }
            _ => return,
        };
        let expected_name = name.clone();
        let expected_message = message.clone();
        let name_bytes = name.trim().len();
        let message_bytes = message.len();
        let store = self.template_store.clone();
        let queued = self.filesystem(
            "template".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving template…"),
            move || store.save(&name, &message),
            move |window, saved| {
                match saved {
                    Ok(saved) => {
                        window.template_store_error = None;
                        window
                            .templates
                            .retain(|template| template.name != saved.name);
                        window.templates.push(saved);
                        window.templates.sort_by(|left, right| {
                            left.name
                                .to_lowercase()
                                .cmp(&right.name.to_lowercase())
                                .then_with(|| left.name.cmp(&right.name))
                        });
                        // Force a full reread because another window may have published within the
                        // same filesystem timestamp tick.
                        window.template_store_revision = None;
                        window.next_template_poll = seeddesk_core::clock::behaviour();
                        if matches!(window.template_dialog.as_ref(), Some(TemplateDialog::Naming { name, message, .. }) if name.text() == expected_name && *message == expected_message) {
                        window.template_dialog = None;
                    }
                        window.held_key = None;
                        window.restart_caret();
                        window.frames.invalidate();
                        let _ = diagnostic_line(format!(
                            "mutator_template_saved name_bytes={} message_bytes={} templates={}\n",
                            name_bytes,
                            message_bytes,
                            window.templates.len()
                        ));
                    }
                    Err(error) => {
                        window.template_store_revision = None;
                        if let Some(TemplateDialog::Naming { error: shown, .. }) =
                            window.template_dialog.as_mut()
                        {
                            *shown = Some(crate::ui::view::panels_localization::notice_with_heading("dialog.error.save_template", &[("error", &format!("{:#}", error))], None, "dialog.error.save_template.overflow"));
                        }
                        window.frames.invalidate();
                    }
                }
            },
        );
        self.disk_error(queued);
    }

    pub(super) fn delete_template(&mut self, index: usize) {
        // Delete is also a keyboard action. One physical press removes at
        // most one row; holding the key must not walk through the whole list.
        self.held_key = None;
        let Some(template) = self.templates.get(index) else {
            return;
        };
        if template.read_only {
            return;
        }
        let name_bytes = template.name.len();
        let name = template.name.clone();
        let target = name.clone();
        // A message written in this template and not yet saved must not
        // bring it back after the delete: a save already handed over lands
        // first, and one still waiting is dropped with the template.
        if self
            .template_message_save
            .as_ref()
            .is_some_and(|(pending, _)| *pending == name)
        {
            self.template_message_save = None;
        }
        let store = self.template_store.clone();
        let queued = self.filesystem(
            "template".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Deleting template…"),
            move || store.delete(&target),
            move |window, deleted| {
                match deleted {
                    Ok(()) => {
                        window.templates.retain(|template| template.name != name);
                        window.unsaved_template_messages.remove(&name);
                        window.template_store_revision = None;
                        window.next_template_poll = seeddesk_core::clock::behaviour();
                        if let Some(TemplateDialog::Choosing {
                            highlighted,
                            pointed,
                            error,
                            message,
                            writing,
                            ..
                        }) = window.template_dialog.as_mut()
                        {
                            // A successful explicit delete also retires its field.
                            // Until success, the unsaved edit remains visible.
                            if message.as_ref().is_some_and(|field| field.name == name) {
                                *message = None;
                                *writing = false;
                            }
                            // Shift row indices down after deletion; a pointer mark on the deleted
                            // row clears while the keyboard highlight moves to the replacement row.
                            *pointed = match *pointed {
                                Some(row) if row == index => None,
                                Some(row) if row > index => Some(row - 1),
                                other => other,
                            };
                            *highlighted = match *highlighted {
                                Some(row) if row > index => Some(row - 1),
                                other => other,
                            };
                            *error = None;
                        }
                        window.clamp_template_choice();
                        window.point_template_row();
                        window.sync_template_message();
                        window.frames.invalidate();
                        let _ = diagnostic_line(format!(
                            "mutator_template_deleted name_bytes={} templates={}\n",
                            name_bytes,
                            window.templates.len()
                        ));
                    }
                    Err(error) => {
                        window.template_store_revision = None;
                        if let Some(TemplateDialog::Choosing { error: shown, .. }) =
                            window.template_dialog.as_mut()
                        {
                            *shown =
                                Some(crate::ui::view::panels_localization::notice_with_heading(
                                    "dialog.error.delete_template",
                                    &[("error", &format!("{:#}", error))],
                                    None,
                                    "dialog.error.delete_template.overflow",
                                ));
                        }
                        window.frames.invalidate();
                    }
                }
            },
        );
        self.disk_error(queued);
    }

    pub(super) fn use_template(&mut self, index: usize) {
        if !self.template_message_retained() {
            self.retry_template_message_saves();
            if !self.template_message_retained() {
                self.frames.invalidate();
                return;
            }
        }
        let Some(chat_index) = self.active_chat else {
            return;
        };
        if !self.chats[chat_index].chat.has_no_messages() {
            self.close_template_dialog();
            return;
        }
        let Some(text_bytes) = self
            .templates
            .get(index)
            .map(|template| template.text.len())
        else {
            return;
        };
        let Some(before) = self.begin_projection_mutation(chat_index, "Use template") else {
            return;
        };
        let changed = {
            let text = &self.templates[index].text;
            let chat = &mut self.chats[chat_index].chat;
            chat.input_history.try_paste(&mut chat.input, text)
        };
        match changed {
            Ok(true) => {
                if self.finish_projection_mutation(chat_index, before, "Use template") {
                    self.flush_template_message_save();
                    self.template_dialog = None;
                    self.held_key = None;
                    self.restart_caret();
                    self.frames.invalidate();
                    let _ = diagnostic_line(format!(
                        "mutator_template_used message_bytes={}\n",
                        text_bytes
                    ));
                }
            }
            Ok(false) => {}
            Err(error) => {
                self.abort_projection_mutation(chat_index, before, "Use template", error);
            }
        }
    }

    /// Open the chat-row context menu on secondary press anywhere on a row (including its
    /// primary-only hover controls); secondary press on the open menu leaves it open, and anywhere
    /// else dismisses it.
    pub(crate) fn open_chat_menu(&mut self, position: (f64, f64)) {
        // While the picker or the changed-file card is open the window already
        // holds a popup, and two at once is one more than any press can put
        // away.
        if self.picker.is_some()
            || self.template_dialog.is_some()
            || self.changed_files_open()
            || self.plan_view_open()
            || self.modal_consent_open()
            || self.window_question.is_some()
        {
            return;
        }
        if let Some(menu) = &self.chat_menu {
            if chat_menu_layout(menu, self.width, self.height).contains(position.0, position.1) {
                return;
            }
        }
        let target = sidebar_slot_target(
            position,
            self.sidebar_width,
            self.height,
            self.sidebar_first_visible,
            &self.sidebar_slots(),
            self.archive_open,
            self.usage.len(),
            self.settings.maintainer_mode,
        );
        let index = match target {
            Some(
                ClickTarget::Chat(index)
                | ClickTarget::ArchiveChat(index)
                | ClickTarget::UnarchiveChat(index),
            ) => index,
            _ => {
                self.close_chat_menu();
                return;
            }
        };
        // Commit any active rename before opening the menu so row actions (like merge) cannot leave
        // a half-typed rename field over a changed target; abort if commit failed and kept the
        // field open.
        self.commit_chat_rename();
        if self.rename.is_some() {
            return;
        }
        let chat = self.chats[index].identity().to_owned();
        let at = (
            position.0.floor().clamp(0.0, f64::from(i32::MAX)) as i32,
            position.1.floor().clamp(0.0, f64::from(i32::MAX)) as i32,
        );
        // What the row shows, read as it stood under the press rather than
        // under a menu that was still open.
        let standing = self.chat_menu.take();
        let copied = self.control_text_at(position);
        self.chat_menu = standing;
        // A row of a selection of several chats opens the menu on all of
        // them; any other row opens it on its own chat, whatever is selected.
        let selected = self.selected_chat_indices();
        let mut menu = if selected.len() > 1 && selected.contains(&index) {
            let states: Vec<ChatMenuState<'_>> = selected
                .iter()
                .map(|&selected| {
                    let chat = &self.chats[selected].chat;
                    ChatMenuState {
                        mixed: chat.agent.is_mixed(),
                        excused: chat.excuse.is_some(),
                        high_priority: chat.high_priority,
                        side_queue: chat.side_queue,
                        auto_merge: chat.auto_merge,
                        keep_worktree: chat.keep_worktree,
                        done: chat.done.is_some(),
                        group: chat.group.as_deref(),
                    }
                })
                .collect();
            // Child chats merge from their parent's branch while others merge from canonical or
            // integration, so omit merge items when a multi-selection mixes children and
            // non-children.
            let children = selected
                .iter()
                .filter(|&&selected| self.chats[selected].is_child())
                .count();
            let mut items = multi_chat_menu_items(&states);
            if children == selected.len() {
                items = child_chat_menu_items(items);
            } else if children > 0 {
                items.retain(|item| !matches!(item, ChatMenuItem::Merge(_)));
            }
            if selected.iter().all(|&selected| {
                self.chats[selected]
                    .chat
                    .child
                    .as_ref()
                    .is_some_and(|child| child.is_taken_over())
            }) {
                items.insert(0, ChatMenuItem::ReturnToCoordinator);
            }
            ChatMenu {
                chat,
                targets: selected
                    .iter()
                    .map(|&selected| self.chats[selected].identity().to_owned())
                    .collect(),
                at,
                items,
                disabled: multi_chat_menu_disabled(),
                lengths_open: false,
                text: None,
            }
        } else {
            let mut items = chat_menu_items(
                self.chats[index].chat.agent,
                self.chats[index].chat.excuse.is_some(),
                self.chats[index].chat.high_priority,
                self.chats[index].chat.side_queue,
                self.chats[index].chat.auto_merge,
                self.chats[index].chat.keep_worktree,
                self.chats[index].chat.done.is_some(),
            );
            // One chat alone is offered Ungroup while it stands in a group,
            // just before the rows that only toggle.
            if let Some(item) = chat_group_menu_item(&[self.chats[index].chat.group.as_deref()]) {
                let toggles = items
                    .iter()
                    .position(|item| matches!(item, ChatMenuItem::Priority(_)))
                    .unwrap_or(items.len());
                items.insert(toggles, item);
            }
            if self.chats[index].is_child() {
                items = child_chat_menu_items(items);
            }
            if self.chats[index]
                .chat
                .child
                .as_ref()
                .is_some_and(|child| child.is_taken_over())
            {
                items.insert(0, ChatMenuItem::ReturnToCoordinator);
            }
            ChatMenu {
                targets: vec![chat.clone()],
                chat,
                at,
                items,
                disabled: Vec::new(),
                lengths_open: false,
                text: None,
            }
        };
        menu.items.push(archive_menu_item(
            menu.targets
                .iter()
                .filter_map(|identity| self.chats.by_identity(identity))
                .map(|entry| entry.chat.archived),
        ));
        // A Quarantine chat keeps only the rows that cannot act for its
        // untrusted agent outside its sealed cell.
        if menu.targets.iter().any(|identity| {
            self.chats
                .by_identity(identity)
                .is_some_and(ChatEntry::is_quarantined)
        }) {
            menu.items
                .retain(|item| super::quarantine::quarantine_keeps_menu_item(*item));
        }
        if let Some(text) = copied {
            menu.items.push(ChatMenuItem::CopyText);
            menu.text = Some(text);
        }
        // The layout goes into the record the way the picker's does, so the
        // VM layer can require every row this menu offers, in the place it
        // offers it, instead of inferring the menu from its outline.
        let _ = diagnostic_line(format!(
            "mutator_chat_menu_opened chat={} chats={} {}\n",
            menu.chat,
            menu.targets.len(),
            chat_menu_rows_diagnostic(&chat_menu_layout(&menu, self.width, self.height).items)
        ));
        self.chat_menu = Some(menu);
        self.frames.invalidate();
    }

    /// The Menu key and Shift+F10: the menu of the chat row the keyboard ring stands on, or of
    /// the open chat's row, with the ring on its first item.
    pub(super) fn open_chat_menu_from_keyboard(&mut self) {
        let ringed = self
            .key_ring
            .as_ref()
            .and_then(|ring| ring.control.as_ref())
            .and_then(|control| match control.target {
                ClickTarget::Chat(index)
                | ClickTarget::ArchiveChat(index)
                | ClickTarget::UnarchiveChat(index) => Some(index),
                _ => None,
            });
        let Some(index) = ringed.or(self.active_chat) else {
            return;
        };
        if ringed.is_none() {
            self.ensure_active_chat_visible();
        }
        let Some(top) = self.chat_row_top(index) else {
            return;
        };
        self.close_chat_menu();
        self.open_chat_menu((
            f64::from(crate::CHAT_ROW_TEXT_LEFT),
            f64::from(top + chat_row_height() / 2),
        ));
        if self.chat_menu.is_none() {
            return;
        }
        let controls = self.ring_controls();
        if let Some(first) = controls
            .iter()
            .position(|control| matches!(control.target, ClickTarget::ChatMenu(_)))
        {
            self.stand_ring_on(&controls, first);
        }
    }

    pub(super) fn open_excuse_lengths(&mut self) {
        let Some(menu) = self.chat_menu.as_mut() else {
            return;
        };
        if menu.lengths_open || !menu.offers(ChatMenuItem::Excuse) {
            return;
        }
        menu.lengths_open = true;
        self.frames.invalidate();
        let layout = chat_menu_layout(menu, self.width, self.height);
        let _ = diagnostic_line(format!(
            "mutator_chat_menu_lengths_opened chat={} {}\n",
            menu.chat,
            chat_menu_rows_diagnostic(layout.lengths.as_ref().map_or(&[][..], |(_, rows)| rows))
        ));
    }

    pub(super) fn close_excuse_lengths(&mut self) {
        if let Some(menu) = self.chat_menu.as_mut().filter(|menu| menu.lengths_open) {
            menu.lengths_open = false;
            self.frames.invalidate();
        }
    }

    pub(super) fn follow_chat_menu_pointer(&mut self) {
        let (Some(menu), Some(position)) = (&self.chat_menu, self.pointer_position) else {
            return;
        };
        match chat_menu_lengths_wanted(menu, position, self.width, self.height) {
            Some(true) => self.open_excuse_lengths(),
            Some(false) => self.close_excuse_lengths(),
            None => {}
        }
    }

    pub(super) fn close_chat_menu(&mut self) {
        if self.chat_menu.take().is_some() {
            self.frames.invalidate();
            let _ = diagnostic_line("mutator_chat_menu_closed\n".to_owned());
        }
    }

    pub(super) fn act_on_chat_menu(&mut self, item: ChatMenuItem) {
        let Some(menu) = self.chat_menu.take() else {
            return;
        };
        self.frames.invalidate();
        if !menu.offers(item) {
            // A row drawn as unavailable is not a place to put the menu
            // away from: the reader is still choosing.
            self.chat_menu = Some(menu);
            return;
        }
        if item == ChatMenuItem::CopyText {
            if let Some(text) = menu.text {
                let _ = diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
                self.set_clipboard(text);
            }
            return;
        }
        // Stop counting for… asks how long, and the reader is still choosing
        // until they press one of the lengths it opens.
        if item == ChatMenuItem::Excuse {
            self.chat_menu = Some(menu);
            self.open_excuse_lengths();
            return;
        }
        // The list is rebuilt from the shared store while a menu stands
        // open, so a conversation it belongs to can be gone by the time an
        // item is clicked. Whatever is still listed is acted on.
        let indices: Vec<usize> = menu
            .targets
            .iter()
            .filter_map(|identity| self.chats.index_of(identity))
            .collect();
        if indices.is_empty() {
            self.notice = Some(Notice::navigation_plural(
                "notice.chats_missing",
                menu.targets.len() as u64,
                &[],
                None,
            ));
            return;
        }
        let identities: Vec<String> = indices
            .iter()
            .map(|&index| self.chats[index].identity().to_owned())
            .collect();
        let several = menu.targets.len() > 1;
        // Every chat one press excused counts again at the same moment.
        let now = seeddesk_core::clock::wall_since_epoch();
        match item {
            ChatMenuItem::Duplicate => self.open_duplicate_picker(menu.chat),
            ChatMenuItem::Group => self.group_chats(&identities),
            ChatMenuItem::Ungroup => self.ungroup_chats(&identities),
            // The name is typed into the open chat's own row.
            ChatMenuItem::Rename => {
                self.select_chat(indices[0]);
                if self.active_chat == Some(indices[0]) {
                    self.begin_chat_rename();
                }
            }
            ChatMenuItem::Archive(true) => self.archive_chats(identities),
            _ => {
                for identity in identities {
                    // Each action may permute the list or start work that
                    // does, so every chat is found again by its identity.
                    let Some(index) = self.chats.index_of(&identity) else {
                        continue;
                    };
                    match item {
                        // Several chats are converted where they still
                        // need it; one chat is always asked, so a chat
                        // another window converted meanwhile says so.
                        ChatMenuItem::ToMixed => {
                            if !several || !self.chats[index].chat.agent.is_mixed() {
                                self.convert_chat_to_mixed(index);
                            }
                        }
                        ChatMenuItem::Merge(source) => self.merge_into_chat(index, source),
                        ChatMenuItem::BrowseAsAgent => {
                            if self.chat_operation_needs_local_resume(index) {
                                self.hold_whole_chat_operation_until_started(
                                    index,
                                    ChatHostWireCommand::BrowseAsAgent,
                                );
                            } else if let Err(error) = self.request_private_chat_host(
                                index,
                                ChatHostWireCommand::BrowseAsAgent,
                            ) {
                                self.notice = Some(Notice::navigation_detail("notice.file_explorer_could_not_browse_as_this_chat_s_ag_c57084", format!("{error:#}")));
                            }
                        }
                        // A child's host resolves its base merge to its
                        // parent chat's branch.
                        ChatMenuItem::MergeParent => {
                            self.merge_into_chat(index, MergeSource::Canonical)
                        }
                        ChatMenuItem::ReturnToCoordinator => {
                            self.return_child_to_coordinator(index)
                        }
                        ChatMenuItem::Priority(marked) => {
                            self.set_chat_high_priority(index, marked)
                        }
                        ChatMenuItem::Queue(side) => self.set_chat_side_queue(index, side),
                        ChatMenuItem::AutoMerge(marked) => self.set_chat_auto_merge(index, marked),
                        ChatMenuItem::KeepWorktree(kept) => {
                            self.set_chat_keep_worktree(index, kept)
                        }
                        ChatMenuItem::Done(marked) => self.set_chat_done(index, marked),
                        ChatMenuItem::ExcuseFor(length) => self.set_chat_excuse(
                            index,
                            Some(ChatExcuse::lasting(length.duration(), now)),
                        ),
                        ChatMenuItem::Count => self.set_chat_excuse(index, None),
                        ChatMenuItem::Archive(_) => self.set_chat_archived(index, false),
                        ChatMenuItem::Duplicate
                        | ChatMenuItem::Rename
                        | ChatMenuItem::Group
                        | ChatMenuItem::Ungroup
                        | ChatMenuItem::Excuse
                        | ChatMenuItem::CopyText => {}
                    }
                }
            }
        }
    }

    pub(super) fn highlight_agent(&mut self, choice: PickerChoice) {
        if self.picker == Some(choice) {
            return;
        }
        self.picker = Some(choice);
        self.frames.invalidate();
    }

    /// Handle a picker selection: highlight only when the New App form is open, append to the
    /// active chat's prepared fleet opening if editing one, or start a new chat otherwise.
    pub(super) fn choose_agent(&mut self, choice: PickerChoice) {
        if let ChatAgent::Single { model } = choice.agent() {
            let label = model.backend_label();
            let check = model.active_backend().and_then(|backend| {
                ensure!(
                    self.settings.enabled_providers.contains(&backend),
                    "{} is disabled. Open Mutator Settings → Providers to set it up and enable it.",
                    backend.label()
                );
                Ok(())
            });
            if let Err(error) = check {
                if let Some(form) = self.new_app.as_mut() {
                    form.error = Some(crate::ui::view::panels_localization::notice_with_heading(
                        "dialog.error.app_disabled",
                        &[("provider", label)],
                        None,
                        "dialog.error.app_disabled.overflow",
                    ));
                } else {
                    self.close_picker();
                    self.notice = Some(Notice::raw(error.to_string()));
                }
                self.frames.invalidate();
                return;
            }
        }
        if self.new_app.is_some() {
            self.picker_pi_field_focus = false;
            self.highlight_agent(choice);
            if let Some(form) = self.new_app.as_mut() {
                form.focus = NewAppField::Models;
            }
            self.restart_caret();
            return;
        }
        let wishlist_entry = self.wishlist_picker_entry.clone();
        let duplicate_source = self.duplicate_source.clone();
        let fleet_target = self.fleet_target.clone();
        let flake_hunt = self.flake_hunt_picker;
        let release_gate_chat = self.release_gate.chat.take();
        let duplicating = duplicate_source.is_some();
        let picked_pi_model = self.picked_pi_model(choice);
        self.close_picker();
        if let Some((name, opening)) = release_gate_chat {
            self.create_release_gate_chat(name, opening, choice.agent(), picked_pi_model);
            return;
        }
        if flake_hunt {
            if let PickerChoice::Single(model) = choice {
                self.choose_flake_hunt_model(model);
            }
            return;
        }
        if let Some(id) = wishlist_entry {
            self.create_wishlist_chat(&id, choice.agent(), picked_pi_model);
            return;
        }
        if let Some(identity) = fleet_target {
            let Some(index) = self.chats.index_of(&identity) else {
                return;
            };
            self.add_prepared_fleet_model(index, choice.agent());
            return;
        }
        let agent = choice.agent();
        let result = match duplicate_source {
            Some(source) => self.duplicate_chat(&source, agent).map(|_| ()),
            None => self.start_new_chat_with_pi_model(agent, picked_pi_model),
        };
        if let Err(error) = result {
            let model = match choice {
                PickerChoice::Single(model) => model.full_label(),
                PickerChoice::Mixed => String::new(),
            };
            let arguments = [("model", model.as_str())];
            let key = match (duplicating, choice) {
                (false, PickerChoice::Single(_)) => "notice.start_chat_failed",
                (true, PickerChoice::Single(_)) => "notice.duplicate_model_chat_failed",
                (false, PickerChoice::Mixed) => "notice.start_mixed_chat_failed",
                (true, PickerChoice::Mixed) => "notice.duplicate_mixed_chat_failed",
            };
            self.notice = Some(Notice::navigation(
                key,
                &arguments[..if matches!(choice, PickerChoice::Mixed) {
                    0
                } else {
                    1
                }],
                Some(format!("{error:#}")),
            ));
            self.frames.invalidate();
        }
    }

    /// Submit the New App form by creating a chat with the generated opening as an unsent draft
    /// (for review before Enter); require both fields, refuse titles with empty sanitized directory
    /// names, and preserve input on refusal.
    pub(super) fn create_app_chat(&mut self) {
        let Some(form) = self.new_app.as_ref() else {
            return;
        };
        let title = form.title.text().trim().to_owned();
        let description = match crate::try_sanitize_prepared_message(form.description.text()) {
            Ok(description) => description,
            Err(error) => {
                if let Some(form) = self.new_app.as_mut() {
                    form.error = Some(crate::ui::view::panels_localization::notice_with_heading(
                        "dialog.error.prepare_app",
                        &[("error", &format!("{:#}", error))],
                        None,
                        "dialog.error.prepare_app.overflow",
                    ));
                }
                self.frames.invalidate();
                return;
            }
        };
        let interactive = form.interactive;
        let location = form.chosen_location().clone();
        let directory = app_directory_name(&title);
        if let Some(NewAppRefusal { reason, message }) =
            new_app_refusal(&location, &title, &directory, &description)
        {
            if let Some(form) = self.new_app.as_mut() {
                form.error = Some(
                    crate::ui::view::panels_localization::new_app_refusal_notice(reason, &location),
                );
            }
            let _ = message; // Canonical helper output stays unchanged.
            self.frames.invalidate();
            let _ = diagnostic_line(format!("mutator_new_app_refused reason={reason}\n"));
            return;
        }
        let Some(choice) = self.picker else {
            return;
        };
        let instruction =
            match try_new_app_instruction(&location, &directory, &title, &description, interactive)
            {
                Ok(instruction) => instruction,
                Err(error) => {
                    if let Some(form) = self.new_app.as_mut() {
                        form.error =
                            Some(crate::ui::view::panels_localization::notice_with_heading(
                                "dialog.error.retry_create",
                                &[("error", &format!("{:#}", error))],
                                None,
                                "dialog.error.retry_create.overflow",
                            ));
                    }
                    self.frames.invalidate();
                    return;
                }
            };
        let agent = choice.agent();
        let picked_pi_model = self.picked_pi_model(choice);
        // Keep the New App card open until chat creation succeeds so transient failures do not
        // discard the form text; report errors inside the card because the modal shade covers the
        // notice band.
        if self.workers.filesystem.pending("new-chat") {
            return;
        }
        let queued = self.create_new_chat(agent, picked_pi_model, move |window, result| match result {
            Ok(entry) => {
                let unchanged = window.new_app.as_ref().is_some_and(|form| {
                    form.title.text().trim() == title
                        && form.description.text().trim() == description
                        && form.interactive == interactive
                        && *form.chosen_location() == location
                });
                if unchanged {
                    window.close_picker();
                }
                if let Some(index) = window.adopt_created_chat(entry, unchanged, false) {
                    let _ = diagnostic_line(format!(
                        "mutator_new_app_chat_created chat={} directory_bytes={} title_bytes={} description_bytes={} interactive={interactive} location={}\n",
                        window.chats[index].identity(), directory.len(), title.len(), description.len(),
                        location.diagnostic_kind(),
                    ));
                    window.name_chat_after_app(index, &title);
                    window.chats[index].chat.input = Editor::with_text(instruction.clone());
                    window.prepare_message(index, instruction);
                }
            }
            Err(error) => {
                let message = crate::ui::view::panels_localization::notice_with_heading("dialog.error.start_app", &[("error", &format!("{error:#}"))], None, "dialog.error.start_app.overflow");
                if let Some(form) = window.new_app.as_mut() {
                    form.error = Some(message);
                } else {
                    window.notice = Some(message);
                }
            }
        });
        if let Err(error) = queued {
            if let Some(form) = self.new_app.as_mut() {
                form.error = Some(crate::ui::view::panels_localization::notice_with_heading(
                    "dialog.error.start_app",
                    &[("error", &format!("{:#}", error))],
                    None,
                    "dialog.error.start_app.overflow",
                ));
            }
            self.frames.invalidate();
        }
    }

    /// Apply the app's title to its chat via the rename path; if the store rejects the name, leave
    /// the chat under its number and surface the error in-chat without affecting app setup.
    pub(super) fn name_chat_after_app(&mut self, index: usize, title: &str) {
        let name = sanitize_chat_name(title);
        if name.is_empty() {
            return;
        }
        let identity = self.chats[index].identity().to_owned();
        let store = self.chat_store.clone();
        let target = identity.clone();
        let written = name.clone();
        let queued = self.filesystem(
            format!("name:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving chat name…"),
            move || store.write_chat_name(&target, &written),
            move |window, result| {
                let Some(index) = window.chats.index_of(&identity) else {
                    return;
                };
                match result {
                    Ok(()) => {
                        let _ = diagnostic_line(format!(
                            "mutator_chat_renamed chat={identity} bytes={}\n",
                            name.len()
                        ));
                        window.chats[index].chat.custom_name = Some(name);
                        window.chats[index].chat.bump_sidecar_revision();
                    }
                    Err(error) => window.report_chat_failure(
                        index,
                        format!("Could not store the app's name for this chat: {error:#}"),
                    ),
                }
            },
        );
        self.disk_error(queued);
    }

    /// Open an editable placeholder row immediately while persisting the deferred chat (capacity
    /// selection and fsynced writes) in the background; replace in place on success, or keep edited
    /// drafts for retry while dropping only empty placeholders on failure.
    #[cfg(test)]
    pub(super) fn start_new_chat(&mut self, agent: ChatAgent) -> Result<()> {
        self.start_new_chat_with_pi_model(agent, None)
    }

    pub(super) fn start_new_chat_with_pi_model(
        &mut self,
        agent: ChatAgent,
        initial_pi_model: Option<crate::ChatHostPiModelWire>,
    ) -> Result<()> {
        let (base, repository) = worktree_storage_names(&self.project_root)?;
        let storage = worktree_storage_path_at_base(base, repository);
        let identity = new_chat_identity();
        let previous = self
            .active_chat
            .map(|index| self.chats[index].identity().to_owned());
        let target = identity.clone();
        let Some(id) = self.queue_new_chat_record(
            agent,
            identity.clone(),
            format!("new-chat:{identity}"),
            None,
            initial_pi_model.clone(),
            move |window, result| match result {
                Ok(entry) => {
                    window.adopt_created_chat(entry, false, false);
                }
                Err(error) => window.finish_new_chat_failure(&target, previous.as_deref(), error),
            },
        )?
        else {
            return Ok(());
        };
        let mut row = new_chat_placeholder_entry(&self.chat_store, &storage, &identity, id, agent);
        row.shared.pi_model_choice = initial_pi_model;
        self.chats.push(row);
        let index = self.chats.len() - 1;
        self.transition_active_chat(Some(index));
        self.manager_open = false;
        self.manager_detail = None;
        self.settings_open = false;
        self.archive_open = false;
        self.ensure_active_chat_visible();
        self.restart_caret();
        self.frames.invalidate();
        Ok(())
    }

    fn finish_new_chat_failure(
        &mut self,
        identity: &str,
        previous: Option<&str>,
        error: anyhow::Error,
    ) {
        let Some(index) = self.chats.index_of(identity) else {
            return;
        };
        if !self.chats[index].shared.liveness.is_provisional() {
            return;
        }
        let entry = &self.chats[index];
        let holds_work = !entry.chat.input.text().is_empty()
            || !entry.chat.pictures.is_empty()
            || !entry.chat.prepared.is_empty()
            || self
                .workers
                .filesystem
                .pending(&format!("prepared:{identity}"))
            || entry.shared.pending_submission.is_some()
            || self.pending_pastes.contains(identity)
            || self.pending_attachment_chats.contains(identity)
            || self
                .staged_attachments
                .iter()
                .any(|(attachment, _)| attachment.reference().chat_identity == identity)
            || self
                .deferred_attachment_stages
                .iter()
                .any(|stage| stage.chat_identity == identity);
        let was_selected = self.active_chat == Some(index);
        if holds_work {
            self.chats[index].shared.liveness = SharedLiveness::NewChatFailed {
                problem: format!("{error:#}"),
            };
            self.notice = Some(Notice::navigation_detail(
                "notice.create_chat_retry",
                format!("{error:#}"),
            ));
        } else {
            self.remove_chat_entry_by_identity(identity);
            if was_selected {
                if let Some(index) = previous.and_then(|previous| self.chats.index_of(previous)) {
                    self.transition_active_chat(Some(index));
                    self.ensure_active_chat_visible();
                    self.restart_caret();
                }
            }
            self.notice = Some(Notice::navigation_detail(
                "notice.could_not_create_the_chat_3c19d5",
                format!("{error:#}"),
            ));
        }
        self.frames.invalidate();
    }

    pub(super) fn retry_provisional_chat(&mut self, index: usize) {
        if !matches!(
            self.chats[index].shared.liveness,
            SharedLiveness::NewChatFailed { .. }
        ) {
            return;
        }
        let identity = self.chats[index].identity().to_owned();
        let number = match self.chats[index].provisional_chat_number() {
            Ok(number) => number,
            Err(error) => {
                self.finish_new_chat_failure(&identity, None, error);
                return;
            }
        };
        let agent = self.chats[index].chat.agent;
        let initial_pi_model = self.chats[index].shared.pi_model_choice.clone();
        let target = identity.clone();
        let queued = self.queue_new_chat_record(
            agent,
            identity.clone(),
            format!("new-chat:{identity}"),
            Some(number),
            initial_pi_model,
            move |window, result| match result {
                Ok(entry) => {
                    window.adopt_created_chat(entry, false, false);
                }
                Err(error) => window.finish_new_chat_failure(&target, None, error),
            },
        );
        match queued {
            Ok(Some(_)) => {
                self.chats[index].shared.liveness = SharedLiveness::NewChatPending;
                if self.active_chat == Some(index) {
                    self.notice = None;
                }
            }
            Ok(None) => {}
            Err(error) => self.finish_new_chat_failure(&identity, None, error),
        }
        self.frames.invalidate();
    }

    /// Create the durable deferred record before adding an editable row.
    /// The New App form stays intact until this transaction succeeds.
    pub(super) fn create_new_chat(
        &mut self,
        agent: ChatAgent,
        initial_pi_model: Option<crate::ChatHostPiModelWire>,
        complete: impl FnOnce(&mut Self, Result<ChatEntry>) + Send + 'static,
    ) -> Result<()> {
        self.queue_new_chat_record(
            agent,
            new_chat_identity(),
            "new-chat".to_owned(),
            None,
            initial_pi_model,
            complete,
        )
        .map(|_| ())
    }

    fn queue_new_chat_record(
        &mut self,
        agent: ChatAgent,
        identity: String,
        key: String,
        reserved_id: Option<u64>,
        initial_pi_model: Option<crate::ChatHostPiModelWire>,
        complete: impl FnOnce(&mut Self, Result<ChatEntry>) + Send + 'static,
    ) -> Result<Option<u64>> {
        if reserved_id.is_none() {
            if let ChatAgent::Single { model } = agent {
                let backend = model.active_backend()?;
                ensure!(
                    self.settings.enabled_providers.contains(&backend),
                    "{} is disabled; enable it in Settings → Providers",
                    backend.label()
                );
            }
        }
        let id = reserved_id.unwrap_or(self.next_chat_id);
        let target = identity.clone();
        let store = self.chat_store.clone();
        let root = self.project_root.clone();
        if self.filesystem_once(
            key,
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Creating chat…"),
            move || -> Result<(ChatEntry, String)> {
                let identity = target;
                if reserved_id.is_some() {
                    store.recover_chat_publication_intents()?;
                    let path = store.log_path(&identity);
                    let loaded = match fs::symlink_metadata(&path) {
                        Ok(_) => open_chat_log(&path)?,
                        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                        Err(error) => return Err(error.into()),
                    };
                    if let Some(loaded) = loaded {
                        ensure!(loaded.header.uuid == identity && loaded.header.chat == id
                            && loaded.header.agent == agent, "the reserved chat identity has another creation record");
                        let mut entry = shared_entry_from_log(&store, loaded);
                        entry.shared.pi_model_choice = initial_pi_model;
                        return Ok((entry, format!("mutator_new_chat_creation_reconciled chat={id} identity={identity}\n")));
                    }
                }
                MutatorSettingsStore::open(&root)?.require_agent_enabled(agent)?;
                let (workspace, placement_lock) =
                    ChatWorkspace::plan_with_identity_reserved(&root, id, &identity, &store)?;
                let created_unix_ms = now_unix_ms();
                let recorder = store
                    .create_reserved_chat_recorder(&TranscriptRecord::Created {
                        schema: CHAT_LOG_SCHEMA,
                        uuid: identity.clone(),
                        chat: id,
                        agent: Some(agent),
                        backend: None,
                        model: None,
                        branch: workspace.branch.clone(),
                        worktree: workspace.path.clone(),
                        base_branch: workspace.base_branch.clone(),
                        base_oid: workspace.base_oid.clone(),
                        workspace_deferred: true,
                        worktrees_on_demand: true,
                        created_unix_ms,
                        repair: None,
                        duplicated_from: None,
                        duplicated_messages: None,
                        duplicate_request_id: None,
                    })
                    .context("record the deferred chat in the shared history store")?;
                // The independent placement record now carries the new-chat reservation for
                // every later selector, including before its final name is published.
                drop(placement_lock);
                // Before the chat is published, so none is ever listed, or
                // started, without the model chosen for it.
                let recorded = match &initial_pi_model {
                    Some(model) => {
                        let setting = super::pi_models::pi_model_setting(model);
                        store.write_pi_model_setting(&identity, &setting)
                    }
                    // An earlier attempt may have left another choice.
                    None if reserved_id.is_some() => store.clear_pi_model_setting(&identity),
                    None => Ok(()),
                };
                recorded.context("record this new chat's Pi model")?;
                let recorder = store
                    .publish_staged_recorder(&identity, recorder)
                    .context("publish the deferred chat in the shared history store")?;
                let publication = recorder.publication;
                let transcript_path = recorder.path.clone();
                let loaded = open_chat_log(&transcript_path)?
                    .context("new deferred chat has no complete identity record")?;
                let mut entry = shared_entry_from_log(&store, loaded);
                entry.shared.pi_model_choice = initial_pi_model;
                entry.shared.liveness = if publication == TranscriptPublication::Pending {
                    SharedLiveness::PublicationPending {
                        launch_after_publication: false,
                        next_retry: seeddesk_core::clock::behaviour(),
                        problem:
                            "the final history name is not durable yet; retrying automatically"
                                .to_owned(),
                    }
                } else {
                    SharedLiveness::Dormant
                };
                drop(recorder);
                let diagnostic = format!(
                    "mutator_chat_created_deferred chat={id} identity={identity} backend={} model={} frontend_pid={} worktree={} branch={} base_branch={} base_oid={}\n",
                    agent.diagnostic_backend(),
                    agent.diagnostic_model(),
                    std::process::id(),
                    workspace.path.display(),
                    workspace.branch,
                    workspace.base_branch,
                    workspace.base_oid,
                );
                Ok((entry, diagnostic))
            },
            move |window, result| match result {
                Ok((entry, diagnostic)) => {
                    complete(window, Ok(entry));
                    // Observers may act on this event, so publish it only
                    // after the retained record has reached the window.
                    let _ = diagnostic_line(diagnostic);
                }
                Err(error) => complete(window, Err(error)),
            },
        )? {
            if reserved_id.is_none() { self.next_chat_id = self.next_chat_id.saturating_add(1); }
            // Every caller creates this chat for the person: never a repair chat.
            self.note_person_created_chat(&identity);
            return Ok(Some(id));
        }
        Ok(None)
    }

    /// Create or rebind a mixed chat at the repair's base commit and start its host via the
    /// window's single guardian worker (parallel starts monopolize the guardian connection and
    /// break health checks); reuses an unbound chat left by an interrupted window.
    pub(super) fn create_merge_repair_chat(
        &mut self,
        operation_id: &str,
        base_oid: &str,
        repositories: &[seeddesk_workflow::merge_manager_protocol::RepairRepository],
        open_for_person: bool,
        prepared_draft: Option<String>,
    ) -> Result<()> {
        let socket_path = self
            .merge_manager
            .socket_path
            .clone()
            .context("merge manager interface is unavailable")?;
        if let Some(index) = self.chats.iter().position(|entry| {
            entry
                .chat
                .repair
                .as_ref()
                .is_some_and(|binding| binding.operation_id == operation_id)
                && entry.shared.workspace_present
        }) {
            if open_for_person {
                if let Some(draft) = prepared_draft {
                    if self.chats[index].chat.input.text().is_empty() {
                        self.chats[index].chat.input =
                            seeddesk_ui::text_edit::Editor::with_text(draft);
                    }
                }
                self.transition_active_chat(Some(index));
                self.manager_open = false;
                self.manager_detail = None;
                self.settings_open = false;
                self.archive_open = false;
                self.ensure_active_chat_visible();
                self.restart_caret();
                self.frames.invalidate();
            }
            let shared = &self.chats[index].shared;
            let (branch, worktree, base_oid) = (
                shared.branch.clone(),
                shared.worktree.clone(),
                shared.base_oid.clone(),
            );
            // The chat's worktree in each asset repository the repair names is
            // beside its SeedDesk worktree in its workspace.
            let app_worktrees = repositories
                .iter()
                .filter_map(|repository| {
                    let path = worktree.parent()?.join(&repository.name);
                    path.is_dir().then(|| {
                        seeddesk_workflow::merge_manager_protocol::RepositoryWorktree {
                            name: repository.name.clone(),
                            worktree: path,
                        }
                    })
                })
                .collect::<Vec<_>>();
            let operation_id = operation_id.to_owned();
            self.filesystem(
                format!("repair:{operation_id}"),
                crate::frontend::filesystem::ProgressLabel::navigation(
                    "progress.Binding repair chat…",
                ),
                move || {
                    register_merge_repair_chat(
                        &socket_path,
                        &operation_id,
                        &branch,
                        &worktree,
                        &base_oid,
                        app_worktrees,
                    )
                },
                |window, result| {
                    if let Err(error) = result {
                        window.notice = Some(Notice::navigation_detail(
                            "notice.could_not_hand_the_merge_manager_s_repair_to_its_876e5c",
                            format!("{error:#}"),
                        ));
                    }
                },
            )?;
            return Ok(());
        }
        let operation_id = operation_id.to_owned();
        let base_oid = base_oid.to_owned();
        let repositories = repositories.to_vec();
        let root = self.project_root.clone();
        let store = self.chat_store.clone();
        let id = self.next_chat_id;
        self.filesystem(
            format!("repair:{operation_id}"),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Creating repair chat…",
            ),
            move || -> Result<_> {
                let binding = MutatorRepairBinding {
                    operation_id: operation_id.clone(),
                    base_oid: base_oid.clone(),
                    diff_sha256: None,
                };
                let mut workspace = ChatWorkspace::create_for_merge_repair(&root, id, &base_oid)?;
                // The repair's chat works in each asset repository the repair
                // names too, from the manager's integration commit of it.
                workspace
                    .open_app_worktrees_at(&crate::repair_app_worktree_starts(&repositories)?)
                    .with_context(|| {
                        format!(
                            "open the repair chat's asset repository worktrees; it is retained at {}",
                            workspace.directory.display()
                        )
                    })?;
                let registration_workspace = workspace.clone();
                let entry = super::filesystem::create_retained_chat(
                    &store,
                    ChatAgent::Mixed,
                    id,
                    workspace,
                    Some(binding),
                    None,
                )?;
                register_merge_repair_chat(
                    &socket_path,
                    &operation_id,
                    &registration_workspace.branch,
                    &registration_workspace.path,
                    &registration_workspace.base_oid,
                    registration_workspace
                        .app_worktrees
                        .iter()
                        .map(|worktree| {
                            seeddesk_workflow::merge_manager_protocol::RepositoryWorktree {
                                name: worktree.repository.clone(),
                                worktree: worktree.path.clone(),
                            }
                        })
                        .collect(),
                )
                .with_context(|| {
                    format!(
                        "bind the chat at {} to the Merge Manager's repair",
                        registration_workspace.path.display()
                    )
                })?;
                Ok(entry)
            },
            move |window, result| match result {
                Ok(entry) => {
                    // Auto-repair chats start their host in the background without switching views;
                    // declined-dependency chats open for the user with the prepared draft and start
                    // no model.
                    if let Some(index) =
                        window.adopt_created_chat(entry, open_for_person, !open_for_person)
                    {
                        if let Some(draft) = prepared_draft {
                            window.chats[index].chat.input =
                                seeddesk_ui::text_edit::Editor::with_text(draft);
                            window.frames.invalidate();
                        }
                    }
                }
                Err(error) => {
                    window.notice = Some(Notice::navigation_detail("notice.could_not_create_the_merge_manager_s_repair_chat_0e3c1b", format!("{error:#}")))
                }
            },
        )?;
        self.next_chat_id = self.next_chat_id.saturating_add(1);
        Ok(())
    }

    /// Fork a chat's worktree and transcript (delegating live sources to their host and claiming
    /// dormant ones so neither mutates mid-copy); provider sessions are intentionally not copied
    /// since the fork may use a different model or provider.
    pub(super) fn duplicate_chat(
        &mut self,
        source_identity: &str,
        agent: ChatAgent,
    ) -> Result<usize> {
        let index = self
            .chats
            .index_of(source_identity)
            .context("the source chat is no longer listed")?;
        ensure!(
            !self.chats[index].prepared_deferred,
            "the source chat has a prepared opening preserved on disk which this window has not loaded yet; wait for it before duplicating the chat"
        );
        ensure!(
            !matches!(
                self.chats[index].shared.liveness,
                SharedLiveness::PreparedChatPending { .. }
            ),
            "the requested source chat is still finishing its durable preparation; wait for it to appear before duplicating it"
        );
        ensure!(
            !self.chats[index].shared.liveness.is_provisional(),
            "the source chat is still being saved; wait a moment before duplicating it"
        );
        ensure!(
            !matches!(
                self.chats[index].shared.liveness,
                SharedLiveness::PublicationPending { .. }
            ),
            "the source chat is still finishing its durable publication; wait for its retained status before duplicating it"
        );
        if self.chats[index].shared.host.is_some() {
            let (command, fresh) = {
                let shared = &self.chats[index].shared;
                frontend_duplicate_command(
                    &shared.pending_host_operations,
                    agent,
                    self.next_chat_id,
                )?
            };
            let admission = self.request_private_chat_host(index, command.clone());
            if fresh {
                // Reserve the numeric ID before the bounded worker enqueue so even when the queue
                // is full, an unrelated new chat cannot consume the ID before Duplicate retries.
                let reserved = frontend_duplicate_was_reserved(
                    &self.chats[index].shared.pending_host_operations,
                    &command,
                );
                if reserved {
                    self.next_chat_id = self.next_chat_id.saturating_add(1);
                }
            }
            admission?;
            self.frames.invalidate();
            return Ok(index);
        }

        let shared = &self.chats[index].shared;
        let (worktree, branch, base_branch, base_oid) = (
            shared.directory.clone(),
            shared.branch.clone(),
            shared.base_branch.clone(),
            shared.base_oid.clone(),
        );
        let source_name = self.chats[index].chat.custom_name.clone();
        let source_identity = source_identity.to_owned();
        let root = self.project_root.clone();
        let store = self.chat_store.clone();
        let id = self.next_chat_id;
        self.filesystem(format!("duplicate:{source_identity}"), crate::frontend::filesystem::ProgressLabel::navigation("progress.Duplicating chat…"), move || -> Result<ChatEntry> {
        let source_quiescence = store
            .claim_chat_quiescence(&source_identity)?
            .context(
                "another host or one of its provider/build processes still touches the source chat; duplicate it there or retry after it exits",
            )?;
        let source_log = store.log_path(&source_identity);
        let source_header = crate::open_chat_log_header(&source_log)?
            .context("source chat has no complete identity record")?;
        ensure!(
            source_header.worktree == worktree && source_header.branch == branch,
            "the source chat's identity changed while it was duplicated"
        );
        let _ = (&base_branch, &base_oid);
        let source_workspace = ChatWorkspace::attach_stored(&store, &root, &source_header)?;
        let source = open_chat_log(&source_log)?.context("source chat has no complete transcript")?;
        let source_messages_total = source.transcript_messages_total;
        let workspace = ChatWorkspace::duplicate(&source_workspace, id)?;
        let retained_path = workspace.directory.clone();
        for record in workspace.created_worktree_records()? {
            store.write_chat_worktree(&workspace.identity, &record)?;
        }
        let (source_attachments, destination_attachments, attachment_bundle) =
            duplicate_chat_attachments(&store, &source_identity, &workspace.identity)
                .with_context(|| {
                    format!(
                        "copy chat attachments; the duplicated worktree is retained at {}",
                        retained_path.display()
                    )
                })?;
        let created_unix_ms = now_unix_ms();
        let mut recorder = store
            .create_staged_recorder(&TranscriptRecord::Created {
                schema: CHAT_LOG_SCHEMA,
                uuid: workspace.identity.clone(),
                chat: id,
                agent: Some(agent),
                backend: None,
                model: None,
                branch: workspace.branch.clone(),
                worktree: workspace.directory.clone(),
                base_branch: workspace.base_branch.clone(),
                base_oid: workspace.base_oid.clone(),
                workspace_deferred: false,
                worktrees_on_demand: workspace.layout == crate::WorkspaceLayout::Workspace,
                created_unix_ms,
                repair: None,
                duplicated_from: Some(source_identity.to_owned()),
                duplicated_messages: Some(source_messages_total),
                duplicate_request_id: None,
            })?;
        if let Err(error) = record_duplicated_log(
            &source_log,
            &mut recorder,
            &source_attachments,
            &destination_attachments,
            &workspace.identity,
        ) {
            let _ = fs::remove_file(&recorder.path);
            return Err(error).with_context(|| {
                format!(
                    "copy the complete durable transcript; the duplicated worktree is retained at {}",
                    retained_path.display()
                )
            });
        }
        let destination_identity = workspace.identity.clone();
        let recorder = store
            .publish_staged_recorder(&destination_identity, recorder)?;
        let publication = recorder.publication;
        let transcript_path = recorder.path.clone();
        let loaded = open_chat_log(&transcript_path)?
            .context("retained duplicated chat has no complete identity record")?;
        let mut destination = shared_entry_from_log(&store, loaded);
        let shared = &mut destination.shared;
        if publication == TranscriptPublication::Pending {
            shared.liveness = SharedLiveness::PublicationPending {
                launch_after_publication: true,
                next_retry: seeddesk_core::clock::behaviour(),
                problem: "the final history name is not durable yet; retrying automatically"
                    .to_owned(),
            };
        }
        drop(recorder);
        if let Err(error) = attachment_bundle.commit() {
            // The transcript already commits the durable bundle, so a lock-retirement error is only
            // stale janitor cleanup; never fail here or a retry could duplicate the chat.
            let _ = diagnostic_line(format!(
                "mutator_attachment_bundle_retirement_deferred chat={destination_identity} reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
        if let Some(name) = source_name {
            store.write_chat_name(&destination_identity, &name)?;
            destination.chat.custom_name = Some(name);
        }
        drop(source_quiescence);
        let event = if publication == TranscriptPublication::Pending {
            "mutator_chat_duplicate_publication_pending"
        } else {
            "mutator_chat_duplicated"
        };
        let _ = diagnostic_line(format!(
            "{event} from={source_identity} chat={destination_identity} backend={} model={} messages={} worktree={} branch={}\n",
            agent.diagnostic_backend(), agent.diagnostic_model(), source_messages_total,
            retained_path.display(), workspace.branch,
        ));
        Ok(destination)

        }, |window, result| {
            match result {
                Ok(entry) => { window.adopt_created_chat(entry, true, true); }
                Err(error) => window.notice = Some(Notice::navigation_detail("notice.could_not_duplicate_the_chat_86fcd9", format!("{error:#}"))),
            }
        })?;
        self.next_chat_id = self.next_chat_id.saturating_add(1);
        Ok(index)
    }

    /// Take single-window ownership of a dormant chat's build proof off the Wayland thread
    /// (preventing cross-window edits before Try and syncing stale proofs) without starting a
    /// provider process, so stopped chats stay stopped.
    pub(super) fn adopt_dormant_build(&mut self, index: usize) -> Result<bool> {
        if self.chats[index].chat.archived {
            // Do not adopt proofs for archived chats, which are relinquishing their host and
            // worktree; if unarchived before cleanup retires the proof, it becomes adoptable again.
            return Ok(false);
        }
        let shared = &self.chats[index].shared;
        if shared.liveness != SharedLiveness::Dormant || shared.host_start_pending {
            return Ok(false);
        }
        let prior_incarnation_inactive = !shared.owner_active;
        self.enqueue_chat_host_start(
            index,
            FrontendHostStartPurpose::DormantBuild,
            prior_incarnation_inactive,
        )?;
        Ok(true)
    }

    /// Start the chat host off the Wayland thread for a pending submission; host_start_pending only
    /// prevents queue flooding during worktree materialization, while the checkpointed submission
    /// drives retries across restarts.
    pub(super) fn start_submission_host(&mut self, index: usize) -> Result<()> {
        self.start_chat_host(index, FrontendHostStartPurpose::Submission)
    }

    /// Claim and start a chat's host process asynchronously via the window's single guardian
    /// worker, serializing all guardian RPCs so concurrent health checks queue behind starts
    /// instead of failing.
    pub(super) fn start_chat_host(
        &mut self,
        index: usize,
        purpose: FrontendHostStartPurpose,
    ) -> Result<()> {
        ensure!(
            !self.chats[index].prepared_deferred,
            "this chat has a prepared opening preserved on disk which this window has not loaded yet"
        );
        let shared = &self.chats[index].shared;
        ensure!(
            !matches!(
                shared.liveness,
                SharedLiveness::PreparedChatPending { .. }
            ),
            "this requested chat is still finishing its durable preparation; it takes a moment more before anything can be sent"
        );
        ensure!(
            !shared.liveness.is_provisional(),
            "this new chat is still being saved; it takes a moment more before anything can be sent"
        );
        ensure!(
            !matches!(
                shared.liveness,
                SharedLiveness::PublicationPending { .. }
            ),
            "this chat is safely retained and still finishing its durable publication; wait for its status line before sending"
        );
        let prior_incarnation_inactive = match submission_host_start_action(
            shared.host.is_some(),
            shared.owner_active,
            &shared.liveness,
            shared.host_start_pending,
        ) {
            SubmissionHostStartAction::Wait => return Ok(()),
            SubmissionHostStartAction::Start {
                prior_incarnation_inactive,
            } => prior_incarnation_inactive,
        };
        self.enqueue_chat_host_start(index, purpose, prior_incarnation_inactive)
    }

    fn enqueue_chat_host_start(
        &mut self,
        index: usize,
        purpose: FrontendHostStartPurpose,
        prior_incarnation_inactive: bool,
    ) -> Result<()> {
        ensure!(
            self.guardian_hosts.is_some(),
            "{}",
            crate::ui::view::panels_localization::text("chat.start_unavailable_reason")
        );
        if let Some(reason) = self.chats[index].shared.startup_refusal {
            bail!("{}", reason.explanation());
        }
        let identity = self.chats[index].shared.identity.clone();
        let request = FrontendGuardianOperationRequest {
            identity: identity.clone(),
            operation: FrontendGuardianOperation::Start {
                purpose,
                prior_incarnation_inactive,
            },
            admitted_at: seeddesk_core::clock::measurement(),
        };
        match self.workers.guardian_operation_sender.try_send(request) {
            Ok(()) => {
                self.chats[index].shared.host_start_pending = true;
                self.chats[index].shared.host_start_requested_unix_ms = now_unix_ms();
                self.frames.invalidate();
                let _ = diagnostic_line(format!(
                    "mutator_chat_host_start_admitted chat={identity}\n"
                ));
                Ok(())
            }
            Err(TrySendError::Full(_)) => {
                bail!("the bounded chat-start queue is full; retry this chat")
            }
            Err(TrySendError::Disconnected(_)) => {
                bail!("the background chat-start worker stopped")
            }
        }
    }

    /// The refusal this chat's host recorded for the start that just failed,
    /// if it recorded one at or after this window asked for that start.
    pub(super) fn fresh_startup_refusal(
        &self,
        index: usize,
    ) -> Option<crate::ChatStartupRefusalReason> {
        let shared = &self.chats[index].shared;
        self.chat_store
            .read_chat_startup_refusal(&shared.identity)
            .filter(|refusal| refusal.at_unix_ms >= shared.host_start_requested_unix_ms)
            .map(|refusal| refusal.reason)
    }

    /// Halt automatic startup retries after a host refusal and notify the user once, preserving
    /// queued messages, merges, or conversions for the next manual attempt.
    pub(super) fn refuse_chat_startup(
        &mut self,
        index: usize,
        reason: crate::ChatStartupRefusalReason,
    ) {
        let detail = (reason == crate::ChatStartupRefusalReason::ReadOnlyDirectory)
            .then(|| {
                self.chat_store
                    .read_chat_startup_refusal(&self.chats[index].shared.identity)
                    .filter(|refusal| refusal.reason == reason)
                    .and_then(|refusal| refusal.detail)
            })
            .flatten();
        let shared = &mut self.chats[index].shared;
        let first = shared.startup_refusal.replace(reason).is_none();
        if first {
            let _ = diagnostic_line(format!(
                "mutator_chat_startup_refusal_shown chat={} reason={reason}\n",
                shared.identity
            ));
        }
        let message = match detail {
            Some(detail) => format!("{} ({detail})", reason.explanation()),
            None => reason.explanation().to_owned(),
        };
        self.report_chat_failure(index, message);
        self.frames.invalidate();
    }

    pub(super) fn attach_local_chat_host(
        &mut self,
        index: usize,
        descriptor: GuardianHostedChatDescriptor,
        prior_incarnation_inactive: bool,
    ) -> Result<()> {
        let identity = self.chats[index].shared.identity.clone();
        let worktree = self.chats[index].shared.worktree.clone();
        ensure!(
            descriptor.identity == identity,
            "guardian attached the wrong chat host"
        );
        let shared = &mut self.chats[index].shared;
        let replacing_host = shared.host.as_ref().is_some_and(|old| old != &descriptor);
        // Clear any prior host's snapshot backoff when attaching a new or restarted host; otherwise
        // a waiting chat stayed "unknown" until the dead predecessor's retry timer expired.
        if prior_incarnation_inactive || shared.host.as_ref() != Some(&descriptor) {
            self.readiness.host_retry.remove(&identity);
        }
        shared.host_start_pending = false;
        shared.host_revision = 0;
        shared.host_snapshot_answered = false;
        shared.owner_socket = self.chat_store.directory.join(&descriptor.ipc_socket_name);
        shared.host = Some(descriptor.clone());
        shared.owner_active = true;
        shared.owner_recorded = true;
        if prior_incarnation_inactive || replacing_host {
            reset_restarted_host_frontend_state(
                &mut shared.pending_host_operations,
                &mut shared.pending_host_snapshot,
                &mut shared.host_revision,
                &mut shared.submission_described_from,
            );
        }
        shared.liveness = SharedLiveness::Live {
            status: "connecting through isolated chat host".to_owned(),
            accepts_handover: false,
            submission_fenced: true,
        };
        shared.probe_requested = true;
        diagnostic_line(format!(
            "mutator_frontend_attached chat={identity} guardian_epoch={} frontend_pid={} host_pid={} worktree={} ipc={}\n",
            descriptor.guardian_epoch,
            std::process::id(),
            descriptor.host_pid,
            worktree.display(),
            descriptor.ipc_socket_name,
        ))?;
        if std::mem::take(&mut self.chats[index].shared.stop_after_start) {
            self.request_private_chat_host(index, ChatHostWireCommand::Stop)?;
            let shared = &mut self.chats[index].shared;
            let fence = shared.submission_stop_fence();
            if let Some(pending) = shared.pending_submission.as_mut() {
                pending.after_explicit_stop = fence;
            }
        }
        Ok(())
    }

    pub(super) fn select_chat(&mut self, index: usize) {
        self.reset_composition();
        if self.chats.get(index).is_some_and(|entry| {
            matches!(
                entry.shared.liveness,
                SharedLiveness::PreparedChatPending { .. }
            )
        }) {
            let identity = self.chats[index].identity().to_owned();
            self.request_selection_of_preparing_chat(identity);
            self.notice = Some(Notice::navigation_text(
                "notice.this_requested_chat_is_still_being_prepared_it_w_726c38",
            ));
            self.frames.invalidate();
            return;
        }
        // The person's latest choice, even of the chat already open, replaces
        // a chat they clicked earlier while it was still being prepared.
        if std::mem::take(&mut self.requested_chat_selection_by_click) {
            self.requested_chat_selection = None;
        }
        if !chat_selection_changes_view(
            self.active_chat,
            self.content_panel_open(),
            index,
            self.chats.len(),
        ) {
            return;
        }
        self.close_template_dialog();
        self.transition_active_chat(Some(index));
        let shared = &mut self.chats[index].shared;
        // Opening a chat that could not start is the person asking for it
        // again: whatever is waiting in it tries once more from here.
        shared.retry_refused_startup();
        // Answer "is its window still there?" for the reader now, not at the
        // probe interval's leisure.
        shared.probe_requested = true;
        self.manager_open = false;
        self.manager_detail = None;
        self.settings_open = false;
        self.notice = None;
        self.show_restored_draft_notice(index);
        self.reveal_chat_row(index);
        self.ensure_active_chat_visible();
        self.restart_caret();
        if let Some(entry) = self.active_entry() {
            let shared = &entry.shared;
            let chat = shared.identity.clone();
            let _ = diagnostic_line(format!(
                "mutator_chat_selected chat={chat} backend={}\n",
                entry.chat.agent.diagnostic_backend()
            ));
        }
    }

    /// Open a chat:IDENTITY link by resolving the identity at click time, since rows may reorder,
    /// appear, archive, or restore after layout.
    pub(super) fn select_linked_chat(&mut self, identity: &str) -> Result<bool> {
        let Some((index, archived)) = linked_chat_selection(
            self.chats
                .iter()
                .map(|entry| (entry.identity(), entry.chat.archived, entry.chat.deleting)),
            identity,
        ) else {
            bail!("That chat is not available here. It may have been deleted.");
        };
        if matches!(
            self.chats[index].shared.liveness,
            SharedLiveness::PreparedChatPending { .. }
        ) {
            bail!(
                "That chat is still being prepared. Try the link again once it appears in the sidebar."
            );
        }

        self.close_picker();
        self.close_chat_menu();

        // Keep the destination's row beside the conversation it opened. An
        // archived chat may no longer have a worktree, so the optional
        // worktree-only filter cannot remain between the reader and its row.
        self.archive_open = archived;
        if archived {
            self.archive_workspaces_only = false;
        }
        self.clamp_sidebar_scroll();
        self.select_chat(index);
        self.ensure_active_chat_visible();
        self.frames.invalidate();
        Ok(archived)
    }

    pub(super) fn step_chat_selection(&mut self, down: bool) {
        let Some(active) = self.active_chat else {
            return;
        };
        let Some(index) = stepped_chat_selection(&self.visible_chats(), active, down) else {
            return;
        };
        self.select_chat(index);
    }

    /// Cycle through chats awaiting attention on primary click (wrapping around); no-op when empty
    /// so a stray primary click cannot end attention silence (reserved for secondary press).
    pub(super) fn cycle_attention_chat(&mut self) {
        let waiting = self.attention_chats();
        let Some(index) = next_attention_chat(&waiting, self.active_chat) else {
            return;
        };
        self.close_picker();
        self.close_chat_menu();
        // A durable confirmation may survive a stale archive marker. Open
        // the list that actually contains its row so the card is visible.
        self.archive_open = self.chats[index].chat.archived;
        self.clamp_sidebar_scroll();
        self.select_chat(index);
        // Explicitly scroll the row into view because select_chat skips scrolling when active_chat
        // is unchanged (e.g. toggling back from Archive to the already-active chat).
        self.ensure_active_chat_visible();
        self.frames.invalidate();
        let _ = diagnostic_line(format!(
            "mutator_attention_cycled chat={} waiting={}\n",
            self.chats[index].identity(),
            waiting.len()
        ));
    }

    /// A secondary press on the attention sign cycles enabled, silenced for
    /// five minutes, and silenced until enabled again. The choice is shared
    /// through the settings file every window of this repository reads.
    pub(crate) fn cycle_attention_silence(&mut self) {
        let silence = self.attention_silence_now().next(now_unix_ms());
        let store = self.settings_store.clone();
        let queued = self.filesystem(
            "settings".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving settings…"),
            move || (store.set_attention_silence(silence), store.revision()),
            move |window, (result, revision)| {
                match result {
                    Ok(()) => {
                        window.shared_settings_revision = revision;
                        window.adopt_attention_silence(silence);
                        let _ = diagnostic_line(match silence {
                            AttentionSilence::Temporary(_) => format!(
                                "mutator_attention_silenced seconds={}\n",
                                crate::ATTENTION_SILENCE_MILLIS / 1000
                            ),
                            AttentionSilence::UntilEnabled => {
                                "mutator_attention_silenced until=enabled\n".to_owned()
                            }
                            AttentionSilence::Enabled => {
                                "mutator_attention_unsilenced reason=pressed\n".to_owned()
                            }
                        });
                    }
                    Err(error) => {
                        let key = match silence {
                            AttentionSilence::Temporary(_) => {
                                "notice.attention_silence_temporary_failed"
                            }
                            AttentionSilence::UntilEnabled => "notice.attention_silence_off_failed",
                            AttentionSilence::Enabled => "notice.attention_silence_on_failed",
                        };
                        window.notice = Some(Notice::navigation_detail(key, format!("{error:#}")));
                    }
                }
                window.frames.invalidate();
            },
        );
        self.disk_error(queued);
    }

    /// Switch active_chat through this single choke point so departing chats release recomputable
    /// caches and undo history (never drafts or attachments) without raising spurious user-facing
    /// memory notices.
    pub(super) fn transition_active_chat(&mut self, next: Option<usize>) {
        self.transition_active_chat_with_cause(next, ChatTransitionCause::Navigate);
    }

    pub(super) fn restore_active_chat(&mut self, next: usize) -> bool {
        self.transition_active_chat_with_cause(Some(next), ChatTransitionCause::Restore)
    }

    fn transition_active_chat_with_cause(
        &mut self,
        next: Option<usize>,
        cause: ChatTransitionCause,
    ) -> bool {
        if next.is_some_and(|index| {
            self.workers
                .filesystem
                .pending(&format!("archive:{}", self.chats[index].identity()))
        }) {
            return false;
        }
        let _operation = self.operation_span(Operation::ChatSwitch);
        debug_assert!(next.is_none_or(|index| index < self.chats.len()));
        if let Some(index) = next.filter(|&index| !self.chats[index].needs_maintenance()) {
            // Historical rows are refreshed by name when opened, without
            // restarting their owner or resuming background catalog sweeps.
            self.readiness
                .sidecars
                .insert(self.chats[index].identity().to_owned());
            self.next_shared_poll = Some(seeddesk_core::clock::behaviour());
        }
        // Opening one chat on its own is what ends a selection of several,
        // however it was opened: a plain press on a row, Alt and an arrow,
        // the attention sign, a link in a message.
        if cause == ChatTransitionCause::Navigate {
            if let Some(index) = next {
                let opened = self.chats[index].identity().to_owned();
                self.end_chat_selection(Some(opened));
            }
            self.close_wishlist();
            // Reaching for a chat leaves the Flake hunt and Test Jobs panels. The
            // automation putting a finished repair chat away is not reaching for
            // anything, and must not close a panel the person is reading.
            if next.is_some() {
                self.flake_hunt = None;
                self.close_release_gate();
                *self.test_jobs = None;
                self.close_chat_search();
            }
            // Any explicit conversation transition supersedes the startup
            // selection. In particular, a user who selects another discovered chat
            // must not be pulled back when the old target appears later.
            self.restored_active_chat = None;
        }
        if self.active_chat == next {
            self.enforce_ui_projection_budget(next);
            if let Some(index) = next {
                self.show_restored_draft_notice(index);
            }
            return true;
        }
        // The header selection addresses the path of the chat being left.
        // It is deliberately frontend-only and never follows the same screen
        // coordinates onto another chat's path.
        self.worktree_path_selection = None;
        self.candidate_advisory_open = false;
        self.close_changed_files();
        self.close_picture_viewer();
        self.close_handover_menu();
        self.close_find();
        self.close_plan_view();
        // What a chat's plan marks as changed is measured from the moment the
        // reader last left that chat, here.
        let now = crate::now_unix_ms();
        if let Some(previous) = self.active_chat {
            let chat = &mut self.chats[previous].chat;
            chat.plan_left_unix_ms = Some(now);
            chat.plan_selection = None;
        }
        if let Some(index) = next {
            let chat = &mut self.chats[index].chat;
            chat.plan_marks_since = chat.plan_left_unix_ms;
        }
        // Both topic cards belong to this conversation: the chooser relies on
        // its emptiness, while the naming card owns a snapshot of its first
        // message. Neither follows a reader into another chat.
        self.close_template_dialog();

        if let Some(previous) = self
            .active_chat
            .filter(|&previous| !self.chat_is_multi_selected(previous))
        {
            self.chats[previous].shared.window_control_pick_pending = None;
            let cold = !self.chats[previous].needs_maintenance();
            self.chats[previous].chat.trim_retained_transcript_to(
                if cold { 1 } else { 64 },
                if cold {
                    0
                } else {
                    MAX_INACTIVE_TRANSCRIPT_BYTES
                },
            );
            self.chats[previous]
                .chat
                .draft_geometry
                .borrow_mut()
                .release();
            let released = self.chats[previous].chat.release_inactive_projection();
            if released.released_undo
                || released.released_selection
                || released.released_rich_items > 0
                || released.released_cache_bytes > 0
            {
                let _ = diagnostic_line(format!(
                    "mutator_inactive_projection_released chat={} undo={} selection={} rich_items={} cache_bytes={}\n",
                    self.chats[previous].identity(),
                    released.released_undo,
                    released.released_selection,
                    released.released_rich_items,
                    released.released_cache_bytes,
                ));
            }
        }
        self.active_chat = next;
        if let Some(index) = next {
            self.request_transcript_restore(index);
        }
        self.enforce_ui_projection_budget(next);
        if let Some(index) = next {
            self.show_restored_draft_notice(index);
        }
        true
    }

    /// Enqueue a full transcript restore if the projection lags behind its log; keyed by identity
    /// (since chats permutes while in flight) and serialized to one worker regardless of rapid
    /// switching.
    pub(super) fn request_transcript_restore(&mut self, index: usize) {
        let entry = &self.chats[index];
        if !transcript_projection_is_behind(&entry.shared, &entry.chat.core) {
            return;
        }
        queue_transcript_restore(
            &mut self.transcript_restore_queue,
            self.transcript_restore
                .as_ref()
                .map(|restore| restore.identity.as_str()),
            entry.identity(),
        );
    }

    pub(super) fn request_history_window(&mut self, index: usize, anchor: crate::HistoryAnchor) {
        self.request_history_window_from(index, anchor, true);
    }

    pub(super) fn request_history_scroll(&mut self, index: usize, anchor: crate::HistoryAnchor) {
        self.request_history_window_from(index, anchor, false);
    }

    fn request_history_window_from(
        &mut self,
        index: usize,
        anchor: crate::HistoryAnchor,
        retry: bool,
    ) {
        if self.active_chat != Some(index) {
            return;
        }
        let width = self.transcript_width();
        let identity = self.chats[index].identity().to_owned();
        let tail = &self.chats[index].shared.tail;
        let source = (tail.device, tail.inode, tail.committed_position);
        let chat = &mut self.chats[index].chat;
        if !retry && chat.history_failure == Some(source) {
            return;
        }
        chat.history_failure = None;
        if chat.history_request == Some(anchor) {
            return;
        }
        if chat
            .history_window
            .as_ref()
            .is_some_and(|window| window.contains(anchor))
            && !chat
                .history_index
                .as_ref()
                .is_some_and(|cached| cached.corrupt_at.is_some())
        {
            let pixels = chat
                .history_window
                .as_ref()
                .and_then(|window| {
                    let rank = anchor.message.checked_sub(window.base)?;
                    let range = window.portions.get(rank)?;
                    let message = window.messages.get(rank)?;
                    Some(crate::history_prefix_height(
                        &self.font,
                        self.sidebar_width,
                        width,
                        message,
                        anchor.byte.saturating_sub(range.start),
                        !matches!(chat.quarantine, crate::store::QuarantineState::Absent),
                        &mut chat.picture_cache.borrow_mut(),
                    ))
                })
                .unwrap_or(0);
            chat.history_generation = chat.history_generation.wrapping_add(1);
            chat.history_request = None;
            chat.history_target = None;
            chat.history_scroll = None;
            chat.history_pixels = pixels;
            self.transcript_restore_queue
                .retain(|queued| queued != &identity);
            chat.scroll = TranscriptScroll::Held {
                message: anchor.message,
                pixels,
            };
            chat.invalidate_layout();
            self.frames.invalidate();
            return;
        }
        if let Err(error) = chat.hold_current_reader() {
            chat.history_failure = Some(source);
            self.notice = Some(Notice::navigation_detail(
                "notice.reserve_history_failed",
                format!("{error:#}"),
            ));
            self.frames.invalidate();
            return;
        }
        chat.history_generation = chat.history_generation.wrapping_add(1);
        chat.history_request = Some(anchor);
        chat.history_pixels = 0;
        chat.history_scroll = None;
        chat.history_target = None;
        chat.history_lifetime
            .get_or_insert_with(|| std::sync::Arc::new(()));
        // A newer navigation remains queued even while the older generation
        // is being read. Its old reply will fail the generation fence.
        queue_transcript_restore(&mut self.transcript_restore_queue, None, &identity);
        self.frames.invalidate();
    }

    pub(super) fn active_chat_needs_navigation_restore(&self) -> bool {
        let Some(index) = self.active_chat else {
            return false;
        };
        let entry = &self.chats[index];
        let source = (
            entry.shared.tail.device,
            entry.shared.tail.inode,
            entry.shared.tail.committed_position,
        );
        // A view a press opened is measured whole after its page shows,
        // as its read no longer does it first.
        let needs_navigation = entry.chat.core.transcript_base > 0
            || entry.chat.history_navigation.is_some()
            || entry.chat.history_window.is_some()
            || !entry.chat.core.truncated_transcript_ordinals.is_empty();
        needs_navigation
            && entry.chat.history_failure != Some(source)
            && entry.chat.history_navigation.as_ref().is_none_or(|nav| {
                nav.horizon < source.2 || !nav.matches(self.sidebar_width, self.transcript_width())
            })
    }

    pub(super) fn transcript_restore_poll_needed(&self) -> bool {
        if let Some(pending) = self.transcript_restore.as_ref() {
            let needs_supersede = pending.superseded.as_ref().is_some_and(|superseded| {
                !superseded.load(std::sync::atomic::Ordering::Acquire)
                    && self
                        .chats
                        .by_identity(&pending.identity)
                        .is_some_and(|entry| entry.chat.history_request.is_some())
            });
            return pending.result.is_ready() || needs_supersede;
        }
        !self.transcript_restore_queue.is_empty() || self.active_chat_needs_navigation_restore()
    }

    /// Drive transcript restores on every Wayland turn rather than the shared-store poll cadence so
    /// opening a chat displays full history without visible delay.
    pub(super) fn poll_transcript_restores(&mut self) {
        let _operation = self.operation_span(Operation::TranscriptRestore);
        if let Some(pending) = self.transcript_restore.as_ref() {
            // A press waiting for this chat's history is answered before the
            // chat is measured whole: the measurement stops at its next
            // message and is asked for again once the press is answered.
            if let Some(superseded) = &pending.superseded {
                if self
                    .chats
                    .by_identity(&pending.identity)
                    .is_some_and(|entry| entry.chat.history_request.is_some())
                {
                    superseded.store(true, std::sync::atomic::Ordering::Release);
                }
            }
            match pending.result.try_recv() {
                Ok(result) => {
                    let elapsed = seeddesk_core::clock::measured_since(pending.started);
                    self.transcript_restore = None;
                    self.adopt_transcript_restore(result, elapsed);
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    let _ = diagnostic_line(format!(
                        "mutator_transcript_restore_lost chat={}\n",
                        pending.identity
                    ));
                    self.transcript_restore = None;
                }
            }
        }
        if self.active_chat_needs_navigation_restore() {
            if let Some(index) = self.active_chat {
                let entry = &mut self.chats[index];
                entry
                    .chat
                    .history_lifetime
                    .get_or_insert_with(|| std::sync::Arc::new(()));
                queue_transcript_restore(
                    &mut self.transcript_restore_queue,
                    None,
                    entry.identity(),
                );
            }
        }
        let navigation_width = self.transcript_width();
        while let Some(identity) = self.transcript_restore_queue.pop_front() {
            let Some(index) = self.chats.index_of(&identity) else {
                continue;
            };
            let entry = &mut self.chats[index];
            let shared = &entry.shared;
            if shared.liveness.is_settling() {
                // The chat has no durable log yet, so the loader has no stable
                // path to read. Selecting the chat again once it has one asks
                // for this afresh.
                continue;
            }
            if entry.chat.history_request.is_none()
                && entry.chat.history_lifetime.is_none()
                && !transcript_projection_is_behind(shared, &entry.chat.core)
            {
                continue;
            }
            let path = shared.tail.path.clone();
            let (sender, result) = mpsc::sync_channel(1);
            let navigation_only =
                entry.chat.history_request.is_none() && entry.chat.history_lifetime.is_some();
            let superseded = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let mut measuring = None;
            let spawned = if let Some(anchor) = entry.chat.history_request.or_else(|| {
                navigation_only.then_some(crate::HistoryAnchor {
                    message: entry.chat.core.transcript_base,
                    byte: 0,
                })
            }) {
                let reuse_window = entry
                    .chat
                    .history_window
                    .as_ref()
                    .zip(entry.chat.history_index.as_ref())
                    .is_some_and(|(window, cached)| {
                        window.contains(anchor)
                            && window.device == cached.device
                            && window.inode == cached.inode
                            && window.horizon == cached.horizon
                    });
                super::chat_catalog::spawn_history_restore(
                    identity.clone(),
                    path,
                    entry.chat.history_generation,
                    entry.shared.tail.committed_position,
                    anchor,
                    entry.chat.history_index.take(),
                    entry.chat.history_target.take(),
                    reuse_window,
                    navigation_only,
                    crate::HistoryLayoutContext {
                        sidebar: self.sidebar_width,
                        width: navigation_width,
                        appearance: seeddesk_ui::appearance::current(),
                        font: self.font.layout_worker_font(),
                        outside: !matches!(
                            entry.chat.quarantine,
                            crate::store::QuarantineState::Absent
                        ),
                    },
                    std::sync::Arc::downgrade(
                        entry
                            .chat
                            .history_lifetime
                            .as_ref()
                            .expect("a requested reader has a lifetime"),
                    ),
                    Arc::clone(&superseded),
                    sender,
                )
                .inspect(|()| {
                    measuring = navigation_only.then_some(superseded);
                })
            } else {
                spawn_transcript_restore(identity.clone(), path, sender)
            };
            match spawned {
                Ok(()) => {
                    self.transcript_restore = Some(PendingTranscriptRestore {
                        identity,
                        started: seeddesk_core::clock::measurement(),
                        history_generation: entry
                            .chat
                            .history_request
                            .map(|_| entry.chat.history_generation),
                        result,
                        superseded: measuring,
                    });
                }
                Err(error) => {
                    if entry.chat.history_request.take().is_some() {
                        entry.chat.history_failure = Some((
                            entry.shared.tail.device,
                            entry.shared.tail.inode,
                            entry.shared.tail.committed_position,
                        ));
                        self.notice = Some(Notice::navigation_detail(
                            "notice.start_history_failed",
                            format!("{error:#}"),
                        ));
                        self.frames.invalidate();
                    }
                    let _ = diagnostic_line(format!(
                        "mutator_transcript_restore_start_failed chat={identity} reason={}\n",
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                }
            }
            return;
        }
    }

    /// Apply a completed transcript restore; failures leave the existing projection and durable log
    /// untouched so no messages are lost.
    pub(super) fn adopt_transcript_restore(
        &mut self,
        result: TranscriptRestoreResult,
        elapsed: Duration,
    ) {
        let TranscriptRestoreResult {
            identity,
            outcome,
            history,
        } = result;
        if let Some(history) = history {
            let Some(index) = self
                .active_chat
                .filter(|index| self.chats[*index].identity() == identity)
            else {
                return;
            };
            let entry = &mut self.chats[index];
            let metadata = history.index.filter(|metadata| {
                metadata.identity == identity
                    && metadata.device == entry.shared.tail.device
                    && metadata.inode == entry.shared.tail.inode
            });
            if let Some(metadata) = metadata.as_ref() {
                if let Some(navigation) = metadata.navigation.as_ref().and_then(|navigation| {
                    Arc::clone(navigation).downcast::<HistoryNavigation>().ok()
                }) {
                    entry.chat.history_navigation = Some(navigation);
                }
            }
            if history.navigation_only {
                if entry.chat.history_lifetime.is_none() {
                    return;
                }
                if let Ok(Some(log)) = outcome {
                    if log.header.uuid == identity
                        && log.tail.device == entry.shared.tail.device
                        && log.tail.inode == entry.shared.tail.inode
                        && log.tail.committed_position >= entry.shared.tail.committed_position
                    {
                        install_restored_transcript(&mut entry.shared, &mut entry.chat, log);
                    }
                }
                match (metadata, history.outcome) {
                    (Some(metadata), Ok(_)) => {
                        entry.chat.history_index = Some(metadata);
                    }
                    (_, Err(error)) => {
                        entry.chat.history_failure = Some((
                            entry.shared.tail.device,
                            entry.shared.tail.inode,
                            history.minimum_horizon,
                        ));
                        self.notice = Some(Notice::navigation_block(
                            "notice.measure_history_failed",
                            &[],
                            Some(format!("{error:#}")),
                        ));
                    }
                    _ => {}
                }
                entry.chat.invalidate_layout();
                self.frames.invalidate();
                return;
            }
            if entry.chat.history_generation != history.generation
                || entry.chat.history_request.is_none()
            {
                // A superseded window has no authority, but its metadata still
                // describes this reader's same complete prefix.
                if entry.chat.history_lifetime.is_some() {
                    if let Some(metadata) = metadata.filter(|metadata| {
                        entry
                            .chat
                            .history_index
                            .as_ref()
                            .is_none_or(|cached| cached.horizon <= metadata.horizon)
                    }) {
                        entry.chat.history_index = Some(metadata);
                    }
                }
                return;
            }
            let source = (
                entry.shared.tail.device,
                entry.shared.tail.inode,
                history.minimum_horizon,
            );
            match (metadata, history.outcome) {
                (Some(metadata), Ok(Some(window)))
                    if window.device == metadata.device
                        && window.inode == metadata.inode
                        && window.horizon == metadata.horizon =>
                {
                    // Preserve the viewport's message, and compensate only
                    // for source added/removed before it in a large portion.
                    if let Some(TranscriptScroll::Held { message, pixels }) =
                        entry.chat.history_scroll
                    {
                        let old = entry.chat.history_window.as_ref().and_then(|old| {
                            let rank = message.checked_sub(old.base)?;
                            Some((old.portions.get(rank)?.start, old.messages.get(rank)?))
                        });
                        let new = message.checked_sub(window.base).and_then(|rank| {
                            Some((window.portions.get(rank)?.start, window.messages.get(rank)?))
                        });
                        if let (Some((old_start, old_message)), Some((new_start, new_message))) =
                            (old, new)
                        {
                            let outside = !matches!(
                                entry.chat.quarantine,
                                crate::store::QuarantineState::Absent
                            );
                            let mut pictures = entry.chat.picture_cache.borrow_mut();
                            let adjustment = if old_start > new_start {
                                crate::history_prefix_height(
                                    &self.font,
                                    self.sidebar_width,
                                    self.width as i32,
                                    new_message,
                                    old_start - new_start,
                                    outside,
                                    &mut pictures,
                                )
                            } else {
                                -crate::history_prefix_height(
                                    &self.font,
                                    self.sidebar_width,
                                    self.width as i32,
                                    old_message,
                                    new_start - old_start,
                                    outside,
                                    &mut pictures,
                                )
                            };
                            entry.chat.history_scroll = Some(TranscriptScroll::Held {
                                message,
                                pixels: pixels.saturating_add(adjustment),
                            });
                        }
                    } else if window.anchor.byte > 0 {
                        if let Some(rank) = window.anchor.message.checked_sub(window.base) {
                            if let (Some(portion), Some(message)) =
                                (window.portions.get(rank), window.messages.get(rank))
                            {
                                let prefix = crate::history_prefix_height(
                                    &self.font,
                                    self.sidebar_width,
                                    self.width as i32,
                                    message,
                                    window.anchor.byte.saturating_sub(portion.start),
                                    !matches!(
                                        entry.chat.quarantine,
                                        crate::store::QuarantineState::Absent
                                    ),
                                    &mut entry.chat.picture_cache.borrow_mut(),
                                );
                                entry.chat.history_pixels =
                                    entry.chat.history_pixels.saturating_add(prefix);
                            }
                        }
                    }
                    entry.chat.install_history_window(metadata, window);
                    self.frames.invalidate();
                }
                (Some(metadata), Ok(None))
                    if entry.chat.history_request.is_some_and(|anchor| {
                        entry.chat.history_window.as_ref().is_some_and(|window| {
                            window.contains(anchor)
                                && window.device == metadata.device
                                && window.inode == metadata.inode
                                && window.horizon == metadata.horizon
                        })
                    }) =>
                {
                    let anchor = entry
                        .chat
                        .history_request
                        .expect("the reused view was requested");
                    entry.chat.history_index = Some(metadata);
                    entry.chat.history_failure = None;
                    entry.chat.scroll = TranscriptScroll::Held {
                        message: anchor.message,
                        pixels: entry.chat.history_pixels,
                    };
                    entry.chat.invalidate_layout();
                    // The press that asked for this view is answered by the
                    // frame showing it, not by whatever draws next.
                    self.frames.invalidate();
                }
                (metadata, outcome) => {
                    if let Some(metadata) = metadata {
                        entry.chat.history_index = Some(metadata);
                    }
                    if entry.chat.history_failure != Some(source) {
                        self.notice = Some(match outcome {
                            Err(error) => Notice::navigation_detail(
                                "notice.history_read_failed",
                                format!("{error:#}"),
                            ),
                            Ok(_) => Notice::navigation_text("notice.history_changed"),
                        });
                    }
                    entry.chat.history_failure = Some(source);
                }
            }
            self.chats[index].chat.history_request = None;
            self.frames.invalidate();
            return;
        }
        let log = match outcome {
            Ok(Some(log)) => log,
            // Mid-creation, exactly as discovery reads it.
            Ok(None) => return,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_transcript_restore_failed chat={identity} reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                return;
            }
        };
        let Some(index) = self.chats.index_of(&identity) else {
            return;
        };
        let shared = &self.chats[index].shared;
        if log.header.uuid != identity
            || log.tail.device != shared.tail.device
            || log.tail.inode != shared.tail.inode
        {
            // A different inode now stands under that identity. Its positions
            // say nothing about the file this entry follows.
            let _ = diagnostic_line(format!(
                "mutator_transcript_restore_superseded chat={identity}\n"
            ));
            return;
        }
        let messages = log.messages.len();
        let total = log.transcript_messages_total;
        let entry = &mut self.chats[index];
        install_restored_transcript(&mut entry.shared, &mut entry.chat, log);
        // Whatever the owner appended while the log was being read is a small
        // suffix of it, so reading that back now keeps the newest message from
        // disappearing until the next shared poll.
        for _ in 0..MAX_TRANSCRIPT_RESTORE_CATCHUP_POLLS {
            let entry = &mut self.chats[index];
            if !entry.shared.tail.has_immediate_work().unwrap_or(false) {
                break;
            }
            tail_shared_chat(&mut entry.shared, &mut entry.chat);
        }
        let _ = diagnostic_line(format!(
            "mutator_transcript_restored chat={identity} messages={messages} total={total} millis={}\n",
            elapsed.as_millis()
        ));
        self.enforce_inactive_transcript_budget();
        self.frames.invalidate();
    }

    /// Update only the positional index after `chats` was permuted. This is
    /// not a conversation transition: the identity and its resident active
    /// projection remain unchanged.
    pub(super) fn remap_active_chat_after_permutation(&mut self, remapped: Option<usize>) {
        self.active_chat = remapped;
    }

    /// Keep a bounded cache of unopened conversations while retaining every
    /// catalog entry and all durable text. Visible conversations stay pinned.
    pub(super) fn enforce_inactive_transcript_budget(&mut self) {
        let shown = self.selected_chat_indices();
        let mut remaining = super::limits::MAX_INACTIVE_TRANSCRIPTS_BYTES;
        for index in self.chats.transcript_indices().into_iter().rev() {
            if Some(index) == self.active_chat || shown.contains(&index) {
                continue;
            }
            let entry = &self.chats[index];
            let bytes = entry
                .chat
                .messages
                .iter()
                .map(|message| message.text.capacity())
                .sum::<usize>();
            if !entry.needs_maintenance() || bytes > remaining {
                self.chats[index].chat.trim_retained_transcript_to(1, 0);
            } else {
                remaining -= bytes;
            }
        }
    }

    /// Reclaim optional history when above the combined UI projection budget while keeping visible
    /// content (pictures, thumbnails, active paragraphs) pinned.
    pub(super) fn enforce_ui_projection_budget(&mut self, active: Option<usize>) {
        self.enforce_inactive_transcript_budget();
        // Every chat shown side by side keeps what an open chat keeps.
        let shown = self.selected_chat_indices();
        for index in self.chats.maintenance_indices() {
            let entry = &mut self.chats[index];
            if Some(index) != active && !shown.contains(&index) {
                entry.chat.release_inactive_projection();
            }
        }
        if self.retained_ui_projection_bytes() <= MAX_MUTATOR_UI_PROJECTION_BYTES {
            return;
        }
        self.release_find_results();
        for index in shown.into_iter().chain(active) {
            let chat = &mut self.chats[index].chat;
            chat.markdown_cache.borrow_mut().release_history();
            chat.input_history = EditHistory::default();
        }
        if self.retained_ui_projection_bytes() > MAX_MUTATOR_UI_PROJECTION_BYTES {
            let _ = diagnostic_line(format!(
                "mutator_ui_projection_budget_exceeded retained_bytes={} limit={}\n",
                self.retained_ui_projection_bytes(),
                MAX_MUTATOR_UI_PROJECTION_BYTES,
            ));
        }
    }

    pub(super) fn retained_ui_projection_bytes(&self) -> usize {
        let chats = self
            .chats
            .projection_bytes(&self.shown_chat_indices(), false);
        chats
            .saturating_add(self.broadcast.retained_projection_bytes())
            .saturating_add(self.retained_question_answer_bytes())
            .saturating_add(
                self.wishlist_comment_drafts
                    .values()
                    .fold(0usize, |bytes, draft| {
                        bytes
                            .saturating_add(draft.editor.retained_text_bytes())
                            .saturating_add(draft.entry.retained_bytes())
                    }),
            )
            .saturating_add(
                self.wishlist
                    .as_ref()
                    .map_or(0, crate::WishlistPanel::retained_bytes),
            )
            .saturating_add(
                self.test_jobs
                    .as_ref()
                    .map_or(0, crate::TestJobsPanel::retained_bytes),
            )
            .saturating_add(
                self.chat_search
                    .as_ref()
                    .map_or(0, crate::ChatSearchPanel::retained_bytes),
            )
            .saturating_add(
                self.copy_source
                    .as_ref()
                    .map_or(0, |(_, source)| source.bytes().len()),
            )
            .saturating_add(
                self.picture_menu
                    .as_ref()
                    .map_or(0, PictureMenu::retained_bytes),
            )
            .saturating_add(
                self.handover_menu
                    .as_ref()
                    .map_or(0, HandoverMenu::retained_bytes),
            )
            .saturating_add(
                self.usage_menu
                    .as_ref()
                    .map_or(0, UsageMenu::retained_bytes),
            )
            .saturating_add(self.settings.path_editor.retained_text_bytes())
            .saturating_add(self.rename.as_ref().map_or(0, |rename| {
                rename
                    .editor
                    .retained_text_bytes()
                    .saturating_add(rename.history.retained_bytes())
            }))
            .saturating_add(
                self.new_app
                    .as_ref()
                    .map_or(0, NewAppForm::retained_text_bytes),
            )
            .saturating_add(self.templates.iter().fold(0_usize, |bytes, template| {
                bytes.saturating_add(template.retained_bytes())
            }))
            .saturating_add(
                self.template_store_error
                    .as_ref()
                    .map_or(0, Notice::retained_bytes),
            )
            .saturating_add(
                self.template_dialog
                    .as_ref()
                    .map_or(0, TemplateDialog::retained_bytes),
            )
            .saturating_add(
                self.keep_going_dialog
                    .as_ref()
                    .map_or(0, super::keep_going::KeepGoingDialog::retained_bytes),
            )
            .saturating_add(
                self.picture_viewer
                    .as_ref()
                    .map_or(0, PictureViewer::retained_bytes),
            )
            .saturating_add(self.find.as_ref().map_or(0, TranscriptFind::retained_bytes))
    }

    pub(super) fn retained_draft_projection_bytes(&self) -> usize {
        self.chats
            .projection_bytes(&self.shown_chat_indices(), true)
            .saturating_add(self.broadcast.retained_draft_projection_bytes())
            .saturating_add(self.retained_question_answer_bytes())
    }

    /// Begin a bounded draft mutation returning a rollback snapshot for the memory contract;
    /// routing all draft edits here lets Chat::begin_draft_mutation exit history-arrow mode in one
    /// place.
    pub(super) fn begin_projection_mutation(
        &mut self,
        index: usize,
        action: &str,
    ) -> Option<DraftProjectionSnapshot> {
        match self.chats[index].chat.begin_draft_mutation() {
            Ok(snapshot) => Some(snapshot),
            Err(error) => {
                self.report_chat_failure(index, format!(
                    "{action} was refused because Mutator could not reserve memory for a rollback snapshot. The draft and undo history are unchanged."
                ));
                self.frames.invalidate();
                let _ = diagnostic_line(format!(
                    "mutator_projection_snapshot_refused chat={} action={} error={}\n",
                    self.chats[index].identity(),
                    serde_json::to_string(action).unwrap_or_default(),
                    serde_json::to_string(&error.to_string()).unwrap_or_default(),
                ));
                None
            }
        }
    }

    /// Finish a draft edit under the aggregate memory contract: evict recomputable markdown and
    /// inactive histories first, or roll back text, pictures, selection, and undo/redo from before.
    pub(super) fn finish_projection_mutation(
        &mut self,
        index: usize,
        before: DraftProjectionSnapshot,
        action: &str,
    ) -> bool {
        if matches!(
            action,
            "Edit" | "Typing" | "Paste" | "New line" | "Cut" | "Use template"
        ) {
            let start = before
                .input
                .selection()
                .map_or(before.input.caret(), |selection| selection.start)
                .min(self.chats[index].chat.input.caret());
            self.chats[index]
                .chat
                .draft_geometry
                .borrow_mut()
                .replace_invalidation(start);
        }
        let shown = self.selected_chat_indices();
        if self.retained_draft_projection_bytes() > MAX_MUTATOR_DRAFT_PROJECTION_BYTES {
            for (candidate, entry) in self.chats.iter().enumerate() {
                if candidate == index || shown.contains(&candidate) {
                    entry.chat.markdown_cache.borrow_mut().release_history();
                } else {
                    entry.chat.transcript_layout_cache.borrow_mut().release();
                    entry.chat.markdown_cache.borrow_mut().release();
                    entry.chat.picture_cache.borrow_mut().release();
                }
            }
        }
        let mut released_inactive_undo = false;
        if self.retained_draft_projection_bytes() > MAX_MUTATOR_DRAFT_PROJECTION_BYTES {
            for (candidate, entry) in self.chats.iter_mut().enumerate() {
                if candidate == index || shown.contains(&candidate) {
                    continue;
                }
                released_inactive_undo |= entry.chat.release_inactive_projection().released_undo;
            }
        }
        let other_retained_bytes = self
            .chats
            .projection_bytes(&self.shown_chat_indices(), true)
            .saturating_sub(self.chats[index].chat.retained_draft_projection_bytes());
        let outcome = settle_projection_mutation(
            &mut self.chats[index].chat,
            before,
            other_retained_bytes,
            MAX_MUTATOR_DRAFT_PROJECTION_BYTES,
        );
        // Only sweep inactive UI projections when over MAX_MUTATOR_UI_PROJECTION_BYTES; sweeping
        // unconditionally on every keystroke would reset empty picture caches (and their
        // worker-generation UUIDs) across all chats per key.
        if self.retained_ui_projection_bytes() > MAX_MUTATOR_UI_PROJECTION_BYTES {
            self.enforce_ui_projection_budget(Some(index));
        }
        if released_inactive_undo || outcome == ProjectionMutationOutcome::KeptWithoutUndo {
            self.report_chat_failure(index, format!(
                "{action} was kept. Mutator released optional undo history to make room; every unsent draft remains intact."
            ));
            self.frames.invalidate();
        }
        true
    }

    pub(super) fn abort_projection_mutation(
        &mut self,
        index: usize,
        before: DraftProjectionSnapshot,
        action: &str,
        error: anyhow::Error,
    ) {
        self.chats[index].chat.restore_draft_projection(before);
        self.report_chat_failure(index, format!(
            "{action} was refused because Mutator could not reserve memory for the editor. The draft and undo history are unchanged."
        ));
        self.frames.invalidate();
        let _ = diagnostic_line(format!(
            "mutator_projection_edit_refused chat={} action={} error={}\n",
            self.chats[index].identity(),
            serde_json::to_string(action).unwrap_or_default(),
            diagnostic_detail(&error),
        ));
    }

    /// Open the active chat's sidebar row for renaming, seeded with its
    /// current custom name — selected whole, so typing replaces it and Enter
    /// alone keeps it. An empty field falls back to the first-message title.
    pub(super) fn begin_chat_rename(&mut self) {
        if self.manager_open
            || self.settings_open
            || self.picker.is_some()
            || self.template_dialog.is_some()
        {
            return;
        }
        let Some(index) = self.active_chat else {
            return;
        };
        // The whole plan holds the keyboard while it stands, and a name is
        // typed into the field the rename opens.
        self.close_plan_view();
        if self.rename.is_some() {
            self.ensure_active_chat_visible();
            self.restart_caret();
            return;
        }
        let mut editor = Editor::with_text(
            self.chats[index]
                .chat
                .custom_name
                .clone()
                .unwrap_or_default(),
        );
        editor.select_all();
        self.rename = Some(ChatRename {
            session: uuid::Uuid::new_v4(),
            index,
            editor,
            history: EditHistory::default(),
        });
        self.ensure_active_chat_visible();
        self.restart_caret();
        let _ = diagnostic_line(format!(
            "mutator_chat_rename_started chat={}\n",
            self.chats[index].identity()
        ));
    }

    /// Keep the typed name: store it beside the chat's log — atomically, so
    /// every window shows it — and show it here now. An empty name clears the
    /// stored one instead, returning the title to its first-message fallback.
    pub(super) fn commit_chat_rename(&mut self) {
        let Some(rename) = self.rename.as_ref() else {
            return;
        };
        let session = rename.session;
        let editor = match rename.editor.try_clone() {
            Ok(editor) => editor,
            Err(error) => {
                self.notice = Some(Notice::navigation_detail(
                    "notice.rename_failed",
                    format!("{error:#}"),
                ));
                return;
            }
        };
        let history = match rename.history.try_clone() {
            Ok(history) => history,
            Err(error) => {
                self.notice = Some(Notice::navigation_detail(
                    "notice.rename_failed",
                    format!("{error:#}"),
                ));
                return;
            }
        };
        let name = sanitize_chat_name(rename.editor.text());
        let identity = self.chats[rename.index].identity().to_owned();
        let store = self.chat_store.clone();
        let target = identity.clone();
        let written = name.clone();
        let queued = self.filesystem_once(
            format!("name:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving chat name…"),
            move || store.write_chat_name(&target, &written),
            move |window, result| {
                let Some(index) = window.chats.index_of(&identity) else {
                    return;
                };
                match result {
                    Ok(()) => {
                        let _ = diagnostic_line(format!(
                            "mutator_chat_renamed chat={identity} bytes={}\n",
                            name.len()
                        ));
                        window.chats[index].chat.custom_name = (!name.is_empty()).then_some(name);
                        window.chats[index].chat.bump_sidecar_revision();
                        if window.rename.as_ref().is_some_and(|rename| {
                            rename.session == session
                                && rename.editor == editor
                                && rename.history == history
                        }) {
                            window.rename = None;
                        }
                    }
                    Err(error) => {
                        window.report_chat_failure(
                            index,
                            format!(
                                "Could not store the chat name: {error:#}. Press Enter to Retry."
                            ),
                        );
                    }
                }
                window.restart_caret();
            },
        );
        if let Err(error) = queued {
            self.report_chat_failure(
                self.rename.as_ref().unwrap().index,
                format!("Could not save the chat name: {error:#}. Press Enter to Retry."),
            );
            self.frames.invalidate();
        }
    }

    pub(super) fn cancel_chat_rename(&mut self) {
        if self.rename.take().is_some() {
            self.restart_caret();
            let _ = diagnostic_line("mutator_chat_rename_cancelled\n".to_owned());
        }
    }
}

/// A new chat's identity: random, except in the footage recorder's window,
/// which numbers its chats so a recording shows the same ones every time.
fn new_chat_identity() -> String {
    #[cfg(test)]
    if let Some(identity) = super::headless::footage::numbered_identity() {
        return identity;
    }
    uuid::Uuid::new_v4().simple().to_string()
}

#[cfg(test)]
mod browser_tests {
    use super::*;
    use crate::frontend::headless::HeadlessMutator;
    use crate::tests_prelude::*;

    #[test]
    fn browsing_a_sidebar_chat_starts_its_host_without_starting_its_provider() {
        seeddesk_test_seal::seal_test!();
        let (temporary, repository) = test_repository_with_providers();
        let mut headless = HeadlessMutator::open_with_guardian(temporary, repository);
        let first = headless.store_chat("0000000000000000000000000000b001");
        let identity = "0000000000000000000000000000b002";
        headless.store_chat(identity);
        headless.mutator.select_chat(first);
        headless.mutator.chat_menu = Some(ChatMenu {
            text: None,
            chat: identity.to_owned(),
            targets: vec![identity.to_owned()],
            at: (20, 20),
            items: vec![ChatMenuItem::BrowseAsAgent],
            disabled: Vec::new(),
            lengths_open: false,
        });
        headless
            .mutator
            .act_on_chat_menu(ChatMenuItem::BrowseAsAgent);
        let start = headless
            .guardian_request()
            .expect("a dormant chat needs its own host");
        assert_eq!(start.identity, identity);
        let FrontendGuardianOperation::Start { purpose, .. } = &start.operation else {
            panic!("browsing must ask the guardian to start this chat's host")
        };
        assert_eq!(
            *purpose,
            FrontendHostStartPurpose::WholeChatOperation(FrontendHostOperationKind::BrowseAsAgent)
        );
        assert!(purpose.defers_the_provider());
        assert!(headless.host_request().is_none());
        headless.answer_guardian(
            start,
            test_host_descriptor(identity, "browser-host", std::process::id()),
        );
        // The regular frontend poll offers due operations after a host attaches.
        headless.mutator.dispatch_due_held_retries();
        let browse = std::iter::from_fn(|| headless.host_request())
            .find(|request| matches!(request.command, ChatHostWireCommand::BrowseAsAgent))
            .expect("the same click reaches the new host");
        assert_eq!(browse.identity, identity);
        assert_eq!(headless.mutator.active_chat, Some(first));
        assert!(headless.mutator.chat_menu.is_none());
    }
}
