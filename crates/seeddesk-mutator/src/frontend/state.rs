use super::*;

/// Inputs covered by one completed archive cleanup, including invalidations
/// received while its worker was running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkspaceCleanupInputs {
    pub(crate) path: PathBuf,
    pub(crate) workspace_present: bool,
    pub(crate) deleting: bool,
    pub(crate) keep_worktree: bool,
    pub(crate) epoch: u64,
}

impl WorkspaceCleanupInputs {
    pub(super) fn of(entry: &ChatEntry) -> Self {
        Self {
            path: entry.shared.directory.clone(),
            workspace_present: entry.shared.workspace_present,
            deleting: entry.chat.deleting,
            keep_worktree: !entry.chat.deleting && entry.chat.keep_worktree,
            epoch: entry.shared.archive_cleanup_epoch,
        }
    }

    pub(super) fn matches(&self, entry: &ChatEntry) -> bool {
        self.path == entry.shared.directory
            && self.workspace_present == entry.shared.workspace_present
            && self.deleting == entry.chat.deleting
            && self.keep_worktree == (!entry.chat.deleting && entry.chat.keep_worktree)
            && self.epoch == entry.shared.archive_cleanup_epoch
    }
}

/// Menu entries offered from the desktop bar button and their tags; restricted to actions worth
/// reaching without bringing the window forward.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowMenuEntry {
    NewChat,
    AttachSafeDiagnostics,
    AttachRecentLogs,
    MergeManager,
    Settings,
    /// Switches the sidebar between the working chats and the archived ones.
    /// The entry reads as whichever list it would switch to, so the set is
    /// declared again whenever that changes.
    SwitchChatList,
}

impl WindowMenuEntry {
    /// In the order the desktop is asked to offer them.
    pub(super) const ALL: [Self; 6] = [
        Self::NewChat,
        Self::AttachSafeDiagnostics,
        Self::AttachRecentLogs,
        Self::MergeManager,
        Self::Settings,
        Self::SwitchChatList,
    ];

    /// The Mutator's own name for one entry, which is what the desktop hands
    /// back when the user picks it. Written out rather than derived from the
    /// order, so inserting an entry can never rename another.
    pub(super) const fn tag(self) -> u32 {
        match self {
            Self::NewChat => 1,
            Self::MergeManager => 2,
            Self::SwitchChatList => 3,
            Self::Settings => 4,
            Self::AttachSafeDiagnostics => 5,
            Self::AttachRecentLogs => 6,
        }
    }

    pub(super) fn from_tag(tag: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|entry| entry.tag() == tag)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SettingsPage {
    #[default]
    General,
    Storage,
    Providers,
    /// Saving every conversation into a zip file somewhere the person keeps.
    Backup,
    /// The Gate Runner Servers that run Test Jobs for this computer.
    Servers,
}

#[derive(Clone, Debug)]
pub(crate) struct SettingsPanel {
    pub(crate) paste_session: uuid::Uuid,
    /// The provider whose accounts page stands in place of the provider list,
    /// if one does.
    pub(crate) accounts_open: Option<crate::AccountProvider>,
    pub(crate) accounts: AccountPanels,
    pub(crate) enabled_providers: std::collections::BTreeSet<Backend>,
    pub(crate) provider_paths: std::collections::BTreeMap<Backend, PathBuf>,
    pub(crate) provider_defaults: std::collections::BTreeMap<Backend, PathBuf>,
    pub(crate) provider_path_edit: Option<Backend>,
    pub(crate) provider_path_editor: Editor,
    pub(crate) usage_polling_disabled: std::collections::BTreeSet<Backend>,
    pub(crate) provider_revision: Option<crate::SettingsRevision>,
    pub(crate) provider_scroll: usize,
    /// Derived geometry of the fixed account-limit explanation, shared by
    /// sizing, painting and pointer routing. Retains only the current layout.
    pub(crate) account_reason: std::cell::RefCell<crate::NoteLayoutCache>,
    pub(crate) provider_check: Option<crate::agents::ProviderSetupCheck>,
    pub(crate) provider_errors: std::collections::BTreeMap<Backend, String>,
    /// The provider list's own form for the name and email Git records in
    /// the person's commits, which stands above the providers while Git
    /// lacks or refuses them.
    pub(crate) git_identity: GitIdentityForm,
    pub(crate) mounts: Vec<PathBuf>,
    pub(crate) worktree_storage: Vec<WorktreeStorageLocation>,
    /// The Test Worker Pool's CPU target somebody chose, in percent, or
    /// `None` while the pool uses its default.
    pub(crate) cpu_target_percent: Option<u8>,
    pub(crate) build_previews_on_demand: bool,
    /// This window's copy of the person's root-code stop, which its own
    /// automatic merges consult. Chat hosts and the merge manager read the
    /// settings file itself.
    pub(crate) root_code_stops_automatic_merges: bool,
    /// This window's copy of whether the merge manager pushes the work it
    /// lands to each repository's `origin`. The merge manager reads the
    /// settings file itself before each push.
    pub(crate) push_landed_work_to_origin: bool,
    /// Whether the canonical checkout's `origin` is the official SeedDesk
    /// repository, which SeedDesk's own landed work never goes to, read when
    /// Settings opens so the switch can say so beside itself.
    pub(crate) seeddesk_origin_is_official: bool,
    /// This window's copy of whether chats in a terminal may start the
    /// Mutator chats they prepare. The prepare-chat command and every window
    /// read the settings file itself before acting on it.
    pub(crate) terminal_chats_start_mutator_chats: bool,
    /// This window's copy of Maintainer Mode. Chat hosts read the settings
    /// file itself when they start an agent and when it calls a maintainer's
    /// tool.
    pub(crate) maintainer_mode: bool,
    /// The session home this window publishes Maintainer Mode in for
    /// Settings and the desktop's update warnings. Only a real window has
    /// one; a headless window publishes nothing.
    pub(crate) maintainer_mode_home: Option<std::path::PathBuf>,
    /// What maintainer work is under way, which keeps the mode on: with its
    /// button gone, nothing would show it running or stop it.
    pub(crate) maintainer_work: Option<super::MaintainerWork>,
    /// The most chats that run at once in this repository, which every
    /// guardian reads at each chat-host start.
    pub(crate) live_chat_host_limit: usize,
    pub(crate) path_editor: Editor,
    pub(crate) storage_path_editor: Editor,
    pub(crate) error: Option<crate::frontend::notice::Notice>,
    /// Transient General-page pixel offset, never saved.
    pub(crate) scroll: usize,
    pub(crate) general_path_focused: bool,
    pub(crate) page_scroll: i32,
    pub(crate) storage_scroll: usize,
    pub(crate) servers: crate::ServersPanel,
    pub(crate) page: SettingsPage,
    /// Where the Backup page's backup stands. It outlives the panel being
    /// closed, as the backup itself does.
    pub(crate) backup: BackupStatus,
    pub(crate) recovery: super::RecoveryRecords,
    /// Text selection over `mounts` (indexed by mount entry rather than screen rows so scrolling
    /// preserves selection); dropped whenever underlying text changes.
    pub(crate) selection: Option<LineSelection>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GitIdentityField {
    Name,
    Email,
}

/// The Providers page's form for the person's Git identity. It shows only
/// while Git cannot commit as them, so a chat's work has someone to be
/// recorded as before the person first presses Check and enable.
#[derive(Clone, Debug, Default)]
pub(crate) struct GitIdentityForm {
    /// What Git lacks or refuses, in the person's words, as last read;
    /// `None` while Git commits as them and before the first reading.
    pub(crate) problem: Option<String>,
    pub(crate) focused: Option<GitIdentityField>,
    pub(crate) name: Editor,
    pub(crate) email: Editor,
    /// Why the last Save was refused.
    pub(crate) error: Option<String>,
}

impl GitIdentityForm {
    pub(crate) fn shown(&self) -> bool {
        self.problem.is_some()
    }

    pub(crate) fn editor(&self, field: GitIdentityField) -> &Editor {
        match field {
            GitIdentityField::Name => &self.name,
            GitIdentityField::Email => &self.email,
        }
    }

