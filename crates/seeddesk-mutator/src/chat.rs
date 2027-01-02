//! Frontend projection of a conversation (`Chat`), transcript find state, and rollback snapshots.
//! Authoritative conversation state (`ConversationCore`) lives in
//! `seeddesk-mutator-backend::conversation`.

use std::cell::{Cell, RefCell};
use std::mem;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use anyhow::{Context, Result};
use seeddesk_ui::text_edit::{Editor, LineSelection, TextPosition};
use seeddesk_ui::RetainedViewport;

use crate::{
    chat_title_text, current_match, draft_chat_links, find_matches, markdown, opening_title_text,
    resolve_pictures, short_oid, try_resolve_pictures_bounded, ChatAgent, ChatMessage, ChatSpend,
    ConversationCore, DraftFingerprint, DraftPicture, DraftRecall, DraftRecallStance,
    DraftRecallStep, EditHistory, FindMatch, FirstUserMessage, PreparedFleet,
    ProviderActivityBlockKey, QueuedMessage, Speaker, StartAccounts, TranscriptLayout,
    TranscriptMarkdownCache, TranscriptPictureCache, TranscriptScroll, TranscriptViewportKey,
    CHAT_TITLE_MAX_CHARACTERS, MAX_RETAINED_ACTIVITIES, MAX_TRANSCRIPT_FIND_MATCHES,
};

impl From<Chat> for ConversationCore {
    fn from(chat: Chat) -> Self {
        chat.core
    }
}

/// Single-chat find bar, discarded when switching or closing chats.
/// Cross-chat Ctrl+Shift+F (`crate::chat_search`) opens a chat with this bar positioned on the
/// chosen match.
pub(crate) struct TranscriptFind {
    pub(crate) paste_session: uuid::Uuid,
    pub(crate) query: Editor,
    /// Held as `TextPosition` rather than an index into `Self::matches` so streamed text doesn't
    /// renumber the reader's spot.
    /// `None` until opened, when it starts at the first visible line.
    pub(crate) cursor: Option<TextPosition>,
    pub(crate) matches: Vec<FindMatch>,
    /// Whether that search stopped at [`MAX_TRANSCRIPT_FIND_MATCHES`] instead
    /// of at the end of the conversation.
    pub(crate) truncated: bool,
    /// Cache key for `Self::matches`: unchanged line instances skip re-searching on subsequent
    /// frames.
    /// A streamed answer, rewrap, trim, or query edit replaces them and triggers a new search.
    pub(crate) found: Option<FoundIn>,
}

pub(crate) struct FoundIn {
    query: String,
    /// Held by Arc to prevent ABA pointer reuse if the markdown cache drops and reallocates a line
    /// array.
    lines: Vec<Arc<[markdown::Line]>>,
}

impl TranscriptFind {
    pub(crate) fn new() -> Self {
        Self {
            paste_session: uuid::Uuid::new_v4(),
            query: Editor::default(),
            cursor: None,
            matches: Vec::new(),
            truncated: false,
            found: None,
        }
    }

    /// Search the conversation `layout` lays out, unless this very query was
    /// already found in these very lines.
    pub(crate) fn reconcile(&mut self, layout: &TranscriptLayout) {
        let already_found = self.found.as_ref().is_some_and(|found| {
            found.query == self.query.text()
                && found.lines.len() == layout.line_groups().count()
                && found
                    .lines
                    .iter()
                    .zip(layout.line_groups())
                    .all(|(lines, group)| Arc::ptr_eq(lines, group))
        });
        if already_found {
            return;
        }
        let (matches, truncated) = find_matches(
            layout.text_lines().map(|line| line.text.as_str()),
            self.query.text(),
            MAX_TRANSCRIPT_FIND_MATCHES,
        );
        self.matches = matches;
        self.truncated = truncated;
        self.found = Some(FoundIn {
            query: self.query.text().to_owned(),
            lines: layout.line_groups().map(Arc::clone).collect(),
        });
    }

    /// Give up the found matches and the lines they were found in, so the
    /// conversation's own rendered markdown can be released without this
    /// keeping it alive. The next frame searches again.
    pub(crate) fn release(&mut self) {
        self.matches = Vec::new();
        self.truncated = false;
        self.found = None;
    }

    pub(crate) fn current(&self) -> Option<usize> {
        current_match(&self.matches, self.cursor)
    }

    /// The bytes this bar retains beyond the conversation's own rendered
    /// markdown, which [`FoundIn::lines`] only points into.
    pub(crate) fn retained_bytes(&self) -> usize {
        self.query
            .retained_text_bytes()
            .saturating_add(mem::size_of::<FindMatch>().saturating_mul(self.matches.capacity()))
            .saturating_add(self.found.as_ref().map_or(0, |found| {
                found.query.capacity().saturating_add(
                    mem::size_of::<Arc<[markdown::Line]>>().saturating_mul(found.lines.capacity()),
                )
            }))
    }
}

