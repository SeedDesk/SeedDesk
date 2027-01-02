use super::*;
use crate::harness_wishlist::WishlistStore;
use crate::questions::WISHLIST_ACCEPT;
use crate::{
    try_selected_wishlist_text, WishlistAction, WishlistMenu, WishlistMenuItem, WishlistPanel,
    WishlistRequestView,
};

impl Mutator {
    /// One outstanding preparation bounds resize bursts. A stale result is
    /// discarded; the next poll prepares the latest snapshot and width.
    pub(super) fn prepare_wishlist_detail(&mut self) {
        if self.workers.filesystem.close_requested
            || self.workers.filesystem.pending("wishlist-layout")
        {
            return;
        }
        let Some(panel) = self.wishlist.as_ref() else {
            return;
        };
        let Some(entry) = panel.selected_entry() else {
            return;
        };
        let key = crate::wishlist_detail_key(
            panel,
            entry,
            &self.font,
            crate::wishlist_detail_room(self.sidebar_width, self.width),
        );
        if panel
            .detail_cache
            .borrow()
            .as_ref()
            .is_some_and(|detail| detail.matches(&key))
        {
            return;
        }
        let entry = entry.clone();
        let requests = panel.requests.clone();
        let coordinators = panel.coordinators.clone();
        let font = self.font.layout_worker_font();
        let appearance = seeddesk_ui::appearance::current();
        let preferences = seeddesk_locale::presentation::preferences();
        let queued = self.filesystem(
            "wishlist-layout".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Loading wishlist…"),
            move || {
                struct RestoreAppearance(seeddesk_ui::appearance::Snapshot);
                impl Drop for RestoreAppearance {
                    fn drop(&mut self) {
                        seeddesk_ui::appearance::adopt(self.0.clone());
                    }
                }
                let _restore = RestoreAppearance(seeddesk_ui::appearance::current());
                seeddesk_ui::appearance::adopt(appearance);
                seeddesk_locale::presentation::with_preferences(&preferences, || {
                    let panel = WishlistPanel {
                        requests,
                        coordinators,
                        ..WishlistPanel::default()
                    };
                    crate::build_wishlist_detail(&panel, &entry, &font, key)
                })
            },
            |window, detail| {
                let Some(panel) = window.wishlist.as_mut() else {
                    return;
                };
                let Some(entry) = panel.selected_entry() else {
                    return;
                };
                let key = crate::wishlist_detail_key(
                    panel,
                    entry,
                    &window.font,
                    crate::wishlist_detail_room(window.sidebar_width, window.width),
                );
                if detail.matches(&key) {
                    *panel.detail_cache.borrow_mut() = Some(detail);
                    let scroll = std::mem::take(&mut panel.detail_scroll);
                    window.scroll_wishlist(scroll);
                    window.frames.invalidate();
                }
            },
        );
        self.disk_error(queued);
    }

    pub(super) fn open_wishlist(&mut self) {
        self.close_wishlist();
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
        self.flake_hunt = None;
        self.close_release_gate();
        *self.test_jobs = None;
        self.close_chat_search();
        self.wishlist = Some(WishlistPanel {
            paste_session: uuid::Uuid::new_v4(),
            order: self.wishlist_order,
            request_tokens: self.wishlist_request_tokens.clone(),
            ..WishlistPanel::default()
        });
        self.reconcile_wishlist_requests();
        self.refresh_wishlist();
        self.held_key = None;
        self.frames.invalidate();
    }

    /// Open Harness wishlist at entry `id`, as a link to it does. The entry
    /// stands open once the list is read; one gone meanwhile leaves the list
    /// open where it starts.
    pub(super) fn open_wishlist_entry(&mut self, id: &str) {
        self.open_wishlist();
        self.select_wishlist_comment_owner(Some(id.to_owned()));
        let _ = diagnostic_line(format!("mutator_wishlist_entry_link_opened entry={id}\n"));
    }

