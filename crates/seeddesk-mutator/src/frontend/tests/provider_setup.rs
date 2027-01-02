//! Tests first-time provider setup in Settings -> Providers using ProviderDoubles placed under the
//! test HOME. Real installed-runtime discovery through an actual launch remains in guest VM tests.

use super::*;
use crate::frontend::headless::{HeadlessMutator, ProviderDoubles};

fn stored_providers(window: &HeadlessMutator) -> BTreeSet<String> {
    let settings = window
        .mutator
        .chat_store
        .shared_state_directory
        .join(seeddesk_core::vm_slots::MUTATOR_SETTINGS_FILE_NAME);
    match fs::read(&settings) {
        Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes)
            .expect("a whole settings file")["enabled_providers"]
            .as_array()
            .map(|providers| {
                providers
                    .iter()
                    .map(|provider| provider.as_str().expect("a provider name").to_owned())
                    .collect()
            })
            .unwrap_or_default(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeSet::new(),
        Err(error) => panic!("read the Mutator settings: {error}"),
    }
}

fn names(backends: &[Backend]) -> BTreeSet<String> {
    backends
        .iter()
        .map(|backend| {
            serde_json::to_value(backend)
                .expect("a backend serializes")
                .as_str()
                .expect("a backend is a name")
                .to_owned()
        })
        .collect()
}

fn check(window: &mut HeadlessMutator, backend: Backend, enabled: bool) {
    window.mutator.settings.provider_scroll = Backend::ALL
        .iter()
        .position(|entry| *entry == backend)
        .unwrap();
    let prefix = format!(
        "mutator_provider_setup_finished backend={} ",
        backend.diagnostic_name()
    );
    let finished = || {
        crate::recorded_diagnostics()
            .into_iter()
            .filter(|line| line.starts_with(&prefix))
            .collect::<Vec<_>>()
    };
    let before = finished().len();
    let width = i32::try_from(window.mutator.width).unwrap();
    // Below the Git identity form while it shows.
    let top =
        crate::provider_rows_top(window.mutator.settings_page_top(), &window.mutator.settings);
    window.click_area(crate::provider_button_area(
        window.mutator.sidebar_width,
        width,
        top,
        backend,
        window.mutator.settings.provider_scroll,
    ));
    window.run_until(&format!("{backend:?}'s setup check"), |_| {
        finished().len() > before
    });
    assert_eq!(
        finished().pop().unwrap(),
        format!("{prefix}enabled={enabled}\n"),
        "{backend:?}: {:?}",
        window.mutator.settings.provider_errors.get(&backend)
    );
    window.settle_filesystem();
    assert_eq!(
        window.mutator.settings.enabled_providers.contains(&backend),
        enabled,
        "{backend:?}: {:?}",
        window.mutator.settings.provider_errors.get(&backend)
    );
}

#[test]
fn usage_polling_can_be_disabled_without_disabling_the_provider_and_is_saved() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository();
    let home = temporary.path().join("home");
    let executables = ProviderDoubles::prepare(&home, &[Backend::Codex]);
    let mut window = HeadlessMutator::open_with_executables(temporary, repository, executables);
    window.focus();
    window
        .mutator
        .settings_store
        .set_provider_enabled(Backend::Codex, true)
        .unwrap();
    window.mutator.select_settings();
    window.settle_filesystem();
    window.mutator.select_settings_page(SettingsPage::Providers);
    let top = window.mutator.settings_page_top();
    let button = crate::usage_polling_button_area(
        window.mutator.sidebar_width,
        window.mutator.width as i32,
        top,
        Backend::Codex,
        0,
    );
    window.click_area(button);
    window.settle_filesystem();
    let store = &window.mutator.settings_store;
    assert!(store.require_provider_enabled(Backend::Codex).is_ok());
    assert!(store.require_usage_polling(Backend::Codex).is_err());
    assert!(store
        .load()
        .unwrap()
        .usage_polling_disabled
        .contains(&Backend::Codex));
    assert_eq!(
        crate::usage_polling_label(&window.mutator.settings, Backend::Codex),
        "Usage polling: Off"
    );
    window.click_area(button);
    window.settle_filesystem();
    assert!(window
        .mutator
        .settings_store
        .require_usage_polling(Backend::Codex)
        .is_ok());
    window
        .mutator
        .settings_store
        .set_provider_enabled(Backend::Codex, false)
        .unwrap();
    assert!(window
        .mutator
        .settings_store
        .require_usage_polling(Backend::Codex)
        .is_err());
}