/// Frontend projection of a conversation; `core` stays separate because authoritative mutations
/// live in the per-chat host.
/// Lets frontends apply bounded snapshots without sending draft, selection, or scroll state to the
/// host.
#[derive(Debug)]
pub(crate) struct Chat {
    pub(crate) core: ConversationCore,
    pub(crate) history_index: Option<crate::HistoryIndex>,
    pub(crate) history_navigation: Option<std::sync::Arc<crate::HistoryNavigation>>,
    pub(crate) history_window: Option<crate::HistoryWindow>,
    pub(crate) history_waiting_view: Option<(usize, Vec<ChatMessage>)>,
    pub(crate) history_request: Option<crate::HistoryAnchor>,
    pub(crate) history_generation: u64,
    pub(crate) history_failure: Option<(u64, u64, u64)>,
    pub(crate) history_pixels: i32,
    /// Wheel navigation keeps a message position while an overlapping page is
    /// read. Explicit jumps instead use the requested history anchor.
    pub(crate) history_scroll: Option<TranscriptScroll>,
    pub(crate) history_target: Option<crate::HistoryTarget>,
    pub(crate) history_lifetime: Option<std::sync::Arc<()>>,
    pub(crate) input: Editor,
    /// Only this admitted editor command may consume the still-unchanged draft.
    pub(crate) dispatch_draft_claim: Option<uuid::Uuid>,
    pub(crate) draft_revision: Cell<u64>,
    pub(crate) draft_scale: Cell<f32>,
    pub(crate) draft_paint_pending: Cell<bool>,
    pub(crate) draft_paint_failed: Cell<bool>,
    pub(crate) draft_geometry: RefCell<crate::DraftGeometryCache>,
    /// The pictures the draft's marks stand for. They live and die with the
    /// draft: a field that is emptied for good forgets them, and until then
    /// undo can bring any of them back.
    pub(crate) pictures: Vec<DraftPicture>,
    /// Undo history of `input`. Like the draft itself, it belongs to this
    /// window and is deliberately not recorded.
    pub(crate) input_history: EditHistory,
    /// Arrow-key message recall cursor; `None` whenever the field is empty or has been user-edited.
    /// Belongs only to this window and is deliberately not persisted.
    pub(crate) recall: Option<DraftRecall>,
    /// Desired first visible line of the draft input, clamped on every use to the current text and
    /// caret line.
    /// Prevents a shrunk or sent draft from leaving the input scrolled past its content.
    pub(crate) input_scroll: usize,
    pub(crate) scroll: TranscriptScroll,
    pub(crate) selection: Option<LineSelection>,
    /// Cached parsed/measured transcript markdown; `RefCell` lets draw and hit-testing share it
    /// under `&Chat`.
    /// Non-durable and released whenever the chat becomes inactive.
    pub(crate) markdown_cache: RefCell<TranscriptMarkdownCache>,
    /// Decoded message pictures; `RefCell` lets draw and hit-testing share it under `&Chat`.
    /// Recomputable and released whenever the chat becomes inactive.
    pub(crate) picture_cache: RefCell<TranscriptPictureCache>,
    /// The exact immutable geometry shared by painting, hit testing,
    /// scrolling, inspection, and accessibility for the current state and
    /// viewport revision.
    pub(crate) transcript_layout_cache:
        RefCell<RetainedViewport<TranscriptViewportKey, TranscriptLayout>>,
    /// Changes whenever any fact shaping the transcript changes. This is
    /// separate from scroll and hover state, which consume geometry without
    /// changing it.
    pub(crate) layout_revision: Cell<u64>,
    /// Ephemeral source publication fence, stable during geometry-only work.
    pub(crate) source_revision: Cell<u64>,
    pub(crate) transcript_viewport_key: Cell<Option<TranscriptViewportKey>>,
    /// The construction of the retained transcript geometry that last asked
    /// for another loading pass, so a layout the window no longer draws asks
    /// once rather than on every frame.
    pub(crate) transcript_loading_requested: Cell<u64>,
    /// The chronological provider-activity blocks this frontend has expanded.
    /// The selection is intentionally neither durable nor sent to the host,
    /// and is bounded by the journal's retained call window.
    pub(crate) expanded_activity_blocks: Vec<ProviderActivityBlockKey>,
    /// An auxiliary-journal read problem must not become transcript content
    /// or make the conversation unreadable.
    pub(crate) activity_problem: Option<String>,
    /// Pending messages not yet delivered to the agent, oldest first (FIFO send order).
    /// Combines host-queued items (shared across windows) with this window's still-unconfirmed
    /// submissions.
    pub(crate) queued: Vec<QueuedMessage>,
    /// User-assigned display name overriding the first-message title.
    /// Stored in the store's sidecar name file rather than the transcript so the agent never sees
    /// it.
    pub(crate) custom_name: Option<String>,
    pub(crate) subagent_limit: crate::SubagentLimitSetting,
    pub(crate) subagent_limit_pending: bool,
    /// Mirrored from a shared store sidecar; hides the chat from the active sidebar list.
    /// Transcript and branch remain, while the linked worktree is removed once no agent or approved
    /// merge holds it.
    pub(crate) archived: bool,
    /// Whether archiving this wholly empty chat committed a deletion intent.
    /// Such an entry stays in memory only while its host and filesystem state
    /// are being reclaimed, and is listed in neither sidebar view.
    pub(crate) deleting: bool,
    /// While true, archived/deleting are optimistic only; do not retire the host or reclaim the
    /// checkout.
    pub(crate) archive_unstored: bool,
    /// Suppresses the title-bar attention sign (sidebar draws status as a ring) while active.
    /// Lives in a shared store sidecar; timed excuses are cleared on expiry by
    /// `Mutator::expire_chat_excuses`.
    pub(crate) excuse: Option<crate::ChatExcuse>,
    /// Scheduling priority from a shared store sidecar: gates, tests, and guests run before Merge
    /// Manager and other chats.
    /// Never preempts already-running work.
    pub(crate) high_priority: bool,
    /// Side-queue flag stored in the Priority sidecar; splits shared host capacity ~50/50 when both
    /// queues have waiting work.
    /// An idle queue yields its share to the other.
    pub(crate) side_queue: bool,
    /// Shared sidecar flag: auto-merges once the agent finishes and the gate accepts its exact
    /// commit.
    /// Queues revisions that would offer Try as Merge untested.
    pub(crate) auto_merge: bool,
    /// Shared sidecar flag preventing both window and merge-manager cleanup from removing the
    /// worktree on archive.
    pub(crate) keep_worktree: bool,
    /// Mirrored from `.done-v1` (`crate::done`): set by `mark_done` or the row menu, and cleared by
    /// any message reaching the agent.
    /// Sidebar draws a flag at the gate slot, filled once nothing remains to land.
    pub(crate) done: Option<crate::ChatDone>,
    /// Mirrored from `.coordinator-v1`; `None` when unset or unreadable (treated by all readers as
    /// non-coordinator).
    pub(crate) coordinator: Option<crate::CoordinatorSetting>,
    /// Mirrored from `.keep-going-v1` (`crate::keep_going`): host goal-reminder when the agent
    /// comes to rest.
    /// Defaults to off when the sidecar cannot be read.
    pub(crate) keep_going: crate::KeepGoingSetting,
    /// The extra files and folders the chat's agent may use, mirrored from
    /// its `.path-access-v1` sidecar (`store/path_access.rs`). None while
    /// the sidecar cannot be read.
    pub(crate) path_access: crate::ChatPathAccess,
    /// Mirrored from `.child-v1`: parent coordinator link, lifecycle flags, and parent-held commit.
    /// `None` for non-child chats or when the sidecar cannot be read.
    pub(crate) child: Option<crate::ChildSetting>,
    /// Mirrored from `.subtree-collapsed`; purely hides descendant rows in the sidebar without
    /// affecting execution or notifications.
    pub(crate) subtree_collapsed: bool,
    /// The plan the chat's agent keeps through the plan tools, mirrored from
    /// its `.plan-v1` record (`crate::plan`). `None` for every chat that
    /// keeps none, and while the record cannot be read.
    pub(crate) plan: Option<crate::plan::Plan>,
    /// What the chat last reported to the coordinator that started it,
    /// mirrored from its `.child-report-v1` record, so its coordinator's
    /// plan card and its own Finish line say how far its work has got.
    pub(crate) child_report: Option<crate::ChildReport>,
    /// Whether the person folded this chat's plan card to its header, in this
    /// window alone: the card is a view of the plan, and folding it changes
    /// nothing anybody else reads.
    pub(crate) plan_folded: bool,
    /// The plan card's sections the person opened (`true`) or closed
    /// (`false`) by pressing them, in this window alone, by section name.
    pub(crate) plan_sections: std::collections::BTreeMap<String, bool>,
    pub(crate) plan_selection: Option<seeddesk_ui::text_edit::LineSelection>,
    /// When the person last left this chat in this window, which is what
    /// "changed since you last looked" is measured from on their next visit.
    pub(crate) plan_left_unix_ms: Option<u64>,
    /// Items changed after this moment carry the changed mark while the chat
    /// stays open: the moment the person last left it before this visit.
    pub(crate) plan_marks_since: Option<u64>,
    /// Canonical commit OID landed by the merge manager, mirrored from `.merged` (displays the
    /// Canon badge).
    /// Despite the name, this records canonical landing—not an integration merge into the merge
    /// area.
    pub(crate) merged: Option<String>,
    /// Sidebar drag position mirrored from `.order`; placed chats sort before unplaced ones (which
    /// follow in creation order).
    pub(crate) order: Option<u32>,
    /// Mirrored from `.group`: identifies a fleet/manual chat group (seeded from the originating
    /// chat ID).
    /// Grouped chats move together on drag and show a shared bracket whenever >1 member is visible.
    pub(crate) group: Option<String>,
    /// Mirrored from `.spawned-by`: immutable creator chat ID shown as a sidebar thread (stays
    /// independent unlike `.group`).
    /// Also determines the primary recipient for `crate::question_routing`.
    pub(crate) spawned_by: Option<String>,
    /// Whether the store held inter-chat questions/messages at list time; causes the window to
    /// start the chat's host if idle (e.g., after restart).
    pub(crate) question_work_on_disk: bool,
    /// Unconsumed messages written by the preparing terminal; routed like linked-chat messages via
    /// `Mutator::follow_questions`.
    pub(crate) terminal_messages: Vec<crate::question_routing::ParentMessage>,
    /// Unsent opening messages from `.prepared` (FIFO); non-empty Enter queues here and empty Enter
    /// sends all.
    /// Cleared once the chat has spoken, after which messages send immediately.
    pub(crate) prepared: Vec<String>,
    /// Prevents shared `.prepared` sidecar refreshes from overwriting locally held messages whose
    /// store write failed.
    pub(crate) prepared_unstored: bool,
    /// True after sending a prepared opening while the new host is still starting up (before the
    /// store records it).
    /// Mirrored from the window outbox; reverts to prepared only if refused.
    pub(crate) opening_on_its_way: bool,
    /// Mirrored from `.starts`: extra model/count pairs spawned (each with its own worktree and
    /// identical opening) when the prepared opening is sent.
    pub(crate) fleet: PreparedFleet,
    /// Whether this window is holding a fleet the store would not take, which
    /// keeps the shared sidecar from taking that fleet back for exactly as
    /// long as [`Chat::prepared_unstored`] keeps a prepared message.
    pub(crate) fleet_unstored: bool,
    /// Which account each model of the opening starts on where one was
    /// chosen beside its line, mirrored from the shared `.start-accounts`
    /// sidecar. A model left out is started wherever the Mutator picks.
    pub(crate) start_accounts: StartAccounts,
    /// Whether this window is holding account choices the store would not
    /// take, exactly as [`Chat::fleet_unstored`] does for the fleet.
    pub(crate) start_accounts_unstored: bool,
    /// Mirrored from permanent `.quarantine-v1` (`crate::store::quarantine`), written before the
    /// transcript so it applies from frame 1.
    /// Fail-closed: `Unreadable` is treated as quarantined with trusted controls locked.
    pub(crate) quarantine: crate::store::QuarantineState,
    /// Local sidecar mutation generation. Background reads compare this
    /// token, so an A→B→A edit cannot be mistaken for unchanged state.
    pub(crate) sidecar_revision: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DraftContentSnapshot {
    text: String,
    resolved: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DraftProjectionSnapshot {
    pub(crate) input: Editor,
    /// Rollback relies on draft mutations only appending to pictures, never mutating existing
    /// entries.
    pub(crate) pictures_len: usize,
    pub(crate) input_history: EditHistory,
    input_scroll: usize,
    selection: Option<LineSelection>,
    recall: Option<DraftRecall>,
    dispatch_draft_claim: Option<uuid::Uuid>,
}

#[derive(Default)]
pub(crate) struct ProjectionRelease {
    pub(crate) released_undo: bool,
    pub(crate) released_selection: bool,
    pub(crate) released_rich_items: usize,
    pub(crate) released_cache_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProjectionMutationOutcome {
    Kept,
    KeptWithoutUndo,
}

pub(crate) fn settle_projection_mutation(
    chat: &mut Chat,
    _before: DraftProjectionSnapshot,
    other_retained_bytes: usize,
    limit: usize,
) -> ProjectionMutationOutcome {
    if other_retained_bytes.saturating_add(chat.retained_draft_projection_bytes()) <= limit {
        return ProjectionMutationOutcome::Kept;
    }
    let released_undo = !chat.input_history.undo.is_empty() || !chat.input_history.redo.is_empty();
    chat.input_history = EditHistory::default();
    let _ = chat.input.try_compact();
    if released_undo {
        ProjectionMutationOutcome::KeptWithoutUndo
    } else {
        ProjectionMutationOutcome::Kept
    }
}

impl Deref for Chat {
    type Target = ConversationCore;

    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

impl DerefMut for Chat {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.invalidate_layout();
        &mut self.core
    }
}

impl Chat {
    pub(crate) fn reading_history(&self) -> bool {
        (self.history_window.is_some() || self.history_waiting_view.is_some())
            && matches!(self.scroll, TranscriptScroll::Held { .. })
    }

    pub(crate) fn reader_messages(&self) -> &[ChatMessage] {
        if let Some(window) = self
            .history_window
            .as_ref()
            .filter(|_| self.reading_history())
        {
            &window.messages
        } else if let Some((_, messages)) = &self.history_waiting_view {
            messages
        } else {
            &self.core.messages
        }
    }

    pub(crate) fn reader_base(&self) -> usize {
        if let Some(window) = self
            .history_window
            .as_ref()
            .filter(|_| self.reading_history())
        {
            window.base
        } else if let Some((base, _)) = &self.history_waiting_view {
            *base
        } else {
            self.core.transcript_base
        }
    }

    /// Retain the already bounded painted source while a far jump is read.
    /// This copies at most the recent cache allowance; no durable text is
    /// parsed or read on the window thread.
    pub(crate) fn hold_current_reader(&mut self) -> Result<()> {
        if self.history_window.is_some() || self.history_waiting_view.is_some() {
            return Ok(());
        }
        self.history_waiting_view = Some((self.core.transcript_base, self.copy_live_messages()?));
        Ok(())
    }

    /// Keeps the held tail copy up to date while the live tail still contains the reader's anchor,
    /// preventing wheel-down from prematurely snapping past streamed text.
    /// Stops updating once the live tail trims/drops the anchor (falling back to durable history),
    /// and keeps the old copy on allocation failure.
    pub(crate) fn refresh_held_reader(&mut self) {
        if self.history_window.is_some()
            || self.history_request.is_some()
            || self.history_failure.is_some()
        {
            return;
        }
        let (Some((base, held)), TranscriptScroll::Held { message, .. }) =
            (&self.history_waiting_view, self.scroll)
        else {
            return;
        };
        if *base == self.core.transcript_base && *held == self.core.messages {
            return;
        }
        let live = message
            .checked_sub(self.core.transcript_base)
            .and_then(|rank| self.core.messages.get(rank));
        let read = message.checked_sub(*base).and_then(|rank| held.get(rank));
        if !live
            .zip(read)
            .is_some_and(|(live, read)| live.text.starts_with(&read.text))
        {
            return;
        }
        let Ok(messages) = self.copy_live_messages() else {
            return;
        };
        if self.core.transcript_selection_invalidated {
            // The lines a selection names were renumbered by the trim the
            // copy now takes over.
            self.selection = None;
        }
        self.history_waiting_view = Some((self.core.transcript_base, messages));
        self.invalidate_layout();
    }

    fn copy_live_messages(&self) -> Result<Vec<ChatMessage>> {
        let mut messages = Vec::new();
        messages
            .try_reserve_exact(self.core.messages.len())
            .context("reserve the pending reader window")?;
        for message in &self.core.messages {
            let mut text = String::new();
            text.try_reserve_exact(message.text.len())
                .context("retain the currently painted history text")?;
            text.push_str(&message.text);
            messages.push(ChatMessage {
                speaker: message.speaker,
                text,
                item_id: message.item_id.clone(),
                model: message.model,
                at_unix_ms: message.at_unix_ms,
            });
        }
        Ok(messages)
    }

    pub(crate) fn release_history_reader(&mut self) {
        if self.history_request.is_none()
            && self.history_index.is_none()
            && self.history_window.is_none()
            && self.history_waiting_view.is_none()
            && self.history_failure.is_none()
        {
            return;
        }
        self.history_generation = self.history_generation.wrapping_add(1);
        self.history_request = None;
        self.history_target = None;
        self.history_scroll = None;
        self.history_lifetime = None;
        self.history_window = None;
        self.history_waiting_view = None;
        self.history_failure = None;
        self.selection = None;
        self.invalidate_layout();
    }

    pub(crate) fn install_history_window(
        &mut self,
        index: crate::HistoryIndex,
        window: crate::HistoryWindow,
    ) {
        let anchor = window.anchor;
        self.history_failure = None;
        self.history_index = Some(index);
        self.history_window = Some(window);
        self.history_waiting_view = None;
        self.history_request = None;
        self.scroll = self
            .history_scroll
            .take()
            .unwrap_or(TranscriptScroll::Held {
                message: anchor.message,
                pixels: self.history_pixels,
            });
        self.selection = None;
        self.invalidate_layout();
    }

    pub(crate) fn new(agent: ChatAgent) -> Self {
        Self {
            core: ConversationCore::new(agent),
            history_index: None,
            history_navigation: None,
            history_window: None,
            history_waiting_view: None,
            history_request: None,
            history_generation: 0,
            history_failure: None,
            history_pixels: 0,
            history_scroll: None,
            history_target: None,
            history_lifetime: None,
            input: Editor::default(),
            dispatch_draft_claim: None,
            draft_revision: Cell::new(0),
            draft_scale: Cell::new(1.0),
            draft_paint_pending: Cell::new(false),
            draft_paint_failed: Cell::new(false),
            draft_geometry: RefCell::new(crate::DraftGeometryCache::default()),
            pictures: Vec::new(),
            input_history: EditHistory::default(),
            recall: None,
            input_scroll: 0,
            scroll: TranscriptScroll::Newest,
            selection: None,
            markdown_cache: RefCell::new(TranscriptMarkdownCache::default()),
            picture_cache: RefCell::new(TranscriptPictureCache::default()),
            transcript_layout_cache: RefCell::new(RetainedViewport::default()),
            layout_revision: Cell::new(1),
            source_revision: Cell::new(1),
            transcript_viewport_key: Cell::new(None),
            transcript_loading_requested: Cell::new(0),
            expanded_activity_blocks: Vec::new(),
            activity_problem: None,
            queued: Vec::new(),
            custom_name: None,
            subagent_limit: crate::SubagentLimitSetting::default(),
            subagent_limit_pending: false,
            archived: false,
            deleting: false,
            archive_unstored: false,
            excuse: None,
            high_priority: false,
            side_queue: false,
            auto_merge: false,
            keep_worktree: false,
            done: None,
            coordinator: None,
            keep_going: crate::KeepGoingSetting::default(),
            path_access: crate::ChatPathAccess::default(),
            child: None,
            subtree_collapsed: false,
            plan: None,
            child_report: None,
            plan_folded: false,
            plan_sections: std::collections::BTreeMap::new(),
            plan_selection: None,
            plan_left_unix_ms: None,
            plan_marks_since: None,
            merged: None,
            order: None,
            group: None,
            spawned_by: None,
            question_work_on_disk: false,
            terminal_messages: Vec::new(),
            prepared: Vec::new(),
            prepared_unstored: false,
            opening_on_its_way: false,
            fleet: PreparedFleet::default(),
            fleet_unstored: false,
            start_accounts: StartAccounts::default(),
            start_accounts_unstored: false,
            quarantine: crate::store::QuarantineState::Absent,
            sidecar_revision: 1,
        }
    }

    /// Call only on synchronous reader actions meant to jump to the end; async arrivals must not
    /// override scroll.
    pub(crate) fn follow_newest_after_reader_action(&mut self) {
        self.release_history_reader();
        self.scroll = TranscriptScroll::Newest;
    }

    pub(crate) fn bump_sidecar_revision(&mut self) {
        self.sidecar_revision = self.sidecar_revision.wrapping_add(1).max(1);
        self.invalidate_layout();
    }

    /// Confirm a saved sidebar position without invalidating the conversation.
    /// The observation revision still fences reads begun before this save.
    pub(crate) fn set_sidebar_order(&mut self, place: u32) {
        self.order = Some(place);
        self.sidecar_revision = self.sidecar_revision.wrapping_add(1).max(1);
    }

    /// Updates spend directly without invalidating transcript geometry (DerefMut on core would
    /// defeat retention).
    pub(crate) fn absorb_sidebar_spend(&mut self, observed: &ChatSpend) -> bool {
        self.core.spend.absorb(observed)
    }

    pub(crate) fn take_unreadable_spend_notice(&mut self) -> Option<String> {
        if self.core.spend_unreadable_notified {
            return None;
        }
        let crate::SpendAvailability::Unreadable { reason } = &self.core.spend_availability else {
            return None;
        };
        let notice = format!("{}: its recorded cost could not be read ({reason}). Its cost is shown as unreadable; new costs are counted and saved separately until the record can be read.", self.title());
        self.core.spend_unreadable_notified = true;
        Some(notice)
    }

    pub(crate) fn invalidate_draft_layout(&self) {
        self.draft_revision
            .set(self.draft_revision.get().wrapping_add(1));
        self.draft_geometry.borrow_mut().invalidate_from(0);
    }

    #[cfg(test)]
    pub(crate) fn message_field_layout(
        &self,
        font: &crate::Font,
        sidebar: i32,
        width: i32,
    ) -> std::cell::Ref<'_, crate::DraftGeometry> {
        self.message_field_layout_with_rows(font, sidebar, width, crate::PICTURE_ROWS)
    }

    #[cfg(test)]
    pub(crate) fn message_field_layout_with_height(
        &self,
        font: &crate::Font,
        sidebar: i32,
        width: i32,
        height: i32,
    ) -> std::cell::Ref<'_, crate::DraftGeometry> {
        let rows =
            crate::message_field_room(sidebar, width.max(0) as u32, height, self.agent.is_mixed())
                .clamp(1, crate::PICTURE_ROWS);
        self.message_field_layout_with_rows(font, sidebar, width, rows)
    }

    pub(crate) fn message_field_layout_with_rows(
        &self,
        font: &crate::Font,
        sidebar: i32,
        width: i32,
        picture_rows: i32,
    ) -> std::cell::Ref<'_, crate::DraftGeometry> {
        if !self
            .draft_geometry
            .borrow()
            .matches(font, self, sidebar, width, picture_rows)
        {
            self.draft_paint_failed.set(false);
            self.draft_paint_pending.set(false);
            self.draft_geometry
                .borrow_mut()
                .prepare(font, self, sidebar, width, picture_rows);
        }
        std::cell::Ref::map(self.draft_geometry.borrow(), |cache| &cache.geometry)
    }

