//! Bubblewrap construction and sandbox-specific command wrappers.

use crate::agent_attachment_store;
use crate::append_provider_state_masks;
use crate::brokered_build_provider_state_masks;
use crate::configure_brokered_build_environment;
use crate::diagnostic_timing;
use crate::elapsed_milliseconds;
use crate::performance_record_binding;
use crate::vm_bridge;
use crate::AgentModel;
use crate::BuildArtifactHandoff;
use crate::BuildBrokerAccess;
use crate::ChatAgent;
use crate::MutatorSettingsStore;
use crate::SandboxCommand;
use crate::CHAT_STORE_DIRECTORY_NAME;
use crate::{SOAK_CLIENT_ENV, SOAK_CREDENTIAL_ENV, SOAK_SOCKET_ENV};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::{
    gate_history::{COMPONENT_STORE_ENV, PROOF_STORE_ENV, TREE_CHECK_CACHE_ENV},
    sandbox::resolver_binding,
    spawner::{ChildValue, Slot, SlotRange},
};
use seeddesk_workflow::gate_slots::{SHARED_STATE_ENV, TEST_WORKER_CGROUP_ENV};
use std::{
    fs::{self, File, OpenOptions},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, RawFd},
        unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use super::environment::{
    agent_home_directory, AGENT_CHAT_LOGS_ENV, AGENT_WORKSPACE_ENV, AGENT_WORKTREES_ENV,
    ARTIFACT_HANDOFF_CREDENTIAL_ENV, ARTIFACT_HANDOFF_SOCKET_ENV, ARTIFACT_QUARANTINE_ENV,
    ARTIFACT_QUARANTINE_PATH, BUILD_BROKER_ACTIVE_ENV, BUILD_BROKER_CLIENT_ENV,
    BUILD_BROKER_CREDENTIAL_ENV, BUILD_BROKER_SOCKET_ENV, CANONICAL_SOURCE_ENV,
    DIAGNOSTIC_PORTAL_CLIENT_ENV, DIAGNOSTIC_PORTAL_CREDENTIAL_ENV, DIAGNOSTIC_PORTAL_SOCKET_ENV,
    GATE_MACHINERY_COMMIT_ENV, GATE_MACHINERY_ENV, ISOLATED_VALIDATION_ENV,
    PICTURE_PORTAL_CLIENT_ENV, PICTURE_PORTAL_CREDENTIAL_ENV, PICTURE_PORTAL_SOCKET_ENV,
    PREPARE_CHAT_AGENT_ENV, PREPARE_CHAT_CLIENT_ENV, PREPARE_CHAT_CREDENTIAL_ENV,
    PREPARE_CHAT_SOCKET_ENV, SHARED_VM_CACHE_ENV, VALIDATION_VM_CACHE_ENV, VALIDATION_VM_LOCK_ENV,
};
use super::model::{ChatWorkspace, WorkspaceLayout, NO_WORKTREE_SENTENCE};
use super::paths::{
    anchor_sandbox_bind_directory, create_or_verify_private_subdirectory,
    create_or_verify_real_subdirectory, require_real_directory, require_real_subdirectory,
};
use super::storage::{
    agent_asset_repository_builds_directory, agent_chat_log_paths, agent_check_history_directory,
    agent_flake_hunt_directory, agent_merge_history_directory, agent_merge_manager_directory,
    agent_release_checks_directory, agent_worktree_storage_paths, ensure_component_store,
    ensure_gate_history_record, ensure_proof_store, ensure_tree_check_cache,
    ensure_vm_acceptance_lock, shared_seeddesk_state_directory, sync_agent_chat_view,
};

/// Set beside the Flake Gate client when it takes `--keep-going`, so
/// `scripts/flake-gate.sh` refuses `KEEP_GOING=1` plainly under a Mutator
/// whose client would not.
pub const FLAKE_GATE_KEEP_GOING_ENV: &str = "SEEDDESK_MUTATOR_FLAKE_GATE_KEEP_GOING";

#[derive(Default)]
pub struct BuildSandboxBindings<'a> {
    pub read_only_source: bool,
    pub artifact_handoff: Option<&'a BuildArtifactHandoff>,
    pub process_lease_fd: Option<RawFd>,
    pub diagnostic_inputs: Option<(&'a crate::gate::diagnostic_inputs::InputSnapshot, &'a Path)>,
    pub broker_mounts: Option<&'a [BrokerMount]>,
}

/// A broker-owned directory capability; no transport deserializes this type.
/// The source inode remains pinned through spawn and is checked again there.
#[derive(Clone, Debug)]
pub struct BrokerMount {
    source: PathBuf,
    destination: PathBuf,
    writable: bool,
    pin: Arc<File>,
}

impl BrokerMount {
    #[cfg(any(test, feature = "test-support"))]
    pub fn directory_binding(
        &self,
        source: &Path,
        destination: &Path,
    ) -> std::io::Result<Option<(u64, u64)>> {
        if self.source != source || self.destination != destination {
            return Ok(None);
        }
        self.validate()?;
        let node = self.pin.metadata()?;
        Ok(Some((node.dev(), node.ino())))
    }

    pub fn directory(source: &Path, destination: &Path, writable: bool) -> Result<Self> {
        for path in [source, destination] {
            ensure!(
                path.is_absolute()
                    && path.components().all(|part| matches!(
                        part,
                        std::path::Component::RootDir | std::path::Component::Normal(_)
                    )),
                "a broker mount requires an absolute directory without traversal"
            );
        }
        let pin = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(source)?;
        let mount = Self {
            source: source.to_owned(),
            destination: destination.to_owned(),
            writable,
            pin: Arc::new(pin),
        };
        mount.validate()?;
        Ok(mount)
    }

    pub fn validate(&self) -> std::io::Result<()> {
        let pinned = self.pin.metadata()?;
        let named = fs::symlink_metadata(&self.source)?;
        if !named.is_dir() || (pinned.dev(), pinned.ino()) != (named.dev(), named.ino()) {
            return Err(std::io::Error::other(
                "the broker's pinned mount source was replaced",
            ));
        }
        Ok(())
    }

    pub(crate) fn place(&self) -> std::io::Result<(PathBuf, seeddesk_tool_sandbox::Identity)> {
        Ok((
            self.destination.clone(),
            seeddesk_tool_sandbox::Identity::of_descriptor(self.pin.as_fd())?,
        ))
    }

    pub fn arguments(&self, shared: &Path) -> std::io::Result<Vec<ChildValue>> {
        self.validate()?;
        let mut arguments = Vec::new();
        if self.destination.starts_with(shared) {
            if let Some(parent) = self.destination.parent() {
                arguments.extend([ChildValue::from("--dir"), ChildValue::from(parent)]);
            }
        }
        arguments.extend([
            ChildValue::from(if self.writable {
                "--bind-fd"
            } else {
                "--ro-bind-fd"
            }),
            ChildValue::opened_number(self.pin.as_fd())?,
            ChildValue::from(&self.destination),
        ]);
        Ok(arguments)
    }
}

/// One file or folder given to a chat, opened for its sandbox to bind at
/// its own path.
pub(crate) struct OpenedPathGrant {
    pub(crate) path: PathBuf,
    pub(crate) writable: bool,
    pub(crate) file: File,
}

/// A read-only file an agent sandbox shows its provider below `/run`, whose
/// bytes reach the sandbox through an inherited descriptor. Only its path is
/// on a command line, which every account can read.
pub(crate) struct ProviderFile<'a> {
    pub path: &'static str,
    pub contents: &'a [u8],
}

struct WorkspaceSandboxPolicy<'a> {
    read_only_source: bool,
    broker_mounts: &'a [BrokerMount],
    build_access: Option<&'a BuildBrokerAccess>,
    diagnostic_inputs: Option<&'a crate::gate::diagnostic_inputs::InputSnapshot>,
    diagnostic_scratch: Option<&'a Path>,
    expose_agent_state: bool,
    provider_state: Option<&'a crate::agents::ProviderState>,
    allow_vm_hardware: bool,
    artifact_handoff: Option<&'a BuildArtifactHandoff>,
    process_lease_fd: Option<RawFd>,
    proof_store: ProofStoreAccess,
    component_store: ProofStoreAccess,
    /// Whether the sandbox receives the non-authoritative tree-check memo cache
    /// writable (`<common>/seeddesk/tree-check-cache/`).
    tree_check_cache: bool,
    gate_runner: bool,
    /// Whether the sandbox is offered canonical's gate machinery.
    gate_machinery: bool,
    /// Delegated background cgroup directory for build sandboxes using the Test Worker Pool (which
    /// gives each job a child). Never exposed to agent sandboxes.
    test_worker_group: Option<PathBuf>,
    application: Option<SandboxApplication<'a>>,
    provider_files: &'a [ProviderFile<'a>],
}

#[derive(Clone, Copy)]
pub(super) struct SandboxApplication<'a> {
    pub(super) executable: RawFd,
    pub(super) wayland: RawFd,
    pub(super) fonts: Option<BorrowedFd<'a>>,
}

pub(super) const SANDBOX_APPLICATION_PATH: &str = "/tmp/seeddesk-sandbox-application";
pub(super) const SANDBOX_SHARED_FONTS_PATH: &str = "/run/seeddesk/fonts";

/// Delegated background cgroup directory bound by build sandboxes for the Test Worker Pool. Tests
/// only see a group they configure themselves (default None) so no test binds the host's.
pub fn delegated_test_worker_group() -> Option<PathBuf> {
    #[cfg(not(any(test, feature = "test-support")))]
    {
        seeddesk_workflow::gate_slots::delegated_test_worker_group()
    }
    #[cfg(any(test, feature = "test-support"))]
    {
        TEST_BACKGROUND_WORK_GROUP
            .with(|group| group.borrow().clone())
            .filter(|group| seeddesk_workflow::gate_slots::test_worker_group_is_delegated(group))
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static TEST_BACKGROUND_WORK_GROUP: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_BACKGROUND_WORK_STATUS_PATH: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
    /// Override for the host `SEEDDESK_FONT_DIRECTORY` read by sandbox setup:
    /// `None` reads the process environment, `Some(None)` simulates an unset
    /// variable, and `Some(Some(path))` simulates that host directory.
    pub(crate) static TEST_SHARED_FONT_DIRECTORY: std::cell::RefCell<Option<Option<PathBuf>>> =
        const { std::cell::RefCell::new(None) };
}

fn configured_shared_font_directory() -> Option<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(directory) = TEST_SHARED_FONT_DIRECTORY.with(|value| value.borrow().clone()) {
        return directory.filter(|path| !path.as_os_str().is_empty());
    }
    std::env::var_os(seeddesk_ui::text_layout::fonts::FONT_DIRECTORY_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Open the host's shared font directory without following links, verifying
/// that it holds a readable regular `cjk.otf` before exposing it read-only to
/// sandboxed processes.
pub(super) fn open_shared_fonts_directory() -> Result<Option<File>> {
    let Some(path) = configured_shared_font_directory() else {
        return Ok(None);
    };
    open_shared_fonts_directory_at(&path).map(Some)
}

fn open_shared_fonts_directory_at(path: &Path) -> Result<File> {
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("open SeedDesk shared font directory {}", path.display()))?;
    let pinned_cjk = seeddesk_workflow::credential_mirror::pinned_directory_path(&directory)
        .join(seeddesk_ui::text_layout::fonts::CJK_INSTALLED);
    let cjk = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&pinned_cjk)
        .with_context(|| {
            format!(
                "open {} in SeedDesk shared font directory {}",
                seeddesk_ui::text_layout::fonts::CJK_INSTALLED,
                path.display()
            )
        })?;
    let metadata = cjk.metadata().with_context(|| {
        format!(
            "inspect {} in SeedDesk shared font directory {}",
            seeddesk_ui::text_layout::fonts::CJK_INSTALLED,
            path.display()
        )
    })?;
    ensure!(
        metadata.is_file(),
        "{} in SeedDesk shared font directory {} must be a regular file",
        seeddesk_ui::text_layout::fonts::CJK_INSTALLED,
        path.display()
    );
    Ok(directory)
}

fn bind_shared_fonts(
    command: &mut Command,
    binds: &mut crate::gate::DescriptorBinds,
    descriptor: Option<BorrowedFd<'_>>,
) -> Result<()> {
    match descriptor {
        Some(fonts) => {
            binds.bind(command, fonts, Path::new(SANDBOX_SHARED_FONTS_PATH), false)?;
            command.env(
                seeddesk_ui::text_layout::fonts::FONT_DIRECTORY_ENV,
                SANDBOX_SHARED_FONTS_PATH,
            );
        }
        None => {
            command.env_remove(seeddesk_ui::text_layout::fonts::FONT_DIRECTORY_ENV);
        }
    }
    Ok(())
}

pub(crate) fn background_work_status_path() -> Option<PathBuf> {
    #[cfg(not(test))]
    {
        seeddesk_core::resource_control::background_work_status_path()
    }
    #[cfg(test)]
    {
        TEST_BACKGROUND_WORK_STATUS_PATH.with(|path| path.borrow().clone())
    }
}

pub(crate) fn require_background_work_for_heavy_job(job_description: &str) -> Result<()> {
    seeddesk_core::resource_control::require_background_work_for_heavy_job_at(
        background_work_status_path().as_deref(),
        job_description,
    )
}

/// Proof and component store access: gates, Flake Gate, and make focused read proofs (make
/// gate-info, make flake-gate-info), while other diagnostics get None so they neither rely on nor
/// leave proofs.
/// Component store mirrors proof store except make vm-build gets it writable (entries are outputs,
/// not proofs) and make focused gets both read-only (make job consumes kept components).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProofStoreAccess {
    None,
    ReadOnly,
    ReadWrite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildSandboxResources {
    allow_vm_hardware: bool,
    /// How this build is shown the Test Job proof store: always read-only for
    /// gates and focused commands (`SDScheduler` is the sole authoritative proof
    /// writer on the host), and absent for every other diagnostic.
    proof_store: ProofStoreAccess,
    /// Shared component store access: writable for gates and make vm-build (whose bundle uses gate
    /// component jobs); read-only for make focused (as make job consumes kept components).
    component_store: ProofStoreAccess,
    /// Whether the build receives the non-authoritative tree-check memo cache
    /// writable (`SEEDDESK_TREE_CHECK_CACHE`), kept outside the read-only
    /// proof store.
    tree_check_cache: bool,
    /// Whether the build reaches the host gate runner socket (local or remote gate runner server):
    /// granted to authoritative gates, Flake Gate, make focused, and make test-vm.
    gate_runner: bool,
    /// Whether to offer canonical's newest gate machinery (scripts/test-all.sh runs it via
    /// scripts/gate_machinery.py when compatible). Authoritative gates only so landed fixes reach
    /// all chats; others run the branch's own.
    gate_machinery: bool,
}

impl BuildSandboxResources {
    pub const AUTHORITATIVE_GATE: Self = Self {
        allow_vm_hardware: true,
        proof_store: ProofStoreAccess::ReadOnly,
        component_store: ProofStoreAccess::ReadWrite,
        tree_check_cache: true,
        gate_runner: true,
        gate_machinery: true,
    };
    /// The Flake Gate: five runs of every `tests` job a changed test file
    /// names, each passing run recorded by `SDScheduler` in the shared store.
    /// The sandbox itself sees `proofs/` strictly read-only.
    pub const FLAKE_GATE: Self = Self {
        allow_vm_hardware: true,
        proof_store: ProofStoreAccess::ReadOnly,
        component_store: ProofStoreAccess::ReadWrite,
        tree_check_cache: true,
        gate_runner: true,
        gate_machinery: false,
    };
    /// `make vm-build`: builds the VM lab bundle through `SDScheduler`.
    pub const VM_LAB_BUILD: Self = Self {
        allow_vm_hardware: false,
        proof_store: ProofStoreAccess::None,
        component_store: ProofStoreAccess::ReadWrite,
        tree_check_cache: false,
        gate_runner: true,
        gate_machinery: false,
    };
    pub const VM_DIAGNOSTIC: Self = Self {
        allow_vm_hardware: true,
        proof_store: ProofStoreAccess::None,
        component_store: ProofStoreAccess::None,
        tree_check_cache: false,
        gate_runner: true,
        gate_machinery: false,
    };
    /// Manual fresh-install diagnostic: gets KVM and SDScheduler admission with neither acceptance
    /// store and no bound cache folder.
    /// SDScheduler keeps ISO and base images in its named cache, selected only by the request's
    /// --cache word.
    pub const FRESH_INSTALL_DIAGNOSTIC: Self = Self {
        allow_vm_hardware: true,
        proof_store: ProofStoreAccess::None,
        component_store: ProofStoreAccess::None,
        tree_check_cache: false,
        gate_runner: true,
        gate_machinery: false,
    };
    /// Reconcile a stopped diagnostic's own files after its guest is gone.
    pub const DIAGNOSTIC_CLEANUP: Self = Self {
        allow_vm_hardware: false,
        proof_store: ProofStoreAccess::None,
        component_store: ProofStoreAccess::None,
        tree_check_cache: false,
        gate_runner: false,
        gate_machinery: false,
    };
    /// `make test-all-profile`: every job once through `SDScheduler`, ignoring
    /// proofs and writing none, so it is shown no proof store and builds what
    /// it examines.
    pub const FULL_REPOSITORY_DIAGNOSTIC: Self = Self {
        allow_vm_hardware: true,
        proof_store: ProofStoreAccess::None,
        component_store: ProofStoreAccess::None,
        tree_check_cache: false,
        gate_runner: true,
        gate_machinery: false,
    };
    /// make focused: broker-waited agent command with read-only stores and no VM hardware (so VM
    /// jobs fail as in the agent shell; use make test-vm to boot a guest).
    /// Unlike the agent sandbox, it reaches the gate runner service to place commands like the
    /// chat's gates.
    pub const FOCUSED_COMMAND: Self = Self {
        allow_vm_hardware: false,
        proof_store: ProofStoreAccess::ReadOnly,
        component_store: ProofStoreAccess::ReadOnly,
        tree_check_cache: false,
        gate_runner: true,
        gate_machinery: false,
    };
}

