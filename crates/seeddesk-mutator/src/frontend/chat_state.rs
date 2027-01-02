use super::*;
use crate::message_enter_step;
use crate::themed;
use crate::ChatHostAccountWire;
use crate::ChatHostProcessRoleWire;
use crate::RunningDiagnosticWire;

/// How many undo steps a field keeps before the oldest falls off.
/// The threshold for reclaiming optional undo and recomputable caches.
/// Unsent drafts may exceed it and are never refused, shortened or hidden.
pub(crate) const MAX_MUTATOR_DRAFT_PROJECTION_BYTES: usize = 64 * 1024 * 1024;
/// Recomputable markdown cache for the active chat only; sized to hold the bounded rendering
/// transcript without letting pathological markdown expansion consume the whole frontend budget.
pub(crate) const MAX_MARKDOWN_LAYOUT_CACHE_BYTES: usize = 24 * 1024 * 1024;
/// One owned transcript geometry snapshot. Its markdown arrays remain shared
/// with the cache above; this allowance covers the bounded message text and
/// fixed structural indices needed to reuse that geometry for every consumer.
pub(crate) const MAX_TRANSCRIPT_LAYOUT_CACHE_BYTES: usize = 4 * 1024 * 1024;
/// Active-chat-only decoded bubble thumbnail cache (thumbnails draw every frame, so they cannot be
/// read from disk at draw time); evicts oldest above this budget.
pub(crate) const MAX_TRANSCRIPT_PICTURE_CACHE_BYTES: usize = 8 * 1024 * 1024;
/// Clipboard results, the owned clipboard source, Settings, reusable
/// templates and transient form fields are bounded independently and included
/// in this aggregate ceiling.
pub(crate) const MAX_MUTATOR_AUXILIARY_UI_BYTES: usize = 40 * 1024 * 1024;
pub(crate) const MAX_MUTATOR_UI_PROJECTION_BYTES: usize = MAX_MUTATOR_DRAFT_PROJECTION_BYTES
    + MAX_MARKDOWN_LAYOUT_CACHE_BYTES
    + MAX_TRANSCRIPT_LAYOUT_CACHE_BYTES
    + MAX_TRANSCRIPT_PICTURE_CACHE_BYTES
    + MAX_MUTATOR_AUXILIARY_UI_BYTES;
/// How long one identical standing failure stays recorded before a chat's
/// durable conversation may say it again while it keeps happening.
pub(crate) const CHAT_FAILURE_REPEAT_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// Grace period before an idle agent with no accepted commit or running gate exits flake-hunt auto
/// mode or wakes parked waits; sized well above post-turn observation, barrier, gate/merge-report
/// delivery, and parked-gate resumption.
pub(crate) const AGENT_REST_SETTLES_AFTER: Duration = Duration::from_secs(180);

/// One sidebar entry: the durable conversation every frontend can read plus
/// this frontend's bounded projection of its isolated host state.
pub(crate) struct ChatEntry {
    pub(crate) chat: Chat,
    /// Durable host-backed state. A frontend never owns a provider/session;
    /// every entry is a projection of its per-chat host.
    pub(crate) shared: Box<SharedChat>,
    /// True when a durable prepared opening could not be retained (cache full or incomplete sidecar
    /// decode); input stays disabled until loaded whole, and the sidecar is never truncated or
    /// spent.
    pub(super) prepared_deferred: bool,
}

impl ChatEntry {
    /// Historic cost failures, of chats created before `2026-10-01` local
    /// time, do not need a notice.
    /// Keep unknown creation times reportable rather than guessing their age.
    pub(super) fn reports_unreadable_spending(&self) -> bool {
        if !self.chat.spend_availability.unreadable() {
            return false;
        }
        let created = self.shared.created_unix_ms;
        if created == 0 {
            return true;
        }
        libc::time_t::try_from(created / 1000)
            .ok()
            .and_then(seeddesk_core::clock::local_time)
            .is_none_or(|date| (date.tm_year, date.tm_mon, date.tm_mday) >= (126, 9, 1))
    }

    /// A reclaimed archive is historical data, not a background task. Host
    /// retirement and pending operations must settle before it leaves the set.
    pub(super) fn needs_maintenance(&self) -> bool {
        let shared = &self.shared;
        !(self.chat.archived
            && !self.chat.archive_unstored
            && !self.chat.deleting
            && !self.awaits_trusted_decision()
            && !(self.reports_unreadable_spending() && !self.chat.spend_unreadable_notified)
            && !shared.workspace_present
            && !shared.owner_active
            && shared.host.is_none()
            && !shared.host_start_pending
            && !shared.liveness.is_settling()
            && !shared.probe_requested
            && !shared.host_retirement_in_flight
            && shared.pending_submission.is_none()
            && shared.accepted_opening_copies.is_none()
            && shared.pending_host_operations.is_empty()
            && shared.busy_decisions.is_empty()
            && shared.tail.pending.is_empty()
            && shared.activity_tail.retained_pending_bytes() == 0
            && shared
                .settled_workspace_cleanup
                .as_ref()
                .is_some_and(|inputs| inputs.matches(self)))
    }

    pub(crate) fn identity(&self) -> &str {
        &self.shared.identity
    }

    pub(crate) fn is_child(&self) -> bool {
        crate::parent_chat_of(&self.shared.base_branch).is_some()
    }

    pub(super) fn worktree(&self) -> &Path {
        &self.shared.worktree
    }

    /// Search order for relative paths in chat links: SeedDesk worktree first
    /// (checkout-root-relative agent paths), then the workspace directory (files written beside or
    /// before opening a worktree).
    pub(super) fn link_places(&self) -> Vec<PathBuf> {
        let mut places = vec![self.shared.worktree.clone()];
        if self.shared.directory.is_absolute() && self.shared.directory != self.shared.worktree {
            places.push(self.shared.directory.clone());
        }
        places
    }

    /// Whether the last bounded filesystem observation found the linked
    /// checkout still standing on disk.
    pub(crate) fn workspace_is_present(&self) -> bool {
        self.shared.workspace_present
    }

    /// True if the worktree is still on disk and Archive would reclaim it (not marked
    /// `keep_worktree`).
    pub(crate) fn workspace_is_unreclaimed(&self) -> bool {
        self.workspace_is_present() && !self.chat.keep_worktree
    }

    /// The header action this chat offers. A session may hold a live agent or
    /// only a dormant chat's durable build proof; either way, Try, Approve,
    /// and Merge author from its exact attested worktree.
    pub(crate) fn candidate_action(&self) -> Option<CandidateAction> {
        (self.shared.host.is_some()
            && !self.candidate_command_in_flight()
            && !self.is_quarantined())
        .then_some(self.shared.candidate_action)
        .flatten()
    }

    /// Applies the merge manager queue (queued proposals become Cancel merge even with no host
    /// running) and Shift (`unreviewed_held`), which swaps empty/Try for the host's untested merge
    /// while leaving Cancel merge and Approve intact.
    pub(crate) fn header_candidate_action(
        &self,
        snapshot: Option<&ManagerSnapshot>,
        unreviewed_held: bool,
    ) -> Option<CandidateAction> {
        // A Quarantine chat's work is never tried, merged or landed: its
        // agent reviews untrusted code and has nothing of its own to offer.
        if self.is_quarantined() {
            return None;
        }
        let displayed =
            displayed_candidate_action(self.candidate_action(), snapshot, self.identity());
        // A Keep Going chat's agent never rests long enough for an offer of
        // its own, so the work it already submitted is offered instead.
        let displayed = displayed.or_else(|| {
            (self.shared.host.is_some()
                && self.shared.kept_submission.is_some()
                && !self.shared.kept_submission_press_in_flight)
                .then_some(CandidateAction::MergeSubmitted)
        });
        match displayed {
            None | Some(CandidateAction::Try) if unreviewed_held => {
                self.unreviewed_candidate_action().or(displayed)
            }
            _ => displayed,
        }
    }

    /// Computes the auto-merge press: converts Try to untested merge (matching flake-hunt repair)
    /// and approves a running preview, skipping queued proposals, merge repairs, and
    /// already-requested commits; host still re-authorizes against exact commit and mode.
    pub(crate) fn auto_merge_press(
        &self,
        snapshot: Option<&ManagerSnapshot>,
    ) -> Option<(CandidateAction, CandidateRequest)> {
        if !self.auto_merge_in_effect()
            || self.is_quarantined()
            || self.shared.workspace_head_oid.is_empty()
            || self.automatic_merge_request().is_some()
        {
            return None;
        }
        let offered = self.candidate_action();
        if displayed_candidate_action(offered, snapshot, self.identity()) != offered {
            return None;
        }
        match offered {
            Some(CandidateAction::Approve) => {
                Some((CandidateAction::Approve, CandidateRequest::AutomaticMerge))
            }
            offered => super::flake_hunt::automatic_merge_request(
                offered,
                self.unreviewed_candidate_action(),
            ),
        }
    }

    /// Whether auto merge mode is in effect for this chat: its own mode is
    /// on, and no coordinator above a child that lands itself holds it.
    pub(crate) fn auto_merge_in_effect(&self) -> bool {
        self.chat.auto_merge && !self.shared.auto_merge_held
    }

    fn automatic_merge_request(&self) -> Option<&AutoMergeRequest> {
        self.shared.auto_merge_requested.as_ref().filter(|request| {
            let mut app_heads = self.shared.workspace_app_heads.clone();
            app_heads.sort();
            request.revision == self.shared.workspace_head_oid && request.app_heads == app_heads
        })
    }

    /// Tracks in-flight auto-merge steps after turn end (worktree settling, offered merge,
    /// in-flight/accepted press until manager reports Queued) so the attention sign does not fire
    /// prematurely; stops counting if manager is unreachable, press is refused, or proposal is
    /// returned.
    pub(crate) fn merges_automatically(
        &self,
        snapshot: Option<&ManagerSnapshot>,
        manager_reachable: bool,
    ) -> bool {
        if !self.auto_merge_in_effect() || self.shared.workspace_head_oid.is_empty() {
            return false;
        }
        if let Some(request) = self.automatic_merge_request() {
            return if request.accepted {
                !snapshot.is_some_and(|snapshot| {
                    chat_revision_is_reported(snapshot, self.identity(), &request.revision)
                })
            } else {
                self.candidate_command_in_flight()
            };
        }
        manager_reachable
            && (self.turn_outcome_is_settling() || self.auto_merge_press(snapshot).is_some())
    }

    /// True while Mutator drives an automatic merge repair unattended so idle gaps between repair
    /// steps do not call the user; stops once the user writes into the chat or the manager holds a
    /// repair for human decision.
    pub(crate) fn repairs_unattended(&self, snapshot: Option<&ManagerSnapshot>) -> bool {
        self.chat.repair.is_some()
            && !self.chat.person_has_written()
            && !snapshot
                .is_some_and(|snapshot| chat_repair_awaits_person(snapshot, self.identity()))
    }

    /// True while the host has raised its post-turn fence on the exact tick the agent became Ready
    /// to inspect the worktree before publishing merge offers (transcript failures fail the chat
    /// instead of marking Ready).
    pub(super) fn turn_outcome_is_settling(&self) -> bool {
        matches!(self.chat.status, ChatStatus::Ready)
            && matches!(
                self.shared.liveness,
                SharedLiveness::Live {
                    submission_fenced: true,
                    ..
                }
            )
    }

    /// Chat-local half of detecting a chat stopped with nothing on its way to land (no accepted
    /// commit, in-flight merge press, or recorded landing); pair with
    /// `crate::landing_wait::manager_landing_record` for queued proposals.
    pub(crate) fn rests_without_work_to_land(&self) -> bool {
        self.chat.merged.is_none() && self.rests_with_nothing_on_its_way()
    }

    /// Variant of [`Self::rests_without_work_to_land`] for `crate::landing_wait::Until::Done`:
    /// checks only current work in motion, ignoring whether prior parts already landed.
    pub(crate) fn rests_with_nothing_on_its_way(&self) -> bool {
        self.chat.has_agent_input()
            && !self.chat.archived
            && !self.chat.deleting
            && self.agent_has_come_to_rest()
            && !self.turn_outcome_is_settling()
            && !self.candidate_command_in_flight()
            && self.shared.candidate_action.is_none()
            && self.shared.unreviewed_candidate_action.is_none()
    }

    /// Child-wait counterpart to [`Self::rests_without_work_to_land`]: independent of prior
    /// landings, pending proposals, or unsubmitted accepted commits, and counts overdue
    /// post-turn background commands as resting while preserving Stop-button semantics.
    pub(crate) fn rests_as_child(&self) -> bool {
        self.chat.has_agent_input()
            && !self.chat.archived
            && !self.chat.deleting
            && !self.turn_outcome_is_settling()
            && self.agent_has_come_to_rest_for_child()
    }

    /// Bounded `AGENT_STOPPED_REASON`-prefixed cause sent to a coordinator parked on its children.
    pub(crate) fn child_rest_reason(&self) -> String {
        let raw = if let Some(error) = self.shared.last_turn_error.as_deref() {
            format!(
                "{}{error}",
                crate::children_wait::PROVIDER_ERROR_REST_PREFIX
            )
        } else if self.shared.background_tasks_overdue && self.chat.live_subordinate_agents == 0 {
            crate::children_wait::BACKGROUND_COMMAND_REST_REASON.to_owned()
        } else {
            crate::children_wait::PLAIN_REST_REASON.to_owned()
        };
        crate::landing_wait::reason_text(&raw)
    }

    /// Classifies what a stopped chat left behind, claiming nothing was committed only when certain
    /// (no worktree opened, or worktree stands clean on its starting commit).
    pub(crate) fn work_left_behind(&self) -> crate::landing_wait::LeftBehind {
        use crate::landing_wait::LeftBehind;
        let shared = &self.shared;
        if shared.workspace_dirty {
            LeftBehind::Uncommitted
        } else if shared.app_worktrees.is_empty()
            && (!shared.worktree_open || shared.workspace_head_oid == shared.base_oid)
        {
            LeftBehind::Nothing
        } else {
            LeftBehind::Unaccepted
        }
    }

    /// Whether a candidate command this window sent is still in flight, which
    /// is when neither the disabled explanation nor its override may be shown:
    /// the host is already acting on the last press.
    fn candidate_control_is_settled(&self) -> bool {
        self.shared.host.is_some()
            && self.shared.candidate_action.is_none()
            && !self.candidate_command_in_flight()
    }

    fn candidate_command_in_flight(&self) -> bool {
        self.shared
            .pending_host_operations
            .get(&FrontendHostOperationKind::Candidate)
            .is_some_and(|operation| operation.in_flight)
    }

    /// Whether this chat's offered Try builds its preview's runtime first,
    /// which the header says by naming the control Build preview. The host
    /// decides what the press does; this only names it.
    pub(crate) fn try_builds_preview_first(&self) -> bool {
        self.shared.preview_build_required && self.candidate_action() == Some(CandidateAction::Try)
    }

    /// Why the header keeps Try in its ordinary place without allowing a
    /// press. The host remains the authority for the enabled action; this is
    /// only its bounded explanation for the disabled presentation.
    pub(crate) fn blocked_try_reason(&self) -> Option<&str> {
        (self.candidate_control_is_settled() && !self.is_quarantined())
            .then_some(self.shared.blocked_try_reason.as_deref())
            .flatten()
    }

    /// Merge action offered when Shift is held (beside Try or on unpreviewable revisions);
    /// authorized by the host separately from the ordinary offer and re-verified on press.
    pub(crate) fn unreviewed_candidate_action(&self) -> Option<CandidateAction> {
        (self.shared.host.is_some()
            && !self.is_quarantined()
            && matches!(
                self.shared.candidate_action,
                None | Some(CandidateAction::Try)
            )
            && !self.candidate_command_in_flight())
        .then_some(self.shared.unreviewed_candidate_action)
        .flatten()
    }

    /// Suppresses the disabled Try explanation when Cancel merge occupies the slot (queued proposal
    /// is past that build) or while Shift is held (the button becomes an active merge action).
    pub(crate) fn header_blocked_try_reason(
        &self,
        snapshot: Option<&ManagerSnapshot>,
        unreviewed_held: bool,
    ) -> Option<&str> {
        self.header_candidate_action(snapshot, unreviewed_held)
            .is_none()
            .then(|| self.blocked_try_reason())
            .flatten()
    }

    /// Large-app size advisory, deliberately sharing the `blocked_try_reason` wire slot when a
    /// candidate action is offered; excludes `try_builds_preview_first` because payloads are
    /// unbuilt and older hosts put control explanations there.
    pub(crate) fn candidate_advisory(&self) -> Option<&str> {
        (self.candidate_action().is_some() && !self.try_builds_preview_first())
            .then_some(self.shared.blocked_try_reason.as_deref())
            .flatten()
    }

    /// Reports whether the header candidate slot is occupied for layout; Shift only changes the
    /// control's action, never its presence, so geometry needs no modifier state.
    pub(crate) fn header_candidate_control_is_visible(
        &self,
        snapshot: Option<&ManagerSnapshot>,
    ) -> bool {
        self.header_candidate_action(snapshot, false).is_some()
            || self.header_blocked_try_reason(snapshot, false).is_some()
    }

    /// True if the broker's loaded preview generation came from this chat's Try; requires an
    /// attached host (unhosted chats return false and fall back to landed state).
    pub(crate) fn preview_is_active(&self) -> bool {
        self.shared.host.is_some() && self.shared.preview_active
    }

