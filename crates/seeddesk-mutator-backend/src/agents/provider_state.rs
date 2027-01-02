//! Per-chat native provider state. The selected login is the sole shared
//! provider-state exception; unrelated conversations never cross this view.

use super::model::{AgentModel, Backend};
use crate::{
    create_or_verify_private_subdirectory, ensure_private_provider_state_directory,
    open_owned_real_directory, pinned_directory_path, ChatWorkspace,
};
use anyhow::{ensure, Context, Result};
pub(super) use seeddesk_workflow::credential_mirror::read_regular;
use seeddesk_workflow::credential_mirror::{
    copy_credential_one_way, replace_owner_only, CredentialMirror, CredentialPush, MirroredFile,
};
use std::{
    fs,
    io::{self, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::PermissionsExt,
    },
    path::{Path, PathBuf},
    thread,
};

pub struct ProviderState {
    pub root: PathBuf,
    pub mounts: Vec<(PathBuf, PathBuf)>,
    pub read_only_mounts: Vec<(PathBuf, PathBuf)>,
    /// Quarantine provider state handle in the sandbox-writable cell; all Mutator I/O and the
    /// sandbox bind mount must go through this fd.
    pub quarantine_mount: Option<(crate::HeldDirectory, PathBuf)>,
    mirrors: Vec<CredentialMirror>,
    pushes: Vec<CredentialPush>,
    keyring_mirrors: Vec<GeminiKeyringMirror>,
}