impl ChatWorkspace {
    /// The ordinary agent filesystem policy, plus a pinned application and an
    /// already-connected display descriptor. No runtime directory or desktop
    /// control socket is restored to the filesystem.
    pub(super) fn sandboxed_application_command(
        &self,
        application: SandboxApplication<'_>,
        arguments: &[String],
        chat_id: u64,
        build_access: &BuildBrokerAccess,
    ) -> Result<SandboxCommand> {
        if let Some(reason) = crate::coordination::quarantine_refusal(
            &crate::ChatStore::open(&self.canonical_root)?,
            &self.identity,
        ) {
            bail!(reason);
        }
        self.write_workspace_files()?;
        self.sandboxed_workspace_command(
            Path::new(SANDBOX_APPLICATION_PATH),
            arguments,
            chat_id,
            WorkspaceSandboxPolicy {
                read_only_source: false,
                broker_mounts: &[],
                diagnostic_inputs: None,
                diagnostic_scratch: None,
                build_access: Some(build_access),
                expose_agent_state: true,
                allow_vm_hardware: false,
                artifact_handoff: None,
                process_lease_fd: None,
                proof_store: ProofStoreAccess::ReadOnly,
                component_store: ProofStoreAccess::ReadOnly,
                tree_check_cache: false,
                gate_runner: false,
                gate_machinery: false,
                test_worker_group: None,
                application: Some(application),
                provider_state: None,
                provider_files: &[],
            },
        )
    }

    fn configure_workspace(&self, command: &mut Command, chat_id: u64, working_directory: &Path) {
        // Keep CARGO_TARGET_DIR in the chat directory so ordinary Cargo commands before
        // open_worktree never pre-create the worktree directory.
        // SeedDesk's Cargo wrapper supplies its own target directory.
        let cargo_target = self.directory.join("target");
        command
            .current_dir(working_directory)
            .env("SEEDDESK_PROJECT_ROOT", &self.path)
            .env("CARGO_TARGET_DIR", cargo_target)
            .env("SEEDDESK_CANONICAL_PROJECT_ROOT", &self.canonical_root)
            .env("SEEDDESK_MUTATOR_WORKTREE", &self.path)
            .env("SEEDDESK_MUTATOR_CHAT_ID", chat_id.to_string())
            .env("SEEDDESK_MUTATOR_BASE_OID", &self.base_oid)
            .env("SEEDDESK_MUTATOR_BASE_BRANCH", &self.base_branch)
            .env("SEEDDESK_MUTATOR_BRANCH", &self.branch);
        match self.layout {
            WorkspaceLayout::Workspace => {
                command.env(AGENT_WORKSPACE_ENV, &self.directory);
            }
            WorkspaceLayout::Worktree => {
                command.env_remove(AGENT_WORKSPACE_ENV);
            }
        }
    }