#[test]
fn every_provider_is_set_up_against_its_own_cli_and_a_refusal_changes_no_other_choice() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository();
    let home = temporary.path().join("home");
    let executables = ProviderDoubles::prepare(&home, &[]);
    let mut window = HeadlessMutator::open_with_executables(temporary, repository, executables);
    window.focus();
    window.click_area(new_chat_button_area(window.mutator.sidebar_width));
    window.settle_filesystem();
    assert!(window.mutator.settings_open);
    assert_eq!(window.mutator.settings.page, SettingsPage::Providers);

    check(&mut window, Backend::Claude, false);
    let refusal = window.mutator.settings.provider_errors[&Backend::Claude].clone();
    assert!(refusal.contains("is not installed at"), "{refusal}");
    assert!(stored_providers(&window).is_empty());

    ProviderDoubles::install(&home, Backend::Codex);
    check(&mut window, Backend::Codex, true);
    assert_eq!(stored_providers(&window), names(&[Backend::Codex]));

    ProviderDoubles::install_signed_out_claude(&home);
    check(&mut window, Backend::Claude, false);
    let refusal = window.mutator.settings.provider_errors[&Backend::Claude].clone();
    assert!(refusal.contains("is not signed in"), "{refusal}");
    assert_eq!(
        stored_providers(&window),
        names(&[Backend::Codex]),
        "a failed Claude setup altered the Codex choice"
    );

    ProviderDoubles::install(&home, Backend::Claude);
    check(&mut window, Backend::Claude, true);
    assert_eq!(
        stored_providers(&window),
        names(&[Backend::Codex, Backend::Claude])
    );
    ProviderDoubles::install(&home, Backend::Gemini);
    check(&mut window, Backend::Gemini, true);
    ProviderDoubles::install(&home, Backend::Pi);
    check(&mut window, Backend::Pi, true);
    assert_eq!(stored_providers(&window), names(&Backend::ALL));
    assert!(window.mutator.settings.provider_errors.is_empty());
}

/// Remove the commit identity the test repository's own configuration
/// gives, as a fresh clone has none.
pub(super) fn forget_git_identity(repository: &Path) {
    for key in ["user.name", "user.email"] {
        run_git(repository, &["config", "--unset", key]);
    }
}

#[test]
fn check_and_enable_requires_a_git_identity_and_takes_one_set_later() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository();
    forget_git_identity(&repository);
    // The window's own Git configuration, which the sealed home holds.
    let git_config = PathBuf::from(std::env::var_os("HOME").expect("a home")).join(".gitconfig");
    assert!(!git_config.exists());
    let home = temporary.path().join("home");
    let executables = ProviderDoubles::prepare(&home, &[Backend::Codex]);
    let mut window = HeadlessMutator::open_with_executables(temporary, repository, executables);
    window.focus();
    window.click_area(new_chat_button_area(window.mutator.sidebar_width));
    window.settle_filesystem();
    assert_eq!(window.mutator.settings.page, SettingsPage::Providers);

    check(&mut window, Backend::Codex, false);
    let refusal = window.mutator.settings.provider_errors[&Backend::Codex].clone();
    for expected in [
        "Git does not know your name and email address yet.",
        "Every commit you keep records your name and email address.",
        "git config --global user.name \"Your Name\"",
        "git config --global user.email \"you@example.com\"",
        "then check again in Settings → Providers.",
    ] {
        assert!(
            refusal.contains(expected),
            "{expected:?} missing from {refusal}"
        );
    }
    assert!(!refusal.contains("Please tell me who you are"), "{refusal}");
    assert!(stored_providers(&window).is_empty());
    window.draw();
    assert_eq!(window.mutator.last_render_error, None);
    let shown = window
        .mutator
        .shown_text
        .shown
        .lines()
        .iter()
        .map(|line| line.whole.as_deref().unwrap_or(&line.text).to_owned())
        .collect::<Vec<_>>();
    assert!(shown.join(" ").contains(&refusal), "{refusal}\n{shown:#?}");

    seeddesk_atomic_file::write(&git_config, "[user]\n\tname = Ada Lovelace\n").unwrap();
    check(&mut window, Backend::Codex, false);
    let refusal = window.mutator.settings.provider_errors[&Backend::Codex].clone();
    assert!(
        refusal.starts_with("Git does not know your email address yet."),
        "{refusal}"
    );
    assert!(stored_providers(&window).is_empty());

    seeddesk_atomic_file::write(
        &git_config,
        "[user]\n\tname = Ada Lovelace\n\temail = ada@example.invalid\n",
    )
    .unwrap();
    check(&mut window, Backend::Codex, true);
    assert_eq!(stored_providers(&window), names(&[Backend::Codex]));
    assert!(window.mutator.settings.provider_errors.is_empty());
}

