use super::chat_catalog::unlisted_chat;
use super::pi_models::PiModelPlace;
use super::*;
use crate::provider_button_area;
use crate::settings_panel_target;
use crate::ManagerBanner;
use crate::WishlistAction;
use crate::{account_action_area, account_action_label};

/// The first row the reader sees, independent of chat-vector positions.
pub(super) struct SidebarScrollAnchor(String);

/// Longest a window goes without observing chats' attention while no turn triggers
/// [`Mutator::settle_attention_if_changed`].
const ATTENTION_OBSERVATION_BACKSTOP: Duration = Duration::from_secs(1);

impl Mutator {
    pub(super) fn publish_attention_events(&self) {
        self.attention_events.publish(attention_snapshot_published(
            self.maintained_attention_states().into_iter(),
            self.attention_silence_now(),
        ));
    }

    /// The attention silence standing right now: a five-minute silence whose
    /// moment has passed is already over, before any window writes that down.
    pub(super) fn attention_silence_now(&self) -> AttentionSilence {
        self.attention_silence.current(now_unix_ms())
    }

    pub(super) fn attention_silence_deadline(&self) -> Option<Instant> {
        match self.attention_silence_now() {
            AttentionSilence::Temporary(until) => Some(
                seeddesk_core::clock::behaviour()
                    + Duration::from_millis(until.saturating_sub(now_unix_ms())),
            ),
            AttentionSilence::Enabled | AttentionSilence::UntilEnabled => None,
        }
    }

    /// Adopt a silence this window chose or read, uncrossing or crossing out
    /// the sign and telling subscribers at once.
    pub(super) fn adopt_attention_silence(&mut self, silence: AttentionSilence) {
        if self.attention_silence == silence {
            return;
        }
        self.attention_silence = silence;
        self.frames.invalidate();
        self.publish_attention_events();
    }

    pub(super) fn poll_shared_settings(&mut self) {
        // Silence expiry does not touch the settings file, so check it every turn before the poll
        // interval.
        let current = self.attention_silence_now();
        if current != self.attention_silence {
            self.adopt_attention_silence(current);
            let _ = diagnostic_line("mutator_attention_unsilenced reason=elapsed\n".to_owned());
        }
        let now = seeddesk_core::clock::behaviour();
        if !self.readiness.settings
            || now < self.next_settings_poll
            || self.workers.filesystem.pending("settings")
            || self.workers.filesystem.pending("settings-read")
        {
            return;
        }
        self.next_settings_poll = now + SHARED_SETTINGS_RETRY;
        self.readiness.settings = false;
        let store = self.settings_store.clone();
        let observed = self.shared_settings_revision;
        let queued = self.filesystem_once(
            "settings-read".to_owned(),
            crate::frontend::filesystem::ProgressLabel::silent(),
            move || {
                let revision = store.revision();
                (revision != observed).then(|| (store.load(), revision))
            },
            |window, result| {
                let Some((settings, revision)) = result else {
                    return;
                };
                if window.workers.filesystem.pending("settings") {
                    window.readiness.settings = true;
                    return;
                }
                window.readiness.settings |= settings.is_err();
                if settings.is_ok() {
                    window.shared_settings_revision = revision;
                }
                if let Ok(settings) = settings {
                    window.adopt_general_settings(&settings);
                    // A slider being dragged keeps the value under the
                    // pointer until its release saves it.
                    if !matches!(
                        window.pointer_drag,
                        Some(DragTarget::SettingsCpuTarget { .. })
                    ) {
                        window.settings.cpu_target_percent = settings.cpu_target_percent;
                    }
                    window.frames.invalidate();
                    window.adopt_attention_silence(
                        settings.attention_silence().current(now_unix_ms()),
                    );
                }
            },
        );
        if !matches!(&queued, Ok(true)) {
            self.readiness.settings = true;
        }
        self.disk_error(queued);
    }

    /// Indices into `chats` currently listed in the sidebar: archived chats in creation order or
    /// working chats in arranged order, nested under coordinators (excluding folded subtrees).
    /// `sidebar_first_visible` indexes this list.
    pub(super) fn visible_chats(&self) -> Vec<usize> {
        self.visible_chat_rows()
            .into_iter()
            .map(|row| row.index)
            .collect()
    }

    /// Switch the sidebar between the working chats and the archived ones.
    /// Each list opens scrolled to its top; the open conversation and the
    /// merge manager stay exactly as they are.
    pub(super) fn toggle_archive_view(&mut self) {
        // Reaching for the other list gives up on a pending new chat, exactly
        // as reaching for a conversation or for the manager does.
        self.close_picker();
        self.archive_open = !self.archive_open;
        self.sidebar_first_visible = 0;
        self.frames.invalidate();
        let _ = diagnostic_line(format!("mutator_archive_view open={}\n", self.archive_open));
    }

    /// Further limit the Archive view to the exceptional chats marked with a
    /// red `!`: those whose private checkout has not yet been reclaimed.
    pub(super) fn toggle_archive_workspace_filter(&mut self) {
        if !self.archive_open {
            return;
        }
        self.close_picker();
        self.archive_workspaces_only = !self.archive_workspaces_only;
        self.sidebar_first_visible = 0;
        self.frames.invalidate();
        // Logs only the bounded row count (no chat identity) because unreclaimed archived checkouts
        // are a transient state until host retirement.
        let _ = diagnostic_line(format!(
            "mutator_archive_workspace_filter enabled={} listed={}\n",
            self.archive_workspaces_only,
            self.visible_chats().len()
        ));
    }

    /// Returns true if archiving this chat should discard it completely rather than reversibly
    /// archive it (no messages, draft, custom name, pending op, or retained metadata).
    pub(super) fn chat_is_wholly_empty(&self, index: usize) -> bool {
        let entry = &self.chats[index];
        let identity = entry.identity();
        entry.chat.transcript_messages_total == 0
            && !entry.shared.liveness.is_settling()
            && entry.chat.input.text().is_empty()
            && entry.chat.pictures.is_empty()
            && entry.chat.prepared.is_empty()
            && !entry.prepared_deferred
            && !entry.chat.prepared_unstored
            && entry.chat.fleet.is_default()
            && !entry.chat.fleet_unstored
            && entry.chat.custom_name.is_none()
            // A chat whose person keeps its worktree is archived like any
            // other, never deleted from under that choice.
            && !entry.chat.keep_worktree
            && entry.chat.merged.is_none()
            && entry.chat.repair.is_none()
            && entry.chat.duplicated_from.is_none()
            && entry.shared.pending_submission.is_none()
            && entry.shared.pending_diagnostic.is_none()
            && entry.shared.pending_prepared_chat.is_none()
            && entry.shared.accepted_opening_copies.is_none()
            && entry.shared.pending_host_operations.is_empty()
            && !self.workers.filesystem.pending_for_chat(identity)
            && !self.pending_attachment_chats.contains(identity)
            && !self.pending_pastes.contains(identity)
            && !self
                .staged_attachments
                .iter()
                .any(|(attachment, _)| attachment.reference().chat_identity == identity)
            && !self
                .deferred_attachment_stages
                .iter()
                .any(|attachment| attachment.chat_identity == identity)
            && !self
                .abandoned_attachments
                .iter()
                .any(|attachment| attachment.reference().chat_identity == identity)
    }

    /// Every reason archiving this chat is worth asking about, as this
    /// window's projection of the chat and of the merge manager's queue sees
    /// it right now.
    #[cfg(test)]
    pub(super) fn chat_archive_concerns(&self, index: usize) -> Vec<ArchiveConcern> {
        self.chat_archive_concerns_with(index, false)
    }

    fn chat_archive_concerns_with(
        &self,
        index: usize,
        uncommitted_on_disk: bool,
    ) -> Vec<ArchiveConcern> {
        let entry = &self.chats[index];
        let snapshot = self.merge_manager_model.snapshot.as_deref();
        archive_concerns(ArchiveState {
            agent_running: entry.agent_is_running(),
            gate_running: entry.authoritative_gate_is_running(),
            uncommitted: uncommitted_on_disk || entry.workspace_holds_uncommitted_work(),
            keeps_worktree: entry.chat.keep_worktree,
            conflict: snapshot
                .is_some_and(|snapshot| chat_has_conflict(snapshot, entry.identity())),
            offer: entry.candidate_action(),
            unaccepted: entry.blocked_try_reason().is_some(),
        })
    }

    /// Archives quiet chats immediately, but prompts first if running, unmerged, or holding
    /// uncommitted edits (archiving retires the host and reaps its checkout).
    /// If no host answered and worktree isn't kept, checks disk checkouts on the filesystem worker
    /// first.
    pub(super) fn press_archive_control(&mut self, index: usize) {
        self.archive_chats(vec![self.chats[index].identity().to_owned()]);
    }

    /// [`Self::press_archive_control`] for every chat of one press: the quiet ones go at once
    /// and all the others are asked about on one card.
    pub(super) fn archive_chats(&mut self, identities: Vec<String>) {
        let mut asked = Vec::new();
        let mut unread = Vec::new();
        for identity in identities {
            let Some(index) = self.chats.index_of(&identity) else {
                continue;
            };
            let entry = &self.chats[index];
            if entry.chat.archived || entry.chat.deleting {
                continue;
            }
            let host_answered = entry.shared.host.is_some() && entry.shared.host_snapshot_answered;
            // `archive_or_ask` refuses a chat under a pending trusted decision card outright, so
            // its checkout is not read for it.
            if host_answered || entry.chat.keep_worktree || entry.awaits_trusted_decision() {
                asked.extend(self.archive_or_ask(&identity, false));
            } else {
                unread.push((identity, entry.shared.directory.clone()));
            }
        }
        if unread.is_empty() {
            self.ask_to_archive(asked);
            return;
        }
        let key = unread
            .iter()
            .map(|(identity, _)| identity.as_str())
            .collect::<Vec<_>>()
            .join("+");
        let project_root = self.project_root.clone();
        let queued = self.filesystem_once(
            format!("archive-check:{key}"),
            crate::frontend::filesystem::ProgressLabel::silent(),
            move || {
                // Git runs only in the chat's own worktrees, each a worktree
                // of the repository the window's own records name; one that
                // cannot be named counts as holding work.
                let repository = crate::resolve_canonical_repository(&project_root);
                unread
                    .into_iter()
                    .map(|(identity, directory)| {
                        let uncommitted = repository.as_ref().map_or(true, |(_, common)| {
                            crate::checkouts_hold_uncommitted_work(common, &directory)
                        });
                        (identity, uncommitted)
                    })
                    .collect::<Vec<_>>()
            },
            move |window, read| {
                let mut asked = asked;
                for (identity, uncommitted) in read {
                    asked.extend(window.archive_or_ask(&identity, uncommitted));
                }
                window.ask_to_archive(asked);
            },
        );
        self.disk_error(queued);
    }

    /// Archive one chat nothing speaks against, or name what does.
    fn archive_or_ask(&mut self, identity: &str, uncommitted: bool) -> Option<ConcernedChat> {
        let index = self.chats.index_of(identity)?;
        if self.chats[index].chat.archived || self.chats[index].chat.deleting {
            return None;
        }
        // Refuse outright via `set_chat_archived` rather than raising an archive confirmation over
        // a pending trusted decision card.
        if self.chats[index].awaits_trusted_decision() {
            self.set_chat_archived(index, true);
            return None;
        }
        let concerns = self.chat_archive_concerns_with(index, uncommitted);
        if concerns.is_empty() {
            self.set_chat_archived_with_reason(index, true, Some("Archived by the person."), false);
            return None;
        }
        Some(ConcernedChat {
            chat: identity.to_owned(),
            title: self.chats[index].chat.title(),
            concerns,
            keeps_worktree: self.chats[index].chat.keep_worktree,
        })
    }

    fn ask_to_archive(&mut self, chats: Vec<ConcernedChat>) {
        let Some(confirmation) = ArchiveConfirmation::about(chats) else {
            return;
        };
        // The card is the window's popup while it stands, and the row menu
        // was the popup before it. Two at once is one more than any press
        // can put away.
        self.close_chat_menu();
        for chat in &confirmation.chats {
            let _ = diagnostic_line(format!(
                "mutator_archive_confirmation_requested chat={} reasons={}\n",
                chat.chat,
                chat.diagnostic_reasons()
            ));
        }
        self.window_question = Some(WindowQuestion::Archive(confirmation));
        self.frames.invalidate();
    }

    /// Decline the standing window question: keep the chat for an archive
    /// question, or keep the entry read only for a path-write question. Every
    /// press that is not the card's affirmative answer means this, so it has
    /// to be able to run when nothing is standing at all.
    pub(super) fn decline_window_question(&mut self) {
        let Some(question) = self.window_question.take() else {
            return;
        };
        self.frames.invalidate();
        match question {
            WindowQuestion::Archive(confirmation) => {
                for chat in &confirmation.chats {
                    let _ = diagnostic_line(format!(
                        "mutator_archive_confirmation_cancelled chat={}\n",
                        chat.chat
                    ));
                }
            }
            WindowQuestion::LetWrite(confirmation) => {
                let _ = diagnostic_line(format!(
                    "mutator_path_write_answer chat={} allowed=false\n",
                    confirmation.chat
                ));
            }
        }
    }

    /// Archives the confirmed chats by re-looking up their identities, since the shared store may
    /// reorder or remove entries in `chats` while the card is open.
    pub(super) fn confirm_archive_confirmation(&mut self) {
        if !matches!(self.window_question, Some(WindowQuestion::Archive(_))) {
            return;
        }
        let Some(WindowQuestion::Archive(confirmation)) = self.window_question.take() else {
            return;
        };
        self.frames.invalidate();
        let mut listed = false;
        for chat in &confirmation.chats {
            let Some(index) = self.chats.index_of(&chat.chat) else {
                continue;
            };
            listed = true;
            if !self.chats[index].chat.archived && !self.chats[index].chat.deleting {
                self.set_chat_archived_with_reason(
                    index,
                    true,
                    Some("Archived by the person."),
                    false,
                );
            }
        }
        if !listed {
            self.notice = Some(Notice::navigation_text(
                "notice.that_chat_is_no_longer_listed_in_this_window_so_f4043d",
            ));
        }
    }

    /// Give up a standing question the window can no longer honestly ask:
    /// its chat has left this window, a trusted card has been raised over it
    /// and must not be answered through a card standing on top of it, or a
    /// write question's Settings card no longer stands for that chat alone.
    ///
    /// A chat that reached the archive by another route — another window, or
    /// this one's own answer — is exactly the same case: the question has
    /// been settled elsewhere and asking it again would be asking about
    /// something that already happened. A card about several chats stands
    /// unchanged until that holds for all of them, so nothing moves under a
    /// press on its way to it.
    pub(super) fn reconcile_window_question(&mut self) {
        let Some(question) = self.window_question.as_ref() else {
            return;
        };
        let asked = question.chats();
        let chat = asked[0];
        let settled = self.modal_consent_open()
            || !asked.iter().any(|chat| {
                self.chats
                    .by_identity(chat)
                    .is_some_and(|entry| !entry.chat.archived)
            })
            || (matches!(question, WindowQuestion::LetWrite(_))
                && (!self
                    .chat_settings_menu
                    .as_deref()
                    .is_some_and(|chats| chats.len() == 1 && chats[0] == chat)
                    || {
                        let identities = self.settings_chat_identities();
                        identities.len() != 1 || identities[0] != chat
                    }));
        if settled {
            self.window_question = None;
            self.frames.invalidate();
        }
    }

    /// Optimistically updates archive/restore/delete UI before the fenced shared-store write
    /// completes (which can block seconds on a journal commit), rolling back on failure.
    /// Deleting entries hide immediately while host stop and resource removal wait on ownership and
    /// merge-manager fences.
    pub(super) fn set_chat_archived(&mut self, index: usize, archived: bool) {
        self.set_chat_archived_with_reason(index, archived, None, false);
    }

    pub(super) fn set_chat_archived_with_reason(
        &mut self,
        index: usize,
        archived: bool,
        reason: Option<&'static str>,
        automatic_child: bool,
    ) {
        if archived && self.chats[index].awaits_trusted_decision() {
            self.notice = Some(Notice::navigation_text(
                "notice.this_chat_has_a_trusted_confirmation_waiting_dec_4fa9da",
            ));
            self.frames.invalidate();
            return;
        }
        let identity = self.chats[index].identity().to_owned();
        self.forget_settled_workspace_cleanup(&identity);
        let deleting = archived && self.chat_is_wholly_empty(index);
        let restored = (
            self.chats[index].chat.archived,
            self.chats[index].chat.deleting,
        );
        self.apply_archive_projection(index, archived, deleting, true);
        let index = if archived {
            index
        } else {
            self.stand_relisted_chat(index)
        };
        // The chat just left the list on screen; keeping it active would
        // leave a conversation open with no row anywhere to show for it.
        if self.active_chat == Some(index) {
            self.transition_active_chat(None);
        }
        self.deselect_chat(&identity);
        self.clamp_sidebar_scroll();
        let store = self.chat_store.clone();
        let target = identity.clone();
        let queued = self.filesystem(
            format!("archive:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving archive choice…"),
            move || {
                if deleting {
                    store.request_empty_chat_deletion(&target)
                } else {
                    store.write_chat_archived(&target, archived)
                }
            },
            move |window, result| {
                let show_failure = match &result {
                    Err(error) if automatic_child => window.automatic_child_archive_failed(&identity, error, false),
                    Ok(_) if automatic_child => {
                        window.automatic_child_archive_succeeded(&identity);
                        true
                    }
                    _ => true,
                };
                let Some(index) = window
                    .chats
                    .iter()
                    .position(|entry| entry.identity() == identity)
                else {
                    return;
                };
                if let Err(error) = result {
                    // Roll back optimistic projection on store failure, and report it in the notice
                    // band too since archiving closed the active conversation.
                    window.apply_archive_projection(index, restored.0, restored.1, false);
                    let index = if unlisted_chat(&window.chats[index]) {
                        index
                    } else {
                        let index = window.stand_relisted_chat(index);
                        // A chat never given a place has none that the list
                        // could have been renumbered around meanwhile.
                        if window.chats[index].chat.order.is_some() {
                            window.store_relisted_chat_order();
                        }
                        index
                    };
                    window.clamp_sidebar_scroll();
                    let text = format!(
                        "Could not store the chat's {}: {error:#}",
                        if deleting {
                            "deletion request"
                        } else {
                            "archive flag"
                        }
                    );
                    if show_failure {
                        window.notice = Some(Notice::raw(text.clone()));
                        window.report_chat_failure(index, text);
                    }
                    window.frames.invalidate();
                    return;
                }
                window.apply_archive_projection(index, archived, deleting, false);
                if !deleting {
                    if let Some(text) = reason {
                        if let Err(error) = window.request_private_chat_host(index, ChatHostWireCommand::SystemNote { text: text.to_owned() }) {
                            let _ = diagnostic_line(format!("mutator_archive_reason_not_recorded chat={identity} reason={error:#}\n"));
                        }
                    }
                }
                if archived {
                    window.request_workspace_cleanup_snapshot();
                    // Trigger immediate host probe and retirement check so an idle archived host
                    // releases its worktree right away instead of waiting for the background probe
                    // interval.
                    let shared = &mut window.chats[index].shared;
                    shared.probe_requested = true;
                    shared.next_host_retirement = seeddesk_core::clock::behaviour();
                } else {
                    window.workspace_cleanup_failures.remove(&identity);
                }
                if deleting {
                    // Deletion marker is already durable; Stop is idempotent with its op UUID in
                    // the host ledger so the workspace reconciler retries if transport is
                    // ambiguous.
                    if window.chats[index].shared.host.is_some() {
                        if let Err(error) =
                            window.request_private_chat_host(index, ChatHostWireCommand::Stop)
                        {
                            window.notice = Some(Notice::navigation_detail("notice.this_empty_chat_is_hidden_and_will_be_deleted_bu_ca0a05", format!("{error:#}")));
                        }
                    }
                    let _ = diagnostic_line(format!(
                        "mutator_empty_chat_deletion_requested chat={identity}\n"
                    ));
                }
                window.clamp_sidebar_scroll();
                window.frames.invalidate();
                if !deleting {
                    let _ = diagnostic_line(format!(
                        "mutator_chat_{} chat={identity}\n",
                        if archived { "archived" } else { "unarchived" }
                    ));
                }
                if !archived {
                    window.store_relisted_chat_order();
                }
            },
        );
        if let Err(error) = &queued {
            // Nothing was admitted, so no completion will ever settle the
            // projection above. Take it back here instead.
            self.apply_archive_projection(index, restored.0, restored.1, false);
            self.clamp_sidebar_scroll();
            if automatic_child {
                if self.automatic_child_archive_failed(
                    self.chats[index].identity().to_owned().as_str(),
                    error,
                    true,
                ) {
                    let text = format!("Could not store the chat's archive flag: {error:#}");
                    self.notice = Some(Notice::raw(text.clone()));
                    self.report_chat_failure(index, text);
                }
                return;
            }
        }
        self.disk_error(queued);
    }

    /// Restores an unarchived chat to its last working row (or end if shorter) and returns its new
    /// `chats` index; unarranged chats stay in place.
    fn stand_relisted_chat(&mut self, index: usize) -> usize {
        if !self.chats.as_slice()[index + 1..].iter().all(unlisted_chat) {
            return index;
        }
        let identity = self.chats[index].identity().to_owned();
        let row = self.chats[index]
            .chat
            .order
            .and_then(|place| usize::try_from(place).ok());
        let to = row.and_then(|row| {
            self.chats.as_slice()[..index]
                .iter()
                .enumerate()
                .filter(|(_, entry)| !unlisted_chat(entry))
                .nth(row)
                .map(|(position, _)| position)
        });
        self.rearrange_chats(|chats| {
            if let Some(to) = to {
                move_range_in_list(chats, index, 1, to);
            }
            gather_chat_blocks(chats);
        });
        self.chats.index_of(&identity).unwrap_or(index)
    }

    /// Persists the working order after relisting so stale frozen positions don't re-sort the list,
    /// deferring until an active `ChatRow` drag finishes.
    fn store_relisted_chat_order(&mut self) {
        if matches!(self.pointer_drag, Some(DragTarget::ChatRow(_))) {
            self.deferred_chat_order_store = true;
        } else {
            self.store_chat_order();
        }
    }

    pub(super) fn store_deferred_chat_order(&mut self) {
        if std::mem::take(&mut self.deferred_chat_order_store) {
            self.store_chat_order();
        }
    }

    /// Bump sidecar revision so in-flight disk reads cannot overwrite the optimistic projection.
    fn apply_archive_projection(
        &mut self,
        index: usize,
        archived: bool,
        deleting: bool,
        unstored: bool,
    ) {
        if !archived {
            self.readiness
                .cleanup_retry
                .remove(self.chats[index].identity());
        }
        let chat = &mut self.chats[index].chat;
        chat.archived = archived;
        chat.deleting = deleting;
        chat.archive_unstored = unstored;
        chat.bump_sidecar_revision();
        self.frames.invalidate();
    }

    /// Durable, cross-window suppression of a chat from the title-bar attention indicator for
    /// `excuse` (or clears suppression when `None`), without moving the row or interrupting
    /// execution.
    pub(super) fn set_chat_excuse(&mut self, index: usize, excuse: Option<ChatExcuse>) {
        let identity = self.chats[index].identity().to_owned();
        let store = self.chat_store.clone();
        let target = identity.clone();
        let queued = self.filesystem(
            format!("excused:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Saving attention choice…",
            ),
            move || store.write_chat_excuse(&target, excuse),
            move |window, result| {
                let Some(index) = window
                    .chats
                    .iter()
                    .position(|entry| entry.identity() == identity)
                else {
                    return;
                };
                if let Err(error) = result {
                    window.notice = Some(Notice::navigation_detail(
                        "notice.could_not_store_whether_this_chat_counts_as_wait_6f424d",
                        format!("{error:#}"),
                    ));
                    window.frames.invalidate();
                    return;
                }
                window.chats[index].chat.excuse = excuse;
                window.chats[index].chat.bump_sidecar_revision();
                window.frames.invalidate();
                let _ = diagnostic_line(match excuse {
                    None => format!("mutator_chat_counted chat={identity}\n"),
                    Some(ChatExcuse::Forever) => format!("mutator_chat_excused chat={identity}\n"),
                    Some(ChatExcuse::Until(until)) => {
                        format!("mutator_chat_excused chat={identity} until={until}\n")
                    }
                });
            },
        );
        self.disk_error(queued);
    }

    /// Clears expired timed excuses locally using the shared deadline; no store write is needed
    /// since every window and store read treats past deadlines as expired.
    pub(super) fn expire_chat_excuses(&mut self) {
        let now = seeddesk_core::clock::wall_since_epoch();
        for mut entry in self.chats.maintained_mut() {
            if entry
                .chat
                .excuse
                .is_some_and(|excuse| !excuse.stands_at(now))
            {
                entry.chat.excuse = None;
                self.frames.invalidate();
                let _ = diagnostic_line(format!(
                    "mutator_chat_excuse_ran_out chat={}\n",
                    entry.identity()
                ));
            }
        }
    }

    /// Durably toggles `keep_worktree` across windows, restarts, and merge-manager cleanup;
    /// clearing it on an already-archived chat lets the next cleanup pass reclaim the checkout.
    pub(super) fn set_chat_keep_worktree(&mut self, index: usize, kept: bool) {
        let identity = self.chats[index].identity().to_owned();
        let store = self.chat_store.clone();
        let target = identity.clone();
        let queued = self.filesystem(
            format!("keep-worktree:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Saving whether archiving keeps the worktree…",
            ),
            move || store.write_chat_keep_worktree(&target, kept),
            move |window, result| {
                let Some(index) = window
                    .chats
                    .iter()
                    .position(|entry| entry.identity() == identity)
                else {
                    return;
                };
                if let Err(error) = result {
                    window.notice = Some(Notice::navigation_detail(
                        "notice.could_not_store_whether_archiving_keeps_this_cha_9f12ff",
                        format!("{error:#}"),
                    ));
                    window.frames.invalidate();
                    return;
                }
                let entry = &mut window.chats[index];
                entry.chat.keep_worktree = kept;
                entry.chat.bump_sidecar_revision();
                window.frames.invalidate();
                let _ = diagnostic_line(format!(
                    "mutator_chat_{} chat={identity}\n",
                    if kept {
                        "keep_worktree_on"
                    } else {
                        "keep_worktree_off"
                    }
                ));
            },
        );
        self.disk_error(queued);
    }

    /// Durably toggles auto-merge across windows and restarts: enabling re-requests commits an
    /// earlier auto-merge couldn't queue, while disabling leaves already-queued merges intact.
    pub(super) fn set_chat_auto_merge(&mut self, index: usize, marked: bool) {
        let identity = self.chats[index].identity().to_owned();
        let store = self.chat_store.clone();
        let target = identity.clone();
        let queued = self.filesystem(
            format!("auto-merge:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Saving auto merge mode…",
            ),
            move || store.write_chat_auto_merge(&target, marked),
            move |window, result| {
                let Some(index) = window
                    .chats
                    .iter()
                    .position(|entry| entry.identity() == identity)
                else {
                    return;
                };
                if let Err(error) = result {
                    window.notice = Some(Notice::navigation_detail(
                        "notice.could_not_store_whether_this_chat_merges_automat_7ea94a",
                        format!("{error:#}"),
                    ));
                    window.frames.invalidate();
                    return;
                }
                let entry = &mut window.chats[index];
                entry.chat.auto_merge = marked;
                entry.shared.auto_merge_requested = None;
                entry.chat.bump_sidecar_revision();
                // Children that land themselves follow this chat's mode.
                window.readiness.models = true;
                window.frames.invalidate();
                let _ = diagnostic_line(format!(
                    "mutator_chat_{} chat={identity}\n",
                    if marked {
                        "auto_merge_on"
                    } else {
                        "auto_merge_off"
                    }
                ));
            },
        );
        self.disk_error(queued);
    }

    /// Marks or clears the chat's `done` state (`crate::done`) under the chat's store claim so it
    /// cannot race with the host clearing `done` for a new message.
    pub(super) fn set_chat_done(&mut self, index: usize, marked: bool) {
        let identity = self.chats[index].identity().to_owned();
        let store = self.chat_store.clone();
        let target = identity.clone();
        let done = marked.then(|| crate::ChatDone::by_person(crate::now_unix_ms()));
        let stored = done.clone();
        let queued = self.filesystem(
            format!("done:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Saving whether this chat is done…",
            ),
            move || store.write_chat_done(&target, stored.as_ref()),
            move |window, result| {
                let Some(index) = window
                    .chats
                    .iter()
                    .position(|entry| entry.identity() == identity)
                else {
                    return;
                };
                if let Err(error) = result {
                    window.notice = Some(Notice::navigation_detail(
                        "notice.could_not_store_whether_this_chat_is_done_8f8605",
                        format!("{error:#}"),
                    ));
                    window.frames.invalidate();
                    return;
                }
                let entry = &mut window.chats[index];
                entry.chat.done = done;
                entry.chat.bump_sidecar_revision();
                window.refresh_placement_reservations();
                let _ = diagnostic_line(format!(
                    "mutator_chat_{} chat={identity}\n",
                    if marked {
                        "marked_done"
                    } else {
                        "marked_not_done"
                    }
                ));
            },
        );
        self.disk_error(queued);
    }