    pub(crate) fn editor_mut(&mut self, field: GitIdentityField) -> &mut Editor {
        match field {
            GitIdentityField::Name => &mut self.name,
            GitIdentityField::Email => &mut self.email,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProvidersKey {
    ExecutablePath,
    GitIdentity,
    AccountName,
    SignInCode,
    /// The page itself: leaving it, and scrolling its list.
    Page,
}

impl Default for SettingsPanel {
    fn default() -> Self {
        Self {
            paste_session: Default::default(),
            accounts_open: Default::default(),
            accounts: Default::default(),
            enabled_providers: Default::default(),
            provider_paths: Default::default(),
            provider_defaults: Default::default(),
            provider_path_edit: Default::default(),
            provider_path_editor: Default::default(),
            usage_polling_disabled: Default::default(),
            provider_revision: Default::default(),
            provider_scroll: Default::default(),
            account_reason: Default::default(),
            provider_check: Default::default(),
            provider_errors: Default::default(),
            git_identity: Default::default(),
            mounts: Default::default(),
            worktree_storage: Default::default(),
            cpu_target_percent: Default::default(),
            build_previews_on_demand: true,
            root_code_stops_automatic_merges:
                seeddesk_workflow::preview_closure::ROOT_CODE_STOPS_AUTOMATIC_MERGES_BY_DEFAULT,
            push_landed_work_to_origin: seeddesk_workflow::origin_push::PUSH_LANDED_WORK_BY_DEFAULT,
            seeddesk_origin_is_official: false,
            terminal_chats_start_mutator_chats: false,
            maintainer_mode: false,
            maintainer_mode_home: None,
            maintainer_work: None,
            live_chat_host_limit: crate::DEFAULT_LIVE_CHAT_HOST_LIMIT,
            path_editor: Default::default(),
            storage_path_editor: Default::default(),
            error: Default::default(),
            scroll: Default::default(),
            general_path_focused: false,
            page_scroll: 0,
            storage_scroll: Default::default(),
            servers: Default::default(),
            page: Default::default(),
            backup: Default::default(),
            recovery: Default::default(),
            selection: Default::default(),
        }
    }
}

impl SettingsPanel {
    /// Routes Providers-page key events: an open account rename takes every key; otherwise an
    /// awaiting sign-in code holds focus except Tab, which still leaves the page.
    pub(crate) fn providers_key(&self, keysym: Keysym) -> ProvidersKey {
        if self.provider_path_edit.is_some() && self.accounts_open.is_none() {
            ProvidersKey::ExecutablePath
        } else if self.git_identity_field().is_some() {
            ProvidersKey::GitIdentity
        } else if self.account_rename().is_some() {
            ProvidersKey::AccountName
        } else if self.sign_in_code().is_some() && keysym != Keysym::Tab {
            ProvidersKey::SignInCode
        } else {
            ProvidersKey::Page
        }
    }

    pub(crate) fn settings_path_editor(&self) -> Option<&Editor> {
        match self.page {
            SettingsPage::General => Some(&self.path_editor),
            SettingsPage::Storage => Some(&self.storage_path_editor),
            SettingsPage::Servers => Some(self.servers.field_editor()),
            SettingsPage::Providers
                if self.provider_path_edit.is_some() && self.accounts_open.is_none() =>
            {
                Some(&self.provider_path_editor)
            }
            SettingsPage::Providers => match self.git_identity_field() {
                Some(field) => Some(self.git_identity.editor(field)),
                None => None,
            },
            SettingsPage::Backup => None,
        }
    }

    pub(crate) fn settings_path_editor_mut(&mut self) -> Option<&mut Editor> {
        match self.page {
            SettingsPage::General => Some(&mut self.path_editor),
            SettingsPage::Storage => Some(&mut self.storage_path_editor),
            SettingsPage::Servers => Some(self.servers.field_editor_mut()),
            SettingsPage::Providers
                if self.provider_path_edit.is_some() && self.accounts_open.is_none() =>
            {
                Some(&mut self.provider_path_editor)
            }
            SettingsPage::Providers => match self.git_identity_field() {
                Some(field) => Some(self.git_identity.editor_mut(field)),
                None => None,
            },
            SettingsPage::Backup => None,
        }
    }

    pub(crate) fn git_identity_field(&self) -> Option<GitIdentityField> {
        self.git_identity
            .focused
            .filter(|_| self.accounts_open.is_none() && self.git_identity.shown())
    }

    pub(crate) fn open_accounts(&self) -> Option<(crate::AccountProvider, &AccountsPanel)> {
        self.accounts_open
            .map(|provider| (provider, self.accounts.get(provider)))
    }

    pub(crate) fn account_rename(&self) -> Option<(crate::AccountProvider, &AccountRename)> {
        let (provider, panel) = self.open_accounts()?;
        panel
            .focused_rename
            .as_ref()
            .and_then(|id| panel.renames.get(id))
            .map(|rename| (provider, rename))
    }

    pub(crate) fn account_rename_mut(&mut self) -> Option<&mut AccountRename> {
        let provider = self.accounts_open?;
        let panel = self.accounts.get_mut(provider);
        let identity = panel.focused_rename.clone()?;
        panel.rename_revision = panel.rename_revision.saturating_add(1);
        let rename = panel.renames.get_mut(&identity)?;
        rename.revision = panel.rename_revision;
        rename.state = AccountRenameState::Editing;
        Some(rename)
    }

    /// The code field of the open page's sign-in, while that sign-in waits for
    /// the code its page in the browser shows. Only Claude's sign-in has one.
    pub(crate) fn sign_in_code(&self) -> Option<(crate::AccountProvider, &Editor)> {
        let (provider, panel) = self.open_accounts()?;
        panel.awaits_code().then_some((provider, &panel.code))
    }

    pub(crate) fn sign_in_code_mut(&mut self) -> Option<&mut Editor> {
        let provider = self.accounts_open?;
        let panel = self.accounts.get_mut(provider);
        panel.awaits_code().then_some(&mut panel.code)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct AccountsPanel {
    pub(crate) accounts: crate::ProviderAccounts,
    /// Uncommitted name fields belong to stable account identities.
    pub(crate) renames: BTreeMap<String, AccountRename>,
    pub(crate) focused_rename: Option<String>,
    pub(crate) rename_revision: u64,
    /// The listed account whose Remove was pressed once and now asks for
    /// confirmation, if any. It is held by identity, so a list that moves
    /// under it can never hand the confirmation to another account.
    pub(crate) removing: Option<String>,
    /// The listed account whose Use reset was pressed once and now asks for
    /// confirmation, if any, held by identity as `removing` is.
    pub(crate) resetting: Option<String>,
    /// The account being signed in again whose Use CLI login was pressed
    /// once and now asks for confirmation, if any, held by identity as
    /// `removing` is: confirming deletes that account's own CLI profile.
    pub(crate) cli_login_asked: Option<String>,
    /// The banked limit reset being spent now. One runs at a time.
    pub(crate) limit_reset: Option<crate::CodexLimitReset>,
    /// An attempt whose answer never arrived: its account and idempotency
    /// key. Using a reset on that account again repeats this attempt with the
    /// same key, so Codex answers it rather than spending a second reset.
    pub(crate) unanswered_reset: Option<(String, String)>,
    /// What the last finished attempt said, shown on its account's row.
    pub(crate) reset_note: Option<LimitResetNote>,
    /// How many limit resets the shared usage reading found on the CLI login.
    /// While no account was added, the CLI login is read only there, so its
    /// listed entry carries no count of its own.
    pub(crate) cli_limit_resets: Option<u64>,
    pub(crate) login: Option<crate::AccountLogin>,
    pub(crate) login_progress: Option<crate::LoginProgress>,
    pub(crate) login_revision: Option<crate::SettingsRevision>,
    /// What has been typed or pasted as the code a Claude sign-in waits for.
    /// It is a live credential and leaves only for that sign-in's own CLI.
    pub(crate) code: Editor,
}

impl AccountsPanel {
    pub(crate) fn adopt_accounts(&mut self, accounts: crate::ProviderAccounts) {
        self.renames
            .retain(|identity, _| accounts.account(identity).is_some());
        if self
            .focused_rename
            .as_ref()
            .is_some_and(|identity| !self.renames.contains_key(identity))
        {
            self.focused_rename = None;
        }
        self.accounts = accounts;
    }

    fn new(provider: crate::AccountProvider) -> Self {
        Self {
            accounts: crate::ProviderAccounts::new(provider.label()),
            renames: BTreeMap::new(),
            focused_rename: None,
            rename_revision: 0,
            removing: None,
            cli_login_asked: None,
            resetting: None,
            limit_reset: None,
            unanswered_reset: None,
            reset_note: None,
            cli_limit_resets: None,
            login: None,
            login_progress: None,
            login_revision: None,
            code: Editor::default(),
        }
    }

    pub(crate) fn limit_resets(&self, account: &crate::ProviderAccount) -> Option<u64> {
        account.limit_resets_available.or_else(|| {
            (account.id == crate::DEFAULT_ACCOUNT)
                .then_some(self.cli_limit_resets)
                .flatten()
        })
    }

    /// Whether this page's sign-in waits for a code to be pasted back. A
    /// Codex sign-in shows its code instead of taking one.
    pub(crate) fn awaits_code(&self) -> bool {
        self.login.is_some()
            && matches!(
                self.login_progress,
                Some(crate::LoginProgress::Waiting { code: None, .. })
            )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LimitResetNote {
    pub(crate) account: String,
    pub(crate) text: String,
    pub(crate) failed: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct AccountPanels {
    pub(crate) codex: AccountsPanel,
    pub(crate) claude: AccountsPanel,
    pub(crate) gemini: AccountsPanel,
}

impl Default for AccountPanels {
    fn default() -> Self {
        Self {
            codex: AccountsPanel::new(crate::AccountProvider::Codex),
            claude: AccountsPanel::new(crate::AccountProvider::Claude),
            gemini: AccountsPanel::new(crate::AccountProvider::Gemini),
        }
    }
}

impl AccountPanels {
    pub(crate) fn get(&self, provider: crate::AccountProvider) -> &AccountsPanel {
        match provider {
            crate::AccountProvider::Codex => &self.codex,
            crate::AccountProvider::Claude => &self.claude,
            crate::AccountProvider::Gemini => &self.gemini,
        }
    }

    pub(crate) fn get_mut(&mut self, provider: crate::AccountProvider) -> &mut AccountsPanel {
        match provider {
            crate::AccountProvider::Codex => &mut self.codex,
            crate::AccountProvider::Claude => &mut self.claude,
            crate::AccountProvider::Gemini => &mut self.gemini,
        }
    }
}

/// Account being renamed, keyed by account identity rather than list index so background list
/// updates or reordering cannot apply the edit to a different account.
#[derive(Clone, Debug)]
pub(crate) struct AccountRename {
    pub(crate) id: String,
    pub(crate) editor: Editor,
    pub(crate) revision: u64,
    pub(crate) state: AccountRenameState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AccountRenameState {
    Editing,
    Saving,
    Failed(String),
}

/// Compositor-visible framebuffer with its `wl_buffer` layout; may only be reused for the exact
/// same layout because resizing a `SlotPool` canvas does not resize its `wl_buffer`.
pub(crate) struct MutatorBuffer {
    pub(crate) buffer: Buffer,
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) stride: i32,
    /// Regions stale in this buffer: because the compositor holds active buffers, a returned buffer
    /// is behind by >=1 frame and must repaint current plus intervening damage (all for fresh
    /// buffers).
    pub(crate) unpainted: Damage,
    /// Per-pixel `TrustedSurface` mask kept in lockstep with this buffer's
    /// pixels during style-gallery captures so undamaged trusted regions survive
    /// partial repaints.
    #[cfg(test)]
    pub(crate) trusted_mask: RefCell<Vec<u8>>,
}

impl MutatorBuffer {
    pub(crate) fn fresh(buffer: Buffer, width: i32, height: i32, stride: i32) -> Self {
        Self {
            buffer,
            width,
            height,
            stride,
            unpainted: Damage::whole(DeviceRect::new(0, 0, width, height)),
            #[cfg(test)]
            trusted_mask: RefCell::new(Vec::new()),
        }
    }
}

pub(crate) struct RetiredBufferPool {
    pub(crate) pool: SlotPool,
    pub(crate) buffers: Vec<MutatorBuffer>,
    pub(crate) allocated_bytes: usize,
}

/// One press widening the coordinator setting of one chat, or of several
/// selected chats at once, kept until each chat's host answers it.
pub(crate) struct CoordinatorPress {
    /// The chats whose hosts have not answered the press yet.
    pub(crate) chats: Vec<String>,
    pub(crate) decision: CoordinatorDecisionWire,
}

/// Pending VM action kept until the chat reports a VM state differing from `pressed_status`, since
/// a host transitions its VM before answering and that change supersedes this state.
pub(crate) struct VmControlDecision {
    pub(super) chat_identity: String,
    pub(super) action: VmControlActionWire,
    /// What the chat said about its VM when the decision was taken.
    pub(super) pressed_status: Option<VmStatusWire>,
    pub(super) pressed_at: Instant,
}

/// Identity of the exact consent card carried by one submitted or displayed
/// Mutator frame. Keeping content out of this marker lets the UI prove the
/// prompt was presented without copying the raw snapshot into render state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DiagnosticConsentIdentity {
    pub(super) chat_identity: String,
    pub(super) request_id: String,
    pub(super) digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SoakConsentIdentity {
    pub(super) chat_identity: String,
    pub(super) operation_id: String,
    pub(super) digest: String,
}

pub(crate) fn buffer_allocation_bytes(width: i32, height: i32, stride: i32) -> usize {
    let _ = width;
    usize::try_from(stride)
        .unwrap_or(usize::MAX)
        .saturating_mul(usize::try_from(height).unwrap_or(usize::MAX))
        // SlotPool aligns the following slot; account for that bookkeeping
        // conservatively so resize churn can never hide below the threshold.
        .saturating_add(64)
}

pub(crate) fn pool_allocation_fits(
    current_bytes: usize,
    retired_bytes: impl Iterator<Item = usize>,
    additional_bytes: usize,
    limit: usize,
) -> bool {
    retired_bytes
        .fold(current_bytes, |total, bytes| total.saturating_add(bytes))
        .checked_add(additional_bytes)
        .is_some_and(|total| total <= limit)
}

pub(crate) fn mutator_buffer_slot_available(
    retained_buffers: usize,
    has_recyclable_buffer: bool,
) -> bool {
    has_recyclable_buffer || retained_buffers < MAX_MUTATOR_FRAME_BUFFERS
}

impl MutatorBuffer {
    pub(crate) fn matches(&self, width: i32, height: i32, stride: i32) -> bool {
        self.width == width && self.height == height && self.stride == stride
    }
}

/// One in-flight recursive storage measurement on `mutator-chat-storage`.
pub(super) struct PendingChatStorage {
    pub(super) serial: u64,
    pub(super) identity: String,
    /// True when disk-mutating work was active at dispatch or settled while the
    /// walk was in flight, so one clean post-rest walk runs before resting.
    pub(super) may_be_stale: bool,
}

/// Bounded operations that keep filesystem, IPC, decoding and guest latency off
/// the Wayland thread. They are created with the frontend and dropped as one
/// lifecycle unit; each channel retains its existing independent capacity.
pub(super) struct FrontendWorkers {
    pub(super) filesystem: super::filesystem::Filesystem,
    pub(super) directory_open: super::directory_open::DirectoryOpener,
    pub(super) manager_operations: super::manager_operations::ManagerOperations,
    pub(super) manager_storage: ManagerStorage,
    pub(super) workspace_space: WorkspaceSpaceProbe,
    /// Per-chat host I/O (connect/auth/write/read) runs off the Wayland thread and never queues
    /// behind another chat, so a wedged host cannot freeze UI rendering or other chats.
    pub(super) host_operation_sender: HostOperationQueue,
    pub(super) host_operation_receiver: Receiver<FrontendHostOperationResult>,
    /// Bounded worker serializing deferred chat worktree setup with guardian recovery so neither
    /// blocks Wayland nor races on the guardian's framed capability stream.
    pub(super) guardian_operation_sender: SyncSender<FrontendGuardianOperationRequest>,
    pub(super) guardian_operation_receiver: Receiver<FrontendGuardianOperationResult>,
    /// Unsent fields are frontend projections, but not disposable work. A
    /// single bounded worker owns their atomic disk checkpoint and attachment
    /// publication so no filesystem latency reaches Wayland dispatch.
    pub(super) draft_operation_sender: SyncSender<FrontendDraftOperation>,
    pub(super) draft_operation_receiver: Receiver<FrontendDraftOperationResult>,
    /// Historical video frames are decoded serially away from Wayland. The
    /// transcript first shows its unchanged path and repaints the miniature
    /// when this one bounded worker answers.
    pub(super) video_thumbnail_sender: SyncSender<VideoThumbnailRequest>,
    pub(super) video_thumbnail_receiver: Receiver<VideoThumbnailResult>,
    pub(super) video_thumbnail_pending: Option<VideoThumbnailRequest>,
    pub(super) chat_store_observation_sender: SyncSender<ChatStoreObservationResult>,
    pub(super) chat_store_observation_receiver: Receiver<ChatStoreObservationResult>,
    pub(super) chat_store_observation_pending: Option<u64>,
    pub(super) next_chat_store_observation_serial: u64,
    /// Background deletion keeps large private build trees off the frame
    /// loop; results return here for diagnostics and de-duplicated failures.
    pub(super) workspace_cleanup_sender: Sender<WorkspaceCleanupResult>,
    pub(super) workspace_cleanup_receiver: Receiver<WorkspaceCleanupResult>,
    /// Exactly one potentially slow Git/worktree observation may be running.
    /// Its result channel is bounded too, so a stalled checkout costs stale
    /// UI state rather than a blocked Wayland turn or an accumulating thread.
    pub(super) workspace_observation_sender: SyncSender<WorkspaceObservationResult>,
    pub(super) workspace_observation_receiver: Receiver<WorkspaceObservationResult>,
    pub(super) workspace_observation_pending: Option<(u64, String)>,
    pub(super) next_workspace_observation_serial: u64,
    /// Recursive storage accounting has a dedicated persistent worker: only
    /// one chat is walked at a time, and a slow build tree leaves the other
    /// figures stale instead of creating more readers or stopping Wayland.
    pub(super) chat_storage_sender: Option<SyncSender<ChatStorageRequest>>,
    pub(super) chat_storage_receiver: Receiver<ChatStorageResult>,
    pub(super) chat_storage_pending: Option<PendingChatStorage>,
    pub(super) next_chat_storage_serial: u64,
    /// Changed-file listing and diff reads can each wait on Git or a slow
    /// worktree. One bounded worker serializes them so none of that latency
    /// can stop Wayland dispatch or grow a thread per repeated press.
    pub(super) changed_files_operation_sender: SyncSender<ChangedFilesOperationRequest>,
    pub(super) changed_files_operation_receiver: Receiver<ChangedFilesOperationResult>,
    pub(super) changed_files_authors: super::changed_files::AuthorsWorker,
    pub(super) changed_files_operation_pending: Option<PendingChangedFilesOperation>,
    pub(super) next_changed_files_operation_serial: u64,
    /// Dedicated bounded worker for guest screenshots, kept separate from changed-files and host-op
    /// workers so a guest busy for a minute cannot head-of-line block files or chat polling.
    pub(super) vm_screen_sender: SyncSender<VmScreenRequest>,
    pub(super) vm_screen_receiver: Receiver<VmScreenResult>,
    pub(super) next_vm_screen_serial: u64,
    pub(super) restart_probe: RestartProbe,
    pub(super) restart_probe_sender: Sender<RestartProbeResult>,
    pub(super) restart_probe_receiver: Receiver<RestartProbeResult>,
    /// At most one PolicyKit request may stand. It runs off the Wayland
    /// thread because authentication waits for a person, while the returned
    /// status is consumed by the ordinary bounded frontend poll.
    pub(super) restart_request_sender: Sender<RestartRequestResult>,
    pub(super) restart_request_receiver: Receiver<RestartRequestResult>,
    /// Runs at most one off-thread canonical runtime build before requesting restart authorization
    /// when this commit lacks a build; nothing privileged is requested until it finishes.
    pub(super) restart_build_sender: Sender<RestartBuildResult>,
    pub(super) restart_build_receiver: Receiver<RestartBuildResult>,
    pub(super) active_generation: ActiveGenerationProbe,
    pub(super) active_generation_sender: Sender<ActiveGenerationProbeResult>,
    pub(super) active_generation_receiver: Receiver<ActiveGenerationProbeResult>,
    /// Pi's own model listing, one at a time on a thread of its own: the
    /// command may take many seconds, and no save waits behind it.
    pub(super) pi_models_sender: Sender<super::pi_models::PiModelsRead>,
    pub(super) pi_models_receiver: Receiver<super::pi_models::PiModelsRead>,
    pub(super) pi_models_pending: bool,
    pub(super) paste_sender: Sender<ClipboardPaste>,
    pub(super) paste_receiver: Receiver<ClipboardPaste>,
    pub(super) file_drop_sender: SyncSender<FileDropTransfer>,
    pub(super) file_drop_receiver: Receiver<FileDropTransfer>,
}

pub(crate) struct Mutator {
    pub(super) readiness: super::readiness::FrontendReadiness,
    pub(crate) wheel_scroll: seeddesk_ui::wheel_scroll::WheelScroll,
    /// Read-only subscriptions to this store's attention state. The windows
    /// elect one publisher without changing ownership of their chat hosts.
    pub(crate) attention_events: attention_events::AttentionEvents,
    /// The window's one subscription to `SDScheduler`'s status, from which
    /// every running gate's progress on screen is read.
    pub(crate) scheduler_feed: super::scheduler_feed::SchedulerFeed,
    /// Repo-shared setting (via settings file) to silence attention: while active, the attention
    /// sign renders struck through and subscribers are told nothing is waiting.
    pub(crate) attention_silence: AttentionSilence,
    /// When each chat waiting for its person began waiting, so that only a
    /// chat that stays waiting raises the sign and tells subscribers.
    pub(crate) attention_settling: AttentionSettling,
    /// The published settings file the shared choices were read out of, so a
    /// window can tell that nothing has changed without opening it again.
    pub(crate) shared_settings_revision: Option<SettingsRevision>,
    /// When to look for a shared setting another window changed.
    pub(crate) next_settings_poll: Instant,
    pub(crate) registry_state: RegistryState,
    pub(crate) seat_state: SeatState,
    pub(crate) output_state: OutputState,
    pub(crate) stall_monitor: FrameMonitor,
    pub(crate) shm: Shm,
    // Drop the Vulkan surface before the Wayland window it presents to.
    // Cancel mapping before the renderer and its device are dropped.
    pub(crate) pending_gpu_frame: Option<super::render::PendingGpuFrame>,
    pub(crate) gpu_frame_incarnation: String,
    pub(crate) gpu_skip_revision: Option<u64>,
    #[cfg(test)]
    pub(crate) injected_gpu_readback: Option<crate::gpu::test_readback::Source>,
    pub(crate) gpu: crate::gpu::RendererSlot,
    pub(crate) retired_gpu: Option<crate::gpu::RetiredRenderer>,
    #[cfg(test)]
    pub(crate) injected_gpu_retirement: Option<crate::gpu::RetiredRenderer>,
    pub(crate) window: Window,
    /// The entries this window contributes to the desktop's menu for it. The
    /// desktop composes and draws that menu; this window only says what it
    /// would like offered there and is told which of it was picked.
    pub(crate) window_menu: WindowMenu,
    /// The set last committed, so the question this window asks itself every
    /// turn costs a comparison and a redeclaration that would change nothing
    /// sends nothing.
    pub(crate) declared_window_menu: Vec<&'static str>,
    /// Withholds a "Point at..." press from the desktop so other programs' menus stay open and
    /// focus stays put; older brokers without press triggers fall back to ordinary click.
    pub(crate) point_trigger: Option<PressTrigger>,
    /// The rectangle last declared for it, so a frame that leaves the control
    /// where it was sends nothing.
    pub(crate) declared_point_trigger: Option<Area>,
    /// Tells the desktop to protect the outputs showing a decision card.
    pub(crate) host_card: Option<HostCard>,
    /// The last submitted buffer, including on a desktop without host cards.
    pub(crate) declared_host_card: bool,
    /// Set by that buffer's frame callback and cleared on a change of scope.
    pub(crate) presented_host_card: bool,
    pub(super) submitted_header: Option<Box<super::consent::HeaderDecisions>>,
    pub(super) header_presented: bool,
    pub(super) submitted_review:
        Option<Box<crate::quarantine::ApproveExternalAssetRepoCommitRequest>>,
    /// Starts desktop-wide source-aware picks requested by the Point at…
    /// control. The provider and active pick are separate objects: this
    /// window can answer inspection queries even when another window asked.
    pub(crate) widget_inspector_manager: WidgetInspectorManager,
    pub(crate) _widget_inspector: WidgetInspector,
    pub(crate) application_performance: Option<ApplicationPerformanceRecorder>,
    pub(super) selection_performance: super::selection_performance::SelectionPerformance,
    /// Optimistic VM decisions (at most one per chat) awaiting confirmation in chat statuses, shown
    /// by the header's VM control between press and the answering snapshot.
    pub(crate) vm_control_decisions: Vec<VmControlDecision>,
    /// The press widening a chat's coordinator setting this window is still
    /// carrying, from the press until the chat's host answers. The Settings
    /// card marks the control it was taken on with it.
    pub(crate) coordinator_press: Option<CoordinatorPress>,
    /// Consent cannot be granted from state that arrived between input
    /// dispatch and painting. A card becomes presented only when the
    /// compositor returns the frame callback for the commit that drew it.
    pub(crate) submitted_diagnostic_consent: Option<DiagnosticConsentIdentity>,
    pub(crate) submitted_window_control: Option<(String, u64, bool, u64)>,
    pub(crate) window_control_ready_at: Option<Instant>,
    pub(crate) presented_window_control: Option<(String, u64, bool, u64)>,
    pub(crate) window_control_open: bool,
    pub(crate) next_window_control_token: u64,
    pub(crate) presented_diagnostic_consent: Option<DiagnosticConsentIdentity>,
    pub(crate) submitted_soak_consent: Option<SoakConsentIdentity>,
    pub(crate) presented_soak_consent: Option<SoakConsentIdentity>,
    /// The prepare-chat card this window last drew, and the one the desktop
    /// has since shown. Only a card that has been on screen may be answered
    /// with a press.
    pub(crate) submitted_prepared_chat_consent: Option<PreparedChatConsentIdentity>,
    pub(crate) presented_prepared_chat_consent: Option<PreparedChatConsentIdentity>,
    pub(crate) prepared_chat_body_scroll: Option<(PreparedChatConsentIdentity, i32)>,
    #[cfg(test)]
    pub(crate) message_review_observer:
        Option<crate::events::mpsc::SyncSender<MessageReviewRequest>>,
    /// The sign-off card this window last drew, and the one the desktop has
    /// since shown, each held by the digest that card covers. Only a card
    /// that has been on screen may be answered with a press.
    pub(crate) submitted_flake_sign_off: Option<String>,
    pub(crate) presented_flake_sign_off: Option<String>,
    pub(crate) question_upper_scroll: i32,
    pub(crate) content_surface_scroll: i32,
    pub(crate) question_moved_owner: Option<String>,
    pub(crate) question_moved: std::cell::RefCell<
        seeddesk_ui::moved_controls::MovedControls<ClickTarget, Area, Option<String>>,
    >,
    pub(crate) question_presentation: super::questions::QuestionPresentation,
    pub(crate) question_footer_scroll: super::questions::QuestionFooterScroll,
    /// Unanswered question cards (at most one open over a chat's message field at a time);
    /// closed-away cards are retained to preserve draft answers.
    pub(crate) question_panels: Vec<super::questions::QuestionPanel>,
    /// The open card's layout, kept for as long as nothing it is measured
    /// from changes: every transcript measurement asks how tall it is.
    pub(crate) question_sheet_cache:
        std::cell::RefCell<Option<(String, std::rc::Rc<super::questions::QuestionSheet>)>>,
    /// The answer each chat's attachment in flight was asked for, while one
    /// was asked for with a question card open. A chat stages one attachment
    /// at a time, so this is that one's destination.
    pub(crate) question_attachments: BTreeMap<String, super::questions::QuestionAttachment>,
    /// The question summary this window last reported. The host writes the
    /// durable book before the polled snapshot carries it here, so what this
    /// window can see is its own fact and is reported when it changes.
    pub(crate) questions_observed: Option<String>,
    pub(crate) widget_pick: Option<WidgetPick>,
    /// The parts of a long selection that have arrived so far. One Wayland
    /// message carries a few kilobytes and a hierarchy can be longer, so the
    /// desktop sends the earlier parts first.
    pub(crate) widget_pick_parts: String,
    /// Shared-memory pool for window buffers; wrapped in `RefCell` so drawing can rasterize into
    /// the compositor buffer while the view borrows the rest of the window.
    pub(crate) pool: RefCell<SlotPool>,
    /// Approximate high-water bytes retained by the monotonic SCTK pool.
    /// Once all old buffers are released, a large-to-small resize can replace
    /// the pool instead of keeping its largest mapping forever.
    pub(crate) pool_high_water: usize,
    /// Older generations kept only while the compositor still owns a buffer
    /// from them. This permits replacing a churned monotonic pool without
    /// freeing storage under a displayed wl_buffer.
    pub(crate) retired_pools: Vec<RetiredBufferPool>,
    /// Capped at 3 buffers (displayed, queued frame, next draw) so a compositor withholding
    /// releases applies backpressure instead of growing shared memory.
    pub(crate) buffers: Vec<MutatorBuffer>,
    #[cfg(test)]
    pub(crate) record_trusted_mask: bool,
    #[cfg(test)]
    pub(crate) last_presented_trusted_mask: Option<(u32, u32, Vec<u8>)>,
    /// Every drawing call the last frame made, which is what tells the next
    /// one which regions it has to paint again.
    pub(crate) plan: FramePlan,
    /// The storage the next plan is recorded into: the two swap every frame,
    /// so planning a frame allocates nothing.
    pub(crate) spare_plan: FramePlan,
    pub(crate) key_ring: Option<KeyRing>,
    /// The window's presence on the accessibility bus, for the main window
    /// of a session with a login bus.
    pub(crate) screen_reader: Option<ScreenReader>,
    /// The window's logical size, which is what every layout measurement in
    /// this window is written in.
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// Compositor-reported device-to-logical pixel scale; frames render at full device resolution
    /// rather than stretching a logical-resolution buffer.
    pub(crate) scale: f32,
    /// Says how much logical room the device-resolution buffer fills.
    pub(crate) viewport: WpViewport,
    /// Carries the exact scale of the display the window is on. Keeping it
    /// alive is what keeps those reports coming.
    pub(crate) _fractional_scale: WpFractionalScaleV1,
    pub(crate) first_configure: bool,
    /// Shared invalidation and callback pacing. Agent streams and pointer
    /// bursts may invalidate much faster than the display presents; one
    /// outstanding callback collapses all of that into the next visible frame.
    pub(crate) frames: FrameScheduler,
    pub(super) next_frame_receipt: u64,
    pub(super) pending_frame_receipt: Option<u64>,
    /// The most recent framebuffer/pool failure, retained only to keep a
    /// persistent fault from filling the journal on every streamed update.
    pub(crate) last_render_error: Option<String>,
    /// Compositor-confirmed maximized state; the title bar's middle control follows this rather
    /// than requested state so it never reflects an ungranted maximize.
    pub(crate) maximized: bool,
    pub(crate) keyboard: Option<wl_keyboard::WlKeyboard>,
    pub(crate) pointer: Option<wl_pointer::WlPointer>,
    pub(super) touch: super::touch::Input,
    /// Where a cursor is asked for by name. The desktop draws every pointer
    /// on screen itself, so this window says what the thing under the pointer
    /// is rather than handing over a picture of it.
    pub(crate) cursor_shape_manager: CursorShapeManager,
    /// The naming end of the pointer above, which lives exactly as long as
    /// that pointer does.
    pub(crate) cursor_shape: Option<WpCursorShapeDeviceV1>,
    /// The serial of the enter that put the pointer in this window. A name is
    /// only honoured against the serial the desktop's own enter carried, and
    /// there is nothing to name at all while the pointer is somewhere else.
    pub(crate) pointer_enter_serial: Option<u32>,
    /// Cached active cursor shape to avoid redundant requests; cleared on pointer leave because the
    /// compositor drops it and re-entry must re-send it.
    pub(crate) standing_cursor: Option<Shape>,
    pub(crate) shown_text: super::shown_text::WindowText,
    pub(crate) keyboard_focus: bool,
    pub(crate) text_input: seeddesk_protocol_clients::text_input::TextInput,
    pub(super) composition: super::international::CompositionState,
    pub(crate) modifiers: Modifiers,
    pub(crate) exit: bool,
    pub(crate) font: Font,
    /// A separate read-only viewer of one chat's guest, while this process was
    /// launched by the main Mutator's Watch VM control. It owns no chat
    /// behavior and carries only the capability needed to ask for pictures.
    pub(crate) vm_screen_window: Option<VmScreenWindow>,
    pub(crate) executables: AgentExecutables,
    pub(crate) project_root: PathBuf,
    /// The repository's durable chat-history store, shared with every other
    /// Mutator window and surviving all of them.
    pub(crate) chat_store: ChatStore,
    /// Capability to the stable guardian's per-chat process registry. A VM
    /// viewer has none because it never owns or mutates chats.
    pub(crate) guardian_hosts: Option<Arc<GuardianHostClient>>,
    /// Bounded off-thread executors and the one-in-flight bookkeeping tied to them.
    pub(super) workers: FrontendWorkers,
    pub(crate) draft_checkpoint: DurableFrontendDraftFile,
    pub(super) draft_recovery_unreadable: bool,
    pub(super) draft_ownership_ready: bool,
    pub(super) draft_ownership_attempted_fingerprint:
        Option<super::operations::FrontendDraftFingerprint>,
    pub(super) wishlist_ownership_attempted_revision: u64,
    pub(super) draft_projection_fingerprint: Option<super::operations::FrontendDraftFingerprint>,
    pub(super) draft_directory_fenced: bool,
    pub(crate) draft_checkpoint_pending: bool,
    pub(crate) next_draft_retry: Instant,
    pub(crate) restored_drafts: BTreeMap<String, RestoredChatDraft>,
    pub(crate) restored_draft_notices: BTreeMap<String, Notice>,
    pub(super) restored_broadcast_notice: Option<Notice>,
    /// Selected chat ID from a crashed frontend; kept separate from `active_chat` until sliced chat
    /// discovery loads that exact row so empty early polls never erase or guess it.
    pub(crate) restored_active_chat: Option<String>,
    pub(crate) staged_attachments: VecDeque<(PreparedAttachment, Option<DrawnPicture>)>,
    pub(crate) abandoned_attachments: VecDeque<PreparedAttachment>,
    pub(crate) deferred_attachment_stages: VecDeque<AttachmentStageReference>,
    pub(crate) pending_attachment_chats: BTreeSet<String>,
    /// Shared Mutator settings for this repository, including VM capacity and
    /// the extra read-only directories every chat sandbox mounts.
    pub(crate) settings_store: MutatorSettingsStore,
    /// Reusable first messages shared by every Mutator window of this
    /// repository. They live outside ordinary settings so an older preview
    /// rewriting the settings it understands cannot erase them.
    pub(crate) template_store: ChatTemplateStore,
    pub(crate) templates: Vec<ChatTemplate>,
    /// The last shared-store problem this window has not followed with a
    /// successful complete read. The chooser repeats it after the notice band
    /// is dismissed, instead of presenting a failed load as an empty catalog.
    pub(crate) template_store_error: Option<crate::frontend::notice::Notice>,
    pub(crate) template_store_revision: Option<ChatTemplateRevision>,
    pub(crate) template_store_retry: bool,
    pub(crate) next_template_poll: Instant,
    /// Pending template ID and due time for debounced saving; flushes the window's current copy in
    /// `templates` so typing bursts coalesce into one write.
    pub(crate) template_message_save: Option<(String, Instant)>,
    pub(crate) unsaved_template_messages: BTreeMap<String, UnsavedTemplateMessage>,
    pub(crate) next_shared_poll: Option<Instant>,
    /// Requested chats (ID -> probe deadline) whose transcript path is derived from the request;
    /// direct per-turn path probing surfaces them immediately, avoiding multi-second sliced catalog
    /// traversal.
    pub(crate) awaited_chats: BTreeMap<String, Instant>,
    /// External chat-open request (e.g. from the dependency-update warning) with its wait deadline;
    /// selects the chat as soon as its row appears in the sidebar.
    pub(crate) requested_chat_selection: Option<(String, Instant)>,
    /// Whether that request is a click of this window's on a chat still being
    /// prepared, which a later choice of another chat replaces.
    pub(crate) requested_chat_selection_by_click: bool,
    /// Stored chat logs that failed to load, each already reported once.
    /// Discovery skips them instead of re-reporting every poll.
    pub(crate) unreadable_chat_logs: BTreeSet<String>,
    /// A shared chat whose valid partial record has outgrown the ordinary
    /// polling slice. It temporarily gets the speculative-byte allowance to
    /// itself until the newline arrives; other tails are losslessly rewound.
    pub(crate) shared_tail_reservation: Option<String>,
    /// Active full-transcript restore and FIFO queue; serialized to one in-flight read at a time so
    /// multi-MB worker reads do not starve Wayland UI responsiveness.
    pub(crate) transcript_restore: Option<PendingTranscriptRestore>,
    pub(crate) transcript_restore_queue: VecDeque<String>,
    /// Chats whose host state another process just changed, in a fair queue.
    /// A pending snapshot stays in the queue until it answers, so an
    /// older in-flight read can never spend the notice for the newer state.
    pub(crate) noticed_host_probes: VecDeque<String>,
    pub(crate) chat_discovery_cursor: Option<String>,
    pub(crate) chat_catalog_pass: ChatCatalogPass,
    /// Active chats left by an earlier frontend of this same guardian. Chat
    /// discovery is already sliced; recovery consumes this queue one at a
    /// time so a large roster never launches in one Wayland turn.
    pub(crate) guardian_recovery_queue: VecDeque<String>,
    /// Durable active chats with one guardian exchange currently in flight.
    /// A result releases the identity for its next bounded health check; a
    /// failure is separately damped by `guardian_recovery_backoff`.
    pub(crate) guardian_recovery_attempted: BTreeSet<String>,
    /// Per-chat restart damping. A crashing provider must not turn the
    /// guardian into a tight process-spawn loop, while a host that remains
    /// healthy long enough gets a clean retry budget again.
    pub(crate) guardian_recovery_backoff: BTreeMap<String, GuardianRecoveryBackoff>,
    pub(crate) chats: super::chat_collection::ChatCollection,
    pub(crate) active_chat: Option<usize>,
    /// Multi-chat selection and Shift-range anchor; while >1 chat is selected, `active_chat` is
    /// `None`, selected chats display side by side, and input writes to all.
    pub(crate) chat_selection: ChatSelection,
    /// Shared composer state used during multi-chat selection; kept separate so each chat retains
    /// its own unsent draft for when it is opened alone again.
    pub(crate) broadcast: Chat,
    pub(super) broadcast_attempt: Option<super::broadcast::BroadcastAttempt>,
    pub(crate) archive_open: bool,
    /// Whether the open Archive view further limits its list to chats whose
    /// linked checkout still exists. The compact `! only` control in that
    /// same row toggles it.
    pub(crate) archive_workspaces_only: bool,
    pub(crate) manager_open: bool,
    pub(crate) manager_scroll: usize,
    /// The release the dependency approval card is scrolled to, and the
    /// commit it asks about: another question starts at its first release.
    pub(crate) dependency_scroll: Option<(String, usize)>,
    pub(crate) manager_detail: Option<ManagerEntryDetail>,
    pub(crate) settings_open: bool,
    pub(crate) settings: SettingsPanel,
    pub(crate) backup: BackupWork,
    pub(crate) merge_manager: MergeManagerAdapter,
    pub(crate) merge_manager_model: MergeManagerModel,
    /// In-flight conflict operations mapped to their proposal ID to keep paint loops from
    /// re-dispatching them; pruned on status change so leaving `Conflict` without resolving
    /// notifies the chat.
    pub(crate) dispatched_proposal_conflicts: BTreeMap<String, String>,
    /// Cooldown map for conflict handoffs refused by a busy merge slot, preventing every paint loop
    /// from retrying and re-reporting the refusal.
    pub(crate) deferred_proposal_conflicts: BTreeMap<String, Instant>,
    pub(crate) merge_repair_driver: MergeRepairDriver,
    pub(crate) conflict_hand_back_driver: ConflictHandBackDriver,
    /// Deadline holding off duplicate manager snapshot requests while one is in flight; must expire
    /// so a dropped fetch cannot block future snapshots forever.
    pub(crate) workspace_cleanup_snapshot_hold: Option<Instant>,
    /// The last cleanup failure reported for each chat. A persistent damaged
    /// checkout must not fill diagnostics or replace the notice every second.
    pub(crate) workspace_cleanup_failures: BTreeMap<String, String>,
    pub(crate) pending_workspace_cleanups: BTreeSet<String>,
    pub(crate) workspace_cleanup_inputs: BTreeMap<String, WorkspaceCleanupInputs>,
    pub(crate) workspace_cleanup_cursor: usize,
    /// The repository's published subscription usage, shared with every other
    /// Mutator window and read by exactly one of them.
    pub(crate) usage_store: UsageStore,
    pub(crate) codex_warning: Option<String>,
    pub(crate) usage_polling: UsagePolling,
    /// When this window next offers to take the reading duty over, which it
    /// succeeds at exactly once the window holding it is gone.
    pub(crate) next_usage_claim: Instant,
    pub(crate) next_usage_refresh: Instant,
    /// Last read usage snapshot and account rosters, retained so window resize
    /// and elapsed wall-clock countdowns/stale transitions re-derive the panel
    /// in memory without polling the disk.
    pub(crate) usage_cache: Option<(
        UsageReading,
        Vec<(crate::AccountProvider, crate::ProviderAccounts)>,
    )>,
    /// Next periodic in-memory usage row refresh while the usage panel is
    /// visible, so relative reset countdowns, stale badges and security model offers
    /// advance even when no provider file changes on disk.
    pub(crate) next_usage_clock_refresh: Option<Instant>,
    pub(crate) usage: Vec<UsageRow>,
    pub(crate) workspace_space: Option<WorkspaceSpaceWarning>,
    pub(crate) next_workspace_refresh: Instant,
    /// Next merge-manager poll for a running gate's live job status and estimated finish.
    pub(crate) next_gate_progress_refresh: Instant,
    /// First catalog entry considered after the open and on-screen chats.
    /// Hidden and archived entries therefore still converge without being
    /// allowed to delay what the reader can currently see.
    pub(crate) chat_storage_cursor: usize,
    /// The catalog scan which looks for a due entry is paced independently
    /// of rendering. A large, entirely current chat list therefore costs no
    /// per-frame allocation or walk.
    pub(crate) next_chat_storage_schedule: Instant,
    pub(crate) next_chat_id: u64,
    /// The displayed divider, clamped to the room this window has now.
    pub(crate) sidebar_width: i32,
    /// The person's last divider choice, restored when room returns.
    pub(crate) preferred_sidebar_width: i32,
    /// Minimum row floor for every chat's message field (1 = no floor, clamped to window room);
    /// grows for longer drafts, and only dragging the top edge moves it.
    pub(crate) dragged_field_rows: i32,
    pub(crate) sidebar_first_visible: usize,
    pub(super) deferred_chat_arrangement: bool,
    /// The working list took a chat back while a chat row was held, so its
    /// order is stored once that press ends.
    pub(super) deferred_chat_order_store: bool,
    pub(crate) picker: Option<PickerChoice>,
    /// The chat models Pi lists, for the picker and the Settings card of a chat
    /// Pi has not started in. Kept for the window's life and read again in the
    /// background whenever one of the two opens.
    pub(crate) pi_models: crate::PiModelListing,
    /// The Pi model chosen in the standing picker, or `None` for Pi's own
    /// default. It goes with the picker: no later chat takes it over.
    pub(crate) picker_pi_model: Option<crate::ChatHostPiModelWire>,
    /// The list open under the picker's Pi model field.
    pub(crate) picker_pi_model_list: Option<crate::PiModelListState>,
    /// Whether Tab last went to that field (`picker_pi_field_focused`).
    pub(super) picker_pi_field_focus: bool,
    /// The security models every model chooser in this window offers, held
    /// still while one of them is in use (`frontend::security_models`).
    pub(crate) security_offer: crate::SecurityOffer,
    /// The chat the picker will duplicate, or `None` when it creates a blank
    /// chat from canonical HEAD as before.
    pub(crate) duplicate_source: Option<String>,
    /// Chat whose prepared opening the picker adds a model to, or `None` for a new chat; held by
    /// identity rather than index because the list can move while the card is up.
    pub(crate) fleet_target: Option<String>,
    /// Whether the picker chooses the model the Flake hunt repairs with,
    /// rather than one to start a chat on.
    pub(crate) flake_hunt_picker: bool,
    /// New App form carried by the open picker (`None` for ordinary chats). While set, picking a
    /// model only highlights it; the chat starts on form submission so a half-filled form is never
    /// launched.
    pub(crate) new_app: Option<NewAppForm>,
    pub(crate) wishlist: Option<crate::WishlistPanel>,
    pub(super) wishlist_comment_drafts: BTreeMap<String, WishlistCommentDraft>,
    pub(super) wishlist_draft_revision: u64,
    pub(super) wishlist_saved_revision: u64,
    pub(super) wishlist_recovery_unreadable: bool,
    /// The rows a wishlist press opened while its chat is saved. They are not
    /// provisional New Chat rows: a replaced window checkpoints none of them as
    /// one, because the entry itself records the chat its next press finishes.
    pub(super) wishlist_rows: BTreeSet<String>,
    pub(crate) wishlist_request_tokens: std::rc::Rc<std::cell::Cell<u64>>,
    pub(crate) flake_hunt: Option<crate::FlakeHuntPanel>,
    /// What this window last read of the flake hunt, whether or not its panel
    /// is open: the sidebar row and the automation read it.
    pub(crate) flake_hunt_view: Option<crate::flake_hunt::HuntView>,
    pub(crate) flake_hunt_automation: super::flake_hunt::FlakeHuntAutomation,
    pub(crate) release_gate_open: bool,
    pub(crate) release_gate: super::release_gate::ReleaseGateState,
    /// Chosen reading order for the wishlist; stored on the window rather than the panel because
    /// the panel is rebuilt as a fresh snapshot on each open.
    pub(crate) wishlist_order: crate::WishlistOrder,
    /// Last confirmed Test Worker Pool scheduler metadata in list order, inheriting better class
    /// from waiting chats (even for unlisted chats) and carrying the coordinator root's placement
    /// for tree members.
    pub(super) scheduler_publications: super::metadata_publication::PublicationBook,
    /// The ring links this window found among the chats' waits and has not
    /// yet seen every waiting chat of woken from.
    pub(crate) waiting_rings: crate::wait_graph::WaitingRings,
    /// Since when each listed chat's agent has stood at rest with nothing of
    /// its work on its way to land, which tells the chats waiting for one
    /// that stood so long enough that it cannot land without someone acting.
    pub(crate) agents_at_rest: crate::wait_graph::AgentsAtRest,
    pub(crate) question_plan: crate::question_routing::QuestionRoutingPlan,
    /// The children of coordinator chats this window started or archived
    /// (`Mutator::follow_children`).
    pub(crate) child_follower: ChildFollower,
    pub(crate) terminal_start_follower: TerminalStartFollower,
    pub(crate) review_pr: Option<super::quarantine::ReviewPrDialog>,
    pub(crate) review_pr_worker: super::quarantine::ReviewPrWorker,
    /// The review chats this window still owes their opening.
    pub(crate) quarantine_starts: super::quarantine::QuarantineStarts,
    /// Whether each Quarantine chat's fact sheet details are open in this
    /// window, and how far they are scrolled. A view, never recorded.
    pub(crate) quarantine_details: BTreeMap<String, super::quarantine::QuarantineDetailsView>,
    /// Ephemeral per-bundle view of the last External repository review approval press so both
    /// lenses agree; never recorded (the approval itself lives in the repository list and approvals
    /// file).
    pub(crate) quarantine_approvals: BTreeMap<String, super::quarantine::QuarantineApprovalState>,
    pub(crate) quarantine_card_cache:
        std::cell::RefCell<Option<super::quarantine::QuarantineCardCache>>,
    /// The coordinators' children this window has placed under their
    /// coordinator (`Mutator::place_new_children`), each once.
    pub(crate) placed_children: BTreeSet<String>,
    /// Until when a host this window started for questions between chats is
    /// not asked for again, so one that fails to start is not started on
    /// every frame.
    pub(crate) question_host_starts: BTreeMap<String, Instant>,
    /// The chats whose host this window tried to start for questions between
    /// chats and could not, until a host of theirs answers: the questions
    /// they hold are passed on for them, because nothing runs their agent.
    pub(crate) question_hosts_unstartable: BTreeSet<String>,
    pub(crate) wishlist_picker_entry: Option<String>,
    pub(crate) test_jobs: super::test_jobs::TestJobsSlot,
    pub(crate) test_jobs_layout_cache: super::test_jobs::TestJobsLayoutCache,
    /// Shared file-stamp cache for declared job definitions and CSV history,
    /// kept across close/reopen so Test Jobs never re-parses unchanged files.
    pub(crate) test_jobs_read_cache: std::sync::Arc<crate::test_jobs::ReadCache>,
    /// Last live snapshot observed while Test Jobs was open, kept across
    /// close/reopen so reopening shows data immediately while refreshing.
    pub(crate) test_jobs_last_snapshot: Option<crate::test_jobs::Snapshot>,
    pub(crate) test_jobs_health: Vec<&'static str>,
    pub(crate) next_test_jobs_refresh: Instant,
    /// The Servers page's reading under way, on a thread of its own.
    /// It carries how many of the person's edits had started when it began,
    /// which tells it from a reading an edit has since made old.
    pub(crate) servers_read:
        Option<crate::events::mpsc::Receiver<(u64, crate::gate_runners::ServersReading)>>,
    pub(crate) next_servers_read: Instant,
    /// Which order this window's overview lists the declared jobs in, kept
    /// across closing and opening it again.
    pub(crate) test_jobs_order: crate::TestJobsOrder,
    pub(crate) test_jobs_tab: crate::TestJobsTab,
    pub(crate) test_jobs_file_order: crate::FileOrder,
    pub(crate) template_dialog: Option<TemplateDialog>,
    pub(crate) keep_going_dialog: Option<super::keep_going::KeepGoingDialog>,
    pub(crate) changed_files: Option<ChangedFilesPanel>,
    pub(crate) flake_gate_panel: Option<FlakeGatePanel>,
    pub(crate) plan_view: Option<crate::PlanViewPanel>,
    /// The frozen sign-off card one press in that panel raised. It names the
    /// exact tests one press would settle, and stands until the person
    /// answers it.
    pub(crate) pending_flake_sign_off: Option<FlakeSignOffRequest>,
    pub(crate) flake_sign_off_scroll: Option<(String, i32)>,
    /// Whether the open chat's persistent app-size strip has raised its
    /// detail card. Conversation transitions and outside clicks put it away.
    pub(crate) candidate_advisory_open: bool,
    /// What holds a narrow header's panel of controls open.
    pub(crate) header_reveal: HeaderReveal,
    pub(crate) picture_viewer: Option<PictureViewer>,
    pub(super) picture_viewer_epoch: u64,
    /// The chat-row menu a secondary press opened, while one stands. It holds
    /// the whole window's presses until it is put away.
    pub(crate) chat_menu: Option<ChatMenu>,
    pub(crate) picture_menu: Option<PictureMenu>,
    /// Menu opened by secondary press on a mixed chat's model button; holds window presses until
    /// dismissed.
    pub(crate) handover_menu: Option<HandoverMenu>,
    /// The menu a secondary press on any other control opened, offering to
    /// copy the text that control showed, while one stands.
    pub(crate) text_menu: Option<crate::TextMenu>,
    pub(crate) usage_menu: Option<UsageMenu>,
    pub(crate) account_menu: Option<AccountMenu>,
    /// The chats a standing Settings card was opened for, by identity and
    /// sorted: the open chat, or every chat of a selection of several.
    pub(crate) chat_settings_menu: Option<Vec<String>>,
    pub(crate) chat_settings_scroll: i32,
    /// The list open under the standing Settings card's Pi model field.
    pub(crate) chat_settings_pi_model_list: Option<crate::PiModelListState>,
    /// The protected two-answer confirmation card standing over the window,
    /// while one does: either an archive confirmation or a path-write
    /// confirmation. Until it is answered nothing has been changed.
    pub(crate) window_question: Option<WindowQuestion>,
    /// The sidebar rename in progress, while one is. The keyboard belongs to
    /// its field until Enter keeps the typed name or Escape drops it.
    pub(crate) rename: Option<ChatRename>,
    /// The find bar over the open conversation, while one stands. It searches
    /// that one chat: opening another leaves it behind, exactly as the
    /// changed-file list of one worktree is left behind.
    pub(crate) find: Option<TranscriptFind>,
    /// The panel Ctrl+Shift+F opens over the content column, which searches
    /// every chat at once, archived ones included.
    pub(crate) chat_search: Option<crate::ChatSearchPanel>,
    /// The worker that holds every chat's messages for that panel. It
    /// outlives the panel for a while, so returning to a search after
    /// opening one of its results does not read the store again.
    pub(crate) chat_search_index: Option<super::chat_search::ChatSearchIndex>,
    /// What Ctrl+Shift+F opens the panel with once it was put away.
    pub(crate) chat_search_memory: super::chat_search::ChatSearchMemory,
    /// A search result the reader opened, until its chat is shown with the
    /// find bar standing on the match.
    pub(crate) find_jump: Option<super::chat_search::FindJump>,
    pub(crate) notice: Option<super::notice::Notice>,
    /// The first restart press changes the control into an explicit
    /// confirmation. The second starts one PolicyKit request, whose pending
    /// bit prevents another helper from being launched beside it.
    pub(crate) restart_confirmation: bool,
    pub(crate) restart_request_pending: bool,
    /// The canonical runtime build this window started for a confirmed
    /// restart, and when it started, so the header can say how long it has
    /// been running the way a chat's gate does.
    pub(crate) restart_build_started: Option<Instant>,
    /// When the header's restart-build clock is next redrawn. The build
    /// reports nothing while it runs, so this window ticks its own elapsed
    /// label rather than leaving a stopped clock on screen.
    pub(crate) restart_build_next_tick: Instant,
    /// What this window owes chats whose work a SeedDesk restart ended, read
    /// from the store as the window starts.
    pub(crate) restart_notices: RestartNotices,
    /// The request of a `sudo make run` this window wrote restart notices
    /// for, until the launch comes back having replaced nothing.
    pub(crate) launch_restart: Option<LaunchRestartArming>,
    /// This window's share of the lock that tells a launch from a terminal
    /// a Mutator window is running to answer it; held until the window ends.
    pub(crate) _window_presence: Option<MutatorWindowPresence>,
    /// The chats waiting out a provider limit that this window asked a host
    /// for, because nothing ran one.
    pub(crate) usage_wait_hosts: UsageWaitHosts,
    /// When the caret last moved. Its blink phase is measured from here, so
    /// typing always leaves the caret solid.
    pub(crate) caret_origin: Instant,
    /// The caret phase the currently drawn frame carries.
    pub(crate) caret_shown: bool,
    pub(crate) chat_row_card: super::chat_row_card::ChatRowCardDwell,
    /// The theme's reactions playing on chats' rows, and where every chat
    /// stood when the window last looked (`chat_reactions.rs`).
    pub(crate) chat_reactions: super::chat_reactions::ChatReactions,
    /// When this window started measuring the thinking indicator's bounce.
    /// One clock for the whole window, never restarted, so the dots keep the
    /// rhythm they had while chats are switched between.
    pub(crate) thinking_origin: Instant,
    /// Bounce step of the currently drawn frame (`None` when hidden); read by all conversation
    /// layout code so drawing and hit-testing agree on whether the bubble holds the band's bottom.
    pub(crate) thinking_step: Option<u64>,
    /// The key-repeat schedule SeedDesk announced, or `None` while it asks for
    /// no repetition at all.
    pub(crate) repeat_schedule: Option<RepeatSchedule>,
    /// The key currently held down, if holding it repeats what it did.
    pub(crate) held_key: Option<HeldKey>,
    /// The handle new Wayland objects — clipboard sources and devices — are
    /// created against outside the callbacks that would otherwise carry it.
    pub(crate) queue_handle: QueueHandle<Self>,
    pub(crate) data_device_manager: DataDeviceManagerState,
    /// The seat's data device, which selection ownership and offers live on,
    /// once SeedDesk has announced its seat.
    pub(crate) data_device: Option<DataDevice>,
    /// The chat under the accepted URI-list drag currently crossing the
    /// visible conversation, or `None` while the source is over a part of the
    /// window that cannot take a file.
    pub(crate) file_drop_target: Option<String>,
    /// The clipboard selection this window currently owns, with exactly what
    /// it serves to whoever pastes it.
    pub(crate) copy_source: Option<(CopyPasteSource, ClipboardSource)>,
    pub(crate) pending_picture_copy: Option<Arc<()>>,
    /// The serial of the newest input event, which taking the clipboard
    /// selection must cite.
    pub(crate) last_input_serial: u32,
    /// The seat whose keyboard or pointer delivered that event. An activation
    /// token request names the seat beside the serial.
    pub(crate) last_input_seat: Option<wl_seat::WlSeat>,
    /// The one-line selection swept out of the active chat's worktree path.
    /// It is frontend-only and is cleared when another chat becomes active,
    /// just like the heavier transcript selection released on that boundary.
    pub(crate) worktree_path_selection: Option<LineSelection>,
    /// The last worktree-link geometry published for VM aiming. Keep it while
    /// hidden, so revealing the same link writes nothing. Freed with the window.
    pub(crate) reported_worktree_link: Option<(String, Area)>,
    pub(crate) pointer_drag: Option<DragTarget>,
    /// Original chat ID order before the first drag reorder; restored if dragged into the
    /// conversation so drops there keep no intermediate move. `None` until the drag actually
    /// reorders.
    pub(crate) chat_drag_origin: Option<Vec<String>>,
    pub(crate) settling_chat_drop: Option<SettlingChatDrop>,
    pub(crate) buttons: ButtonInteraction<PressKey>,
    /// The last primary press that was not itself the second half of a double
    /// click, so that the press after it can be recognized as one.
    pub(crate) last_press: Option<PointerPress>,
    /// Where the pointer last was, while it is over this window. The chat
    /// row under it carries the hover control that archives or restores the
    /// chat, so the row is repainted when this crosses a row boundary.
    pub(crate) pointer_position: Option<(f64, f64)>,
    /// Coalesces Wayland pointer motion to the latest position per dispatch pass; drained before
    /// any non-motion pointer or key event to preserve input ordering.
    pub(crate) pending_pointer_motion: LatestValue<(f64, f64)>,
    /// The one hit-test result drawing and cursor selection consume until
    /// application state or the pointer changes.
    pub(crate) hovered: HoverMarks,
    /// The open chat's plan card while a hit test, a hover or a pass of
    /// painting holds it, so each builds it once ([`Mutator::hold_plan_card`]).
    pub(crate) plan_card_hold: super::plan_card::PlanCardHold,
    /// True during screen-reader-only frame planning; freezes caret and thinking-indicator motion
    /// so animation-only changes do not re-describe the window.
    pub(crate) reader_planning: std::cell::Cell<bool>,
    /// Frame revision when only the thinking indicator advanced; while unchanged, renders the next
    /// step into [`Mutator::retained_gpu_scene`] instead of walking the full window.
    pub(crate) thinking_restep: Option<u64>,
    pub(crate) thinking_whole_frame_at: Option<std::time::Instant>,
    /// The frame revision and moment the chats' attention was last observed
    /// at, and when the next chat it watches finishes settling
    /// ([`Mutator::settle_attention_if_changed`]).
    pub(crate) attention_observed: Option<(u64, std::time::Instant)>,
    pub(crate) attention_due: Option<std::time::Instant>,
    /// The last frame the graphics card drew, kept while it shows exactly
    /// one thinking indicator, with the buffer size and scale it was drawn at.
    pub(crate) retained_gpu_scene: Option<(crate::ui::paint::gpu_scene::Scene, (i32, i32, u32))>,
    /// The open whole plan's text, layout and matches, kept while what they
    /// were made from stands ([`Mutator::plan_view_model`]).
    pub(crate) plan_view_cache: std::cell::RefCell<super::plan_view::PlanViewCache>,
    /// Chat identities with one clipboard pipe already being read. The empty
    /// identity represents the Settings path field.
    pub(crate) pending_pastes: BTreeSet<String>,
    /// Chats with one accepted URI list still being read. Publication is
    /// tracked separately by `pending_attachment_chats` after the path lands.
    pub(crate) pending_file_drops: BTreeSet<String>,
    /// The files of each chat's newest drop not attached yet. The chat stays
    /// in `pending_attachment_chats` until the last of them is.
    pub(crate) dropped_files: BTreeMap<String, DroppedFiles>,
    /// Auxiliary review/VM-viewer child processes kept solely to reap exits; dropping this window
    /// intentionally leaves open children running.
    pub(crate) auxiliary_children: Vec<Child>,
    /// The desktop's activation global, when it offers one. A separate window
    /// of this application redeems a token issued through it for the press
    /// that asked for the window, which is what opens that window in front.
    pub(crate) activation: Option<ActivationState>,
    pub(crate) pending_auxiliary_windows: Vec<PendingAuxiliaryWindow>,
    pub(crate) pending_web_addresses: Vec<PendingWebAddress>,
    /// Names the next token request, separate window or web address alike.
    pub(crate) next_activation_request: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DragTarget {
    MessageField(FieldSweep),
    NewAppField {
        field: NewAppField,
        sweep: FieldSweep,
    },
    /// A sweep across the open conversation, carrying the word a double
    /// click selected when one started it.
    Transcript(Option<LineSelection>),
    SettingsMountPaths,
    /// A sweep across the open chat's worktree path. A release with no swept
    /// character remains the ordinary click that opens the directory.
    WorktreePath,

    /// The CPU-target slider, carrying the previous default or explicit
    /// choice so a failed save restores exactly what was shown.
    SettingsCpuTarget {
        restore: Option<u8>,
    },
    ManagerEntryText,
    WishlistText,
    /// A sweep across the changed-file card's own text, carrying the row the
    /// press landed on: a press let go without having selected a character is
    /// the click that opens that row.
    ChangedFilesText(Option<usize>),
    /// A sweep across the plan card's text, carrying the row the press
    /// landed on: a press let go without having selected a character is the
    /// click on that row.
    PlanCardText(Option<crate::PlanCardPress>),
    PlanViewText,
    /// A sweep across an open question card's own text, carrying the choice
    /// the press landed on: a press let go over that choice without having
    /// selected a character is the click that picks it.
    QuestionText(Option<usize>),
    TemplateMessage(FieldSweep),
    KeepGoingGoal(FieldSweep),
    ChatRow(ChatDrag),
    Scrollbar(ScrollbarDrag),
    TitleBar(TitleBarPress),
    /// A sweep across any other text the window shows, by its one text
    /// selection (`shown_text.rs`).
    ShownText,
    SidebarDivider(SidebarDividerDrag),
    MessageFieldEdge(MessageFieldEdgeDrag),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MessageFieldEdgeDrag {
    /// Pixels between the edge and the press that took it, downwards, so the
    /// edge keeps the grip it was picked up by instead of jumping under the
    /// pointer the moment it moves.
    pub(crate) grab: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SidebarDividerDrag {
    /// Pixels between the divider and the press that took it, so the line
    /// keeps the grip it was picked up by instead of jumping under the
    /// pointer the moment it moves.
    pub(crate) grab: f64,
}

/// True when hovered (`reached` via hit test so cards/menus above still intercept) or actively
/// dragged, even past column clamp limits.
pub(crate) fn sidebar_divider_is_taken(reached: bool, drag: Option<DragTarget>) -> bool {
    reached || matches!(drag, Some(DragTarget::SidebarDivider(_)))
}

pub(crate) fn message_field_edge_is_taken(reached: bool, drag: Option<DragTarget>) -> bool {
    reached || matches!(drag, Some(DragTarget::MessageFieldEdge(_)))
}

/// Supplies only semantic cursor names (divider/edge drags override what is underneath); the
/// compositor renders theme and scale consistently across windows.
pub(super) const fn named_cursor(
    button: PointerIcon,
    divider_taken: bool,
    field_edge_taken: bool,
    text: bool,
) -> Shape {
    if divider_taken {
        Shape::EwResize
    } else if field_edge_taken {
        Shape::NsResize
    } else {
        match button {
            PointerIcon::Default if text => Shape::Text,
            PointerIcon::Default => Shape::Default,
            PointerIcon::Hand => Shape::Pointer,
        }
    }
}

/// Anchor word from a double-click, kept for the drag's lifetime so extending or wobbling selects
/// by whole words without shrinking the initial word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SweptWord {
    pub(super) start: usize,
    pub(super) end: usize,
}

impl SweptWord {
    pub(super) fn range(self) -> Range<usize> {
        self.start..self.end
    }
}

/// Vertical tolerance keeping slight click motion on the pressed row; without it, clicking near an
/// empty row's edge selects the newline for replacement.
const FIELD_ROW_WOBBLE: f64 = crate::DOUBLE_CLICK_DISTANCE;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FieldSweep {
    pub(super) pressed: (f64, f64),
    pub(super) word: Option<SweptWord>,
}

impl FieldSweep {
    pub(super) fn reached(self, position: (f64, f64)) -> (f64, f64) {
        if (position.1 - self.pressed.1).abs() <= FIELD_ROW_WOBBLE {
            (position.0, self.pressed.1)
        } else {
            position
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScrollbarDrag {
    pub(crate) band: ScrollBand,
    /// Pixels between the thumb's start and the press that took it, along the
    /// scroll axis, so the thumb keeps the grip it was picked up by while it
    /// travels.
    pub(crate) grip: f64,
}

/// Deferred title-bar press before drag threshold: starting an interactive move on press
/// immediately unmaximizes the window, breaking double-click.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TitleBarPress {
    /// The press's own serial, which the interactive move has to cite. The
    /// implicit grab it opened holds until the button is let go, so the serial
    /// is still the live one whenever the travel arrives.
    pub(super) serial: u32,
    pub(super) pressed: (f64, f64),
    pub(super) carried: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PointerPress {
    /// When the compositor timed the press, in milliseconds on the input clock
    /// it stamps every pointer event with.
    pub(crate) time: u32,
    pub(crate) position: (f64, f64),
    pub(crate) place: PressPlace,
}

/// Double-click target identity; two presses form a double click only when both land on the same
/// `PressPlace`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PressPlace {
    /// The title bar's own free space, which is not a click target at all:
    /// what a press there starts is the window's gesture.
    TitleBar,
    Target(Option<PressKey>),
}

/// Identifies rows of lists that change on their own by what they stand for rather than list index,
/// so concurrent list reordering under a held button never clicks the wrong one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PressKey {
    Target(ClickTarget),
    ChatRow(ChatRowPart, String),
    /// A Merge Manager entry, by its key.
    ManagerEvent(u64),
    /// Part of a search result, by its chat.
    SearchResult(String, SearchResultPart),
    /// A Release Gate control, by the check or the run it acts on. The
    /// action's own index is always zero here.
    ReleaseGate(crate::ReleaseGateAction, String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SearchResultPart {
    Heading,
    /// The row naming the chat's worktree ID or its title.
    Name,
    /// A quoted match, by its message and where in it the match begins.
    Quote(usize, usize),
    /// A bar of the strip, by the first message it stands for.
    Strip(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChatRowPart {
    Row,
    Archive,
    Unarchive,
}

impl PressKey {
    pub(crate) fn of(target: ClickTarget, chats: &super::chat_collection::ChatCollection) -> Self {
        let (part, index) = match target {
            ClickTarget::Chat(index) => (ChatRowPart::Row, index),
            ClickTarget::ArchiveChat(index) => (ChatRowPart::Archive, index),
            ClickTarget::UnarchiveChat(index) => (ChatRowPart::Unarchive, index),
            target => return Self::Target(target),
        };
        match chats.get(index) {
            Some(entry) => Self::ChatRow(part, entry.identity().to_owned()),
            None => Self::Target(target),
        }
    }

    pub(crate) fn target(
        &self,
        chats: &super::chat_collection::ChatCollection,
    ) -> Option<ClickTarget> {
        match self {
            Self::Target(target) => Some(*target),
            Self::ChatRow(part, identity) => {
                let index = chats.index_of(identity)?;
                Some(match part {
                    ChatRowPart::Row => ClickTarget::Chat(index),
                    ChatRowPart::Archive => ClickTarget::ArchiveChat(index),
                    ChatRowPart::Unarchive => ClickTarget::UnarchiveChat(index),
                })
            }
            // `Mutator::pressed_target` finds these in the lists they are in.
            Self::ManagerEvent(_) | Self::SearchResult(..) | Self::ReleaseGate(..) => None,
        }
    }
}

/// Post-drop glide animation state: the list stays drawn closed-up as of the drag's last frame
/// while only the dropped stack moves into `slot` before expanding.
#[derive(Clone, Debug)]
pub(crate) struct SettlingChatDrop {
    pub(super) view: CarriedChatsView,
    /// The pressed chat, by identity: a list that changed under the stack
    /// ends its glide at once rather than draw other chats in its place.
    pub(super) chat: String,
    pub(super) listed: usize,
    /// The window y of the slot the stack lands in.
    pub(super) slot: i32,
    pub(super) since: Instant,
}

/// Sidebar drag state: reorders over the sidebar (or links over the conversation, restoring
/// pre-drag order). Prepared-opening group chats reorder only within their group and otherwise
/// travel as an indivisible block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ChatDrag {
    /// The pressed chat's position in `chats`, which follows that chat as the
    /// drag moves it. The block is read out of the list whenever it is
    /// needed, so a release still clicks the row the press landed on.
    pub(super) index: usize,
    /// Whether the selected chats stood together when the drag began.
    /// Otherwise only the pressed chat's named group is carried, even if
    /// moving it brings the selected chats together later in the gesture.
    pub(super) carry_selection: bool,
    /// Row count of the carried block, fixed at pickup; the closed-up sidebar list collapses these
    /// into one row (`rows - 1` fewer).
    pub(super) rows: usize,
    /// How far below the stack's top the pointer holds it. A stack starts
    /// over the slot it was picked up from, which is under the pointer unless
    /// the list could not close up far enough above it (see `first_row`).
    pub(super) grab: f64,
    /// Where inside the pressed row the press landed: the grip the stack is
    /// held by once it is under the pointer, which is as small as `grab` ever
    /// becomes.
    pub(super) grip: f64,
    /// First visible closed-up row during drag; scrolled back by collapsed rows above the pressed
    /// row so the drop slot stays at the press position (clamped at top).
    pub(super) first_row: usize,
    /// Auto-scroll timestamp while dragged past list bounds (entry past end or last row step); next
    /// step fires after the overshoot-paced interval.
    pub(super) scrolled_at: Option<Instant>,
    pub(super) pressed: (f64, f64),
    pub(super) pointer: (f64, f64),
    /// Whether travel may rearrange the underlying chat list. Archive rows
    /// retain the same press-until-release click gesture as working rows, but
    /// their creation-time order is fixed and cannot rewrite working places.
    pub(super) reorderable: bool,
    pub(super) action: ChatDragAction,
    /// The rows of the named group a press on one of its chats found, while
    /// the drag can still reorder that group from within. `None` when the
    /// press carries whole groups only.
    pub(super) group: Option<GroupHold>,
}

/// Named group row bounds at press time: dragging within them reorders inside the group, dragging
/// outside restores initial order and carries the whole group; release position decides.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GroupHold {
    /// The window y the group's first row starts at, half a row gap above
    /// it, as the press found the list. Scrolling the list moves it with the
    /// rows.
    pub(super) top: f64,
    /// The window y the group's rows end at, half a row gap below the last.
    pub(super) bottom: f64,
    /// Whether the pointer is past those rows, so the drag carries the whole
    /// group.
    pub(super) whole: bool,
}

impl GroupHold {
    pub(super) fn holds(self, y: f64) -> bool {
        y >= self.top && y < self.bottom
    }

    /// The same rows after the list scrolled `rows` rows down.
    pub(super) fn scrolled(self, rows: isize, stride: f64) -> Self {
        let shift = rows as f64 * stride;
        Self {
            top: self.top - shift,
            bottom: self.bottom - shift,
            ..self
        }
    }
}

impl ChatDrag {
    /// The window y the dragged row's top rides at, before the chat list
    /// clamps it.
    pub(super) fn top(self) -> f64 {
        self.pointer.1 - self.grab
    }

    /// Whether the press has stopped being a click. It stays stopped once it
    /// has: a row carried away and back to where it was picked up is still
    /// being carried, and letting it go there must not select or rename it.
    pub(super) fn moved(self) -> bool {
        self.action != ChatDragAction::Pending
    }
}

/// Drag gesture state: click (`Pending`) until travel threshold, then switches between `Reorder`
/// and `Link` unless an invalid coordinate latches `Cancelled`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChatDragAction {
    Pending,
    Reorder,
    Link,
    /// A coordinate that is not a number arrived, so neither destination can
    /// be trusted and the release does nothing.
    Cancelled,
}

pub(crate) struct ChatRename {
    pub(super) session: uuid::Uuid,
    /// The renamed chat's position in `chats`. Rearranging the list moves the
    /// position with the chat, so the field stays on the row it was opened on.
    pub(super) index: usize,
    pub(super) editor: Editor,
    pub(super) history: EditHistory,
}

/// Why a panel clipboard read did not start: `Reported` surfaces actionable errors, whereas
/// `Silent` reflects a missing Wayland seat/clipboard.
pub(crate) enum PanelPasteRefusal {
    Reported(Notice),
    Silent,
}

/// Target field for a background clipboard read; admission is keyed and reserved by `chat_identity`
/// until the read finishes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PasteDestination {
    Draft(String),
    Find(String, uuid::Uuid),
    Rename(String, uuid::Uuid),
    Search(uuid::Uuid),
    Settings(uuid::Uuid, String),
    Panel(String, String),
    Gone,
}

pub(crate) struct ClipboardPaste {
    pub(super) wishlist: Option<PreparedWishlist>,
    pub(super) destination: PasteDestination,
    pub(super) chat_identity: String,
    pub(super) content: io::Result<PastedContent>,
}

/// One completed URI-list transfer, still carrying the data offer that must
/// be finished only after all of its bytes have been read successfully.
pub(crate) struct FileDropTransfer {
    pub(super) chat_identity: String,
    pub(super) offer: DragOffer,
    pub(super) sources: io::Result<Vec<PathBuf>>,
}

/// The files of one drop that are still to be copied into their chat, one
/// after another, so that each stands in the draft before the next is read.
#[derive(Debug, Default)]
pub(crate) struct DroppedFiles {
    pub(super) waiting: VecDeque<PathBuf>,
    /// The file the draft worker has now, kept to name it in a refusal.
    pub(super) staging: Option<PathBuf>,
    /// The answer every file of the drop goes to, where a question card was
    /// open when it was dropped.
    pub(super) answer: Option<super::questions::QuestionAttachment>,
    /// The files that could not be copied, each with why, told together once
    /// the drop is through: the window holds one notice at a time.
    pub(super) refused: Vec<String>,
}

impl DroppedFiles {
    pub(super) fn refuse(&mut self, error: &str) {
        let name = self
            .staging
            .as_deref()
            .and_then(Path::file_name)
            .unwrap_or_default()
            .to_string_lossy();
        self.refused.push(format!("“{name}”: {error}"));
    }

    /// What to say of the files that were not attached, if any were not.
    pub(super) fn refusal(&self) -> Option<String> {
        const NAMED: usize = 3;
        let count = self.refused.len();
        let named = self.refused[..count.min(NAMED)].join("; ");
        Some(match count {
            0 => return None,
            1 => format!(
                "A dropped file was not attached; fix the problem and drop it again. {named}"
            ),
            2..=NAMED => format!(
                "{count} dropped files were not attached; fix the problem and drop them again. {named}"
            ),
            _ => format!(
                "{count} dropped files were not attached; fix the problem and drop them again. {named}; and {} more",
                count - NAMED
            ),
        })
    }
}

pub(crate) struct RestoredChatDraft {
    pub(crate) personal_opening: bool,
    pub(crate) provisional: Option<DurableProvisionalCreation>,
    pub(crate) notice: Option<Notice>,
    pub(crate) input: Editor,
    pub(crate) pictures: Vec<DraftPicture>,
    pub(crate) pending_submit: Option<PendingSharedSubmission>,
}

pub(crate) struct RestoredFrontendDrafts {
    pub(super) wishlist: std::result::Result<WishlistRecovery, String>,
    pub(super) problem: Option<Notice>,
    pub(super) broadcast: Option<RestoredEditorDraft>,
    pub(super) questions: Vec<super::questions::QuestionPanel>,
    pub(crate) checkpoint: DurableFrontendDraftFile,
    pub(crate) chats: BTreeMap<String, RestoredChatDraft>,
}

impl RestoredFrontendDrafts {
    pub(super) fn empty(frontend: &str) -> Self {
        Self {
            wishlist: Ok(WishlistRecovery::empty(frontend)),
            problem: None,
            broadcast: None,
            questions: Vec::new(),
            checkpoint: DurableFrontendDraftFile::empty(frontend),
            chats: BTreeMap::new(),
        }
    }
}

/// One historical video miniature requested by the open transcript. The
/// path is UI reconstruction input only; the conversation and provider keep
/// the original path text they already carry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VideoThumbnailRequest {
    pub(crate) generation: uuid::Uuid,
    pub(crate) chat_identity: String,
    pub(crate) path: PathBuf,
    pub(crate) appearance: WindowAppearance,
}

#[derive(Debug)]
pub(crate) struct VideoThumbnailResult {
    pub(crate) request: VideoThumbnailRequest,
    pub(crate) thumbnail: Option<DrawnPicture>,
}

pub(crate) fn spawn_video_thumbnail_worker(
    requests: Receiver<VideoThumbnailRequest>,
    results: SyncSender<VideoThumbnailResult>,
) -> Result<()> {
    thread::Builder::new()
        .name("mutator-video-thumbnail".to_owned())
        .spawn(move || {
            while let Ok(request) = requests.recv() {
                let thumbnail = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    request.appearance.draw(|| {
                        if request
                            .path
                            .file_name()
                            .and_then(OsStr::to_str)
                            .is_some_and(is_video_attachment_leaf)
                        {
                            video_thumbnail(&request.path).ok()
                        } else {
                            read_transcript_picture(&request.path)
                        }
                    })
                }))
                .unwrap_or(None);
                if results
                    .send(VideoThumbnailResult { request, thumbnail })
                    .is_err()
                {
                    break;
                }
            }
        })
        .map(|_| ())
        .context("start video-thumbnail worker")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestoredActiveChatResolution {
    Pending,
    Select(usize),
    Discard,
}

pub(crate) fn resolve_restored_active_chat<'a>(
    identity: &str,
    active_chat: Option<usize>,
    mut chats: impl Iterator<Item = (usize, &'a str)>,
) -> RestoredActiveChatResolution {
    if active_chat.is_some() {
        return RestoredActiveChatResolution::Discard;
    }
    match chats.find(|(_, candidate)| *candidate == identity) {
        Some((index, _)) => RestoredActiveChatResolution::Select(index),
        None => RestoredActiveChatResolution::Pending,
    }
}

pub(crate) fn checkpoint_active_chat_identity<'a>(
    active_chat: Option<usize>,
    mut chats: impl Iterator<Item = (usize, &'a str)>,
    restored_active_chat: Option<&str>,
) -> Option<String> {
    active_chat
        .and_then(|active| {
            chats
                .find(|(index, _)| *index == active)
                .map(|(_, identity)| identity.to_owned())
        })
        .or_else(|| restored_active_chat.map(str::to_owned))
}

/// Restores frontend drafts using `font` to size widget badges and picture thumbnails; shared with
/// headless assembly so an unleased window never adopts an unused-identity record.
pub(crate) fn restore_frontend_drafts_for_window(
    store: &ChatStore,
    frontend: &str,
    font: &Font,
    ownership_ready: bool,
    thumbnail: impl FnMut(&Path) -> Result<DrawnPicture>,
) -> Result<RestoredFrontendDrafts> {
    if ownership_ready {
        restore_frontend_drafts(store, frontend, font, thumbnail)
    } else {
        Ok(RestoredFrontendDrafts::empty(frontend))
    }
}

pub(crate) fn restore_frontend_drafts(
    store: &ChatStore,
    frontend: &str,
    font: &Font,
    mut thumbnail: impl FnMut(&Path) -> Result<DrawnPicture>,
) -> Result<RestoredFrontendDrafts> {
    let mut problem = None;
    let mut checkpoint = match read_frontend_draft_file(store, frontend) {
        Ok(checkpoint) => checkpoint,
        Err(error) => {
            problem = Some(Notice::navigation_detail(
                "notice.saved_drafts_unreadable",
                format!("{error:#}"),
            ));
            let _ = diagnostic_line(format!(
                "mutator_frontend_draft_preserved frontend={frontend} reason={error:#}\n"
            ));
            DurableFrontendDraftFile::empty(frontend)
        }
    };
    // A deleted conversation cannot reclaim a draft, and retaining it would
    // eventually let dead identities consume the bounded frontend file.
    let retained_before = checkpoint.chats.len();
    checkpoint
        .chats
        .retain(|identity, draft| draft.provisional.is_some() || store.log_path(identity).exists());
    let discarded_active_chat = checkpoint.active_chat.as_ref().is_some_and(|identity| {
        !checkpoint.chats.contains_key(identity) && !store.log_path(identity).exists()
    });
    if discarded_active_chat {
        checkpoint.active_chat = None;
    }
    if checkpoint.chats.len() != retained_before || discarded_active_chat {
        let expected = checkpoint.revision;
        checkpoint.revision = expected.saturating_add(1);
        replace_frontend_draft_file(store, expected, &checkpoint)
            .context("retire frontend state belonging to deleted chats")?;
    }
    let mut chats = BTreeMap::new();
    for (identity, saved) in &checkpoint.chats {
        let restored = restore_editor_draft(store, identity, &saved.editor, font, &mut thumbnail)?;
        chats.insert(
            identity.clone(),
            RestoredChatDraft {
                personal_opening: saved.personal_opening,
                provisional: saved.provisional.clone(),
                notice: restored.notice,
                input: restored.input,
                pictures: restored.pictures,
                pending_submit: saved.pending_submit.clone(),
            },
        );
    }
    let broadcast = checkpoint
        .broadcast
        .as_ref()
        .map(|saved| restore_editor_draft(store, "", saved, font, &mut thumbnail))
        .transpose()?;
    let mut questions = Vec::new();
    questions.try_reserve_exact(checkpoint.questions.len())?;
    for saved in checkpoint.questions.values() {
        questions.push(super::questions::QuestionPanel::from_recovery(
            store,
            saved,
            font,
            &mut thumbnail,
        )?);
    }
    Ok(RestoredFrontendDrafts {
        problem,
        broadcast,
        questions,
        wishlist: super::wishlist_drafts::read_wishlist_recovery(store, frontend)
            .map_err(|error| format!("{error:#}")),
        checkpoint,
        chats,
    })
}

pub(super) struct RestoredEditorDraft {
    pub(super) input: Editor,
    pub(super) pictures: Vec<DraftPicture>,
    pub(super) notice: Option<Notice>,
}

pub(super) fn restore_editor_draft(
    store: &ChatStore,
    identity: &str,
    saved: &crate::DurableEditorDraft,
    font: &Font,
    thumbnail: &mut impl FnMut(&Path) -> Result<DrawnPicture>,
) -> Result<RestoredEditorDraft> {
    for reference in &saved.stages {
        let directory = store.attachment_directory(&reference.chat_identity)?;
        if let Err(error) = recover_prepared_attachment(&directory, reference) {
            let _ = diagnostic_line(format!(
                    "mutator_frontend_draft_attachment_recovery_failed chat={} transaction={} reason={}\n",
                    identity,
                    reference.transaction_id,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
        }
    }
    for picture in &saved.pictures {
        if let Some(reference) = &picture.stage {
            let directory = store.attachment_directory(&reference.chat_identity)?;
            if let Err(error) = recover_prepared_attachment(&directory, reference) {
                let _ = diagnostic_line(format!(
                        "mutator_frontend_draft_attachment_recovery_failed chat={} transaction={} reason={}\n",
                        identity,
                        reference.transaction_id,
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
            }
        }
    }
    let mut failed_videos = BTreeMap::new();
    let mut pictures = Vec::new();
    pictures.try_reserve_exact(saved.pictures.len())?;
    for saved_picture in &saved.pictures {
        if let Some(widget) = &saved_picture.widget {
            let (width, height) = widget_badge_size(font, widget);
            pictures.push(DraftPicture {
                mark: saved_picture.mark,
                widget: Some(widget.clone()),
                chat: None,
                wishlist: None,
                path: PathBuf::new(),
                video: false,
                width,
                height,
                image: Thumbnail::new(1, 1, vec![0, 0, 0]),
            });
            continue;
        }
        if let Some(chat) = &saved_picture.chat {
            let (width, height) = chat_badge_size(font, chat);
            pictures.push(DraftPicture {
                mark: saved_picture.mark,
                widget: None,
                chat: Some(chat.clone()),
                wishlist: None,
                path: PathBuf::new(),
                video: false,
                width,
                height,
                image: Thumbnail::new(1, 1, vec![0, 0, 0]),
            });
            continue;
        }
        if let Some(wishlist) = &saved_picture.wishlist {
            pictures.push(super::operations::wishlist_reference_draft_item(
                font,
                saved_picture.mark,
                wishlist.clone(),
            ));
            continue;
        }
        let directory = store
            .attachment_directory(saved_picture.attachment_chat.as_deref().unwrap_or(identity))?;
        let leaf = saved_picture
            .leaf
            .as_deref()
            .context("durable draft attachment omitted its leaf")?;
        let path = directory.join(leaf);
        if is_video_attachment_leaf(leaf) {
            let drawn = match thumbnail(&path) {
                Ok(drawn) => drawn,
                Err(_) => {
                    failed_videos.insert(
                        saved_picture.mark,
                        super::operations::draft_attachment_path_text(&path)?,
                    );
                    continue;
                }
            };
            pictures.push(DraftPicture {
                mark: saved_picture.mark,
                widget: None,
                chat: None,
                wishlist: None,
                path,
                video: true,
                width: drawn.width,
                height: drawn.height,
                image: drawn.image,
            });
            continue;
        }
        let bytes = match crate::attachments::draft_attachment_source(&path)
            .and_then(|source| read_owned_file(&source, "durable draft picture"))
        {
            Ok(bytes) => bytes,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_frontend_draft_picture_unavailable chat={} reason={}\n",
                    identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                continue;
            }
        };
        let Some(kind) = CLIPBOARD_IMAGE_KINDS
            .iter()
            .find(|kind| leaf.ends_with(&format!(".{}", kind.extension)))
        else {
            continue;
        };
        if !bytes.starts_with(kind.signature) {
            continue;
        }
        let Ok(drawn) = picture_thumbnail(kind, &bytes) else {
            continue;
        };
        pictures.push(DraftPicture {
            mark: saved_picture.mark,
            widget: None,
            chat: None,
            wishlist: None,
            path,
            video: false,
            width: drawn.width,
            height: drawn.height,
            image: drawn.image,
        });
    }
    let input =
        expand_recovered_video_paths(&saved.text, saved.caret, saved.anchor, &failed_videos)?;
    let notice = (!failed_videos.is_empty()).then(|| {
        Notice::navigation_plural(
            "notice.recovered_video_paths",
            failed_videos.len() as u64,
            &[("count", &failed_videos.len().to_string())],
            None,
        )
    });
    Ok(RestoredEditorDraft {
        input,
        pictures,
        notice,
    })
}

/// Expand immutable saved text once, translating both UTF-8 byte endpoints.
/// A failed allocation exposes no partially transformed editor.
pub(crate) fn expand_recovered_video_paths(
    text: &str,
    caret: usize,
    anchor: usize,
    paths: &BTreeMap<char, String>,
) -> Result<Editor> {
    ensure!(
        text.is_char_boundary(caret) && text.is_char_boundary(anchor),
        "saved draft selection is not on character boundaries"
    );
    let mut expanded = String::new();
    expanded
        .try_reserve_exact(text.len())
        .context("reserve recovered draft text")?;
    let mut translated_caret = None;
    let mut translated_anchor = None;
    for (byte, character) in text.char_indices() {
        if byte == caret {
            translated_caret = Some(expanded.len());
        }
        if byte == anchor {
            translated_anchor = Some(expanded.len());
        }
        if let Some(path) = paths.get(&character) {
            expanded
                .try_reserve(
                    path.len()
                        .checked_add(2)
                        .context("recovered path text is too large")?,
                )
                .context("reserve recovered video path")?;
            let before = &text[..byte];
            let after = &text[byte + character.len_utf8()..];
            if before.ends_with(|character: char| !character.is_whitespace()) {
                expanded.push(' ');
            }
            expanded.push_str(path);
            if after.starts_with(|character: char| !character.is_whitespace()) {
                expanded.push(' ');
            }
        } else {
            expanded
                .try_reserve(character.len_utf8())
                .context("reserve recovered draft character")?;
            expanded.push(character);
        }
    }
    if caret == text.len() {
        translated_caret = Some(expanded.len());
    }
    if anchor == text.len() {
        translated_anchor = Some(expanded.len());
    }
    let mut input = Editor::with_text(expanded);
    input.place_caret(
        translated_anchor.context("saved anchor is outside draft text")?,
        false,
    );
    input.place_caret(
        translated_caret.context("saved caret is outside draft text")?,
        true,
    );
    Ok(input)
}

pub(crate) enum FrontendDraftOperation {
    FenceRecovery {
        revision: u64,
    },
    WishlistCheckpoint(WishlistRecovery),
    StageAttachment {
        chat_identity: String,
        kind: &'static ClipboardImageKind,
        bytes: Vec<u8>,
        drawn: Option<DrawnPicture>,
    },
    StageDroppedFile {
        chat_identity: String,
        source: PathBuf,
        appearance: WindowAppearance,
    },
    Checkpoint {
        expected_revision: u64,
        checkpoint: Box<DurableFrontendDraftFile>,
        prepared: Option<PreparedAttachment>,
    },
    RecoverAttachment(AttachmentStageReference),
    AbandonAttachment(PreparedAttachment),
    FenceOpeningCopies {
        chat_identity: String,
        request_id: String,
    },
}

pub(crate) enum FrontendDraftOperationResult {
    RecoveryOwnershipBusy,
    RecoveryOwnership {
        error: Option<String>,
    },
    RecoveryFenced {
        revision: u64,
        error: Option<String>,
    },
    WishlistCheckpointed {
        revision: u64,
        error: Option<String>,
    },
    AttachmentStaged {
        prepared: PreparedAttachment,
        presentation: StagedAttachmentPresentation,
    },
    Checkpointed {
        checkpoint: DurableFrontendDraftFile,
        publication: Option<(AttachmentStageReference, Option<String>)>,
    },
    AttachmentRecovered(AttachmentStageReference),
    AttachmentAbandoned,
    OpeningCopiesFenced {
        chat_identity: String,
        request_id: String,
        error: Option<String>,
    },
    Failed {
        operation: &'static str,
        error: String,
        prepared: Option<PreparedAttachment>,
        chat_identity: Option<String>,
    },
}

pub(crate) enum StagedAttachmentPresentation {
    Picture(Option<DrawnPicture>),
    File {
        video: bool,
        thumbnail: Option<DrawnPicture>,
    },
}

pub(crate) fn spawn_frontend_draft_worker(
    store: ChatStore,
    requests: Receiver<FrontendDraftOperation>,
    results: SyncSender<FrontendDraftOperationResult>,
    owner: Option<Arc<GuardianHostClient>>,
) -> Result<()> {
    spawn_frontend_draft_worker_with_thumbnail_timeout(
        store,
        requests,
        results,
        VIDEO_THUMBNAIL_TIMEOUT,
        owner,
    )
}

pub(super) fn spawn_frontend_draft_worker_with_thumbnail_timeout(
    store: ChatStore,
    requests: Receiver<FrontendDraftOperation>,
    results: SyncSender<FrontendDraftOperationResult>,
    thumbnail_timeout: Duration,
    owner: Option<Arc<GuardianHostClient>>,
) -> Result<()> {
    thread::Builder::new()
        .name("mutator-draft-store".to_owned())
        .spawn(move || {
            run_frontend_draft_worker_loop(store, requests, results, thumbnail_timeout, owner);
        })
        .context("start frontend draft worker")?;
    Ok(())
}

pub(super) fn run_frontend_draft_worker_loop(
    store: ChatStore,
    requests: Receiver<FrontendDraftOperation>,
    results: SyncSender<FrontendDraftOperationResult>,
    thumbnail_timeout: Duration,
    owner: Option<Arc<GuardianHostClient>>,
) {
    let mut ownership_ready = owner
        .as_ref()
        .is_none_or(|owner| owner.recovery_problem.is_none());
    while let Ok(request) = requests.recv() {
        if !establish_draft_ownership(&request, &mut ownership_ready, &results, || {
            owner
                .as_ref()
                .context("This window has no recovery owner")?
                .claim_frontend_recovery()
        }) {
            continue;
        }
        let result = execute_frontend_draft_operation(&store, request, thumbnail_timeout);
        if results.send(result).is_err() {
            return;
        }
    }
}

pub(super) fn establish_draft_ownership(
    request: &FrontendDraftOperation,
    ready: &mut bool,
    results: &SyncSender<FrontendDraftOperationResult>,
    claim: impl FnOnce() -> Result<()>,
) -> bool {
    if *ready
        || !matches!(
            request,
            FrontendDraftOperation::Checkpoint { .. }
                | FrontendDraftOperation::WishlistCheckpoint(_)
        )
    {
        return true;
    }
    let result = claim();
    if result.as_ref().err().is_some_and(|error| {
        crate::guardian::GuardianRequestFailure::of(error)
            == Some(crate::guardian::GuardianRequestFailure::Busy)
    }) {
        let _ = results.send(FrontendDraftOperationResult::RecoveryOwnershipBusy);
        return false;
    }
    let error = result.err().map(|error| format!("{error:#}"));
    *ready = error.is_none();
    results
        .send(FrontendDraftOperationResult::RecoveryOwnership { error })
        .is_ok()
        && *ready
}

pub(super) fn execute_frontend_draft_operation(
    store: &ChatStore,
    request: FrontendDraftOperation,
    thumbnail_timeout: Duration,
) -> FrontendDraftOperationResult {
    match request {
        FrontendDraftOperation::FenceRecovery { revision } => {
            FrontendDraftOperationResult::RecoveryFenced {
                revision,
                error: store
                    .ensure_sidecars_durable()
                    .err()
                    .map(|error| format!("{error:#}")),
            }
        }
        FrontendDraftOperation::WishlistCheckpoint(saved) => {
            let error = super::wishlist_drafts::write_wishlist_recovery(store, &saved)
                .err()
                .map(|error| format!("{error:#}"));
            FrontendDraftOperationResult::WishlistCheckpointed {
                revision: saved.revision,
                error,
            }
        }
        FrontendDraftOperation::StageAttachment {
            chat_identity,
            kind,
            bytes,
            drawn,
        } => match store
            .attachment_directory(&chat_identity)
            .and_then(|directory| {
                PreparedAttachment::stage(&directory, kind, &bytes, now_unix_ms())
            }) {
            Ok(prepared) => FrontendDraftOperationResult::AttachmentStaged {
                prepared,
                presentation: StagedAttachmentPresentation::Picture(drawn),
            },
            Err(error) => FrontendDraftOperationResult::Failed {
                operation: "attachment staging",
                error: format!("{error:#}"),
                prepared: None,
                chat_identity: Some(chat_identity),
            },
        },
        FrontendDraftOperation::StageDroppedFile {
            chat_identity,
            source,
            appearance,
        } => match store
            .attachment_directory(&chat_identity)
            .and_then(|directory| {
                PreparedAttachment::stage_dropped_file(&directory, &source, now_unix_ms())
            }) {
            Ok(prepared) => {
                let video = is_video_attachment_leaf(&prepared.reference().leaf);
                let thumbnail = video
                    .then(|| {
                        appearance.draw(|| {
                            // The still is optional; why one could not be made is kept.
                            video_thumbnail_from_file(&prepared.payload, thumbnail_timeout)
                                .inspect_err(|error| {
                                    let _ = diagnostic_line(format!(
                                        "mutator_video_thumbnail_unavailable reason={}\n",
                                        serde_json::to_string(&format!("{error:#}"))
                                            .unwrap_or_default()
                                    ));
                                })
                                .ok()
                        })
                    })
                    .flatten();
                FrontendDraftOperationResult::AttachmentStaged {
                    prepared,
                    presentation: StagedAttachmentPresentation::File { video, thumbnail },
                }
            }
            Err(error) => FrontendDraftOperationResult::Failed {
                operation: "file attachment staging",
                error: format!("{error:#}"),
                prepared: None,
                chat_identity: Some(chat_identity),
            },
        },
        FrontendDraftOperation::Checkpoint {
            expected_revision,
            checkpoint,
            prepared,
        } => match replace_frontend_draft_file(store, expected_revision, &checkpoint) {
            Ok(()) => {
                let publication = prepared.map(|mut prepared| {
                    let reference = prepared.reference().clone();
                    prepared.checkpoint_committed();
                    // The checkpoint owns this private stage through close,
                    // recovery and failed sends. Only Send may publish it.
                    drop(prepared);
                    (reference, None)
                });
                FrontendDraftOperationResult::Checkpointed {
                    checkpoint: *checkpoint,
                    publication,
                }
            }
            Err(error) => FrontendDraftOperationResult::Failed {
                operation: "draft checkpoint",
                error: format!("{error:#}"),
                prepared,
                chat_identity: None,
            },
        },
        FrontendDraftOperation::RecoverAttachment(reference) => store
            .attachment_directory(&reference.chat_identity)
            .and_then(|directory| recover_prepared_attachment(&directory, &reference))
            .map(|_| FrontendDraftOperationResult::AttachmentRecovered(reference))
            .unwrap_or_else(|error| FrontendDraftOperationResult::Failed {
                operation: "attachment recovery",
                error: format!("{error:#}"),
                prepared: None,
                chat_identity: None,
            }),
        FrontendDraftOperation::AbandonAttachment(prepared) => {
            drop(prepared);
            FrontendDraftOperationResult::AttachmentAbandoned
        }
        FrontendDraftOperation::FenceOpeningCopies {
            chat_identity,
            request_id,
        } => FrontendDraftOperationResult::OpeningCopiesFenced {
            chat_identity,
            request_id,
            error: store
                .ensure_sidecars_durable()
                .err()
                .map(|error| format!("{error:#}")),
        },
    }
}

/// What this window serves as the clipboard while it owns the selection:
/// text it copied, or one picture file's exact bytes, offered as the one form
/// those bytes are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ClipboardSource {
    Text(Arc<String>),
    Wishlist {
        text: Arc<String>,
        bytes: Arc<Vec<u8>>,
    },
    Picture {
        kind: &'static ClipboardImageKind,
        bytes: Arc<Vec<u8>>,
    },
}

impl ClipboardSource {
    pub(crate) fn text(&self) -> Option<&Arc<String>> {
        match self {
            Self::Text(text) | Self::Wishlist { text, .. } => Some(text),
            Self::Picture { .. } => None,
        }
    }

    pub(crate) fn mime_types(&self) -> &'static [&'static str] {
        match *self {
            Self::Text(_) => CLIPBOARD_TEXT_MIME_TYPES,
            Self::Wishlist { .. } => &[
                RICH_WISHLIST_MIME,
                "text/plain;charset=utf-8",
                "UTF8_STRING",
                "text/plain",
                "TEXT",
                "STRING",
            ],
            Self::Picture { kind, .. } => std::slice::from_ref(&kind.mime_type),
        }
    }

    pub(crate) fn bytes_for_mime(&self, mime: &str) -> &[u8] {
        match self {
            Self::Wishlist { bytes, .. } if mime == RICH_WISHLIST_MIME => bytes,
            _ => self.bytes(),
        }
    }
    pub(crate) fn bytes(&self) -> &[u8] {
        match self {
            Self::Text(text) | Self::Wishlist { text, .. } => text.as_bytes(),
            Self::Picture { bytes, .. } => bytes,
        }
    }
}

/// Finished clipboard payload: valid images exceeding drawing bounds are normalized to PNG here,
/// whereas file drops keep the exact-file path.
pub(crate) enum PastedContent {
    Text(String),
    Image {
        kind: &'static ClipboardImageKind,
        bytes: Vec<u8>,
        /// The picture scaled to the box the field draws it in, or `None` for
        /// malformed input or a form the bounded converter could not read,
        /// which the draft names by its path instead.
        drawn: Option<DrawnPicture>,
    },
}

pub(crate) use seeddesk_mutator_paint::{ClipboardImageKind, DrawnPicture};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PasteForm {
    Text(&'static str),
    Image(&'static ClipboardImageKind),
}

impl PasteForm {
    pub(crate) fn mime_type(self) -> &'static str {
        match self {
            PasteForm::Text(mime_type) => mime_type,
            PasteForm::Image(kind) => kind.mime_type,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RepeatSchedule {
    pub(crate) delay: Duration,
    pub(crate) interval: Duration,
}

impl RepeatSchedule {
    pub(crate) fn from_info(info: RepeatInfo) -> Option<Self> {
        match info {
            RepeatInfo::Repeat { rate, delay } => Some(Self {
                delay: Duration::from_millis(u64::from(delay)),
                interval: Duration::from_secs(1) / rate.get().min(MAX_KEY_REPEAT_RATE),
            }),
            RepeatInfo::Disable => None,
        }
    }
}

pub(crate) struct HeldKey {
    /// The press being replayed. A repetition is exactly the press that armed
    /// it, which is why any modifier change disarms it instead: the text the
    /// key produces is only valid for the modifiers it was pressed under.
    pub(crate) event: KeyEvent,
    /// The field the press was aimed at. A repetition is only delivered while
    /// the keyboard is still there, so a key held across the moment its field
    /// goes away stops instead of typing into whatever it uncovered.
    pub(super) place: RepeatPlace,
    pub(super) pressed: Instant,
    /// Repetitions delivered so far, not counting the original press.
    pub(super) delivered: u32,
}

/// Target scope for key repeat: separates overlay cards from window fields so holding a key while
/// dismissing a card never types into what it covered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RepeatPlace {
    Window,
    FindQuery,
    ChatSearchQuery,
    NewAppField(NewAppField),
    TemplateDialog,
    KeepGoingGoal,
}

#[derive(Debug)]
pub(crate) struct UnsavedTemplateMessage {
    pub(crate) text: Arc<String>,
    pub(crate) error: Option<crate::frontend::notice::Notice>,
    pub(crate) retry_at: Option<Instant>,
    pub(crate) saving: bool,
}

#[derive(Debug)]
pub(crate) struct TemplateMessageField {
    pub(crate) unsaved: bool,
    pub(crate) layout: Box<crate::CachedTextLayout>,
    /// The template this field writes. Names are the store's keys and stay
    /// put while rows move, so the field never writes into a neighbour.
    pub(crate) name: String,
    pub(crate) editor: Editor,
    pub(crate) history: EditHistory,
    /// Desired pixel column across short rows during vertical movement.
    pub(crate) column: Option<f32>,
    /// At a soft wrap the same byte belongs to two rows. Retain the row
    /// explicitly reached by a click or vertical movement.
    pub(crate) line_start: Option<usize>,
    /// The first wrapped row on screen. Editing reveals the caret again; the
    /// wheel and the scrollbar may hold the field elsewhere meanwhile.
    pub(crate) scroll: usize,
    /// A late clipboard reply belongs to this field, even after it closes.
    pub(crate) paste_target: String,
}

impl TemplateMessageField {
    pub(crate) fn caret_line(&self, lines: &[Range<usize>]) -> usize {
        crate::wrapped_caret_line(lines, self.editor.caret_position(), self.line_start)
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.name
            .len()
            .saturating_add(self.editor.retained_text_bytes())
            .saturating_add(self.history.retained_bytes())
            .saturating_add(self.paste_target.len())
    }
}

#[derive(Debug)]
pub(crate) enum TemplateDialog {
    Choosing {
        highlighted: Option<usize>,
        /// Last hovered row shown in the message pane until keyboard movement overrides it (Enter
        /// still uses `highlighted`); persists on pointer exit so moving to the pane keeps the
        /// preview.
        pointed: Option<usize>,
        first_visible: usize,
        message: Option<TemplateMessageField>,
        /// Whether the keyboard is writing in that field rather than choosing
        /// among the rows. While it is, the pane keeps the template it is
        /// writing whatever the pointer crosses.
        writing: bool,
        error: Option<crate::frontend::notice::Notice>,
    },
    Naming {
        message: String,
        name: Editor,
        history: EditHistory,
        /// The exact clipboard reads this incarnation of the card accepts.
        paste_target: String,
        error: Option<crate::frontend::notice::Notice>,
    },
}

impl TemplateDialog {
    pub(super) fn view<'a>(&'a self, templates: &'a [ChatTemplate]) -> TemplateDialogView<'a> {
        match self {
            Self::Choosing {
                highlighted,
                pointed,
                first_visible,
                message,
                writing,
                error,
            } => TemplateDialogView::Choosing {
                templates,
                highlighted: *highlighted,
                pointed: *pointed,
                first_visible: *first_visible,
                message: message.as_ref().map(|field| TemplateMessageView {
                    layout: &field.layout,
                    name: &field.name,
                    editor: &field.editor,
                    scroll: field.scroll,
                    line_start: field.line_start,
                    writing: *writing,
                    unsaved: field.unsaved,
                }),
                error: error.as_deref(),
            },
            Self::Naming { name, error, .. } => TemplateDialogView::Naming {
                name,
                error: error.as_deref(),
            },
        }
    }

    pub(super) fn retained_bytes(&self) -> usize {
        match self {
            Self::Choosing { message, error, .. } => message
                .as_ref()
                .map_or(0, TemplateMessageField::retained_bytes)
                .saturating_add(error.as_ref().map_or(0, Notice::retained_bytes)),
            Self::Naming {
                message,
                name,
                history,
                paste_target,
                error,
            } => message
                .len()
                .saturating_add(name.retained_text_bytes())
                .saturating_add(history.retained_bytes())
                .saturating_add(paste_target.len())
                .saturating_add(error.as_ref().map_or(0, Notice::retained_bytes)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MutatorFrameLayout {
    pub(crate) device_width: u32,
    pub(crate) device_height: u32,
    pub(super) width: i32,
    pub(super) height: i32,
    pub(crate) stride: i32,
    pub(crate) bytes: usize,
}

pub(crate) fn mutator_frame_layout(
    logical_width: u32,
    logical_height: u32,
    scale: f32,
) -> Result<MutatorFrameLayout> {
    if !scale.is_finite() || scale <= 0.0 {
        bail!("Mutator render scale {scale} is not finite and positive");
    }
    let device_extent = |logical: u32, axis: &str| -> Result<u32> {
        let scaled = (f64::from(logical) * f64::from(scale)).round().max(1.0);
        if !scaled.is_finite() || scaled > f64::from(MAX_MUTATOR_DEVICE_EXTENT) {
            bail!(
                "Mutator {axis} at scale {scale} exceeds the {MAX_MUTATOR_DEVICE_EXTENT}-pixel render limit"
            );
        }
        Ok(scaled as u32)
    };
    let device_width = device_extent(logical_width, "width")?;
    let device_height = device_extent(logical_height, "height")?;
    let width = i32::try_from(device_width).context("Mutator width exceeds i32")?;
    let height = i32::try_from(device_height).context("Mutator height exceeds i32")?;
    let stride = width.checked_mul(4).context("Mutator stride exceeds i32")?;
    let bytes = usize::try_from(device_width)
        .ok()
        .and_then(|width| {
            usize::try_from(device_height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixels| pixels.checked_mul(4))
        .context("Mutator framebuffer byte count overflowed usize")?;
    if bytes > MAX_MUTATOR_FRAME_BYTES {
        bail!(
            "Mutator framebuffer needs {bytes} bytes, above the {MAX_MUTATOR_FRAME_BYTES}-byte limit"
        );
    }
    i32::try_from(logical_width).context("Mutator logical width exceeds i32")?;
    i32::try_from(logical_height).context("Mutator logical height exceeds i32")?;
    Ok(MutatorFrameLayout {
        device_width,
        device_height,
        width,
        height,
        stride,
        bytes,
    })
}

/// Holds a narrow header's control panel open via hover or pin; closing by press suppresses hover
/// until pointer exit so hovering doesn't immediately reopen it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HeaderReveal {
    pub(crate) hovered: bool,
    pub(crate) pinned: bool,
    pub(crate) hover_suppressed: bool,
}