    /// Computes the row's Active badge state from one atomic host snapshot so loaded preview, built
    /// commit, and worktree state are read together.
    pub(crate) fn preview_standing(&self) -> PreviewStanding {
        if !self.preview_is_active() {
            return PreviewStanding::NotLoaded;
        }
        match self.shared.preview_revision_oid.as_deref() {
            None => PreviewStanding::Unnamed,
            Some(revision)
                if revision == self.shared.workspace_head_oid && !self.shared.workspace_dirty =>
            {
                PreviewStanding::Held
            }
            Some(_) => PreviewStanding::Outgrown,
        }
    }

    /// Reports cached uncommitted work (staged, unstaged, or untracked) only after an attached host
    /// answers a snapshot; unhosted projections return false and manual Archive checks disk
    /// directly.
    pub(crate) fn workspace_holds_uncommitted_work(&self) -> bool {
        self.shared.host.is_some()
            && self.shared.host_snapshot_answered
            && self.shared.workspace_dirty
    }

    /// True when a human VM-lab grant is active (`release_available`: includes idle/booting,
    /// excludes failed/revoking); gated on `host.is_some()` so a dead host's stale snapshot cannot
    /// advertise lost access.
    pub(crate) fn has_vm_access(&self) -> bool {
        self.shared.host.is_some()
            && self
                .shared
                .vm
                .as_ref()
                .is_some_and(|status| status.release_available)
    }

    /// The build progress this window can still attribute to a live chat
    /// host. A detached or unreachable host cannot truthfully say that work
    /// it last reported is still running.
    pub(super) fn live_build_progress(&self) -> Option<&AuthoritativeGateProgress> {
        if self.shared.host.is_some() && matches!(self.shared.liveness, SharedLiveness::Live { .. })
        {
            self.shared.authoritative_gate_progress.as_ref()
        } else {
            None
        }
    }

    /// Returns durable Flake Gate requirements and sign-offs even for dormant chats without a host;
    /// live run status is separated into [`Self::live_flake_gate_run`].
    pub(crate) fn flake_gate(&self) -> Option<&FlakeGateWire> {
        self.shared.flake_gate.as_ref()
    }

    /// The Flake Gate run this window can still attribute to a live chat
    /// host. A detached or unreachable host cannot truthfully say that work
    /// it last reported is still running.
    pub(crate) fn live_flake_gate_run(&self) -> Option<&FlakeGateRunWire> {
        if self.shared.host.is_some() && matches!(self.shared.liveness, SharedLiveness::Live { .. })
        {
            self.shared.flake_gate.as_ref()?.running.as_ref()
        } else {
            None
        }
    }

    /// Whether the authoritative gate would refuse to start on this chat's
    /// exact revision because tests it changed have not been repeated.
    pub(crate) fn flake_gate_is_required(&self) -> bool {
        self.flake_gate().is_some_and(FlakeGateWire::required)
    }

