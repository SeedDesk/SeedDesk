use super::accessibility::answers_a_marked_card;
use super::chat_catalog::unlisted_chat;
use super::navigation::working_list_places;
use super::pi_models::PiModelPlace;
use super::*;
use crate::clamped_sidebar_width;
use crate::themed_text;

/// Determines chat-row drag mode dynamically by pointer zone (sidebar reorders, content column
/// links). Once a press leaves click distance it never reverts to a click, and non-finite
/// coordinates end the gesture.
pub(crate) fn chat_drag_action(
    action: ChatDragAction,
    pressed: (f64, f64),
    pointer: (f64, f64),
    sidebar: i32,
) -> ChatDragAction {
    let (dx, dy) = (pointer.0 - pressed.0, pointer.1 - pressed.1);
    if action == ChatDragAction::Cancelled || !dx.is_finite() || !dy.is_finite() {
        return ChatDragAction::Cancelled;
    }
    if action == ChatDragAction::Pending && dx.abs().max(dy.abs()) < CHAT_DRAG_THRESHOLD {
        ChatDragAction::Pending
    } else if pointer.0 < f64::from(sidebar) {
        ChatDragAction::Reorder
    } else {
        ChatDragAction::Link
    }
}

/// Clamps the stack grab offset above `grip` as the stack hits `chat_list_top`, letting a stack
/// that started above the pointer catch up to the row's original `grip`.
pub(crate) fn chat_stack_grab(grab: f64, grip: f64, pointer: f64, maintainer: bool) -> f64 {
    let room = pointer - f64::from(chat_list_top(maintainer));
    if room < grab {
        room.max(grip)
    } else {
        grab
    }
}

pub(crate) fn chat_drag_scroll_interval(overshoot: f64, stride: f64) -> Option<Duration> {
    if overshoot >= stride {
        Some(CHAT_DRAG_FAST_SCROLL_INTERVAL)
    } else if overshoot > 0.0 {
        Some(CHAT_DRAG_SCROLL_INTERVAL)
    } else {
        None
    }
}

pub(crate) fn chat_drop_settled(elapsed: Duration) -> f64 {
    let share = (elapsed.as_secs_f64() / CHAT_DROP_SETTLE.as_secs_f64()).clamp(0.0, 1.0);
    1.0 - (1.0 - share).powi(3)
}

/// The visible content column a dropped file or carried chat may address.
/// Panels and modal layers are stateful exclusions handled by the caller;
/// this pure edge check keeps both drop paths on identical geometry.
pub(crate) fn conversation_drop_area_contains(
    position: (f64, f64),
    sidebar: i32,
    width: u32,
    height: u32,
) -> bool {
    let (x, y) = position;
    x.is_finite()
        && y.is_finite()
        && x >= f64::from(sidebar)
        && x < f64::from(width)
        && y >= f64::from(header_height(sidebar, width))
        && y < f64::from(height)
}

/// The draft a chat carried out of the sidebar is linked in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChatLinkDrop {
    Chat(usize),
    /// The one field that writes to every chat shown side by side.
    SelectedChats,
}

impl Mutator {
    /// Dispatches a primary gesture to `target`; `double` selects a word in text fields on press.
    /// Ordinary buttons are dispatched on release and ignore `double`.
    pub(crate) fn handle_pointer_target(
        &mut self,
        position: (f64, f64),
        target: Option<ClickTarget>,
        double: bool,
    ) {
        let _appearance = self.card_appearance();
        if let Some(target) = target {
            debug_assert!(
                !answers_a_marked_card(target) || self.shows_host_card(),
                "{target:?} answers a card the window did not declare to the desktop: count that card in `shows_host_card`"
            );
            if !self.header_allows(target)
                || (answers_a_marked_card(target) && !self.card_presented())
            {
                return;
            }
        }
        self.models_changed();
        self.readiness.drafts = true;
        self.drain_international_input();
        self.cancel_local_composition();
        if self.settings_open
            && self.settings.page == SettingsPage::General
            && !matches!(
                target,
                Some(
                    ClickTarget::SettingsPathField
                        | ClickTarget::SettingsAddMount
                        | ClickTarget::Scrollbar(_)
                )
            )
        {
            self.settings.general_path_focused = false;
        }

        self.header_panel_press(target);
        if !matches!(
            target,
            Some(ClickTarget::RestartSeedDesk | ClickTarget::BlockedRestart)
        ) {
            self.cancel_restart_confirmation();
        }
        if !matches!(
            target,
            Some(ClickTarget::CandidateAdvisory | ClickTarget::CandidateAdvisoryCard)
        ) && self.candidate_advisory_open
        {
            self.candidate_advisory_open = false;
            self.frames.invalidate();
        }
        // Keep worktree path selection alive for clipboard shortcuts; clear it only on the next
        // pointer gesture outside OpenWorktree.
        if !matches!(target, Some(ClickTarget::OpenWorktree))
            && self.worktree_path_selection.take().is_some()
        {
            self.frames.invalidate();
        }
        if self.template_dialog.is_some()
            && !matches!(
                target,
                Some(
                    ClickTarget::PointAtWidget
                        | ClickTarget::RestartSeedDesk
                        | ClickTarget::BlockedRestart
                        | ClickTarget::WindowControl(_)
                        | ClickTarget::AttentionBadge
                        | ClickTarget::SidebarDivider
                        | ClickTarget::Scrollbar(ScrollBand::ChatList)
                        | ClickTarget::Scrollbar(ScrollBand::TemplateMessage)
                        | ClickTarget::TemplateNameField
                        | ClickTarget::TemplateDialogCard
                        | ClickTarget::SaveTemplate
                        | ClickTarget::UseTemplate(_)
                        | ClickTarget::DeleteTemplate(_)
                        | ClickTarget::CloseTemplateDialog
                        | ClickTarget::DismissTemplateDialog
                        | ClickTarget::TemplateMessageField
                )
            )
        {
            self.close_template_dialog();
        }
        if let Some(rename) = &self.rename {
            // During rename, clicks on the row's hover-control band must place the caret instead of
            // archiving, because the rename field's text runs beneath that band.
            if matches!(
                target,
                Some(
                    ClickTarget::Chat(index)
                    | ClickTarget::ArchiveChat(index)
                    | ClickTarget::UnarchiveChat(index)
                ) if index == rename.index
            ) {
                self.click_rename_field(position.0, double);
                return;
            }
            // Return early so the click doesn't open a panel that discards the unsaved rename.
            self.commit_chat_rename();
            return;
        }
        if self.settings.account_rename().is_some() {
            match target {
                Some(ClickTarget::SettingsAccountName(provider, index))
                    if self.click_account_name_field(provider, index, position, double) =>
                {
                    return
                }
                // The Rename control saves the open field itself, and says
                // so, so the press is left to it.
                Some(ClickTarget::SettingsAccount(_, crate::AccountAction::Rename(_))) => {}
                _ => self.keep_account_rename(),
            }
        }
        if !matches!(
            target,
            Some(ClickTarget::SettingsAccount(
                _,
                crate::AccountAction::Remove(_)
                    | crate::AccountAction::UseLimitReset(_)
                    | crate::AccountAction::UseCliLogin
            ))
        ) {
            self.cancel_account_removal();
        }
        match target {
            // Question choices are also selectable text: start text selection on press and treat a
            // release with no sweep as choosing `choice`.
            Some(ClickTarget::Question(QuestionControl::Choice(choice))) => {
                self.begin_question_text_selection(position, Some(choice));
            }
            Some(ClickTarget::Question(QuestionControl::Inert))
                if self.question_sheet_at(position) =>
            {
                self.begin_question_text_selection(position, None);
            }
            Some(ClickTarget::Question(control)) => self.act_on_question(control),
            Some(ClickTarget::PointAtWidget) => self.start_widget_pick(),
            Some(ClickTarget::HeaderActions) => self.toggle_header_panel(),
            Some(ClickTarget::HeaderActionsPanel) => {}
            Some(ClickTarget::TakeOver) => self.press_take_over(),
            Some(ClickTarget::TakeoverControl(action)) => self.press_takeover_action(action),
            Some(ClickTarget::RestartSeedDesk) => self.press_restart_control(),
            Some(ClickTarget::ReviewDiagnostic) => self.review_active_diagnostic(),
            Some(ClickTarget::ShareDiagnostic) => self.share_active_diagnostic(),
            Some(ClickTarget::DenyDiagnostic) => self.deny_active_diagnostic(),
            Some(ClickTarget::StartSoak) => self.start_active_soak(),
            Some(ClickTarget::DenySoak) => self.deny_active_soak(),
            Some(ClickTarget::OpenFlakeGate) => self.open_flake_gate(),
            Some(ClickTarget::CloseFlakeGate) => self.close_flake_gate(),
            Some(ClickTarget::FlakeSignOff(check)) => {
                self.begin_flake_sign_off(Some(check), FlakeSignOffScope::Tests)
            }
            Some(ClickTarget::FlakeSignOffAll) => {
                self.begin_flake_sign_off(None, FlakeSignOffScope::Tests)
            }
            Some(ClickTarget::FlakeSignOffOnePass) => {
                self.begin_flake_sign_off(None, FlakeSignOffScope::OnePass)
            }
            Some(ClickTarget::ConfirmFlakeSignOff) => self.confirm_flake_sign_off(),
            Some(ClickTarget::CancelFlakeSignOff) => self.cancel_flake_sign_off(),
            Some(ClickTarget::FlakeGateCard | ClickTarget::FlakeSignOffCard) => {}
            Some(ClickTarget::CreatePreparedChat) => self.create_active_prepared_chat(),
            Some(ClickTarget::CancelPreparedChat) => self.cancel_active_prepared_chat(),
            Some(ClickTarget::ChatMenu(item)) => self.act_on_chat_menu(item),
            Some(ClickTarget::CloseChatMenu) => self.close_chat_menu(),
            Some(ClickTarget::PictureMenu(item)) => self.act_on_picture_menu(item),
            Some(ClickTarget::ClosePictureMenu) => self.close_picture_menu(),
            Some(ClickTarget::HandoverMenu(item)) => self.act_on_handover_menu(item),
            Some(ClickTarget::CloseHandoverMenu) => self.close_handover_menu(),
            Some(ClickTarget::TextMenu(item)) => self.act_on_text_menu(item),
            Some(ClickTarget::CloseTextMenu) => {
                self.close_text_menu();
            }
            Some(ClickTarget::UsageMenu(item)) => self.act_on_usage_menu(item),
            Some(ClickTarget::CloseUsageMenu) => self.close_usage_menu(),
            Some(ClickTarget::AccountMenu(item)) => self.act_on_account_menu(item),
            Some(ClickTarget::CloseAccountMenu) => self.close_account_menu(),
            Some(ClickTarget::ChatSettings) => self.open_chat_settings_menu(),
            Some(ClickTarget::SubagentLimitChoice(choice)) => self.choose_subagent_limit(choice),
            Some(ClickTarget::CoordinatorSwitch) => self.press_coordinator_switch(),
            Some(ClickTarget::InheritSubagentLimits) => self.press_inherit_subagent_limits(),
            Some(ClickTarget::KeepGoingSwitch) => self.press_keep_going_switch(),
            Some(ClickTarget::ChangeKeepGoingGoal) => self.press_change_keep_going_goal(),
            Some(ClickTarget::AddChatPath) => self.press_add_chat_path(),
            Some(ClickTarget::ChatPathAccess(index)) => self.press_chat_path_access(index),
            Some(ClickTarget::RemoveChatPath(index)) => self.press_remove_chat_path(index),
            Some(ClickTarget::KeepGoing(control)) => {
                self.press_keep_going(control, position, double);
            }
            Some(ClickTarget::CoordinatorModel(choice)) => self.press_coordinator_model(choice),
            Some(ClickTarget::PiModelToggle) => {
                self.toggle_pi_model_list(PiModelPlace::ChatSettings);
            }
            Some(ClickTarget::PiModelChoice(row)) => {
                self.choose_pi_model(PiModelPlace::ChatSettings, row);
            }
            Some(ClickTarget::CloseChatSettingsPiModels) => {
                self.close_pi_model_list(PiModelPlace::ChatSettings);
            }
            Some(ClickTarget::PickerPiModelToggle) => {
                self.toggle_pi_model_list(PiModelPlace::Picker);
            }
            Some(ClickTarget::PickerPiModelChoice(row)) => {
                self.choose_pi_model(PiModelPlace::Picker, row);
            }
            Some(ClickTarget::ClosePickerPiModels) => {
                self.close_pi_model_list(PiModelPlace::Picker);
            }
            Some(ClickTarget::ChatSettingsCard) => {}
            Some(ClickTarget::CloseChatSettingsMenu) => self.close_chat_settings_menu(),
            Some(ClickTarget::NewChat) => self.open_picker(),
            Some(ClickTarget::SetUpProvider) => self.open_provider_setup(),
            Some(ClickTarget::NewApp) => self.open_new_app_picker(),
            Some(ClickTarget::ReviewPrButton) => self.open_review_pr_dialog(),
            Some(ClickTarget::ReviewPr(control)) => self.press_review_pr(control),
            Some(ClickTarget::QuarantineDetails) => self.toggle_quarantine_details(),
            Some(ClickTarget::QuarantineApprove) => self.press_quarantine_approve(),
            Some(ClickTarget::HarnessWishlist) => self.open_wishlist(),
            Some(ClickTarget::FlakeHuntRow) => self.open_flake_hunt(),
            Some(ClickTarget::FlakeHunt(action)) => self.act_on_flake_hunt(action),
            Some(ClickTarget::ReleaseGate(action)) => self.act_on_release_gate(action),
            Some(ClickTarget::ReleaseGateRow) => self.open_release_gate(),
            Some(ClickTarget::TestJobs) => self.open_test_jobs(),
            Some(ClickTarget::TestJobsAction(action)) => self.act_on_test_jobs(action),
            Some(ClickTarget::ChatSearch(action)) => self.act_on_chat_search(action),
            Some(ClickTarget::Wishlist(action)) => self.act_on_wishlist(action),
            Some(ClickTarget::WishlistText) => self.begin_wishlist_selection(position),
            Some(ClickTarget::WishlistMenu(item)) => self.act_on_wishlist_menu(item),
            Some(ClickTarget::CloseWishlistMenu) => self.close_wishlist_menu(),
            Some(ClickTarget::MergeManager) => self.select_merge_manager(),
            Some(ClickTarget::ManagerEvent(row)) => self.open_manager_event(row),
            Some(ClickTarget::ShowUnexpectedRepairDiff) => self.open_pending_repair_diff(),
            Some(ClickTarget::AcceptUnexpectedRepair) => self.accept_pending_repair_decision(),
            Some(ClickTarget::OpenMergeRepairChat) => self.open_merge_repair_chat(),
            Some(ClickTarget::ApproveDependencyRelease(index)) => {
                self.approve_dependency_release(index);
            }
            Some(ClickTarget::DeclineDependencyLanding) => self.decline_dependency_landing(),
            Some(ClickTarget::StopManagerValidation) => self.stop_manager_validation(),
            Some(ClickTarget::CloseManagerEvent) => {
                self.close_manager_event();
            }
            Some(ClickTarget::ManagerEntryText) => self.begin_manager_entry_selection(position),
            Some(ClickTarget::SettingsAddMount) => self.add_settings_mount(),
            Some(ClickTarget::SettingsRemoveMount(index)) => self.remove_settings_mount(index),
            Some(ClickTarget::SettingsPathField) => {
                self.click_settings_path_field(position.0, double);
            }
            Some(ClickTarget::SettingsMountPaths) => self.begin_settings_mount_selection(position),
            Some(ClickTarget::SettingsGeneralPage) => {
                self.select_settings_page(SettingsPage::General);
            }
            Some(ClickTarget::SettingsProvidersPage) => {
                self.select_settings_page(SettingsPage::Providers)
            }
            Some(ClickTarget::SettingsProvider(backend)) => self.toggle_provider(backend),
            Some(ClickTarget::SettingsProviderPath(backend)) => {
                self.edit_provider_path(backend);
                self.click_settings_path_field(position.0, double);
            }
            Some(ClickTarget::SettingsSaveProviderPath(_)) => self.save_provider_path(),
            Some(ClickTarget::SettingsGitIdentityField(field)) => {
                self.focus_git_identity_field(field);
                self.click_settings_path_field(position.0, double);
            }
            Some(ClickTarget::SettingsSaveGitIdentity) => self.save_git_identity(),
            Some(ClickTarget::SettingsUsagePolling(backend)) => self.toggle_usage_polling(backend),
            Some(ClickTarget::SettingsAccount(provider, action)) => {
                self.account_action(provider, action);
            }
            Some(ClickTarget::SettingsAccountName(provider, index)) => {
                if !self.click_account_name_field(provider, index, position, double) {
                    self.begin_account_rename(provider, index);
                }
            }
            Some(ClickTarget::SettingsAccountCode(_)) => {
                self.click_sign_in_code_field(position, double);
            }
            Some(ClickTarget::BlockedAddAccount(_)) => {}
            Some(ClickTarget::SettingsProviderPageLink(index)) => {
                self.open_provider_page_link(index);
            }
            Some(ClickTarget::SettingsStoragePage) => {
                self.select_settings_page(SettingsPage::Storage);
            }
            Some(ClickTarget::SettingsBackupPage) => {
                self.select_settings_page(SettingsPage::Backup);
            }
            Some(ClickTarget::SettingsStartBackup) => self.start_backup(),
            Some(ClickTarget::OpenRecoveryRecord(index)) => self.open_recovery_record(index),
            Some(ClickTarget::DiscardRecoveryRecord(index)) => self.discard_recovery_record(index),
            Some(ClickTarget::SettingsShowBackup) => self.show_backup_in_file_explorer(),
            Some(ClickTarget::SettingsAddStorage) => self.add_settings_worktree_storage(),
            Some(ClickTarget::SettingsRemoveStorage(index)) => {
                self.remove_settings_worktree_storage(index);
            }
            Some(ClickTarget::SettingsStoragePathField) => {
                self.click_settings_path_field(position.0, double);
            }
            Some(ClickTarget::SettingsServer(control)) => {
                self.press_server_control(control, position, double);
            }
            Some(ClickTarget::SettingsCpuTarget) => self.begin_cpu_target_drag(position),
            Some(ClickTarget::SettingsCpuTargetDefault) => self.use_default_cpu_target(),
            Some(ClickTarget::SettingsSwitch(id)) => self.toggle_general_switch(id),
            Some(ClickTarget::SettingsStep(id, direction)) => {
                self.step_general_setting(id, direction);
            }
            Some(ClickTarget::ArchiveToggle) => self.toggle_archive_view(),
            Some(ClickTarget::ArchiveWorkspaceFilter) => {
                self.toggle_archive_workspace_filter();
            }
            Some(ClickTarget::ArchiveChat(index)) => self.press_archive_control(index),
            Some(ClickTarget::UnarchiveChat(index)) => self.set_chat_archived(index, false),
            Some(ClickTarget::ConfirmArchive) => self.confirm_archive_confirmation(),
            Some(ClickTarget::AllowPathWriting) => self.allow_path_writing(),
            Some(ClickTarget::DeclineWindowQuestion | ClickTarget::DismissWindowQuestion) => {
                self.decline_window_question();
            }
            Some(ClickTarget::WindowQuestionCard) => {}
            // A press on a chat row is not resolved yet: it may still be the
            // start of a drag that moves a working chat through the list.
            // The leading column of a row with chats under it folds them away
            // or shows them again, at once, as the row's archive control acts.
            Some(ClickTarget::Chat(index)) if self.chat_tree_toggle_at(index, position) => {
                let collapsed = self.chats[index].chat.subtree_collapsed;
                self.set_chat_subtree_collapsed(index, !collapsed);
            }
            Some(ClickTarget::Chat(index)) => self.begin_chat_row_drag(index, position),
            Some(ClickTarget::ChooseAgent(model)) => {
                self.choose_agent(PickerChoice::Single(model));
            }
            Some(ClickTarget::ChooseMixed) => self.choose_agent(PickerChoice::Mixed),
            Some(ClickTarget::NewAppTitleField) => {
                self.click_new_app_field(NewAppField::Title, position, double);
            }
            Some(ClickTarget::NewAppDescriptionField) => {
                self.click_new_app_field(NewAppField::Description, position, double);
            }
            Some(ClickTarget::NewAppLocation) => self.toggle_new_app_location_list(),
            Some(ClickTarget::NewAppLocationItem(index)) => self.choose_new_app_location(index),
            Some(ClickTarget::CloseNewAppLocations) => self.close_new_app_location_list(),
            Some(ClickTarget::NewAppInteractive) => self.toggle_new_app_interactive(),
            Some(ClickTarget::CreateApp) => self.create_app_chat(),
            Some(ClickTarget::CancelPicker) => self.close_picker(),
            Some(ClickTarget::SaveFirstMessageAsTemplate) => self.begin_template_naming(),
            Some(ClickTarget::OpenTemplatePicker) => self.open_template_picker(),
            Some(ClickTarget::TemplateNameField) => {
                self.click_template_name_field(position.0, double);
            }
            Some(ClickTarget::TemplateDialogCard) => self.end_template_message_writing(),
            Some(ClickTarget::TemplateMessageField) => {
                self.click_template_message(position, double);
            }
            Some(ClickTarget::SaveTemplate) => self.save_named_template(),
            Some(ClickTarget::RetryTemplateMessage) => self.retry_template_message_saves(),
            Some(ClickTarget::UseTemplate(index)) => self.use_template(index),
            Some(ClickTarget::DeleteTemplate(index)) => self.delete_template(index),
            Some(ClickTarget::CloseTemplateDialog) => self.close_template_dialog(),
            Some(ClickTarget::DismissTemplateDialog) => self.close_template_dialog(),
            Some(ClickTarget::HandTurn(model)) => self.hand_turn_to_model(model),
            Some(ClickTarget::PreparedFleet(PreparedControl::Step { line, step })) => {
                self.step_prepared_fleet(line, step);
            }
            Some(ClickTarget::PreparedFleet(PreparedControl::Start)) => {
                self.start_prepared_opening();
            }
            Some(ClickTarget::PreparedFleet(PreparedControl::AddModel)) => {
                self.open_fleet_picker();
            }
            Some(ClickTarget::PreparedFleet(PreparedControl::Account { line })) => {
                self.open_account_menu(line);
            }
            Some(ClickTarget::PlanCardFold) => self.toggle_plan_card(),
            // A row of the card is text a press sweeps as well as what a
            // click acts on, settled on release like a changed-file row.
            Some(target @ (ClickTarget::PlanCardRow(_) | ClickTarget::PlanCardChat(_))) => {
                let press = self.plan_card_press_of(target);
                self.begin_plan_card_selection(position, press);
            }
            Some(ClickTarget::PlanCardText) => self.begin_plan_card_selection(position, None),
            Some(ClickTarget::PlanView(control)) => self.press_plan_view(control, position),
            Some(ClickTarget::ToggleProviderActivity(block)) => {
                if let Some(index) = self.active_chat {
                    // Anchor viewport before toggling so reflow doesn't jump away from the clicked
                    // control.
                    let held = {
                        let entry = &self.chats[index];
                        let chat = &entry.chat;
                        let width = self.transcript_width();
                        let height = self.question_transcript_height();
                        let layout = layout_transcript(
                            &self.font,
                            chat,
                            self.sidebar_width,
                            width,
                            height,
                            self.transcript_top(),
                            self.thinking_step.is_some(),
                            chat_background_tasks_block(entry),
                            self.field_rows(),
                            self.scale,
                        );
                        layout.held_at(layout.offset_from_top(chat.scroll))
                    };
                    self.chats[index].chat.toggle_provider_activity_block(block);
                    self.chats[index].chat.invalidate_layout();
                    self.chats[index].chat.scroll = held;
                    self.chats[index].chat.selection = None;
                    self.frames.invalidate();
                }
            }
            Some(ClickTarget::Candidate(CandidateAction::Try)) => self.try_active_candidate(),
            Some(ClickTarget::Candidate(CandidateAction::Approve)) => {
                self.approve_active_candidate()
            }
            Some(ClickTarget::Candidate(CandidateAction::MergeDocumentation)) => {
                self.merge_documentation_candidate()
            }
            Some(ClickTarget::Candidate(CandidateAction::MergeUnreviewed)) => {
                self.merge_unreviewed_candidate()
            }
            Some(ClickTarget::Candidate(CandidateAction::UseAsMergeRepair)) => {
                self.use_active_merge_repair()
            }
            Some(ClickTarget::Candidate(CandidateAction::CancelMerge)) => {
                self.cancel_active_queued_merge()
            }
            Some(ClickTarget::Candidate(CandidateAction::MergeSubmitted)) => {
                self.merge_active_kept_submission()
            }
            Some(ClickTarget::CandidateAdvisory) => {
                self.candidate_advisory_open = !self.candidate_advisory_open;
                self.frames.invalidate();
            }
            Some(ClickTarget::CandidateAdvisoryCard) => {}
            // The disabled control owns the press precisely so neither Try
            // nor the title bar underneath it does anything.
            Some(ClickTarget::BlockedTry | ClickTarget::BlockedRestart) => {}
            Some(ClickTarget::StopAgent) => self.stop_active_agent(),
            Some(ClickTarget::StopBackgroundTasks) => self.stop_background_tasks_of_active_chat(),
            Some(ClickTarget::VmControl) => self.press_active_vm_control(),
            Some(ClickTarget::OpenWorktree) => {
                self.begin_worktree_path_selection(position);
            }
            Some(ClickTarget::OpenChangedFiles) => {
                if self.changed_files_open() {
                    self.close_changed_files();
                } else {
                    self.open_changed_files();
                }
            }
            Some(ClickTarget::ChangedFile(file)) => {
                self.begin_changed_files_selection(position, Some(file));
            }
            Some(ClickTarget::ChangedFilesText) => {
                self.begin_changed_files_selection(position, None);
            }
            Some(ClickTarget::CloseChangedFiles) => self.close_changed_files(),
            Some(ClickTarget::WatchVm) => self.open_vm_screen_window(),
            // A press on the picture is caught here so it does not fall
            // through to whatever the card covers, and it does nothing else.
            Some(ClickTarget::PictureViewerCard) => {}
            Some(ClickTarget::ClosePictureViewer) => self.close_picture_viewer(),
            Some(ClickTarget::AttentionBadge) => self.cycle_attention_chat(),
            Some(ClickTarget::WindowControl(WindowControl::Minimize)) => self.minimize_window(),
            Some(ClickTarget::WindowControl(WindowControl::Maximize)) => self.toggle_maximized(),
            Some(ClickTarget::WindowControl(WindowControl::Close)) => self.close_window(),
            Some(ClickTarget::MessageField) => self.click_message_field(position, double),
            Some(ClickTarget::TranscriptLink(_)) => self.open_transcript_link(position),
            Some(ClickTarget::OpenMessage(block)) => self.open_transcript_message(block),
            Some(ClickTarget::ChatPane(index)) => self.open_pane_chat(index),
            Some(ClickTarget::PaneOpenMessage { chat, block }) => {
                self.open_pane_message(chat, block)
            }
            Some(ClickTarget::PaneBody) => {}
            Some(ClickTarget::DeleteQueued(block)) => self.delete_queued_message(block),
            Some(ClickTarget::EditPrepared(block)) => self.edit_prepared_message(block),
            Some(ClickTarget::DeletePrepared(block)) => self.delete_prepared_message(block),
            Some(ClickTarget::TranscriptPicture(key)) => self.open_transcript_picture(key),
            Some(ClickTarget::TranscriptCode(code)) => {
                if code.control {
                    self.copy_transcript_code(position);
                } else if !code.bar {
                    self.begin_transcript_selection(position, double);
                }
            }
            Some(ClickTarget::TranscriptJump(end)) => self.jump_transcript(end),
            Some(ClickTarget::TranscriptMark(block)) => self.show_transcript_message(block),
            Some(ClickTarget::FindField) => self.click_find_field(position.0, double),
            Some(ClickTarget::FindControl(FindControl::Previous)) => self.step_find(false),
            Some(ClickTarget::FindControl(FindControl::Next)) => self.step_find(true),
            Some(ClickTarget::FindControl(FindControl::Close)) => self.close_find(),
            Some(ClickTarget::Transcript | ClickTarget::TranscriptInlay(_)) => {
                self.begin_transcript_selection(position, double)
            }
            Some(ClickTarget::Scrollbar(band)) => self.press_scrollbar(band, position),
            Some(ClickTarget::SidebarDivider) => self.press_sidebar_divider(position),
            Some(ClickTarget::MessageFieldEdge) => self.press_message_field_edge(position),
            None => {}
        }
    }