    /// Publishes changed sidebar queue priorities (including archived chats) to the Test Worker
    /// Pool on the disk worker, inheriting highest row/class across `wait_graph` dependents and
    /// keeping coordinator trees under their root. Coalesces retries if an earlier write is in
    /// flight.
    pub(crate) fn publish_queue_places(&mut self) {
        if self.workers.filesystem.close_requested {
            return;
        }
        let maintained: BTreeSet<usize> = self.chats.maintenance_indices().into_iter().collect();
        let mut included = maintained.clone();
        let mut pending: Vec<usize> = maintained.iter().copied().collect();
        while let Some(index) = pending.pop() {
            if let Some(parent) = self.chats[index]
                .chat
                .child
                .as_ref()
                .filter(|child| child.taken_over.is_none())
                .and_then(|child| self.chats.index_of(&child.parent))
            {
                if included.insert(parent) {
                    pending.push(parent);
                }
            }
        }
        let indices: Vec<usize> = included.into_iter().collect();
        let places: Vec<Option<u32>> = working_list_places(
            indices
                .iter()
                .map(|&index| &self.chats[index])
                .map(|entry| (entry.identity(), entry.chat.archived || entry.chat.deleting)),
        )
        .map(|(_, place)| place)
        .collect();
        let loans = self.queue_loans_for(&indices, &places);
        let desired = || {
            indices
                .iter()
                .copied()
                .zip(loans.iter())
                .filter(|(index, _)| maintained.contains(index))
                .map(|(index, loan)| {
                    let entry = &self.chats[index];
                    (
                        entry.identity(),
                        metadata_publication::PublicationValue::Queue(
                            loan.clone(),
                            entry.chat.high_priority,
                            entry.chat.side_queue,
                            entry.chat.deleting,
                        ),
                    )
                })
        };
        let now = seeddesk_core::clock::behaviour();
        if self.scheduler_publications.unchanged(
            metadata_publication::PublicationKind::Queue,
            desired(),
            now,
        ) {
            return;
        }
        let desired = desired()
            .map(|(identity, value)| (identity.to_owned(), value))
            .collect();
        let changed = self.scheduler_publications.due(
            metadata_publication::PublicationKind::Queue,
            desired,
            seeddesk_core::clock::behaviour(),
        );
        if changed.is_empty() {
            return;
        }
        let attempted = changed.clone();
        let store = self.chat_store.clone();
        let queued = self.filesystem_once(
            "chat-queue-places".to_owned(),
            crate::frontend::filesystem::ProgressLabel::silent(),
            move || {
                let mut sdscheduler_standings = Vec::new();
                let results = changed
                    .into_iter()
                    .map(|(identity, value)| {
                        let metadata_publication::PublicationValue::Queue(
                            loan,
                            high_priority,
                            side_queue,
                            deleting,
                        ) = &value
                        else {
                            unreachable!()
                        };
                        let result = store
                            .write_chat_queue_place(&identity, loan.place)
                            .and_then(|()| store.write_chat_lent_class(&identity, loan.class))
                            .and_then(|()| {
                                store.write_chat_lent_placement(&identity, loan.placement)
                            })
                            .and_then(|()| {
                                if *deleting {
                                    Ok(())
                                } else {
                                    loan.authority.as_ref().map_or(Ok(()), |standing| {
                                        store.publish_chat_scheduler_standing(&identity, standing)
                                    })
                                }
                            });
                        if result.is_ok() && !*deleting {
                            let (queue, priority) = if let Some(standing) = loan.authority.as_ref()
                            {
                                (standing.effective_queue(), standing.priority.clone())
                            } else {
                                let tier = if *high_priority {
                                    seeddesk_workflow::sdscheduler_ipc::TIER_HIGH_PRIORITY
                                } else {
                                    seeddesk_workflow::sdscheduler_ipc::TIER_NORMAL
                                };
                                let queue = if *side_queue {
                                    seeddesk_workflow::sdscheduler_ipc::SIDE_QUEUE
                                } else {
                                    seeddesk_workflow::sdscheduler_ipc::MAIN_QUEUE
                                };
                                (
                                    queue,
                                    vec![
                                        seeddesk_workflow::sdscheduler_ipc::APP_TIER_MUTATOR,
                                        tier,
                                        seeddesk_workflow::sdscheduler_ipc::row_rank(loan.place),
                                    ],
                                )
                            };
                            sdscheduler_standings.push((
                                identity.clone(),
                                queue.to_owned(),
                                priority,
                            ));
                        }
                        (identity, value, result)
                    })
                    .collect::<Vec<_>>();
                sync_sdscheduler_chat_standings(
                    &store.shared_state_directory,
                    &sdscheduler_standings,
                );
                results
            },
            |window, results| {
                window.finish_metadata_publication(
                    metadata_publication::PublicationKind::Queue,
                    results,
                    false,
                )
            },
        );
        if let Err(error) = queued {
            let detail = format!("{error:#}");
            self.finish_metadata_publication(
                metadata_publication::PublicationKind::Queue,
                attempted
                    .into_iter()
                    .map(|(identity, value)| {
                        (identity, value, Err(anyhow::anyhow!(detail.clone())))
                    })
                    .collect(),
                true,
            );
        }
    }

    /// Durably toggles Priority status (red row tint across windows/restarts); affects
    /// queued/waiting host-capacity gates within ~1s without preempting running work.
    pub(super) fn set_chat_high_priority(&mut self, index: usize, marked: bool) {
        let identity = self.chats[index].identity().to_owned();
        let store = self.chat_store.clone();
        let target = identity.clone();
        let queued = self.filesystem(
            format!("priority:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving priority…"),
            move || store.write_chat_high_priority(&target, marked),
            move |window, result| {
                let Some(index) = window
                    .chats
                    .iter()
                    .position(|entry| entry.identity() == identity)
                else {
                    return;
                };
                if let Err(error) = result {
                    window.notice = Some(Notice::navigation_detail(
                        "notice.could_not_store_whether_this_chat_is_a_priority_chat_9f0c48",
                        format!("{error:#}"),
                    ));
                    window.frames.invalidate();
                    return;
                }
                window.chats[index].chat.high_priority = marked;
                window.chats[index].chat.bump_sidecar_revision();
                window.frames.invalidate();
                let _ = diagnostic_line(format!(
                    "mutator_chat_{} chat={identity}\n",
                    if marked {
                        "marked_high_priority"
                    } else {
                        "returned_to_normal_priority"
                    }
                ));
            },
        );
        self.disk_error(queued);
    }

    /// Durably moves a chat between main and side queues (water-blue indicator across
    /// windows/restarts); affects queued/waiting host-capacity gates within ~1s without preempting
    /// running work.
    pub(super) fn set_chat_side_queue(&mut self, index: usize, side: bool) {
        let identity = self.chats[index].identity().to_owned();
        let store = self.chat_store.clone();
        let target = identity.clone();
        let queued = self.filesystem(
            format!("queue:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving queue…"),
            move || store.write_chat_side_queue(&target, side),
            move |window, result| {
                let Some(index) = window
                    .chats
                    .iter()
                    .position(|entry| entry.identity() == identity)
                else {
                    return;
                };
                if let Err(error) = result {
                    window.notice = Some(Notice::navigation_detail(
                        "notice.could_not_store_which_queue_this_chat_is_in_d0db98",
                        format!("{error:#}"),
                    ));
                    window.frames.invalidate();
                    return;
                }
                window.chats[index].chat.side_queue = side;
                window.chats[index].chat.bump_sidecar_revision();
                window.frames.invalidate();
                let _ = diagnostic_line(format!(
                    "mutator_chat_{} chat={identity}\n",
                    if side {
                        "moved_to_side_queue"
                    } else {
                        "moved_to_main_queue"
                    }
                ));
            },
        );
        self.disk_error(queued);
    }

    /// Hold the first visible row across a background catalog update. A list
    /// at its top stays at its top, including during initial discovery.
    pub(super) fn sidebar_scroll_anchor(&self) -> Option<SidebarScrollAnchor> {
        if self.sidebar_first_visible == 0 {
            return None;
        }
        let index = *self.sidebar_slots().get(self.sidebar_first_visible)?;
        Some(SidebarScrollAnchor(self.chats[index].identity().to_owned()))
    }

    /// Keep the row held before an update at the same screen position. If
    /// it left the shown list, keep the offset within the remaining rows.
    /// Selecting a chat still reveals it through `ensure_active_chat_visible`.
    pub(super) fn restore_sidebar_scroll(&mut self, anchor: Option<SidebarScrollAnchor>) {
        let slots = self.sidebar_slots();
        let position = anchor.and_then(|SidebarScrollAnchor(identity)| {
            slots
                .iter()
                .position(|&index| self.chats[index].identity() == identity)
        });
        let next = clamped_sidebar_first_visible(
            position.unwrap_or(self.sidebar_first_visible),
            slots.len(),
            usage_adjusted_height(self.height, self.usage.len(), self.settings.maintainer_mode),
            self.settings.maintainer_mode,
        );
        if next != self.sidebar_first_visible {
            self.sidebar_first_visible = next;
            self.invalidate_presentation();
        }
    }

    pub(crate) fn ensure_active_chat_visible(&mut self) {
        let Some(active) = self.active_chat else {
            return;
        };
        // An active chat missing from the shown list — open under the other
        // view — has no row to scroll to.
        let Some(position) = self.sidebar_slots().iter().position(|&slot| slot == active) else {
            return;
        };
        let capacity = sidebar_chat_capacity(
            usage_adjusted_height(self.height, self.usage.len(), self.settings.maintainer_mode),
            self.settings.maintainer_mode,
        );
        if position < self.sidebar_first_visible {
            self.sidebar_first_visible = position;
        } else if position >= self.sidebar_first_visible.saturating_add(capacity) {
            self.sidebar_first_visible = position.saturating_add(1).saturating_sub(capacity);
        }
    }

    pub(crate) fn scroll_sidebar(&mut self, rows: i32) {
        // A wheel turned while a drag carries chats through the list scrolls
        // the list the drag closed up, and the stack takes the slot that
        // brings under it at once.
        if self.scroll_carried_chats(rows) {
            return;
        }
        let capacity = sidebar_chat_capacity(
            usage_adjusted_height(self.height, self.usage.len(), self.settings.maintainer_mode),
            self.settings.maintainer_mode,
        );
        let maximum = self.sidebar_slots().len().saturating_sub(capacity);
        let next = if rows.is_negative() {
            self.sidebar_first_visible
                .saturating_sub(rows.unsigned_abs() as usize)
        } else {
            self.sidebar_first_visible
                .saturating_add(rows as usize)
                .min(maximum)
        };
        if next != self.sidebar_first_visible {
            // A press on a row that has not moved yet closes the list up only
            // once it does, and the list it closes up has scrolled with this.
            if let Some(DragTarget::ChatRow(drag)) = self.pointer_drag.as_mut() {
                drag.group = drag.group.map(|hold| {
                    hold.scrolled(
                        next as isize - self.sidebar_first_visible as isize,
                        f64::from(chat_row_height() + CHAT_ROW_GAP),
                    )
                });
                drag.first_row = if next > self.sidebar_first_visible {
                    drag.first_row + (next - self.sidebar_first_visible)
                } else {
                    drag.first_row
                        .saturating_sub(self.sidebar_first_visible - next)
                };
            }
            self.sidebar_first_visible = next;
            self.invalidate_presentation();
        }
    }

    /// Clamps sidebar scroll offset after list shrinkage or window height growth so no empty rows
    /// remain below the last chat.
    pub(crate) fn clamp_sidebar_scroll(&mut self) {
        let next = clamped_sidebar_first_visible(
            self.sidebar_first_visible,
            self.sidebar_slots().len(),
            usage_adjusted_height(self.height, self.usage.len(), self.settings.maintainer_mode),
            self.settings.maintainer_mode,
        );
        if next != self.sidebar_first_visible {
            self.sidebar_first_visible = next;
            self.invalidate_presentation();
        }
    }

    /// Scrolls the active transcript by `pixels` (negative up), resolving bounds against a fresh
    /// layout since line wrapping depends on window width.
    pub(crate) fn scroll_transcript(&mut self, pixels: i32) {
        let Some(index) = self.active_chat else {
            return;
        };
        if let Some(TranscriptScroll::Held {
            message,
            pixels: depth,
        }) = self.chats[index]
            .chat
            .history_scroll
            .filter(|_| self.chats[index].chat.history_request.is_some())
        {
            self.chats[index].chat.history_scroll = Some(TranscriptScroll::Held {
                message,
                pixels: depth.saturating_add(pixels),
            });
            return;
        }
        let width = self.transcript_width();
        let content_top = self.transcript_top();
        let rows = self.field_rows();
        let chat = &self.chats[index].chat;
        let layout = layout_transcript(
            &self.font,
            chat,
            self.sidebar_width,
            width,
            self.question_transcript_height(),
            content_top,
            self.thinking_step.is_some(),
            chat_background_tasks_block(&self.chats[index]),
            rows,
            self.scale,
        );
        let offset = layout.offset_from_top(chat.scroll);
        let desired = offset.saturating_add(pixels);
        let scrolled = layout.scrolled(chat.scroll, pixels);
        if let Some(window) = chat
            .history_window
            .as_ref()
            .filter(|_| chat.reading_history())
        {
            // Read the adjacent page while the current one still covers the
            // viewport. Keep its source anchor until that overlapping page
            // arrives, including every wheel step received during the read.
            let reserve = layout.band_bottom.saturating_sub(layout.band_top).max(0);
            let request = if pixels < 0 && desired < reserve {
                window.previous()
            } else if pixels > 0 && desired.saturating_add(reserve) >= layout.maximum_scroll() {
                window.next()
            } else {
                None
            };
            if let Some(request) = request {
                // Keep a message which both pages contain at its pixel depth.
                // Neither edge means the end of the complete conversation.
                let carry = if desired < 0 {
                    TranscriptScroll::Held {
                        message: layout.base,
                        pixels: desired,
                    }
                } else {
                    layout.held_at(desired)
                };
                self.request_history_scroll(index, request);
                self.chats[index].chat.history_scroll = Some(carry);
                return;
            }
        } else if let TranscriptScroll::Held {
            message,
            pixels: depth,
        } = scrolled
        {
            let missing_before = desired < 0 && chat.reader_base() > 0;
            let truncated = chat.core.truncated_transcript_ordinals.contains(&message);
            // A complete retained message is already readable. Pin a durable
            // window only when navigation actually needs missing source.
            let retry_failed =
                chat.history_failure.is_some() && chat.history_waiting_view.is_some();
            if (missing_before || truncated || retry_failed)
                && !self.chats[index].shared.liveness.is_settling()
            {
                let target = message.checked_sub(chat.reader_base()).and_then(|rank| {
                    crate::HistoryTarget::in_messages(chat.reader_messages(), rank, truncated)
                });
                let request = if missing_before {
                    crate::HistoryAnchor {
                        message: chat.reader_base() - 1,
                        byte: usize::MAX,
                    }
                } else {
                    crate::HistoryAnchor { message, byte: 0 }
                };
                let carry = missing_before.then_some(TranscriptScroll::Held {
                    message: chat.reader_base(),
                    pixels: desired,
                });
                self.chats[index].chat.scroll = scrolled;
                self.request_history_scroll(index, request);
                self.chats[index].chat.history_target = if missing_before { None } else { target };
                self.chats[index].chat.history_pixels = depth;
                self.chats[index].chat.history_scroll = carry;
                return;
            }
        }
        if scrolled != chat.scroll {
            if scrolled != TranscriptScroll::Newest {
                // Pin the complete current view without replacing it by a
                // smaller page. New agent output can trim the live tail while
                // this reader continues to see the same bounded source.
                if let Err(error) = self.chats[index].chat.hold_current_reader() {
                    self.notice = Some(Notice::navigation_detail(
                        "notice.reading_position_failed",
                        format!("{error:#}"),
                    ));
                    self.frames.invalidate();
                    return;
                }
            }
            if scrolled == TranscriptScroll::Newest {
                self.chats[index].chat.release_history_reader();
            }
            self.chats[index].chat.scroll = scrolled;
            self.invalidate_presentation();
        }
    }

    pub(super) fn jump_transcript(&mut self, end: TranscriptEnd) {
        let Some(index) = self.active_chat else {
            return;
        };
        let scroll = end.scroll();
        if end == TranscriptEnd::Top {
            self.request_history_window(index, crate::HistoryAnchor::default());
            return;
        }
        self.chats[index].chat.release_history_reader();
        let identity = self.chats[index].identity();
        self.transcript_restore_queue
            .retain(|queued| queued != identity);
        if self.chats[index].chat.scroll != scroll {
            self.chats[index].chat.scroll = scroll;
            self.frames.invalidate();
        }
    }

    pub(super) fn find_is_offered(&self) -> bool {
        self.active_chat.is_some()
            && !self.content_panel_open()
            && self.picker.is_none()
            && self.template_dialog.is_none()
            && self.rename.is_none()
            && self.chat_menu.is_none()
            && self.active_picture_menu().is_none()
            && self.active_handover_menu().is_none()
            && self.active_usage_menu().is_none()
            && self.active_account_menu().is_none()
            && !self.changed_files_open()
            && !self.plan_view_open()
            && !self.picture_viewer_open()
            && !self.modal_consent_open()
    }

    /// Opens the find bar (or selects an existing query for replacement), seeding from any
    /// single-line selection and starting from the visible viewport rather than the top.
    pub(super) fn open_find(&mut self) {
        if !self.find_is_offered() {
            return;
        }
        if self.find.is_some() {
            if let Some(find) = self.find.as_mut() {
                find.query.select_all();
            }
            self.restart_caret();
            self.frames.invalidate();
            return;
        }
        let seed = self.selected_transcript_line_text();
        let mut find = TranscriptFind::new();
        if let Some(seed) = &seed {
            if find.query.try_insert_str(seed).is_ok() {
                find.query.select_all();
            }
        }
        self.find = Some(find);
        self.expand_found_activity();
        // The bar took the room the top of the band stood in, so the search
        // begins from the first line the conversation now shows.
        self.find_from_visible_top();
        // At most one mark stands on a conversation at a time: the swept
        // selection is what the search was asked for and is now answered by
        // the matches replacing it.
        if let Some(index) = self.active_chat {
            self.chats[index].chat.selection = None;
        }
        self.refresh_find();
        self.reveal_current_find();
        self.reveal_question_upper_target(ClickTarget::FindField);
        self.restart_caret();
        self.frames.invalidate();
        let _ = diagnostic_line(format!(
            "mutator_find_opened seeded={}\n",
            seed.is_some_and(|seed| !seed.is_empty())
        ));
    }

    /// Put the find bar away and give the keyboard back to the message field.
    /// The marks it left go with it; the conversation stays exactly where the
    /// search took the reader.
    pub(super) fn close_find(&mut self) {
        if self.find.take().is_some() {
            self.restart_caret();
            self.frames.invalidate();
            let _ = diagnostic_line("mutator_find_closed\n".to_owned());
        }
    }

    /// Give up the matches without closing the bar, so the conversation's own
    /// rendered markdown can be released. The next frame searches again.
    pub(super) fn release_find_results(&mut self) {
        if let Some(find) = self.find.as_mut() {
            find.release();
        }
    }

    /// Returns the active transcript's selection if single-line and short; multi-line passages are
    /// excluded since they typically only match themselves.
    pub(super) fn selected_transcript_line_text(&self) -> Option<String> {
        let index = self.active_chat?;
        let width = self.transcript_width();
        let content_top = self.transcript_top();
        let rows = self.field_rows();
        let thinking = self.thinking_step.is_some();
        let chat = &self.chats[index].chat;
        let selection = chat.selection.filter(|selection| !selection.is_empty())?;
        let layout = layout_transcript(
            &self.font,
            chat,
            self.sidebar_width,
            width,
            self.question_transcript_height(),
            content_top,
            thinking,
            chat_background_tasks_block(&self.chats[index]),
            rows,
            self.scale,
        );
        let mut swept = None;
        for (number, line) in layout.text_lines().enumerate() {
            let Some(range) = selection.line_range(number, &line.text) else {
                continue;
            };
            if swept.is_some() || range.is_empty() {
                return None;
            }
            swept = Some(line.text[range].to_owned());
        }
        swept.filter(|text| !text.trim().is_empty() && text.len() <= MAX_TRANSCRIPT_FIND_BYTES)
    }

    pub(super) fn find_from_visible_top(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        let width = self.transcript_width();
        let content_top = self.transcript_top();
        let rows = self.field_rows();
        let thinking = self.thinking_step.is_some();
        let scale = self.scale;
        let chat = &self.chats[index].chat;
        let first = layout_transcript(
            &self.font,
            chat,
            self.sidebar_width,
            width,
            self.question_transcript_height(),
            content_top,
            thinking,
            chat_background_tasks_block(&self.chats[index]),
            rows,
            scale,
        )
        .first_visible_line(chat.scroll);
        if let Some(find) = self.find.as_mut() {
            find.cursor = first.map(|line| TextPosition { line, byte: 0 });
        }
    }

    /// Search the open conversation for the standing query, against the very
    /// lines the window is about to draw.
    pub(super) fn refresh_find(&mut self) {
        if self.find.is_none() {
            return;
        }
        let Some(index) = self.active_chat else {
            self.close_find();
            return;
        };
        // A panel raised over the conversation hides the bar with it. The
        // search is not given up — leaving the panel puts both back — but
        // nothing behind a panel is worth laying out and scanning every frame.
        if self.content_panel_open() {
            return;
        }
        let width = self.transcript_width();
        let content_top = self.transcript_top();
        let rows = self.field_rows();
        let thinking = self.thinking_step.is_some();
        let scale = self.scale;
        let chat = &self.chats[index].chat;
        let layout = layout_transcript(
            &self.font,
            chat,
            self.sidebar_width,
            width,
            self.question_transcript_height(),
            content_top,
            thinking,
            chat_background_tasks_block(&self.chats[index]),
            rows,
            scale,
        );
        if let Some(find) = self.find.as_mut() {
            find.reconcile(&layout);
        }
    }

    /// Take the reader to the match one step on from the one they stand on,
    /// or one step back from it, coming round at either end of the
    /// conversation.
    pub(super) fn step_find(&mut self, forward: bool) {
        self.refresh_find();
        let stepped = self.find.as_ref().and_then(|find| {
            let current = find.current()?;
            let next = stepped_match(find.matches.len(), current, forward)?;
            Some(find.matches.get(next)?.position())
        });
        let Some(stepped) = stepped else {
            return;
        };
        if let Some(find) = self.find.as_mut() {
            find.cursor = Some(stepped);
        }
        self.reveal_current_find();
        self.frames.invalidate();
    }

    /// Bring the match the reader stands on into the band, leaving the
    /// conversation where it is while that match is already being shown.
    pub(super) fn reveal_current_find(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        let Some(line) = self.find.as_ref().and_then(|find| {
            let current = find.current()?;
            Some(find.matches.get(current)?.line)
        }) else {
            return;
        };
        let width = self.transcript_width();
        let content_top = self.transcript_top();
        let rows = self.field_rows();
        let thinking = self.thinking_step.is_some();
        let scale = self.scale;
        let chat = &self.chats[index].chat;
        let layout = layout_transcript(
            &self.font,
            chat,
            self.sidebar_width,
            width,
            self.question_transcript_height(),
            content_top,
            thinking,
            chat_background_tasks_block(&self.chats[index]),
            rows,
            scale,
        );
        let revealed = layout.revealing(chat.scroll, line);
        // Keep pinned history page at its bottom rather than silently switching to the live tail.
        let revealed = if chat.reading_history() && revealed == TranscriptScroll::Newest {
            layout.held_at(layout.maximum_scroll())
        } else {
            revealed
        };
        if revealed != chat.scroll {
            self.chats[index].chat.scroll = revealed;
            self.frames.invalidate();
        }
    }

    /// Answer a query that was just edited: search again and show what the
    /// reader is now standing on, without moving them off a match that is
    /// still under their eyes.
    pub(super) fn find_query_changed(&mut self) {
        self.expand_found_activity();
        self.refresh_find();
        self.reveal_current_find();
        self.restart_caret();
        self.frames.invalidate();
    }

    pub(super) fn expand_found_activity(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        let Some(find) = &self.find else {
            return;
        };
        let found =
            crate::matching_provider_activity_blocks(&self.chats[index].chat, find.query.text());
        if !found.is_empty() {
            let chat = &mut self.chats[index].chat;
            for key in found {
                chat.toggle_provider_activity_block(key);
            }
            chat.selection = None;
        }
    }

    /// Move `band` by `units` of whatever that band counts in, through the very
    /// step the wheel and the keys already move it by.
    pub(super) fn scroll_band(&mut self, band: ScrollBand, units: i64) {
        let units = units.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        match band {
            ScrollBand::SettingsPage => self.scroll_settings_page(units),
            ScrollBand::PreparedChat => {
                if let (Some(bar), Some(identity)) = (
                    self.scrollbar(band),
                    self.active_prepared_chat_consent_identity(),
                ) {
                    self.prepared_chat_body_scroll = Some((
                        identity,
                        (bar.offset as i32)
                            .saturating_add(units)
                            .clamp(0, (bar.total - bar.visible).max(0) as i32),
                    ));
                    self.frames.invalidate();
                }
            }
            ScrollBand::FlakeSignOff => {
                if let Some(bar) = self.scrollbar(band) {
                    if let Some(request) = &self.pending_flake_sign_off {
                        self.flake_sign_off_scroll = Some((
                            request.digest.clone(),
                            (bar.offset as i32)
                                .saturating_add(units)
                                .clamp(0, (bar.total - bar.visible).max(0) as i32),
                        ));
                        self.frames.invalidate();
                    }
                }
            }
            ScrollBand::WindowQuestion => {
                if let Some(bar) = self.scrollbar(band) {
                    if let Some(card) = self.window_question.as_mut() {
                        *card.scroll_mut() = (bar.offset as i32)
                            .saturating_add(units)
                            .clamp(0, (bar.total - bar.visible).max(0) as i32);
                        self.frames.invalidate();
                    }
                }
            }
            ScrollBand::ChatList => self.scroll_sidebar(units),
            ScrollBand::ChatSettings => self.scroll_chat_settings(units),
            ScrollBand::NewAppDescription => self.scroll_new_app_description(units),
            ScrollBand::TemplateMessage => self.scroll_template_message(units),
            ScrollBand::ManagerEvent => self.scroll_manager_detail(units),
            ScrollBand::DependencyApproval => {
                self.scroll_dependency_card(units);
            }
            ScrollBand::Wishlist => self.scroll_wishlist(units),
            ScrollBand::TestJobs => self.scroll_test_jobs(units),
            ScrollBand::QuestionUpper => self.scroll_question_upper(units),
            ScrollBand::ContentSurface => self.scroll_content_surface(units),
            ScrollBand::SettingsGeneral => self.scroll_general_settings(units),
            ScrollBand::SettingsStorage => {
                if let Some(bar) = self.scrollbar(band) {
                    self.settings.storage_scroll = (bar.offset + i64::from(units))
                        .clamp(0, (bar.total - bar.visible).max(0))
                        as usize;
                    self.frames.invalidate();
                }
            }
            ScrollBand::SettingsServers => self.scroll_servers_by(i64::from(units)),
            ScrollBand::FlakeHunt => self.scroll_flake_hunt(units),
            ScrollBand::ReleaseGate => self.scroll_release_gate(units),
            ScrollBand::ChatSearch => self.scroll_chat_search(units),
            ScrollBand::ChangedFiles => self.scroll_changed_files(units),
            ScrollBand::PlanView => self.scroll_plan_view(units),
            ScrollBand::QuarantineDetails => self.scroll_quarantine_details(units),
            ScrollBand::FlakeGate => {
                // The wheel may carry the panel past the place its last row
                // reaches the foot; the bar moves it from where it shows it.
                if let Some(bar) = self.scrollbar(band) {
                    if let Some(panel) = self.flake_gate_panel.as_mut() {
                        let scroll = bar
                            .held()
                            .saturating_add(i64::from(units))
                            .clamp(0, bar.travel());
                        panel.scroll = usize::try_from(scroll).unwrap_or(0);
                        self.frames.invalidate();
                    }
                }
            }
            ScrollBand::QuestionSheet => self.scroll_question_sheet(units),
            ScrollBand::MessageField => self.scroll_message_field_rows(i64::from(units)),
            ScrollBand::Transcript => self.scroll_transcript(units),
        }
    }

    pub(super) fn scroll_band_key(&mut self, band: ScrollBand, key: Keysym) -> bool {
        if band == ScrollBand::Transcript {
            let end = match key {
                Keysym::Home => Some(TranscriptEnd::Top),
                Keysym::End => Some(TranscriptEnd::Bottom),
                _ => None,
            };
            if let Some(end) = end {
                self.jump_transcript(end);
                return true;
            }
        }
        let Some(bar) = self.scrollbar(band) else {
            return false;
        };
        let units = match key {
            Keysym::Up => {
                if band == ScrollBand::SettingsStorage {
                    -1
                } else {
                    -seeddesk_ui::appearance::metric(24)
                }
            }
            Keysym::Down => {
                if band == ScrollBand::SettingsStorage {
                    1
                } else {
                    seeddesk_ui::appearance::metric(24)
                }
            }
            Keysym::Page_Up => -(bar.visible as i32),
            Keysym::Page_Down => bar.visible as i32,
            Keysym::Home => -(bar.offset as i32),
            Keysym::End => (bar.total - bar.visible - bar.offset).max(0) as i32,
            _ => return false,
        };
        self.scroll_band(band, i64::from(units));
        true
    }

    /// The scrollbar `band` is drawing, while the window is showing that band
    /// at all. The geometry is resolved against exactly what is on screen, so
    /// a press lands on the thumb the reader is looking at.
    pub(super) fn scrollbar(&self, band: ScrollBand) -> Option<Scrollbar> {
        self.scrollbar_in(band, None)
    }

