use super::*;

pub(crate) const MAX_KEY_REPEATS_PER_TURN: u32 = 8;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClickTarget {
    Question(crate::frontend::QuestionControl),
    /// Start the desktop-wide source-aware widget inspector.
    PointAtWidget,
    /// The compact control a narrow header shows in place of its controls,
    /// which opens and closes the panel they stand in.
    HeaderActions,
    /// A press inside that open panel beside every control, which keeps the
    /// panel and reaches nothing behind it.
    HeaderActionsPanel,
    TakeOver,
    TakeoverControl(TakeoverAction),
    /// Confirm and authorize replacing the complete running SeedDesk session
    /// with the accepted canonical runtime.
    RestartSeedDesk,
    /// The restart control while it cannot act, which absorbs a press and
    /// raises the card saying why instead of doing anything.
    BlockedRestart,
    ReviewDiagnostic,
    ShareDiagnostic,
    DenyDiagnostic,
    StartSoak,
    DenySoak,
    OpenFlakeGate,
    CloseFlakeGate,
    /// A press inside the open panel that means nothing, so a hand resting on
    /// it never closes it.
    FlakeGateCard,
    /// Raise the sign-off card for exactly one test, by its place in the
    /// projection this window was last sent.
    FlakeSignOff(usize),
    FlakeSignOffAll,
    /// Raise it for one pass of everything this revision still owes: each
    /// test then needs one passing run fewer.
    FlakeSignOffOnePass,
    ConfirmFlakeSignOff,
    CancelFlakeSignOff,
    /// The card's own body, which keeps the press and decides nothing.
    FlakeSignOffCard,
    CreatePreparedChat,
    /// Decline that request and tell the agent so.
    CancelPreparedChat,
    NewChat,
    /// The button on the first screen while no provider is enabled, which
    /// opens Settings → Providers.
    SetUpProvider,
    /// The sidebar button under New Chat, which opens the same picker with the
    /// standing form every new SeedDesk app is defined by.
    NewApp,
    ReviewPrButton,
    ReviewPr(crate::frontend::quarantine::ReviewPrControl),
    QuarantineDetails,
    /// The press on an External repository review's card that approves the
    /// reviewed commit, or updates to it.
    QuarantineApprove,
    HarnessWishlist,
    Wishlist(WishlistAction),
    TestJobs,
    TestJobsAction(TestJobsAction),
    ChatSearch(ChatSearchAction),
    /// Selectable text region of an opened wishlist entry so users can drag-select and copy
    /// harness-gap details.
    WishlistText,
    /// One item of the open entry menu, which acts on the entry that menu was
    /// opened on rather than on anything the press landed near.
    WishlistMenu(WishlistMenuItem),
    /// Anywhere else while that menu is open: put it away and do nothing
    /// else.
    CloseWishlistMenu,
    MergeManager,
    FlakeHuntRow,
    FlakeHunt(FlakeHuntAction),
    ReleaseGateRow,
    ReleaseGate(ReleaseGateAction),
    ArchiveToggle,
    /// The red-accented control inside the open Archive row, which keeps only
    /// archived chats whose linked workspace is still present.
    ArchiveWorkspaceFilter,
    Chat(usize),
    /// Archive hover button on a working chat row; `usize` indexes `chats` like
    /// `ClickTarget::Chat`.
    ArchiveChat(usize),
    /// Unarchive hover button on an archived chat row; `usize` indexes `chats` like
    /// `ClickTarget::Chat`.
    UnarchiveChat(usize),
    /// Confirms archiving the chat named by the standing card—never the row under the press, since
    /// the chat list can reorder while the dialog is open.
    ConfirmArchive,
    /// The answer of the path-write question that allows writing in the
    /// folder or file the standing card names.
    AllowPathWriting,
    /// The answer that leaves the chat or its path entry as it is.
    DeclineWindowQuestion,
    /// The card's own text, which keeps the press and answers nothing.
    WindowQuestionCard,
    /// Anywhere outside that card: decline the question, and reach nothing
    /// behind it.
    DismissWindowQuestion,
    /// One item of the open chat-row menu, which acts on the chat that menu
    /// was opened on rather than on anything the press landed near.
    ChatMenu(ChatMenuItem),
    /// Anywhere else while that menu is open: put it away and do nothing
    /// else.
    CloseChatMenu,
    /// One row of the merge-manager list, counted from the newest event on
    /// screen. Clicking it opens that event's whole text for reading.
    ManagerEvent(usize),
    /// Opens a separate diff window for the unexpected edits that halted auto-repair (the card
    /// itself only lists touched paths).
    ShowUnexpectedRepairDiff,
    /// Accept the exact broker or acceptance-harness edits which stopped
    /// automatic repair.
    AcceptUnexpectedRepair,
    OpenMergeRepairChat,
    /// Approve one exact listed dependency release in the Merge Manager card.
    ApproveDependencyRelease(usize),
    /// Decline landing over unapproved dependencies and open a repair chat.
    DeclineDependencyLanding,
    /// Stop the build and test the manager is running, so the approved merges
    /// queued behind it go into the next candidate instead of waiting the
    /// whole run out.
    StopManagerValidation,
    CloseManagerEvent,
    /// Selectable text pane of an opened merge-manager event (covers summary plus gate log, repair
    /// activity, or explicitly selected raw repair log).
    ManagerEntryText,
    SettingsAddMount,
    SettingsRemoveMount(usize),
    SettingsPathField,
    /// The listed mount paths on the settings panel, which a press sweeps a
    /// selection out of so a mounted directory can be copied.
    SettingsMountPaths,

    /// The Test Worker Pool's CPU-target slider: how busy the worker CPUs may
    /// get before the next test job waits.
    SettingsCpuTarget,
    SettingsCpuTargetDefault,
    /// One of Settings → General's switches (`GENERAL_ROWS`).
    SettingsSwitch(crate::SettingId),
    SettingsStep(crate::SettingId, crate::StepDirection),
    SettingsGeneralPage,
    SettingsStoragePage,
    SettingsProvidersPage,
    SettingsBackupPage,
    /// Ask for a folder and save every conversation there as one zip file.
    SettingsStartBackup,
    /// Open the folder the last backup was saved in.
    SettingsShowBackup,
    OpenRecoveryRecord(usize),
    DiscardRecoveryRecord(usize),
    SettingsProvider(Backend),
    SettingsProviderPath(Backend),
    SettingsSaveProviderPath(Backend),
    SettingsGitIdentityField(crate::GitIdentityField),
    /// Save what the Git identity form holds for every Git project.
    SettingsSaveGitIdentity,
    SettingsUsagePolling(Backend),
    SettingsAccount(crate::AccountProvider, crate::AccountAction),
    /// One listed account's own name, which a press opens for typing and,
    /// while it is open, places the caret in.
    SettingsAccountName(crate::AccountProvider, usize),
    /// The field the code a Claude sign-in page shows is pasted into.
    SettingsAccountCode(crate::AccountProvider),
    /// The visible Add control of a provider that connects one account, while
    /// one is listed. It owns its drawn area so a press on it does nothing.
    BlockedAddAccount(crate::AccountProvider),
    /// Link in a Providers page note (`usize` indexes laid-out link pieces; URL is re-resolved from
    /// laid-out text on click).
    SettingsProviderPageLink(usize),
    SettingsAddStorage,
    SettingsRemoveStorage(usize),
    SettingsStoragePathField,
    SettingsServer(crate::ServerControl),
    ChooseAgent(AgentModel),
    /// The picker's mixed option, which starts a chat every model answers.
    ChooseMixed,
    /// New App location dropdown (SeedDesk or a configured asset repository); toggles the location
    /// list.
    NewAppLocation,
    NewAppLocationItem(usize),
    /// Anywhere else while that list is down: put it away and do nothing
    /// else.
    CloseNewAppLocations,
    /// The Pi provider's model field inside the open picker tile.
    PickerPiModelToggle,
    /// One row of that field's open dropdown: 0 is Pi's default, then the
    /// models Pi listed.
    PickerPiModelChoice(usize),
    /// A press outside the picker's open Pi model dropdown, closing it only.
    ClosePickerPiModels,
    /// The New App form's title field, which names the app and its directory.
    NewAppTitleField,
    NewAppDescriptionField,
    /// The New App form's interactive-session box, which says whether the
    /// opening asks the agent to come back with its questions.
    NewAppInteractive,
    CreateApp,
    /// Fallback hit target outside the picker card: cancels the pending new chat and restores the
    /// underlying view.
    CancelPicker,
    SaveFirstMessageAsTemplate,
    /// Raise the repository's reusable topics over a chat with no messages.
    OpenTemplatePicker,
    TemplateNameField,
    /// Inert space inside either template card, which keeps a press from
    /// dismissing the card or reaching the shaded window behind it.
    TemplateDialogCard,
    SaveTemplate,
    RetryTemplateMessage,
    /// Put one selected template into the open chat's draft.
    UseTemplate(usize),
    /// Remove one selected template from the shared store.
    DeleteTemplate(usize),
    CloseTemplateDialog,
    /// Put away a template card by pressing its surrounding shade.
    DismissTemplateDialog,
    /// The chooser's message pane, the field the shown template's message is
    /// written in: a press there writes in it.
    TemplateMessageField,
    HandTurn(AgentModel),
    /// Controls under a prepared opening configuring how many chats per model Enter launches.
    PreparedFleet(PreparedControl),
    /// Show or hide one chronological block of bounded provider-activity
    /// rows. The journal itself remains outside the transcript.
    ToggleProviderActivity(ProviderActivityBlockKey),
    PlanCardFold,
    /// Plan card row by index: clicks toggle sections or open the full plan at that item/overflow
    /// row, while dragging sweeps text selection.
    PlanCardRow(usize),
    /// The name of the chat doing one item of the plan card, which a click
    /// opens.
    PlanCardChat(usize),
    /// The plan card's text away from its rows, which a press sweeps.
    PlanCardText,
    PlanView(crate::PlanViewControl),
    Candidate(CandidateAction),
    /// Open or close the large-app detail attached to an actionable exact
    /// candidate.
    CandidateAdvisory,
    /// Inert space inside that opened detail card, which prevents a press
    /// from reaching the conversation it covers.
    CandidateAdvisoryCard,
    /// The visible Try control while its host says why it cannot act. It owns
    /// its header pixels so a press neither activates Try nor drags or
    /// maximizes the window underneath it.
    BlockedTry,
    /// The header's Stop control, which ends the open chat's agent together
    /// with every process that agent launched.
    StopAgent,
    /// The control inside the conversation's background-tasks block, which
    /// stops the leftover tasks the resting agent left running — and only
    /// them, leaving the agent itself untouched.
    StopBackgroundTasks,
    /// The worktree path under the open chat's header. A click opens that
    /// directory in SeedDesk's File Explorer; a drag sweeps out path text for
    /// the clipboard.
    OpenWorktree,
    OpenChangedFiles,
    /// Header VM toggle: requests a VM when none exists, cancels an in-flight request, or removes a
    /// running VM; only a user press makes these decisions.
    VmControl,
    /// The header's Watch VM control, which opens the guest in a separate,
    /// read-only top-level window. It is offered only while that guest is up.
    WatchVm,
    /// One row of that list, which opens that file's diff in a window of its
    /// own. The position indexes the standing list, which does not move while
    /// the card is up.
    ChangedFile(usize),
    /// The card's own text where it is not a row: its heading, the line under
    /// it, and the space around the list. A press there sweeps a selection out
    /// of the card exactly as a press on a row does, and puts nothing away.
    ChangedFilesText,
    CloseChangedFiles,
    WindowControl(WindowControl),
    /// The attention sign beside them, which stands there while any chat is
    /// waiting for its human and opens the next of those chats.
    AttentionBadge,

    MessageField,
    /// Transcript link (file/line, chat, or URL); the destination is re-resolved from laid-out
    /// glyphs on click so `ClickTarget` stays small and `Copy`.
    TranscriptLink(markdown::LinkKind),
    /// Hovered transcript code block: shows a top-right copy control on hover, where only the
    /// control copies while pressing elsewhere selects text; re-reads code from layout on press.
    TranscriptCode(CodeHit),
    /// The control under a compact long-message bubble. The block index names
    /// the exact retained message in the layout which drew the control; the
    /// action resolves it again before opening a bounded reading window.
    OpenMessage(usize),
    /// A press on the title line, or the waiting strip, of the pane showing
    /// the chat at this position while several chats are selected: it opens
    /// that chat on its own, with its whole header and every card it holds.
    ChatPane(usize),
    /// The **Open message** control of a message the pane showing the chat
    /// at `chat` drew folded. The block is resolved again before the reading
    /// window opens.
    PaneOpenMessage {
        chat: usize,
        block: usize,
    },
    /// A press anywhere else in a pane, which keeps the press from reaching
    /// whatever stands behind the pane and does nothing with it.
    PaneBody,
    /// The control on a queued message bubble that takes that message back
    /// before the agent is given it. The block index is resolved again when
    /// the press acts, against the same laid-out conversation.
    DeleteQueued(usize),
    /// Takes the prepared message laid out as this block back into the
    /// message field.
    EditPrepared(usize),
    DeletePrepared(usize),
    /// Hovered transcript inlay (attached picture or widget badge): takes no press (press sweeps
    /// selection) and re-reads its payload from laid-out conversation when shown.
    TranscriptInlay(TranscriptInlayKey),
    /// A picture inlay in the transcript. Unlike the widget badge above, its
    /// visible miniature is a button: clicking it raises the complete image.
    TranscriptPicture(TranscriptInlayKey),
    /// Anywhere inside that complete-image card. The card stays open and the
    /// press reaches nothing behind it.
    PictureViewerCard,
    ClosePictureViewer,
    /// One item of the menu a secondary press on a conversation picture
    /// opened, which acts on the picture that menu was opened on rather than
    /// on anything the press landed near.
    PictureMenu(PictureMenuItem),
    ClosePictureMenu,
    /// One item of the menu a secondary press on a mixed chat's model button
    /// opened, which acts on the model that menu was opened on.
    HandoverMenu(HandoverMenuItem),
    CloseHandoverMenu,
    /// The one item of the menu a secondary press on a control opened, which
    /// copies the text that control showed.
    TextMenu(TextMenuItem),
    CloseTextMenu,
    /// One item of the menu a secondary press on a usage row opened, which
    /// acts on the account that row reads.
    UsageMenu(UsageMenuItem),
    CloseUsageMenu,
    /// One row of the account list a prepared opening's account control
    /// dropped down, which starts that line's model on the account the row
    /// names.
    AccountMenu(AccountMenuItem),
    CloseAccountMenu,
    ChatSettings,
    /// One Subagents choice on that card, as an index into
    /// `SUBAGENT_LIMIT_CHOICES`.
    SubagentLimitChoice(usize),
    CoordinatorSwitch,
    /// Copy the coordinator's subagent limits into new children.
    InheritSubagentLimits,
    /// The switch on that card starting Keep Going, by raising the card its
    /// goal is written on, or stopping it.
    KeepGoingSwitch,
    ChangeKeepGoingGoal,
    AddChatPath,
    /// The control on that card switching one listed file or folder between
    /// read only and read and write, by its place in the chat's list.
    ChatPathAccess(usize),
    RemoveChatPath(usize),
    KeepGoing(crate::frontend::keep_going::KeepGoingControl),
    /// The toggle on that card allowing or disallowing one of the New chat
    /// picker's options for a coordinator.
    CoordinatorModel(PickerChoice),
    /// The Pi model field on that card, opening or folding its model list.
    PiModelToggle,
    /// One model in that field's open list, by its place in Pi's list.
    PiModelChoice(usize),
    /// Inert space on that card, which keeps a press from putting it away.
    ChatSettingsCard,
    CloseChatSettingsMenu,
    /// A press outside the Settings card's open Pi model dropdown, closing it only.
    CloseChatSettingsPiModels,
    TranscriptJump(TranscriptEnd),
    /// Scrollbar rail mark indexed by laid-out block; re-resolved to a transcript ordinal on press
    /// so the rail is not carried across the gesture and stale blocks are refused.
    TranscriptMark(usize),
    FindField,
    FindControl(FindControl),
    Transcript,
    /// Overflow scrollbar hit target; thumb vs. track region is resolved when the press acts
    /// against the same geometry that produced this target.
    Scrollbar(ScrollBand),
    SidebarDivider,
    MessageFieldEdge,
}