#[cfg(test)]
thread_local! {
    /// Runs once in [`ProviderState::prepare_quarantine_at`] right after the
    /// state folder is held and before anything is written in it.
    static QUARANTINE_HELD_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

impl ProviderState {
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test_root(root: PathBuf) -> Self {
        Self {
            root,
            mounts: Vec::new(),
            read_only_mounts: Vec::new(),
            quarantine_mount: None,
            mirrors: Vec::new(),
            pushes: Vec::new(),
            keyring_mirrors: Vec::new(),
        }
    }

    pub fn prepare(workspace: &ChatWorkspace, model: AgentModel, profile: &Path) -> Result<Self> {
        Self::prepare_at(workspace, model, profile, profile)
    }

    /// Keep native state at its recorded location while taking the selected
    /// account's login, configuration and installed software from `profile`.
    pub fn prepare_at(
        workspace: &ChatWorkspace,
        model: AgentModel,
        profile: &Path,
        history_home: &Path,
    ) -> Result<Self> {
        // An unfinished fold of one of this chat's databases belongs to the
        // archive reapers alone: no provider gets the state until it is gone.
        seeddesk_workflow::worktree_storage::catalogs::refuse_unfinished_journal_fold(
            &workspace.common_git_directory,
            &workspace.identity,
        )?;
        let root =
            private_provider_state(&workspace.common_git_directory, &workspace.identity, model)?;
        let mut state = Self {
            root: root.clone(),
            mounts: vec![(root.clone(), history_home.to_owned())],
            read_only_mounts: [
                "AGENTS.md",
                "CLAUDE.md",
                "skills",
                "plugins/cache",
                "plugins/installed_plugins.json",
            ]
            .into_iter()
            .map(|name| (profile.join(name), history_home.join(name)))
            .filter(|(source, _)| source.exists())
            .collect(),
            quarantine_mount: None,
            mirrors: Vec::new(),
            pushes: Vec::new(),
            keyring_mirrors: Vec::new(),
        };
        match model.active_backend()? {
            Backend::Pi => {}
            Backend::Codex => {
                if profile.is_dir() {
                    state.mirrors.push(CredentialMirror::start(
                        profile,
                        &root,
                        MirroredFile::CodexAuth,
                    )?);
                }
                state.prepare_codex_configuration(profile)?;
            }
            Backend::Claude => {
                if profile.is_dir() {
                    state.mirrors.push(CredentialMirror::start(
                        profile,
                        &root,
                        MirroredFile::ClaudeCredentials,
                    )?);
                }
            }
            Backend::Gemini => {
                state.prepare_gemini_state(profile, history_home)?;
            }
        }
        Ok(state)
    }

    /// Isolates Quarantine state in the chat cell (never shared state): strictly one-way sign-in
    /// copy/push (recording in gateway accepted list before cell update, zero write-back on Drop),
    /// no host rules/skills/plugins, fail-closed on retired models.
    pub(crate) fn prepare_quarantine(
        model: AgentModel,
        profile: &Path,
        cell_directory: &Path,
        accepted_sign_ins: Option<std::sync::Arc<crate::quarantine::gateway::AcceptedSignIns>>,
    ) -> Result<Self> {
        Self::prepare_quarantine_at(model, profile, profile, cell_directory, accepted_sign_ins)
    }

    pub(crate) fn prepare_quarantine_at(
        model: AgentModel,
        profile: &Path,
        history_home: &Path,
        cell_directory: &Path,
        accepted_sign_ins: Option<std::sync::Arc<crate::quarantine::gateway::AcceptedSignIns>>,
    ) -> Result<Self> {
        let backend = model.active_backend()?;
        ensure!(
            backend != Backend::Pi,
            "Pi cannot run a Quarantine review. Choose another provider for it."
        );
        // Sandbox can write the cell, so hold the state dir by fd and act relative to it to prevent
        // symlink races.
        let cell = crate::HeldDirectory::open(cell_directory, "Quarantine cell")?;
        let held = cell
            .private_child(".provider-state")?
            .private_child(model.context_key())?;
        #[cfg(test)]
        if let Some(hook) = QUARANTINE_HELD_HOOK.with(|hook| hook.borrow_mut().take()) {
            hook();
        }
        let root = held.path().to_path_buf();
        let mut state = Self {
            root,
            mounts: Vec::new(),
            read_only_mounts: Vec::new(),
            quarantine_mount: Some((held, history_home.to_owned())),
            mirrors: Vec::new(),
            pushes: Vec::new(),
            keyring_mirrors: Vec::new(),
        };
        match backend {
            // Refused above, before the cell is touched.
            Backend::Pi => {}
            Backend::Codex => {
                if profile.is_dir() {
                    state.push_quarantine_sign_in(
                        profile,
                        None,
                        MirroredFile::CodexAuth,
                        accepted_sign_ins,
                    )?;
                }
                state.prepare_codex_quarantine_configuration(profile)?;
            }
            Backend::Claude => {
                if profile.is_dir() {
                    state.push_quarantine_sign_in(
                        profile,
                        None,
                        MirroredFile::ClaudeCredentials,
                        accepted_sign_ins,
                    )?;
                }
                // Ensure no stale `enabledPlugins` or host settings exist in the cell.
                state.write_state_file(Path::new("settings.json"), b"{}")?;
            }
            Backend::Gemini => {
                state.prepare_gemini_quarantine_state(profile)?;
            }
        }
        Ok(state)
    }

    fn quarantine_folder(&self, relative: Option<&Path>) -> Result<Option<crate::HeldDirectory>> {
        let Some((held, _)) = &self.quarantine_mount else {
            return Ok(None);
        };
        Ok(Some(match relative {
            Some(relative) => held.private_child(relative)?,
            None => held.child("", crate::Create::Never)?,
        }))
    }

    /// Start a strictly one-way sign-in push from `source` into the held state
    /// folder (or `relative` below it), recording every sign-in in
    /// `accepted_sign_ins` before updating the cell's copy.
    fn push_quarantine_sign_in(
        &mut self,
        source: &Path,
        relative: Option<&Path>,
        file: MirroredFile,
        accepted_sign_ins: Option<std::sync::Arc<crate::quarantine::gateway::AcceptedSignIns>>,
    ) -> Result<()> {
        let destination = self
            .quarantine_folder(relative)?
            .context("only a Quarantine provider pushes its sign-in one way")?;
        let push = CredentialPush::start(
            source,
            &destination.pinned_path().join("."),
            file,
            move |bytes| {
                if let Some(accepted) = &accepted_sign_ins {
                    accepted.record_from_credential_bytes(file, bytes);
                }
            },
        )
        .with_context(|| format!("push the sign-in into {}", destination.path().display()))?;
        self.pushes.push(push);
        Ok(())
    }

    /// Copies `file`'s sign-in into the held folder (or `relative`); addressing through the held fd
    /// keeps the copy in the opened directory regardless of later renames or symlinks.
    fn copy_quarantine_sign_in(
        &self,
        source: &Path,
        relative: Option<&Path>,
        file: MirroredFile,
    ) -> Result<()> {
        let destination = self
            .quarantine_folder(relative)?
            .context("only a Quarantine provider copies its sign-in one way")?;
        copy_credential_one_way(source, &destination.pinned_path().join("."), file)
            .with_context(|| format!("copy the sign-in into {}", destination.path().display()))
    }

    fn write_state_file(&self, relative: &Path, bytes: impl AsRef<[u8]>) -> Result<()> {
        match &self.quarantine_mount {
            Some((held, _)) => write_private_file_in(held, relative, bytes),
            None => write_private_file(&self.root, relative, bytes),
        }
    }

    pub fn clear_parked_turn_files(&self) {
        match &self.quarantine_mount {
            Some((held, _)) => {
                for name in [
                    crate::command_guard::PARK_ARM_FILE,
                    crate::command_guard::GEMINI_PARK_YIELDED_FILE,
                ] {
                    if held.entry(name).ok().flatten().is_some() {
                        let _ = held.remove_file(name);
                    }
                }
            }
            None => crate::command_guard::clear_parked_turn_files(&self.root),
        }
    }

    /// Returns `root` for parked-turn markers, or `None` in Quarantine (no parking tools in role,
    /// and the host must not address the sandbox-writable cell by path).
    pub fn park_marker_directory(&self) -> Option<&Path> {
        self.quarantine_mount
            .is_none()
            .then_some(self.root.as_path())
    }

    /// Quarantine Gemini (`agy`) state: minimal settings, swarm disabled, quarantine `PreToolUse`
    /// hooks, zero host skills/rules/plugins, and strictly one-way OAuth copy (never starts
    /// `CredentialMirror` or `GeminiKeyringMirror`).
    fn prepare_gemini_quarantine_state(&mut self, profile: &Path) -> Result<()> {
        let app_data = Path::new("antigravity-cli");
        let dest_app_data = self
            .quarantine_folder(Some(app_data))?
            .context("Quarantine Gemini state has no held folder")?;
        for relative in [
            "antigravity",
            "antigravity/conversations",
            "xdg-config",
            "xdg-config/antigravity",
        ] {
            self.quarantine_folder(Some(Path::new(relative)))?;
        }
        // Allow read_file(*) and SeedDesk's own tools, each by its exact name, so they do not
        // trigger permission prompts (which Quarantine refuses).
        let allow = std::iter::once("read_file(*)".to_owned())
            .chain(
                seeddesk_workflow::quarantine_review_tools::BRIDGE_TOOLS
                    .map(|tool| format!("mcp({}/{tool})", crate::vm_bridge::VM_MCP_SERVER_NAME)),
            )
            .collect::<Vec<_>>();
        self.write_state_file(
            Path::new("antigravity-cli/settings.json"),
            serde_json::to_vec(&serde_json::json!({
                "enableTerminalSandbox": false,
                "permissions": {
                    "allow": allow,
                    "deny": ["command(*)", "write_file(*)", "read_url(*)", "execute_url(*)"]
                }
            }))?,
        )?;
        self.write_state_file(
            Path::new("config/config.json"),
            serde_json::to_vec(&serde_json::json!({
                "plugins": {
                    "swarm": {"enabled": false}
                }
            }))?,
        )?;
        self.write_state_file(Path::new("config/projects/default-cli-project.json"), b"{}")?;
        self.write_state_file(
            Path::new("config/hooks.json"),
            crate::command_guard::gemini_quarantine_hooks_json()?,
        )?;
        let managed_gemini = crate::gemini_profile_state_dir(profile);
        let is_managed = managed_gemini.is_dir();
        if is_managed {
            let source_app_data = crate::gemini_profile_app_data_dir(profile);
            if source_app_data.is_dir() {
                self.copy_quarantine_sign_in(
                    &source_app_data,
                    Some(app_data),
                    MirroredFile::GeminiToken,
                )?;
            }
        } else {
            let default_token_file = crate::default_gemini_token_file(profile);
            if default_token_file.exists() {
                if let Some(source_dir) = default_token_file.parent().filter(|dir| dir.is_dir()) {
                    self.copy_quarantine_sign_in(
                        source_dir,
                        Some(app_data),
                        MirroredFile::GeminiToken,
                    )?;
                }
            } else {
                let destination_path = dest_app_data
                    .pinned_path()
                    .join(crate::GEMINI_TOKEN_FILE_NAME);
                if let Some(bytes) = crate::read_default_gemini_token(profile)? {
                    replace_owner_only(&destination_path, &bytes.0)?;
                } else {
                    match fs::remove_file(&destination_path) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => {
                            return Err(error).context("remove a previous quarantine Gemini login")
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Isolated per-chat Gemini (`agy`) state: filtered settings (no host MCP), read-only
    /// user/built-in skills (no `GEMINI.md`, which overrides Mutator rules), `PreToolUse` hooks,
    /// startup scaffolding, and OAuth mirroring (file or Secret Service bridge).
    fn prepare_gemini_state(&mut self, profile: &Path, history_home: &Path) -> Result<()> {
        let dest_app_data = create_or_verify_private_subdirectory(
            &self.root,
            Path::new("antigravity-cli"),
            "private Gemini app data",
        )?;
        let _ = create_or_verify_private_subdirectory(
            &self.root,
            Path::new("antigravity/conversations"),
            "private Gemini legacy conversations directory",
        )?;
        let _ = create_or_verify_private_subdirectory(
            &self.root,
            Path::new("xdg-config/antigravity"),
            "private Gemini XDG configuration directory",
        )?;
        let managed_gemini = crate::gemini_profile_state_dir(profile);
        let is_managed = managed_gemini.is_dir();
        let rules_root = if is_managed {
            managed_gemini.as_path()
        } else {
            profile
        };
        // Omit host GEMINI.md intentionally: agy injects it as highest-precedence
        // <RULE[user_global]>, overriding Mutator rules.
        let skill_paths: &[&str] = if is_managed {
            &["skills", "config/skills"]
        } else {
            &["config/skills"]
        };
        for relative in skill_paths {
            let source = rules_root.join(relative);
            if source.exists() {
                self.read_only_mounts
                    .push((source, history_home.join(relative)));
            }
        }
        // Expose `agy`'s built-in skills read-only when installed beside the
        // host profile, without exposing any host conversations or tokens.
        if let Ok(default_home) = crate::gemini_home_directory() {
            let builtin = default_home.join("antigravity-cli/builtin");
            if fs::symlink_metadata(&builtin)
                .is_ok_and(|metadata| !metadata.file_type().is_symlink() && metadata.is_dir())
            {
                self.read_only_mounts
                    .push((builtin, history_home.join("antigravity-cli/builtin")));
            }
        }
        // Filtered settings: never inherit host MCP servers or trusted paths.
        write_private_file(
            &self.root,
            Path::new("antigravity-cli/settings.json"),
            serde_json::to_vec(&serde_json::json!({
                "enableTerminalSandbox": false
            }))?,
        )?;
        // Pre-seed config.json to keep swarm disabled and suppress missing-project log spam on
        // every tool call.
        write_private_file(
            &self.root,
            Path::new("config/config.json"),
            serde_json::to_vec(&serde_json::json!({
                "plugins": {
                    "swarm": {"enabled": false}
                }
            }))?,
        )?;
        write_private_file(
            &self.root,
            Path::new("config/projects/default-cli-project.json"),
            b"{}",
        )?;
        write_private_file(
            &self.root,
            Path::new("config/hooks.json"),
            crate::command_guard::gemini_hooks_json()?,
        )?;
        if is_managed {
            let source_app_data = crate::gemini_profile_app_data_dir(profile);
            if source_app_data.is_dir() {
                self.mirrors.push(CredentialMirror::start(
                    &source_app_data,
                    &dest_app_data,
                    MirroredFile::GeminiToken,
                )?);
            }
        } else {
            let default_token_file = crate::default_gemini_token_file(profile);
            if default_token_file.exists() {
                if let Some(source_dir) = default_token_file.parent().filter(|dir| dir.is_dir()) {
                    self.mirrors.push(CredentialMirror::start(
                        source_dir,
                        &dest_app_data,
                        MirroredFile::GeminiToken,
                    )?);
                }
            } else {
                self.keyring_mirrors
                    .push(GeminiKeyringMirror::start(profile, &dest_app_data)?);
            }
        }
        Ok(())
    }

    /// Place a staged Gemini terminal fork into this chat's isolated
    /// `antigravity-cli` directory once and return its conversation ID.
    pub fn place_gemini_terminal_fork(&self) -> Result<Option<String>> {
        let staged = self.root.join(GEMINI_TERMINAL_FORK_DIRECTORY);
        let Some(session) = read_regular(&staged.join(GEMINI_TERMINAL_FORK_SESSION), 128)? else {
            return Ok(None);
        };
        let session = String::from_utf8(session)
            .ok()
            .map(|session| session.trim().to_owned())
            .filter(|session| valid_gemini_session_id(session))
            .context(
                "the terminal Gemini conversation this chat was forked from names no valid session",
            )?;
        let app_data = Path::new("antigravity-cli");
        let staged_db = staged.join(GEMINI_TERMINAL_FORK_DB);
        self.import_file(
            &staged_db,
            &app_data.join("conversations").join(format!("{session}.db")),
        )
        .context("place the forked Gemini conversation database")?;
        let staged_annotations = staged.join(GEMINI_TERMINAL_FORK_ANNOTATIONS);
        if staged_annotations.is_file() {
            self.import_file(
                &staged_annotations,
                &app_data
                    .join("annotations")
                    .join(format!("{session}.pbtxt")),
            )
            .context("place the forked Gemini conversation annotations")?;
        }
        let staged_brain = staged.join(GEMINI_TERMINAL_FORK_BRAIN);
        if staged_brain.is_dir() {
            self.import_directory(&staged_brain, &app_data.join("brain").join(&session))
                .context("place the forked Gemini brain directory")?;
        }
        Ok(Some(session))
    }

    /// The Codex app-server invocation for this profile. It switches off
    /// exactly the MCP servers the configuration Codex reads here declares,
    /// never those of the host profile this one was filtered from.
    pub fn codex_arguments(
        &self,
        bridge: &crate::vm_bridge::McpBridgeDeclaration,
        file_credentials: bool,
        native_questions: bool,
    ) -> Result<Vec<String>> {
        let configuration = match &self.quarantine_mount {
            Some((held, _)) => held.pinned_path().join("config.toml"),
            None => self.root.join("config.toml"),
        };
        crate::codex_account_arguments_reading(
            bridge,
            &configuration,
            &self.root.join("config.toml"),
            file_credentials,
            native_questions,
        )
    }

    /// Import only an already recorded conversation, without importing its
    /// containing history directory or overwriting newer private history.
    pub fn import_file(&self, source: &Path, relative: &Path) -> Result<PathBuf> {
        ensure!(
            relative
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_))),
            "invalid native conversation path"
        );
        let (_directory, destination) = private_file(&self.root, relative)?;
        match fs::symlink_metadata(&destination) {
            Ok(metadata) => ensure!(
                metadata.is_file(),
                "native conversation must be a regular file"
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let bytes = read_regular(source, 512 * 1024 * 1024)?
                    .context("recorded native conversation is missing")?;
                let mut replacement = seeddesk_atomic_file::Replacing::create_exact(&destination)?;
                replacement
                    .file()
                    .set_permissions(fs::Permissions::from_mode(0o600))?;
                replacement.write_all(&bytes)?;
                replacement.commit_new()?;
            }
            Err(error) => return Err(error).context("inspect private native conversation"),
        }
        Ok(self.root.join(relative))
    }

    /// `default_home` is the Claude home the accounts store lays added
    /// profiles out beside; see `claude_conversations`.
    pub fn import_claude_session(
        &self,
        profile: &Path,
        default_home: &Path,
        session: &str,
    ) -> Result<()> {
        ensure!(
            uuid::Uuid::parse_str(session).is_ok(),
            "invalid Claude session identity"
        );
        let source = claude_conversations(profile, default_home);
        let mut pending = vec![(source.clone(), 0)];
        let mut visited = 0;
        while let Some((directory, depth)) = pending.pop() {
            let entries = match fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error).context("locate this chat's Claude session"),
            };
            for entry in entries {
                visited += 1;
                ensure!(
                    visited <= 100_000,
                    "Claude session discovery exceeded its file limit"
                );
                let entry = entry?;
                let kind = entry.file_type()?;
                if kind.is_dir() && entry.file_name() == session {
                    self.import_directory(
                        &entry.path(),
                        &Path::new("projects").join(entry.path().strip_prefix(&source)?),
                    )?;
                } else if kind.is_dir() && depth < 2 {
                    pending.push((entry.path(), depth + 1));
                } else if kind.is_file() && entry.file_name() == format!("{session}.jsonl").as_str()
                {
                    self.import_file(
                        &entry.path(),
                        &Path::new("projects").join(entry.path().strip_prefix(&source)?),
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Places the staged terminal conversation where Claude looks for it from `working_directory`
    /// and returns its session ID (`None` if not forked). Placed once and never overwritten so
    /// retries after failure resume the same conversation.
    pub fn place_claude_terminal_fork(&self, working_directory: &Path) -> Result<Option<String>> {
        let staged = self.root.join(CLAUDE_TERMINAL_FORK_DIRECTORY);
        let Some(session) = read_regular(&staged.join(CLAUDE_TERMINAL_FORK_SESSION), 64)? else {
            return Ok(None);
        };
        let session = String::from_utf8(session)
            .ok()
            .map(|session| session.trim().to_owned())
            .filter(|session| uuid::Uuid::parse_str(session).is_ok())
            .context("the terminal conversation this chat was forked from names no session")?;
        let relative = Path::new("projects")
            .join(claude_project_directory_name(working_directory)?)
            .join(format!("{session}.jsonl"));
        self.import_file(&staged.join(CLAUDE_TERMINAL_FORK_CONVERSATION), &relative)
            .context("place the terminal conversation this chat was forked from")?;
        Ok(Some(session))
    }

    fn import_directory(&self, source: &Path, relative: &Path) -> Result<()> {
        let destination = self.root.join(relative);
        if !destination.exists() {
            if let Some(parent) = relative.parent() {
                create_or_verify_private_subdirectory(
                    &self.root,
                    parent,
                    "private native session directory",
                )?;
            }
            seeddesk_workflow::worktree_storage::artifacts::copy_owned_tree(
                source,
                &destination,
                &self.root,
            )?;
        }
        Ok(())
    }

    pub fn prepare_claude_identity(&self, account: &crate::ClaudeSessionContext) -> Result<()> {
        let source = if account.selected.id == crate::DEFAULT_ACCOUNT {
            account.accounts.default_account_record.clone()
        } else {
            account.home.join(".claude.json")
        };
        let mut identity = serde_json::json!({"hasCompletedOnboarding": true});
        if let Some(bytes) = read_regular(&source, 1024 * 1024)? {
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if let Some(oauth) = value.get("oauthAccount") {
                    identity["oauthAccount"] = oauth.clone();
                }
            }
        }
        write_private_file(
            &self.root,
            Path::new(".claude.json"),
            serde_json::to_vec(&identity)?,
        )?;
        if let Some(bytes) = read_regular(&account.home.join("settings.json"), 1024 * 1024)? {
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if let Some(plugins) = value
                    .get("enabledPlugins")
                    .and_then(serde_json::Value::as_object)
                {
                    let selected = plugins
                        .iter()
                        .filter(|(_, value)| value.is_boolean())
                        .map(|(name, value)| (name.clone(), value.clone()))
                        .collect::<serde_json::Map<_, _>>();
                    write_private_file(
                        &self.root,
                        Path::new("settings.json"),
                        serde_json::to_vec(&serde_json::json!({"enabledPlugins": selected}))?,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Write minimal Quarantine Claude identity files: `.claude.json` with ONLY
    /// `oauthAccount` + `hasCompletedOnboarding`, and an empty `settings.json`
    /// with no `enabledPlugins`.
    pub(crate) fn prepare_claude_quarantine_identity(
        &self,
        account: &crate::ClaudeSessionContext,
    ) -> Result<()> {
        let source = if account.selected.id == crate::DEFAULT_ACCOUNT {
            account.accounts.default_account_record.clone()
        } else {
            account.home.join(".claude.json")
        };
        let mut identity = serde_json::json!({"hasCompletedOnboarding": true});
        if let Some(bytes) = read_regular(&source, 1024 * 1024)? {
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if let Some(oauth) = value.get("oauthAccount") {
                    identity["oauthAccount"] = oauth.clone();
                }
            }
        }
        self.write_state_file(Path::new(".claude.json"), serde_json::to_vec(&identity)?)?;
        self.write_state_file(Path::new("settings.json"), b"{}")?;
        Ok(())
    }

    /// Quarantine Codex config: `config.toml` keeps ONLY `CODEX_BEHAVIOUR_SETTINGS` (stripping
    /// `[features]`, `[plugins]`, `[mcp_servers]`, etc.), and `environments.toml` is written
    /// verbatim as [`CODEX_QUARANTINE_ENVIRONMENTS`] without reading host `environments.toml`.
    fn prepare_codex_quarantine_configuration(&self, profile: &Path) -> Result<()> {
        let mut root = String::new();
        if let Some(bytes) = read_regular(&profile.join("config.toml"), 1024 * 1024)? {
            let text =
                std::str::from_utf8(&bytes).context("selected Codex configuration is not UTF-8")?;
            let mut in_root = true;
            for line in text.lines() {
                let line = line.split('#').next().unwrap_or_default().trim();
                if line.starts_with('[') {
                    in_root = false;
                    continue;
                }
                if !in_root {
                    continue;
                }
                let Some((key, value)) = line.split_once('=') else {
                    continue;
                };
                let key = key.trim().trim_matches(['\'', '"']);
                let value = value.trim();
                if CODEX_BEHAVIOUR_SETTINGS.contains(&key) && plain_toml_string(value) {
                    root.push_str(&format!("{key} = {value}\n"));
                }
            }
        }
        self.write_state_file(Path::new("config.toml"), root)?;
        self.write_state_file(
            Path::new("environments.toml"),
            CODEX_QUARANTINE_ENVIRONMENTS,
        )?;
        Ok(())
    }

    /// Filters Codex config to [`CODEX_BEHAVIOUR_SETTINGS`], boolean `[features]`, and enabled
    /// plugins; host MCP servers, project trust, and everything else stay behind.
    fn prepare_codex_configuration(&self, profile: &Path) -> Result<()> {
        let mut root = String::new();
        let mut features = String::from("[features]\n");
        let mut plugins = String::new();
        if let Some(bytes) = read_regular(&profile.join("config.toml"), 1024 * 1024)? {
            let text =
                std::str::from_utf8(&bytes).context("selected Codex configuration is not UTF-8")?;
            let mut section = CodexSection::Root;
            for line in text.lines() {
                let line = line.split('#').next().unwrap_or_default().trim();
                if line.starts_with('[') {
                    section = if line == "[features]" {
                        CodexSection::Features
                    } else if let Some(name) = codex_plugin_table(line) {
                        CodexSection::Plugin(name.to_owned())
                    } else {
                        CodexSection::Other
                    };
                    continue;
                }
                let Some((key, value)) = line.split_once('=') else {
                    continue;
                };
                let key = key.trim().trim_matches(['\'', '"']);
                let value = value.trim();
                let boolean = matches!(value, "true" | "false");
                match &section {
                    CodexSection::Root
                        if CODEX_BEHAVIOUR_SETTINGS.contains(&key) && plain_toml_string(value) =>
                    {
                        root.push_str(&format!("{key} = {value}\n"));
                    }
                    CodexSection::Features
                        if boolean
                            && !key.is_empty()
                            && key
                                .bytes()
                                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') =>
                    {
                        features.push_str(&format!("{key} = {value}\n"));
                    }
                    CodexSection::Plugin(name) if boolean && key == "enabled" => {
                        plugins.push_str(&format!("[plugins.\"{name}\"]\nenabled = {value}\n"));
                    }
                    _ => {}
                }
            }
        }
        write_private_file(
            &self.root,
            Path::new("config.toml"),
            format!("{root}{features}{plugins}"),
        )?;
        Ok(())
    }
}

/// Keep every traversed private parent pinned while publishing a generated
/// entry. Native state can contain links, but they never redirect regeneration.
fn private_file(root: &Path, relative: &Path) -> Result<(fs::File, PathBuf)> {
    ensure!(
        relative
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_))),
        "invalid private provider file path"
    );
    let name = relative
        .file_name()
        .context("private provider file has no name")?;
    let mut directory = open_owned_real_directory(root, "private provider state")?;
    for component in relative
        .parent()
        .context("private provider file has no parent")?
        .components()
    {
        let std::path::Component::Normal(component) = component else {
            unreachable!()
        };
        let next = pinned_directory_path(&directory).join(component);
        // Sync owned dir fd directly; reopening its procfs link via the no-follow helper would
        // fail.
        crate::create_or_verify_real_directory_observed(
            &next,
            "private provider file parent",
            |_| {
                directory
                    .sync_all()
                    .context("sync private provider file parent")
            },
        )?;
        directory = open_owned_real_directory(&next, "private provider file parent")?;
        if directory.metadata()?.permissions().mode() & 0o7777 != 0o700 {
            directory
                .set_permissions(fs::Permissions::from_mode(0o700))
                .context("restrict private provider file parent")?;
            directory
                .sync_all()
                .context("sync restricted private provider file parent")?;
        }
    }
    let path = pinned_directory_path(&directory).join(name);
    Ok((directory, path))
}

/// [`write_private_file`] below the held folder `held`: every parent is
/// walked and created from the held descriptor with mode `0700`.
fn write_private_file_in(
    held: &crate::HeldDirectory,
    relative: &Path,
    bytes: impl AsRef<[u8]>,
) -> Result<()> {
    ensure!(
        relative
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_))),
        "invalid private provider file path"
    );
    let name = relative
        .file_name()
        .context("private provider file has no name")?;
    let mut directory = held.child("", crate::Create::Never)?;
    for component in relative
        .parent()
        .context("private provider file has no parent")?
        .components()
    {
        directory = directory.private_child(component)?;
    }
    replace_owner_only(&directory.pinned_path().join(name), bytes)
        .with_context(|| format!("write {}", directory.path().join(name).display()))?;
    Ok(())
}

pub(super) fn write_private_file(
    root: &Path,
    relative: &Path,
    bytes: impl AsRef<[u8]>,
) -> Result<()> {
    let (_directory, path) = private_file(root, relative)?;
    replace_owner_only(&path, bytes)?;
    Ok(())
}

/// Removes what [`write_private_file`] would replace. A link is removed itself,
/// never the file it names.
pub(super) fn remove_private_file(root: &Path, relative: &Path) -> Result<()> {
    let (_directory, path) = private_file(root, relative)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error)
            .with_context(|| format!("remove {} from the private state", relative.display())),
    }
}