    /// Keep the panel's view of the chats waiting to implement an entry
    /// current with those chats' own cards. Nothing is allocated while it
    /// already agrees, which is every frame but the one after a change.
    pub(super) fn reconcile_wishlist_requests(&mut self) {
        self.sync_wishlist_pointer();
        let Some(panel) = &self.wishlist else {
            return;
        };
        let waiting = || {
            self.chats
                .iter()
                .filter(|entry| !entry.chat.archived && !entry.chat.deleting)
                .flat_map(|entry| {
                    entry
                        .shared
                        .questions
                        .iter()
                        .filter(|card| card.waits_for_person())
                        .filter_map(move |card| Some((entry, card, card.wishlist.as_ref()?)))
                })
        };
        let agrees = panel.requests_initialized
            && waiting().count() == panel.live_requests.len()
            && waiting()
                .zip(&panel.live_requests)
                .all(|((entry, card, request), view)| {
                    view.key == card.key
                        && view.chat == entry.identity()
                        && view.entry == request.entry
                        && view.plan == request.plan
                        && view.title == entry.chat.title()
                });
        if agrees {
            return;
        }
        let requests = waiting()
            .map(|(entry, card, request)| {
                let token = panel
                    .live_requests
                    .iter()
                    .find(|view| {
                        view.key == card.key
                            && view.chat == entry.identity()
                            && view.entry == request.entry
                            && view.plan == request.plan
                    })
                    .map(|view| view.token)
                    .unwrap_or_else(|| {
                        let token = panel.request_tokens.get();
                        panel.request_tokens.set(
                            token
                                .checked_add(1)
                                .expect("wishlist request token space exhausted"),
                        );
                        token
                    });
                WishlistRequestView {
                    token,
                    available: true,
                    entry: request.entry.clone(),
                    chat: entry.identity().to_owned(),
                    title: entry.chat.title(),
                    key: card.key.clone(),
                    plan: request.plan.clone(),
                }
            })
            .collect();
        self.wishlist.as_mut().unwrap().observe_requests(requests);
        self.frames.invalidate();
    }

    pub(super) fn sync_wishlist_pointer(&mut self) {
        let over = self.pointer_position.is_some_and(|(x, y)| {
            x >= f64::from(self.sidebar_width)
                && x < f64::from(self.width)
                && y >= f64::from(self.content_top())
                && y < f64::from(self.height)
        });
        if let Some(panel) = &mut self.wishlist {
            if let Some(requests) = panel.request_hold.pointer(over) {
                panel.requests = requests;
                panel.invalidate_detail();
                self.frames.invalidate();
            }
        }
    }

    pub(super) fn hold_wishlist_press(&mut self, position: (f64, f64)) {
        if position.0 >= f64::from(self.sidebar_width)
            && position.1 >= f64::from(self.content_top())
        {
            if let Some(panel) = &mut self.wishlist {
                panel.request_hold.press(());
            }
        }
    }

    pub(super) fn release_wishlist_press(&mut self, cancel: bool) {
        if let Some(panel) = &mut self.wishlist {
            panel.request_hold.release();
            let ready = if cancel {
                panel.request_hold.pointer(false)
            } else {
                panel.request_hold.take_ready()
            };
            if let Some(requests) = ready {
                panel.requests = requests;
                panel.invalidate_detail();
                self.frames.invalidate();
            }
        }
    }

    fn live_wishlist_request(&self, token: u64) -> Option<WishlistRequestView> {
        let request = self
            .wishlist
            .as_ref()?
            .requests
            .iter()
            .find(|request| request.token == token && request.available)?;
        let entry = self.chats.iter().find(|entry| {
            entry.identity() == request.chat && !entry.chat.archived && !entry.chat.deleting
        })?;
        entry.shared.questions.iter().find(|card| {
            card.key == request.key
                && card.waits_for_person()
                && card
                    .wishlist
                    .as_ref()
                    .is_some_and(|live| live.entry == request.entry && live.plan == request.plan)
        })?;
        Some(request.clone())
    }