fn shown_text(window: &mut HeadlessMutator) -> String {
    window.draw();
    assert_eq!(window.mutator.last_render_error, None);
    window
        .mutator
        .shown_text
        .shown
        .lines()
        .iter()
        .map(|line| line.whole.as_deref().unwrap_or(&line.text).to_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn the_provider_list_asks_for_a_missing_git_identity_and_saves_it_for_every_project() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository();
    forget_git_identity(&repository);
    // The window's own Git configuration, which the sealed home holds.
    let git_config = PathBuf::from(std::env::var_os("HOME").expect("a home")).join(".gitconfig");
    assert!(!git_config.exists());
    let home = temporary.path().join("home");
    let executables = ProviderDoubles::prepare(&home, &[Backend::Codex]);
    let mut window = HeadlessMutator::open_with_executables(temporary, repository, executables);
    window.focus();
    window.mutator.open_provider_setup();
    window.settle_filesystem();

    assert_eq!(
        window.mutator.settings.git_identity.problem.as_deref(),
        Some("Git does not know your name and email address yet.")
    );
    let shown = shown_text(&mut window);
    for expected in [
        "Git does not know your name and email address yet.",
        "Every commit you keep records both. Save sets them for all your Git projects.",
        "Your name",
        "Your email address",
    ] {
        assert!(
            shown.contains(expected),
            "{expected:?} missing from {shown}"
        );
    }

    let width = i32::try_from(window.mutator.width).unwrap();
    let form = crate::git_identity_form_layout(
        window.mutator.sidebar_width,
        width,
        window.mutator.settings_page_top(),
    );
    window.click_area(form.name);
    window.type_text("<>");
    window.press_key(Keysym::Tab, None);
    assert_eq!(window.mutator.settings.page, SettingsPage::Providers);
    window.type_text("ada@example.invalid");
    window.click_area(form.save);
    window.settle_filesystem();
    let refusal = window
        .mutator
        .settings
        .git_identity
        .error
        .clone()
        .expect("a name Git refuses is told");
    assert!(
        refusal.starts_with("Git refuses the name and email address set for your commits:"),
        "{refusal}"
    );
    assert!(shown_text(&mut window).contains(&refusal));
    assert!(!git_config.exists(), "a refused identity was written");

    window.click_area(form.name);
    window.ctrl_key(Keysym::a);
    window.type_text("  Ada Lovelace ");
    window.press_key(Keysym::Return, None);
    window.settle_filesystem();
    assert_eq!(window.mutator.settings.git_identity.problem, None);
    assert_eq!(window.mutator.settings.git_identity.focused, None);
    let saved = fs::read_to_string(&git_config).unwrap();
    assert!(saved.contains("name = Ada Lovelace\n"), "{saved}");
    assert!(saved.contains("email = ada@example.invalid\n"), "{saved}");
    assert!(!shown_text(&mut window).contains("Your email address"));

    check(&mut window, Backend::Codex, true);
    assert_eq!(stored_providers(&window), names(&[Backend::Codex]));
}

#[test]
fn an_old_claude_code_is_refused_as_the_mutators_requirement_with_the_update_command() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository();
    let home = temporary.path().join("home");
    let executables = ProviderDoubles::prepare(&home, &[]);
    let mut window = HeadlessMutator::open_with_executables(temporary, repository, executables);
    window.focus();
    window.mutator.open_provider_setup();
    window.settle_filesystem();

    ProviderDoubles::install_claude_release(&home, "2.1.200");
    check(&mut window, Backend::Claude, false);
    assert_eq!(
        window.mutator.settings.provider_errors[&Backend::Claude],
        "The Mutator needs Claude Code 2.1.277 or newer, and this one is 2.1.200. \
         Update it with claude update, then check again in Settings → Providers."
    );
    assert!(stored_providers(&window).is_empty());

    ProviderDoubles::install_claude_release(&home, "2.1.277");
    check(&mut window, Backend::Claude, true);
    assert_eq!(stored_providers(&window), names(&[Backend::Claude]));
}

