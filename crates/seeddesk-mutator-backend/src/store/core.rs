use super::*;
use crate::{
    chat_attachment_directory, continue_attachment_janitor, create_or_verify_real_subdirectory,
    diagnostic_line, require_owned_real_directory, resolve_canonical_repository,
    restrict_directory_mode, shared_seeddesk_state_directory, SHARED_CHAT_STORE_DIRECTORY,
};
use anyhow::{Context, Result};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
};

/// Broker-owned build proofs live here, below the shared Git state that every
/// agent and candidate harness sees only as an empty tmpfs.
pub const BUILD_PROOF_DIRECTORY_NAME: &str =
    seeddesk_workflow::merge_manager_protocol::MUTATOR_BUILD_PROOF_DIRECTORY;
/// Stable repo-scoped copy of this binary refreshed by the guardian on Mutator start so callers
/// avoid generation directory paths.
/// Shared protocol with the merge manager, which reaches the harness wishlist through it.
pub const REPOSITORY_COMMAND_LINE_CLIENT_NAME: &str =
    seeddesk_workflow::merge_manager_protocol::MUTATOR_COMMAND_LINE_CLIENT;

/// Host-terminal counterpart of `PREPARE_CHAT_CLIENT_ARGUMENT` (skips the consent card since host
/// commands already carry the user's authority).
/// Commits a dormant chat only; never starts its provider, which only a person's press in the
/// Mutator window does.
pub const PREPARE_CHAT_CLI_ARGUMENT: &str = "--seeddesk-mutator-prepare-chat-cli";
/// Host-terminal mode for a Codex CLI, Claude Code, or Antigravity CLI conversation to message a
/// chat it prepared with `PREPARE_CHAT_CLI_ARGUMENT`.
/// Enforces that only that conversation may write to that chat.
pub const MESSAGE_CHAT_CLI_ARGUMENT: &str = "--seeddesk-mutator-message-chat-cli";
/// The durable chat-history directory below `<git-common-dir>/seeddesk/`,
/// shared by every Mutator window of the repository like the merge manager's
/// state directory beside it.
pub const CHAT_STORE_DIRECTORY_NAME: &str = SHARED_CHAT_STORE_DIRECTORY;
pub use seeddesk_mutator_paint::is_chat_identity;
#[derive(Clone, Debug)]
pub struct ChatStore {
    pub directory: PathBuf,
    pub shared_state_directory: PathBuf,
    pub stage_janitor: Arc<Mutex<ChatStageJanitorState>>,
    pub chat_discovery: Arc<Mutex<ChatDiscoveryScanState>>,
    pub sidecar_durability: Arc<Mutex<SidecarDurabilityState>>,
    pub chat_changes: Arc<Mutex<ChatChangeNoticeState>>,
    pub pending_chat_publications: Arc<Mutex<BTreeMap<String, PathBuf>>>,
}
impl ChatStore {
    /// The chat store's directory for `canonical_root`, resolved exactly as
    /// [`Self::open`] resolves it, with no other effect: nothing is captured,
    /// created in it or cleaned up.
    pub fn directory_for(canonical_root: &Path) -> Result<PathBuf> {
        let (_, common_git_directory) = resolve_canonical_repository(canonical_root)?;
        let shared_state_directory = shared_seeddesk_state_directory(&common_git_directory)?;
        Ok(shared_state_directory.join(CHAT_STORE_DIRECTORY_NAME))
    }

    /// Copies this process's standard error into the repository's component
    /// log below `common_git_directory`, unless a Quarantine chat's host
    /// sealed it into its private file, which nothing else may copy.
    pub fn capture_component_stderr(common_git_directory: &Path) {
        if crate::stderr_is_sealed() {
            return;
        }
        let _ = seeddesk_workflow::component_logs::capture_stderr(common_git_directory, "mutator");
    }