    fn release_wishlist_entry(&mut self, id: &str) {
        let target = id.to_owned();
        let directory = self.chat_store.shared_state_directory.clone();
        let queued = self.filesystem(
            "wishlist-release".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Releasing wishlist entry…",
            ),
            move || WishlistStore::open(&directory).and_then(|store| store.release(&target)),
            move |window, result| {
                match result {
                    Ok(_) => window.refresh_wishlist(),
                    Err(error) => {
                        window.notice = Some(Notice::navigation_detail(
                            "notice.could_not_release_the_wishlist_entry_ead026",
                            format!("{error:#}"),
                        ))
                    }
                }
                window.frames.invalidate();
            },
        );
        self.disk_error(queued);
    }

    fn answer_wishlist_request(&mut self, token: u64, accept: bool) {
        let Some(request) = self.live_wishlist_request(token) else {
            return;
        };
        let answers = accept.then(|| vec![WISHLIST_ACCEPT.to_owned()]);
        if let Err(error) = self.answer_question_card(&request.chat, &request.key, answers) {
            self.notice = Some(Notice::navigation_detail(
                "notice.could_not_send_the_answer_fed336",
                format!("{error:#}"),
            ));
        }
        self.frames.invalidate();
    }

    pub(super) fn refresh_wishlist(&mut self) {
        self.refresh_wishlist_after_comment(None);
    }

    fn refresh_wishlist_after_comment(&mut self, comment_entry: Option<String>) {
        let directory = self.chat_store.shared_state_directory.clone();
        let chats = self.chat_store.clone();
        let queued = self.filesystem(
            "wishlist-read".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Loading wishlist…"),
            move || {
                let entries = WishlistStore::open(&directory)?.entries()?;
                // Read only the referenced chats' small sidecars, including
                // archived and unloaded chats, without replaying transcripts.
                let contributors = entries
                    .iter()
                    .flat_map(|entry| {
                        std::iter::once((entry.creator_source, entry.creator.as_str())).chain(
                            entry
                                .endorsements
                                .iter()
                                .chain(&entry.objections)
                                .map(|answer| (answer.source, answer.chat.as_str())),
                        )
                    })
                    .filter(|(source, _)| {
                        *source != crate::harness_wishlist::Source::MergeManagerRepair
                    })
                    .map(|(_, identity)| identity)
                    .collect::<BTreeSet<_>>();
                let coordinators = contributors
                    .into_iter()
                    .filter(|identity| {
                        chats
                            .read_coordinator_setting(identity)
                            .ok()
                            .flatten()
                            .is_some_and(|setting| setting.enabled)
                    })
                    .map(str::to_owned)
                    .collect();
                Ok::<_, anyhow::Error>((entries, coordinators))
            },
            move |window, result| {
                match result {
                    Ok((mut entries, coordinators)) => {
                        let removed = window.augment_wishlist_entries(&mut entries);
                        let missing = window
                            .wishlist
                            .as_ref()
                            .and_then(|panel| panel.selected.as_ref())
                            .is_some_and(|identity| {
                                !entries.iter().any(|entry| &entry.id == identity)
                            });
                        let previous_list_scroll = window
                            .wishlist
                            .as_ref()
                            .map_or(0, |panel| panel.list_scroll);
                        if missing {
                            window.select_wishlist_comment_owner(None);
                            if let Some(panel) = &mut window.wishlist {
                                panel.scroll = previous_list_scroll;
                            }
                        }
                        if let Some(panel) = &mut window.wishlist {
                            // Re-reading the store anchors the list to the top visible entry so
                            // remote adds, deletes, or re-sorts don't shift the view; if that entry
                            // itself was deleted, keeps the current scroll index.
                            let list_scroll = if panel.selected.is_some() {
                                panel.list_scroll
                            } else {
                                panel.scroll
                            };
                            let top = panel.entries.get(list_scroll).map(|entry| entry.id.clone());
                            panel.entries = entries;
                            panel.coordinators = coordinators;
                            panel.removed = removed;
                            if let Some(identity) = &panel.comment_owner {
                                if let Some(entry) =
                                    panel.entries.iter().find(|entry| &entry.id == identity)
                                {
                                    panel.comment_owner_entry = Some(entry.draft_owner_snapshot());
                                }
                            }
                            panel.sort();
                            if panel.selected_entry().is_none() {
                                panel.selected = None;
                            }
                            let list_scroll = top
                                .and_then(|id| {
                                    panel.entries.iter().position(|entry| entry.id == id)
                                })
                                .unwrap_or(list_scroll);
                            if panel.selected.is_some() {
                                panel.list_scroll = list_scroll;
                            } else {
                                panel.scroll = list_scroll;
                            }
                            // The text a sweep was made against is not the text this
                            // snapshot holds, and a menu opened on the list before it
                            // was replaced may name an entry that is no longer in it.
                            panel.selection = None;
                            panel.menu = None;
                        }
                        // A list that lost entries may now end above the position
                        // it was left at.
                        window.scroll_wishlist(0);
                        if window.notice.as_deref().is_some_and(|message| {
                            message.starts_with("Could not read the harness wishlist:")
                        }) {
                            window.notice = None;
                        }
                        window.enforce_ui_projection_budget(window.active_chat);
                        if comment_entry.as_deref().is_some_and(|identity| {
                            window
                                .wishlist
                                .as_ref()
                                .and_then(|panel| panel.selected.as_deref())
                                == Some(identity)
                        }) {
                            window.scroll_wishlist(i32::MAX);
                        }
                    }
                    Err(error) => {
                        window.notice = Some(Notice::navigation_detail(
                            "notice.could_not_read_the_harness_wishlist_40ef56",
                            format!("{error:#}"),
                        ))
                    }
                }
                window.frames.invalidate();
            },
        );
        self.disk_error(queued);
    }

    pub(super) fn wishlist_layout(&self) -> Option<crate::WishlistLayout> {
        self.wishlist.as_ref().map(|panel| {
            crate::wishlist_layout(
                panel,
                self.sidebar_width,
                self.width,
                self.content_page_height(),
                self.content_top(),
                &self.font,
            )
        })
    }

    pub(super) fn scroll_wishlist(&mut self, rows: i32) {
        let Some(layout) = self.wishlist_layout() else {
            return;
        };
        if let Some(panel) = &mut self.wishlist {
            if panel.selected_entry().is_some() && layout.detail.is_empty() {
                panel.detail_scroll = panel.detail_scroll.saturating_add(rows);
                return;
            }
            // Must use `layout.max_scroll` (wrapped rows), not `total - capacity` (line count),
            // because line-count bounds stop short on wrapped entries and hide later supporters and
            // objections.
            let maximum = layout.max_scroll;
            let next = panel
                .scroll
                .min(maximum)
                .saturating_add_signed(rows as isize)
                .min(maximum);
            // A thumb carried along its track asks on every motion, most of
            // which land on the row it already stands at.
            if next != panel.scroll {
                panel.scroll = next;
                self.frames.invalidate();
            }
        }
    }

    pub(super) fn act_on_wishlist(&mut self, action: WishlistAction) {
        if matches!(
            action,
            WishlistAction::Select(_) | WishlistAction::Back | WishlistAction::SortBy(_)
        ) {
            self.buttons.cancel();
            if let Some(panel) = &mut self.wishlist {
                panel.request_hold.reset();
                panel.requests.clone_from(&panel.live_requests);
                panel.invalidate_detail();
            }
        }
        match action {
            WishlistAction::Select(index) => {
                let identity = self
                    .wishlist
                    .as_ref()
                    .and_then(|panel| panel.entries.get(index))
                    .map(|entry| entry.id.clone());
                let scroll = self.wishlist.as_ref().map_or(0, |panel| panel.scroll);
                if identity.is_some() {
                    self.select_wishlist_comment_owner(identity);
                    if let Some(panel) = &mut self.wishlist {
                        panel.list_scroll = scroll;
                        panel.scroll = 0;
                        panel.selection = None;
                    }
                }
                self.frames.invalidate();
                return;
            }
            WishlistAction::Back => {
                self.select_wishlist_comment_owner(None);
                if let Some(panel) = &mut self.wishlist {
                    panel.scroll = panel.list_scroll;
                    panel.selection = None;
                }
                self.frames.invalidate();
                return;
            }
            WishlistAction::DiscardComment => {
                self.discard_wishlist_comment();
                self.frames.invalidate();
                return;
            }
            _ => {}
        }
        let Some(panel) = &mut self.wishlist else {
            return;
        };
        match action {
            WishlistAction::Refresh => self.refresh_wishlist(),
            WishlistAction::SortBy(order) => {
                panel.order = order;
                panel.scroll = 0;
                panel.sort();
                self.wishlist_order = order;
            }
            WishlistAction::Select(_) | WishlistAction::Back | WishlistAction::DiscardComment => {
                unreachable!()
            }
            WishlistAction::Previous | WishlistAction::Next => {
                let step = self.wishlist_layout().map_or(1, |layout| layout.capacity) as i32;
                self.scroll_wishlist(if action == WishlistAction::Previous {
                    -step
                } else {
                    step
                });
            }
            WishlistAction::OpenChat(index) | WishlistAction::OpenObjectingChat(index) => {
                let identity = panel
                    .selected_entry()
                    .and_then(|entry| crate::wishlist_linked_chat(entry, index))
                    .map(str::to_owned);
                if let Some(identity) = identity {
                    if let Err(error) = self.select_linked_chat(&identity) {
                        self.notice = Some(Notice::raw(error.to_string()));
                    }
                }
            }
            WishlistAction::Delete => {
                let Some(id) = panel.selected.clone() else {
                    return;
                };
                self.delete_wishlist_entry(&id);
            }
            WishlistAction::Create => {
                let Some(entry) = panel.selected_entry() else {
                    return;
                };
                let id = entry.id.clone();
                match &entry.preparation {
                    // Once `preparation.created` is set, Create opens that existing chat instead of
                    // creating a new one; the entry remains listed until its chat's work merges.
                    Some(preparation) if preparation.created => {
                        let identity = preparation.identity.clone();
                        if let Err(error) = self.select_linked_chat(&identity) {
                            self.notice = Some(Notice::raw(error.to_string()));
                        }
                    }
                    Some(preparation) => {
                        let agent = preparation.agent;
                        // Its first attempt recorded any Pi model chosen for it.
                        self.create_wishlist_chat(&id, agent, None);
                    }
                    None => {
                        self.open_picker();
                        if self.picker.is_some() {
                            self.wishlist_picker_entry = Some(id);
                        }
                    }
                }
            }
            WishlistAction::DeleteRow(index) => {
                let Some(id) = panel.entries.get(index).map(|entry| entry.id.clone()) else {
                    return;
                };
                self.delete_wishlist_entry(&id);
            }
            WishlistAction::CommentField => {
                panel.comment_focused = true;
                self.restart_caret();
            }
            WishlistAction::Comment => self.write_wishlist_comment(),
            WishlistAction::OpenRequestingChat(token) => {
                if let Some(request) = self.live_wishlist_request(token) {
                    if let Err(error) = self.select_linked_chat(&request.chat) {
                        self.notice = Some(Notice::raw(error.to_string()));
                    }
                }
            }
            WishlistAction::AcceptRequest(token) => self.answer_wishlist_request(token, true),
            WishlistAction::DeclineRequest(token) => self.answer_wishlist_request(token, false),
            WishlistAction::UnavailableRequest(_) => {}
            WishlistAction::Release => {
                if let Some(id) = panel.selected.clone() {
                    self.release_wishlist_entry(&id);
                }
            }
        }
        self.frames.invalidate();
    }

    pub(super) fn delete_wishlist_entry(&mut self, id: &str) {
        let id = id.to_owned();
        let target = id.clone();
        let directory = self.chat_store.shared_state_directory.clone();
        let queued = self.filesystem(
            "wishlist-delete".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Deleting wishlist entry…",
            ),
            move || WishlistStore::open(&directory).and_then(|store| store.delete(&target)),
            move |window, result| {
                match result {
                    Ok(()) => {
                        // Refresh keeps a removed owner visible while it has a draft.
                        window.refresh_wishlist();
                    }
                    Err(error) => {
                        window.notice = Some(Notice::navigation_detail(
                            "notice.could_not_delete_the_wishlist_entry_744e93",
                            format!("{error:#}"),
                        ))
                    }
                }
                window.frames.invalidate();
            },
        );
        self.disk_error(queued);
    }

    /// Write what the comment field holds onto the opened entry, where every
    /// chat that reads the entry afterwards is asked to answer it.
    pub(super) fn write_wishlist_comment(&mut self) {
        let Some(panel) = &self.wishlist else {
            return;
        };
        let Some(id) = panel
            .comment_owner
            .clone()
            .filter(|owner| panel.selected.as_ref() == Some(owner))
        else {
            return;
        };
        if panel.removed.contains(&id) {
            self.notice = Some(Notice::navigation_text(
                "notice.this_entry_was_removed_this_comment_can_no_longe_c5d3af",
            ));
            self.frames.invalidate();
            return;
        }
        if panel.comment.text().trim().is_empty() {
            self.notice = Some(Notice::navigation_text(
                "notice.write_the_comment_first_an_empty_comment_says_no_045840",
            ));
            self.frames.invalidate();
            return;
        }
        let comment = match panel.comment.try_clone() {
            Ok(editor) => editor,
            Err(error) => {
                self.notice = Some(Notice::navigation_detail(
                    "notice.could_not_keep_the_comment_for_saving_it_stays_h_fb781d",
                    format!("{error}"),
                ));
                self.frames.invalidate();
                return;
            }
        };
        let revision = panel.comment_revision;
        let target = id.clone();
        let directory = self.chat_store.shared_state_directory.clone();
        let queued = self.filesystem_once(
            format!("wishlist-comment:{id}"),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving comment…"),
            move || {
                WishlistStore::open(&directory)
                    .and_then(|store| store.comment(&target, comment.text().trim()))
            },
            move |window, result| {
                match result {
                    Ok(_) => {
                        window.finish_wishlist_comment(&id, revision);
                        window.refresh_wishlist_after_comment(Some(id));
                    }
                    Err(error) => {
                        window.notice = Some(Notice::navigation_detail(
                            "notice.could_not_save_the_comment_659028",
                            format!("{error:#}"),
                        ))
                    }
                }
                window.frames.invalidate();
            },
        );
        self.disk_error(queued);
    }

    pub(super) fn open_wishlist_menu(&mut self, index: usize, position: (f64, f64)) {
        if self.picker.is_some() {
            return;
        }
        let at = (
            position.0.floor().clamp(0.0, f64::from(i32::MAX)) as i32,
            position.1.floor().clamp(0.0, f64::from(i32::MAX)) as i32,
        );
        let text = self.control_text_at(position);
        let Some(panel) = &mut self.wishlist else {
            return;
        };
        let Some(entry) = panel.entries.get(index) else {
            panel.menu = None;
            self.frames.invalidate();
            return;
        };
        let menu = WishlistMenu {
            entry: entry.id.clone(),
            at,
            text,
        };
        // The layout goes into the record the way the chat-row menu's does,
        // so the VM layer can require every row this menu offers where it
        // offers it rather than inferring the menu from its outline.
        let _ = diagnostic_line(format!(
            "mutator_wishlist_menu_opened entry={} {}\n",
            menu.entry,
            crate::wishlist_menu_layout(&menu, self.width, self.height)
                .items
                .iter()
                .map(|(item, area)| format!(
                    "{}={},{},{},{}",
                    item.diagnostic_name(),
                    area.x,
                    area.y,
                    area.width,
                    area.height
                ))
                .collect::<Vec<_>>()
                .join(" ")
        ));
        if let Some(panel) = &mut self.wishlist {
            panel.menu = Some(menu);
        }
        self.frames.invalidate();
    }

    pub(super) fn close_wishlist_menu(&mut self) {
        let closed = self
            .wishlist
            .as_mut()
            .is_some_and(|panel| panel.menu.take().is_some());
        if closed {
            self.frames.invalidate();
            let _ = diagnostic_line("mutator_wishlist_menu_closed\n".to_owned());
        }
    }

    pub(super) fn act_on_wishlist_menu(&mut self, item: WishlistMenuItem) {
        if item == WishlistMenuItem::CopyText {
            let text = self
                .wishlist
                .as_mut()
                .and_then(|panel| panel.menu.take())
                .and_then(|menu| menu.text);
            self.frames.invalidate();
            if let Some(text) = text {
                let _ = diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
                self.set_clipboard(text);
            }
            return;
        }
        let entry = self.wishlist.as_mut().and_then(|panel| {
            let taken = panel.menu.take()?;
            panel
                .entries
                .iter()
                .find(|entry| entry.id == taken.entry)
                .cloned()
        });
        self.frames.invalidate();
        let Some(entry) = entry else {
            // The list is read from the shared store again while a menu
            // stands open, so the entry it belongs to can be gone by the time
            // an item is clicked.
            self.notice = Some(Notice::navigation_text(
                "notice.that_wishlist_entry_is_no_longer_listed_here_so_08d84e",
            ));
            return;
        };
        match item {
            WishlistMenuItem::Copy => {
                let _ = diagnostic_line(format!(
                    "mutator_wishlist_entry_copied entry={}\n",
                    entry.id
                ));
                self.copy_wishlist_snapshot(entry);
            }
            WishlistMenuItem::CopyText => {}
        }
    }

    pub(super) fn begin_wishlist_selection(&mut self, position: (f64, f64)) {
        let at = self.wishlist_text_position(position);
        let Some(panel) = &mut self.wishlist else {
            return;
        };
        panel.comment_focused = false;
        panel.selection = at.map(LineSelection::begin);
        self.pointer_drag = Some(DragTarget::WishlistText);
        self.frames.invalidate();
    }

    pub(super) fn drag_wishlist_selection(&mut self, position: (f64, f64)) {
        let Some(at) = self.wishlist_text_position(position) else {
            return;
        };
        let Some(panel) = &mut self.wishlist else {
            return;
        };
        if let Some(selection) = panel.selection.as_mut() {
            if selection.drag_to(at) {
                self.frames.invalidate();
            }
        }
    }

    fn wishlist_text_position(&self, position: (f64, f64)) -> Option<TextPosition> {
        self.wishlist_layout()?
            .position_at(&self.font, position.0, position.1)
    }

    pub(super) fn select_all_wishlist_text(&mut self) {
        let Some(last) = self
            .wishlist_layout()
            .and_then(|layout| layout.last_position())
        else {
            return;
        };
        let Some(panel) = &mut self.wishlist else {
            return;
        };
        let mut selection = LineSelection::begin(TextPosition { line: 0, byte: 0 });
        selection.drag_to(last);
        panel.selection = Some(selection);
        self.frames.invalidate();
    }

    /// Copy what the sweep covers to the clipboard, as Ctrl+C does. With
    /// nothing swept the keyboard still has an answer: the reference to the
    /// opened entry, which is what the entry menu's Copy takes.
    pub(super) fn copy_wishlist_selection(&mut self) {
        let Some(panel) = &self.wishlist else {
            return;
        };
        let Some(entry) = panel.selected_entry() else {
            return;
        };
        let text =
            match try_selected_wishlist_text(entry, &panel.requests, panel.selection, usize::MAX) {
                Ok(text) => text,
                Err(error) => {
                    self.notice = Some(Notice::navigation_detail(
                        "notice.could_not_copy_the_wishlist_entry_72a2ed",
                        format!("{error:#}"),
                    ));
                    self.frames.invalidate();
                    return;
                }
            };
        if text.is_empty() {
            self.copy_wishlist_snapshot(entry.clone());
            return;
        }
        let _ = diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
        self.set_clipboard(text);
    }

    pub(super) fn handle_wishlist_key(&mut self, event: KeyEvent) {
        let ctrl_shortcut = self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo;
        if self
            .wishlist
            .as_ref()
            .is_some_and(|panel| panel.comment_focused)
        {
            self.handle_wishlist_comment_key(event);
            return;
        }
        match event.keysym {
            Keysym::Up => self.scroll_wishlist(-1),
            Keysym::Down => self.scroll_wishlist(1),
            Keysym::Page_Up => self.act_on_wishlist(WishlistAction::Previous),
            Keysym::Page_Down => self.act_on_wishlist(WishlistAction::Next),
            Keysym::Home => self.scroll_wishlist(i32::MIN),
            Keysym::End => self.scroll_wishlist(i32::MAX),
            Keysym::a | Keysym::A if ctrl_shortcut => self.select_all_wishlist_text(),
            Keysym::c | Keysym::C if ctrl_shortcut => self.copy_wishlist_selection(),
            _ => {}
        }
    }

    fn handle_wishlist_comment_key(&mut self, event: KeyEvent) {
        let command = mutator_text_field_command(event.keysym, self.modifiers);
        match event.keysym {
            Keysym::Return | Keysym::KP_Enter => self.write_wishlist_comment(),
            _ if matches!(command, Some(TextFieldCommand::Edit(_))) => {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                let mut changed = false;
                if let Some(panel) = self.wishlist.as_mut() {
                    let before = panel.comment.text().len();
                    panel.comment.apply(edit);
                    changed = before != panel.comment.text().len();
                }
                if changed {
                    self.wishlist_comment_changed();
                } else {
                    self.wishlist_draft_revision = self.wishlist_draft_revision.saturating_add(1);
                }
                self.restart_caret();
            }
            _ if command == Some(TextFieldCommand::Copy) => {
                let selected = self
                    .wishlist
                    .as_ref()
                    .and_then(|panel| panel.comment.selected_text())
                    .map(str::to_owned);
                if let Some(text) = selected.filter(|text| !text.is_empty()) {
                    let _ =
                        diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
                    self.set_clipboard(text);
                }
            }
            _ if command == Some(TextFieldCommand::Cut) => {
                let selected = self
                    .wishlist
                    .as_ref()
                    .and_then(|panel| panel.comment.selected_text())
                    .map(str::to_owned);
                if let Some(text) = selected.filter(|text| !text.is_empty()) {
                    let _ =
                        diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
                    self.set_clipboard(text);
                    if let Some(panel) = self.wishlist.as_mut() {
                        panel.comment.delete_selection();
                    }
                    self.wishlist_comment_changed();
                    self.restart_caret();
                }
            }
            _ if command == Some(TextFieldCommand::Paste) => self.paste_wishlist_comment(),
            _ if !self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo => {
                let Some(text) = event.utf8 else {
                    return;
                };
                self.insert_wishlist_comment_text(&text);
            }
            _ => {}
        }
    }

    fn paste_wishlist_comment(&mut self) {
        if let Some(text) = self.owned_clipboard_text() {
            self.insert_wishlist_comment_text(&text);
            return;
        }
        if let Err(PanelPasteRefusal::Reported(message)) = self.request_panel_clipboard_text(
            "mutator-wishlist-clipboard-reader",
            "comment",
            WISHLIST_COMMENT_PASTE_TARGET,
        ) {
            self.notice = Some(message);
            self.frames.invalidate();
        }
    }

    pub(super) fn insert_wishlist_comment_text(&mut self, text: &str) {
        let mut filtered = String::new();
        if let Err(error) = filtered.try_reserve_exact(text.len()) {
            self.notice = Some(Notice::navigation_detail(
                "notice.typing_was_refused_because_mutator_could_not_res_07de76",
                format!("{error}"),
            ));
            self.frames.invalidate();
            return;
        }
        filtered.extend(text.chars().map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        }));
        let Some(panel) = self.wishlist.as_mut() else {
            return;
        };
        let changed = panel.comment.selected_text().unwrap_or("") != filtered;
        if let Err(error) = panel.comment.try_insert_str(&filtered) {
            self.notice = Some(Notice::navigation_detail(
                "notice.typing_was_refused_because_mutator_could_not_res_07de76",
                format!("{error}"),
            ));
            self.frames.invalidate();
            return;
        }
        if changed {
            self.wishlist_comment_changed();
        }
        self.restart_caret();
    }

    /// Opens a provisional chat row immediately and saves the entry preparation, chat record, and
    /// entry link on the filesystem worker, because placing a chat reads the whole chat store.
    /// Swaps the saved chat in place (preserving drafts) on success, or removes the row and returns
    /// to the entry for Retry on failure.
    pub(super) fn create_wishlist_chat(
        &mut self,
        id: &str,
        agent: ChatAgent,
        pi_model: Option<crate::ChatHostPiModelWire>,
    ) {
        let key = format!("wishlist-create:{id}");
        // One press makes one chat: a second while the first is saved would
        // only show a second row for the same entry.
        if self.workers.filesystem.pending(&key) {
            return;
        }
        let listed = self
            .wishlist
            .as_ref()
            .and_then(|panel| panel.entries.iter().find(|entry| entry.id == id));
        // A chat the entry already recorded keeps its identity and number, so
        // a retry finishes that chat rather than showing another.
        let recorded = listed
            .and_then(|entry| entry.preparation.as_ref())
            .map(|preparation| (preparation.identity.clone(), preparation.chat_number));
        let fresh = recorded.is_none();
        let (identity, chat_number) = recorded
            .unwrap_or_else(|| (uuid::Uuid::new_v4().simple().to_string(), self.next_chat_id));
        // The row is drawn from the entry as this window lists it, where the
        // chat would land by default; the saved chat brings its real place.
        let row = listed
            .filter(|_| !self.chats.iter().any(|known| known.identity() == identity))
            .zip(worktree_storage_names(&self.project_root).ok())
            .map(|(entry, (base, repository))| {
                let storage = worktree_storage_path_at_base(base, repository);
                let mut row = new_chat_placeholder_entry(
                    &self.chat_store,
                    &storage,
                    &identity,
                    chat_number,
                    agent,
                );
                row.chat.custom_name = Some(crate::sanitize_chat_name(&entry.title));
                row.chat
                    .prepared
                    .push(crate::sanitize_prepared_message(&entry.opening()));
                row
            });
        let shown = row.is_some();
        let id = id.to_owned();
        let chats = self.chat_store.clone();
        let settings = self.settings_store.clone();
        let root = self.project_root.clone();
        let target = identity.clone();
        let queued_at = seeddesk_core::clock::measurement();
        let queued = self.filesystem(
            key,
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Creating wishlist chat…"),
            move || {
                let queue = seeddesk_core::clock::measured_since(queued_at);
                let created = (|| -> Result<_> {
                    settings.require_agent_enabled(agent)?;
                    let store = WishlistStore::open(&chats.shared_state_directory)?;
                    // Before the chat exists, so it is never listed without the
                    // model chosen for it, and an attempt that finishes it later
                    // finds the choice.
                    if let Some(model) = &pi_model {
                        let setting = super::pi_models::pi_model_setting(model);
                        chats.write_pi_model_setting(&target, &setting)?;
                    }
                    let identity =
                        store.prepare_chat(&id, agent, &root, &chats, chat_number, &target)?;
                    if pi_model.is_some() && identity != target {
                        // Another window made this entry's chat first.
                        chats.clear_pi_model_setting(&target)?;
                    }
                    let loaded = open_chat_log(&chats.log_path(&identity))?.context(
                        "The new chat could not be read. It remains saved in the shared chat history",
                    )?;
                    let next_id = loaded.header.chat.saturating_add(1);
                    Ok((next_id, shared_entry_from_log(&chats, loaded)))
                })();
                (queue, id, target, created)
            },
            move |window, (queue, id, identity, result)| {
                window.wishlist_rows.remove(&identity);
                let _ = diagnostic_line(format!(
                    "mutator_wishlist_chat_saved elapsed_ms={} queue_ms={} outcome={}\n",
                    seeddesk_core::clock::measured_since(queued_at).as_millis(),
                    queue.as_millis(),
                    if result.is_ok() { "succeeded" } else { "failed" },
                ));
                // The row this press opened, unless the saved chat, found by
                // the store's own notice, has replaced it already.
                let row = window.chats.iter().position(|entry| {
                    entry.identity() == identity
                        && matches!(entry.shared.liveness, SharedLiveness::NewChatPending)
                });
                let reading = row.is_some() && window.active_chat == row;
                match result {
                    Ok((next_id, entry)) => {
                        window.next_chat_id = window.next_chat_id.max(next_id);
                        // Another window may have made this entry's chat
                        // first, under the identity it chose; that chat is
                        // the one this press asked for.
                        let elsewhere = entry.identity() != identity;
                        if row.is_some() && elsewhere {
                            window.remove_chat_entry_by_identity(&identity);
                        }
                        // A press that opened its row has already taken the
                        // reader to the chat, who may have gone on since.
                        let select = !shown || (elsewhere && reading);
                        window.adopt_created_chat(entry, select, false);
                    }
                    Err(error) => {
                        if row.is_some() {
                            window.remove_chat_entry_by_identity(&identity);
                        }
                        if reading {
                            window.open_wishlist_entry(&id);
                        } else {
                            window.refresh_wishlist();
                        }
                        window.notice = Some(Notice::navigation_detail("notice.could_not_finish_creating_the_wishlist_chat_825757", format!("{error:#}")));
                    }
                }
            },
        );
        if matches!(queued, Ok(true)) {
            if fresh {
                self.next_chat_id = self.next_chat_id.saturating_add(1);
            }
            if let Some(row) = row {
                self.wishlist_rows.insert(row.identity().to_owned());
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
            }
        }
        self.disk_error(queued);
    }
}