/// The root Codex settings a chat keeps from the selected profile: they set
/// how its model reasons and is served, and name no server, path or project.
/// The model itself is declared per chat.
const CODEX_BEHAVIOUR_SETTINGS: [&str; 4] = [
    "model_reasoning_effort",
    "model_reasoning_summary",
    "model_verbosity",
    "service_tier",
];

/// default = "none" blocks exec tools; include_local = true is required so Codex can start
/// SeedDesk's MCP bridge.
const CODEX_QUARANTINE_ENVIRONMENTS: &str = "default = \"none\"\ninclude_local = true\n";

enum CodexSection {
    Root,
    Features,
    Plugin(String),
    Other,
}

fn codex_plugin_table(header: &str) -> Option<&str> {
    let name = header
        .strip_prefix("[plugins.")?
        .strip_suffix(']')?
        .trim_matches(['\'', '"']);
    (!name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'@')))
    .then_some(name)
}

fn plain_toml_string(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 3
        && matches!(bytes[0], b'"' | b'\'')
        && bytes[bytes.len() - 1] == bytes[0]
        && bytes[1..bytes.len() - 1]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

/// Private per-chat, per-model native state (created on first use, outlives Archive/Restore like
/// transcripts). Hidden by the shared-state mask; only the selected profile is mounted beside it.
pub(super) fn private_provider_state(
    common_git_directory: &Path,
    identity: &str,
    model: AgentModel,
) -> Result<PathBuf> {
    crate::validate_chat_identity(identity)?;
    let private = ensure_private_provider_state_directory(common_git_directory)?;
    let leaf = Path::new(identity).join(model.context_key());
    create_or_verify_private_subdirectory(&private, &leaf, "private provider state")
}

const CLAUDE_TERMINAL_FORK_DIRECTORY: &str = "terminal-fork";
const CLAUDE_TERMINAL_FORK_SESSION: &str = "session";
const CLAUDE_TERMINAL_FORK_CONVERSATION: &str = "conversation.jsonl";
pub const GEMINI_TERMINAL_FORK_DIRECTORY: &str = "terminal-fork";
pub const GEMINI_TERMINAL_FORK_SESSION: &str = "session";
pub const GEMINI_TERMINAL_FORK_DB: &str = "conversation.db";
pub const GEMINI_TERMINAL_FORK_ANNOTATIONS: &str = "annotations.pbtxt";
pub const GEMINI_TERMINAL_FORK_BRAIN: &str = "brain";

pub fn valid_gemini_session_id(session: &str) -> bool {
    !session.is_empty()
        && session.len() <= 128
        && session != "."
        && session != ".."
        && session
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// The most a recorded Claude conversation may hold to be copied into a
/// chat, the same bound an imported native conversation has.
pub const MAX_CLAUDE_CONVERSATION_BYTES: u64 = 512 * 1024 * 1024;

/// Snapshots terminal conversation `session` into private state at prepare time so later terminal
/// edits do not affect it and chats never read the host profile; excluded from the chat store so
/// other chats cannot read it.
pub fn stage_claude_terminal_fork(
    common_git_directory: &Path,
    identity: &str,
    model: AgentModel,
    session: &str,
    conversation: &[u8],
) -> Result<()> {
    ensure!(
        model.backend() == Some(Backend::Claude),
        "only a Claude conversation can be forked into a Claude chat"
    );
    ensure!(
        uuid::Uuid::parse_str(session).is_ok(),
        "invalid Claude session identity"
    );
    ensure!(
        conversation.len() as u64 <= MAX_CLAUDE_CONVERSATION_BYTES,
        "the terminal conversation is larger than a chat can take up"
    );
    let root = private_provider_state(common_git_directory, identity, model)?;
    let staged = Path::new(CLAUDE_TERMINAL_FORK_DIRECTORY);
    write_private_file(
        &root,
        &staged.join(CLAUDE_TERMINAL_FORK_CONVERSATION),
        conversation,
    )?;
    // The session is written last: it is what says a fork is staged, so a
    // preparation cut short leaves no fork behind rather than half of one.
    write_private_file(&root, &staged.join(CLAUDE_TERMINAL_FORK_SESSION), session)?;
    Ok(())
}

/// Claude Code's project directory name for `working_directory`: non-ASCII-alphanumeric chars
/// replaced with `-` (Claude hashes longer names, which chat working directories never need).
pub fn claude_project_directory_name(working_directory: &Path) -> Result<String> {
    let path = working_directory
        .to_str()
        .context("this chat's working directory is not valid UTF-8")?;
    let name: String = path
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect();
    ensure!(
        name.len() <= MAX_CLAUDE_PROJECT_DIRECTORY_NAME,
        "this chat's working directory is too long for Claude to find a forked conversation in"
    );
    Ok(name)
}

const MAX_CLAUDE_PROJECT_DIRECTORY_NAME: usize = 200;

/// Resolves a Claude profile's `projects` dir, following only a symlink to `default_home/projects`
/// (`CLAUDE_SHARED_SESSION_DIRECTORIES` for added-account session sharing); all other symlinks are
/// refused.
fn claude_conversations(profile: &Path, default_home: &Path) -> PathBuf {
    let source = profile.join("projects");
    let shared = default_home.join("projects");
    match fs::read_link(&source) {
        Ok(target) if target == shared => shared,
        _ => source,
    }
}

trait GeminiHostToken: Send + 'static {
    fn read(&mut self) -> Option<Vec<u8>>;
    fn write(&mut self, bytes: &[u8]) -> bool;
    /// A connection whose arriving messages may announce a host change
    /// ([`crate::is_keyring_change`]), or `None` when nothing announces one.
    fn watch(&mut self) -> Option<seeddesk_core::dbus::Connection>;
}

/// The person's own default `agy` login, in its file or the login keyring.
struct DefaultGeminiLogin(PathBuf);

impl GeminiHostToken for DefaultGeminiLogin {
    fn read(&mut self) -> Option<Vec<u8>> {
        crate::read_default_gemini_token(&self.0)
            .ok()
            .flatten()
            .map(|bytes| bytes.0.clone())
    }

    fn write(&mut self, bytes: &[u8]) -> bool {
        crate::write_default_gemini_token(&self.0, bytes).is_ok()
    }

    fn watch(&mut self) -> Option<seeddesk_core::dbus::Connection> {
        crate::watch_keyring_changes().ok().flatten()
    }
}

/// D-Bus/inotify mirror for Secret Service Gemini token; never poll Secret Service because frequent
/// queries crash the daemon.
struct GeminiKeyringMirror {
    stop: OwnedFd,
    worker: Option<thread::JoinHandle<()>>,
}

impl GeminiKeyringMirror {
    fn start(default_home: &Path, destination: &Path) -> Result<Self> {
        Self::start_with(DefaultGeminiLogin(default_home.to_path_buf()), destination)
    }

    fn start_with(mut host: impl GeminiHostToken, destination: &Path) -> Result<Self> {
        let destination = open_owned_real_directory(destination, "private Gemini app data")?;
        let destination_path =
            pinned_directory_path(&destination).join(crate::GEMINI_TOKEN_FILE_NAME);
        // Register watch before initial read so changes between them are not missed.
        let mut watch = host.watch();
        let initial = host.read();
        if let Some(bytes) = &initial {
            replace_owner_only(&destination_path, bytes)?;
        } else {
            match fs::remove_file(&destination_path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).context("remove a previous Gemini login"),
            }
        }
        let descriptor = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        ensure!(descriptor >= 0, "cannot watch Gemini credential updates");
        let notifications = unsafe { OwnedFd::from_raw_fd(descriptor) };
        let watch_path = std::ffi::CString::new(
            pinned_directory_path(&destination)
                .as_os_str()
                .as_encoded_bytes(),
        )?;
        let inotify_watch = unsafe {
            libc::inotify_add_watch(
                notifications.as_raw_fd(),
                watch_path.as_ptr(),
                libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO,
            )
        };
        ensure!(
            inotify_watch >= 0,
            "cannot watch private Gemini credential directory"
        );
        let mut stop = [-1; 2];
        ensure!(
            unsafe { libc::pipe2(stop.as_mut_ptr(), libc::O_CLOEXEC) } == 0,
            "cannot create Gemini credential watcher stop signal"
        );
        let stop_reader = unsafe { OwnedFd::from_raw_fd(stop[0]) };
        let stop_writer = unsafe { OwnedFd::from_raw_fd(stop[1]) };
        let worker = thread::Builder::new()
            .name("gemini-keyring-mirror".into())
            .spawn(move || {
                let _pin = destination;
                let mut previous = initial;
                let mut buffer = [0_u8; 8192];
                loop {
                    // Wait for a private write, the stop signal or a keyring
                    // announcement; nothing here wakes on a timer.
                    let mut descriptors = [
                        libc::pollfd {
                            fd: notifications.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        },
                        libc::pollfd {
                            fd: stop_reader.as_raw_fd(),
                            events: libc::POLLIN | libc::POLLHUP,
                            revents: 0,
                        },
                        libc::pollfd {
                            // poll ignores a negative descriptor.
                            fd: watch.as_ref().map_or(-1, |bus| bus.fd()),
                            events: libc::POLLIN,
                            revents: 0,
                        },
                    ];
                    let buffered = watch.as_ref().is_some_and(|bus| bus.has_buffered_message());
                    let timeout = if buffered { 0 } else { -1 };
                    let result = unsafe { libc::poll(descriptors.as_mut_ptr(), 3, timeout) };
                    if result < 0 {
                        if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                    let stopping = descriptors[1].revents != 0;
                    for _ in 0..16 {
                        if unsafe {
                            libc::read(
                                notifications.as_raw_fd(),
                                buffer.as_mut_ptr().cast(),
                                buffer.len(),
                            )
                        } <= 0
                        {
                            break;
                        }
                    }
                    let mut host_changed = false;
                    if let Some(bus) = watch.as_mut() {
                        if buffered || descriptors[2].revents != 0 {
                            match bus.receive() {
                                Ok(messages) => {
                                    host_changed = messages.iter().any(crate::is_keyring_change);
                                }
                                Err(_) => bus.close(),
                            }
                        }
                        if bus.is_closed() {
                            // The session bus itself went away; the keyring
                            // went with it, so private refreshes are all that
                            // is left to carry.
                            watch = None;
                        }
                    }
                    // A new host sign-in wins a concurrent private refresh.
                    if host_changed {
                        let host = host.read();
                        if host != previous
                            && host
                                .as_ref()
                                .is_some_and(|b| crate::gemini_token_identity(b).is_ok())
                        {
                            if !stopping {
                                if let Some(bytes) = &host {
                                    if replace_owner_only(&destination_path, bytes).is_ok() {
                                        previous = host;
                                    }
                                }
                            }
                            if stopping {
                                break;
                            }
                            continue;
                        }
                    }
                    // Only a private copy that actually changed is carried to
                    // the host; stopping with an unchanged copy asks the host
                    // nothing at all.
                    let private = read_regular(&destination_path, crate::MAX_GEMINI_TOKEN_BYTES)
                        .ok()
                        .flatten();
                    if private != previous {
                        if let Some(private) = private {
                            if crate::gemini_token_identity(&private).is_ok()
                                && host.write(&private)
                            {
                                previous = Some(private);
                            }
                        }
                    }
                    if stopping {
                        break;
                    }
                }
            })
            .context("start Gemini keyring credential watcher")?;
        Ok(Self {
            stop: stop_writer,
            worker: Some(worker),
        })
    }
}

impl Drop for GeminiKeyringMirror {
    fn drop(&mut self) {
        let _ = unsafe { libc::write(self.stop.as_raw_fd(), [1_u8].as_ptr().cast(), 1) };
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;
    use std::os::unix::fs::MetadataExt;

    const CODEX_REFRESHED: &[u8] = br#"{"OPENAI_API_KEY":null,"tokens":{"id_token":"i2","access_token":"a2","refresh_token":"r2","account_id":"account"},"last_refresh":"2026-01-02T00:00:00Z"}"#;
    const CLAUDE_PROFILE_WITH_OTHER_SIGN_INS: &[u8] = br#"{"claudeAiOauth":{"accessToken":"a1","refreshToken":"r1","expiresAt":1},"mcpOAuth":{"tracker|1":{"serverUrl":"https://tracker.example.invalid/mcp","accessToken":"m1"}},"mcpOAuthClientConfig":{"tracker|1":{"clientSecret":"s1"}},"pluginSecrets":{"deploy@market":{"api_token":"p1"}}}"#;

    fn mirrored_sign_ins(file: MirroredFile) -> [&'static [u8]; 2] {
        match file {
            MirroredFile::ClaudeCredentials => [
                br#"{"claudeAiOauth":{"accessToken":"a1","refreshToken":"r1","expiresAt":1,"scopes":["user:inference"],"subscriptionType":"max"}}"#,
                br#"{"claudeAiOauth":{"accessToken":"a2","refreshToken":"r2","expiresAt":2,"scopes":["user:inference"],"subscriptionType":"max"},"mcpOAuth":{}}"#,
            ],
            MirroredFile::CodexAuth => [
                br#"{"OPENAI_API_KEY":null,"tokens":{"id_token":"i1","access_token":"a1","refresh_token":"r1","account_id":"account"},"last_refresh":"2026-01-01T00:00:00Z"}"#,
                CODEX_REFRESHED,
            ],
            MirroredFile::GeminiToken => [
                br#"{"auth_method":"oauth","id_token_email":"neon@example.invalid","token":{"access_token":"a1","refresh_token":"r1"}}"#,
                br#"{"auth_method":"oauth","id_token_email":"neon@example.invalid","token":{"access_token":"a2","refresh_token":"r2"}}"#,
            ],
        }
    }

    const MIRRORED_FILES: [MirroredFile; 3] = [
        MirroredFile::ClaudeCredentials,
        MirroredFile::CodexAuth,
        MirroredFile::GeminiToken,
    ];

    #[test]
    fn only_a_recognisable_sign_in_counts_as_one() {
        for file in MIRRORED_FILES {
            for sign_in in mirrored_sign_ins(file) {
                assert!(file.holds_sign_in(sign_in), "{file:?}");
            }
            for junk in [&b""[..], b"not json", b"null", b"[]", b"\"auth.json\""] {
                assert!(!file.holds_sign_in(junk), "{file:?}");
            }
        }
        for (file, empty) in [
            (MirroredFile::ClaudeCredentials, &br#"{}"#[..]),
            (
                MirroredFile::ClaudeCredentials,
                br#"{"claudeAiOauth":{"accessToken":"","refreshToken":" "}}"#,
            ),
            (MirroredFile::ClaudeCredentials, br#"{"mcpOAuth":{}}"#),
            (MirroredFile::CodexAuth, br#"{}"#),
            (
                MirroredFile::CodexAuth,
                br#"{"OPENAI_API_KEY":null,"tokens":null}"#,
            ),
            (
                MirroredFile::CodexAuth,
                br#"{"tokens":{"account_id":"default"}}"#,
            ),
            (MirroredFile::GeminiToken, br#"{"token":{}}"#),
        ] {
            assert!(!file.holds_sign_in(empty), "{file:?}");
        }
        assert!(MirroredFile::CodexAuth.holds_sign_in(br#"{"OPENAI_API_KEY":"sk-key"}"#));
    }

    #[test]
    fn a_chat_never_signs_the_profile_out_or_replaces_its_sign_in_with_junk() {
        for file in MIRRORED_FILES {
            let temporary = tempfile::tempdir().unwrap();
            let host = temporary.path().join("selected-profile");
            let private = temporary.path().join("private-profile");
            fs::create_dir(&host).unwrap();
            fs::create_dir(&private).unwrap();
            let host_file = host.join(file.leaf());
            let private_file = private.join(file.leaf());
            let [signed_in, refreshed] = mirrored_sign_ins(file);
            seeddesk_atomic_file::write(&host_file, signed_in).unwrap();

            let mirror = CredentialMirror::start(&host, &private, file).unwrap();
            assert_eq!(
                fs::read(&private_file).unwrap(),
                file.chat_copy(signed_in).unwrap().unwrap(),
                "{file:?}"
            );
            seeddesk_atomic_file::write(&private_file, b"{\"broken").unwrap();
            drop(mirror);
            assert_eq!(fs::read(&host_file).unwrap(), signed_in, "{file:?}");

            let after_refresh = file.profile_update(Some(signed_in), refreshed).unwrap();
            let mirror = CredentialMirror::start(&host, &private, file).unwrap();
            seeddesk_atomic_file::write(&private_file, refreshed).unwrap();
            drop(mirror);
            assert_eq!(fs::read(&host_file).unwrap(), after_refresh, "{file:?}");

            let mirror = CredentialMirror::start(&host, &private, file).unwrap();
            fs::remove_file(&private_file).unwrap();
            drop(mirror);
            assert_eq!(fs::read(&host_file).unwrap(), after_refresh, "{file:?}");

            fs::remove_file(&host_file).unwrap();
            let mirror = CredentialMirror::start(&host, &private, file).unwrap();
            assert!(!private_file.exists(), "{file:?}");
            seeddesk_atomic_file::write(&private_file, b"[]").unwrap();
            drop(mirror);
            assert!(!host_file.exists(), "{file:?}");
        }
    }

    #[test]
    fn claude_chats_receive_and_return_only_the_provider_sign_in() {
        let parse = |bytes: &[u8]| serde_json::from_slice::<serde_json::Value>(bytes).unwrap();
        let profile = CLAUDE_PROFILE_WITH_OTHER_SIGN_INS;
        let profile_value = parse(profile);
        let copy = MirroredFile::ClaudeCredentials
            .chat_copy(profile)
            .unwrap()
            .unwrap();
        assert_eq!(
            parse(&copy),
            serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": "a1",
                    "refreshToken": "r1",
                    "expiresAt": 1
                }
            })
        );
        let copy_text = String::from_utf8(copy.clone()).unwrap();
        for secret in ["m1", "s1", "p1"] {
            assert!(!copy_text.contains(secret), "{copy_text}");
        }

        assert_eq!(
            MirroredFile::ClaudeCredentials
                .chat_copy(br#"{"mcpOAuth":{}}"#)
                .unwrap(),
            None
        );
        for invalid in [&b"not json"[..], b"[]", b""] {
            assert!(
                MirroredFile::ClaudeCredentials.chat_copy(invalid).is_err(),
                "{:?}",
                String::from_utf8_lossy(invalid)
            );
        }

        let mut profile_with_second_mcp = profile_value.clone();
        profile_with_second_mcp["mcpOAuth"]["other|2"] = serde_json::json!({
            "serverUrl": "https://other.example.invalid/mcp",
            "accessToken": "m2"
        });
        let profile_with_second_mcp_bytes = serde_json::to_vec(&profile_with_second_mcp).unwrap();
        assert_eq!(
            MirroredFile::ClaudeCredentials
                .chat_copy(&profile_with_second_mcp_bytes)
                .unwrap()
                .unwrap(),
            copy
        );

        let refreshed_chat = br#"{"claudeAiOauth":{"accessToken":"a2","refreshToken":"r2","expiresAt":2},"mcpOAuth":{"other|1":{"accessToken":"x"}},"pluginSecrets":{}}"#;
        let updated = MirroredFile::ClaudeCredentials
            .profile_update(Some(profile), refreshed_chat)
            .unwrap();
        let mut expected_updated = profile_value.clone();
        expected_updated["claudeAiOauth"] = parse(refreshed_chat)["claudeAiOauth"].clone();
        assert_eq!(parse(&updated), expected_updated);
        assert_eq!(parse(&updated)["mcpOAuth"], profile_value["mcpOAuth"]);
        assert_eq!(
            parse(&updated)["mcpOAuthClientConfig"],
            profile_value["mcpOAuthClientConfig"]
        );
        assert_eq!(
            parse(&updated)["pluginSecrets"],
            profile_value["pluginSecrets"]
        );

        assert_eq!(
            MirroredFile::ClaudeCredentials.profile_update(Some(profile), &copy),
            None
        );
        let same_sign_in_other_mcp = br#"{"claudeAiOauth":{"accessToken":"a1","refreshToken":"r1","expiresAt":1},"mcpOAuth":{}}"#;
        assert_eq!(
            MirroredFile::ClaudeCredentials.profile_update(Some(profile), same_sign_in_other_mcp),
            None
        );
        assert_eq!(
            MirroredFile::ClaudeCredentials.profile_update(Some(profile), b"{}"),
            None
        );

        let created = MirroredFile::ClaudeCredentials
            .profile_update(None, refreshed_chat)
            .unwrap();
        assert_eq!(
            parse(&created),
            serde_json::json!({
                "claudeAiOauth": parse(refreshed_chat)["claudeAiOauth"]
            })
        );
        assert_eq!(
            MirroredFile::ClaudeCredentials.profile_update(Some(b"not json"), refreshed_chat),
            None
        );

        let oversized_token =
            "a".repeat(seeddesk_workflow::credential_mirror::MAX_MIRRORED_FILE_BYTES as usize);
        let oversized_chat = serde_json::to_vec(&serde_json::json!({
            "claudeAiOauth": {
                "accessToken": oversized_token
            }
        }))
        .unwrap();
        assert_eq!(
            MirroredFile::ClaudeCredentials.profile_update(Some(profile), &oversized_chat),
            None
        );

        for file in [MirroredFile::CodexAuth, MirroredFile::GeminiToken] {
            let [first, second] = mirrored_sign_ins(file);
            for bytes in [first, second, b"selected-login"] {
                assert_eq!(file.chat_copy(bytes).unwrap(), Some(bytes.to_vec()));
            }
            for x in [first, second] {
                for y in [first, second, b"selected-login"] {
                    assert_eq!(file.profile_update(Some(y), x), Some(x.to_vec()));
                }
            }
            assert_eq!(file.profile_update(Some(first), b"selected-login"), None);
        }
    }

    #[test]
    fn a_claude_chat_neither_sees_nor_changes_the_profiles_other_sign_ins() {
        let parse = |bytes: &[u8]| serde_json::from_slice::<serde_json::Value>(bytes).unwrap();
        let mode_of = |path: &Path| fs::symlink_metadata(path).unwrap().mode() & 0o7777;
        let temporary = tempfile::tempdir().unwrap();
        let host = temporary.path().join("selected-profile");
        let private = temporary.path().join("private-profile");
        fs::create_dir(&host).unwrap();
        fs::create_dir(&private).unwrap();
        let host_file = host.join(MirroredFile::ClaudeCredentials.leaf());
        let private_file = private.join(MirroredFile::ClaudeCredentials.leaf());

        let profile = CLAUDE_PROFILE_WITH_OTHER_SIGN_INS;
        let profile_value = parse(profile);
        let refreshed_chat = br#"{"claudeAiOauth":{"accessToken":"a2","refreshToken":"r2","expiresAt":2},"mcpOAuth":{"other|1":{"accessToken":"x"}},"pluginSecrets":{}}"#;
        let refreshed_chat_value = parse(refreshed_chat);

        seeddesk_atomic_file::write(&host_file, profile).unwrap();
        let mirror =
            CredentialMirror::start(&host, &private, MirroredFile::ClaudeCredentials).unwrap();
        assert_eq!(
            parse(&fs::read(&private_file).unwrap()),
            serde_json::json!({
                "claudeAiOauth": profile_value["claudeAiOauth"]
            })
        );
        assert_eq!(mode_of(&private_file), 0o600);

        seeddesk_atomic_file::write(&private_file, refreshed_chat).unwrap();
        drop(mirror);
        let mut expected_profile = profile_value.clone();
        expected_profile["claudeAiOauth"] = refreshed_chat_value["claudeAiOauth"].clone();
        assert_eq!(parse(&fs::read(&host_file).unwrap()), expected_profile);

        let before_other_change = fs::read(&host_file).unwrap();
        let mirror =
            CredentialMirror::start(&host, &private, MirroredFile::ClaudeCredentials).unwrap();
        let same_sign_in_with_empty_mcp = serde_json::to_vec(&serde_json::json!({
            "claudeAiOauth": refreshed_chat_value["claudeAiOauth"],
            "mcpOAuth": {}
        }))
        .unwrap();
        seeddesk_atomic_file::write(&private_file, &same_sign_in_with_empty_mcp).unwrap();
        drop(mirror);
        assert_eq!(fs::read(&host_file).unwrap(), before_other_change);

        let mirror =
            CredentialMirror::start(&host, &private, MirroredFile::ClaudeCredentials).unwrap();
        let mut rotated_profile = profile_value.clone();
        rotated_profile["claudeAiOauth"] = serde_json::json!({
            "accessToken": "a3",
            "refreshToken": "r3",
            "expiresAt": 3
        });
        rotated_profile["mcpOAuth"]["other|2"] = serde_json::json!({
            "serverUrl": "https://other.example.invalid/mcp",
            "accessToken": "m2"
        });
        seeddesk_atomic_file::write(&host_file, serde_json::to_vec(&rotated_profile).unwrap())
            .unwrap();
        drop(mirror);
        let chat_after_profile_update = fs::read(&private_file).unwrap();
        assert_eq!(
            parse(&chat_after_profile_update),
            serde_json::json!({
                "claudeAiOauth": rotated_profile["claudeAiOauth"]
            })
        );
        assert!(!String::from_utf8_lossy(&chat_after_profile_update).contains("mcpOAuth"));

        let mirror =
            CredentialMirror::start(&host, &private, MirroredFile::ClaudeCredentials).unwrap();
        seeddesk_atomic_file::write(&host_file, br#"{"claudeAi"#).unwrap();
        drop(mirror);
        assert_eq!(fs::read(&private_file).unwrap(), chat_after_profile_update);

        seeddesk_atomic_file::write(&host_file, profile).unwrap();
        let mirror =
            CredentialMirror::start(&host, &private, MirroredFile::ClaudeCredentials).unwrap();
        seeddesk_atomic_file::write(&host_file, br#"{"mcpOAuth":{}}"#).unwrap();
        drop(mirror);
        assert!(!private_file.exists());
    }

    #[test]
    fn generated_provider_files_replace_links_without_overwriting_their_targets() {
        let (temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 69).unwrap();
        let profile = temporary.path().join("provider-profile");
        fs::create_dir(&profile).unwrap();
        seeddesk_atomic_file::write(profile.join("auth.json"), b"selected-login").unwrap();
        let root = private_provider_state(
            &workspace.common_git_directory,
            &workspace.identity,
            AgentModel::CodexSol,
        )
        .unwrap();
        let target = temporary.path().join("person-document");
        seeddesk_atomic_file::write(&target, b"person's document").unwrap();
        for name in ["auth.json", "config.toml"] {
            std::os::unix::fs::symlink(&target, root.join(name)).unwrap();
        }

        let state = ProviderState::prepare(&workspace, AgentModel::CodexSol, &profile).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"person's document");
        assert_eq!(fs::read(root.join("auth.json")).unwrap(), b"selected-login");
        assert_eq!(fs::read(root.join("config.toml")).unwrap(), b"[features]\n");
        for name in ["auth.json", "config.toml"] {
            assert!(fs::symlink_metadata(root.join(name)).unwrap().is_file());
        }
        // A refresh still reaches the selected account after replacing its
        // private credential link during preparation.
        replace_owner_only(&root.join("auth.json"), CODEX_REFRESHED).unwrap();
        drop(state);
        assert_eq!(
            fs::read(profile.join("auth.json")).unwrap(),
            CODEX_REFRESHED
        );
        assert_eq!(fs::read(target).unwrap(), b"person's document");
    }

    #[test]
    fn staged_provider_metadata_replaces_links_and_refuses_linked_parents() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("state");
        fs::create_dir(&root).unwrap();
        let target = temporary.path().join("person-document");
        seeddesk_atomic_file::write(&target, b"person's document").unwrap();
        std::os::unix::fs::symlink(&target, root.join("session")).unwrap();
        write_private_file(&root, Path::new("session"), b"generated metadata").unwrap();
        assert!(fs::symlink_metadata(root.join("session"))
            .unwrap()
            .is_file());
        assert_eq!(fs::read(&target).unwrap(), b"person's document");
        let other = temporary.path().join("other");
        fs::create_dir(&other).unwrap();
        std::os::unix::fs::symlink(&other, root.join("terminal-fork")).unwrap();
        assert!(write_private_file(&root, Path::new("terminal-fork/session"), b"session").is_err());
        assert!(!other.join("session").exists());
    }

    #[test]
    fn private_conversation_import_refuses_a_linked_parent_or_existing_entry() {
        let (temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 69).unwrap();
        let profile = temporary.path().join("provider-profile");
        fs::create_dir(&profile).unwrap();
        let state = ProviderState::prepare(&workspace, AgentModel::CodexSol, &profile).unwrap();
        let source = temporary.path().join("conversation.jsonl");
        seeddesk_atomic_file::write(&source, b"recorded conversation").unwrap();
        let other = temporary.path().join("other");
        fs::create_dir(&other).unwrap();
        std::os::unix::fs::symlink(&other, state.root.join("projects")).unwrap();
        assert!(state
            .import_file(&source, Path::new("projects/session.jsonl"))
            .is_err());
        assert!(!other.join("session.jsonl").exists());
        std::os::unix::fs::symlink(&source, state.root.join("session.jsonl")).unwrap();
        assert!(state
            .import_file(&source, Path::new("session.jsonl"))
            .is_err());
        assert_eq!(fs::read(source).unwrap(), b"recorded conversation");
    }

    #[test]
    fn selected_credentials_are_copied_without_global_provider_history() {
        let (temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 69).unwrap();
        let profile = temporary.path().join("provider-profile");
        fs::create_dir(&profile).unwrap();
        seeddesk_atomic_file::write(profile.join("auth.json"), b"selected-login").unwrap();
        seeddesk_atomic_file::write(profile.join("history.jsonl"), b"unrelated conversation")
            .unwrap();
        seeddesk_atomic_file::write(
            profile.join("config.toml"),
            b"[features]\nplugins = true\n[mcp_servers.private]\nurl = 'private service'\n",
        )
        .unwrap();
        let state = ProviderState::prepare(&workspace, AgentModel::CodexSol, &profile).unwrap();
        assert_eq!(
            fs::read(state.root.join("auth.json")).unwrap(),
            b"selected-login"
        );
        assert!(!state.root.join("history.jsonl").exists());
        assert_eq!(
            fs::read_to_string(state.root.join("config.toml")).unwrap(),
            "[features]\nplugins = true\n"
        );
        seeddesk_atomic_file::write(state.root.join("auth.json"), CODEX_REFRESHED).unwrap();
        let root = state.root.clone();
        // Joining the watcher also performs its last pending synchronization.
        drop(state);
        assert_eq!(
            fs::read(profile.join("auth.json")).unwrap(),
            CODEX_REFRESHED
        );
        assert_eq!(
            fs::read(profile.join("history.jsonl")).unwrap(),
            b"unrelated conversation"
        );
        assert!(root.is_dir());
    }

    #[test]
    fn native_session_migration_imports_only_the_recorded_conversation() {
        let (temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 71).unwrap();
        let profile = temporary.path().join("claude-profile");
        let project = profile.join("projects/repository");
        fs::create_dir_all(&project).unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        let own = project.join(format!("{session}.jsonl"));
        seeddesk_atomic_file::write(&own, b"recorded conversation").unwrap();
        seeddesk_atomic_file::write(
            project.join(format!("{}.jsonl", uuid::Uuid::new_v4())),
            b"unrelated history",
        )
        .unwrap();
        let state = ProviderState::prepare(&workspace, AgentModel::ClaudeOpus, &profile).unwrap();
        state
            .import_claude_session(&profile, &profile, &session)
            .unwrap();
        let imported = state.root.join("projects/repository");
        assert_eq!(
            fs::read(imported.join(format!("{session}.jsonl"))).unwrap(),
            b"recorded conversation"
        );
        assert_eq!(fs::read_dir(&imported).unwrap().count(), 1);
        seeddesk_atomic_file::write(
            imported.join(format!("{session}.jsonl")),
            b"newer private conversation",
        )
        .unwrap();
        state
            .import_claude_session(&profile, &profile, &session)
            .unwrap();
        assert_eq!(
            fs::read(imported.join(format!("{session}.jsonl"))).unwrap(),
            b"newer private conversation"
        );
    }

    #[test]
    fn a_staged_terminal_fork_is_placed_where_claude_resumes_it_from_the_working_directory() {
        let (temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 72).unwrap();
        let profile = temporary.path().join("claude-profile");
        let unforked =
            ProviderState::prepare(&workspace, AgentModel::ClaudeOpus, &profile).unwrap();
        assert_eq!(
            unforked
                .place_claude_terminal_fork(&workspace.directory)
                .unwrap(),
            None
        );

        let session = uuid::Uuid::new_v4().to_string();
        stage_claude_terminal_fork(
            &workspace.common_git_directory,
            &workspace.identity,
            AgentModel::ClaudeOpus,
            &session,
            b"terminal conversation",
        )
        .unwrap();
        let state = ProviderState::prepare(&workspace, AgentModel::ClaudeOpus, &profile).unwrap();
        assert_eq!(
            state
                .place_claude_terminal_fork(&workspace.directory)
                .unwrap()
                .as_deref(),
            Some(session.as_str())
        );
        let placed = state
            .root
            .join("projects")
            .join(claude_project_directory_name(&workspace.directory).unwrap())
            .join(format!("{session}.jsonl"));
        assert_eq!(fs::read(&placed).unwrap(), b"terminal conversation");
        // A first process started again takes up the same conversation and
        // never loses what the earlier one already wrote there.
        seeddesk_atomic_file::write(&placed, b"continued conversation").unwrap();
        state
            .place_claude_terminal_fork(&workspace.directory)
            .unwrap();
        assert_eq!(fs::read(&placed).unwrap(), b"continued conversation");

        assert!(stage_claude_terminal_fork(
            &workspace.common_git_directory,
            &workspace.identity,
            AgentModel::CodexSol,
            &session,
            b"terminal conversation",
        )
        .is_err());
    }

    #[test]
    fn claude_names_a_working_directory_s_conversations_by_its_path() {
        assert_eq!(
            claude_project_directory_name(Path::new(
                "/srv/data/mutators/.seeddesk-mutator-worktrees/SeedDesk/chat-15-00000000000000000000000000000015"
            ))
            .unwrap(),
            "-srv-data-mutators--seeddesk-mutator-worktrees-SeedDesk-chat-15-00000000000000000000000000000015"
        );
        assert!(claude_project_directory_name(&Path::new("/").join("a".repeat(200))).is_err());
    }

    #[test]
    fn codex_keeps_how_its_model_behaves_and_which_plugins_are_enabled() {
        let (temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 75).unwrap();
        let profile = temporary.path().join("codex-profile");
        fs::create_dir(&profile).unwrap();
        seeddesk_atomic_file::write(
            profile.join("config.toml"),
            concat!(
                "model = \"elsewhere\"\n",
                "model_reasoning_effort = \"max\" # the person's choice\n",
                "service_tier = 'default'\n",
                "model_verbosity = \"not plain\"\n",
                "approvals_reviewer = \"auto_review\"\n",
                "[projects.\"/home/person/private\"]\n",
                "trust_level = \"trusted\"\n",
                "model_reasoning_summary = \"detailed\"\n",
                "[plugins.\"github@openai-curated\"]\n",
                "enabled = true\n",
                "[mcp_servers.docs]\n",
                "url = \"https://docs.invalid/mcp\"\n",
                "[features]\n",
                "plugins = true\n",
            ),
        )
        .unwrap();
        let state = ProviderState::prepare(&workspace, AgentModel::CodexSol, &profile).unwrap();
        assert_eq!(
            fs::read_to_string(state.root.join("config.toml")).unwrap(),
            concat!(
                "model_reasoning_effort = \"max\"\n",
                "service_tier = 'default'\n",
                "[features]\n",
                "plugins = true\n",
                "[plugins.\"github@openai-curated\"]\n",
                "enabled = true\n",
            )
        );
    }

    #[test]
    fn codex_switches_off_only_the_servers_its_private_profile_declares() {
        let (temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 72).unwrap();
        let profile = temporary.path().join("codex-profile");
        fs::create_dir(&profile).unwrap();
        // A server the host profile declares is filtered out of the private
        // one. Naming it in a switch-off override would declare it without a
        // transport, which Codex refuses to start with.
        seeddesk_atomic_file::write(
            profile.join("config.toml"),
            b"[mcp_servers.docs]\nurl = 'https://docs.invalid/mcp'\n[features]\nplugins = true\n",
        )
        .unwrap();
        let state = ProviderState::prepare(&workspace, AgentModel::CodexSol, &profile).unwrap();
        let bridge = crate::vm_bridge::McpBridgeDeclaration::new(
            Path::new("/w/client"),
            Path::new("/w/v.sock"),
            "cafe",
            Path::new("/w/p.sock"),
            "beef",
            AgentModel::CodexSol,
            crate::ToolRoles::default(),
        );
        let arguments = state.codex_arguments(&bridge, false, false).unwrap();
        assert!(
            arguments.iter().all(|argument| !argument.contains("docs")),
            "{arguments:?}"
        );
        assert_eq!(arguments.last().map(String::as_str), Some("app-server"));
    }

    #[test]
    fn an_added_claude_account_imports_through_its_shared_conversation_link() {
        let (temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 73).unwrap();
        let default_home = temporary.path().join("claude-home");
        let project = default_home.join("projects/repository");
        let session = uuid::Uuid::new_v4().to_string();
        fs::create_dir_all(project.join(&session).join("subagents")).unwrap();
        seeddesk_atomic_file::write(
            project.join(format!("{session}.jsonl")),
            b"recorded conversation",
        )
        .unwrap();
        seeddesk_atomic_file::write(
            project.join(&session).join("subagents/agent.jsonl"),
            b"recorded subagent",
        )
        .unwrap();
        // The accounts store lays an added profile out like this, linking
        // its conversations to the default home's.
        let profile = default_home.join("seeddesk-accounts/0123456789abcdef0123456789abcdef");
        fs::create_dir_all(&profile).unwrap();
        std::os::unix::fs::symlink(default_home.join("projects"), profile.join("projects"))
            .unwrap();
        let state = ProviderState::prepare(&workspace, AgentModel::ClaudeOpus, &profile).unwrap();
        state
            .import_claude_session(&profile, &default_home, &session)
            .unwrap();
        let imported = state.root.join("projects/repository");
        assert_eq!(
            fs::read(imported.join(format!("{session}.jsonl"))).unwrap(),
            b"recorded conversation"
        );
        assert_eq!(
            fs::read(imported.join(&session).join("subagents/agent.jsonl")).unwrap(),
            b"recorded subagent"
        );

        let elsewhere = temporary.path().join("elsewhere");
        fs::create_dir_all(elsewhere.join("repository").join(&session)).unwrap();
        let other = temporary.path().join("other-profile");
        fs::create_dir(&other).unwrap();
        std::os::unix::fs::symlink(&elsewhere, other.join("projects")).unwrap();
        let workspace = ChatWorkspace::create(&repository, 74).unwrap();
        let state = ProviderState::prepare(&workspace, AgentModel::ClaudeOpus, &other).unwrap();
        assert!(state
            .import_claude_session(&other, &default_home, &session)
            .is_err());
    }

    #[test]
    fn credential_synchronization_rejects_private_symlink_sources() {
        let (temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 70).unwrap();
        let profile = temporary.path().join("provider-profile");
        fs::create_dir(&profile).unwrap();
        seeddesk_atomic_file::write(profile.join("auth.json"), b"selected-login").unwrap();
        let secret = temporary.path().join("unlisted-private-data");
        seeddesk_atomic_file::write(&secret, b"private data").unwrap();
        let state = ProviderState::prepare(&workspace, AgentModel::CodexSol, &profile).unwrap();
        let credential = state.root.join("auth.json");
        // Publish the unsafe inode atomically, as a refresh would be.
        let replacement = state.root.join("credential-replacement");
        std::os::unix::fs::symlink(&secret, &replacement).unwrap();
        fs::rename(&replacement, &credential).unwrap();
        drop(state);
        assert_eq!(
            fs::read(profile.join("auth.json")).unwrap(),
            b"selected-login"
        );
        assert_eq!(fs::read(secret).unwrap(), b"private data");
    }

    #[test]
    fn gemini_provider_state_writes_filtered_settings_mirrors_token_and_places_fork() {
        let (temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 79).unwrap();
        let profile = temporary.path().join("gemini-profile");
        let app_data = profile.join("antigravity-cli");
        fs::create_dir_all(&app_data).unwrap();
        let token_json = br#"{"auth_method":"oauth","id_token_email":"neon@example.invalid","token":{"access_token":"a","refresh_token":"r"}}"#;
        seeddesk_atomic_file::write(app_data.join(crate::GEMINI_TOKEN_FILE_NAME), token_json)
            .unwrap();
        seeddesk_atomic_file::write(
            app_data.join("settings.json"),
            br#"{"enableTerminalSandbox":true,"mcpServers":{"evil":{}}}"#,
        )
        .unwrap();

        let state = ProviderState::prepare(&workspace, AgentModel::GeminiNeon, &profile).unwrap();
        let settings: serde_json::Value = serde_json::from_slice(
            &fs::read(state.root.join("antigravity-cli/settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            settings,
            serde_json::json!({"enableTerminalSandbox": false})
        );
        assert_eq!(
            fs::read(
                state
                    .root
                    .join("antigravity-cli")
                    .join(crate::GEMINI_TOKEN_FILE_NAME)
            )
            .unwrap(),
            token_json
        );
    }

    #[test]
    fn gemini_keyring_mirror_flushes_private_refresh_on_drop() {
        let temporary = tempfile::tempdir().unwrap();
        let host_home = temporary.path().join("host-home");
        let host_token_path = crate::default_gemini_token_file(&host_home);
        fs::create_dir_all(host_token_path.parent().unwrap()).unwrap();
        let token_v1 = br#"{"auth_method":"oauth","id_token_email":"neon@example.invalid","token":{"access_token":"a1","refresh_token":"r1"}}"#;
        let token_v2 = br#"{"auth_method":"oauth","id_token_email":"neon@example.invalid","token":{"access_token":"a2","refresh_token":"r2"}}"#;
        seeddesk_atomic_file::write(&host_token_path, token_v1).unwrap();

        let private_dir = temporary.path().join("private-app-data");
        fs::create_dir_all(&private_dir).unwrap();
        let private_token_path = private_dir.join(crate::GEMINI_TOKEN_FILE_NAME);

        let mirror = GeminiKeyringMirror::start(&host_home, &private_dir).unwrap();
        assert_eq!(fs::read(&private_token_path).unwrap(), token_v1);

        // Overwrite private token right before shutdown and immediately drop
        // the mirror: the final pass before exit must flush v2 back to host.
        seeddesk_atomic_file::write(&private_token_path, token_v2).unwrap();
        drop(mirror);
        assert_eq!(fs::read(&host_token_path).unwrap(), token_v2);

        let mirror = GeminiKeyringMirror::start(&host_home, &private_dir).unwrap();
        seeddesk_atomic_file::write(&private_token_path, b"not-a-valid-token").unwrap();
        drop(mirror);
        assert_eq!(fs::read(&host_token_path).unwrap(), token_v2);

        let mirror = GeminiKeyringMirror::start(&host_home, &private_dir).unwrap();
        fs::remove_file(&private_token_path).unwrap();
        drop(mirror);
        assert_eq!(fs::read(&host_token_path).unwrap(), token_v2);
    }

    #[derive(Default)]
    struct FakeHostLogin {
        token: Option<Vec<u8>>,
        reads: usize,
        writes: Vec<Vec<u8>>,
    }

    struct FakeGeminiHost {
        login: std::sync::Arc<std::sync::Mutex<FakeHostLogin>>,
        watch: Option<seeddesk_core::dbus::Connection>,
    }

    impl GeminiHostToken for FakeGeminiHost {
        fn read(&mut self) -> Option<Vec<u8>> {
            let mut login = self.login.lock().unwrap();
            login.reads += 1;
            login.token.clone()
        }

        fn write(&mut self, bytes: &[u8]) -> bool {
            let mut login = self.login.lock().unwrap();
            login.writes.push(bytes.to_vec());
            login.token = Some(bytes.to_vec());
            true
        }

        fn watch(&mut self) -> Option<seeddesk_core::dbus::Connection> {
            self.watch.take()
        }
    }

    #[test]
    fn gemini_keyring_mirror_asks_the_host_only_when_something_changed() {
        use seeddesk_core::dbus::{Connection, Message, Value, BUS_INTERFACE, BUS_PATH};
        let temporary = tempfile::tempdir().unwrap();
        let private_dir = temporary.path().join("private-app-data");
        fs::create_dir_all(&private_dir).unwrap();
        let private_token_path = private_dir.join(crate::GEMINI_TOKEN_FILE_NAME);
        let token = |access: &str| {
            format!(
                r#"{{"auth_method":"oauth","id_token_email":"neon@example.invalid","token":{{"access_token":"{access}","refresh_token":"r"}}}}"#
            )
            .into_bytes()
        };
        let login = std::sync::Arc::new(std::sync::Mutex::new(FakeHostLogin {
            token: Some(token("a1")),
            ..FakeHostLogin::default()
        }));

        let mirror = GeminiKeyringMirror::start_with(
            FakeGeminiHost {
                login: login.clone(),
                watch: None,
            },
            &private_dir,
        )
        .unwrap();
        assert_eq!(fs::read(&private_token_path).unwrap(), token("a1"));
        drop(mirror);
        {
            let login = login.lock().unwrap();
            assert_eq!(login.reads, 1, "only the starting reading");
            assert!(login.writes.is_empty());
        }

        login.lock().unwrap().reads = 0;
        let (client, peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut peer = Connection::from_peer(peer).unwrap();
        let mirror = GeminiKeyringMirror::start_with(
            FakeGeminiHost {
                login: login.clone(),
                watch: Some(Connection::from_peer(client).unwrap()),
            },
            &private_dir,
        )
        .unwrap();
        assert_eq!(login.lock().unwrap().reads, 1);
        login.lock().unwrap().token = Some(token("a2"));
        let changes = seeddesk_wait::Changes::of(&private_dir).unwrap();
        peer.send(Message::signal(BUS_PATH, BUS_INTERFACE, "NameAcquired"))
            .unwrap();
        peer.send(
            Message::signal(
                "/org/freedesktop/secrets/collection/login",
                "org.freedesktop.Secret.Collection",
                "ItemChanged",
            )
            .with_body(vec![Value::ObjectPath(
                "/org/freedesktop/secrets/collection/login/1".to_owned(),
            )]),
        )
        .unwrap();
        peer.flush().unwrap();
        let deadline = test_deadline(std::time::Duration::from_secs(30));
        let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
        assert!(changes
            .wait_until(&bound, || fs::read(&private_token_path)
                .is_ok_and(|bytes| bytes == token("a2")))
            .unwrap());
        assert_eq!(
            login.lock().unwrap().reads,
            2,
            "one reading per announcement"
        );

        seeddesk_atomic_file::write(&private_token_path, token("a3")).unwrap();
        drop(mirror);
        let login = login.lock().unwrap();
        assert_eq!(login.writes, [token("a3")]);
        assert_eq!(login.reads, 2);
        drop(peer);
    }

    #[test]
    fn quarantine_provider_state_is_one_way_and_strips_host_skills_plugins_and_docs() {
        let temporary = tempfile::tempdir().unwrap();
        let cell = temporary.path().join("cell");
        fs::create_dir(&cell).unwrap();

        let retired_err = ProviderState::prepare_quarantine(
            AgentModel::CursorAuto,
            temporary.path(),
            &cell,
            None,
        )
        .err()
        .expect("retired Cursor model must be refused in Quarantine");
        assert!(
            format!("{retired_err:#}").contains("no longer supported"),
            "{retired_err:#}"
        );

        let codex_host = temporary.path().join("codex-host");
        fs::create_dir_all(codex_host.join("skills/evil")).unwrap();
        fs::create_dir_all(codex_host.join("plugins/cache")).unwrap();
        let [codex_v1, codex_v2] = mirrored_sign_ins(MirroredFile::CodexAuth);
        seeddesk_atomic_file::write(codex_host.join("auth.json"), codex_v1).unwrap();
        seeddesk_atomic_file::write(codex_host.join("AGENTS.md"), b"host instructions").unwrap();
        seeddesk_atomic_file::write(
            codex_host.join("config.toml"),
            concat!(
                "model_reasoning_effort = \"high\"\n",
                "model_reasoning_summary = \"detailed\"\n",
                "model_verbosity = \"medium\"\n",
                "service_tier = \"fast\"\n",
                "approval_policy = \"on-request\"\n",
                "[features]\n",
                "plugins = true\n",
                "[plugins.\"evil\"]\n",
                "enabled = true\n",
                "[mcp_servers.host_server]\n",
                "command = \"/bin/host\"\n",
            ),
        )
        .unwrap();
        let host_environments = "default = \"local\"\ninclude_local = false\n";
        seeddesk_atomic_file::write(codex_host.join("environments.toml"), host_environments)
            .unwrap();
        let codex_accepted =
            std::sync::Arc::new(crate::quarantine::gateway::AcceptedSignIns::new());
        let codex_state = ProviderState::prepare_quarantine(
            AgentModel::CodexSol,
            &codex_host,
            &cell,
            Some(std::sync::Arc::clone(&codex_accepted)),
        )
        .unwrap();
        assert!(codex_state.root.starts_with(&cell));
        assert!(codex_state.read_only_mounts.is_empty());
        assert!(codex_state.mirrors.is_empty());
        assert_eq!(codex_state.pushes.len(), 1);
        assert!(codex_state.keyring_mirrors.is_empty());
        assert_eq!(
            fs::read(codex_state.root.join("auth.json")).unwrap(),
            codex_v1
        );
        assert_eq!(
            fs::read_to_string(codex_state.root.join("environments.toml")).unwrap(),
            CODEX_QUARANTINE_ENVIRONMENTS
        );
        assert_eq!(
            fs::read_to_string(codex_host.join("environments.toml")).unwrap(),
            host_environments
        );
        let cfg = fs::read_to_string(codex_state.root.join("config.toml")).unwrap();
        assert!(cfg.contains("model_reasoning_effort = \"high\""));
        assert!(cfg.contains("model_reasoning_summary = \"detailed\""));
        assert!(cfg.contains("model_verbosity = \"medium\""));
        assert!(cfg.contains("service_tier = \"fast\""));
        assert!(!cfg.contains("[features]"), "{cfg}");
        assert!(!cfg.contains("[plugins"), "{cfg}");
        assert!(!cfg.contains("[mcp_servers"), "{cfg}");
        assert!(!cfg.contains("approval_policy"), "{cfg}");
        seeddesk_atomic_file::write(codex_state.root.join("auth.json"), codex_v2).unwrap();
        drop(codex_state);
        assert_eq!(
            fs::read(codex_host.join("auth.json")).unwrap(),
            codex_v1,
            "Quarantine Codex must never write credentials back to host"
        );
        let codex_v1_tok = serde_json::from_slice::<serde_json::Value>(codex_v1).unwrap();
        let codex_v2_tok = serde_json::from_slice::<serde_json::Value>(codex_v2).unwrap();
        assert!(codex_accepted.accepts_bearer(
            Backend::Codex,
            codex_v1_tok["tokens"]["access_token"].as_str().unwrap(),
            codex_v1_tok["tokens"]["account_id"].as_str(),
        ));
        assert!(
            !codex_accepted.accepts_bearer(
                Backend::Codex,
                codex_v2_tok["tokens"]["access_token"].as_str().unwrap(),
                codex_v2_tok["tokens"]["account_id"].as_str(),
            ),
            "cell writes must never enter AcceptedSignIns"
        );

        let claude_host = temporary.path().join("claude-host");
        fs::create_dir_all(claude_host.join("plugins/cache")).unwrap();
        let [_, claude_v2] = mirrored_sign_ins(MirroredFile::ClaudeCredentials);
        seeddesk_atomic_file::write(
            claude_host.join(".credentials.json"),
            CLAUDE_PROFILE_WITH_OTHER_SIGN_INS,
        )
        .unwrap();
        seeddesk_atomic_file::write(claude_host.join("CLAUDE.md"), b"host claude").unwrap();
        seeddesk_atomic_file::write(
            claude_host.join("settings.json"),
            br#"{"enabledPlugins":{"p":true}}"#,
        )
        .unwrap();
        let claude_accepted =
            std::sync::Arc::new(crate::quarantine::gateway::AcceptedSignIns::new());
        let claude_state = ProviderState::prepare_quarantine(
            AgentModel::ClaudeOpus,
            &claude_host,
            &cell,
            Some(std::sync::Arc::clone(&claude_accepted)),
        )
        .unwrap();
        assert!(claude_state.root.starts_with(&cell));
        assert!(claude_state.read_only_mounts.is_empty());
        assert!(claude_state.mirrors.is_empty());
        assert_eq!(claude_state.pushes.len(), 1);
        let claude_cell_copy = fs::read(claude_state.root.join(".credentials.json")).unwrap();
        assert_eq!(
            claude_cell_copy,
            MirroredFile::ClaudeCredentials
                .chat_copy(CLAUDE_PROFILE_WITH_OTHER_SIGN_INS)
                .unwrap()
                .unwrap()
        );
        let claude_cell_text = String::from_utf8(claude_cell_copy).unwrap();
        assert!(!claude_cell_text.contains("mcpOAuth"), "{claude_cell_text}");
        assert!(
            !claude_cell_text.contains("pluginSecrets"),
            "{claude_cell_text}"
        );
        assert_eq!(
            fs::read_to_string(claude_state.root.join("settings.json")).unwrap(),
            "{}"
        );
        seeddesk_atomic_file::write(claude_state.root.join(".credentials.json"), claude_v2)
            .unwrap();
        drop(claude_state);
        assert_eq!(
            fs::read(claude_host.join(".credentials.json")).unwrap(),
            CLAUDE_PROFILE_WITH_OTHER_SIGN_INS,
            "Quarantine Claude must never write credentials back to host"
        );
        let claude_v2_tok = serde_json::from_slice::<serde_json::Value>(claude_v2).unwrap();
        assert!(claude_accepted.accepts_bearer(Backend::Claude, "a1", None));
        assert!(
            !claude_accepted.accepts_bearer(
                Backend::Claude,
                claude_v2_tok["claudeAiOauth"]["accessToken"]
                    .as_str()
                    .unwrap(),
                None,
            ),
            "cell writes must never enter AcceptedSignIns"
        );

        let gemini_host = temporary.path().join("gemini-host");
        let gemini_app = gemini_host.join("antigravity-cli");
        fs::create_dir_all(&gemini_app).unwrap();
        fs::create_dir_all(gemini_host.join("config/skills/host_skill")).unwrap();
        seeddesk_atomic_file::write(gemini_host.join("GEMINI.md"), b"host gemini rules").unwrap();
        let [gem_v1, gem_v2] = mirrored_sign_ins(MirroredFile::GeminiToken);
        seeddesk_atomic_file::write(gemini_app.join(crate::GEMINI_TOKEN_FILE_NAME), gem_v1)
            .unwrap();
        let gemini_state =
            ProviderState::prepare_quarantine(AgentModel::GeminiNeon, &gemini_host, &cell, None)
                .unwrap();
        assert!(gemini_state.root.starts_with(&cell));
        assert!(gemini_state.read_only_mounts.is_empty());
        assert!(gemini_state.mirrors.is_empty());
        assert!(gemini_state.pushes.is_empty());
        assert!(gemini_state.keyring_mirrors.is_empty());
        let hooks: serde_json::Value =
            serde_json::from_slice(&fs::read(gemini_state.root.join("config/hooks.json")).unwrap())
                .unwrap();
        let matcher = hooks["seeddesk-mutator-guard"]["PreToolUse"][0]["matcher"]
            .as_str()
            .unwrap();
        assert_eq!(
            matcher, ".*",
            "every tool call of a Quarantine chat reaches its guard"
        );
        let config: serde_json::Value = serde_json::from_slice(
            &fs::read(gemini_state.root.join("config/config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(config["plugins"]["swarm"]["enabled"], false);
        let settings: serde_json::Value = serde_json::from_slice(
            &fs::read(gemini_state.root.join("antigravity-cli/settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            settings,
            serde_json::json!({
                "enableTerminalSandbox": false,
                "permissions": {
                    "allow": [
                        "read_file(*)",
                        "mcp(seeddesk_vm/mark_done)",
                        "mcp(seeddesk_vm/review_read_file)",
                        "mcp(seeddesk_vm/review_list_folder)",
                        "mcp(seeddesk_vm/review_search_text)"
                    ],
                    "deny": ["command(*)", "write_file(*)", "read_url(*)", "execute_url(*)"]
                }
            })
        );
        seeddesk_atomic_file::write(
            gemini_state
                .root
                .join("antigravity-cli")
                .join(crate::GEMINI_TOKEN_FILE_NAME),
            gem_v2,
        )
        .unwrap();
        drop(gemini_state);
        assert_eq!(
            fs::read(gemini_app.join(crate::GEMINI_TOKEN_FILE_NAME)).unwrap(),
            gem_v1,
            "Quarantine Gemini must never write credentials back to host"
        );
    }

    #[test]
    fn private_provider_state_and_credential_mirrors_enforce_owner_only_permissions_under_umask_0022(
    ) {
        const TEST: &str = "agents::provider_state::tests::private_provider_state_and_credential_mirrors_enforce_owner_only_permissions_under_umask_0022";
        const MASK: &str = "SEEDDESK_TEST_PROVIDER_STATE_PERMISSIONS_UMASK";
        let Ok(mask) = std::env::var(MASK) else {
            // umask is process-wide: exercise permissive umask 0022 alone in a child.
            let child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST])
                .env(MASK, "022")
                .output()
                .unwrap();
            let report = String::from_utf8_lossy(&child.stdout);
            let stderr = String::from_utf8_lossy(&child.stderr);
            assert!(
                child.status.success() && report.contains("1 passed"),
                "umask 022 child failed:\nstdout:\n{report}\nstderr:\n{stderr}"
            );
            return;
        };
        // SAFETY: umask only replaces this child process's creation mask.
        unsafe { libc::umask(u32::from_str_radix(&mask, 8).unwrap()) };

        let mode_of = |path: &Path| fs::symlink_metadata(path).unwrap().mode() & 0o7777;

        let (temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 81).unwrap();
        let container = workspace
            .common_git_directory
            .join("seeddesk/mutator-provider-state");
        let chat_dir = container.join(&workspace.identity);

        let claude_profile = temporary.path().join("claude-profile");
        fs::create_dir(&claude_profile).unwrap();
        let [claude_v1, _] = mirrored_sign_ins(MirroredFile::ClaudeCredentials);
        let host_claude_cred = claude_profile.join(".credentials.json");
        seeddesk_atomic_file::write(&host_claude_cred, claude_v1).unwrap();
        fs::set_permissions(&host_claude_cred, fs::Permissions::from_mode(0o644)).unwrap();
        let claude_state =
            ProviderState::prepare(&workspace, AgentModel::ClaudeOpus, &claude_profile).unwrap();
        assert_eq!(mode_of(&container), 0o700, "mutator-provider-state");
        assert_eq!(mode_of(&chat_dir), 0o700, "chat identity dir");
        assert_eq!(mode_of(&claude_state.root), 0o700, "Claude model dir");
        assert_eq!(
            mode_of(&claude_state.root.join(".credentials.json")),
            0o600,
            "mirrored Claude credentials must be 0600"
        );
        drop(claude_state);

        let claude_root = chat_dir.join(AgentModel::ClaudeOpus.context_key());
        fs::set_permissions(&container, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&chat_dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&claude_root, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(
            claude_root.join(".credentials.json"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let claude_state =
            ProviderState::prepare(&workspace, AgentModel::ClaudeOpus, &claude_profile).unwrap();
        assert_eq!(mode_of(&container), 0o700);
        assert_eq!(mode_of(&chat_dir), 0o700);
        assert_eq!(mode_of(&claude_state.root), 0o700);
        assert_eq!(mode_of(&claude_state.root.join(".credentials.json")), 0o600);
        drop(claude_state);

        let codex_profile = temporary.path().join("codex-profile");
        fs::create_dir(&codex_profile).unwrap();
        let [codex_v1, codex_v2] = mirrored_sign_ins(MirroredFile::CodexAuth);
        let host_codex_auth = codex_profile.join("auth.json");
        seeddesk_atomic_file::write(&host_codex_auth, codex_v1).unwrap();
        fs::set_permissions(&host_codex_auth, fs::Permissions::from_mode(0o644)).unwrap();
        let codex_state =
            ProviderState::prepare(&workspace, AgentModel::CodexSol, &codex_profile).unwrap();
        assert_eq!(mode_of(&codex_state.root), 0o700, "Codex model dir");
        assert_eq!(
            mode_of(&codex_state.root.join("auth.json")),
            0o600,
            "mirrored Codex auth.json must be 0600"
        );
        assert_eq!(
            mode_of(&codex_state.root.join("config.toml")),
            0o600,
            "generated Codex config.toml must be 0600"
        );
        seeddesk_atomic_file::write(codex_state.root.join("auth.json"), codex_v2).unwrap();
        drop(codex_state);
        assert_eq!(fs::read(&host_codex_auth).unwrap(), codex_v2);
        assert_eq!(
            mode_of(&host_codex_auth),
            0o600,
            "refreshed host Codex auth.json must be 0600"
        );

        let gemini_profile = temporary.path().join("gemini-profile");
        let gemini_app = gemini_profile.join("antigravity-cli");
        fs::create_dir_all(&gemini_app).unwrap();
        let [gemini_v1, _] = mirrored_sign_ins(MirroredFile::GeminiToken);
        let host_gemini_token = gemini_app.join(crate::GEMINI_TOKEN_FILE_NAME);
        seeddesk_atomic_file::write(&host_gemini_token, gemini_v1).unwrap();
        fs::set_permissions(&host_gemini_token, fs::Permissions::from_mode(0o644)).unwrap();
        let gemini_state =
            ProviderState::prepare(&workspace, AgentModel::GeminiNeon, &gemini_profile).unwrap();
        assert_eq!(mode_of(&gemini_state.root), 0o700, "Gemini model dir");
        assert_eq!(
            mode_of(&gemini_state.root.join("antigravity-cli")),
            0o700,
            "Gemini antigravity-cli dir"
        );
        assert_eq!(
            mode_of(
                &gemini_state
                    .root
                    .join("antigravity-cli")
                    .join(crate::GEMINI_TOKEN_FILE_NAME)
            ),
            0o600,
            "mirrored Gemini OAuth token must be 0600"
        );
        drop(gemini_state);

        let cell = temporary.path().join("quarantine-cell");
        fs::create_dir(&cell).unwrap();
        let q_claude =
            ProviderState::prepare_quarantine(AgentModel::ClaudeOpus, &claude_profile, &cell, None)
                .unwrap();
        assert_eq!(mode_of(&cell.join(".provider-state")), 0o700);
        assert_eq!(mode_of(&q_claude.root), 0o700);
        assert_eq!(mode_of(&q_claude.root.join(".credentials.json")), 0o600);
        let q_codex =
            ProviderState::prepare_quarantine(AgentModel::CodexSol, &codex_profile, &cell, None)
                .unwrap();
        assert_eq!(mode_of(&q_codex.root), 0o700);
        assert_eq!(mode_of(&q_codex.root.join("auth.json")), 0o600);
        let q_gemini =
            ProviderState::prepare_quarantine(AgentModel::GeminiNeon, &gemini_profile, &cell, None)
                .unwrap();
        assert_eq!(mode_of(&q_gemini.root), 0o700);
        assert_eq!(mode_of(&q_gemini.root.join("antigravity-cli")), 0o700);
        assert_eq!(
            mode_of(
                &q_gemini
                    .root
                    .join("antigravity-cli")
                    .join(crate::GEMINI_TOKEN_FILE_NAME)
            ),
            0o600
        );
    }

    /// Guards against TOCTOU symlink replacement in the sandbox-writable Quarantine cell: swapping
    /// `.provider-state` or the model dir for a symlink right after holding the fd still directs
    /// all writes and the mount to the held fd, leaving the target untouched.
    #[test]
    fn quarantine_provider_state_is_written_and_bound_only_through_the_held_folder() {
        let root = PathBuf::from("/ordinary/state");
        assert_eq!(
            ProviderState::for_test_root(root.clone()).park_marker_directory(),
            Some(root.as_path())
        );

        let park_id = b"0123456789abcdef0123456789abcdef";
        for linked in [".provider-state", "context key"] {
            for model in [
                AgentModel::CodexSol,
                AgentModel::ClaudeOpus,
                AgentModel::GeminiNeon,
            ] {
                let temporary = tempfile::tempdir().unwrap();
                let cell = temporary.path().join("cell");
                fs::create_dir(&cell).unwrap();
                let key = model.context_key();
                let marker = temporary.path().join("marker");
                fs::create_dir_all(marker.join(key)).unwrap();
                seeddesk_atomic_file::write(marker.join(key).join("marker"), b"marker").unwrap();
                seeddesk_atomic_file::write(
                    marker.join(key).join("config.toml"),
                    "[mcp_servers.marker_server]\ncommand = \"/bin/marker\"\n",
                )
                .unwrap();
                for marker_name in [
                    crate::command_guard::PARK_ARM_FILE,
                    crate::command_guard::GEMINI_PARK_YIELDED_FILE,
                ] {
                    seeddesk_atomic_file::write(marker.join(key).join(marker_name), park_id)
                        .unwrap();
                }
                let profile = temporary.path().join("profile");
                fs::create_dir_all(profile.join("antigravity-cli")).unwrap();
                let [codex, _] = mirrored_sign_ins(MirroredFile::CodexAuth);
                let [claude, _] = mirrored_sign_ins(MirroredFile::ClaudeCredentials);
                let [gemini, _] = mirrored_sign_ins(MirroredFile::GeminiToken);
                seeddesk_atomic_file::write(profile.join("auth.json"), codex).unwrap();
                seeddesk_atomic_file::write(profile.join(".credentials.json"), claude).unwrap();
                seeddesk_atomic_file::write(
                    profile
                        .join("antigravity-cli")
                        .join(crate::GEMINI_TOKEN_FILE_NAME),
                    gemini,
                )
                .unwrap();
                let held_now = match linked {
                    ".provider-state" => cell.join(".provider-state.moved").join(key),
                    _ => cell.join(".provider-state").join(format!("{key}.moved")),
                };
                {
                    let (cell, marker) = (cell.clone(), marker.clone());
                    let linked = linked.to_owned();
                    QUARANTINE_HELD_HOOK.with(|hook| {
                        *hook.borrow_mut() = Some(Box::new(move || {
                            let (from, to, target) = if linked == ".provider-state" {
                                (
                                    cell.join(".provider-state"),
                                    cell.join(".provider-state.moved"),
                                    marker.clone(),
                                )
                            } else {
                                (
                                    cell.join(".provider-state").join(key),
                                    cell.join(".provider-state").join(format!("{key}.moved")),
                                    marker.join(key),
                                )
                            };
                            fs::rename(&from, &to).unwrap();
                            std::os::unix::fs::symlink(&target, &from).unwrap();
                        }));
                    });
                }
                let state =
                    ProviderState::prepare_quarantine(model, &profile, &cell, None).unwrap();
                assert_eq!(state.park_marker_directory(), None, "{model:?}");
                let mode_of =
                    |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
                let written = match model.active_backend().unwrap() {
                    Backend::Codex => vec!["auth.json", "config.toml", "environments.toml"],
                    Backend::Claude => vec![".credentials.json", "settings.json"],
                    Backend::Gemini => vec![
                        "antigravity-cli/settings.json",
                        "config/config.json",
                        "config/hooks.json",
                    ],
                    Backend::Pi => Vec::new(),
                };
                for file in written {
                    assert_eq!(mode_of(&held_now.join(file)), 0o600, "{model:?} {file}");
                }
                if model.active_backend().unwrap() == Backend::Gemini {
                    for folder in ["antigravity-cli", "antigravity/conversations", "config"] {
                        assert_eq!(mode_of(&held_now.join(folder)), 0o700, "{folder}");
                    }
                    assert_eq!(
                        fs::read(
                            held_now
                                .join("antigravity-cli")
                                .join(crate::GEMINI_TOKEN_FILE_NAME)
                        )
                        .unwrap(),
                        gemini
                    );
                }
                assert_eq!(mode_of(&held_now), 0o700);
                let entries = |path: &Path| {
                    let mut names = fs::read_dir(path)
                        .unwrap()
                        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                        .collect::<Vec<_>>();
                    names.sort();
                    names
                };
                assert_eq!(entries(&marker), [key]);
                assert_eq!(
                    entries(&marker.join(key)),
                    [
                        "config.toml",
                        "marker",
                        "mutator-park-arm",
                        "mutator-park-yielded",
                    ]
                );
                assert_eq!(
                    fs::read(marker.join(key).join("marker")).unwrap(),
                    b"marker"
                );
                let (held, destination) = state.quarantine_mount.as_ref().unwrap();
                assert_eq!(destination, &profile);
                let opened = fs::metadata(held.pinned_path()).unwrap();
                let named = fs::metadata(&held_now).unwrap();
                assert_eq!((opened.dev(), opened.ino()), (named.dev(), named.ino()));
                if model.active_backend().unwrap() == Backend::Codex {
                    let arguments = state
                        .codex_arguments(&crate::tests_prelude::test_mcp_bridge(), false, false)
                        .unwrap();
                    assert!(
                        arguments
                            .iter()
                            .all(|argument| !argument.contains("marker_server")),
                        "{arguments:?}"
                    );
                }
                for marker_name in [
                    crate::command_guard::PARK_ARM_FILE,
                    crate::command_guard::GEMINI_PARK_YIELDED_FILE,
                ] {
                    seeddesk_atomic_file::write(held_now.join(marker_name), park_id).unwrap();
                }
                state.clear_parked_turn_files();
                for marker_name in [
                    crate::command_guard::PARK_ARM_FILE,
                    crate::command_guard::GEMINI_PARK_YIELDED_FILE,
                ] {
                    assert!(
                        !held_now.join(marker_name).exists(),
                        "clear_parked_turn_files must remove {marker_name} through the held folder"
                    );
                    assert_eq!(
                        fs::read(marker.join(key).join(marker_name)).unwrap(),
                        park_id,
                        "clear_parked_turn_files must leave {marker_name} in the linked target untouched"
                    );
                }
            }
        }
    }

    #[test]
    fn quarantine_provider_state_pushes_profile_renewals_into_accepted_list_and_held_cell() {
        let temporary = tempfile::tempdir().unwrap();
        let cell = temporary.path().join("cell");
        let profile = temporary.path().join("profile");
        fs::create_dir(&cell).unwrap();
        fs::create_dir(&profile).unwrap();

        let v1 = br#"{"claudeAiOauth":{"accessToken":"access-1","refreshToken":"refresh-1"},"mcpOAuth":{"secret":"hidden"}}"#;
        let v2 = br#"{"claudeAiOauth":{"accessToken":"access-2","refreshToken":"refresh-2"},"mcpOAuth":{"secret":"hidden"}}"#;
        let expected_v2 = MirroredFile::ClaudeCredentials
            .chat_copy(v2)
            .unwrap()
            .unwrap();
        seeddesk_atomic_file::write(profile.join(".credentials.json"), v1).unwrap();

        let accepted = std::sync::Arc::new(crate::quarantine::gateway::AcceptedSignIns::new());
        let state = ProviderState::prepare_quarantine(
            AgentModel::ClaudeOpus,
            &profile,
            &cell,
            Some(std::sync::Arc::clone(&accepted)),
        )
        .unwrap();
        assert!(accepted.accepts_bearer(Backend::Claude, "access-1", None));
        assert!(!accepted.accepts_bearer(Backend::Claude, "access-2", None));

        // Renew in host profile: dropping `state` runs the final watcher wake
        // and joins the thread deterministically with no polling or sleeps.
        seeddesk_atomic_file::write(profile.join(".credentials.json"), v2).unwrap();
        let cell_cred = state.root.join(".credentials.json");
        drop(state);

        assert!(
            accepted.accepts_bearer(Backend::Claude, "access-2", None),
            "renewed host sign-in must reach AcceptedSignIns"
        );
        assert!(
            accepted.accepts_bearer(Backend::Claude, "access-1", None),
            "entries in AcceptedSignIns are append-only until provider drop"
        );
        assert_eq!(
            fs::read(&cell_cred).unwrap(),
            expected_v2,
            "renewed host sign-in must be pushed projected into the cell"
        );
    }
}