    /// [`Self::scrollbar`] against geometry the caller already measured;
    /// `None` measures it here, and then only for a band placed by it.
    fn scrollbar_in(
        &self,
        band: ScrollBand,
        measured: Option<&ConversationGeometry>,
    ) -> Option<Scrollbar> {
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        if self.active_chat_settings_menu().is_some() && band != ScrollBand::ChatSettings {
            return None;
        }
        if self.pending_flake_sign_off.is_some() && band != ScrollBand::FlakeSignOff {
            return None;
        }
        if self.window_question.is_some() && band != ScrollBand::WindowQuestion {
            return None;
        }
        if self.active_pending_prepared_chat().is_some()
            && !matches!(band, ScrollBand::PreparedChat | ScrollBand::ChatList)
        {
            return None;
        }
        match band {
            ScrollBand::ContentSurface => self.content_viewport().map(|layout| layout.scrollbar),
            ScrollBand::QuestionUpper => measured
                .map_or_else(|| self.question_viewport(), |measured| measured.viewport)
                .filter(|layout| layout.extra > 0)
                .map(|layout| layout.scrollbar),
            ScrollBand::SettingsGeneral | ScrollBand::SettingsStorage => {
                if !self.settings_open
                    || self.picker.is_some()
                    || self.template_dialog.is_some()
                    || self.picture_viewer_open()
                    || self.changed_files_open()
                {
                    return None;
                }
                match (band, self.settings.page) {
                    (ScrollBand::SettingsGeneral, SettingsPage::General) => {
                        Some(self.settings_layout_now().scrollbar)
                    }
                    (ScrollBand::SettingsStorage, SettingsPage::Storage) => Some(
                        worktree_storage_layout(
                            self.sidebar_width,
                            width,
                            self.content_page_height() as i32,
                            self.settings_page_top(),
                        )
                        .scrollbar(
                            self.settings.worktree_storage.len(),
                            self.settings.storage_scroll,
                        ),
                    ),
                    _ => None,
                }
            }
            ScrollBand::SettingsPage => {
                if self.content_viewport().is_some()
                    || !self.settings_open
                    || self.picker.is_some()
                    || self.template_dialog.is_some()
                    || self.picture_viewer_open()
                    || self.changed_files_open()
                {
                    return None;
                }
                self.settings_page_layout_now().scrollbar
            }
            ScrollBand::PreparedChat => Some(
                crate::prepared_chat_consent_body(
                    &self.font,
                    self.sidebar_width,
                    self.width,
                    self.height,
                    self.active_pending_prepared_chat()?,
                    self.active_prepared_chat_consent_is_presented(),
                    self.prepared_chat_body_scroll(),
                )
                .scrollbar,
            ),
            ScrollBand::FlakeSignOff => Some(
                crate::flake_sign_off_body(
                    &self.font,
                    self.width,
                    self.height,
                    self.pending_flake_sign_off.as_ref()?,
                    self.flake_sign_off_scroll(),
                )
                .scrollbar,
            ),
            ScrollBand::WindowQuestion => Some(
                archive_confirmation_layout(
                    &self.font,
                    self.window_question.as_ref()?,
                    self.width,
                    self.height,
                )
                .scrollbar,
            ),
            ScrollBand::ChatSettings => self.active_chat_settings_menu().map(|menu| {
                crate::chat_settings_menu_layout(&menu, self.width, self.height).scrollbar
            }),
            ScrollBand::ChatList => Some(chat_list_scrollbar(
                self.sidebar_width,
                usage_adjusted_height(self.height, self.usage.len(), self.settings.maintainer_mode)
                    as i32,
                self.sidebar_rows().len(),
                self.sidebar_first_visible,
                self.settings.maintainer_mode,
            )),
            ScrollBand::NewAppDescription => {
                let form = self.new_app.as_ref()?;
                let area = self.picker_layout().form?.description;
                let geometry = form.description_layout(
                    &self.font,
                    new_app_field_text_width(area, NewAppField::Description),
                );
                let lines = &geometry.lines;
                Some(new_app_description_scrollbar(
                    area,
                    lines.len(),
                    form.description_scroll,
                ))
            }
            ScrollBand::TemplateMessage => self.template_message_scrollbar(),
            // Picker and changed-file card block scrolling on the shaded content band, keeping
            // their scrollbars unreachable while the sidebar stays live.
            ScrollBand::ManagerEvent
            | ScrollBand::DependencyApproval
            | ScrollBand::Wishlist
            | ScrollBand::TestJobs
            | ScrollBand::SettingsServers
            | ScrollBand::FlakeHunt
            | ScrollBand::ReleaseGate
            | ScrollBand::ChatSearch
            | ScrollBand::PlanView
            | ScrollBand::FlakeGate
            | ScrollBand::QuestionSheet
            | ScrollBand::MessageField
            | ScrollBand::Transcript
                if self.picker.is_some()
                    || self.template_dialog.is_some()
                    || self.changed_files_open()
                    || self.picture_viewer_open() =>
            {
                None
            }
            ScrollBand::ChangedFiles => {
                let panel = self.active_changed_files()?;
                Some(
                    self.changed_files_card_layout()
                        .scrollbar(panel.files.len(), panel.scroll),
                )
            }
            ScrollBand::ManagerEvent => {
                let detail = self.manager_detail.as_ref().filter(|_| self.manager_open)?;
                Some(
                    self.manager_detail_layout()?
                        .scrollbar(&self.font, detail, detail.scroll),
                )
            }
            ScrollBand::DependencyApproval => Some(self.dependency_card()?.scrollbar()),
            // While the entry menu is open, any press—including on this scrollbar—only dismisses
            // the menu, keeping the bar unreachable until it closes.
            ScrollBand::Wishlist => {
                if self.wishlist.as_ref()?.menu.is_some() {
                    return None;
                }
                Some(self.wishlist_layout()?.scrollbar)
            }
            ScrollBand::TestJobs => Some(self.test_jobs_layout()?.scrollbar),
            ScrollBand::SettingsServers => (self.settings_open
                && self.settings.page == SettingsPage::Servers)
                .then(|| self.servers_layout_now().scrollbar),
            ScrollBand::FlakeHunt => {
                let layout = self.flake_hunt_layout()?;
                if layout.inactive.iter().any(|area| {
                    area.x == layout.scrollbar.x
                        && area.y == layout.scrollbar.track_top
                        && area.width == crate::scrollbar_width()
                        && area.height == layout.scrollbar.track_height
                }) {
                    return None;
                }
                Some(layout.scrollbar)
            }
            ScrollBand::ReleaseGate => Some(self.release_gate_layout()?.scrollbar),
            ScrollBand::ChatSearch => Some(self.chat_search_layout()?.scrollbar),
            ScrollBand::PlanView => {
                let panel = self.active_plan_view()?;
                Some(self.plan_view_model()?.layout.scrollbar(panel.scroll))
            }
            ScrollBand::QuarantineDetails => self.quarantine_card()?.scrollbar,
            ScrollBand::FlakeGate => {
                let (panel, gate) = self.active_flake_gate()?;
                Some(
                    flake_gate_layout(self.sidebar_width, self.width, self.height)
                        .scrollbar(flake_gate_rows(gate).len(), panel.scroll),
                )
            }
            // The card is measured where it stands before the content
            // column's own scrolling moves it, and a press is not.
            ScrollBand::QuestionSheet => {
                if !self.questions_visible() {
                    return None;
                }
                self.active_question_panel()?;
                let taken;
                let measured = match measured {
                    Some(measured) => measured,
                    None => {
                        taken = self.conversation_geometry();
                        &taken
                    }
                };
                let sheet = self
                    .question_sheet_in(measured)
                    .filter(|sheet| sheet.scrolls())?;
                let mut bar = sheet.scrollbar();
                bar.track_top = self
                    .question_screen_area_in(
                        Area {
                            x: bar.x,
                            y: bar.track_top,
                            width: crate::scrollbar_width(),
                            height: bar.track_height,
                        },
                        measured.viewport,
                    )
                    .y;
                Some(bar)
            }
            ScrollBand::MessageField => {
                if self.active_chat.is_none() || self.content_panel_open() {
                    return None;
                }
                match measured {
                    Some(measured) => self.message_field_scrollbar(measured),
                    None => self.message_field_scrollbar(&self.conversation_geometry()),
                }
            }
            ScrollBand::Transcript => {
                if self.content_panel_open() || self.active_entry().is_none() {
                    return None;
                }
                let taken;
                let measured = match measured {
                    Some(measured) => measured,
                    None => {
                        taken = self.conversation_geometry();
                        &taken
                    }
                };
                let conversation = self.open_conversation(measured)?;
                self.conversation_scrollbar(&conversation, measured)
            }
        }
    }

    /// The open conversation's own scrollbar, or `None` while the window is
    /// too short for any of it to be on screen.
    fn conversation_scrollbar(
        &self,
        conversation: &OpenConversation<'_>,
        measured: &ConversationGeometry,
    ) -> Option<Scrollbar> {
        let mut bar = conversation.layout.scrollbar_for_chat(
            self.sidebar_width,
            conversation.width,
            &conversation.entry.chat,
        );
        if let Some(layout) = measured.viewport.filter(|layout| layout.plain) {
            bar.track_top += layout.origin;
            if bar.track_top >= layout.viewport.y + layout.viewport.height
                || bar.track_top + bar.track_height <= layout.viewport.y
            {
                return None;
            }
        }
        Some(bar)
    }

