use super::*;
use seeddesk_workflow::mutator_archive::chat_keeps_worktree;
use seeddesk_workflow::mutator_archive::recorded_open_worktrees;
use seeddesk_workflow::worktree_storage::removal::{self, make_tree_removable};

/// Catalogued model from a chat log header; rejects the legacy placeholder, which only appears in
/// the manager's own records.
#[derive(Debug)]
pub(super) struct MutatorChatModelHeader(RepairModel);

impl<'de> Deserialize<'de> for MutatorChatModelHeader {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match RepairModel::deserialize(deserializer)? {
            RepairModel::LegacyUnspecified => Err(serde::de::Error::custom(
                "a chat header names an exact model",
            )),
            model => Ok(Self(model)),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum MutatorChatAgentHeader {
    Single {
        #[serde(rename = "model")]
        _model: MutatorChatModelHeader,
    },
    Mixed,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MutatorLegacyBackend {
    Codex,
    Claude,
    Cursor,
    Gemini,
}

impl MutatorChatModelHeader {
    fn backend(&self) -> Option<MutatorLegacyBackend> {
        self.0.recorded_backend().and_then(|backend| match backend {
            RecordedRepairBackend::Codex => Some(MutatorLegacyBackend::Codex),
            RecordedRepairBackend::Claude => Some(MutatorLegacyBackend::Claude),
            RecordedRepairBackend::RetiredCursor => Some(MutatorLegacyBackend::Cursor),
            RecordedRepairBackend::Gemini => Some(MutatorLegacyBackend::Gemini),
            RecordedRepairBackend::Pi => None,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MutatorRepairHeader {
    pub(super) operation_id: String,
    pub(super) base_oid: String,
    /// The patch digest a chat a person opened on a stopped repair decision
    /// was created for. A chat that carries a repair from its start has none,
    /// so every chat-carried repair's header omits it.
    #[serde(default)]
    pub(super) diff_sha256: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MutatorChatWorkspaceHeader {
    pub(super) kind: String,
    pub(super) schema: u32,
    pub(super) uuid: String,
    pub(super) chat: u64,
    #[serde(default, rename = "agent")]
    pub(super) _agent: Option<MutatorChatAgentHeader>,
    #[serde(default)]
    backend: Option<MutatorLegacyBackend>,
    #[serde(default)]
    model: Option<MutatorChatModelHeader>,
    pub(super) branch: String,
    pub(super) worktree: PathBuf,
    pub(super) base_branch: String,
    pub(super) base_oid: String,
    /// New chats can publish this identity before creating either named Git
    /// resource. Older identity lines omit it because their workspaces were
    /// always eager.
    #[serde(default, rename = "workspace_deferred")]
    pub(super) _workspace_deferred: bool,
    /// A chat created with a workspace records that directory here rather
    /// than a checkout; its worktree, once opened, is `SeedDesk` below it.
    #[serde(default)]
    pub(super) worktrees_on_demand: bool,
    #[serde(rename = "created_unix_ms")]
    pub(super) _created_unix_ms: u64,
    pub(super) repair: Option<MutatorRepairHeader>,
    pub(super) duplicated_from: Option<String>,
    pub(super) duplicated_messages: Option<usize>,
    pub(super) duplicate_request_id: Option<String>,
}

/// Deduplicates per-chat reaper errors (reapers visit every chat >=1/min; ~235 refused archived
/// chats wrote ~60 KB/min and shrank 15-min journal snapshots to 3 min).
/// Logs only on first appearance or change; intentionally unpersisted so a restarted manager logs
/// each problem once.
#[derive(Debug, Default)]
pub(super) struct ChatCleanupProblems(Mutex<HashMap<String, String>>);

impl ChatCleanupProblems {
    pub(super) fn report(&self, identity: &str, problem: String) -> bool {
        let Ok(mut last) = self.0.lock() else {
            eprintln!("{problem}");
            return true;
        };
        if last.get(identity) == Some(&problem) {
            return false;
        }
        eprintln!("{problem}");
        last.insert(identity.to_owned(), problem);
        true
    }
}

#[derive(Debug)]
pub(super) struct MutatorWorkspaceClaim {
    lock: HeldFlock,
}

pub(super) fn mutator_chat_identity(chat_id: &str) -> Option<&str> {
    let rest = chat_id.strip_prefix("mutator/")?;
    let (identity, chat) = rest.split_once('/')?;
    let valid_identity = identity.len() == 32
        && identity
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    let number = chat.strip_prefix("chat-")?;
    (valid_identity && !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
        .then_some(identity)
}

pub(super) fn proposal_keeps_mutator_workspace(status: &ProposalStatus) -> bool {
    matches!(
        status,
        ProposalStatus::Queued
            | ProposalStatus::Integrating
            | ProposalStatus::Conflict { .. }
            | ProposalStatus::AwaitingConflictRepair { .. }
            | ProposalStatus::AwaitingRepairApproval { .. }
            | ProposalStatus::Integrated { .. }
    )
}

pub(super) fn pending_mutator_workspace_identities(state: &PersistentState) -> HashSet<String> {
    let mut pending = state
        .proposals
        .iter()
        .filter(|proposal| proposal_keeps_mutator_workspace(&proposal.status))
        .filter_map(|proposal| mutator_chat_identity(&proposal.chat_id).map(ToOwned::to_owned))
        .collect::<HashSet<_>>();
    // Keep worktrees for chats with open or un-gated repairs even if archived: a gate failure
    // routes the next repair back to that chat only while its worktree remains.
    let open_repair_chats = state
        .repairs
        .iter()
        .filter(|repair| {
            matches!(
                repair.status,
                RepairStatus::AwaitingEdits
                    | RepairStatus::AwaitingApproval
                    | RepairStatus::AwaitingDecision
            ) || repair.awaits_its_gate(&state.integration)
        })
        .filter_map(|repair| repair.repair_chat.as_ref());
    let live_repair_chat = match &state.phase {
        ManagerPhase::RepairingInChat {
            repair_chat: Some(binding),
            ..
        } => Some(binding),
        _ => None,
    };
    for binding in open_repair_chats.chain(live_repair_chat) {
        if let Some(identity) = mutator_chat_identity(&binding.chat_id) {
            pending.insert(identity.to_owned());
        }
    }
    pending
}

pub(super) fn trusted_mutator_archive_marker(path: &Path) -> Result<bool> {
    #[allow(clippy::disallowed_methods)]
    // host-open: the Mutator chat store, which no sandbox can write
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("open Mutator archive marker {}", path.display()))
        }
    };
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect Mutator archive marker {}", path.display()))?;
    Ok(metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() })
}

/// Whether a Mutator chat is archived, as the Mutator itself reads it: an
/// archive change a person made while a removal held the chat is the answer
/// until the marker has caught up with it.
pub(super) fn mutator_chat_archived(chat_store: &Path, identity: &str) -> Result<bool> {
    match pending_archive_request(chat_store, identity) {
        Some(request) => Ok(request.archived()),
        None => trusted_mutator_archive_marker(
            &chat_store.join(format!("{identity}{MUTATOR_CHAT_ARCHIVED_SUFFIX}")),
        ),
    }
}

/// Settle pending archive changes under `MutatorWorkspaceClaim` before releasing it so presses
/// during removal apply when it ends.
/// A Restore refused for an unfinished journal fold stays pending and returns `Err` (preserving the
/// press and blocking provider starts) until an archive reaper consumes and reports it.
pub(super) fn settle_mutator_archive_requests(
    chat_store: &Path,
    identity: &str,
    lifecycle: &MutatorWorkspaceClaim,
) -> Result<()> {
    match settle_mutator_archive_requests_with(chat_store, identity, lifecycle, false)? {
        Some(refused) => Err(refused),
        None => Ok(()),
    }
}

/// Archive-reaper variant of [`settle_mutator_archive_requests`]: consumes a refused Restore (so
/// the chat never appears restored) and returns it for end-of-pass reporting.
pub(super) fn settle_mutator_archive_requests_reporting(
    chat_store: &Path,
    identity: &str,
    lifecycle: &MutatorWorkspaceClaim,
) -> Result<Option<anyhow::Error>> {
    settle_mutator_archive_requests_with(chat_store, identity, lifecycle, true)
}

fn settle_mutator_archive_requests_with(
    chat_store: &Path,
    identity: &str,
    lifecycle: &MutatorWorkspaceClaim,
    consume: bool,
) -> Result<Option<anyhow::Error>> {
    let marker = chat_store.join(format!("{identity}{MUTATOR_CHAT_ARCHIVED_SUFFIX}"));
    let common = chat_store
        .parent()
        .and_then(Path::parent)
        .context("the Mutator chat store has no common Git directory")?;
    let refusal = |error: &anyhow::Error| {
        error
            .downcast_ref::<seeddesk_workflow::worktree_storage::catalogs::RestoreRefused>()
            .is_some()
    };
    let mut refused = None;
    let settled = settle_archive_requests(
        chat_store,
        identity,
        &lifecycle.lock,
        |request| match request {
            ArchiveRequest::Archive => publish_empty_mutator_marker(&marker),
            // A deletion keeps its chat archived; the Mutator drops a restore
            // that reaches one in the same way.
            ArchiveRequest::Restore
                if trusted_mutator_archive_marker(
                    &chat_store.join(format!("{identity}{MUTATOR_CHAT_DELETING_SUFFIX}")),
                )? =>
            {
                Ok(())
            }
            ArchiveRequest::Restore => {
                if let Err(error) =
                    seeddesk_workflow::worktree_storage::catalogs::refuse_unfinished_journal_fold(
                        common, identity,
                    )
                {
                    if consume && refusal(&error) {
                        refused = Some(error);
                        return Ok(());
                    }
                    return Err(error);
                }
                match fs::remove_file(&marker) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("remove Mutator archive marker {}", marker.display())
                        })
                    }
                }
                sync_parent(&marker)
            }
        },
        |_| sync_parent(&marker),
    );
    let refused =
        refused.map(|error| error.context("Restore was not applied, and the chat stays archived"));
    match settled {
        Ok(_) => Ok(refused),
        Err(error) if !consume && refusal(&error) => Ok(Some(error.context(
            "Restore was not applied; it stays waiting until the chat's cleanup reports it",
        ))),
        Err(error) => Err(match refused {
            Some(refused) => anyhow!("{refused:#}; and settling then stopped: {error:#}"),
            None => error,
        }),
    }
}

/// Publish an empty owner-only marker in one rename, staged under the same
/// private name shape the Mutator stages its own sidecars under.
fn publish_empty_mutator_marker(path: &Path) -> Result<()> {
    let name = path
        .file_name()
        .and_then(OsStr::to_str)
        .context("a Mutator marker path names a file")?;
    let staged = path.with_file_name(format!(".{name}.sidecar-{}.tmp", Uuid::new_v4().simple()));
    #[allow(clippy::disallowed_methods)]
    // host-open: O_CREAT | O_EXCL makes a new file and never opens one put there, so it cannot wait
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&staged)
        .with_context(|| format!("stage Mutator marker {}", staged.display()))?;
    drop(file);
    if let Err(error) = fs::rename(&staged, path) {
        let _ = fs::remove_file(&staged);
        return Err(error).with_context(|| format!("publish Mutator marker {}", path.display()));
    }
    sync_parent(path)
}