    pub(super) fn click_chat_row(&mut self, index: usize) {
        // Handle Ctrl/Shift selection before rename so modified clicks on an active row never
        // trigger rename.
        let press = ChatRowPress::from_modifiers(self.modifiers.ctrl, self.modifiers.shift);
        if press != ChatRowPress::Plain && !self.modifiers.alt && !self.modifiers.logo {
            self.press_chat_row_selection(index, press);
            return;
        }
        if chat_row_click_renames(
            self.active_chat,
            self.content_panel_open(),
            self.picker.is_some(),
            index,
        ) {
            self.begin_chat_rename();
        } else {
            self.close_picker();
            self.select_chat(index);
        }
    }

    pub(super) fn click_rename_field(&mut self, x: f64, double: bool) {
        let extend = self.modifiers.shift;
        let indent = self
            .rename
            .as_ref()
            .map_or(0, |rename| self.chat_row_indent(rename.index));
        {
            let Some(rename) = self.rename.as_mut() else {
                return;
            };
            let field_x = (x - f64::from(SIDEBAR_PADDING + indent + 32)) as f32;
            let caret = crate::ui::paint::text_layout::editor_hit(
                &self.font,
                &rename.editor,
                chat_title_text_size(),
                rename_text_width(self.sidebar_width - indent) as f32,
                field_x,
            );
            let byte = caret.byte;
            if double {
                rename.editor.select_word_at(byte);
            } else {
                rename.editor.place_caret_position(caret, extend);
            }
        }
        self.restart_caret();
    }

    pub(super) fn click_settings_path_field(&mut self, x: f64, double: bool) {
        if !self.settings_open {
            return;
        }
        self.settings.general_path_focused = true;
        // The field takes the panel's one selection back from the mount list.
        self.settings.selection = None;
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        let height = i32::try_from(self.content_page_height()).unwrap_or(i32::MAX);
        let content_top = self.content_top();
        let page_top = self.settings_page_top().max(content_top);
        let field = match self.settings.page {
            SettingsPage::Providers => {
                if let Some(field) = self.settings.git_identity_field() {
                    crate::git_identity_form_layout(self.sidebar_width, width, page_top)
                        .field(field)
                } else {
                    let Some(backend) = self.settings.provider_path_edit else {
                        return;
                    };
                    provider_path_area(
                        self.sidebar_width,
                        width,
                        crate::provider_rows_top(page_top, &self.settings),
                        backend,
                        self.settings.provider_scroll,
                    )
                }
            }
            SettingsPage::General => {
                settings_layout(
                    self.sidebar_width,
                    width,
                    height,
                    page_top,
                    self.settings.mounts.len(),
                    self.settings.scroll,
                )
                .path_field
            }
            SettingsPage::Storage => {
                worktree_storage_layout(self.sidebar_width, width, height, page_top).path_field
            }
            SettingsPage::Servers => {
                // The field takes the page's one selection back from a
                // root command.
                self.settings.servers.selected_command = None;
                crate::servers_layout(
                    self.sidebar_width,
                    width,
                    height,
                    page_top,
                    &self.settings.servers,
                )
                .path_field
            }
            SettingsPage::Backup => return,
        };
        let field_width = field.width.saturating_sub(24) as f32;
        let extend = self.modifiers.shift;
        let Some(editor) = self.settings.settings_path_editor_mut() else {
            return;
        };
        let caret = crate::ui::paint::text_layout::editor_hit(
            &self.font,
            editor,
            settings_path_text_size(),
            field_width,
            (x - f64::from(field.x + 12)) as f32,
        );
        let byte = caret.byte;
        if double {
            editor.select_word_at(byte);
        } else {
            editor.place_caret_position(caret, extend);
        }
        self.restart_caret();
    }

    /// Places the caret in the currently open account-name field; returns `false` if the press hit
    /// a different account's name so it can close this field and open its own.
    pub(super) fn click_account_name_field(
        &mut self,
        provider: crate::AccountProvider,
        index: usize,
        position: (f64, f64),
        double: bool,
    ) -> bool {
        if !self.settings_open || self.settings.accounts_open != Some(provider) {
            return false;
        }
        let Some(id) = self
            .settings
            .accounts
            .get(provider)
            .accounts
            .accounts
            .get(index)
            .map(|account| account.id.clone())
        else {
            return false;
        };
        if !self
            .settings
            .accounts
            .get(provider)
            .renames
            .contains_key(&id)
        {
            return false;
        }
        if self
            .settings
            .accounts
            .get(provider)
            .focused_rename
            .as_deref()
            != Some(id.as_str())
        {
            self.keep_account_rename();
            self.begin_account_rename(provider, index);
        }
        let area = account_name_area(
            &self.font,
            self.sidebar_width,
            i32::try_from(self.width).unwrap_or(i32::MAX),
            self.settings_page_top(),
            &self.settings,
            provider,
            index,
        );
        if !area.contains(position.0, position.1) {
            return false;
        }
        let extend = self.modifiers.shift;
        let size = account_name_text_size();
        {
            let Some(rename) = self.settings.account_rename_mut() else {
                return false;
            };
            place_field_caret(
                &mut rename.editor,
                area,
                position.0,
                &self.font,
                size,
                double,
                extend,
            );
        }
        self.restart_caret();
        true
    }

    pub(super) fn click_sign_in_code_field(&mut self, position: (f64, f64), double: bool) {
        if !self.settings_open {
            return;
        }
        let area = account_code_area(
            self.sidebar_width,
            i32::try_from(self.width).unwrap_or(i32::MAX),
            self.settings_page_top(),
        );
        let extend = self.modifiers.shift;
        {
            let Some(code) = self.settings.sign_in_code_mut() else {
                return;
            };
            let caret = crate::ui::paint::text_layout::editor_hit_uncached(
                &self.font,
                code,
                themed_text(|t| t.settings.code_field),
                area.width.saturating_sub(20) as f32,
                (position.0 - f64::from(area.x + 10)) as f32,
            );
            if double {
                code.select_word_at(caret.byte);
            } else {
                code.place_caret_position(caret, extend);
            }
        }
        self.restart_caret();
    }

    /// Focuses `field` and places its caret using the exact rendered layout and scroll offset (line
    /// then column for wrapped Description), or selects a word on `double`.
    pub(super) fn click_new_app_field(
        &mut self,
        field: NewAppField,
        position: (f64, f64),
        double: bool,
    ) {
        let Some((caret, line_start)) = self.new_app_field_caret_at(field, position) else {
            return;
        };
        let extend = self.modifiers.shift;
        let Some(form) = self.new_app.as_mut() else {
            return;
        };
        form.focus = field;
        form.description_column = None;
        if field == NewAppField::Description {
            form.description_line_start = line_start;
        }
        let Some((editor, history)) = form.editing_parts(field) else {
            return;
        };
        history.run = None;
        let word = if double {
            let word = editor.select_word_at(caret.byte);
            Some(SweptWord {
                start: word.start,
                end: word.end,
            })
        } else {
            editor.place_caret_position(caret, extend);
            None
        };
        self.pointer_drag = Some(DragTarget::NewAppField {
            field,
            sweep: FieldSweep {
                pressed: position,
                word,
            },
        });
        self.restart_caret();
    }

    /// Map both clicks and selection sweeps through the rendered field's
    /// current scroll position, preserving UTF-8 boundaries.
    pub(super) fn new_app_field_caret_at(
        &self,
        field: NewAppField,
        position: (f64, f64),
    ) -> Option<(seeddesk_ui::text_layout::Caret, Option<usize>)> {
        if !position.0.is_finite() || !position.1.is_finite() {
            return None;
        }
        let area = self.picker_layout().form?.field(field)?;
        let form = self.new_app.as_ref()?;
        let editor = form.editor(field)?;
        let width = new_app_field_text_width(area, field);
        let x = (position.0 - f64::from(area.x + NEW_APP_TEXT_INSET)) as f32;
        if field == NewAppField::Description {
            let geometry = form.description_layout(&self.font, width);
            let lines = &geometry.lines;
            let rows = new_app_description_rows(area.height);
            let first = wrapped_field_first_line(form.description_scroll, lines.len(), rows);
            let row = ((position.1 - f64::from(area.y + NEW_APP_FIELD_PADDING))
                / f64::from(new_app_line_height()))
            .floor()
            .max(0.0) as usize;
            let line = lines.get(
                first
                    .saturating_add(row.min(rows.saturating_sub(1)))
                    .min(lines.len().saturating_sub(1)),
            )?;
            return Some((geometry.caret_at_x(line, x), Some(line.start)));
        }
        Some((
            crate::ui::paint::text_layout::editor_hit(
                &self.font,
                editor,
                new_app_field_text_size(),
                width as f32,
                x,
            ),
            None,
        ))
    }

    pub(super) fn drag_new_app_field(
        &mut self,
        field: NewAppField,
        sweep: FieldSweep,
        position: (f64, f64),
    ) {
        if !position.0.is_finite() || !position.1.is_finite() {
            return;
        }
        let position = sweep.reached(position);
        let Some(area) = self.picker_layout().form.and_then(|form| form.field(field)) else {
            return;
        };
        if field == NewAppField::Description {
            if position.1 < f64::from(area.y + NEW_APP_FIELD_PADDING) {
                self.scroll_new_app_description(-1);
            } else if position.1 >= f64::from(area.y + area.height - NEW_APP_FIELD_PADDING) {
                self.scroll_new_app_description(1);
            }
        }
        let Some((mut caret, line_start)) = self.new_app_field_caret_at(field, position) else {
            return;
        };
        let Some(form) = self.new_app.as_mut() else {
            return;
        };
        if field == NewAppField::Description {
            form.description_line_start = line_start;
        }
        let Some(editor) = form.editor_mut(field) else {
            return;
        };
        if field == NewAppField::Title {
            if position.0 < f64::from(area.x + NEW_APP_TEXT_INSET) {
                caret = self
                    .font
                    .editor_layout(editor, new_app_field_text_size())
                    .visual_move(caret, false);
            } else if position.0
                >= f64::from(area.x + NEW_APP_TEXT_INSET + new_app_field_text_width(area, field))
            {
                caret = self
                    .font
                    .editor_layout(editor, new_app_field_text_size())
                    .visual_move(caret, true);
            }
        }
        let moved = match sweep.word {
            Some(word) => editor.drag_word(word.range(), caret.byte),
            None => {
                let old = editor.caret_position();
                editor.place_caret_position(caret, true);
                editor.caret_position() != old
            }
        };
        if moved {
            self.restart_caret();
        }
    }

    /// Toggles the New App interactive checkbox and moves keyboard focus to it; preserves standing
    /// form validation errors on other fields since this setting never fails.
    pub(super) fn toggle_new_app_interactive(&mut self) {
        let Some(form) = self.new_app.as_mut() else {
            return;
        };
        form.focus = NewAppField::Interactive;
        form.interactive = !form.interactive;
        let interactive = form.interactive;
        self.restart_caret();
        self.frames.invalidate();
        let _ = diagnostic_line(format!(
            "mutator_new_app_interactive interactive={interactive}\n"
        ));
    }

    /// Toggles the New App location dropdown while preserving the current selection and always
    /// focusing the location box.
    pub(super) fn toggle_new_app_location_list(&mut self) {
        let visible = self.new_app_location_list_visible_rows();
        let Some(form) = self.new_app.as_mut() else {
            return;
        };
        form.focus = NewAppField::Location;
        form.location_list = match form.location_list {
            Some(_) => None,
            None => {
                self.picker_pi_model_list = None;
                let mut list = NewAppLocationList::default();
                list.highlight(form.location, visible);
                Some(list)
            }
        };
        let open = form.location_list.is_some();
        self.restart_caret();
        self.frames.invalidate();
        let _ = diagnostic_line(format!("mutator_new_app_location_list open={open}\n"));
    }

    pub(super) fn close_new_app_location_list(&mut self) {
        if let Some(form) = self.new_app.as_mut() {
            if form.location_list.take().is_some() {
                self.frames.invalidate();
            }
        }
    }

    /// Selects location `index`, closes the dropdown, and clears any standing form error since it
    /// pertained to the previous directory.
    pub(super) fn choose_new_app_location(&mut self, index: usize) {
        let Some(form) = self.new_app.as_mut() else {
            return;
        };
        form.location_list = None;
        form.focus = NewAppField::Location;
        if form.choose_location(index) {
            form.error = None;
            let _ = diagnostic_line(format!(
                "mutator_new_app_location location={}\n",
                form.chosen_location().diagnostic_kind()
            ));
        }
        self.restart_caret();
        self.frames.invalidate();
    }

    pub(super) fn step_new_app_location(&mut self, steps: isize) {
        let Some(form) = self.new_app.as_ref() else {
            return;
        };
        let last = form.locations.len().saturating_sub(1);
        let index = form.location.saturating_add_signed(steps).min(last);
        self.choose_new_app_location(index);
    }

    pub(super) fn move_new_app_location_highlight(&mut self, steps: isize) {
        let visible = self.new_app_location_list_visible_rows();
        let Some(form) = self.new_app.as_mut() else {
            return;
        };
        let last = form.locations.len().saturating_sub(1);
        if let Some(list) = form.location_list.as_mut() {
            list.highlight(
                list.highlighted.saturating_add_signed(steps).min(last),
                visible,
            );
            self.frames.invalidate();
        }
    }

    pub(super) fn scroll_new_app_location_list(&mut self, rows: isize) {
        let visible = self.new_app_location_list_visible_rows();
        let Some(form) = self.new_app.as_mut() else {
            return;
        };
        let last_first = form.locations.len().saturating_sub(visible);
        if let Some(list) = form.location_list.as_mut() {
            let first = list.first.saturating_add_signed(rows).min(last_first);
            if first != list.first {
                list.first = first;
                self.frames.invalidate();
            }
        }
    }

    pub(super) fn new_app_location_list_visible_rows(&self) -> usize {
        new_app_location_list_rows(
            self.new_app.as_ref().map_or(1, |form| form.locations.len()),
            self.height,
        )
    }

    /// Requests compositor minimization; Wayland gives no state feedback or un-minimize control, so
    /// the client tracks nothing locally.
    pub(super) fn minimize_window(&self) {
        let _ = diagnostic_line("mutator_window_minimize\n".to_owned());
        self.window.set_minimized();
    }

    /// Requests maximize/unmaximize from the Wayland compositor without mutating `self.maximized`;
    /// UI state updates only on the compositor's configure reply.
    pub(super) fn toggle_maximized(&self) {
        let _ = diagnostic_line(format!(
            "mutator_window_maximize maximized={}\n",
            self.maximized
        ));
        if self.maximized {
            self.window.unset_maximized();
        } else {
            self.window.set_maximized();
        }
    }

    /// Double-click on title bar toggles maximize; single press arms a deferred move so interactive
    /// window move only starts once the pointer travels.
    pub(crate) fn press_title_bar(&mut self, serial: u32, position: (f64, f64), double: bool) {
        if double {
            let _ = diagnostic_line(format!(
                "mutator_title_bar_double_click x={:.1} y={:.1}\n",
                position.0, position.1
            ));
            self.toggle_maximized();
            return;
        }
        self.pointer_drag = Some(DragTarget::TitleBar(TitleBarPress {
            serial,
            pressed: position,
            carried: false,
        }));
    }

    pub(super) fn begin_window_move(&self, serial: u32) {
        let Some(seat) = self.seat_state.seats().next() else {
            return;
        };
        let _ = diagnostic_line(format!("mutator_window_move serial={serial}\n"));
        self.window.move_(&seat, serial);
    }

    /// Places caret (or Shift-extends selection) and arms selection drag; `double` selects the word
    /// under the pointer and arms word-granular drag.
    pub(super) fn click_message_field(&mut self, position: (f64, f64), double: bool) {
        let extend = self.modifiers.shift;
        let caret = self.message_field_caret_at(position);
        let byte = caret.byte;
        // Enforce one selection at a time by clearing any question-card or transcript selection.
        if let Some(panel) = self.active_question_panel_mut() {
            panel.selection = None;
        }
        let Some(chat) = self.field_chat_mut() else {
            return;
        };
        chat.selection = None;
        chat.plan_selection = None;
        let word = if double {
            let word = chat.input.select_word_at(byte);
            // Log only selected length vs total length (never draft text) to distinguish empty
            // selections from whole-draft selections in diagnostics.
            let _ = diagnostic_line(format!(
                "mutator_message_field_double_click x={:.1} y={:.1} selected={} of={}\n",
                position.0,
                position.1,
                word.len(),
                chat.input.text().len()
            ));
            Some(SweptWord {
                start: word.start,
                end: word.end,
            })
        } else {
            chat.input.place_caret_position(caret, extend);
            None
        };
        self.pointer_drag = Some(DragTarget::MessageField(FieldSweep {
            pressed: position,
            word,
        }));
        self.restart_caret();
    }