    /// Visible scrollbars in hit-test order (at most sidebar plus one non-overlapping band). Pass
    /// precomputed `transcript`/`measured` to avoid repeating the expensive full-conversation
    /// layout; `None` resolves lazily only past cheaper bands.
    fn scrollbars_against<'a>(
        &'a self,
        transcript: Option<Scrollbar>,
        measured: Option<&'a ConversationGeometry>,
    ) -> impl Iterator<Item = (ScrollBand, Scrollbar)> + 'a {
        ScrollBand::ALL.into_iter().filter_map(move |band| {
            let bar = match (band, transcript) {
                (ScrollBand::Transcript, Some(bar)) => Some(bar),
                _ => self.scrollbar_in(band, measured),
            };
            Some((band, bar?))
        })
    }

    pub(super) fn scrollbar_at(
        &self,
        position: (f64, f64),
    ) -> Option<(ScrollBand, ScrollbarPress)> {
        self.scrollbar_at_against(position, None, None)
    }

    fn scrollbar_at_against(
        &self,
        position: (f64, f64),
        transcript: Option<Scrollbar>,
        measured: Option<&ConversationGeometry>,
    ) -> Option<(ScrollBand, ScrollbarPress)> {
        self.scrollbars_against(transcript, measured)
            .find_map(|(band, bar)| {
                if band == ScrollBand::Transcript
                    && measured
                        .map_or_else(|| self.question_viewport(), |measured| measured.viewport)
                        .is_some_and(|layout| {
                            layout.plain && !layout.viewport.contains(position.0, position.1)
                        })
                {
                    return None;
                }
                Some((band, bar.press(position)?))
            })
    }

    /// What a primary press on a scrollbar does: take hold of the thumb, so
    /// that the rest of the press carries it and the band with it, or — past
    /// either end of the thumb — move the band one bandful toward the press.
    pub(super) fn press_scrollbar(&mut self, band: ScrollBand, position: (f64, f64)) {
        let Some(press) = self.scrollbar(band).and_then(|bar| bar.press(position)) else {
            return;
        };
        match press {
            ScrollbarPress::Thumb { grip } => {
                self.pointer_drag = Some(DragTarget::Scrollbar(ScrollbarDrag { band, grip }));
            }
            ScrollbarPress::Track(direction) => {
                let Some(bar) = self.scrollbar(band) else {
                    return;
                };
                self.scroll_band(band, bar.visible.saturating_mul(i64::from(direction)));
            }
        }
    }

    /// Drags a held thumb using its initial grip offset, recomputing track position afresh each
    /// time instead of accumulating deltas so a band growing under a streaming answer does not
    /// drift.
    pub(super) fn drag_scrollbar(&mut self, drag: ScrollbarDrag, position: (f64, f64)) {
        let Some(bar) = self.scrollbar(drag.band) else {
            return;
        };
        let along = position.1 - f64::from(bar.track_top);
        let target = bar.offset_at(along - drag.grip);
        if drag.band == ScrollBand::Transcript {
            if target >= bar.travel() {
                self.jump_transcript(TranscriptEnd::Bottom);
                return;
            }
            if let Some(index) = self.active_chat {
                let chat = &self.chats[index].chat;
                let anchor = chat
                    .transcript_layout_cache
                    .borrow()
                    .retained()
                    .and_then(|layout| layout.history_position_at(chat, target));
                if let Some((anchor, pixels)) = anchor {
                    self.request_history_window(index, anchor);
                    let chat = &mut self.chats[index].chat;
                    if chat.history_request.is_some() {
                        chat.history_pixels = pixels;
                    } else if let TranscriptScroll::Held { pixels: depth, .. } = &mut chat.scroll {
                        *depth = depth.saturating_add(pixels);
                    }
                    self.frames.invalidate();
                    return;
                }
            }
        }
        self.scroll_band(drag.band, target.saturating_sub(bar.held()));
    }

    /// Starts widget pick from a desktop-intercepted press on Point at…, leaving focus and any open
    /// menus standing so open menus themselves can be pointed at.
    pub(crate) fn press_point_trigger(&mut self) {
        let _ = diagnostic_line("mutator_point_trigger_pressed\n".to_owned());
        self.start_widget_pick();
    }

    /// Updates the desktop press trigger to match the drawn Point at… control, withdrawing it
    /// whenever any overlay (such as a trusted card) covers part of it so clicks keep their normal
    /// meaning.
    pub(crate) fn declare_point_trigger(&mut self) {
        let Some(trigger) = self.point_trigger.as_ref() else {
            return;
        };
        let area = self.point_trigger_area();
        if self.declared_point_trigger == area {
            return;
        }
        match area {
            Some(area) => trigger.set_region(area.x, area.y, area.width, area.height),
            None => trigger.set_region(0, 0, 0, 0),
        }
        self.declared_point_trigger = area;
    }

    /// Whether this frame displays a modal decision/approval card or protected warning/confirmation
    /// overlay (excluding the VM screen window).
    pub(crate) fn shows_host_card(&self) -> bool {
        self.vm_screen_window.is_none()
            && (self.selected_approval_card().is_some()
                || self.window_question.is_some()
                || self.restart_confirmation
                || self.candidate_advisory_open
                || (!self.question_panels.is_empty() && self.active_question_panel().is_some())
                || self.shows_quarantine_card()
                || self.shows_manager_decision_card()
                || self.window_control_panel_is_open())
    }

    /// Enter TrustedSurface before layout measurements so themes/fonts cannot shift hit targets.
    pub(super) fn card_appearance(&self) -> Option<seeddesk_ui::appearance::TrustedSurface> {
        use seeddesk_ui::appearance::TrustedSurface;
        (!TrustedSurface::active() && self.shows_host_card()).then(TrustedSurface::enter)
    }

    /// A gesture must start and finish on a frame that actually showed the
    /// card. Individual requests also check their own presentation identity.
    pub(super) fn card_presented(&self) -> bool {
        self.declared_host_card
            && self.presented_host_card
            && self.shows_host_card()
            && self.submitted_review.as_deref() == self.current_review().as_ref()
    }

    /// A press applies only to the exact review the window presented.
    pub(super) fn current_review(
        &self,
    ) -> Option<crate::quarantine::ApproveExternalAssetRepoCommitRequest> {
        if !self.shows_quarantine_card() {
            return None;
        }
        super::quarantine::approval_request(self.active_entry()?)
    }

    /// True when the Merge Manager shows a decision card (dependency approval or unexpected
    /// repair); excludes the stop-validation offer since it decides nothing.
    pub(crate) fn shows_manager_decision_card(&self) -> bool {
        self.manager_open
            && self.manager_detail.is_none()
            && self.manager_card_stands()
            && matches!(
                self.shown_manager_banner(),
                Some(ManagerBanner::RepairDecision | ManagerBanner::DependencyApproval { .. })
            )
    }

    /// Tell the desktop whether this frame shows a modal card, when that changed.
    ///
    /// Persistent header controls (VM / candidate buttons) keep their own
    /// Original layout and offer-bound press guards without marking the whole
    /// window as a host card.
    pub(crate) fn declare_host_card(&mut self) {
        let shown = self.shows_host_card();
        let header = self.header_decisions();
        let header_changed = self.submitted_header != header;
        if header_changed {
            self.cancel_header_hold();
            if matches!(
                self.buttons.armed(),
                Some(PressKey::Target(
                    ClickTarget::Candidate(_) | ClickTarget::VmControl
                ))
            ) {
                self.buttons.cancel();
            }
            self.submitted_header = header;
            self.header_presented = false;
        }
        let review = self.current_review();
        if self.submitted_review.as_deref() != review.as_ref() {
            if matches!(
                self.buttons.armed(),
                Some(PressKey::Target(ClickTarget::QuarantineApprove))
            ) {
                self.buttons.cancel();
            }
            self.submitted_review = review.map(Box::new);
            self.presented_host_card = false;
        }
        if self.declared_host_card != shown {
            if let Some(card) = &self.host_card {
                card.set_shown(u32::from(shown));
            }
            self.presented_host_card = false;
            self.declared_host_card = shown;
        }
    }

    /// The Point at… control's rectangle, when every corner of it and its
    /// centre resolve to that control under the window's own hit test.
    pub(crate) fn point_trigger_area(&self) -> Option<Area> {
        // Five hit tests, every frame, all of them over one plan card.
        let _card = self.hold_plan_card();
        let area = self.header_point_area_now();
        if area.width <= 0 || area.height <= 0 {
            return None;
        }
        let (left, top) = (f64::from(area.x), f64::from(area.y));
        let right = f64::from(area.x + area.width) - 0.5;
        let bottom = f64::from(area.y + area.height) - 0.5;
        let centre = (
            f64::from(area.x) + f64::from(area.width) / 2.0,
            f64::from(area.y) + f64::from(area.height) / 2.0,
        );
        [
            (left, top),
            (right, top),
            (left, bottom),
            (right, bottom),
            centre,
        ]
        .into_iter()
        .all(|point| {
            matches!(
                self.resolve_click_target(point),
                Some(ClickTarget::PointAtWidget)
            )
        })
        .then_some(area)
    }

    pub(crate) fn header_point_area_now(&self) -> Area {
        let controlled = !self.content_panel_open();
        let action = controlled && self.active_candidate_control_is_visible();
        let stop = self.header_stop_is_offered();
        self.question_screen_area(header_point_area(
            self.sidebar_width,
            self.width,
            action,
            stop,
        ))
    }

    pub(super) fn start_widget_pick(&mut self) {
        if self.widget_pick.is_some() {
            return;
        }
        if self.active_chat.is_none() {
            self.notice = Some(Notice::navigation_text(
                "notice.open_a_chat_before_pointing_at_a_widget_9e8f69",
            ));
            self.frames.invalidate();
            return;
        }
        self.widget_pick = Some(self.widget_inspector_manager.pick(&self.queue_handle, ()));
        let _ = diagnostic_line("mutator_widget_pick_started\n".to_owned());
        self.frames.invalidate();
    }

    /// Attaches the widget hierarchy at the caret via the pasted-picture mark path so Backspace,
    /// selection, undo, and redo remain ordinary character edits until resolved.
    pub(crate) fn attach_widget_selection(&mut self, selection: WidgetSelection) {
        let Some(index) = self.active_chat else {
            self.notice = Some(Notice::navigation_text(
                "notice.the_pointed_widget_had_no_open_chat_to_attach_to_5a8435",
            ));
            self.frames.invalidate();
            return;
        };
        // A widget pointed at while a question card stands open over the
        // field is written into the answer the field is writing.
        let answer_mark = self.next_answer_mark();
        let mark = match answer_mark {
            Some(mark) => mark,
            None => next_picture_mark(&self.chats[index].chat.pictures),
        };
        let Some(mark) = mark else {
            self.report_chat_failure(
                index,
                "This draft already carries too many rich items.".to_owned(),
            );
            self.frames.invalidate();
            return;
        };
        let _ = diagnostic_line(format!(
            "mutator_widget_pointer_attached application={} selected={} nodes={}\n",
            selection.inspection.application_id,
            selection.selected,
            selection.inspection.nodes.len()
        ));
        let (width, height) = widget_badge_size(&self.font, &selection);
        let item = DraftPicture {
            mark,
            widget: Some(selection),
            chat: None,
            wishlist: None,
            path: PathBuf::new(),
            video: false,
            width,
            height,
            image: Thumbnail::new(1, 1, vec![0, 0, 0]),
        };
        if answer_mark.is_some() {
            self.attach_to_answer(item);
            return;
        }
        let Some(before) = self.begin_projection_mutation(index, "Widget pointer attachment")
        else {
            return;
        };
        let chat = &mut self.chats[index].chat;
        let named = match try_attachment_message_text(&chat.input, &mark.to_string()) {
            Ok(named) => named,
            Err(error) => {
                self.abort_projection_mutation(index, before, "Widget pointer attachment", error);
                return;
            }
        };
        if let Err(error) = chat.pictures.try_reserve(1) {
            self.abort_projection_mutation(
                index,
                before,
                "Widget pointer attachment",
                error.into(),
            );
            return;
        }
        match chat.input_history.try_paste(&mut chat.input, &named) {
            Ok(true) => {}
            Ok(false) => {
                self.abort_projection_mutation(
                    index,
                    before,
                    "Widget pointer attachment",
                    anyhow::anyhow!("draft has no room for the widget mark"),
                );
                return;
            }
            Err(error) => {
                self.abort_projection_mutation(index, before, "Widget pointer attachment", error);
                return;
            }
        }
        chat.pictures.push(item);
        if !self.finish_projection_mutation(index, before, "Widget pointer attachment") {
            return;
        }
        self.restart_caret();
    }

    pub(super) fn backup_opening_error_pieces(&self) -> Vec<(Area, String)> {
        if !self.settings_open
            || self.settings.page != SettingsPage::Backup
            || self.vm_screen_window.is_some()
            || self.template_dialog.is_some()
            || self.active_pending_diagnostic().is_some()
            || self.active_pending_soak().is_some()
            || self.window_question.is_some()
        {
            return Vec::new();
        }
        let top = self.settings_page_top() - self.settings.recovery.scroll;
        let floor = self
            .settings_page_top()
            .max(self.settings_page_layout_now().viewport.y)
            .max(
                self.content_viewport()
                    .map_or(0, |layout| layout.viewport.y),
            );
        let bottom = (self.height as i32).min(self.content_page_height() as i32);
        crate::backup_opening_error_layout(
            &self.font,
            self.sidebar_width,
            self.width as i32,
            top,
            &self.settings.recovery,
            &self.settings.backup,
        )
        .map_or_else(Vec::new, |layout| layout.pieces(&self.font))
        .into_iter()
        .filter_map(|(area, label)| {
            let top = area.y.max(floor);
            let end = (area.y + area.height).min(bottom);
            (end > top).then_some((
                Area {
                    y: top,
                    height: end - top,
                    ..area
                },
                label,
            ))
        })
        .collect()
    }

    /// Describes the Mutator widget hierarchy at a surface-local point using shared layout helpers;
    /// rustc evaluates source macros at compile time, so reported lines belong to `build_id`.
    pub(crate) fn widget_inspection_payload(
        &self,
        position: (f64, f64),
    ) -> WidgetInspectionPayload {
        self.widget_inspection(position).0
    }

    /// [`Self::widget_inspection_payload`] with what its hit test found at
    /// `position`, for a reading that would otherwise hit-test the same
    /// point a second time.
    pub(super) fn widget_inspection(
        &self,
        position: (f64, f64),
    ) -> (WidgetInspectionPayload, Option<ClickTarget>) {
        let _appearance = self.card_appearance();
        // The section, the conversation's levels and the hit test all read
        // where the conversation stands: it is measured once for the three.
        let _card = self.hold_plan_card();
        let measured = self.conversation_geometry();
        let header_bottom = measured.header.bottom;
        let width = i32::try_from(self.width).unwrap_or(i32::MAX).max(1);
        let height = i32::try_from(self.height).unwrap_or(i32::MAX).max(1);
        let root = Area {
            x: 0,
            y: 0,
            width,
            height,
        };
        let mut nodes = vec![mutator_widget_node(
            if self.vm_screen_window.is_some() {
                "VM viewer window"
            } else {
                "Mutator window"
            },
            "window",
            true,
            root,
            vec![
                widget_source!(Definition),
                widget_source!(Draw),
                widget_source!(HitTest),
            ],
        )];
        let (section_label, section_role, section) = if self.vm_screen_window.is_some() {
            if position.1 < f64::from(vm_screen_header_height()) {
                (
                    "VM viewer title bar",
                    "header",
                    Area {
                        x: 0,
                        y: 0,
                        width,
                        height: vm_screen_header_height().min(height).max(1),
                    },
                )
            } else {
                (
                    "Read-only VM viewer",
                    "content",
                    Area {
                        x: 0,
                        y: vm_screen_header_height().min(height - 1),
                        width,
                        height: height.saturating_sub(vm_screen_header_height()).max(1),
                    },
                )
            }
        } else if position.0 < f64::from(self.sidebar_width) {
            (
                "Chat sidebar",
                "sidebar",
                Area {
                    x: 0,
                    y: 0,
                    width: self.sidebar_width.min(width),
                    height,
                },
            )
        } else if self.content_viewport().is_some() {
            (
                "Content",
                "content",
                Area {
                    x: self.sidebar_width,
                    y: 0,
                    width: (width - self.sidebar_width).max(1),
                    height,
                },
            )
        } else if let Some(layout) = measured
            .viewport
            .filter(|layout| layout.extra > 0 && position.0 >= f64::from(self.sidebar_width))
        {
            let area = Area {
                x: self.sidebar_width,
                y: layout.viewport.y,
                width: (width - self.sidebar_width).max(1),
                height: (height - layout.viewport.y).max(1),
            };
            ("Content", "content", area)
        } else if position.1 < f64::from(header_bottom) {
            (
                "Header",
                "header",
                Area {
                    x: self.sidebar_width.min(width - 1),
                    y: 0,
                    width: width.saturating_sub(self.sidebar_width).max(1),
                    height: header_bottom.min(height).max(1),
                },
            )
        } else {
            (
                "Content",
                "content",
                Area {
                    x: self.sidebar_width.min(width - 1),
                    y: header_bottom.min(height - 1),
                    width: width.saturating_sub(self.sidebar_width).max(1),
                    height: height.saturating_sub(header_bottom).max(1),
                },
            )
        };
        nodes.push(mutator_widget_node(
            section_label,
            section_role,
            false,
            section,
            vec![widget_source!(Draw), widget_source!(HitTest)],
        ));
        // Usage panel is non-interactive so click routing omits it; expose its levels here so
        // inspection doesn't bottom out at the sidebar, except when shaded by archive confirmation
        // or pending diagnostic/soak modals.
        if self.vm_screen_window.is_none()
            && self.window_question.is_none()
            && self.active_pending_diagnostic().is_none()
            && self.active_pending_soak().is_none()
        {
            nodes.extend(usage_widget_nodes_for_rows(
                self.sidebar_width,
                self.height,
                position,
                &self.usage,
                self.settings.maintainer_mode,
            ));
        }
        // Non-interactive readings (transcript messages/speaker/time and Settings page items) need
        // explicit inspection levels so Point at… does not stop at their enclosing band.
        if self.settings_open
            && position.1 >= f64::from(self.settings_page_top())
            && position.1 < f64::from(height)
        {
            for (area, piece) in self.backup_opening_error_pieces() {
                if area.contains(position.0, position.1) {
                    nodes.push(mutator_widget_node(
                        piece,
                        "text",
                        false,
                        area,
                        vec![
                            widget_source!(Definition),
                            widget_source!(Draw),
                            widget_source!(HitTest),
                        ],
                    ));
                }
            }
        }
        if let Some(layout) = self.release_gate_page_at(position) {
            for (text, area) in layout
                .texts
                .iter()
                .map(|text| (&text.text, text.area))
                .chain(layout.strips.iter().map(|(area, text)| (text, *area)))
                .filter(|(_, area)| area.contains(position.0, position.1))
            {
                nodes.push(mutator_widget_node(
                    text,
                    "text",
                    false,
                    area,
                    vec![
                        widget_source!(Definition),
                        widget_source!(Draw),
                        widget_source!(HitTest),
                    ],
                ));
            }
        }
        // The Merge Manager page's status line is its reading of the manager:
        // what it is doing, how many merges are left, whether the canonical
        // checkout is clean. A film zooms to it, and a reader reads it.
        if self.manager_open
            && self.vm_screen_window.is_none()
            && self.picker.is_none()
            && !self.card_stands()
        {
            let chat_title = |identity: &str| self.chat_title(identity);
            let detail = self
                .merge_manager_model
                .named_detail(&self.merge_manager_model.proposal_names(&chat_title));
            let detail = detail.as_str();
            let area = crate::manager_header_detail_area(
                self.sidebar_width,
                self.width,
                &self.font,
                detail,
            );
            if !detail.is_empty() && area.contains(position.0, position.1) {
                nodes.push(mutator_widget_node(
                    detail,
                    "text",
                    false,
                    area,
                    vec![
                        widget_source!(Definition),
                        widget_source!(Draw),
                        widget_source!(HitTest),
                    ],
                ));
            }
        }
        // The Test Jobs page's rows are its readings of the pool: a running
        // job, an owner's work, a waiting job, a machine. A film zooms to
        // one, and a reader reads it.
        if self.test_jobs.is_some()
            && self.vm_screen_window.is_none()
            && self.picker.is_none()
            && !self.card_stands()
        {
            if let Some(layout) = self.test_jobs_layout() {
                for (area, role, name) in crate::test_jobs_readings(&layout) {
                    if area.contains(position.0, position.1) {
                        nodes.push(mutator_widget_node(
                            name,
                            role,
                            false,
                            area,
                            vec![
                                widget_source!(Definition),
                                widget_source!(Draw),
                                widget_source!(HitTest),
                            ],
                        ));
                    }
                }
            }
        }
        let transcript_detail = self.transcript_widget_nodes_in(position, &measured);
        let transcript_named = !transcript_detail.is_empty();
        nodes.extend(transcript_detail);
        // A template card replaces the conversation as the content being
        // inspected. Name its own surface even where the pointer is on the
        // heading or explanatory copy rather than on one of its controls.
        if let Some(dialog) = self.template_dialog.as_ref() {
            let (label, card) = match dialog {
                TemplateDialog::Choosing { first_visible, .. } => (
                    "Choose a template",
                    crate::template_chooser_layout(
                        self.sidebar_width,
                        self.width,
                        self.height,
                        *first_visible,
                        self.templates.len(),
                    )
                    .card,
                ),
                TemplateDialog::Naming { .. } => (
                    crate::ui::view::panels_localization::text("p0663"),
                    crate::template_name_layout(self.sidebar_width, self.width, self.height).card,
                ),
            };
            if card.contains(position.0, position.1) {
                nodes.push(mutator_widget_node(
                    label,
                    "dialog",
                    false,
                    card,
                    vec![widget_source!(Draw), widget_source!(HitTest)],
                ));
            }
        }
        // Expose the changed-files card surface so inspecting its heading, subtitle, or padding
        // doesn't bottom out at the conversation beneath it.
        if let Some(panel) = self.active_changed_files() {
            let layout = self.changed_files_card_layout();
            if layout.card.contains(position.0, position.1) {
                nodes.push(mutator_widget_node(
                    if panel.loading {
                        "Changed files, still being read"
                    } else {
                        "Changed files"
                    },
                    "dialog",
                    false,
                    layout.card,
                    vec![widget_source!(Draw), widget_source!(HitTest)],
                ));
            }
        }
        if self.active_picture_viewer().is_some() {
            let layout = picture_viewer_layout(self.sidebar_width, self.width, self.height);
            if layout.card.contains(position.0, position.1) {
                nodes.push(mutator_widget_node(
                    "Full picture",
                    "dialog",
                    false,
                    layout.card,
                    vec![widget_source!(Draw), widget_source!(HitTest)],
                ));
            }
        }
        // A Quarantine chat's card stands above its conversation: the fact
        // sheet and its warning bands are named like any reading, and its
        // presses stand on the card. A card standing over the window hides it.
        if self.vm_screen_window.is_none()
            && self.picker.is_none()
            && self.template_dialog.is_none()
            && !self.card_stands()
        {
            if let Some(card) = self.quarantine_card() {
                nodes.extend(crate::quarantine_card_widget_nodes(&card, position));
            }
        }
        let found = {
            let _operation = self.operation_span(Operation::HitTest);
            self.resolve_click_target_in(position, &measured)
        };
        if let Some(target) = found {
            // Skip pushing `ClickTarget::Transcript` when `transcript_widget_nodes` already named
            // the band, message, speaker, or time, avoiding a duplicate leaf while still letting
            // links, code, and pictures layer on top.
            if matches!(target, ClickTarget::Transcript) && transcript_named {
                return (
                    WidgetInspectionPayload {
                        build_id: build_id().to_owned(),
                        nodes,
                    },
                    Some(target),
                );
            }
            let (label, role, area) = self.widget_target_geometry(target, position, width, height);
            // Compositor rejects the entire hierarchy if any node's box misses the pointer;
            // fallback and log drift.
            let area = if area.contains(position.0, position.1) {
                area
            } else {
                let _ = diagnostic_line(format!(
                    "mutator_widget_region_missed_point role={role} x={} y={}\n",
                    position.0, position.1
                ));
                Area {
                    x: (position.0.floor() as i32).clamp(0, width - 1),
                    y: (position.1.floor() as i32).clamp(0, height - 1),
                    width: 1,
                    height: 1,
                }
            };
            nodes.push(mutator_widget_node(
                label,
                role,
                !matches!(
                    target,
                    ClickTarget::BlockedTry
                        | ClickTarget::BlockedRestart
                        | ClickTarget::BlockedAddAccount(_)
                        | ClickTarget::Wishlist(WishlistAction::UnavailableRequest(_))
                ),
                area,
                vec![Self::widget_target_source(target)],
            ));
            // Keep `OpenWorktree` as the actionable parent link and append the fitted text as its
            // own leaf so Point at… can name the draw and character-hit sites.
            if matches!(target, ClickTarget::OpenWorktree) {
                if let Some(text) = self.active_worktree_path_text_widget_node(position) {
                    nodes.push(text);
                }
            }
        }
        (
            WidgetInspectionPayload {
                build_id: build_id().to_owned(),
                nodes,
            },
            found,
        )
    }

    /// The worktree link's logical hit rectangle, shared by hit testing,
    /// inspection and the change-only aiming diagnostic.
    pub(super) fn header_worktree_link_layout(&self) -> Area {
        header_worktree_path_area(
            self.sidebar_width,
            self.width,
            header_controls_space(
                self.sidebar_width,
                self.width,
                self.active_candidate_control_is_visible(),
                self.header_stop_is_offered(),
                self.changes_control_is_offered(),
                self.vm_control_is_offered(),
                self.vm_screen_control_is_offered(),
                self.chat_settings_is_offered(),
            ),
        )
    }

    /// Report where the open chat's worktree link stands, the once it moved,
    /// as a frame's question observation does under its own hold.
    #[cfg(test)]
    pub(super) fn publish_worktree_link_geometry(&mut self, write: impl FnOnce(String)) {
        let link = {
            // The link stands under the open chat's plan card, so locating it
            // and confirming it is the press there builds the card once.
            let _card = self.hold_plan_card();
            self.worktree_link_report()
        };
        self.record_worktree_link(link, write);
    }

    /// The open chat's worktree link and where it stands, when that changed
    /// since the last report and a press there would open the worktree.
    pub(super) fn worktree_link_report(&self) -> Option<(String, Area)> {
        let area = self.question_screen_area(self.header_worktree_link_layout());
        let current = self.active_entry().map(|entry| (entry.identity(), area))?;
        let reported = self
            .reported_worktree_link
            .as_ref()
            .map(|(chat, area)| (chat.as_str(), *area));
        if Some(current) == reported || area.width <= 0 || area.height <= 0 {
            return None;
        }
        let position = (
            f64::from(area.x + area.width / 2),
            f64::from(area.y + area.height / 2),
        );
        if self.resolve_click_target(position) != Some(ClickTarget::OpenWorktree) {
            return None;
        }
        Some((current.0.to_owned(), area))
    }

    pub(super) fn record_worktree_link(
        &mut self,
        link: Option<(String, Area)>,
        write: impl FnOnce(String),
    ) {
        let Some((chat, area)) = link else {
            return;
        };
        write(format!(
            "mutator_worktree_link chat={chat} rect={},{},{},{}\n",
            area.x, area.y, area.width, area.height
        ));
        self.reported_worktree_link = Some((chat, area));
    }

    /// The visible worktree-path text under `position`, distinct from the
    /// larger forgiving link band around it. Blank room after the fitted text
    /// remains part of the link but is not falsely described as glyphs.
    pub(super) fn active_worktree_path_text_widget_node(
        &self,
        position: (f64, f64),
    ) -> Option<WidgetNode> {
        let entry = self.active_entry()?;
        let action = self.active_candidate_control_is_visible();
        let stop = entry.agent_is_running();
        let area = header_worktree_path_text_area(
            self.sidebar_width,
            self.width,
            header_controls_space(
                self.sidebar_width,
                self.width,
                action,
                stop,
                self.changes_control_is_offered(),
                self.vm_control_is_offered(),
                self.vm_screen_control_is_offered(),
                self.chat_settings_is_offered(),
            ),
        );
        let path = entry.worktree_path().to_string_lossy();
        let line = crate::header_worktree_path_line(
            &self.font,
            &path,
            self.sidebar_width,
            self.width,
            area.width,
        );
        crate::fitted_worktree_path_text_widget_node(
            &self.font,
            &path,
            self.question_screen_area(area),
            position,
            &line,
        )
    }

    pub(super) fn widget_target_geometry(
        &self,
        target: ClickTarget,
        position: (f64, f64),
        width: i32,
        height: i32,
    ) -> (String, &'static str, Area) {
        use crate::ui::view::panels_localization::{format as panel_format, text as panel_text};
        let fallback = || Area {
            x: (position.0.floor() as i32).clamp(0, width - 1),
            y: (position.1.floor() as i32).clamp(0, height - 1),
            width: 1,
            height: 1,
        };
        let content_top = self.content_top();
        let page_height = self.content_page_height() as i32;
        let (label, kind, area) = match target {
            ClickTarget::PlanCardRow(_)
            | ClickTarget::PlanCardChat(_)
            | ClickTarget::PlanCardText
            | ClickTarget::PlanView(_) => self
                .plan_target_widget(target)
                .flatten()
                .unwrap_or_else(|| ("Plan".to_owned(), "text", fallback())),
            ClickTarget::HarnessWishlist => (
                panel_text("p0498").to_owned(),
                "button",
                crate::wishlist_button_area(self.sidebar_width),
            ),
            ClickTarget::TestJobs => (
                panel_text("p0441").to_owned(),
                "button",
                crate::test_jobs_button_area(self.sidebar_width, self.settings.maintainer_mode),
            ),
            ClickTarget::TestJobsAction(action) => self
                .test_jobs_layout()
                .and_then(|layout| {
                    layout
                        .buttons
                        .iter()
                        .find(|(candidate, _, _)| *candidate == action)
                        .map(|(_, area, label)| (label.clone(), "button", *area))
                })
                .unwrap_or_else(|| (panel_text("p0441").to_owned(), "panel", fallback())),
            ClickTarget::ChatSearch(action) => {
                let kind = match action {
                    crate::ChatSearchAction::Field => "text_field",
                    crate::ChatSearchAction::Chat(_) | crate::ChatSearchAction::Snippet(..) => {
                        "list item"
                    }
                    _ => "button",
                };
                (
                    action.label(),
                    kind,
                    self.chat_search_layout()
                        .and_then(|layout| layout.area_of(action))
                        .unwrap_or_else(fallback),
                )
            }
            ClickTarget::Wishlist(action) => self
                .wishlist_layout()
                .and_then(|layout| {
                    layout
                        .buttons
                        .into_iter()
                        .find(|(candidate, area, _)| *candidate == action || match action {
                            WishlistAction::UnavailableRequest(token) => area.contains(position.0, position.1)
                                && matches!(candidate, WishlistAction::AcceptRequest(other)
                                    | WishlistAction::DeclineRequest(other)
                                    | WishlistAction::OpenRequestingChat(other) if *other == token),
                            _ => false,
                        })
                        .map(|(_, area, label)| (label, "button", area))
                })
                .unwrap_or_else(|| (panel_text("p0498").to_owned(), "panel", fallback())),
            ClickTarget::WishlistMenu(item) => self
                .wishlist
                .as_ref()
                .and_then(|panel| panel.menu.as_ref())
                .and_then(|menu| {
                    wishlist_menu_layout(menu, self.width, self.height)
                        .items
                        .into_iter()
                        .find(|(candidate, _)| *candidate == item)
                        .map(|(_, area)| (item.label().to_owned(), "menu item", area))
                })
                .unwrap_or_else(|| (item.label().to_owned(), "menu item", fallback())),
            ClickTarget::CloseWishlistMenu => (
                panel_text("p1532").to_owned(),
                "panel",
                fallback(),
            ),
            ClickTarget::WishlistText => (panel_text("p1533").to_owned(), "text", fallback()),
            ClickTarget::FlakeHuntRow => (
                panel_text("p0350").to_owned(),
                "button",
                crate::flake_hunt_button_area(self.sidebar_width, self.height),
            ),
            ClickTarget::ReleaseGateRow => (
                crate::localization::text("Release Gate").to_owned(),
                "button",
                crate::release_gate_row_area(self.sidebar_width, self.height),
            ),
            ClickTarget::FlakeHunt(action) => self
                .flake_hunt_layout()
                .and_then(|layout| {
                    layout
                        .buttons
                        .into_iter()
                        .find(|(candidate, _, _)| *candidate == action)
                        .map(|(_, area, label)| (label, "button", area))
                })
                .unwrap_or_else(|| (panel_text("p0350").to_owned(), "panel", fallback())),
            ClickTarget::ReleaseGate(action) => self
                .release_gate_layout()
                .and_then(|layout| {
                    layout
                        .buttons
                        .into_iter()
                        .find(|(candidate, _, _)| *candidate == action)
                        .map(|(_, area, label)| (label, "button", area))
                })
                .unwrap_or_else(|| {
                    (
                        crate::localization::text("Release Gate").to_owned(),
                        "panel",
                        fallback(),
                    )
                }),
            ClickTarget::Question(control) => self.question_geometry(control),
            ClickTarget::PointAtWidget => (
                crate::localization::text("Point at...").to_owned(),
                "button",
                self.header_point_area_now(),
            ),
            ClickTarget::HeaderActions => (
                crate::header_toggle_name(
                    self.active_candidate_action()
                        .filter(|_| !self.content_panel_open())
                        .map(CandidateAction::label),
                ),
                "button",
                self.header_toggle_area_now().unwrap_or_else(fallback),
            ),
            ClickTarget::HeaderActionsPanel => (
                crate::localization::text("Actions").to_owned(),
                "panel",
                self.header_panel_area_now().unwrap_or_else(fallback),
            ),
            ClickTarget::RestartSeedDesk | ClickTarget::BlockedRestart => (
                self.restart_control_state()
                    .map_or(crate::localization::text("Restart SeedDesk"), RestartControlState::label)
                    .to_owned(),
                "button",
                header_restart_area(self.sidebar_width, self.width),
            ),
            ClickTarget::ReviewDiagnostic
            | ClickTarget::ShareDiagnostic
            | ClickTarget::DenyDiagnostic => {
                let layout = diagnostic_consent_layout(self.width, self.height);
                match target {
                    ClickTarget::ReviewDiagnostic => (
                        panel_text("p1538").to_owned(),
                        "button",
                        layout.review,
                    ),
                    ClickTarget::ShareDiagnostic => {
                        (panel_text("p1539").to_owned(), "button", layout.share)
                    }
                    ClickTarget::DenyDiagnostic => {
                        (panel_text("p1540").to_owned(), "button", layout.deny)
                    }
                    _ => unreachable!(),
                }
            }
            ClickTarget::StartSoak | ClickTarget::DenySoak => {
                let layout = soak_consent_layout(self.width, self.height);
                match target {
                    ClickTarget::StartSoak => (
                        panel_text("p1541").to_owned(),
                        "button",
                        layout.start,
                    ),
                    _ => (panel_text("p1542").to_owned(), "button", layout.deny),
                }
            }
            ClickTarget::OpenFlakeGate => (
                panel_text("p1543").to_owned(),
                "button",
                self.flake_gate_status_area().unwrap_or_else(fallback),
            ),
            ClickTarget::CloseFlakeGate => (
                panel_text("p1544").to_owned(),
                "button",
                flake_gate_layout(self.sidebar_width, self.width, self.height).close,
            ),
            ClickTarget::FlakeGateCard => (
                "Flake Gate".to_owned(),
                "panel",
                flake_gate_layout(self.sidebar_width, self.width, self.height).card,
            ),
            ClickTarget::FlakeSignOff(index) => (
                panel_text("p1545").to_owned(),
                "button",
                self.flake_sign_off_row_area(index).unwrap_or_else(fallback),
            ),
            ClickTarget::FlakeSignOffAll => (
                panel_text("p1546").to_owned(),
                "button",
                flake_gate_layout(self.sidebar_width, self.width, self.height).sign_off_all,
            ),
            ClickTarget::FlakeSignOffOnePass => (
                panel_text("p1547").to_owned(),
                "button",
                flake_gate_layout(self.sidebar_width, self.width, self.height).sign_off_one_pass,
            ),
            ClickTarget::ConfirmFlakeSignOff => (
                panel_text("p1548").to_owned(),
                "button",
                flake_sign_off_layout(self.width, self.height).sign_off,
            ),
            ClickTarget::CancelFlakeSignOff => (
                panel_text("p1549").to_owned(),
                "button",
                flake_sign_off_layout(self.width, self.height).cancel,
            ),
            ClickTarget::FlakeSignOffCard => (
                panel_text("p1550").to_owned(),
                "card",
                flake_sign_off_layout(self.width, self.height).card,
            ),
            ClickTarget::CreatePreparedChat | ClickTarget::CancelPreparedChat => {
                let layout =
                    prepared_chat_consent_layout(self.sidebar_width, self.width, self.height);
                match target {
                    ClickTarget::CreatePreparedChat => (
                        panel_text("p1551").to_owned(),
                        "button",
                        layout.create,
                    ),
                    _ => (
                        panel_text("p1552").to_owned(),
                        "button",
                        layout.cancel,
                    ),
                }
            }
            ClickTarget::NewChat => (
                crate::localization::text("New chat").to_owned(),
                "button",
                new_chat_button_area(self.sidebar_width),
            ),
            ClickTarget::SetUpProvider => (
                crate::localization::text("empty.set_up_provider").to_owned(),
                "button",
                self.empty_state_layout().set_up_provider.unwrap_or_else(fallback),
            ),
            ClickTarget::NewApp => (
                crate::localization::text("New app").to_owned(),
                "button",
                crate::new_app_button_area(self.sidebar_width),
            ),
            ClickTarget::ReviewPrButton => (
                crate::ui::view::panels_localization::text("quarantine.sidebar.review_pr")
                    .to_owned(),
                "button",
                review_pr_button_area(self.sidebar_width),
            ),
            ClickTarget::ReviewPr(control) => self.review_pr_target_geometry(control),
            ClickTarget::QuarantineDetails => (
                self.quarantine_card()
                    .map(|card| card.toggle_label.clone())
                    .unwrap_or_default(),
                "button",
                self.quarantine_card()
                    .map_or(Area::default(), |card| card.toggle),
            ),
            ClickTarget::QuarantineApprove => {
                let card = self.quarantine_card();
                (
                    card.as_ref()
                        .map(|card| card.approve_label.clone())
                        .unwrap_or_default(),
                    "button",
                    card.and_then(|card| card.approve).unwrap_or_default(),
                )
            }
            ClickTarget::MergeManager => (
                crate::localization::text("Merge Manager").to_owned(),
                "button",
                merge_manager_button_area(self.sidebar_width, self.height, self.settings.maintainer_mode),
            ),
            ClickTarget::ArchiveToggle => (
                if self.archive_open {
                    crate::localization::text("Chats")
                } else {
                    crate::localization::text("Archive")
                }
                .to_owned(),
                "button",
                archive_view_toggle_area(self.sidebar_width, self.height, self.archive_open, self.settings.maintainer_mode),
            ),
            ClickTarget::ArchiveWorkspaceFilter => (
                crate::localization::text(if self.archive_workspaces_only {
                    "Workspaces only (on)"
                } else {
                    "Workspaces only (off)"
                }).to_owned(),
                "checkbox",
                archive_workspace_filter_band(self.sidebar_width, self.height, self.settings.maintainer_mode),
            ),
            ClickTarget::Chat(index) => (
                // Named by its title, as the row shows it, so a script, a
                // film or Point at... can tell one chat from another.
                self.chats
                    .get(index)
                    .map(|entry| entry.chat.title())
                    .filter(|title| !title.trim().is_empty())
                    .unwrap_or_else(|| crate::localization::text("Chat row").to_owned()),
                "list_item",
                // The row's whole band, its indent under a coordinator
                // included: a press anywhere on it opens this chat.
                self.chat_row_top(index).map_or_else(fallback, |row_top| {
                    crate::chat_list_row_band(self.sidebar_width, row_top)
                }),
            ),
            ClickTarget::ChatPane(index) => (
                crate::localization::text("Selected chat's title").to_owned(),
                "button",
                // The title and, under it, the strip of a waiting chat: a
                // press on either opens the chat alone.
                self.chat_pane(index).map_or_else(fallback, |(_, pane)| Area {
                    height: pane.layout.title.height
                        + pane.layout.waiting.map_or(0, |strip| strip.height),
                    ..pane.layout.title
                }),
            ),
            ClickTarget::PaneOpenMessage { chat, .. } => (
                "Open message in a reading window".to_owned(),
                "button",
                self.chat_pane(chat)
                    .map_or_else(fallback, |(_, pane)| pane.layout.transcript),
            ),
            ClickTarget::PaneBody => (
                crate::localization::text("Selected chat's conversation").to_owned(),
                "document",
                self.chat_pane_at(position)
                    .map_or_else(fallback, |(_, pane)| pane.layout.pane),
            ),
            ClickTarget::ArchiveChat(index) | ClickTarget::UnarchiveChat(index) => (
                if matches!(target, ClickTarget::ArchiveChat(_)) {
                    crate::localization::text("Archive chat")
                } else {
                    crate::localization::text("Restore chat")
                }
                .to_owned(),
                "button",
                self.chat_row_top(index).map_or_else(fallback, |row_top| {
                    chat_row_button_band(self.sidebar_width, row_top)
                }),
            ),
            ClickTarget::ConfirmArchive
            | ClickTarget::AllowPathWriting
            | ClickTarget::DeclineWindowQuestion
            | ClickTarget::WindowQuestionCard => {
                let layout = self.window_question.as_ref().map(|question| {
                    archive_confirmation_layout(&self.font, question, self.width, self.height)
                });
                match target {
                    ClickTarget::ConfirmArchive | ClickTarget::AllowPathWriting => (
                        self.window_question
                            .as_ref()
                            .map_or_else(
                                || {
                                    if target == ClickTarget::ConfirmArchive {
                                        panel_text("p0685")
                                    } else {
                                        panel_text("path_access.question.allow")
                                    }
                                },
                                |question| question.button_label(true),
                            )
                            .to_owned(),
                        "button",
                        layout.map_or_else(fallback, |layout| layout.archive),
                    ),
                    ClickTarget::DeclineWindowQuestion => (
                        self.window_question
                            .as_ref()
                            .map_or_else(
                                || panel_text("p0686"),
                                |question| question.button_label(false),
                            )
                            .to_owned(),
                        "button",
                        layout.map_or_else(fallback, |layout| layout.cancel),
                    ),
                    _ => (
                        self.window_question
                            .as_ref()
                            .map_or_else(|| panel_text("p0670"), WindowQuestion::heading)
                            .to_owned(),
                        "dialog",
                        layout.map_or_else(fallback, |layout| layout.card),
                    ),
                }
            }
            // The shade is the whole window: the question stands over the
            // sidebar as well, so naming only the content column would name a
            // box a press on a chat row is outside of.
            ClickTarget::DismissWindowQuestion => (
                panel_text("p1553").to_owned(),
                "dismiss_area",
                Area {
                    x: 0,
                    y: 0,
                    width,
                    height,
                },
            ),
            ClickTarget::ChatMenu(item) => {
                let area = self
                    .chat_menu
                    .as_ref()
                    .and_then(|menu| chat_menu_layout(menu, self.width, self.height).area_of(item));
                (
                    item.label().to_owned(),
                    "menu_item",
                    area.unwrap_or_else(fallback),
                )
            }
            ClickTarget::CloseChatMenu => {
                (crate::localization::text("Outside chat menu").to_owned(), "dismiss_area", fallback())
            }
            ClickTarget::PictureMenu(item) => {
                let area = self.active_picture_menu().and_then(|menu| {
                    picture_menu_layout(menu, self.width, self.height)
                        .items
                        .into_iter()
                        .find(|(candidate, _)| *candidate == item)
                        .map(|(_, area)| area)
                });
                (
                    item.label().to_owned(),
                    "menu_item",
                    area.unwrap_or_else(fallback),
                )
            }
            ClickTarget::ClosePictureMenu => (
                panel_text("p1554").to_owned(),
                "dismiss_area",
                fallback(),
            ),
            ClickTarget::HandoverMenu(item) => {
                let area = self.active_handover_menu().and_then(|menu| {
                    handover_menu_layout(menu, self.width, self.height)
                        .items
                        .into_iter()
                        .find(|(candidate, _)| *candidate == item)
                        .map(|(_, area)| area)
                });
                (
                    item.label().to_owned(),
                    "menu_item",
                    area.unwrap_or_else(fallback),
                )
            }
            ClickTarget::CloseHandoverMenu => (
                panel_text("p1555").to_owned(),
                "dismiss_area",
                fallback(),
            ),
            ClickTarget::TextMenu(item) => {
                let area = self.text_menu.as_ref().and_then(|menu| {
                    text_menu_layout(menu, self.width, self.height)
                        .items
                        .into_iter()
                        .find(|(candidate, _)| *candidate == item)
                        .map(|(_, area)| area)
                });
                (
                    item.label().to_owned(),
                    "menu_item",
                    area.unwrap_or_else(fallback),
                )
            }
            ClickTarget::CloseTextMenu => (
                panel_text("text_menu.outside").to_owned(),
                "dismiss_area",
                fallback(),
            ),
            ClickTarget::UsageMenu(item) => {
                let area = self.active_usage_menu().and_then(|menu| {
                    usage_menu_layout(menu, self.width, self.height)
                        .items
                        .into_iter()
                        .find(|(candidate, _)| *candidate == item)
                        .map(|(_, area)| area)
                });
                (
                    item.label().to_owned(),
                    "menu_item",
                    area.unwrap_or_else(fallback),
                )
            }
            ClickTarget::CloseUsageMenu => (
                panel_text("p1556").to_owned(),
                "dismiss_area",
                fallback(),
            ),
            ClickTarget::ChatSettings => {
                let area = self.chat_settings_control_area();
                (panel_text("p1557").to_owned(), "button", area)
            }
            ClickTarget::SubagentLimitChoice(choice) => {
                let area = self.active_chat_settings_menu().and_then(|menu| {
                    crate::chat_settings_menu_layout(&menu, self.width, self.height)
                        .subagent_chips
                        .into_iter()
                        .find(|(index, _)| *index == choice)
                        .map(|(_, area)| area)
                });
                let label = crate::SUBAGENT_LIMIT_CHOICES
                    .get(choice)
                    .map_or_else(String::new, |limit| crate::subagent_limit_value(*limit));
                (label, "menu_item", area.unwrap_or_else(fallback))
            }
            ClickTarget::CoordinatorSwitch => {
                let area = self
                    .active_chat_settings_menu()
                    .map(|menu| {
                        crate::chat_settings_menu_layout(&menu, self.width, self.height).switch
                    })
                    .unwrap_or_else(fallback);
                (panel_text("p1558").to_owned(), "checkbox", area)
            }
            ClickTarget::InheritSubagentLimits => {
                let area = self.active_chat_settings_menu().and_then(|menu| {
                    crate::chat_settings_menu_layout(&menu, self.width, self.height).inherit_subagent_limits
                }).unwrap_or_else(fallback);
                (panel_text("settings.inherit_subagent_limits").to_owned(), "checkbox", area)
            }
            ClickTarget::KeepGoingSwitch => {
                let area = self
                    .active_chat_settings_menu()
                    .map(|menu| {
                        crate::chat_settings_menu_layout(&menu, self.width, self.height)
                            .keep_going_switch
                    })
                    .unwrap_or_else(fallback);
                (panel_text("settings.keep_going").to_owned(), "checkbox", area)
            }
            ClickTarget::ChangeKeepGoingGoal => {
                let area = self
                    .active_chat_settings_menu()
                    .and_then(|menu| {
                        crate::chat_settings_menu_layout(&menu, self.width, self.height)
                            .change_goal
                    })
                    .unwrap_or_else(fallback);
                (
                    panel_text("settings.keep_going_change_goal").to_owned(),
                    "button",
                    area,
                )
            }
            ClickTarget::AddChatPath => {
                let area = self
                    .active_chat_settings_menu()
                    .map(|menu| {
                        crate::chat_settings_menu_layout(&menu, self.width, self.height).add_path
                    })
                    .unwrap_or_else(fallback);
                (panel_text("settings.paths_add").to_owned(), "button", area)
            }
            ClickTarget::ChatPathAccess(index) | ClickTarget::RemoveChatPath(index) => {
                let menu = self.active_chat_settings_menu();
                let row = menu.as_ref().and_then(|menu| {
                    crate::chat_settings_menu_layout(menu, self.width, self.height)
                        .path_rows
                        .get(index)
                        .copied()
                });
                let grant = menu
                    .as_ref()
                    .and_then(|menu| menu.shown.path_grants().get(index).cloned());
                let path = grant
                    .as_ref()
                    .map(|grant| grant.path.display().to_string())
                    .unwrap_or_default();
                match target {
                    ClickTarget::ChatPathAccess(_) => (
                        format!(
                            "{}: {path}",
                            grant.map_or("", |grant| crate::path_access_label(grant.access))
                        ),
                        "button",
                        row.map_or_else(fallback, |row| row.access),
                    ),
                    _ => (
                        format!("{}: {path}", panel_text("settings.paths_remove")),
                        "button",
                        row.map_or_else(fallback, |row| row.remove),
                    ),
                }
            }
            ClickTarget::KeepGoing(control) => self.keep_going_target_geometry(control),
            ClickTarget::CoordinatorModel(choice) => {
                let area = self.active_chat_settings_menu().and_then(|menu| {
                    crate::chat_settings_menu_layout(&menu, self.width, self.height)
                        .model_toggles
                        .into_iter()
                        .find(|(toggled, _)| *toggled == choice)
                        .map(|(_, area)| area)
                });
                let label = match choice {
                    PickerChoice::Single(model) => model.full_label(),
                    PickerChoice::Mixed => crate::localization::text("Mixed").to_owned(),
                };
                (label, "checkbox", area.unwrap_or_else(fallback))
            }
            ClickTarget::PiModelToggle => {
                let area = self
                    .active_chat_settings_menu()
                    .and_then(|menu| {
                        crate::chat_settings_menu_layout(&menu, self.width, self.height)
                            .pi_model
                            .map(|layout| layout.field)
                    })
                    .unwrap_or_else(fallback);
                (
                    self.pi_model_field_label(PiModelPlace::ChatSettings),
                    "combobox",
                    area,
                )
            }
            ClickTarget::PiModelChoice(index) => {
                let area = self
                    .chat_settings_pi_model_list_layout()
                    .and_then(|layout| {
                        layout
                            .rows
                            .into_iter()
                            .find(|(choice, _)| *choice == index)
                            .map(|(_, area)| area)
                    })
                    .unwrap_or_else(fallback);
                let label = self
                    .pi_model_shown(PiModelPlace::ChatSettings)
                    .map_or_else(String::new, |shown| shown.row_label(index));
                (label, "menu_item", area)
            }
            ClickTarget::CloseChatSettingsPiModels
            | ClickTarget::ClosePickerPiModels => (
                panel_text("settings.pi_model_outside").to_owned(),
                "dismiss_area",
                fallback(),
            ),
            ClickTarget::PickerPiModelToggle => (
                self.pi_model_field_label(PiModelPlace::Picker),
                "combobox",
                self.picker_layout().pi_model_field.unwrap_or_else(fallback),
            ),
            ClickTarget::PickerPiModelChoice(index) => {
                let label = self
                    .pi_model_shown(PiModelPlace::Picker)
                    .map_or_else(String::new, |shown| shown.row_label(index));
                let area = self
                    .picker_pi_model_list_layout()
                    .and_then(|layout| {
                        layout
                            .rows
                            .into_iter()
                            .find(|(choice, _)| *choice == index)
                            .map(|(_, area)| area)
                    })
                    .unwrap_or_else(fallback);
                (label, "menu_item", area)
            }
            ClickTarget::ChatSettingsCard => {
                let area = self
                    .active_chat_settings_menu()
                    .map(|menu| {
                        crate::chat_settings_menu_layout(&menu, self.width, self.height).card
                    })
                    .unwrap_or_else(fallback);
                (panel_text("p1557").to_owned(), "dialog", area)
            }
            ClickTarget::CloseChatSettingsMenu => (
                panel_text("p1559").to_owned(),
                "dismiss_area",
                fallback(),
            ),
            ClickTarget::AccountMenu(item) => {
                let menu = self.active_account_menu();
                let area = menu.and_then(|menu| {
                    account_menu_layout(menu, self.width, self.height)
                        .items
                        .into_iter()
                        .find(|(candidate, _)| *candidate == item)
                        .map(|(_, area)| area)
                });
                (
                    menu.and_then(|menu| menu.choices.get(item.0))
                        .map_or_else(String::new, |(_, label)| label.clone()),
                    "menu_item",
                    area.unwrap_or_else(fallback),
                )
            }
            ClickTarget::CloseAccountMenu => (
                panel_text("p1560").to_owned(),
                "dismiss_area",
                fallback(),
            ),
            ClickTarget::ManagerEvent(row) => {
                let layout = manager_list_layout(
                    self.sidebar_width,
                    width,
                    page_height,
                    content_top,
                    self.shown_manager_banner(),
                );
                (
                    // Named by what the row shows, so a script, a film or
                    // Point at... can tell one thing the manager did from
                    // another.
                    self.manager_row(row).map_or_else(
                        || panel_text("p1561").to_owned(),
                        |entry| {
                            let chat_title = |identity: &str| self.chat_title(identity);
                            crate::manager_entry_name(
                                entry,
                                &self.merge_manager_model.proposal_names(&chat_title),
                            )
                        },
                    ),
                    "list_item",
                    Area {
                        x: layout.body.x,
                        y: layout.row_top(row),
                        width: layout.body.width,
                        height: manager_event_row_height(),
                    },
                )
            }
            ClickTarget::ShowUnexpectedRepairDiff => {
                let area = manager_decision_layout(self.sidebar_width, width, content_top).changes;
                (panel_text("p1562").to_owned(), "button", area)
            }
            ClickTarget::AcceptUnexpectedRepair => {
                let area = manager_decision_layout(self.sidebar_width, width, content_top).accept;
                (panel_text("p1563").to_owned(), "button", area)
            }
            ClickTarget::OpenMergeRepairChat => {
                let area = manager_decision_layout(self.sidebar_width, width, content_top).solve;
                (panel_text("p1564").to_owned(), "button", area)
            }
            ClickTarget::ApproveDependencyRelease(index) => {
                let (label, area) = self
                    .merge_manager_model
                    .dependency_approval()
                    .and_then(|question| {
                        let release = question.releases.get(index)?;
                        let layout = self.dependency_card()?;
                        // One scrolled out of the card stands where the card
                        // does: reaching it scrolls it into sight.
                        let area = match layout.row(index) {
                            Some(row) => row.approve?,
                            None => layout.card,
                        };
                        Some((manager_dependency_approve_label(release), area))
                    })
                    .unwrap_or_else(|| (panel_text("manager.dependency.approve").to_owned(), fallback()));
                (label, "button", area)
            }
            ClickTarget::DeclineDependencyLanding => {
                let area = self
                    .dependency_card()
                    .and_then(|layout| layout.decline)
                    .unwrap_or_else(&fallback);
                (
                    manager_dependency_decline_label().to_owned(),
                    "button",
                    area,
                )
            }
            ClickTarget::StopManagerValidation => (
                manager_stop_label(
                    self.merge_manager_model
                        .stoppable_validation()
                        .map_or(0, |stoppable| stoppable.queued),
                )
                .to_owned(),
                "button",
                manager_stop_layout(self.sidebar_width, width, content_top).stop,
            ),
            ClickTarget::CloseManagerEvent => (
                panel_text("p1565").to_owned(),
                "button",
                manager_back_area(self.sidebar_width, width, content_top),
            ),
            ClickTarget::ManagerEntryText => (
                panel_text("p1566").to_owned(),
                "document",
                manager_detail_layout(self.sidebar_width, width, page_height, content_top).body,
            ),
            ClickTarget::SettingsProvidersPage => (
                panel_text("p1567").to_owned(),
                "button",
                settings_tabs_layout(self.sidebar_width, width, self.settings_tabs_top()).providers,
            ),
            ClickTarget::SettingsAccount(provider, action) => (
                account_action_label(provider, action, &self.settings),
                "button",
                account_action_area(
                    &self.font,
                    self.sidebar_width,
                    width,
                    self.settings_page_top(),
                    &self.settings,
                    provider,
                    action,
                ),
            ),
            ClickTarget::BlockedAddAccount(provider) => (
                account_action_label(provider, crate::AccountAction::Add, &self.settings),
                "button",
                account_action_area(
                    &self.font,
                    self.sidebar_width,
                    width,
                    self.settings_page_top(),
                    &self.settings,
                    provider,
                    crate::AccountAction::Add,
                ),
            ),
            ClickTarget::SettingsProviderPageLink(index) => crate::provider_page_links(
                &self.font,
                self.sidebar_width,
                width,
                page_height,
                self.settings_page_top(),
                &self.settings,
            )
            .into_iter()
            .nth(index)
            .map_or_else(
                || (panel_text("p1568").to_owned(), "link", fallback()),
                |link| (link.text, "link", link.area),
            ),
            ClickTarget::SettingsAccountName(provider, index) => (
                if account_being_renamed(&self.settings, provider, index).is_some() {
                    panel_format("p1569", &[("value0", provider.label())])
                } else {
                    panel_format("p1570", &[("value0", provider.label())])
                },
                "field",
                account_name_area(
                    &self.font,
                    self.sidebar_width,
                    width,
                    self.settings_page_top(),
                    &self.settings,
                    provider,
                    index,
                ),
            ),
            ClickTarget::SettingsAccountCode(provider) => (
                panel_format("p1571", &[("value0", provider.label())]),
                "field",
                account_code_area(self.sidebar_width, width, self.settings_page_top()),
            ),
            ClickTarget::SettingsProvider(backend) => (
                format!(
                    "{} {}",
                    if self.settings.enabled_providers.contains(&backend) {
                        panel_text("p0057")
                    } else {
                        panel_text("p0058")
                    },
                    backend.label()
                ),
                "button",
                provider_button_area(
                    self.sidebar_width,
                    width,
                    crate::provider_rows_top(self.settings_page_top(), &self.settings),
                    backend,
                    self.settings.provider_scroll,
                ),
            ),
            ClickTarget::SettingsProviderPath(backend) => (
                panel_format("p1572", &[("value0", backend.label())]),
                "field",
                provider_path_area(
                    self.sidebar_width,
                    width,
                    crate::provider_rows_top(self.settings_page_top(), &self.settings),
                    backend,
                    self.settings.provider_scroll,
                ),
            ),
            ClickTarget::SettingsSaveProviderPath(backend) => (
                panel_format("p1573", &[("value0", backend.label())]),
                "button",
                provider_save_path_area(
                    self.sidebar_width,
                    width,
                    crate::provider_rows_top(self.settings_page_top(), &self.settings),
                    backend,
                    self.settings.provider_scroll,
                ),
            ),
            ClickTarget::SettingsGitIdentityField(field) => (
                crate::localization::text(match field {
                    crate::GitIdentityField::Name => "git_identity.form.name",
                    crate::GitIdentityField::Email => "git_identity.form.email",
                })
                .to_owned(),
                "field",
                crate::git_identity_form_layout(
                    self.sidebar_width,
                    width,
                    self.settings_page_top(),
                )
                .field(field),
            ),
            ClickTarget::SettingsSaveGitIdentity => (
                crate::localization::text("git_identity.form.save_label").to_owned(),
                "button",
                crate::git_identity_form_layout(
                    self.sidebar_width,
                    width,
                    self.settings_page_top(),
                )
                .save,
            ),
            ClickTarget::SettingsUsagePolling(backend) => (
                format!(
                    "{} {}",
                    backend.label(),
                    crate::usage_polling_label(&self.settings, backend)
                ),
                "button",
                crate::usage_polling_button_area(
                    self.sidebar_width,
                    width,
                    crate::provider_rows_top(self.settings_page_top(), &self.settings),
                    backend,
                    self.settings.provider_scroll,
                ),
            ),
            ClickTarget::SettingsGeneralPage => (
                panel_text("p1574").to_owned(),
                "button",
                settings_tabs_layout(self.sidebar_width, width, self.settings_tabs_top()).general,
            ),
            ClickTarget::SettingsStoragePage => (
                panel_text("p1575").to_owned(),
                "button",
                settings_tabs_layout(self.sidebar_width, width, self.settings_tabs_top()).storage,
            ),
            ClickTarget::SettingsBackupPage => (
                panel_text("p1576").to_owned(),
                "button",
                settings_tabs_layout(self.sidebar_width, width, self.settings_tabs_top()).backup,
            ),
            ClickTarget::SettingsStartBackup => (
                panel_text("p1577").to_owned(),
                "button",
                backup_layout(
                    self.sidebar_width,
                    width,
                    self.settings_page_top()
                        - self.settings.recovery.scroll,
                )
                .export,
            ),
            ClickTarget::OpenRecoveryRecord(index) | ClickTarget::DiscardRecoveryRecord(index) => (
                if matches!(target, ClickTarget::OpenRecoveryRecord(_)) {
                    panel_text("p1578")
                } else {
                    panel_text("p1579")
                }
                .to_owned(),
                "button",
                crate::recovery_action_area(
                    &self.font,
                    self.sidebar_width,
                    width,
                    self.settings_page_top() - self.settings.recovery.scroll,
                    &self.settings.recovery.rows,
                    index,
                    matches!(target, ClickTarget::DiscardRecoveryRecord(_)),
                ),
            ),
            ClickTarget::SettingsShowBackup => (
                panel_text("p1580").to_owned(),
                "button",
                backup_layout(
                    self.sidebar_width,
                    width,
                    self.settings_page_top()
                        - self.settings.recovery.scroll,
                )
                .show,
            ),
            ClickTarget::SettingsAddStorage => (
                panel_text("p1581").to_owned(),
                "button",
                worktree_storage_layout(
                    self.sidebar_width,
                    width,
                    page_height,
                    self.settings_page_top(),
                )
                .add_button,
            ),
            ClickTarget::SettingsRemoveStorage(index) => {
                let layout = worktree_storage_layout(
                    self.sidebar_width,
                    width,
                    page_height,
                    self.settings_page_top(),
                );
                let drawn = index.saturating_sub(layout.first_visible(
                    self.settings.storage_scroll,
                    self.settings.worktree_storage.len(),
                ));
                (
                    panel_text("p1582").to_owned(),
                    "button",
                    layout.remove_area(drawn),
                )
            }
            ClickTarget::SettingsServer(control) => crate::server_control_place(
                control,
                &crate::servers_layout(
                    self.sidebar_width,
                    width,
                    page_height,
                    self.settings_page_top().max(self.content_top()),
                    &self.settings.servers,
                ),
                &settings_tabs_layout(self.sidebar_width, width, self.settings_tabs_top()),
                &self.settings.servers,
            ),
            ClickTarget::SettingsStoragePathField => (
                panel_text("p1583").to_owned(),
                "text_field",
                worktree_storage_layout(
                    self.sidebar_width,
                    width,
                    page_height,
                    self.settings_page_top(),
                )
                .path_field,
            ),
            ClickTarget::SettingsAddMount => (
                panel_text("p1584").to_owned(),
                "button",
                settings_layout(
                    self.sidebar_width,
                    width,
                    page_height,
                    self.settings_page_top(),
                    self.settings.mounts.len(),
                    self.settings.scroll,
                )
                .add_button,
            ),
            ClickTarget::SettingsRemoveMount(index) => {
                let layout = settings_layout(
                    self.sidebar_width,
                    width,
                    page_height,
                    self.settings_page_top(),
                    self.settings.mounts.len(),
                    self.settings.scroll,
                );
                let drawn = index.saturating_sub(
                    layout.first_visible(self.settings.scroll, self.settings.mounts.len()),
                );
                (
                    panel_text("p1585").to_owned(),
                    "button",
                    layout.remove_area(drawn),
                )
            }
            ClickTarget::SettingsPathField => (
                panel_text("p1586").to_owned(),
                "text_field",
                settings_layout(
                    self.sidebar_width,
                    width,
                    page_height,
                    self.settings_page_top(),
                    self.settings.mounts.len(),
                    self.settings.scroll,
                )
                .path_field,
            ),
            ClickTarget::SettingsMountPaths => (
                panel_text("p1587").to_owned(),
                "document",
                settings_layout(
                    self.sidebar_width,
                    width,
                    page_height,
                    self.settings_page_top(),
                    self.settings.mounts.len(),
                    self.settings.scroll,
                )
                .body,
            ),
            ClickTarget::SettingsCpuTarget => (
                panel_text("p1590").to_owned(),
                "slider",
                settings_layout(
                    self.sidebar_width,
                    width,
                    page_height,
                    self.settings_page_top(),
                    self.settings.mounts.len(),
                    self.settings.scroll,
                )
                .cpu_target,
            ),
            ClickTarget::SettingsCpuTargetDefault => (
                panel_text("p1591").to_owned(),
                "button",
                settings_layout(
                    self.sidebar_width,
                    width,
                    page_height,
                    self.settings_page_top(),
                    self.settings.mounts.len(),
                    self.settings.scroll,
                )
                .cpu_target_default,
            ),
            ClickTarget::SettingsSwitch(_) | ClickTarget::SettingsStep(..) => {
                let area = settings_layout(
                    self.sidebar_width,
                    width,
                    page_height,
                    self.settings_page_top(),
                    self.settings.mounts.len(),
                    self.settings.scroll,
                )
                .general_controls()
                .into_iter()
                .find(|(control, _)| *control == target)
                .map(|(_, area)| area)
                .unwrap_or_else(fallback);
                let (label, role) =
                    crate::general_control_text(target, &self.settings).unwrap_or_default();
                (label, role, area)
            }
            ClickTarget::ChooseAgent(model) => {
                let area = self
                    .picker_layout()
                    .options
                    .into_iter()
                    .find(|(choice, _)| *choice == PickerChoice::Single(model))
                    .map(|(_, area)| area)
                    .unwrap_or_else(fallback);
                (model.label().to_owned(), "button", area)
            }
            ClickTarget::ChooseMixed => {
                let area = self
                    .picker_layout()
                    .options
                    .into_iter()
                    .find(|(choice, _)| *choice == PickerChoice::Mixed)
                    .map(|(_, area)| area)
                    .unwrap_or_else(fallback);
                (panel_text("models.mixed").to_owned(), "button", area)
            }
            ClickTarget::NewAppLocation => (
                panel_format("p1593", &[("value0", self.new_app.as_ref().map_or("SeedDesk", |form| form.chosen_location().label()))]),
                "combobox",
                self.picker_layout()
                    .form
                    .map_or_else(fallback, |form| form.location),
            ),
            ClickTarget::NewAppLocationItem(index) => (
                self.new_app
                    .as_ref()
                    .and_then(|form| form.locations.get(index))
                    .map_or_else(String::new, |location| location.label().to_owned()),
                "menu_item",
                self.new_app_location_list_layout()
                    .and_then(|layout| {
                        layout
                            .rows
                            .into_iter()
                            .find(|(candidate, _)| *candidate == index)
                            .map(|(_, area)| area)
                    })
                    .unwrap_or_else(fallback),
            ),
            ClickTarget::CloseNewAppLocations => (
                panel_text("p1594").to_owned(),
                "dismiss_area",
                fallback(),
            ),
            ClickTarget::NewAppTitleField => (
                panel_text("p1595").to_owned(),
                "text_field",
                self.picker_layout()
                    .form
                    .map_or_else(fallback, |form| form.title),
            ),
            ClickTarget::NewAppDescriptionField => (
                panel_text("p1596").to_owned(),
                "text_field",
                self.picker_layout()
                    .form
                    .map_or_else(fallback, |form| form.description),
            ),
            ClickTarget::NewAppInteractive => (
                panel_text("p0693").to_owned(),
                "checkbox",
                self.picker_layout()
                    .form
                    .map_or_else(fallback, |form| form.interactive),
            ),
            ClickTarget::CreateApp => (
                panel_text("p1597").to_owned(),
                "button",
                self.picker_layout()
                    .form
                    .map_or_else(fallback, |form| form.create),
            ),
            ClickTarget::CancelPicker => (
                panel_text("p1598").to_owned(),
                "dismiss_area",
                fallback(),
            ),
            ClickTarget::SaveFirstMessageAsTemplate | ClickTarget::OpenTemplatePicker => {
                let (label, expected) = if matches!(target, ClickTarget::SaveFirstMessageAsTemplate)
                {
                    (
                        panel_text("p1599"),
                        ClickTarget::SaveFirstMessageAsTemplate,
                    )
                } else {
                    (panel_text("p1600"), ClickTarget::OpenTemplatePicker)
                };
                (
                    label.to_owned(),
                    "button",
                    self.conversation_template_control()
                        .filter(|(candidate, _)| *candidate == expected)
                        .map_or_else(fallback, |(_, control)| control.shown),
                )
            }
            ClickTarget::TemplateNameField => (
                panel_text("p0665").to_owned(),
                "text_field",
                crate::template_name_layout(self.sidebar_width, self.width, self.height).field,
            ),
            ClickTarget::TemplateDialogCard => {
                let area = match self.template_dialog.as_ref() {
                    Some(TemplateDialog::Choosing { first_visible, .. }) => {
                        crate::template_chooser_layout(
                            self.sidebar_width,
                            self.width,
                            self.height,
                            *first_visible,
                            self.templates.len(),
                        )
                        .card
                    }
                    Some(TemplateDialog::Naming { .. }) => {
                        crate::template_name_layout(self.sidebar_width, self.width, self.height)
                            .card
                    }
                    None => fallback(),
                };
                (panel_text("p1601").to_owned(), "dialog", area)
            }
            ClickTarget::RetryTemplateMessage => (
                panel_text("p1602").to_owned(),
                "button",
                crate::template_chooser_layout(
                    self.sidebar_width,
                    self.width,
                    self.height,
                    0,
                    self.templates.len(),
                )
                .retry(),
            ),
            ClickTarget::SaveTemplate => (
                panel_text("p1603").to_owned(),
                "button",
                crate::template_name_layout(self.sidebar_width, self.width, self.height).save,
            ),
            ClickTarget::UseTemplate(index) | ClickTarget::DeleteTemplate(index) => {
                let first_visible = match self.template_dialog.as_ref() {
                    Some(TemplateDialog::Choosing { first_visible, .. }) => *first_visible,
                    _ => 0,
                };
                let layout = crate::template_chooser_layout(
                    self.sidebar_width,
                    self.width,
                    self.height,
                    first_visible,
                    self.templates.len(),
                );
                let row = layout
                    .rows
                    .into_iter()
                    .find(|(candidate, _, _)| *candidate == index);
                if matches!(target, ClickTarget::DeleteTemplate(_)) {
                    (
                        panel_text("p1604").to_owned(),
                        "button",
                        row.map_or_else(fallback, |(_, _, delete)| delete),
                    )
                } else {
                    (
                        self.templates
                            .get(index)
                            .map_or_else(|| panel_text("p1605").to_owned(), |entry| entry.name.clone()),
                        "list_item",
                        row.map_or_else(fallback, |(_, area, _)| area),
                    )
                }
            }
            ClickTarget::CloseTemplateDialog => {
                let area = match self.template_dialog.as_ref() {
                    Some(TemplateDialog::Choosing { first_visible, .. }) => {
                        crate::template_chooser_layout(
                            self.sidebar_width,
                            self.width,
                            self.height,
                            *first_visible,
                            self.templates.len(),
                        )
                        .close
                    }
                    Some(TemplateDialog::Naming { .. }) => {
                        crate::template_name_layout(self.sidebar_width, self.width, self.height)
                            .close
                    }
                    None => fallback(),
                };
                (panel_text("p0295").to_owned(), "button", area)
            }
            ClickTarget::TemplateMessageField => (
                panel_text("p0666").to_owned(),
                "text_field",
                self.template_message_layout()
                    .map_or_else(fallback, |layout| layout.pane),
            ),
            ClickTarget::DismissTemplateDialog => (
                panel_text("p1606").to_owned(),
                "dismiss_area",
                Area {
                    x: self.sidebar_width.min(width - 1),
                    y: 0,
                    width: width.saturating_sub(self.sidebar_width).max(1),
                    height,
                },
            ),
            ClickTarget::HandTurn(model) => {
                let area = handover_layout(
                    self.sidebar_width,
                    width,
                    height,
                    self.field_rows(),
                    &self.shown_handover_models().unwrap_or_default(),
                )
                .into_iter()
                .find(|(candidate, _)| *candidate == model)
                .map(|(_, area)| area)
                .unwrap_or_else(fallback);
                (format!("Hand turn to {}", model.label()), "button", area)
            }
            ClickTarget::PreparedFleet(control) => (
                match control {
                    PreparedControl::Step { .. } => panel_text("p1607"),
                    PreparedControl::Account { .. } => panel_text("p1608"),
                    PreparedControl::Start => panel_text("prepared.start.label"),
                    PreparedControl::AddModel => panel_text("p1609"),
                }
                .to_owned(),
                match control {
                    PreparedControl::Step { .. } => "stepper",
                    PreparedControl::Account { .. } => "combobox",
                    PreparedControl::Start | PreparedControl::AddModel => "button",
                },
                self.prepared_fleet_control(control)
                    .map_or_else(fallback, |control| control.shown),
            ),
            ClickTarget::ToggleProviderActivity(key) => (
                "Show or hide provider activity".to_owned(),
                "button",
                self.provider_activity_toggle_control(key)
                    .map_or_else(fallback, |control| control.shown),
            ),
            ClickTarget::PlanCardFold => (
                panel_text("p1610").to_owned(),
                "button",
                self.plan_card_fold_control()
                    .map_or_else(fallback, |control| control.shown),
            ),
            ClickTarget::Candidate(action) => (
                action.label().to_owned(),
                "button",
                header_action_area(self.sidebar_width, self.width),
            ),
            ClickTarget::CandidateAdvisory => (
                crate::localization::text("App size warning").to_owned(),
                "button",
                header_candidate_advisory_area(self.sidebar_width, self.width),
            ),
            ClickTarget::CandidateAdvisoryCard => {
                let area = self
                    .active_candidate_advisory()
                    .map(|detail| {
                        candidate_advisory_card_layout(
                            self.question_screen_area(header_action_area(self.sidebar_width, self.width)),
                            &self.font,
                            self.width,
                            self.height,
                            detail,
                        )
                        .0
                    })
                    .unwrap_or_else(fallback);
                (crate::localization::text("App size warning details").to_owned(), "dialog", area)
            }
            ClickTarget::BlockedTry => (
                CandidateAction::Try.label().to_owned(),
                "button",
                header_action_area(self.sidebar_width, self.width),
            ),
            ClickTarget::StopAgent => {
                let action = self.active_candidate_control_is_visible();
                (
                    crate::localization::text("Stop").to_owned(),
                    "button",
                    header_stop_area(self.sidebar_width, self.width, action),
                )
            }
            ClickTarget::StopBackgroundTasks => (
                BACKGROUND_TASKS_STOP_LABEL.to_owned(),
                "button",
                self.background_tasks_stop_control()
                    .map_or_else(fallback, |control| control.shown),
            ),
            ClickTarget::OpenWorktree => (
                crate::localization::text("Worktree path").to_owned(),
                "link",
                self.header_worktree_link_layout(),
            ),
            ClickTarget::OpenChangedFiles => {
                let action = self.active_candidate_control_is_visible();
                let stop = self.header_stop_is_offered();
                (
                    crate::localization::text("Changes").to_owned(),
                    "button",
                    header_changes_area(self.sidebar_width, self.width, action, stop),
                )
            }
            ClickTarget::TakeOver => {
                let action = self.active_candidate_control_is_visible();
                let stop = self.header_stop_is_offered();
                (
                    crate::localization::text("Take Over...").to_owned(),
                    "button",
                    header_takeover_area(self.sidebar_width, self.width, action, stop),
                )
            }
            ClickTarget::TakeoverControl(action) => {
                let area = self
                    .active_entry()
                    .and_then(|entry| entry.shared.window_control.as_ref())
                    .and_then(|state| {
                        takeover_buttons(self.width, self.height, state)
                            .into_iter()
                            .find(|(candidate, _)| *candidate == action)
                            .map(|(_, area)| area)
                    })
                    .unwrap_or_else(|| takeover_panel_area(self.width, self.height));
                (action.label().to_owned(), "button", area)
            }
            ClickTarget::VmControl => {
                let action = self.active_candidate_control_is_visible();
                let stop = self.header_stop_is_offered();
                (
                    self.vm_control_view()
                        .map_or_else(|| crate::localization::text("VM").to_owned(), |view| view.label),
                    "button",
                    header_vm_area(
                        self.sidebar_width,
                        self.width,
                        action,
                        stop,
                        self.changes_control_is_offered(),
                    ),
                )
            }
            ClickTarget::WatchVm => {
                let action = self.active_candidate_control_is_visible();
                let stop = self.header_stop_is_offered();
                (
                    crate::localization::text("Watch VM").to_owned(),
                    "button",
                    header_watch_vm_area(
                        self.sidebar_width,
                        self.width,
                        action,
                        stop,
                        self.changes_control_is_offered(),
                    ),
                )
            }
            ClickTarget::PictureViewerCard => (
                "Full picture".to_owned(),
                "image",
                picture_viewer_layout(self.sidebar_width, self.width, self.height).card,
            ),
            ClickTarget::ChangedFile(position) => {
                let area = self.active_changed_files().and_then(|panel| {
                    let layout = self.changed_files_card_layout();
                    let row = position.checked_sub(panel.scroll)?;
                    (row < layout.visible_rows() && position < panel.files.len())
                        .then(|| layout.row_area(row))
                });
                (
                    "Changed file".to_owned(),
                    "list_item",
                    area.unwrap_or_else(fallback),
                )
            }
            // The card's own text where it is not a row. Naming which line of
            // it the pointer is on is what an inspection of the heading or of
            // the line under it is worth.
            ClickTarget::ChangedFilesText => {
                let layout = self.changed_files_card_layout();
                let found = self.active_changed_files().map(|panel| {
                    let drawn = changed_files_drawn_lines(&self.font, layout, panel);
                    let below = drawn.last().map_or(layout.card.y, |line| {
                        line.band.y.saturating_add(line.band.height)
                    });
                    (
                        changed_files_line_at(&drawn, position.1, false)
                            .map(|line| (line.index, line.band)),
                        below,
                    )
                });
                match found {
                    Some((Some((0, band)), _)) => {
                        ("Changed files heading".to_owned(), "text", band)
                    }
                    Some((Some((_, band)), _)) => {
                        ("What the list is against".to_owned(), "text", band)
                    }
                    // Below the last row the card is showing nothing, which is
                    // the space a sweep down the list runs out into.
                    Some((None, below)) => (
                        "Below the changed files".to_owned(),
                        "text",
                        Area {
                            x: layout.card.x,
                            y: below,
                            width: layout.card.width,
                            height: (layout.card.y + layout.card.height - below).max(1),
                        },
                    ),
                    None => ("Changed files".to_owned(), "dialog", layout.card),
                }
            }
            // Report the content-column shade box for `CloseChangedFiles` rather than the card box,
            // because dismiss presses land on the shade outside the card.
            ClickTarget::CloseChangedFiles => (
                "Close changed files".to_owned(),
                "button",
                Area {
                    x: self.sidebar_width.min(width - 1),
                    y: 0,
                    width: width.saturating_sub(self.sidebar_width).max(1),
                    height,
                },
            ),
            ClickTarget::ClosePictureViewer => (
                "Close picture".to_owned(),
                "button",
                Area {
                    x: self.sidebar_width.min(width - 1),
                    y: 0,
                    width: width.saturating_sub(self.sidebar_width).max(1),
                    height,
                },
            ),

            ClickTarget::WindowControl(control) => (
                match control {
                    WindowControl::Minimize => crate::localization::text("Minimize"),
                    WindowControl::Maximize if self.maximized => crate::localization::text("Restore"),
                    WindowControl::Maximize => crate::localization::text("Maximize"),
                    WindowControl::Close => crate::localization::text("Close"),
                }
                .to_owned(),
                "window_control",
                window_control_area(self.width, control),
            ),
            ClickTarget::AttentionBadge => (
                // The quiet sign is the switch alone: nothing is waiting
                // behind it, and calling it what the warning is called would
                // send a reader looking for a chat that does not exist.
                match self.attention_shown().1 {
                    0 if self.attention_silence_now().silenced() => {
                        crate::localization::text("Attention silenced").to_owned()
                    }
                    0 => crate::localization::text("No chats waiting").to_owned(),
                    waiting => {
                        format!("{}: {waiting}", crate::localization::text("Chats waiting"))
                    }
                },
                "button",
                attention_press_area(self.width),
            ),
            ClickTarget::MessageField => (
                "Message field".to_owned(),
                "text_field",
                message_field_area(self.sidebar_width, width, height, self.field_rows()),
            ),
            ClickTarget::Transcript => {
                let measured = self.conversation_geometry();
                let (top, bottom) = transcript_band(
                    self.question_transcript_height_in(&measured),
                    measured.top,
                    measured.mixed,
                    measured.field_rows,
                );
                (
                    "Conversation transcript".to_owned(),
                    "document",
                    Area {
                        x: self.sidebar_width,
                        y: top,
                        // A press in the gutter right of the text still lands
                        // on the conversation.
                        width: width.saturating_sub(self.sidebar_width).max(1),
                        height: bottom.saturating_sub(top).max(1),
                    },
                )
            }
            ClickTarget::TranscriptLink(kind) => (
                match kind {
                    markdown::LinkKind::Source => "File link",
                    markdown::LinkKind::Chat => "Chat link",
                    markdown::LinkKind::Wishlist => "Wishlist entry link",
                    markdown::LinkKind::Web => panel_text("p1568"),
                }
                .to_owned(),
                "link",
                fallback(),
            ),
            ClickTarget::TranscriptCode(code) => (
                panel_text(if code.control {
                    "transcript.copy_code"
                } else {
                    "transcript.code_block"
                })
                .to_owned(),
                if code.control { "button" } else { "document" },
                if code.control {
                    self.transcript_code_control(code).unwrap_or_else(fallback)
                } else {
                    fallback()
                },
            ),
            ClickTarget::OpenMessage(block) => (
                "Open message in a reading window".to_owned(),
                "button",
                self.open_message_control(block)
                    .map_or_else(fallback, |control| control.shown),
            ),
            ClickTarget::DeleteQueued(block) => (
                "Delete this queued message".to_owned(),
                "button",
                self.queued_delete_control(block)
                    .map_or_else(fallback, |control| control.shown),
            ),
            ClickTarget::EditPrepared(_) | ClickTarget::DeletePrepared(_) => (
                panel_text(if matches!(target, ClickTarget::EditPrepared(_)) {
                    "prepared.edit.label"
                } else {
                    "prepared.delete.label"
                })
                .to_owned(),
                "button",
                self.prepared_message_control(target)
                    .map_or_else(fallback, |control| control.shown),
            ),
            ClickTarget::TranscriptInlay(key) => self
                .transcript_inlay_widget(key)
                .unwrap_or_else(|| ("Attached item".to_owned(), "image", fallback())),
            ClickTarget::TranscriptPicture(key) => self
                .transcript_inlay_widget(key)
                .map(|(_, _, area)| ("Open picture".to_owned(), "button", area))
                .unwrap_or_else(|| ("Open picture".to_owned(), "button", fallback())),
            ClickTarget::TranscriptJump(end) => (
                end.label().to_owned(),
                "button",
                self.transcript_jumps()
                    .into_iter()
                    .find(|(candidate, _)| *candidate == end)
                    .and_then(|(_, area)| area)
                    .unwrap_or_else(fallback),
            ),
            ClickTarget::TranscriptMark(block) => {
                let marks = self.transcript_marks_of_open_chat();
                let mark = marks.iter().find(|mark| mark.block == block);
                (
                    mark.map_or(TranscriptMarkKind::Written, |mark| mark.kind)
                        .label()
                        .to_owned(),
                    "button",
                    crate::transcript_mark_press_area(&marks, self.sidebar_width, block)
                        .unwrap_or_else(fallback),
                )
            }
            ClickTarget::FindField => (
                panel_text("find.placeholder").to_owned(),
                "text_field",
                find_bar_layout(self.sidebar_width, width, self.find_bar_top()).field,
            ),
            ClickTarget::FindControl(control) => (
                control.label().to_owned(),
                "button",
                find_bar_layout(self.sidebar_width, width, self.find_bar_top())
                    .control(control)
                    .unwrap_or_else(fallback),
            ),
            ClickTarget::Scrollbar(band) => (
                crate::localization::text("Scrollbar").to_owned(),
                "scrollbar",
                self.scrollbar(band)
                    .map_or_else(fallback, Scrollbar::grip_area),
            ),
            ClickTarget::SidebarDivider => (
                crate::localization::text("Sidebar divider").to_owned(),
                "separator",
                sidebar_divider_band(self.sidebar_width, self.height),
            ),
            ClickTarget::MessageFieldEdge => (
                "Message field top edge".to_owned(),
                "separator",
                message_field_edge_band(
                    self.sidebar_width,
                    width,
                    height,
                    self.field_rows(),
                    self.active_chat_is_mixed(),
                ),
            ),
        };
        let area = if (Self::question_header_target(target) && target != ClickTarget::PointAtWidget)
            || (Self::plain_transcript_target(target)
                && self.question_viewport().is_some_and(|layout| layout.plain))
        {
            self.question_screen_area(area)
        } else {
            area
        };
        let area = if Self::plain_transcript_target(target)
            || target == ClickTarget::Scrollbar(ScrollBand::Transcript)
        {
            self.shown_in_plain_viewport(area)
        } else {
            area
        };
        (label, kind, area)
    }

    fn shown_in_plain_viewport(&self, area: Area) -> Area {
        self.question_viewport()
            .filter(|layout| layout.plain)
            .map_or(area, |layout| {
                let top = area.y.max(layout.viewport.y);
                let bottom = (area.y + area.height).min(layout.viewport.y + layout.viewport.height);
                let left = area.x.max(layout.viewport.x);
                let right = (area.x + area.width).min(layout.viewport.x + layout.viewport.width);
                Area {
                    x: left,
                    y: top,
                    width: (right - left).max(0),
                    height: (bottom - top).max(0),
                }
            })
    }

    /// Smaller painted box for controls whose hit area (`widget_target_geometry`) is larger—used
    /// for hover lift and keyboard rings—or `None` when painted and hit areas match.
    pub(super) fn painted_control_area(&self, target: ClickTarget) -> Option<Area> {
        match target {
            ClickTarget::Chat(index) => self.painted_chat_row_area(index),
            ClickTarget::TranscriptMark(block) => {
                let mark = self
                    .transcript_marks_of_open_chat()
                    .into_iter()
                    .find(|mark| mark.block == block)?;
                let area = transcript_mark_area(self.sidebar_width, mark, true);
                let area = if self.question_viewport().is_some_and(|layout| layout.plain) {
                    self.question_screen_area(area)
                } else {
                    area
                };
                Some(self.shown_in_plain_viewport(area))
            }
            _ => None,
        }
    }

    pub(crate) fn question_header_target(target: ClickTarget) -> bool {
        matches!(
            target,
            ClickTarget::PointAtWidget
                | ClickTarget::TakeOver
                | ClickTarget::StopAgent
                | ClickTarget::Candidate(_)
                | ClickTarget::BlockedTry
                | ClickTarget::CandidateAdvisory
                | ClickTarget::VmControl
                | ClickTarget::WatchVm
                | ClickTarget::OpenChangedFiles
                | ClickTarget::ChatSettings
                | ClickTarget::OpenWorktree
                | ClickTarget::RestartSeedDesk
                | ClickTarget::BlockedRestart
                | ClickTarget::PlanCardFold
                | ClickTarget::FindField
                | ClickTarget::FindControl(_)
        )
    }

    pub(crate) fn plain_transcript_target(target: ClickTarget) -> bool {
        matches!(
            target,
            ClickTarget::Transcript
                | ClickTarget::TranscriptLink(_)
                | ClickTarget::TranscriptCode(_)
                | ClickTarget::TranscriptInlay(_)
                | ClickTarget::TranscriptPicture(_)
                | ClickTarget::TranscriptJump(_)
                | ClickTarget::TranscriptMark(_)
                | ClickTarget::OpenMessage(_)
                | ClickTarget::DeleteQueued(_)
                | ClickTarget::EditPrepared(_)
                | ClickTarget::DeletePrepared(_)
                | ClickTarget::SaveFirstMessageAsTemplate
                | ClickTarget::OpenTemplatePicker
                | ClickTarget::PreparedFleet(_)
                | ClickTarget::ToggleProviderActivity(_)
                | ClickTarget::StopBackgroundTasks
        )
    }

    /// Provides distinct compiler source locations per native leaf for widget inspection, avoiding
    /// a single generic helper that would tag every widget with one shared draw/action location.
    pub(super) fn widget_target_source(target: ClickTarget) -> WidgetSource {
        match target {
            ClickTarget::HarnessWishlist
            | ClickTarget::Wishlist(_)
            | ClickTarget::TestJobs
            | ClickTarget::TestJobsAction(_)
            | ClickTarget::ChatSearch(_)
            | ClickTarget::WishlistText
            | ClickTarget::WishlistMenu(_)
            | ClickTarget::CloseWishlistMenu => widget_source!(Definition),
            ClickTarget::Question(_) => widget_source!(Definition),
            ClickTarget::PointAtWidget => header_point_source(),
            ClickTarget::HeaderActions | ClickTarget::HeaderActionsPanel => {
                crate::header_toggle_source()
            }
            ClickTarget::RestartSeedDesk => header_restart_source(),
            ClickTarget::ReviewDiagnostic => widget_source!(Definition),
            ClickTarget::ShareDiagnostic => widget_source!(Definition),
            ClickTarget::DenyDiagnostic => widget_source!(Definition),
            ClickTarget::StartSoak => widget_source!(Definition),
            ClickTarget::OpenFlakeGate => widget_source!(Definition),
            ClickTarget::CloseFlakeGate => widget_source!(Definition),
            ClickTarget::FlakeGateCard => widget_source!(Definition),
            ClickTarget::FlakeSignOff(_) => widget_source!(Definition),
            ClickTarget::FlakeSignOffAll => widget_source!(Definition),
            ClickTarget::FlakeSignOffOnePass => widget_source!(Definition),
            ClickTarget::ConfirmFlakeSignOff => widget_source!(Definition),
            ClickTarget::CancelFlakeSignOff => widget_source!(Definition),
            ClickTarget::FlakeSignOffCard => widget_source!(Definition),
            ClickTarget::DenySoak => widget_source!(Definition),
            ClickTarget::CreatePreparedChat => widget_source!(Definition),
            ClickTarget::CancelPreparedChat => widget_source!(Definition),
            ClickTarget::NewChat => widget_source!(Definition),
            ClickTarget::SetUpProvider => widget_source!(Definition),
            ClickTarget::NewApp => widget_source!(Definition),
            ClickTarget::ReviewPrButton => widget_source!(Definition),
            ClickTarget::ReviewPr(_) => widget_source!(Definition),
            ClickTarget::QuarantineDetails => widget_source!(Definition),
            ClickTarget::QuarantineApprove => widget_source!(Definition),
            ClickTarget::MergeManager => widget_source!(Definition),
            ClickTarget::FlakeHuntRow => widget_source!(Definition),
            ClickTarget::FlakeHunt(_) => widget_source!(Definition),
            ClickTarget::ReleaseGate(_) => widget_source!(Definition),
            ClickTarget::ReleaseGateRow => widget_source!(Definition),
            ClickTarget::ArchiveToggle => widget_source!(Definition),
            ClickTarget::ArchiveWorkspaceFilter => widget_source!(Definition),
            ClickTarget::Chat(_) => widget_source!(Definition),
            ClickTarget::ChatPane(_) => widget_source!(Definition),
            ClickTarget::PaneOpenMessage { .. } => widget_source!(Definition),
            ClickTarget::PaneBody => widget_source!(Definition),
            ClickTarget::ArchiveChat(_) => widget_source!(Definition),
            ClickTarget::UnarchiveChat(_) => widget_source!(Definition),
            ClickTarget::ConfirmArchive => widget_source!(Definition),
            ClickTarget::AllowPathWriting => widget_source!(Definition),
            ClickTarget::DeclineWindowQuestion => widget_source!(Definition),
            ClickTarget::WindowQuestionCard => widget_source!(Definition),
            ClickTarget::DismissWindowQuestion => widget_source!(Definition),
            ClickTarget::ChatMenu(_) => widget_source!(Definition),
            ClickTarget::CloseChatMenu => widget_source!(Definition),
            ClickTarget::ManagerEvent(_) => widget_source!(Definition),
            ClickTarget::ShowUnexpectedRepairDiff => widget_source!(Definition),
            ClickTarget::AcceptUnexpectedRepair => widget_source!(Definition),
            ClickTarget::OpenMergeRepairChat => widget_source!(Definition),
            ClickTarget::ApproveDependencyRelease(_) => widget_source!(Definition),
            ClickTarget::DeclineDependencyLanding => widget_source!(Definition),
            ClickTarget::StopManagerValidation => widget_source!(Definition),
            ClickTarget::CloseManagerEvent => widget_source!(Definition),
            ClickTarget::ManagerEntryText => widget_source!(Definition),
            ClickTarget::SettingsAddMount => widget_source!(Definition),
            ClickTarget::SettingsRemoveMount(_) => widget_source!(Definition),
            ClickTarget::SettingsPathField => widget_source!(Definition),
            ClickTarget::SettingsMountPaths => widget_source!(Definition),
            ClickTarget::SettingsCpuTarget => widget_source!(Definition),
            ClickTarget::SettingsCpuTargetDefault => widget_source!(Definition),
            ClickTarget::SettingsSwitch(_) => widget_source!(Definition),
            ClickTarget::SettingsStep(..) => widget_source!(Definition),
            ClickTarget::SettingsGeneralPage => widget_source!(Definition),
            ClickTarget::SettingsProvidersPage => widget_source!(Definition),
            ClickTarget::SettingsProvider(_) => widget_source!(Definition),
            ClickTarget::SettingsProviderPath(_) => widget_source!(Definition),
            ClickTarget::SettingsSaveProviderPath(_) => widget_source!(Definition),
            ClickTarget::SettingsGitIdentityField(_) => widget_source!(Definition),
            ClickTarget::SettingsSaveGitIdentity => widget_source!(Definition),
            ClickTarget::SettingsUsagePolling(_) => widget_source!(Definition),
            ClickTarget::SettingsAccount(..) => widget_source!(Definition),
            ClickTarget::SettingsAccountName(..) => widget_source!(Definition),
            ClickTarget::SettingsAccountCode(_) => widget_source!(Definition),
            ClickTarget::BlockedAddAccount(_) => widget_source!(Definition),
            ClickTarget::SettingsProviderPageLink(_) => widget_source!(Definition),
            ClickTarget::SettingsStoragePage => widget_source!(Definition),
            ClickTarget::SettingsBackupPage => widget_source!(Definition),
            ClickTarget::SettingsStartBackup => widget_source!(Definition),
            ClickTarget::OpenRecoveryRecord(_) | ClickTarget::DiscardRecoveryRecord(_) => {
                widget_source!(Definition)
            }
            ClickTarget::SettingsShowBackup => widget_source!(Definition),
            ClickTarget::SettingsAddStorage => widget_source!(Definition),
            ClickTarget::SettingsRemoveStorage(_) => widget_source!(Definition),
            ClickTarget::SettingsStoragePathField => widget_source!(Definition),
            ClickTarget::SettingsServer(_) => widget_source!(Definition),
            ClickTarget::ChooseAgent(_) => widget_source!(Definition),
            ClickTarget::ChooseMixed => widget_source!(Definition),
            ClickTarget::NewAppLocation => widget_source!(Definition),
            ClickTarget::NewAppLocationItem(_) | ClickTarget::CloseNewAppLocations => {
                widget_source!(Definition)
            }
            ClickTarget::PickerPiModelToggle
            | ClickTarget::PickerPiModelChoice(_)
            | ClickTarget::ClosePickerPiModels => widget_source!(Definition),
            ClickTarget::NewAppTitleField => widget_source!(Definition),
            ClickTarget::NewAppDescriptionField => widget_source!(Definition),
            ClickTarget::NewAppInteractive => widget_source!(Definition),
            ClickTarget::CreateApp => widget_source!(Definition),
            ClickTarget::CancelPicker => widget_source!(Definition),
            ClickTarget::SaveFirstMessageAsTemplate => widget_source!(Definition),
            ClickTarget::OpenTemplatePicker => widget_source!(Definition),
            ClickTarget::TemplateNameField => widget_source!(Definition),
            ClickTarget::TemplateDialogCard => widget_source!(Definition),
            ClickTarget::SaveTemplate => widget_source!(Definition),
            ClickTarget::RetryTemplateMessage => widget_source!(Definition),
            ClickTarget::UseTemplate(_) => widget_source!(Definition),
            ClickTarget::DeleteTemplate(_) => widget_source!(Definition),
            ClickTarget::CloseTemplateDialog => widget_source!(Definition),
            ClickTarget::DismissTemplateDialog => widget_source!(Definition),
            ClickTarget::TemplateMessageField => widget_source!(Definition),
            ClickTarget::HandTurn(_) => widget_source!(Definition),
            ClickTarget::PreparedFleet(_) => widget_source!(Definition),
            ClickTarget::ToggleProviderActivity(_) => widget_source!(Definition),
            ClickTarget::PlanCardFold => widget_source!(Definition),
            ClickTarget::Candidate(_) => widget_source!(Definition),
            ClickTarget::CandidateAdvisory | ClickTarget::CandidateAdvisoryCard => {
                widget_source!(Definition)
            }
            ClickTarget::BlockedTry | ClickTarget::BlockedRestart => widget_source!(Definition),
            ClickTarget::StopAgent => widget_source!(Definition),
            ClickTarget::StopBackgroundTasks => widget_source!(Definition),
            ClickTarget::OpenWorktree => widget_source!(Definition),
            ClickTarget::OpenChangedFiles
            | ClickTarget::VmControl
            | ClickTarget::TakeOver
            | ClickTarget::TakeoverControl(_) => {
                widget_source!(Definition)
            }
            ClickTarget::WatchVm => widget_source!(Definition),
            ClickTarget::PictureViewerCard => widget_source!(Definition),
            ClickTarget::ClosePictureViewer => widget_source!(Definition),
            ClickTarget::PictureMenu(_) | ClickTarget::ClosePictureMenu => {
                widget_source!(Definition)
            }
            ClickTarget::HandoverMenu(_) | ClickTarget::CloseHandoverMenu => {
                widget_source!(Definition)
            }
            ClickTarget::TextMenu(_) | ClickTarget::CloseTextMenu => {
                widget_source!(Definition)
            }
            ClickTarget::UsageMenu(_) | ClickTarget::CloseUsageMenu => {
                widget_source!(Definition)
            }
            ClickTarget::ChatSettings
            | ClickTarget::SubagentLimitChoice(_)
            | ClickTarget::CoordinatorSwitch
            | ClickTarget::InheritSubagentLimits
            | ClickTarget::KeepGoingSwitch
            | ClickTarget::ChangeKeepGoingGoal
            | ClickTarget::AddChatPath
            | ClickTarget::ChatPathAccess(_)
            | ClickTarget::RemoveChatPath(_)
            | ClickTarget::KeepGoing(_)
            | ClickTarget::CoordinatorModel(_)
            | ClickTarget::PiModelToggle
            | ClickTarget::PiModelChoice(_)
            | ClickTarget::ChatSettingsCard
            | ClickTarget::CloseChatSettingsMenu
            | ClickTarget::CloseChatSettingsPiModels
            | ClickTarget::AccountMenu(_)
            | ClickTarget::CloseAccountMenu => {
                widget_source!(Definition)
            }
            ClickTarget::ChangedFile(_) => widget_source!(Definition),
            ClickTarget::PlanCardRow(_) => widget_source!(Definition),
            ClickTarget::PlanCardChat(_) => widget_source!(Definition),
            ClickTarget::PlanCardText => widget_source!(Definition),
            ClickTarget::PlanView(_) => widget_source!(Definition),
            ClickTarget::ChangedFilesText => widget_source!(Definition),
            ClickTarget::CloseChangedFiles => widget_source!(Definition),
            ClickTarget::WindowControl(_) => widget_source!(Definition),
            ClickTarget::AttentionBadge => widget_source!(Definition),
            ClickTarget::MessageField => widget_source!(Definition),
            ClickTarget::TranscriptLink(_) => widget_source!(Definition),
            ClickTarget::TranscriptCode(_) => widget_source!(Definition),
            ClickTarget::OpenMessage(_) => widget_source!(Definition),
            ClickTarget::DeleteQueued(_) => widget_source!(Definition),
            ClickTarget::EditPrepared(_) => widget_source!(Definition),
            ClickTarget::DeletePrepared(_) => widget_source!(Definition),
            ClickTarget::TranscriptInlay(_) => widget_source!(Definition),
            ClickTarget::TranscriptPicture(_) => widget_source!(Definition),
            ClickTarget::TranscriptJump(_) => widget_source!(Definition),
            ClickTarget::TranscriptMark(_) => widget_source!(Definition),
            ClickTarget::FindField => widget_source!(Definition),
            ClickTarget::FindControl(_) => widget_source!(Definition),
            ClickTarget::Transcript => widget_source!(Definition),
            ClickTarget::Scrollbar(_) => widget_source!(Definition),
            ClickTarget::SidebarDivider => widget_source!(Definition),
            ClickTarget::MessageFieldEdge => widget_source!(Definition),
        }
    }

    pub(crate) fn click_target(&self, position: (f64, f64)) -> Option<ClickTarget> {
        let _operation = self.operation_span(Operation::HitTest);
        self.resolve_click_target(position)
    }

    /// The same hit test without recording it as an operation of its own, for
    /// a caller that asks on the window's behalf rather than the pointer's.
    pub(super) fn resolve_click_target(&self, position: (f64, f64)) -> Option<ClickTarget> {
        let _appearance = self.card_appearance();
        // Most of the targets below measure the conversation from where the
        // open chat's plan card ends, and with the card held they share one.
        let _card = self.hold_plan_card();
        self.resolve_click_target_in(position, &self.conversation_geometry())
    }

    fn resolve_click_target_in(
        &self,
        position: (f64, f64),
        measured: &ConversationGeometry,
    ) -> Option<ClickTarget> {
        let target = self.resolve_click_target_unclipped(position, measured)?;
        // A narrow header's panel stands over a scrolled band, not in it.
        if self.is_header_overlay_target(target) {
            return Some(target);
        }
        if let Some(layout) = measured.viewport.filter(|layout| layout.extra > 0) {
            if Self::question_header_target(target)
                || matches!(target, ClickTarget::Question(control) if control != QuestionControl::Field && control != QuestionControl::Inert)
                || (layout.plain && Self::plain_transcript_target(target))
            {
                let (_, _, area) = self.widget_target_geometry(
                    target,
                    position,
                    self.width as i32,
                    self.height as i32,
                );
                if area.width > 1 && area.height > 1 && !layout.whole(area) {
                    return None;
                }
            }
        }
        if let Some(layout) = self.content_viewport() {
            let (_, _, area) = self.widget_target_geometry(
                target,
                position,
                self.width as i32,
                self.height as i32,
            );
            if area.x >= self.sidebar_width
                && !matches!(
                    target,
                    ClickTarget::WindowControl(_)
                        | ClickTarget::AttentionBadge
                        | ClickTarget::Scrollbar(ScrollBand::ContentSurface)
                )
                && !self.card_stands()
                && !layout.whole(area)
            {
                return None;
            }
        }
        Some(target)
    }

    fn resolve_click_target_unclipped(
        &self,
        position: (f64, f64),
        measured: &ConversationGeometry,
    ) -> Option<ClickTarget> {
        // The window controls and source inspector stay reachable above every
        // in-window menu. In particular, starting an inspection must leave a
        // menu standing so its rows can themselves be pointed at.
        if let Some(control) = window_control_at(position, self.width) {
            return Some(ClickTarget::WindowControl(control));
        }
        // A VM viewer contains a picture, status text, and no controls beyond
        // those of its own window. In particular, a press in the picture never
        // falls through to any of the Mutator controls this process also knows.
        if self.vm_screen_window.is_some() {
            return None;
        }
        // The attention sign stays reachable above every card and menu: a chat waiting for its human is not something an open menu or a
        // modal picker may put out of reach.
        if attention_press_area(self.width).contains(position.0, position.1) {
            return Some(ClickTarget::AttentionBadge);
        }
        // The diagnostic, soak, sign-off and Prepare-chat cards share one
        // place; `selected_approval_card` lets at most one of the blocks
        // below answer, the same one painting drew.
        if self.active_pending_diagnostic().is_some() {
            let layout = diagnostic_consent_layout(self.width, self.height);
            return if layout.review.contains(position.0, position.1) {
                Some(ClickTarget::ReviewDiagnostic)
            } else if layout.share.contains(position.0, position.1)
                && self.active_diagnostic_consent_is_presented()
            {
                Some(ClickTarget::ShareDiagnostic)
            } else if layout.deny.contains(position.0, position.1) {
                Some(ClickTarget::DenyDiagnostic)
            } else {
                None
            };
        }
        if self.pending_flake_sign_off.is_some() {
            if self
                .scrollbar(ScrollBand::FlakeSignOff)
                .is_some_and(|bar| bar.press(position).is_some())
            {
                return Some(ClickTarget::Scrollbar(ScrollBand::FlakeSignOff));
            }
            let target = flake_sign_off_target(position, self.width, self.height);
            // Signing off needs a card that has actually been on screen; the
            // press otherwise keeps itself and decides nothing.
            return Some(
                if target == ClickTarget::ConfirmFlakeSignOff && !self.flake_sign_off_is_presented()
                {
                    ClickTarget::FlakeSignOffCard
                } else {
                    target
                },
            );
        }
        if self.active_pending_soak().is_some() {
            let layout = soak_consent_layout(self.width, self.height);
            return if layout.start.contains(position.0, position.1)
                && self.active_soak_consent_is_presented()
            {
                Some(ClickTarget::StartSoak)
            } else if layout.deny.contains(position.0, position.1) {
                Some(ClickTarget::DenySoak)
            } else {
                None
            };
        }
        if self.active_pending_prepared_chat().is_some() {
            if self
                .scrollbar(ScrollBand::PreparedChat)
                .is_some_and(|bar| bar.press(position).is_some())
            {
                return Some(ClickTarget::Scrollbar(ScrollBand::PreparedChat));
            }
            let layout = prepared_chat_consent_layout(self.sidebar_width, self.width, self.height);
            return if layout.create.contains(position.0, position.1)
                && self.active_prepared_chat_consent_is_presented()
            {
                Some(ClickTarget::CreatePreparedChat)
            } else if layout.cancel.contains(position.0, position.1) {
                Some(ClickTarget::CancelPreparedChat)
            } else {
                // Prepare-chat consent is bound to its source row, so sidebar rows remain live to
                // open another source; row archive bands are treated as selection while a trusted
                // decision stands.
                match sidebar_slot_target(
                    position,
                    self.sidebar_width,
                    self.height,
                    self.sidebar_first_visible,
                    &self.sidebar_slots(),
                    self.archive_open,
                    self.usage.len(),
                    self.settings.maintainer_mode,
                ) {
                    Some(
                        ClickTarget::Chat(index)
                        | ClickTarget::ArchiveChat(index)
                        | ClickTarget::UnarchiveChat(index),
                    ) => Some(ClickTarget::Chat(index)),
                    _ => None,
                }
            };
        }
        // The archive question is the window's own popup and stands over
        // everything the window was showing when it was raised. It is asked
        // after the trusted cards because those are drawn over it, and a
        // press must reach whatever is on top; it never coexists with one for
        // long, because the reconciler gives the question up as soon as one
        // appears.
        if let Some(question) = self.window_question.as_ref() {
            if self
                .scrollbar(ScrollBand::WindowQuestion)
                .is_some_and(|bar| bar.press(position).is_some())
            {
                return Some(ClickTarget::Scrollbar(ScrollBand::WindowQuestion));
            }
            return Some(archive_confirmation_press(
                &self.font,
                question,
                position,
                self.width,
                self.height,
            ));
        }
        // The Review PR… card shades the whole window and keeps every press
        // made while it stands, so a form being filled in is never thrown
        // away by a press beside it.
        if let Some(dialog) = self.review_pr.as_ref() {
            return Some(crate::review_pr_target(
                &self.review_pr_layout(dialog),
                dialog,
                position,
            ));
        }
        // The Keep Going goal card shades the whole window as well, and a
        // press beside it puts it away rather than reaching what it covers.
        if let Some(layout) = self.keep_going_dialog_layout() {
            return Some(crate::keep_going_dialog_target(&layout, position));
        }
        // A narrow header's compact control, and its panel while open, stand
        // over the conversation, its question cards and its message field;
        // the cards and menus drawn over the panel are asked before it.
        if !self.card_stands() {
            if let Some(target) = self.collapsed_header_target(position, measured) {
                return Some(target);
            }
        }
        if let Some(target) = self.question_target_in(position, measured) {
            return Some(target);
        }
        if let Some(layout) = self.chat_settings_pi_model_list_layout() {
            return Some(match layout.row_at(position) {
                Some(index) => ClickTarget::PiModelChoice(index),
                None => ClickTarget::CloseChatSettingsPiModels,
            });
        }
        if let Some(menu) = self.active_chat_settings_menu() {
            let bar = crate::chat_settings_menu_layout(&menu, self.width, self.height).scrollbar;
            if bar.press(position).is_some() {
                return Some(ClickTarget::Scrollbar(ScrollBand::ChatSettings));
            }
            return Some(
                match crate::chat_settings_menu_target(&menu, position, self.width, self.height) {
                    Some(crate::ChatSettingsItem::SubagentLimit(choice)) => {
                        ClickTarget::SubagentLimitChoice(choice)
                    }
                    Some(crate::ChatSettingsItem::CoordinatorSwitch) => {
                        ClickTarget::CoordinatorSwitch
                    }
                    Some(crate::ChatSettingsItem::InheritSubagentLimits) => {
                        ClickTarget::InheritSubagentLimits
                    }
                    Some(crate::ChatSettingsItem::KeepGoingSwitch) => ClickTarget::KeepGoingSwitch,
                    Some(crate::ChatSettingsItem::ChangeKeepGoingGoal) => {
                        ClickTarget::ChangeKeepGoingGoal
                    }
                    Some(crate::ChatSettingsItem::AddPath) => ClickTarget::AddChatPath,
                    Some(crate::ChatSettingsItem::PathAccess(index)) => {
                        ClickTarget::ChatPathAccess(index)
                    }
                    Some(crate::ChatSettingsItem::RemovePath(index)) => {
                        ClickTarget::RemoveChatPath(index)
                    }
                    Some(crate::ChatSettingsItem::CoordinatorModel(choice)) => {
                        ClickTarget::CoordinatorModel(choice)
                    }
                    Some(crate::ChatSettingsItem::PiModelToggle) => ClickTarget::PiModelToggle,
                    None if crate::chat_settings_menu_contains(
                        &menu,
                        position,
                        self.width,
                        self.height,
                    ) =>
                    {
                        ClickTarget::ChatSettingsCard
                    }
                    None => ClickTarget::CloseChatSettingsMenu,
                },
            );
        }
        if let Some(layout) = measured.viewport.filter(|layout| layout.extra > 0) {
            if layout.scrollbar.press(position).is_some() {
                return Some(ClickTarget::Scrollbar(ScrollBand::QuestionUpper));
            }
        }
        if let Some(layout) = self.content_viewport() {
            if layout.scrollbar.press(position).is_some() {
                return Some(ClickTarget::Scrollbar(ScrollBand::ContentSurface));
            }
        }
        let header = &measured.header;
        let header_position = self.question_logical_position_in(position, measured.viewport);
        let controlled = !self.content_panel_open();
        if let Some(target) = restart_control_target(
            header_position,
            self.sidebar_width,
            self.width,
            self.restart_control_state(),
        ) {
            return Some(target);
        }
        if self.window_control_panel_is_open() {
            let state = self.active_entry()?.shared.window_control.as_ref()?;
            return takeover_buttons(self.width, self.height, state)
                .into_iter()
                .find(|(_, area)| {
                    area.contains(position.0, position.1) && self.window_control_is_presented()
                })
                .map(|(action, _)| ClickTarget::TakeoverControl(action));
        }
        if header
            .point()
            .contains(header_position.0, header_position.1)
            && !(self.active_flake_gate().is_some()
                && flake_gate_layout(self.sidebar_width, self.width, self.height)
                    .card
                    .contains(position.0, position.1))
        {
            return Some(ClickTarget::PointAtWidget);
        }
        // The whole plan stands over the content column as the Flake Gate
        // panel does: a press on it is its own, and one beside it puts it
        // away. The sidebar stays live.
        if self.active_plan_view().is_some() && position.0 >= f64::from(self.sidebar_width) {
            // Its scrollbar stands over the right edge of its text, so it is
            // asked before the text a press there would otherwise sweep.
            if self
                .scrollbar(ScrollBand::PlanView)
                .is_some_and(|bar| bar.press(position).is_some())
            {
                return Some(ClickTarget::Scrollbar(ScrollBand::PlanView));
            }
            if let Some(control) = self.plan_view_control(position) {
                return Some(ClickTarget::PlanView(control));
            }
        }
        if let Some((panel, gate)) = self.active_flake_gate() {
            if position.0 >= f64::from(self.sidebar_width) {
                if self
                    .scrollbar(ScrollBand::FlakeGate)
                    .is_some_and(|bar| bar.press(position).is_some())
                {
                    return Some(ClickTarget::Scrollbar(ScrollBand::FlakeGate));
                }
                return Some(flake_gate_target(
                    position,
                    self.sidebar_width,
                    self.width,
                    self.height,
                    gate,
                    panel,
                ));
            }
        }
        if controlled
            && self.active_entry().is_some()
            && self.takeover_is_offered()
            && header
                .takeover()
                .contains(header_position.0, header_position.1)
        {
            return Some(ClickTarget::TakeOver);
        }
        // Header controls (Changes, VM) belong to the chat header row and answer presses even under
        // the card they raised, so pressing them again dismisses it.
        if self.vm_control_is_offered()
            && header.vm().contains(header_position.0, header_position.1)
        {
            return Some(ClickTarget::VmControl);
        }
        if self.vm_screen_control_is_offered()
            && header
                .watch_vm()
                .contains(header_position.0, header_position.1)
        {
            return Some(ClickTarget::WatchVm);
        }
        if self.changes_control_is_offered()
            && header
                .changes()
                .contains(header_position.0, header_position.1)
        {
            return Some(ClickTarget::OpenChangedFiles);
        }
        if let Some(target) = candidate_advisory_target(
            header,
            header_position,
            controlled && self.active_candidate_advisory().is_some(),
        ) {
            return Some(target);
        }
        if self.candidate_advisory_open {
            if let Some(detail) = self.active_candidate_advisory() {
                let card = candidate_advisory_card_layout(
                    self.question_screen_area_in(header.action(), measured.viewport),
                    &self.font,
                    self.width,
                    self.height,
                    detail,
                )
                .0;
                if card.contains(position.0, position.1) {
                    return Some(ClickTarget::CandidateAdvisoryCard);
                }
            }
        }
        if self.chat_settings_is_offered()
            && header
                .settings()
                .contains(header_position.0, header_position.1)
        {
            return Some(ClickTarget::ChatSettings);
        }
        // A control's text menu takes the next press wherever it lands: on
        // its item it copies, anywhere else it only goes.
        if let Some(menu) = &self.text_menu {
            return Some(text_menu_press(menu, position, self.width, self.height));
        }
        // Every other press closes an open chat-row menu in one gesture.
        if let Some(menu) = &self.chat_menu {
            return Some(chat_menu_press(menu, position, self.width, self.height));
        }
        if let Some(menu) = self.active_picture_menu() {
            return Some(picture_menu_press(menu, position, self.width, self.height));
        }
        if let Some(menu) = self.active_handover_menu() {
            return Some(handover_menu_press(menu, position, self.width, self.height));
        }
        if let Some(menu) = self.active_usage_menu() {
            return Some(usage_menu_press(menu, position, self.width, self.height));
        }
        if let Some(menu) = self.active_account_menu() {
            return Some(account_menu_press(menu, position, self.width, self.height));
        }
        if let Some(layout) = self.picker_pi_model_list_layout() {
            return Some(match layout.row_at(position) {
                Some(index) => ClickTarget::PickerPiModelChoice(index),
                None => ClickTarget::ClosePickerPiModels,
            });
        }
        if let Some(layout) = self.new_app_location_list_layout() {
            return Some(match layout.row_at(position) {
                Some(index) => ClickTarget::NewAppLocationItem(index),
                None => ClickTarget::CloseNewAppLocations,
            });
        }
        // Conversation layout is the costliest step in hit routing; resolve `transcript_bar` once
        // and share it with both scrollbar and jump-control checks.
        let conversation = (!self.conversation_is_shaded())
            .then(|| self.open_conversation(measured))
            .flatten();
        let transcript_bar = conversation
            .as_ref()
            .and_then(|conversation| self.conversation_scrollbar(conversation, measured));
        // Scrollbars live in their own margin and exist only when overflowing, so checking them
        // early steals no hits from behind.
        if let Some((band, _)) = self.scrollbar_at_against(position, transcript_bar, Some(measured))
        {
            return Some(ClickTarget::Scrollbar(band));
        }
        // Sidebar divider spans the content border across pickers/panels/cards, so it stays above
        // them and yields only to whole-window modals (trusted cards placed against it, open
        // chat-row menu) and the overlapping chat-list scrollbar.
        if sidebar_divider_band(self.sidebar_width, self.height).contains(position.0, position.1) {
            return Some(ClickTarget::SidebarDivider);
        }
        // Search panel captures content-column presses (blocking the conversation behind it) while
        // letting sidebar presses fall through.
        if self.chat_search.is_some()
            && self.picker.is_none()
            && self.template_dialog.is_none()
            && position.0 >= f64::from(self.sidebar_width)
        {
            if let Some(action) = self
                .chat_search_layout()
                .and_then(|layout| layout.action_at(position))
            {
                return Some(ClickTarget::ChatSearch(action));
            }
        }
        if self.release_gate_open
            && self.picker.is_none()
            && position.0 >= f64::from(self.sidebar_width)
        {
            return self
                .release_gate_layout()
                .and_then(|layout| layout.action_at(position).map(ClickTarget::ReleaseGate));
        }
        if self.flake_hunt.is_some()
            && self.picker.is_none()
            && position.0 >= f64::from(self.sidebar_width)
        {
            return self
                .flake_hunt_layout()
                .and_then(|layout| layout.action_at(position).map(ClickTarget::FlakeHunt));
        }
        if self.test_jobs.is_some()
            && self.picker.is_none()
            && position.0 >= f64::from(self.sidebar_width)
        {
            let control = self.test_jobs_layout().and_then(|layout| {
                layout
                    .buttons
                    .iter()
                    .find(|(_, area, _)| area.contains(position.0, position.1))
                    .map(|(action, _, _)| ClickTarget::TestJobsAction(*action))
            });
            if control.is_some() {
                return control;
            }
        }
        if let Some(panel) = self.wishlist.as_ref() {
            if self.picker.is_none() {
                if let Some(menu) = &panel.menu {
                    return Some(
                        match wishlist_menu_target(menu, position, self.width, self.height) {
                            Some(item) => ClickTarget::WishlistMenu(item),
                            None => ClickTarget::CloseWishlistMenu,
                        },
                    );
                }
                if position.0 >= f64::from(self.sidebar_width) {
                    return self.wishlist_layout().and_then(|layout| {
                        // Controls are laid out bottom to top, so the last one
                        // covering this point is the one drawn over the rest:
                        // a row's own delete control answers before the row.
                        layout
                            .buttons
                            .into_iter()
                            .rev()
                            .find(|(_, area, _)| area.contains(position.0, position.1))
                            .map(|(action, _, _)| {
                                ClickTarget::Wishlist(if panel.request_available(action) {
                                    action
                                } else {
                                    match action {
                                        WishlistAction::AcceptRequest(token)
                                        | WishlistAction::DeclineRequest(token)
                                        | WishlistAction::OpenRequestingChat(token) => {
                                            WishlistAction::UnavailableRequest(token)
                                        }
                                        _ => action,
                                    }
                                })
                            })
                            .or_else(|| {
                                layout
                                    .lines
                                    .iter()
                                    .any(|row| {
                                        row.source.is_some()
                                            && row.area.contains(position.0, position.1)
                                    })
                                    .then_some(ClickTarget::WishlistText)
                            })
                    });
                }
            }
        }
        if let Some(dialog) = self.template_dialog.as_ref() {
            if position.0 >= f64::from(self.sidebar_width) {
                return crate::template_dialog_target(
                    dialog.view(&self.templates),
                    position,
                    self.sidebar_width,
                    self.width,
                    self.height,
                );
            }
            return match sidebar_slot_target(
                position,
                self.sidebar_width,
                self.height,
                self.sidebar_first_visible,
                &self.sidebar_slots(),
                self.archive_open,
                self.usage.len(),
                self.settings.maintainer_mode,
            ) {
                Some(ClickTarget::ArchiveChat(index) | ClickTarget::UnarchiveChat(index)) => {
                    Some(ClickTarget::Chat(index))
                }
                target => target,
            };
        }
        // Picture viewer is modal over the content column only: the surrounding shade closes it
        // while the sidebar stays live.
        if self.active_picture_viewer().is_some() {
            let layout = picture_viewer_layout(self.sidebar_width, self.width, self.height);
            if layout.card.contains(position.0, position.1) {
                return Some(ClickTarget::PictureViewerCard);
            }
            if position.0 >= f64::from(self.sidebar_width) {
                return Some(ClickTarget::ClosePictureViewer);
            }
        }
        // Changed-file card is modal over the content column only: presses outside the card in that
        // column close it while the sidebar stays live.
        if let Some(panel) = self.active_changed_files() {
            let layout = self.changed_files_card_layout();
            if let Some(file) = layout.file_at(position, panel.scroll, panel.files.len()) {
                return Some(ClickTarget::ChangedFile(file));
            }
            if layout.card.contains(position.0, position.1) {
                return Some(ClickTarget::ChangedFilesText);
            }
            if position.0 >= f64::from(self.sidebar_width) {
                return Some(ClickTarget::CloseChangedFiles);
            }
        }
        if self.picker.is_none() && self.manager_open {
            let (x, y) = position;
            let width = i32::try_from(self.width).unwrap_or(i32::MAX);
            let content_top = self.content_top();
            if self.manager_detail.is_some() {
                if x.is_finite()
                    && y.is_finite()
                    && manager_back_area(self.sidebar_width, width, content_top).contains(x, y)
                {
                    return Some(ClickTarget::CloseManagerEvent);
                }
                let height = i32::try_from(self.content_page_height()).unwrap_or(i32::MAX);
                if x.is_finite()
                    && y.is_finite()
                    && manager_detail_layout(self.sidebar_width, width, height, content_top)
                        .body
                        .contains(x, y)
                {
                    return Some(ClickTarget::ManagerEntryText);
                }
            } else {
                if !self.manager_card_stands() {
                    // What was asked here is no longer asked.
                } else if self
                    .merge_manager_model
                    .unexpected_repair_decision()
                    .is_some()
                {
                    let decision = manager_decision_layout(self.sidebar_width, width, content_top);
                    if decision.changes.contains(x, y) {
                        return Some(ClickTarget::ShowUnexpectedRepairDiff);
                    }
                    if decision.accept.contains(x, y) {
                        return Some(ClickTarget::AcceptUnexpectedRepair);
                    }
                    if decision.solve.contains(x, y) {
                        return Some(ClickTarget::OpenMergeRepairChat);
                    }
                } else if let Some(layout) = self.dependency_card() {
                    if let Some((band @ ScrollBand::DependencyApproval, _)) =
                        self.scrollbar_at(position)
                    {
                        return Some(ClickTarget::Scrollbar(band));
                    }
                    if layout.decline.is_some_and(|area| area.contains(x, y)) {
                        return Some(ClickTarget::DeclineDependencyLanding);
                    }
                    for (index, row) in layout.rows.iter().enumerate() {
                        if row.approve.is_some_and(|area| area.contains(x, y)) {
                            return Some(ClickTarget::ApproveDependencyRelease(
                                layout.first + index,
                            ));
                        }
                    }
                } else if self.merge_manager_model.stoppable_validation().is_some()
                    && manager_stop_layout(self.sidebar_width, width, content_top)
                        .stop
                        .contains(x, y)
                {
                    return Some(ClickTarget::StopManagerValidation);
                }
                if let Some(row) = self.manager_event_at(position) {
                    return Some(ClickTarget::ManagerEvent(row));
                }
            }
        }
        if self.picker.is_none() && self.settings_open {
            if let Some((band, _)) = self.scrollbar_at(position) {
                return Some(ClickTarget::Scrollbar(band));
            }
            let width = i32::try_from(self.width).unwrap_or(i32::MAX);
            let height = i32::try_from(self.content_page_height()).unwrap_or(i32::MAX);
            let content_top = self.content_top();
            // A link is measured with the window's own font, which is where
            // the explanation that holds it was wrapped.
            if let Some(index) = crate::provider_page_link_at(
                &self.font,
                position,
                self.sidebar_width,
                width,
                height,
                self.settings_page_top(),
                &self.settings,
            ) {
                return Some(ClickTarget::SettingsProviderPageLink(index));
            }
            if let Some(target) = settings_panel_target(
                &self.font,
                position,
                self.sidebar_width,
                width,
                height,
                content_top,
                &self.settings,
            ) {
                return Some(target);
            }
            // Misses in Settings fall through so sidebar clicks remain live and can leave Settings.
        }
        if let Some(area) = self.set_up_provider_area() {
            if position.0.is_finite()
                && position.1.is_finite()
                && area.contains(position.0, position.1)
            {
                return Some(ClickTarget::SetUpProvider);
            }
        }
        if self.picker.is_none() && !self.content_panel_open() {
            let action = self.active_candidate_action();
            let blocked_try = self.active_blocked_try_reason().is_some();
            if let Some(target) =
                candidate_control_target(header, header_position, action, blocked_try)
            {
                return Some(target);
            }
            if self.header_stop_is_offered() {
                let (x, y) = header_position;
                if x.is_finite() && y.is_finite() && header.stop().contains(x, y) {
                    return Some(ClickTarget::StopAgent);
                }
            }
            if self.active_chat.is_some() {
                let (x, y) = header_position;
                if x.is_finite()
                    && y.is_finite()
                    && header
                        .worktree_path(self.sidebar_width, self.width)
                        .contains(x, y)
                {
                    return Some(ClickTarget::OpenWorktree);
                }
                // Only while the line is the Flake Gate's. A status line
                // saying anything else is text, and a press on text that
                // silently opened a panel would be a control nobody drew.
                if x.is_finite()
                    && y.is_finite()
                    && self
                        .flake_gate_status_area()
                        .is_some_and(|area| self.flake_gate_panel.is_none() && area.contains(x, y))
                {
                    return Some(ClickTarget::OpenFlakeGate);
                }
                let width = i32::try_from(self.width).unwrap_or(i32::MAX);
                let height = i32::try_from(self.height).unwrap_or(i32::MAX);
                let handover = measured.mixed;
                let rows = measured.field_rows;
                // The edge reaches a few pixels into the field's padding, so
                // it is asked for before the field it bounds.
                if position.0.is_finite()
                    && position.1.is_finite()
                    && message_field_edge_band(self.sidebar_width, width, height, rows, handover)
                        .contains(position.0, position.1)
                {
                    return Some(ClickTarget::MessageFieldEdge);
                }
                if position.0.is_finite()
                    && position.1.is_finite()
                    && message_field_area(self.sidebar_width, width, height, rows)
                        .contains(position.0, position.1)
                {
                    return Some(ClickTarget::MessageField);
                }
                if handover {
                    if let Some(model) = handover_target(
                        position,
                        self.sidebar_width,
                        width,
                        height,
                        rows,
                        &self.shown_handover_models().unwrap_or_default(),
                    ) {
                        return Some(ClickTarget::HandTurn(model));
                    }
                }
                // Quarantine card is fixed (does not scroll with the header), so hit-test raw
                // position.
                if let Some(card) = self.quarantine_card() {
                    if let Some(target) = crate::quarantine_card_target(&card, position) {
                        return Some(target);
                    }
                }
                // The plan card stands above the find bar and the
                // conversation alike, on rows neither reaches.
                if self.plan_card_fold_at(header_position) {
                    return Some(ClickTarget::PlanCardFold);
                }
                if let Some(target) = self.plan_card_target(header_position) {
                    return Some(target);
                }
                // Find bar sits on rows reserved from the conversation above all transcript
                // content, so it must hit-test first to block underlying messages.
                if self.find.is_some() {
                    let layout = find_bar_layout(self.sidebar_width, width, self.find_bar_top());
                    if let Some(control) = layout.control_at(header_position) {
                        return Some(ClickTarget::FindControl(control));
                    }
                    if x.is_finite() && y.is_finite() && layout.field.contains(x, y) {
                        return Some(ClickTarget::FindField);
                    }
                }
                // End-of-conversation jump controls float over the transcript, so they must
                // hit-test before underlying messages.
                let transcript_position = self.plain_transcript_position_in(position, measured);
                if let Some(end) =
                    self.transcript_jump_at(transcript_position, transcript_bar, measured)
                {
                    return Some(ClickTarget::TranscriptJump(end));
                }
                let reopened;
                let conversation = match &conversation {
                    Some(conversation) => conversation,
                    None => {
                        reopened = self.open_conversation(measured)?;
                        &reopened
                    }
                };
                if let Some((target, control)) = self.conversation_template_control_in(conversation)
                {
                    if control
                        .shown
                        .contains(transcript_position.0, transcript_position.1)
                    {
                        return Some(target);
                    }
                }
                // Left-gutter mark rail occupies dedicated columns and captures only where a mark
                // exists, letting unmarked gaps fall through.
                if let Some(block) = self.transcript_mark_at(transcript_position, conversation) {
                    return Some(ClickTarget::TranscriptMark(block));
                }
                if let Some(control) = self.prepared_fleet_target(transcript_position, conversation)
                {
                    return Some(ClickTarget::PreparedFleet(control));
                }
                if let Some(block) = self.open_message_at(transcript_position, conversation) {
                    return Some(ClickTarget::OpenMessage(block));
                }
                if let Some(block) = self.queued_delete_at(transcript_position, conversation) {
                    return Some(ClickTarget::DeleteQueued(block));
                }
                if let Some((target, _)) = self
                    .prepared_message_controls(conversation)
                    .into_iter()
                    .find(|(_, control)| {
                        control
                            .shown
                            .contains(transcript_position.0, transcript_position.1)
                    })
                {
                    return Some(target);
                }
                if let Some(block) =
                    self.provider_activity_toggle_at(transcript_position, conversation)
                {
                    return Some(ClickTarget::ToggleProviderActivity(block));
                }
                if self.background_tasks_stop_at(transcript_position, conversation) {
                    return Some(ClickTarget::StopBackgroundTasks);
                }
                // One layout answers both of the things a message itself
                // carries. The control a code block stands is asked for
                // first, because it is drawn over that block's own text.
                let hit = self.transcript_hit_in(transcript_position, conversation);
                if let Some(code) = hit.code.filter(|code| code.control) {
                    return Some(ClickTarget::TranscriptCode(code));
                }
                if let Some(link) = hit.link {
                    return Some(ClickTarget::TranscriptLink(link.kind));
                }
                // A rich item is asked for before the code beside it can be.
                // Pictures are controls that open the complete image; widget
                // badges remain text a press sweeps a selection through.
                if let Some(inlay) = hit.inlay {
                    return Some(if inlay.picture {
                        ClickTarget::TranscriptPicture(inlay.key)
                    } else {
                        ClickTarget::TranscriptInlay(inlay.key)
                    });
                }
                if let Some(code) = hit.code {
                    return Some(ClickTarget::TranscriptCode(code));
                }
                let (band_top, band_bottom) =
                    transcript_band(conversation.height, measured.top, handover, rows);
                if x.is_finite()
                    && y.is_finite()
                    && x >= f64::from(self.sidebar_width)
                    && y >= f64::from(band_top)
                    && y < f64::from(band_bottom)
                {
                    return Some(ClickTarget::Transcript);
                }
            }
            if self.multi_selection_shown() {
                if let Some(target) = self.multi_selection_target(position) {
                    return Some(target);
                }
            }
        }
        if self.picker.is_some()
            && self
                .picker_layout()
                .pi_model_field
                .is_some_and(|field| field.contains(position.0, position.1))
        {
            return Some(ClickTarget::PickerPiModelToggle);
        }
        click_target_for_usage(
            position,
            self.sidebar_width,
            self.width,
            self.height,
            self.sidebar_first_visible,
            &self.sidebar_slots(),
            self.archive_open,
            self.picker.is_some().then(|| self.picker_grid()).as_ref(),
            self.new_app.is_some(),
            self.usage.len(),
            self.settings.maintainer_mode,
        )
    }

    fn conversation_is_shaded(&self) -> bool {
        self.content_panel_open()
            || self.picker.is_some()
            || self.template_dialog.is_some()
            || self.changed_files_open()
            || self.picture_viewer_open()
    }

    /// The open picker's geometry, in the shape the window is drawing it: the
    /// New App form makes a taller card, so nothing may measure against the
    /// ordinary one while that form stands.
    pub(crate) fn picker_layout(&self) -> PickerLayout {
        let mut layout = picker_layout(
            self.sidebar_width,
            self.width,
            self.height,
            self.new_app.is_some(),
            &self.picker_grid(),
        );
        if !self.picker_offers_pi_model() {
            layout.pi_model_field = None;
        }
        layout
    }

    /// A Pi model field's accessible name: what it is for and what it reads.
    fn pi_model_field_label(&self, place: PiModelPlace) -> String {
        let value = self
            .pi_model_shown(place)
            .map_or_else(String::new, |shown| shown.field_text());
        crate::ui::view::panels_localization::format(
            "settings.pi_model_value",
            &[("value0", &value)],
        )
    }

    /// The open Pi model dropdown of the standing Settings card, floating
    /// below its field instead of changing the card's height.
    pub(crate) fn chat_settings_pi_model_list_layout(&self) -> Option<PiModelListLayout> {
        let menu = self.active_chat_settings_menu()?;
        let state = menu.pi_model_list?;
        let shown = menu.shown.pi_model.as_ref()?;
        let anchor = crate::chat_settings_menu_layout(&menu, self.width, self.height)
            .pi_model?
            .field;
        Some(crate::pi_model_list_layout(
            anchor,
            shown.rows(),
            state,
            self.width,
            self.height,
        ))
    }

    /// The open Pi model dropdown inside the picker's Pi provider tile.
    pub(crate) fn picker_pi_model_list_layout(&self) -> Option<PiModelListLayout> {
        let state = self.picker_pi_model_list?;
        let rows = self.picker_pi_model_shown()?.rows();
        let anchor = self.picker_layout().pi_model_field?;
        Some(crate::pi_model_list_layout(
            anchor,
            rows,
            state,
            self.width,
            self.height,
        ))
    }

    /// The Pi model dropdown row under the pointer, for hover highlighting.
    pub(super) fn pi_model_list_item_at(&self, position: (f64, f64)) -> Option<usize> {
        self.chat_settings_pi_model_list_layout()
            .and_then(|layout| layout.row_at(position))
            .or_else(|| {
                self.picker_pi_model_list_layout()
                    .and_then(|layout| layout.row_at(position))
            })
    }

    pub(crate) fn new_app_location_list_layout(&self) -> Option<NewAppLocationListLayout> {
        let form = self.new_app.as_ref()?;
        let list = form.location_list?;
        self.picker?;
        let anchor = self.picker_layout().form?.location;
        Some(new_app_location_list_layout(
            anchor,
            form.locations.len(),
            list.first,
            self.width,
            self.height,
        ))
    }

    /// Offers currently enabled Settings providers plus security models; Flake hunt restricts to
    /// the single models a repair can run on.
    pub(crate) fn picker_grid(&self) -> PickerGrid {
        if self.flake_hunt_picker {
            crate::repair_picker_grid(&self.settings.enabled_providers, self.security_offer)
        } else {
            PickerGrid::offering_with_security(
                &self.settings.enabled_providers,
                self.security_offer,
            )
        }
    }

    /// End-of-conversation jump controls and their positions, measured against the conversation
    /// scrollbar and withheld whenever the content area is shaded or replaced.
    pub(super) fn transcript_jumps(
        &self,
    ) -> [(TranscriptEnd, Option<Area>); TranscriptEnd::ALL.len()] {
        let measured = self.conversation_geometry();
        let transcript = self.scrollbar_in(ScrollBand::Transcript, Some(&measured));
        self.transcript_jumps_against(transcript, &measured)
    }

    fn transcript_jumps_against(
        &self,
        transcript: Option<Scrollbar>,
        measured: &ConversationGeometry,
    ) -> [(TranscriptEnd, Option<Area>); TranscriptEnd::ALL.len()] {
        let width = self.transcript_width();
        let transcript = transcript.map(|mut bar| {
            if measured.viewport.is_some_and(|layout| layout.plain) {
                bar.track_top = measured.top;
                bar.track_height = bar.visible as i32;
            }
            bar
        });
        transcript.map_or_else(
            || TranscriptEnd::ALL.map(|end| (end, None)),
            |bar| transcript_jump_layout(self.sidebar_width, width, bar),
        )
    }

    /// Hit-tests end-of-conversation controls using the pre-resolved `transcript` scrollbar (single
    /// layout per click); hidden controls at an end pass presses through to underlying messages.
    fn transcript_jump_at(
        &self,
        position: (f64, f64),
        transcript: Option<Scrollbar>,
        measured: &ConversationGeometry,
    ) -> Option<TranscriptEnd> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        self.transcript_jumps_against(transcript, measured)
            .into_iter()
            .find(|(_, area)| area.is_some_and(|area| area.contains(x, y)))
            .map(|(end, _)| end)
    }

    /// The reusable-topic control under the pointer in the open conversation:
    /// either the one inside its exact first user message, or the one centered
    /// in a chat that has no message of any kind yet.
    pub(super) fn conversation_template_control(&self) -> Option<(ClickTarget, BandControl)> {
        self.conversation_template_control_in(
            &self.open_conversation(&self.conversation_geometry())?,
        )
    }

    fn conversation_template_control_in(
        &self,
        conversation: &OpenConversation<'_>,
    ) -> Option<(ClickTarget, BandControl)> {
        let chat = &conversation.entry.chat;
        let (width, layout) = (conversation.width, &conversation.layout);
        if chat.has_no_messages() {
            let area = crate::empty_chat_template_area(
                self.sidebar_width,
                width,
                layout.band_top,
                layout.band_bottom,
            )?;
            return Some((
                ClickTarget::OpenTemplatePicker,
                BandControl {
                    drawn: area,
                    shown: area,
                },
            ));
        }
        let target = layout
            .visible_blocks(conversation.offset_from_end())
            .find_map(|(index, top)| {
                let block = layout.blocks.get(index)?;
                if !block.offers_template {
                    return None;
                }
                let control = BandControl::showing(
                    crate::save_template_button_area(
                        self.sidebar_width,
                        width,
                        block,
                        top + bubble_block_drop(),
                    ),
                    layout.band_top,
                    layout.band_bottom,
                )?;
                Some((ClickTarget::SaveFirstMessageAsTemplate, control))
            });
        target
    }

    /// Compact-message control under the pointer, measured against the same retained layout that
    /// draws it and clipped to the conversation band so scrolled-out pixels cannot hit.
    fn open_message_at(
        &self,
        position: (f64, f64),
        conversation: &OpenConversation<'_>,
    ) -> Option<usize> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        self.open_message_controls(conversation)
            .into_iter()
            .find(|(_, control)| control.shown.contains(x, y))
            .map(|(block, _)| block)
    }

    pub(super) fn open_message_control(&self, block: usize) -> Option<BandControl> {
        let measured = self.conversation_geometry();
        self.open_message_controls(&self.open_conversation(&measured)?)
            .into_iter()
            .find(|(candidate, _)| *candidate == block)
            .map(|(_, control)| control)
    }

    fn queued_delete_at(
        &self,
        position: (f64, f64),
        conversation: &OpenConversation<'_>,
    ) -> Option<usize> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        self.queued_delete_controls(conversation)
            .into_iter()
            .find(|(_, control)| control.shown.contains(x, y))
            .map(|(block, _)| block)
    }

    pub(super) fn queued_delete_control(&self, block: usize) -> Option<BandControl> {
        let measured = self.conversation_geometry();
        self.queued_delete_controls(&self.open_conversation(&measured)?)
            .into_iter()
            .find(|(candidate, _)| *candidate == block)
            .map(|(_, control)| control)
    }

    fn queued_delete_controls(
        &self,
        conversation: &OpenConversation<'_>,
    ) -> Vec<(usize, BandControl)> {
        let mut controls = Vec::new();
        let (width, layout) = (conversation.width, &conversation.layout);
        for (index, top) in layout.visible_blocks(conversation.offset_from_end()) {
            let Some(block) = layout
                .blocks
                .get(index)
                .filter(|block| block.standing == MessageStanding::Queued)
            else {
                continue;
            };
            if let Some(control) = BandControl::showing(
                queued_delete_button_area(
                    self.sidebar_width,
                    width,
                    block,
                    top + bubble_block_drop(),
                ),
                layout.band_top,
                layout.band_bottom,
            ) {
                controls.push((index, control));
            }
        }
        controls
    }

    /// The Edit and Delete of every prepared message in view, none once the
    /// opening is on its way.
    fn prepared_message_controls(
        &self,
        conversation: &OpenConversation<'_>,
    ) -> Vec<(ClickTarget, BandControl)> {
        if !conversation.entry.chat.opening_awaits_start() {
            return Vec::new();
        }
        let (width, layout) = (conversation.width, &conversation.layout);
        let mut controls = Vec::new();
        for (index, top) in layout.visible_blocks(conversation.offset_from_end()) {
            let Some(block) = layout
                .blocks
                .get(index)
                .filter(|block| block.standing == MessageStanding::Prepared)
            else {
                continue;
            };
            let areas = crate::prepared_message_button_areas(
                self.sidebar_width,
                width,
                block,
                top + bubble_block_drop(),
            );
            let targets = [
                ClickTarget::EditPrepared(index),
                ClickTarget::DeletePrepared(index),
            ];
            controls.extend(targets.into_iter().zip(areas).filter_map(|(target, area)| {
                BandControl::showing(area, layout.band_top, layout.band_bottom)
                    .map(|control| (target, control))
            }));
        }
        controls
    }

    pub(super) fn prepared_message_control(&self, target: ClickTarget) -> Option<BandControl> {
        let measured = self.conversation_geometry();
        self.prepared_message_controls(&self.open_conversation(&measured)?)
            .into_iter()
            .find(|(candidate, _)| *candidate == target)
            .map(|(_, control)| control)
    }

    /// Which of the open chat's prepared messages is laid out as `block`.
    pub(super) fn prepared_message_of_block(&self, block: usize) -> Option<usize> {
        let measured = self.conversation_geometry();
        let conversation = self.open_conversation(&measured)?;
        let prepared = |block: &crate::MessageBlock| block.standing == MessageStanding::Prepared;
        let blocks = &conversation.layout.blocks;
        (conversation.entry.chat.opening_awaits_start() && blocks.get(block).is_some_and(prepared))
            .then(|| {
                blocks[..block]
                    .iter()
                    .filter(|block| prepared(block))
                    .count()
            })
    }

    fn open_message_controls(
        &self,
        conversation: &OpenConversation<'_>,
    ) -> Vec<(usize, BandControl)> {
        let mut controls = Vec::new();
        let (width, layout) = (conversation.width, &conversation.layout);
        for (index, top) in layout.visible_blocks(conversation.offset_from_end()) {
            let Some(block) = layout.blocks.get(index).filter(|block| block.shortened) else {
                continue;
            };
            if let Some(control) = BandControl::showing(
                open_message_button_area(
                    self.sidebar_width,
                    width,
                    block,
                    top + bubble_block_drop(),
                ),
                layout.band_top,
                layout.band_bottom,
            ) {
                controls.push((index, control));
            }
        }
        controls
    }

    /// Hit-tests controls of the prepared-opening block against the exact retained layout that drew
    /// it, clipped to the visible band so scrolled-out buttons do nothing.
    fn prepared_fleet_target(
        &self,
        position: (f64, f64),
        conversation: &OpenConversation<'_>,
    ) -> Option<PreparedControl> {
        let (x, y) = position;
        let placed = self.prepared_fleet_block(conversation)?;
        if y < f64::from(placed.band_top) || y >= f64::from(placed.band_bottom) {
            return None;
        }
        let width = self.transcript_width();
        prepared_control_at(
            self.sidebar_width,
            width,
            placed.top,
            placed.models,
            &placed.accounts,
            x,
            y,
        )
    }

    /// Clipped band area of a prepared-opening control, using the same placement as
    /// `prepared_fleet_target`.
    pub(super) fn prepared_fleet_control(&self, control: PreparedControl) -> Option<BandControl> {
        if !self.active_entry()?.chat.opening_awaits_start() {
            return None;
        }
        let conversation = self.open_conversation(&self.conversation_geometry())?;
        let placed = self.prepared_fleet_block(&conversation)?;
        let width = self.transcript_width();
        BandControl::showing(
            prepared_control_area(
                self.sidebar_width,
                width,
                placed.top,
                placed.models,
                &placed.accounts,
                control,
            )?,
            placed.band_top,
            placed.band_bottom,
        )
    }

    fn prepared_fleet_block(
        &self,
        conversation: &OpenConversation<'_>,
    ) -> Option<PlacedPreparedBlock> {
        let chat = &conversation.entry.chat;
        if !chat.opening_awaits_start() {
            return None;
        }
        let layout = &conversation.layout;
        // The block is placed like a message block of its own, directly past
        // the last message the conversation lays out.
        let top = layout
            .visible_blocks(conversation.offset_from_end())
            .find(|(block, _)| *block == layout.blocks.len())
            .map(|(_, top)| top)?;
        Some(PlacedPreparedBlock {
            top,
            band_top: layout.band_top,
            band_bottom: layout.band_bottom,
            models: chat.fleet_to_send().models(),
            accounts: prepared_account_offers(chat, &self.settings.accounts)
                .iter()
                .map(Option::is_some)
                .collect(),
        })
    }

    pub(super) fn transcript_code_control(&self, code: CodeHit) -> Option<Area> {
        let index = self.active_chat?;
        let chat = &self.chats[index].chat;
        let width = self.transcript_width();
        let layout = layout_transcript(
            &self.font,
            chat,
            self.sidebar_width,
            width,
            self.question_transcript_height(),
            self.transcript_top(),
            self.thinking_step.is_some(),
            chat_background_tasks_block(&self.chats[index]),
            self.field_rows(),
            self.scale,
        );
        code_copy_control(&layout, self.sidebar_width, width, chat.scroll, code.block)
    }

    fn provider_activity_toggle_at(
        &self,
        position: (f64, f64),
        conversation: &OpenConversation<'_>,
    ) -> Option<ProviderActivityBlockKey> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        self.provider_activity_toggle_controls(conversation)
            .into_iter()
            .find(|(_, control)| control.shown.contains(x, y))
            .map(|(key, _)| key)
    }

    pub(super) fn provider_activity_toggle_control(
        &self,
        key: ProviderActivityBlockKey,
    ) -> Option<BandControl> {
        let measured = self.conversation_geometry();
        self.provider_activity_toggle_controls(&self.open_conversation(&measured)?)
            .into_iter()
            .find(|(candidate, _)| *candidate == key)
            .map(|(_, control)| control)
    }

    fn provider_activity_toggle_controls(
        &self,
        conversation: &OpenConversation<'_>,
    ) -> Vec<(ProviderActivityBlockKey, BandControl)> {
        let mut controls = Vec::new();
        let (width, layout) = (conversation.width, &conversation.layout);
        for (index, top) in layout.visible_blocks(conversation.offset_from_end()) {
            let activity = if let Some((block, activity)) =
                layout.blocks.get(index).and_then(|block| {
                    block
                        .activity_after
                        .as_ref()
                        .map(|activity| (block, activity))
                }) {
                Some((activity.key, top.saturating_add(block.block_height)))
            } else if layout.provider_activity_index() == Some(index) {
                layout
                    .provider_activity
                    .as_ref()
                    .map(|activity| (activity.key, top))
            } else {
                None
            };
            if let Some((key, activity_top)) = activity {
                if let Some(control) = BandControl::showing(
                    provider_activity_toggle_area(self.sidebar_width, width, activity_top),
                    layout.band_top,
                    layout.band_bottom,
                ) {
                    controls.push((key, control));
                }
            }
        }
        controls
    }

    /// Chat row index under the pointer (only that row draws hover controls). An open picker
    /// suppresses hover controls so sidebar clicks select conversations instead of archiving.
    pub(super) fn hovered_chat(&self) -> Option<usize> {
        let position = self.pointer_position?;
        // Suppress hover controls while a whole-window chat-row menu or archive prompt is active so
        // underlying row controls cannot be triggered.
        if self.picker.is_some()
            || self.template_dialog.is_some()
            || self.chat_menu.is_some()
            || self.active_picture_menu().is_some()
            || self.active_handover_menu().is_some()
            || self.text_menu.is_some()
            || self.active_usage_menu().is_some()
            || self.active_account_menu().is_some()
            || self.window_question.is_some()
        {
            return None;
        }
        // Suppress row hover controls while dragging a chat row through the list.
        if matches!(self.pointer_drag, Some(DragTarget::ChatRow(drag)) if drag.moved()) {
            return None;
        }
        match sidebar_slot_target(
            position,
            self.sidebar_width,
            self.height,
            self.sidebar_first_visible,
            &self.sidebar_slots(),
            self.archive_open,
            self.usage.len(),
            self.settings.maintainer_mode,
        ) {
            Some(
                ClickTarget::Chat(index)
                | ClickTarget::ArchiveChat(index)
                | ClickTarget::UnarchiveChat(index),
            ) => Some(index),
            _ => None,
        }
    }

    pub(super) fn hovered_window_control(&self) -> Option<WindowControl> {
        window_control_at(self.pointer_position?, self.width)
    }

    /// Usage row under the pointer for tooltip display (secondary clicks are handled separately by
    /// `open_usage_menu`); suppressed under modal overlays so hover cards never draw over them.
    pub(super) fn hovered_usage_row(&self) -> Option<usize> {
        let position = self.pointer_position?;
        if self.picker.is_some()
            || self.template_dialog.is_some()
            || self.chat_menu.is_some()
            || self.active_picture_menu().is_some()
            || self.active_handover_menu().is_some()
            || self.text_menu.is_some()
            || self.active_usage_menu().is_some()
            || self.active_account_menu().is_some()
            || self.window_question.is_some()
            || self.active_pending_diagnostic().is_some()
            || self.active_pending_soak().is_some()
            || self.active_pending_prepared_chat().is_some()
        {
            return None;
        }
        usage_row_index_at(
            usage_panel_area_for_rows(
                self.sidebar_width,
                self.height,
                self.usage.len(),
                self.settings.maintainer_mode,
            ),
            position,
            self.usage.len(),
        )
        .map(|(index, _)| index)
    }

    /// Chats in sidebar order as read by the attention sign (accounting for merge-manager
    /// presence); chats waiting less than `crate::ATTENTION_SETTLE` remain marked settling per
    /// `AttentionSettling`.
    pub(super) fn maintained_attention_states(&self) -> Vec<ChatAttentionState> {
        let mut states = self.observed_attention_states();
        self.attention_settling
            .apply(&mut states, seeddesk_core::clock::behaviour());
        states
    }

    /// This window's chats as they stand this moment, before any of them is
    /// held back for not yet having waited long enough.
    fn observed_attention_states(&self) -> Vec<ChatAttentionState> {
        chats_attention_states(
            self.chats.maintained(),
            self.merge_manager_model.snapshot.as_deref(),
            self.running_generation(),
            self.merge_manager.socket_path.is_some(),
        )
    }

    /// Advance attention_observed watermark in lockstep if already current, skipping redundant
    /// re-scans without masking prior invalidations.
    pub(super) fn invalidate_presentation(&mut self) {
        let before = self.frames.revision();
        self.frames.invalidate();
        if let Some((observed, _)) = &mut self.attention_observed {
            if *observed == before {
                *observed = self.frames.revision();
            }
        }
    }

    pub(super) fn attention_observation_due(&self, models_changed: bool, now: Instant) -> bool {
        models_changed
            || self.attention_due.is_some_and(|due| now >= due)
            || self.attention_observed.is_none_or(|(observed, at)| {
                observed != self.frames.revision()
                    || now.saturating_duration_since(at) >= ATTENTION_OBSERVATION_BACKSTOP
            })
    }

    pub(super) fn settle_attention_and_publish(&mut self, always_publish: bool) {
        let now = seeddesk_core::clock::behaviour();
        let mut states = self.observed_attention_states();
        let changed = self.attention_settling.observe(states.iter().cloned(), now);
        if changed {
            self.frames.invalidate();
        }
        if always_publish || changed {
            self.attention_settling.apply(&mut states, now);
            self.attention_events.publish(attention_snapshot_published(
                states.into_iter(),
                self.attention_silence_now(),
            ));
        }
        self.attention_observed = Some((self.frames.revision(), now));
        self.attention_due = self.attention_settling.deadline(now);
    }

    /// Observes waiting chats and notifies subscribers when the settled set changes; run every turn
    /// so `AttentionSettling::deadline` wakes when a settle interval expires.
    #[cfg(test)]
    pub(super) fn settle_attention(&mut self) {
        self.settle_attention_and_publish(false);
    }

    /// Runs `settle_attention` only on model changes, frame requests, expired settle intervals, or
    /// a 1s fallback, avoiding re-scanning every chat across thousands of streaming agent turns per
    /// minute.
    pub(super) fn settle_attention_if_changed(&mut self, models_changed: bool) {
        let now = seeddesk_core::clock::behaviour();
        if !self.attention_observation_due(models_changed, now) {
            return;
        }
        self.settle_attention_and_publish(false);
    }

    #[cfg(test)]
    pub(super) fn chat_attention_states(&self) -> Vec<ChatAttentionState> {
        chats_attention_states(
            &self.chats,
            self.merge_manager_model.snapshot.as_deref(),
            self.running_generation(),
            self.merge_manager.socket_path.is_some(),
        )
    }

    pub(super) fn attention_chats(&self) -> Vec<usize> {
        let indices = self.chats.maintenance_indices();
        chats_wanting_attention(self.maintained_attention_states().into_iter())
            .into_iter()
            .map(|position| indices[position])
            .collect()
    }

    pub(super) fn poll_templates(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        if !self.readiness.templates || now < self.next_template_poll {
            return;
        }
        // Hold list across press/release against cross-window updates, and avoid overwriting newer
        // unsaved edits.
        if self.template_dialog.is_some()
            || self.template_message_save.is_some()
            || !self.unsaved_template_messages.is_empty()
            || self.workers.filesystem.pending("template-read")
        {
            return;
        }
        self.next_template_poll = now + CHAT_TEMPLATE_POLL_INTERVAL;
        self.readiness.templates = false;
        let store = self.template_store.clone();
        let observed = self.template_store_revision;
        let retry = self.template_store_retry;
        let queued = self.filesystem_once(
            "template-read".to_owned(),
            crate::frontend::filesystem::ProgressLabel::silent(),
            move || {
                let revision = store.revision();
                (revision != observed || retry).then(|| (revision, store.load_catalog()))
            },
            |window, result| {
                let Some((revision, result)) = result else {
                    return;
                };
                if window.template_dialog.is_some()
                    || window.template_message_save.is_some()
                    || !window.unsaved_template_messages.is_empty()
                    || window.workers.filesystem.pending("template")
                {
                    window.readiness.templates = true;
                    return;
                }
                if revision == window.template_store_revision && !window.template_store_retry {
                    return;
                }
                match result {
                    Ok(catalog) => {
                        window.template_store_revision = revision;
                        window.template_store_retry = catalog.transient;
                        window.readiness.templates |= catalog.transient;
                        window.template_store_error =
                            crate::ui::view::panels_localization::template_catalog_notice(&catalog);
                        window.templates = catalog.templates;
                        window.frames.invalidate();
                    }
                    Err(error) => {
                        window.template_store_retry =
                            !super::template_message::permanent_template_failure(&error);
                        window.readiness.templates |= window.template_store_retry;
                        window.template_store_revision = revision;
                        let detail = format!("{error:#}");
                        let _ = diagnostic_line("mutator_templates_refresh_failed\n".to_owned());
                        let message = crate::ui::view::panels_localization::notice_with_heading(
                            "dialog.error.refresh_templates",
                            &[("detail", &detail)],
                            None,
                            "dialog.error.refresh_templates.overflow",
                        );
                        if window.template_store_error.as_ref() != Some(&message) {
                            window.notice = Some(message.clone());
                        }
                        window.template_store_error = Some(message);
                        window.frames.invalidate();
                    }
                }
            },
        );
        if !matches!(&queued, Ok(true)) {
            self.readiness.templates = true;
        }
        self.disk_error(queued);
    }

    #[cfg(test)]
    pub(super) fn attention_sign(&self) -> Option<AttentionSign> {
        self.attention_shown().0
    }

    /// The title-bar attention sign and how many chats wait behind it, from one reading of the
    /// chats. The sign stays grey with no waiting chats so the silence control remains
    /// reachable; a silence crosses it out and leaves the count true.
    pub(super) fn attention_shown(&self) -> (Option<AttentionSign>, usize) {
        let states = self.maintained_attention_states();
        let states = states.iter().copied();
        (
            attention_sign_shown(states.clone(), self.attention_silence_now()),
            attention_snapshot(states).waiting,
        )
    }

    /// True when the pointer rests on the permanent title-bar attention sign; intentionally avoids
    /// reading chat attention states because pointer motion runs constantly and scanning chats cost
    /// more than all other hit testing.
    pub(super) fn hovered_attention_badge(&self) -> bool {
        self.pointer_position
            .is_some_and(|(x, y)| attention_press_area(self.width).contains(x, y))
    }

    pub(super) fn hovered_wishlist_menu_item(&self) -> Option<WishlistMenuItem> {
        wishlist_menu_target(
            self.wishlist.as_ref()?.menu.as_ref()?,
            self.pointer_position?,
            self.width,
            self.height,
        )
    }

    pub(super) fn hovered_account_menu_item(&self) -> Option<AccountMenuItem> {
        account_menu_target(
            self.active_account_menu()?,
            self.pointer_position?,
            self.width,
            self.height,
        )
    }

    pub(super) fn hovered_usage_menu_item(&self) -> Option<UsageMenuItem> {
        usage_menu_target(
            self.active_usage_menu()?,
            self.pointer_position?,
            self.width,
            self.height,
        )
    }

    pub(super) fn hovered_handover_menu_item(&self) -> Option<HandoverMenuItem> {
        handover_menu_target(
            self.active_handover_menu()?,
            self.pointer_position?,
            self.width,
            self.height,
        )
    }

    pub(super) fn hovered_picture_menu_item(&self) -> Option<PictureMenuItem> {
        picture_menu_target(
            self.active_picture_menu()?,
            self.pointer_position?,
            self.width,
            self.height,
        )
    }

    pub(super) fn hovered_chat_menu_item(&self) -> Option<ChatMenuItem> {
        chat_menu_target(
            self.chat_menu.as_ref()?,
            self.pointer_position?,
            self.width,
            self.height,
        )
    }

    /// The reusable-topic row under the pointer, including that row's Delete
    /// control. The preview follows the whole entry while its independent
    /// button keeps its existing action.
    pub(super) fn hovered_template_row(&self) -> Option<usize> {
        let position = self.pointer_position?;
        let TemplateDialog::Choosing { first_visible, .. } = self.template_dialog.as_ref()? else {
            return None;
        };
        crate::template_chooser_layout(
            self.sidebar_width,
            self.width,
            self.height,
            *first_visible,
            self.templates.len(),
        )
        .row_at(position)
    }

    pub(crate) fn update_pointer_position(&mut self, position: Option<(f64, f64)>) {
        self.pointer_position = position;
        self.follow_header_panel_pointer();
        self.sync_wishlist_pointer();
        self.point_template_row();
        self.follow_chat_menu_pointer();
        self.refresh_hover_marks();
    }

    pub(super) fn refresh_hover_marks(&mut self) {
        self.settle_held_lists();
        let _appearance = self.card_appearance();
        let _operation = self.operation_span(Operation::Hover);
        let (marks, target) = self.resolve_hover_marks();
        if marks != self.hovered {
            self.hovered = marks;
            self.invalidate_presentation();
        }
        let text = self
            .pointer_position
            .is_some_and(|position| self.over_shown_text(position, target));
        // The very marks the next frame is drawn from, so the cursor and the
        // lit divider can never disagree about what the pointer is standing
        // on.
        self.name_cursor(&marks, text);
    }

    pub(crate) fn queue_pointer_motion(&mut self, position: (f64, f64)) {
        if let Some(context) = self.selection_context() {
            self.selection_performance
                .received(super::selection_performance::monotonic_us(), context);
        }
        self.pending_pointer_motion.replace(position);
    }

    pub(crate) fn drain_pointer_motion(&mut self) {
        if let Some(position) = self.pending_pointer_motion.take() {
            let _operation = self.operation_span(Operation::PointerMotion);
            let started = super::selection_performance::monotonic_us();
            let selection_before = self.selection_signature();
            self.update_pointer_position(Some(position));
            self.handle_pointer_drag(position);
            let selection_after = self.selection_signature();
            self.selection_performance.handled(
                started,
                super::selection_performance::monotonic_us(),
                selection_before != selection_after,
            );
            if selection_before != selection_after {
                self.selection_performance.pending_signature = selection_after;
            }
        }
    }

    /// Requests the desktop cursor using `pointer_enter_serial` (desktop resets to arrow on leave)
    /// and deduplicates via `standing_cursor` to avoid per-pixel Wayland cursor requests.
    pub(super) fn name_cursor(&mut self, marks: &HoverMarks, text: bool) {
        let Some(serial) = self.pointer_enter_serial else {
            self.standing_cursor = None;
            return;
        };
        let button = marks.button.map_or(PointerIcon::Default, |target| {
            let key = PressKey::of(target, &self.chats);
            self.buttons.state(&key, Some(&key), true).pointer_icon()
        });
        let wanted = named_cursor(
            button,
            sidebar_divider_is_taken(marks.sidebar_divider, self.pointer_drag),
            message_field_edge_is_taken(marks.message_field_edge, self.pointer_drag),
            text,
        );
        if self.standing_cursor == Some(wanted) {
            return;
        }
        if let Some(device) = &self.cursor_shape {
            device.set_shape(serial, wanted);
            self.standing_cursor = Some(wanted);
        }
    }

    pub(crate) fn button_at(&self, position: (f64, f64)) -> Option<ClickTarget> {
        self.click_target(position)
            .filter(|target| target.is_button())
    }

    /// Computes hover highlights and the hit `ClickTarget` in one pass so pointer motion lays out
    /// the conversation once and at most one target lights up.
    fn resolve_hover_marks(&self) -> (HoverMarks, Option<ClickTarget>) {
        let _card = self.hold_plan_card();
        let target = self
            .pointer_position
            .and_then(|position| self.click_target(position));
        let marks = HoverMarks {
            button: target.filter(|target| target.is_button()),
            blocked_try: matches!(target, Some(ClickTarget::BlockedTry)),
            restart_control: matches!(
                target,
                Some(ClickTarget::RestartSeedDesk | ClickTarget::BlockedRestart)
            ),
            chat_row: self.hovered_chat(),
            manager_event: self.hovered_manager_event(),
            window_control: self.hovered_window_control(),
            attention_badge: self.hovered_attention_badge(),
            chat_menu_item: self.hovered_chat_menu_item(),
            wishlist_menu_item: self.hovered_wishlist_menu_item(),
            picture_menu_item: self.hovered_picture_menu_item(),
            handover_menu_item: self.hovered_handover_menu_item(),
            text_menu_item: self.text_menu.as_ref().and_then(|menu| {
                text_menu_target(menu, self.pointer_position?, self.width, self.height)
            }),
            usage_menu_item: self.hovered_usage_menu_item(),
            account_menu_item: self.hovered_account_menu_item(),
            new_app_location_item: self
                .new_app_location_list_layout()
                .and_then(|layout| layout.row_at(self.pointer_position?)),
            pi_model_list_item: self
                .pointer_position
                .and_then(|position| self.pi_model_list_item_at(position)),
            picker_pi_model_field_hovered: matches!(target, Some(ClickTarget::PickerPiModelToggle)),
            chat_settings_menu_item: self.active_chat_settings_menu().and_then(|menu| {
                crate::chat_settings_menu_target(
                    &menu,
                    self.pointer_position?,
                    self.width,
                    self.height,
                )
            }),
            usage_row: self.hovered_usage_row(),
            worktree_path: matches!(target, Some(ClickTarget::OpenWorktree)),
            changed_file: match target {
                Some(ClickTarget::ChangedFile(position)) => Some(position),
                _ => None,
            },
            question_choice: match target {
                Some(ClickTarget::Question(QuestionControl::Choice(choice))) => Some(choice),
                _ => None,
            },
            transcript_jump: match target {
                Some(ClickTarget::TranscriptJump(end)) => Some(end),
                _ => None,
            },
            transcript_mark: match target {
                Some(ClickTarget::TranscriptMark(block)) => Some(block),
                _ => None,
            },
            code_block: match target {
                Some(ClickTarget::TranscriptCode(code)) => Some(code),
                _ => None,
            },
            transcript_inlay: match target {
                Some(
                    ClickTarget::TranscriptInlay(inlay) | ClickTarget::TranscriptPicture(inlay),
                ) => Some(inlay),
                _ => None,
            },
            find_control: match target {
                Some(ClickTarget::FindControl(control)) => Some(control),
                _ => None,
            },
            plan_card: target.filter(|target| {
                matches!(
                    target,
                    ClickTarget::PlanCardRow(_) | ClickTarget::PlanCardChat(_)
                )
            }),
            plan_view: match target {
                Some(ClickTarget::PlanView(control)) => Some(control),
                _ => None,
            },
            chat_search: match target {
                Some(ClickTarget::ChatSearch(action)) => Some(action),
                _ => None,
            },
            release_gate_mark: self
                .pointer_position
                .filter(|_| target.is_none())
                .and_then(|position| self.release_gate_page_at(position)?.mark_at(position)),
            flake_gate_row: self.hovered_flake_gate_row(),
            sidebar_divider: matches!(target, Some(ClickTarget::SidebarDivider)),
            message_field_edge: matches!(target, Some(ClickTarget::MessageFieldEdge)),
            pane_title: match target {
                Some(ClickTarget::ChatPane(index)) => Some(index),
                _ => None,
            },
        };
        (marks, target)
    }
}