    pub fn open(canonical_root: &Path) -> Result<Self> {
        let (_, common_git_directory) = resolve_canonical_repository(canonical_root)?;
        let shared_state_directory = shared_seeddesk_state_directory(&common_git_directory)?;
        #[cfg(not(any(test, feature = "test-support")))]
        Self::capture_component_stderr(&common_git_directory);
        let directory = create_or_verify_real_subdirectory(
            &shared_state_directory,
            Path::new(CHAT_STORE_DIRECTORY_NAME),
            "shared Mutator chat-history store",
        )?;
        require_owned_real_directory(&directory, "shared Mutator chat-history store")?;
        restrict_directory_mode(&directory, 0o700, "shared Mutator chat-history store")?;
        let store = Self {
            directory,
            shared_state_directory,
            stage_janitor: Arc::new(Mutex::new(ChatStageJanitorState::default())),
            chat_discovery: Arc::new(Mutex::new(ChatDiscoveryScanState::default())),
            sidecar_durability: Arc::new(Mutex::new(SidecarDurabilityState::default())),
            chat_changes: Arc::new(Mutex::new(ChatChangeNoticeState::default())),
            pending_chat_publications: Arc::new(Mutex::new(BTreeMap::new())),
        };
        // Cleanup is opportunistic, bounded, and never makes the actual chat
        // store unavailable. A read-only filesystem may prevent removal, but
        // cannot justify hiding every already-published conversation.
        match store.cleanup_abandoned_chat_stages() {
            Ok(cleanup) if cleanup.more_possible || cleanup.deferred_publications > 0 => {
                let janitor = store.clone();
                if let Err(error) = thread::Builder::new()
                    .name("mutator-stage-janitor".to_owned())
                    .spawn(move || {
                        match janitor.finish_chat_stage_traversal(cleanup.deferred_publications > 0)
                        {
                            Ok(true) => {}
                            Ok(false) => {
                                let _ = diagnostic_line(
                                    "mutator_chat_stage_janitor_deferred reason=pass_limit\n"
                                        .to_owned(),
                                );
                            }
                            Err(error) => {
                                let _ = diagnostic_line(format!(
                                    "mutator_chat_stage_janitor_failed reason={}\n",
                                    serde_json::to_string(&format!("{error:#}"))
                                        .unwrap_or_default()
                                ));
                            }
                        }
                    })
                {
                    let _ = diagnostic_line(format!(
                        "mutator_chat_stage_janitor_start_failed reason={}\n",
                        serde_json::to_string(&error.to_string()).unwrap_or_default()
                    ));
                }
            }
            Ok(_) => {}
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_chat_stage_janitor_failed reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
        // One janitor per process resumes the attachment traversal in
        // progress; an open while it is running adds nothing to it.
        continue_attachment_janitor(&store);
        Ok(store)
    }
    /// Where one chat's pasted pictures and dropped files are written, which
    /// is also the one place its agent may read them from.
    pub fn attachment_directory(&self, identity: &str) -> Result<PathBuf> {
        chat_attachment_directory(&self.shared_state_directory, identity)
    }

    pub fn build_proof_path(&self, identity: &str) -> Result<PathBuf> {
        let common = self
            .shared_state_directory
            .parent()
            .context("chat state has no Git directory")?;
        Ok(
            seeddesk_workflow::worktree_storage::artifacts::chat_payload_root(common, identity)?
                .join(BUILD_PROOF_DIRECTORY_NAME)
                .join(identity),
        )
    }

    pub fn log_path(&self, identity: &str) -> PathBuf {
        self.directory.join(format!("{identity}{CHAT_LOG_SUFFIX}"))
    }

    pub fn name_path(&self, identity: &str) -> PathBuf {
        self.directory.join(format!("{identity}{CHAT_NAME_SUFFIX}"))
    }

    pub fn session_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_SESSION_SUFFIX}"))
    }

    pub fn mixed_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_MIXED_SUFFIX}"))
    }

    pub fn pi_model_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_PI_MODEL_SUFFIX}"))
    }

    pub fn owner_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_OWNER_SUFFIX}"))
    }

    pub fn prepare_chat_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_PREPARE_CHAT_SUFFIX}"))
    }

    pub fn diagnostic_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_DIAGNOSTIC_SUFFIX}"))
    }
}