pub(super) fn read_mutator_workspace_header(
    chat_store: &Path,
    identity: &str,
) -> Result<MutatorChatWorkspaceHeader> {
    let path = chat_store.join(format!("{identity}{MUTATOR_CHAT_LOG_SUFFIX}"));
    read_mutator_workspace_header_at_path(&path, identity)
}

pub(super) fn read_mutator_workspace_header_at_path(
    path: &Path,
    identity: &str,
) -> Result<MutatorChatWorkspaceHeader> {
    #[allow(clippy::disallowed_methods)]
    // host-open: the Mutator chat store, which no sandbox can write
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("open Mutator chat identity {}", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect Mutator chat identity {}", path.display()))?;
    if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
        bail!(
            "Mutator chat identity {} must be a regular file owned by this user",
            path.display()
        );
    }
    let mut line = String::new();
    BufReader::new(file)
        .take(MAX_MUTATOR_CHAT_HEADER_BYTES + 1)
        .read_line(&mut line)
        .with_context(|| format!("read Mutator chat identity {}", path.display()))?;
    if line.is_empty() || line.len() as u64 > MAX_MUTATOR_CHAT_HEADER_BYTES || !line.ends_with('\n')
    {
        bail!(
            "Mutator chat identity {} has no bounded first line",
            path.display()
        );
    }
    let header: MutatorChatWorkspaceHeader = serde_json::from_str(line.trim_end())
        .with_context(|| format!("decode Mutator chat identity {}", path.display()))?;
    let canonical_oid = |oid: &str| {
        matches!(oid.len(), 40 | 64)
            && oid
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    };
    let canonical_sha256 = |digest: &str| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    };
    let canonical_uuid = |uuid: &str| {
        Uuid::try_parse(uuid).is_ok_and(|parsed| parsed.hyphenated().to_string() == uuid)
    };
    // Schema 1 predates exact models; allow missing model for workspace ownership.
    let agent_valid = match (&header._agent, &header.backend, &header.model) {
        (Some(_), None, None) => true,
        (None, Some(backend), model) if header.schema == 1 => model.as_ref().is_none_or(|model| {
            model.backend().is_some_and(|recorded| {
                std::mem::discriminant(backend) == std::mem::discriminant(&recorded)
            })
        }),
        _ => false,
    };
    if !agent_valid
        || header.kind != "created"
        || header.schema < MUTATOR_EARLIEST_READABLE_CHAT_LOG_SCHEMA
        || header.schema > MUTATOR_CHAT_LOG_SCHEMA
        || header.uuid != identity
        || header.chat == 0
        || header.base_branch.is_empty()
        || !canonical_oid(&header.base_oid)
        || header.repair.as_ref().is_some_and(|repair| {
            repair.operation_id.is_empty()
                || repair.operation_id.chars().any(char::is_control)
                || !canonical_oid(&repair.base_oid)
                || !repair.diff_sha256.as_deref().is_none_or(canonical_sha256)
        })
        || match (
            &header.duplicated_from,
            header.duplicated_messages,
            &header.duplicate_request_id,
        ) {
            (None, None, None) | (Some(_), Some(_), None) => false,
            (Some(_), Some(_), Some(request_id)) => !canonical_uuid(request_id),
            _ => true,
        }
        || header.duplicated_from.as_ref().is_some_and(|source| {
            source.len() != 32
                || !source
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
    {
        bail!(
            "Mutator chat identity {} does not match its archive marker",
            path.display()
        );
    }
    Ok(header)
}

pub(super) fn try_mutator_workspace_claim(
    path: &Path,
    purpose: CrossProcessLockPurpose,
) -> Result<Option<MutatorWorkspaceClaim>> {
    #[allow(clippy::disallowed_methods)]
    // host-open: a claim in the chat store, opened read-write, which never waits on a pipe
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("open Mutator workspace claim {}", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect Mutator workspace claim {}", path.display()))?;
    if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
        bail!(
            "Mutator workspace claim {} must be a regular file owned by this user",
            path.display()
        );
    }
    match HeldFlock::acquire(file, LockMode::Exclusive, true, purpose)
        .with_context(|| format!("claim Mutator workspace {}", path.display()))?
    {
        Ok(lock) => {
            publish_lock_context(
                lock.file(),
                purpose,
                LockMode::Exclusive,
                LockProvenance::ExclusiveAcquisition,
            )
            .with_context(|| format!("publish Mutator workspace acquisition {}", path.display()))?;
            Ok(Some(MutatorWorkspaceClaim { lock }))
        }
        Err(_interrupted_or_contended) => Ok(None),
    }
}

pub(super) fn clear_archived_mutator_artifacts(
    git_common_directory: &Path,
    identity: &str,
    repository_root: &Path,
) -> Result<()> {
    seeddesk_workflow::worktree_storage::artifacts::clear_chat_artifacts_with_worktrees(
        git_common_directory,
        identity,
        |path| {
            if !path.try_exists()?
                && !registered_worktree_paths(repository_root)?
                    .contains(path.as_os_str().as_bytes())
            {
                return Ok(());
            }
            let output = run_git_os(
                repository_root,
                [
                    OsString::from("worktree"),
                    OsString::from("remove"),
                    OsString::from("--force"),
                    path.as_os_str().to_os_string(),
                ],
            )?;
            require_git_success(&output, "retire archived soak member worktree")
        },
    )
}

pub(super) fn archived_mutator_artifacts_present(
    git_common_directory: &Path,
    identity: &str,
) -> Result<bool> {
    seeddesk_workflow::worktree_storage::artifacts::chat_artifacts_present(
        git_common_directory,
        identity,
    )
}

pub(super) fn validate_mutator_worktree_location(
    repository_root: &Path,
    identity: &str,
    header: &MutatorChatWorkspaceHeader,
) -> Result<PathBuf> {
    let repository_name = repository_root
        .file_name()
        .and_then(OsStr::to_str)
        .filter(|name| !name.is_empty())
        .unwrap_or("repository");
    let storage = header
        .worktree
        .parent()
        .context("archived Mutator worktree has no storage directory")?;
    if !header.worktree.is_absolute()
        || !mutator_worktree_storage_has_repository_shape(storage, repository_name)
        || !header
            .worktree
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| name.ends_with(&format!("-{identity}")))
        || !header.branch.starts_with(&format!("mutator/{identity}/"))
    {
        bail!("Mutator chat {identity} records an invalid worktree or branch identity");
    }
    Ok(storage.to_path_buf())
}