    pub(crate) fn continue_draft_loading(&self, font: &crate::Font) -> bool {
        self.draft_geometry
            .borrow_mut()
            .advance(font, self.input.text(), &self.pictures)
            | self.draft_paint_pending.replace(false)
    }

    pub(crate) fn invalidate_layout(&self) {
        self.source_revision
            .set(self.source_revision.get().wrapping_add(1).max(1));
        self.invalidate_geometry();
    }

    /// Take a finished thumbnail, or its absence, and lay out again only the
    /// messages that show it. False when nobody waits for it any more.
    pub(crate) fn adopt_thumbnail(
        &self,
        generation: uuid::Uuid,
        path: &std::path::Path,
        thumbnail: Option<crate::DrawnPicture>,
    ) -> bool {
        let adopted = self
            .picture_cache
            .borrow_mut()
            .complete_video(generation, path, thumbnail);
        if adopted {
            self.markdown_cache.borrow_mut().release_picture(path);
            self.invalidate_geometry();
        }
        adopted
    }

    pub(crate) fn invalidate_geometry(&self) {
        self.layout_revision
            .set(self.layout_revision.get().wrapping_add(1).max(1));
    }

    /// Whether the thinking indicator stood on screen in the conversation as
    /// it was last laid out, scrolled as it is now: `None` while no retained
    /// layout carries the indicator, so nothing is known of where it stands.
    pub(crate) fn thinking_indicator_on_screen(&self) -> Option<bool> {
        let layouts = self.transcript_layout_cache.borrow();
        let layout = layouts.retained()?;
        let index = layout.thinking_index()?;
        let shown = layout
            .visible_blocks(layout.offset_from_end(self.scroll))
            .any(|(at, _)| at == index);
        Some(shown)
    }

    /// Requests at most one additional layout pass per drawn geometry for remaining placeholders
    /// (caller must schedule that frame).
    /// Paused while `self.selection` is held so laying out earlier messages cannot shift
    /// line-addressed selection.
    pub(crate) fn continue_transcript_loading(&self) -> bool {
        if self.selection.is_some() {
            return false;
        }
        let layouts = self.transcript_layout_cache.borrow();
        let construction = layouts.builds();
        if !(self.markdown_cache.borrow().active_pending()
            || layouts.retained().is_some_and(|layout| layout.loading))
            || self.transcript_loading_requested.get() == construction
        {
            return false;
        }
        drop(layouts);
        self.transcript_loading_requested.set(construction);
        self.invalidate_geometry();
        true
    }

    /// Toggles one provider-activity block while pruning stale keys from prior trims so retained
    /// keys stay bounded by the activity projection.
    pub(crate) fn toggle_provider_activity_block(&mut self, key: ProviderActivityBlockKey) {
        if let Some(index) = self
            .expanded_activity_blocks
            .iter()
            .position(|expanded| *expanded == key)
        {
            self.expanded_activity_blocks.remove(index);
            self.invalidate_geometry();
            return;
        }
        let transcript_base = self.transcript_base;
        self.expanded_activity_blocks
            .retain(|expanded| expanded.after_transcript_ordinal >= transcript_base);
        if self.expanded_activity_blocks.len() >= MAX_RETAINED_ACTIVITIES {
            self.expanded_activity_blocks.remove(0);
        }
        self.expanded_activity_blocks.push(key);
        self.invalidate_geometry();
    }

    /// Clears line-indexed `selection` when a transcript trim invalidates it (unless reading
    /// history).
    /// Scroll position survives untouched because it anchors to durable messages rather than
    /// retained-window offsets.
    pub(crate) fn reconcile_core_projection(&mut self) {
        if mem::take(&mut self.core.transcript_selection_invalidated) && !self.reading_history() {
            self.selection = None;
        }
    }

    /// Takes a rollback snapshot for the window memory contract and clears `recall` so user-edited
    /// drafts aren't overwritten by arrow recall.
    /// `try_recall` mutates through here too and re-sets `recall` within the same transaction.
    pub(crate) fn begin_draft_mutation(&mut self) -> Result<DraftProjectionSnapshot> {
        let snapshot = self.draft_projection_snapshot()?;
        self.dispatch_draft_claim = None;
        self.invalidate_draft_layout();
        self.recall = None;
        Ok(snapshot)
    }

    pub(crate) fn draft_projection_snapshot(&self) -> Result<DraftProjectionSnapshot> {
        Ok(DraftProjectionSnapshot {
            input: self
                .input
                .try_clone()
                .context("reserve draft rollback text")?,
            pictures_len: self.pictures.len(),
            input_history: self.input_history.try_clone()?,
            input_scroll: self.input_scroll,
            selection: self.selection,
            recall: self.recall,
            dispatch_draft_claim: self.dispatch_draft_claim,
        })
    }

    #[cfg(test)]
    pub(crate) fn matches_draft_projection(&self, saved: &DraftProjectionSnapshot) -> bool {
        self.input == saved.input
            && self.pictures.len() == saved.pictures_len
            && self.input_history == saved.input_history
            && self.input_scroll == saved.input_scroll
            && self.selection == saved.selection
            && self.recall == saved.recall
            && self.dispatch_draft_claim == saved.dispatch_draft_claim
    }

    /// A submitted message owns content, independent of caret and reader state.
    pub(crate) fn draft_content_snapshot(&self) -> Result<DraftContentSnapshot> {
        let mut text = String::new();
        text.try_reserve_exact(self.input.text().len())?;
        text.push_str(self.input.text());
        Ok(DraftContentSnapshot {
            text,
            resolved: self.try_draft_message()?,
        })
    }

    pub(crate) fn matches_draft_content(&self, saved: &DraftContentSnapshot) -> bool {
        self.input.text() == saved.text
            && self
                .try_draft_message()
                .is_ok_and(|resolved| resolved == saved.resolved)
    }

    #[cfg(test)]
    pub(crate) fn rollback_snapshot_bytes(&self) -> usize {
        self.input
            .text()
            .len()
            .saturating_add(self.input_history.rollback_snapshot_bytes())
    }

    pub(crate) fn restore_draft_projection(&mut self, snapshot: DraftProjectionSnapshot) {
        self.input = snapshot.input;
        self.pictures.truncate(snapshot.pictures_len);
        self.input_history = snapshot.input_history;
        self.input_scroll = snapshot.input_scroll;
        self.selection = snapshot.selection;
        self.recall = snapshot.recall;
        self.dispatch_draft_claim = snapshot.dispatch_draft_claim;
    }

    /// Take over the draft written into `placeholder`, the row that stood in
    /// for this chat until its durable record was read back: the field, its
    /// rich items, its undo history and where it was scrolled and walking.
    pub(crate) fn take_draft_from(&mut self, placeholder: &mut Chat) {
        self.dispatch_draft_claim = None;
        placeholder.dispatch_draft_claim = None;
        self.draft_revision.set(placeholder.draft_revision.get());
        self.input = mem::take(&mut placeholder.input);
        self.pictures = mem::take(&mut placeholder.pictures);
        self.input_history = mem::take(&mut placeholder.input_history);
        self.input_scroll = placeholder.input_scroll;
        self.recall = placeholder.recall.take();
    }

    pub(crate) fn retained_projection_bytes(&self) -> usize {
        self.retained_draft_projection_bytes()
            .saturating_add(self.activity.retained_bytes())
            .saturating_add(
                mem::size_of::<ProviderActivityBlockKey>()
                    .saturating_mul(self.expanded_activity_blocks.capacity()),
            )
            .saturating_add(self.draft_geometry.borrow().retained_bytes())
            .saturating_add(self.markdown_cache.borrow().allocation_bytes())
            .saturating_add(self.picture_cache.borrow().allocation_bytes())
            .saturating_add(
                self.transcript_layout_cache
                    .borrow()
                    .retained()
                    .map_or(0, TranscriptLayout::retained_bytes),
            )
            .saturating_add(
                self.queued
                    .iter()
                    .fold(0_usize, |bytes, message| {
                        bytes.saturating_add(message.retained_bytes())
                    })
                    .saturating_add(
                        mem::size_of::<QueuedMessage>().saturating_mul(self.queued.capacity()),
                    ),
            )
    }

    pub(crate) fn retained_draft_projection_bytes(&self) -> usize {
        self.input
            .retained_text_bytes()
            .saturating_add(self.input_history.retained_bytes())
            .saturating_add(mem::size_of::<DraftPicture>().saturating_mul(self.pictures.capacity()))
            .saturating_add(self.pictures.iter().fold(0usize, |bytes, picture| {
                bytes.saturating_add(picture.retained_bytes())
            }))
            .saturating_add(self.selection.as_ref().map_or(0, mem::size_of_val))
    }

    /// Drops recomputable/navigational state when inactive while keeping the current unsent draft
    /// and its referenced rich items intact.
    /// Releasing undo history also frees rich items reachable only from old editor snapshots.
    pub(crate) fn release_inactive_projection(&mut self) -> ProjectionRelease {
        self.release_history_reader();
        self.history_index = None;
        self.history_navigation = None;
        let released_undo =
            !self.input_history.undo.is_empty() || !self.input_history.redo.is_empty();
        self.input_history = EditHistory::default();
        let _ = self.input.try_compact();
        let draft_cache_bytes = self.draft_geometry.borrow().retained_bytes();
        self.draft_geometry.borrow_mut().release();
        let released_selection = self.selection.take().is_some();
        let before = self.pictures.len();
        let draft = self.input.text();
        self.pictures.retain(|picture| draft.contains(picture.mark));
        let mut compact_pictures = Vec::new();
        if compact_pictures
            .try_reserve_exact(self.pictures.len())
            .is_ok()
        {
            compact_pictures.append(&mut self.pictures);
            self.pictures = compact_pictures;
        }
        let mut layout_cache = self.transcript_layout_cache.borrow_mut();
        let layout_bytes = layout_cache
            .retained()
            .map_or(0, TranscriptLayout::retained_bytes);
        layout_cache.release();
        ProjectionRelease {
            released_undo,
            released_selection,
            released_rich_items: before.saturating_sub(self.pictures.len()),
            released_cache_bytes: self
                .markdown_cache
                .borrow_mut()
                .release()
                .saturating_add(self.picture_cache.borrow_mut().release())
                .saturating_add(layout_bytes)
                .saturating_add(draft_cache_bytes),
        }
    }
}

impl Chat {
    pub(crate) fn title(&self) -> String {
        match &self.custom_name {
            Some(name) => chat_title_text(name),
            None => self.fallback_title(),
        }
    }
}

impl Chat {
    /// Fallback title precedence: repair identity -> first user message -> prepared/in-flight
    /// opening -> draft prefix.
    /// Keeps an in-flight opening's text during the multi-second host startup so the title doesn't
    /// flash "New chat".
    pub(crate) fn fallback_title(&self) -> String {
        if let Some(repair) = &self.repair {
            return chat_title_text(&format!("Merge repair {}", short_oid(&repair.base_oid)));
        }
        if let Some(title) = self.spoken_title.as_deref() {
            return title.to_owned();
        }
        match self
            .queued_to_show()
            .first()
            .map(|message| message.text.as_str())
            .or_else(|| self.prepared.first().map(String::as_str))
        {
            Some(opening) => opening_title_text(opening),
            None => {
                let cache = self.draft_geometry.borrow();
                match cache.draft_title(self) {
                    Some(title) if !title.is_empty() => {
                        chat_title_text(&resolve_pictures(title, &self.pictures))
                    }
                    Some(_) => "New chat".to_owned(),
                    None => {
                        // A title is a short projection. The layout work slices
                        // discover words beyond this initial visible prefix.
                        let prefix = self
                            .input
                            .text()
                            .chars()
                            .take(CHAT_TITLE_MAX_CHARACTERS + 1)
                            .collect::<String>();
                        chat_title_text(&resolve_pictures(&prefix, &self.pictures))
                    }
                }
            }
        }
    }

