use super::*;
use crate::manager::ManagerIdentity;

pub(super) const NEW_CHAT_NEEDS_PROVIDER: &str = "notice.new_chat_needs_provider";

impl Mutator {
    pub(crate) fn open_release_gate(&mut self) {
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
        self.close_wishlist();
        self.flake_hunt = None;
        *self.test_jobs = None;
        self.close_chat_search();
        self.release_gate_open = true;
        self.invalidate_release_gate();
        self.notice = None;
        self.held_key = None;
        self.frames.invalidate();
    }

    pub(crate) fn close_release_gate(&mut self) {
        if self.release_gate_open {
            self.release_gate_open = false;
            self.frames.invalidate();
        }
    }

    pub(super) fn select_merge_manager(&mut self) {
        self.close_wishlist();
        self.flake_hunt = None;
        self.close_release_gate();
        *self.test_jobs = None;
        self.close_chat_search();
        // Reaching for the manager gives up on a pending new chat, exactly as
        // reaching for a conversation does — including when the manager is
        // already the view the picker was drawn over.
        self.close_picker();
        self.close_template_dialog();
        self.settings_open = false;
        if self.manager_open {
            // The manager is already open, so its row is what leaves an event
            // opened for reading and puts the list of events back.
            self.close_manager_event();
            return;
        }
        self.manager_open = true;
        self.manager_scroll = 0;
        self.dependency_scroll = None;
        self.manager_detail = None;
        self.notice = None;
        self.held_key = None;
        self.restart_caret();
        let _ = diagnostic_line("mutator_merge_manager_selected\n".to_owned());
    }