#[test]
fn provider_path_controls_save_check_cancel_and_restore_automatic_discovery() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository();
    let home = temporary.path().join("home");
    let executables = ProviderDoubles::prepare(&home, &[Backend::Codex]);
    let other = home.join(".local/bin/another-codex");
    fs::copy(&executables.codex, &other).unwrap();
    let mut window = HeadlessMutator::open_with_executables(temporary, repository, executables);
    window.focus();
    window.click_area(new_chat_button_area(window.mutator.sidebar_width));
    window.settle_filesystem();
    let width = i32::try_from(window.mutator.width).unwrap();
    let top = window.mutator.settings_page_top();
    let path_field =
        crate::provider_path_area(window.mutator.sidebar_width, width, top, Backend::Codex, 0);
    let save =
        crate::provider_save_path_area(window.mutator.sidebar_width, width, top, Backend::Codex, 0);
    window.click_area(path_field);
    assert_eq!(
        window.mutator.settings.provider_path_edit,
        Some(Backend::Codex)
    );
    window.type_text(other.to_str().unwrap());
    window.click_area(save);
    window.settle_filesystem();
    assert_eq!(
        window.mutator.settings.provider_paths[&Backend::Codex],
        other
    );
    assert!(!window
        .mutator
        .settings
        .enabled_providers
        .contains(&Backend::Codex));
    check(&mut window, Backend::Codex, true);

    window.click_area(path_field);
    window.type_text("unsaved");
    window.press_key(Keysym::Escape, None);
    assert!(window.mutator.settings_open);
    assert!(window.mutator.settings.provider_path_edit.is_none());
    assert_eq!(
        window.mutator.settings.provider_paths[&Backend::Codex],
        other
    );

    window.click_area(path_field);
    window.mutator.settings.provider_path_editor.select_all();
    window.press_key(Keysym::BackSpace, None);
    window.press_key(Keysym::Return, None);
    window.settle_filesystem();
    assert!(!window
        .mutator
        .settings
        .provider_paths
        .contains_key(&Backend::Codex));
    assert!(stored_providers(&window).is_empty());
    check(&mut window, Backend::Codex, true);

    window.click_area(path_field);
    window.type_text("relative-cli");
    window.press_key(Keysym::Return, None);
    window.settle_filesystem();
    assert!(window.mutator.settings.provider_errors[&Backend::Codex]
        .contains("absolute executable path"));
    assert_eq!(stored_providers(&window), names(&[Backend::Codex]));
}

fn held_provider_path_save() -> (
    HeadlessMutator,
    crate::frontend::filesystem::FilesystemExecutor,
    PathBuf,
) {
    let (temporary, repository) = test_repository();
    let home = temporary.path().join("home");
    let executables = ProviderDoubles::prepare(&home, &[Backend::Codex]);
    let path = executables.codex.clone();
    let mut window = HeadlessMutator::open_with_executables(temporary, repository, executables);
    window.focus();
    window.mutator.select_settings();
    window.mutator.select_settings_page(SettingsPage::Providers);
    window.settle_filesystem();
    window.settle_filesystem();
    let executor = window.take_disk_queue();
    let width = i32::try_from(window.mutator.width).unwrap();
    let top = window.mutator.settings_page_top();
    window.click_area(crate::provider_path_area(
        window.mutator.sidebar_width,
        width,
        top,
        Backend::Codex,
        0,
    ));
    window.type_text(path.to_str().unwrap());
    window.press_key(Keysym::Return, None);
    assert!(window.mutator.workers.filesystem.pending("provider-choice"));
    (window, executor, path)
}