    /// What this chat's message field would send: the draft with every
    /// picture standing as the path it names, trimmed as a message is.
    #[cfg(test)]
    pub(crate) fn draft_message(&self) -> String {
        self.try_draft_message()
            .expect("prepare test draft message")
    }

    pub(crate) fn draft_chat_links(&self) -> Vec<String> {
        draft_chat_links(self.input.text(), &self.pictures)
    }

    pub(crate) fn try_draft_message(&self) -> Result<String> {
        let mut text = try_resolve_pictures_bounded(self.input.text(), &self.pictures, usize::MAX)?;
        let trimmed = text.trim();
        let start = trimmed.as_ptr() as usize - text.as_ptr() as usize;
        let end = start + trimmed.len();
        text.truncate(end);
        if start > 0 {
            text.drain(..start);
        }
        Ok(text)
    }

    /// User messages derived from `self.messages` (oldest first) so recall stays synced with the
    /// transcript across windows.
    /// Excludes truncated/partial messages so a keystroke can never resend a mutilated
    /// prefix-stripped copy.
    pub(crate) fn recallable_drafts(&self) -> Vec<&str> {
        self.messages
            .iter()
            .enumerate()
            .filter(|(index, message)| {
                message.speaker == Speaker::User
                    && !self
                        .truncated_transcript_ordinals
                        .contains(&self.transcript_base.saturating_add(*index))
            })
            .map(|(_, message)| message.text.as_str())
            .chain(self.prepared.iter().map(String::as_str))
            .chain(self.queued.iter().map(|message| message.text.as_str()))
            .filter(|text| !text.trim().is_empty())
            .collect()
    }

    pub(crate) fn recall_stance(&self) -> DraftRecallStance {
        if self.input.text().is_empty() {
            return DraftRecallStance::Empty;
        }
        match self.recall {
            Some(recall) if recall.placed.matches(self.input.text()) => {
                DraftRecallStance::Walked(recall.steps_back)
            }
            _ => DraftRecallStance::Written,
        }
    }

    /// Where one press of the arrows carries the walk, or `None` while the
    /// arrows belong to the caret and while the walk has nowhere left to go.
    pub(crate) fn recall_step(&self, back: bool) -> Option<DraftRecallStep> {
        let standing = match self.recall_stance() {
            DraftRecallStance::Written => return None,
            DraftRecallStance::Empty => None,
            DraftRecallStance::Walked(steps_back) => Some(steps_back),
        };
        let oldest = self.recallable_drafts().len().checked_sub(1)?;
        // A history that shrank under a standing walk — a trimmed transcript,
        // a message another window sent — carries the walk to the oldest
        // message still there rather than off the end of the list.
        let standing = standing.map(|steps_back| steps_back.min(oldest));
        match (standing, back) {
            (None, true) => Some(DraftRecallStep::Stand(0)),
            (Some(steps_back), true) => {
                (steps_back < oldest).then(|| DraftRecallStep::Stand(steps_back.saturating_add(1)))
            }
            (None, false) => None,
            (Some(0), false) => Some(DraftRecallStep::Leave),
            (Some(steps_back), false) => Some(DraftRecallStep::Stand(steps_back.saturating_sub(1))),
        }
    }

    /// Replaces the field as a single Ctrl+Z undo step via the paste path so recalled text obeys
    /// the draft size ceiling.
    pub(crate) fn try_recall(&mut self, step: DraftRecallStep) -> Result<()> {
        let mut recalled = String::new();
        if let DraftRecallStep::Stand(steps_back) = step {
            let history = self.recallable_drafts();
            let Some(text) = history
                .len()
                .checked_sub(1)
                .and_then(|oldest| oldest.checked_sub(steps_back))
                .and_then(|index| history.get(index).copied())
            else {
                return Ok(());
            };
            recalled
                .try_reserve_exact(text.len())
                .context("reserve the recalled message")?;
            recalled.push_str(text);
        }
        self.input.select_all();
        self.input_history.try_paste(&mut self.input, &recalled)?;
        // Fingerprint the truncated input text rather than recalled so ceiling-clipped recalls
        // still match.
        let placed = DraftFingerprint::of(self.input.text());
        self.recall = match step {
            DraftRecallStep::Stand(steps_back) => Some(DraftRecall { steps_back, placed }),
            DraftRecallStep::Leave => None,
        };
        Ok(())
    }

    /// A terminal result consumes only its original editor, never later work.
    pub(crate) fn finish_dispatch_draft(&mut self, request_id: &str, accepted: bool) {
        if self
            .dispatch_draft_claim
            .is_some_and(|claim| uuid::Uuid::parse_str(request_id).ok() == Some(claim))
        {
            self.dispatch_draft_claim = None;
            if accepted {
                self.clear_draft();
            }
        }
    }

    /// Clears draft, undo history, and `pictures` together since nothing remains to restore picture
    /// marks.
    /// Also resets `recall` so sending and manual deletion behave identically for arrow recall.
    pub(crate) fn clear_draft(&mut self) {
        self.dispatch_draft_claim = None;
        self.input.clear();
        self.input_history.reset();
        self.pictures.clear();
        self.recall = None;
    }
}

impl Chat {
    /// Returns unsent prepared opening messages, or `&[]` once `has_spoken()` is true so store-sync
    /// lag cannot show the opening twice.
    pub(crate) fn prepared_to_send(&self) -> &[String] {
        if self.has_spoken() {
            &[]
        } else {
            &self.prepared
        }
    }

    /// True while the opening has not yet been sent; fleet models, counts, and accounts can only be
    /// edited before dispatch.
    pub(crate) fn opening_awaits_start(&self) -> bool {
        !self.prepared_to_send().is_empty() && !self.opening_on_its_way
    }

    /// Returns queued messages to display, suppressed while `prepared_to_send()` is non-empty so an
    /// opening-in-flight isn't drawn twice.
    pub(crate) fn queued_to_show(&self) -> &[QueuedMessage] {
        if self.prepared_to_send().is_empty() {
            &self.queued
        } else {
            &[]
        }
    }

    /// Returns the exact first user message for reuse as a template, or `None` if dropped/shortened
    /// by a bounded transcript (never substitutes a later message or suffix).
    pub(crate) fn first_user_message(&self) -> Option<(FirstUserMessage, &str)> {
        if let Some(window) = self
            .history_window
            .as_ref()
            .filter(|_| self.reading_history())
        {
            if window.base != 0 {
                return None;
            }
            let (index, message) = window
                .messages
                .iter()
                .enumerate()
                .find(|(_, message)| message.speaker == Speaker::User)?;
            if window.portions[index] != (0..window.lengths[index]) {
                return None;
            }
            return Some((FirstUserMessage::Recorded(index), &message.text));
        }
        if self.has_spoken() {
            if self.transcript_base != 0 {
                return None;
            }
            let (index, message) = self
                .messages
                .iter()
                .enumerate()
                .find(|(_, message)| message.speaker == Speaker::User)?;
            if self.truncated_transcript_ordinals.contains(&index) {
                return None;
            }
            return Some((FirstUserMessage::Recorded(index), &message.text));
        }
        if let Some((index, message)) = self.queued_to_show().iter().enumerate().next() {
            return Some((FirstUserMessage::Queued(index), &message.text));
        }
        self.prepared_to_send()
            .iter()
            .enumerate()
            .next()
            .map(|(index, text)| (FirstUserMessage::Prepared(index), text.as_str()))
    }

    /// Whether selecting a template may fill this chat's draft. A draft is
    /// deliberately not a message yet; recorded, queued, and prepared work
    /// all are, including a prepared opening another window wrote.
    pub(crate) fn has_no_messages(&self) -> bool {
        self.transcript_messages_total == 0
            && self.queued_to_show().is_empty()
            && self.prepared_to_send().is_empty()
    }