/// What text drawn where a target lies is to the window's one text
/// selection (“Visible text is copyable” in `docs/agents/reference/DESIGN_PHILOSOPHY.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextRole {
    /// Text a plain press and drag select: a label, a status, a card's own
    /// words, anything a press there leaves alone.
    Plain,
    /// Text inside something a press acts on — a button, a row, a tab, a
    /// menu item, a choice. A plain press reaches the control; Alt selects
    /// the text.
    Control,
    /// Text that selects itself and copies in its own way: an editable
    /// field, the conversation, the plan card and the other views that keep
    /// their exact source. The window's selection leaves it out entirely.
    Own,
}

/// How a button's box is rounded, which its hover lift has to follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ButtonRounding {
    /// Corners of this logical radius: the number the button's renderer
    /// hands `rounded_rect`.
    Corner(i32),
    Pill,
}

impl ButtonRounding {
    pub(crate) const fn radius(self, height: i32) -> i32 {
        match self {
            Self::Corner(radius) => radius,
            Self::Pill => height / 2,
        }
    }
}

impl ClickTarget {
    /// What text drawn where this target lies is to the window's text
    /// selection. Every target answers here, so a new one cannot be added
    /// without saying whether its text is a control's, its own, or plain.
    pub(crate) const fn text_role(self) -> TextRole {
        use crate::frontend::QuestionControl as Question;
        match self {
            // The card's words, its choices and its tabs are swept and copied
            // as the card's original text by its own selection.
            Self::Question(
                Question::Field | Question::Inert | Question::Choice(_) | Question::Page(_),
            ) => TextRole::Own,
            Self::Wishlist(WishlistAction::CommentField)
            | Self::WishlistText
            | Self::ManagerEntryText
            | Self::SettingsPathField
            | Self::SettingsMountPaths
            | Self::SettingsProviderPath(_)
            | Self::SettingsGitIdentityField(_)
            | Self::SettingsAccountCode(_)
            | Self::SettingsStoragePathField
            | Self::SettingsServer(crate::ServerControl::AliasField)
            | Self::NewAppTitleField
            | Self::NewAppDescriptionField
            | Self::ReviewPr(crate::frontend::quarantine::ReviewPrControl::Reference)
            | Self::KeepGoing(crate::frontend::keep_going::KeepGoingControl::Goal)
            | Self::TemplateNameField
            | Self::TemplateMessageField
            | Self::PlanCardRow(_)
            | Self::PlanCardText
            | Self::PlanView(crate::PlanViewControl::Text | crate::PlanViewControl::FindField)
            | Self::OpenWorktree
            | Self::ChangedFile(_)
            | Self::ChangedFilesText
            | Self::MessageField
            | Self::TranscriptLink(_)
            | Self::TranscriptCode(CodeHit {
                control: false,
                bar: false,
                ..
            })
            | Self::TranscriptInlay(_)
            | Self::Transcript
            | Self::FindField
            | Self::ChatSearch(ChatSearchAction::Field) => TextRole::Own,
            // Inert space that keeps a press from what stands behind it and
            // does nothing with it.
            Self::FlakeGateCard
            | Self::FlakeSignOffCard
            | Self::WindowQuestionCard
            | Self::ReviewPr(
                crate::frontend::quarantine::ReviewPrControl::Card
                | crate::frontend::quarantine::ReviewPrControl::Shade,
            )
            | Self::KeepGoing(
                crate::frontend::keep_going::KeepGoingControl::Card
                | crate::frontend::keep_going::KeepGoingControl::Shade,
            )
            | Self::TemplateDialogCard
            | Self::CandidateAdvisoryCard
            | Self::PictureViewerCard
            | Self::ChatSettingsCard
            | Self::HeaderActionsPanel
            | Self::PaneBody
            | Self::PlanView(crate::PlanViewControl::Card)
            // The language written in a code block's bar, beside its control.
            | Self::TranscriptCode(CodeHit {
                control: false,
                bar: true,
                ..
            }) => TextRole::Plain,
            Self::TranscriptCode(CodeHit { control: true, .. })
            | Self::Question(_)
            | Self::PointAtWidget
            | Self::HeaderActions
            | Self::TakeOver
            | Self::TakeoverControl(_)
            | Self::RestartSeedDesk
            | Self::BlockedRestart
            | Self::ReviewDiagnostic
            | Self::ShareDiagnostic
            | Self::DenyDiagnostic
            | Self::StartSoak
            | Self::DenySoak
            | Self::OpenFlakeGate
            | Self::CloseFlakeGate
            | Self::FlakeSignOff(_)
            | Self::FlakeSignOffAll
            | Self::FlakeSignOffOnePass
            | Self::ConfirmFlakeSignOff
            | Self::CancelFlakeSignOff
            | Self::CreatePreparedChat
            | Self::CancelPreparedChat
            | Self::NewChat
            | Self::SetUpProvider
            | Self::NewApp
            | Self::HarnessWishlist
            | Self::Wishlist(_)
            | Self::TestJobs
            | Self::TestJobsAction(_)
            | Self::ChatSearch(_)
            | Self::WishlistMenu(_)
            | Self::CloseWishlistMenu
            | Self::MergeManager
            | Self::FlakeHuntRow
            | Self::FlakeHunt(_)
            | Self::ReleaseGate(_)
            | Self::ReleaseGateRow
            | Self::ArchiveToggle
            | Self::ArchiveWorkspaceFilter
            | Self::Chat(_)
            | Self::ArchiveChat(_)
            | Self::UnarchiveChat(_)
            | Self::ConfirmArchive
            | Self::AllowPathWriting
            | Self::DeclineWindowQuestion
            | Self::DismissWindowQuestion
            | Self::ChatMenu(_)
            | Self::CloseChatMenu
            | Self::ManagerEvent(_)
            | Self::ShowUnexpectedRepairDiff
            | Self::AcceptUnexpectedRepair
            | Self::OpenMergeRepairChat
            | Self::ApproveDependencyRelease(_)
            | Self::DeclineDependencyLanding
            | Self::StopManagerValidation
            | Self::CloseManagerEvent
            | Self::SettingsAddMount
            | Self::SettingsRemoveMount(_)
            | Self::SettingsCpuTarget
            | Self::SettingsCpuTargetDefault
            | Self::SettingsSwitch(_)
            | Self::SettingsStep(..)
            | Self::SettingsGeneralPage
            | Self::SettingsStoragePage
            | Self::SettingsProvidersPage
            | Self::SettingsBackupPage
            | Self::SettingsStartBackup
            | Self::SettingsShowBackup
            | Self::OpenRecoveryRecord(_)
            | Self::DiscardRecoveryRecord(_)
            | Self::SettingsProvider(_)
            | Self::SettingsSaveProviderPath(_)
            | Self::SettingsSaveGitIdentity
            | Self::SettingsUsagePolling(_)
            | Self::SettingsAccount(_, _)
            | Self::SettingsAccountName(_, _)
            | Self::BlockedAddAccount(_)
            | Self::SettingsProviderPageLink(_)
            | Self::SettingsAddStorage
            | Self::SettingsRemoveStorage(_)
            | Self::SettingsServer(_)
            | Self::ChooseAgent(_)
            | Self::ChooseMixed
            | Self::NewAppLocation
            | Self::NewAppLocationItem(_)
            | Self::CloseNewAppLocations
            | Self::PickerPiModelToggle
            | Self::PickerPiModelChoice(_)
            | Self::ClosePickerPiModels
            | Self::NewAppInteractive
            | Self::CreateApp
            | Self::CancelPicker
            | Self::SaveFirstMessageAsTemplate
            | Self::OpenTemplatePicker
            | Self::SaveTemplate
            | Self::RetryTemplateMessage
            | Self::UseTemplate(_)
            | Self::DeleteTemplate(_)
            | Self::CloseTemplateDialog
            | Self::DismissTemplateDialog
            | Self::HandTurn(_)
            | Self::PreparedFleet(_)
            | Self::ToggleProviderActivity(_)
            | Self::PlanCardFold
            | Self::PlanCardChat(_)
            | Self::PlanView(_)
            | Self::Candidate(_)
            | Self::CandidateAdvisory
            | Self::BlockedTry
            | Self::StopAgent
            | Self::StopBackgroundTasks
            | Self::OpenChangedFiles
            | Self::VmControl
            | Self::WatchVm
            | Self::CloseChangedFiles
            | Self::WindowControl(_)
            | Self::AttentionBadge
            | Self::OpenMessage(_)
            | Self::ChatPane(_)
            | Self::PaneOpenMessage { .. }
            | Self::DeleteQueued(_)
            | Self::EditPrepared(_)
            | Self::DeletePrepared(_)
            | Self::TranscriptPicture(_)
            | Self::ClosePictureViewer
            | Self::PictureMenu(_)
            | Self::ClosePictureMenu
            | Self::HandoverMenu(_)
            | Self::CloseHandoverMenu
            | Self::TextMenu(_)
            | Self::CloseTextMenu
            | Self::UsageMenu(_)
            | Self::CloseUsageMenu
            | Self::AccountMenu(_)
            | Self::CloseAccountMenu
            | Self::ChatSettings
            | Self::SubagentLimitChoice(_)
            | Self::CoordinatorSwitch
            | Self::InheritSubagentLimits
            | Self::KeepGoingSwitch
            | Self::ChangeKeepGoingGoal
            | Self::AddChatPath
            | Self::ChatPathAccess(_)
            | Self::RemoveChatPath(_)
            | Self::KeepGoing(_)
            | Self::CoordinatorModel(_)
            | Self::PiModelToggle
            | Self::PiModelChoice(_)
            | Self::CloseChatSettingsMenu
            | Self::CloseChatSettingsPiModels
            | Self::TranscriptJump(_)
            | Self::TranscriptMark(_)
            | Self::FindControl(_)
            | Self::Scrollbar(_)
            | Self::SidebarDivider
            | Self::ReviewPrButton
            | Self::ReviewPr(_)
            | Self::QuarantineDetails
            | Self::QuarantineApprove
            | Self::MessageFieldEdge => TextRole::Control,
        }
    }