/// Refuse cleanup if another account could modify the storage base (two levels above the chat's
/// storage folder) before any Git inspection, retirement, or removal.
/// Refusal leaves all files untouched so a later pass can retry once permissions are private.
fn validate_trusted_mutator_storage(
    repository_root: &Path,
    identity: &str,
    header: &MutatorChatWorkspaceHeader,
) -> Result<PathBuf> {
    let storage = validate_mutator_worktree_location(repository_root, identity, header)?;
    require_trusted_storage_base(
        storage
            .parent()
            .and_then(Path::parent)
            .context("archived Mutator worktree storage has no base")?,
    )?;
    Ok(storage)
}

pub(super) fn registered_worktree_paths(repository_root: &Path) -> Result<HashSet<Vec<u8>>> {
    let output = run_git_raw(
        repository_root,
        ["worktree", "list", "--porcelain", "-z"],
        MAX_GIT_OUTPUT_BYTES,
    )?;
    if !output.status.success() {
        bail!(
            "list registered Git worktrees failed with {}{}",
            output.status,
            if output.stderr.is_empty() {
                String::new()
            } else {
                format!(": {}", bounded_output(&output.stderr))
            }
        );
    }
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|field| field.strip_prefix(b"worktree "))
        .map(ToOwned::to_owned)
        .collect())
}