#[test]
fn an_older_provider_path_save_keeps_later_typing_and_its_error() {
    seeddesk_test_seal::seal_test!();
    let (mut window, executor, path) = held_provider_path_save();
    let completion = executor.execute_next().unwrap();
    window.type_text(" ");
    window.mutator.settings.error = Some("a newer field error".into());
    let before = window
        .mutator
        .settings
        .provider_path_editor
        .try_clone()
        .unwrap();
    executor.deliver(completion);
    window.mutator.poll_filesystem();
    assert_eq!(
        window.mutator.settings.provider_paths[&Backend::Codex],
        path
    );
    assert_eq!(
        window.mutator.settings.provider_path_edit,
        Some(Backend::Codex)
    );
    assert_eq!(window.mutator.settings.provider_path_editor, before);
    assert_eq!(
        window.mutator.settings.error.as_deref(),
        Some("a newer field error")
    );
    window.press_key(Keysym::Return, None);
    executor.deliver(executor.execute_next().unwrap());
    window.mutator.poll_filesystem();
    assert!(window.mutator.settings.provider_path_edit.is_none());
    assert!(window.mutator.settings.error.is_none());
}

#[test]
fn an_older_provider_path_save_keeps_another_providers_field() {
    seeddesk_test_seal::seal_test!();
    let (mut window, executor, path) = held_provider_path_save();
    let completion = executor.execute_next().unwrap();
    window.mutator.edit_provider_path(Backend::Claude);
    window.type_text("/another/provider");
    window.mutator.settings.provider_path_editor.select_all();
    let before = window
        .mutator
        .settings
        .provider_path_editor
        .try_clone()
        .unwrap();
    executor.deliver(completion);
    window.mutator.poll_filesystem();
    assert_eq!(
        window.mutator.settings.provider_paths[&Backend::Codex],
        path
    );
    assert_eq!(
        window.mutator.settings.provider_path_edit,
        Some(Backend::Claude)
    );
    assert_eq!(window.mutator.settings.provider_path_editor, before);
}

#[test]
fn a_provider_path_save_cannot_close_an_identically_reopened_editor() {
    seeddesk_test_seal::seal_test!();
    let (mut window, executor, path) = held_provider_path_save();
    let completion = executor.execute_next().unwrap();
    let old_session = window.mutator.settings.paste_session;
    window.press_key(Keysym::Escape, None);
    window.mutator.edit_provider_path(Backend::Codex);
    window.type_text(path.to_str().unwrap());
    assert_ne!(window.mutator.settings.paste_session, old_session);
    let before = window
        .mutator
        .settings
        .provider_path_editor
        .try_clone()
        .unwrap();
    executor.deliver(completion);
    window.mutator.poll_filesystem();
    assert_eq!(
        window.mutator.settings.provider_path_edit,
        Some(Backend::Codex)
    );
    assert_eq!(window.mutator.settings.provider_path_editor, before);
}

#[test]
fn an_untouched_provider_path_save_closes_its_editor() {
    seeddesk_test_seal::seal_test!();
    let (mut window, executor, path) = held_provider_path_save();
    executor.deliver(executor.execute_next().unwrap());
    window.mutator.poll_filesystem();
    assert!(window.mutator.settings.provider_path_edit.is_none());
    assert_eq!(
        window.mutator.settings.provider_paths[&Backend::Codex],
        path
    );
    // Clearing the override keeps the existing automatic discovery contract.
    window.mutator.edit_provider_path(Backend::Codex);
    window.mutator.settings.provider_path_editor.select_all();
    window.press_key(Keysym::BackSpace, None);
    window.press_key(Keysym::Return, None);
    executor.deliver(executor.execute_next().unwrap());
    window.mutator.poll_filesystem();
    assert!(window.mutator.settings.provider_path_edit.is_none());
    assert!(!window
        .mutator
        .settings
        .provider_paths
        .contains_key(&Backend::Codex));
    window.mutator.edit_provider_path(Backend::Codex);
    window.type_text("relative-cli");
    window.press_key(Keysym::Return, None);
    let before = window
        .mutator
        .settings
        .provider_path_editor
        .try_clone()
        .unwrap();
    executor.deliver(executor.execute_next().unwrap());
    window.mutator.poll_filesystem();
    assert_eq!(
        window.mutator.settings.provider_path_edit,
        Some(Backend::Codex)
    );
    assert_eq!(window.mutator.settings.provider_path_editor, before);
    assert!(window.mutator.settings.provider_errors[&Backend::Codex]
        .contains("absolute executable path"));
}
