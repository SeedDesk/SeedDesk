use super::*;

/// The chat-link copy following the pointer out of the sidebar, and the
/// message field that will receive it if the button is released now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChatLinkDragView {
    pub(crate) title: String,
    pub(crate) pointer: (i32, i32),
    pub(crate) target: Option<Area>,
}

/// The chats a drag is carrying through the sidebar list, while one is. The
/// list closes up around them, and they are drawn as one stack under the
/// pointer holding them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CarriedChatsView {
    /// The carried block in `chats`: one chat, the whole fan-out one of them
    /// belongs to, or an unbroken selection.
    pub(crate) block: Range<usize>,
    /// The chat the press is holding, which stands on top of the stack.
    pub(crate) pressed: usize,
    pub(crate) top: i32,
    /// The closed-up row the list shows first while the drag lasts.
    pub(crate) first_row: usize,
    /// Whether the drag is reordering the pressed chat's named group from
    /// within, so the slot it opens stands inside that group's bracket.
    pub(crate) inside_group: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HoveredButton {
    pub(crate) area: Area,
    pub(crate) radius: i32,
    pub(crate) clip: Area,
}

/// A control drawn inside the conversation band: the box it draws itself in,
/// and the part of that box the band is showing, which is all a press can
/// land on and all the hover lift may light.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BandControl {
    pub(crate) drawn: Area,
    pub(crate) shown: Area,
}

impl BandControl {
    pub(crate) fn showing(drawn: Area, band_top: i32, band_bottom: i32) -> Option<Self> {
        let top = drawn.y.max(band_top);
        let bottom = drawn.y.saturating_add(drawn.height).min(band_bottom);
        let height = bottom.saturating_sub(top);
        (height > 0).then_some(Self {
            drawn,
            shown: Area {
                x: drawn.x,
                y: top,
                width: drawn.width,
                height,
            },
        })
    }
}