pub(super) fn remove_absent_mutator_worktree_metadata(
    repository_root: &Path,
    identity: &str,
    header: &MutatorChatWorkspaceHeader,
) -> Result<bool> {
    validate_mutator_worktree_location(repository_root, identity, header)?;
    remove_absent_worktree_registration(repository_root, &mutator_checkout_path(header))
}

fn remove_absent_worktree_registration(repository_root: &Path, worktree: &Path) -> Result<bool> {
    match fs::symlink_metadata(worktree) {
        Ok(_) => bail!(
            "refusing to remove Git metadata while Mutator worktree {} exists",
            worktree.display()
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect absent Mutator worktree"),
    }
    let expected = worktree.as_os_str().as_bytes();
    if !registered_worktree_paths(repository_root)?.contains(expected) {
        return Ok(false);
    }
    let output = run_git_os(
        repository_root,
        [
            OsString::from("worktree"),
            OsString::from("remove"),
            OsString::from("--force"),
            worktree.as_os_str().to_os_string(),
        ],
    )?;
    require_git_success(
        &output,
        "remove metadata for one absent Mutator Git worktree",
    )?;
    ensure!(
        !registered_worktree_paths(repository_root)?.contains(expected),
        "Git reported removing absent Mutator worktree {}, but its registration remains",
        worktree.display()
    );
    Ok(true)
}

fn validate_removal_checkout(
    repository_root: &Path,
    common: &Path,
    header: &MutatorChatWorkspaceHeader,
) -> Result<bool> {
    let checkout = mutator_checkout_path(header);
    let intact = seeddesk_workflow::worktree_storage::removal::validate_checkout_identity(
        &checkout,
        common,
        &header.branch,
        |command| {
            let output = run_agent_git(command, "inspect archived chat checkout identity")?;
            Ok(output.status.success().then_some(output.stdout))
        },
    )?;
    ensure!(!intact || registered_worktree_paths(repository_root)?.contains(checkout.as_os_str().as_bytes()),
        "The archived chat's SeedDesk checkout still has a Git identity but is no longer registered and was kept.");
    Ok(intact)
}

/// Remove an archived chat's checkout, or what SeedDesk made in a workspace
/// chat's directory. `recorded` names the worktrees a workspace chat
/// recorded opening ([`recorded_open_worktrees`]).
pub(super) fn remove_mutator_workspace(
    repository_root: &Path,
    git_common_directory: &Path,
    identity: &str,
    header: &MutatorChatWorkspaceHeader,
    recorded: &[String],
) -> Result<bool> {
    let storage = validate_trusted_mutator_storage(repository_root, identity, header)?;
    require_owned_real_directory(&storage, "Mutator worktree storage")?;
    validate_mutator_worktree_storage_marker(&storage, git_common_directory)?;
    let path_present = match fs::symlink_metadata(&header.worktree) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "inspect archived Mutator worktree {}",
                    header.worktree.display()
                )
            })
        }
    };
    if header.worktrees_on_demand {
        return remove_mutator_workspace_directory(
            repository_root,
            git_common_directory,
            identity,
            header,
            path_present,
            recorded,
        );
    }
    if !path_present {
        clear_archived_mutator_artifacts(git_common_directory, identity, repository_root)?;
        remove_absent_mutator_worktree_metadata(repository_root, identity, header)?;
        return Ok(false);
    }
    require_owned_real_directory(&storage, "Mutator worktree storage")?;
    validate_mutator_worktree_storage_marker(&storage, git_common_directory)?;
    require_owned_real_directory(&header.worktree, "archived Mutator worktree")?;
    if canonical_existing(&header.worktree)? != header.worktree {
        bail!("archived Mutator worktree path is not canonical");
    }
    validate_removal_checkout(repository_root, git_common_directory, header)?;
    // A chat's gate leaves read-only directories in the checkout it ran in,
    // which neither Git nor `remove_dir_all` can empty.
    make_tree_removable(&header.worktree)?;
    if fs::symlink_metadata(header.worktree.join(".git")).is_err()
        || !registered_worktree_paths(repository_root)?
            .contains(header.worktree.as_os_str().as_bytes())
    {
        // What an earlier removal Git stopped partway through left: Git had
        // deleted part of the checkout and its registration, possibly its
        // `.git` link too, so the rest is only a directory now.
        clear_archived_mutator_artifacts(git_common_directory, identity, repository_root)?;
        fs::remove_dir_all(&header.worktree).with_context(|| {
            format!(
                "remove what is left of archived Mutator worktree {}",
                header.worktree.display()
            )
        })?;
        remove_absent_mutator_worktree_metadata(repository_root, identity, header)?;
        return Ok(true);
    }
    // Clear artifacts before removing the checkout so failed cleanup never strands large artifacts.
    clear_archived_mutator_artifacts(git_common_directory, identity, repository_root)?;
    let output = run_git_os(
        repository_root,
        [
            OsString::from("worktree"),
            OsString::from("remove"),
            OsString::from("--force"),
            header.worktree.as_os_str().to_os_string(),
        ],
    )?;
    require_git_success(&output, "remove archived Mutator worktree")?;
    if fs::symlink_metadata(&header.worktree).is_ok() {
        bail!("Git reported removing an archived Mutator worktree, but its path remains");
    }
    Ok(true)
}