    /// Flake Gate status for the status line; [`Self::status_line`] must read from this alone so
    /// click targets match the displayed text, returning `None` whenever a higher-priority state
    /// outranks it.
    pub(crate) fn flake_gate_status(&self) -> Option<FlakeGateStatus<'_>> {
        if self.prepared_deferred
            || self.shared.host.is_none()
            || self.shared.host_start_pending
            || self.shared.pending_submission.is_some()
        {
            return None;
        }
        if let Some(run) = self.live_flake_gate_run() {
            return Some(FlakeGateStatus::Running(run));
        }
        // A requirement is a standing state of the revision rather than work
        // in motion, so everything actually happening is named first. The
        // sidebar mark and the panel keep it visible meanwhile.
        if self.live_build_progress().is_some()
            || self.agent_is_working()
            || (self.shared.background_tasks_overdue
                && self.chat.live_subordinate_agents == 0
                && self.shared.background_tasks_quiet_since_unix_ms.is_some())
        {
            return None;
        }
        let gate = self.flake_gate().filter(|gate| gate.required())?;
        Some(FlakeGateStatus::Required(gate.remaining()))
    }

    /// True only once a live build is classified as an authoritative acceptance attempt; avoids
    /// showing the gate mark speculatively during unclassified startup.
    pub(crate) fn authoritative_gate_is_running(&self) -> bool {
        self.live_build_progress()
            .is_some_and(|progress| progress.authoritative)
    }

    /// Whether the live build is a focused command (`make focused`), as the
    /// host named it. It cannot coincide with an authoritative gate: a chat's
    /// broker runs one brokered operation at a time.
    pub(crate) fn focused_command_is_running(&self) -> bool {
        self.live_build_progress().is_some_and(|progress| {
            progress.diagnostic == Some(RunningDiagnosticWire::FocusedCommand)
        })
    }

    /// True when a prepare-chat, raw-diagnostic, or Full Repository soak card awaits a human press
    /// in this chat, marking the sidebar row and attention target.
    pub(crate) fn awaits_trusted_decision(&self) -> bool {
        self.shared.pending_diagnostic.is_some()
            || self.shared.pending_soak.is_some()
            || self.shared.unanswered_prepared_chat().is_some()
    }

    /// True when any unanswered question card in this chat is waiting on the person — ordinary
    /// `ask_question` and provider clarifications, wishlist implementation requests, and
    /// dependency approvals alike. Questions currently held by another chat stay quiet until they
    /// reach the person, and archived or deleting chats stop calling for an answer.
    pub(crate) fn awaits_person_question(&self) -> bool {
        !self.chat.archived
            && !self.chat.deleting
            && self
                .shared
                .questions
                .iter()
                .any(crate::questions::QuestionCard::waits_for_person)
    }

    /// True when a window-control confirmation card is waiting on the person in this chat.
    pub(crate) fn awaits_window_control_confirmation(&self) -> bool {
        !self.chat.archived
            && !self.chat.deleting
            && self
                .shared
                .window_control
                .as_ref()
                .is_some_and(|state| state.pending.is_some())
    }

    /// True when any permission, confirmation, or question card in this chat is waiting on the
    /// person, raising the yellow `(!)` leading indicator on its sidebar row.
    pub(crate) fn awaits_person_card(&self) -> bool {
        self.awaits_trusted_decision()
            || self.awaits_person_question()
            || self.awaits_window_control_confirmation()
    }

    /// True when a live host reports the agent idle with no turn, background task, queued message,
    /// park, gate, diagnostic, or Flake Gate running; unhosted chats never count as at rest.
    pub(crate) fn agent_has_come_to_rest(&self) -> bool {
        self.has_live_provider_state()
            && !self.agent_is_running()
            && self.live_build_progress().is_none()
            && self.live_flake_gate_run().is_none()
    }

    /// True when a live child host has no turn, subordinate agent, queued input, park, gate, or
    /// Flake Gate running, also treating overdue post-turn background commands as resting without
    /// altering global [`Self::agent_is_running`] Stop-button behaviour.
    fn agent_has_come_to_rest_for_child(&self) -> bool {
        if self.agent_has_come_to_rest() {
            return true;
        }
        self.has_live_provider_state()
            && self.shared.background_tasks_overdue
            && self.chat.live_subordinate_agents == 0
            && matches!(self.chat.status, ChatStatus::Ready | ChatStatus::Failed(_))
            && !self.shared.provider_parked
            && !self.chat.subagent_limit_pending
            && !self.message_is_on_its_way()
            && !self.shared.stop_after_start
            && self.shared.host_queued.is_empty()
            && !self
                .shared
                .pending_host_operations
                .contains_key(&FrontendHostOperationKind::Stop)
            && self.live_build_progress().is_none()
            && self.live_flake_gate_run().is_none()
    }

    /// A descriptor is durable provenance. Only an answered snapshot supplies
    /// provider state; a guardian attachment alone has revision zero.
    pub(crate) fn has_live_provider_state(&self) -> bool {
        self.shared.host.is_some()
            && self.shared.host_revision > 0
            && matches!(self.shared.liveness, SharedLiveness::Live { .. })
    }

    /// Drives the thinking indicator from the attached live host's snapshot; dormant or merely
    /// discovered chats have no live work to animate.
    pub(super) fn agent_is_working(&self) -> bool {
        // Once the host says the post-turn background tasks are overdue,
        // they stop standing for work that is going well, and the indicator
        // only ever stands for that.
        self.has_live_provider_state()
            && (self.chat.live_subordinate_agents > 0
                || (agent_is_working(
                    &self.chat.status,
                    self.chat.background_tasks,
                    self.chat.live_subordinate_agents,
                ) && !self.shared.background_tasks_overdue))
    }

    /// True when the Stop control has submitted work, an unresolved Stop, or live host activity to
    /// cancel; deliberately excludes a provider starting up with nothing sent yet (see
    /// [`agent_is_only_starting_up`]).
    pub(crate) fn agent_is_running(&self) -> bool {
        self.chat.subagent_limit_pending
            || self.message_is_on_its_way()
            || self.shared.stop_after_start
            || !self.shared.host_queued.is_empty()
            || self
                .shared
                .pending_host_operations
                .contains_key(&FrontendHostOperationKind::Stop)
            || (self.has_live_provider_state()
                && (self.shared.provider_parked
                    || (agent_is_running_for_state(
                        &self.chat.status,
                        self.chat.background_tasks,
                        self.chat.live_subordinate_agents,
                    ) && !agent_is_only_starting_up(
                        &self.chat.status,
                        self.chat.has_agent_input(),
                        self.chat.queued.len(),
                    ))))
    }

    /// Returns the prompt suggestion only when accepting it would start the exact next turn it was
    /// predicted for (live provider at rest, nothing in flight, empty input).
    pub(crate) fn offered_prompt_suggestion(&self) -> Option<&str> {
        let suggestion = self.shared.prompt_suggestion.as_deref()?;
        (!self.prepared_deferred
            && self.has_live_provider_state()
            && matches!(self.chat.status, ChatStatus::Ready)
            && !self.agent_is_running()
            && self.chat.input.text().is_empty()
            && self.chat.pictures.is_empty())
        .then_some(suggestion)
    }

    /// Bridges the race where a submitted message reaches the log before the host status snapshot
    /// updates, preventing false idle/attention state; covers durable `pending_submission` (even
    /// pre-host) and host-attached snapshots predating the accepted submission.
    pub(crate) fn message_is_on_its_way(&self) -> bool {
        self.shared.pending_submission.is_some()
            || (self.shared.host.is_some()
                && matches!(self.shared.liveness, SharedLiveness::Live { .. })
                && (self.shared.agent_input_snapshots_awaited > 0
                    || self
                        .shared
                        .submission_described_from
                        .is_some_and(|revision| self.shared.host_revision < revision)))
    }

    /// True once input has been recorded or dispatched (including the startup delay before an
    /// opening is logged so new edits cannot join it, and Mutator instructions such as repair
    /// chats).
    pub(crate) fn conversation_has_begun(&self) -> bool {
        self.chat.has_agent_input()
            || self.shared.pending_submission.is_some()
            || !self.chat.queued.is_empty()
    }

    pub(crate) fn enter_step(&self) -> EnterStep {
        message_enter_step(
            self.conversation_has_begun(),
            self.chat.prepared_to_send().len(),
            self.chat.input.text().trim(),
        )
    }

    /// True while a turn start is in flight via message submission, mixed-chat handover, or
    /// manager-delegated conflict merge; stays true across retry-ledger attempts and delayed
    /// provider starts so the UI does not falsely call the user.
    pub(crate) fn turn_is_on_its_way(&self) -> bool {
        self.message_is_on_its_way()
            || self
                .shared
                .pending_host_operations
                .contains_key(&FrontendHostOperationKind::Handover)
            || self
                .shared
                .pending_host_operations
                .get(&FrontendHostOperationKind::Merge)
                .and_then(|operation| operation.merge.as_ref())
                .is_some_and(ChatHostWireCommand::is_manager_delegation)
    }

    /// Header path opened in the file manager (worktree, or workspace directory for workspace
    /// chats); returns empty while provisional because the path is not chosen until the chat record
    /// is saved.
    pub(crate) fn worktree_path(&self) -> &Path {
        if self.shared.liveness.is_provisional() {
            return Path::new("");
        }
        &self.shared.directory
    }

    pub(crate) fn provisional_chat_number(&self) -> Result<u64> {
        ensure!(
            self.shared.liveness.is_provisional(),
            "chat is no longer provisional"
        );
        let prefix = format!("mutator/{}/chat-", self.identity());
        let number = self
            .shared
            .branch
            .strip_prefix(&prefix)
            .context("provisional chat lost its reserved number")?
            .parse::<u64>()?;
        ensure!(
            number > 0,
            "provisional chat has an invalid reserved number"
        );
        Ok(number)
    }

    /// Sidebar/header status from the host; `now_unix_ms` is the frame wall clock used only to
    /// check whether a running gate's ETA is still in the future.
    pub(crate) fn status_line(&self, now_unix_ms: u64) -> (String, Color) {
        use crate::localization::text;
        if self.prepared_deferred {
            return (
                text("Prepared opening preserved on disk · not safely loaded").to_owned(),
                themed(|palette| palette.transcript.status_unsettled),
            );
        }
        let now = seeddesk_core::clock::behaviour();
        let submission_pending = self.shared.pending_submission.is_some();
        if self.shared.stop_after_start {
            return (
                text("Stopping this chat’s startup…").to_owned(),
                themed(|palette| palette.transcript.status_warning),
            );
        }
        if let Some(reason) = self.shared.startup_refusal {
            return (
                format!(
                    "{}: {reason} · {}",
                    text("Could not start"),
                    text("Open it again to retry")
                ),
                crate::failure_accent_color(),
            );
        }
        if self.shared.host_start_pending
            && !self.shared.pending_submission_retry.capacity_waiting
            && !(submission_pending && self.shared.pending_submission_retry.warning_due(now))
        {
            return (
                text("Starting this chat · preparing its private workspace").to_owned(),
                themed(|palette| palette.transcript.status_working),
            );
        }
        if self
            .shared
            .pending_host_operations
            .contains_key(&FrontendHostOperationKind::Stop)
        {
            return (
                text("Stop not yet confirmed · retry Stop").to_owned(),
                themed(|palette| palette.transcript.status_warning),
            );
        }
        if submission_pending {
            return self.shared.pending_submission_retry.status_line(now);
        }
        if self.has_live_provider_state() {
            // A Flake Gate run outranks the build timer beside it. Both are
            // this chat's broker working on this revision, and only one of
            // them can say which test is being repeated.
            if let Some(FlakeGateStatus::Running(run)) = self.flake_gate_status() {
                let gate = self.flake_gate();
                let elapsed = self
                    .live_build_progress()
                    .map(|progress| progress.elapsed(seeddesk_core::clock::behaviour()))
                    .unwrap_or_else(|| Duration::from_millis(run.elapsed_millis));
                return (
                    flake_gate_status_text(
                        elapsed,
                        run,
                        gate.and_then(FlakeGateWire::running_check_name),
                        gate.map_or(DEFAULT_FLAKE_REPETITIONS, |gate| gate.required_repetitions),
                        now_unix_ms,
                    ),
                    themed(|palette| palette.transcript.status_working),
                );
            }
            if let Some(progress) = self.live_build_progress() {
                let elapsed = progress.elapsed(seeddesk_core::clock::behaviour());
                let eta = progress.eta_unix_ms.map(|finish_unix_ms| GateEta {
                    finish_unix_ms,
                    now_unix_ms,
                });
                // A diagnostic the host named is called by its own name. Only
                // an attempt that has not said what it is yet stays a build.
                let diagnostic = progress.diagnostic.filter(|_| !progress.authoritative);
                return (
                    if let Some(diagnostic) = diagnostic {
                        crate::diagnostic_status_text(
                            elapsed,
                            diagnostic,
                            progress.queued,
                            progress.jobs.as_ref(),
                            eta,
                        )
                    } else if progress.updating {
                        crate::updating_gate_status_text(
                            elapsed,
                            progress.authoritative,
                            progress.jobs.as_ref(),
                            eta,
                            progress.failures,
                        )
                    } else if progress.queued {
                        queued_gate_status_text(elapsed, progress.authoritative, progress.failures)
                    } else {
                        authoritative_gate_status_text(
                            elapsed,
                            progress.authoritative,
                            progress.jobs.as_ref(),
                            eta,
                            progress.failures,
                            progress.check_failures,
                        )
                    },
                    themed(|palette| palette.transcript.status_working),
                );
            }
            if let Some(wait) = self
                .shared
                .release_check_wait
                .as_ref()
                .filter(|_| self.shared.provider_parked)
            {
                return (
                    crate::localization::release_check_wait_status(wait),
                    themed(|palette| palette.transcript.status_working),
                );
            }
            if let Some(wait) = self
                .shared
                .restart_wait
                .as_ref()
                .filter(|_| self.shared.provider_parked)
            {
                return (
                    match &wait.timer {
                        Some(timer) => crate::localization::timed_wait_status(timer, now_unix_ms),
                        None => crate::localization::restart_wait_status(wait.commit.as_deref()),
                    },
                    themed(|palette| palette.transcript.status_working),
                );
            }
            // An agent parked until other chats land is waiting on purpose,
            // in the colour a gate's wait uses; its notice in the chat links
            // every chat it waits for.
            if let Some(wait) = self
                .shared
                .landing_wait
                .as_ref()
                .filter(|wait| wait.parked && self.shared.provider_parked)
            {
                return (
                    crate::localization::landing_wait_status(wait),
                    themed(|palette| palette.transcript.status_working),
                );
            }
            // Overdue background tasks replace the ordinary promise with a plain warning-coloured
            // report (like a stalled turn): reader action is needed and nothing here progresses on
            // its own.
            if self.shared.background_tasks_overdue && self.chat.live_subordinate_agents == 0 {
                if let Some(quiet_since) = self.shared.background_tasks_quiet_since_unix_ms {
                    return (
                        overdue_background_tasks_status_text(
                            &self.chat.voice_label(),
                            quiet_since,
                            now_unix_ms,
                            self.chat.background_tasks,
                        ),
                        themed(|palette| palette.transcript.status_warning),
                    );
                }
            }
            if let Some(FlakeGateStatus::Required(remaining)) = self.flake_gate_status() {
                return (
                    flake_gate_required_status_text(remaining),
                    flake_gate_required_color(),
                );
            }
            (
                hosted_chat_status_text(
                    self.chat.agent,
                    &self.chat.status,
                    &self.chat.voice_label(),
                    self.chat.background_tasks,
                    self.chat.live_subordinate_agents,
                ),
                status_color(
                    &self.chat.status,
                    self.chat.background_tasks,
                    self.chat.live_subordinate_agents,
                ),
            )
        } else if !self.shared.owner_active && !self.shared.liveness.is_settling() {
            (
                text("Ready · send a message").to_owned(),
                themed(|palette| palette.transcript.status_idle),
            )
        } else {
            self.shared.liveness.status_line()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlakeGateStatus<'a> {
    /// A run this window can attribute to a live host, and its progress.
    Running(&'a FlakeGateRunWire),
    /// Nothing is running and this many tests are still owed.
    Required(usize),
}

/// Monotonic frontend continuation of the broker's build timer; snapshot polling periodically
/// updates the elapsed base so durations advance smoothly without comparing wall clocks across
/// processes.
#[derive(Clone, Debug)]
pub(crate) struct AuthoritativeGateProgress {
    /// The displayed counts forecast the replacement plan during a code update.
    pub(crate) updating: bool,
    pub(super) elapsed_at_observation: Duration,
    pub(super) observed_at: Instant,
    /// True once the host has classified this attempt as an authoritative gate rather than a
    /// diagnostic build; replaced wholesale on each elapsed-time observation so a second attempt
    /// never inherits the first's standing.
    pub(crate) authoritative: bool,
    /// Attempt ID whose `SDScheduler` record (`scheduler_feed.rs`) supplies the fields below;
    /// replaced wholesale with each elapsed-time observation.
    pub(crate) attempt_id: Option<String>,
    /// Progress through Test Jobs from `SDScheduler`; `None` until jobs appear, while waiting on
    /// the Test Worker Pool, or if `SDScheduler` is unreadable.
    pub(crate) jobs: Option<GateJobCounts>,
    /// When the attempt's record says it should finish, from its pending
    /// jobs' recorded durations. `None` while the gate is still estimating,
    /// while it is queued, and for a diagnostic build.
    pub(crate) eta_unix_ms: Option<u64>,
    /// Prior gate failures for this chat at observation time; replaced wholesale with each
    /// elapsed-time observation, or `None` for older hosts.
    pub(crate) failures: Option<u32>,
    /// Failed checks in this running gate (`None` while 0). After a first failure, already-running
    /// jobs finish without starting new ones, so a still-running gate may already have lost.
    pub(crate) check_failures: Option<u32>,
    /// Whether this gate is alive but waiting for shared host capacity rather
    /// than working, from its attempt's record.
    pub(crate) queued: bool,
    /// Named diagnostic when this build is a diagnostic (`None` for gates or older hosts); replaced
    /// wholesale with each elapsed-time observation.
    pub(crate) diagnostic: Option<RunningDiagnosticWire>,
}

impl AuthoritativeGateProgress {
    pub(crate) fn elapsed(&self, now: Instant) -> Duration {
        self.elapsed_at_observation
            .saturating_add(now.saturating_duration_since(self.observed_at))
    }
}

/// Wire-shaped gate snapshot from a host; fields other than `running` are `None` for older
/// snapshots, and all are absent when no gate is running.
#[derive(Clone, Debug, Default)]
pub(crate) struct ObservedGate {
    pub(crate) running: bool,
    pub(crate) elapsed_millis: Option<u64>,
    pub(crate) authoritative: bool,
    pub(crate) attempt_id: Option<String>,
    pub(crate) failures: Option<u32>,
    pub(crate) diagnostic: Option<RunningDiagnosticWire>,
}

pub(crate) fn project_authoritative_gate_progress(
    progress: &mut Option<AuthoritativeGateProgress>,
    observed: ObservedGate,
    observed_at: Instant,
) {
    let ObservedGate {
        running,
        elapsed_millis,
        authoritative,
        attempt_id,
        failures,
        diagnostic,
    } = observed;
    if !running {
        *progress = None;
        return;
    }
    if let Some(elapsed_millis) = elapsed_millis {
        // What the attempt's record said is kept while the observation names
        // the same attempt; the caller shows the scheduler's latest status
        // over it either way.
        let kept = progress
            .take()
            .filter(|previous| previous.attempt_id.is_some() && previous.attempt_id == attempt_id);
        *progress = Some(AuthoritativeGateProgress {
            updating: kept.as_ref().is_some_and(|kept| kept.updating),
            elapsed_at_observation: Duration::from_millis(elapsed_millis),
            observed_at,
            authoritative,
            attempt_id,
            jobs: kept.as_ref().and_then(|kept| kept.jobs),
            eta_unix_ms: kept.as_ref().and_then(|kept| kept.eta_unix_ms),
            failures,
            check_failures: kept.as_ref().and_then(|kept| kept.check_failures),
            queued: kept.as_ref().is_some_and(|kept| kept.queued),
            diagnostic,
        });
    } else if progress.is_none() {
        // A newer frontend may briefly read a host from before elapsed time
        // joined the optional wire projection. Preserve a timer it has
        // already begun instead of resetting it on every legacy snapshot.
        *progress = Some(AuthoritativeGateProgress {
            updating: false,
            elapsed_at_observation: Duration::ZERO,
            observed_at,
            authoritative: false,
            attempt_id: None,
            jobs: None,
            eta_unix_ms: None,
            failures: None,
            check_failures: None,
            queued: false,
            diagnostic: None,
        });
    }
}

pub(crate) fn shared_snapshot_since_revision(
    host_revision: u64,
    force_full_snapshot: bool,
) -> Option<u64> {
    (host_revision != 0 && !force_full_snapshot).then_some(host_revision)
}

/// Deduplicates host-unreachable logging so dormant chats do not flood the journal on every probe;
/// `reported` is cleared once the host answers again.
pub(crate) fn host_silence_is_new(reported: &mut Option<String>, reason: &str) -> bool {
    if reported.as_deref() == Some(reason) {
        return false;
    }
    *reported = Some(reason.to_owned());
    true
}

/// Deduplicates guardian reattachment logging across periodic health checks using `(pid,
/// endpoint)`; restarted hosts change PID and failed/stale checks clear `reported`.
pub(crate) fn guardian_attachment_is_new(
    reported: &mut Option<(u32, String)>,
    host_pid: u32,
    ipc_socket_name: &str,
) -> bool {
    if reported
        .as_ref()
        .is_some_and(|(pid, socket)| *pid == host_pid && socket == ipc_socket_name)
    {
        return false;
    }
    *reported = Some((host_pid, ipc_socket_name.to_owned()));
    true
}

/// One merge this window asked a chat's host for without a press, because
/// the chat is in auto merge mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AutoMergeRequest {
    pub(super) revision: String,
    /// The asset repository commits included in the request, sorted by repository.
    pub(super) app_heads: Vec<(String, String)>,
    /// The host answered that it handed this commit to the merge manager.
    /// Until the manager's own report names the commit, this is the only
    /// sign this window has that the merge is under way.
    pub(super) accepted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AppWorktreeView {
    pub(crate) repository: String,
    pub(crate) path: PathBuf,
    /// The clone's branch the work goes back to, and the commit it is
    /// measured from: the null commit for a repository that had none.
    pub(crate) base_branch: String,
    pub(crate) base_oid: String,
}

/// A chat this frontend reads from the shared store. Its message draft, scroll,
/// and selection live in this frontend's `Chat`; transcript changes arrive
/// through the tail, and mutations are sent to its isolated host.
#[derive(Debug)]
pub(crate) struct SharedChat {
    pub(super) identity: String,
    pub(crate) branch: String,
    /// The chat's SeedDesk worktree: its recorded directory for a chat whose
    /// directory is its worktree, `<directory>/SeedDesk` for a workspace
    /// chat, which has it only once [`Self::worktree_open`] says so.
    pub(crate) worktree: PathBuf,
    /// The chat's own directory in its worktree storage, as its identity line
    /// records it: what its presence, size and archive cleanup are about.
    pub(crate) directory: PathBuf,
    /// The chat's directory is a workspace, whose worktree opens on demand.
    pub(crate) worktrees_on_demand: bool,
    /// Whether the chat has its SeedDesk worktree. Always true for a chat
    /// whose directory is its worktree.
    pub(crate) worktree_open: bool,
    /// The worktrees a workspace chat opened in asset repositories, in the
    /// order its record names them. Like the SeedDesk worktree, each is
    /// opened once and never closed.
    pub(crate) app_worktrees: Vec<AppWorktreeView>,
    /// Last bounded background observation of the linked checkout (cleared only on definite missing
    /// path); rendering never touches the filesystem, and store polls keep Archive views current
    /// across processes.
    pub(crate) workspace_present: bool,
    pub(crate) archive_cleanup_epoch: u64,
    pub(crate) settled_workspace_cleanup: Option<WorkspaceCleanupInputs>,
    /// Allocated disk space across every location this chat alone owns. It is
    /// a frontend reading rather than durable chat state: one bounded worker
    /// refreshes it, and rendering never walks the filesystem.
    pub(crate) storage: ChatStorageUsage,
    pub(crate) base_branch: String,
    pub(crate) base_oid: String,
    pub(crate) created_unix_ms: u64,
    pub(crate) owner_socket: PathBuf,
    /// Durable owner activity. False means no replacement frontend should
    /// resurrect the ended agent merely because it shares a guardian name.
    pub(crate) owner_active: bool,
    /// Whether activity and endpoint came from a valid owner sidecar.
    /// Guardian recovery requires this proof.
    pub(super) owner_recorded: bool,
    /// Last user-issued Stop seen in the owner sidecar. Guardian retirement
    /// deliberately does not advance this fence.
    pub(crate) observed_explicit_stop: Option<String>,
    pub(crate) host: Option<GuardianHostedChatDescriptor>,
    /// The last transient role roots proved by this exact host snapshot. They
    /// are forwarded to the broker for validation and never enter durable chat
    /// state.
    pub(crate) process_roles: Vec<ChatHostProcessRoleWire>,
    /// Frontend-only admission flag while guardian startup runs on the bounded lifecycle worker;
    /// after window replacement, durable pending submissions re-trigger startup.
    pub(crate) host_start_pending: bool,
    pub(crate) stop_after_start: bool,
    /// A picker press waiting for this frontend's host startup. It opens no
    /// window access and is discarded on failure or when leaving the chat.
    pub(crate) window_control_pick_pending: Option<u64>,
    pub(crate) latest_window_control_token: Option<u64>,
    /// The chat's title last sent to the windows it controls after a rename
    /// ([`Mutator::relabel_controlled_windows`]).
    pub(crate) window_label_sent: Option<String>,
    /// The colour sent with the person's Allow, until a status shows what
    /// became of it: no other chat allowed meanwhile is given the same one.
    pub(crate) window_tint_offered: Option<u8>,
    /// Queued VM decision awaiting host startup; kept when leaving the chat (unlike screen-local
    /// state), but discarded with notice if startup fails.
    pub(crate) vm_decision_awaiting_host: Option<ChatHostWireCommand>,
    /// A press widening the chat's coordinator setting, waiting
    /// for this frontend's host startup exactly as a VM decision does.
    pub(crate) coordinator_decision_awaiting_host: Option<ChatHostWireCommand>,
    pub(crate) tail: TranscriptTail,
    pub(crate) activity_tail: ActivityTail,
    pub(crate) liveness: SharedLiveness,
    pub(super) probe_requested: bool,
    /// Last logged host-unreachable reason so dormant chats do not spam every probe interval;
    /// cleared once the host answers again.
    pub(super) reported_snapshot_unreachable: Option<String>,
    /// Last logged `(pid, endpoint)` for guardian recovery so periodic health checks do not re-log
    /// unchanged attachments; cleared on failed/stale checks.
    pub(super) reported_guardian_recovery: Option<(u32, String)>,
    /// Last logged refusal and timestamp, throttling identical retry errors to once per
    /// [`CHAT_FAILURE_REPEAT_INTERVAL`] (transcript-tail checks skip unopened chats).
    pub(super) reported_failure: Option<(String, Instant)>,
    /// Logical submission whose response was lost. Retrying renews its
    /// deadline but preserves this UUID, so the owner replays its receipt
    /// instead of appending or delivering the text twice.
    pub(crate) pending_submission: Option<PendingSharedSubmission>,
    pub(super) pending_submission_in_flight: bool,
    pub(super) restored_refusal: Option<String>,
    /// Host-queued messages not yet delivered to the agent; read only while a host is attached.
    pub(crate) host_queued: Vec<QueuedMessage>,
    /// FIFO `(accept_revision, message)` pairs kept until a snapshot >= that revision covers the
    /// queue, preventing accepted messages and prepared openings from blinking out between polls
    /// (up to 5s).
    pub(super) accepted_submissions: Vec<(u64, QueuedMessage)>,
    /// Origins of withdrawn queued messages, filtered from display until a newer snapshot confirms
    /// removal so late submits do not re-show them.
    pub(super) withdrawn_origins: Vec<String>,
    pub(super) withdrawn_messages: BTreeMap<String, QueuedMessage>,
    /// Host revision from which the status snapshot reflects a newly submitted message, preventing
    /// stale pre-message `Ready` snapshots from looking idle while the message is already in the
    /// log.
    pub(crate) submission_described_from: Option<u64>,
    /// Process-local retry backoff for an ambiguous durable submission; the submission itself stays
    /// in the frontend checkpoint across frontend restarts.
    pub(super) pending_submission_retry: SharedSubmissionRetry,
    /// Host startup refusal that suppresses automatic restarts; cleared only by user open/send or a
    /// newer Mutator window.
    pub(crate) startup_refusal: Option<crate::ChatStartupRefusalReason>,
    /// When this window last asked for this chat's host, on the clock a
    /// host's refusal is stamped with. A refusal older than the ask belongs
    /// to an earlier attempt and does not explain this one.
    pub(super) host_start_requested_unix_ms: u64,
    /// Remaining sibling chats owed by an accepted prepared opening; held until the frontend
    /// checkpoint durably retires the request UUID to prevent duplicate sibling creation on crash.
    pub(super) accepted_opening_copies: Option<AcceptedOpeningCopies>,
    /// Ambiguous host ops keyed by kind, retaining fingerprint and UUID until definitive host reply
    /// so UI retries never apply instructions, handovers, or stops twice.
    pub(crate) pending_host_operations:
        BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    /// A person's decisions this chat refused only because it was busy for a
    /// moment, offered to it again until they land or cannot wait any longer.
    pub(crate) busy_decisions: Vec<BusyDecisionRetry>,
    pub(crate) pending_host_snapshot: bool,
    pub(crate) host_revision: u64,
    /// A valid snapshot answered this exact attachment. A full re-read clears
    /// its revision, but only a new attachment clears this evidence.
    pub(crate) host_snapshot_answered: bool,
    /// Remaining host snapshots needed before status reflects the latest log input (capped at 2
    /// replies, failures included). Counted in snapshots rather than transcript boundary because
    /// frontend/host trimming divergence otherwise pins chats out of attention permanently.
    pub(crate) agent_input_snapshots_awaited: u8,
    /// Last full snapshot showed no live work; gates retirement requests for archived chats only so
    /// active work isn't interrupted, while the host enforces the real check behind
    /// [`ChatHostWireCommand::Retire`]'s revision fence.
    pub(crate) host_retirement_safe: bool,
    /// Whether a retirement request for this chat is on its way to its host,
    /// so one intent is never handed to the bounded worker twice.
    pub(crate) host_retirement_in_flight: bool,
    /// When this window may next ask an archived chat's host to retire.
    pub(crate) next_host_retirement: Instant,
    pub(super) candidate_action: Option<CandidateAction>,
    /// Accepted work this Keep Going chat submitted that waits for the
    /// person's Merge submitted work press, as its host published it.
    pub(super) kept_submission: Option<seeddesk_mutator_backend::keep_going::KeptSubmissionWire>,
    pub(super) kept_submission_press_in_flight: bool,
    /// Shift-override action for the candidate control beside an empty ordinary offer; `None` on
    /// older hosts, leaving the control disabled.
    pub(super) unreviewed_candidate_action: Option<CandidateAction>,
    /// Plain-language detail carried beside the candidate control: either why
    /// Try cannot act, or the accepted revision's large-app advisory when an
    /// action is present. It never authorizes the candidate command.
    pub(super) blocked_try_reason: Option<String>,
    /// The host's Try lands on an accepted revision whose gate deferred its
    /// runtime, so the control reads Build preview: its press builds that
    /// runtime first, and Try this version follows once it finished.
    pub(super) preview_build_required: bool,
    /// The attached host reports its preview as the loaded generation. Read
    /// only while a host is attached, because it is that host's observation of
    /// the broker rather than anything durable about the chat.
    pub(crate) preview_active: bool,
    /// The commit that preview was built from, as the same host reports it
    /// while the preview stands. Absent beside a loaded preview only for a
    /// host too old to name it.
    pub(crate) preview_revision_oid: Option<String>,
    /// Timestamp when the agent's answer ended while background tasks kept running; valid only
    /// while a host is attached.
    pub(super) background_tasks_quiet_since_unix_ms: Option<u64>,
    /// True once background-task quiet time exceeds its grace period, switching the status line
    /// from a promise of an answer to a plain report and showing the stop control.
    pub(crate) background_tasks_overdue: bool,
    /// What the attached host's provider predicts the person will write
    /// next. Read only while a host is attached, like the fields above;
    /// [`ChatEntry::offered_prompt_suggestion`] decides when it is offered.
    pub(crate) prompt_suggestion: Option<String>,
    /// Bounded one-line summary of the last turn error reported by the attached host while ready
    /// or failed after it; cleared on new turn input or completion.
    pub(crate) last_turn_error: Option<String>,
    pub(crate) provider_parked: bool,
    /// The chats this chat's agent waits for, and how each stands, as the
    /// attached host last reported them. This window reports the merge
    /// manager's records for exactly these chats on its next look.
    pub(crate) landing_wait: Option<crate::landing_wait::LandingWaitWire>,
    /// Last `(host, manager_records)` sent for `landing_wait`; diffs trigger immediate re-delivery
    /// (`Mutator::follow_waits`) so parked unread chats update right away.
    pub(crate) landing_records_sent: Option<(
        GuardianHostedChatDescriptor,
        Vec<crate::landing_wait::ManagerLandingRecord>,
    )>,
    pub(crate) restart_wait: Option<crate::restart_wait::RestartWaitWire>,
    pub(crate) release_check_wait: Option<crate::release_check_wait::ReleaseCheckWaitWire>,
    /// The commit the attached host last reported its worktree standing on.
    /// It is what the manager's proposal records are matched against, so this
    /// frontend can tell the host that a revision has already left the chat.
    pub(super) workspace_head_oid: String,
    pub(super) root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges,
    /// The commit each of the chat's asset repository worktrees stood on as
    /// the attached host last reported them: the rest of the revision a
    /// proposal names.
    pub(super) workspace_app_heads: Vec<(String, String)>,
    /// Last revision auto-merge requested; each commit is asked once (refusals are not retried
    /// until a new commit or re-enabling auto-merge).
    pub(super) auto_merge_requested: Option<AutoMergeRequest>,
    /// True when auto-merge is enabled locally but held by a non-auto-merging coordinator ancestor
    /// ([`crate::coordination::auto_merge_chain_in_effect`]); frontend-computed via
    /// `Mutator::follow_auto_merge_holds`, re-checked by host before merge.
    pub(super) auto_merge_held: bool,
    /// Whether the attached host's last look at its worktree found anything
    /// that commit does not have: a staged change, an unstaged edit, or an
    /// untracked file.
    pub(super) workspace_dirty: bool,
    /// Whether the attached host's own gate has accepted the exact revision
    /// above, as that host last reported. A chat carrying a conflict the
    /// merge manager delegated to it hands its resolution back only then.
    pub(super) build_ready: bool,
    pub(crate) workspace_status: Option<String>,
    /// The authoritative gate this chat's broker is running, projected from
    /// its monotonic elapsed time and shown ahead of ordinary agent status.
    pub(crate) authoritative_gate_progress: Option<AuthoritativeGateProgress>,
    /// How far this chat's base branch stands ahead of its branch. This can be
    /// answered from repository-wide refs without touching the host-owned
    /// worktree, so every frontend can show it safely.
    pub(crate) base_advance: BaseAdvance,
    /// Trusted host projection only. Raw bytes never enter a snapshot; the
    /// frontend receives them solely in response to an explicit local Review.
    pub(crate) pending_diagnostic: Option<DiagnosticConsentWire>,
    /// The chat this chat's agent asked to prepare, as its host projected the
    /// request. Nothing is created from it until this window sends the
    /// person's answer back.
    pub(crate) pending_prepared_chat: Option<PreparedChatConsentWire>,
    pub(crate) pending_soak: Option<SoakConsentWire>,
    /// Flake Gate status for this revision: test marks survive host exit as durable facts, while
    /// any active run requires a live host ([`ChatEntry::live_flake_gate_run`]).
    pub(crate) flake_gate: Option<FlakeGateWire>,
    /// Provider account currently or last used; persists across host exits so the next provider
    /// resumes on the same account unless exhausted or removed.
    pub(crate) provider_account: Option<ChatHostAccountWire>,
    /// The running Pi session's current model and the chat models Pi offers, as its host last
    /// reported them. Absent for other providers, dormant chats and older hosts.
    pub(crate) pi_models: Option<crate::ChatHostPiModelsWire>,
    /// The Pi model chosen for a chat Pi has not answered in yet, as this window last read or
    /// wrote its record; `None` is Pi's own default. A chat whose creation failed keeps it here,
    /// so trying again creates the same chat.
    pub(crate) pi_model_choice: Option<crate::ChatHostPiModelWire>,
    /// Trusted Quarantine evidence projected by the host (never from agent output); drives the PR
    /// fact sheet/warnings and outlives the host because its bundle is immutable.
    pub(crate) quarantine: Option<crate::host::wire::QuarantineSnapshotWire>,
    pub(crate) questions: Vec<crate::questions::QuestionCard>,
    /// The questions this chat holds for chats below it, what it wrote to
    /// chats it prepared, and which messages from its parent it was handed,
    /// as its host last answered (`crate::question_routing`).
    pub(crate) held_questions: Vec<crate::question_routing::HeldQuestionWire>,
    pub(crate) child_messages: Vec<crate::question_routing::ChildMessage>,
    pub(crate) received_parent_messages: Vec<String>,
    /// Whether that host takes part in questions between chats, as the
    /// marker it left in the store says, for the host process it was read
    /// for: an older host cannot read what a window hands it about them.
    pub(crate) routes_questions:
        Option<(seeddesk_core::desktop_observation::ObservedProcess, bool)>,
    /// Request ID already answered by the user; hides the modal/attention immediately while the
    /// host command runs without mutating durable state, and clears on refusal to restore the card.
    pub(crate) answered_prepared_chat_request: Option<String>,
    pub(crate) vm: Option<VmStatusWire>,
    pub(crate) window_control: Option<seeddesk_core::window_access::WindowSessionStatus>,
}

pub(super) struct SharedChatJournals {
    pub(super) transcript: TranscriptTail,
    pub(super) activity: ActivityTail,
}

fn placeholder_shared_chat(
    store: &ChatStore,
    storage: &Path,
    identity: &str,
    chat_id: u64,
    liveness: SharedLiveness,
) -> SharedChat {
    let branch = format!("mutator/{identity}/chat-{chat_id}");
    let worktree = storage.join(format!("chat-{chat_id}-{identity}"));
    let mut shared = SharedChat::listed(
        identity.to_owned(),
        branch,
        worktree,
        String::new(),
        String::new(),
        now_unix_ms(),
        SharedChatJournals {
            transcript: TranscriptTail::unopened(),
            activity: ActivityTail::new(store.activity_path(identity)),
        },
    );
    shared.workspace_present = false;
    shared.liveness = liveness;
    shared
}

/// Optimistic row shown while the filesystem worker writes the new chat; `storage` is only the
/// default path and is replaced in-place once capacity selection chooses the real location.
pub(super) fn new_chat_placeholder_entry(
    store: &ChatStore,
    storage: &Path,
    identity: &str,
    chat_id: u64,
    agent: ChatAgent,
) -> ChatEntry {
    ChatEntry {
        chat: Chat::new(agent),
        shared: Box::new(placeholder_shared_chat(
            store,
            storage,
            identity,
            chat_id,
            SharedLiveness::NewChatPending,
        )),
        prepared_deferred: false,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepared_chat_placeholder_entry(
    store: &ChatStore,
    storage: &Path,
    source_chat: &str,
    request_id: &str,
    identity: String,
    chat_id: u64,
    agent: ChatAgent,
    group: Option<String>,
    opening_preview: &str,
) -> ChatEntry {
    let shared = placeholder_shared_chat(
        store,
        storage,
        &identity,
        chat_id,
        SharedLiveness::PreparedChatPending {
            source_chat: source_chat.to_owned(),
            request_id: request_id.to_owned(),
        },
    );
    let mut chat = Chat::new(agent);
    chat.spawned_by = Some(source_chat.to_owned());
    chat.group = group;
    chat.prepared.push(opening_preview.to_owned());
    ChatEntry {
        chat,
        shared: Box::new(shared),
        prepared_deferred: false,
    }
}

impl SharedChat {
    /// Lift a recorded startup refusal because the person asked for the
    /// chat again, and let what was waiting for it try at once rather than
    /// at the end of a backoff that was counting attempts nobody made.
    pub(super) fn retry_refused_startup(&mut self) {
        if self.startup_refusal.take().is_none() {
            return;
        }
        let now = seeddesk_core::clock::behaviour();
        self.pending_submission_retry.retry_now(now);
        for operation in self.pending_host_operations.values_mut() {
            if operation.next_retry.is_some() {
                operation.next_retry = Some(now);
            }
        }
    }

    pub(crate) fn submission_stop_fence(&self) -> Option<String> {
        self.pending_host_operations
            .get(&FrontendHostOperationKind::Stop)
            .map(|operation| operation.request_id.clone())
            .or_else(|| self.observed_explicit_stop.clone())
    }

    pub(crate) fn unanswered_prepared_chat(&self) -> Option<&PreparedChatConsentWire> {
        let pending = self.pending_prepared_chat.as_ref()?;
        (self.answered_prepared_chat_request.as_deref() != Some(pending.request_id.as_str()))
            .then_some(pending)
    }

    /// Project one exact click immediately while its trusted proof and host
    /// command continue off the window thread.
    pub(crate) fn begin_prepared_chat_answer(&mut self, request_id: &str) -> bool {
        if !self
            .pending_prepared_chat
            .as_ref()
            .is_some_and(|pending| pending.request_id == request_id)
        {
            return false;
        }
        self.answered_prepared_chat_request = Some(request_id.to_owned());
        true
    }

    /// Retire the local projection for one exact answer. On success the host
    /// response also removes the matching durable-card projection; on any
    /// other outcome this makes that still-pending card actionable again.
    pub(crate) fn finish_prepared_chat_answer(&mut self, request_id: &str) -> bool {
        if self.answered_prepared_chat_request.as_deref() != Some(request_id) {
            return false;
        }
        self.answered_prepared_chat_request = None;
        true
    }

    /// Adopts a workspace chat's worktree location and base commit; worktrees open monotonically,
    /// so a `None` record never closes an already-open one.
    pub(crate) fn adopt_worktree_record(
        &mut self,
        record: Option<&crate::ChatWorktreeRecord>,
    ) -> bool {
        if !self.worktrees_on_demand {
            return false;
        }
        let Some(record) = record.filter(|record| record.opened) else {
            return false;
        };
        if self.worktree_open
            && self.base_oid == record.base_oid
            && self.base_branch == record.base_branch
        {
            return false;
        }
        self.worktree_open = true;
        self.base_oid = record.base_oid.clone();
        self.base_branch = record.base_branch.clone();
        true
    }

    pub(crate) fn adopt_app_worktree_records(
        &mut self,
        records: &[crate::ChatWorktreeRecord],
    ) -> bool {
        if !self.worktrees_on_demand {
            return false;
        }
        let mut changed = false;
        for record in records
            .iter()
            .filter(|record| record.opened && record.repository != crate::SEEDDESK_REPOSITORY_NAME)
        {
            let view = AppWorktreeView {
                repository: record.repository.clone(),
                path: self.directory.join(&record.repository),
                base_branch: record.base_branch.clone(),
                base_oid: record.base_oid.clone(),
            };
            match self
                .app_worktrees
                .iter_mut()
                .find(|known| known.repository == view.repository)
            {
                Some(known) if *known == view => {}
                Some(known) => {
                    *known = view;
                    changed = true;
                }
                None => {
                    self.app_worktrees.push(view);
                    changed = true;
                }
            }
        }
        changed
    }

    /// Mark this chat as a workspace chat whose identity line records its
    /// workspace rather than its worktree.
    pub(crate) fn take_up_workspace_layout(&mut self) {
        self.worktrees_on_demand = true;
        self.worktree = self.directory.join(crate::SEEDDESK_REPOSITORY_NAME);
        self.worktree_open = false;
    }

    pub(super) fn listed(
        identity: String,
        branch: String,
        worktree: PathBuf,
        base_branch: String,
        base_oid: String,
        created_unix_ms: u64,
        journals: SharedChatJournals,
    ) -> Self {
        Self {
            identity,
            branch,
            directory: worktree.clone(),
            worktree,
            worktrees_on_demand: false,
            worktree_open: true,
            app_worktrees: Vec::new(),
            workspace_present: true,
            archive_cleanup_epoch: 0,
            settled_workspace_cleanup: None,
            storage: ChatStorageUsage::pending(),
            base_branch,
            base_oid,
            created_unix_ms,
            owner_socket: PathBuf::new(),
            owner_active: false,
            owner_recorded: false,
            observed_explicit_stop: None,
            host: None,
            process_roles: Vec::new(),
            host_start_pending: false,
            stop_after_start: false,
            window_control_pick_pending: None,
            latest_window_control_token: None,
            window_label_sent: None,
            window_tint_offered: None,
            vm_decision_awaiting_host: None,
            coordinator_decision_awaiting_host: None,
            tail: journals.transcript,
            activity_tail: journals.activity,
            liveness: SharedLiveness::Unknown,
            probe_requested: false,
            reported_snapshot_unreachable: None,
            reported_guardian_recovery: None,
            reported_failure: None,
            pending_submission: None,
            pending_submission_in_flight: false,
            restored_refusal: None,
            host_queued: Vec::new(),
            accepted_submissions: Vec::new(),
            withdrawn_origins: Vec::new(),
            withdrawn_messages: BTreeMap::new(),
            submission_described_from: None,
            pending_submission_retry: SharedSubmissionRetry::default(),
            startup_refusal: None,
            host_start_requested_unix_ms: 0,
            accepted_opening_copies: None,
            pending_host_operations: BTreeMap::new(),
            busy_decisions: Vec::new(),
            pending_host_snapshot: false,
            host_revision: 0,
            host_snapshot_answered: false,
            agent_input_snapshots_awaited: 0,
            host_retirement_safe: false,
            host_retirement_in_flight: false,
            next_host_retirement: seeddesk_core::clock::behaviour(),
            candidate_action: None,
            kept_submission: None,
            kept_submission_press_in_flight: false,
            unreviewed_candidate_action: None,
            blocked_try_reason: None,
            preview_build_required: false,
            preview_active: false,
            preview_revision_oid: None,
            background_tasks_quiet_since_unix_ms: None,
            background_tasks_overdue: false,
            prompt_suggestion: None,
            last_turn_error: None,
            provider_parked: false,
            landing_wait: None,
            landing_records_sent: None,
            restart_wait: None,
            release_check_wait: None,
            vm: None,
            window_control: None,
            workspace_head_oid: String::new(),
            root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::default(),
            workspace_app_heads: Vec::new(),
            auto_merge_requested: None,
            auto_merge_held: false,
            workspace_dirty: false,
            build_ready: false,
            workspace_status: None,
            authoritative_gate_progress: None,
            // Counted on the first workspace refresh after the chat is
            // opened; a chat standing in the sidebar has no header to answer
            // for and costs no Git process.
            base_advance: BaseAdvance::Unknown,
            pending_diagnostic: None,
            pending_prepared_chat: None,
            pending_soak: None,
            flake_gate: None,
            provider_account: None,
            pi_models: None,
            pi_model_choice: None,
            quarantine: None,
            questions: Vec::new(),
            held_questions: Vec::new(),
            child_messages: Vec::new(),
            received_parent_messages: Vec::new(),
            routes_questions: None,
            answered_prepared_chat_request: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AcceptedOpeningCopies {
    pub(crate) request_id: String,
    pub(super) prepared: Vec<String>,
    /// The model which took the existing chat. New checkpoints always carry
    /// it; `None` keeps checkpoints written before prepared retargeting
    /// compatible and falls back to the chat's projected agent at fan-out.
    pub(super) origin: Option<ChatAgent>,
    /// Every chat the accepted opening starts, the one it was accepted in
    /// included. What is owed is that fleet less this chat, which the origin's
    /// own model is needed to name and which is therefore taken at fan-out.
    pub(crate) fleet: PreparedFleet,
    pub(super) fence: OpeningCopiesFence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpeningCopiesFence {
    Pending,
    InFlight,
    Fenced,
}

pub(crate) fn opening_copies_checkpointed(
    checkpoint: &DurableFrontendDraftFile,
    chat_identity: &str,
    request_id: &str,
) -> bool {
    checkpoint
        .chats
        .get(chat_identity)
        .and_then(|draft| draft.pending_submit.as_ref())
        .is_none_or(|pending| pending.request_id != request_id)
}

pub(crate) fn request_opening_copies_fence(
    accepted: &mut Option<AcceptedOpeningCopies>,
    checkpoint: &DurableFrontendDraftFile,
    chat_identity: &str,
) -> Option<String> {
    let copies = accepted.as_ref()?;
    if copies.fence != OpeningCopiesFence::Pending
        || !opening_copies_checkpointed(checkpoint, chat_identity, &copies.request_id)
    {
        return None;
    }
    let request_id = copies.request_id.clone();
    let copies = accepted.as_mut()?;
    copies.fence = OpeningCopiesFence::InFlight;
    Some(request_id)
}

pub(crate) fn finish_opening_copies_fence(
    accepted: &mut Option<AcceptedOpeningCopies>,
    request_id: &str,
    success: bool,
) -> bool {
    let Some(copies) = accepted
        .as_mut()
        .filter(|copies| copies.request_id == request_id)
    else {
        return false;
    };
    if copies.fence != OpeningCopiesFence::InFlight {
        return false;
    }
    copies.fence = if success {
        OpeningCopiesFence::Fenced
    } else {
        OpeningCopiesFence::Pending
    };
    true
}

pub(crate) fn take_fenced_opening_copies(
    accepted: &mut Option<AcceptedOpeningCopies>,
    checkpoint: &DurableFrontendDraftFile,
    chat_identity: &str,
) -> Option<AcceptedOpeningCopies> {
    let ready = accepted.as_ref().is_some_and(|copies| {
        copies.fence == OpeningCopiesFence::Fenced
            && opening_copies_checkpointed(checkpoint, chat_identity, &copies.request_id)
    });
    if ready {
        accepted.take()
    } else {
        None
    }
}

#[derive(Debug, Default)]
pub(crate) struct SharedSubmissionRetry {
    pub(super) failures: u32,
    pub(super) next_attempt: Option<Instant>,
    first_failure: Option<Instant>,
    warning_visible: bool,
    pub(super) capacity_waiting: bool,
}

pub(crate) fn shared_submission_retry_delay(failures: u32) -> Duration {
    let exponent = failures.saturating_sub(1).min(10);
    SHARED_SUBMISSION_RETRY_INITIAL
        .saturating_mul(1_u32 << exponent)
        .min(SHARED_SUBMISSION_RETRY_MAX)
}

/// Formats retry delays for human reading; sub-second delays (<1000ms) become "a moment" because
/// fast initial retries finish before a number can be read.
pub(crate) fn retry_delay_phrase(delay: Duration) -> String {
    let millis = delay.as_millis();
    if millis < 1_000 {
        return "a moment".to_owned();
    }
    match millis.div_ceil(1_000) {
        1 => "1 second".to_owned(),
        seconds => format!("{seconds} seconds"),
    }
}

impl SharedSubmissionRetry {
    pub(crate) fn ready(&self, now: Instant) -> bool {
        self.next_attempt.is_none_or(|next| now >= next)
    }

    pub(crate) fn failed(&mut self, now: Instant) -> Duration {
        self.capacity_waiting = false;
        self.first_failure.get_or_insert(now);
        self.failures = self.failures.saturating_add(1);
        let delay = shared_submission_retry_delay(self.failures);
        self.next_attempt = Some(now + delay);
        delay
    }

    /// Poll an expected asynchronous provider exit without turning it into a
    /// transport warning or exponential backoff in the conversation.
    pub(super) fn wait_for_provider_exit(&mut self, now: Instant) {
        self.capacity_waiting = false;
        self.failures = 0;
        self.next_attempt = Some(now + CHAT_HOST_ADMISSION_RETRY);
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(super) fn retry_now(&mut self, now: Instant) {
        self.capacity_waiting = false;
        self.first_failure.get_or_insert(now);
        self.failures = 0;
        self.next_attempt = None;
    }

    /// Transport uncertainty is live status, never a permanent transcript
    /// failure. Its age survives retries and host replacement until settled.
    fn warning_due(&self, now: Instant) -> bool {
        self.first_failure
            .is_some_and(|since| now.saturating_duration_since(since) >= Duration::from_secs(30))
    }

    pub(super) fn warning_deadline(&self) -> Option<Instant> {
        (!self.warning_visible)
            .then_some(self.first_failure)
            .flatten()
            .map(|since| since + Duration::from_secs(30))
    }

    pub(super) fn refresh_status(&mut self, now: Instant) -> bool {
        let warning = self.warning_due(now);
        let changed = warning != self.warning_visible;
        self.warning_visible = warning;
        changed
    }

    pub(super) fn status_line(&self, now: Instant) -> (String, Color) {
        use crate::localization::text;
        if self.capacity_waiting {
            return (
                text("Waiting for chat capacity · your message is saved").to_owned(),
                themed(|palette| palette.transcript.status_warning),
            );
        }
        if self.warning_due(now) {
            (
                text("Delivery is taking longer than expected · your message is saved; retrying")
                    .to_owned(),
                themed(|palette| palette.transcript.status_warning),
            )
        } else {
            (
                text("Sending your message…").to_owned(),
                themed(|palette| palette.transcript.status_working),
            )
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SharedSubmissionAction {
    Wait,
    ProbeOwner,
    ResumeLocally,
    DispatchPrivate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubmissionHostStartAction {
    Wait,
    Start { prior_incarnation_inactive: bool },
}

/// Decides if first submission must start a host: a retained private host descriptor after
/// connection refusal only identifies the dormant predecessor after a power cycle and must not
/// suppress replacement startup.
pub(crate) fn submission_host_start_action(
    has_private_host: bool,
    owner_active: bool,
    liveness: &SharedLiveness,
    start_pending: bool,
) -> SubmissionHostStartAction {
    if start_pending {
        return SubmissionHostStartAction::Wait;
    }
    let prior_incarnation_inactive = !owner_active || matches!(liveness, SharedLiveness::Dormant);
    if has_private_host && !prior_incarnation_inactive {
        SubmissionHostStartAction::Wait
    } else {
        SubmissionHostStartAction::Start {
            prior_incarnation_inactive,
        }
    }
}

/// Where an operation on the chat as a whole — a merge into its worktree, or
/// its conversion to a mixed chat — is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChatOperationRoute {
    /// The recorded host has not been proved gone, so it is asked directly.
    DispatchPrivate,
    /// No host answers for the chat: this window takes it up first and asks
    /// the host it starts.
    ResumeLocally,
}

/// Routes whole-chat operations like message/handover paths: dormant or durably inactive owners
/// must resume locally because a retained descriptor from a prior power cycle or restart only names
/// a dead predecessor.
pub(crate) fn chat_operation_route(
    has_private_host: bool,
    owner_active: bool,
    liveness: &SharedLiveness,
) -> ChatOperationRoute {
    if has_private_host && owner_active && !matches!(liveness, SharedLiveness::Dormant) {
        ChatOperationRoute::DispatchPrivate
    } else {
        ChatOperationRoute::ResumeLocally
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SharedHandoverAction {
    Wait,
    ProbeOwner,
    ResumeLocally,
    DispatchPrivate,
}

pub(crate) fn shared_handover_action(
    has_private_host: bool,
    owner_active: bool,
    liveness: &SharedLiveness,
    idle: bool,
) -> SharedHandoverAction {
    if liveness.is_settling() {
        return SharedHandoverAction::Wait;
    }
    if !owner_active || matches!(liveness, SharedLiveness::Dormant) {
        return if idle {
            SharedHandoverAction::ResumeLocally
        } else {
            SharedHandoverAction::Wait
        };
    }
    if has_private_host {
        return if idle {
            SharedHandoverAction::DispatchPrivate
        } else {
            SharedHandoverAction::Wait
        };
    }
    match liveness {
        SharedLiveness::Live { .. } => SharedHandoverAction::ProbeOwner,
        SharedLiveness::Unknown => SharedHandoverAction::ProbeOwner,
        SharedLiveness::PreparedChatPending { .. }
        | SharedLiveness::NewChatPending
        | SharedLiveness::NewChatFailed { .. }
        | SharedLiveness::PublicationPending { .. } => SharedHandoverAction::Wait,
        SharedLiveness::Dormant => SharedHandoverAction::ResumeLocally,
    }
}

/// User-facing reasons a mixed chat's handover buttons are blocked; notably distinguishes active
/// `Working` (finishes on its own) from `SilentTurn` (stalled/disconnected, requires Stop).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HandoverBlocker {
    /// Something this window already sent for the chat is still settling.
    EarlierAction,
    /// Another Mutator window is answering this chat.
    ForeignOwner,
    /// The chat is still being prepared or is finishing its publication.
    Settling,
    Working,
    /// A model is inside a turn that has stopped making progress.
    SilentTurn,
    /// A model's turn ended but left work of its own running.
    LeftoverWork,
}

#[cfg(test)]
impl HandoverBlocker {
    /// The sentence a refused press puts in the notice band. `voice` names
    /// the model the chat last spoke with, which is the one every one of
    /// these is about.
    pub(crate) fn sentence(
        self,
        voice: &str,
        background_tasks: usize,
        live_subordinate_agents: usize,
    ) -> String {
        match self {
            Self::EarlierAction => {
                "This chat is still finishing the last thing you asked of it. Try again in a \
                 moment."
                    .to_owned()
            }
            Self::ForeignOwner => {
                "Another Mutator window is answering this chat, so the turn can only be handed \
                 over there."
                    .to_owned()
            }
            Self::Settling => {
                "This chat is still being set up. It takes a handover once it is ready.".to_owned()
            }
            Self::Working => format!(
                "{voice} is working. One model answers a mixed chat at a time, so stop it to hand \
                 the turn to another model."
            ),
            Self::SilentTurn => format!(
                "{voice} is still inside its turn but has stopped making progress. It will not \
                 give the chat up by itself — stop it to hand the turn to another model."
            ),
            Self::LeftoverWork => {
                let running = if live_subordinate_agents > 0 {
                    plural_count(live_subordinate_agents, "collaboration agent")
                } else {
                    plural_count(background_tasks, "background task")
                };
                format!(
                    "{voice} has answered but left {running} running, and they share this chat's \
                     worktree. Wait for it, or stop the chat to hand the turn to another model."
                )
            }
        }
    }
}

#[cfg(test)]
fn plural_count(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

pub(crate) fn handover_blocker_for(
    action: SharedHandoverAction,
    settling: bool,
    status: &ChatStatus,
    background_tasks: usize,
    live_subordinate_agents: usize,
) -> Option<HandoverBlocker> {
    match action {
        SharedHandoverAction::ResumeLocally | SharedHandoverAction::DispatchPrivate => None,
        SharedHandoverAction::ProbeOwner => Some(HandoverBlocker::ForeignOwner),
        // Check `background_tasks`/`live_subordinate_agents` before status because a chat with
        // leftover work reports `Ready` and would otherwise look idle.
        SharedHandoverAction::Wait if settling => Some(HandoverBlocker::Settling),
        SharedHandoverAction::Wait if background_tasks > 0 || live_subordinate_agents > 0 => {
            Some(HandoverBlocker::LeftoverWork)
        }
        SharedHandoverAction::Wait
            if matches!(
                status,
                ChatStatus::Stalled | ChatStatus::TransportProblem(_)
            ) =>
        {
            Some(HandoverBlocker::SilentTurn)
        }
        SharedHandoverAction::Wait => Some(HandoverBlocker::Working),
    }
}

pub(crate) fn project_accepted_handover(
    core: &mut ConversationCore,
    liveness: &mut SharedLiveness,
    model: AgentModel,
) {
    core.voice = Some(model);
    core.status = ChatStatus::Connecting;
    *liveness = SharedLiveness::Live {
        status: "connecting".to_owned(),
        accepts_handover: false,
        submission_fenced: false,
    };
}

pub(crate) fn project_accepted_stop(core: &mut ConversationCore) {
    core.clear_provider_work();
    core.status = if core.agent.is_mixed() {
        ChatStatus::Ready
    } else {
        ChatStatus::Failed("you stopped this chat's agent".to_owned())
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReturnedSubmission {
    /// It is in the message field again, under anything written since.
    ToTheField,
    /// It belongs to a prepared opening, which is whole and ready to send.
    ToItsOpening,
}

impl ReturnedSubmission {
    pub(crate) fn describe(self) -> &'static str {
        match self {
            Self::ToTheField => "its text is back in the message field",
            Self::ToItsOpening => "the opening it belongs to is ready to send again",
        }
    }

    pub(crate) fn restored_an_opening(self) -> bool {
        matches!(self, Self::ToItsOpening)
    }
}

/// Restores an unaccepted submission's text (including embedded image paths) above anything typed
/// since, and leaves the caller to persist any restored prepared opening and explain the return.
pub(crate) fn take_back_pending_submission(
    entry: &mut ChatEntry,
    pending: &PendingSharedSubmission,
) -> ReturnedSubmission {
    let shared = &mut entry.shared;
    shared.pending_submission_retry.reset();
    shared.pending_submission = None;
    shared.pending_submission_in_flight = false;
    let Some(opening) = pending.opening.clone() else {
        let chat = &mut entry.chat;
        let written_since = chat.input.text();
        let restored = if written_since.is_empty() {
            pending.text.clone()
        } else {
            format!("{}\n\n{written_since}", pending.text)
        };
        chat.dispatch_draft_claim = None;
        chat.input = Editor::with_text(restored);
        chat.input_history.reset();
        chat.input_scroll = 0;
        return ReturnedSubmission::ToTheField;
    };
    entry.chat.prepared = returned_opening(&opening.prepared, opening.mixed, opening.sent);
    ReturnedSubmission::ToItsOpening
}

pub(crate) fn project_accepted_frontend_stop(entry: &mut ChatEntry, request_id: &str) {
    let shared = &mut entry.shared;
    let _ = settle_frontend_handover_owner_observation(
        &mut shared.pending_host_operations,
        true,
        u64::MAX,
        seeddesk_core::clock::behaviour(),
    );
    project_accepted_stop(&mut entry.chat.core);
    // Host durably records this explicit Stop and inactive owner before replying; adopt the
    // boundary at once so a subsequent handover is not canceled by a lagging sidecar read.
    shared.host_queued.clear();
    shared.accepted_submissions.clear();
    shared.observed_explicit_stop = Some(request_id.to_owned());
    shared.owner_active = false;
    shared.owner_recorded = true;
    shared.host = None;
    shared.host_snapshot_answered = false;
    shared.pending_host_snapshot = false;
    reread_whole_host_account(shared);
    shared.authoritative_gate_progress = None;
    // The host durably withdraws either trusted request before accepting
    // this explicit Stop, so neither card should linger in the frontend.
    shared.pending_diagnostic = None;
    shared.pending_prepared_chat = None;
    shared.pending_soak = None;
    shared.vm = None;
    shared.window_control = None;
    shared.window_tint_offered = None;
    shared.liveness = SharedLiveness::Dormant;
    shared.probe_requested = true;
    entry.chat.bump_sidecar_revision();
}

/// Next transport step for a pending submission: `owner_active` tracks durable intent, not process
/// liveness, so unknown owners are probed first and dormant ones resumed locally.
pub(crate) fn shared_submission_action(
    has_private_host: bool,
    owner_active: bool,
    liveness: &SharedLiveness,
    in_flight: bool,
    checkpoint_matches: bool,
    retry_due: bool,
) -> SharedSubmissionAction {
    if in_flight || !checkpoint_matches || !retry_due || liveness.is_settling() {
        return SharedSubmissionAction::Wait;
    }
    if !owner_active || matches!(liveness, SharedLiveness::Dormant) {
        return SharedSubmissionAction::ResumeLocally;
    }
    match liveness {
        SharedLiveness::Unknown => SharedSubmissionAction::ProbeOwner,
        SharedLiveness::Live {
            submission_fenced: true,
            ..
        } => SharedSubmissionAction::ProbeOwner,
        SharedLiveness::Live { .. } if has_private_host => SharedSubmissionAction::DispatchPrivate,
        SharedLiveness::Live { .. } => SharedSubmissionAction::ProbeOwner,
        SharedLiveness::Dormant => SharedSubmissionAction::ResumeLocally,
        SharedLiveness::PreparedChatPending { .. }
        | SharedLiveness::NewChatPending
        | SharedLiveness::NewChatFailed { .. }
        | SharedLiveness::PublicationPending { .. } => SharedSubmissionAction::Wait,
    }
}

pub(crate) fn owner_observation_retires_private_host(
    host: Option<&GuardianHostedChatDescriptor>,
    owner_socket: &Path,
    owner_active: bool,
) -> bool {
    host.is_some_and(|host| {
        !owner_active || owner_socket.file_name() != Some(OsStr::new(&host.ipc_socket_name))
    })
}

/// Retirement marks the owner inactive before replying, so lost/late IPC replies settle via an
/// inactive observation for that exact descriptor (an active replacement makes the old request
/// stale).
pub(crate) fn owner_observation_completes_archived_host_retirement(
    archived: bool,
    retirement_in_flight: bool,
    host: Option<&GuardianHostedChatDescriptor>,
    owner_socket: &Path,
    owner_active: bool,
) -> bool {
    archived
        && retirement_in_flight
        && !owner_active
        && owner_observation_retires_private_host(host, owner_socket, owner_active)
}

pub(crate) fn owner_observation_is_adoptable(
    sidecars_unchanged: bool,
    publication_pending: bool,
    owner_recorded: bool,
    queried_owner_socket: Option<&Path>,
    current_owner_socket: &Path,
) -> bool {
    // Empty/unreadable owner records cannot settle commands or retire hosts, but an absent *prior*
    // owner (`None` when `current_owner_socket` is empty) must match so the first host can be
    // adopted.
    let current_owner_socket =
        (!current_owner_socket.as_os_str().is_empty()).then_some(current_owner_socket);
    sidecars_unchanged
        && !publication_pending
        && owner_recorded
        && queried_owner_socket == current_owner_socket
}

/// Forces a full host snapshot (`host_revision = 0`) and clears `submission_described_from`,
/// because revision numbers reset per host incarnation and stale values would permanently read as
/// in-flight.
pub(crate) fn reread_whole_host_account(shared: &mut SharedChat) {
    shared.host_revision = 0;
    shared.submission_described_from = None;
}

/// Requests a full snapshot while preserving `submission_described_from` from the command reply so
/// the old `Ready` status and new instruction do not briefly appear idle before the snapshot
/// arrives.
pub(super) fn reread_host_account_with_turn_on_its_way(
    shared: &mut SharedChat,
    described_from: Option<u64>,
) {
    reread_whole_host_account(shared);
    shared.submission_described_from = described_from;
}

/// Retires a completed host incarnation's descriptor and clears its pending `Stop` (preventing
/// permanent handover fencing from a lost Stop reply); other pending ops keep their own recovery
/// ledgers.
pub(crate) fn retire_frontend_private_host(shared: &mut SharedChat) -> bool {
    shared.host_snapshot_answered = false;
    if shared.host.take().is_none() {
        return false;
    }
    shared
        .pending_host_operations
        .remove(&FrontendHostOperationKind::Stop);
    shared.pending_host_snapshot = false;
    // Retirement is revision-fenced to the retired descriptor with no UUID ledger, so clearing
    // `host_retirement_in_flight` lets a replacement receive fresh retirement requests.
    shared.host_retirement_in_flight = false;
    shared.host_queued.clear();
    shared.accepted_submissions.clear();
    reread_whole_host_account(shared);
    shared.host_retirement_safe = false;
    shared.build_ready = false;
    shared.authoritative_gate_progress = None;
    // Trusted cards survive host retirement (settled by durable sidecar observations), whereas
    // `vm`/window grants belong to the exiting host incarnation and are burned on exit.
    shared.vm = None;
    shared.window_control = None;
    shared.window_tint_offered = None;
    true
}

/// Adopts an accepted archive retirement (owner already marked inactive before reply) without
/// advancing the explicit-stop fence; worktree removal still waits on kernel locks held by the
/// exiting host.
pub(crate) fn project_accepted_host_retirement(shared: &mut SharedChat) {
    retire_frontend_private_host(shared);
    shared.owner_active = false;
    shared.owner_recorded = true;
    shared.host_retirement_in_flight = false;
    shared.liveness = SharedLiveness::Dormant;
    shared.probe_requested = true;
}

/// Guards against a race where owner observation retires the host first: late retirement replies
/// for a replaced descriptor must be ignored so they do not detach the new host.
pub(crate) fn project_host_retirement_response(
    shared: &mut SharedChat,
    addressed_host: &GuardianHostedChatDescriptor,
    accepted: bool,
) -> bool {
    if shared.host.as_ref() != Some(addressed_host) {
        // Any request now in flight belongs to the replacement descriptor.
        // A late predecessor reply must not spend that replacement's fence.
        return false;
    }
    let was_in_flight = std::mem::take(&mut shared.host_retirement_in_flight);
    if !accepted || !was_in_flight {
        return false;
    }
    project_accepted_host_retirement(shared);
    true
}

pub(crate) fn refresh_shared_owner_entry_before_handover(
    store: &ChatStore,
    entry: &mut ChatEntry,
) -> Result<bool> {
    let shared = &entry.shared;
    let identity = shared.identity.clone();
    let Some(record) = store.read_owner_record(&identity)? else {
        return Ok(false);
    };
    let owner_socket = store.directory.join(&record.host.ipc_socket_name);
    let explicit_stop = record
        .last_stop
        .as_ref()
        .and_then(DurableHostStop::explicit_request_id)
        .map(str::to_owned);
    let (chat, shared) = (&mut entry.chat, &mut entry.shared);
    let explicit_stop_changed =
        explicit_stop.is_some() && shared.observed_explicit_stop != explicit_stop;
    if explicit_stop_changed {
        project_accepted_stop(&mut chat.core);
    }
    let retire_private_host =
        owner_observation_retires_private_host(shared.host.as_ref(), &owner_socket, record.active);
    if retire_private_host {
        retire_frontend_private_host(shared);
    }
    shared.owner_socket = owner_socket;
    shared.owner_active = record.active;
    shared.owner_recorded = true;
    shared.host = record.active.then_some(record.host);
    shared.observed_explicit_stop = explicit_stop;
    shared.liveness = if record.active {
        SharedLiveness::Unknown
    } else {
        SharedLiveness::Dormant
    };
    shared.probe_requested = true;
    // An observation that started before this synchronous causal read must
    // not later regress the explicit-Stop baseline and cancel the handover
    // the caller is about to reserve.
    chat.bump_sidecar_revision();
    Ok(true)
}

/// Tracks durable prepared-opening progress across restarts so mixed openings resume piece by
/// piece; `fleet` is split from counts to stay backward-compatible with older checkpoints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AcceptedSharedSubmission {
    Ordinary,
    OpeningNext(PendingSharedSubmission),
    OpeningComplete {
        prepared: Vec<String>,
        origin: Option<ChatAgent>,
        fleet: PreparedFleet,
    },
}

pub(crate) fn accepted_opening_copies(
    request_id: String,
    accepted: &AcceptedSharedSubmission,
) -> Option<AcceptedOpeningCopies> {
    match accepted {
        AcceptedSharedSubmission::OpeningComplete {
            prepared,
            origin,
            fleet,
        } if !fleet.sanitized().is_default() => Some(AcceptedOpeningCopies {
            request_id,
            prepared: prepared.clone(),
            origin: *origin,
            fleet: fleet.sanitized(),
            fence: OpeningCopiesFence::Pending,
        }),
        AcceptedSharedSubmission::Ordinary
        | AcceptedSharedSubmission::OpeningNext(_)
        | AcceptedSharedSubmission::OpeningComplete { .. } => None,
    }
}

pub(crate) fn advance_accepted_shared_submission(
    pending: &PendingSharedSubmission,
    next_request_id: String,
) -> AcceptedSharedSubmission {
    let Some(opening) = &pending.opening else {
        return AcceptedSharedSubmission::Ordinary;
    };
    let outgoing = opening_messages(&opening.prepared, opening.mixed);
    let sent = opening.sent.saturating_add(1).min(outgoing.len());
    if let Some(text) = outgoing.get(sent) {
        return AcceptedSharedSubmission::OpeningNext(PendingSharedSubmission {
            personal_takeover: pending.personal_takeover.clone(),
            after_explicit_stop: pending.after_explicit_stop.clone(),
            request_id: next_request_id,
            text: text.clone(),
            opening: Some(PendingSharedOpening {
                child_start: opening.child_start.clone(),
                prepared: opening.prepared.clone(),
                mixed: opening.mixed,
                sent,
                origin: opening.origin,
                starts: opening.starts,
                also: opening.also.clone(),
            }),
        });
    }
    AcceptedSharedSubmission::OpeningComplete {
        prepared: opening.prepared.clone(),
        origin: opening.origin,
        fleet: opening.fleet(),
    }
}

pub(crate) fn begin_pending_shared_opening(
    prepared: Vec<String>,
    mixed: bool,
    fleet: &PreparedFleet,
    origin: ChatAgent,
) -> Option<(String, PendingSharedOpening)> {
    let first = opening_messages(&prepared, mixed).into_iter().next()?;
    let fleet = fleet.sanitized();
    Some((
        first,
        PendingSharedOpening {
            child_start: None,
            prepared,
            mixed,
            sent: 0,
            origin: Some(origin),
            starts: fleet.own,
            also: fleet.also,
        },
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum FrontendHostOperationKind {
    Instruction,
    Handover,
    Merge,
    BrowseAsAgent,
    ToMixed,
    ToSolo,
    Candidate,
    Duplicate,
    Dispatch,
    DiagnosticAttach,
    DiagnosticDecision,
    Stop,
}

impl FrontendHostOperationKind {
    pub(super) fn description(self) -> &'static str {
        match self {
            Self::Instruction => "instruction",
            Self::Handover => "handover",
            Self::Merge => "merge",
            Self::BrowseAsAgent => "Browse as agent request",
            Self::ToMixed => "conversion to a mixed chat",
            Self::ToSolo => "conversion to a solo chat",
            Self::Candidate => "candidate action",
            Self::Duplicate => "duplication",
            Self::Dispatch => "dispatch decision",
            Self::DiagnosticAttach => "diagnostic attachment",
            Self::DiagnosticDecision => "diagnostic decision",
            Self::Stop => "stop",
        }
    }

    /// What the diagnostic stream calls this operation. One bare word, so a
    /// `key=value` line stays parsable where [`Self::description`]'s sentence
    /// fragment would not.
    pub(super) fn diagnostic_name(self) -> &'static str {
        match self {
            Self::Instruction => "instruction",
            Self::Handover => "handover",
            Self::Merge => "merge",
            Self::BrowseAsAgent => "browse_as_agent",
            Self::ToMixed => "to_mixed",
            Self::ToSolo => "to_solo",
            Self::Candidate => "candidate",
            Self::Duplicate => "duplicate",
            Self::Dispatch => "dispatch",
            Self::DiagnosticAttach => "diagnostic_attach",
            Self::DiagnosticDecision => "diagnostic_decision",
            Self::Stop => "stop",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingFrontendHostOperation {
    pub(super) request_id: String,
    pub(super) fingerprint: [u8; 32],
    pub(super) in_flight: bool,
    pub(super) delivery_may_have_happened: bool,
    /// Retains the handover payload while a killed predecessor exits so the frontend can retry the
    /// same UUID without rebuilding from newer UI state.
    pub(super) handover: Option<(String, AgentModel, usize)>,
    /// The Mutator's own instruction, kept so a chat that was only too busy
    /// to take it is offered the same text again under the same UUID. Nobody
    /// is there to write it a second time.
    pub(super) instruction: Option<String>,
    pub(super) retry_failures: u32,
    pub(super) next_retry: Option<Instant>,
    /// A failed connection alone cannot grant ownership because the owner may have committed a
    /// later Stop; wait for one matching durable owner read to distinguish that from a dead host.
    pub(super) owner_observation_not_before: Option<u64>,
    /// Retains the frontend-allocated chat number for Duplicate so a picker retry cannot rebuild it
    /// from an advanced `next_chat_id` and strand the original operation.
    pub(super) duplicate: Option<(ChatAgent, u64)>,
    /// The complete held merge command, so both a reader-selected moving
    /// source and a manager-delegated immutable conflict retry with exactly
    /// the same semantics after a working agent releases the worktree.
    pub(super) merge: Option<ChatHostWireCommand>,
    /// The model a held conversion to a solo chat names, so its retry asks
    /// for the model the reader chose rather than for any other.
    pub(super) solo: Option<AgentModel>,
    /// When this operation was first admitted, so a refusal it causes can say
    /// how long it has stood unconfirmed instead of leaving the holder both
    /// nameless and ageless.
    pub(super) reserved_at: Instant,
    /// Tracks whether the hold notice was already shown for this request; holds repeat on every
    /// poll, so omitting this would overwrite the notice band many times per second. See
    /// [`take_frontend_held_announcement`].
    pub(super) held_announced: bool,
}

pub(crate) fn frontend_host_operation_kind(
    command: &ChatHostWireCommand,
) -> Option<FrontendHostOperationKind> {
    match command {
        ChatHostWireCommand::Instruction { .. } => Some(FrontendHostOperationKind::Instruction),
        ChatHostWireCommand::Handover { .. } => Some(FrontendHostOperationKind::Handover),
        ChatHostWireCommand::Merge { .. }
        | ChatHostWireCommand::ResolveProposalConflict { .. }
        | ChatHostWireCommand::CarryMergeRepair { .. } => Some(FrontendHostOperationKind::Merge),
        ChatHostWireCommand::FlakeSignOff { .. } => None,
        ChatHostWireCommand::ToMixed => Some(FrontendHostOperationKind::ToMixed),
        ChatHostWireCommand::ToSolo { .. } => Some(FrontendHostOperationKind::ToSolo),
        ChatHostWireCommand::Candidate { .. } => Some(FrontendHostOperationKind::Candidate),
        ChatHostWireCommand::Duplicate { .. } => Some(FrontendHostOperationKind::Duplicate),
        ChatHostWireCommand::Dispatch { .. } => Some(FrontendHostOperationKind::Dispatch),
        ChatHostWireCommand::DiagnosticDecision { .. } => {
            Some(FrontendHostOperationKind::DiagnosticDecision)
        }
        // Like a prepared-chat answer, one soak decision consumes an exact
        // frozen request and must never wait behind other work. A repeat
        // cannot widen or start a second operation.
        ChatHostWireCommand::SoakDecision { .. } => None,
        ChatHostWireCommand::QuestionReply { .. } => None,
        // Host consumes the exact `PreparedChatDecision` request once, so repeats are no-ops; it
        // bypasses the operation ledger because the asking agent is blocked until it lands.
        ChatHostWireCommand::PreparedChatDecision { .. } => None,
        // Immediate user decisions (`VmControl`, `WindowControl`, `WindowBadgeAnswered`) bypass the
        // operation ledger so they never queue behind long work like a running merge.
        ChatHostWireCommand::VmControl { .. }
        | ChatHostWireCommand::WindowControl { .. }
        | ChatHostWireCommand::WindowBadgeAnswered { .. } => None,
        // So is a person's press widening a chat's coordinator setting, for
        // the same reason.
        ChatHostWireCommand::CoordinatorDecision { .. } => None,
        // Choosing a Pi model names the exact model, so a repeat changes
        // nothing.
        ChatHostWireCommand::SetPiModel { .. } => None,
        // A press on Merge submitted work names exactly the proposal it
        // approves, so a repeat changes nothing, and it must not wait behind
        // other work.
        ChatHostWireCommand::KeepGoingMerge { .. } => None,
        // A picture of a guest screen is a read on its own worker, and the
        // next one is asked for a moment later whatever this one did. Nothing
        // about it belongs in a ledger of operations to be retried.
        ChatHostWireCommand::VmScreen => None,
        ChatHostWireCommand::BrowseAsAgent => Some(FrontendHostOperationKind::BrowseAsAgent),
        ChatHostWireCommand::DiagnosticAttachSafe
        | ChatHostWireCommand::DiagnosticAttachRecentJournal => {
            Some(FrontendHostOperationKind::DiagnosticAttach)
        }
        ChatHostWireCommand::Stop | ChatHostWireCommand::CoordinatorStop { .. } => {
            Some(FrontendHostOperationKind::Stop)
        }
        // Idempotent on the host, so `StopBackgroundTasks` needs no ledger slot and must never wait
        // behind other work—it exists specifically to unstick a chat wedged by those tasks.
        ChatHostWireCommand::StopBackgroundTasks => None,
        // Taking a queued message back is the same class of unledgered
        // command as sending one: each press is its own request, and a
        // second Delete must not wait for the first to be confirmed.
        ChatHostWireCommand::WithdrawQueued { .. } => None,
        // A report is not an operation. It must never wait behind one, and a
        // second refusal must not be refused admission because a first is
        // still in flight, so it takes no slot in the retry ledger.
        ChatHostWireCommand::Failure { .. }
        | ChatHostWireCommand::SystemNote { .. }
        | ChatHostWireCommand::DiagnosticReview { .. }
        | ChatHostWireCommand::Snapshot { .. }
        | ChatHostWireCommand::Submit { .. }
        | ChatHostWireCommand::Retire { .. } => None,
    }
}

pub(crate) fn pending_frontend_operation_blocks_handover(
    pending: &BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
) -> bool {
    pending.contains_key(&FrontendHostOperationKind::Handover)
        || pending.contains_key(&FrontendHostOperationKind::Stop)
        // A conversion whose outcome is unknown may or may not have made this
        // chat a mixed one yet. Handing a turn over in that window would ask
        // the host to do the second thing while the first is still in doubt.
        || pending.contains_key(&FrontendHostOperationKind::ToMixed)
        // Likewise one that may already have made it a solo chat, which no
        // model can be handed a turn in.
        || pending.contains_key(&FrontendHostOperationKind::ToSolo)
}

pub(crate) fn settle_frontend_stop_owner_observation(
    pending: &mut BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    explicit_stop: Option<&str>,
) -> bool {
    let Some(explicit_stop) = explicit_stop else {
        return false;
    };
    let matches = pending
        .get(&FrontendHostOperationKind::Stop)
        .is_some_and(|operation| operation.request_id == explicit_stop);
    if matches {
        pending.remove(&FrontendHostOperationKind::Stop);
    }
    matches
}

pub(crate) fn reserve_frontend_host_operation(
    pending: &mut BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    command: &ChatHostWireCommand,
) -> Result<String> {
    reserve_frontend_host_operation_with_id(pending, command, None)
}

pub(crate) fn reserve_frontend_host_operation_with_id(
    pending: &mut BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    command: &ChatHostWireCommand,
    requested_id: Option<&str>,
) -> Result<String> {
    let kind = frontend_host_operation_kind(command)
        .context("this chat-host operation does not use the frontend retry ledger")?;
    let fingerprint = chat_host_wire_fingerprint(command);
    if let Some(operation) = pending.get(&kind) {
        ensure!(
            operation.fingerprint == fingerprint,
            "another {} has not been confirmed yet; that one has to settle first{}",
            kind.description(),
            unconfirmed_operation_detail(operation)
        );
        if let Some(requested_id) = requested_id {
            ensure!(
                operation.request_id == requested_id,
                "another {} has not been confirmed yet; its exact request identity differs",
                kind.description()
            );
        }
        ensure!(
            !operation.in_flight,
            "the {} is already on its way",
            kind.description()
        );
        let request_id = operation.request_id.clone();
        if let Some(operation) = pending.get_mut(&kind) {
            operation.in_flight = true;
            operation.next_retry = None;
        }
        return Ok(request_id);
    }
    let request_id = match requested_id {
        Some(requested_id) => {
            let parsed = uuid::Uuid::try_parse(requested_id)
                .context("the requested chat-host operation identity is not a UUID")?;
            ensure!(
                parsed.hyphenated().to_string() == requested_id,
                "the requested chat-host operation identity is not a lowercase hyphenated UUID"
            );
            requested_id.to_owned()
        }
        None => uuid::Uuid::new_v4().hyphenated().to_string(),
    };
    pending.insert(
        kind,
        PendingFrontendHostOperation {
            request_id: request_id.clone(),
            fingerprint,
            in_flight: true,
            delivery_may_have_happened: false,
            handover: match command {
                ChatHostWireCommand::Handover { text, model, fed } => {
                    Some((text.clone(), *model, *fed))
                }
                _ => None,
            },
            instruction: match command {
                ChatHostWireCommand::Instruction { text } => Some(text.clone()),
                _ => None,
            },
            retry_failures: 0,
            next_retry: None,
            owner_observation_not_before: None,
            duplicate: match command {
                ChatHostWireCommand::Duplicate { agent, chat_id } => Some((*agent, *chat_id)),
                _ => None,
            },
            merge: match command {
                ChatHostWireCommand::Merge { .. }
                | ChatHostWireCommand::ResolveProposalConflict { .. }
                | ChatHostWireCommand::CarryMergeRepair { .. } => Some(command.clone()),
                _ => None,
            },
            solo: match command {
                ChatHostWireCommand::ToSolo { model } => Some(*model),
                _ => None,
            },
            reserved_at: seeddesk_core::clock::behaviour(),
            held_announced: false,
        },
    );
    Ok(request_id)
}

/// Formats what an unconfirmed operation holds and roughly how long it has stood, so refusals name
/// a visible holder instead of "another"; only merge retains its full command.
fn unconfirmed_operation_detail(operation: &PendingFrontendHostOperation) -> String {
    let subject = match &operation.merge {
        Some(ChatHostWireCommand::Merge { source }) => match source {
            MergeSource::Canonical => "a merge of the canonical checkout".to_owned(),
            MergeSource::Integration => "a merge of the Merge Manager's integration".to_owned(),
        },
        Some(ChatHostWireCommand::ResolveProposalConflict { conflict }) => {
            format!(
                "proposal {}'s returned merge conflict",
                conflict.proposal_id
            )
        }
        Some(ChatHostWireCommand::CarryMergeRepair { .. }) => {
            "the Merge Manager's next instruction for its repair".to_owned()
        }
        _ => return String::new(),
    };
    match coarse_wait_label(seeddesk_core::clock::behaviour_since(operation.reserved_at)) {
        Some(waited) => format!(" ({subject} has been waiting {waited} for this chat to take it)"),
        None => format!(" ({subject} is still waiting for this chat to take it)"),
    }
}

/// Deliberately coarse age label: the enclosing sentence is deduplicated by exact text, so each
/// distinct label emits a new record.
fn coarse_wait_label(elapsed: Duration) -> Option<String> {
    let minutes = elapsed.as_secs() / 60;
    Some(match minutes {
        0 => return None,
        1..=4 => "over a minute".to_owned(),
        5..=14 => "over 5 minutes".to_owned(),
        15..=29 => "over 15 minutes".to_owned(),
        30..=59 => "over 30 minutes".to_owned(),
        60..=119 => "over an hour".to_owned(),
        _ => format!("over {} hours", minutes / 60),
    })
}

pub(crate) fn frontend_duplicate_command(
    pending: &BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    selected_agent: ChatAgent,
    next_chat_id: u64,
) -> Result<(ChatHostWireCommand, bool)> {
    let Some(operation) = pending.get(&FrontendHostOperationKind::Duplicate) else {
        return Ok((
            ChatHostWireCommand::Duplicate {
                agent: selected_agent,
                chat_id: next_chat_id,
            },
            true,
        ));
    };
    let (agent, chat_id) = operation
        .duplicate
        .context("the pending duplicate operation lost its retained command")?;
    ensure!(
        agent == selected_agent,
        "a duplicate with a different agent has not been confirmed yet; pick that same agent to finish it"
    );
    Ok((ChatHostWireCommand::Duplicate { agent, chat_id }, false))
}

pub(crate) fn frontend_duplicate_was_reserved(
    pending: &BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    command: &ChatHostWireCommand,
) -> bool {
    let ChatHostWireCommand::Duplicate { agent, chat_id } = command else {
        return false;
    };
    pending
        .get(&FrontendHostOperationKind::Duplicate)
        .is_some_and(|operation| operation.duplicate == Some((*agent, *chat_id)))
}

pub(crate) fn settle_frontend_host_operation(
    pending: &mut BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    command: &ChatHostWireCommand,
    request_id: &str,
    response: &Result<ChatHostWireResponse>,
) -> bool {
    // `PreparedChatDecision` bypasses the retry ledger (the host's durable request is the
    // exact-once boundary), but must still reach the accepted/refused projection below so the card
    // settles without waiting for a snapshot.
    if matches!(command, ChatHostWireCommand::PreparedChatDecision { .. }) {
        return true;
    }
    let Some(kind) = frontend_host_operation_kind(command) else {
        return false;
    };
    let terminal = response.as_ref().is_ok_and(|response| {
        let semantically_complete = if response.ok {
            matches!(response.payload, Some(ChatHostWirePayload::Command { .. }))
        } else {
            response.error.is_some()
        };
        // Explicit `refused_before_execution` on `Candidate` must release its ledger slot because
        // candidate presses are not auto-retried and keeping the slot would block later presses;
        // uncertain outcomes still retain the slot.
        let candidate_not_executed = matches!(command, ChatHostWireCommand::Candidate { .. })
            && response.refused_before_execution();
        (!response.retryable || candidate_not_executed)
            && response.request_id.as_deref() == Some(request_id)
            && semantically_complete
    });
    let matches = pending.get(&kind).is_some_and(|operation| {
        operation.request_id == request_id
            && operation.fingerprint == chat_host_wire_fingerprint(command)
    });
    if terminal && matches {
        pending.remove(&kind);
    } else if matches {
        if let Some(operation) = pending.get_mut(&kind) {
            operation.in_flight = false;
        }
    }
    matches
}

pub(crate) fn schedule_frontend_handover_retry(
    pending: &mut BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    command: &ChatHostWireCommand,
    request_id: &str,
    response: &Result<ChatHostWireResponse>,
    now: Instant,
) -> Option<Duration> {
    if !matches!(command, ChatHostWireCommand::Handover { .. }) {
        return None;
    }
    let operation = pending.get_mut(&FrontendHostOperationKind::Handover)?;
    if operation.request_id != request_id
        || operation.fingerprint != chat_host_wire_fingerprint(command)
        || operation.in_flight
    {
        return None;
    }
    let provider_exit_pending = response.as_ref().is_ok_and(|response| {
        response.retryable && response.error.as_deref() == Some(HANDOVER_PROVIDER_EXIT_PENDING)
    });
    let delay = if provider_exit_pending {
        operation.retry_failures = 0;
        CHAT_HOST_ADMISSION_RETRY
    } else {
        operation.retry_failures = operation.retry_failures.saturating_add(1);
        shared_submission_retry_delay(operation.retry_failures)
    };
    operation.next_retry = Some(now + delay);
    Some(delay)
}

pub(crate) fn due_frontend_handover_retry(
    pending: &BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    now: Instant,
) -> Option<(String, ChatHostWireCommand)> {
    let operation = pending.get(&FrontendHostOperationKind::Handover)?;
    if operation.in_flight
        || operation.owner_observation_not_before.is_some()
        || operation.next_retry.is_none_or(|next| now < next)
    {
        return None;
    }
    let (text, model, fed) = operation.handover.clone()?;
    Some((
        operation.request_id.clone(),
        ChatHostWireCommand::Handover { text, model, fed },
    ))
}

/// Schedules retry for a Mutator-originated instruction refused while busy (e.g., startup or
/// post-turn checks), reusing the same UUID for at-most-once host delivery rather than reporting a
/// refusal that would strand the ledger.
pub(crate) fn schedule_frontend_instruction_retry(
    pending: &mut BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    command: &ChatHostWireCommand,
    request_id: &str,
    response: &Result<ChatHostWireResponse>,
    now: Instant,
) -> Option<Duration> {
    if !matches!(command, ChatHostWireCommand::Instruction { .. })
        || !response.as_ref().is_ok_and(|response| response.retryable)
    {
        return None;
    }
    let operation = pending.get_mut(&FrontendHostOperationKind::Instruction)?;
    if operation.request_id != request_id
        || operation.fingerprint != chat_host_wire_fingerprint(command)
        || operation.in_flight
        || operation.instruction.is_none()
    {
        return None;
    }
    operation.retry_failures = operation.retry_failures.saturating_add(1);
    let delay = shared_submission_retry_delay(operation.retry_failures);
    operation.next_retry = Some(now + delay);
    Some(delay)
}

pub(crate) fn due_frontend_instruction_retry(
    pending: &BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    now: Instant,
) -> Option<(String, ChatHostWireCommand)> {
    let operation = pending.get(&FrontendHostOperationKind::Instruction)?;
    if operation.in_flight || operation.next_retry.is_none_or(|next| now < next) {
        return None;
    }
    let text = operation.instruction.clone()?;
    Some((
        operation.request_id.clone(),
        ChatHostWireCommand::Instruction { text },
    ))
}

/// Whole-chat operations (`Merge`, `ToMixed`, `ToSolo`, `Handover`) that cannot land mid-turn;
/// returns their hold notice text so the frontend retries rather than failing the user's click.
pub(crate) fn frontend_held_operation(
    command: &ChatHostWireCommand,
) -> Option<(FrontendHostOperationKind, &'static str)> {
    match command {
        ChatHostWireCommand::Merge { .. }
        | ChatHostWireCommand::ResolveProposalConflict { .. }
        | ChatHostWireCommand::CarryMergeRepair { .. } => {
            Some((FrontendHostOperationKind::Merge, MERGE_AGENT_STILL_WORKING))
        }
        ChatHostWireCommand::ToMixed => Some((
            FrontendHostOperationKind::ToMixed,
            TO_MIXED_AGENT_STILL_WORKING,
        )),
        ChatHostWireCommand::ToSolo { .. } => Some((
            FrontendHostOperationKind::ToSolo,
            TO_SOLO_AGENT_STILL_WORKING,
        )),
        _ => None,
    }
}

/// Whether the host held `command` only for the moment the process another
/// model left running takes to exit. That is held and offered again like any
/// hold, but it is not a wait the reader is told about.
fn frontend_hold_is_silent(command: &ChatHostWireCommand, response: &ChatHostWireResponse) -> bool {
    matches!(command, ChatHostWireCommand::ToSolo { .. })
        && response.error.as_deref() == Some(TO_SOLO_PROVIDER_EXIT_PENDING)
}

pub(crate) const HELD_FRONTEND_OPERATION_KINDS: [FrontendHostOperationKind; 4] = [
    FrontendHostOperationKind::Merge,
    FrontendHostOperationKind::BrowseAsAgent,
    FrontendHostOperationKind::ToMixed,
    FrontendHostOperationKind::ToSolo,
];

/// Records a whole-chat operation as immediately due (`in_flight = false`) under its
/// UUID/fingerprint without sending anything, avoiding blocking the UI thread on dormant host
/// startup.
pub(crate) fn hold_frontend_host_operation_until_started(
    pending: &mut BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    command: &ChatHostWireCommand,
    now: Instant,
) -> Result<String> {
    let kind = frontend_host_operation_kind(command)
        .context("this chat-host operation does not use the frontend retry ledger")?;
    let request_id = reserve_frontend_host_operation(pending, command)?;
    let operation = pending
        .get_mut(&kind)
        .context("the reserved chat-host operation left the ledger")?;
    // Reserving marks an operation on its way, which this one is not: nothing
    // has been written to any host yet, and the ledger is what remembers that
    // it still has to be.
    operation.in_flight = false;
    operation.next_retry = Some(now);
    Ok(request_id)
}

/// Reschedules a held operation under its exact UUID/fingerprint (so already-applied ops reply
/// idempotently); retries promptly while busy, and retries transport/host failures with bounded
/// backoff only for manager-delegated conflicts.
pub(crate) fn schedule_frontend_held_retry(
    pending: &mut BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    command: &ChatHostWireCommand,
    request_id: &str,
    response: &Result<ChatHostWireResponse>,
    now: Instant,
) -> Option<Duration> {
    let held = frontend_operation_is_held(command, response);
    let delegated_conflict_retry = command.is_manager_delegation()
        && (response.is_err() || response.as_ref().is_ok_and(|response| response.retryable));
    if !held && !delegated_conflict_retry {
        return None;
    }
    let (kind, _) = frontend_held_operation(command)?;
    let operation = pending.get_mut(&kind)?;
    if operation.request_id != request_id
        || operation.fingerprint != chat_host_wire_fingerprint(command)
        || operation.in_flight
    {
        return None;
    }
    let delay = if held {
        // A working agent is an ordinary wait rather than a failure, so this
        // never backs off: the operation lands on the first poll after the
        // turn ends.
        operation.retry_failures = 0;
        CHAT_HOST_ADMISSION_RETRY
    } else {
        operation.retry_failures = operation.retry_failures.saturating_add(1);
        shared_submission_retry_delay(operation.retry_failures)
    };
    operation.next_retry = Some(now + delay);
    Some(delay)
}

/// Reschedules a held operation after connection refusal with bounded backoff so
/// [`chat_operation_route`] re-awakens the dormant chat under the same UUID/fingerprint instead of
/// hammering a dead endpoint.
pub(crate) fn schedule_frontend_owner_gone_retry(
    pending: &mut BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    command: &ChatHostWireCommand,
    request_id: &str,
    now: Instant,
) -> Option<Duration> {
    let kind = if matches!(command, ChatHostWireCommand::BrowseAsAgent) {
        FrontendHostOperationKind::BrowseAsAgent
    } else {
        frontend_held_operation(command)?.0
    };
    let operation = pending.get_mut(&kind)?;
    if operation.request_id != request_id
        || operation.fingerprint != chat_host_wire_fingerprint(command)
        || operation.in_flight
    {
        return None;
    }
    operation.retry_failures = operation.retry_failures.saturating_add(1);
    let delay = shared_submission_retry_delay(operation.retry_failures);
    operation.next_retry = Some(now + delay);
    Some(delay)
}

/// Hold-notice copy must not promise Stop will clear it (the host uses one sentinel for both active
/// turns and queued messages, which Stop preserves) and says "that chat" because the clicked row
/// may not be open; matches [`crate::host::wire::HELD_MESSAGE_NOTICE`].
pub(crate) const TO_MIXED_HELD_NOTICE: &str = "That chat cannot become a mixed chat this instant; \
     Mutator makes it one as soon as it can.";
pub(crate) const TO_SOLO_HELD_NOTICE: &str = "That chat cannot become a solo chat this instant; \
     Mutator makes it one as soon as it can.";
pub(crate) const MERGE_HELD_NOTICE: &str = "That chat cannot take a merge this instant; \
     Mutator merges into it as soon as it can.";

/// Emits the hold notice at most once per user click; manager-delegated conflicts stay silent so
/// background work does not overwrite the notice band unexpectedly.
pub(crate) fn take_frontend_held_announcement(
    pending: &mut BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    command: &ChatHostWireCommand,
    response: &Result<ChatHostWireResponse>,
) -> Option<&'static str> {
    if !frontend_operation_is_held(command, response)
        || command.is_manager_delegation()
        || response
            .as_ref()
            .is_ok_and(|response| frontend_hold_is_silent(command, response))
    {
        return None;
    }
    let (kind, _) = frontend_held_operation(command)?;
    let operation = pending.get_mut(&kind)?;
    if operation.held_announced {
        return None;
    }
    operation.held_announced = true;
    Some(match kind {
        FrontendHostOperationKind::ToMixed => TO_MIXED_HELD_NOTICE,
        FrontendHostOperationKind::ToSolo => TO_SOLO_HELD_NOTICE,
        _ => MERGE_HELD_NOTICE,
    })
}

/// Resets `held_announced` on a repeat click so the user still gets feedback instead of the click
/// appearing lost.
pub(crate) fn announce_frontend_hold_again(
    pending: &mut BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    kind: FrontendHostOperationKind,
) {
    if let Some(operation) = pending.get_mut(&kind) {
        operation.held_announced = false;
    }
}

pub(crate) fn frontend_operation_is_held(
    command: &ChatHostWireCommand,
    response: &Result<ChatHostWireResponse>,
) -> bool {
    let Some((_, hold)) = frontend_held_operation(command) else {
        return false;
    };
    response.as_ref().is_ok_and(|response| {
        response.retryable
            && (response.error.as_deref() == Some(hold)
                // File observation, history recovery and automatic updates
                // refuse before execution too. Keep the original click until
                // those fences lift, rather than reporting a terminal refusal.
                || response.refused_before_execution()
                || frontend_hold_is_silent(command, response))
    })
}

/// Routes VM/window refusals (machine state, not transcript) and repair hand-back failures (host
/// may be busy/fenced) to the notice band; artifact unavailability is excluded so the chat learns
/// how to build its bundle.
pub(crate) fn refused_operation_is_reported_in_the_band(command: &ChatHostWireCommand) -> bool {
    matches!(
        command,
        ChatHostWireCommand::VmControl { .. }
            | ChatHostWireCommand::WindowControl { .. }
            | ChatHostWireCommand::SetPiModel { .. }
            | ChatHostWireCommand::BrowseAsAgent
            | ChatHostWireCommand::Candidate {
                action: CandidateAction::UseAsMergeRepair,
                ..
            }
    )
}

pub(crate) fn due_frontend_held_retry(
    pending: &BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    kind: FrontendHostOperationKind,
    now: Instant,
) -> Option<(String, ChatHostWireCommand)> {
    let operation = pending.get(&kind)?;
    if operation.in_flight || operation.next_retry.is_none_or(|next| now < next) {
        return None;
    }
    let command = match kind {
        // A merge names which commit it carries in, and the exact one the
        // reader asked for has to survive the wait.
        FrontendHostOperationKind::Merge => operation.merge.clone()?,
        FrontendHostOperationKind::BrowseAsAgent => ChatHostWireCommand::BrowseAsAgent,
        FrontendHostOperationKind::ToMixed => ChatHostWireCommand::ToMixed,
        FrontendHostOperationKind::ToSolo => ChatHostWireCommand::ToSolo {
            model: operation.solo?,
        },
        _ => return None,
    };
    Some((operation.request_id.clone(), command))
}

pub(crate) fn await_frontend_handover_owner_observation(
    pending: &mut BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    command: &ChatHostWireCommand,
    request_id: &str,
    observation_not_before: u64,
) -> bool {
    let Some(operation) = pending.get_mut(&FrontendHostOperationKind::Handover) else {
        return false;
    };
    if operation.request_id != request_id
        || operation.fingerprint != chat_host_wire_fingerprint(command)
        || operation.in_flight
    {
        return false;
    }
    operation.owner_observation_not_before = Some(observation_not_before);
    operation.next_retry = None;
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HandoverOwnerObservation {
    Unchanged,
    Retry,
    CanceledByStop,
}

pub(crate) fn settle_frontend_handover_owner_observation(
    pending: &mut BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    explicit_stop_changed: bool,
    observation_serial: u64,
    now: Instant,
) -> HandoverOwnerObservation {
    if explicit_stop_changed {
        return if pending
            .remove(&FrontendHostOperationKind::Handover)
            .is_some()
        {
            HandoverOwnerObservation::CanceledByStop
        } else {
            HandoverOwnerObservation::Unchanged
        };
    }
    let Some(operation) = pending.get_mut(&FrontendHostOperationKind::Handover) else {
        return HandoverOwnerObservation::Unchanged;
    };
    let Some(not_before) = operation.owner_observation_not_before else {
        return HandoverOwnerObservation::Unchanged;
    };
    if observation_serial < not_before {
        return HandoverOwnerObservation::Unchanged;
    }
    operation.owner_observation_not_before = None;
    operation.retry_failures = 0;
    operation.next_retry = Some(now);
    HandoverOwnerObservation::Retry
}

/// Clears in-memory host state after a restart; keeping the dead process's Stop UUID would block
/// the first legitimate Stop on the new incarnation.
pub(crate) fn reset_restarted_host_frontend_state(
    pending: &mut BTreeMap<FrontendHostOperationKind, PendingFrontendHostOperation>,
    pending_snapshot: &mut bool,
    host_revision: &mut u64,
    submission_described_from: &mut Option<u64>,
) {
    pending.remove(&FrontendHostOperationKind::Stop);
    *pending_snapshot = false;
    *host_revision = 0;
    // A new incarnation numbers its revisions from its own beginning, so a
    // revision recorded against the dead one says nothing about it.
    *submission_described_from = None;
}

#[derive(Clone)]
pub(crate) struct FrontendHostOperationRequest {
    pub(crate) personal_takeover: Option<String>,
    pub(crate) window_control_token: Option<u64>,
    /// Submission ordering checked on the I/O worker against the current
    /// durable owner; a window's last observation may predate another Stop.
    pub(crate) submission_stop_fence: Option<String>,
    pub(crate) identity: String,
    pub(crate) host: GuardianHostedChatDescriptor,
    pub(crate) request_id: String,
    pub(crate) command: ChatHostWireCommand,
    /// Monotonic admission time used to separate queueing wait (behind earlier exchanges on the
    /// same chat) from host work in preview timings and slow-exchange logs.
    pub(crate) admitted_at: Instant,
}

pub(crate) struct FrontendHostOperationResult {
    pub(crate) window_control_token: Option<u64>,
    pub(super) identity: String,
    pub(super) host: GuardianHostedChatDescriptor,
    pub(super) connect_unreachable: bool,
    pub(crate) request_id: String,
    pub(crate) command: ChatHostWireCommand,
    pub(crate) response: Result<ChatHostWireResponse>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FrontendGuardianOperation {
    /// Start a host which may have to materialize its private workspace.
    Start {
        purpose: FrontendHostStartPurpose,
        prior_incarnation_inactive: bool,
    },
    /// Reattach a host retained across replacement of the Wayland frontend,
    /// or recover the exact host this guardian observed exiting.
    Recover { expected_owner_socket_name: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrontendHostStartPurpose {
    /// Start a freshly published fork without treating its history as a resume.
    NewChat,
    Submission,
    /// Take up a dormant chat whose retained build proof makes it useful.
    DormantBuild,
    WindowControl,
    VmControl,
    CoordinatorDecision,
    /// Take up a chat a SeedDesk restart interrupted, so its host can tell
    /// its agent what happened to the work it was doing.
    RestartNotice,
    /// Take up a chat so one whole-chat operation already held in its ledger
    /// — the merge, the conversion to a mixed chat or the handover the
    /// reader clicked for — can be offered to its host.
    WholeChatOperation(FrontendHostOperationKind),
    /// Take up a chat with a Merge Manager delegated conflict so its host can resolve it; driven by
    /// the conflict poll on its own schedule without a user click.
    DelegatedConflict,
    /// Take up a chat carrying a Merge Manager automatic repair so its host can receive the
    /// instruction; driven by the repair driver on its own schedule without a user click.
    DelegatedRepair,
    /// Take up a chat waiting out a provider limit that nothing runs, so its
    /// host can continue it once the limit allows. Nobody clicked for this
    /// either: the window looks for such chats on its own schedule.
    UsageLimitWait,
    /// Take up a chat for inter-chat question/message routing; the host starts the model itself
    /// when handing it something, and never for an unopened chat.
    QuestionRouting,
}

impl FrontendHostStartPurpose {
    /// True when startup needs only the host/worktree without starting a model (`Submission` awaits
    /// admission against a concurrent Stop; `DormantBuild` avoids reviving a stopped model;
    /// `RestartNotice` queues the restart message first; `UsageLimitWait` picks an available
    /// account; `Merge` needs no model).
    pub(crate) fn defers_the_provider(self) -> bool {
        match self {
            Self::NewChat => false,
            Self::WholeChatOperation(kind) => !matches!(
                kind,
                FrontendHostOperationKind::ToMixed
                    | FrontendHostOperationKind::ToSolo
                    | FrontendHostOperationKind::Handover
            ),
            Self::Submission
            | Self::DormantBuild
            | Self::WindowControl
            | Self::VmControl
            | Self::CoordinatorDecision
            | Self::RestartNotice
            | Self::DelegatedConflict
            | Self::DelegatedRepair
            | Self::UsageLimitWait
            | Self::QuestionRouting => true,
        }
    }
}

pub(crate) struct FrontendGuardianOperationRequest {
    pub(crate) identity: String,
    pub(crate) operation: FrontendGuardianOperation,
    /// Monotonic instant at which the frontend admitted this operation to its
    /// bounded worker. Startup timing includes time queued behind an earlier
    /// lifecycle operation rather than making that delay disappear.
    pub(crate) admitted_at: Instant,
}

pub(crate) struct FrontendGuardianOperationResult {
    pub(super) identity: String,
    pub(crate) operation: FrontendGuardianOperation,
    pub(crate) admitted_at: Instant,
    /// For recovery, false means the guardian returned the exact
    /// already-running host; true means the host itself had died and was
    /// rebuilt from durable state. Startup does not use this field.
    pub(crate) restarted: bool,
    /// True when recovery raced past a newer durable owner record (replaced or exited); treats the
    /// attempt as stale rather than failed so the current attempt can succeed (unused by `Start`).
    pub(crate) stale: bool,
    pub(crate) descriptor: Result<GuardianHostedChatDescriptor>,
}

#[derive(Clone, Debug)]
pub(crate) struct GuardianRecoveryBackoff {
    pub(crate) failures: u32,
    pub(crate) next_attempt: Instant,
    pub(crate) recovered_at: Option<Instant>,
}

pub(crate) fn guardian_chat_host_recovery_delay(failures: u32) -> Duration {
    let exponent = failures.saturating_sub(1).min(10);
    CHAT_HOST_RECOVERY_RETRY_INITIAL
        .saturating_mul(1_u32 << exponent)
        .min(CHAT_HOST_RECOVERY_RETRY_MAX)
}

pub(crate) fn record_guardian_recovery_failure(
    backoffs: &mut BTreeMap<String, GuardianRecoveryBackoff>,
    identity: &str,
    now: Instant,
) -> Duration {
    let state = backoffs
        .entry(identity.to_owned())
        .or_insert(GuardianRecoveryBackoff {
            failures: 0,
            next_attempt: now,
            recovered_at: None,
        });
    if state.recovered_at.is_some_and(|recovered_at| {
        now.saturating_duration_since(recovered_at) >= CHAT_HOST_RECOVERY_STABLE_WINDOW
    }) {
        state.failures = 0;
    }
    state.failures = state.failures.saturating_add(1);
    let delay = guardian_chat_host_recovery_delay(state.failures);
    state.next_attempt = now + delay;
    state.recovered_at = None;
    delay
}

pub(crate) fn record_guardian_recovery_success(
    backoffs: &mut BTreeMap<String, GuardianRecoveryBackoff>,
    identity: &str,
    restarted: bool,
    now: Instant,
) {
    let state = backoffs
        .entry(identity.to_owned())
        .or_insert(GuardianRecoveryBackoff {
            failures: 0,
            next_attempt: now,
            recovered_at: None,
        });
    if !restarted {
        let recovery_proved_stable = state.recovered_at.is_some_and(|recovered_at| {
            now.saturating_duration_since(recovered_at) >= CHAT_HOST_RECOVERY_STABLE_WINDOW
        });
        if state.recovered_at.is_none() || recovery_proved_stable {
            state.failures = 0;
            state.recovered_at = None;
        }
    } else {
        state.failures = state.failures.saturating_add(1).max(1);
        state.recovered_at = Some(now);
    }
    let delay = if restarted {
        guardian_chat_host_recovery_delay(state.failures).max(CHAT_HOST_HEALTH_CHECK_INTERVAL)
    } else {
        CHAT_HOST_HEALTH_CHECK_INTERVAL
    };
    state.next_attempt = now + delay;
}

pub(crate) fn schedule_guardian_recovery_retry(
    queue: &mut VecDeque<String>,
    attempted: &mut BTreeSet<String>,
    backoffs: &mut BTreeMap<String, GuardianRecoveryBackoff>,
    identity: &str,
    authorized: bool,
    now: Instant,
) -> Option<Duration> {
    attempted.remove(identity);
    if !authorized {
        backoffs.remove(identity);
        return None;
    }
    let delay = record_guardian_recovery_failure(backoffs, identity, now);
    if !queue.iter().any(|queued| queued == identity) {
        queue.push_back(identity.to_owned());
    }
    Some(delay)
}

pub(crate) fn guardian_recovery_candidates<'a>(
    entries: impl IntoIterator<Item = &'a ChatEntry>,
    guardian_epoch: &str,
    already_queued: &BTreeSet<String>,
    limit: usize,
) -> Vec<String> {
    entries
        .into_iter()
        .filter_map(|entry| {
            let shared = &entry.shared;
            // Archived chats durably intend host retirement, so stop offering recovery until
            // unarchived.
            let owned_here = !entry.chat.deleting
                && !entry.chat.archived
                && shared.owner_recorded
                && shared.owner_active
                && !shared.liveness.is_settling()
                && shared
                    .host
                    .as_ref()
                    .is_some_and(|host| host.guardian_epoch == guardian_epoch);
            (owned_here && !already_queued.contains(&shared.identity))
                .then(|| shared.identity.clone())
        })
        .take(limit)
        .collect()
}

/// Retires an archived chat's host behind `host_revision` on a bounded cadence; skips
/// `archive_unstored` (optimistic UI state before store commit could fail) and `deleting` (uses
/// explicit Stop).
pub(crate) fn archived_host_retirement_revision(entry: &ChatEntry, now: Instant) -> Option<u64> {
    let shared = &entry.shared;
    (entry.chat.archived
        && !entry.chat.archive_unstored
        && !entry.chat.deleting
        && shared.host.is_some()
        && shared.host_revision != 0
        && shared.host_retirement_safe
        && !shared.host_retirement_in_flight
        && now >= shared.next_host_retirement)
        .then_some(shared.host_revision)
}

/// An idle chat can release its host for saved input in another chat without
/// archiving its conversation. Keep visible offers and personal control intact;
/// the host repeats its work/wait checks behind the snapshot revision fence.
pub(crate) fn capacity_host_retirement_revision(entry: &ChatEntry, now: Instant) -> Option<u64> {
    let shared = &entry.shared;
    (!entry.chat.archived
        && entry.chat.coordinator.is_none()
        && !entry.chat.archive_unstored
        && !entry.chat.deleting
        && shared.host.is_some()
        && shared.host_revision != 0
        && shared.host_retirement_safe
        && !shared.host_retirement_in_flight
        && now >= shared.next_host_retirement
        && !shared.host_start_pending
        && shared.pending_submission.is_none()
        && shared.pending_host_operations.is_empty()
        && shared.busy_decisions.is_empty()
        && shared.candidate_action.is_none()
        && shared.unreviewed_candidate_action.is_none()
        && !shared.preview_active
        && shared.window_control.is_none())
    .then_some(shared.host_revision)
}

pub(crate) fn shared_recovery_authorized_by_guardian(
    shared: &SharedChat,
    guardian_epoch: &str,
    expected_owner_socket: Option<&str>,
) -> bool {
    if !shared.owner_recorded || !shared.owner_active {
        return false;
    }
    let Some(owner) = shared
        .owner_socket
        .file_name()
        .and_then(|name| name.to_str())
    else {
        return false;
    };
    if expected_owner_socket.is_some_and(|expected| owner != expected) {
        return false;
    }
    shared
        .host
        .as_ref()
        .is_some_and(|host| host.guardian_epoch == guardian_epoch)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SharedLiveness {
    /// Optimistic row for a pending `PreparedChat` decision; replaced in place once the durable
    /// transcript appears, or removed on refusal or direct-watch timeout.
    PreparedChatPending {
        source_chat: String,
        request_id: String,
    },
    /// Open local row with draft while the filesystem worker saves a New Chat or wishlist entry;
    /// failed New Chat saves keep the draft/projection under the reservation, while failed wishlist
    /// saves remove the row.
    NewChatPending,
    /// Creation failed or was interrupted. The original editor and reserved
    /// identity remain; only an explicit retry may resume creation.
    NewChatFailed {
        problem: String,
    },
    /// Transcript committed durably as `.ready` before its final UUID link is fenced; keep the row
    /// visible under that identity instead of failing and inviting duplicate creation.
    PublicationPending {
        launch_after_publication: bool,
        next_retry: Instant,
        problem: String,
    },
    Unknown,
    /// The owning host answered; `status` is its provider status line.
    Live {
        status: String,
        /// Authoritative owner-side readiness; a foreign frontend's `ConversationCore` may still
        /// show Connecting after handover, and `status == ready` does not reveal background tasks.
        accepts_handover: bool,
        /// The owner answered, but has not yet lowered the common fence in
        /// front of durable submissions. A pending UUID may probe snapshots
        /// while this stands; it must not become the probe itself.
        submission_fenced: bool,
    },
    /// The recorded endpoint cannot be reached. Its descriptor remains
    /// provenance, never proof that its process tree has exited. The history
    /// remains resumable only under ownership and process-exclusion locks.
    Dormant,
}

impl SharedLiveness {
    /// Whether the row is still only a local projection, or its durable
    /// transcript publication is not yet fenced. No owner may be attached and
    /// nothing may be dispatched until either operation settles.
    pub(crate) fn is_provisional(&self) -> bool {
        matches!(self, Self::NewChatPending | Self::NewChatFailed { .. })
    }

    pub(crate) fn is_settling(&self) -> bool {
        self.is_provisional()
            || matches!(
                self,
                Self::PreparedChatPending { .. } | Self::PublicationPending { .. }
            )
    }

    pub(crate) fn status_line(&self) -> (String, Color) {
        use crate::localization::text;
        match self {
            SharedLiveness::PreparedChatPending { .. } => (
                text("Preparing this requested chat").to_owned(),
                themed(|palette| palette.transcript.status_unsettled),
            ),
            SharedLiveness::NewChatPending => (
                text("Creating chat…").to_owned(),
                themed(|palette| palette.transcript.status_idle),
            ),
            SharedLiveness::NewChatFailed { problem } => (
                format!(
                    "{} · {problem} · {}",
                    text("Chat creation failed"),
                    text("Press Enter to retry")
                ),
                themed(|palette| palette.transcript.status_warning),
            ),
            SharedLiveness::PublicationPending { problem, .. } => (
                format!(
                    "{} ({problem})",
                    text("Chat safely retained · finishing publication")
                ),
                themed(|palette| palette.transcript.status_unsettled),
            ),
            SharedLiveness::Unknown => (
                text("Checking this chat’s connection").to_owned(),
                themed(|palette| palette.transcript.status_idle),
            ),
            SharedLiveness::Live { status, .. } => (
                format!("{} · {status}", text("Connected")),
                themed(|palette| palette.transcript.status_working),
            ),
            SharedLiveness::Dormant => (
                text("Chat disconnected · send a message to resume").to_owned(),
                themed(|palette| palette.transcript.status_idle),
            ),
        }
    }
}