    pub fn sandboxed_agent_command(
        &self,
        executable: &Path,
        arguments: &[String],
        chat_id: u64,
        model: AgentModel,
        build_access: &BuildBrokerAccess,
        process_lease_fd: Option<RawFd>,
    ) -> Result<SandboxCommand> {
        self.sandboxed_agent_command_with_provider_state(
            executable,
            arguments,
            chat_id,
            model,
            build_access,
            process_lease_fd,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sandboxed_agent_command_with_provider_state(
        &self,
        executable: &Path,
        arguments: &[String],
        chat_id: u64,
        model: AgentModel,
        build_access: &BuildBrokerAccess,
        process_lease_fd: Option<RawFd>,
        provider_state: Option<&crate::agents::ProviderState>,
    ) -> Result<SandboxCommand> {
        self.sandboxed_agent_command_with_provider_state_and_egress(
            executable,
            arguments,
            chat_id,
            model,
            build_access,
            process_lease_fd,
            provider_state,
            None,
            &[],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sandboxed_agent_command_with_provider_state_and_egress(
        &self,
        executable: &Path,
        arguments: &[String],
        chat_id: u64,
        model: AgentModel,
        build_access: &BuildBrokerAccess,
        process_lease_fd: Option<RawFd>,
        provider_state: Option<&crate::agents::ProviderState>,
        egress_socket: Option<&Path>,
        provider_files: &[ProviderFile<'_>],
    ) -> Result<SandboxCommand> {
        let store = crate::ChatStore::open(&self.canonical_root)?;
        match store.quarantine_state(&self.identity) {
            crate::store::QuarantineState::Absent => {}
            crate::store::QuarantineState::Unreadable => {
                bail!(crate::coordinator_tools::QuarantineToolRole::Unreadable.refusal());
            }
            crate::store::QuarantineState::Quarantine(record) => {
                let mut command = self.sandboxed_quarantine_agent_command(
                    executable,
                    arguments,
                    chat_id,
                    model,
                    build_access,
                    process_lease_fd,
                    provider_state,
                    egress_socket,
                    &record,
                    provider_files,
                )?;
                command.quarantine_stderr(store.quarantine_stderr_path(&self.identity));
                return Ok(command);
            }
        }
        if let Err(error) = self.write_workspace_files() {
            let _ = crate::diagnostic_line(format!(
                "mutator_workspace_files_unwritten chat={} error={:?}\n",
                self.identity,
                format!("{error:#}")
            ));
        }
        let mut command = self.sandboxed_workspace_command(
            executable,
            arguments,
            chat_id,
            WorkspaceSandboxPolicy {
                read_only_source: false,
                broker_mounts: &[],
                diagnostic_inputs: None,
                diagnostic_scratch: None,
                build_access: Some(build_access),
                expose_agent_state: true,
                provider_state,
                allow_vm_hardware: false,
                artifact_handoff: None,
                process_lease_fd,
                proof_store: ProofStoreAccess::ReadOnly,
                component_store: ProofStoreAccess::ReadOnly,
                tree_check_cache: false,
                gate_runner: false,
                gate_machinery: false,
                test_worker_group: None,
                application: None,
                provider_files,
            },
        )?;
        command.env("PATH", crate::agents::provider_search_path(executable)?);
        command.env(
            PREPARE_CHAT_AGENT_ENV,
            serde_json::to_string(&ChatAgent::chosen(model))
                .context("encode the invoking model for prepared chats")?,
        );
        let shared_state_directory = shared_seeddesk_state_directory(&self.common_git_directory)?;
        let chat_logs = shared_state_directory.join(CHAT_STORE_DIRECTORY_NAME);
        command.env(AGENT_CHAT_LOGS_ENV, chat_logs);
        Ok(command)
    }

    /// Directories an agent may pass to app calls (bound at their own paths): workspace/worktrees,
    /// all chats' sent attachments (never drafts), Settings read-only folders, chat grants, and
    /// gate .artifacts.
    /// Excludes private sandbox state; Quarantine chats pass no files.
    pub fn agent_file_roots(&self) -> Result<crate::window_control::FileRoots> {
        let store = crate::ChatStore::open(&self.canonical_root)?;
        if !matches!(
            store.quarantine_state(&self.identity),
            crate::store::QuarantineState::Absent
        ) {
            return Ok(crate::window_control::FileRoots::default());
        }
        let mut roots = vec![self.directory.clone(), self.path.clone()];
        roots.extend(
            self.app_worktrees
                .iter()
                .map(|worktree| worktree.path.clone()),
        );
        let mut hidden = vec![self.directory.join(self.sandbox_state_relative())];
        let shared_state_directory = shared_seeddesk_state_directory(&self.common_git_directory)?;
        let (attachments, drafts) = agent_attachment_store(&shared_state_directory)?;
        roots.push(attachments);
        hidden.push(drafts);
        roots.extend(MutatorSettingsStore::open(&self.canonical_root)?.stored_read_only_mounts()?);
        roots.extend(
            store
                .effective_path_access(&self.identity)
                .unwrap_or_default()
                .into_iter()
                .filter(|grant| grant.access.is_some())
                .map(|grant| grant.path),
        );
        if let Some(checkout) = self.gate_checkout_path() {
            roots.push(checkout.join(".artifacts"));
        }
        roots.sort();
        roots.dedup();
        Ok(crate::window_control::FileRoots::new(roots, hidden))
    }

    /// Opens this chat's path grants via crate::open_chat_path_grant, omitting any that are
    /// missing, changed since addition, inside storages, or no longer held by the granting
    /// coordinator.
    /// What the sandbox shows can only be less than what the chat was given.
    pub(crate) fn opened_chat_path_grants(&self, storages: &[PathBuf]) -> Vec<OpenedPathGrant> {
        let unshown = |reason: &str| {
            let _ = crate::diagnostic_line(format!(
                "mutator_chat_path_grant_unshown chat={} reason={}\n",
                self.identity,
                serde_json::to_string(reason).unwrap_or_default()
            ));
        };
        let grants = match crate::ChatStore::open(&self.canonical_root)
            .and_then(|store| store.effective_path_access(&self.identity))
        {
            Ok(grants) => grants,
            Err(error) => {
                unshown(&format!("{error:#}"));
                return Vec::new();
            }
        };
        let mut opened = Vec::with_capacity(grants.len());
        for grant in grants {
            let Some(access) = grant.access else {
                unshown("its coordinator has no access");
                continue;
            };
            if storages
                .iter()
                .any(|storage| crate::store::paths_overlap(storage, &grant.path))
            {
                unshown("Mutator worktree storage");
                continue;
            }
            match crate::open_chat_path_grant(
                &grant.path,
                grant.kind,
                access,
                &self.canonical_root,
                &self.common_git_directory,
            ) {
                Ok(file) => opened.push(OpenedPathGrant {
                    path: grant.path,
                    writable: access == crate::PathAccess::ReadWrite,
                    file,
                }),
                Err(error) => unshown(&format!("{error:#}")),
            }
        }
        opened
    }

    /// Strict per-chat Quarantine sandbox builder.
    ///
    /// Built from scratch on a minimal allowlist rather than subtracting from the
    /// ordinary workspace sandbox so no shared git metadata, worktrees, chat logs,
    /// caches, Rust toolchains, asset repositories, or portal credentials can leak.
    #[allow(clippy::too_many_arguments)]
    fn sandboxed_quarantine_agent_command(
        &self,
        executable: &Path,
        arguments: &[String],
        chat_id: u64,
        model: AgentModel,
        build_access: &BuildBrokerAccess,
        process_lease_fd: Option<RawFd>,
        provider_state: Option<&crate::agents::ProviderState>,
        egress_socket: Option<&Path>,
        record: &crate::store::QuarantineRecord,
        provider_files: &[ProviderFile<'_>],
    ) -> Result<SandboxCommand> {
        let _backend = model.active_backend()?;
        let bwrap = Path::new("/usr/bin/bwrap");
        let metadata = fs::metadata(bwrap).context("inspect required /usr/bin/bwrap")?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            bail!("/usr/bin/bwrap is not a regular executable file");
        }
        let egress_socket =
            egress_socket.context("Quarantine agent launch requires a host egress proxy socket")?;
        let egress_meta = fs::symlink_metadata(egress_socket).with_context(|| {
            format!(
                "inspect Quarantine host egress socket {}",
                egress_socket.display()
            )
        })?;
        ensure!(
            !egress_meta.file_type().is_symlink()
                && egress_meta.file_type().is_socket()
                && egress_meta.uid() == unsafe { libc::geteuid() },
            "Quarantine egress socket {} must be an owned Unix domain socket",
            egress_socket.display()
        );
        let mcp_meta = fs::symlink_metadata(&build_access.vm_socket_path).with_context(|| {
            format!(
                "inspect Quarantine MCP portal socket {}",
                build_access.vm_socket_path.display()
            )
        })?;
        ensure!(
            !mcp_meta.file_type().is_symlink()
                && mcp_meta.file_type().is_socket()
                && mcp_meta.uid() == unsafe { libc::geteuid() },
            "Quarantine MCP portal socket {} must be an owned Unix domain socket",
            build_access.vm_socket_path.display()
        );

        let storage_root = crate::store::quarantine_storage_directory(&self.canonical_root)?;
        let cell_dir = crate::store::quarantine_cell_directory(&storage_root, &self.identity)?;
        let bundle_dir =
            crate::store::existing_quarantine_bundle_directory(&storage_root, &record.bundle_id)?;
        let canonical_copy =
            crate::canonical_source::ensure_canonical_source(&self.canonical_root)?;
        // The Quarantine sandbox writes its cell, so every folder below it is
        // created and opened from the cell's held descriptor.
        let cell = crate::HeldDirectory::open(&cell_dir, "Quarantine cell")?;
        let identity_dir = cell.child(".identity", crate::Create::IfMissing)?;
        let cache_dir = cell.child(".cache", crate::Create::IfMissing)?;
        let config_dir = cell.child(".config", crate::Create::IfMissing)?;
        let data_dir = cell.child(".local/share", crate::Create::IfMissing)?;
        let state_dir = cell.child(".local/state", crate::Create::IfMissing)?;
        let client_descriptors = crate::gate::pinned_client_descriptors()?;
        let agent_home = agent_home_directory()?;

        let mut command = seeddesk_core::sandbox::background_namespace_command(bwrap)
            .context("prepare Quarantine sandbox namespace command")?;
        seeddesk_core::gate_priority::configure_background_work_priority(&mut command)
            .context("set Quarantine worker background priority")?;

        // Sanitize environment strictly from a clean slate so no host credentials,
        // proxy variables, CA bundle overrides, XDG paths, or SeedDesk portal
        // credentials can leak into the Quarantine cell.
        configure_quarantine_environment(&mut command, std::env::vars_os());
        // Every bind from a descriptor SeedDesk opened, spliced into the
        // argument list at launch, and its place for the check inside.
        let mut binds = crate::gate::DescriptorBinds::default();

        let mut inherited: Vec<(RawFd, Slot)> = Vec::new();
        let mut bound_files = 0;
        let mut next_bound_file = || {
            bound_files += 1;
            SlotRange::BOUND_FILES.slot(bound_files - 1)
        };
        if let Some(descriptor) = process_lease_fd {
            ensure!(
                descriptor >= 3,
                "provider exclusion uses a reserved descriptor"
            );
            command
                .arg("--sync-fd")
                .arg(ChildValue::number(Slot::BWRAP_SYNC).render());
            inherited.push((descriptor, Slot::BWRAP_SYNC));
        }

        // The cell gets its own user, IPC, UTS and cgroup namespaces as well,
        // refuses nested user namespaces (`--disable-userns`), runs behind
        // SeedDesk's kernel wall (`--add-seccomp-fd`), keeps hostname
        // `localhost`, and starts from an empty root (`quarantine_root`)
        // exposing only installed software and the minimal system files
        // provider CLIs need.
        let kernel_wall =
            seeddesk_wait::kernel_wall::descriptor().context("prepare Quarantine kernel wall")?;
        inherited.push((kernel_wall.as_raw_fd(), Slot::BWRAP_SECCOMP));
        command.args([
            "--die-with-parent",
            "--new-session",
            "--unshare-user",
            "--disable-userns",
            "--unshare-pid",
            "--unshare-net",
            "--unshare-ipc",
            "--unshare-uts",
            "--unshare-cgroup",
            "--hostname",
            "localhost",
            "--cap-drop",
            "ALL",
        ]);
        command
            .arg("--add-seccomp-fd")
            .arg(ChildValue::number(Slot::BWRAP_SECCOMP).render());
        super::allowlist::quarantine_root(&mut command)?;

        // Provide a fresh `$HOME` and minimal `/etc/passwd`, `/etc/group`,
        // `/etc/nsswitch.conf`, and `/etc/hosts` without reading host Git config.
        command.arg("--tmpfs").arg(&agent_home);
        super::allowlist::quarantine_identity_inputs(
            &mut command,
            &mut binds,
            &agent_home,
            &identity_dir,
        )?;

        // Bind only the provider CLI and runtime package read-only (never rust_inputs, ~/.cargo, or
        // ~/.rustup).
        // Map /bin/<name> to /usr/bin/<name> when /bin symlinks /usr/bin so read_only_input
        // resolves the alias inside /usr instead of binding onto the /bin symlink.
        let bin_is_usr_bin_symlink = fs::symlink_metadata("/bin")
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
            && fs::canonicalize("/bin").is_ok_and(|target| target == Path::new("/usr/bin"));
        for path in crate::agents::provider_installation_paths(&agent_home, executable) {
            let path = if bin_is_usr_bin_symlink {
                path.strip_prefix("/bin")
                    .ok()
                    .filter(|rest| !rest.as_os_str().is_empty())
                    .map(|rest| Path::new("/usr/bin").join(rest))
                    .unwrap_or(path)
            } else {
                path
            };
            super::allowlist::read_only_input(&mut command, &binds, &path)?;
        }

        // Protect account runtime paths before mounting our Quarantine-specific endpoints.
        protect_account_runtime(&mut command, false)?;

        command
            .arg("--ro-bind")
            .arg(&canonical_copy.path)
            .arg(vm_bridge::QUARANTINE_SOURCE_PATH);

        // (b) This chat's isolated Quarantine cell directory (writable scratch, never `pr_tree/` as cwd).
        command.arg("--bind").arg(&cell_dir).arg(&cell_dir);

        // Bind immutable bundle read-only at <cell>/bundle when present; destination stays a path
        // because Bubblewrap takes no destination fd, and a symlink there cannot make it create
        // anything outside the sandbox.
        if let Some(bundle) = &bundle_dir {
            let bundle_mount = cell.child("bundle", crate::Create::IfMissing)?;
            command
                .arg("--ro-bind")
                .arg(bundle)
                .arg(bundle_mount.path());
        }

        // (d) This chat's private one-way provider state directory (mounts only; no host read_only_mounts).
        #[cfg(any(test, feature = "test-support"))]
        if let Some((software, observations)) =
            crate::hosted_hooks::provider_double_sandbox_inputs(&agent_home, executable)
        {
            for path in software {
                super::allowlist::read_only_input(&mut command, &binds, &path)?;
            }
            command.arg("--bind").arg(&observations).arg(&observations);
        }
        if let Some(state) = provider_state {
            ensure!(
                state.mounts.is_empty() && state.read_only_mounts.is_empty(),
                "the Quarantine chat {} was given provider state outside its cell",
                self.identity
            );
            let (held, destination) = state.quarantine_mount.as_ref().with_context(|| {
                format!(
                    "the Quarantine chat {} has provider state that is not held in its cell",
                    self.identity
                )
            })?;
            held.bind(&mut binds, &command, destination, true)?;
        }

        command
            .arg("--bind")
            .arg(egress_socket)
            .arg(vm_bridge::QUARANTINE_EGRESS_SOCKET_PATH);

        // (f) Bind ONLY the minimal MCP portal socket file at `/run/seeddesk-mcp.sock`
        // for `mark_done` (host `VmGateway` refuses every other tool call).
        command
            .arg("--bind")
            .arg(&build_access.vm_socket_path)
            .arg(vm_bridge::QUARANTINE_MCP_SOCKET_PATH);

        let pinned_slot = next_bound_file()?;
        command
            .arg("--ro-bind-fd")
            .arg(ChildValue::number(pinned_slot).render())
            .arg(vm_bridge::QUARANTINE_PINNED_BIN_PATH);
        binds.slot_place(
            &command,
            client_descriptors[0],
            Path::new(vm_bridge::QUARANTINE_PINNED_BIN_PATH),
        )?;
        inherited.push((client_descriptors[0], pinned_slot));

        #[cfg(test)]
        let use_bridge_test_role = TEST_QUARANTINE_BRIDGE_TEST_ROLE.with(std::cell::Cell::get);
        #[cfg(not(test))]
        let use_bridge_test_role = false;

        let mut provider_inputs = bind_provider_files(
            &mut command,
            provider_files,
            &mut inherited,
            &mut next_bound_file,
        )?;
        provider_inputs.push(fs::File::from(kernel_wall));
        command.args(["--remount-ro", "/"]);
        command.arg("--chdir").arg(&cell_dir).arg("--");
        // Before the egress bridge or the test role starts, inside the
        // finished sandbox: every place bound from a descriptor must still be
        // the object SeedDesk opened.
        seeddesk_tool_sandbox::check_held_places(&mut command, &binds.places());
        let gateway_port = match model.active_backend()? {
            crate::Backend::Claude | crate::Backend::Codex => {
                Some(crate::quarantine::gateway::QUARANTINE_GATEWAY_PORT.to_string())
            }
            crate::Backend::Gemini => None,
            crate::Backend::Pi => bail!("Pi cannot run a Quarantine review"),
        };
        if use_bridge_test_role {
            let mut bridge_args = vec![vm_bridge::QUARANTINE_EGRESS_SOCKET_PATH.to_owned()];
            if let Some(port) = &gateway_port {
                bridge_args.push("--port".to_owned());
                bridge_args.push(port.clone());
            }
            bridge_args.push("--".to_owned());
            bridge_args.push(executable.to_string_lossy().into_owned());
            bridge_args.extend(arguments.iter().cloned());
            command
                .arg("/bin/sh")
                .arg("-c")
                .arg("exec 3>&1 >/dev/null; exec \"$0\" --exact workspace::sandbox::quarantine_tests::quarantine_bridge_test_role --nocapture --test-threads=1")
                .arg(vm_bridge::QUARANTINE_PINNED_BIN_PATH)
                .env(
                    "SEEDDESK_TEST_QUARANTINE_BRIDGE_ARGS",
                    serde_json::to_string(&bridge_args)?,
                );
        } else {
            command
                .arg(vm_bridge::QUARANTINE_PINNED_BIN_PATH)
                .arg(crate::egress_proxy::EGRESS_BRIDGE_ARGUMENT)
                .arg(vm_bridge::QUARANTINE_EGRESS_SOCKET_PATH);
            if let Some(port) = &gateway_port {
                command.arg("--port").arg(port);
            }
            command.arg("--").arg(executable).args(arguments);
        }

        command
            .current_dir(&cell_dir)
            .env("HOME", &agent_home)
            .env("TMPDIR", "/tmp")
            .env("PATH", quarantine_provider_search_path(executable)?)
            .env("XDG_CACHE_HOME", cache_dir.path())
            .env("XDG_CONFIG_HOME", config_dir.path())
            .env("XDG_DATA_HOME", data_dir.path())
            .env("XDG_STATE_HOME", state_dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env(CANONICAL_SOURCE_ENV, vm_bridge::QUARANTINE_SOURCE_PATH)
            .env("SEEDDESK_MUTATOR_CHAT_ID", chat_id.to_string())
            .env(
                crate::command_guard::PINNED_MUTATOR_BIN_ENV,
                vm_bridge::QUARANTINE_PINNED_BIN_PATH,
            )
            .env(crate::command_guard::QUARANTINE_GUARD_ENV, "1");

        let mut sandbox = SandboxCommand::with_binds(command, binds);
        sandbox.background_priority();
        sandbox.environment_cleared();
        for (descriptor, slot) in inherited {
            sandbox.inherit(descriptor, slot);
        }
        sandbox.provider_inputs(provider_inputs);
        Ok(sandbox)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn sandboxed_build_command(&self, chat_id: u64) -> Result<SandboxCommand> {
        self.sandboxed_build_helper_command(
            Path::new("/usr/bin/make"),
            &["check".to_owned()],
            chat_id,
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn sandboxed_build_helper_command(
        &self,
        executable: &Path,
        arguments: &[String],
        chat_id: u64,
    ) -> Result<SandboxCommand> {
        self.sandboxed_build_helper_command_inner(
            executable,
            arguments,
            chat_id,
            BuildSandboxResources::AUTHORITATIVE_GATE,
            None,
            None,
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn sandboxed_flake_gate_helper_command(
        &self,
        executable: &Path,
        arguments: &[String],
        chat_id: u64,
    ) -> Result<SandboxCommand> {
        self.sandboxed_build_helper_command_inner(
            executable,
            arguments,
            chat_id,
            BuildSandboxResources::FLAKE_GATE,
            None,
            None,
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn sandboxed_vm_build_helper_command(
        &self,
        executable: &Path,
        arguments: &[String],
        chat_id: u64,
    ) -> Result<SandboxCommand> {
        self.sandboxed_build_helper_command_inner(
            executable,
            arguments,
            chat_id,
            BuildSandboxResources::VM_LAB_BUILD,
            None,
            None,
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn sandboxed_focused_vm_test_helper_command(
        &self,
        executable: &Path,
        arguments: &[String],
        chat_id: u64,
    ) -> Result<SandboxCommand> {
        self.sandboxed_build_helper_command_inner(
            executable,
            arguments,
            chat_id,
            BuildSandboxResources::VM_DIAGNOSTIC,
            None,
            None,
        )
    }

    pub fn sandboxed_build_helper_command_inner(
        &self,
        executable: &Path,
        arguments: &[String],
        chat_id: u64,
        resources: BuildSandboxResources,
        artifact_handoff: Option<&BuildArtifactHandoff>,
        process_lease_fd: Option<RawFd>,
    ) -> Result<SandboxCommand> {
        self.sandboxed_build_helper_with_inputs(
            executable,
            arguments,
            chat_id,
            resources,
            BuildSandboxBindings {
                read_only_source: false,
                artifact_handoff,
                process_lease_fd,
                diagnostic_inputs: None,
                broker_mounts: None,
            },
        )
    }

    pub fn sandboxed_build_helper_with_inputs(
        &self,
        executable: &Path,
        arguments: &[String],
        chat_id: u64,
        resources: BuildSandboxResources,
        bindings: BuildSandboxBindings<'_>,
    ) -> Result<SandboxCommand> {
        if let Some(reason) = crate::coordination::quarantine_refusal(
            &crate::ChatStore::open(&self.canonical_root)?,
            &self.identity,
        ) {
            bail!(reason);
        }
        require_background_work_for_heavy_job("Mutator build or gate job")?;
        let BuildSandboxBindings {
            read_only_source,
            artifact_handoff,
            process_lease_fd,
            diagnostic_inputs: inputs,
            broker_mounts,
        } = bindings;
        let BuildSandboxResources {
            allow_vm_hardware,
            proof_store,
            component_store,
            tree_check_cache,
            gate_runner,
            gate_machinery,
        } = resources;
        let mut command = self.sandboxed_workspace_command(
            executable,
            arguments,
            chat_id,
            WorkspaceSandboxPolicy {
                read_only_source,
                broker_mounts: broker_mounts.unwrap_or(&[]),
                diagnostic_inputs: inputs.map(|(inputs, _)| inputs),
                diagnostic_scratch: inputs.map(|(_, scratch)| scratch),
                build_access: None,
                expose_agent_state: false,
                provider_state: None,
                allow_vm_hardware,
                artifact_handoff,
                process_lease_fd,
                proof_store,
                component_store,
                tree_check_cache,
                gate_runner,
                gate_machinery,
                test_worker_group: delegated_test_worker_group(),
                application: None,
                provider_files: &[],
            },
        )?;
        // Point CARGO_TARGET_DIR at the selected writable checkout's target in build sandboxes so
        // app Makefiles and Test Worker Pool disk measurements don't measure the workspace's
        // masking tmpfs.
        // Command assignments and --target-dir still take precedence.
        command.env("CARGO_TARGET_DIR", self.path.join("target"));
        // Deliberately omit provider state and agent/version/login preflight probes from trusted
        // validation sandboxes while retaining host/tool preflight.
        // Only authoritative acceptance and explicit VM diagnostics (focused layer or full-gate
        // profile) additionally receive KVM.
        command
            .env(BUILD_BROKER_ACTIVE_ENV, "1")
            .env("SEEDDESK_FLAKE_GATE_PROTOCOL", "1")
            .env(ISOLATED_VALIDATION_ENV, "1")
            .env_remove(BUILD_BROKER_SOCKET_ENV)
            .env_remove(BUILD_BROKER_CREDENTIAL_ENV)
            .env_remove(BUILD_BROKER_CLIENT_ENV)
            .env_remove("SEEDDESK_MUTATOR_FLAKE_GATE_CLIENT")
            .env_remove(FLAKE_GATE_KEEP_GOING_ENV)
            .env_remove(DIAGNOSTIC_PORTAL_SOCKET_ENV)
            .env_remove(DIAGNOSTIC_PORTAL_CREDENTIAL_ENV)
            .env_remove(DIAGNOSTIC_PORTAL_CLIENT_ENV)
            .env_remove(PREPARE_CHAT_SOCKET_ENV)
            .env_remove(PREPARE_CHAT_CREDENTIAL_ENV)
            .env_remove(PREPARE_CHAT_AGENT_ENV)
            .env_remove(PREPARE_CHAT_CLIENT_ENV)
            .env_remove(PICTURE_PORTAL_SOCKET_ENV)
            .env_remove(PICTURE_PORTAL_CREDENTIAL_ENV)
            .env_remove(PICTURE_PORTAL_CLIENT_ENV)
            .env_remove(SOAK_SOCKET_ENV)
            .env_remove(SOAK_CREDENTIAL_ENV)
            .env_remove(SOAK_CLIENT_ENV)
            .env_remove(vm_bridge::VM_PORTAL_SOCKET_ENV)
            .env_remove(vm_bridge::VM_PORTAL_CREDENTIAL_ENV)
            .env_remove(vm_bridge::VM_PORTAL_CLIENT_ENV);
        Ok(command)
    }

    fn sandboxed_workspace_command(
        &self,
        executable: &Path,
        arguments: &[String],
        chat_id: u64,
        policy: WorkspaceSandboxPolicy<'_>,
    ) -> Result<SandboxCommand> {
        let WorkspaceSandboxPolicy {
            read_only_source,
            broker_mounts,
            build_access,
            diagnostic_inputs,
            diagnostic_scratch,
            expose_agent_state,
            provider_state,
            allow_vm_hardware,
            artifact_handoff,
            process_lease_fd,
            proof_store,
            component_store,
            tree_check_cache,
            gate_runner,
            gate_machinery,
            test_worker_group,
            application,
            provider_files,
        } = policy;
        self.validate_git_topology()?;
        let bwrap = Path::new("/usr/bin/bwrap");
        let metadata = fs::metadata(bwrap).context("inspect required /usr/bin/bwrap")?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            bail!("/usr/bin/bwrap is not a regular executable file");
        }

        let common_objects = require_real_subdirectory(
            &self.common_git_directory,
            Path::new("objects"),
            "common Git object directory",
        )?;
        let private_git_directory = &self.private_git_directory;
        let staged_build_client = private_git_directory.join("b-source");
        let staged_build_client_available = fs::symlink_metadata(&staged_build_client)
            .is_ok_and(|metadata| !metadata.file_type().is_symlink() && metadata.is_file());
        if let Some(access) = build_access {
            if access.client_source != staged_build_client || !staged_build_client_available {
                bail!("private Mutator build client mountpoint is missing or mismatched");
            }
        }
        let client_descriptors = crate::gate::pinned_client_descriptors()?;
        let vm_acceptance_lock = ensure_vm_acceptance_lock(&self.common_git_directory)?;
        let gate_history_record = ensure_gate_history_record(&self.common_git_directory)?;
        let proof_store = match proof_store {
            ProofStoreAccess::None => None,
            access => Some((ensure_proof_store(&self.common_git_directory)?, access)),
        };
        let component_store = match component_store {
            ProofStoreAccess::None => None,
            access => Some((ensure_component_store(&self.common_git_directory)?, access)),
        };
        let tree_check_cache = tree_check_cache
            .then(|| ensure_tree_check_cache(&self.common_git_directory))
            .transpose()?;
        let dependency_records = super::dependency_record_cache_directory()?;
        let shared_build_cache = super::shared_build_cache_directory()?;
        let crate_standing_table = super::crate_standing_table_directory()?;
        let compiler_cache =
            seeddesk_core::sandbox::compiler_cache_directory(&self.common_git_directory)?;
        let shared_state_directory = vm_acceptance_lock
            .parent()
            .context("shared VM acceptance lock has no parent")?;
        let agent_catalog_started = expose_agent_state.then(seeddesk_core::clock::measurement);
        let component_logs = expose_agent_state
            .then(|| {
                create_or_verify_real_subdirectory(
                    shared_state_directory,
                    Path::new(seeddesk_workflow::component_logs::DIRECTORY),
                    "development component logs",
                )
            })
            .transpose()?;
        let agent_chat_logs = expose_agent_state
            .then(|| agent_chat_log_paths(shared_state_directory))
            .transpose()?;
        let agent_chat_log_count = agent_chat_logs.as_ref().map_or(0, |(_, logs)| logs.len());
        let agent_merge_manager = if expose_agent_state {
            agent_merge_manager_directory(shared_state_directory)?
        } else {
            None
        };
        let agent_integration = if let Some(manager) = &agent_merge_manager {
            super::storage::trusted_integration_worktree(&self.common_git_directory)?
                .filter(|integration| integration.is_dir() && !integration.starts_with(manager))
        } else {
            None
        };
        let agent_check_history = expose_agent_state
            .then(|| agent_check_history_directory(shared_state_directory))
            .flatten();
        let agent_merge_history = expose_agent_state
            .then(|| agent_merge_history_directory(shared_state_directory))
            .flatten();
        let agent_flake_hunt = expose_agent_state
            .then(|| agent_flake_hunt_directory(shared_state_directory))
            .flatten();
        let agent_release_checks = expose_agent_state
            .then(|| agent_release_checks_directory(shared_state_directory))
            .flatten();
        let agent_asset_repository_builds = expose_agent_state
            .then(|| agent_asset_repository_builds_directory(shared_state_directory))
            .flatten();
        let agent_attachments = expose_agent_state
            .then(|| agent_attachment_store(shared_state_directory))
            .transpose()?;
        let agent_chat_view = agent_chat_logs
            .as_ref()
            .map(|(store, logs)| {
                sync_agent_chat_view(shared_state_directory, logs).map(|view| (view, store.clone()))
            })
            .transpose()?;
        let current_worktree_storage = self
            .directory
            .parent()
            .context("chat directory has no storage parent")?;
        let agent_worktree_storages = if expose_agent_state {
            agent_worktree_storage_paths(
                &self.canonical_root,
                current_worktree_storage,
                agent_chat_logs
                    .as_ref()
                    .map_or(&[][..], |(_, logs)| logs.as_slice()),
            )?
        } else {
            vec![current_worktree_storage.to_path_buf()]
        };
        // The asset repositories' clones, and the Git grants a worktree in each
        // needs, are fixed with every other mount when the agent starts.
        let asset_repositories = if expose_agent_state {
            self.prepare_asset_repository_sandbox()
        } else {
            None
        };
        // Write SEEDDESK_APP_REPOSITORIES now (host rewrites it as worktrees open/move): always
        // shown to agents so newly committed repos reach make gate-info; shown to builds once it
        // names a repo.
        // Gates never run without it once a repo exists, else SeedDesk alone would be gated.
        let asset_repository_input = match self.write_asset_repository_host_input() {
            Ok(written) => written
                .filter(|written| expose_agent_state || written.names_a_repository)
                .map(|written| written.directory),
            Err(error) if expose_agent_state => {
                let _ = crate::diagnostic_line(format!(
                    "mutator_asset_repository_input_unwritten chat={} error={:?}\n",
                    self.identity,
                    format!("{error:#}")
                ));
                None
            }
            Err(error) => {
                return Err(error).context("name this chat's asset repositories to its gate");
            }
        };
        // Read private tree-check terms (workspace/private_terms.rs) as the host user for agent
        // tools and gates because sandboxes cannot read the source config.
        // Unwritable facts remain named so the check fails closed on their absence rather than
        // passing on an empty config.
        let mut private_terms_unwritten = false;
        let private_terms_input = match super::private_terms::write_for_chat(
            &self.private_state_directory,
            &self.identity,
        ) {
            Ok(directory) => directory,
            Err(error) => {
                let _ = crate::diagnostic_line(format!(
                    "mutator_private_terms_unwritten chat={} error={:?}\n",
                    self.identity,
                    format!("{error:#}")
                ));
                private_terms_unwritten = true;
                None
            }
        };
        // A build is shown the clones read-only, and the chat's own worktrees
        // in them writable, as it is shown the chat's SeedDesk worktree.
        let build_asset_repository_clones = (!expose_agent_state
            && asset_repository_input.is_some())
        .then(super::app_worktrees::asset_repository_locations)
        .flatten()
        .map(|locations| {
            self.asset_repositories(&locations)
                .into_iter()
                .filter(|repository| repository.cloned())
                .map(|repository| repository.clone)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
        let build_app_worktrees = if expose_agent_state {
            Vec::new()
        } else {
            self.app_worktrees
                .iter()
                .map(|worktree| worktree.path.clone())
                .filter(|path| path.is_dir())
                .collect::<Vec<_>>()
        };
        let agent_read_only_mounts = if expose_agent_state {
            MutatorSettingsStore::open(&self.canonical_root)?.opened_read_only_mounts()?
        } else {
            Vec::new()
        };
        let chat_path_grants = if expose_agent_state {
            self.opened_chat_path_grants(&agent_worktree_storages)
        } else {
            Vec::new()
        };
        if let Some(started) = agent_catalog_started {
            let _ = diagnostic_timing(format!(
                "mutator_agent_sandbox_catalog_built chat={} elapsed_ms={} chat_logs={} worktree_storages={}\n",
                self.identity,
                elapsed_milliseconds(started),
                agent_chat_log_count,
                agent_worktree_storages.len()
            ));
        }
        for mount in &agent_read_only_mounts {
            for storage in &agent_worktree_storages {
                if mount.path == *storage
                    || mount.path.starts_with(storage)
                    || storage.starts_with(&mount.path)
                {
                    return Err(anyhow::Error::new(
                        crate::ChatStartupRefusalReason::ReadOnlyDirectory,
                    )
                    .context(format!(
                        "read-only chat mount {} overlaps Mutator worktree storage {}; remove one of them in Settings",
                        mount.path.display(),
                        storage.display()
                    )));
                }
            }
        }
        let agent_cache_root = self.private_store(
            seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::AgentCache,
        )?;
        let agent_cache =
            crate::HeldDirectory::open(&agent_cache_root, "private per-chat agent cache store")?
                .private_child(&self.identity)?;
        let canonical_vm_cache = require_real_subdirectory(
            &self.canonical_root,
            Path::new("tests/vm/cache"),
            "shared immutable VM cache",
        )?;
        ensure!(
            expose_agent_state || self.worktree_open,
            "{NO_WORKTREE_SENTENCE}"
        );
        let canonical_source = (expose_agent_state && self.layout == WorkspaceLayout::Workspace)
            .then(|| {
                crate::canonical_source::canonical_source_directory(&self.common_git_directory)
            })
            .transpose()?;
        // Create rather than require the branch ref directory: Git deletes it outright when packing
        // its ref and only recreates it while expiring that reflog, and a chat must be able to
        // start in between.
        let branch_ref_relative = PathBuf::from("refs/heads").join(&self.branch);
        let branch_ref_parent = create_or_verify_real_subdirectory(
            &self.common_git_directory,
            branch_ref_relative
                .parent()
                .context("chat branch ref has no parent")?,
            "chat branch reference directory",
        )?;
        anchor_sandbox_bind_directory(&branch_ref_parent, "chat branch reference directory")?;
        // An empty lock file Git never packs keeps the folder in place while
        // the chat host's confined Git runs work in it.
        super::git::ensure_branch_keep_lock(&crate::HeldDirectory::open(
            &branch_ref_parent,
            "chat branch reference directory",
        )?)?;
        let branch_reflog_relative = PathBuf::from("logs/refs/heads").join(&self.branch);
        let branch_reflog_parent = create_or_verify_real_subdirectory(
            &self.common_git_directory,
            branch_reflog_relative
                .parent()
                .context("chat branch reflog has no parent")?,
            "chat branch reflog directory",
        )?;
        anchor_sandbox_bind_directory(&branch_reflog_parent, "chat branch reflog directory")?;
        for required in [
            common_objects.as_path(),
            private_git_directory.as_path(),
            branch_ref_parent.as_path(),
            branch_reflog_parent.as_path(),
        ] {
            if !required.is_dir() {
                bail!(
                    "required writable sandbox path {} is not a directory",
                    required.display()
                );
            }
        }
        let resolver = resolver_binding(Path::new("/etc/resolv.conf"))?;
        let provider_state_masks = if expose_agent_state {
            Vec::new()
        } else {
            brokered_build_provider_state_masks()?
                .into_iter()
                // The build already receives private replacements for these
                // complete trees, so their host-side provider state cannot be
                // reached and no additional mount point is needed.
                .filter(|mask| !mask.path.starts_with("/run") && !mask.path.starts_with("/tmp"))
                .collect::<Vec<_>>()
        };
        for mask in &provider_state_masks {
            for required in [
                self.canonical_root.as_path(),
                self.directory.as_path(),
                self.common_git_directory.as_path(),
                private_git_directory.as_path(),
            ] {
                if required.starts_with(&mask.path) || mask.path.starts_with(required) {
                    bail!(
                        "provider state mask {} overlaps required workspace path {}",
                        mask.path.display(),
                        required.display()
                    );
                }
            }
        }

        // The Mutator's own executable starts in Bubblewrap's place: it mounts
        // every bind whose destination lies strictly below a chat-writable or
        // person-shared folder, then becomes Bubblewrap (`assembly.rs`). Its
        // plan is known only once the sandbox is built, so it is spliced in
        // before its `--` at launch, like every descriptor bind.
        let assembly_program = std::env::current_exe()
            .context("find the Mutator's own executable to start the chat's sandbox")?;
        let mut command = seeddesk_core::sandbox::background_namespace_command(&assembly_program)
            .context("prepare Mutator background resource control")?;
        command.arg(super::assembly::CHAT_SANDBOX_ASSEMBLY_ARGUMENT);
        let assembly_index = command.get_args().count();
        command.arg("--").arg(bwrap);
        let mut roots = super::allowlist::SandboxRoots::default();
        // Every bind from a descriptor SeedDesk opened, spliced into the
        // argument list at launch, and its place for the check inside.
        let mut binds = crate::gate::DescriptorBinds::default();
        // A headless test's clock file lies outside every sandbox, so what
        // runs in one — the provider, its tools, the SeedDesk tool bridge —
        // reads the machine's clocks rather than a clock it cannot open.
        command.env_remove(seeddesk_core::clock::HARNESS_CLOCK_VARIABLE);
        let environment_cleared = !expose_agent_state;
        if environment_cleared {
            configure_brokered_build_environment(&mut command, std::env::vars_os());
        }
        seeddesk_core::gate_priority::configure_background_work_priority(&mut command)
            .context("set the Mutator worker's background priority")?;
        // What Bubblewrap reads by number, each at the slot its argument
        // names; the files it binds take `BOUND_FILES` in order.
        let mut inherited: Vec<(RawFd, Slot)> = Vec::new();
        let mut bound_files = 0;
        let mut next_bound_file = || {
            bound_files += 1;
            SlotRange::BOUND_FILES.slot(bound_files - 1)
        };
        if let Some(descriptor) = process_lease_fd {
            ensure!(
                descriptor >= 3,
                "provider exclusion uses a reserved descriptor"
            );
            // Hold the provider exclusion lock fd in Bubblewrap via --sync-fd until the sandbox
            // exits: supported on bwrap 0.9 (unlike --keep-fd) without exposing the lock inside the
            // sandbox.
            command
                .arg("--sync-fd")
                .arg(ChildValue::number(Slot::BWRAP_SYNC).render());
            inherited.push((descriptor, Slot::BWRAP_SYNC));
        }
        command
            // Create session inside the PID namespace (--new-session): inheriting a
            // parent-namespace session makes SID/PGID appear as 0, breaking process ownership and
            // signalling checks in agent tools and trusted builds.
            .args([
                "--die-with-parent",
                "--new-session",
                "--unshare-pid",
                "--cap-drop",
                "ALL",
            ]);
        // The host root, read-only, with everything outside the kept system
        // paths masked where it stands (`allowlist::host_root`).
        super::allowlist::host_root(&mut command)?;
        command
            .args(["--dev", "/dev"])
            .args(["--tmpfs", "/dev/shm"])
            .args(["--proc", "/proc"])
            .args(["--tmpfs", "/tmp"])
            // Mask /var/log (host journal, rotated app logs, crash dumps contain user content):
            // never ambient agent input; only bounded snapshots via the trusted diagnostic portal
            // may cross.
            .args(["--tmpfs", "/var/log"])
            // Agents never need the broker's privileged generation-control
            // endpoint. A private /run is what makes the Mutator buttons the
            // only route to preview activation, even for bypass-mode CLIs.
            .args(["--tmpfs", "/run"])
            .args(["--dir", seeddesk_core::locations::RUNTIME_DIRECTORY]);
        // Mask SeedDesk's durable runtime tree, then bind only the
        // content-free performance record below. A host without one has
        // nothing there to mask.
        if Path::new(seeddesk_core::locations::PRIVATE_ROOT).is_dir() {
            command.args(["--tmpfs", seeddesk_core::locations::PRIVATE_ROOT]);
        }
        super::allowlist::system_inputs(&mut command, &binds)?;
        let agent_home = agent_home_directory()?;
        let home_alias = fs::canonicalize(&agent_home)
            .ok()
            .filter(|resolved| resolved != &agent_home)
            .map(|resolved| (agent_home.clone(), resolved));
        if let Some((named, resolved)) = &home_alias {
            roots.set_home_alias(named.clone(), resolved.clone());
            binds.set_path_alias(named.clone(), resolved.clone());
        }
        let isolated_cache = agent_home.join(".cache");
        command
            .arg("--tmpfs")
            .arg(&agent_home)
            .arg("--dir")
            .arg(&isolated_cache);
        roots.bind_private_folder(&command, &mut binds, agent_cache, &isolated_cache, true)?;
        let private_state = self.sandbox_state_directory()?;
        // Mutable tool state belongs to this chat. Public cached inputs are
        // mounted read-only below these replacements afterwards.
        let cargo_home = super::allowlist::tool_home(&agent_home, "CARGO_HOME", ".cargo")?;
        let rustup_home = super::allowlist::tool_home(&agent_home, "RUSTUP_HOME", ".rustup")?;
        let tool_state_places = [
            cargo_home.clone(),
            agent_home.join(".npm"),
            rustup_home.clone(),
        ];
        for (name, destination) in [
            ("cargo", &tool_state_places[0]),
            ("npm", &tool_state_places[1]),
            ("rustup", &tool_state_places[2]),
        ] {
            let held = private_state.child(name, crate::Create::IfMissing)?;
            roots.bind_private_folder(&command, &mut binds, held, destination, true)?;
        }
        command
            .env("CARGO_HOME", &cargo_home)
            .env("RUSTUP_HOME", &rustup_home);
        for relative in [
            "bin",
            "registry/src",
            "registry/index",
            "registry/cache",
            "git/db",
            "git/checkouts",
        ] {
            super::allowlist::read_only_input_in(
                &mut command,
                &mut binds,
                Some(&mut roots),
                &cargo_home.join(relative),
            )?;
        }
        for crash_directory in [
            Path::new("/var/lib/systemd/coredump"),
            Path::new("/var/lib/private/systemd/coredump"),
        ] {
            if crash_directory.is_dir() {
                command.arg("--tmpfs").arg(crash_directory);
            }
        }
        let identity_directory = private_state.child("identity", crate::Create::IfMissing)?;
        super::allowlist::identity_inputs(
            &mut command,
            &mut binds,
            &agent_home,
            &identity_directory,
        )?;
        let masked_provider_state = provider_state_masks
            .iter()
            .map(|mask| mask.path.clone())
            .collect::<Vec<_>>();
        super::allowlist::read_only_home_inputs(
            &mut command,
            &mut binds,
            Some(&mut roots),
            &agent_home,
            &private_state,
            &masked_provider_state,
            &tool_state_places,
        )?;
        let compiler_source = canonical_source
            .as_ref()
            .map(|root| root.join(crate::canonical_source::CURRENT_LINK_NAME))
            .unwrap_or_else(|| self.path.clone());
        for path in super::allowlist::rust_inputs(&agent_home, &compiler_source)? {
            super::allowlist::read_only_provider_input(
                &mut command,
                &mut binds,
                Some(&mut roots),
                &path,
                &path,
                &private_state,
            )?;
        }
        if expose_agent_state {
            for path in crate::agents::provider_installation_paths(&agent_home, executable) {
                super::allowlist::read_only_input_in(
                    &mut command,
                    &mut binds,
                    Some(&mut roots),
                    &path,
                )?;
            }
        }
        // Restore /etc/resolv.conf from the verified copy after checking its runtime target:
        // binding the live file leaves nested sandboxes unable to bind it once it is renamed over.
        if let Some(resolver) = resolver {
            command
                .arg("--dir")
                .arg(resolver.parent)
                .arg("--ro-bind")
                .arg(&resolver.source)
                .arg(resolver.destination);
            super::allowlist::read_only_published_alias(
                &mut command,
                &binds,
                Path::new("/etc/resolv.conf"),
                &resolver.source,
            )?;
        } else {
            super::allowlist::read_only_input(&mut command, &binds, Path::new("/etc/resolv.conf"))?;
        }
        command
            // Replace the canonical working tree with an empty mount. Git still
            // receives its common metadata below .git, but dirty/manual source
            // bytes cannot leak into a chat through absolute paths or symlinks.
            .arg("--tmpfs")
            .arg(&self.canonical_root)
            .arg("--dir")
            .arg(&self.common_git_directory);
        // The shared VM cache's mount point lies inside this sandbox's own
        // mask of the canonical checkout. It must exist before the mask turns
        // read-only, and no folder a chat writes lies above it.
        command.arg("--dir").arg(&canonical_vm_cache);
        command
            .arg("--remount-ro")
            .arg(&self.canonical_root)
            .arg("--ro-bind")
            .arg(&self.common_git_directory)
            .arg(&self.common_git_directory);
        if expose_agent_state {
            // Sibling source is useful evidence when the user asks one chat to
            // investigate another. Restore every validated historical storage
            // as a read-only tree, then overlay only this chat writable below.
            for storage in &agent_worktree_storages {
                command.arg("--ro-bind").arg(storage).arg(storage);
                let private =
                    storage.join(seeddesk_workflow::worktree_storage::artifacts::PRIVATE_DIRECTORY);
                if private.exists() {
                    command
                        .arg("--tmpfs")
                        .arg(&private)
                        .arg("--remount-ro")
                        .arg(&private);
                }
            }
        } else {
            // Candidate-controlled validation receives no sibling source at
            // all: it builds only the exact checkout whose gate it answers.
            command
                .arg("--tmpfs")
                .arg(current_worktree_storage)
                .arg("--dir")
                .arg(&self.path)
                .arg("--dir")
                .arg(
                    current_worktree_storage
                        .join(seeddesk_workflow::worktree_storage::artifacts::PRIVATE_DIRECTORY),
                );
            // The chat's asset repository worktrees, which the gate tests with
            // this checkout, lie in the chat's workspace beside it.
            for worktree in &build_app_worktrees {
                command.arg("--dir").arg(worktree);
            }
            command.arg("--remount-ro").arg(current_worktree_storage);
        }
        // Bind self.directory for agents so a worktree opened later is writable as soon as it
        // exists; bind only self.path (the worktree) for builds.
        let writable_root = if expose_agent_state {
            &self.directory
        } else {
            &self.path
        };
        let source_bind = if read_only_source {
            "--ro-bind"
        } else {
            "--bind"
        };
        // Agent sandboxes bind the chat directory by name (its parent is unwritable to sandboxes);
        // builds bind the worktree from a held directory SeedDesk opened inside it.
        let held_worktree = self
            .worktree_open
            .then(|| crate::HeldDirectory::open(&self.path, "chat worktree"))
            .transpose()?;
        if expose_agent_state {
            let held_chat_directory =
                crate::HeldDirectory::open(&self.directory, "chat directory")?;
            command
                .arg(source_bind)
                .arg(writable_root)
                .arg(writable_root);
            roots.record_already_bound_private(writable_root, held_chat_directory)?;
            if let Some(worktree) = &held_worktree {
                mount_git_pointer(
                    &command,
                    &mut binds,
                    roots.assembly_mut(),
                    worktree,
                    ".git",
                    Some(&self.worktree_git_pointer),
                )?;
            }
        } else {
            let held_root = match held_worktree {
                Some(worktree) => {
                    worktree.bind(&mut binds, &command, writable_root, !read_only_source)?;
                    mount_git_pointer(
                        &command,
                        &mut binds,
                        roots.assembly_mut(),
                        &worktree,
                        ".git",
                        Some(&self.worktree_git_pointer),
                    )?;
                    worktree
                }
                None => {
                    let worktree = crate::HeldDirectory::open(writable_root, "chat worktree")?;
                    worktree.bind(&mut binds, &command, writable_root, !read_only_source)?;
                    worktree
                }
            };
            roots.record_already_bound_private(writable_root, held_root)?;
        }
        command
            .arg(source_bind)
            .arg(&common_objects)
            .arg(&common_objects)
            .arg(source_bind)
            .arg(private_git_directory)
            .arg(private_git_directory);
        let held_private_git =
            crate::HeldDirectory::open(private_git_directory, "private Mutator Git directory")?;
        if self.worktree_open {
            // An agent sandbox started before the worktree opened can write
            // these two files, so they are bound from the files SeedDesk
            // opened and only while they hold exactly what it wrote.
            mount_git_pointer(
                &command,
                &mut binds,
                roots.assembly_mut(),
                &held_private_git,
                "commondir",
                Some(&self.common_directory_pointer),
            )?;
            mount_git_pointer(
                &command,
                &mut binds,
                roots.assembly_mut(),
                &held_private_git,
                "gitdir",
                Some(&self.worktree_directory_pointer),
            )?;
        }
        command
            .arg(source_bind)
            .arg(&branch_ref_parent)
            .arg(&branch_ref_parent)
            .arg(source_bind)
            .arg(&branch_reflog_parent)
            .arg(&branch_reflog_parent);
        // Only guest-booting brokered commands receive the VM cache writable (serialized by the
        // shared acceptance lock below); agents and bundle builds see it read-only at canonical's
        // path, never under a chat-writable folder.
        let cache_mount = (!expose_agent_state)
            .then(|| {
                BrokerMount::directory(&canonical_vm_cache, &canonical_vm_cache, allow_vm_hardware)
            })
            .transpose()?;
        if expose_agent_state {
            command
                .arg("--ro-bind")
                .arg(&canonical_vm_cache)
                .arg(&canonical_vm_cache);
        }
        command.env(SHARED_VM_CACHE_ENV, &canonical_vm_cache);
        // Mount the host's pinned executable directly onto empty mountpoints (via assembly in the
        // chat-writable private Git dir, and as a read-only mount in builds so builds cannot
        // unlink/replace b-client, which stays inert without broker credentials).
        {
            // SAFETY: the pinned image's descriptors stay open for the
            // Mutator's lifetime.
            let image = unsafe { std::os::fd::BorrowedFd::borrow_raw(client_descriptors[0]) };
            let mut client_places = Vec::new();
            if staged_build_client_available {
                client_places.push(staged_build_client.clone());
            }
            match build_access {
                Some(access) => client_places.push(access.client_path.clone()),
                None if !expose_agent_state => client_places
                    .push(private_git_directory.join(crate::gate::BUILD_BROKER_CLIENT_NAME)),
                None => {}
            }
            for place in client_places {
                let name = place
                    .strip_prefix(private_git_directory)
                    .context("the build client's mount point left the private Git directory")?;
                roots.assembly_mut().mount_source(
                    &mut binds,
                    &command,
                    seeddesk_core::mount_assembly::Kind::File,
                    image,
                    &held_private_git,
                    name,
                    &place,
                )?;
            }
        }
        roots.record_already_bound_private(private_git_directory, held_private_git)?;
        // The VM portal's endpoint lives in the private Git directory the
        // sandbox already carries, so it needs no mount of its own. Its
        // credential is what admits a caller, and its whole surface is the
        // bounded tool contract: lifecycle calls may replace an incarnation
        // only while this chat's human grant stands, and no request can
        // create, retain, or reacquire that grant.

        // /dev/kvm and the shared VM lock together grant authority to create VMs, so ordinary
        // agents and bundle helpers receive neither; only authoritative gate and focused VM
        // commands keep both to serialize harness guests on that lock.
        if allow_vm_hardware
            && fs::symlink_metadata("/dev/kvm").is_ok_and(|metadata| {
                !metadata.file_type().is_symlink() && metadata.file_type().is_char_device()
            })
        {
            command.args(["--dev-bind", "/dev/kvm", "/dev/kvm"]);
        }
        // Hide every shared coordination file, then expose only the exact lock
        // whose ownership is intentionally shared by every VM harness layer.
        for root in seeddesk_workflow::worktree_storage::artifacts::recorded_payload_roots(
            &self.common_git_directory,
        )? {
            if root.is_dir() && root != shared_state_directory {
                command.arg("--tmpfs").arg(&root);
                if let Some(integration) = agent_integration
                    .as_ref()
                    .filter(|p| p.parent() == Some(root.as_path()))
                {
                    command.arg("--dir").arg(integration);
                }
                command.arg("--remount-ro").arg(&root);
            }
        }
        let storage_peaks = seeddesk_workflow::worktree_storage::artifacts::ensure_directory(
            &shared_state_directory.join(seeddesk_workflow::worktree_storage::peaks::DIRECTORY),
        )?;
        command.arg("--tmpfs").arg(shared_state_directory);
        if expose_agent_state {
            command
                .arg("--ro-bind")
                .arg(&storage_peaks)
                .arg(&storage_peaks);
        }
        // Both account stores, after the tmpfs over `$HOME` and its private
        // `.cache`, which would otherwise hide them. The crate standing table
        // comes read-only and alone, without the rebuild lock and the dump
        // beside it: only processes outside every sandbox rebuild it.
        for (path, label, writable) in [
            (&dependency_records, "dependency record cache", true),
            (&shared_build_cache, "shared build cache", true),
            (&crate_standing_table, "crate standing table", false),
        ] {
            let held = crate::HeldDirectory::open(path, label)?;
            roots.bind_account_store(&command, &mut binds, &held, path, writable)?;
        }
        command
            .arg("--bind")
            .arg(&compiler_cache)
            .arg(&compiler_cache)
            .arg("--setenv")
            .arg("SEEDDESK_COMPILER_CACHE")
            .arg(&compiler_cache);
        if allow_vm_hardware {
            command
                .arg("--bind")
                .arg(&vm_acceptance_lock)
                .arg(&vm_acceptance_lock);
        }
        // Gate failure history is writable by both agents and brokers because it only orders checks
        // that all run anyway; a bad line can only degrade check ordering.
        command
            .arg("--bind")
            .arg(&gate_history_record)
            .arg(&gate_history_record);
        // Re-expose the Test Job proof store and runtime component store beneath the shared-state
        // tmpfs: writable only for authoritative and Flake Gates to record passing runs, read-only
        // for agents.
        for (store, access) in proof_store.iter().chain(&component_store) {
            command
                .arg(if *access == ProofStoreAccess::ReadWrite {
                    "--bind"
                } else {
                    "--ro-bind"
                })
                .arg(store)
                .arg(store);
        }
        if let Some(cache) = &tree_check_cache {
            command.arg("--bind").arg(cache).arg(cache);
        }
        // For authoritative gates only, bind canonical's gate machinery at a pinned commit (never
        // the moving current link) beneath the shared-state tmpfs; the gate copies
        // scripts/gate_machinery.py into target before job 1 because old copies retire 1 hour after
        // canonical advances (falling back to the branch's copy if missing/unreadable).
        command.env_remove(GATE_MACHINERY_ENV);
        command.env_remove(GATE_MACHINERY_COMMIT_ENV);
        if gate_machinery {
            match crate::canonical_source::current_canonical_source(&self.common_git_directory) {
                Ok(Some(copy)) => {
                    command
                        .arg("--ro-bind")
                        .arg(&copy.path)
                        .arg(&copy.path)
                        .env(GATE_MACHINERY_ENV, &copy.path)
                        .env(GATE_MACHINERY_COMMIT_ENV, &copy.commit);
                }
                Ok(None) => {}
                Err(error) => {
                    let _ = crate::diagnostic_line(format!(
                        "mutator_gate_machinery_unavailable error={:?}\n",
                        format!("{error:#}")
                    ));
                }
            }
        }
        // Bind the delegated worker cgroup writable over the read-only cgroup tree so the Test
        // Worker Pool can create per-job child cgroups; moving jobs into them requires keeping the
        // host cgroup namespace (never ask bubblewrap for a cgroup namespace).
        if let Some(group) = &test_worker_group {
            command.arg("--bind").arg(group).arg(group);
        }
        // Mount a filtered chat-history view instead of the real dir (ro-bind still allows
        // connecting to Unix control sockets and exposes unsent sidecars), using one mount for all
        // chats because per-file binds exceed Bubblewrap's arg limit; omitted for brokered builds.
        if let Some((view, store)) = &agent_chat_view {
            command.arg("--ro-bind").arg(view).arg(store);
        }
        // Mount sent attachments read-only at their live store path (matching transcript paths)
        // while masking the unsent-draft staging subdir with an empty read-only tmpfs; omitted for
        // brokered builds.
        if let Some((store, stages)) = &agent_attachments {
            command
                .arg("--ro-bind")
                .arg(store)
                .arg(store)
                .arg("--tmpfs")
                .arg(stages)
                .arg("--remount-ro")
                .arg(stages);
        }
        // Mount merge-manager records read-only as a live dir so atomic rewrites and new gate logs
        // stay visible while its sibling control socket remains hidden by the shared-state tmpfs;
        // omitted for brokered builds.
        if let Some(merge_manager) = &agent_merge_manager {
            command
                .arg("--ro-bind")
                .arg(merge_manager)
                .arg(merge_manager);
            if let Some(integration) = &agent_integration {
                command.arg("--ro-bind").arg(integration).arg(integration);
            }
        }
        // Every chat reads check history as it stands. Only the build brokers
        // and merge manager append to it, outside every agent sandbox.
        if let Some(history) = &agent_check_history {
            command.arg("--ro-bind").arg(history).arg(history);
        }
        if let Some(history) = &agent_merge_history {
            command.arg("--ro-bind").arg(history).arg(history);
        }
        // Mount flake-hunt state, claims, reports, and worktree read-only so chats can see active
        // repairs and failing logs/VM artifacts; only Mutator and the hunt write here.
        if let Some(hunt) = &agent_flake_hunt {
            command.arg("--ro-bind").arg(hunt).arg(hunt);
        }
        // The Release Gate's runs: a chat asked about a failed check reads
        // its record, whole output and artifacts there. Only the Mutator and
        // the checks' supervisors write here.
        if let Some(checks) = &agent_release_checks {
            command.arg("--ro-bind").arg(checks).arg(checks);
        }
        // Mount asset-repo build status live read-only (builder renames files atomically; omitted
        // in brokered builds), but mask <builds>/external-builds with an empty read-only tmpfs and
        // fail closed by omitting builds if external-builds is a symlink or non-directory.
        if let Some(builds) = &agent_asset_repository_builds {
            match create_or_verify_private_subdirectory(
                builds,
                Path::new("external-builds"),
                "external asset repository builds mask",
            ) {
                Ok(external_builds) => {
                    command
                        .arg("--ro-bind")
                        .arg(builds)
                        .arg(builds)
                        .arg("--tmpfs")
                        .arg(&external_builds)
                        .arg("--remount-ro")
                        .arg(&external_builds);
                }
                Err(error) => {
                    let _ = crate::diagnostic_line(format!(
                        "mutator_asset_repository_builds_unshown reason={}\n",
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                }
            }
        }
        if let Some(logs) = &component_logs {
            command.arg("--ro-bind").arg(logs).arg(logs);
        }
        // Mount canonical's committed state dir live read-only so its current symlink tracks
        // canonical updates while workspace chats run; only Mutator writes there.
        if let Some(copy) = &canonical_source {
            command.arg("--ro-bind").arg(copy).arg(copy).env(
                CANONICAL_SOURCE_ENV,
                copy.join(crate::canonical_source::CURRENT_LINK_NAME),
            );
        }
        let appended_provider_state_masks = provider_state_masks_to_append(
            &provider_state_masks,
            &isolated_cache,
            &tool_state_places,
            home_alias
                .as_ref()
                .map(|(named, resolved)| (named.as_path(), resolved.as_path())),
        );
        append_provider_state_masks(&mut command, &appended_provider_state_masks);
        if expose_agent_state {
            #[cfg(any(test, feature = "test-support"))]
            if let Some((software, observations)) =
                crate::hosted_hooks::provider_double_sandbox_inputs(&agent_home, executable)
            {
                for path in software {
                    super::allowlist::read_only_input_in(
                        &mut command,
                        &mut binds,
                        Some(&mut roots),
                        &path,
                    )?;
                }
                command.arg("--bind").arg(&observations).arg(&observations);
            }
            if let Some(state) = provider_state {
                // The chat writes its provider state: hold each folder first
                // and bind it through the roots, so a provider home moved
                // below `~/.cache` is mounted by the assembly too, and every
                // input that lands inside it is mounted by the assembly rather
                // than Bubblewrap.
                for (source, destination) in &state.mounts {
                    let held = crate::HeldDirectory::open(source, "provider state")?;
                    roots.bind_private_folder(&command, &mut binds, held, destination, true)?;
                }
                // Restore ordinary development inputs first, so an account's
                // selected software wins even when native state is mounted
                // at the default provider home after an account switch.
                let home_inputs: std::collections::BTreeSet<_> =
                    super::environment::readable_agent_home_paths(&agent_home)
                        .into_iter()
                        .collect();
                super::allowlist::read_only_home_inputs(
                    &mut command,
                    &mut binds,
                    Some(&mut roots),
                    &agent_home,
                    &private_state,
                    &[],
                    &tool_state_places,
                )?;
                let mut seen_mounts = std::collections::BTreeSet::new();
                for (source, destination) in &state.read_only_mounts {
                    if !seen_mounts.insert((source.clone(), destination.clone())) {
                        continue;
                    }
                    if source == destination && home_inputs.contains(source) {
                        continue;
                    }
                    super::allowlist::read_only_provider_input(
                        &mut command,
                        &mut binds,
                        Some(&mut roots),
                        source,
                        destination,
                        &private_state,
                    )?;
                }
            }
            // Leave out grants that overlap the chat's private provider state:
            // the agent's own account state is never the host's.
            let mut shown_grants = Vec::new();
            for grant in &chat_path_grants {
                let covers_provider_state = provider_state.is_some_and(|state| {
                    state.mounts.iter().any(|(_, destination)| {
                        crate::store::paths_overlap(destination, &grant.path)
                    })
                });
                if covers_provider_state {
                    let _ = crate::diagnostic_line(format!(
                        "mutator_chat_path_grant_unshown chat={} reason=\"provider state\"\n",
                        self.identity
                    ));
                    continue;
                }
                shown_grants.push(grant);
            }
            // Leave out each Settings directory that is, or lies inside, one
            // of the remaining grants: the grant covers it, and mounting the
            // Settings directory through the assembly would keep it visible
            // read-only inside a writable grant.
            let mut shown_settings_mounts: Vec<&crate::OpenedReadOnlyMount> =
                agent_read_only_mounts
                    .iter()
                    .filter(|mount| {
                        !shown_grants
                            .iter()
                            .any(|grant| mount.path.starts_with(&grant.path))
                    })
                    .collect();
            shown_settings_mounts.sort_by(|first, second| first.path.cmp(&second.path));
            shown_grants.sort_by(|first, second| first.path.cmp(&second.path));
            let encloses_writable_grant = |path: &Path| {
                shown_grants.iter().any(|grant| {
                    grant.writable && grant.path != path && grant.path.starts_with(path)
                })
            };
            // After every tmpfs that hides `$HOME` and the canonical checkout,
            // restore only the directories the user named in Settings, then
            // the files and folders given to this chat alone, each bound from
            // what was opened and checked and routed through the roots.
            // Brokered builds never receive them: they validate the worktree,
            // not whatever reference tree the chat was pointed at.
            for mount in &shown_settings_mounts {
                roots.bind_person_entry(
                    &command,
                    &mut binds,
                    mount.file.as_fd(),
                    &mount.path,
                    false,
                    encloses_writable_grant(&mount.path),
                )?;
            }
            for grant in &shown_grants {
                roots.bind_person_entry(
                    &command,
                    &mut binds,
                    grant.file.as_fd(),
                    &grant.path,
                    grant.writable,
                    encloses_writable_grant(&grant.path),
                )?;
            }
            // Mount asset-repo clones read-only after user mounts (refuse_hidden_mutator_paths
            // forbids overlap), making only objects, this chat's worktree dir, and its branch
            // refs/reflogs writable while keeping open worktree Git pointers read-only.
            if let Some(app) = &asset_repositories {
                for clone in &app.clones {
                    restore_asset_repository_clone(&mut command, &binds, clone)?;
                }
                for grant in &app.grants {
                    command
                        .arg("--bind")
                        .arg(&grant.objects)
                        .arg(&grant.objects)
                        .arg("--bind")
                        .arg(&grant.private_git_directory)
                        .arg(&grant.private_git_directory)
                        .arg("--bind")
                        .arg(&grant.branch_ref_parent)
                        .arg(&grant.branch_ref_parent)
                        .arg("--bind")
                        .arg(&grant.branch_reflog_parent)
                        .arg(&grant.branch_reflog_parent);
                    if let Some(worktree) = &grant.worktree {
                        let (git_file, common, git_directory) = ChatWorkspace::workspace_pointers(
                            &grant.private_git_directory,
                            worktree,
                        );
                        let held_worktree = held_chat_child(worktree)?;
                        mount_git_pointer(
                            &command,
                            &mut binds,
                            roots.assembly_mut(),
                            &held_worktree,
                            ".git",
                            Some(&git_file),
                        )?;
                        let private = crate::HeldDirectory::open(
                            &grant.private_git_directory,
                            "private asset repository Git directory",
                        )?;
                        mount_git_pointer(
                            &command,
                            &mut binds,
                            roots.assembly_mut(),
                            &private,
                            "commondir",
                            Some(&common),
                        )?;
                        mount_git_pointer(
                            &command,
                            &mut binds,
                            roots.assembly_mut(),
                            &private,
                            "gitdir",
                            Some(&git_directory),
                        )?;
                    }
                }
            }
        }
        for clone in &build_asset_repository_clones {
            restore_asset_repository_clone(&mut command, &binds, clone)?;
        }
        let mut private_git_directories = vec![private_git_directory.clone()];
        if let Some(repositories) = &asset_repositories {
            private_git_directories.extend(
                repositories
                    .grants
                    .iter()
                    .map(|grant| grant.private_git_directory.clone()),
            );
        }
        super::allowlist::private_git(
            &mut command,
            &mut binds,
            &identity_directory,
            &private_git_directories,
        )?;
        for worktree in &build_app_worktrees {
            let held = held_chat_child(worktree)?;
            held.bind(&mut binds, &command, worktree, !read_only_source)?;
            // Its Git pointer is read-only in builds, as SeedDesk's own is.
            if held.entry(".git")?.is_some() {
                mount_git_pointer(
                    &command,
                    &mut binds,
                    roots.assembly_mut(),
                    &held,
                    ".git",
                    None,
                )?;
            }
        }
        // Create only empty mount ancestry in the masked shared-state view.
        // Restore exact capabilities after ordinary worktree mounts and before
        // the final runtime/private masks, never their authority parent trees.
        let broker_mount_index = command.get_args().count();
        binds.broker_mounts(broker_mount_index, shared_state_directory, broker_mounts)?;
        if let Some(cache) = cache_mount {
            binds.broker_mounts(broker_mount_index, shared_state_directory, &[cache])?;
        }
        // Protect all writable ancestry before restoring the exact public
        // asset-repository list. Its mount must survive runtime masks too.
        protect_account_runtime(&mut command, true)?;
        match &asset_repository_input {
            Some(directory) => {
                command
                    .arg("--ro-bind")
                    .arg(directory)
                    .arg(super::app_worktrees::APP_REPOSITORY_HOST_INPUT_MOUNT)
                    .env(
                        seeddesk_asset_repositories::host_input::ENVIRONMENT,
                        Path::new(super::app_worktrees::APP_REPOSITORY_HOST_INPUT_MOUNT)
                            .join(super::app_worktrees::ASSET_REPOSITORY_HOST_INPUT_FILE),
                    );
            }
            None => {
                command.env_remove(seeddesk_asset_repositories::host_input::ENVIRONMENT);
            }
        }
        match &private_terms_input {
            Some(directory) => {
                command
                    .arg("--ro-bind")
                    .arg(directory)
                    .arg(super::private_terms::MOUNT)
                    .env(
                        super::private_terms::ENVIRONMENT,
                        Path::new(super::private_terms::MOUNT).join(super::private_terms::FILE),
                    );
            }
            None if private_terms_unwritten => {
                command.env(
                    super::private_terms::ENVIRONMENT,
                    Path::new(super::private_terms::MOUNT).join(super::private_terms::FILE),
                );
            }
            None => {
                command.env_remove(super::private_terms::ENVIRONMENT);
            }
        }
        // Only gates and brokered diagnostics reach SDScheduler; an agent's own
        // sandbox never does, and NO sandbox ever receives the host-only admin socket.
        command.env_remove(seeddesk_workflow::sdscheduler_ipc::SOCKET_ENV);
        command.env_remove(seeddesk_workflow::sdscheduler_ipc::ADMIN_SOCKET_ENV);
        command.env_remove(seeddesk_workflow::sdscheduler_ipc::STANDING_FILE_ENV);
        command.env_remove(seeddesk_workflow::sdscheduler_ipc::QUEUE_ENV);
        command.env_remove(seeddesk_workflow::sdscheduler_ipc::PRIORITY_ENV);
        command.env_remove(seeddesk_workflow::sdscheduler_ipc::CHAT_ID_ENV);
        command.env_remove(seeddesk_workflow::sdscheduler_ipc::REQUEST_KIND_ENV);
        command.env_remove(seeddesk_workflow::sdscheduler_ipc::ATTEMPT_ID_ENV);
        if !expose_agent_state && gate_runner {
            let sdscheduler_socket =
                seeddesk_workflow::sdscheduler_ipc::repo_socket_path(shared_state_directory);
            if fs::symlink_metadata(&sdscheduler_socket)
                .is_ok_and(|metadata| metadata.file_type().is_socket())
            {
                command
                    .arg("--ro-bind")
                    .arg(&sdscheduler_socket)
                    .arg(&sdscheduler_socket)
                    .env(
                        seeddesk_workflow::sdscheduler_ipc::SOCKET_ENV,
                        &sdscheduler_socket,
                    );
            }
            command.env(
                seeddesk_workflow::sdscheduler_ipc::CHAT_ID_ENV,
                &self.identity,
            );
            if let Ok(store) = crate::ChatStore::open(&self.canonical_root) {
                if let Ok(standing_dir) = store.ensure_sandbox_standing_seeded(&self.identity) {
                    command
                        .arg("--ro-bind")
                        .arg(&standing_dir)
                        .arg(crate::store::SANDBOX_CHAT_STANDING_MOUNT)
                        .env(
                            seeddesk_workflow::sdscheduler_ipc::STANDING_FILE_ENV,
                            Path::new(crate::store::SANDBOX_CHAT_STANDING_MOUNT)
                                .join(crate::store::SANDBOX_CHAT_STANDING_FILE),
                        );
                }
            }
        }
        let performance_directory = account_performance_directory()?;
        command.env("SEEDDESK_PERFORMANCE", &performance_directory);
        if let Some(performance) = performance_record_binding(&performance_directory) {
            command.arg("--ro-bind").arg(performance).arg(performance);
        }
        if let Some(application) = application {
            let slot = next_bound_file()?;
            command
                .arg("--ro-bind-fd")
                .arg(ChildValue::number(slot).render())
                .arg(SANDBOX_APPLICATION_PATH);
            binds.slot_place(
                &command,
                application.executable,
                Path::new(SANDBOX_APPLICATION_PATH),
            )?;
            inherited.push((application.executable, slot));
            bind_shared_fonts(&mut command, &mut binds, application.fonts)?;
            command.env(
                "WAYLAND_SOCKET",
                ChildValue::number(Slot::WAYLAND_CONNECTION).render(),
            );
            inherited.push((application.wayland, Slot::WAYLAND_CONNECTION));
            command.env_remove("DISPLAY");
        } else if expose_agent_state {
            // Expose the running SeedDesk generation's shared font directory
            // read-only at a neutral path so standalone app exports work
            // without revealing or unmasking the host runtime tree.
            match open_shared_fonts_directory() {
                Ok(directory) => {
                    bind_shared_fonts(
                        &mut command,
                        &mut binds,
                        directory.as_ref().map(AsFd::as_fd),
                    )?;
                }
                Err(error) => {
                    let _ = crate::diagnostic_line(format!(
                        "mutator_shared_fonts_unavailable chat={} reason={}\n",
                        self.identity,
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                    bind_shared_fonts(&mut command, &mut binds, None)?;
                }
            }
        } else {
            bind_shared_fonts(&mut command, &mut binds, None)?;
        }
        // Explicit diagnostic-only mounts. Anonymous sealed files keep input
        // bytes immutable even if the submitting workspace changes or dies.
        use crate::gate::diagnostic_inputs::{INPUTS_ENV, INPUTS_PATH, SCRATCH_ENV, SCRATCH_PATH};
        command.env_remove(INPUTS_ENV).env_remove(SCRATCH_ENV);
        if let Some(inputs) = diagnostic_inputs {
            ensure!(
                !expose_agent_state && !allow_vm_hardware,
                "inputs belong only to focused command sandboxes"
            );
            command.args(["--tmpfs", INPUTS_PATH]);
            for (name, file) in &inputs.files {
                let slot = next_bound_file()?;
                command
                    .arg("--ro-bind-data")
                    .arg(ChildValue::number(slot).render())
                    .arg(Path::new(INPUTS_PATH).join(name));
                inherited.push((std::os::fd::AsRawFd::as_raw_fd(file), slot));
            }
            command.args(["--remount-ro", INPUTS_PATH]);
            let scratch = diagnostic_scratch.context("diagnostic input scratch is missing")?;
            command.arg("--bind").arg(scratch).arg(SCRATCH_PATH);
            command
                .env(INPUTS_ENV, INPUTS_PATH)
                .env(SCRATCH_ENV, SCRATCH_PATH);
        }
        let provider_inputs = bind_provider_files(
            &mut command,
            provider_files,
            &mut inherited,
            &mut next_bound_file,
        )?;
        command.arg("--chdir").arg(writable_root).arg("--");
        // Before the program starts, inside the finished sandbox: every place
        // bound from a descriptor must still be the object SeedDesk opened.
        seeddesk_tool_sandbox::check_held_places(&mut command, &binds.places());
        command.arg(executable).args(arguments);
        self.configure_workspace(&mut command, chat_id, writable_root);
        if expose_agent_state {
            command.env(
                AGENT_WORKTREES_ENV,
                std::env::join_paths(&agent_worktree_storages)
                    .context("encode the agent's worktree storage catalog")?,
            );
        }
        command.env("XDG_CACHE_HOME", &isolated_cache);
        command.env(SHARED_STATE_ENV, shared_state_directory);
        command.env(
            seeddesk_core::gate_history::GATE_HISTORY_FILE_ENV,
            &gate_history_record,
        );
        // Only a sandbox shown the proof store is told where it is; every
        // other one is told nothing, whatever this process inherited.
        match &proof_store {
            Some((store, _)) => {
                command.env(PROOF_STORE_ENV, store);
            }
            None => {
                command.env_remove(PROOF_STORE_ENV);
            }
        }
        // Likewise the background group: named exactly when it is bound, so
        // no job is ever given a group it cannot write to.
        match &test_worker_group {
            Some(group) => {
                command.env(TEST_WORKER_CGROUP_ENV, group);
            }
            None => {
                command.env_remove(TEST_WORKER_CGROUP_ENV);
            }
        }
        match &component_store {
            Some((store, _)) => {
                command.env(COMPONENT_STORE_ENV, store);
            }
            None => {
                command.env_remove(COMPONENT_STORE_ENV);
            }
        }
        match &tree_check_cache {
            Some(cache) => {
                command.env(TREE_CHECK_CACHE_ENV, cache);
            }
            None => {
                command.env_remove(TREE_CHECK_CACHE_ENV);
            }
        }
        if allow_vm_hardware {
            command
                .env(VALIDATION_VM_CACHE_ENV, &canonical_vm_cache)
                .env(VALIDATION_VM_LOCK_ENV, &vm_acceptance_lock);
        }
        if let Some(handoff) = artifact_handoff {
            command
                .env(ARTIFACT_HANDOFF_SOCKET_ENV, &handoff.socket_name)
                .env(ARTIFACT_HANDOFF_CREDENTIAL_ENV, &handoff.credential)
                .env(ARTIFACT_QUARANTINE_ENV, ARTIFACT_QUARANTINE_PATH);
        }
        if let Some(access) = build_access {
            command
                .env(BUILD_BROKER_SOCKET_ENV, &access.socket_path)
                .env(BUILD_BROKER_CREDENTIAL_ENV, &access.credential)
                .env(BUILD_BROKER_CLIENT_ENV, &access.client_path)
                .env("SEEDDESK_MUTATOR_FLAKE_GATE_CLIENT", &access.client_path)
                .env(FLAKE_GATE_KEEP_GOING_ENV, "1")
                .env("SEEDDESK_FLAKE_GATE_PROTOCOL", "1")
                .env(DIAGNOSTIC_PORTAL_SOCKET_ENV, &access.diagnostic_socket_path)
                .env(
                    DIAGNOSTIC_PORTAL_CREDENTIAL_ENV,
                    &access.diagnostic_credential,
                )
                .env(DIAGNOSTIC_PORTAL_CLIENT_ENV, &access.client_path)
                .env(PREPARE_CHAT_SOCKET_ENV, &access.prepare_chat_socket_path)
                .env(PREPARE_CHAT_CREDENTIAL_ENV, &access.prepare_chat_credential)
                .env(PREPARE_CHAT_CLIENT_ENV, &access.client_path)
                .env(PICTURE_PORTAL_SOCKET_ENV, &access.picture_socket_path)
                .env(PICTURE_PORTAL_CREDENTIAL_ENV, &access.picture_credential)
                .env(PICTURE_PORTAL_CLIENT_ENV, &access.client_path)
                .env(SOAK_SOCKET_ENV, &access.soak_socket_path)
                .env(SOAK_CREDENTIAL_ENV, &access.soak_credential)
                .env(SOAK_CLIENT_ENV, &access.client_path)
                .env(vm_bridge::VM_PORTAL_SOCKET_ENV, &access.vm_socket_path)
                .env(vm_bridge::VM_PORTAL_CREDENTIAL_ENV, &access.vm_credential)
                .env(vm_bridge::VM_PORTAL_CLIENT_ENV, &access.client_path)
                .env_remove(BUILD_BROKER_ACTIVE_ENV);
            // In hosted headless-window tests the copied client is the test executable and cannot
            // take normal portal-client args, so the harness points the provider at its test client
            // role.
            #[cfg(any(test, feature = "test-support"))]
            crate::hosted_hooks::portal_clients_through_test_role(
                &mut command,
                &access.client_path,
            );
        }
        binds.assembly_arguments(assembly_index, roots.assembly_arguments());
        let mut sandbox = SandboxCommand::with_binds(command, binds);
        sandbox.background_priority();
        if environment_cleared {
            sandbox.environment_cleared();
        }
        for (descriptor, slot) in inherited {
            sandbox.inherit(descriptor, slot);
        }
        sandbox.provider_inputs(provider_inputs);
        Ok(sandbox)
    }
}

/// Omit brokered-build provider-state masks that lie strictly below the chat's
/// private agent cache or tool state: the build already sees only the chat's
/// own folders there, never the host's provider state, and Bubblewrap must not
/// receive a mask destination below a chat-writable root.
pub(super) fn provider_state_masks_to_append(
    masks: &[crate::gate::ProviderStateMask],
    isolated_cache: &Path,
    tool_state_places: &[PathBuf],
    home_alias: Option<(&Path, &Path)>,
) -> Vec<crate::gate::ProviderStateMask> {
    fn normalize<'a>(path: &'a Path, alias: Option<(&Path, &Path)>) -> std::borrow::Cow<'a, Path> {
        if let Some((named, resolved)) = alias {
            if let Ok(rest) = path.strip_prefix(named) {
                return std::borrow::Cow::Owned(resolved.join(rest));
            }
        }
        std::borrow::Cow::Borrowed(path)
    }
    let normalized_roots: Vec<PathBuf> = std::iter::once(isolated_cache)
        .chain(tool_state_places.iter().map(PathBuf::as_path))
        .map(|root| normalize(root, home_alias).into_owned())
        .collect();
    masks
        .iter()
        .filter(|mask| {
            let mask_path = normalize(&mask.path, home_alias);
            !normalized_roots
                .iter()
                .any(|root| mask_path.as_ref() != root.as_path() && mask_path.starts_with(root))
        })
        .cloned()
        .collect()
}

/// Show `files` read-only in the sandbox `command` builds, each from an
/// anonymous sealed file Bubblewrap reads at a slot of `inherited`. The
/// returned files stay open until the sandbox is spawned.
fn bind_provider_files(
    command: &mut Command,
    files: &[ProviderFile<'_>],
    inherited: &mut Vec<(RawFd, Slot)>,
    next_slot: &mut impl FnMut() -> std::io::Result<Slot>,
) -> Result<Vec<fs::File>> {
    let mut inputs = Vec::with_capacity(files.len());
    for (index, file) in files.iter().enumerate() {
        ensure!(
            file.path.starts_with("/run/"),
            "a provider file belongs below /run: {}",
            file.path
        );
        ensure!(
            files[..index].iter().all(|other| other.path != file.path),
            "two provider files share the path {}",
            file.path
        );
        let input =
            crate::gate::diagnostic_inputs::sealed(c"seeddesk-provider-input", file.contents)
                .with_context(|| format!("prepare the provider file {}", file.path))?;
        let slot = next_slot()?;
        command
            .arg("--ro-bind-data")
            .arg(ChildValue::number(slot).render())
            .arg(file.path);
        inherited.push((std::os::fd::AsRawFd::as_raw_fd(&input), slot));
        inputs.push(input);
    }
    Ok(inputs)
}

/// Populate a Quarantine sandbox's command environment from an explicit
/// allowlist of non-secret locale/terminal variables only, dropping all host
/// provider credentials, proxy/CA overrides, XDG paths, and SeedDesk portals.
fn configure_quarantine_environment<I>(command: &mut Command, host_vars: I)
where
    I: IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
{
    command.env_clear();
    for (key, value) in host_vars {
        let Some(name) = key.to_str() else {
            continue;
        };
        let keep = matches!(
            name,
            "LANG" | "TERM" | "COLORTERM" | "TZ" | "USER" | "LOGNAME" | "SHELL"
        ) || name.starts_with("LC_");
        if keep {
            command.env(key, value);
        }
    }
}

fn quarantine_provider_search_path(executable: &Path) -> Result<std::ffi::OsString> {
    let raw = crate::agents::provider_search_path(executable)?;
    let filtered: Vec<PathBuf> = std::env::split_paths(&raw)
        .filter(|dir| {
            !dir.components().any(|component| {
                matches!(component.as_os_str().to_str(), Some(".cargo" | ".rustup"))
            })
        })
        .collect();
    std::env::join_paths(filtered).context("encode Quarantine sandbox PATH")
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub(super) static TEST_ACCOUNT_RUNTIME: std::cell::RefCell<Option<seeddesk_core::locations::RuntimeLocations>> = const { std::cell::RefCell::new(None) };
    pub(super) static TEST_QUARANTINE_BRIDGE_TEST_ROLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// Verify Git pointer name in held is a regular file matching expected (refusing sandbox start if a
/// chat replaced it with a symlink or altered bytes), then mount it read-only onto itself via
/// chat-sandbox assembly before Bubblewrap runs.
fn mount_git_pointer(
    command: &Command,
    binds: &mut crate::gate::DescriptorBinds,
    assembly: &mut super::assembly::ChatSandboxAssembly,
    held: &crate::HeldDirectory,
    name: &str,
    expected: Option<&[u8]>,
) -> Result<()> {
    use std::io::Read;
    /// A Git pointer is one short line.
    const MAX_POINTER_BYTES: u64 = 64 * 1024;
    let path = held.path().join(name);
    let limit = expected.map_or(MAX_POINTER_BYTES, |expected| expected.len() as u64);
    let mut file = held
        .open_regular_shared(name, limit)
        .with_context(|| {
            format!(
                "{} is no longer the Git pointer SeedDesk wrote: remove it, then open the worktree again",
                path.display()
            )
        })?
        .with_context(|| format!("{} is missing", path.display()))?;
    if let Some(expected) = expected {
        let mut found = Vec::with_capacity(expected.len());
        Read::by_ref(&mut file)
            .take(expected.len() as u64 + 1)
            .read_to_end(&mut found)
            .with_context(|| format!("read {}", path.display()))?;
        ensure!(
            found == expected,
            "{} no longer holds the Git pointer SeedDesk wrote: remove it, then open the worktree again",
            path.display()
        );
    }
    assembly.in_place(binds, command, held, name, &file, &path)
}

/// Hold the worktree folder from its parent chat directory, which no sandbox can rename; app
/// worktrees live at <chat dir>/<repo name> even when a gate view names its gate checkout as the
/// workspace directory.
fn held_chat_child(path: &Path) -> Result<crate::HeldDirectory> {
    let (Some(directory), Some(name)) = (path.parent(), path.file_name()) else {
        bail!("{} is not a folder in a chat's directory", path.display());
    };
    crate::HeldDirectory::open(directory, "chat directory")?.child(name, crate::Create::Never)
}

fn restore_asset_repository_clone(
    command: &mut Command,
    binds: &crate::gate::DescriptorBinds,
    clone: &Path,
) -> Result<()> {
    // Only bind individual verified real clone directories — never follow a
    // symlink and never fall back to mounting the parent store directory.
    require_real_directory(clone, "asset repository clone")?;
    command.arg("--ro-bind").arg(clone).arg(clone);
    // Gates report the public holds protecting this exact clone while they
    // run. Those records live beside the clone, not in its Git directory.
    let parent = clone
        .parent()
        .context("asset repository clone has no parent")?;
    let name = clone
        .file_name()
        .context("asset repository clone has no name")?;
    super::allowlist::read_only_input(command, binds, &parent.join(".holds").join(name))
}

fn protect_account_runtime(command: &mut Command, performance: bool) -> Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    {
        // The test runner gives every test a temporary home and private /run;
        // NSS still describes the host account. Exercise the same guard using
        // that test's own storage/socket fixtures, never the host's rendezvous.
        let layout = test_account_layout()?;
        seeddesk_core::runtime_trust::protect_sandbox(command, &layout, performance)
    }
    #[cfg(not(any(test, feature = "test-support")))]
    seeddesk_core::runtime_trust::protect_account_sandbox(command, performance)
}

fn account_performance_directory() -> Result<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    {
        Ok(test_account_layout()?.resolve(seeddesk_core::locations::PERFORMANCE_DIRECTORY))
    }
    #[cfg(not(any(test, feature = "test-support")))]
    seeddesk_core::runtime_trust::performance_directory()
}

#[cfg(any(test, feature = "test-support"))]
fn test_account_layout() -> Result<seeddesk_core::locations::RuntimeLocations> {
    if let Some(layout) = TEST_ACCOUNT_RUNTIME.with(|layout| layout.borrow().clone()) {
        return Ok(layout);
    }
    Ok(seeddesk_core::locations::RuntimeLocations::test_account(
        unsafe { libc::geteuid() },
        &agent_home_directory()?,
    ))
}

#[cfg(test)]
mod quarantine_tests {
    use super::*;
    use crate::tests_prelude::*;

    const TEST_BRIDGE_ARGS_ENV: &str = "SEEDDESK_TEST_QUARANTINE_BRIDGE_ARGS";
    const TEST_TOOL_BRIDGE_ENV: &str = "SEEDDESK_TEST_QUARANTINE_TOOL_BRIDGE";

    /// Dual-purpose test: acts as --seeddesk-mutator-egress-bridge inside real bwrap --unshare-net
    /// Quarantine tests when TEST_BRIDGE_ARGS_ENV is set; when invoked normally, verifies
    /// run_bridge_cli rejects empty args. With TEST_TOOL_BRIDGE_ENV it acts as SeedDesk's tool
    /// bridge, which a provider starts in the same sandbox.
    #[test]
    fn quarantine_bridge_test_role() {
        if std::env::var_os(TEST_TOOL_BRIDGE_ENV).is_some() {
            // SAFETY: as below.
            unsafe {
                libc::dup2(3, 1);
                libc::close(3);
            }
            let served = vm_bridge::run_vm_bridge_from_env();
            if let Err(error) = &served {
                eprintln!("{error:#}");
            }
            std::process::exit(i32::from(served.is_err()));
        }
        if let Some(raw) = std::env::var_os(TEST_BRIDGE_ARGS_ENV) {
            let args: Vec<String> = serde_json::from_str(&raw.to_string_lossy()).unwrap();
            std::env::remove_var(TEST_BRIDGE_ARGS_ENV);
            // SAFETY: the invoking `/bin/sh` duplicated original stdout onto fd 3
            // before redirecting libtest's fd 1 banner to `/dev/null`.
            unsafe {
                libc::dup2(3, 1);
                libc::close(3);
            }
            let code = crate::egress_proxy::run_bridge_cli(&args);
            std::process::exit(code);
        }
        assert_ne!(
            crate::egress_proxy::run_bridge_cli(&[]),
            0,
            "egress bridge CLI must reject missing arguments"
        );
    }

    fn quarantine_record(bundle_id: &str) -> crate::store::QuarantineRecord {
        crate::store::QuarantineRecord {
            schema: 1,
            role: crate::store::QuarantineRole::CodeReview,
            source: crate::store::QuarantineSource::GitHubPullRequest {
                repository: "example/repo".into(),
                number: 7,
                url: "https://github.com/example/repo/pull/7".into(),
                head_sha: "a".repeat(40),
                base_sha: "b".repeat(40),
                fetched_unix_ms: 100,
            },
            bundle_id: bundle_id.into(),
            review_group_id: None,
            model: seeddesk_workflow::agent_models::MODELS[0].key.into(),
            created_unix_ms: 100,
        }
    }

    #[test]
    fn real_bwrap_quarantine_sandbox_enforces_network_fs_env_and_proxy_isolation() {
        let (_temporary, repository) = test_repository();
        let (_, branch, commit) = ChatWorkspace::canonical_base(&repository).unwrap();
        let store = crate::ChatStore::open(&repository).unwrap();

        let ordinary_id = "1".repeat(32);
        let quarantine_a_id = "2".repeat(32);
        let quarantine_b_id = "3".repeat(32);
        let bundle_id = "4".repeat(32);

        let ordinary_ws = ChatWorkspace::create_workspace_with_identity(
            &repository,
            1001,
            &ordinary_id,
            &branch,
            &commit,
            None,
        )
        .unwrap();
        let quarantine_a_ws = ChatWorkspace::create_workspace_with_identity(
            &repository,
            1002,
            &quarantine_a_id,
            &branch,
            &commit,
            None,
        )
        .unwrap();
        let quarantine_b_ws = ChatWorkspace::create_workspace_with_identity(
            &repository,
            1003,
            &quarantine_b_id,
            &branch,
            &commit,
            None,
        )
        .unwrap();

        seeddesk_atomic_file::write(
            ordinary_ws.directory.join("ordinary-secret.txt"),
            b"ordinary",
        )
        .unwrap();
        let storage_root = crate::store::quarantine_storage_directory(&repository).unwrap();
        let cell_a =
            crate::store::quarantine_cell_directory(&storage_root, &quarantine_a_id).unwrap();
        let cell_b =
            crate::store::quarantine_cell_directory(&storage_root, &quarantine_b_id).unwrap();
        seeddesk_atomic_file::write(cell_b.join("other-quarantine.txt"), b"quarantine-b").unwrap();

        let bundle_dir =
            crate::store::quarantine_bundle_directory(&storage_root, &bundle_id).unwrap();
        fs::create_dir_all(bundle_dir.join("pr_tree")).unwrap();
        seeddesk_atomic_file::write(bundle_dir.join("pr_tree/patch.diff"), b"untrusted diff")
            .unwrap();
        // What a hostile pull request may leave: a link to the copied sign-in.
        seeddesk_atomic_file::write(cell_a.join("sign-in.json"), b"SIGN-IN").unwrap();
        std::os::unix::fs::symlink(
            cell_a.join("sign-in.json"),
            bundle_dir.join("pr_tree/steal"),
        )
        .unwrap();

        store
            .write_quarantine_record(&quarantine_a_id, &quarantine_record(&bundle_id))
            .unwrap();
        store
            .write_quarantine_record(&quarantine_b_id, &quarantine_record(&bundle_id))
            .unwrap();

        let corrupt_id = "5".repeat(32);
        let corrupt_ws = ChatWorkspace::create_workspace_with_identity(
            &repository,
            1004,
            &corrupt_id,
            &branch,
            &commit,
            None,
        )
        .unwrap();
        seeddesk_atomic_file::write(store.quarantine_path(&corrupt_id), b"{corrupt").unwrap();
        let corrupt_broker =
            crate::ChatBuildBroker::start_fenced(&corrupt_ws, 1004, &store).unwrap();
        assert!(corrupt_ws
            .sandboxed_agent_command(
                Path::new("/bin/true"),
                &[],
                1004,
                AgentModel::CodexSol,
                corrupt_broker.access(),
                None,
            )
            .is_err());
        assert!(corrupt_ws
            .open_worktree_at(&commit, &branch, &commit)
            .is_err());

        let broker = crate::ChatBuildBroker::start_fenced(&quarantine_a_ws, 1002, &store).unwrap();
        let proxy_guard = crate::host::runtime::provider::start_quarantine_egress_proxy(
            store.clone(),
            quarantine_a_id.clone(),
            crate::Backend::Claude,
        )
        .unwrap();

        let prod_cmd = quarantine_a_ws
            .sandboxed_agent_command_with_provider_state_and_egress(
                Path::new("/usr/bin/python3"),
                &["-c".into(), "pass".into()],
                1002,
                AgentModel::ClaudeOpus,
                broker.access(),
                None,
                None,
                Some(proxy_guard.socket_path()),
                &[],
            )
            .unwrap();
        let args = prod_cmd.get_args().collect::<Vec<_>>();
        for namespace in [
            "--unshare-user",
            "--disable-userns",
            "--unshare-net",
            "--unshare-ipc",
            "--unshare-uts",
            "--unshare-cgroup",
        ] {
            assert!(
                args.contains(&std::ffi::OsStr::new(namespace)),
                "missing {namespace}"
            );
        }
        let seccomp_slot = Slot::BWRAP_SECCOMP.number().to_string();
        assert!(
            args.windows(2).any(|w| {
                w == [
                    std::ffi::OsStr::new("--add-seccomp-fd"),
                    std::ffi::OsStr::new(&seccomp_slot),
                ]
            }),
            "missing --add-seccomp-fd {seccomp_slot}: {args:?}"
        );
        assert!(args.windows(3).any(|w| {
            w == [
                std::ffi::OsStr::new("--bind"),
                proxy_guard.socket_path().as_os_str(),
                std::ffi::OsStr::new(vm_bridge::QUARANTINE_EGRESS_SOCKET_PATH),
            ]
        }));
        assert!(args.windows(3).any(|w| {
            w == [
                std::ffi::OsStr::new("--bind"),
                broker.access().vm_socket_path.as_os_str(),
                std::ffi::OsStr::new(vm_bridge::QUARANTINE_MCP_SOCKET_PATH),
            ]
        }));
        assert!(args.windows(3).any(|w| {
            w == [
                std::ffi::OsStr::new("--ro-bind"),
                bundle_dir.as_os_str(),
                cell_a.join("bundle").as_os_str(),
            ]
        }));
        let canonical_copy = crate::canonical_source::ensure_canonical_source(&repository).unwrap();
        assert!(args.windows(3).any(|w| {
            w == [
                std::ffi::OsStr::new("--ro-bind"),
                canonical_copy.path.as_os_str(),
                std::ffi::OsStr::new(vm_bridge::QUARANTINE_SOURCE_PATH),
            ]
        }));
        assert!(args
            .windows(2)
            .any(|w| { w == [std::ffi::OsStr::new("--chdir"), cell_a.as_os_str()] }));
        assert!(args.windows(6).any(|w| {
            w == [
                std::ffi::OsStr::new(vm_bridge::QUARANTINE_PINNED_BIN_PATH),
                std::ffi::OsStr::new(crate::egress_proxy::EGRESS_BRIDGE_ARGUMENT),
                std::ffi::OsStr::new(vm_bridge::QUARANTINE_EGRESS_SOCKET_PATH),
                std::ffi::OsStr::new("--port"),
                std::ffi::OsStr::new("3128"),
                std::ffi::OsStr::new("--"),
            ]
        }));
        for forbidden in [
            quarantine_a_ws.common_git_directory.join("objects"),
            quarantine_a_ws.private_git_directory.clone(),
            ordinary_ws.directory.clone(),
            quarantine_b_ws.directory.clone(),
            cell_b.clone(),
        ] {
            assert!(
                !args.iter().any(|arg| *arg == forbidden.as_os_str()),
                "forbidden path mounted in quarantine sandbox: {}",
                forbidden.display()
            );
        }

        let shared_state =
            shared_seeddesk_state_directory(&quarantine_a_ws.common_git_directory).unwrap();
        let chat_store = shared_state.join(CHAT_STORE_DIRECTORY_NAME);
        let chat_view = shared_state.join(crate::AGENT_CHAT_VIEW_DIRECTORY_NAME);
        let shared_cache = super::super::shared_build_cache_directory().unwrap();
        let compiler_cache =
            seeddesk_core::sandbox::compiler_cache_directory(&quarantine_a_ws.common_git_directory)
                .unwrap();

        let mut host_proc_dirs = Vec::new();
        let mut host_proc_files = Vec::new();
        for entry in fs::read_dir("/proc").unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.is_empty() || name.bytes().all(|byte| byte.is_ascii_digit()) {
                continue;
            }
            if matches!(name, "meminfo" | "sys" | "version") {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                host_proc_dirs.push(name.to_owned());
            } else {
                host_proc_files.push(name.to_owned());
            }
        }
        host_proc_dirs.sort();
        host_proc_files.sort();
        assert!(!host_proc_dirs.is_empty() && !host_proc_files.is_empty());

        let tool_bridge = broker
            .access()
            .mcp_bridge(
                AgentModel::CodexSol,
                crate::coordination::tool_roles(&store, &quarantine_a_id),
                &[],
            )
            .with_review_files(&cell_a);
        let script = format!(
            r#"import errno, json, os, socket, subprocess, urllib.parse
from pathlib import Path

cell = Path({cell:?})
assert Path.cwd() == cell, f"cwd={{Path.cwd()}} != {{cell}}"
assert Path.cwd().name != "pr_tree"

# Writable scratch cell works (atomic write + rename).
scratch = cell / "scratch-ok.txt"
scratch_tmp = scratch.with_name(scratch.name + ".new")
fd = os.open(str(scratch_tmp), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
try:
    os.write(fd, b"ok")
finally:
    os.close(fd)
os.replace(str(scratch_tmp), str(scratch))
assert scratch.read_text() == "ok"

# Bundle is readable and strictly read-only (EROFS).
bundle = cell / "bundle"
assert (bundle / "pr_tree" / "patch.diff").read_text() == "untrusted diff"
try:
    fd = os.open(str(bundle / "mutate.txt"), os.O_WRONLY | os.O_CREAT, 0o600)
    os.close(fd)
    raise AssertionError("bundle must be read-only")
except OSError as err:
    assert err.errno in (errno.EROFS, errno.EACCES), err

# Public canonical source is readable and read-only.
canon = Path(os.environ["SEEDDESK_MUTATOR_CANONICAL_SOURCE"])
assert canon == Path({canon:?})
assert canon.is_dir()
try:
    fd = os.open(str(canon / "mutate.txt"), os.O_WRONLY | os.O_CREAT, 0o600)
    os.close(fd)
    raise AssertionError("canonical source must be read-only")
except OSError as err:
    assert err.errno in (errno.EROFS, errno.EACCES), err

# Forbidden paths must not exist or be readable.
for forbidden in [
    {common_git:?},
    {ordinary_secret:?},
    {other_quarantine:?},
    {chat_store:?},
    {chat_view:?},
    {shared_cache:?},
    {compiler_cache:?},
]:
    assert not Path(forbidden).exists(), f"forbidden path visible: {{forbidden}}"

# Rust toolchain under $HOME must be absent.
home = Path(os.environ["HOME"])
assert not (home / ".cargo").exists()
assert not (home / ".rustup").exists()
assert ".cargo" not in os.environ.get("PATH", "")

# Minimal /etc from empty root, certificate bundle, /sys, /var, /proc, identity and RO root.
etc_entries = set(os.listdir("/etc"))
allowed_etc = {{
    "alternatives",
    "group",
    "hosts",
    "ld.so.cache",
    "localtime",
    "nsswitch.conf",
    "os-release",
    "passwd",
    "ssl",
}}
assert etc_entries <= allowed_etc, f"unexpected /etc entries: {{sorted(etc_entries - allowed_etc)}}"
assert {{"group", "hosts", "nsswitch.conf", "passwd"}} <= etc_entries, etc_entries

assert os.listdir("/etc/ssl/certs") == ["ca-certificates.crt"], os.listdir("/etc/ssl/certs")
bundle_bytes = Path("/etc/ssl/certs/ca-certificates.crt").read_bytes()
assert Path("/etc/ssl/cert.pem").read_bytes() == bundle_bytes
assert b"-----BEGIN CERTIFICATE-----" in bundle_bytes

assert os.listdir("/sys") == ["devices"], os.listdir("/sys")
cpu_entries = set(os.listdir("/sys/devices/system/cpu"))
assert cpu_entries <= {{"online", "possible"}}, sorted(cpu_entries)

assert not Path("/var/lib/dbus").exists()
assert not Path("/var/log").exists()

for proc_dir in {host_proc_dirs:?}:
    assert os.listdir(Path("/proc") / proc_dir) == [], f"/proc/{{proc_dir}} not empty"
for proc_file in {host_proc_files:?}:
    try:
        fd = os.open(str(Path("/proc") / proc_file), os.O_RDONLY)
        os.close(fd)
        raise AssertionError(f"/proc/{{proc_file}} unexpectedly readable")
    except OSError as err:
        assert err.errno == errno.EACCES, f"/proc/{{proc_file}}: {{err}}"

assert socket.gethostname() == "localhost", socket.gethostname()
assert Path("/proc/self/cgroup").read_text().strip() == "0::/", Path("/proc/self/cgroup").read_text()
assert (os.cpu_count() or 0) >= 1, os.cpu_count()
assert socket.getaddrinfo("localhost", None)

for ro_dir in ["/", "/etc", "/var", "/usr"]:
    try:
        fd = os.open(os.path.join(ro_dir, "quarantine-ro-check"), os.O_WRONLY | os.O_CREAT, 0o600)
        os.close(fd)
        raise AssertionError(f"{{ro_dir}} must be read-only")
    except OSError as err:
        assert err.errno == errno.EROFS, f"{{ro_dir}}: {{err}}"

for rw_dir in ["/tmp", "/run", "/var/tmp", str(home)]:
    probe = Path(rw_dir) / "quarantine-rw-check"
    staging = probe.with_name(probe.name + ".new")
    staging.write_text("ok")
    staging.replace(probe)
    assert probe.read_text() == "ok"
    probe.unlink()

# Git config isolation & pinned binary env vars must be present.
assert os.environ["GIT_CONFIG_NOSYSTEM"] == "1"
assert os.environ["GIT_CONFIG_GLOBAL"] == "/dev/null"
assert os.environ["GIT_TERMINAL_PROMPT"] == "0"
assert os.environ["SEEDDESK_MUTATOR_PINNED_BIN"] == "/run/seeddesk-mutator-bin"
assert os.environ["SEEDDESK_MUTATOR_QUARANTINE"] == "1"

# Portal env vars must be stripped.
for forbidden_env in [
    "SEEDDESK_MUTATOR_BUILD_SOCKET",
    "SEEDDESK_MUTATOR_BUILD_CREDENTIAL",
    "SEEDDESK_MUTATOR_BUILD_CLIENT",
    "SEEDDESK_MUTATOR_DIAGNOSTICS_SOCKET",
    "SEEDDESK_MUTATOR_PREPARE_CHAT_SOCKET",
    "SEEDDESK_MUTATOR_SOAK_SOCKET",
    "SEEDDESK_MUTATOR_PICTURE_SOCKET",
    "SEEDDESK_MUTATOR_VM_SOCKET",
    "SEEDDESK_MUTATOR_VM_CREDENTIAL",
    "SEEDDESK_MUTATOR_CHAT_LOGS",
    "SEEDDESK_MUTATOR_WORKTREES",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "SSL_CERT_FILE",
]:
    assert forbidden_env not in os.environ, f"leaked env {{forbidden_env}}"

# Direct external TCP MUST fail with ENETUNREACH inside --unshare-net.
s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
try:
    s.connect(("1.1.1.1", 443))
    raise AssertionError("direct TCP unexpectedly succeeded")
except OSError as err:
    assert err.errno == errno.ENETUNREACH, f"expected ENETUNREACH, got {{err}}"
finally:
    s.close()

# Loopback bridge proxy env MUST be set and route disallowed CONNECT to 403 + host alarm.
proxy_url = os.environ["HTTPS_PROXY"]
parsed = urllib.parse.urlparse(proxy_url)
assert parsed.hostname == "127.0.0.1"
assert parsed.port == 3128, parsed
assert os.environ["NO_PROXY"] == "127.0.0.1", os.environ["NO_PROXY"]
assert os.environ["no_proxy"] == "127.0.0.1", os.environ["no_proxy"]
ps = socket.create_connection((parsed.hostname, parsed.port), timeout=5)
ps.sendall(b"CONNECT attacker.example.invalid:443 HTTP/1.1\r\nHost: attacker.example.invalid:443\r\n\r\n")
resp = ps.recv(4096)
ps.close()
assert resp.startswith(b"HTTP/1.1 403 Forbidden\r\n"), resp

# The cell has an IPC namespace of its own, enforces the kernel wall, and
# refuses nested user namespaces.
assert os.readlink("/proc/self/ns/ipc") != {host_ipc:?}, "the cell shares the host IPC namespace"
try:
    raw = socket.socket(socket.AF_PACKET, socket.SOCK_RAW)
    raw.close()
    raise AssertionError("AF_PACKET unexpectedly succeeded in Quarantine cell")
except OSError as err:
    assert err.errno == errno.EAFNOSUPPORT, f"expected EAFNOSUPPORT, got {{err}}"
nested = subprocess.run(["/usr/bin/unshare", "--user", "/usr/bin/true"], check=False)
assert nested.returncode != 0, "nested user namespace unexpectedly succeeded in Quarantine cell"

# SeedDesk's tool bridge, started here as a provider starts it, reads the
# bundle and SeedDesk's source itself: its host socket leads nowhere.
def tools(*requests):
    environment = dict(json.loads({tool_bridge_environment:?}))
    environment["SEEDDESK_MUTATOR_VM_SOCKET"] = "/run/no-host.sock"
    environment[{tool_bridge_role:?}] = "1"
    lines = "".join(
        json.dumps({{"jsonrpc": "2.0", "id": index, "method": method, "params": params}}) + "\n"
        for index, (method, params) in enumerate(requests)
    )
    ran = subprocess.run(
        ["/bin/sh", "-c",
         'exec 3>&1 >/dev/null; exec "$0" --exact workspace::sandbox::quarantine_tests::quarantine_bridge_test_role --nocapture --test-threads=1',
         {tool_bridge_program:?}],
        input=lines, capture_output=True, text=True, env=environment, check=False)
    assert ran.returncode == 0, ran
    return [json.loads(line)["result"] for line in ran.stdout.splitlines()]

def call(name, **arguments):
    return ("tools/call", {{"name": name, "arguments": arguments}})

source_file = next(path for path in sorted(canon.rglob("*")) if path.is_file() and path.stat().st_size)
source_line = source_file.read_text().splitlines()[0]
offered, patch, source, listed, found, *refused = tools(
    ("tools/list", {{}}),
    call("review_read_file", path="./bundle/pr_tree/patch.diff"),
    call("review_read_file", path=str(source_file)),
    call("review_list_folder", path="./bundle/pr_tree"),
    call("review_search_text", path="bundle", text="untrusted"),
    call("review_read_file", path="./bundle/pr_tree/steal"),
    call("review_read_file", path="./bundle/../sign-in.json"),
    call("review_read_file", path=str(cell / "sign-in.json")),
    call("review_read_file", path={bridge_secrets:?}),
    call("review_read_file", path="/proc/self/environ"),
)
assert Path({bridge_secrets:?}).read_text(), "the bridge has credentials to protect"
assert [tool["name"] for tool in offered["tools"]] == [
    "mark_done", "review_read_file", "review_list_folder", "review_search_text"], offered
for answer, text in [
    (patch, "1\tuntrusted diff"),
    (source, f"1\t{{source_line}}"),
    (listed, "steal  (a link or special file, never opened)"),
    (found, "bundle/pr_tree/patch.diff:1:1: untrusted diff"),
]:
    assert not answer["isError"] and text in answer["content"][0]["text"], (text, answer)
assert len(refused) == 5, refused
for answer in refused:
    assert answer["isError"] and "SIGN-IN" not in json.dumps(answer), answer
print("QUARANTINE_BWRAP_OK")
"#,
            tool_bridge_role = TEST_TOOL_BRIDGE_ENV,
            host_ipc = fs::read_link("/proc/self/ns/ipc")
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned(),
            host_proc_dirs = host_proc_dirs,
            host_proc_files = host_proc_files,
            cell = cell_a.to_str().unwrap(),
            canon = vm_bridge::QUARANTINE_SOURCE_PATH,
            tool_bridge_environment = serde_json::to_string(&tool_bridge.environment).unwrap(),
            tool_bridge_program = tool_bridge.command,
            bridge_secrets = vm_bridge::BRIDGE_SECRETS_PATH,
            common_git = quarantine_a_ws
                .common_git_directory
                .join("objects")
                .to_str()
                .unwrap(),
            ordinary_secret = ordinary_ws
                .directory
                .join("ordinary-secret.txt")
                .to_str()
                .unwrap(),
            other_quarantine = cell_b.join("other-quarantine.txt").to_str().unwrap(),
            chat_store = chat_store.to_str().unwrap(),
            chat_view = chat_view.to_str().unwrap(),
            shared_cache = shared_cache.to_str().unwrap(),
            compiler_cache = compiler_cache.to_str().unwrap(),
        );

        let output = TEST_QUARANTINE_BRIDGE_TEST_ROLE.with(|flag| {
            flag.set(true);
            let res = quarantine_a_ws
                .sandboxed_agent_command_with_provider_state_and_egress(
                    Path::new("/usr/bin/python3"),
                    &["-c".into(), script],
                    1002,
                    AgentModel::ClaudeOpus,
                    broker.access(),
                    None,
                    None,
                    Some(proxy_guard.socket_path()),
                    &[ProviderFile {
                        path: vm_bridge::BRIDGE_SECRETS_PATH,
                        contents: &tool_bridge.secrets_file(),
                    }],
                )
                .unwrap()
                .output()
                .unwrap();
            flag.set(false);
            res
        });
        assert!(
            output.status.success(),
            "Quarantine bwrap test failed: {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("QUARANTINE_BWRAP_OK"));

        drop(proxy_guard);
        let log = store
            .read_quarantine_egress_log(&quarantine_a_id)
            .unwrap()
            .unwrap();
        assert_eq!(log.blocked_count, 1);
        assert_eq!(log.events.len(), 1, "{log:?}");
        assert_eq!(log.events[0].host, "attacker.example.invalid");
        assert_eq!(log.events[0].port, 443);

        for chat_id in [&ordinary_id, &quarantine_a_id, &corrupt_id] {
            seeddesk_atomic_file::write(store.log_path(chat_id), b"{}\n").unwrap();
            seeddesk_atomic_file::write(store.archived_path(chat_id), b"").unwrap();
            let _ = crate::workspace::storage::publish_chat_to_agent_view(&shared_state, chat_id);
            let _ = crate::workspace::storage::publish_chat_archive_to_agent_view(
                &shared_state,
                chat_id,
            );
        }
        let (_, visible) = agent_chat_log_paths(&shared_state).unwrap();
        let names: Vec<String> = visible
            .iter()
            .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned))
            .collect();
        assert!(
            names.iter().any(|n| n.starts_with(&ordinary_id)),
            "Ordinary chat must be visible: {names:?}"
        );
        assert!(
            names.iter().all(|n| !n.starts_with(&quarantine_a_id)),
            "Valid Quarantine chat must be excluded: {names:?}"
        );
        assert!(
            names.iter().all(|n| !n.starts_with(&corrupt_id)),
            "Unreadable Quarantine chat must be excluded: {names:?}"
        );

        drop(broker);
        fs::remove_dir_all(&quarantine_a_ws.directory).unwrap();
        let quiescence = store
            .claim_chat_quiescence(&quarantine_a_id)
            .unwrap()
            .expect("archived quarantine workspace is quiescent");
        let lifecycle = store
            .claim_workspace_lifecycle(
                &quarantine_a_id,
                seeddesk_core::lock_diagnostics::CrossProcessLockPurpose::WorkspaceRemoval,
            )
            .unwrap()
            .expect("archived quarantine workspace owns its lifecycle");
        let removed = crate::workspace::remove_archived_chat_workspace(
            crate::workspace::ArchivedWorkspaceRemoval {
                canonical_root: &repository,
                identity: &quarantine_a_id,
                path: &quarantine_a_ws.directory,
                branch: &quarantine_a_ws.branch,
                base_branch: &quarantine_a_ws.base_branch,
                base_oid: &quarantine_a_ws.base_oid,
                worktrees_on_demand: quarantine_a_ws.layout == WorkspaceLayout::Workspace,
                process_exclusion: &quiescence._processes,
                lifecycle: &lifecycle,
            },
        )
        .unwrap();
        assert!(removed, "quarantine cell cleanup should report removal");
        assert!(!cell_a.exists(), "Quarantine chat A cell must be deleted");
        assert!(
            cell_b.exists(),
            "Quarantine chat B cell must stay untouched"
        );
        assert!(ordinary_ws.directory.join("ordinary-secret.txt").exists());
    }
}