    pub(super) fn message_field_caret_at(
        &self,
        position: (f64, f64),
    ) -> seeddesk_ui::text_layout::Caret {
        let Some(chat) = self.field_chat() else {
            return Default::default();
        };
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return chat.input.caret_position();
        }
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        let height = i32::try_from(self.height).unwrap_or(i32::MAX);
        let geometry = chat.message_field_layout_with_rows(
            &self.font,
            self.sidebar_width,
            width,
            self.field_row_limit().min(crate::PICTURE_ROWS),
        );
        let rows = self.field_rows();
        geometry.caret_at(
            message_field_first_line(chat.input_scroll, &geometry.rows, rows),
            rows,
            (x - f64::from(self.sidebar_width + INPUT_TEXT_LEFT)) as f32,
            (y - f64::from(message_field_text_top(height, rows))).floor() as i32,
        )
    }

    /// Returns message-field row height for layout above it, defaulting to 1 row (empty draft) when
    /// no conversation is open.
    pub(super) fn field_rows(&self) -> i32 {
        if self.field_chat().is_none() {
            return 1;
        }
        let header = HeaderLayout::new(self.sidebar_width, self.width).bottom;
        self.field_rows_within(header, self.field_row_limit_below(header))
    }

    pub(super) fn field_rows_within(&self, header: i32, limit: i32) -> i32 {
        let Some(chat) = self.field_chat() else {
            return 1;
        };
        let geometry = chat.message_field_layout_with_rows(
            &self.font,
            self.sidebar_width,
            self.width as i32,
            limit.min(crate::PICTURE_ROWS),
        );
        let line_rows = if geometry.loading || geometry.expanded {
            &[crate::INPUT_MAX_ROWS][..]
        } else {
            &geometry.rows
        };
        let room =
            crate::message_field_room_below(header, self.height as i32, chat.agent.is_mixed());
        crate::message_field_rows_in(line_rows, self.dragged_field_rows, room).min(limit)
    }

    pub(crate) fn field_scrolls(&self) -> bool {
        let Some(chat) = self.field_chat() else {
            return false;
        };
        let line_rows = self.draft_line_rows(chat);
        line_rows
            .iter()
            .fold(0_i32, |sum, rows| sum.saturating_add((*rows).max(1)))
            > self.field_rows()
    }

    pub(super) fn draft_line_rows<'a>(&self, chat: &'a Chat) -> std::cell::Ref<'a, [i32]> {
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        std::cell::Ref::map(
            chat.message_field_layout_with_rows(
                &self.font,
                self.sidebar_width,
                width,
                self.field_row_limit().min(crate::PICTURE_ROWS),
            ),
            |geometry| geometry.rows.as_slice(),
        )
    }

    pub(crate) fn scroll_message_field(&mut self, rows: i32) {
        let Some(chat) = self.field_chat() else {
            return;
        };
        let line_rows = self.draft_line_rows(chat);
        let shown = self.field_rows();
        let held = message_field_first_line(chat.input_scroll, &line_rows, shown);
        let scrolled = message_field_first_line(
            held.saturating_add_signed(isize::try_from(rows).unwrap_or(0)),
            &line_rows,
            shown,
        );
        drop(line_rows);
        if let Some(chat) = self.field_chat_mut() {
            if scrolled != chat.input_scroll {
                chat.input_scroll = scrolled;
                self.frames.invalidate();
            }
        }
    }

    pub(super) fn message_field_scrollbar(
        &self,
        measured: &ConversationGeometry,
    ) -> Option<Scrollbar> {
        let chat = self.field_chat()?;
        let rows = measured.field_rows;
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        let height = i32::try_from(self.height).unwrap_or(i32::MAX);
        let geometry = chat.message_field_layout_with_rows(
            &self.font,
            self.sidebar_width,
            width,
            measured.field_limit.min(crate::PICTURE_ROWS),
        );
        let first = message_field_first_line(chat.input_scroll, &geometry.rows, rows);
        Some(crate::message_field_scrollbar(
            message_field_area(self.sidebar_width, width, height, rows),
            &geometry,
            rows,
            first,
        ))
    }

    /// Scrolls the message field to `rows` via scrollbar drag, snapping to the start of the logical
    /// line containing that row.
    pub(crate) fn scroll_message_field_rows(&mut self, rows: i64) {
        let Some(chat) = self.field_chat() else {
            return;
        };
        let shown = self.field_rows();
        let geometry = chat.message_field_layout_with_rows(
            &self.font,
            self.sidebar_width,
            i32::try_from(self.width).unwrap_or(i32::MAX),
            self.field_row_limit().min(crate::PICTURE_ROWS),
        );
        let held = message_field_first_line(chat.input_scroll, &geometry.rows, shown);
        let target = geometry.row_start(held).saturating_add(rows).max(0);
        let scrolled =
            message_field_first_line(geometry.line_at_row(target), &geometry.rows, shown);
        drop(geometry);
        if let Some(chat) = self.field_chat_mut() {
            if scrolled != chat.input_scroll {
                chat.input_scroll = scrolled;
                self.frames.invalidate();
            }
        }
    }

    pub(crate) fn scroll_new_app_description(&mut self, lines: i32) {
        let Some(area) = self.picker_layout().form.map(|form| form.description) else {
            return;
        };
        let scrolled = {
            let Some(form) = self.new_app.as_ref() else {
                return;
            };
            let geometry = form.description_layout(
                &self.font,
                new_app_field_text_width(area, NewAppField::Description),
            );
            let wrapped = &geometry.lines;
            let rows = new_app_description_rows(area.height);
            let held = wrapped_field_first_line(form.description_scroll, wrapped.len(), rows);
            wrapped_field_first_line(
                held.saturating_add_signed(isize::try_from(lines).unwrap_or(0)),
                wrapped.len(),
                rows,
            )
        };
        let Some(form) = self.new_app.as_mut() else {
            return;
        };
        if scrolled != form.description_scroll {
            form.description_scroll = scrolled;
            self.frames.invalidate();
        }
    }

    /// Scrolls New App description only if the caret's wrapped line is offscreen, leaving manual
    /// scroll offsets untouched while visible.
    pub(super) fn reveal_new_app_description_caret(&mut self) {
        let Some(area) = self.picker_layout().form.map(|form| form.description) else {
            return;
        };
        let revealed = {
            let Some(form) = self.new_app.as_ref() else {
                return;
            };
            let geometry = form.description_layout(
                &self.font,
                new_app_field_text_width(area, NewAppField::Description),
            );
            let wrapped = &geometry.lines;
            wrapped_field_revealing_line(
                form.description_scroll,
                wrapped.len(),
                new_app_description_rows(area.height),
                form.description_caret_line(wrapped),
            )
        };
        if let Some(form) = self.new_app.as_mut() {
            form.description_scroll = revealed;
        }
    }

    pub(super) fn reveal_message_field_caret(&mut self) {
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        let Some(chat) = self.field_chat() else {
            return;
        };
        let geometry = chat.message_field_layout_with_rows(
            &self.font,
            self.sidebar_width,
            width,
            self.field_row_limit().min(crate::PICTURE_ROWS),
        );
        let line_rows = &geometry.rows;
        let revealed = message_field_revealing_line(
            chat.input_scroll,
            line_rows,
            self.field_rows(),
            geometry.caret_line(chat.input.caret_position()),
        );
        drop(geometry);
        if let Some(chat) = self.field_chat_mut() {
            chat.input_scroll = revealed;
        }
    }

    /// Starts a transcript selection (word-granular on `double`); pins the viewport immediately on
    /// double-click so streaming output cannot scroll the selection away.
    pub(super) fn begin_transcript_selection(&mut self, position: (f64, f64), double: bool) {
        let Some(index) = self.active_chat else {
            return;
        };
        if let Some(panel) = self.active_question_panel_mut() {
            panel.selection = None;
        }
        let word = double
            .then(|| self.transcript_word(position))
            .flatten()
            .filter(|word| !word.is_empty());
        let selection = match word {
            Some(word) => {
                self.chats[index].chat.scroll = self.transcript_scroll_held_here(index);
                Some(word)
            }
            None => self.transcript_position(position).map(LineSelection::begin),
        };
        let chat = &mut self.chats[index].chat;
        chat.selection = selection;
        chat.plan_selection = None;
        // Enforce one selection at a time without moving the input caret, and clear any find-bar
        // query selection so Ctrl+C copies the swept transcript instead.
        chat.input.collapse_selection();
        if let Some(find) = self.find.as_mut() {
            find.query.collapse_selection();
        }
        self.pointer_drag = selection.map(|_| DragTarget::Transcript(word));
        if let Some(context) = self.selection_context() {
            self.selection_performance
                .begin(super::selection_performance::monotonic_us(), context);
        }
        self.frames.invalidate();
    }

    pub(super) fn settings_layout_now(&self) -> SettingsLayout {
        settings_layout(
            self.sidebar_width,
            i32::try_from(self.width).unwrap_or(i32::MAX),
            i32::try_from(self.content_page_height()).unwrap_or(i32::MAX),
            self.settings_page_top(),
            self.settings.mounts.len(),
            self.settings.scroll,
        )
    }

    /// Starts dragging the CPU-target slider; dragging always sets an explicit value, while
    /// restoring the default requires its dedicated control.
    pub(super) fn begin_cpu_target_drag(&mut self, position: (f64, f64)) {
        self.pointer_drag = Some(DragTarget::SettingsCpuTarget {
            restore: self.settings.cpu_target_percent,
        });
        self.drag_cpu_target(position);
    }

    pub(super) fn drag_cpu_target(&mut self, position: (f64, f64)) {
        if !self.settings_open {
            return;
        }
        let Some(percent) = self.settings_layout_now().cpu_target_at(position.0) else {
            return;
        };
        if self.settings.cpu_target_percent == Some(percent) {
            return;
        }
        self.settings.cpu_target_percent = Some(percent);
        self.frames.invalidate();
    }

    /// Persists the new CPU target; already-running jobs continue unaffected and the scheduler
    /// applies the new target at the next job start.
    pub(super) fn store_cpu_target(&mut self, restore: Option<u8>) {
        let percent = self.settings.cpu_target_percent;
        if percent == restore {
            return;
        }
        let store = self.settings_store.clone();
        let queued = self.filesystem(
            "settings".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving settings…"),
            move || store.set_cpu_target(percent),
            move |window, result| {
                match result {
                    Ok(()) => {
                        let _ = diagnostic_line(format!(
                            "mutator_cpu_target_changed percent={}\n",
                            percent.map_or_else(
                                || "default".to_owned(),
                                |percent| percent.to_string()
                            )
                        ));
                        window.settings.error = None;
                    }
                    Err(error) => {
                        if window.settings.cpu_target_percent == percent {
                            window.settings.cpu_target_percent = restore;
                        }
                        window.settings.error = Some(crate::ui::view::panels_localization::notice(
                            "field.error.013",
                            &[],
                            Some(format!("{:#}", error)),
                        ));
                    }
                }
                window.frames.invalidate();
            },
        );
        if queued.is_err() {
            self.settings.cpu_target_percent = restore;
        }
        self.disk_error(queued);
    }

    pub(super) fn use_default_cpu_target(&mut self) {
        let restore = self.settings.cpu_target_percent;
        if restore.is_none() {
            return;
        }
        self.settings.cpu_target_percent = None;
        self.store_cpu_target(restore);
    }

    pub(super) fn begin_settings_mount_selection(&mut self, position: (f64, f64)) {
        if self.settings.page != SettingsPage::General {
            return;
        }
        let Some(position) = self.settings_mount_position(position) else {
            return;
        };
        self.settings.selection = Some(LineSelection::begin(position));
        // One selection stands at a time, exactly as in a conversation: the
        // press takes it over from the path field without moving its caret.
        self.settings.path_editor.collapse_selection();
        self.pointer_drag = Some(DragTarget::SettingsMountPaths);
        self.frames.invalidate();
    }

    /// Starts worktree-path selection on press; release disambiguates—sweeping >=1 character keeps
    /// the selection, otherwise it opens the directory.
    pub(super) fn begin_worktree_path_selection(&mut self, position: (f64, f64)) {
        let Some(at) = self.worktree_path_position(position) else {
            return;
        };
        let Some(index) = self.active_chat else {
            return;
        };
        let chat = &mut self.chats[index].chat;
        chat.selection = None;
        chat.plan_selection = None;
        chat.input.collapse_selection();
        self.worktree_path_selection = Some(LineSelection::begin(at));
        self.pointer_drag = Some(DragTarget::WorktreePath);
        self.frames.invalidate();
    }

    pub(super) fn drag_worktree_path_selection(&mut self, position: (f64, f64)) {
        let Some(at) = self.worktree_path_position(position) else {
            return;
        };
        if let Some(selection) = self.worktree_path_selection.as_mut() {
            if selection.drag_to(at) {
                self.frames.invalidate();
            }
        }
    }

    /// The byte of the active worktree path addressed by a window position.
    /// The fitted ellipsis owns the hidden tail, so sweeping to it selects the
    /// complete path rather than merely the visible prefix.
    pub(super) fn worktree_path_position(&self, position: (f64, f64)) -> Option<TextPosition> {
        let x = position.0;
        if !x.is_finite() {
            return None;
        }
        let entry = self.active_entry()?;
        let path = entry.worktree_path().to_string_lossy();
        if path.is_empty() {
            return None;
        }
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
        let line = crate::header_worktree_path_line(
            &self.font,
            &path,
            self.sidebar_width,
            self.width,
            area.width,
        );
        Some(TextPosition {
            line: 0,
            byte: line.byte_at(&self.font, &path, (x - f64::from(area.x)) as f32),
        })
    }

    /// Maps window coordinates to `settings.mounts` text positions (clamping above/below rows) so
    /// selections remain valid if the list scrolls during a drag.
    pub(super) fn settings_mount_position(&self, position: (f64, f64)) -> Option<TextPosition> {
        if !self.settings_open || self.settings.page != SettingsPage::General {
            return None;
        }
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        let height = i32::try_from(self.content_page_height()).unwrap_or(i32::MAX);
        let mounts = self.settings.mounts.len();
        let layout = settings_layout(
            self.sidebar_width,
            width,
            height,
            self.settings_page_top(),
            mounts,
            self.settings.scroll,
        );
        let first = layout.first_visible(self.settings.scroll, mounts);
        let last = layout
            .drawn_rows(self.settings.scroll, mounts)
            .checked_sub(1)?;
        if y < f64::from(layout.row_top(0)) {
            return Some(TextPosition {
                line: first,
                byte: 0,
            });
        }
        let step = f64::from(settings_mount_row_height() + SETTINGS_MOUNT_ROW_GAP);
        let rows_down = (y - f64::from(layout.row_top(0))) / step;
        let drawn = if rows_down >= last as f64 {
            last
        } else {
            rows_down as usize
        };
        let line = first.saturating_add(drawn);
        let path = self.settings.mounts.get(line)?.to_string_lossy();
        if y >= f64::from(
            layout
                .row_top(last)
                .saturating_add(settings_mount_row_height()),
        ) {
            return Some(TextPosition {
                line,
                byte: path.len(),
            });
        }
        let band = layout.path_band(drawn);
        let byte = FittedPathLine::of(&self.font, &path, band.width, settings_path_text_size())
            .byte_at(&self.font, &path, (x - f64::from(band.x)) as f32);
        Some(TextPosition { line, byte })
    }

    /// Arms a chat-row drag (multi-selection block + coordinator subtrees; inside a named group,
    /// drags within the group first, then the whole group once carried past its rows). Releases
    /// without drag fall back to click/rename; sidebar drags reorder and content-column drags link.
    pub(super) fn begin_chat_row_drag(&mut self, index: usize, position: (f64, f64)) {
        let selection = self.selected_chat_drag_block(index);
        let reorderable = !self.archive_open
            && !self.chats[index].shared.liveness.is_provisional()
            && !matches!(
                self.chats[index].shared.liveness,
                SharedLiveness::PreparedChatPending { .. }
            );
        let group = reorderable
            .then(|| self.group_hold_at(index, selection.is_some()))
            .flatten();
        let block = match group {
            Some(_) => self
                .group_member_block(index, selection.is_some())
                .unwrap_or_else(|| self.chat_block_at(index)),
            None => selection
                .clone()
                .unwrap_or_else(|| self.chat_block_at(index)),
        };
        let visible = self.visible_chats();
        let carried: Vec<usize> = visible
            .iter()
            .copied()
            .filter(|position| block.contains(position))
            .collect();
        let Some(pressed_top) = self.chat_row_top(index) else {
            // A row that is not on screen is nothing to pick up, and a press
            // must never be swallowed: it is simply the click it looks like.
            self.click_chat_row(index);
            return;
        };
        // Carried rows above the pressed row leave the list above the slot and scroll the list back
        // by `inside` rows so the slot stays under the pointer; if scrolled fewer rows than
        // `inside`, the slot opens at the top above the pointer.
        let inside = carried
            .iter()
            .position(|&position| position == index)
            .unwrap_or(0);
        let first_row = self.sidebar_first_visible.saturating_sub(inside);
        let short = inside.saturating_sub(self.sidebar_first_visible);
        let grip = position.1 - f64::from(pressed_top);
        self.chat_drag_origin = None;
        self.settling_chat_drop = None;
        self.pointer_drag = Some(DragTarget::ChatRow(ChatDrag {
            index,
            carry_selection: selection.is_some(),
            rows: carried.len().max(1),
            grab: grip + short as f64 * f64::from(chat_row_height() + CHAT_ROW_GAP),
            grip,
            first_row,
            scrolled_at: None,
            pressed: position,
            pointer: position,
            reorderable,
            action: ChatDragAction::Pending,
            group,
        }));
    }

    /// Returns the enclosing group's row range when `index` (or selection with `carry_selection`)
    /// can reorder within it—only when carrying a strict subset of the group's listed chats.
    fn group_hold_at(&self, index: usize, carry_selection: bool) -> Option<GroupHold> {
        self.chats[index].chat.group.as_ref()?;
        let group = self.chat_block_at(index);
        let member = self.group_member_block(index, carry_selection)?;
        let shown: Vec<usize> = self
            .visible_chats()
            .into_iter()
            .filter(|position| group.contains(position))
            .collect();
        let carried = shown
            .iter()
            .filter(|position| member.contains(position))
            .count();
        if carried == 0 || carried == shown.len() {
            return None;
        }
        let slots = self.sidebar_slots();
        let slot = |index: usize| slots.iter().position(|&slot| slot == index);
        let first = slot(*shown.first()?)?;
        let last = slot(*shown.last()?)?;
        let stride = f64::from(chat_row_height() + CHAT_ROW_GAP);
        let top = f64::from(chat_list_top(self.settings.maintainer_mode))
            - f64::from(CHAT_ROW_GAP) / 2.0
            + (first as f64 - self.sidebar_first_visible as f64) * stride;
        Some(GroupHold {
            top,
            bottom: top + (last + 1 - first) as f64 * stride,
            whole: false,
        })
    }

    /// Returns the intra-group carried range (`index` or `carry_selection` with descendants), or
    /// `None` if the selection does not start beside `index` in the same group or reaches past it.
    fn group_member_block(&self, index: usize, carry_selection: bool) -> Option<Range<usize>> {
        let depths = chat_tree_depths(&self.chats);
        let depth = *depths.get(index)?;
        if !carry_selection {
            return Some(index..chat_subtree_end(&depths, index, depth));
        }
        let selected = self.selected_chat_indices();
        let (&first, &last) = (selected.first()?, selected.last()?);
        let group = self.chat_block_at(index);
        let end = chat_subtree_end(&depths, last, depth);
        (depths[first] == depth
            && self.chats[first].chat.group == self.chats[index].chat.group
            && group.start <= first
            && end <= group.end)
            .then_some(first..end)
    }

    /// Switches `drag` between intra-group and whole-group carry when crossing the group edge,
    /// first restoring pre-drag order so the group closes or reopens in place and anchors at the
    /// crossed edge.
    fn follow_group_hold(&mut self, drag: &mut ChatDrag) -> bool {
        let Some(mut hold) = drag.group else {
            return false;
        };
        let whole = !hold.holds(drag.pointer.1);
        if whole == hold.whole {
            return false;
        }
        drag.index = self.restore_chat_drag_origin(drag.index);
        hold.whole = whole;
        drag.group = Some(hold);
        let stride = f64::from(chat_row_height() + CHAT_ROW_GAP);
        let visible = self.visible_chats();
        let group = self.chat_block_at(drag.index);
        let slots = self.sidebar_slots();
        let Some(first_slot) = visible
            .iter()
            .find(|position| group.contains(position))
            .and_then(|&first| slots.iter().position(|&slot| slot == first))
        else {
            return true;
        };
        // The hold's top follows the group's first row through every scroll,
        // so it says which row the list as the press found it shows first.
        let rows_above = ((hold.top + f64::from(CHAT_ROW_GAP) / 2.0
            - f64::from(chat_list_top(self.settings.maintainer_mode)))
            / stride)
            .round() as isize;
        let open_first = usize::try_from(first_slot as isize - rows_above).unwrap_or(0);
        let block = self.chat_drag_block(*drag);
        let carried: Vec<usize> = visible
            .into_iter()
            .filter(|position| block.contains(position))
            .collect();
        // Carried rows kept above the stack slot: `0` when the whole group exits its top edge, `len
        // - 1` when exiting its bottom edge, or rows above `index` when reverting to a single chat.
        let above = match whole {
            true if drag.pointer.1 < hold.top => 0,
            true => carried.len().saturating_sub(1),
            false => carried
                .iter()
                .position(|&position| position == drag.index)
                .unwrap_or(0),
        };
        drag.rows = carried.len().max(1);
        drag.first_row = open_first.saturating_sub(above);
        drag.grab = drag.grip + above.saturating_sub(open_first) as f64 * stride;
        true
    }

    /// Carry a selection only when every selected chat stands in one
    /// unbroken run of sidebar rows and the pressed chat belongs to it.
    /// Extend its ends to keep any named groups whole.
    fn selected_chat_drag_block(&self, index: usize) -> Option<Range<usize>> {
        if !self.chat_is_multi_selected(index) {
            return None;
        }
        let selected = self.selected_chat_indices();
        let visible = self.visible_chats();
        let first = visible
            .iter()
            .position(|index| Some(index) == selected.first())?;
        let last = visible
            .iter()
            .position(|index| Some(index) == selected.last())?;
        if last.checked_sub(first)?.saturating_add(1) != selected.len() {
            return None;
        }
        Some(self.chat_block_at(visible[first]).start..self.chat_block_at(visible[last]).end)
    }

    /// The run of the chat list a drag picks up with the chat at `index`:
    /// its fan-out whole, and everything under each of those chats in its
    /// coordinator tree, folded away or not.
    fn chat_block_at(&self, index: usize) -> Range<usize> {
        chat_block(
            &chat_group_keys(&self.chats),
            &chat_tree_depths(&self.chats),
            index,
        )
    }

    /// Keep the choice made at the press: a scattered selection must not
    /// become a carried block just because the dragged row passes another
    /// selected chat.
    fn chat_drag_block(&self, drag: ChatDrag) -> Range<usize> {
        if drag.group.is_some_and(|hold| !hold.whole) {
            if let Some(block) = self.group_member_block(drag.index, drag.carry_selection) {
                return block;
            }
        }
        if drag.carry_selection {
            if let Some(block) = self.selected_chat_drag_block(drag.index) {
                return block;
            }
        }
        self.chat_block_at(drag.index)
    }

    /// Starts dragging the sidebar divider, storing the press offset within the band so the divider
    /// tracks the pointer instead of jumping on first move.
    pub(super) fn press_sidebar_divider(&mut self, position: (f64, f64)) {
        if !position.0.is_finite() {
            return;
        }
        self.pointer_drag = Some(DragTarget::SidebarDivider(SidebarDividerDrag {
            grab: position.0 - f64::from(self.sidebar_width),
        }));
    }

    pub(super) fn drag_sidebar_divider(&mut self, drag: SidebarDividerDrag, position: (f64, f64)) {
        if let Some(width) = dragged_sidebar_width(drag.grab, position.0, self.width) {
            self.set_sidebar_width(width);
        }
    }

    /// Starts dragging the message field top edge, storing the press offset within the band so the
    /// edge tracks the pointer instead of jumping on first move.
    pub(super) fn press_message_field_edge(&mut self, position: (f64, f64)) {
        if !position.1.is_finite() {
            return;
        }
        let height = i32::try_from(self.height).unwrap_or(i32::MAX);
        let top = message_field_top(height, self.field_rows());
        self.pointer_drag = Some(DragTarget::MessageFieldEdge(MessageFieldEdgeDrag {
            grab: position.1 - f64::from(top),
        }));
    }

    /// Resizes the message field top edge within window bounds, clamped so it never shrinks below
    /// the rows the open draft requires on its own.
    pub(super) fn drag_message_field_edge(
        &mut self,
        drag: MessageFieldEdgeDrag,
        position: (f64, f64),
    ) {
        let height = i32::try_from(self.height).unwrap_or(i32::MAX);
        let mixed = self.active_chat_is_mixed();
        let Some(rows) = dragged_message_field_rows(
            self.sidebar_width,
            self.width,
            drag.grab,
            position.1,
            height,
            mixed,
        ) else {
            return;
        };
        let drafted = self.active_entry().map_or(1, |entry| {
            crate::message_field_rows_for_height(
                self.sidebar_width,
                self.width,
                &self.draft_line_rows(&entry.chat),
                1,
                height,
                mixed,
            )
        });
        let kept = kept_message_field_rows(rows, drafted);
        if self.dragged_field_rows != kept {
            self.dragged_field_rows = kept;
            self.frames.invalidate();
        }
    }

    /// Updates sidebar width and reflows the content column (scrolling the changed-file card);
    /// sidebar row capacity depends only on window height so listed rows do not change.
    pub(super) fn set_sidebar_width(&mut self, width: i32) {
        self.preferred_sidebar_width = width;
        let width = clamped_sidebar_width(width, self.width);
        if self.sidebar_width == width {
            return;
        }
        self.sidebar_width = width;
        self.clamp_changed_files_scroll();
        self.clamp_plan_view_scroll();
        self.frames.invalidate();
    }

    /// Returns carried rows, stack y, and closed-up first row once a drag moves; returns `None`
    /// before travel while the rows still sit in the list.
    pub(super) fn carried_chat_rows(&self) -> Option<CarriedChatsView> {
        self.moving_chat_drag()
            .map(|drag| self.carried_chats_view(drag))
    }

    fn carried_chats_view(&self, drag: ChatDrag) -> CarriedChatsView {
        CarriedChatsView {
            block: self.chat_drag_block(drag),
            pressed: drag.index,
            top: dragged_row_top(
                drag.top(),
                self.closed_up_rows_shown(drag),
                self.settings.maintainer_mode,
            ),
            first_row: drag.first_row,
            inside_group: drag.group.is_some_and(|hold| !hold.whole),
        }
    }

    pub(super) fn settling_chat_rows(&self) -> Option<CarriedChatsView> {
        let settling = self.settling_chat_drop.as_ref()?;
        let elapsed = seeddesk_core::clock::behaviour_since(settling.since);
        if elapsed >= CHAT_DROP_SETTLE
            || self.chats.len() != settling.listed
            || self
                .chats
                .get(settling.view.pressed)
                .is_none_or(|entry| entry.identity() != settling.chat)
        {
            return None;
        }
        let from = f64::from(settling.view.top);
        let share = chat_drop_settled(elapsed);
        let top = from + (f64::from(settling.slot) - from) * share;
        Some(CarriedChatsView {
            top: top.round() as i32,
            ..settling.view.clone()
        })
    }

    pub(super) fn stacked_chat_rows(&self) -> Option<CarriedChatsView> {
        self.carried_chat_rows()
            .or_else(|| self.settling_chat_rows())
    }

    /// Advances and invalidates frames for a settling drop animation at display refresh, including
    /// a final redraw on arrival to open the stack back into rows.
    pub(crate) fn settle_dropped_chats(&mut self) {
        if self.settling_chat_drop.is_none() {
            return;
        }
        if self.settling_chat_rows().is_none() {
            self.settling_chat_drop = None;
        }
        self.invalidate_presentation();
    }

    /// Starts the drop-settle glide from the release point into the target slot; skips animation
    /// when released on-slot or when reduced motion is enabled.
    fn settle_chat_drop(&mut self, drag: ChatDrag) {
        let view = self.carried_chats_view(drag);
        let sidebar = self.sidebar_rows();
        let carried = sidebar
            .iter()
            .filter(|row| view.block.contains(&row.index))
            .count();
        let landed = chat_drop_row(
            drag.top(),
            drag.first_row,
            closed_up_chat_count(sidebar.len(), carried),
            self.sidebar_capacity(),
            self.settings.maintainer_mode,
        );
        let slot = chat_list_row_top(landed, drag.first_row, self.settings.maintainer_mode);
        self.settling_chat_drop = (slot != view.top && !seeddesk_ui::appearance::reduced_motion())
            .then(|| SettlingChatDrop {
                chat: self.chats[drag.index].identity().to_owned(),
                listed: self.chats.len(),
                slot,
                since: seeddesk_core::clock::behaviour(),
                view,
            });
    }

    /// Returns the active drag while reordering in the sidebar (`ChatDragAction::Reorder`);
    /// dragging over the conversation restores the pressed row to its pre-drag slot.
    fn moving_chat_drag(&self) -> Option<ChatDrag> {
        match self.pointer_drag {
            Some(DragTarget::ChatRow(drag))
                if drag.reorderable && drag.action == ChatDragAction::Reorder =>
            {
                Some(drag)
            }
            _ => None,
        }
    }

    fn closed_up_rows(&self, drag: ChatDrag) -> usize {
        closed_up_chat_count(self.sidebar_slots().len(), drag.rows)
    }

    fn closed_up_rows_shown(&self, drag: ChatDrag) -> usize {
        self.closed_up_rows(drag)
            .saturating_sub(drag.first_row)
            .min(self.sidebar_capacity())
            .max(1)
    }

    /// Computes the restored `first_row` when the stack expands back into rows, compensating for
    /// collapsed rows above the slot minus stack rows above the pointer so a no-op drop preserves
    /// scroll position.
    fn opened_out_first_row(&self, drag: ChatDrag) -> usize {
        let block = self.chat_drag_block(drag);
        let inside = self
            .visible_chats()
            .into_iter()
            .filter(|position| block.contains(position))
            .position(|position| position == drag.index)
            .unwrap_or(0);
        let short = ((drag.grab - drag.grip) / f64::from(chat_row_height() + CHAT_ROW_GAP))
            .round()
            .max(0.0) as usize;
        drag.first_row.saturating_add(inside).saturating_sub(short)
    }

    pub(super) fn sidebar_capacity(&self) -> usize {
        sidebar_chat_capacity(
            usage_adjusted_height(self.height, self.usage.len(), self.settings.maintainer_mode),
            self.settings.maintainer_mode,
        )
    }

    /// Scrolls the closed-up list by `rows` during an active drag while keeping the held stack
    /// stationary under the pointer so the target slot moves with the scroll; returns `false` if
    /// none is active.
    pub(super) fn scroll_carried_chats(&mut self, rows: i32) -> bool {
        let Some(mut drag) = self.moving_chat_drag() else {
            return false;
        };
        let sidebar = self.sidebar_rows();
        let first = closed_up_scroll(
            drag.first_row,
            rows,
            closed_up_chat_count(sidebar.len(), drag.rows),
            self.sidebar_capacity(),
        );
        if first != drag.first_row {
            drag.group = drag.group.map(|hold| {
                hold.scrolled(
                    first as isize - drag.first_row as isize,
                    f64::from(chat_row_height() + CHAT_ROW_GAP),
                )
            });
            drag.first_row = first;
            let sidebar = if self.follow_group_hold(&mut drag) {
                self.sidebar_rows()
            } else {
                sidebar
            };
            drag.index = self.drag_chat_to_rows(drag, &sidebar);
            self.pointer_drag = Some(DragTarget::ChatRow(drag));
            self.frames.invalidate();
        }
        true
    }

    /// Returns the next autoscroll deadline when a carried stack is held past either end of the
    /// list, polled each event-loop turn to step one row per interval.
    pub(super) fn chat_drag_scroll_deadline(&self) -> Option<Instant> {
        let drag = self.moving_chat_drag()?;
        let since = drag.scrolled_at?;
        let stride = f64::from(chat_row_height() + CHAT_ROW_GAP);
        let first = f64::from(chat_list_top(self.settings.maintainer_mode));
        let last = first + self.sidebar_capacity().max(1).saturating_sub(1) as f64 * stride;
        let overshoot = (first - drag.top()).max(drag.top() - last).max(0.0);
        chat_drag_scroll_interval(overshoot, stride).map(|interval| since + interval)
    }

    pub(crate) fn scroll_held_chat_stack(&mut self) {
        let Some(mut drag) = self.moving_chat_drag() else {
            return;
        };
        // Use viewport geometry to detect overshoot on every UI turn without rebuilding the roster.
        let shown = self.sidebar_capacity().max(1);
        let stride = f64::from(chat_row_height() + CHAT_ROW_GAP);
        let first = f64::from(chat_list_top(self.settings.maintainer_mode));
        let last = first + (shown.saturating_sub(1)) as f64 * stride;
        let top = drag.top();
        let (direction, overshoot) = if top < first && drag.first_row > 0 {
            (-1, first - top)
        } else if top > last
            && drag.first_row
                < self
                    .closed_up_rows(drag)
                    .saturating_sub(self.sidebar_capacity())
        {
            (1, top - last)
        } else {
            (0, 0.0)
        };
        let Some(interval) = chat_drag_scroll_interval(overshoot, stride) else {
            if drag.scrolled_at.take().is_some() {
                self.pointer_drag = Some(DragTarget::ChatRow(drag));
            }
            return;
        };
        let now = seeddesk_core::clock::behaviour();
        match drag.scrolled_at {
            Some(since) if seeddesk_core::clock::behaviour_since(since) >= interval => {
                drag.scrolled_at = Some(now);
                self.pointer_drag = Some(DragTarget::ChatRow(drag));
                self.scroll_carried_chats(direction);
            }
            Some(_) => {}
            None => {
                drag.scrolled_at = Some(now);
                self.pointer_drag = Some(DragTarget::ChatRow(drag));
            }
        }
    }

    pub(super) fn chat_row_top(&self, index: usize) -> Option<i32> {
        let row = self
            .sidebar_slots()
            .iter()
            .position(|&slot| slot == index)?
            .checked_sub(self.sidebar_first_visible)?;
        Some(
            chat_list_top(self.settings.maintainer_mode)
                + i32::try_from(row).unwrap_or(i32::MAX) * (chat_row_height() + CHAT_ROW_GAP),
        )
    }

    /// Moves the dragged block to the slot under its stack and returns the pressed chat's new
    /// index; dropping onto another fan-out group places the block beside it so fan-out groups are
    /// never split.
    pub(super) fn drag_chat_to_row(&mut self, drag: ChatDrag) -> usize {
        let rows = self.sidebar_rows();
        self.drag_chat_to_rows(drag, &rows)
    }

    /// Resolve one reorder against one sidebar snapshot. Its chat rows and
    /// row count must describe the same arrangement.
    fn drag_chat_to_rows(&mut self, drag: ChatDrag, rows: &[ListedChatRow]) -> usize {
        let index = drag.index;
        let visible: Vec<usize> = rows.iter().map(|row| row.index).collect();
        let block = self.chat_drag_block(drag);
        let carried = visible
            .iter()
            .filter(|position| block.contains(position))
            .count();
        let Some(row) = rows.iter().position(|row| block.contains(&row.index)) else {
            return index;
        };
        let dropped = chat_drop_row(
            drag.top(),
            drag.first_row,
            closed_up_chat_count(rows.len(), carried),
            self.sidebar_capacity(),
            self.settings.maintainer_mode,
        );
        if dropped == row {
            return index;
        }
        let listed: Vec<bool> = (0..self.chats.len())
            .map(|position| visible.binary_search(&position).is_ok())
            .collect();
        let mut to = chat_block_destination(&listed, block.clone(), dropped);
        // Held inside its named group's rows, the drag reorders that group
        // and nothing else: the carried chats stay within it.
        if drag.group.is_some_and(|hold| !hold.whole) {
            let group = self.chat_block_at(index);
            to = to.clamp(
                group.start,
                group.end.saturating_sub(block.len()).max(group.start),
            );
        }
        if to == block.start {
            return index;
        }
        // The order the press found is kept the first time the drag changes
        // it, so carrying the row into the conversation can put it back.
        if self.chat_drag_origin.is_none() {
            self.chat_drag_origin = Some(
                self.chats
                    .iter()
                    .map(|entry| entry.identity().to_owned())
                    .collect(),
            );
        }
        // Look up by identity afterwards because gathering may shift the block.
        let pressed = self.chats[index].identity().to_owned();
        let length = block.len();
        self.rearrange_chats(|chats| {
            move_range_in_list(chats, block.start, length, to);
            gather_chat_blocks(chats);
        });
        self.chats
            .iter()
            .position(|entry| entry.identity() == pressed)
            .unwrap_or(index)
    }

    /// Restores the pre-drag chat order and returns `index`'s new position (no-op if nothing
    /// moved); chats added mid-drag have no saved slot and remain at the end in current order.
    pub(super) fn restore_chat_drag_origin(&mut self, index: usize) -> usize {
        let Some(origin) = self.chat_drag_origin.take() else {
            return index;
        };
        let Some(pressed) = self
            .chats
            .get(index)
            .map(|entry| entry.identity().to_owned())
        else {
            return index;
        };
        let places: BTreeMap<&str, usize> = origin
            .iter()
            .enumerate()
            .map(|(place, identity)| (identity.as_str(), place))
            .collect();
        self.rearrange_chats(|chats| {
            chats.sort_by_key(|entry| places.get(entry.identity()).copied().unwrap_or(usize::MAX));
        });
        self.chats
            .iter()
            .position(|entry| entry.identity() == pressed)
            .unwrap_or(index)
    }

    /// Permutes `self.chats` while remapping index-based state (open chat, rename field, held row
    /// press) by chat identity; `rearrange` must only permute, never add or drop chats.
    pub(super) fn rearrange_chats(&mut self, rearrange: impl FnOnce(&mut Vec<ChatEntry>)) {
        let active = self
            .active_chat
            .map(|index| self.chats[index].identity().to_owned());
        let renamed = self
            .rename
            .as_ref()
            .map(|rename| self.chats[rename.index].identity().to_owned());
        let pressed = match self.pointer_drag {
            Some(DragTarget::ChatRow(drag)) => Some(self.chats[drag.index].identity().to_owned()),
            _ => None,
        };
        rearrange(&mut self.chats);
        let position = |chats: &[ChatEntry], identity: &str| {
            chats.iter().position(|entry| entry.identity() == identity)
        };
        let active = active
            .as_deref()
            .and_then(|identity| position(&self.chats, identity));
        self.remap_active_chat_after_permutation(active);
        let renamed = renamed
            .as_deref()
            .and_then(|identity| position(&self.chats, identity));
        match (self.rename.as_mut(), renamed) {
            (Some(rename), Some(index)) => rename.index = index,
            // A permutation never loses a chat, so this cannot happen; a
            // rename field with nowhere to land is dropped rather than left
            // pointing at whichever chat took the position over.
            (Some(_), None) => self.rename = None,
            (None, _) => {}
        }
        // A press let go without leaving its row clicks the chat it was
        // pressed on, whichever place that chat holds now.
        let pressed = pressed
            .as_deref()
            .and_then(|identity| position(&self.chats, identity));
        if let (Some(DragTarget::ChatRow(drag)), Some(index)) =
            (self.pointer_drag.as_mut(), pressed)
        {
            drag.index = index;
        }
        self.frames.invalidate();
    }

    /// Remap UI indices by identity and purge retry queues so late worker results cannot act on
    /// shifted slots.
    pub(super) fn remove_chat_entry_by_identity(&mut self, identity: &str) -> bool {
        let Some(removed) = self
            .chats
            .iter()
            .position(|entry| entry.identity() == identity)
        else {
            return false;
        };
        if self.chats.unasked_change_keeps(identity) {
            if self.active_chat == Some(removed) {
                self.transition_active_chat(None);
            }
            return self
                .readiness
                .held
                .removed_chats
                .insert(identity.to_owned());
        }
        self.readiness.held.removed_chats.remove(identity);
        let active = self
            .active_chat
            .map(|index| self.chats[index].identity().to_owned());
        let renamed = self
            .rename
            .as_ref()
            .map(|rename| self.chats[rename.index].identity().to_owned());
        let dragged = match self.pointer_drag {
            Some(DragTarget::ChatRow(drag)) => Some(self.chats[drag.index].identity().to_owned()),
            _ => None,
        };
        if self.active_chat == Some(removed) {
            self.transition_active_chat(None);
        }
        self.chats.remove(removed);
        self.readiness.cleanup_retry.remove(identity);
        self.readiness.known_dirty = true;
        let position = |chats: &[ChatEntry], candidate: &str| {
            chats.iter().position(|entry| entry.identity() == candidate)
        };
        let active = active
            .as_deref()
            .filter(|candidate| *candidate != identity)
            .and_then(|candidate| position(&self.chats, candidate));
        self.remap_active_chat_after_permutation(active);
        let renamed = renamed
            .as_deref()
            .filter(|candidate| *candidate != identity)
            .and_then(|candidate| position(&self.chats, candidate));
        match (self.rename.as_mut(), renamed) {
            (Some(rename), Some(index)) => rename.index = index,
            (Some(_), None) => self.rename = None,
            (None, _) => {}
        }
        if let Some(dragged) = dragged {
            match position(&self.chats, &dragged) {
                Some(index) => {
                    // The block the drag is carrying may have just lost one of
                    // its chats, so what it holds is counted again.
                    if let Some(DragTarget::ChatRow(mut drag)) = self.pointer_drag {
                        drag.index = index;
                        let block = self.chat_drag_block(drag);
                        drag.rows = self
                            .visible_chats()
                            .iter()
                            .filter(|position| block.contains(position))
                            .count()
                            .max(1);
                        self.pointer_drag = Some(DragTarget::ChatRow(drag));
                    }
                }
                None => {
                    self.pointer_drag = None;
                    self.chat_drag_origin = None;
                    self.store_deferred_chat_order();
                }
            }
        }
        if self
            .chat_menu
            .as_ref()
            .is_some_and(|menu| menu.chat == identity)
        {
            self.chat_menu = None;
        }
        if self.duplicate_source.as_deref() == Some(identity)
            || self.fleet_target.as_deref() == Some(identity)
        {
            self.close_picker();
        }
        if self.restored_active_chat.as_deref() == Some(identity) {
            self.restored_active_chat = None;
        }
        self.deselect_chat(identity);
        self.restored_drafts.remove(identity);
        self.unreadable_chat_logs.remove(identity);
        self.guardian_recovery_queue
            .retain(|candidate| candidate != identity);
        self.guardian_recovery_attempted.remove(identity);
        self.guardian_recovery_backoff.remove(identity);
        self.pending_workspace_cleanups.remove(identity);
        self.workspace_cleanup_failures.remove(identity);
        self.pending_attachment_chats.remove(identity);
        self.dropped_files.remove(identity);
        // Keep clipboard admission reserved until the reader finishes, even after chat removal.
        if self.file_drop_target.as_deref() == Some(identity) {
            self.file_drop_target = None;
        }
        self.staged_attachments
            .retain(|(attachment, _)| attachment.reference().chat_identity != identity);
        self.abandoned_attachments
            .retain(|attachment| attachment.reference().chat_identity != identity);
        self.deferred_attachment_stages
            .retain(|attachment| attachment.chat_identity != identity);
        if self.shared_tail_reservation.as_deref() == Some(identity) {
            self.shared_tail_reservation = None;
        }
        if self
            .workers
            .workspace_observation_pending
            .as_ref()
            .is_some_and(|(_, candidate)| candidate == identity)
        {
            self.workers.workspace_observation_pending = None;
        }
        if self.chats.is_empty() {
            self.workspace_cleanup_cursor = 0;
        } else {
            self.workspace_cleanup_cursor %= self.chats.len();
        }
        self.clamp_sidebar_scroll();
        self.frames.invalidate();
        true
    }

    /// Assigns `group` in memory and in the shared store unless the chat already belongs to a group
    /// (only Group/Ungroup moves existing members); store write failures are logged without rolling
    /// back the in-memory group.
    pub(super) fn join_chat_group(&mut self, index: usize, group: &str) {
        if self.chats[index].chat.group.is_some() {
            return;
        }
        self.chats[index].chat.group = Some(group.to_owned());
        self.chats[index].chat.bump_sidecar_revision();
        let identity = self.chats[index].identity().to_owned();
        let store = self.chat_store.clone();
        let group = group.to_owned();
        let target = identity.clone();
        let written = group.clone();
        let queued = self.filesystem(
            format!("group:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving chat group…"),
            move || store.write_chat_group(&target, &written),
            move |window, result| {
                if let Err(error) = result {
                    let _ = diagnostic_line(format!(
                        "mutator_chat_group_unstored chat={identity} reason={}\n",
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default(),
                    ));
                    window.notice = Some(Notice::navigation_detail(
                        "notice.could_not_save_the_chat_group_415027",
                        format!("{error:#}"),
                    ));
                } else if let Some(entry) = window.chats.by_identity_mut(&identity) {
                    entry.chat.group = Some(group);
                    entry.chat.bump_sidecar_revision();
                }
            },
        );
        self.disk_error(queued);
    }

    /// Only persist changed working-list places; archived/deleting chats keep their old places to
    /// avoid mass sidecar rewrites.
    pub(super) fn store_chat_order(&mut self) {
        let mut moved: Vec<(usize, String, u32)> = Vec::new();
        let places = working_list_places(
            self.chats
                .iter()
                .map(|entry| (entry.identity(), unlisted_chat(entry))),
        );
        for (index, (identity, place)) in places.enumerate() {
            let Some(place) = place else {
                continue;
            };
            if self.chats[index].chat.order == Some(place) {
                continue;
            }
            moved.push((index, identity.to_owned(), place));
        }
        if moved.is_empty() {
            return;
        }
        let store = self.chat_store.clone();
        let queued = self.filesystem_once(
            "chat-order".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving chat order…"),
            move || {
                let places: Vec<_> = moved
                    .iter()
                    .map(|(_, identity, place)| (identity.as_str(), *place))
                    .collect();
                let results = store.write_chat_orders(&places);
                (moved, results)
            },
            |window, (moved, results)| {
                let mut failed = false;
                for ((index, identity, place), result) in moved.into_iter().zip(results) {
                    match result {
                        Ok(()) => {
                            // The chat usually still stands where it stood
                            // when its place was sent; a drag meanwhile is
                            // the exception, and is looked up by identity.
                            let index = if window
                                .chats
                                .get(index)
                                .is_some_and(|entry| entry.identity() == identity)
                            {
                                Some(index)
                            } else {
                                window.chats.index_of(&identity)
                            };
                            if let Some(entry) = index.and_then(|index| window.chats.get_mut(index))
                            {
                                entry.chat.set_sidebar_order(place);
                            }
                        }
                        Err(error) => {
                            failed = true;
                            window.notice = Some(Notice::navigation_detail(
                                "notice.could_not_store_the_order_the_chats_are_listed_i_8a600c",
                                format!("{error:#}"),
                            ))
                        }
                    }
                }
                // Flush any reordering that occurred while the disk write was in flight.
                if !failed {
                    window.store_chat_order();
                }
            },
        );
        self.disk_error(queued);
    }

    pub(crate) fn handle_pointer_drag(&mut self, position: (f64, f64)) {
        match self.pointer_drag {
            None => {}
            Some(DragTarget::ChatRow(mut drag)) => {
                drag.pointer = position;
                drag.action =
                    chat_drag_action(drag.action, drag.pressed, position, self.sidebar_width);
                match drag.action {
                    ChatDragAction::Reorder if drag.reorderable => {
                        // The person now arranges the list itself.
                        if self.chats.sidebar_is_held() {
                            self.release_held_sidebar();
                            let Some(DragTarget::ChatRow(settled)) = self.pointer_drag else {
                                return;
                            };
                            drag.index = settled.index;
                        }
                        self.follow_group_hold(&mut drag);
                        drag.grab = chat_stack_grab(
                            drag.grab,
                            drag.grip,
                            position.1,
                            self.settings.maintainer_mode,
                        );
                        drag.index = self.drag_chat_to_row(drag);
                    }
                    // Over the conversation the dragged chat becomes a link, and `Cancelled`
                    // distrusts the gesture; both restore the pre-drag list order regardless of
                    // prior sidebar moves.
                    ChatDragAction::Link | ChatDragAction::Cancelled => {
                        drag.index = self.restore_chat_drag_origin(drag.index);
                    }
                    ChatDragAction::Pending | ChatDragAction::Reorder => {}
                }
                // The lifted row, the carried badge, and the field it may
                // enter all follow the pointer, so a press that has left its
                // row redraws wherever it now is.
                if drag.moved() {
                    self.frames.invalidate();
                }
                self.pointer_drag = Some(DragTarget::ChatRow(drag));
            }
            Some(DragTarget::Scrollbar(drag)) => self.drag_scrollbar(drag, position),
            Some(DragTarget::ShownText) => self.drag_shown_text(position),
            Some(DragTarget::SidebarDivider(drag)) => self.drag_sidebar_divider(drag, position),
            Some(DragTarget::MessageFieldEdge(drag)) => {
                self.drag_message_field_edge(drag, position);
            }
            Some(DragTarget::MessageField(sweep)) => {
                let caret = self.message_field_caret_at(sweep.reached(position));
                let byte = caret.byte;
                let Some(chat) = self.field_chat_mut() else {
                    return;
                };
                let input = &mut chat.input;
                let moved = match sweep.word {
                    Some(word) => input.drag_word(word.range(), byte),
                    None => {
                        let before = (input.caret_position(), input.anchor());
                        input.place_caret_position(caret, true);
                        before != (input.caret_position(), input.anchor())
                    }
                };
                if moved {
                    self.restart_caret();
                }
            }
            Some(DragTarget::NewAppField { field, sweep }) => {
                self.drag_new_app_field(field, sweep, position);
            }
            Some(DragTarget::TitleBar(mut press)) => {
                if !press.carried && title_bar_press_travels(press.pressed, position) {
                    // The press is a move after all, so it is no longer the
                    // first half of anything: the window is about to leave the
                    // spot a second press would have to land on.
                    self.last_press = None;
                    self.begin_window_move(press.serial);
                    press.carried = true;
                }
                self.pointer_drag = Some(DragTarget::TitleBar(press));
            }
            Some(DragTarget::Transcript(Some(word))) => {
                let Some(index) = self.active_chat else {
                    return;
                };
                let Some(reached) = self.transcript_word(position) else {
                    return;
                };
                if let Some(selection) = self.chats[index].chat.selection.as_mut() {
                    if selection.drag_word(word, reached) {
                        self.frames.invalidate();
                    }
                }
            }
            Some(DragTarget::Transcript(None)) => {
                let Some(index) = self.active_chat else {
                    return;
                };
                let original_scroll = self.chats[index].chat.scroll;
                let first_drag = self.chats[index]
                    .chat
                    .selection
                    .is_some_and(|selection| selection.is_empty());
                if first_drag {
                    self.chats[index].chat.scroll = self.transcript_scroll_held_here(index);
                }
                // Resolve against the held viewport. A click or motion that
                // selects no text keeps following the live edge.
                let position = self.transcript_position(position);
                let chat = &mut self.chats[index].chat;
                if let Some(selection) = chat.selection.as_mut() {
                    if position.is_some_and(|position| selection.drag_to(position)) {
                        self.frames.invalidate();
                    }
                    if first_drag && selection.is_empty() {
                        chat.scroll = original_scroll;
                    }
                }
            }
            Some(DragTarget::SettingsCpuTarget { .. }) => self.drag_cpu_target(position),
            Some(DragTarget::SettingsMountPaths) => {
                let Some(position) = self.settings_mount_position(position) else {
                    return;
                };
                if let Some(selection) = self.settings.selection.as_mut() {
                    if selection.drag_to(position) {
                        self.frames.invalidate();
                    }
                }
            }
            Some(DragTarget::WorktreePath) => self.drag_worktree_path_selection(position),
            Some(DragTarget::ManagerEntryText) => {
                let Some(position) = self.manager_detail_position(position) else {
                    return;
                };
                let Some(detail) = self.manager_detail.as_mut() else {
                    return;
                };
                if let Some(selection) = detail.selection.as_mut() {
                    if selection.drag_to(position) {
                        self.frames.invalidate();
                    }
                }
            }
            Some(DragTarget::WishlistText) => self.drag_wishlist_selection(position),
            Some(DragTarget::ChangedFilesText(_)) => self.drag_changed_files_selection(position),
            Some(DragTarget::PlanCardText(_)) => self.drag_plan_card_selection(position),
            Some(DragTarget::PlanViewText) => self.drag_plan_view_selection(position),
            Some(DragTarget::QuestionText(_)) => self.drag_question_text_selection(position),
            Some(DragTarget::TemplateMessage(sweep)) => {
                self.drag_template_message(sweep, position);
            }
            Some(DragTarget::KeepGoingGoal(sweep)) => {
                self.drag_keep_going_goal(sweep, position);
            }
        }
    }

    /// Ends the active pointer drag; `released` distinguishes an actual button release (triggering
    /// click routing on unmoved chat-row presses) from pointer leave, and clears empty text
    /// selections.
    pub(crate) fn end_pointer_drag(&mut self, released: bool) {
        self.selection_performance
            .end(super::selection_performance::monotonic_us());
        // Where the divider was left, once, rather than once for every pixel
        // it travelled through: the gesture is what happened.
        if matches!(self.pointer_drag, Some(DragTarget::SidebarDivider(_))) {
            let _ = diagnostic_line(format!(
                "mutator_sidebar_divider_moved width={}\n",
                self.sidebar_width
            ));
            // The line is drawn lit for as long as it is being carried, so
            // letting go of it is a repaint even when the pointer came to
            // rest without moving anything.
            self.frames.invalidate();
        }
        let ended = self.pointer_drag.take();
        if let Some(DragTarget::ShownText) = ended {
            self.release_shown_text();
        }
        if let Some(DragTarget::SettingsCpuTarget { restore }) = ended {
            self.store_cpu_target(restore);
        }
        if let Some(DragTarget::WorktreePath) = ended {
            let swept = self
                .worktree_path_selection
                .is_some_and(|selection| !selection.is_empty());
            if released && !swept {
                self.open_active_worktree();
            }
        }
        // A question-card press is both a click and a sweep: releasing with zero selected
        // characters clicks the row, while sweeping at least one character keeps the text selection
        // instead.
        if let Some(DragTarget::QuestionText(choice)) = ended {
            self.end_question_text_selection(choice, released);
        }
        if let Some(DragTarget::PlanCardText(press)) = ended {
            self.end_plan_card_selection(press, released);
        }
        if let Some(DragTarget::ChangedFilesText(file)) = ended {
            let swept = self
                .active_changed_files()
                .and_then(|panel| panel.selection)
                .is_some_and(|selection| !selection.is_empty());
            if let Some(file) = file.filter(|_| released && !swept) {
                self.open_changed_file(file);
            }
            self.adopt_pending_changed_files_authors();
        }
        if let Some(DragTarget::ChatRow(drag)) = ended {
            self.chat_drag_origin = None;
            match drag.action {
                ChatDragAction::Reorder if drag.reorderable => {
                    self.settle_chat_drop(drag);
                    self.sidebar_first_visible = self.opened_out_first_row(drag);
                    self.clamp_sidebar_scroll();
                    self.store_chat_order();
                    if let Some(entry) = self.chats.get(drag.index) {
                        let _ = diagnostic_line(format!(
                            "mutator_chat_moved chat={} place={}\n",
                            entry.identity(),
                            drag.index
                        ));
                    }
                }
                ChatDragAction::Link if released => match self.chat_link_drop_at(drag.pointer) {
                    Some(ChatLinkDrop::Chat(target)) => self.attach_chat_link(drag.index, target),
                    Some(ChatLinkDrop::SelectedChats) => {
                        if let Some(link) = self.draft_chat_link(drag.index) {
                            self.attach_chat_link_to_selected_chats(link);
                        }
                    }
                    None => {}
                },
                // A deleted chat's row only keeps its place.
                ChatDragAction::Pending if released && !self.chat_is_gone(drag.index) => {
                    self.click_chat_row(drag.index);
                }
                ChatDragAction::Pending
                | ChatDragAction::Reorder
                | ChatDragAction::Link
                | ChatDragAction::Cancelled => {}
            }
            self.store_deferred_chat_order();
            self.frames.invalidate();
        }
        self.pointer_drag = None;
        if let Some(index) = self.active_chat {
            let chat = &mut self.chats[index].chat;
            if chat.selection.is_some_and(|selection| selection.is_empty()) {
                chat.selection = None;
            }
            if chat
                .plan_selection
                .is_some_and(|selection| selection.is_empty())
            {
                chat.plan_selection = None;
            }
        }
        if self
            .worktree_path_selection
            .is_some_and(|selection| selection.is_empty())
        {
            self.worktree_path_selection = None;
        }
        if self
            .settings
            .selection
            .is_some_and(|selection| selection.is_empty())
        {
            self.settings.selection = None;
        }
        if let Some(detail) = self.manager_detail.as_mut() {
            if detail
                .selection
                .is_some_and(|selection| selection.is_empty())
            {
                detail.selection = None;
            }
        }
        if let Some(panel) = self.changed_files.as_mut() {
            if panel
                .selection
                .is_some_and(|selection| selection.is_empty())
            {
                panel.selection = None;
            }
        }
        // A sweep that ended on a row of the chooser was holding the message
        // pane still; the row the pointer now rests on takes it from here,
        // unless the pane is being written in.
        self.point_template_row();
        // Recomputes hover marks after drag end because a clamped drag (e.g. sidebar divider at its
        // limit) lets the pointer move off the dragged element onto another target.
        self.refresh_hover_marks();
    }

    /// Resolves `key` against the current open chat to return `(chat_id, attachment_path)`; avoids
    /// storing paths in input state so stale keys are rejected if the transcript moved.
    fn transcript_picture_at(&self, key: TranscriptInlayKey) -> Result<(String, PathBuf)> {
        let index = self.active_chat.context("there is no open chat")?;
        let entry = self.chats.get(index).context("the open chat is gone")?;
        let chat = &entry.chat;
        let width = self.transcript_width();
        let height = self.question_transcript_height();
        let layout = layout_transcript(
            &self.font,
            chat,
            self.sidebar_width,
            width,
            height,
            self.transcript_top(),
            self.thinking_step.is_some(),
            chat_background_tasks_block(entry),
            self.field_rows(),
            self.scale,
        );
        let block = layout
            .blocks
            .get(key.block)
            .context("the picture is no longer in the conversation")?;
        let inlay = block
            .inlays
            .get(key.inlay)
            .context("the picture is no longer in its message")?;
        ensure!(
            matches!(&inlay.kind, MessageInlayKind::Picture(_)),
            "the attached item is not a picture"
        );
        let path = block
            .message
            .text
            .get(inlay.expansion.clone())
            .map(PathBuf::from)
            .context("the picture path is no longer in its message")?;
        ensure!(
            path.is_absolute(),
            "the attached picture path is not absolute"
        );
        Ok((entry.identity().to_owned(), path))
    }

    pub(super) fn picture_viewer_decode_area(&self) -> (u32, u32) {
        let mut area =
            picture_viewer_layout(self.sidebar_width, self.width, self.height).drawing_area();
        for output in self.output_state.outputs() {
            if let Some(info) = self.output_state.info(&output) {
                let size = info.logical_size.or_else(|| {
                    info.modes.iter().find(|mode| mode.current).map(|mode| {
                        (
                            mode.dimensions.0 / info.scale_factor.max(1),
                            mode.dimensions.1 / info.scale_factor.max(1),
                        )
                    })
                });
                if let Some((width, height)) = size {
                    let output_area = picture_viewer_layout(
                        self.sidebar_width,
                        width.max(1) as u32,
                        height.max(1) as u32,
                    )
                    .drawing_area();
                    let scale = info.scale_factor.max(1) as u32;
                    area.0 = area.0.max(output_area.0.saturating_mul(scale));
                    area.1 = area.1.max(output_area.1.saturating_mul(scale));
                }
            }
        }
        area
    }
    pub(super) fn refresh_picture_viewer_area(&mut self) {
        let area = self.picture_viewer_decode_area();
        let Some(viewer) = self.active_picture_viewer() else {
            return;
        };
        if area.0 <= viewer.decoded_area.0 && area.1 <= viewer.decoded_area.1 {
            return;
        }
        let path = viewer.picture.clone();
        let linked = viewer.linked;
        let identity = viewer.chat.clone();
        let epoch = self.picture_viewer_epoch;
        let appearance = WindowAppearance::of_this_thread();
        let queued = self.filesystem_once(
            "picture-viewer".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Loading picture…"),
            {
                let path = path.clone();
                move || appearance.draw(|| auxiliary::read_full_picture(&path, linked, area))
            },
            move |window, result| {
                if window.picture_viewer_epoch != epoch {
                    return;
                }
                if let Some(viewer) = window
                    .picture_viewer
                    .as_mut()
                    .filter(|viewer| viewer.chat == identity && viewer.picture == path)
                {
                    match result {
                        Ok(image) => {
                            viewer.image = image;
                            viewer.decoded_area = area;
                            window.frames.invalidate();
                        }
                        Err(error) => {
                            window.notice = Some(Notice::navigation_detail(
                                "notice.could_not_open_the_picture_18861e",
                                format!("{error:#}"),
                            ));
                            window.frames.invalidate();
                        }
                    }
                }
            },
        );
        self.disk_error(queued);
    }

    pub(super) fn open_transcript_picture(&mut self, key: TranscriptInlayKey) {
        if self.refuse_quarantine_opening() {
            return;
        }
        let (identity, path) = match self.transcript_picture_at(key) {
            Ok(target) => target,
            Err(error) => {
                self.notice = Some(Notice::navigation_detail(
                    "notice.could_not_open_the_picture_18861e",
                    format!("{error:#}"),
                ));
                self.frames.invalidate();
                return;
            }
        };
        self.open_picture_path(identity, path, false);
    }

    fn open_picture_path(&mut self, identity: String, path: PathBuf, linked: bool) {
        let target = identity.clone();
        let area = self.picture_viewer_decode_area();
        let epoch = self.picture_viewer_epoch;
        let appearance = WindowAppearance::of_this_thread();
        let queued = self.filesystem_once(
            "picture-viewer".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Loading picture…"),
            move || -> Result<_> {
                let image =
                    appearance.draw(|| auxiliary::read_full_picture(&path, linked, area))?;
                Ok(PictureViewer {
                    chat: target,
                    picture: path,
                    linked,
                    image,
                    decoded_area: area,
                })
            },
            move |window, result| {
                if window.picture_viewer_epoch != epoch
                    || window
                        .active_entry()
                        .is_none_or(|entry| entry.identity() != identity)
                {
                    return;
                }
                match result {
                    Ok(viewer) => {
                        window.close_chat_menu();
                        window.close_picture_menu();
                        window.close_changed_files();
                        window.picture_viewer = Some(viewer);
                        window.refresh_picture_viewer_area();
                        window.frames.invalidate();
                        window.enforce_ui_projection_budget(window.active_chat);
                        let _ = diagnostic_line("mutator_picture_opened\n".to_owned());
                    }
                    Err(error) => {
                        let text = format!("Could not open the picture: {error:#}");
                        if let Some(index) = window.active_chat {
                            window.report_chat_failure(index, text);
                        } else {
                            window.notice = Some(Notice::raw(text));
                        }
                        window.frames.invalidate();
                        let _ = diagnostic_line(format!(
                            "mutator_picture_open_failed reason={}\n",
                            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                        ));
                    }
                }
            },
        );
        self.disk_error(queued);
    }

    /// Opens the picture context menu for transcript inlay `key`, or for the full-picture card when
    /// `key` is `None`; closes competing popups while intentionally keeping the full-picture card
    /// open.
    pub(super) fn open_picture_menu(
        &mut self,
        key: Option<TranscriptInlayKey>,
        position: (f64, f64),
    ) {
        self.close_chat_menu();
        self.close_handover_menu();
        self.close_usage_menu();
        let picture = match key {
            Some(key) => self
                .transcript_picture_at(key)
                .map(|(chat, path)| (chat, path, false)),
            None => self
                .active_picture_viewer()
                .map(|viewer| (viewer.chat.clone(), viewer.picture.clone(), viewer.linked))
                .context("the complete picture is no longer open"),
        };
        let (chat, picture, linked) = match picture {
            Ok(picture) => picture,
            Err(error) => {
                self.close_picture_menu();
                self.notice = Some(Notice::navigation_detail(
                    "notice.could_not_open_the_picture_s_menu_3775b6",
                    format!("{error:#}"),
                ));
                self.frames.invalidate();
                return;
            }
        };
        let at = (
            position.0.floor().clamp(0.0, f64::from(i32::MAX)) as i32,
            position.1.floor().clamp(0.0, f64::from(i32::MAX)) as i32,
        );
        let menu = PictureMenu {
            chat,
            picture,
            linked,
            at,
        };
        // The layout goes into the record the way the chat-row menu's does,
        // so every row this menu offers can be required where it offers it.
        let _ = diagnostic_line(format!(
            "mutator_picture_menu_opened chat={} {}\n",
            menu.chat,
            picture_menu_layout(&menu, self.width, self.height)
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
        self.picture_menu = Some(menu);
        self.frames.invalidate();
    }

    pub(super) fn close_picture_menu(&mut self) {
        if self.picture_menu.take().is_some() {
            self.frames.invalidate();
            let _ = diagnostic_line("mutator_picture_menu_closed\n".to_owned());
        }
    }

    /// Dismisses the picture menu on a secondary press outside it; secondary presses on the menu
    /// itself are ignored because menu items respond only to the primary button.
    pub(super) fn put_picture_menu_away_from(&mut self, position: (f64, f64)) {
        let on_menu = self.active_picture_menu().is_some_and(|menu| {
            picture_menu_layout(menu, self.width, self.height)
                .card
                .contains(position.0, position.1)
        });
        if !on_menu {
            self.close_picture_menu();
        }
    }

    /// Returns the picture menu only while its target chat remains active and uncovered, matching
    /// the visibility conditions of the complete-picture card.
    pub(super) fn active_picture_menu(&self) -> Option<&PictureMenu> {
        let menu = self.picture_menu.as_ref()?;
        (!self.content_panel_open()
            && self.picker.is_none()
            && self.template_dialog.is_none()
            && !self.modal_consent_open()
            && self.active_entry()?.identity() == menu.chat)
            .then_some(menu)
    }

    /// Opens the model-button context menu (targeting the open chat, or all selected chats under
    /// multi-selection) and dismisses any other open popup.
    pub(super) fn open_handover_menu(&mut self, model: AgentModel, position: (f64, f64)) {
        self.close_chat_menu();
        self.close_picture_menu();
        self.close_account_menu();
        self.close_chat_settings_menu();
        self.close_usage_menu();
        let chat = if self.multi_selection_shown() {
            None
        } else {
            match self.active_entry() {
                Some(entry) if entry.chat.agent.is_mixed() => Some(entry.identity().to_owned()),
                _ => {
                    self.close_handover_menu();
                    return;
                }
            }
        };
        let at = (
            position.0.floor().clamp(0.0, f64::from(i32::MAX)) as i32,
            position.1.floor().clamp(0.0, f64::from(i32::MAX)) as i32,
        );
        let standing = self.handover_menu.take();
        let text = self.control_text_at(position);
        self.handover_menu = standing;
        let menu = HandoverMenu {
            chat,
            model,
            at,
            text,
        };
        let _ = diagnostic_line(format!(
            "mutator_handover_menu_opened chat={} model={} {}\n",
            menu.chat.as_deref().unwrap_or("selected"),
            model.context_key(),
            handover_menu_layout(&menu, self.width, self.height)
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
        self.handover_menu = Some(menu);
        self.frames.invalidate();
    }

    pub(super) fn close_handover_menu(&mut self) {
        if self.handover_menu.take().is_some() {
            self.frames.invalidate();
            let _ = diagnostic_line("mutator_handover_menu_closed\n".to_owned());
        }
    }

    pub(super) fn put_handover_menu_away_from(&mut self, position: (f64, f64)) {
        let on_menu = self.active_handover_menu().is_some_and(|menu| {
            handover_menu_layout(menu, self.width, self.height)
                .card
                .contains(position.0, position.1)
        });
        if !on_menu {
            self.close_handover_menu();
        }
    }

    pub(super) fn active_handover_menu(&self) -> Option<&HandoverMenu> {
        let menu = self.handover_menu.as_ref()?;
        let still_shown = match menu.chat.as_deref() {
            Some(chat) => {
                !self.multi_selection_shown()
                    && self.active_entry().is_some_and(|entry| {
                        entry.identity() == chat && entry.chat.agent.is_mixed()
                    })
            }
            None => self.multi_selection_shown(),
        };
        (still_shown
            && !self.content_panel_open()
            && self.picker.is_none()
            && self.template_dialog.is_none()
            && !self.modal_consent_open())
        .then_some(menu)
    }

    pub(super) fn act_on_handover_menu(&mut self, item: HandoverMenuItem) {
        let Some(menu) = self.handover_menu.take() else {
            return;
        };
        self.frames.invalidate();
        match item {
            HandoverMenuItem::ToSolo => match menu.chat {
                Some(chat) => {
                    if let Some(index) =
                        self.chats.iter().position(|entry| entry.identity() == chat)
                    {
                        self.convert_chat_to_solo(index, menu.model);
                    }
                }
                None => self.convert_selected_chats_to_solo(menu.model),
            },
            HandoverMenuItem::CopyText => self.copy_menu_text(menu.text),
        }
    }

    /// Opens the context menu for a single-account usage row (dismissing other popups) and returns
    /// `true` if handled—including clicks on the open menu itself—or `false` on aggregate/empty
    /// rows so the press falls through.
    pub(super) fn open_usage_menu(&mut self, position: (f64, f64)) -> bool {
        if self.active_usage_menu().is_some_and(|menu| {
            usage_menu_layout(menu, self.width, self.height)
                .card
                .contains(position.0, position.1)
        }) {
            return true;
        }
        if self.picker.is_some()
            || self.template_dialog.is_some()
            || self.changed_files_open()
            || self.plan_view_open()
            || self.modal_consent_open()
            || self.window_question.is_some()
            || self.chat_menu.as_ref().is_some_and(|menu| {
                chat_menu_layout(menu, self.width, self.height).contains(position.0, position.1)
            })
        {
            return false;
        }
        let Some((index, _)) = usage_row_index_at(
            usage_panel_area_for_rows(
                self.sidebar_width,
                self.height,
                self.usage.len(),
                self.settings.maintainer_mode,
            ),
            position,
            self.usage.len(),
        ) else {
            return false;
        };
        let row = &self.usage[index];
        let (Some(provider), Some(account)) =
            (crate::AccountProvider::of(row.backend), row.account.clone())
        else {
            return false;
        };
        self.close_chat_menu();
        self.close_picture_menu();
        self.close_handover_menu();
        self.close_account_menu();
        self.close_chat_settings_menu();
        self.close_wishlist_menu();
        let at = (
            position.0.floor().clamp(0.0, f64::from(i32::MAX)) as i32,
            position.1.floor().clamp(0.0, f64::from(i32::MAX)) as i32,
        );
        let text = self.control_text_at(position);
        let menu = UsageMenu {
            provider,
            account,
            at,
            text,
        };
        let _ = diagnostic_line(format!(
            "mutator_usage_menu_opened provider={} {}\n",
            provider.diagnostic_name(),
            usage_menu_layout(&menu, self.width, self.height)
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
        self.usage_menu = Some(menu);
        self.frames.invalidate();
        true
    }

    pub(super) fn close_usage_menu(&mut self) {
        if self.usage_menu.take().is_some() {
            self.frames.invalidate();
            let _ = diagnostic_line("mutator_usage_menu_closed\n".to_owned());
        }
    }

    pub(super) fn put_usage_menu_away_from(&mut self, position: (f64, f64)) {
        let on_menu = self.active_usage_menu().is_some_and(|menu| {
            usage_menu_layout(menu, self.width, self.height)
                .card
                .contains(position.0, position.1)
        });
        if !on_menu {
            self.close_usage_menu();
        }
    }

    pub(super) fn active_usage_menu(&self) -> Option<&UsageMenu> {
        let menu = self.usage_menu.as_ref()?;
        (self.picker.is_none() && self.template_dialog.is_none() && !self.modal_consent_open())
            .then_some(menu)
    }

    pub(super) fn act_on_usage_menu(&mut self, item: UsageMenuItem) {
        let Some(menu) = self.usage_menu.take() else {
            return;
        };
        self.frames.invalidate();
        match item {
            UsageMenuItem::OpenInCli => self.open_account_in_cli(menu.provider, menu.account),
            UsageMenuItem::CopyText => self.copy_menu_text(menu.text),
        }
    }

    /// Launches SeedTerm in the repo checkout running `provider`'s CLI signed in as `account`
    /// (overriding the CLI's own active login); resolution and launch run off the window thread,
    /// reporting failures in the global notice band.
    pub(super) fn open_account_in_cli(
        &mut self,
        provider: crate::AccountProvider,
        account: String,
    ) {
        let settings = self.settings_store.clone();
        let executables = self.executables.clone();
        let directory = self.project_root.clone();
        let queued = self.filesystem_once(
            format!("open-cli:{}:{account}", provider.diagnostic_name()),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Opening SeedTerm…"),
            move || -> Result<()> {
                let backend = provider.backend();
                let executable = executables.selected(&settings)?.path(backend).to_path_buf();
                crate::verify_provider_executable(backend, &executable)?;
                let store = crate::AccountsStore::discover(provider)?;
                ensure!(
                    store.read()?.account(&account).is_some(),
                    "That {} account is no longer listed in Settings.",
                    provider.label()
                );
                let command = crate::account_cli_command(
                    &store,
                    &account,
                    &executable,
                    &crate::provider_search_path(&executable)?,
                    std::env::var_os("CLAUDE_CONFIG_DIR").is_some(),
                )?;
                // A provider's CLI is an agent: its tab is marked for the Test Jobs page.
                run_in_seedterm(
                    &directory,
                    &command,
                    crate::frontend::TerminalPurpose::Agent,
                )
            },
            move |window, result| match result {
                Ok(()) => {
                    let _ = diagnostic_line(format!(
                        "mutator_cli_opened provider={}\n",
                        provider.diagnostic_name()
                    ));
                }
                Err(error) => {
                    let _ = diagnostic_line(format!(
                        "mutator_cli_open_failed provider={} error={error:#}\n",
                        provider.diagnostic_name()
                    ));
                    window.notice = Some(Notice::navigation(
                        "notice.open_cli_failed",
                        &[("provider", provider.label())],
                        Some(format!("{error:#}")),
                    ));
                    window.frames.invalidate();
                }
            },
        );
        self.disk_error(queued);
    }

    /// Opens the account dropdown for prepared-opening `line` (closing other popups); snapshots the
    /// window's current known accounts and does not re-read them while open.
    pub(super) fn open_account_menu(&mut self, line: usize) {
        self.close_chat_menu();
        self.close_picture_menu();
        self.close_handover_menu();
        self.close_usage_menu();
        let Some(index) = self.active_chat else {
            return;
        };
        let Some(Some(offer)) =
            prepared_account_offers(&self.chats[index].chat, &self.settings.accounts)
                .into_iter()
                .nth(line)
        else {
            return;
        };
        let Some(control) = self.prepared_fleet_control(PreparedControl::Account { line }) else {
            return;
        };
        let menu = AccountMenu {
            chat: self.chats[index].identity().to_owned(),
            model: offer.model,
            choices: prepared_account_choices(&self.settings.accounts.get(offer.provider).accounts),
            at: (
                control.shown.x,
                control.shown.y.saturating_add(control.shown.height),
            ),
        };
        // Only the shape of the list is recorded: an account's name is the
        // person's own words, and its address never belongs in the record.
        let _ = diagnostic_line(format!(
            "mutator_account_menu_opened chat={} model={} rows={}\n",
            menu.chat,
            offer.model.id(),
            menu.choices.len()
        ));
        self.account_menu = Some(menu);
        self.frames.invalidate();
    }

    pub(super) fn close_account_menu(&mut self) {
        if self.account_menu.take().is_some() {
            self.frames.invalidate();
            let _ = diagnostic_line("mutator_account_menu_closed\n".to_owned());
        }
    }

    pub(super) fn active_account_menu(&self) -> Option<&AccountMenu> {
        let menu = self.account_menu.as_ref()?;
        let entry = self.active_entry()?;
        (!self.content_panel_open()
            && self.picker.is_none()
            && self.template_dialog.is_none()
            && !self.modal_consent_open()
            && entry.identity() == menu.chat
            && entry.chat.opening_awaits_start())
        .then_some(menu)
    }

    pub(super) fn act_on_account_menu(&mut self, item: AccountMenuItem) {
        let Some(AccountMenu {
            chat,
            model,
            choices,
            ..
        }) = self.account_menu.take()
        else {
            return;
        };
        self.frames.invalidate();
        let Some((account, _)) = choices.into_iter().nth(item.0) else {
            return;
        };
        self.choose_prepared_start_account(&chat, model, account);
    }

    pub(super) fn act_on_picture_menu(&mut self, item: PictureMenuItem) {
        let Some(menu) = self.picture_menu.take() else {
            return;
        };
        self.frames.invalidate();
        match item {
            PictureMenuItem::Copy => self.copy_picture(menu.picture, menu.linked),
        }
    }

    /// Copies `picture` to the clipboard byte-for-byte without re-encoding; reads the file off the
    /// window loop and takes the clipboard only after the full read succeeds.
    fn copy_picture(&mut self, picture: PathBuf, linked: bool) {
        let ticket = Arc::new(());
        let completion_ticket = ticket.clone();
        let queued = self.filesystem_once(
            "picture-copy".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Copying picture…"),
            move || {
                auxiliary::read_picture_file(&picture, linked)
                    .map(|(kind, bytes)| (kind, Arc::new(bytes)))
            },
            move |window, result| {
                if !window
                    .pending_picture_copy
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &completion_ticket))
                {
                    return;
                }
                window.pending_picture_copy = None;
                match result {
                    Ok((kind, bytes)) => {
                        let length = bytes.len();
                        if window.set_clipboard_source(ClipboardSource::Picture { kind, bytes }) {
                            let _ = diagnostic_line(format!(
                                "mutator_picture_copied mime={} bytes={length}\n",
                                kind.mime_type,
                            ));
                        }
                    }
                    Err(error) => {
                        let text = format!("Could not copy the picture: {error:#}");
                        if let Some(index) = window.active_chat {
                            window.report_chat_failure(index, text);
                        } else {
                            window.notice = Some(Notice::raw(text));
                        }
                        window.frames.invalidate();
                    }
                }
            },
        );
        if matches!(queued, Ok(true)) {
            self.pending_picture_copy = Some(ticket);
        }
        self.disk_error(queued);
    }

    /// Returns `(label, kind, area)` for `key` for the inspector, reading the same retained
    /// conversation geometry as painting and hit testing without duplicating inlay source data
    /// there.
    pub(super) fn transcript_inlay_widget(
        &self,
        key: TranscriptInlayKey,
    ) -> Option<(String, &'static str, Area)> {
        let index = self.active_chat?;
        let chat = &self.chats[index].chat;
        let width = self.transcript_width();
        let height = self.question_transcript_height();
        let layout = layout_transcript(
            &self.font,
            chat,
            self.sidebar_width,
            width,
            height,
            self.transcript_top(),
            self.thinking_step.is_some(),
            chat_background_tasks_block(&self.chats[index]),
            self.field_rows(),
            self.scale,
        );
        let offset_from_end = layout.offset_from_end(chat.scroll);
        let top = layout
            .visible_blocks(offset_from_end)
            .find(|(index, _)| *index == key.block)
            .map(|(_, top)| top)?;
        let block = layout.blocks.get(key.block)?;
        let inlay = block.inlays.get(key.inlay)?;
        let text_left = bubble_left(self.sidebar_width, width, block) + bubble_text_inset();
        let area = inlay_area(block, inlay, top + bubble_block_drop(), text_left);
        Some(match &inlay.kind {
            MessageInlayKind::Picture(_) => ("Attached picture".to_owned(), "image", area),
            MessageInlayKind::Video(_) => ("Attached video".to_owned(), "video", area),
            MessageInlayKind::Widget { label } => (label.clone(), "badge", area),
        })
    }

    /// Compute link, code-block, and inlay hits from a single layout pass to avoid redundant work
    /// on pointer motion.
    pub(super) fn transcript_hit(&self, position: (f64, f64)) -> TranscriptHit {
        let measured = self.conversation_geometry();
        let position = self.plain_transcript_position_in(position, &measured);
        self.open_conversation(&measured)
            .map_or_else(TranscriptHit::default, |conversation| {
                self.transcript_hit_in(position, &conversation)
            })
    }

    /// [`Self::transcript_hit`] at a `position` already carried into the
    /// conversation's own coordinates.
    pub(super) fn transcript_hit_in(
        &self,
        position: (f64, f64),
        conversation: &OpenConversation<'_>,
    ) -> TranscriptHit {
        let width = conversation.width;
        let layout = &conversation.layout;
        let offset_from_end = conversation.offset_from_end();
        let placed = placed_transcript_lines(layout, self.sidebar_width, width, offset_from_end);
        TranscriptHit {
            link: (position.1 >= f64::from(layout.band_top)
                && position.1 < f64::from(layout.band_bottom))
            .then(|| {
                placed_link_at(
                    &placed,
                    position.0 as f32,
                    position.1.floor() as i32,
                    |inlays, text, size| message_text_width(&self.font, inlays, text, size),
                )
                .cloned()
            })
            .flatten(),
            code: placed_code_block_at(
                layout,
                self.sidebar_width,
                width,
                offset_from_end,
                position.0,
                position.1,
            ),
            inlay: placed_inlay_at(
                layout,
                self.sidebar_width,
                width,
                offset_from_end,
                position.0,
                position.1,
            ),
        }
    }

    /// Returns the fenced block's raw source (before wrapping line breaks or 4-column tab
    /// expansion) for clipboard fidelity, or None if the pointer rests on no block (e.g., if the
    /// conversation shifted before release).
    pub(super) fn transcript_code_at(&self, position: (f64, f64)) -> Result<Option<String>> {
        let Some(hit) = self.transcript_hit(position).code else {
            return Ok(None);
        };
        let Some(index) = self.active_chat else {
            return Ok(None);
        };
        let chat = &self.chats[index].chat;
        let width = self.transcript_width();
        let height = self.question_transcript_height();
        let layout = layout_transcript(
            &self.font,
            chat,
            self.sidebar_width,
            width,
            height,
            self.transcript_top(),
            self.thinking_step.is_some(),
            chat_background_tasks_block(&self.chats[index]),
            self.field_rows(),
            self.scale,
        );
        let Some(code) = laid_out_code(&layout, hit.block) else {
            return Ok(None);
        };
        // A Quarantine chat draws its hidden characters by name, and the copy
        // holds what was drawn.
        let code = if self.chats[index].is_quarantined() {
            markdown::name_hidden_characters(code)
        } else {
            std::borrow::Cow::Borrowed(code)
        };
        let mut copied = String::new();
        copied
            .try_reserve_exact(code.len())
            .context("reserve the copied code block")?;
        copied.push_str(&code);
        Ok(Some(copied))
    }

    pub(super) fn copy_transcript_code(&mut self, position: (f64, f64)) {
        let code = match self.transcript_code_at(position) {
            // The conversation moved out from under the press between the
            // press and the release; nothing was named, so nothing is copied.
            Ok(None) => return,
            Ok(Some(code)) => code,
            Err(error) => {
                let text = format!("Could not copy the code block: {error:#}");
                if let Some(index) = self.active_chat {
                    self.report_chat_failure(index, text);
                } else {
                    self.notice = Some(Notice::raw(text));
                }
                self.frames.invalidate();
                return;
            }
        };
        let _ = diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", code.len()));
        self.set_clipboard(code);
        // The control says what the clipboard is holding, so the frame after
        // the press has something new to say.
        self.frames.invalidate();
    }

    /// Open the retained source behind one compact message bubble in a
    /// separate read-only window. Resolve the block again on release: if the
    /// conversation changed beneath the gesture, no stale index is followed.
    pub(super) fn open_transcript_message(&mut self, block: usize) {
        let Some(index) = self.active_chat else {
            return;
        };
        let request = {
            let entry = &self.chats[index];
            let chat = &entry.chat;
            let width = self.transcript_width();
            let height = self.question_transcript_height();
            let layout = layout_transcript(
                &self.font,
                chat,
                self.sidebar_width,
                width,
                height,
                self.transcript_top(),
                self.thinking_step.is_some(),
                chat_background_tasks_block(entry),
                self.field_rows(),
                self.scale,
            );
            let Some(message) = layout.blocks.get(block).filter(|message| message.shortened) else {
                return;
            };
            MessageReviewRequest {
                label: format!(
                    "{} {}",
                    message_speaker_label(chat, &message.message, message.standing),
                    if chat
                        .history_window
                        .as_ref()
                        .filter(|_| chat.reading_history())
                        .is_some_and(|window| window
                            .portions
                            .get(block)
                            .zip(window.lengths.get(block))
                            .is_some_and(|(portion, length)| portion != &(0..*length)))
                    {
                        "message portion"
                    } else {
                        "message"
                    }
                ),
                content: message.message.text.clone(),
            }
        };
        self.open_message_review(index, request);
    }

    pub(super) fn open_pane_message(&mut self, chat: usize, block: usize) {
        let Some((density, pane)) = self.chat_pane(chat) else {
            return;
        };
        let request = with_pane_density(density, || {
            let layout = self.pane_transcript_layout(&pane);
            let message = layout
                .blocks
                .get(block)
                .filter(|message| message.shortened)?;
            Some(MessageReviewRequest {
                label: format!(
                    "{} message",
                    message_speaker_label(
                        &self.chats[chat].chat,
                        &message.message,
                        message.standing
                    )
                ),
                content: message.message.text.clone(),
            })
        });
        if let Some(request) = request {
            self.open_message_review(chat, request);
        }
    }

    /// Whether the open chat is a Quarantine chat, whose conversation opens
    /// nothing it shows: a link, a picture or a message handed to another
    /// program could carry what its agent read. Says so when it is.
    fn refuse_quarantine_opening(&mut self) -> bool {
        if !self.active_chat_is_quarantined() {
            return false;
        }
        self.refuse_quarantine_opening_notice();
        true
    }

    fn refuse_quarantine_opening_notice(&mut self) {
        self.notice = Some(Notice::navigation_text("notice.quarantine_opens_nothing"));
        self.frames.invalidate();
    }

    pub(super) fn open_message_review(&mut self, index: usize, request: MessageReviewRequest) {
        if self.chats[index].is_quarantined() {
            self.refuse_quarantine_opening_notice();
            return;
        }
        #[cfg(test)]
        if let Some(observer) = &self.message_review_observer {
            observer
                .try_send(request)
                .expect("the headless review observer keeps room for each request");
            return;
        }
        let bytes = request.content.len();
        let chat = self.chats[index].identity().to_owned();
        self.open_auxiliary_window_for(
            Some("notepad"),
            move |token| spawn_message_review(request, token),
            move |this, result| {
                let result = result.and_then(|()| {
                    diagnostic_line(format!("mutator_message_review_opened bytes={bytes}\n"))
                });
                if let Err(error) = result {
                    this.report_failure_for_chat(
                        &chat,
                        format!("Could not open the message for reading: {error:#}"),
                    );
                }
            },
        );
    }

    pub(super) fn open_transcript_link(&mut self, position: (f64, f64)) {
        if self.refuse_quarantine_opening() {
            return;
        }
        let places = self
            .active_chat
            .and_then(|index| self.chats.get(index))
            .map(ChatEntry::link_places);
        let link = self
            .question_link_at(position)
            .or_else(|| self.transcript_hit(position).link);
        let kind = link.as_ref().map(|link| link.kind);
        let result = link
            .context("the link is no longer under the pointer")
            .and_then(|link| match link.kind {
                markdown::LinkKind::Source => {
                    let places = places.context("the open chat has no private worktree")?;
                    let request = parse_file_review_target(&link.destination, &places)?;
                    if auxiliary::is_picture_file_link(&request) {
                        let identity = self
                            .active_entry()
                            .context("the chat is no longer open")?
                            .identity()
                            .to_owned();
                        self.open_picture_path(identity, request.path, true);
                        return Ok(());
                    }
                    let line = request.line.unwrap_or(1);
                    let chat = self.active_entry().map(|entry| entry.identity().to_owned());
                    // The helper reads the file first: text goes to Notepad,
                    // anything else to File Explorer, selected in its folder.
                    // The token must bring forward whichever of them it is.
                    self.open_auxiliary_window_for(
                        None,
                        move |token| spawn_file_review(request, token),
                        move |this, result| {
                            let result = result.and_then(|()| {
                                diagnostic_line(format!(
                                    "mutator_source_review_opened line={line}\n"
                                ))
                            });
                            if let Err(error) = result {
                                let text = format!("Could not open source link: {error:#}");
                                match chat {
                                    Some(chat) => this.report_failure_for_chat(&chat, text),
                                    None => {
                                        this.notice = Some(Notice::raw(text));
                                        this.frames.invalidate();
                                    }
                                }
                            }
                        },
                    );
                    Ok(())
                }
                markdown::LinkKind::Chat => {
                    let identity = markdown::chat_link_identity(&link.destination)
                        .context("the chat link is no longer valid")?;
                    let archived = self.select_linked_chat(identity)?;
                    let _ = diagnostic_line(format!(
                        "mutator_chat_link_opened chat={identity} archived={archived}\n"
                    ));
                    Ok(())
                }
                markdown::LinkKind::Wishlist => {
                    let entry = markdown::wishlist_link_entry(&link.destination)
                        .context("the wishlist link is no longer valid")?;
                    if self.settings.maintainer_mode {
                        self.open_wishlist_entry(entry);
                    } else {
                        self.notice = Some(Notice::navigation_text("notice.needs_maintainer_mode"));
                        self.frames.invalidate();
                    }
                    Ok(())
                }
                markdown::LinkKind::Web => {
                    let chat = self.active_entry().map(|entry| entry.identity().to_owned());
                    self.open_web_address(&link.destination, move |this, error| {
                        let text = format!("Could not open web link: {error:#}");
                        match chat {
                            Some(chat) => this.report_failure_for_chat(&chat, text),
                            None => {
                                this.notice = Some(Notice::raw(text));
                                this.frames.invalidate();
                            }
                        }
                    })
                }
            });
        if let Err(error) = result {
            let text = match kind {
                Some(markdown::LinkKind::Source) => {
                    format!("Could not open source link: {error:#}")
                }
                Some(markdown::LinkKind::Chat) => {
                    format!("Could not open chat link: {error:#}")
                }
                Some(markdown::LinkKind::Wishlist) => {
                    format!("Could not open wishlist link: {error:#}")
                }
                Some(markdown::LinkKind::Web) => format!("Could not open web link: {error:#}"),
                // The pointer left the link before the press was carried out,
                // so there is no kind to name and nothing was opened.
                None => format!("Could not open link: {error:#}"),
            };
            if let Some(index) = self.active_chat {
                self.report_chat_failure(index, text);
            } else {
                self.notice = Some(Notice::raw(text));
            }
            self.frames.invalidate();
        }
    }

    /// Reap every auxiliary process whose independent window has closed.
    /// A process still drawing remains held; an inspection failure is reported
    /// once and its unusable handle is released.
    pub(super) fn reap_auxiliary_windows(&mut self) {
        let failures = reap_auxiliary_children(&mut self.auxiliary_children);
        if !failures.is_empty() {
            self.notice = Some(Notice::raw(failures.join("\n")));
            self.frames.invalidate();
        }
    }

    /// Pins the viewport at its current scroll position so auto-following new messages does not
    /// pull selected text away from under the pointer.
    fn transcript_scroll_held_here(&self, index: usize) -> TranscriptScroll {
        let entry = &self.chats[index];
        let chat = &entry.chat;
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
        layout.held_at(layout.offset_from_top(chat.scroll))
    }

    pub(super) fn transcript_position(&self, position: (f64, f64)) -> Option<TextPosition> {
        self.transcript_text_at(position, |position, _| position)
    }

    pub(super) fn transcript_word(&self, position: (f64, f64)) -> Option<LineSelection> {
        self.transcript_text_at(position, LineSelection::word)
    }

    fn transcript_text_at<T>(
        &self,
        position: (f64, f64),
        answer: impl FnOnce(TextPosition, &str) -> T,
    ) -> Option<T> {
        let position = self.plain_transcript_position(position);
        let index = self.active_chat?;
        let chat = &self.chats[index].chat;
        let width = self.transcript_width();
        let height = self.question_transcript_height();
        let content_top = self.transcript_top();
        let layout = layout_transcript(
            &self.font,
            chat,
            self.sidebar_width,
            width,
            height,
            content_top,
            self.thinking_step.is_some(),
            chat_background_tasks_block(&self.chats[index]),
            self.field_rows(),
            self.scale,
        );
        let placed = placed_transcript_lines(
            &layout,
            self.sidebar_width,
            width,
            layout.offset_from_end(chat.scroll),
        );
        let hit = transcript_position_at(
            &placed,
            position.0 as f32,
            position.1.floor() as i32,
            |inlays, character, size| message_advance(&self.font, inlays, character, size),
        )?;
        // The position was found among these very lines, so the line it
        // addresses is always one of them.
        let line = placed
            .iter()
            .find(|placed| placed.index == hit.line)
            .map_or("", |placed| placed.line.text.as_str());
        Some(answer(hit, line))
    }

    /// Whether the open chat holds a selection at all. Escape gives one up
    /// before it means anything else, so the ladder asks this before it
    /// decides what an Escape does.
    pub(super) fn holds_selection(&self) -> bool {
        self.active_chat.is_some_and(|index| {
            let chat = &self.chats[index].chat;
            chat.selection.is_some()
                || chat.plan_selection.is_some()
                || chat.input.selection().is_some()
        })
    }

    /// Drop whichever selection the window holds. The transcript's goes
    /// first: at most one exists at a time, and it is the one a click in the
    /// message field would have taken over anyway.
    pub(super) fn clear_chat_selection(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        let chat = &mut self.chats[index].chat;
        if chat.selection.take().is_some() | chat.plan_selection.take().is_some() {
            self.frames.invalidate();
            return;
        }
        if chat.input.selection().is_some() {
            chat.input.collapse_selection();
            self.restart_caret();
        }
    }

    /// Give up the innermost thing this window holds open. An Escape with
    /// nothing left to give up does nothing at all: closing this window
    /// belongs to the close control in its title bar.
    pub(super) fn escape(&mut self) {
        if self.settings_open && self.settings.provider_path_edit.take().is_some() {
            self.frames.invalidate();
            return;
        }
        if self.settings_open && self.settings.git_identity.focused.take().is_some() {
            self.frames.invalidate();
            return;
        }
        if self.settings_open && self.cancel_server_directory_edit() {
            return;
        }
        let Some(outcome) = escape_outcome(EscapeState {
            chat_menu_open: self.chat_menu.is_some(),
            picture_menu_open: self.active_picture_menu().is_some(),
            handover_menu_open: self.active_handover_menu().is_some(),
            account_menu_open: self.active_account_menu().is_some()
                || self.active_chat_settings_menu().is_some(),
            usage_menu_open: self.active_usage_menu().is_some(),
            new_app_location_list_open: self
                .new_app
                .as_ref()
                .is_some_and(|form| form.location_list.is_some()),
            picker_pi_model_list_open: self.open_pi_model_list() == Some(PiModelPlace::Picker),
            chat_settings_pi_model_list_open: self.open_pi_model_list()
                == Some(PiModelPlace::ChatSettings),
            changed_files_open: self.changed_files_open(),
            picture_viewer_open: self.picture_viewer_open(),
            picker_open: self.picker.is_some(),
            rename_open: self.rename.is_some(),
            manager_open: self.manager_open,
            account_rename_open: self.settings_open && self.settings.account_rename().is_some(),
            settings_open: self.settings_open,
            find_open: self.find.is_some(),
            holds_selection: self.holds_selection(),
        }) else {
            return;
        };
        match outcome {
            EscapeOutcome::CloseChatMenu => self.close_chat_menu(),
            EscapeOutcome::ClosePictureMenu => self.close_picture_menu(),
            EscapeOutcome::CloseHandoverMenu => self.close_handover_menu(),
            EscapeOutcome::CloseUsageMenu => self.close_usage_menu(),
            EscapeOutcome::CloseAccountMenu => {
                self.close_account_menu();
                self.close_chat_settings_menu();
                self.frames.invalidate();
            }
            EscapeOutcome::CloseChangedFiles => self.close_changed_files(),
            EscapeOutcome::ClosePictureViewer => self.close_picture_viewer(),
            EscapeOutcome::CloseNewAppLocations => self.close_new_app_location_list(),
            EscapeOutcome::ClosePickerPiModels => self.close_pi_model_list(PiModelPlace::Picker),
            EscapeOutcome::CloseChatSettingsPiModels => {
                self.close_pi_model_list(PiModelPlace::ChatSettings);
            }
            EscapeOutcome::ClosePicker => self.close_picker(),
            EscapeOutcome::CancelRename => self.cancel_chat_rename(),
            EscapeOutcome::LeaveMergeManager => self.leave_merge_manager(),
            EscapeOutcome::CancelAccountRename => self.cancel_account_rename(),
            EscapeOutcome::LeaveSettings => self.leave_settings(),
            EscapeOutcome::CloseFind => self.close_find(),
            EscapeOutcome::ClearSelection => self.clear_chat_selection(),
        }
    }

    /// Ends the event loop without stopping running agents (their guardian keeps active chat hosts
    /// alive until idle) and records the closure for post-hoc explanation.
    pub(crate) fn close_window(&mut self) {
        self.gpu_frame_incarnation = uuid::Uuid::new_v4().simple().to_string();
        self.pending_gpu_frame = None;
        self.retire_graphics();
        self.gpu_skip_revision = Some(self.frames.revision());
        let _ = diagnostic_line(format!(
            "mutator_window_closed chats={} running={}\n",
            self.chats.len(),
            self.running_agent_count()
        ));
        // Close drains every retained latest edit, including one which
        // superseded an earlier save, after all earlier transactions settle.
        self.workers.filesystem.close_requested = true;
        self.poll_frontend_drafts();
        self.progress_window_close();
        self.frames.invalidate();
    }

    pub(super) fn running_agent_count(&self) -> usize {
        self.chats
            .iter()
            .filter(|entry| entry.agent_is_running())
            .count()
    }

    /// Leave the Merge Manager view for the conversation underneath it. The
    /// manager keeps running: this window only stops showing it.
    pub(super) fn leave_merge_manager(&mut self) {
        if !self.manager_open {
            return;
        }
        self.manager_open = false;
        self.frames.invalidate();
        self.restart_caret();
        let _ = diagnostic_line("mutator_merge_manager_left\n".to_owned());
    }

    pub(super) fn content_panel_open(&self) -> bool {
        self.manager_open
            || self.settings_open
            || self.wishlist.is_some()
            || self.flake_hunt.is_some()
            || self.release_gate_open
            || self.test_jobs.is_some()
            || self.chat_search.is_some()
    }

    pub(crate) fn empty_state_layout(&self) -> crate::EmptyStateLayout {
        crate::empty_state_layout(
            &self.font,
            self.sidebar_width,
            i32::try_from(self.width).unwrap_or(i32::MAX),
            i32::try_from(self.content_page_height()).unwrap_or(i32::MAX),
            self.content_top(),
            !self.settings.enabled_providers.is_empty(),
        )
    }

    pub(crate) fn set_up_provider_area(&self) -> Option<Area> {
        (self.active_chat.is_none() && self.picker.is_none() && !self.content_panel_open())
            .then(|| self.empty_state_layout().set_up_provider)
            .flatten()
    }

    pub(super) fn changes_control_is_offered(&self) -> bool {
        self.active_chat.is_some()
            && !self.content_panel_open()
            && self.picker.is_none()
            && self.template_dialog.is_none()
            && !self.modal_consent_open()
    }

    /// Offers the VM control for the open chat or multi-selection whenever any included chat is
    /// unarchived; archived chats are excluded because archiving revokes VMs and the host would
    /// refuse re-granting them.
    pub(super) fn vm_control_is_offered(&self) -> bool {
        if self.multi_selection_shown() {
            return self.selection_controls_offered()
                && self.selected_chat_indices().into_iter().any(|index| {
                    !self.chats[index].chat.archived && !self.chats[index].is_quarantined()
                });
        }
        // A Quarantine chat is never granted a VM: its agent may not reach
        // anything outside its sealed cell.
        vm_control_is_offered_for(
            self.changes_control_is_offered() && !self.active_chat_is_quarantined(),
            self.active_entry().is_some_and(|entry| entry.chat.archived),
        )
    }

    pub(super) fn vm_control_view(&self) -> Option<VmControlView> {
        if !self.vm_control_is_offered() {
            return None;
        }
        if self.multi_selection_shown() {
            return Some(self.selection_vm_control().view);
        }
        let index = self.active_chat?;
        let (view, _) = self.chat_vm_control(index);
        Some(view)
    }

    fn chat_vm_control(&self, index: usize) -> (VmControlView, Option<VmControlActionWire>) {
        let status = self.chats[index].shared.vm.clone();
        let phase = status.as_deref_phase();
        let decided = self.vm_control_decision_for(index, status.as_ref());
        let (label, color, action) = match decided {
            Some(decided) => {
                let (label, color) = vm_control_decided_appearance(phase, decided);
                (label, color, None)
            }
            None => vm_control_appearance(phase),
        };
        (
            VmControlView {
                label: label.to_owned(),
                color,
                action,
                decided: decided.is_some(),
                status: status.map(|status| vm_status_summary(&status)),
            },
            decided,
        )
    }

    /// Disables presses while an in-flight decision awaits host answers; otherwise grants VMs to
    /// eligible selected chats first (so existing VMs aren't revoked to grant others) and releases
    /// only when none would grant.
    pub(super) fn selection_vm_control(&self) -> SelectionVmControl {
        let mut grant = Vec::new();
        let mut release = Vec::new();
        let mut decided = None;
        let mut all_ready = true;
        for index in self.selected_chat_indices() {
            if self.chats[index].chat.archived {
                continue;
            }
            let (view, pending) = self.chat_vm_control(index);
            match view.action {
                Some(VmControlActionWire::Grant) => grant.push(index),
                Some(VmControlActionWire::Release) => {
                    all_ready &= matches!(
                        self.chats[index].shared.vm.as_deref_phase(),
                        "ready" | "degraded"
                    );
                    release.push(index);
                }
                None => {}
            }
            decided = decided.or(pending);
        }
        let (label, color, action, chats) = if let Some(decided) = decided {
            let label = match decided {
                VmControlActionWire::Grant => "Granting VMs",
                VmControlActionWire::Release => "Taking VMs away",
            };
            (
                label,
                vm_control_decided_appearance("off", decided).1,
                None,
                Vec::new(),
            )
        } else if !grant.is_empty() {
            (
                "Grant VMs",
                vm_control_appearance("off").1,
                Some(VmControlActionWire::Grant),
                grant,
            )
        } else if !release.is_empty() {
            let phase = if all_ready { "ready" } else { "waiting" };
            (
                "Take VMs away",
                vm_control_appearance(phase).1,
                Some(VmControlActionWire::Release),
                release,
            )
        } else {
            (
                "VMs stopping",
                vm_control_appearance("stopping").1,
                None,
                Vec::new(),
            )
        };
        SelectionVmControl {
            view: VmControlView {
                label: label.to_owned(),
                color,
                action,
                decided: decided.is_some(),
                status: None,
            },
            chats,
        }
    }

    /// Hold timeout starts once the decision is handed to a running host, not while waiting for
    /// host startup.
    pub(super) fn vm_control_decision_for(
        &self,
        index: usize,
        status: Option<&VmStatusWire>,
    ) -> Option<VmControlActionWire> {
        let entry = self.chats.get(index)?;
        let decision = self
            .vm_control_decisions
            .iter()
            .find(|decision| decision.chat_identity == entry.identity())?;
        (entry.shared.vm_decision_awaiting_host.is_some()
            || !vm_control_decision_is_settled(
                vm_decision_answer(decision.pressed_status.as_ref()),
                vm_decision_answer(status),
                seeddesk_core::clock::behaviour_since(decision.pressed_at),
            ))
        .then_some(decision.action)
    }

    /// Stop the control speaking for a VM decision about chat `index` that
    /// will not reach its host.
    pub(super) fn forget_vm_decision(&mut self, index: usize) {
        let identity = self.chats[index].identity();
        let before = self.vm_control_decisions.len();
        self.vm_control_decisions
            .retain(|decision| decision.chat_identity != identity);
        if self.vm_control_decisions.len() != before {
            self.frames.invalidate();
        }
    }

    /// Clears answered or timed-out VM decisions; must run every turn (not only when snapshots
    /// arrive) so unanswered decisions still time out and repaint the control.
    pub(super) fn expire_vm_control_decision(&mut self) {
        let chats = &self.chats;
        let before = self.vm_control_decisions.len();
        self.vm_control_decisions.retain(|decision| {
            chats
                .by_identity(&decision.chat_identity)
                .is_some_and(|entry| {
                    entry.shared.vm_decision_awaiting_host.is_some()
                        || !vm_control_decision_is_settled(
                            vm_decision_answer(decision.pressed_status.as_ref()),
                            vm_decision_answer(entry.shared.vm.as_ref()),
                            seeddesk_core::clock::behaviour_since(decision.pressed_at),
                        )
                })
        });
        if self.vm_control_decisions.len() != before {
            self.frames.invalidate();
        }
    }

    /// The first content row after this window's complete wrapped notice.
    /// Pointer routing and rendering both use this value so expanding a
    /// diagnostic never leaves invisible controls under the banner.
    pub(crate) fn content_viewport(&self) -> Option<crate::ContentViewport> {
        if !self.content_panel_open() || self.vm_screen_window.is_some() {
            return None;
        }
        if self.settings_open {
            return crate::ContentViewport::with_minimum(
                self.sidebar_width,
                self.width as i32,
                self.height as i32,
                self.raw_content_top(),
                self.content_surface_scroll,
                crate::settings_page_minimum_height(
                    &self.font,
                    self.sidebar_width,
                    self.width as i32,
                    self.raw_content_top(),
                    &self.settings,
                ),
            );
        }
        if self.chat_search.is_some() {
            return crate::ContentViewport::with_minimum(
                self.sidebar_width,
                self.width as i32,
                self.height as i32,
                self.raw_content_top(),
                self.content_surface_scroll,
                crate::chat_search_minimum_height(
                    self.sidebar_width,
                    self.width.saturating_sub(20),
                ),
            );
        }
        crate::ContentViewport::new(
            self.sidebar_width,
            self.width as i32,
            self.height as i32,
            self.raw_content_top(),
            self.content_surface_scroll,
        )
    }

    pub(crate) fn content_page_height(&self) -> u32 {
        self.content_viewport().map_or(self.height, |layout| {
            (layout.page_height + layout.origin).max(1) as u32
        })
    }

    pub(crate) fn scroll_content_surface(&mut self, pixels: i32) {
        if let Some(layout) = self.content_viewport() {
            self.content_surface_scroll = (layout.scrollbar.offset as i32)
                .saturating_add(pixels)
                .clamp(
                    0,
                    (layout.scrollbar.total - layout.scrollbar.visible) as i32,
                );
            self.frames.invalidate();
        }
    }

    pub(crate) fn content_top(&self) -> i32 {
        self.raw_content_top() + self.content_viewport().map_or(0, |layout| layout.origin)
    }

    fn raw_content_top(&self) -> i32 {
        self.raw_content_top_without_quarantine()
            .saturating_add(self.quarantine_band())
    }

    pub(crate) fn raw_content_top_without_quarantine(&self) -> i32 {
        conversation_top(
            &self.font,
            self.notice.as_deref(),
            self.sidebar_width,
            i32::try_from(self.width).unwrap_or(i32::MAX),
        )
    }

    pub(crate) fn settings_page_top(&self) -> i32 {
        self.settings_page_layout_now().page_top
    }

    pub(crate) fn settings_tabs_top(&self) -> i32 {
        self.settings_page_layout_now().tabs_top
    }

    pub(crate) fn settings_page_layout_now(&self) -> crate::SettingsPageLayout {
        crate::settings_page_layout(
            &self.font,
            self.sidebar_width,
            self.width as i32,
            self.content_page_height() as i32,
            self.content_top(),
            &self.settings,
        )
    }

    /// First row of the conversation, shifted down by the plan card and find bar (unlike merge
    /// manager and settings at content_top); layout, hit-testing, scrolling, and drawing must all
    /// read this so messages are never covered.
    pub(super) fn transcript_top(&self) -> i32 {
        transcript_top(self.find_bar_top(), self.find.is_some())
    }

    pub(super) fn select_all_input(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        let chat = &mut self.chats[index].chat;
        if chat.input.text().is_empty() {
            return;
        }
        self.worktree_path_selection = None;
        chat.selection = None;
        chat.plan_selection = None;
        chat.input.select_all();
        self.restart_caret();
    }

    /// Copies the active selection in priority order (worktree path, transcript, then input field);
    /// creating one clears others, so this order only guards against stale state masking the latest
    /// choice.
    pub(super) fn copy_selection(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        self.chats[index].chat.reconcile_core_projection();
        // A sweep across the plan card is copied as the card's rows, each
        // whole, however much of it there was room to draw.
        match self.plan_card_selection_text() {
            Some(Ok(text)) if !text.is_empty() => {
                let _ = diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
                self.set_clipboard(text);
                return;
            }
            Some(Err(error)) => {
                self.report_chat_failure(index, format!("Could not copy the plan: {error:#}"));
                self.frames.invalidate();
                return;
            }
            _ => {}
        }
        let worktree = self
            .worktree_path_selection
            .filter(|selection| !selection.is_empty())
            .map(|selection| {
                let path = self.chats[index].worktree_path().to_string_lossy();
                try_selected_lines_text(selection, std::iter::once(path.as_ref()), usize::MAX)
            })
            .transpose();
        let worktree = match worktree {
            Ok(worktree) => worktree,
            Err(error) => {
                self.report_chat_failure(
                    index,
                    format!("Could not copy the bounded worktree path: {error:#}"),
                );
                self.frames.invalidate();
                return;
            }
        };
        let rows = self.field_rows();
        let chat = &self.chats[index].chat;
        let transcript = chat
            .selection
            .filter(|selection| !selection.is_empty())
            .map(|selection| {
                let width = self.transcript_width();
                let height = self.question_transcript_height();
                let content_top = self.transcript_top();
                let layout = layout_transcript(
                    &self.font,
                    chat,
                    self.sidebar_width,
                    width,
                    height,
                    content_top,
                    self.thinking_step.is_some(),
                    chat_background_tasks_block(&self.chats[index]),
                    rows,
                    self.scale,
                );
                // The transcript is copied as it reads, not as it arrived: the
                // markdown that only chose a style is already spent, and
                // everything still on screen is still in the line's own text.
                try_selected_transcript_text(selection, &layout, usize::MAX)
            })
            .transpose();
        let transcript = match transcript {
            Ok(transcript) => transcript,
            Err(error) => {
                self.report_chat_failure(
                    index,
                    format!("Could not copy the bounded transcript selection: {error:#}"),
                );
                self.frames.invalidate();
                return;
            }
        };
        // A picture copied out of the field is the path it names: that is
        // what every other application, and this field's own paste, can hold.
        let text = if let Some(worktree) = worktree {
            Ok(Some(worktree))
        } else if let Some(transcript) = transcript {
            Ok(Some(transcript))
        } else {
            chat.input
                .selected_text()
                .map(|text| try_resolve_pictures_bounded(text, &chat.pictures, usize::MAX))
                .transpose()
        };
        let text = match text {
            Ok(text) => text,
            Err(error) => {
                self.report_chat_failure(
                    index,
                    format!("Could not copy the bounded field selection: {error:#}"),
                );
                self.frames.invalidate();
                return;
            }
        };
        let Some(text) = text.filter(|text| !text.is_empty()) else {
            return;
        };
        let _ = diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
        self.set_clipboard(text);
    }

    /// Only delete the selection after set_clipboard succeeds so a failed copy never loses text.
    pub(super) fn cut_selection(&mut self) {
        let Some(entry) = self.active_entry() else {
            return;
        };
        let Some(text) = entry
            .chat
            .input
            .selected_text()
            .map(|text| try_resolve_pictures_bounded(text, &entry.chat.pictures, usize::MAX))
        else {
            return;
        };
        let text = match text {
            Ok(text) => text,
            Err(error) => {
                let text = format!("Could not cut the bounded field selection: {error:#}");
                if let Some(index) = self.active_chat {
                    self.report_chat_failure(index, text);
                } else {
                    self.notice = Some(Notice::raw(text));
                }
                self.frames.invalidate();
                return;
            }
        };
        let bytes = text.len();
        if !self.set_clipboard(text) {
            return;
        }
        let _ = diagnostic_line(format!("mutator_clipboard_cut bytes={bytes}\n"));
        if let Some(index) = self.active_chat {
            let Some(before) = self.begin_projection_mutation(index, "Cut") else {
                return;
            };
            let chat = &mut self.chats[index].chat;
            if let Err(error) = chat.input_history.try_take_selection(&mut chat.input) {
                self.abort_projection_mutation(index, before, "Cut", error);
                return;
            }
            if !self.finish_projection_mutation(index, before, "Cut") {
                return;
            }
        }
        self.restart_caret();
    }

    pub(super) fn set_clipboard(&mut self, text: String) -> bool {
        self.set_clipboard_source(ClipboardSource::Text(Arc::new(text)))
    }

    /// Take the clipboard selection over with `source`, offered in exactly
    /// the forms it serves. A picture is bounded where it was read, by the
    /// size of a picture this window pastes.
    pub(super) fn set_clipboard_source(&mut self, source: ClipboardSource) -> bool {
        let Some(device) = &self.data_device else {
            self.notice = Some(Notice::navigation_text(
                "notice.the_clipboard_is_unavailable_seeddesk_has_not_an_9d3b9b",
            ));
            self.frames.invalidate();
            return false;
        };
        let offer = self
            .data_device_manager
            .create_copy_paste_source(&self.queue_handle, source.mime_types().iter().copied());
        offer.set_selection(device, self.last_input_serial);
        self.pending_picture_copy = None;
        self.copy_source = Some((offer, source));
        self.enforce_ui_projection_budget(self.active_chat);
        true
    }

    /// Pastes text or images; self-owned clipboard selections are taken directly to avoid
    /// deadlocking this single-threaded loop on a pipe, while foreign selections are read
    /// off-thread and delivered to the originating chat.
    pub(super) fn reserve_pending_paste(&mut self, identity: &str) -> bool {
        if self.pending_pastes.contains(identity) {
            let _ = diagnostic_paste_stopped("already_reading", identity);
            return false;
        }
        self.pending_pastes.insert(identity.to_owned());
        true
    }

    /// Resolve a request once, before talking to the clipboard owner. The
    /// result never chooses a replacement field when it comes back.
    pub(super) fn paste_destination(&self, address: &str) -> PasteDestination {
        if address.is_empty() {
            if !self.settings_open {
                return PasteDestination::Gone;
            }
            let field = if let Some((provider, rename)) = self.settings.account_rename() {
                format!("account:{provider:?}:{}", rename.id)
            } else if let Some((provider, _)) = self.settings.sign_in_code() {
                format!("code:{provider:?}")
            } else if self.settings.settings_path_editor().is_some() {
                format!(
                    "path:{:?}:{:?}:{:?}",
                    self.settings.page,
                    self.settings.provider_path_edit,
                    self.settings.git_identity_field()
                )
            } else {
                return PasteDestination::Gone;
            };
            return PasteDestination::Settings(self.settings.paste_session, field);
        }
        if address == CHAT_SEARCH_PASTE_TARGET {
            return self
                .chat_search
                .as_ref()
                .map_or(PasteDestination::Gone, |panel| {
                    PasteDestination::Search(panel.paste_session)
                });
        }
        if address == WISHLIST_COMMENT_PASTE_TARGET {
            return self
                .wishlist
                .as_ref()
                .filter(|panel| panel.comment_focused)
                .map_or(PasteDestination::Gone, |panel| {
                    PasteDestination::Panel(
                        address.to_owned(),
                        format!("{}:{:?}", panel.paste_session, panel.selected),
                    )
                });
        }
        if address.len() != 32 || !address.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return PasteDestination::Panel(address.to_owned(), String::new());
        }
        let Some(entry) = self
            .active_entry()
            .filter(|entry| entry.identity() == address)
        else {
            return PasteDestination::Gone;
        };
        if let Some(rename) = self.rename.as_ref().filter(|rename| {
            self.chats
                .get(rename.index)
                .is_some_and(|chat| chat.identity() == address)
        }) {
            return PasteDestination::Rename(address.to_owned(), rename.session);
        }
        if self.content_panel_open() {
            return PasteDestination::Gone;
        }
        if let Some(find) = &self.find {
            return PasteDestination::Find(address.to_owned(), find.paste_session);
        }
        PasteDestination::Draft(entry.identity().to_owned())
    }

    fn paste_destination_takes_picture(destination: &PasteDestination) -> bool {
        matches!(
            destination,
            PasteDestination::Draft(_) | PasteDestination::Panel(_, _)
        ) && !matches!(destination, PasteDestination::Panel(address, _) if !address.starts_with("question:"))
    }

    pub(super) fn paste_clipboard(&mut self) {
        self.paste_clipboard_to(None);
    }

    /// Pastes text or images into the active chat draft, or into the open question-card answer
    /// named by `answer` using the same read pipeline.
    pub(super) fn paste_clipboard_to(&mut self, answer: Option<String>) {
        let Some((index, entry)) = self
            .active_chat
            .and_then(|index| self.chats.get(index).map(|entry| (index, entry)))
        else {
            let _ = diagnostic_paste_stopped("no_open_chat", "");
            return;
        };
        let identity = entry.identity().to_owned();
        let chat_identity = answer.clone().unwrap_or_else(|| identity.clone());
        let destination = self.paste_destination(&chat_identity);
        if destination == PasteDestination::Gone {
            return;
        }
        if let Some((_, source)) = &self.copy_source {
            match source.clone() {
                ClipboardSource::Text(text) | ClipboardSource::Wishlist { text, .. }
                    if answer.is_some() =>
                {
                    self.insert_question_text(&text)
                }
                ClipboardSource::Text(text) => self.deliver_paste(&identity, &text),
                ClipboardSource::Wishlist { text, bytes } => {
                    if matches!(destination, PasteDestination::Draft(_)) {
                        self.paste_own_wishlist_snapshot(&chat_identity, destination, bytes);
                    } else {
                        self.deliver_paste(&identity, &text);
                    }
                }
                ClipboardSource::Picture { kind, bytes } => {
                    if !Self::paste_destination_takes_picture(&destination) {
                        self.notice = Some(Notice::navigation_text(
                            "notice.this_field_takes_text_the_clipboard_holds_a_pict_697feb",
                        ));
                        self.frames.invalidate();
                        return;
                    }
                    self.paste_own_picture(&chat_identity, destination, kind, bytes);
                }
            }
            return;
        }
        let Some(device) = &self.data_device else {
            let _ = diagnostic_paste_stopped("no_seat", &chat_identity);
            return;
        };
        let Some(offer) = device.data().selection_offer() else {
            let _ = diagnostic_paste_stopped("empty_clipboard", &chat_identity);
            self.report_chat_failure(index, "The clipboard is empty.".to_owned());
            self.frames.invalidate();
            return;
        };
        let Some(form) = offer.with_mime_types(|offered| {
            if matches!(destination, PasteDestination::Draft(_)) {
                preferred_draft_paste_form(offered)
            } else {
                preferred_paste_form(offered)
            }
        }) else {
            let offered = offer.with_mime_types(offered_mime_summary);
            let _ = diagnostic_line(format!(
                "mutator_clipboard_paste_unsupported offered={offered}\n"
            ));
            self.report_chat_failure(
                index,
                format!("A message takes text or a picture; the clipboard holds {offered}."),
            );
            self.frames.invalidate();
            return;
        };
        if !matches!(form, PasteForm::Text(_))
            && !Self::paste_destination_takes_picture(&destination)
        {
            self.notice = Some(Notice::navigation_text(
                "notice.this_field_takes_text_the_clipboard_holds_a_pict_697feb",
            ));
            self.frames.invalidate();
            return;
        }
        let mime_type = form.mime_type();
        if !self.reserve_pending_paste(&chat_identity) {
            return;
        }
        let pending_identity = chat_identity.clone();
        match offer.receive(mime_type.to_owned()) {
            Ok(pipe) => {
                // Logs the exact offered MIME types before reading off-thread (completion depends
                // on the owning client writing the pipe, and querying an unoffered MIME name yields
                // nothing) to distinguish unserved offers from unrequested ones.
                let offered = offer.with_mime_types(offered_mime_summary);
                let _ = diagnostic_line(format!(
                    "mutator_clipboard_paste_requested chat={chat_identity} mime={mime_type} offered={offered}\n"
                ));
                let sender = self.workers.paste_sender.clone();
                let shared = self.chat_store.shared_state_directory.clone();
                let appearance = WindowAppearance::of_this_thread();
                let spawned = thread::Builder::new()
                    .name("mutator-clipboard-reader".to_owned())
                    .spawn(move || {
                        let (content, rich) = if form == PasteForm::Text(RICH_WISHLIST_MIME) {
                            match clipboard::read_rich_wishlist_clipboard(pipe) {
                                Ok((text, prepared)) => {
                                    (Ok(PastedContent::Text(text)), Some(prepared))
                                }
                                Err(error) => (Err(error), None),
                            }
                        } else {
                            (appearance.draw(|| read_clipboard_content(pipe, form)), None)
                        };
                        let wishlist = if rich.is_some() {
                            rich
                        } else {
                            match (&destination, &content) {
                                (PasteDestination::Draft(_), Ok(PastedContent::Text(text))) => {
                                    Some(prepare_wishlist_references(text, || {
                                        crate::harness_wishlist::WishlistStore::read_entries(
                                            &shared,
                                        )
                                    }))
                                }
                                _ => None,
                            }
                        };
                        let _ = diagnostic_line(match &content {
                            Ok(PastedContent::Text(text)) => format!(
                                "mutator_clipboard_read chat={chat_identity} mime={mime_type} bytes={}\n",
                                text.len()
                            ),
                            Ok(PastedContent::Image { bytes, .. }) => format!(
                                "mutator_clipboard_read chat={chat_identity} mime={mime_type} bytes={}\n",
                                bytes.len()
                            ),
                            Err(error) => format!(
                                "mutator_clipboard_read_failed chat={chat_identity} mime={mime_type} error={}\n",
                                diagnostic_detail(error)
                            ),
                        });
                        let _ = sender.send(ClipboardPaste {
                            wishlist,
                            destination,
                            chat_identity,
                            content,
                        });
                    });
                if let Err(error) = spawned {
                    self.pending_pastes.remove(&pending_identity);
                    self.report_chat_failure(
                        index,
                        format!("Could not start the clipboard reader: {error}"),
                    );
                    self.frames.invalidate();
                }
            }
            Err(error) => {
                self.pending_pastes.remove(&pending_identity);
                let _ = diagnostic_line(format!(
                    "mutator_clipboard_paste_request_failed chat={chat_identity} mime={mime_type} error={}\n",
                    diagnostic_detail(&error)
                ));
                self.report_chat_failure(index, format!("Could not read the clipboard: {error}"));
                self.frames.invalidate();
            }
        }
    }

    /// Routes self-copied clipboard images through the same off-thread draw pipeline and byte
    /// reservation as foreign images before attaching.
    fn paste_own_picture(
        &mut self,
        identity: &str,
        destination: PasteDestination,
        kind: &'static ClipboardImageKind,
        bytes: Arc<Vec<u8>>,
    ) {
        if !self.reserve_pending_paste(identity) {
            return;
        }
        let sender = self.workers.paste_sender.clone();
        let chat_identity = identity.to_owned();
        let appearance = WindowAppearance::of_this_thread();
        let spawned = thread::Builder::new()
            .name("mutator-clipboard-reader".to_owned())
            .spawn(move || {
                let content = copy_clipboard_bytes(&bytes)
                    .map(|bytes| appearance.draw(|| prepare_pasted_picture(kind, bytes)));
                let _ = sender.send(ClipboardPaste {
                    wishlist: None,
                    destination,
                    chat_identity,
                    content,
                });
            });
        if let Err(error) = spawned {
            self.pending_pastes.remove(identity);
            if let Some(index) = self.active_chat {
                self.report_chat_failure(
                    index,
                    format!("Could not start the clipboard reader: {error}"),
                );
            }
            self.frames.invalidate();
        }
    }

    /// Form targets carry instance IDs (Settings uses "") so reopened forms reject stale pastes.
    pub(super) fn poll_pastes(&mut self) {
        for _ in 0..MAX_PASTES_PER_LOOP {
            let Ok(paste) = self.workers.paste_receiver.try_recv() else {
                break;
            };
            self.pending_pastes.remove(&paste.chat_identity);
            if paste.destination == PasteDestination::Gone
                || self.paste_destination(&paste.chat_identity) != paste.destination
            {
                continue;
            }
            if paste.chat_identity.starts_with("question:") {
                self.apply_question_paste(&paste.chat_identity, paste.content);
                continue;
            }
            if paste.chat_identity == SELECTED_CHATS_PASTE_TARGET {
                match paste.content {
                    Ok(PastedContent::Text(text)) => self.insert_broadcast_text(&text),
                    Ok(PastedContent::Image { .. }) => {
                        self.notice = Some(Notice::navigation_text(
                            "notice.a_picture_is_attached_to_one_chat_at_a_time_open_1c9fc1",
                        ));
                        self.frames.invalidate();
                    }
                    Err(error) => {
                        self.notice = Some(Notice::navigation_detail(
                            "notice.could_not_read_the_clipboard_e2b5ff",
                            format!("{error}"),
                        ));
                        self.frames.invalidate();
                    }
                }
                continue;
            }
            if paste.chat_identity == CHAT_SEARCH_PASTE_TARGET {
                if self.chat_search.is_some() {
                    match paste.content {
                        Ok(PastedContent::Text(text)) => {
                            let text = sanitize_clipboard_text(&text);
                            if !text.is_empty() {
                                self.insert_chat_search_text(&text);
                            }
                        }
                        Ok(PastedContent::Image { .. }) => {
                            self.notice = Some(Notice::navigation_text(
                                "notice.a_search_query_takes_text_the_clipboard_holds_a_5e03a7",
                            ));
                            self.frames.invalidate();
                        }
                        Err(error) => {
                            self.notice = Some(Notice::navigation_detail(
                                "notice.could_not_read_the_clipboard_e2b5ff",
                                format!("{error}"),
                            ));
                            self.frames.invalidate();
                        }
                    }
                }
                continue;
            }
            if paste.chat_identity == WISHLIST_COMMENT_PASTE_TARGET {
                match paste.content {
                    Ok(PastedContent::Text(text)) => self.insert_wishlist_comment_text(&text),
                    Ok(PastedContent::Image { .. }) => {
                        self.notice = Some(Notice::navigation_text(
                            "notice.a_comment_takes_text_the_clipboard_holds_a_pictu_3831fc",
                        ));
                        self.frames.invalidate();
                    }
                    Err(error) => {
                        self.notice = Some(Notice::navigation_detail(
                            "notice.could_not_read_the_clipboard_e2b5ff",
                            format!("{error}"),
                        ));
                        self.frames.invalidate();
                    }
                }
                continue;
            }
            if paste
                .chat_identity
                .starts_with(TEMPLATE_NAME_PASTE_TARGET_PREFIX)
            {
                let still_requested = self.template_dialog.as_ref().is_some_and(|dialog| {
                    matches!(
                        dialog,
                        TemplateDialog::Naming { paste_target, .. }
                            if paste_target == &paste.chat_identity
                    )
                });
                if !still_requested {
                    continue;
                }
                match paste.content {
                    Ok(PastedContent::Text(text))
                        if matches!(
                            self.template_dialog.as_ref(),
                            Some(TemplateDialog::Naming { .. })
                        ) =>
                    {
                        self.insert_template_name(&text)
                    }
                    Ok(PastedContent::Image { .. }) => {
                        if let Some(TemplateDialog::Naming { error, .. }) =
                            self.template_dialog.as_mut()
                        {
                            *error = Some(Notice::navigation_text("notice.template_name_picture"));
                            self.frames.invalidate();
                        }
                    }
                    Err(error) => {
                        if let Some(TemplateDialog::Naming { error: shown, .. }) =
                            self.template_dialog.as_mut()
                        {
                            *shown = Some(Notice::navigation_detail(
                                "notice.could_not_read_the_clipboard_e2b5ff",
                                error.to_string(),
                            ));
                            self.frames.invalidate();
                        }
                    }
                    Ok(PastedContent::Text(_)) => {}
                }
                continue;
            }
            if paste
                .chat_identity
                .starts_with(TEMPLATE_MESSAGE_PASTE_TARGET_PREFIX)
            {
                self.apply_template_message_paste(&paste.chat_identity, paste.content);
                continue;
            }
            if paste
                .chat_identity
                .starts_with(NewAppForm::PASTE_TARGET_PREFIX)
            {
                self.apply_new_app_paste(&paste.chat_identity, paste.content);
                continue;
            }
            if paste
                .chat_identity
                .starts_with(super::quarantine::ReviewPrDialog::PASTE_TARGET_PREFIX)
            {
                self.apply_review_pr_paste(&paste.chat_identity, paste.content);
                continue;
            }
            if paste
                .chat_identity
                .starts_with(super::keep_going::KeepGoingDialog::PASTE_TARGET_PREFIX)
            {
                self.apply_keep_going_goal_paste(&paste.chat_identity, paste.content);
                continue;
            }
            if paste.chat_identity.is_empty() {
                if self.settings_open {
                    match paste.content {
                        Ok(PastedContent::Text(text)) => self.insert_settings_path_paste(&text),
                        Ok(PastedContent::Image { .. }) => {
                            self.settings.error =
                                Some(crate::ui::view::panels_localization::notice(
                                    "field.error.014",
                                    &[],
                                    None,
                                ));
                            self.frames.invalidate();
                        }
                        Err(error) => {
                            self.settings.error =
                                Some(crate::ui::view::panels_localization::notice(
                                    "field.error.015",
                                    &[],
                                    Some(format!("{}", error)),
                                ));
                            self.frames.invalidate();
                        }
                    }
                }
                continue;
            }
            match paste.content {
                Ok(PastedContent::Text(text)) => {
                    if let Some(prepared) = paste.wishlist {
                        if let Some(warning) = prepared.warning {
                            self.notice = Some(Notice::raw(warning));
                            self.frames.invalidate();
                        }
                        self.deliver_prepared_paste(&paste.chat_identity, &text, &prepared.entries);
                    } else {
                        self.deliver_paste(&paste.chat_identity, &text);
                    }
                }
                Ok(PastedContent::Image { kind, bytes, drawn }) => {
                    self.deliver_attachment(&paste.chat_identity, kind, bytes, drawn, None);
                }
                Err(error) => {
                    let text = format!("Could not read the clipboard: {error}");
                    match self
                        .chats
                        .iter()
                        .position(|entry| entry.identity() == paste.chat_identity)
                    {
                        Some(index) => self.report_chat_failure(index, text),
                        None => self.notice = Some(Notice::raw(text)),
                    }
                    self.frames.invalidate();
                }
            }
        }
    }

    /// Accepts drops only over the visible content column; excludes the sidebar and blocks drops
    /// from attaching to a conversation hidden beneath a panel or modal.
    fn conversation_takes_drop_at(&self, position: (f64, f64)) -> bool {
        !(self.vm_screen_window.is_some()
            || self.content_panel_open()
            || self.picker.is_some()
            || self.template_dialog.is_some()
            || self.chat_menu.is_some()
            || self.active_picture_menu().is_some()
            || self.active_handover_menu().is_some()
            || self.active_usage_menu().is_some()
            || self.active_account_menu().is_some()
            || self.modal_consent_open()
            || self.active_changed_files().is_some()
            || self.active_plan_view().is_some()
            || self.active_picture_viewer().is_some()
            || !conversation_drop_area_contains(
                position,
                self.sidebar_width,
                self.width,
                self.height,
            ))
    }

    fn visible_conversation_drop_chat_at(&self, position: (f64, f64)) -> Option<usize> {
        if !self.conversation_takes_drop_at(position) {
            return None;
        }
        self.active_chat.filter(|&index| index < self.chats.len())
    }

    /// Where a chat carried over this point would be linked: in the open
    /// chat's draft, or, while several chats are shown side by side, in the
    /// one field that writes to all of them.
    fn chat_link_drop_at(&self, position: (f64, f64)) -> Option<ChatLinkDrop> {
        if !self.conversation_takes_drop_at(position) {
            return None;
        }
        if self.multi_selection_shown() {
            return Some(ChatLinkDrop::SelectedChats);
        }
        self.active_chat
            .filter(|&index| index < self.chats.len())
            .map(ChatLinkDrop::Chat)
    }

    /// The visible chat a file dragged over this point would enter, after the
    /// file path's own bounded in-flight reservations are accounted for.
    pub(crate) fn file_drop_chat_at(&self, position: (f64, f64)) -> Option<String> {
        let index = self.visible_conversation_drop_chat_at(position)?;
        let entry = self.chats.get(index)?;
        let identity = entry.identity();
        (!self.pending_attachment_chats.contains(identity)
            && !self.pending_file_drops.contains(identity)
            && self.pending_file_drops.len() < MAX_PENDING_FILE_DROPS)
            .then(|| identity.to_owned())
    }

    /// Render-only state for a chat-row drag; highlights the message field to match file drops even
    /// though the entire visible conversation accepts the drop.
    pub(super) fn chat_link_drag_view(&self) -> Option<ChatLinkDragView> {
        let Some(DragTarget::ChatRow(drag)) = self.pointer_drag else {
            return None;
        };
        if drag.action != ChatDragAction::Link {
            return None;
        }
        let title = self.chats.get(drag.index)?.chat.title();
        let target = self.chat_link_drop_at(drag.pointer).map(|_| {
            message_field_area(
                self.sidebar_width,
                i32::try_from(self.width).unwrap_or(i32::MAX),
                i32::try_from(self.height).unwrap_or(i32::MAX),
                self.field_rows(),
            )
        });
        Some(ChatLinkDragView {
            title,
            pointer: (drag.pointer.0.round() as i32, drag.pointer.1.round() as i32),
            target,
        })
    }

    /// Captures the source chat's current title as a stable display label while using its durable
    /// identity for Markdown emission and click resolution.
    fn draft_chat_link(&self, source: usize) -> Option<DraftChatLink> {
        let source_entry = self.chats.get(source)?;
        Some(DraftChatLink {
            identity: source_entry.identity().to_owned(),
            // Sanitize via chat_title_text; non-single-line titles cause the durable draft loader
            // to discard all drafts.
            title: chat_title_text(&source_entry.chat.title()),
        })
    }

    fn attach_chat_link(&mut self, source: usize, target: usize) {
        let Some(link) = self.draft_chat_link(source) else {
            return;
        };
        let Some(target_identity) = self
            .chats
            .get(target)
            .map(|entry| entry.identity().to_owned())
        else {
            return;
        };
        // A chat dropped while a question card stands open over the field
        // is linked in the answer the field is writing.
        if Some(target) == self.active_chat {
            if let Some(mark) = self.next_answer_mark() {
                match mark {
                    Some(mark) => {
                        let item = self.chat_link_draft_item(mark, link);
                        self.attach_to_answer(item);
                    }
                    None => self.report_chat_failure(
                        target,
                        "This answer already carries too many rich items.".to_owned(),
                    ),
                }
                return;
            }
        }
        let Some(mark) = next_picture_mark(&self.chats[target].chat.pictures) else {
            self.report_chat_failure(
                target,
                "This draft already carries too many rich items.".to_owned(),
            );
            return;
        };
        let item = self.chat_link_draft_item(mark, link.clone());
        let action = "Chat link attachment";
        let Some(before) = self.begin_projection_mutation(target, action) else {
            return;
        };
        let chat = &mut self.chats[target].chat;
        let named = match try_attachment_message_text(&chat.input, &mark.to_string()) {
            Ok(named) => named,
            Err(error) => {
                self.abort_projection_mutation(target, before, action, error);
                return;
            }
        };
        if let Err(error) = chat.pictures.try_reserve(1) {
            self.abort_projection_mutation(target, before, action, error.into());
            return;
        }
        match chat.input_history.try_paste(&mut chat.input, &named) {
            Ok(true) => {}
            Ok(false) => {
                self.abort_projection_mutation(
                    target,
                    before,
                    action,
                    anyhow::anyhow!("draft has no room for the chat-link mark"),
                );
                return;
            }
            Err(error) => {
                self.abort_projection_mutation(target, before, action, error);
                return;
            }
        }
        chat.pictures.push(item);
        if !self.finish_projection_mutation(target, before, action) {
            return;
        }
        let _ = diagnostic_line(format!(
            "mutator_chat_link_attached source={} target={}\n",
            link.identity, target_identity
        ));
        self.restart_caret();
    }

    /// Reserve the chat immediately so Enter cannot send before the async file copy finishes.
    pub(crate) fn begin_file_drop(&mut self, offer: DragOffer) {
        let Some(chat_identity) = self.file_drop_target.take() else {
            offer.destroy();
            return;
        };
        if self.pending_file_drops.contains(&chat_identity)
            || self.pending_attachment_chats.contains(&chat_identity)
        {
            offer.destroy();
            return;
        }
        self.pending_file_drops.insert(chat_identity.clone());
        self.pending_attachment_chats.insert(chat_identity.clone());
        // A file dropped while a question card stands open is attached to
        // the answer the field is writing, as one pasted there would be.
        match self.question_attachment_destination(&chat_identity) {
            Some(destination) => {
                self.question_attachments
                    .insert(chat_identity.clone(), destination);
            }
            None => {
                self.question_attachments.remove(&chat_identity);
            }
        }
        let pipe = match offer.receive(FILE_DROP_MIME_TYPE.to_owned()) {
            Ok(pipe) => pipe,
            Err(error) => {
                self.pending_file_drops.remove(&chat_identity);
                self.pending_attachment_chats.remove(&chat_identity);
                offer.destroy();
                self.report_file_drop_failure(
                    &chat_identity,
                    format!("Could not receive the dropped file: {error}"),
                );
                return;
            }
        };
        let _ = diagnostic_line(format!(
            "mutator_file_drop_requested chat={chat_identity} mime={FILE_DROP_MIME_TYPE}\n"
        ));
        let sender = self.workers.file_drop_sender.clone();
        let thread_offer = offer.clone();
        let thread_chat = chat_identity.clone();
        let spawned = thread::Builder::new()
            .name("mutator-file-drop-reader".to_owned())
            .spawn(move || {
                let sources = read_dropped_file_uris(pipe);
                let _ = diagnostic_line(match &sources {
                    Ok(files) => format!(
                        "mutator_file_drop_read chat={thread_chat} files={}\n",
                        files.len()
                    ),
                    Err(error) => format!(
                        "mutator_file_drop_read_failed chat={thread_chat} error={}\n",
                        diagnostic_detail(error)
                    ),
                });
                let _ = sender.send(FileDropTransfer {
                    chat_identity: thread_chat,
                    offer: thread_offer,
                    sources,
                });
            });
        if let Err(error) = spawned {
            self.pending_file_drops.remove(&chat_identity);
            self.pending_attachment_chats.remove(&chat_identity);
            offer.destroy();
            self.report_file_drop_failure(
                &chat_identity,
                format!("Could not start the dropped-file reader: {error}"),
            );
        }
    }

    pub(super) fn report_file_drop_failure(&mut self, chat_identity: &str, text: String) {
        match self
            .chats
            .iter()
            .position(|entry| entry.identity() == chat_identity)
        {
            Some(index) => self.report_chat_failure(index, text),
            None => self.notice = Some(Notice::raw(text)),
        }
        self.frames.invalidate();
    }

    pub(super) fn poll_file_drops(&mut self) {
        for _ in 0..MAX_PENDING_FILE_DROPS {
            let Ok(transfer) = self.workers.file_drop_receiver.try_recv() else {
                break;
            };
            self.pending_file_drops.remove(&transfer.chat_identity);
            match transfer.sources {
                Ok(sources) => {
                    // Call finish() once the URI-list pipe hits EOF; the private file copy below is
                    // independent of the drag source.
                    transfer.offer.finish();
                    transfer.offer.destroy();
                    if !self
                        .chats
                        .iter()
                        .any(|entry| entry.identity() == transfer.chat_identity)
                    {
                        self.pending_attachment_chats
                            .remove(&transfer.chat_identity);
                        continue;
                    }
                    let answer = self
                        .question_attachments
                        .get(&transfer.chat_identity)
                        .cloned();
                    self.dropped_files.insert(
                        transfer.chat_identity,
                        DroppedFiles {
                            waiting: sources.into(),
                            staging: None,
                            answer,
                            refused: Vec::new(),
                        },
                    );
                }
                Err(error) => {
                    transfer.offer.destroy();
                    self.pending_attachment_chats
                        .remove(&transfer.chat_identity);
                    self.report_file_drop_failure(
                        &transfer.chat_identity,
                        format!("Could not attach the dropped file: {error}"),
                    );
                }
            }
        }
        self.stage_dropped_files();
    }

    /// Hand the draft worker the next file of each drop it holds none of. One
    /// the worker has no room for waits for the next turn, which the worker's
    /// own answers bring.
    pub(super) fn stage_dropped_files(&mut self) {
        let mut stopped = Vec::new();
        for (identity, files) in &mut self.dropped_files {
            if files.staging.is_some() {
                continue;
            }
            let Some(source) = files.waiting.front().cloned() else {
                continue;
            };
            match self.workers.draft_operation_sender.try_send(
                FrontendDraftOperation::StageDroppedFile {
                    chat_identity: identity.clone(),
                    source,
                    appearance: WindowAppearance::of_this_thread(),
                },
            ) {
                Ok(()) => {
                    files.staging = files.waiting.pop_front();
                    match files.answer.clone() {
                        Some(answer) => self.question_attachments.insert(identity.clone(), answer),
                        None => self.question_attachments.remove(identity),
                    };
                }
                Err(mpsc::TrySendError::Full(_)) => break,
                Err(mpsc::TrySendError::Disconnected(_)) => stopped.push(identity.clone()),
            }
        }
        for identity in stopped {
            self.dropped_files.remove(&identity);
            self.question_attachments.remove(&identity);
            self.pending_attachment_chats.remove(&identity);
            self.report_file_drop_failure(
                &identity,
                "Mutator's draft worker is unavailable; the file was not attached.".to_owned(),
            );
        }
    }

    /// One attachment of this chat is in its draft, or will not be. The chat
    /// takes messages and further attachments again once no file of its drop
    /// is left, and what could not be attached is told then.
    pub(super) fn settle_attachment(&mut self, identity: &str) {
        if let Some(files) = self.dropped_files.get_mut(identity) {
            files.staging = None;
            if !files.waiting.is_empty() {
                return;
            }
        }
        self.pending_attachment_chats.remove(identity);
        let refusal = self
            .dropped_files
            .remove(identity)
            .and_then(|files| files.refusal());
        if let Some(refusal) = refusal {
            self.report_file_drop_failure(identity, refusal);
        }
    }

    /// Layout only queues pending thumbnails; media/file work never runs on the Wayland event loop.
    pub(super) fn poll_video_thumbnails(&mut self) {
        if let Ok(result) = self.workers.video_thumbnail_receiver.try_recv() {
            if self.workers.video_thumbnail_pending.as_ref() == Some(&result.request) {
                self.workers.video_thumbnail_pending = None;
            }
            let mut adopted = false;
            // The caches are interior-mutable, so the list of chats and what is
            // derived from it stand as they are.
            if let Some(entry) = self.chats.by_identity(&result.request.chat_identity) {
                adopted = entry.chat.adopt_thumbnail(
                    result.request.generation,
                    &result.request.path,
                    result.thumbnail,
                );
                if adopted {
                    self.frames.invalidate();
                }
            }
            let _ = diagnostic_line(format!(
                "mutator_video_thumbnail_finished chat={} adopted={}\n",
                result.request.chat_identity, adopted
            ));
        }
        if self.workers.video_thumbnail_pending.is_some() {
            return;
        }
        let Some(index) = self.active_chat else {
            return;
        };
        let Some(path) = self.chats[index]
            .chat
            .picture_cache
            .borrow()
            .pending_video()
            .map(Path::to_path_buf)
        else {
            return;
        };
        let request = VideoThumbnailRequest {
            generation: self.chats[index].chat.picture_cache.borrow().generation,
            chat_identity: self.chats[index].identity().to_owned(),
            path,
            appearance: WindowAppearance::of_this_thread(),
        };
        match self
            .workers
            .video_thumbnail_sender
            .try_send(request.clone())
        {
            Ok(()) => self.workers.video_thumbnail_pending = Some(request),
            Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(request)) => {
                let chat = &self.chats[index].chat;
                if chat.adopt_thumbnail(request.generation, &request.path, None) {
                    self.frames.invalidate();
                }
            }
        }
    }
}

/// Place `editor`'s caret where a press at `x` landed in the single-line
/// field `area`, whose text stands ten pixels in, or select the word a
/// `double` press landed on.
fn place_field_caret(
    editor: &mut Editor,
    area: Area,
    x: f64,
    font: &Font,
    size: f32,
    double: bool,
    extend: bool,
) {
    let caret = crate::ui::paint::text_layout::editor_hit(
        font,
        editor,
        size,
        area.width.saturating_sub(20) as f32,
        (x - f64::from(area.x + 10)) as f32,
    );
    if double {
        editor.select_word_at(caret.byte);
    } else {
        editor.place_caret_position(caret, extend);
    }
}