struct PlacedPreparedBlock {
    top: i32,
    band_top: i32,
    band_bottom: i32,
    models: usize,
    accounts: Vec<bool>,
}

/// Maps each chat to its 0-based working-list index, or `None` when archived or being deleted
/// (hidden from the working list).
pub(crate) fn working_list_places<'a>(
    chats: impl Iterator<Item = (&'a str, bool)>,
) -> impl Iterator<Item = (&'a str, Option<u32>)> {
    let mut next = 0_u32;
    chats.map(move |(identity, unlisted)| {
        if unlisted {
            return (identity, None);
        }
        let place = next;
        next = next.saturating_add(1);
        (identity, Some(place))
    })
}

/// Push updated chat standings (queue, priority tuple) to `SDScheduler`
/// for any active or waiting requests belonging to those chats, matching
/// `req.chat_id` only. Best-effort: silent when `SDScheduler` is not listening
/// or predates `priority_tuples`.
pub(crate) fn sync_sdscheduler_chat_standings(
    shared_state_directory: &Path,
    standings: &[(String, String, Vec<i64>)],
) {
    if standings.is_empty() {
        return;
    }
    let socket = seeddesk_workflow::sdscheduler_ipc::socket_path(shared_state_directory);
    if !seeddesk_workflow::sdscheduler_ipc::is_listening(&socket) {
        return;
    }
    let Ok(status) =
        seeddesk_workflow::sdscheduler_ipc::status(&socket, std::time::Duration::from_secs(2))
    else {
        return;
    };
    if !status.features.iter().any(|f| f == "priority_tuples") {
        return;
    }
    let by_chat: std::collections::HashMap<&str, (&str, &[i64])> = standings
        .iter()
        .map(|(id, queue, priority)| (id.as_str(), (queue.as_str(), priority.as_slice())))
        .collect();
    let mut updates = Vec::new();
    let requests = status
        .active
        .iter()
        .map(|req| (req.id, req.chat_id.as_deref()))
        .chain(
            status
                .waiting
                .iter()
                .map(|req| (req.id, req.chat_id.as_deref())),
        );
    for (id, chat_id) in requests {
        let Some((queue, priority)) = chat_id.and_then(|cid| by_chat.get(cid).copied()) else {
            continue;
        };
        updates.push(seeddesk_workflow::sdscheduler_ipc::StandingUpdate {
            id,
            priority: Some(priority.to_vec()),
            queue: Some(queue.to_owned()),
        });
    }
    if !updates.is_empty() {
        let _ = seeddesk_workflow::sdscheduler_ipc::prioritize_updates(
            &socket,
            &updates,
            std::time::Duration::from_secs(2),
        );
    }
}