    /// Effective fleet to spawn on send; defaults to single-chat once no prepared opening remains
    /// (ignoring lagging store state).
    /// Single choke point clamping both UI steppers and hand-written `.starts` sidecars.
    pub(crate) fn fleet_to_send(&self) -> PreparedFleet {
        if self.prepared_to_send().is_empty() {
            PreparedFleet::default()
        } else if self.fleet.own > 0 {
            self.fleet.normalized_for_origin(self.agent)
        } else {
            self.fleet.sanitized()
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::tests_prelude::*;

    #[test]
    fn sidebar_spend_polling_preserves_retained_transcript_geometry() {
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
        let revision = chat.layout_revision.get();
        let observed = ChatSpend {
            claude_usd: 1.25,
            ..ChatSpend::default()
        };

        assert!(chat.absorb_sidebar_spend(&observed));
        assert_eq!(chat.core.spend, observed);
        assert_eq!(chat.layout_revision.get(), revision);

        assert!(!chat.absorb_sidebar_spend(&observed));
        assert_eq!(
            chat.layout_revision.get(),
            revision,
            "an unchanged periodic observation cannot expire transcript geometry"
        );
    }

    #[test]
    fn the_opening_stays_the_opening_while_a_loading_conversation_trims() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000002241";
        let mut recorder = store
            .create_recorder(&test_created_record(identity, 1))
            .unwrap();
        recorder
            .record(&TranscriptRecord::User {
                item: Some("opening".to_owned()),
                text: "the actual opening".to_owned(),
                at_unix_ms: Some(1),
            })
            .unwrap();
        drop(recorder);
        let (index, window) = crate::read_history_window(
            &store.log_path(identity),
            identity,
            None,
            crate::HistoryAnchor::default(),
            None,
            || true,
        )
        .unwrap();
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        chat.install_history_window(index, window);
        for turn in 0..1200 {
            chat.core.apply_record(&TranscriptRecord::Final {
                item: format!("answer-{turn}"),
                text: "later".repeat(300),
                model: None,
                at_unix_ms: Some(2),
            });
            chat.reconcile_core_projection();
        }
        assert!(chat.core.transcript_base > 0);
        assert_eq!(
            chat.reader_messages()[0].item_id.as_deref(),
            Some("opening")
        );
        assert_eq!(chat.reader_messages()[0].text, "the actual opening");
        assert_eq!(chat.reader_base(), 0);
    }

    /// Recurring notices on a dropped message create a new message, making heavily trimmed
    /// projections count higher `transcript_messages_total` than the host.
    /// Prevents comparing one projection's total as an ordinal in another (which hides chats from
    /// the attention sign and feed).
    #[test]
    fn a_harder_trimmed_projection_counts_more_messages_than_its_host() {
        fn total_under(message_limit: usize, byte_limit: usize) -> usize {
            let mut chat = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
            let stall = |text: &str| TranscriptRecord::Notice {
                item: "turn-1-stall".to_owned(),
                text: text.to_owned(),
                at_unix_ms: None,
            };
            chat.apply_record(&stall("the turn has gone quiet"));
            for index in 0..8 {
                chat.apply_record(&TranscriptRecord::Delta {
                    item: format!("answer-{index}"),
                    text: "answering at length. ".repeat(64),
                    model: None,
                    at_unix_ms: None,
                });
                chat.trim_retained_transcript_to(message_limit, byte_limit);
            }
            // The same notice again, once its message may or may not still be
            // retained. Nothing about the durable log differs between the two
            // readers; only how much of it each was holding.
            chat.apply_record(&stall("the turn has gone quiet again"));
            chat.transcript_messages_total
        }

        let host = total_under(1_024, MAX_RETAINED_TRANSCRIPT_BYTES);
        let inactive_window = total_under(2, 512);
        assert_eq!(host, 9, "one notice and eight answers stand in the log");
        assert_eq!(
            inactive_window,
            host + 1,
            "the window that dropped the notice counted it a second time"
        );
    }

    #[test]
    fn a_current_reader_action_opts_back_into_following_the_end() {
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        chat.scroll = TranscriptEnd::Top.scroll();
        chat.follow_newest_after_reader_action();
        assert_eq!(chat.scroll, TranscriptScroll::Newest);
    }

    #[test]
    fn prefix_trims_invalidate_selection_without_moving_the_reader() {
        for (text, limit) in [
            (
                "é".repeat(MAX_RETAINED_MESSAGE_BYTES),
                MAX_RETAINED_TRANSCRIPT_BYTES,
            ),
            ("é".repeat(100), 80),
        ] {
            let mut chat = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
            chat.messages.push(ChatMessage {
                speaker: Speaker::Agent,
                text,
                item_id: None,
                model: None,
                at_unix_ms: None,
            });
            let held = TranscriptScroll::Held {
                message: 0,
                pixels: 40,
            };
            chat.scroll = held;
            chat.selection = Some(LineSelection::begin(TextPosition { line: 0, byte: 0 }));
            chat.trim_retained_transcript_to(4, limit);
            assert_eq!(chat.transcript_base, 0);
            assert!(chat.transcript_selection_invalidated);
            assert!(chat.messages[0].text.ends_with('é'));
            chat.trim_retained_transcript_to(4, limit);
            assert!(
                chat.transcript_selection_invalidated,
                "a no-op never consumes the fence"
            );
            chat.reconcile_core_projection();
            assert!(chat.selection.is_none());
            assert_eq!(chat.scroll, held);
            chat.selection = Some(LineSelection::begin(TextPosition { line: 0, byte: 0 }));
            chat.trim_retained_transcript_to(4, limit);
            chat.reconcile_core_projection();
            assert!(
                chat.selection.is_some(),
                "no rewrite preserves the selection"
            );
            chat.messages[0]
                .text
                .push_str(&"é".repeat(MAX_RETAINED_MESSAGE_BYTES));
            chat.trim_retained_transcript_to(4, limit);
            chat.reconcile_core_projection();
            assert!(chat.selection.is_none());
        }
    }

    #[test]
    fn a_bounded_trim_takes_the_selection_and_leaves_the_reader_where_they_are() {
        for held in [
            TranscriptEnd::Top.scroll(),
            TranscriptScroll::Held {
                message: 6,
                pixels: 40,
            },
        ] {
            let mut chat = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
            for index in 0..8 {
                chat.messages.push(ChatMessage {
                    speaker: Speaker::Agent,
                    text: format!("message {index}"),
                    item_id: None,
                    model: None,
                    at_unix_ms: None,
                });
            }
            chat.scroll = held;
            chat.selection = Some(LineSelection::begin(TextPosition { line: 3, byte: 0 }));

            chat.trim_retained_transcript_to(4, MAX_RETAINED_TRANSCRIPT_BYTES);
            assert_eq!(chat.transcript_base, 4, "the four oldest were dropped");
            chat.reconcile_core_projection();

            assert_eq!(
                chat.scroll, held,
                "loading the rest of a conversation must never move the reader"
            );
            assert!(
                chat.selection.is_none(),
                "a selection addresses the lines that were laid out, which the trim replaced"
            );
        }
    }

    #[test]
    fn chat_title_tracks_the_first_user_text_and_keeps_the_whole_line() {
        let mut chat = Chat {
            input: typed("A title while typing"),
            ..Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus))
        };
        assert_eq!(chat.title(), "A title while typing");
        let first = "This is the permanent first message whose title is deliberately long";
        chat.push_user_message(first);
        chat.input = typed("A later message");
        assert_eq!(
            chat.title(),
            first,
            "the row decides how much of a title it has room for, so the store keeps the line"
        );
        let mut long = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        long.push_user_message(&"word ".repeat(CHAT_TITLE_MAX_CHARACTERS));
        let title = long.title();
        assert_eq!(title.chars().count(), CHAT_TITLE_MAX_CHARACTERS + 1);
        assert!(title.ends_with('…'));
        assert!(!title.contains('\n'));
    }

    #[test]
    fn a_custom_name_overrides_the_title_until_it_is_cleared() {
        let mut chat = Chat {
            input: typed("the first message"),
            ..Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus))
        };
        chat.custom_name = Some("Menu bar work".to_owned());
        assert_eq!(chat.title(), "Menu bar work");
        chat.custom_name = Some("A deliberately long custom chat name".to_owned());
        assert_eq!(chat.title(), "A deliberately long custom chat name");
        chat.custom_name = None;
        assert_eq!(chat.title(), "the first message");
        assert_eq!(
            chat.fallback_title(),
            "the first message",
            "the empty rename field's placeholder is what clearing falls back to"
        );
    }

    #[test]
    fn a_merge_repair_chat_has_a_durable_default_title() {
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        chat.repair = Some(MutatorRepairBinding {
            operation_id: "repair-1".to_owned(),
            base_oid: "1234567890abcdef1234567890abcdef12345678".to_owned(),
            diff_sha256: None,
        });

        assert_eq!(chat.title(), "Merge repair 1234567890");
        chat.messages.push(ChatMessage {
            speaker: Speaker::User,
            text: "please keep the accepted broker behavior".to_owned(),
            item_id: None,
            model: None,
            at_unix_ms: None,
        });
        assert_eq!(
            chat.title(),
            "Merge repair 1234567890",
            "discussion in the special chat must not replace its identifying title"
        );
        chat.custom_name = Some("Display recovery".to_owned());
        assert_eq!(chat.title(), "Display recovery");
    }

    #[test]
    fn a_prepared_message_titles_a_chat_whose_own_field_never_held_it() {
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        assert_eq!(chat.title(), "New chat");
        chat.input = typed("something else entirely");
        assert_eq!(chat.title(), "something else entirely");
        chat.prepared = vec!["start the menu bar".to_owned(), "and the clock".to_owned()];
        assert_eq!(
            chat.title(),
            "start the menu bar",
            "a chat is titled by the message it opens with, not by the one being written after it"
        );
    }

    #[test]
    fn a_coordinators_child_without_a_name_is_titled_by_its_task() {
        let opening = "[The coordinator chat 0123456789abcdef0123456789abcdef started this \
                       chat and wrote its opening. Gate mode: no_gates.]\n\nBuild the parser.";
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        chat.prepared = vec![opening.to_owned()];
        assert_eq!(chat.title(), "Build the parser.");
        chat.prepared.clear();
        chat.push_user_message(opening);
        assert_eq!(chat.title(), "Build the parser.");
        chat.custom_name = Some("Parser".to_owned());
        assert_eq!(chat.title(), "Parser");
    }

    #[test]
    fn a_started_opening_keeps_titling_the_chat_until_it_is_recorded() {
        let opening = "Make the clock in the menu bar show seconds";
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        chat.prepared = vec![opening.to_owned()];
        assert_eq!(chat.title(), opening);
        // The host took the opening: the window spends its prepared copy and
        // stands it as still on its way, while the agent is only coming up
        // and nothing has been recorded yet.
        chat.prepared.clear();
        chat.queued.push(QueuedMessage {
            item: "opening-1".to_owned(),
            text: opening.to_owned(),
        });
        assert_eq!(
            chat.title(),
            opening,
            "an opening already sent must not fall back to `New chat` before it is recorded"
        );
        chat.input = typed("a second thought");
        assert_eq!(
            chat.title(),
            opening,
            "what is written after the opening does not retitle the chat"
        );
        chat.push_user_message(opening);
        chat.queued.clear();
        assert_eq!(chat.title(), opening);
    }

    #[test]
    fn templates_use_only_the_exact_first_user_message_and_only_fill_an_empty_chat() {
        let agent = ChatAgent::chosen(AgentModel::ClaudeOpus);
        let mut empty = Chat::new(agent);
        assert!(empty.has_no_messages());
        assert_eq!(empty.first_user_message(), None);
        empty.input = typed("an unsent draft");
        assert!(
            empty.has_no_messages(),
            "draft text has not become a message yet"
        );

        empty.prepared = vec!["prepared first".to_owned(), "prepared second".to_owned()];
        assert!(!empty.has_no_messages());
        assert_eq!(
            empty.first_user_message(),
            Some((FirstUserMessage::Prepared(0), "prepared first"))
        );

        let mut queued = Chat::new(agent);
        queued.queued.push(QueuedMessage {
            item: "queued-1".to_owned(),
            text: "queued first".to_owned(),
        });
        assert!(!queued.has_no_messages());
        assert_eq!(
            queued.first_user_message(),
            Some((FirstUserMessage::Queued(0), "queued first"))
        );

        let mut recorded = Chat::new(agent);
        recorded.push_instruction_message("Mutator setup");
        recorded.push_user_message("recorded first");
        recorded.push_user_message("recorded second");
        assert!(!recorded.has_no_messages());
        assert_eq!(
            recorded.first_user_message(),
            Some((FirstUserMessage::Recorded(1), "recorded first")),
            "an instruction before the user's opening is not offered in its place"
        );

        recorded.truncated_transcript_ordinals.insert(1);
        assert_eq!(
            recorded.first_user_message(),
            None,
            "a retained suffix must never be saved as though it were the whole opening"
        );
        recorded.truncated_transcript_ordinals.clear();
        recorded.transcript_base = 1;
        assert_eq!(
            recorded.first_user_message(),
            None,
            "once an older transcript prefix is gone, the retained user message cannot prove it was first"
        );
    }

    #[test]
    fn one_conversation_is_searched_once_until_its_words_or_the_query_change() {
        let font = test_font();
        let mut chat = searchable_chat();
        let mut find = TranscriptFind::new();
        find.query.insert_str("menu bar");
        find.reconcile(&searchable_layout(&font, &chat));
        assert_eq!(find.matches.len(), 1);

        // A second frame of the very same conversation is not searched again:
        // the hand-cleared list survives exactly because the lines it was
        // found in are still the same allocations.
        find.matches.clear();
        find.reconcile(&searchable_layout(&font, &chat));
        assert!(
            find.matches.is_empty(),
            "unchanged lines must not be scanned on every frame"
        );

        find.query.select_all();
        find.query.insert_str("running");
        find.reconcile(&searchable_layout(&font, &chat));
        assert_eq!(find.matches.len(), 1);
        chat.messages.push(ChatMessage {
            speaker: Speaker::Agent,
            text: "still running".to_owned(),
            item_id: None,
            model: None,
            at_unix_ms: None,
        });
        find.reconcile(&searchable_layout(&font, &chat));
        assert_eq!(find.matches.len(), 2);

        find.release();
        assert!(find.matches.is_empty());
        assert!(find.found.is_none());
        find.reconcile(&searchable_layout(&font, &chat));
        assert_eq!(find.matches.len(), 2);
    }

    #[test]
    fn the_control_at_each_end_takes_the_conversation_exactly_there() {
        let heights = [4_000];
        let layout = layout_from(&heights);

        assert_eq!(
            layout.offset_from_top(TranscriptEnd::Top.scroll()),
            0,
            "the top control must put the first message against the top of the band"
        );
        assert_eq!(
            TranscriptEnd::Bottom.scroll(),
            TranscriptScroll::Newest,
            "the bottom control must leave the conversation following the agent"
        );
        assert_eq!(layout.offset_from_end(TranscriptEnd::Bottom.scroll()), 0);
        // Having acted, each control stops offering itself and the other one
        // takes its place.
        for end in TranscriptEnd::ALL {
            let jumps = jumps_of(&heights, end.scroll());
            assert_eq!(jump_to(jumps, end), None);
            assert!(jumps.into_iter().any(|(_, area)| area.is_some()));
        }
    }

    #[test]
    fn the_rail_stands_in_the_room_the_conversation_already_kept_clear() {
        assert_eq!(
            TRANSCRIPT_MARK_RAIL_WIDTH,
            agent_bubble_left(DEFAULT_SIDEBAR_WIDTH) - DEFAULT_SIDEBAR_WIDTH,
            "the rail must fill exactly the columns an agent's bubble already kept \
             clear of the sidebar, so adding it moves nothing"
        );
        const {
            assert!(
                TRANSCRIPT_MARK_HOVER_SIZE <= TRANSCRIPT_MARK_RAIL_WIDTH,
                "the largest a mark is ever drawn must still stand inside the rail"
            );
        }
        let width = i32::try_from(INITIAL_WIDTH).unwrap();
        let (band_top, band_bottom) = band();
        for end in TranscriptEnd::ALL {
            let pill =
                transcript_jump_area(DEFAULT_SIDEBAR_WIDTH, width, band_top, band_bottom, end)
                    .expect("the ordinary window has room for both end controls");
            assert!(
                pill.x >= DEFAULT_SIDEBAR_WIDTH + TRANSCRIPT_MARK_RAIL_WIDTH,
                "in an ordinary window the controls floating over the conversation \
                 must leave the rail alone"
            );
        }
    }

    const MARK_KINDS: [TranscriptMarkKind; 4] = [
        TranscriptMarkKind::Written,
        TranscriptMarkKind::Gate(GateBubbleKind::Succeeded),
        TranscriptMarkKind::Gate(GateBubbleKind::SucceededWithWarnings),
        TranscriptMarkKind::Gate(GateBubbleKind::Failed),
    ];

    fn drawn_mark_middle(
        kind: TranscriptMarkKind,
        reading: bool,
        hovered: bool,
    ) -> ((u8, u8, u8), usize) {
        let middle = (TRANSCRIPT_MARK_HOVER_SIZE * 3 / 2) as usize;
        let column = (TRANSCRIPT_MARK_RAIL_WIDTH / 2) as usize;
        let mark = drawn_transcript_mark(kind, reading, hovered);
        let covered = mark
            .iter()
            .flatten()
            .filter(|pixel| channels_apart(**pixel, window_background_color()) >= VISIBLY_APART)
            .count();
        (mark[middle][column], covered)
    }

    #[test]
    fn a_mark_says_which_message_is_being_read_and_which_one_is_pointed_at() {
        for kind in MARK_KINDS {
            let (resting, resting_pixels) = drawn_mark_middle(kind, false, false);
            let (read, _) = drawn_mark_middle(kind, true, false);
            let (lit, lit_pixels) = drawn_mark_middle(kind, false, true);
            let resting_color = transcript_mark_color(kind, false, false);
            let reading_color = transcript_mark_color(kind, true, false);

            assert!(
                channels_apart(resting, window_background_color()) >= VISIBLY_APART,
                "a {kind:?} mark of {resting:?} is not visible against the window it \
                 stands on"
            );
            assert!(
                channels_apart(read, resting_color) >= VISIBLY_APART,
                "the {kind:?} mark of a message on screen must be legibly apart from \
                 the rest of the rail, not merely a different colour"
            );
            assert!(
                channels_apart(lit, reading_color) >= VISIBLY_APART
                    && channels_apart(lit, resting_color) >= VISIBLY_APART,
                "and the {kind:?} one under the pointer apart from both"
            );
            assert!(
                lit_pixels > resting_pixels,
                "the {kind:?} mark the card belongs to must also grow, so which one \
                 it belongs to is legible from the shape"
            );
            assert_eq!(
                drawn_transcript_mark(kind, false, false)[0][0],
                (
                    window_background_color().0,
                    window_background_color().1,
                    window_background_color().2
                ),
                "a {kind:?} mark is a dot down the middle of the rail, not a band \
                 across it"
            );
        }
    }

    #[test]
    fn a_gate_mark_says_how_the_gate_ended_before_it_is_read() {
        for reading in [false, true] {
            let drawn = MARK_KINDS.map(|kind| drawn_mark_middle(kind, reading, false).0);
            for (one, first) in drawn.iter().enumerate() {
                for (other, second) in drawn.iter().enumerate().skip(one + 1) {
                    let second = Color(second.0, second.1, second.2);
                    assert!(
                        channels_apart(*first, second) >= VISIBLY_APART,
                        "a {:?} mark and a {:?} mark must read apart on the rail \
                         itself, reading: {reading}",
                        MARK_KINDS[one],
                        MARK_KINDS[other]
                    );
                }
            }
        }
        for gate in [
            GateBubbleKind::Succeeded,
            GateBubbleKind::SucceededWithWarnings,
            GateBubbleKind::Failed,
        ] {
            assert_eq!(
                transcript_mark_color(TranscriptMarkKind::Gate(gate), true, false),
                gate.palette().1,
                "a {gate:?} mark whose bubble is on screen is drawn in that bubble's \
                 own accent"
            );
        }
    }

    /// One mark drawn over the window's own background, as `(red, green,
    /// blue)` per pixel of the rail's own strip around it.
    fn drawn_transcript_mark(
        kind: TranscriptMarkKind,
        reading: bool,
        hovered: bool,
    ) -> Vec<Vec<(u8, u8, u8)>> {
        let (width, height) = (TRANSCRIPT_MARK_RAIL_WIDTH, TRANSCRIPT_MARK_HOVER_SIZE * 3);
        let mut pixels = vec![0_u8; (width * height * 4) as usize];
        let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
        fill(&mut canvas, window_background_color());
        draw_transcript_marks(
            &mut canvas,
            0,
            &[TranscriptMark {
                block: 0,
                y: height / 2,
                kind,
            }],
            if reading { 0..1 } else { 0..0 },
            hovered.then_some(0),
        );
        (0..height)
            .map(|row| {
                (0..width)
                    .map(|column| {
                        let at = ((row * width + column) * 4) as usize;
                        (pixels[at + 2], pixels[at + 1], pixels[at])
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn a_marks_card_names_when_the_message_was_written() {
        let today = CivilTime {
            year: 2026,
            month: 8,
            day: 27,
            hour: 12,
            minute: 0,
        };
        let written = ChatMessage {
            speaker: Speaker::User,
            text: "written".to_owned(),
            item_id: None,
            model: None,
            at_unix_ms: Some(0),
        };
        let heading =
            transcript_mark_card_heading(TranscriptMarkKind::Written, &written, Some(today));
        assert!(
            heading.starts_with("You wrote at "),
            "a card must say when the message it shows was written, not {heading:?}"
        );
        for (gate, said) in [
            (GateBubbleKind::Succeeded, "Gate passed at "),
            (
                GateBubbleKind::SucceededWithWarnings,
                "Gate passed with warnings at ",
            ),
            (GateBubbleKind::Failed, "Gate failed at "),
        ] {
            let heading =
                transcript_mark_card_heading(TranscriptMarkKind::Gate(gate), &written, Some(today));
            assert!(
                heading.starts_with(said),
                "a gate's card must say how it ended and when, not {heading:?}"
            );
        }
        assert_eq!(
            transcript_mark_card_heading(
                TranscriptMarkKind::Written,
                &ChatMessage {
                    at_unix_ms: None,
                    ..written.clone()
                },
                Some(today)
            ),
            "You wrote",
            "a message with no time recorded against it must still say whose it is"
        );
        assert_eq!(
            transcript_mark_card_heading(
                TranscriptMarkKind::Gate(GateBubbleKind::Failed),
                &ChatMessage {
                    at_unix_ms: None,
                    ..written
                },
                Some(today)
            ),
            "Gate failed",
            "and a gate with no time recorded against it how it ended"
        );
    }

    #[test]
    fn a_marks_card_stands_clear_of_the_rail_and_inside_the_window() {
        let font = test_font();
        let width = i32::try_from(INITIAL_WIDTH).unwrap();
        let height = i32::try_from(INITIAL_HEIGHT).unwrap();
        let lines = vec!["a message the reader wrote".to_owned()];
        let (band_top, band_bottom) = band();
        for y in [band_top, (band_top + band_bottom) / 2, band_bottom] {
            let card = transcript_mark_card(
                &font,
                DEFAULT_SIDEBAR_WIDTH,
                width,
                height,
                TranscriptMark {
                    block: 0,
                    y,
                    kind: TranscriptMarkKind::Written,
                },
                "You wrote at 10:15",
                &lines,
            );
            assert!(
                card.x >= DEFAULT_SIDEBAR_WIDTH + TRANSCRIPT_MARK_RAIL_WIDTH,
                "a card that covered the rail would hide the mark it belongs to"
            );
            assert!(
                card.x + card.width <= width - HOVER_CARD_MARGIN
                    && card.y >= HOVER_CARD_MARGIN
                    && card.y + card.height <= height - HOVER_CARD_MARGIN,
                "and one reaching off the window would be unreadable where it left"
            );
        }
    }

    #[test]
    fn a_marks_card_writes_out_what_the_bubble_draws_in_place_of_text() {
        let font = test_font();
        let mark = char::from_u32(PICTURE_MARK_FIRST).expect("the mark is a character");
        let stood_for = mark.to_string();
        let mut block = marked_block(&[&stood_for]);
        block.inlays = vec![MessageInlay {
            mark,
            line: 0,
            x: 0,
            expansion: 0..0,
            kind: MessageInlayKind::Widget {
                label: "Start menu".to_owned(),
            },
            width: 40,
            height: 18,
        }]
        .into();
        assert_eq!(
            transcript_mark_card_lines(&font, &block, mark_card_room()),
            vec!["[Start menu]".to_owned()],
            "a message that was one pointed widget and nothing else must not read \
             as an empty one"
        );
    }

    #[test]
    fn a_marks_card_shows_the_beginning_of_the_message_and_says_when_it_stopped() {
        let font = test_font();
        let room = mark_card_room();
        assert_eq!(
            transcript_mark_card_lines(&font, &marked_block(&["first", "", "  ", "second"]), room),
            vec!["first".to_owned(), "second".to_owned()],
            "a card six rows tall cannot spend one of them on a paragraph break"
        );

        let written: Vec<String> = (0..30).map(|line| format!("line {line}")).collect();
        let texts: Vec<&str> = written.iter().map(String::as_str).collect();
        let cut = transcript_mark_card_lines(&font, &marked_block(&texts), room);
        assert_eq!(cut.len(), TRANSCRIPT_MARK_CARD_LINES);
        assert!(
            cut.last().is_some_and(|last| last.ends_with('…')),
            "a card showing only the beginning of a message must say so rather \
             than read as the whole of it"
        );
        assert!(
            !transcript_mark_card_lines(&font, &marked_block(&["all of it"]), room)
                .last()
                .is_some_and(|last| last.ends_with('…')),
            "and one showing the whole of a message must not"
        );
    }

    fn mark_card_room() -> i32 {
        transcript_mark_card_room(DEFAULT_SIDEBAR_WIDTH, i32::try_from(INITIAL_WIDTH).unwrap()).1
            - HOVER_CARD_PADDING * 2
    }

    fn marked_block(texts: &[&str]) -> MessageBlock {
        MessageBlock {
            message: unsaid_message("written").into(),
            standing: MessageStanding::Recorded,
            lines: texts
                .iter()
                .map(|text| plain_line(text))
                .collect::<Vec<_>>()
                .into(),
            inlays: Vec::new().into(),
            line_offsets: (0..texts.len())
                .map(|line| i32::try_from(line).unwrap() * message_line_height())
                .collect::<Vec<_>>()
                .into(),
            shortened: false,
            bubble_width: 130,
            bubble_height: 28,
            block_height: 56,
            activity_after: None,
            offers_template: false,
        }
    }

    #[test]
    fn a_press_on_the_rail_takes_the_nearest_mark_and_only_from_inside_the_rail() {
        let sidebar = DEFAULT_SIDEBAR_WIDTH;
        let lone = [TranscriptMark {
            block: 4,
            y: 300,
            kind: TranscriptMarkKind::Written,
        }];
        let at = |marks: &[TranscriptMark], x: i32, y: i32| {
            transcript_mark_at(marks, sidebar, f64::from(x), f64::from(y))
        };
        assert_eq!(at(&lone, sidebar, 300), Some(4));
        assert_eq!(
            at(&lone, sidebar + TRANSCRIPT_MARK_RAIL_WIDTH - 1, 300),
            Some(4)
        );
        assert_eq!(
            at(&lone, sidebar - 1, 300),
            None,
            "the chat list beside the rail is not the rail"
        );
        assert_eq!(
            at(&lone, sidebar + TRANSCRIPT_MARK_RAIL_WIDTH, 300),
            None,
            "and neither is the conversation on the other side of it"
        );
        assert_eq!(at(&lone, sidebar + 4, 300 + TRANSCRIPT_MARK_REACH), Some(4));
        assert_eq!(
            at(&lone, sidebar + 4, 300 + TRANSCRIPT_MARK_REACH + 1),
            None,
            "a press aimed at no mark must reach what the rail is drawn over"
        );
        assert_eq!(
            transcript_mark_at(&lone, sidebar, f64::NAN, 300.0),
            None,
            "and a position that is no position reaches nothing at all"
        );

        // Two marks the conversation drew close together: each owns the rows
        // nearer to it than to the other, so both stay reachable.
        let crowded = [
            TranscriptMark {
                block: 1,
                y: 300,
                kind: TranscriptMarkKind::Written,
            },
            TranscriptMark {
                block: 6,
                y: 306,
                kind: TranscriptMarkKind::Gate(GateBubbleKind::Failed),
            },
        ];
        assert_eq!(at(&crowded, sidebar + 4, 302), Some(1));
        assert_eq!(at(&crowded, sidebar + 4, 304), Some(6));

        assert_eq!(
            at(&[], sidebar + 4, 300),
            None,
            "a conversation with nothing of the reader's in it draws no rail"
        );
    }

    #[test]
    fn a_press_on_a_mark_holds_the_conversation_at_the_message_it_names() {
        let layout = conversation_of(20, 200);
        assert!(layout.maximum_scroll() > 0);
        for mark in transcript_marks(&layout) {
            let held = TranscriptScroll::Held {
                message: layout.base + mark.block,
                pixels: 0,
            };
            assert_eq!(
                layout.offset_from_top(held),
                layout.height_above(mark.block).min(layout.maximum_scroll()),
                "pressing a mark must put the top of that message against the top \
                 of the band, as far as the conversation can travel"
            );
        }
    }

    #[test]
    fn an_overfull_rail_keeps_one_even_spacing_and_every_mark_inside_the_band() {
        let layout = conversation_of(120, 40);
        let marks = transcript_marks(&layout);
        assert_eq!(marks.len(), 120);
        let (top, bottom) = (
            layout.band_top + TRANSCRIPT_MARK_INSET,
            layout.band_bottom - TRANSCRIPT_MARK_INSET,
        );
        assert!(
            i32::try_from(marks.len() - 1).unwrap() * TRANSCRIPT_MARK_SPACING > bottom - top,
            "the fixture must really carry more marks than the band can space"
        );
        assert_eq!(
            marks.first().map(|mark| mark.y),
            Some(top),
            "a centred run that fills the band must start at its inset"
        );
        assert_eq!(
            marks.last().map(|mark| mark.y),
            Some(bottom),
            "and end at the opposite inset"
        );
        let gaps = marks
            .windows(2)
            .map(|pair| pair[1].y - pair[0].y)
            .collect::<Vec<_>>();
        assert!(
            gaps.iter().all(|gap| *gap > 0)
                && gaps
                    .iter()
                    .max()
                    .zip(gaps.iter().min())
                    .is_some_and(|(widest, narrowest)| widest.saturating_sub(*narrowest) <= 1),
            "when the preferred pitch cannot fit, every gap must tighten equally: {gaps:?}"
        );
    }

    #[test]
    fn mark_spacing_does_not_depend_on_where_messages_happen_in_the_conversation() {
        let mut layout = layout_of(
            &[
                Speaker::User,
                Speaker::Agent,
                Speaker::User,
                Speaker::Agent,
                Speaker::User,
            ],
            40,
            0,
        );
        let before = transcript_marks(&layout);
        layout.blocks[1].block_height = 4_000;
        layout.blocks[3].block_height = 9_000;
        layout.rebuild_flow();
        assert_eq!(
            transcript_marks(&layout),
            before,
            "even thousands of rows of agent text between two asks must not stretch \
             the dots apart"
        );
    }

    #[test]
    fn marks_keep_one_fixed_spacing_in_a_run_centred_on_the_rail() {
        let mut layout = conversation_of(30, 90);
        // This is the roomy-rail case. The default window's header may wrap
        // and leave too little space for thirty marks at their preferred pitch.
        layout.band_bottom =
            layout.band_top + 29 * TRANSCRIPT_MARK_SPACING + 2 * TRANSCRIPT_MARK_INSET + 40;
        let marks = transcript_marks(&layout);
        assert_eq!(marks.len(), 30);
        assert!(
            layout.maximum_scroll() > 0,
            "the fixture must overflow the band it is read in"
        );
        assert!(
            marks
                .windows(2)
                .all(|pair| pair[1].y - pair[0].y == TRANSCRIPT_MARK_SPACING),
            "every neighbouring pair must keep the same fixed pitch"
        );
        let (top, bottom) = (
            layout.band_top + TRANSCRIPT_MARK_INSET,
            layout.band_bottom - TRANSCRIPT_MARK_INSET,
        );
        assert!(
            marks.iter().all(|mark| mark.y >= top && mark.y <= bottom),
            "and every mark must stand whole inside the band"
        );
        assert!(
            (marks[0].y + marks[29].y - (top + bottom)).abs() <= 1,
            "the list must grow equally upward and downward from the middle"
        );
    }

    #[test]
    fn one_mark_starts_in_the_middle_of_the_rail() {
        let layout = conversation_of(1, 100);
        let marks = transcript_marks(&layout);
        assert_eq!(marks.len(), 1);
        let (top, bottom) = (
            layout.band_top + TRANSCRIPT_MARK_INSET,
            layout.band_bottom - TRANSCRIPT_MARK_INSET,
        );
        assert_eq!(
            marks[0].y,
            top + (bottom - top) / 2,
            "the first thing the reader wrote starts the list in the middle"
        );
    }

    #[test]
    fn the_rail_marks_every_finished_gate_between_the_readers_messages() {
        let attempt = "0123456789abcdef0123456789abcdef";
        let notice = |suffix: &str| ChatMessage {
            speaker: Speaker::System,
            text: "The authoritative gate finished.".to_owned(),
            item_id: Some(format!(
                "{AUTHORITATIVE_GATE_NOTICE_PREFIX}{attempt}:{suffix}"
            )),
            model: None,
            at_unix_ms: None,
        };
        let said = |speaker: Speaker| ChatMessage {
            speaker,
            text: "written".to_owned(),
            item_id: None,
            model: None,
            at_unix_ms: None,
        };
        let layout = layout_of_messages(
            vec![
                said(Speaker::User),
                notice("started"),
                said(Speaker::Agent),
                notice("failed"),
                said(Speaker::User),
                notice("succeeded"),
                notice("succeeded-with-warnings"),
                ChatMessage {
                    item_id: Some(format!(
                        "{AUTHORITATIVE_GATE_NOTICE_PREFIX}not-a-real-attempt:failed"
                    )),
                    ..notice("failed")
                },
                ChatMessage {
                    speaker: Speaker::Failure,
                    ..notice("failed")
                },
            ],
            120,
            1,
        );
        assert_eq!(
            transcript_marks(&layout)
                .into_iter()
                .map(|mark| (mark.block, mark.kind))
                .collect::<Vec<_>>(),
            vec![
                (0, TranscriptMarkKind::Written),
                (3, TranscriptMarkKind::Gate(GateBubbleKind::Failed)),
                (4, TranscriptMarkKind::Written),
                (5, TranscriptMarkKind::Gate(GateBubbleKind::Succeeded)),
                (
                    6,
                    TranscriptMarkKind::Gate(GateBubbleKind::SucceededWithWarnings)
                ),
            ],
            "every gate that passed or failed is one press away, in the order it \
             happened among the reader's own messages; a gate starting says \
             nothing about the change yet, and a notice the broker did not mint \
             is no gate at all"
        );
        assert_eq!(
            layout.blocks.len(),
            10,
            "and the fixture must really carry the messages it is not marking"
        );
    }

    #[test]
    fn the_rail_marks_every_message_the_reader_wrote_and_nothing_else() {
        let layout = layout_of(
            &[
                Speaker::User,
                Speaker::Agent,
                Speaker::System,
                Speaker::Instruction,
                Speaker::Failure,
                Speaker::User,
            ],
            120,
            2,
        );
        assert_eq!(
            marked_blocks(&layout),
            vec![0, 5],
            "an answer, an ordinary notice, a refusal, and the Mutator's own word \
             to the agent are none of them something the reader wrote, and \
             neither is a message the chat is still holding"
        );
        assert_eq!(
            layout.blocks.len(),
            8,
            "and the fixture must really carry the messages it is not marking"
        );
    }

    fn marked_blocks(layout: &TranscriptLayout) -> Vec<usize> {
        transcript_marks(layout)
            .into_iter()
            .map(|mark| mark.block)
            .collect()
    }

    /// A conversation of alternating turns, `asks` of them the reader's own,
    /// each block `height` tall.
    fn conversation_of(asks: usize, height: i32) -> TranscriptLayout {
        let speakers: Vec<Speaker> = (0..asks * 2)
            .map(|turn| {
                if turn % 2 == 0 {
                    Speaker::User
                } else {
                    Speaker::Agent
                }
            })
            .collect();
        layout_of(&speakers, height, 0)
    }

    /// A conversation whose messages are written by `speakers` in that order,
    /// each block `height` tall, with `unsaid` messages of the reader's own
    /// standing past everything the transcript carries.
    fn layout_of(speakers: &[Speaker], height: i32, unsaid: usize) -> TranscriptLayout {
        layout_of_messages(
            speakers
                .iter()
                .map(|speaker| ChatMessage {
                    speaker: *speaker,
                    text: "written".to_owned(),
                    item_id: None,
                    model: None,
                    at_unix_ms: None,
                })
                .collect(),
            height,
            unsaid,
        )
    }

    fn layout_of_messages(
        messages: Vec<ChatMessage>,
        height: i32,
        unsaid: usize,
    ) -> TranscriptLayout {
        let (band_top, band_bottom) = band();
        let block = |message: ChatMessage, standing: MessageStanding| MessageBlock {
            message: message.into(),
            standing,
            lines: vec![plain_line("written")].into(),
            inlays: Vec::new().into(),
            line_offsets: vec![0].into(),
            shortened: false,
            bubble_width: 130,
            bubble_height: height - 28,
            block_height: height,
            activity_after: None,
            offers_template: false,
        };
        let mut layout = TranscriptLayout {
            blocks: messages
                .into_iter()
                .map(|message| block(message, MessageStanding::Recorded))
                .chain((0..unsaid).map(|_| {
                    block(
                        ChatMessage {
                            speaker: Speaker::User,
                            text: "written".to_owned(),
                            item_id: None,
                            model: None,
                            at_unix_ms: None,
                        },
                        MessageStanding::Queued,
                    )
                }))
                .collect(),
            base: 0,
            picture_sources: crate::TranscriptPictureSources::default(),
            prepared_hint: None,
            provider_activity: None,
            background_tasks: None,
            thinking: false,
            band_top,
            band_bottom,
            total_height: 0,
            flow: seeddesk_ui::ViewportFlow::default(),
            line_starts: Box::new([]),
            loading: false,
        };
        layout.rebuild_flow();
        layout
    }

    #[test]
    fn a_search_reveals_the_match_it_cannot_see_and_leaves_the_one_it_can() {
        let font = test_font();
        let chat = searchable_chat();
        let layout = searchable_layout(&font, &chat);
        assert!(
            layout.maximum_scroll() > 0,
            "the fixture must overflow the band it is read in"
        );
        let (matches, _) = find_matches(
            layout
                .blocks
                .iter()
                .flat_map(|block| block.lines.iter().map(|line| line.text.as_str())),
            "menu bar",
            MAX_TRANSCRIPT_FIND_MATCHES,
        );
        assert_eq!(matches.len(), 1);
        let line = matches[0].line;
        assert_eq!(
            layout.first_visible_line(TranscriptScroll::Held {
                message: 0,
                pixels: 0
            }),
            Some(0),
            "a conversation held at its top starts searching at its first line"
        );

        let revealed = layout.revealing(TranscriptScroll::Newest, line);
        assert_ne!(revealed, TranscriptScroll::Newest);
        let (top, line_height) = layout.laid_out_line(line).expect("a laid-out line");
        let held = layout.offset_from_top(revealed);
        let band = layout.band_bottom - layout.band_top;
        assert!(
            top >= held && top + line_height <= held + band,
            "a revealed match stands inside the band the conversation is read in"
        );
        // Asking again for what is already being read leaves the conversation
        // exactly where it stands, so typing another letter does not drag the
        // words out from under the reader.
        assert_eq!(layout.revealing(revealed, line), revealed);
        assert_eq!(
            layout.first_visible_line(revealed),
            Some(layout.first_visible_line(revealed).unwrap()),
        );
        assert_eq!(layout.revealing(revealed, usize::MAX), revealed);
        assert_eq!(layout.laid_out_line(usize::MAX), None);
    }

    #[test]
    fn aggregate_projection_reclaims_optional_undo_and_keeps_the_draft() {
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
        for _ in 0..24 {
            assert!(chat
                .input_history
                .try_paste(&mut chat.input, "one bounded undo step ")
                .unwrap());
        }
        assert!(chat.input_history.try_undo(&mut chat.input).unwrap());
        let before = chat.draft_projection_snapshot().unwrap();
        assert!(chat
            .input_history
            .try_paste(&mut chat.input, "kept text")
            .unwrap());
        let draft_only = chat.input.retained_text_bytes();
        let limit = draft_only.saturating_add(128);
        assert_eq!(
            settle_projection_mutation(&mut chat, before, 0, limit),
            ProjectionMutationOutcome::KeptWithoutUndo
        );
        assert!(chat.input.text().ends_with("kept text"));
        assert!(chat.input_history.undo.is_empty());
        assert!(chat.input_history.redo.is_empty());
        assert!(chat.retained_projection_bytes() <= limit);
    }

    #[test]
    fn many_chat_drafts_keep_their_text_when_the_cache_allowance_is_exceeded() {
        let mut chats = (0..128)
            .map(|_| {
                let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
                chat.input = Editor::with_text("d".repeat(1024));
                chat
            })
            .collect::<Vec<_>>();
        let old_total = chats.iter().fold(0usize, |bytes, chat| {
            bytes.saturating_add(chat.retained_projection_bytes())
        });
        let target = chats.len() - 1;
        let before = chats[target].draft_projection_snapshot().unwrap();
        {
            let chat = &mut chats[target];
            assert!(chat
                .input_history
                .try_paste(&mut chat.input, &"é".repeat(2048))
                .unwrap());
        }
        let other = chats.iter().take(target).fold(0usize, |bytes, chat| {
            bytes.saturating_add(chat.retained_projection_bytes())
        });
        assert_eq!(
            settle_projection_mutation(&mut chats[target], before, other, old_total),
            ProjectionMutationOutcome::KeptWithoutUndo
        );
        assert_eq!(
            chats[target].input.text(),
            format!("{}{}", "d".repeat(1024), "é".repeat(2048))
        );
        assert!(chats[..target]
            .iter()
            .all(|chat| chat.input.text() == "d".repeat(1024)));
    }

    #[test]
    fn progress_line_speaker_label_names_the_model_and_progress() {
        let chat = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        let line = ChatMessage {
            speaker: Speaker::System,
            text: "Working on it.".to_owned(),
            item_id: Some(format!(
                "{}{}:0",
                PROGRESS_NOTICE_PREFIX,
                AgentModel::ClaudeOpus.context_key()
            )),
            model: Some(AgentModel::ClaudeOpus),
            at_unix_ms: Some(1),
        };
        assert!(is_progress_line(&line));
        assert_eq!(
            message_speaker_label(&chat, &line, MessageStanding::Recorded),
            "Claude · progress"
        );
    }

    mod account_usage_row_tests {
        use crate::accounts::{
            AccountProvider, ProviderAccount, ProviderAccounts, DEFAULT_ACCOUNT,
        };
        use crate::tests_prelude::*;
        use seeddesk_workflow::provider_usage::UsageWindow;

        const OTHER: &str = "11111111111111111111111111111111";
        const CHAT: &str = "22222222222222222222222222222222";
        const SORTS_LAST: &str = "99999999999999999999999999999999";

        fn account(id: &str, weekly: u32, session: u32, now: u64) -> ProviderAccount {
            let mut account = ProviderAccount::default_account(AccountProvider::Codex.label());
            account.id = id.into();
            account.label = format!("{id}@example.invalid");
            account.identity = Some(id.into());
            account.usage.record_reading(
                vec![
                    UsageWindow {
                        label: "weekly".into(),
                        scope: None,
                        used_percent: 100 - weekly,
                        resets_at_unix_ms: Some(now + 604_800_000),
                    },
                    UsageWindow {
                        label: "5h".into(),
                        scope: None,
                        used_percent: 100 - session,
                        resets_at_unix_ms: Some(now + 18_000_000),
                    },
                ],
                now,
            );
            account
        }

        #[test]
        fn account_usage_rows_fit_and_do_not_receive_chat_clicks() {
            for height in [480, 600, 900, 1200] {
                for count in 3..=usage_row_capacity(height, true) {
                    let panel =
                        usage_panel_area_for_rows(DEFAULT_SIDEBAR_WIDTH, height, count, true);
                    let wishlist = wishlist_button_area(DEFAULT_SIDEBAR_WIDTH);
                    assert!(panel.y >= wishlist.y + wishlist.height + 20);
                    assert_eq!(
                        sidebar_target_for_usage(
                            (f64::from(wishlist.x + 4), f64::from(wishlist.y + 4)),
                            DEFAULT_SIDEBAR_WIDTH,
                            height,
                            0,
                            &[],
                            false,
                            count
                        ),
                        Some(ClickTarget::HarnessWishlist)
                    );
                    let capacity =
                        sidebar_chat_capacity(usage_adjusted_height(height, count, true), true);
                    let visible: Vec<_> = (0..capacity).collect();
                    let mut bottom = panel.y;
                    for index in 0..count {
                        let row = usage_row_area_for_rows(panel, index, count);
                        assert!(row.height >= 16, "single-line usage must remain readable");
                        assert!(row.y >= bottom && row.y + row.height <= panel.y + panel.height);
                        bottom = row.y + row.height;
                        let point = (f64::from(row.x + 4), f64::from(row.y + 4));
                        assert_eq!(usage_row_index_at(panel, point, count).unwrap().0, index);
                        assert_eq!(
                            sidebar_target_for_usage(
                                point,
                                DEFAULT_SIDEBAR_WIDTH,
                                height,
                                0,
                                &visible,
                                false,
                                count
                            ),
                            None
                        );
                    }
                }
            }
        }

        /// Tests sidebar account-row folding at minimum window height: the most crowded provider
        /// folds into a summary row while the smaller provider keeps one row per account.
        #[test]
        fn every_connected_account_is_drawn_readably_or_folded_with_its_provider() {
            let now = now_unix_ms();
            let listed = |codex: usize, claude: usize| {
                [
                    (AccountProvider::Codex, codex),
                    (AccountProvider::Claude, claude),
                ]
                .map(|(provider, count)| {
                    let mut accounts = ProviderAccounts::new(provider.label());
                    for index in 1..count {
                        let mut added =
                            account(&format!("{index:032}"), 10 * index as u32, 90, now);
                        added.label = format!("{}{index}@example.invalid", provider.label());
                        accounts.accounts.push(added);
                    }
                    (provider, accounts)
                })
            };
            let base = crate::usage_rows(&crate::UsageReading::Pending, now);
            let backends =
                |rows: &[crate::UsageRow]| rows.iter().map(|row| row.backend).collect::<Vec<_>>();

            let rows = account_usage_rows(base.clone(), &listed(3, 2), MAX_USAGE_ROWS, now);
            assert_eq!(
                backends(&rows),
                [
                    Backend::Codex,
                    Backend::Codex,
                    Backend::Codex,
                    Backend::Claude,
                    Backend::Claude,
                    Backend::Gemini,
                ],
                "each account stands where its provider's single row stood"
            );
            assert_eq!(
                rows[4].account_label.as_deref(),
                Some("Claude1@example.invalid")
            );
            assert_eq!(rows[1].heading(), "Codex · Codex1@example.invalid");
            assert_eq!(rows[4].heading(), "Claude · Claude1@example.invalid");
            assert_eq!(rows[5].heading(), "Gemini");

            // Outside Maintainer Mode: there the sidebar's Review PR… row takes
            // a button row's height of the smallest window from the panel.
            const SAMPLE_ACCOUNTS: usize = 6;
            assert!(
                usage_row_capacity(480, false) >= SAMPLE_ACCOUNTS + 2,
                "one provider's accounts still get their own rows at the smallest window"
            );
            let full = listed(SAMPLE_ACCOUNTS, SAMPLE_ACCOUNTS);
            assert_eq!(
                account_usage_rows(base.clone(), &full, usage_row_capacity(1200, true), now).len(),
                2 * SAMPLE_ACCOUNTS + 1
            );
            let capacity = usage_row_capacity(480, false);
            let rows = account_usage_rows(base, &full, capacity, now);
            assert!(rows.len() <= capacity, "{} rows for {capacity}", rows.len());
            let folded: Vec<_> = rows
                .iter()
                .filter(|row| {
                    row.account_label.as_deref().is_some_and(|label| {
                        label.starts_with(&format!("{SAMPLE_ACCOUNTS} accounts · "))
                    })
                })
                .collect();
            assert_eq!(folded.len(), 1, "only as many providers fold as must");
            assert_eq!(
                rows.iter()
                    .filter(|row| row.backend == folded[0].backend)
                    .count(),
                1
            );
            // The folded row answers with the account a chat has the most room on.
            assert!(folded[0]
                .account_label
                .as_deref()
                .unwrap()
                .ends_with(&format!(
                    "{}{}@example.invalid",
                    folded[0].backend.label(),
                    SAMPLE_ACCOUNTS - 1
                )));
        }

        /// Disabled providers draw no usage rows and yield their vertical budget, letting a single
        /// enabled crowded provider keep per-account rows at minimum window height.
        #[test]
        fn a_provider_that_is_not_enabled_draws_no_usage_row() {
            const SAMPLE_ACCOUNTS: usize = 8;
            let now = now_unix_ms();
            let listed = || {
                [AccountProvider::Codex, AccountProvider::Claude]
                    .map(|provider| {
                        let mut accounts = ProviderAccounts::new(provider.label());
                        for index in 1..SAMPLE_ACCOUNTS {
                            let mut added = account(&format!("{index:032}"), 50, 90, now);
                            added.label = format!("{}{index}@example.invalid", provider.label());
                            accounts.accounts.push(added);
                        }
                        (provider, accounts)
                    })
                    .to_vec()
            };
            let rows = |enabled: &[Backend], capacity| {
                usage_panel_rows(
                    &crate::UsageReading::Pending,
                    listed(),
                    &enabled.iter().copied().collect(),
                    capacity,
                    now,
                )
            };
            let backends = |enabled: &[Backend], capacity| {
                rows(enabled, capacity)
                    .into_iter()
                    .map(|row| row.backend)
                    .collect::<Vec<_>>()
            };

            assert!(
                rows(&[], MAX_USAGE_ROWS).is_empty(),
                "a provider nobody enabled drew a row"
            );
            assert_eq!(
                backends(&[Backend::Gemini], MAX_USAGE_ROWS),
                [Backend::Gemini]
            );
            assert_eq!(
                backends(&[Backend::Codex, Backend::Gemini], MAX_USAGE_ROWS),
                [
                    [Backend::Codex; SAMPLE_ACCOUNTS].as_slice(),
                    [Backend::Gemini].as_slice()
                ]
                .concat(),
                "the accounts of a provider that is not enabled were drawn"
            );

            let capacity = usage_row_capacity(480, false);
            assert!(
                backends(&[Backend::Codex, Backend::Claude], capacity).len() < 2 * SAMPLE_ACCOUNTS,
                "two crowded providers fit the smallest window, so nothing here is tested"
            );
            assert_eq!(
                backends(&[Backend::Claude], capacity),
                [Backend::Claude; SAMPLE_ACCOUNTS],
                "a provider that is not enabled made an enabled one fold"
            );

            assert_eq!(
                rows(&Backend::ALL, MAX_USAGE_ROWS),
                account_usage_rows(
                    crate::usage_rows(&crate::UsageReading::Pending, now),
                    &listed(),
                    MAX_USAGE_ROWS,
                    now
                ),
                "with every provider enabled the panel draws every row it always drew"
            );
        }

        /// The usage panel draws a provider's accounts in the order Settings lists
        /// them, so the account moved to the top is the one read first, and a folded
        /// row of several equally full accounts names the one listed first.
        #[test]
        fn usage_rows_follow_the_order_accounts_are_listed_in() {
            let now = now_unix_ms();
            let mut codex = ProviderAccounts::new(AccountProvider::Codex.label());
            codex.accounts = vec![
                account(OTHER, 50, 90, now),
                account(SORTS_LAST, 50, 90, now),
                account(CHAT, 50, 90, now),
            ];
            let labels = |codex: &ProviderAccounts, capacity| {
                account_usage_rows(
                    crate::usage_rows(&crate::UsageReading::Pending, now),
                    &[(AccountProvider::Codex, codex.clone())],
                    capacity,
                    now,
                )
                .into_iter()
                .filter(|row| row.backend == Backend::Codex)
                .filter_map(|row| row.account_label)
                .collect::<Vec<_>>()
            };
            let address = |id: &str| format!("{id}@example.invalid");
            assert_eq!(
                labels(&codex, MAX_USAGE_ROWS),
                [address(OTHER), address(SORTS_LAST), address(CHAT)]
            );
            assert_eq!(
                labels(&codex, 1),
                [format!("3 accounts · {}", address(OTHER))]
            );

            codex.accounts.swap(0, 1);
            assert_eq!(
                labels(&codex, MAX_USAGE_ROWS),
                [address(SORTS_LAST), address(OTHER), address(CHAT)]
            );
            assert_eq!(
                labels(&codex, 1),
                [format!("3 accounts · {}", address(SORTS_LAST))]
            );
        }

        /// A provider whose CLI login was removed from its list has no row of its
        /// own: its one remaining account answers with its own reading, and a list
        /// with nothing left says an account has to be added.
        #[test]
        fn a_removed_cli_login_leaves_its_accounts_to_answer_for_the_provider() {
            let now = now_unix_ms();
            let mut codex = ProviderAccounts::new(AccountProvider::Codex.label());
            codex.accounts = vec![account(OTHER, 30, 90, now)];
            assert!(!codex.lists_default());
            let mut claude = ProviderAccounts::new(AccountProvider::Claude.label());
            claude.accounts.clear();
            let base = crate::usage_rows(&crate::UsageReading::Pending, now);
            let rows = account_usage_rows(
                base,
                &[
                    (AccountProvider::Codex, codex),
                    (AccountProvider::Claude, claude),
                ],
                MAX_USAGE_ROWS,
                now,
            );
            assert_eq!(
                rows.iter().map(|row| row.backend).collect::<Vec<_>>(),
                [Backend::Codex, Backend::Claude, Backend::Gemini]
            );
            assert_eq!(
                rows[0].account_label.as_deref(),
                Some(format!("{OTHER}@example.invalid").as_str())
            );
            assert_eq!(
                rows[0]
                    .submeters
                    .iter()
                    .map(|meter| (meter.label.as_str(), meter.remaining_percent))
                    .collect::<Vec<_>>(),
                [("weekly", 30), ("5h", 90)],
                "the added account's own windows, not the CLI login's"
            );
            assert_eq!(rows[1].detail, "No account · add one in Settings");
            assert_eq!(rows[1].remaining_percent, None);
            assert!(!rows[1].failed);
        }

        /// Verifies `Open in CLI` account attribution: single-account rows and CLI-login-only
        /// provider rows name their account, while folded, empty, or unreadable rows name `None`.
        #[test]
        fn a_usage_row_names_the_one_account_it_reads() {
            let now = now_unix_ms();
            let mut codex = ProviderAccounts::new(AccountProvider::Codex.label());
            codex.accounts.push(account(OTHER, 30, 90, now));
            let claude = ProviderAccounts::new(AccountProvider::Claude.label());
            let listed = [
                (AccountProvider::Codex, codex),
                (AccountProvider::Claude, claude),
            ];
            let base = crate::usage_rows(&crate::UsageReading::Pending, now);
            let accounts = |rows: &[crate::UsageRow]| {
                rows.iter()
                    .map(|row| (row.backend, row.account.clone()))
                    .collect::<Vec<_>>()
            };
            let named = |account: &str| Some(account.to_owned());

            assert_eq!(
                accounts(&account_usage_rows(
                    base.clone(),
                    &listed,
                    MAX_USAGE_ROWS,
                    now
                )),
                [
                    (Backend::Codex, named(DEFAULT_ACCOUNT)),
                    (Backend::Codex, named(OTHER)),
                    (Backend::Claude, named(DEFAULT_ACCOUNT)),
                    (Backend::Gemini, None),
                ]
            );
            // Too short a panel folds Codex's two accounts into one row, which
            // opens neither of them.
            assert_eq!(
                accounts(&account_usage_rows(
                    base.clone(),
                    &listed,
                    Backend::ACCOUNT_BACKED.len(),
                    now
                )),
                [
                    (Backend::Codex, None),
                    (Backend::Claude, named(DEFAULT_ACCOUNT)),
                    (Backend::Gemini, None),
                ]
            );
            let mut emptied = ProviderAccounts::new(AccountProvider::Codex.label());
            emptied.accounts.clear();
            assert_eq!(
                accounts(&account_usage_rows(
                    base,
                    &[(AccountProvider::Codex, emptied)],
                    MAX_USAGE_ROWS,
                    now
                )),
                [
                    (Backend::Codex, None),
                    (Backend::Claude, None),
                    (Backend::Gemini, None),
                ]
            );
        }
    }

    /// The fleet is about an opening still to be sent, so a chat with nothing
    /// left to start starts exactly itself — whatever a store that has not
    /// caught up still holds.
    #[test]
    fn a_chat_that_has_spoken_starts_no_further_chat() {
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        chat.prepared = vec!["start the menu bar".to_owned()];
        chat.fleet = PreparedFleet {
            own: 3,
            also: vec![FleetEntry {
                agent: ChatAgent::chosen(AgentModel::CodexSol),
                chats: 3,
            }],
        };
        assert_eq!(chat.fleet_to_send(), chat.fleet);
        chat.fleet.own = MAX_PREPARED_STARTS + 9;
        assert_eq!(
            chat.fleet_to_send().own,
            MAX_PREPARED_STARTS,
            "the range the steppers move in is the range a sidecar is held to"
        );
        chat.fleet.own = 3;
        chat.push_user_message("start the menu bar");
        assert_eq!(
            chat.fleet_to_send(),
            PreparedFleet::default(),
            "a chat that has spoken has no opening left for a chat beside it to be started on"
        );
    }

    #[test]
    fn duplicate_origin_fleet_rows_normalize_through_chat_fleet_to_send() {
        let origin = ChatAgent::chosen(AgentModel::CodexSol);
        let other = ChatAgent::chosen(AgentModel::ClaudeOpus);
        for (own, rows) in [
            (8, vec![(origin, 8)]),
            (3, vec![(origin, 4)]),
            (3, vec![(origin, 2), (other, 8), (origin, 2)]),
            (3, vec![(other, 8), (origin, 4)]),
        ] {
            let fleet = PreparedFleet {
                own,
                also: rows
                    .into_iter()
                    .map(|(agent, chats)| FleetEntry { agent, chats })
                    .collect(),
            };
            let normalized = fleet.normalized_for_origin(origin);
            let mut chat = Chat::new(origin);
            chat.prepared = vec!["opening".to_owned()];
            chat.fleet = fleet;
            assert_eq!(chat.fleet_to_send(), normalized);
        }
    }
}