const MUTATOR_WORKSPACE_WORKTREE_NAME: &str = removal::WORKSPACE_SEEDDESK_WORKTREE;

fn mutator_checkout_path(header: &MutatorChatWorkspaceHeader) -> PathBuf {
    if header.worktrees_on_demand {
        header.worktree.join(MUTATOR_WORKSPACE_WORKTREE_NAME)
    } else {
        header.worktree.clone()
    }
}

/// Never run Git in the agent-writable workspace dir; only remove SeedDesk if registered or
/// recorded as opened.
fn remove_mutator_workspace_directory(
    repository_root: &Path,
    git_common_directory: &Path,
    identity: &str,
    header: &MutatorChatWorkspaceHeader,
    path_present: bool,
    recorded: &[String],
) -> Result<bool> {
    let intact = validate_removal_checkout(repository_root, git_common_directory, header)?;
    // Clear first, as for a checkout, so a removed directory never strands
    // its large artifacts.
    clear_archived_mutator_artifacts(git_common_directory, identity, repository_root)?;
    let worktree = mutator_checkout_path(header);
    removal::clear_retiring_folder(&header.worktree)?;
    let mut removed = false;
    if path_present {
        require_owned_real_directory(&header.worktree, "archived Mutator chat workspace")?;
        if canonical_existing(&header.worktree)? != header.worktree {
            bail!("archived Mutator chat workspace path is not canonical");
        }
        let opened = recorded
            .iter()
            .any(|name| name == MUTATOR_WORKSPACE_WORKTREE_NAME);
        if intact
            || opened
            || registered_worktree_paths(repository_root)?.contains(worktree.as_os_str().as_bytes())
        {
            removed |= removal::retire_workspace_entry(
                &header.worktree,
                Path::new(MUTATOR_WORKSPACE_WORKTREE_NAME),
            )?;
        }
        for relative in removal::GENERATED_WORKSPACE_ENTRIES {
            removed |= removal::retire_workspace_entry(&header.worktree, Path::new(relative))?;
        }
    }
    if fs::symlink_metadata(&worktree).is_err() {
        remove_absent_worktree_registration(repository_root, &worktree)?;
    }
    if path_present {
        removed |= removal::remove_workspace_directory_if_empty(&header.worktree)?;
    }
    if let Some(leaf) = header.worktree.file_name() {
        let _administration = seeddesk_core::lock_diagnostics::git_worktree_administration_lock(
            git_common_directory,
        )?;
        let kept = git_common_directory.join("worktrees").join(leaf);
        if fs::symlink_metadata(&kept).is_ok() && fs::symlink_metadata(kept.join("gitdir")).is_err()
        {
            require_owned_real_directory(&kept, "kept private Mutator Git directory")?;
            fs::remove_dir_all(&kept).with_context(|| {
                format!(
                    "remove kept private Mutator Git directory {}",
                    kept.display()
                )
            })?;
        }
    }
    Ok(removed)
}

pub(super) fn reserve_mutator_workspace_cleanup(
    shared: &Shared,
) -> Option<MutatorWorkspaceCleanupReservation> {
    let reserved = shared.mutator_workspace_cleanup_workers.update(|active| {
        let free = *active < MAX_MUTATOR_WORKSPACE_CLEANUP_WORKERS;
        if free {
            *active += 1;
        }
        free
    });
    reserved.then(|| MutatorWorkspaceCleanupReservation {
        active: Arc::clone(&shared.mutator_workspace_cleanup_workers),
    })
}