    /// Shows the manager's retained patch verified against diff_sha256 rather than re-diffing a
    /// scratch worktree, so the view matches the exact patch accepting would take.
    pub(super) fn open_pending_repair_diff(&mut self) {
        let Some(ManagerPhase::AwaitingUnexpectedRepairDecision {
            before_oid,
            diff_sha256,
            patch_path,
            ..
        }) = self
            .merge_manager_model
            .unexpected_repair_decision()
            .cloned()
        else {
            return;
        };
        let queued = self.filesystem_once(
            "repair-diff".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Loading repair changes…",
            ),
            move || -> Result<DiffReviewRequest> {
                let patch = read_owned_file(&patch_path, "the captured repair patch")?;
                ensure!(
                    seeddesk_core::digest::hex(Sha256::digest(&patch)) == diff_sha256,
                    "the retained patch no longer matches the digest of the stopped repair"
                );
                let diff = String::from_utf8(patch)
                    .context("the captured repair patch is not UTF-8 text")?;
                Ok(DiffReviewRequest {
                    path: "Automatic repair".to_owned(),
                    against: format!("Against {}", short_oid(&before_oid)),
                    diff,
                })
            },
            |window, request| {
                let reported = |this: &mut Self, result: Result<()>| {
                    if let Err(error) = result {
                        this.notice = Some(Notice::navigation_detail(
                            "notice.could_not_show_the_captured_changes_7c314e",
                            format!("{error:#}"),
                        ));
                    }
                    this.frames.invalidate();
                };
                match request {
                    Ok(request) => window.open_auxiliary_window_for(
                        Some("notepad"),
                        move |token| spawn_diff_review(request, token),
                        move |this, result| {
                            reported(
                                this,
                                result.and_then(|()| {
                                    diagnostic_line(
                                        "mutator_repair_decision_diff_opened\n".to_owned(),
                                    )
                                }),
                            )
                        },
                    ),
                    Err(error) => reported(window, Err(error)),
                }
            },
        );
        self.disk_error(queued);
    }

    pub(super) fn accept_pending_repair_decision(&mut self) {
        self.queue_manager_action(ClickTarget::AcceptUnexpectedRepair);
    }

    pub(super) fn stop_manager_validation(&mut self) {
        self.queue_manager_action(ClickTarget::StopManagerValidation);
    }

    pub(super) fn approve_dependency_release(&mut self, index: usize) {
        self.queue_manager_action(ClickTarget::ApproveDependencyRelease(index));
    }

    pub(super) fn decline_dependency_landing(&mut self) {
        self.queue_manager_action(ClickTarget::DeclineDependencyLanding);
    }

    pub(super) fn open_merge_repair_chat(&mut self) {
        let Some(ManagerPhase::AwaitingUnexpectedRepairDecision { operation_id, .. }) = self
            .merge_manager_model
            .unexpected_repair_decision()
            .cloned()
        else {
            return;
        };
        let binding = self
            .merge_manager_model
            .snapshot
            .as_deref()
            .and_then(|snapshot| {
                snapshot
                    .repairs
                    .iter()
                    .find(|repair| repair.operation_id == operation_id)
            })
            .and_then(|repair| repair.repair_chat.clone());
        if let Some(binding) = binding {
            if let Some(identity) = chat_identity_in_proposal(&binding.chat_id) {
                if let Some(index) = self
                    .chats
                    .iter()
                    .position(|entry| entry.identity() == identity)
                {
                    self.transition_active_chat(Some(index));
                    self.archive_open = self.chats[index].chat.archived;
                    self.manager_open = false;
                    self.manager_detail = None;
                    self.notice = None;
                    self.ensure_active_chat_visible();
                    self.restart_caret();
                    return;
                }
            }
            self.notice = Some(Notice::navigation_detail(
                "notice.repair_chat_missing",
                binding.worktree.display().to_string(),
            ));
            self.frames.invalidate();
        }
    }

    /// Clears the New Chat provider notice when leaving Settings or when New Chat can offer a
    /// model; intentionally kept on provider enable so removing the band does not shift the page
    /// under the pointer.
    pub(super) fn clear_new_chat_provider_notice(&mut self) {
        if self
            .notice
            .as_ref()
            .is_some_and(|notice| notice.is_navigation(NEW_CHAT_NEEDS_PROVIDER))
        {
            self.notice = None;
        }
    }

    pub(super) fn open_provider_setup(&mut self) {
        self.select_settings();
        self.select_settings_page(SettingsPage::Providers);
    }

    pub(super) fn select_settings(&mut self) {
        self.close_wishlist();
        self.flake_hunt = None;
        self.close_release_gate();
        *self.test_jobs = None;
        self.close_chat_search();
        self.close_picker();
        self.close_template_dialog();
        self.close_chat_menu();
        self.cancel_chat_rename();
        self.manager_open = false;
        self.manager_detail = None;
        if self.settings_open {
            return;
        }
        self.settings.paste_session = uuid::Uuid::new_v4();
        self.settings.accounts_open = None;
        self.settings.accounts = self.carried_account_panels();
        self.settings.path_editor = Editor::default();
        self.settings.storage_path_editor = Editor::default();
        self.settings.servers.directory_edit = None;
        self.settings.page = SettingsPage::General;
        self.settings.scroll = 0;
        self.settings.storage_scroll = 0;
        self.settings.selection = None;
        self.settings.error = None;
        let store = self.settings_store.clone();
        let root = self.project_root.clone();
        let chat_store = self.chat_store.clone();
        let queued = self.filesystem_once(
            "settings-read".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Loading settings…"),
            move || -> Result<_> {
                let published = store.validated_panel_settings()?;
                let saved = store.load()?;
                let official = seeddesk_origin_is_official(&store.canonical_root);
                let locations = crate::workspace::worktree_storage_locations_with_store(
                    &root,
                    &published.worktree_storage_bases,
                    &chat_store,
                )?;
                Ok((published, locations, saved, official))
            },
            |window, result| {
                if !window.settings_open {
                    return;
                }
                match result {
                    Ok((published, locations, saved, official)) => {
                        window.settings.mounts = published.mounts;
                        window.settings.worktree_storage = locations;
                        window.settings.seeddesk_origin_is_official = official;
                        if !window.workers.filesystem.pending("settings") {
                            window.adopt_general_settings(&saved);
                        }
                        if !window.workers.filesystem.pending("settings")
                            && !matches!(
                                window.pointer_drag,
                                Some(DragTarget::SettingsCpuTarget { .. })
                            )
                        {
                            window.settings.cpu_target_percent = published.cpu_target_percent;
                        }
                        window.settings.error = None;
                    }
                    Err(error) => {
                        window.settings.error = Some(crate::ui::view::panels_localization::notice(
                            "field.error.016",
                            &[],
                            Some(format!("{:#}", error)),
                        ))
                    }
                }
            },
        );
        self.disk_error(queued);
        self.settings_open = true;
        if self.settings.page == SettingsPage::Providers {
            self.refresh_git_identity();
        }
        // The panel is drawn from what this window last read and has just
        // been asked for: poll again now rather than showing up to a tick of
        // another window's change to the slider or a General row.
        self.next_settings_poll = seeddesk_core::clock::behaviour();
        self.notice = None;
        self.held_key = None;
        self.restart_caret();
        let _ = diagnostic_line(format!(
            "mutator_settings_selected mounts={} worktree_locations={}\n",
            self.settings.mounts.len(),
            self.settings.worktree_storage.len()
        ));
    }

    pub(super) fn toggle_provider(&mut self, backend: Backend) {
        if self.settings.provider_check.is_some()
            || self.settings.provider_path_edit == Some(backend)
        {
            return;
        }
        if self.workers.filesystem.pending("provider-choice") {
            return;
        }
        let store = self.settings_store.clone();
        let expected = self.settings.enabled_providers.contains(&backend);
        let executables = self.executables.clone();
        let queued = self.filesystem(
            "provider-choice".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Saving provider choice…",
            ),
            move || -> Result<_> {
                let (enabled, revision) = store.provider_choice_snapshot(backend)?;
                if enabled != expected {
                    return Ok((enabled, None, None));
                }
                if enabled {
                    store.set_provider_enabled(backend, false)?;
                    Ok((false, None, None))
                } else {
                    let executable = executables.selected(&store)?.path(backend).to_path_buf();
                    Ok((
                        false,
                        Some(crate::agents::ProviderSetupCheck::start(
                            backend,
                            executable.clone(),
                            revision,
                            store.common_git_directory.clone(),
                        )?),
                        Some(executable),
                    ))
                }
            },
            move |window, result| {
                window.settings.provider_errors.remove(&backend);
                match result {
                    Ok((enabled, check, executable)) => {
                        if !window.settings.provider_paths.contains_key(&backend) {
                            if let Some(path) = executable {
                                window.settings.provider_defaults.insert(backend, path);
                            }
                        }
                        if enabled {
                            window.settings.enabled_providers.insert(backend);
                        } else {
                            window.settings.enabled_providers.remove(&backend);
                        }
                        window.settings.provider_check = check;
                    }
                    Err(error) => {
                        window
                            .settings
                            .provider_errors
                            .insert(backend, format!("{error:#}"));
                    }
                }
            },
        );
        self.disk_error(queued);
    }

    pub(super) fn edit_provider_path(&mut self, backend: Backend) {
        if self.settings.provider_check.is_some()
            || self.settings.provider_path_edit == Some(backend)
        {
            return;
        }
        self.settings.paste_session = uuid::Uuid::new_v4();
        self.settings.git_identity.focused = None;
        self.settings.provider_path_edit = Some(backend);
        self.settings.provider_path_editor = Editor::with_text(
            self.settings
                .provider_paths
                .get(&backend)
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
        );
        self.settings.error = None;
        self.restart_caret();
    }

    pub(super) fn save_provider_path(&mut self) {
        let Some(backend) = self.settings.provider_path_edit else {
            return;
        };
        if self.settings.provider_check.is_some()
            || self.workers.filesystem.pending("provider-choice")
        {
            return;
        }
        let submitted = self.settings.provider_path_editor.text().to_owned();
        let session = self.settings.paste_session;
        let text = submitted.trim();
        let path = (!text.is_empty()).then(|| PathBuf::from(text));
        let store = self.settings_store.clone();
        let queued = self.filesystem(
            "provider-choice".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Saving executable path…",
            ),
            move || {
                store.set_provider_path(backend, path)?;
                store.load()
            },
            move |window, result| {
                match result {
                    Ok(settings) => {
                        window.settings.provider_paths = settings.provider_paths;
                        window.settings.enabled_providers = settings.enabled_providers;
                        window.settings.provider_errors.remove(&backend);
                        if window.settings.provider_path_edit == Some(backend)
                            && window.settings.paste_session == session
                            && window.settings.provider_path_editor.text() == submitted
                        {
                            window.settings.provider_path_edit = None;
                            window.settings.error = None;
                        }
                    }
                    Err(error) => {
                        window
                            .settings
                            .provider_errors
                            .insert(backend, format!("{error:#}"));
                    }
                }
                window.frames.invalidate();
            },
        );
        self.disk_error(queued);
    }

    pub(super) fn refresh_git_identity(&mut self) {
        let common = self.settings_store.common_git_directory.clone();
        let queued = self.panel_reading_once(
            "git-identity".to_owned(),
            move || crate::agents::GitIdentityStatus::read(&common),
            |window, status| window.adopt_git_identity(status),
        );
        self.disk_error(queued);
    }

    fn adopt_git_identity(&mut self, status: crate::agents::GitIdentityStatus) {
        let form = &mut self.settings.git_identity;
        if !form.shown() && status.problem.is_some() {
            form.name = Editor::with_text(status.identity.name.unwrap_or_default());
            form.email = Editor::with_text(status.identity.email.unwrap_or_default());
            form.error = None;
        }
        form.problem = status.problem;
        if !form.shown() {
            form.focused = None;
            form.error = None;
        }
        self.frames.invalidate();
    }

    pub(super) fn focus_git_identity_field(&mut self, field: GitIdentityField) {
        if !self.settings.git_identity.shown() || self.settings.accounts_open.is_some() {
            return;
        }
        if self.settings.git_identity.focused != Some(field) {
            self.settings.paste_session = uuid::Uuid::new_v4();
        }
        self.settings.provider_path_edit = None;
        self.settings.git_identity.focused = Some(field);
        self.settings.error = None;
        self.restart_caret();
        self.frames.invalidate();
    }

    pub(super) fn save_git_identity(&mut self) {
        let form = &self.settings.git_identity;
        let Some(problem) = form.problem.clone() else {
            return;
        };
        let name = form.name.text().to_owned();
        let email = form.email.text().to_owned();
        let common = self.settings_store.common_git_directory.clone();
        let queued = self.filesystem_once(
            "git-identity-save".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Saving your name and email address for Git…",
            ),
            move || {
                crate::agents::save_git_identity(&name, &email)
                    .map(|()| crate::agents::GitIdentityStatus::read(&common))
            },
            move |window, result| {
                match result {
                    Ok(status) => {
                        window.settings.git_identity.error = None;
                        window.adopt_git_identity(status);
                        if !window.settings.git_identity.shown() {
                            // Check and enable's refusals for the identity
                            // just saved are answered now.
                            window
                                .settings
                                .provider_errors
                                .retain(|_, error| !error.starts_with(&problem));
                        }
                    }
                    Err(error) => window.settings.git_identity.error = Some(error),
                }
                window.frames.invalidate();
            },
        );
        self.disk_error(queued);
    }

    pub(super) fn toggle_usage_polling(&mut self, backend: Backend) {
        if self.settings.provider_check.is_some() || self.workers.filesystem.pending("usage-choice")
        {
            return;
        }
        let store = self.settings_store.clone();
        let enabled = self.settings.usage_polling_disabled.contains(&backend);
        let queued = self.filesystem(
            "usage-choice".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Saving usage polling choice…",
            ),
            move || -> Result<_> {
                store.set_usage_polling(backend, enabled)?;
                store.load()
            },
            move |window, result| match result {
                Ok(settings) => {
                    window.settings.usage_polling_disabled = settings.usage_polling_disabled;
                    window.settings.provider_errors.remove(&backend);
                }
                Err(error) => {
                    window
                        .settings
                        .provider_errors
                        .insert(backend, format!("{error:#}"));
                }
            },
        );
        self.disk_error(queued);
    }

    /// The account pages a reopened Settings panel starts from: every
    /// sign-in still running and every list as last read, with no name left
    /// open for typing.
    fn carried_account_panels(&mut self) -> crate::AccountPanels {
        let mut panels = std::mem::take(&mut self.settings.accounts);
        for provider in crate::AccountProvider::ALL {
            let panel = panels.get_mut(provider);
            panel.focused_rename = None;
            panel.removing = None;
            panel.resetting = None;
            panel.cli_login_asked = None;
            panel.reset_note = None;
        }
        panels
    }

    pub(super) fn account_action(
        &mut self,
        provider: crate::AccountProvider,
        action: crate::AccountAction,
    ) {
        use crate::AccountAction as Action;
        // A removal, a limit reset or Use CLI login asks once and is
        // confirmed only by the very next press, on the same account's same
        // control: any other press gives it up.
        let asked = self.settings.accounts.get_mut(provider).removing.take();
        let reset_asked = self.settings.accounts.get_mut(provider).resetting.take();
        let cli_login_asked = self
            .settings
            .accounts
            .get_mut(provider)
            .cli_login_asked
            .take();
        let result = (|| -> anyhow::Result<()> {
            match action {
                Action::Manage => {
                    self.settings.paste_session = uuid::Uuid::new_v4();
                    let kept = self.commit_account_rename();
                    self.settings.accounts_open = if self.settings.accounts_open == Some(provider) {
                        None
                    } else {
                        Some(provider)
                    };
                    self.settings.provider_scroll = 0;
                    self.refresh_accounts(provider)?;
                    kept?;
                }
                Action::Add => self.start_account_sign_in(provider, None)?,
                Action::SignInAgain(index) => {
                    let id = self
                        .settings
                        .accounts
                        .get(provider)
                        .accounts
                        .accounts
                        .get(index)
                        .map(|account| account.id.clone())
                        .context("That account is no longer present")?;
                    self.start_account_sign_in(provider, Some(id))?;
                }
                Action::UseCliLogin => self.use_cli_login(provider, cli_login_asked)?,
                Action::Cancel => {
                    if let Some(login) = &self.settings.accounts.get(provider).login {
                        login.cancel();
                    }
                }
                Action::Open => {
                    if let Some(crate::LoginProgress::Waiting { url, .. }) =
                        &self.settings.accounts.get(provider).login_progress
                    {
                        let url = url.clone();
                        self.open_web_address(&url, |window, error| {
                            window.settings.error = Some((format!("{error:#}")).into());
                            window.frames.invalidate();
                        })?;
                    }
                }
                Action::Copy => {
                    // Codex's sign-in page asks for the code it showed here;
                    // Claude's is an address of its own, which the person may
                    // want to open in a private window.
                    if let Some(crate::LoginProgress::Waiting { url, code }) =
                        &self.settings.accounts.get(provider).login_progress
                    {
                        let copied = code.clone().unwrap_or_else(|| url.clone());
                        self.set_clipboard(copied);
                    }
                }
                Action::Toggle(index) => {
                    if let Some(account) = self
                        .settings
                        .accounts
                        .get(provider)
                        .accounts
                        .accounts
                        .get(index)
                    {
                        let id = account.id.clone();
                        self.change_account(provider, move |store| store.toggle(&id))?;
                    }
                }
                Action::Priority(index) => {
                    if let Some(account) = self
                        .settings
                        .accounts
                        .get(provider)
                        .accounts
                        .accounts
                        .get(index)
                    {
                        let id = account.id.clone();
                        self.change_account(provider, move |store| store.toggle_priority(&id))?;
                    }
                }
                Action::Mythos(index) => {
                    if let Some(account) = self
                        .settings
                        .accounts
                        .get(provider)
                        .accounts
                        .accounts
                        .get(index)
                    {
                        let id = account.id.clone();
                        self.change_account(provider, move |store| store.toggle_mythos(&id))?;
                    }
                }
                // The account is moved by its identity, so a list another
                // window reordered meanwhile moves the account the press was
                // on rather than whichever stands in its place now.
                Action::MoveUp(index) | Action::MoveDown(index) => {
                    let id = self
                        .settings
                        .accounts
                        .get(provider)
                        .accounts
                        .accounts
                        .get(index)
                        .map(|account| account.id.clone())
                        .context("That account is no longer present")?;
                    let earlier = matches!(action, Action::MoveUp(_));
                    self.change_account(provider, move |store| store.move_account(&id, earlier))?;
                }
                // Two-step removal confirmation is keyed by account identity (not row index) and
                // cleared on removal so a row shifting up cannot be removed by a press meant for
                // another.
                Action::Remove(index) => {
                    let panel = self.settings.accounts.get_mut(provider);
                    let id = panel
                        .accounts
                        .accounts
                        .get(index)
                        .map(|account| account.id.clone())
                        .context("That account is no longer present")?;
                    if asked.as_ref() != Some(&id) {
                        panel.removing = Some(id);
                        return Ok(());
                    }
                    self.change_account(provider, move |store| store.remove(&id))?;
                }
                // The first press only asks, on the account's own row, held by
                // identity as a removal is. One reset is used at a time.
                Action::UseLimitReset(index) => {
                    let panel = self.settings.accounts.get_mut(provider);
                    if provider != crate::AccountProvider::Codex || panel.limit_reset.is_some() {
                        return Ok(());
                    }
                    let id = panel
                        .accounts
                        .accounts
                        .get(index)
                        .map(|account| account.id.clone())
                        .context("That account is no longer present")?;
                    if reset_asked.as_ref() != Some(&id) {
                        panel.resetting = Some(id);
                        return Ok(());
                    }
                    self.start_limit_reset(id)?;
                }
                Action::Rename(index) => {
                    let identity = self
                        .settings
                        .accounts
                        .get(provider)
                        .accounts
                        .accounts
                        .get(index)
                        .map(|account| account.id.clone())
                        .context("That account is no longer present")?;
                    let already_open = self
                        .settings
                        .accounts
                        .get(provider)
                        .renames
                        .contains_key(&identity);
                    let focused = self
                        .settings
                        .accounts
                        .get(provider)
                        .focused_rename
                        .as_deref()
                        == Some(&identity);
                    let kept = if !focused {
                        self.commit_account_rename()
                    } else {
                        Ok(())
                    };
                    self.begin_account_rename(provider, index);
                    let saved = if already_open {
                        self.commit_account_rename()
                    } else {
                        Ok(())
                    };
                    kept?;
                    saved?;
                }
            }
            Ok(())
        })();
        let failure = result.err().map(|error| format!("{error:#}"));
        let panel = self.settings.accounts.get(provider);
        let _ = diagnostic_line(format!(
            "mutator_{}_account_action action={} accounts={} signing_in={} outcome={}\n",
            provider.diagnostic_name(),
            crate::account_action_name(action),
            panel.accounts.accounts.len(),
            panel.login.is_some(),
            failure
                .as_deref()
                .map_or_else(|| "accepted".to_owned(), crate::sanitize_sign_in_failure),
        ));
        // Failed Add/SignInAgain starts are stored in login_progress rather than the transient
        // error line so unrelated clicks do not clear the failure before it is read.
        if matches!(action, Action::Add | Action::SignInAgain(_)) {
            if let Some(failure) = failure {
                self.settings.accounts.get_mut(provider).login_progress = Some(
                    crate::LoginProgress::Failed(crate::sanitize_sign_in_failure(&failure)),
                );
            }
            self.settings.error = None;
        } else {
            if !matches!(action, Action::Rename(_) | Action::Manage) {
                self.settings.error = failure.map(Notice::raw);
            } else {
                self.settings.error = self
                    .settings
                    .accounts_open
                    .and_then(|open| {
                        crate::ui::view::panels_localization::account_rename_failure(
                            self.settings.accounts.get(open),
                        )
                    })
                    .or_else(|| failure.map(Notice::raw));
            }
        }
        self.frames.invalidate();
    }

    pub(super) fn open_provider_page_link(&mut self, index: usize) {
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        let height = i32::try_from(self.height).unwrap_or(i32::MAX);
        let link = crate::provider_page_links(
            &self.font,
            self.sidebar_width,
            width,
            height,
            self.settings_page_top(),
            &self.settings,
        )
        .into_iter()
        .nth(index);
        let result = link
            .context("the link is no longer there")
            .and_then(|link| {
                self.open_web_address(&link.destination, |window, error| {
                    window.settings.error = Some(crate::ui::view::panels_localization::notice(
                        "field.error.017",
                        &[],
                        Some(format!("{:#}", error)),
                    ));
                    window.frames.invalidate();
                })
            });
        self.settings.error = result.err().map(|error| {
            crate::ui::view::panels_localization::notice(
                "field.error.017",
                &[],
                Some(format!("{error:#}")),
            )
        });
        self.frames.invalidate();
    }

    /// Spends one banked Codex limit reset, reusing the prior idempotency key after an unanswered
    /// request so a reset that succeeded server-side is never spent twice.
    fn start_limit_reset(&mut self, id: String) -> anyhow::Result<()> {
        let panel = self
            .settings
            .accounts
            .get_mut(crate::AccountProvider::Codex);
        let key = match &panel.unanswered_reset {
            Some((account, key)) if *account == id => key.clone(),
            _ => uuid::Uuid::new_v4().hyphenated().to_string(),
        };
        panel.reset_note = None;
        let settings = self.settings_store.clone();
        let executables = self.executables.clone();
        let account_id = id.clone();
        let attempt_key = key.clone();
        self.filesystem_once(
            "codex-limit-reset".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Using limit reset…"),
            move || -> Result<_> {
                let store = crate::AccountsStore::discover(crate::AccountProvider::Codex)?;
                let executable = executables.selected(&settings)?.codex;
                crate::CodexLimitReset::start(store, executable, account_id, attempt_key)
            },
            move |window, result| {
                let panel = window
                    .settings
                    .accounts
                    .get_mut(crate::AccountProvider::Codex);
                match result {
                    Ok(reset) => {
                        panel.limit_reset = Some(reset);
                    }
                    Err(error) => {
                        panel.unanswered_reset = Some((id.clone(), key.clone()));
                        panel.reset_note = Some(super::state::LimitResetNote {
                            account: id,
                            text: format!("Could not start the Codex limit reset: {error:#}"),
                            failed: true,
                        });
                    }
                }
                window.frames.invalidate();
            },
        )?;
        Ok(())
    }

    fn poll_limit_reset(&mut self) {
        let provider = crate::AccountProvider::Codex;
        let panel = self.settings.accounts.get_mut(provider);
        let Some(result) = panel
            .limit_reset
            .as_ref()
            .and_then(crate::CodexLimitReset::take_result)
        else {
            return;
        };
        let Some(reset) = panel.limit_reset.take() else {
            return;
        };
        let name = panel
            .accounts
            .account(&reset.account)
            .map_or("This account", crate::ProviderAccount::display_name)
            .to_owned();
        let (text, failed) = match result {
            Ok(outcome) => {
                panel.unanswered_reset = None;
                (outcome.text(&name), false)
            }
            // The request may have reached Codex even though no answer came
            // back, so the attempt is kept for a retry under the same key.
            Err(error) => {
                panel.unanswered_reset = Some((reset.account.clone(), reset.key.clone()));
                (
                    format!(
                        "Codex did not confirm the reset: {error}. Retry reset repeats this same attempt, so it never uses a second reset."
                    ),
                    true,
                )
            }
        };
        panel.reset_note = Some(super::state::LimitResetNote {
            account: reset.account,
            text,
            failed,
        });
        if let Err(error) = self.refresh_accounts(provider) {
            self.settings.error = Some(crate::ui::view::panels_localization::notice(
                "field.error.018",
                &[],
                Some(format!("{:#}", error)),
            ));
        }
        self.frames.invalidate();
    }

    fn start_account_sign_in(
        &mut self,
        provider: crate::AccountProvider,
        repairing: Option<String>,
    ) -> anyhow::Result<()> {
        if self.settings.accounts.get(provider).login.is_some() {
            return Ok(());
        }
        let settings = self.settings_store.clone();
        let executables = self.executables.clone();
        self.filesystem_once(
            format!("login:{}", provider.diagnostic_name()),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Preparing sign-in…"),
            move || -> Result<_> {
                let (_, revision) = settings.provider_choice_snapshot(provider.backend())?;
                let executables = executables.selected(&settings)?;
                let store = crate::AccountsStore::discover(provider)?;
                let login = match provider {
                    crate::AccountProvider::Codex => crate::AccountLogin::Codex(
                        crate::CodexLogin::start(store, executables.codex, repairing)?,
                    ),
                    crate::AccountProvider::Claude => crate::AccountLogin::Claude(
                        crate::ClaudeLogin::start(store, executables.claude, repairing)?,
                    ),
                    crate::AccountProvider::Gemini => crate::AccountLogin::Gemini(
                        crate::GeminiLogin::start(store, executables.gemini, repairing)?,
                    ),
                };
                Ok((revision, login))
            },
            move |window, result| {
                let panel = window.settings.accounts.get_mut(provider);
                match result {
                    Ok((revision, login)) => {
                        panel.login_revision = revision;
                        panel.login_progress = Some(login.progress());
                        window.settings.paste_session = uuid::Uuid::new_v4();
                        panel.code = Editor::default();
                        panel.login = Some(login);
                    }
                    Err(error) => {
                        panel.login_progress =
                            Some(crate::LoginProgress::Failed(format!("{error:#}")))
                    }
                }
            },
        )?;
        Ok(())
    }

    /// Switches a re-authenticating Codex account to the Codex CLI login off-thread (reading it
    /// starts Codex), leaving the active sign-in running on refusal; requires two-step confirmation
    /// because it deletes the account's own CLI profile.
    fn use_cli_login(
        &mut self,
        provider: crate::AccountProvider,
        asked: Option<String>,
    ) -> anyhow::Result<()> {
        let Some(crate::AccountLogin::Codex(login)) = &self.settings.accounts.get(provider).login
        else {
            return Ok(());
        };
        let Some(id) = login.repairing().map(str::to_owned) else {
            return Ok(());
        };
        if asked.as_ref() != Some(&id) {
            self.settings.accounts.get_mut(provider).cli_login_asked = Some(id);
            return Ok(());
        }
        let login = login.clone();
        let settings = self.settings_store.clone();
        let executables = self.executables.clone();
        let account = id.clone();
        self.filesystem_once(
            "login:codex:cli".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Checking the Codex CLI's sign-in…",
            ),
            move || -> Result<_> {
                let executables = executables.selected(&settings)?;
                let store = crate::AccountsStore::discover(provider)?;
                crate::use_cli_login(&store, &executables.codex, &account, Some(&login))?;
                store.read()
            },
            move |window, result| {
                // Do not log the error detail here; refusals contain the CLI email address.
                let _ = diagnostic_line(format!(
                    "mutator_codex_use_cli_login outcome={}\n",
                    if result.is_ok() {
                        "accepted"
                    } else {
                        "refused"
                    }
                ));
                match result {
                    Ok(accounts) => {
                        let panel = window.settings.accounts.get_mut(provider);
                        // The ended sign-in, or nothing once its end was
                        // already noticed; a later sign-in is left alone.
                        if panel
                            .login
                            .as_ref()
                            .is_none_or(|login| login.repairing() == Some(id.as_str()))
                        {
                            panel.login = None;
                            panel.code = Editor::default();
                            panel.login_progress = None;
                        }
                        panel.adopt_accounts(accounts);
                        window.settings.error = None;
                    }
                    Err(error) => {
                        window.settings.error = Some(Notice::raw(crate::sanitize_usage_text(
                            &format!("{error:#}"),
                        )))
                    }
                }
                window.frames.invalidate();
            },
        )?;
        Ok(())
    }

    /// Submits the pasted sign-in code (a live credential) solely to the waiting CLI process; the
    /// journal records only that a code was handed over, never the code itself.
    pub(super) fn submit_sign_in_code(&mut self) {
        let Some(provider) = self.settings.accounts_open else {
            return;
        };
        let panel = self.settings.accounts.get_mut(provider);
        let result = match &panel.login {
            Some(crate::AccountLogin::Claude(login)) => login.submit_code(panel.code.text()),
            Some(crate::AccountLogin::Gemini(login)) => login.submit_code(panel.code.text()),
            _ => return,
        };
        if result.is_ok() {
            panel.code = Editor::default();
        }
        let _ = diagnostic_line(format!(
            "mutator_{}_sign_in_code accepted={}\n",
            provider.diagnostic_name(),
            result.is_ok()
        ));
        self.settings.error = result.err().map(|error| Notice::raw(format!("{error:#}")));
        self.restart_caret();
        self.frames.invalidate();
    }

    pub(super) fn begin_account_rename(&mut self, provider: crate::AccountProvider, index: usize) {
        if self.settings.accounts_open != Some(provider) {
            return;
        }
        let panel = self.settings.accounts.get_mut(provider);
        let Some(account) = panel.accounts.accounts.get(index) else {
            return;
        };
        self.settings.paste_session = uuid::Uuid::new_v4();
        let identity = account.id.clone();
        if !panel.renames.contains_key(&identity) {
            let mut editor = Editor::with_text(account.name.clone().unwrap_or_default());
            editor.select_all();
            panel.rename_revision = panel.rename_revision.saturating_add(1);
            panel.renames.insert(
                identity.clone(),
                AccountRename {
                    id: identity.clone(),
                    editor,
                    revision: panel.rename_revision,
                    state: AccountRenameState::Editing,
                },
            );
        }
        panel.focused_rename = Some(identity);
        self.frames.invalidate();
        self.restart_caret();
    }

    pub(super) fn commit_account_rename(&mut self) -> anyhow::Result<()> {
        let Some((provider, rename)) = self.settings.account_rename() else {
            return Ok(());
        };
        if rename.state == AccountRenameState::Saving {
            return Ok(());
        }
        let name = crate::sanitize_account_name(rename.editor.text());
        let original = rename.editor.text().to_owned();
        let identity = rename.id.clone();
        let revision = rename.revision;
        let label = self
            .settings
            .accounts
            .get(provider)
            .accounts
            .account(&identity)
            .map(|account| account.display_name().to_owned())
            .unwrap_or_else(|| identity.clone());
        let target = identity.clone();
        let report_identity = identity.clone();
        let queued = self.filesystem(
            format!("accounts:{}", provider.diagnostic_name()),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving account name…"),
            move || {
                let store = crate::AccountsStore::discover(provider)?;
                store.rename(&target, &name)?;
                store.read()
            },
            move |window, result| {
                match result {
                    Ok(accounts) => {
                        let panel = window.settings.accounts.get_mut(provider);
                        // Renaming changes one label. A held completion must not
                        // replace a newer list, order, or another account's label.
                        if let Some(saved) = accounts.account(&report_identity) {
                            if let Some(current) = panel
                                .accounts
                                .accounts
                                .iter_mut()
                                .find(|account| account.id == report_identity)
                            {
                                current.name = saved.name.clone();
                            }
                        }
                        if panel.renames.get(&report_identity).is_some_and(|rename| {
                            rename.revision == revision && rename.editor.text() == original
                        }) {
                            panel.renames.remove(&report_identity);
                            if panel.focused_rename.as_ref() == Some(&report_identity) {
                                panel.focused_rename = None;
                            }
                            let remaining = crate::ui::view::panels_localization::account_rename_failure(panel);
                            let prefix = format!("Could not store the name for {label}: ");
                            if window.settings.error.as_ref().is_some_and(|notice| {
                                crate::ui::view::panels_localization::is_notice_source(notice, "settings.error.rename", &[("label", &label)], "settings.error.rename.overflow") || notice
                                    .raw_text()
                                    .is_some_and(|text| text.starts_with(&prefix))
                            }) {
                                window.settings.error = window
                                    .settings
                                    .accounts_open
                                    .and_then(|open| {
                                        crate::ui::view::panels_localization::account_rename_failure(window.settings.accounts.get(open))
                                    });
                            }
                            if window
                                .notice
                                .as_ref()
                                .is_some_and(|notice| crate::ui::view::panels_localization::is_notice_source(notice, "settings.error.rename", &[("label", &label)], "settings.error.rename.overflow") || notice.raw_text().is_some_and(|text| text.starts_with(&prefix)))
                            {
                                window.notice = remaining;
                            }
                        }
                    }
                    Err(error) => window.account_rename_failed(
                        provider,
                        &report_identity,
                        revision,
                        &label,
                        &error,
                    ),
                }
                window.frames.invalidate();
            },
        );
        match queued {
            Ok(_) => {
                if let Some(rename) = self
                    .settings
                    .accounts
                    .get_mut(provider)
                    .renames
                    .get_mut(&identity)
                {
                    rename.state = AccountRenameState::Saving;
                }
            }
            Err(error) => {
                let label = self
                    .settings
                    .accounts
                    .get(provider)
                    .accounts
                    .account(&identity)
                    .map(|account| account.display_name().to_owned())
                    .unwrap_or_else(|| identity.clone());
                self.account_rename_failed(provider, &identity, revision, &label, &error);
                return Err(error);
            }
        }
        self.restart_caret();
        Ok(())
    }

    fn account_rename_failed(
        &mut self,
        provider: crate::AccountProvider,
        identity: &str,
        revision: u64,
        label: &str,
        error: &anyhow::Error,
    ) {
        let panel = self.settings.accounts.get_mut(provider);
        let Some(rename) = panel.renames.get_mut(identity) else {
            return;
        };
        if rename.revision == revision {
            rename.state = AccountRenameState::Failed(format!("{error:#}"));
        }
        if self.settings_open {
            self.settings.error = Some(crate::ui::view::panels_localization::notice_with_heading(
                "settings.error.rename",
                &[("label", label)],
                Some(format!("{error:#}")),
                "settings.error.rename.overflow",
            ));
        } else {
            self.notice = Some(crate::ui::view::panels_localization::notice_with_heading(
                "settings.error.rename",
                &[("label", label)],
                Some(format!("{error:#}")),
                "settings.error.rename.overflow",
            ));
        }
    }

    pub(super) fn cancel_account_removal(&mut self) {
        for provider in crate::AccountProvider::ALL {
            let panel = self.settings.accounts.get_mut(provider);
            if panel.removing.take().is_some()
                | panel.resetting.take().is_some()
                | panel.cli_login_asked.take().is_some()
            {
                self.frames.invalidate();
            }
        }
    }

    pub(super) fn cancel_account_rename(&mut self) {
        let Some(provider) = self.settings.accounts_open else {
            return;
        };
        let panel = self.settings.accounts.get_mut(provider);
        if let Some(identity) = panel.focused_rename.take() {
            panel.renames.remove(&identity);
            self.frames.invalidate();
            self.restart_caret();
        }
    }

    pub(super) fn keep_account_rename(&mut self) {
        if self.commit_account_rename().is_err() {
            self.frames.invalidate();
        }
    }

    pub(super) fn poll_provider_setup(&mut self) {
        self.poll_pi_models();
        for provider in crate::AccountProvider::ALL {
            self.poll_account_sign_in(provider);
        }
        self.poll_limit_reset();
        let result = self.settings.provider_check.as_ref().and_then(|check| {
            check
                .take_result()
                .map(|result| (check.backend, check.settings_revision, result))
        });
        if let Some((backend, expected_revision, result)) = result {
            self.settings.provider_check = None;
            // A refusal may be about the identity, which the form then shows.
            self.refresh_git_identity();
            let store = self.settings_store.clone();
            let queued = self.filesystem(
                "settings".to_owned(),
                crate::frontend::filesystem::ProgressLabel::navigation(
                    "progress.Saving provider choice…",
                ),
                move || {
                    result.and_then(|()| {
                        store
                            .finish_provider_setup(backend, expected_revision)
                            .map_err(|error| {
                                format!("Could not save {} choice: {error:#}", backend.label())
                            })
                    })
                },
                move |window, result| {
                    let _ = diagnostic_line(format!(
                        "mutator_provider_setup_finished backend={} enabled={}\n",
                        backend.diagnostic_name(),
                        result.is_ok()
                    ));
                    match result {
                        Ok(()) => {
                            window.settings.enabled_providers.insert(backend);
                        }
                        Err(error) => {
                            window.settings.provider_errors.insert(backend, error);
                        }
                    }
                    window.frames.invalidate();
                },
            );
            self.disk_error(queued);
        }
    }

    fn poll_account_sign_in(&mut self, provider: crate::AccountProvider) {
        let panel = self.settings.accounts.get(provider);
        let Some(progress) = panel.login.as_ref().map(crate::AccountLogin::progress) else {
            return;
        };
        if panel.login_progress.as_ref() == Some(&progress) {
            return;
        }
        let repairing = panel
            .login
            .as_ref()
            .and_then(crate::AccountLogin::repairing)
            .is_some();
        let revision = panel.login_revision;
        // The panel shows this only while it is open and only until the
        // next attempt replaces it. The journal is the one record that can
        // still answer "which step refused it" afterwards.
        let _ = diagnostic_line(format!(
            "mutator_{}_sign_in state={} repairing={repairing} detail={}\n",
            provider.diagnostic_name(),
            crate::login_progress_name(&progress),
            match &progress {
                crate::LoginProgress::Failed(detail) => crate::sanitize_sign_in_failure(detail),
                _ => "-".to_owned(),
            }
        ));
        if progress == crate::LoginProgress::Connected {
            // The first connected account is the provider set up; signing a
            // listed one in again changes no choice the person made.
            let store = self.settings_store.clone();
            let queued = self.filesystem(
                "settings".to_owned(),
                crate::frontend::filesystem::ProgressLabel::navigation(
                    "progress.Saving provider choice…",
                ),
                move || -> Result<_> {
                    if !repairing {
                        store.finish_provider_setup(provider.backend(), revision)?;
                    }
                    crate::AccountsStore::discover(provider)?.read()
                },
                move |window, result| match result {
                    Ok(accounts) => {
                        if !repairing {
                            window.settings.enabled_providers.insert(provider.backend());
                        }
                        window
                            .settings
                            .accounts
                            .get_mut(provider)
                            .adopt_accounts(accounts);
                    }
                    Err(error) => {
                        window.settings.error =
                            Some(crate::ui::view::panels_localization::notice_with_heading(
                                "field.error.019",
                                &[("value0", provider.label())],
                                Some(format!("{:#}", error)),
                                "field.error.019.overflow",
                            ))
                    }
                },
            );
            self.disk_error(queued);
        }
        let panel = self.settings.accounts.get_mut(provider);
        if matches!(
            progress,
            crate::LoginProgress::Connected
                | crate::LoginProgress::Cancelled
                | crate::LoginProgress::Failed(_)
        ) {
            panel.login = None;
            panel.code = Editor::default();
        }
        panel.login_progress = Some(progress);
        self.frames.invalidate();
    }

    pub(super) fn leave_settings(&mut self) {
        if !self.settings_open {
            return;
        }
        // Commits any open account rename when leaving Settings; if saving fails, promotes the
        // error to self.notice because the settings error line closes with the panel.
        if self.commit_account_rename().is_err() {
            self.notice = self.settings.error.clone();
        }
        self.clear_new_chat_provider_notice();
        self.settings_open = false;
        self.settings.error = None;
        self.frames.invalidate();
        self.restart_caret();
        let _ = diagnostic_line("mutator_settings_left\n".to_owned());
    }

    pub(super) fn add_settings_mount(&mut self) {
        let typed = self.settings.path_editor.text().trim().to_owned();
        if typed.is_empty() {
            self.settings.error = Some(crate::ui::view::panels_localization::notice(
                "field.error.020",
                &[],
                None,
            ));
            self.frames.invalidate();
            return;
        }
        let store = self.settings_store.clone();
        let original = self.settings.path_editor.text().to_owned();
        let logged_typed = typed.clone();
        let queued = self.filesystem(
            "settings".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving mount…"),
            move || -> Result<_> { store.add_read_only_mount(&typed) },
            move |window, result| match result {
                Ok(mounts) => {
                    let added = mounts
                        .iter()
                        .find(|path| !window.settings.mounts.contains(path))
                        .and_then(|path| path.to_str())
                        .unwrap_or(logged_typed.as_str());
                    let _ = diagnostic_line(format!(
                        "mutator_settings_mount_added path={added} mounts={}\n",
                        mounts.len(),
                    ));
                    window.settings.mounts = mounts;
                    if window.settings.path_editor.text() == original {
                        window.settings.path_editor = Editor::default();
                    }
                    window.settings.error = None;
                    window.settings.selection = None;
                }
                Err(error) => {
                    window.settings.error = Some(crate::ui::view::panels_localization::notice(
                        "field.error.013",
                        &[],
                        Some(format!("{:#}", error)),
                    ))
                }
            },
        );
        self.disk_error(queued);
    }

    pub(super) fn remove_settings_mount(&mut self, index: usize) {
        if index >= self.settings.mounts.len() {
            return;
        }
        let removed = self.settings.mounts[index].clone();
        let store = self.settings_store.clone();
        let queued = self.filesystem(
            "settings".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving mounts…"),
            move || -> Result<_> {
                let mounts = store.remove_read_only_mount(&removed)?;
                let _ = diagnostic_line(format!(
                    "mutator_settings_mount_removed path={} mounts={}\n",
                    removed.display(),
                    mounts.len(),
                ));
                Ok(mounts)
            },
            |window, result| match result {
                Ok(mounts) => {
                    window.settings.mounts = mounts;
                    window.settings.error = None;
                    window.settings.selection = None;
                    window.scroll_general_settings(0);
                }
                Err(error) => {
                    window.settings.error = Some(crate::ui::view::panels_localization::notice(
                        "field.error.013",
                        &[],
                        Some(format!("{:#}", error)),
                    ))
                }
            },
        );
        self.disk_error(queued);
    }

    pub(super) fn select_settings_page(&mut self, page: SettingsPage) {
        if self.settings.page == page {
            if page == SettingsPage::Backup {
                self.refresh_recovery_records();
            }
            return;
        }
        self.settings.paste_session = uuid::Uuid::new_v4();
        self.settings.page = page;
        self.settings.page_scroll = 0;
        self.settings.provider_path_edit = None;
        self.settings.git_identity.focused = None;
        self.settings.servers.directory_edit = None;
        self.settings.error = None;
        self.settings.selection = None;
        self.settings.path_editor.collapse_selection();
        self.settings.storage_path_editor.collapse_selection();
        self.keep_account_rename();
        self.cancel_account_removal();
        if page == SettingsPage::Providers {
            self.refresh_git_identity();
            self.settings.accounts_open = None;
            self.settings.provider_scroll = 0;
            let width = i32::try_from(self.width).unwrap_or(i32::MAX);
            let top = crate::provider_rows_top(self.settings_page_top(), &self.settings);
            let buttons = Backend::ALL.map(|backend| {
                let area = crate::provider_button_area(
                    self.sidebar_width,
                    width,
                    top,
                    backend,
                    self.settings.provider_scroll,
                );
                format!(
                    "{}={},{},{},{}",
                    backend.diagnostic_name(),
                    area.x,
                    area.y,
                    area.width,
                    area.height
                )
            });
            let _ = diagnostic_line(format!(
                "mutator_provider_settings_opened {}\n",
                buttons.join(" ")
            ));
        }
        if page == SettingsPage::Backup {
            self.refresh_recovery_records();
        }
        if page == SettingsPage::Storage {
            self.refresh_storage_settings();
        }
        if page == SettingsPage::Servers {
            self.settings.servers.selected_command = None;
            self.refresh_servers_settings();
            self.poll_servers_settings();
        }
        self.restart_caret();
        self.frames.invalidate();
    }

    pub(super) fn refresh_storage_settings(&mut self) {
        self.change_storage_settings(|store| store.validated_worktree_storage_bases(), false);
    }

    fn change_storage_settings(
        &mut self,
        change: impl FnOnce(&MutatorSettingsStore) -> Result<Vec<PathBuf>> + Send + 'static,
        clear_field: bool,
    ) {
        let store = self.settings_store.clone();
        let root = self.project_root.clone();
        let original = self.settings.storage_path_editor.text().to_owned();
        let chat_store = self.chat_store.clone();
        let queued = self.filesystem(
            "settings".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Updating storage settings…",
            ),
            move || {
                let bases = change(&store)?;
                crate::workspace::worktree_storage_locations_with_store(&root, &bases, &chat_store)
            },
            move |window, result| match result {
                Ok(locations) => {
                    window.settings.worktree_storage = locations;
                    window.settings.storage_scroll = window
                        .settings
                        .storage_scroll
                        .min(window.settings.worktree_storage.len().saturating_sub(1));
                    window.workers.workspace_space.refresh_now();
                    if clear_field && window.settings.storage_path_editor.text() == original {
                        window.settings.storage_path_editor = Editor::default();
                    }
                    window.settings.error = None;
                }
                Err(error) => {
                    window.settings.error = Some(crate::ui::view::panels_localization::notice(
                        "field.error.013",
                        &[],
                        Some(format!("{:#}", error)),
                    ))
                }
            },
        );
        self.disk_error(queued);
    }

    pub(super) fn add_settings_worktree_storage(&mut self) {
        let typed = self.settings.storage_path_editor.text().trim().to_owned();
        if typed.is_empty() {
            self.settings.error = Some(crate::ui::view::panels_localization::notice(
                "field.error.021",
                &[],
                None,
            ));
            self.frames.invalidate();
            return;
        }
        self.change_storage_settings(
            move |store| {
                let bases = store.add_worktree_storage_base(OsStr::new(&typed))?;
                let _ = diagnostic_line(format!(
                    "mutator_worktree_storage_added base={typed} locations={}\n",
                    bases.len(),
                ));
                Ok(bases)
            },
            true,
        );
    }

    pub(super) fn remove_settings_worktree_storage(&mut self, index: usize) {
        let Some(location) = self.settings.worktree_storage.get(index) else {
            return;
        };
        if location.is_default || !location.placement_candidate {
            return;
        }
        let base = location.base.clone();
        self.change_storage_settings(
            move |store| {
                let bases = store.remove_worktree_storage_base(&base)?;
                let _ = diagnostic_line(format!(
                    "mutator_worktree_storage_removed base={} locations={}\n",
                    base.display(),
                    bases.len(),
                ));
                Ok(bases)
            },
            false,
        );
    }

    pub(crate) fn scroll_settings_page(&mut self, pixels: i32) {
        if let Some(bar) = self.scrollbar(ScrollBand::SettingsPage) {
            self.settings.page_scroll = (bar.offset as i32)
                .saturating_add(pixels)
                .clamp(0, (bar.total - bar.visible).max(0) as i32);
            self.frames.invalidate();
        }
    }

    pub(crate) fn scroll_settings(&mut self, rows: i32) {
        let sheet = self.settings_page_layout_now();
        if self.content_viewport().is_none()
            && sheet.scrollbar.is_some_and(|bar| bar.thumb().is_some())
            && self.pointer_position.is_none_or(|(_, y)| {
                y < f64::from(sheet.page_top + seeddesk_ui::appearance::metric(84))
            })
        {
            self.scroll_settings_page(rows.saturating_mul(seeddesk_ui::appearance::metric(36)));
            return;
        }
        if self.settings.page == SettingsPage::Backup {
            let top = self.settings_page_top();
            let maximum = (crate::backup_page_content_bottom(
                &self.font,
                self.sidebar_width,
                self.width as i32,
                top,
                &self.settings.recovery,
                &self.settings.backup,
            ) - self.content_page_height() as i32
                + seeddesk_ui::appearance::metric(24))
            .max(0);
            self.settings.recovery.scroll = self
                .settings
                .recovery
                .scroll
                .saturating_add(rows.saturating_mul(seeddesk_ui::appearance::metric(32)))
                .clamp(0, maximum);
            self.frames.invalidate();
            return;
        }
        if self.settings.page == SettingsPage::Providers {
            let maximum = match self.settings.open_accounts() {
                Some((provider, _)) => crate::account_scroll_limit(&self.settings, provider),
                None => Backend::ALL.len().saturating_sub(1),
            };
            let next = if rows >= 0 {
                self.settings
                    .provider_scroll
                    .saturating_add(rows as usize)
                    .min(maximum)
            } else {
                self.settings
                    .provider_scroll
                    .saturating_sub(rows.unsigned_abs() as usize)
            };
            if next != self.settings.provider_scroll {
                self.settings.provider_scroll = next;
                self.frames.invalidate();
            }
            return;
        }
        if self.settings.page == SettingsPage::Servers {
            self.scroll_servers(rows);
            return;
        }
        if self.settings.page == SettingsPage::Storage {
            self.scroll_band(ScrollBand::SettingsStorage, i64::from(rows));
        } else {
            self.scroll_general_settings(rows.saturating_mul(seeddesk_ui::appearance::metric(36)));
        }
    }

    pub(crate) fn scroll_general_settings(&mut self, pixels: i32) {
        let bar = self.settings_layout_now().scrollbar;
        self.settings.scroll = (bar.offset as i32)
            .saturating_add(pixels)
            .clamp(0, (bar.total - bar.visible).max(0) as i32)
            as usize;
        self.frames.invalidate();
    }

    pub(crate) fn scroll_merge_manager(&mut self, rows: i32) {
        let next = scrolled_history_offset(self.manager_scroll, self.manager_row_count(), rows);
        if next != self.manager_scroll {
            self.manager_scroll = next;
            self.frames.invalidate();
        }
    }

    pub(super) fn dependency_first(&self) -> usize {
        self.dependency_scroll
            .as_ref()
            .zip(self.merge_manager_model.dependency_approval())
            .filter(|((commit, _), question)| *commit == question.commit_oid)
            .map_or(0, |((_, first), _)| *first)
    }

    /// The dependency approval card as it is drawn, while the Merge Manager's
    /// list shows it.
    pub(super) fn dependency_card(&self) -> Option<crate::ManagerDependencyLayout> {
        if !self.manager_open || self.manager_detail.is_some() || !self.manager_card_stands() {
            return None;
        }
        // A pending repair decision is asked about first, in the same place.
        if !matches!(
            self.shown_manager_banner(),
            Some(crate::ManagerBanner::DependencyApproval { .. })
        ) {
            return None;
        }
        Some(manager_dependency_layout_from(
            self.sidebar_width,
            i32::try_from(self.width).unwrap_or(i32::MAX),
            i32::try_from(self.content_page_height()).unwrap_or(i32::MAX),
            self.content_top(),
            self.merge_manager_model.dependency_approval()?,
            self.dependency_first(),
        ))
    }

    /// Scroll the card's releases, and answer whether they moved.
    pub(super) fn scroll_dependency_card(&mut self, releases: i32) -> bool {
        let Some(card) = self.dependency_card() else {
            return false;
        };
        let by = isize::try_from(releases).unwrap_or(0);
        self.show_dependency_release(card.first.saturating_add_signed(by).min(card.furthest()))
    }

    fn show_dependency_release(&mut self, first: usize) -> bool {
        let Some(question) = self.merge_manager_model.dependency_approval() else {
            return false;
        };
        if first == self.dependency_first() {
            return false;
        }
        self.dependency_scroll = Some((question.commit_oid.clone(), first));
        self.frames.invalidate();
        true
    }

    /// Scroll the card just far enough to show the release at `index`.
    pub(super) fn reveal_dependency_release(&mut self, index: usize) {
        let Some(card) = self.dependency_card() else {
            return;
        };
        let last = card.first + card.rows.len().saturating_sub(1);
        if index < card.first {
            self.show_dependency_release(index);
        } else if index > last {
            self.show_dependency_release(card.first + (index - last));
        }
    }

    /// A wheel over the card scrolls its releases, and one anywhere else on
    /// the page scrolls the history under it.
    pub(super) fn wheel_merge_manager(&mut self, position: (f64, f64), rows: i32) {
        if self
            .dependency_card()
            .is_some_and(|card| card.furthest() > 0 && card.card.contains(position.0, position.1))
        {
            self.scroll_dependency_card(rows);
        } else {
            self.scroll_merge_manager(rows);
        }
    }

    /// The keys read the page from its top: down through the card's releases
    /// and then through the history, and back the same way.
    pub(super) fn scroll_manager_page(&mut self, rows: i32) {
        let history_first = rows < 0 && self.manager_scroll > 0;
        if history_first || !self.scroll_dependency_card(rows) {
            self.scroll_merge_manager(rows);
        }
    }

    pub(crate) fn manager_event_at(&self, position: (f64, f64)) -> Option<usize> {
        if !self.manager_open || self.manager_detail.is_some() || self.picker.is_some() {
            return None;
        }
        let row = manager_list_layout(
            self.sidebar_width,
            i32::try_from(self.width).unwrap_or(i32::MAX),
            i32::try_from(self.content_page_height()).unwrap_or(i32::MAX),
            self.content_top(),
            self.shown_manager_banner(),
        )
        .row_at(position)?;
        let drawn = self.manager_row_count().saturating_sub(self.manager_scroll);
        (row < drawn).then_some(row)
    }

    pub(super) fn hovered_manager_event(&self) -> Option<usize> {
        self.manager_event_at(self.pointer_position?)
    }

    pub(super) fn chat_title(&self, identity: &str) -> Option<String> {
        self.chats
            .by_identity(identity)
            .map(|entry| entry.chat.title())
    }

    pub(super) fn open_manager_event(&mut self, row: usize) {
        let Some(entry) = self.manager_row(row) else {
            return;
        };
        let following = entry
            .running_child()
            .map(|child| (child.stream_id.clone(), child.highest_sequence));
        let lines = match manager_entry_text(entry) {
            Ok(lines) => lines,
            Err(error) => {
                self.notice = Some(Notice::navigation_detail(
                    "notice.could_not_reserve_the_bounded_merge_manager_deta_5ff3dd",
                    format!("{error:#}"),
                ));
                self.frames.invalidate();
                return;
            }
        };
        let detail = ManagerEntryDetail {
            key: entry.key,
            title: entry.title.clone(),
            title_source: entry.title_source.clone(),
            proposal: entry.proposal.clone(),
            identity: crate::manager::canonical_manager_text(|| manager_entry_identity(entry)),
            identity_facts: Some(ManagerIdentity::of(entry)),
            lines,
            // A log is read from its end: what a gate run is at now, and what
            // a failed one has to say for itself, are both there. A record
            // that ran no child is short enough to open at its start.
            scroll: if entry.holds_a_child() {
                ManagerDetailScroll::Tail
            } else {
                ManagerDetailScroll::At(TextPosition { line: 0, byte: 0 })
            },
            mode: if entry.holds_a_child() {
                ManagerDetailMode::Live
            } else {
                ManagerDetailMode::Held
            },
            newer_output: false,
            refresh_on_follow: false,
            content_revision: 0,
            wrapped_rows: Default::default(),
            following,
            selection: None,
        };
        // The entry's own name stays out of the journal: a paused manager
        // carries the words whoever paused it wrote.
        let key = detail.key;
        let lines = detail.lines.len();
        self.manager_detail = Some(detail);
        self.frames.invalidate();
        let _ = diagnostic_line(format!(
            "mutator_merge_manager_entry_opened entry={key} row={row} lines={lines}\n"
        ));
    }

    pub(super) fn follow_open_manager_entry(&mut self) {
        let Some(detail) = self.manager_detail.as_ref() else {
            return;
        };
        let Some((stream_id, held)) = detail.following.clone() else {
            return;
        };
        let Some(entry) = self.merge_manager_model.entry(detail.key) else {
            return;
        };
        let identity = crate::manager::canonical_manager_text(|| manager_entry_identity(entry));
        let identity_facts = Some(ManagerIdentity::of(entry));
        let Some(child) = entry.child(&stream_id) else {
            return;
        };
        let finished = child.finished;
        let highest = child.highest_sequence;
        let has_arrived = child.lines.iter().any(|(sequence, _)| *sequence > held);
        if !has_arrived && identity == detail.identity && !finished {
            return;
        }
        let Some(detail) = self.manager_detail.as_mut() else {
            return;
        };
        if detail.mode == ManagerDetailMode::Held {
            let waiting = has_arrived || identity != detail.identity || finished;
            if detail.newer_output != waiting {
                detail.newer_output = waiting;
                self.frames.invalidate();
            }
            return;
        }
        if detail.refresh_on_follow {
            match manager_entry_text(entry) {
                Ok(lines) => {
                    detail.lines = lines;
                    detail.content_revision = detail.content_revision.wrapping_add(1);
                    detail.identity = identity;
                    detail.identity_facts = identity_facts;
                    detail.following = (!finished).then_some((stream_id, highest));
                    detail.refresh_on_follow = false;
                    detail.newer_output = false;
                    self.frames.invalidate();
                }
                Err(error) => {
                    self.notice = Some(Notice::navigation_detail(
                        "notice.could_not_show_the_latest_manager_output_279e25",
                        format!("{error:#}"),
                    ))
                }
            }
            return;
        }
        let mut bounded = match ManagerDetailBuilder::from_existing(&detail.lines) {
            Ok(bounded) => bounded,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_manager_detail_stream_refused error={}\n",
                    diagnostic_detail(&error),
                ));
                return;
            }
        };
        for (_, text) in child.lines.iter().filter(|(sequence, _)| *sequence > held) {
            if let Err(error) = bounded.push(text) {
                let _ = diagnostic_line(format!(
                    "mutator_manager_detail_stream_refused error={}\n",
                    diagnostic_detail(&error),
                ));
                return;
            }
        }
        // Evicting older log lines shifts line indices and invalidates existing TextPosition
        // selections, so selections are cleared whenever lines are omitted.
        let evicted = bounded.omitted > 0;
        detail.lines = match bounded.finish() {
            Ok(lines) => lines,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_manager_detail_stream_refused error={}\n",
                    diagnostic_detail(&error),
                ));
                return;
            }
        };
        detail.content_revision = detail.content_revision.wrapping_add(1);
        if evicted {
            detail.selection = None;
        }
        detail.identity = identity;
        detail.identity_facts = identity_facts;
        detail.following = (!finished).then_some((stream_id, highest));
        self.frames.invalidate();
    }

    pub(super) fn close_manager_event(&mut self) -> bool {
        if self.manager_detail.take().is_none() {
            return false;
        }
        self.frames.invalidate();
        let _ = diagnostic_line("mutator_merge_manager_entry_closed\n".to_owned());
        true
    }

    pub(super) fn manager_detail_layout(&self) -> Option<ManagerDetailLayout> {
        self.manager_detail.as_ref()?;
        Some(manager_detail_layout(
            self.sidebar_width,
            i32::try_from(self.width).unwrap_or(i32::MAX),
            i32::try_from(self.content_page_height()).unwrap_or(i32::MAX),
            self.content_top(),
        ))
    }

    pub(crate) fn scroll_manager_detail(&mut self, lines: i32) {
        let Some(layout) = self.manager_detail_layout() else {
            return;
        };
        let Some(detail) = self.manager_detail.as_ref() else {
            return;
        };
        let last = layout.last_start(&self.font, detail);
        let held = layout.clamped(&self.font, detail, detail.scroll);
        let next = held.saturating_add_signed(lines as isize).min(last);
        let scroll = if next == last {
            ManagerDetailScroll::Tail
        } else {
            ManagerDetailScroll::At(layout.source_position(&self.font, detail, next))
        };
        let Some(detail) = self.manager_detail.as_mut() else {
            return;
        };
        detail.scroll = scroll;
        if lines == i32::MAX {
            detail.selection = None;
        }
        let live = scroll == ManagerDetailScroll::Tail && detail.selection.is_none();
        if live && detail.mode == ManagerDetailMode::Held {
            detail.refresh_on_follow = true;
        }
        detail.mode = if live {
            ManagerDetailMode::Live
        } else {
            ManagerDetailMode::Held
        };
        self.follow_open_manager_entry();
        self.frames.invalidate();
    }

    /// The lines one Page key moves through the opened entry, which is a
    /// screenful less the line the reader keeps their place by.
    pub(super) fn manager_detail_page(&self) -> i32 {
        self.manager_detail_layout()
            .map(|layout| {
                i32::try_from(layout.rows)
                    .unwrap_or(i32::MAX)
                    .saturating_sub(1)
                    .max(1)
            })
            .unwrap_or(1)
    }

    pub(super) fn manager_detail_position(&self, position: (f64, f64)) -> Option<TextPosition> {
        if !self.manager_open || self.picker.is_some() {
            return None;
        }
        let layout = self.manager_detail_layout()?;
        let detail = self.manager_detail.as_ref()?;
        let first = layout.clamped(&self.font, detail, detail.scroll);
        layout.position_at(&self.font, detail, first, position.0, position.1)
    }

    pub(super) fn begin_manager_entry_selection(&mut self, position: (f64, f64)) {
        let Some(position) = self.manager_detail_position(position) else {
            return;
        };
        let Some(detail) = self.manager_detail.as_mut() else {
            return;
        };
        detail.selection = Some(LineSelection::begin(position));
        detail.mode = ManagerDetailMode::Held;
        self.pointer_drag = Some(DragTarget::ManagerEntryText);
        self.frames.invalidate();
    }

    pub(super) fn select_all_manager_entry(&mut self) {
        let Some(detail) = self.manager_detail.as_mut() else {
            return;
        };
        let Some(last) = detail.lines.len().checked_sub(1) else {
            return;
        };
        let mut selection = LineSelection::begin(TextPosition { line: 0, byte: 0 });
        selection.drag_to(TextPosition {
            line: last,
            byte: detail.lines[last].len(),
        });
        detail.selection = Some(selection);
        detail.mode = ManagerDetailMode::Held;
        self.frames.invalidate();
    }

    /// Copies the selected manager entry text to the clipboard using the original unwrapped lines
    /// and indentation rather than soft-wrapped display rows.
    pub(super) fn copy_manager_selection(&mut self) {
        let Some(detail) = self.manager_detail.as_ref() else {
            return;
        };
        let Some(selection) = detail.selection.filter(|selection| !selection.is_empty()) else {
            return;
        };
        let text = match try_selected_lines_text(
            selection,
            detail.lines.iter().map(String::as_str),
            usize::MAX,
        ) {
            Ok(text) => text,
            Err(error) => {
                self.notice = Some(Notice::navigation_detail(
                    "notice.could_not_copy_the_bounded_merge_manager_selecti_1b7d5c",
                    format!("{error:#}"),
                ));
                self.frames.invalidate();
                return;
            }
        };
        if text.is_empty() {
            return;
        }
        let _ = diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
        self.set_clipboard(text);
    }
}

/// Returns whether canonical's origin push URL is the official SeedDesk repo (must stay in sync
/// with seeddesk-merge-manager's canonical_push::seeddesk_push); unreadable URLs return false.
pub(crate) fn seeddesk_origin_is_official(canonical_root: &std::path::Path) -> bool {
    crate::workspace::checkout_git_stdout(
        canonical_root,
        &["remote", "get-url", "--push", "--all", "origin"],
        "read where SeedDesk's landed work is pushed",
    )
    .is_ok_and(|urls| {
        urls.lines()
            .any(seeddesk_workflow::origin_push::is_official_seeddesk_repository)
    })
}