    /// Whether this target is a release-activated button; selection, dismissal, dragging, and
    /// title-bar gestures stay press-activated, and coupling to `rounding()` ensures every button
    /// defines its hover lift.
    pub(crate) fn is_button(self) -> bool {
        self.rounding().is_some()
    }

    /// Button corner rounding for hover lift, or `None` if not a button; must match the radius the
    /// renderer passes `rounded_rect` so the lift neither spills past corners nor leaves them
    /// unlit.
    pub(crate) fn rounding(self) -> Option<ButtonRounding> {
        use ButtonRounding::{Corner, Pill};
        let theme = mutator_theme();
        let shape = theme.shape();
        Some(match self {
            Self::PointAtWidget
            | Self::HeaderActions
            | Self::ChatSettings
            | Self::TakeOver
            | Self::TakeoverControl(_)
            | Self::RestartSeedDesk
            | Self::VmControl
            | Self::WatchVm
            | Self::OpenChangedFiles
            | Self::StopAgent
            | Self::Candidate(_) => Corner(shape.header.button),
            // A choice is text a press may sweep as well as the control a
            // click picks, so it is settled on release like a changed-file
            // row rather than as a button.
            Self::Question(
                crate::frontend::QuestionControl::Inert
                | crate::frontend::QuestionControl::Field
                | crate::frontend::QuestionControl::Choice(_),
            ) => return None,
            Self::Question(_) => Corner(shape.questions.button),
            Self::CandidateAdvisory => Corner(shape.header.candidate_advisory),
            // A window control and the attention sign light up in a box of
            // this rounding; the sound control beside them draws no box of
            // its own, so the lift alone stands it in the same one.
            Self::WindowControl(_) | Self::AttentionBadge => Corner(shape.header.window_control),
            Self::ReviewDiagnostic
            | Self::ShareDiagnostic
            | Self::DenyDiagnostic
            | Self::StartSoak
            | Self::DenySoak
            | Self::CreatePreparedChat
            | Self::CancelPreparedChat
            | Self::ConfirmFlakeSignOff
            | Self::CancelFlakeSignOff => Corner(shape.overlays.consent_button),
            Self::FlakeSignOff(_) | Self::FlakeSignOffAll | Self::FlakeSignOffOnePass => {
                Corner(shape.overlays.flake_gate_sign_off)
            }
            Self::Wishlist(_) => Corner(shape.wishlist.button),
            Self::FlakeHunt(_) | Self::ReleaseGate(_) => Corner(shape.flake_hunt.button),
            Self::TestJobsAction(_) => Corner(shape.test_jobs.tab),
            Self::ChatSearch(ChatSearchAction::Field) => return None,
            Self::ChatSearch(ChatSearchAction::Snippet(..)) => Corner(shape.search.quote_highlight),
            Self::ChatSearch(ChatSearchAction::Chat(_)) => Corner(shape.search.card),
            Self::ChatSearch(ChatSearchAction::Period(_) | ChatSearchAction::Strip(..)) => {
                Corner(0)
            }
            Self::ChatSearch(_) => Corner(shape.search.button),
            Self::NewChat
            | Self::NewApp
            | Self::ReviewPrButton
            | Self::HarnessWishlist
            | Self::TestJobs => Corner(shape.sidebar.button),
            Self::ReviewPr(control) => {
                use crate::frontend::quarantine::ReviewPrControl as Control;
                match control {
                    Control::Start | Control::Mode(_) => Corner(shape.dialogs.new_app_create),
                    Control::Cancel => Corner(shape.dialogs.archive_button),
                    Control::Lens => Corner(shape.dialogs.new_app_checkbox),
                    Control::Chooser(_) => Corner(shape.dialogs.new_app_field),
                    Control::ListItem(_) => Corner(shape.menu.item),
                    Control::Reference | Control::CloseList | Control::Card | Control::Shade => {
                        return None
                    }
                }
            }
            Self::QuarantineDetails | Self::QuarantineApprove => {
                Corner(shape.plan.card)
            }
            Self::MergeManager | Self::FlakeHuntRow | Self::ReleaseGateRow | Self::ArchiveToggle => {
                Corner(shape.sidebar.row)
            }
            Self::ArchiveWorkspaceFilter => Corner(shape.sidebar.archive_filter),
            Self::ArchiveChat(_) | Self::UnarchiveChat(_) => Corner(shape.sidebar.row_button),
            Self::ConfirmArchive | Self::AllowPathWriting | Self::DeclineWindowQuestion => {
                Corner(shape.dialogs.archive_button)
            }
            Self::ChatMenu(_)
            | Self::WishlistMenu(_)
            | Self::PictureMenu(_)
            | Self::HandoverMenu(_)
            | Self::TextMenu(_)
            | Self::UsageMenu(_)
            | Self::SubagentLimitChoice(_)
            | Self::ChangeKeepGoingGoal
            | Self::AddChatPath
            | Self::ChatPathAccess(_)
            | Self::RemoveChatPath(_)
            | Self::CoordinatorModel(_)
            | Self::PiModelChoice(_)
            | Self::PickerPiModelChoice(_)
            | Self::AccountMenu(_)
            | Self::NewAppLocationItem(_) => Corner(shape.menu.item),
            Self::ManagerEvent(_) => Corner(shape.manager.event_row),
            Self::ShowUnexpectedRepairDiff
            | Self::AcceptUnexpectedRepair
            | Self::OpenMergeRepairChat
            | Self::ApproveDependencyRelease(_)
            | Self::DeclineDependencyLanding
            | Self::StopManagerValidation => Corner(shape.manager.button),
            Self::CloseManagerEvent => Corner(shape.manager.back),
            Self::SettingsAddMount
            | Self::SettingsAddStorage
            | Self::SettingsStartBackup
            | Self::OpenRecoveryRecord(_)
            | Self::DiscardRecoveryRecord(_)
            | Self::SettingsShowBackup => Corner(shape.settings.add_button),
            Self::SettingsRemoveMount(_)
            | Self::SettingsRemoveStorage(_)
            | Self::SettingsCpuTargetDefault
            | Self::SettingsSwitch(_)
            | Self::SettingsStep(..)
            | Self::SettingsGeneralPage
            | Self::SettingsProvidersPage
            | Self::SetUpProvider
            | Self::SettingsProvider(_)
            | Self::SettingsSaveProviderPath(_)
            | Self::SettingsSaveGitIdentity
            | Self::SettingsUsagePolling(_)
            | Self::SettingsAccount(..)
            | Self::PiModelToggle
            | Self::SettingsStoragePage
            | Self::SettingsBackupPage => Corner(shape.settings.button),
            Self::SettingsServer(control) if control.is_text() => return None,
            Self::SettingsServer(crate::ServerControl::Add) => Corner(shape.settings.add_button),
            Self::SettingsServer(_) => Corner(shape.settings.button),
            Self::ChooseAgent(_) | Self::ChooseMixed => Corner(shape.dialogs.picker_tile),
            Self::NewAppLocation | Self::PickerPiModelToggle => {
                Corner(shape.dialogs.new_app_field)
            }
            Self::NewAppInteractive => Corner(shape.dialogs.new_app_checkbox),
            Self::CreateApp => Corner(shape.dialogs.new_app_create),
            Self::UseTemplate(_) => Corner(shape.dialogs.template_row),
            Self::DeleteTemplate(_) => Corner(shape.dialogs.template_delete),
            Self::SaveTemplate | Self::RetryTemplateMessage | Self::CloseTemplateDialog => {
                Corner(shape.dialogs.template_button)
            }
            Self::HandTurn(_) => Corner(shape.transcript.handover_tile),
            Self::PreparedFleet(_)
            | Self::ToggleProviderActivity(_)
            | Self::StopBackgroundTasks => Corner(shape.transcript.small_control),
            Self::PlanCardFold => Corner(shape.plan.card),
            Self::FindControl(_) => Corner(shape.transcript.find_control),
            Self::SaveFirstMessageAsTemplate
            | Self::OpenTemplatePicker
            | Self::OpenMessage(_)
            | Self::DeleteQueued(_)
            | Self::EditPrepared(_)
            | Self::DeletePrepared(_)
            | Self::TranscriptJump(_)
            | Self::TranscriptMark(_) => Pill,
            // Only the control the block stands is a button; the code beside
            // it is text a press sweeps a selection out of.
            Self::TranscriptCode(code) if code.control => Pill,
            Self::CoordinatorSwitch | Self::InheritSubagentLimits | Self::KeepGoingSwitch => Pill,
            Self::KeepGoing(control) => {
                use crate::frontend::keep_going::KeepGoingControl as Control;
                match control {
                    Control::Confirm => Corner(shape.dialogs.new_app_create),
                    Control::Cancel => Corner(shape.dialogs.archive_button),
                    Control::Goal | Control::Card | Control::Shade => return None,
                }
            }
            // A picture's thumbnail is drawn square, and a link is its own
            // text: neither has a corner for the lift to round.
            Self::TranscriptPicture(_)
            | Self::TranscriptLink(_)
            | Self::SettingsProviderPageLink(_) => Corner(0),
            Self::TranscriptCode(_)
            | Self::TranscriptInlay(_)
            // The status line is a sentence that happens to open the panel,
            // and both bodies keep a press without being pressed.
            | Self::OpenFlakeGate
            | Self::CloseFlakeGate
            | Self::FlakeGateCard
            | Self::FlakeSignOffCard
            | Self::CandidateAdvisoryCard
            | Self::ChatSettingsCard
            | Self::HeaderActionsPanel
            | Self::BlockedTry
            | Self::BlockedRestart
            | Self::BlockedAddAccount(_)
            | Self::Chat(_)
            | Self::ChatPane(_)
            | Self::PaneOpenMessage { .. }
            | Self::PaneBody
            | Self::WindowQuestionCard
            | Self::DismissWindowQuestion
            | Self::CloseChatMenu
            | Self::CloseWishlistMenu
            | Self::ClosePictureMenu
            | Self::CloseHandoverMenu
            | Self::CloseTextMenu
            | Self::CloseUsageMenu
            | Self::CloseChatSettingsMenu
            | Self::CloseChatSettingsPiModels
            | Self::CloseAccountMenu
            | Self::CloseNewAppLocations
            | Self::ClosePickerPiModels
            | Self::WishlistText
            | Self::ManagerEntryText
            | Self::SettingsPathField
            | Self::SettingsProviderPath(_)
            | Self::SettingsGitIdentityField(_)
            | Self::SettingsAccountName(..)
            | Self::SettingsAccountCode(_)
            | Self::SettingsMountPaths
            | Self::SettingsCpuTarget
            | Self::SettingsStoragePathField
            | Self::NewAppTitleField
            | Self::NewAppDescriptionField
            | Self::CancelPicker
            | Self::TemplateNameField
            | Self::TemplateDialogCard
            | Self::DismissTemplateDialog
            | Self::TemplateMessageField
            | Self::ChangedFile(_)
            | Self::OpenWorktree
            | Self::ChangedFilesText
            | Self::CloseChangedFiles
            // The plan card's rows and the whole plan's page are text a press
            // sweeps as well as what a click opens, settled on release; the
            // whole plan's buttons draw their own lift.
            | Self::PlanCardRow(_)
            | Self::PlanCardChat(_)
            | Self::PlanCardText
            | Self::PlanView(_)
            | Self::PictureViewerCard
            | Self::ClosePictureViewer
            | Self::MessageField
            | Self::FindField
            | Self::Transcript
            | Self::Scrollbar(_)
            | Self::SidebarDivider
            | Self::MessageFieldEdge => return None,
        })
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EscapeState {
    /// The chat-row menu stands open. It is the innermost thing the window
    /// holds, because it was opened over everything else.
    pub(crate) chat_menu_open: bool,
    /// Picture context menu open over its picture (or complete-picture card); only one popup opens
    /// at a time, so it never coexists with the chat-row menu.
    pub(crate) picture_menu_open: bool,
    /// A model button's menu stands open over the message field. It is a
    /// popup like the two above and never stands beside either of them.
    pub(crate) handover_menu_open: bool,
    /// The account list a prepared opening's account control dropped down
    /// stands open. It is a popup like the two above and never stands beside
    /// either of them.
    pub(crate) account_menu_open: bool,
    /// A usage row's menu stands open over the sidebar. It is a popup like
    /// the ones above and never stands beside any of them.
    pub(crate) usage_menu_open: bool,
    /// The New App card's location list is dropped down. It is the card's
    /// own popup, so it is given up before the card it stands in.
    pub(crate) new_app_location_list_open: bool,
    /// The picker's Pi provider model list is dropped down, given up before
    /// the picker that raised it.
    pub(crate) picker_pi_model_list_open: bool,
    /// The Settings card's Pi model list is dropped down, given up before the
    /// card (or account menu) it stands in.
    pub(crate) chat_settings_pi_model_list_open: bool,
    /// The open chat's changed-file card stands over the conversation. It was
    /// raised over everything but that menu, so it is given up before them.
    pub(crate) changed_files_open: bool,
    pub(crate) picture_viewer_open: bool,
    pub(crate) picker_open: bool,
    pub(crate) rename_open: bool,
    pub(crate) manager_open: bool,
    /// A listed account's name is open for typing inside the settings
    /// panel. It is given up before the panel it stands in, exactly as a
    /// chat-row rename is given up before the window it stands in.
    pub(crate) account_rename_open: bool,
    pub(crate) settings_open: bool,
    /// The find bar stands over the open conversation. It was opened over the
    /// messages and holds the keyboard, so it is given up before the marks it
    /// left and before anything about the window itself.
    pub(crate) find_open: bool,
    pub(crate) holds_selection: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EscapeOutcome {
    CloseChatMenu,
    ClosePictureMenu,
    CloseHandoverMenu,
    CloseAccountMenu,
    CloseUsageMenu,
    CloseNewAppLocations,
    ClosePickerPiModels,
    CloseChatSettingsPiModels,
    CloseChangedFiles,
    ClosePictureViewer,
    ClosePicker,
    CancelRename,
    LeaveMergeManager,
    CancelAccountRename,
    LeaveSettings,
    CloseFind,
    ClearSelection,
}

/// Closes the innermost open overlay and returns `None` when idle; Escape never closes the Mutator
/// window (use the title-bar close control; chats keep running).
pub(crate) const fn escape_outcome(state: EscapeState) -> Option<EscapeOutcome> {
    if state.chat_menu_open {
        Some(EscapeOutcome::CloseChatMenu)
    } else if state.picture_menu_open {
        Some(EscapeOutcome::ClosePictureMenu)
    } else if state.handover_menu_open {
        Some(EscapeOutcome::CloseHandoverMenu)
    } else if state.chat_settings_pi_model_list_open {
        Some(EscapeOutcome::CloseChatSettingsPiModels)
    } else if state.account_menu_open {
        Some(EscapeOutcome::CloseAccountMenu)
    } else if state.usage_menu_open {
        Some(EscapeOutcome::CloseUsageMenu)
    } else if state.changed_files_open {
        Some(EscapeOutcome::CloseChangedFiles)
    } else if state.picture_viewer_open {
        Some(EscapeOutcome::ClosePictureViewer)
    } else if state.new_app_location_list_open {
        Some(EscapeOutcome::CloseNewAppLocations)
    } else if state.picker_pi_model_list_open {
        Some(EscapeOutcome::ClosePickerPiModels)
    } else if state.picker_open {
        Some(EscapeOutcome::ClosePicker)
    } else if state.rename_open {
        Some(EscapeOutcome::CancelRename)
    } else if state.manager_open {
        Some(EscapeOutcome::LeaveMergeManager)
    } else if state.account_rename_open {
        Some(EscapeOutcome::CancelAccountRename)
    } else if state.settings_open {
        Some(EscapeOutcome::LeaveSettings)
    } else if state.find_open {
        Some(EscapeOutcome::CloseFind)
    } else if state.holds_selection {
        Some(EscapeOutcome::ClearSelection)
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CaretState {
    pub(crate) keyboard_focus: bool,
    /// A trusted decision card is waiting for a press, which is the only
    /// thing the keyboard can do while it stands.
    pub(crate) modal_consent_open: bool,
    /// The New App form stands, and whether its keyboard is in one of its
    /// text fields rather than in its model grid.
    pub(crate) new_app_text_field: Option<bool>,
    /// The template card stands, and whether its keyboard is in one of its
    /// text fields — the name it asks for, or the message being written —
    /// rather than choosing among what is saved.
    pub(crate) template_text_field: Option<bool>,
    /// The backend picker stands. It is chosen from, never written in.
    pub(crate) picker_open: bool,
    pub(crate) rename_open: bool,
    /// Window-control request raised asynchronously without a click, stealing keyboard focus from
    /// an open rename; application question cards open via click so a subsequent rename keeps
    /// focus.
    pub(crate) raised_card_open: bool,
    pub(crate) settings_open: bool,
    pub(crate) chat_open: bool,
    pub(crate) manager_open: bool,
}

/// Whether any field currently shows a blinking caret; returning `false` when unfocused, closed,
/// modal-blocked, or outside a text field prevents continuous blink-timer redraws.
pub(crate) fn a_field_holds_the_caret(state: CaretState) -> bool {
    if !state.keyboard_focus || state.modal_consent_open {
        return false;
    }
    if let Some(text_field) = state.new_app_text_field {
        return text_field;
    }
    if let Some(text_field) = state.template_text_field {
        return text_field;
    }
    if state.picker_open {
        return false;
    }
    // An active sidebar rename holds the caret while keeping any message draft intact;
    // pointer-opened panels commit/close it first and prior question cards yield to it, so only an
    // asynchronous `raised_card_open` steals focus.
    if state.rename_open {
        return !state.raised_card_open;
    }
    if state.settings_open {
        return true;
    }
    state.chat_open && !state.manager_open
}

/// Only unmodified arrows walk chat history; Shift selects in the draft, Ctrl/Logo run shortcuts,
/// and Alt moves to the sidebar, so modified arrows must never overwrite the draft.
pub(crate) fn arrows_walk_the_message_history(modifiers: Modifiers) -> bool {
    !modifiers.shift && !modifiers.ctrl && !modifiers.alt && !modifiers.logo
}

/// Allows holding keys to repeat editing, navigation, or character input while excluding Escape,
/// Return, and modifiers so held keys never repeatedly dismiss, send, or pick.
pub(crate) fn mutator_text_field_command(
    keysym: Keysym,
    modifiers: Modifiers,
) -> Option<TextFieldCommand> {
    let field_key = match keysym {
        Keysym::BackSpace => TextFieldKey::Backspace,
        Keysym::Delete => TextFieldKey::Delete,
        Keysym::Left => TextFieldKey::Left,
        Keysym::Right => TextFieldKey::Right,
        Keysym::Home => TextFieldKey::Home,
        Keysym::End => TextFieldKey::End,
        Keysym::a | Keysym::A => TextFieldKey::SelectAll,
        Keysym::c | Keysym::C => TextFieldKey::Copy,
        Keysym::x | Keysym::X => TextFieldKey::Cut,
        Keysym::v | Keysym::V => TextFieldKey::Paste,
        Keysym::u | Keysym::U => TextFieldKey::Clear,
        Keysym::z | Keysym::Z => TextFieldKey::Undo,
        Keysym::y | Keysym::Y => TextFieldKey::Redo,
        _ => return None,
    };
    text_field_command(
        field_key,
        TextFieldModifiers {
            shift: modifiers.shift,
            control: modifiers.ctrl,
            alt: modifiers.alt,
            logo: modifiers.logo,
        },
    )
}

pub(crate) fn key_repeats(event: &KeyEvent) -> bool {
    match event.keysym {
        Keysym::Escape | Keysym::Return | Keysym::KP_Enter => false,
        Keysym::BackSpace
        | Keysym::Delete
        | Keysym::Left
        | Keysym::Right
        | Keysym::Up
        | Keysym::Down
        | Keysym::Page_Up
        | Keysym::Page_Down => true,
        _ => event
            .utf8
            .as_deref()
            .is_some_and(|text| text.chars().any(|character| !character.is_control())),
    }
}

/// Returns where a held key repeats, or `None` when non-text UI (plain picker or New App model
/// grid) has focus; New App title/description fields repeat as ordinary text inputs.
pub(crate) fn key_repeat_place(
    picker_open: bool,
    new_app_focus: Option<NewAppField>,
    find_open: bool,
) -> Option<RepeatPlace> {
    match new_app_focus {
        Some(focus) => focus.is_text().then_some(RepeatPlace::NewAppField(focus)),
        // The picker is drawn over the find bar, so a card standing decides
        // the place before the bar under it does.
        None if picker_open => None,
        None if find_open => Some(RepeatPlace::FindQuery),
        None => Some(RepeatPlace::Window),
    }
}

/// Key repetitions owed after `held` excluding the initial press: the first triggers after the full
/// `delay`, then one per `interval`.
pub(crate) fn repetitions_owed(schedule: RepeatSchedule, held: Duration) -> u32 {
    let Some(repeating) = held.checked_sub(schedule.delay) else {
        return 0;
    };
    let interval = schedule.interval.as_nanos().max(1);
    u32::try_from(repeating.as_nanos() / interval + 1).unwrap_or(u32::MAX)
}

pub(crate) fn coalesced_repeat_start(delivered: u32, owed: u32) -> u32 {
    delivered.max(owed.saturating_sub(MAX_KEY_REPEATS_PER_TURN))
}

/// Vertical scroll rows for one frame; `stop` and `absolute == 0.0` must be rejected before
/// checking direction because `f64::signum(+0.0)` returns `1.0`.
pub(crate) fn scroll_rows(discrete: i32, absolute: f64, stop: bool) -> i32 {
    if discrete != 0 {
        discrete
    } else if stop || absolute == 0.0 {
        0
    } else {
        absolute.signum() as i32
    }
}

/// Updates merge-manager history offset where `0` is the newest row at the top; positive `rows`
/// (downward scroll/Down key) advances `scroll` further back into history, clamped to the last
/// entry.
pub(crate) fn scrolled_history_offset(scroll: usize, entries: usize, rows: i32) -> usize {
    if rows.is_negative() {
        scroll.saturating_sub(rows.unsigned_abs() as usize)
    } else {
        scroll
            .saturating_add(rows as usize)
            .min(entries.saturating_sub(1))
    }
}

/// What a press at `position` lands on in a sidebar whose chat list holds
/// only the chats `visible`, with no Release Gate run rows, in Maintainer
/// Mode, where every button stands.
#[cfg(test)]
pub(crate) fn sidebar_target_for_usage(
    position: (f64, f64),
    sidebar: i32,
    height: u32,
    first_visible: usize,
    visible: &[usize],
    archive_open: bool,
    usage_rows: usize,
) -> Option<ClickTarget> {
    sidebar_slot_target(
        position,
        sidebar,
        height,
        first_visible,
        visible,
        archive_open,
        usage_rows,
        true,
    )
}

/// What a press at `position` lands on in the sidebar, whose chat list shows
/// the rows `slots`, counted from `first_visible`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sidebar_slot_target(
    position: (f64, f64),
    sidebar: i32,
    height: u32,
    first_visible: usize,
    slots: &[usize],
    archive_open: bool,
    usage_rows: usize,
    maintainer: bool,
) -> Option<ClickTarget> {
    let (x, y) = position;
    if !x.is_finite()
        || !y.is_finite()
        || x < f64::from(SIDEBAR_PADDING)
        || x >= f64::from(sidebar - SIDEBAR_PADDING)
    {
        return None;
    }
    if y >= f64::from(NEW_CHAT_TOP) && y < f64::from(NEW_CHAT_TOP + new_chat_height()) {
        return Some(ClickTarget::NewChat);
    }
    if y >= f64::from(new_app_top()) && y < f64::from(new_app_top() + new_app_height()) {
        return Some(ClickTarget::NewApp);
    }
    if maintainer && review_pr_button_area(sidebar).contains(x, y) {
        return Some(ClickTarget::ReviewPrButton);
    }
    if maintainer && wishlist_button_area(sidebar).contains(x, y) {
        return Some(ClickTarget::HarnessWishlist);
    }
    if test_jobs_button_area(sidebar, maintainer).contains(x, y) {
        return Some(ClickTarget::TestJobs);
    }
    // The bottom-pinned rows win any overlap a degenerately small window
    // forces onto the chat list above them, the one nearest the bottom edge
    // first.
    if archive_open && archive_workspace_filter_band(sidebar, height, maintainer).contains(x, y) {
        return Some(ClickTarget::ArchiveWorkspaceFilter);
    }
    if archive_toggle_area(sidebar, height, maintainer).contains(x, y) {
        return Some(ClickTarget::ArchiveToggle);
    }
    if maintainer && flake_hunt_button_area(sidebar, height).contains(x, y) {
        return Some(ClickTarget::FlakeHuntRow);
    }
    if maintainer && release_gate_row_area(sidebar, height).contains(x, y) {
        return Some(ClickTarget::ReleaseGateRow);
    }
    if merge_manager_button_area(sidebar, height, maintainer).contains(x, y) {
        return Some(ClickTarget::MergeManager);
    }
    if y < f64::from(chat_list_top(maintainer))
        || y >= f64::from(usage_panel_area_for_rows(sidebar, height, usage_rows, maintainer).y)
    {
        return None;
    }
    let offset = (y.floor() as i32).saturating_sub(chat_list_top(maintainer));
    let stride = chat_row_height() + CHAT_ROW_GAP;
    let visible_row = usize::try_from(offset / stride).ok()?;
    if visible_row
        >= sidebar_chat_capacity(
            usage_adjusted_height(height, usage_rows, maintainer),
            maintainer,
        )
        || offset % stride >= chat_row_height()
    {
        return None;
    }
    let row_top = chat_list_top(maintainer) + (offset / stride) * stride;
    // Every row of the list answers over its whole band, a row a tree
    // indents included: what the source inspector reports for a row is this
    // same band, so the two cannot come apart.
    if !chat_list_row_band(sidebar, row_top).contains(x, y) {
        return None;
    }
    let index = *slots.get(first_visible.saturating_add(visible_row))?;
    // The row's right edge is its hover control's click band. The hit test
    // is pure geometry — a click lands there exactly when the pointer does,
    // which is also exactly when the control is drawn.
    if chat_row_button_band(sidebar, row_top).contains(x, y) {
        return Some(if archive_open {
            ClickTarget::UnarchiveChat(index)
        } else {
            ClickTarget::ArchiveChat(index)
        });
    }
    Some(ClickTarget::Chat(index))
}

pub(crate) fn chat_selection_changes_view(
    active_chat: Option<usize>,
    manager_open: bool,
    index: usize,
    chat_count: usize,
) -> bool {
    index < chat_count && (manager_open || active_chat != Some(index))
}

/// The sidebar carries at most one highlight. With the merge manager open its
/// row holds it, even though `active_chat` stays set underneath so that
/// re-selecting that chat can close the manager.
pub(super) fn chat_row_highlighted(
    active_chat: Option<usize>,
    manager_open: bool,
    index: usize,
) -> bool {
    !manager_open && active_chat == Some(index)
}

/// Clicking an already-active chat row starts inline rename only when the chat is actually visible;
/// clicking while abandoning a pending new chat or leaving the merge manager returns to that chat
/// instead.
pub(crate) fn chat_row_click_renames(
    active_chat: Option<usize>,
    manager_open: bool,
    picker_open: bool,
    index: usize,
) -> bool {
    !picker_open && chat_row_highlighted(active_chat, manager_open, index)
}

/// The open picker owns its card and nothing else: a click anywhere outside
/// that card abandons the pending chat, the way clicking off any modal
/// dismisses it, and `Escape` does the same. What the click lands on then
/// still happens, because the sidebar beside the card is drawn undimmed and
/// stays live — a chat row opens its conversation, the merge manager opens,
/// the archive row switches the list. The (+) button has nothing left to open,
/// so there cancelling is all it does, as it is over the shaded content and
/// over the sidebar's own empty space. The rows' hover controls are not drawn
/// while the picker is open, so their band selects its row like the rest of
/// it. Only a click inside the card that misses every option is swallowed:
/// the card is the popup, and missing a tile in it must not start a chat or
/// dismiss the choice.
///
/// A card carrying the New App form offers that form's own controls first.
/// Both (+) buttons are then alike outside it: neither has anything left to
/// open, so both only cancel.
#[allow(clippy::too_many_arguments)]
pub(crate) fn click_target_for_usage(
    position: (f64, f64),
    sidebar: i32,
    width: u32,
    height: u32,
    first_visible: usize,
    slots: &[usize],
    archive_open: bool,
    picker: Option<&PickerGrid>,
    form_open: bool,
    usage_rows: usize,
    maintainer: bool,
) -> Option<ClickTarget> {
    // The window's own controls belong to the window rather than to anything
    // it is showing, so nothing it shows takes them away — least of all a
    // modal picker, which a click on the close control must still get past.
    if let Some(control) = window_control_at(position, width) {
        return Some(ClickTarget::WindowControl(control));
    }
    if let Some(grid) = picker {
        let layout = picker_layout(sidebar, width, height, form_open, grid);
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        if let Some(form) = layout.form {
            if form.location.contains(x, y) {
                return Some(ClickTarget::NewAppLocation);
            }
            if form.title.contains(x, y) {
                return Some(ClickTarget::NewAppTitleField);
            }
            if form.description.contains(x, y) {
                return Some(ClickTarget::NewAppDescriptionField);
            }
            if form.interactive.contains(x, y) {
                return Some(ClickTarget::NewAppInteractive);
            }
            if form.create.contains(x, y) {
                return Some(ClickTarget::CreateApp);
            }
        }
        if let Some((choice, _)) = layout
            .options
            .into_iter()
            .find(|(_, area)| area.contains(x, y))
        {
            return Some(match choice {
                PickerChoice::Single(model) => ClickTarget::ChooseAgent(model),
                PickerChoice::Mixed => ClickTarget::ChooseMixed,
            });
        }
        // The card stands in the shaded content, never over the sidebar, so
        // the rest of the window is outside the popup by geometry alone.
        if layout.card.contains(x, y) {
            return None;
        }
        return match sidebar_slot_target(
            position,
            sidebar,
            height,
            first_visible,
            slots,
            archive_open,
            usage_rows,
            maintainer,
        ) {
            Some(ClickTarget::NewChat | ClickTarget::NewApp | ClickTarget::ReviewPrButton)
            | None => Some(ClickTarget::CancelPicker),
            Some(ClickTarget::ArchiveChat(index) | ClickTarget::UnarchiveChat(index)) => {
                Some(ClickTarget::Chat(index))
            }
            target => target,
        };
    }
    sidebar_slot_target(
        position,
        sidebar,
        height,
        first_visible,
        slots,
        archive_open,
        usage_rows,
        maintainer,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PressOutcome {
    /// Start the title bar's own press gesture — the window move, and the
    /// double click that maximizes it — first giving up on a pending new chat
    /// when this press is also the one that dismisses the picker.
    TitleBar { cancels_picker: bool },
    /// Send the press where it landed, which also ends any title-bar gesture
    /// in progress.
    Click,
}

/// Starts title-bar drag/double-click on unclaimed space; an open picker cancels on the title bar
/// while still starting the move, whereas `None` swallowed inside a card reaching into the header
/// still allows dragging.
pub(crate) const fn press_outcome(target: Option<ClickTarget>, draggable: bool) -> PressOutcome {
    match target {
        Some(ClickTarget::CancelPicker) if draggable => PressOutcome::TitleBar {
            cancels_picker: true,
        },
        None if draggable => PressOutcome::TitleBar {
            cancels_picker: false,
        },
        _ => PressOutcome::Click,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SecondaryPress {
    /// Cycle the attention silence through enabled, five minutes, and until
    /// enabled again.
    CycleAttentionSilence,
    /// Ask the chat row under the press what can be done to the whole
    /// conversation, and put an open row menu away when the press landed on no
    /// row at all.
    Chat,
    Wishlist(usize),
    TranscriptPicture(TranscriptInlayKey),
    PictureViewer,
    Handover(AgentModel),
}

/// Routes right-click to the target's context menu, except `AttentionBadge`, which is reachable
/// above all overlays, cycles silence state, and leaves any open menu intact.
pub(crate) const fn secondary_press_action(target: Option<ClickTarget>) -> SecondaryPress {
    match target {
        Some(ClickTarget::AttentionBadge) => SecondaryPress::CycleAttentionSilence,
        // A listed wishlist entry answers the secondary button the way a chat
        // row does, and the rest of the open panel puts that menu away.
        Some(ClickTarget::Wishlist(
            WishlistAction::Select(index) | WishlistAction::DeleteRow(index),
        )) => SecondaryPress::Wishlist(index),
        Some(ClickTarget::TranscriptPicture(key)) => SecondaryPress::TranscriptPicture(key),
        Some(ClickTarget::PictureViewerCard) => SecondaryPress::PictureViewer,
        Some(ClickTarget::HandTurn(model)) => SecondaryPress::Handover(model),
        _ => SecondaryPress::Chat,
    }
}

#[cfg(test)]
pub(crate) fn sidebar_target(
    position: (f64, f64),
    sidebar: i32,
    height: u32,
    first_visible: usize,
    visible: &[usize],
    archive_open: bool,
) -> Option<ClickTarget> {
    sidebar_target_for_usage(
        position,
        sidebar,
        height,
        first_visible,
        visible,
        archive_open,
        Backend::ACCOUNT_BACKED.len(),
    )
}
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn click_target(
    position: (f64, f64),
    sidebar: i32,
    width: u32,
    height: u32,
    first_visible: usize,
    visible: &[usize],
    archive_open: bool,
    picker_open: bool,
    form_open: bool,
) -> Option<ClickTarget> {
    click_target_for_usage(
        position,
        sidebar,
        width,
        height,
        first_visible,
        visible,
        archive_open,
        picker_open.then(PickerGrid::every_backend).as_ref(),
        form_open,
        Backend::ACCOUNT_BACKED.len(),
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn editing_and_typing_keys_repeat_while_committing_keys_do_not() {
        assert!(key_repeats(&key(Keysym::BackSpace, None)));
        assert!(key_repeats(&key(Keysym::Delete, None)));
        assert!(key_repeats(&key(Keysym::Left, None)));
        assert!(key_repeats(&key(Keysym::Page_Down, None)));
        assert!(!key_repeats(&key(Keysym::Home, None)));
        assert!(!key_repeats(&key(Keysym::End, None)));
        assert!(key_repeats(&key(Keysym::a, Some("a"))));
        assert!(key_repeats(&key(Keysym::space, Some(" "))));
        assert!(!key_repeats(&key(Keysym::Return, Some("\r"))));
        assert!(!key_repeats(&key(Keysym::KP_Enter, Some("\r"))));
        assert!(!key_repeats(&key(Keysym::Escape, Some("\u{1b}"))));
        assert!(!key_repeats(&key(Keysym::Shift_L, None)));
        assert!(!key_repeats(&key(Keysym::Control_L, None)));
        // Ctrl+A types a control character, which the message field discards,
        // so holding it must not repeat it either.
        assert!(!key_repeats(&key(Keysym::a, Some("\u{1}"))));
    }

    #[test]
    fn escape_gives_up_the_innermost_thing_the_window_holds_open() {
        let everything = EscapeState {
            chat_menu_open: true,
            picture_menu_open: true,
            handover_menu_open: true,
            account_menu_open: true,
            usage_menu_open: true,
            new_app_location_list_open: true,
            picker_pi_model_list_open: false,
            chat_settings_pi_model_list_open: false,
            changed_files_open: true,
            picture_viewer_open: true,
            picker_open: true,
            rename_open: true,
            manager_open: true,
            account_rename_open: true,
            settings_open: true,
            find_open: true,
            holds_selection: true,
        };
        assert_eq!(
            escape_outcome(everything),
            Some(EscapeOutcome::CloseChatMenu)
        );
        // A picture's menu is given up before the card it was opened over,
        // which stays for the reader to go on looking at.
        assert_eq!(
            escape_outcome(EscapeState {
                chat_menu_open: false,
                ..everything
            }),
            Some(EscapeOutcome::ClosePictureMenu)
        );
        assert_eq!(
            escape_outcome(EscapeState {
                chat_menu_open: false,
                picture_menu_open: false,
                ..everything
            }),
            Some(EscapeOutcome::CloseHandoverMenu)
        );
        assert_eq!(
            escape_outcome(EscapeState {
                chat_menu_open: false,
                picture_menu_open: false,
                handover_menu_open: false,
                ..everything
            }),
            Some(EscapeOutcome::CloseAccountMenu)
        );
        assert_eq!(
            escape_outcome(EscapeState {
                chat_menu_open: false,
                picture_menu_open: false,
                handover_menu_open: false,
                account_menu_open: false,
                ..everything
            }),
            Some(EscapeOutcome::CloseUsageMenu)
        );
        assert_eq!(
            escape_outcome(EscapeState {
                chat_menu_open: false,
                picture_menu_open: false,
                handover_menu_open: false,
                account_menu_open: false,
                usage_menu_open: false,
                ..everything
            }),
            Some(EscapeOutcome::CloseChangedFiles)
        );
        assert_eq!(
            escape_outcome(EscapeState {
                chat_menu_open: false,
                picture_menu_open: false,
                handover_menu_open: false,
                account_menu_open: false,
                usage_menu_open: false,
                changed_files_open: false,
                ..everything
            }),
            Some(EscapeOutcome::ClosePictureViewer)
        );
        // The New App card's location list is the card's own popup, so it
        // is given up before the card, which keeps everything written in it.
        let list_open = EscapeState {
            chat_menu_open: false,
            picture_menu_open: false,
            handover_menu_open: false,
            account_menu_open: false,
            usage_menu_open: false,
            changed_files_open: false,
            picture_viewer_open: false,
            ..everything
        };
        assert_eq!(
            escape_outcome(list_open),
            Some(EscapeOutcome::CloseNewAppLocations)
        );
        let cards_closed = EscapeState {
            new_app_location_list_open: false,
            ..list_open
        };
        assert_eq!(
            escape_outcome(cards_closed),
            Some(EscapeOutcome::ClosePicker)
        );
        assert_eq!(
            escape_outcome(EscapeState {
                picker_open: false,
                ..cards_closed
            }),
            Some(EscapeOutcome::CancelRename)
        );
        assert_eq!(
            escape_outcome(EscapeState {
                picker_open: false,
                rename_open: false,
                ..cards_closed
            }),
            Some(EscapeOutcome::LeaveMergeManager)
        );
        assert_eq!(
            escape_outcome(EscapeState {
                picker_open: false,
                rename_open: false,
                manager_open: false,
                ..cards_closed
            }),
            Some(EscapeOutcome::CancelAccountRename)
        );
        let panels_closed = EscapeState {
            picker_open: false,
            rename_open: false,
            manager_open: false,
            account_rename_open: false,
            ..cards_closed
        };
        assert_eq!(
            escape_outcome(panels_closed),
            Some(EscapeOutcome::LeaveSettings)
        );
        assert_eq!(
            escape_outcome(EscapeState {
                settings_open: false,
                ..panels_closed
            }),
            Some(EscapeOutcome::CloseFind)
        );
        assert_eq!(
            escape_outcome(EscapeState {
                settings_open: false,
                find_open: false,
                ..panels_closed
            }),
            Some(EscapeOutcome::ClearSelection)
        );
    }

    /// Escape stops at the outermost thing the window holds and never
    #[test]
    fn escape_closes_a_pi_model_dropdown_before_the_card_or_picker_it_hangs_under() {
        let picker_list = EscapeState {
            chat_menu_open: false,
            picture_menu_open: false,
            handover_menu_open: false,
            account_menu_open: false,
            usage_menu_open: false,
            new_app_location_list_open: false,
            picker_pi_model_list_open: true,
            chat_settings_pi_model_list_open: false,
            changed_files_open: false,
            picture_viewer_open: false,
            picker_open: true,
            rename_open: false,
            manager_open: false,
            account_rename_open: false,
            settings_open: false,
            find_open: false,
            holds_selection: false,
        };
        assert_eq!(
            escape_outcome(picker_list),
            Some(EscapeOutcome::ClosePickerPiModels)
        );
        assert_eq!(
            escape_outcome(EscapeState {
                picker_pi_model_list_open: false,
                ..picker_list
            }),
            Some(EscapeOutcome::ClosePicker)
        );
        let settings_list = EscapeState {
            picker_open: false,
            chat_settings_pi_model_list_open: true,
            account_menu_open: true,
            ..picker_list
        };
        assert_eq!(
            escape_outcome(settings_list),
            Some(EscapeOutcome::CloseChatSettingsPiModels)
        );
        assert_eq!(
            escape_outcome(EscapeState {
                chat_settings_pi_model_list_open: false,
                ..settings_list
            }),
            Some(EscapeOutcome::CloseAccountMenu)
        );
    }

    /// reaches the window itself: no repetition of it closes the Mutator,
    /// which is what the close control in the title bar is for.
    #[test]
    fn escape_does_nothing_once_the_window_holds_nothing_open() {
        let idle = EscapeState {
            chat_menu_open: false,
            picture_menu_open: false,
            handover_menu_open: false,
            account_menu_open: false,
            usage_menu_open: false,
            new_app_location_list_open: false,
            picker_pi_model_list_open: false,
            chat_settings_pi_model_list_open: false,
            changed_files_open: false,
            picture_viewer_open: false,
            picker_open: false,
            rename_open: false,
            manager_open: false,
            account_rename_open: false,
            settings_open: false,
            find_open: false,
            holds_selection: false,
        };
        assert_eq!(escape_outcome(idle), None);
        assert_eq!(escape_outcome(idle), None);
        // The Merge Manager view is a view, not the window: leaving it is
        // the whole of what Escape does there.
        assert_eq!(
            escape_outcome(EscapeState {
                manager_open: true,
                ..idle
            }),
            Some(EscapeOutcome::LeaveMergeManager)
        );
    }

    #[test]
    fn a_chat_row_being_renamed_is_where_the_caret_stands() {
        let renaming = CaretState {
            keyboard_focus: true,
            modal_consent_open: false,
            new_app_text_field: None,
            template_text_field: None,
            picker_open: false,
            rename_open: true,
            raised_card_open: false,
            settings_open: false,
            chat_open: true,
            manager_open: false,
        };
        assert!(a_field_holds_the_caret(renaming));
        assert!(
            !a_field_holds_the_caret(CaretState {
                keyboard_focus: false,
                ..renaming
            }),
            "a window nobody is typing into draws no caret at all"
        );
        assert!(
            !a_field_holds_the_caret(CaretState {
                modal_consent_open: true,
                ..renaming
            }),
            "a decision card is answered with a press and takes every field's caret"
        );
        assert!(
            !a_field_holds_the_caret(CaretState {
                raised_card_open: true,
                ..renaming
            }),
            "a window-control request raised mid-rename takes the keyboard, and the caret goes with it"
        );
    }

    #[test]
    fn the_caret_stands_in_whichever_field_the_keyboard_is_in() {
        let conversation = CaretState {
            keyboard_focus: true,
            modal_consent_open: false,
            new_app_text_field: None,
            template_text_field: None,
            picker_open: false,
            rename_open: false,
            raised_card_open: false,
            settings_open: false,
            chat_open: true,
            manager_open: false,
        };
        assert!(a_field_holds_the_caret(conversation), "the message field");
        assert!(
            !a_field_holds_the_caret(CaretState {
                chat_open: false,
                ..conversation
            }),
            "a window showing no conversation has no message field to write in"
        );
        assert!(
            !a_field_holds_the_caret(CaretState {
                manager_open: true,
                ..conversation
            }),
            "the merge manager stands over that field"
        );
        assert!(
            a_field_holds_the_caret(CaretState {
                settings_open: true,
                chat_open: false,
                ..conversation
            }),
            "the settings panel writes in fields of its own"
        );
        assert!(
            !a_field_holds_the_caret(CaretState {
                picker_open: true,
                ..conversation
            }),
            "a backend is chosen from the picker, never written into it"
        );
        for card in [
            CaretState {
                new_app_text_field: Some(true),
                picker_open: true,
                ..conversation
            },
            CaretState {
                template_text_field: Some(true),
                ..conversation
            },
        ] {
            assert!(a_field_holds_the_caret(card));
        }
        assert!(!a_field_holds_the_caret(CaretState {
            new_app_text_field: Some(false),
            picker_open: true,
            ..conversation
        }));
        assert!(!a_field_holds_the_caret(CaretState {
            template_text_field: Some(false),
            ..conversation
        }));
    }

    #[test]
    fn a_held_key_owes_one_repetition_after_the_delay_and_then_one_an_interval() {
        let schedule = schedule();
        assert_eq!(schedule.interval, Duration::from_millis(40));
        assert_eq!(repetitions_owed(schedule, Duration::ZERO), 0);
        assert_eq!(repetitions_owed(schedule, Duration::from_millis(599)), 0);
        assert_eq!(repetitions_owed(schedule, Duration::from_millis(600)), 1);
        assert_eq!(repetitions_owed(schedule, Duration::from_millis(639)), 1);
        assert_eq!(repetitions_owed(schedule, Duration::from_millis(640)), 2);
        // A key held a second past the delay has repeated at the announced
        // rate, whatever the loop managed to draw in between.
        assert_eq!(repetitions_owed(schedule, Duration::from_millis(1600)), 26);
    }

    #[test]
    fn only_real_vertical_scroll_moves_the_sidebar() {
        assert_eq!(
            scroll_rows(0, 0.0, true),
            0,
            "a gesture ending must not scroll"
        );
        assert_eq!(
            scroll_rows(0, 0.0, false),
            0,
            "a horizontal-only frame still carries a zero vertical axis"
        );
        assert_eq!(scroll_rows(0, 12.5, false), 1);
        assert_eq!(scroll_rows(0, -12.5, false), -1);
        assert_eq!(scroll_rows(-2, -30.0, false), -2, "discrete steps win");
    }

    #[test]
    fn a_held_title_bar_becomes_a_move_only_once_the_press_travels() {
        let pressed = (400.0, 30.0);
        assert!(
            !title_bar_press_travels(pressed, (400.0, 30.0)),
            "a press that has not moved is still the click it looks like"
        );
        assert!(!title_bar_press_travels(
            pressed,
            (400.0 + TITLE_BAR_MOVE_THRESHOLD - 0.5, 30.0)
        ));
        assert!(title_bar_press_travels(
            pressed,
            (400.0, 30.0 - TITLE_BAR_MOVE_THRESHOLD)
        ));
        assert!(
            !title_bar_press_travels(pressed, (400.0, f64::INFINITY)),
            "a position that is no position is no travel"
        );
        // Double-click wobble tolerance must stay strictly below `TITLE_BAR_MOVE_THRESHOLD` so the
        // first press cannot drag the window away before the second press maximizes it.
        const {
            assert!(
                DOUBLE_CLICK_DISTANCE < TITLE_BAR_MOVE_THRESHOLD,
                "every travel a double click tolerates must stay under the move threshold"
            );
        }
    }

    #[test]
    fn a_press_on_every_kind_of_link_follows_it_instead_of_moving_the_window() {
        for kind in [
            markdown::LinkKind::Source,
            markdown::LinkKind::Chat,
            markdown::LinkKind::Wishlist,
            markdown::LinkKind::Web,
        ] {
            assert_eq!(
                press_outcome(Some(ClickTarget::TranscriptLink(kind)), true),
                PressOutcome::Click
            );
        }
    }

    #[test]
    fn alt_and_an_arrow_walk_the_chats_in_the_order_the_sidebar_draws_them() {
        // The drawn list is neither every chat nor the order they are held
        // in: position 2 is filtered out of it and the rest are arranged.
        let listed = [4, 0, 3, 1];
        assert_eq!(
            stepped_chat_selection(&listed, 0, true),
            Some(3),
            "Down opens the chat drawn under the open one, not the next position"
        );
        assert_eq!(
            stepped_chat_selection(&listed, 0, false),
            Some(4),
            "and Up the one drawn over it"
        );
        assert_eq!(
            stepped_chat_selection(&listed, 4, false),
            None,
            "the first row holds against the press that would leave the list"
        );
        assert_eq!(
            stepped_chat_selection(&listed, 1, true),
            None,
            "and so does the last"
        );
        assert_eq!(
            stepped_chat_selection(&listed, 2, true),
            Some(4),
            "a chat open under the other view is walked into the drawn list"
        );
        assert_eq!(
            stepped_chat_selection(&listed, 2, false),
            Some(1),
            "at whichever end the press comes from"
        );
        assert_eq!(
            stepped_chat_selection(&[7], 7, true),
            None,
            "the only chat listed is the one already open however often it is asked for"
        );
        assert_eq!(
            stepped_chat_selection(&[], 0, false),
            None,
            "and an empty list has nothing to open"
        );
    }

    #[test]
    fn selecting_the_active_chat_closes_the_merge_manager() {
        assert!(chat_selection_changes_view(Some(1), true, 1, 2));
        assert!(chat_selection_changes_view(Some(1), false, 0, 2));
        assert!(!chat_selection_changes_view(Some(1), false, 1, 2));
        assert!(!chat_selection_changes_view(Some(1), true, 2, 2));
    }

    #[test]
    fn the_open_merge_manager_takes_the_highlight_from_the_active_chat() {
        assert!(chat_row_highlighted(Some(1), false, 1));
        assert!(!chat_row_highlighted(Some(1), true, 1));
        assert!(!chat_row_highlighted(Some(1), false, 0));
        assert!(!chat_row_highlighted(None, false, 0));
    }

    #[test]
    fn the_title_bar_keeps_its_gesture_while_it_also_cancels_the_picker() {
        assert_eq!(
            press_outcome(Some(ClickTarget::CancelPicker), true),
            PressOutcome::TitleBar {
                cancels_picker: true
            }
        );
        assert_eq!(
            press_outcome(None, true),
            PressOutcome::TitleBar {
                cancels_picker: false
            }
        );
        assert_eq!(
            press_outcome(Some(ClickTarget::CancelPicker), false),
            PressOutcome::Click,
            "cancelling anywhere below the header band is just the click it is"
        );
        assert_eq!(
            press_outcome(None, false),
            PressOutcome::Click,
            "a press the picker's card swallows starts nothing"
        );
        assert_eq!(
            press_outcome(Some(ClickTarget::WindowControl(WindowControl::Close)), true),
            PressOutcome::Click,
            "the window controls stand in the header band and keep their press"
        );
    }

    #[test]
    fn stale_key_repeat_debt_is_coalesced_to_one_bounded_ui_burst() {
        assert_eq!(
            u32::MAX - coalesced_repeat_start(0, u32::MAX),
            MAX_KEY_REPEATS_PER_TURN
        );
        assert_eq!(coalesced_repeat_start(7, 9), 7);
        assert_eq!(
            coalesced_repeat_start(7, 100),
            100 - MAX_KEY_REPEATS_PER_TURN
        );
    }
}