/// Release owner claim before freeing the worker slot or notifying observers.
pub(super) fn finish_mutator_workspace_cleanup(
    owner: MutatorWorkspaceClaim,
    publish_completion: impl FnOnce(),
) {
    drop(owner);
    publish_completion();
}

/// One archived Mutator chat a cleanup worker reclaims. The worker already
/// holds the chat's owner claim.
pub(super) struct ArchivedMutatorChatCleanup {
    pub(super) chat_store: PathBuf,
    pub(super) identity: String,
    pub(super) header: MutatorChatWorkspaceHeader,
    pub(super) repository_root: PathBuf,
    pub(super) git_common_directory: PathBuf,
    pub(super) asset_repositories: Option<seeddesk_asset_repositories::Locations>,
}

/// Remove an archived chat's checkout and artifacts under process and workspace lifecycle claims,
/// returning whether the pass ran.
/// Settles prior archive changes before deciding (preserving restored checkouts), runs
/// `after_removal`, then settles toggles pressed during removal before releasing the claim.
pub(super) fn clean_archived_mutator_chat(
    cleanup: &ArchivedMutatorChatCleanup,
    after_removal: impl FnOnce(),
) -> Result<bool> {
    let ArchivedMutatorChatCleanup {
        chat_store,
        identity,
        header,
        repository_root,
        git_common_directory,
        asset_repositories,
    } = cleanup;
    let Some(_processes) = try_mutator_workspace_claim(
        &chat_store.join(format!("{identity}{MUTATOR_CHAT_PROCESS_LOCK_SUFFIX}")),
        CrossProcessLockPurpose::ChatProcessExclusion,
    )?
    else {
        return Ok(false);
    };
    let Some(lifecycle) = try_mutator_workspace_claim(
        &chat_store.join(format!("{identity}{MUTATOR_CHAT_WORKSPACE_LOCK_SUFFIX}")),
        CrossProcessLockPurpose::MutatorWorkspaceCleanup,
    )?
    else {
        return Ok(false);
    };
    // A refused Restore is reported once the pass is done, however it ends,
    // which may be what finishes the fold that refused it.
    let refused_before =
        settle_mutator_archive_requests_reporting(chat_store, identity, &lifecycle)?;
    let mut refused_after = None;
    let pass = (|| -> Result<bool> {
        if !mutator_chat_archived(chat_store, identity)? {
            return Ok(false);
        }
        let keep_worktree = chat_keeps_worktree(chat_store, identity)?;
        // Retire asset-repo worktrees/holds first (delete files, then clone's private Git dir),
        // then `remove_mutator_workspace` removes SeedDesk files while preserving user files; Git
        // is never passed a path in the agent-writable chat directory.
        // If retirement fails, the workspace remains for a later pass (matching Mutator's own
        // removal).
        let removed = seeddesk_workflow::worktree_storage::catalogs::clear_remote_plugin_catalogs(
            git_common_directory,
            identity,
        )
        .and_then(|count| {
            if keep_worktree {
                return Ok(count > 0);
            }
            validate_trusted_mutator_storage(repository_root, identity, header)
                .and_then(|_| {
                    validate_removal_checkout(repository_root, git_common_directory, header)
                })
                .and_then(|_| {
                    if header.worktrees_on_demand {
                        let recorded = recorded_open_worktrees(chat_store, identity)?;
                        retire_archived_chat_worktrees(
                            asset_repositories.as_ref(),
                            identity,
                            &header.worktree,
                            &recorded,
                        )?;
                        Ok(recorded)
                    } else {
                        Ok(Vec::new())
                    }
                })
                .and_then(|recorded| {
                    remove_mutator_workspace(
                        repository_root,
                        git_common_directory,
                        identity,
                        header,
                        &recorded,
                    )
                })
        });
        // Rebuildable provider caches and unfinished database journals go under
        // the same claims, whether or not the checkout is kept. They neither wait
        // for nor hold back the removal; a problem with them is reported after it.
        let slimmed = seeddesk_workflow::worktree_storage::catalogs::slim_archived_provider_state(
            git_common_directory,
            identity,
        );
        after_removal();
        // A failed removal still owes the presses it kept waiting.
        let settled =
            match settle_mutator_archive_requests_reporting(chat_store, identity, &lifecycle) {
                Ok(refused) => {
                    refused_after = refused;
                    Ok(())
                }
                Err(error) => Err(error),
            };
        let progressed = removed?;
        if progressed && !keep_worktree {
            eprintln!("merge-manager cleaned archived Mutator workspace for chat {identity}");
        }
        settled?;
        let slimmed = slimmed?;
        Ok(!keep_worktree || progressed || slimmed.progressed())
    })();
    match refused_before.or(refused_after) {
        None => pass,
        Some(refused) => Err(match pass {
            Ok(_) => refused,
            Err(error) => anyhow!("{refused:#}; and the cleanup pass failed: {error:#}"),
        }),
    }
}