pub(crate) struct MutatorView<'a> {
    pub(crate) manager_operations_pending: [bool; 3],
    pub(crate) dependency_approvals_pending: Vec<bool>,
    pub(crate) dependency_decline_pending: bool,
    pub(crate) filesystem_pending: Option<&'a str>,
    /// Whether Maintainer Mode is on, so the sidebar shows Review PR…,
    /// Harness wishlist, Flake hunt and Release Gate.
    pub(crate) maintainer_mode: bool,
    pub(crate) flake_hunt: Option<&'a crate::FlakeHuntLayout>,
    pub(crate) flake_hunt_row_status: crate::FlakeHuntRowStatus,
    pub(crate) release_gate_open: bool,
    /// The Release Gate page, and the run on one of its strips the pointer
    /// rests on.
    pub(crate) release_gate: Option<(&'a crate::ReleaseGateLayout, Option<usize>)>,
    pub(crate) wishlist: Option<&'a crate::WishlistPanel>,
    pub(crate) test_jobs: Option<(&'a crate::TestJobsPanel, &'a crate::TestJobsLayout)>,
    pub(crate) test_jobs_attention: bool,
    pub(crate) wishlist_menu_item: Option<WishlistMenuItem>,
    pub(crate) chats: &'a [ChatEntry],
    /// Where each of `chats` stands by identity, which the window keeps;
    /// without it a lookup walks `chats`.
    pub(crate) chat_identities: Option<std::sync::Arc<std::collections::BTreeMap<String, usize>>>,
    pub(crate) sidebar_rows: Option<std::sync::Arc<Vec<crate::ListedChatRow>>>,
    pub(crate) tree_spends:
        Option<std::sync::Arc<std::collections::BTreeMap<usize, crate::TreeSpend>>>,
    pub(crate) active_chat: Option<usize>,
    /// The chats selected together, while several are: every one of their
    /// rows is lit, and the content column shows them side by side.
    pub(crate) selected_chats: &'a [usize],
    pub(crate) multi: Option<MultiChatView<'a>>,
    pub(crate) archive_open: bool,
    pub(crate) archive_workspaces_only: bool,
    /// How many archived chats the store holds while the window is still
    /// reading them, from its listing; `None` once every chat has arrived.
    pub(crate) archive_arriving: Option<usize>,
    /// The chat row the pointer rests on, which alone draws the hover
    /// control that archives or restores its chat.
    pub(crate) hovered_chat: Option<usize>,
    pub(crate) carried_chats: Option<CarriedChatsView>,
    /// A row carried over the conversation stands back in its sidebar place
    /// and is drawn as this compact copy under the pointer instead.
    pub(crate) chat_link_drag: Option<ChatLinkDragView>,
    pub(crate) manager_open: bool,
    pub(crate) manager_scroll: usize,
    /// The release the dependency approval card is scrolled to.
    pub(crate) dependency_first: usize,
    /// The merge-manager entry opened for reading in full, while one is. Its
    /// pane replaces the list until it is closed.
    pub(crate) manager_detail: Option<&'a ManagerEntryDetail>,
    pub(crate) hovered_manager_event: Option<usize>,
    /// The rows the manager's list keeps while the pointer is on it.
    pub(crate) held_manager_rows: Option<&'a HeldManagerRows>,
    pub(crate) merge_manager: &'a MergeManagerModel,
    /// This frame's wall clock, read once so every line drawn from it agrees.
    /// Only a running gate's estimated finish reads it: whether that instant
    /// is still ahead has to be answered again in each frame.
    pub(crate) now_unix_ms: u64,
    pub(crate) settings_open: bool,
    pub(crate) settings: &'a SettingsPanel,
    /// The subscription-usage panel, one row per backend, exactly as this
    /// window last derived it from the published reading.
    pub(crate) usage: &'a [UsageRow],
    /// The usage row the pointer rests on, which alone raises the card saying
    /// how much of each window that row meters is still ahead of its reset.
    pub(crate) hovered_usage_row: Option<usize>,
    /// The chat row whose card stands, as that chat's place in `chats` and
    /// the area its row is drawn in: the row the pointer has rested on for
    /// a moment (`CHAT_ROW_CARD_DELAY`), and no row before that.
    pub(crate) chat_row_card: Option<(usize, Area)>,
    /// What the two sidebar buttons say about the room left on the
    /// filesystem a new chat's private worktree would be created on, or
    /// `None` while they say nothing.
    pub(crate) workspace_space: Option<WorkspaceSpaceWarning>,
    pub(crate) sidebar_width: i32,
    /// Whether the divider is drawn lit, because the pointer rests on the
    /// band that takes hold of it or a drag is carrying it right now.
    pub(crate) sidebar_divider_active: bool,
    /// The rows the person dragged the message field's top edge to, which
    /// the field stands at while its draft asks for fewer.
    pub(crate) dragged_field_rows: i32,
    pub(crate) question_viewport: Option<crate::QuestionViewport>,
    pub(crate) content_viewport: Option<crate::ContentViewport>,
    pub(crate) sidebar_first_visible: usize,
    pub(crate) picker: Option<PickerChoice>,
    /// The security models the window's model choosers offer this frame,
    /// held still while one of them is in use ([`crate::model_offered`]).
    pub(crate) security_offer: crate::SecurityOffer,
    /// Whether the picker is choosing the agent for a duplicated chat rather
    /// than for a blank one.
    pub(crate) duplicating: bool,
    /// Whether the picker is choosing a model to put under a chat's prepared
    /// opening rather than to start a chat of its own on.
    pub(crate) fleet_picker: bool,
    /// Whether the picker is choosing the model the Flake hunt repairs with.
    pub(crate) flake_hunt_picker: bool,
    /// The New App form the open picker carries, while it carries one. It is
    /// what makes that card taller, and what the model tiles under it are
    /// chosen for.
    pub(crate) new_app: Option<&'a NewAppForm>,
    pub(crate) new_app_location_hover: Option<usize>,
    /// The model field in the picker's Pi tile, while that tile carries one.
    pub(crate) picker_pi_model: Option<crate::PickerPiModelView>,
    pub(crate) pi_model_list_hovered: Option<usize>,
    pub(crate) review_pr: Option<ReviewPrView<'a>>,
    pub(crate) quarantine_card: Option<(QuarantineCardLayout, QuarantineCardHover)>,
    pub(crate) template_dialog: Option<TemplateDialogView<'a>>,
    pub(crate) keep_going_dialog: Option<(
        &'a crate::frontend::keep_going::KeepGoingDialog,
        KeepGoingDialogLayout,
    )>,
    pub(crate) vm: Option<VmControlView>,
    /// Whether the header offers the open chat's Watch VM control. A
    /// standalone viewer never changes the originating window's button state.
    pub(crate) watch_vm: bool,
    pub(crate) picture_viewer: Option<&'a PictureViewer>,
    pub(crate) changes_offered: bool,
    pub(crate) chat_settings_offered: bool,
    /// The changed-file card standing open over the conversation, while one
    /// is, and the row of it the pointer rests on.
    pub(crate) changed_files: Option<(&'a ChangedFilesPanel, Option<usize>)>,
    pub(crate) chat_menu: Option<(&'a ChatMenu, Option<ChatMenuItem>)>,
    pub(crate) picture_menu: Option<(&'a PictureMenu, Option<PictureMenuItem>)>,
    pub(crate) handover_menu: Option<(&'a HandoverMenu, Option<HandoverMenuItem>)>,
    pub(crate) text_menu: Option<(&'a TextMenu, Option<TextMenuItem>)>,
    pub(crate) usage_menu: Option<(&'a UsageMenu, Option<UsageMenuItem>)>,
    pub(crate) account_menu: Option<(&'a AccountMenu, Option<AccountMenuItem>)>,
    pub(crate) chat_settings_menu: Option<(ChatSettingsMenu, Option<ChatSettingsItem>)>,
    /// The window question standing open, while one is. It is modal over the
    /// whole window: nothing under it is reachable until it is answered.
    pub(crate) window_question: Option<&'a WindowQuestion>,
    /// The sidebar chat row being renamed and the name typed so far.
    pub(crate) rename: Option<(usize, &'a Editor)>,
    pub(crate) find: Option<FindView<'a>>,
    pub(crate) chat_search: Option<(&'a crate::ChatSearchPanel, Option<ChatSearchAction>)>,
    pub(crate) notice: Option<&'a str>,
    /// Trusted metadata for a frozen raw diagnostic snapshot. The snapshot
    /// bytes themselves are intentionally absent from the ordinary view.
    pub(crate) diagnostic_consent: Option<&'a DiagnosticConsentWire>,
    pub(crate) diagnostic_consent_presented: bool,
    pub(crate) soak_consent: Option<&'a SoakConsentWire>,
    pub(crate) soak_consent_presented: bool,
    /// The Flake Gate panel standing open over the conversation, the live
    /// projection it draws, and the row the pointer rests on.
    pub(crate) flake_gate: Option<(&'a FlakeGatePanel, &'a FlakeGateWire, Option<usize>)>,
    pub(crate) plan_view: Option<PlanViewPaint<'a>>,
    pub(crate) flake_sign_off: Option<&'a FlakeSignOffRequest>,
    pub(crate) flake_sign_off_presented: bool,
    pub(crate) flake_sign_off_scroll: i32,
    /// The chat one agent asked to prepare, while its card stands. The whole
    /// opening lives in that chat's host; the card reads the projection of it
    /// this window was given.
    pub(crate) prepared_chat_consent: Option<&'a PreparedChatConsentWire>,
    pub(crate) prepared_chat_consent_presentation: PreparedChatConsentPresentation,
    pub(crate) prepared_chat_body_scroll: i32,
    pub(crate) focused: bool,
    pub(crate) caret_visible: bool,
    pub(crate) thinking_step: Option<u64>,
    pub(crate) chat_reactions: &'a [crate::frontend::RowReaction],
    /// Canonical stable code differs from the running broker, so the title
    /// bar offers the explicit, privileged whole-session restart workflow.
    pub(crate) restart_control: Option<RestartControlState>,
    /// What the desktop is running: the landed commits the generation was
    /// built from, and the chats that hold nothing beyond it. A row says
    /// Active only when both speak for it.
    pub(crate) running_generation: RunningGeneration<'a>,
    /// A requested desktop-wide pick is currently standing.
    pub(crate) pointing: bool,
    /// Whether a narrow header's panel of controls stands open over the
    /// conversation (`HeaderLayout::collapsed`).
    pub(crate) header_panel: bool,
    pub(crate) window_control: Option<&'a seeddesk_core::window_access::WindowSessionStatus>,
    pub(crate) window_control_open: bool,
    pub(crate) window_control_presented: bool,
    pub(crate) maximized: bool,
    /// The attention sign stays grey with no waiting chats. A slash means a
    /// five-minute pause; an X means off until enabled.
    pub(crate) attention: Option<AttentionSign>,
    /// How many chats wait for the person, drawn beside the sign.
    pub(crate) waiting_count: usize,
    pub(crate) hovered_attention: bool,
    pub(crate) hovered_window_control: Option<WindowControl>,
    /// The button under the pointer, lifted after its normal renderer so all
    /// existing and future button kinds receive the same feedback, in the
    /// shape that button draws itself in.
    pub(crate) hovered_button: Option<HoveredButton>,
    /// The explanation shown while the pointer rests on a disabled Try
    /// control. The reason comes from the host and has no bearing on hit
    /// testing or candidate authorization.
    pub(crate) blocked_try_tooltip: Option<&'a str>,
    /// Whether the pointer rests on a Build preview control, which raises the
    /// card saying what its press builds before Try this version can follow.
    pub(crate) build_preview_tooltip: bool,
    pub(crate) restart_tooltip: Option<&'a str>,
    /// The restart build's progress, which stands in the header's status line
    /// while one runs, exactly where a chat's gate progress stands.
    pub(crate) restart_progress: Option<&'a str>,
    /// Whether Shift is held in this window, which turns a candidate control
    /// that could otherwise only explain itself into the untested merge its
    /// host offered for exactly that press.
    pub(crate) unreviewed_merge_held: bool,
    /// The accepted candidate's large-app detail while its amber header strip
    /// has been opened. The persistent strip itself comes from the chat.
    pub(crate) candidate_advisory_details: Option<&'a str>,
    pub(crate) hovered_worktree_path: bool,
    pub(crate) worktree_opening: bool,
    /// The bytes swept out of that path, while any are. The path itself stays
    /// with the active chat; this is only the one-line selection laid over it.
    pub(crate) worktree_path_selection: Option<LineSelection>,
    pub(crate) hovered_transcript_jump: Option<TranscriptEnd>,
    pub(crate) hovered_transcript_mark: Option<usize>,
    /// The rich item of a message the pointer rests on, which is what raises
    /// the card saying what the message carried in its place.
    pub(crate) hovered_transcript_inlay: Option<TranscriptInlayKey>,
    pub(crate) code_copy: CodeCopyView<'a>,
    /// Whether the open chat's handover buttons can act right now, which only
    /// a mixed chat ever draws.
    pub(crate) handover_offered: bool,
    /// The answer the open chat's message field writes while a question card
    /// stands over it, in place of the chat's own draft.
    pub(crate) question_field: Option<crate::frontend::QuestionFieldView<'a>>,
    /// The open chat's plan card, pinned over its conversation, where the
    /// pointer and the reader's sweep stand on it, and the hover card a row
    /// the pointer rests on raised.
    pub(crate) plan_card: Option<(&'a PlanCard, PlanCardChrome, Option<&'a PlanCardHover>)>,
}

impl<'a> MutatorView<'a> {
    pub(crate) fn chat_by_identity(&self, identity: &str) -> Option<&'a ChatEntry> {
        let chats = self.chats;
        match &self.chat_identities {
            Some(index) => index.get(identity).and_then(|&at| chats.get(at)),
            None => crate::chat_in(chats)(identity),
        }
    }

    /// The title of the chat listed under `identity`, archived or not, which
    /// is what the Merge Manager page calls the work that chat submitted.
    pub(crate) fn chat_title(&self, identity: &str) -> Option<String> {
        self.chat_by_identity(identity)
            .map(|entry| entry.chat.title())
    }
}

/// The hover card over a plan card row: where it stands, its heading and its
/// lines.
pub(crate) type PlanCardHover = (Area, String, Vec<String>);

/// Pre-press states reflect whether the canonical checkout has a cached build, needs building, or
/// is blocked by uncommitted changes; later states track confirmation, build, and restart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestartControlState {
    ReloadReady,
    Reloading,
    /// A build is kept for the canonical commit, so a press installs it.
    Ready,
    /// Nothing is kept for the canonical commit, so a press builds its
    /// complete runtime first, as the desktop user, and installs that.
    ReadyAfterBuild,
    /// The canonical checkout has uncommitted changes. The control is drawn
    /// but does nothing; its tooltip says what to do about it.
    Blocked,
    Confirming,
    ConfirmingWithBuild,
    /// The canonical runtime is being built for this restart. The header
    /// status carries its progress the way a chat's gate carries its own.
    Building,
    Restarting,
}

impl RestartControlState {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::ReloadReady => text("Reload SeedDesk"),
            Self::Reloading => text("Reloading…"),
            Self::Ready | Self::Blocked => text("Restart SeedDesk"),
            Self::ReadyAfterBuild => text("Build and restart"),
            Self::Confirming => text("Confirm restart"),
            Self::ConfirmingWithBuild => text("Confirm build and restart"),
            Self::Building => text("Building…"),
            Self::Restarting => text("Restarting…"),
        }
    }

    pub(crate) const fn is_actionable(self) -> bool {
        !matches!(self, Self::Blocked | Self::Reloading)
    }

    pub(crate) fn tooltip(self) -> &'static str {
        match self {
            Self::ReloadReady | Self::Reloading => {
                text("Loads the published canonical desktop and updates apps for future launches. Running apps, including Mutator, keep their current code until reopened. This replaces any active preview and does not restart the session.")
            }
            Self::Ready | Self::Confirming => {
                text("Restarts SeedDesk into the build kept for the canonical checkout's commit. Every running app closes.")
            }
            Self::ReadyAfterBuild | Self::ConfirmingWithBuild => {
                text("Nothing is kept for the canonical checkout's commit yet, so this builds its runtime first and then restarts SeedDesk into it. Every running app closes.")
            }
            Self::Blocked => {
                text("The canonical checkout has uncommitted changes, and a restart installs a build of one commit. Commit or discard them, then try again.")
            }
            Self::Building => {
                text("Building the canonical checkout's runtime. SeedDesk restarts into it once the build finishes, and nothing has changed yet if it fails.")
            }
            Self::Restarting => {
                text("Installing the new version and restarting SeedDesk. Every running app closes.")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreparedChatConsentPresentation {
    /// This frame is the first one carrying the card, so no queued press may
    /// act on it yet.
    Unpresented,
    Presented,
}

/// The reusable-topic card as one frame draws it. Editing history and the
/// message being saved stay in the frontend; rendering needs only the names,
/// the fields, and the current list position.
#[derive(Clone, Copy)]
pub(crate) enum TemplateDialogView<'a> {
    Choosing {
        templates: &'a [ChatTemplate],
        highlighted: Option<usize>,
        /// The row the pointer last rested on. The message pane shows it in
        /// place of the keyboard highlight until the keyboard moves that
        /// highlight, without changing what Enter uses.
        pointed: Option<usize>,
        first_visible: usize,
        message: Option<TemplateMessageView<'a>>,
        error: Option<&'a str>,
    },
    Naming {
        name: &'a Editor,
        error: Option<&'a str>,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct TemplateMessageView<'a> {
    pub(crate) layout: &'a crate::CachedTextLayout,
    pub(crate) unsaved: bool,
    /// The template the field writes, which the pane draws only while it is
    /// the template the pane shows.
    pub(crate) name: &'a str,
    pub(crate) editor: &'a Editor,
    /// The first wrapped row on screen, and the row the caret was placed on
    /// at a soft wrap.
    pub(crate) scroll: usize,
    pub(crate) line_start: Option<usize>,
    /// Whether the keyboard is in the field, which is what lights its edge.
    pub(crate) writing: bool,
}

/// Everything the window draws differently while the pointer rests on it,
/// resolved together so one pointer motion decides all of it once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HoverMarks {
    /// The ordinary button under the pointer. Keeping its identity in the
    /// marks makes entering, leaving, or crossing between future buttons
    /// repaint their generic tint without another bespoke hover field.
    pub(crate) button: Option<ClickTarget>,
    pub(crate) blocked_try: bool,
    /// Whether the pointer rests on the restart control, in either of its two
    /// hit targets, which is what raises the card saying what it does.
    pub(crate) restart_control: bool,
    pub(crate) chat_row: Option<usize>,
    pub(crate) manager_event: Option<usize>,
    pub(crate) window_control: Option<WindowControl>,
    pub(crate) attention_badge: bool,
    pub(crate) chat_menu_item: Option<ChatMenuItem>,
    pub(crate) wishlist_menu_item: Option<WishlistMenuItem>,
    pub(crate) picture_menu_item: Option<PictureMenuItem>,
    pub(crate) handover_menu_item: Option<HandoverMenuItem>,
    pub(crate) text_menu_item: Option<TextMenuItem>,
    pub(crate) usage_menu_item: Option<UsageMenuItem>,
    pub(crate) account_menu_item: Option<AccountMenuItem>,
    pub(crate) new_app_location_item: Option<usize>,
    pub(crate) pi_model_list_item: Option<usize>,
    pub(crate) picker_pi_model_field_hovered: bool,
    pub(crate) chat_settings_menu_item: Option<ChatSettingsItem>,
    pub(crate) usage_row: Option<usize>,
    pub(crate) worktree_path: bool,
    pub(crate) changed_file: Option<usize>,
    /// The choice of the open question card the pointer rests on, which alone
    /// is drawn lit. A choice is selectable text rather than a button, so it
    /// needs its own mark for crossing between choices to repaint.
    pub(crate) question_choice: Option<usize>,
    pub(crate) transcript_jump: Option<TranscriptEnd>,
    /// The mark of the rail beside the conversation the pointer rests on,
    /// which alone is drawn lit and raises the card showing the message it
    /// stands for.
    pub(crate) transcript_mark: Option<usize>,
    /// The fenced code block the pointer rests on, which alone stands its
    /// copy control, and whether the pointer rests on that control itself,
    /// which is what draws it lit.
    pub(crate) code_block: Option<CodeHit>,
    pub(crate) transcript_inlay: Option<TranscriptInlayKey>,
    pub(crate) find_control: Option<FindControl>,
    /// The plan card row, or its chat's name, the pointer rests on, which is
    /// drawn lit and raises the row's hover card.
    pub(crate) plan_card: Option<ClickTarget>,
    pub(crate) plan_view: Option<crate::PlanViewControl>,
    /// What the pointer rests on in the panel searching every chat: a bar of
    /// its timeline names the days it stands for, and a mark of a card's
    /// strip is drawn lit.
    pub(crate) chat_search: Option<ChatSearchAction>,
    /// The run on a Release Gate card's strip the pointer rests on, which
    /// raises the card saying how that run ended.
    pub(crate) release_gate_mark: Option<usize>,
    /// The Flake Gate panel row the pointer rests on, which alone is drawn
    /// lit and stands its sign-off control.
    pub(crate) flake_gate_row: Option<usize>,
    /// Whether the pointer rests on the divider's grab band; the divider is one pixel wide, so
    /// lighting it shows the line can be dragged.
    pub(crate) sidebar_divider: bool,
    /// Whether the pointer rests on the band that takes hold of the message
    /// field's top edge, which the cursor answers with the arrow it travels
    /// along.
    pub(crate) message_field_edge: bool,
    /// The pane whose title or waiting strip the pointer rests on, while
    /// several chats are shown: a press there opens that chat on its own.
    pub(crate) pane_title: Option<usize>,
}

pub(crate) struct ReviewPrView<'a> {
    pub(crate) dialog: &'a crate::frontend::quarantine::ReviewPrDialog,
    pub(crate) layout: ReviewPrLayout,
    pub(crate) running: bool,
    pub(crate) hovered_item: Option<usize>,
}