/// Daemon-side archive reaper surviving Mutator window close; shared owner, process-exclusion, and
/// lifecycle locks keep it idempotent with Mutator's UI reaper.
pub(super) fn schedule_archived_mutator_workspace_cleanup(shared: &Shared) -> Result<()> {
    let pending = pending_mutator_workspace_identities(&shared.lock_state()?.persistent);
    let mut registered_worktrees: Option<HashSet<Vec<u8>>> = None;
    let chat_store = shared
        .paths
        .git_common_directory
        .join("seeddesk")
        .join(MUTATOR_CHAT_STORE_DIRECTORY);
    if !real_directory_is_present(&chat_store, "Mutator chat store")? {
        return Ok(());
    }
    require_owned_real_directory(&chat_store, "Mutator chat store")?;
    for entry in fs::read_dir(&chat_store)
        .with_context(|| format!("list Mutator chat store {}", chat_store.display()))?
    {
        let entry =
            entry.with_context(|| format!("list Mutator chat store {}", chat_store.display()))?;
        let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
            continue;
        };
        let Some(identity) = name.strip_suffix(MUTATOR_CHAT_ARCHIVED_SUFFIX) else {
            continue;
        };
        if mutator_chat_identity(&format!("mutator/{identity}/chat-0")) != Some(identity)
            || pending.contains(identity)
        {
            continue;
        }
        match trusted_mutator_archive_marker(&entry.path()) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error) => {
                shared.chat_cleanup_problems.report(
                    identity,
                    format!("merge-manager could not inspect archived Mutator chat {identity} marker: {error:#}"),
                );
                continue;
            }
        }
        // The worker decides again under the lifecycle claim; this only
        // spares a kept chat a worker every pass.
        match chat_keeps_worktree(&chat_store, identity) {
            Ok(false) => {}
            Ok(true) => {
                if let Ok(false) =
                    seeddesk_workflow::worktree_storage::catalogs::archived_provider_state_reclaimable(
                        &shared.paths.git_common_directory,
                        identity,
                    )
                {
                    continue;
                }
                // An inspection refusal still schedules the fenced worker,
                // which reports it and retains the remaining state for retry.
            }
            Err(error) => {
                shared.chat_cleanup_problems.report(
                    identity,
                    format!("merge-manager could not inspect whether archived Mutator chat {identity} keeps its worktree: {error:#}"),
                );
                continue;
            }
        }
        let header = match read_mutator_workspace_header(&chat_store, identity) {
            Ok(header) => header,
            Err(error) => {
                shared.chat_cleanup_problems.report(
                    identity,
                    format!(
                        "merge-manager could not read archived Mutator chat {identity}: {error:#}"
                    ),
                );
                continue;
            }
        };
        let worktree_present = match fs::symlink_metadata(&header.worktree) {
            // What the person saved in a workspace chat's directory stays
            // there; only what SeedDesk made in it is still to reclaim.
            Ok(_) if header.worktrees_on_demand => {
                removal::workspace_holds_reclaimable_entries(&header.worktree)
            }
            Ok(_) => true,
            // An older reaper may have removed the checkout before retiring
            // its artifact stores or Git administration. The archive marker
            // and the two claims below still authorize that idempotent pass.
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => {
                shared.chat_cleanup_problems.report(
                    identity,
                    format!("merge-manager could not inspect archived Mutator chat {identity} worktree: {error:#}"),
                );
                continue;
            }
        };
        if !worktree_present {
            let artifacts_present = match archived_mutator_artifacts_present(
                &shared.paths.git_common_directory,
                identity,
            ) {
                Ok(present) => present,
                Err(error) => {
                    shared.chat_cleanup_problems.report(
                        identity,
                        format!("merge-manager could not inspect archived Mutator chat {identity} artifacts: {error:#}"),
                    );
                    continue;
                }
            };
            if !artifacts_present {
                if registered_worktrees.is_none() {
                    registered_worktrees =
                        Some(registered_worktree_paths(&shared.paths.repository_root)?);
                }
                let registered = registered_worktrees.as_ref().is_some_and(|paths| {
                    paths.contains(mutator_checkout_path(&header).as_os_str().as_bytes())
                });
                if !registered {
                    continue;
                }
            }
        }
        let owner_path = chat_store.join(format!("{identity}{MUTATOR_CHAT_OWNER_LOCK_SUFFIX}"));
        let owner = match try_mutator_workspace_claim(
            &owner_path,
            CrossProcessLockPurpose::MutatorOwnerCleanup,
        ) {
            Ok(Some(owner)) => owner,
            Ok(None) => continue,
            Err(error) => {
                shared.chat_cleanup_problems.report(
                    identity,
                    format!("merge-manager could not inspect archived Mutator chat {identity} owner: {error:#}"),
                );
                continue;
            }
        };
        let Some(worker_reservation) = reserve_mutator_workspace_cleanup(shared) else {
            break;
        };
        let cleanup = ArchivedMutatorChatCleanup {
            chat_store: chat_store.clone(),
            identity: identity.to_owned(),
            header,
            repository_root: shared.paths.repository_root.clone(),
            git_common_directory: shared.paths.git_common_directory.clone(),
            asset_repositories: shared.paths.asset_repositories.clone(),
        };
        let worker_changed = Arc::clone(&shared.changed);
        let problems = Arc::clone(&shared.chat_cleanup_problems);
        let worker_identity = identity.to_owned();
        let spawned = thread::Builder::new()
            .name(format!("merge-manager-workspace-cleanup-{}", &identity[..8]))
            .spawn(move || {
                let _worker_reservation = worker_reservation;
                let _owner = owner;
                let result = clean_archived_mutator_chat(&cleanup, || {});
                let progressed = match result {
                    Ok(progressed) => progressed,
                    Err(error) => {
                        problems.report(
                            &worker_identity,
                            format!("merge-manager could not clean archived Mutator chat {worker_identity}: {error:#}"),
                        );
                        false
                    }
                };
                finish_mutator_workspace_cleanup(_owner, || {
                    drop(_worker_reservation);
                    if progressed {
                        worker_changed.notify_all();
                    }
                });
            });
        if let Err(error) = spawned {
            shared.chat_cleanup_problems.report(
                identity,
                format!("merge-manager could not start archived Mutator cleanup for chat {identity}: {error}"),
            );
        }
    }
    Ok(())
}

/// Retire only Git administration for a missing Mutator checkout whose chat
/// is otherwise still retained. The branch, transcript, acceptance evidence,
/// and VM baseline remain available for the ordinary restore path.
pub(super) fn schedule_absent_mutator_worktree_metadata_cleanup(shared: &Shared) -> Result<()> {
    let registered = registered_worktree_paths(&shared.paths.repository_root)?;
    let chat_store = shared
        .paths
        .git_common_directory
        .join("seeddesk")
        .join(MUTATOR_CHAT_STORE_DIRECTORY);
    if !real_directory_is_present(&chat_store, "Mutator chat store")? {
        return Ok(());
    }
    require_owned_real_directory(&chat_store, "Mutator chat store")?;
    let mut scheduled = 0;
    for entry in fs::read_dir(&chat_store)
        .with_context(|| format!("list Mutator chat store {}", chat_store.display()))?
    {
        if scheduled >= MAX_MUTATOR_METADATA_CLEANUPS_PER_RECONCILE {
            break;
        }
        let entry =
            entry.with_context(|| format!("list Mutator chat store {}", chat_store.display()))?;
        let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
            continue;
        };
        let Some(identity) = name.strip_suffix(MUTATOR_CHAT_LOG_SUFFIX) else {
            continue;
        };
        if mutator_chat_identity(&format!("mutator/{identity}/chat-0")) != Some(identity) {
            continue;
        }
        if fs::symlink_metadata(
            chat_store.join(format!("{identity}{MUTATOR_CHAT_ARCHIVED_SUFFIX}")),
        )
        .is_ok()
        {
            // Archive reconciliation owns this identity and also retires its
            // large stores. Keeping one owner avoids two no-op workers.
            continue;
        }
        let header = match read_mutator_workspace_header(&chat_store, identity) {
            Ok(header) => header,
            Err(error) => {
                shared.chat_cleanup_problems.report(
                    identity,
                    format!("merge-manager could not read Mutator chat {identity} for metadata cleanup: {error:#}"),
                );
                continue;
            }
        };
        let checkout = mutator_checkout_path(&header);
        if fs::symlink_metadata(&checkout).is_ok()
            || !registered.contains(checkout.as_os_str().as_bytes())
        {
            continue;
        }
        if let Err(error) =
            validate_mutator_worktree_location(&shared.paths.repository_root, identity, &header)
        {
            shared.chat_cleanup_problems.report(
                identity,
                format!(
                    "merge-manager refused Mutator chat {identity} metadata cleanup: {error:#}"
                ),
            );
            continue;
        }
        let owner_path = chat_store.join(format!("{identity}{MUTATOR_CHAT_OWNER_LOCK_SUFFIX}"));
        let owner = match try_mutator_workspace_claim(
            &owner_path,
            CrossProcessLockPurpose::MutatorOwnerCleanup,
        ) {
            Ok(Some(owner)) => owner,
            Ok(None) => continue,
            Err(error) => {
                shared.chat_cleanup_problems.report(
                    identity,
                    format!("merge-manager could not inspect Mutator chat {identity} owner for metadata cleanup: {error:#}"),
                );
                continue;
            }
        };
        let Some(worker_reservation) = reserve_mutator_workspace_cleanup(shared) else {
            break;
        };
        let lifecycle_path =
            chat_store.join(format!("{identity}{MUTATOR_CHAT_WORKSPACE_LOCK_SUFFIX}"));
        let process_path = chat_store.join(format!("{identity}{MUTATOR_CHAT_PROCESS_LOCK_SUFFIX}"));
        let repository_root = shared.paths.repository_root.clone();
        let worker_chat_store = chat_store.clone();
        let worker_changed = Arc::clone(&shared.changed);
        let problems = Arc::clone(&shared.chat_cleanup_problems);
        let worker_identity = identity.to_owned();
        let spawned = thread::Builder::new()
            .name(format!(
                "merge-manager-worktree-metadata-cleanup-{}",
                &identity[..8]
            ))
            .spawn(move || {
                let _worker_reservation = worker_reservation;
                let _owner = owner;
                let result = (|| -> Result<bool> {
                    let Some(_processes) = try_mutator_workspace_claim(
                        &process_path,
                        CrossProcessLockPurpose::ChatProcessExclusion,
                    )? else {
                        return Ok(false);
                    };
                    let Some(lifecycle) = try_mutator_workspace_claim(
                        &lifecycle_path,
                        CrossProcessLockPurpose::MutatorWorkspaceCleanup,
                    )? else {
                        return Ok(false);
                    };
                    let removed = remove_absent_mutator_worktree_metadata(
                        &repository_root,
                        &worker_identity,
                        &header,
                    );
                    let settled =
                        settle_mutator_archive_requests(&worker_chat_store, &worker_identity, &lifecycle);
                    let removed = removed?;
                    settled?;
                    if removed {
                        eprintln!(
                            "merge-manager retired stale Mutator worktree metadata for chat {worker_identity}"
                        );
                    }
                    Ok(removed)
                })();
                let progressed = match result {
                    Ok(progressed) => progressed,
                    Err(error) => {
                        problems.report(
                            &worker_identity,
                            format!("merge-manager could not clean Mutator chat {worker_identity} worktree metadata: {error:#}"),
                        );
                        false
                    }
                };
                finish_mutator_workspace_cleanup(_owner, || {
                    drop(_worker_reservation);
                    if progressed {
                        worker_changed.notify_all();
                    }
                });
            });
        match spawned {
            Ok(_) => scheduled += 1,
            Err(error) => {
                shared.chat_cleanup_problems.report(
                    identity,
                    format!("merge-manager could not start worktree metadata cleanup for chat {identity}: {error}"),
                );
            }
        }
    }
    Ok(())
}
