use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use crate::agent_models::RepairModel;

/// Exact policy file in SeedDesk, in SeedDesk's independent root workspace,
/// or at the top of one named asset repository. Other files named audits.toml
/// do not carry dependency admission authority.
pub fn is_dependency_audit_path(path: &str) -> bool {
    path == "supply-chain/audits.toml"
        || path == "root/supply-chain/audits.toml"
        || matches!(
            seeddesk_core::repository_apps::repository_of(path),
            Some((_, "supply-chain/audits.toml"))
        )
}

pub const MERGE_MANAGER_PROTOCOL_VERSION: u32 = 28;
/// Cap for requests and individual events; full queue snapshots have no byte ceiling.
pub const MAX_MERGE_MANAGER_MESSAGE_BYTES: usize = 1024 * 1024;
/// The longest line of a running child's output the manager publishes. What a
/// longer line says past this point stays in the bounded log the activity
/// names, which every activity carries the path of.
pub const MAX_ACTIVITY_LINE_CHARS: usize = 400;
/// How many of the running child's most recent lines the manager keeps, so a
/// client which connects or reconnects mid-run still sees what it is doing.
/// The whole run remains in that child's bounded log.
pub const MAX_RETAINED_ACTIVITY_LINES: usize = 200;
pub const MERGE_MANAGER_CAPACITY_ERROR_MESSAGE: &str =
    "merge manager reached its bounded client limit";
/// Shared on-disk chat-store path constants forming a coordination protocol between the Mutator and
/// merge-manager's archived-workspace reaper: either process may observe cleanup conditions last.
pub const MUTATOR_CHAT_STORE_DIRECTORY: &str = "mutator-chats";
pub const MUTATOR_AGENT_CACHE_DIRECTORY: &str = "mutator-agent-caches";
pub const MUTATOR_BUILD_PROOF_DIRECTORY: &str = "mutator-builds";
pub const MUTATOR_CHAT_LOG_SUFFIX: &str = ".jsonl";
pub const MUTATOR_CHAT_ARCHIVED_SUFFIX: &str = ".archived";
pub const MUTATOR_CHAT_OWNER_LOCK_SUFFIX: &str = ".lock";
pub const MUTATOR_CHAT_PROCESS_LOCK_SUFFIX: &str = ".process.lock";
pub const MUTATOR_CHAT_WORKSPACE_LOCK_SUFFIX: &str = ".workspace.lock";
pub const MUTATOR_CHAT_LOG_SCHEMA: u32 = 2;
/// Oldest chat-history schema still read (`MUTATOR_CHAT_LOG_SCHEMA` down to here), shared as one
/// definition because both the Mutator and merge manager read logs across versions.
pub const MUTATOR_EARLIEST_READABLE_CHAT_LOG_SCHEMA: u32 = 1;
/// The repository-scoped copy of the Mutator executable, which the Mutator
/// refreshes in the shared SeedDesk state directory every time it starts. A
/// host terminal prepares chats through it.
pub const MUTATOR_COMMAND_LINE_CLIENT: &str = "mutator-cli";
/// Paths forbidden in mechanical proposals: the gate overlays the two VM cache namespaces with
/// canonical bytes, and Python bytecode is non-reviewable. Enforced independently by both Mutator
/// and manager.
pub fn forbidden_proposal_input(path: &str) -> bool {
    path == "tests/vm/cache"
        || path.starts_with("tests/vm/cache/")
        || path == "tests/vm/artifacts"
        || path.starts_with("tests/vm/artifacts/")
        || path.ends_with(".pyc")
        || path.split('/').any(|component| component == "__pycache__")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case", deny_unknown_fields)]
pub enum ManagerRequest {
    Snapshot,
    Subscribe {
        #[serde(deserialize_with = "Option::deserialize")]
        after_event_id: Option<u64>,
    },
    Act {
        action: ManagerAction,
    },
    Ping,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ManagerAction {
    SubmitProposal {
        automatic: bool,
        chat_id: String,
        backend: RecordedRepairBackend,
        model: RepairModel,
        title: String,
        worktree: PathBuf,
        base_oid: String,
        commit_oid: String,
        hot_reloadable: bool,
        /// The exact range has a documentation acceptance receipt. The manager
        /// independently reclassifies and re-gates it, without a live preview.
        #[serde(default)]
        documentation_only: bool,
        /// The chat's work in asset repositories: exactly the repositories and
        /// commits its accepted gate named beside SeedDesk's commit. The
        /// manager checks and classifies each one itself.
        #[serde(default)]
        repositories: Vec<ProposalRepository>,
    },
    ApproveProposal {
        proposal_id: String,
        expected_commit_oid: String,
        expected_candidate_id: String,
        activation_token: String,
    },
    /// Automation must reclassify the exact recorded range before approving,
    /// even when it reuses a proposal a person submitted earlier.
    ApproveAutomaticProposal {
        proposal_id: String,
        expected_commit_oid: String,
        #[serde(default)]
        expected_candidate_id: Option<String>,
        #[serde(default)]
        activation_token: Option<String>,
    },
    /// Approve a stable-boundary proposal with no preview or activation evidence; binds only to
    /// `expected_commit_oid`, gated by the manager, taking effect after a whole-session restart.
    ApproveStableProposal {
        proposal_id: String,
        expected_commit_oid: String,
    },
    /// Approve a previewable proposal when desktop handshake mismatch prevents preview activation;
    /// binds to exact commit, records no preview was seen, and relies on manager gate over merged
    /// integration.
    ApproveUnreviewedProposal {
        proposal_id: String,
        expected_commit_oid: String,
    },
    /// Approve a Markdown-only proposal whose exact documentation acceptance
    /// receipt the Mutator checked. The manager independently reclassifies
    /// the range and gates the integration before landing.
    ApproveDocumentationProposal {
        proposal_id: String,
        expected_commit_oid: String,
    },
    WithdrawProposal {
        proposal_id: String,
    },
    /// Restart an active validation without recording a verdict, letting queued proposals merge
    /// first; `expected_oid` and `expected_attempt` prevent stale cancellations from hitting a
    /// later gate.
    CancelValidation {
        expected_oid: String,
        expected_attempt: u32,
    },
    Wake,
    Pause {
        reason: String,
    },
    Resume,
    ApproveRepair {
        operation_id: String,
        expected_repaired_oid: String,
    },
    /// Accept a repair-chat commit that stopped for review (crossing the broker boundary or
    /// rewriting the acceptance harness); `expected_diff_sha256` binds to the exact patch shown.
    AcceptUnexpectedRepair {
        operation_id: String,
        expected_diff_sha256: String,
    },
    /// Bind the Mutator chat that carries an automatic repair to it. The chat
    /// is created at the repair's exact base; the manager independently
    /// verifies the worktree and base before granting it repair authority.
    RegisterRepairChat {
        operation_id: String,
        chat_id: String,
        worktree: PathBuf,
        base_oid: String,
        /// The chat's worktree in each asset repository the repair names, each
        /// standing on that repository's `before_oid`.
        #[serde(default)]
        repositories: Vec<RepositoryWorktree>,
    },
    /// Hand a bound repair chat's broker-gated clean `HEAD` commit to the repair: sent
    /// automatically by Mutator while in-chat and agent is at rest, or only by person press while
    /// awaiting decision.
    AcceptRepairChat {
        operation_id: String,
        chat_id: String,
        expected_repaired_oid: String,
        /// The exact commit of the chat's worktree in each asset repository the
        /// repair names, as the chat's gate accepted them.
        #[serde(default)]
        expected_repositories: Vec<RepositoryCommit>,
    },
    /// Report that the repair chat's agent rested without handing over a result, escalating to the
    /// next model in the same chat; `instruction_id` prevents stale reports from ending a newer
    /// attempt.
    RepairChatAttemptEnded {
        operation_id: String,
        chat_id: String,
        instruction_id: String,
    },
    /// The host refused this still-undelivered instruction because its provider
    /// is disabled. The manager rechecks both the identity and provider choice.
    RepairProviderRefused {
        operation_id: String,
        chat_id: String,
        instruction_id: String,
    },
    /// Hand back a chat-gated clean `HEAD` conflict resolution while agent is at rest; proposal
    /// stays in `Conflict` until chat-gated so manager and chat gates never run concurrently on the
    /// same work.
    HandBackConflictResolution {
        proposal_id: String,
        /// The delegation this answers. A delegation published again since
        /// carries another, and the hand-back is refused.
        operation_id: String,
        chat_id: String,
        /// The chat's SeedDesk commit, for a proposal with SeedDesk work of
        /// its own; `None` for one that changes asset repositories alone.
        #[serde(deserialize_with = "Option::deserialize")]
        expected_commit_oid: Option<String>,
        /// The exact commit of the chat's worktree in each asset repository
        /// the delegation names, as the chat's gate accepted them.
        expected_repositories: Vec<RepositoryCommit>,
    },
    ApproveDependencyRelease {
        expected_commit_oid: String,
        kind: DependencyApprovalKind,
        ecosystem: String,
        name: String,
        version: String,
        sha256: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        criteria: Option<String>,
    },
    /// Decline the held landing for `expected_commit_oid` and open a repair
    /// chat for the person without starting any model automatically.
    DeclineDependencyLanding {
        expected_commit_oid: String,
    },
    AdoptCanonical {
        expected_branch: String,
        expected_oid: String,
    },
    Shutdown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "response", rename_all = "snake_case", deny_unknown_fields)]
pub enum ManagerResponse {
    Snapshot {
        snapshot: Box<ManagerSnapshot>,
    },
    Event {
        event: ManagerEvent,
    },
    /// What the child the manager is running has said since this subscriber
    /// last heard. `lines` carries only the lines it has not been sent yet,
    /// so a run of any length costs one message per burst of output.
    Activity {
        activity: Box<ActivityStream>,
    },
    ActionAccepted {
        #[serde(deserialize_with = "Option::deserialize")]
        proposal_id: Option<String>,
        #[serde(deserialize_with = "Option::deserialize")]
        operation_id: Option<String>,
        message: String,
    },
    Pong {
        protocol_version: u32,
        manager_pid: u32,
        build_id: String,
    },
    Error {
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagerSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flake_gate: Option<FlakeGateProgress>,
    pub protocol_version: u32,
    pub manager_pid: u32,
    pub boot_id: String,
    pub repository_root: PathBuf,
    pub state_directory: PathBuf,
    pub socket_path: PathBuf,
    pub phase: ManagerPhase,
    #[serde(deserialize_with = "Option::deserialize")]
    pub pause_requested: Option<String>,
    pub canonical: CanonicalState,
    pub integration: IntegrationState,
    pub proposals: Vec<ProposalRecord>,
    pub repairs: Vec<RepairRecord>,
    /// What the child the manager is running most recently printed, while one
    /// runs, and what the last one printed before it ended.
    #[serde(deserialize_with = "Option::deserialize")]
    pub activity: Option<ActivityStream>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub oldest_event_id: Option<u64>,
    pub newest_event_id: u64,
    pub next_reconcile_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependency_approval: Option<DependencyApprovalQuestion>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyApprovalKind {
    YoungRelease,
    UnestablishedCrate,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyApprovalRelease {
    pub kind: DependencyApprovalKind,
    pub ecosystem: String,
    pub name: String,
    pub version: String,
    pub sha256: String,
    /// Verbatim candidate-tree exception text when kind=young_release and listed=true;
    /// judge-written text otherwise.
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eligible_date: Option<String>,
    /// Whether the candidate's freshness exception list or audits.toml names
    /// this release. When `false`, only Decline is offered; no press can admit it.
    pub listed: bool,
    /// Admitting cargo-vet criteria declared in audits.toml (for unestablished crates).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub criteria: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyApprovalQuestion {
    pub commit_oid: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<RepositoryCommit>,
    /// True once landing itself is held (or declined); false while the gate is
    /// still running after an early non-blocking judgement.
    pub holding: bool,
    pub releases: Vec<DependencyApprovalRelease>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refusals: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decline_operation_id: Option<String>,
}

/// The Flake Gate stage of a validation: which check it repeats and how
/// often, from the Flake Gate's own record. Which repetition runs is its
/// attempt's record in `SDScheduler`, which every window reads itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlakeGateProgress {
    pub check: Option<String>,
    pub required_repetitions: u32,
    pub attempt_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanonicalState {
    #[serde(deserialize_with = "Option::deserialize")]
    pub branch: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub observed_oid: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub integration_base_oid: Option<String>,
    pub clean: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub observed_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrationState {
    pub reference: String,
    pub scratch_worktree: PathBuf,
    #[serde(deserialize_with = "Option::deserialize")]
    pub oid: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub validated_oid: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub pending_publication_oid: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub prepared_candidate_id: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub expected_canonical_candidate_id: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub validation: Option<ValidationRecord>,
    /// Each asset repository the manager integrates work in, beside SeedDesk's
    /// own integration commit above. A repository is listed while it has
    /// work to land or to push, and only then.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<RepositoryIntegration>,
}

/// Asset repository integration state: `base_oid` is the clone branch tip at last intake/landing
/// (and the gate diff baseline, or `None` if unborn); landing advances that branch to `oid` then
/// pushes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryIntegration {
    pub name: String,
    pub branch: String,
    /// Where the integration commit is published in the clone, for chats to
    /// merge in.
    pub reference: String,
    /// The manager's own worktree of the clone, present once the integration
    /// has a commit.
    pub worktree: PathBuf,
    #[serde(default)]
    pub base_oid: Option<String>,
    #[serde(default)]
    pub oid: Option<String>,
    /// The integration commit the last passing gate validated with
    /// SeedDesk's `validated_oid`.
    #[serde(default)]
    pub validated_oid: Option<String>,
    /// Persisted before moving the clone's branch so interrupted landings can be recovered.
    #[serde(default)]
    pub landing_oid: Option<String>,
    /// The landed commit the repository's remote has not received yet.
    #[serde(default)]
    pub unpushed_oid: Option<String>,
    /// When the last push failed, so the next is not tried at once.
    #[serde(default)]
    pub push_failed_unix_ms: Option<u64>,
}

impl RepositoryIntegration {
    #[must_use]
    pub fn has_work(&self) -> bool {
        self.oid != self.base_oid
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalRepository {
    pub name: String,
    pub worktree: PathBuf,
    /// The commit the chat's work there is measured from: `None` when the
    /// repository had no commit to start on.
    #[serde(default)]
    pub base_oid: Option<String>,
    pub commit_oid: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryCommit {
    pub name: String,
    pub oid: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryWorktree {
    pub name: String,
    pub worktree: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairRepository {
    pub name: String,
    /// The repository's integration commit, or, for a repository the chat
    /// joined the repair in, where its clone's branch stood then; `None`
    /// while that has no commit.
    #[serde(default)]
    pub before_oid: Option<String>,
    /// The commit a conflict's chat merges into `before_oid`; `None` when
    /// nothing is merged there.
    #[serde(default)]
    pub target_oid: Option<String>,
    #[serde(default)]
    pub resulting_oid: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
pub enum ManagerPhase {
    Starting,
    Idle,
    InspectingCanonical,
    AdoptingCanonical {
        branch: String,
        oid: String,
    },
    /// Retained for recovery of pre-v8 canonical rebases.
    SyncingCanonical {
        from_oid: String,
        onto_oid: String,
    },
    /// A divergent integration graph is being merged with canonical without
    /// rewriting either side.
    MergingCanonical {
        integration_oid: String,
        canonical_oid: String,
    },
    PreparingProposal {
        proposal_id: String,
    },
    RebasingProposal {
        proposal_id: String,
        onto_oid: String,
    },
    MergingProposal {
        proposal_id: String,
        into_oid: String,
    },
    /// Automatic repair runs in a bound Mutator chat while the manager's scratch checkout stays
    /// clean at `base_oid`; Mutator delivers each published instruction to `model` and hands back
    /// the gated commit.
    RepairingInChat {
        operation_id: String,
        operation: GitOperationKind,
        #[serde(deserialize_with = "Option::deserialize")]
        proposal_id: Option<String>,
        /// The exact integration commit the chat starts from and its result
        /// must descend from.
        base_oid: String,
        /// The commit a synchronization conflict merges into `base_oid`,
        /// which the chat merges and resolves. Absent for a validation
        /// failure, whose chat repairs `base_oid` itself.
        #[serde(deserialize_with = "Option::deserialize")]
        incoming_oid: Option<String>,
        #[serde(deserialize_with = "Option::deserialize")]
        validation_output_path: Option<PathBuf>,
        model: RepairModel,
        /// How many models have been handed this repair, counting this one.
        attempt: u32,
        /// Idempotency key for the durable chat instruction; rotated on model change or rejection.
        #[serde(deserialize_with = "Option::deserialize")]
        instruction_id: Option<String>,
        /// Why the chat's last result was not taken, for the agent to act on.
        #[serde(deserialize_with = "Option::deserialize")]
        notice: Option<String>,
        #[serde(deserialize_with = "Option::deserialize")]
        repair_chat: Option<RepairChatBinding>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        repositories: Vec<RepairRepository>,
    },
    AwaitingRepairApproval {
        operation_id: String,
        repaired_oid: String,
    },
    /// Untrusted-model repair touched broker or acceptance-harness paths and awaits person review
    /// (Astra, Sol, and Opus continue automatically). Path classes stay separate so acceptance-only
    /// edits never authorize broker changes.
    AwaitingUnexpectedRepairDecision {
        operation_id: String,
        before_oid: String,
        repaired_oid: String,
        diff_sha256: String,
        broker_paths: Vec<String>,
        acceptance_paths: Vec<String>,
        patch_path: PathBuf,
        #[serde(deserialize_with = "Option::deserialize")]
        validation_output_path: Option<PathBuf>,
    },
    Validating {
        oid: String,
        attempt: u32,
        started_unix_ms: u64,
        output_path: PathBuf,
        /// Genuine gate failures since new work last merged into integration; stored on the run
        /// because repairs rewrite the candidate without resetting it, and legacy records decode as
        /// 0.
        #[serde(default)]
        failures_since_merge: u32,
    },
    WaitingForValidationPrerequisite {
        oid: String,
        reason: String,
        output_path: PathBuf,
    },
    /// Recoverable capacity wait until `retry_not_before_unix_ms`: triggered when no provider is
    /// enabled or every enabled model in the picker's top enabled row is exhausted or failed with
    /// unknown usage.
    WaitingForRepairCapacity {
        operation_id: String,
        retry_not_before_unix_ms: u64,
        reason: String,
    },
    WaitingForRetryableOperation {
        operation: RetryableOperationKind,
        #[serde(deserialize_with = "Option::deserialize")]
        proposal_id: Option<String>,
        oid: String,
        reason: String,
    },
    WaitingForCleanCheckout {
        integration_oid: String,
    },
    ReadyToLand {
        integration_oid: String,
    },
    Landing {
        expected_canonical_oid: String,
        integration_oid: String,
    },
    PublishingCanonical {
        oid: String,
    },
    Paused {
        reason: String,
    },
    Blocked {
        reason: String,
        recovery: String,
    },
    ShuttingDown,
}

impl ManagerPhase {
    #[must_use]
    pub fn is_transactional(&self) -> bool {
        matches!(
            self,
            Self::AdoptingCanonical { .. }
                | Self::SyncingCanonical { .. }
                | Self::MergingCanonical { .. }
                | Self::PreparingProposal { .. }
                | Self::RebasingProposal { .. }
                | Self::MergingProposal { .. }
                | Self::Validating { .. }
                | Self::Landing { .. }
                | Self::PublishingCanonical { .. }
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitOperationKind {
    /// Persisted canonical-rebase transaction accepted for completion or safe
    /// rollback during recovery.
    RebaseCanonical,
    /// Persisted proposal cherry-pick transaction accepted for completion or
    /// safe rollback during recovery.
    RebaseProposal,
    MergeCanonical,
    MergeProposal,
    ValidationFailure,
    /// Taking an asset repository's own new commits into its integration: what
    /// its clone's branch or its remote gained from elsewhere.
    MergeRepository,
    /// The person declined a landing whose dependencies needed approval or a
    /// candidate list entry; the repair chat opens without an automatic
    /// instruction.
    DeclinedDependencyLanding,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryableOperationKind {
    InspectCanonical,
    SynchronizeCanonical,
    IntegrateProposal,
    ValidateCandidate,
    PrepareCandidate,
    PublishCanonical,
    JudgeDependencies,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalRecord {
    /// Submission provenance retained separately from preview eligibility.
    #[serde(default)]
    pub submitted_automatically: bool,
    pub proposal_id: String,
    pub chat_id: String,
    pub backend: RecordedRepairBackend,
    /// The exact model which authored the proposal. Records written before
    /// exact-model repair used only `backend` and decode as
    /// [`RepairModel::LegacyUnspecified`].
    #[serde(default)]
    pub model: RepairModel,
    pub title: String,
    pub worktree: PathBuf,
    pub base_oid: String,
    pub commit_oid: String,
    pub hot_reloadable: bool,
    /// True only for the third, non-preview eligibility class: an exact range
    /// containing Markdown paths no standing program embeds and nothing else.
    #[serde(default)]
    pub documentation_only: bool,
    /// True when a previewable proposal was approved without preview due to impossible session
    /// activation (explaining missing preview evidence); legacy records decode as `false`.
    #[serde(default)]
    pub approved_unreviewed: bool,
    pub submitted_unix_ms: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub approved_unix_ms: Option<u64>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub approval_candidate_id: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub approval_activation_token: Option<String>,
    /// The exact range the person's own approval press covered: the base and
    /// commit the proposal had when they pressed. `None` while nobody has
    /// pressed for it, including when it was approved automatically. A
    /// chat's later conflict resolution moves `base_oid` and `commit_oid` on
    /// and never this, so the landing recheck counts as covered only the root
    /// paths this approved range's own recomputed list names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person_approved_range: Option<ApprovedRange>,
    pub status: ProposalStatus,
    /// The proposal's work in asset repositories, beside SeedDesk's commit
    /// above. A proposal whose SeedDesk commit is its base changes only
    /// these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<ProposalRepository>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovedRange {
    pub base_oid: String,
    pub commit_oid: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepairBackend {
    Codex,
    Claude,
    Gemini,
    Pi,
}

impl RepairBackend {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude",
            Self::Gemini => "Gemini",
            Self::Pi => "Pi",
        }
    }
}

/// Includes retired providers so old durable records still deserialize.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordedRepairBackend {
    Codex,
    Claude,
    #[serde(rename = "cursor")]
    RetiredCursor,
    Gemini,
    Pi,
}

impl RecordedRepairBackend {
    #[must_use]
    pub const fn from_active(backend: RepairBackend) -> Self {
        match backend {
            RepairBackend::Codex => Self::Codex,
            RepairBackend::Claude => Self::Claude,
            RepairBackend::Gemini => Self::Gemini,
            RepairBackend::Pi => Self::Pi,
        }
    }

    #[must_use]
    pub const fn active(self) -> Option<RepairBackend> {
        match self {
            Self::Codex => Some(RepairBackend::Codex),
            Self::Claude => Some(RepairBackend::Claude),
            Self::RetiredCursor => None,
            Self::Gemini => Some(RepairBackend::Gemini),
            Self::Pi => Some(RepairBackend::Pi),
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude",
            Self::RetiredCursor => "Cursor",
            Self::Gemini => "Gemini",
            Self::Pi => "Pi",
        }
    }
}

impl From<RepairBackend> for RecordedRepairBackend {
    fn from(backend: RepairBackend) -> Self {
        Self::from_active(backend)
    }
}

/// The provider account one automatic repair ran on: its identity in the
/// Mutator's account list, and the name a person gave it in Settings. The
/// address an account signed in with never travels here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairAccount {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl RepairAccount {
    #[must_use]
    pub fn display(&self, backend: RepairBackend) -> String {
        match &self.name {
            Some(name) if !name.is_empty() => name.clone(),
            _ if self.id == crate::provider_accounts::DEFAULT_ACCOUNT => {
                format!("the default {} login", backend.label())
            }
            _ => format!(
                "{} account {}",
                backend.label(),
                self.id.get(..8).unwrap_or(&self.id)
            ),
        }
    }
}

/// Reads enabled repair providers from Mutator Settings right before model selection via the shared
/// bounded, ownership-checked reader; missing/empty settings mean none enabled, and no provider is
/// probed.
pub fn enabled_repair_providers(
    shared_state_directory: &Path,
) -> anyhow::Result<Vec<RepairBackend>> {
    use anyhow::ensure;

    #[derive(Deserialize)]
    struct ProviderSettings {
        schema: u32,
        #[serde(default)]
        enabled_providers: Vec<RecordedRepairBackend>,
    }

    let Some((path, settings)) =
        seeddesk_core::vm_slots::read_mutator_settings::<ProviderSettings>(shared_state_directory)?
    else {
        return Ok(Vec::new());
    };
    ensure!(
        settings.schema == seeddesk_core::vm_slots::MUTATOR_SETTINGS_SCHEMA,
        "Mutator settings {} have an unsupported version",
        path.display()
    );
    Ok(settings
        .enabled_providers
        .into_iter()
        .filter_map(RecordedRepairBackend::active)
        .collect())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProposalStatus {
    AwaitingApproval,
    Queued,
    Integrating,
    /// Merge conflicted; manager rolled back its worktree and delegated to the originating chat
    /// until `HandBackConflictResolution` passes. Unacceptable/superseded resolutions republish
    /// with a fresh `operation_id` (the durable instruction ID) and `notice` to re-wake the chat.
    Conflict {
        operation_id: String,
        integration_oid: String,
        /// Why this delegation was published again, for the chat that has to
        /// act on it. Absent on the first delegation of a conflict and on
        /// records written before this field existed.
        #[serde(default)]
        notice: Option<String>,
        /// The integration commit of each asset repository the proposal works
        /// in, which the chat merges into its worktree there as it merges
        /// `integration_oid` into its SeedDesk worktree.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        repositories: Vec<RepositoryCommit>,
    },
    /// Used for validation and canonical-sync repairs; proposal merge conflicts use Conflict.
    AwaitingConflictRepair {
        operation_id: String,
    },
    AwaitingRepairApproval {
        operation_id: String,
        repaired_oid: String,
    },
    Integrated {
        integration_oid: String,
    },
    Landed {
        canonical_oid: String,
    },
    Withdrawn,
    Blocked {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairRecord {
    pub operation_id: String,
    pub operation: GitOperationKind,
    #[serde(deserialize_with = "Option::deserialize")]
    pub proposal_id: Option<String>,
    pub backend: RecordedRepairBackend,
    /// The exact model the next automatic attempt will run. It climbs the
    /// new-chat picker's rows durably after each unsuccessful model.
    #[serde(default)]
    pub model: RepairModel,
    /// Models found exhausted since the last capacity wait. Escalation skips
    /// them until that wait ends. The name predates the picker ranking.
    #[serde(default)]
    pub exhausted_terminal_models: Vec<RepairModel>,
    /// Models that failed with unknown usage since the last capacity wait (skipped while usage
    /// stays unknown); once all enabled models in the picker's top enabled row are here or
    /// exhausted, repair waits 5 minutes.
    #[serde(default)]
    pub unknown_usage_terminal_failures: Vec<RepairModel>,
    /// A validation model made no edits and requested one retry of the exact
    /// gate. If that retry fails, a successor repair escalates past it.
    #[serde(default)]
    pub clean_validation_retry: bool,
    pub before_oid: String,
    pub target_oid: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub resulting_oid: Option<String>,
    pub status: RepairStatus,
    /// How many models have been handed this repair, counting those of the
    /// earlier repairs its chat carried on from.
    pub attempt: u32,
    /// How many results in a row the manager returned to the current model.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub returned_results: u32,
    pub created_unix_ms: u64,
    /// The Mutator chat carrying this repair, once one is bound. Every model
    /// the repair is handed to works in this one chat.
    #[serde(default)]
    pub repair_chat: Option<RepairChatBinding>,
    /// The instruction published for the current attempt; see
    /// [`ManagerPhase::RepairingInChat`]. `None` until the manager has
    /// checked that the attempt's model can run.
    #[serde(default)]
    pub instruction_id: Option<String>,
    #[serde(default)]
    pub notice: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<RepairRepository>,
    /// What failed and what was being tested, for a validation repair that is
    /// not settled yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<ValidationFailureContext>,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // the signature serde calls
fn is_zero(count: &u32) -> bool {
    *count == 0
}

/// What a repair chat is told about the gate that failed. It is recorded once,
/// when the failure is registered, so every delivery of an instruction reads
/// the same however the log and the queue have changed since.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidationFailureContext {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_jobs: Vec<String>,
    /// Bounded excerpts of the gate's framed failure diagnostics.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub diagnostics: String,
    /// The proposals the failed integration commit carries, in queue order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proposals: Vec<BatchedProposal>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchedProposal {
    pub title: String,
    pub chat_id: String,
    pub commit_oid: String,
}

impl RepairRecord {
    /// Whether a gate failing on `integration_oid` hands the repair that
    /// follows to this repair's chat: its accepted result is that commit, or
    /// it asked for that exact commit to be built and tested once more.
    pub fn continues_at(&self, integration_oid: &str) -> bool {
        (self.status == RepairStatus::Approved
            && self.resulting_oid.as_deref() == Some(integration_oid))
            || (self.status == RepairStatus::Superseded
                && self.clean_validation_retry
                && self.before_oid == integration_oid)
    }

    /// True while integration is at `continues_at` and unvalidated; such a chat keeps its workspace
    /// even when archived because the manager only hands follow-on repairs to chats with intact
    /// workspaces.
    pub fn awaits_its_gate(&self, integration: &IntegrationState) -> bool {
        integration.validated_oid != integration.oid
            && integration
                .oid
                .as_deref()
                .is_some_and(|oid| self.continues_at(oid))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairChatBinding {
    pub chat_id: String,
    pub worktree: PathBuf,
    pub base_oid: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<RepositoryWorktree>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepairStatus {
    AwaitingEdits,
    AwaitingApproval,
    AwaitingDecision,
    Approved,
    Rejected,
    Superseded,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidationRecord {
    pub oid: String,
    pub attempt: u32,
    pub started_unix_ms: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub completed_unix_ms: Option<u64>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub success: Option<bool>,
    pub output_path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum ActivitySource {
    Validation {
        oid: String,
        attempt: u32,
        stage: String,
    },
}

/// One output line from a running child; `sequence` is 1-based per stream so clients can
/// deduplicate and detect lines dropped by the bounded window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityLine {
    pub sequence: u64,
    pub timestamp_unix_ms: u64,
    pub text: String,
}

/// Live child output stream; deliberately never persisted (so restarted managers do not replay it),
/// with `output_path` holding the durable bounded log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityStream {
    /// Identifies this one run. A client which sees an identity it does not
    /// hold is watching a new child and starts its line numbering over.
    pub stream_id: String,
    pub source: ActivitySource,
    pub output_path: PathBuf,
    pub started_unix_ms: u64,
    /// Whether the child has ended. A finished stream is still published so
    /// what the last run said stays readable until the next one starts.
    pub finished: bool,
    pub lines: Vec<ActivityLine>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagerEvent {
    pub event_id: u64,
    pub timestamp_unix_ms: u64,
    pub kind: ManagerEventKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum ManagerEventKind {
    Started,
    Stopped,
    ReconcileRequested {
        reason: String,
    },
    PauseRequested {
        reason: String,
    },
    PhaseChanged {
        from: Box<ManagerPhase>,
        to: Box<ManagerPhase>,
    },
    CanonicalObserved {
        branch: String,
        oid: String,
        clean: bool,
    },
    ProposalSubmitted {
        proposal_id: String,
        commit_oid: String,
    },
    ProposalStatusChanged {
        proposal_id: String,
        status: ProposalStatus,
    },
    GitOperationStarted {
        operation_id: String,
        operation: GitOperationKind,
        before_oid: String,
        target_oid: String,
    },
    GitOperationFinished {
        operation_id: String,
        resulting_oid: String,
    },
    UnexpectedRepairDecision {
        operation_id: String,
        diff_sha256: String,
        broker_paths: Vec<String>,
        #[serde(default)]
        acceptance_paths: Vec<String>,
        patch_path: PathBuf,
    },
    /// The repair was handed to a Mutator chat, or a published instruction
    /// replaced the one before it.
    RepairDelegated {
        operation_id: String,
        model: RepairModel,
        attempt: u32,
        instruction_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notice: Option<String>,
    },
    RepairChatBound {
        operation_id: String,
        chat_id: String,
    },
    RepairChatAttemptEnded {
        operation_id: String,
        model: RepairModel,
        attempt: u32,
    },
    RepairModelEscalated {
        operation_id: String,
        from: RepairModel,
        to: RepairModel,
        reason: String,
    },
    RepairCapacityUnavailable {
        operation_id: String,
        retry_not_before_unix_ms: u64,
        reason: String,
    },
    ValidationStarted {
        oid: String,
        attempt: u32,
        output_path: PathBuf,
    },
    ValidationFinished {
        oid: String,
        success: bool,
        output_path: PathBuf,
    },
    /// Validation was cancelled to restart after queued proposals merge; carries no verdict
    /// (`ValidationFinished` remains the sole pass/fail event).
    ValidationCancelled {
        oid: String,
        attempt: u32,
        output_path: PathBuf,
    },
    ValidationPrerequisiteUnavailable {
        oid: String,
        reason: String,
        output_path: PathBuf,
    },
    Waiting {
        reason: String,
    },
    Landed {
        oid: String,
    },
    /// The manager is staging the runtime retained for a landed commit as
    /// the canonical generation, so that `Super+W` activates what landed.
    PublicationStarted {
        oid: String,
    },
    /// `Super+W` now activates the landed commit's runtime. A publication
    /// that fails ends in a [`Self::Diagnostic`] instead, and never reopens
    /// the landing it followed.
    PublicationFinished {
        oid: String,
    },
    Blocked {
        reason: String,
        recovery: String,
    },
    DependencyApprovalChanged {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        question: Option<Box<DependencyApprovalQuestion>>,
    },
    Diagnostic {
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_usage::ProviderCapacity;

    #[test]
    fn optional_values_are_still_required_wire_fields() {
        let encoded = serde_json::to_value(ManagerRequest::Subscribe {
            after_event_id: None,
        })
        .unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({
                "request": "subscribe",
                "after_event_id": null,
            })
        );
        let mut missing = encoded;
        missing.as_object_mut().unwrap().remove("after_event_id");
        assert!(serde_json::from_value::<ManagerRequest>(missing).is_err());
    }

    #[test]
    fn action_wire_shape_is_stable() {
        let request = ManagerRequest::Act {
            action: ManagerAction::ApproveProposal {
                proposal_id: "proposal-1".to_owned(),
                expected_commit_oid: "a".repeat(40),
                expected_candidate_id: "b".repeat(64),
                activation_token: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
            },
        };
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({
                "request": "act",
                "action": {
                    "action": "approve_proposal",
                    "proposal_id": "proposal-1",
                    "expected_commit_oid": "a".repeat(40),
                    "expected_candidate_id": "b".repeat(64),
                    "activation_token": "550e8400-e29b-41d4-a716-446655440000",
                }
            })
        );
    }

    #[test]
    fn cancel_validation_names_the_exact_run_it_stops() {
        let request = ManagerRequest::Act {
            action: ManagerAction::CancelValidation {
                expected_oid: "a".repeat(40),
                expected_attempt: 3,
            },
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({
                "request": "act",
                "action": {
                    "action": "cancel_validation",
                    "expected_oid": "a".repeat(40),
                    "expected_attempt": 3,
                }
            })
        );
        // The attempt is what separates the run a person watched from the one
        // their request would otherwise land on, so it is never optional.
        let mut missing = serde_json::to_value(&request).unwrap();
        missing["action"]
            .as_object_mut()
            .unwrap()
            .remove("expected_attempt");
        assert!(serde_json::from_value::<ManagerRequest>(missing).is_err());
    }

    #[test]
    fn a_stopped_run_is_not_a_validation_verdict() {
        let cancelled = ManagerEventKind::ValidationCancelled {
            oid: "a".repeat(40),
            attempt: 2,
            output_path: PathBuf::from("/state/validation/log"),
        };
        assert_eq!(
            serde_json::to_value(&cancelled).unwrap(),
            serde_json::json!({
                "event": "validation_cancelled",
                "oid": "a".repeat(40),
                "attempt": 2,
                "output_path": "/state/validation/log",
            })
        );
        // Nothing may decode a stopped run as the failed verdict that starts
        // an automatic repair.
        let mut as_finished = serde_json::to_value(&cancelled).unwrap();
        as_finished["event"] = serde_json::Value::from("validation_finished");
        assert!(serde_json::from_value::<ManagerEventKind>(as_finished).is_err());
    }

    #[test]
    fn stable_approval_wire_shape_is_stable() {
        let request = ManagerRequest::Act {
            action: ManagerAction::ApproveStableProposal {
                proposal_id: "proposal-1".to_owned(),
                expected_commit_oid: "a".repeat(40),
            },
        };
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({
                "request": "act",
                "action": {
                    "action": "approve_stable_proposal",
                    "proposal_id": "proposal-1",
                    "expected_commit_oid": "a".repeat(40),
                }
            })
        );
    }

    /// The action a Mutator sends when a person forces a merge the running
    /// session could never preview. It names the exact commit and nothing
    /// else: there is no activation to bind to.
    #[test]
    fn unreviewed_approval_wire_shape_is_stable() {
        let request = ManagerRequest::Act {
            action: ManagerAction::ApproveUnreviewedProposal {
                proposal_id: "proposal-1".to_owned(),
                expected_commit_oid: "a".repeat(40),
            },
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({
                "request": "act",
                "action": {
                    "action": "approve_unreviewed_proposal",
                    "proposal_id": "proposal-1",
                    "expected_commit_oid": "a".repeat(40),
                }
            })
        );
        assert_eq!(
            serde_json::from_value::<ManagerRequest>(serde_json::to_value(&request).unwrap())
                .unwrap(),
            request
        );
    }

    #[test]
    fn documentation_submission_and_approval_have_explicit_wire_evidence() {
        let submission = ManagerRequest::Act {
            action: ManagerAction::SubmitProposal {
                automatic: false,
                repositories: Vec::new(),
                chat_id: "chat-1".to_owned(),
                backend: RecordedRepairBackend::Codex,
                model: RepairModel::CodexSol,
                title: "Documentation".to_owned(),
                worktree: PathBuf::from("/worktree"),
                base_oid: "a".repeat(40),
                commit_oid: "b".repeat(40),
                hot_reloadable: false,
                documentation_only: true,
            },
        };
        let encoded = serde_json::to_value(&submission).unwrap();
        assert_eq!(encoded["action"]["documentation_only"], true);
        assert_eq!(
            serde_json::from_value::<ManagerRequest>(encoded).unwrap(),
            submission
        );

        let approval = ManagerRequest::Act {
            action: ManagerAction::ApproveDocumentationProposal {
                proposal_id: "proposal-1".to_owned(),
                expected_commit_oid: "b".repeat(40),
            },
        };
        assert_eq!(
            serde_json::to_value(&approval).unwrap(),
            serde_json::json!({
                "request": "act",
                "action": {
                    "action": "approve_documentation_proposal",
                    "proposal_id": "proposal-1",
                    "expected_commit_oid": "b".repeat(40),
                }
            })
        );
    }

    #[test]
    fn unexpected_repair_actions_bind_exact_evidence() {
        let accept = ManagerRequest::Act {
            action: ManagerAction::AcceptUnexpectedRepair {
                operation_id: "repair-1".to_owned(),
                expected_diff_sha256: "a".repeat(64),
            },
        };
        assert_eq!(
            serde_json::to_value(&accept).unwrap(),
            serde_json::json!({
                "request": "act",
                "action": {
                    "action": "accept_unexpected_repair",
                    "operation_id": "repair-1",
                    "expected_diff_sha256": "a".repeat(64),
                }
            })
        );
        let retired = serde_json::json!({
            "request": "act",
            "action": {
                "action": "accept_unexpected_stable_repair",
                "operation_id": "repair-1",
                "expected_diff_sha256": "a".repeat(64),
            }
        });
        assert!(serde_json::from_value::<ManagerRequest>(retired).is_err());

        let repair_chat = ManagerRequest::Act {
            action: ManagerAction::AcceptRepairChat {
                expected_repositories: Vec::new(),
                operation_id: "repair-1".to_owned(),
                chat_id: "mutator/0123456789abcdef0123456789abcdef/chat-7".to_owned(),
                expected_repaired_oid: "b".repeat(40),
            },
        };
        assert_eq!(
            serde_json::to_value(repair_chat).unwrap()["action"]["action"],
            "accept_repair_chat"
        );

        // An ended attempt names the exact instruction it answered, which is
        // what keeps a late report from ending the attempt that replaced it.
        let ended = ManagerRequest::Act {
            action: ManagerAction::RepairChatAttemptEnded {
                operation_id: "repair-1".to_owned(),
                chat_id: "mutator/0123456789abcdef0123456789abcdef/chat-7".to_owned(),
                instruction_id: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
            },
        };
        let mut encoded = serde_json::to_value(&ended).unwrap();
        assert_eq!(encoded["action"]["action"], "repair_chat_attempt_ended");
        assert_eq!(
            serde_json::from_value::<ManagerRequest>(encoded.clone()).unwrap(),
            ended
        );
        encoded["action"]
            .as_object_mut()
            .unwrap()
            .remove("instruction_id");
        assert!(serde_json::from_value::<ManagerRequest>(encoded).is_err());

        // A hand-back names the delegation it answers; a proposal that
        // changes asset repositories alone names no SeedDesk commit at all.
        let handed_back = ManagerRequest::Act {
            action: ManagerAction::HandBackConflictResolution {
                proposal_id: "proposal-1".to_owned(),
                operation_id: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
                chat_id: "mutator/0123456789abcdef0123456789abcdef/chat-7".to_owned(),
                expected_commit_oid: None,
                expected_repositories: vec![RepositoryCommit {
                    name: "sketches".to_owned(),
                    oid: "c".repeat(40),
                }],
            },
        };
        let encoded = serde_json::to_value(&handed_back).unwrap();
        assert_eq!(encoded["action"]["action"], "hand_back_conflict_resolution");
        assert_eq!(
            encoded["action"]["expected_commit_oid"],
            serde_json::Value::Null
        );
        assert_eq!(
            serde_json::from_value::<ManagerRequest>(encoded.clone()).unwrap(),
            handed_back
        );
        for required in [
            "operation_id",
            "expected_commit_oid",
            "expected_repositories",
        ] {
            let mut missing = encoded.clone();
            missing["action"].as_object_mut().unwrap().remove(required);
            assert!(
                serde_json::from_value::<ManagerRequest>(missing).is_err(),
                "{required} is a required field"
            );
        }

        // A person no longer steers a repair by stopping a manager-run agent:
        // the repair is a chat, and the chat takes what they write.
        let retired = serde_json::json!({
            "request": "act",
            "action": {
                "action": "redirect_repair",
                "operation_id": "repair-1",
                "expected_attempt": 1,
                "guidance": "look at the log",
            }
        });
        assert!(serde_json::from_value::<ManagerRequest>(retired).is_err());
    }

    #[test]
    fn repair_decision_phase_names_the_chat_commit_and_separates_path_classes() {
        let current = ManagerPhase::AwaitingUnexpectedRepairDecision {
            operation_id: "repair-1".to_owned(),
            before_oid: "a".repeat(40),
            repaired_oid: "b".repeat(40),
            diff_sha256: "c".repeat(64),
            broker_paths: vec!["src/compositor.rs".to_owned()],
            acceptance_paths: vec!["tests/vm/vm_test.py".to_owned()],
            patch_path: PathBuf::from("/state/repair.patch"),
            validation_output_path: None,
        };
        let encoded = serde_json::to_value(&current).unwrap();
        assert_eq!(encoded["phase"], "awaiting_unexpected_repair_decision");
        assert_eq!(encoded["repaired_oid"], "b".repeat(40));
        assert_eq!(
            encoded["broker_paths"],
            serde_json::json!(["src/compositor.rs"])
        );
        assert_eq!(
            encoded["acceptance_paths"],
            serde_json::json!(["tests/vm/vm_test.py"])
        );
        assert_eq!(
            serde_json::from_value::<ManagerPhase>(encoded).unwrap(),
            current
        );

        let event = ManagerEventKind::UnexpectedRepairDecision {
            operation_id: "repair-1".to_owned(),
            diff_sha256: "c".repeat(64),
            broker_paths: Vec::new(),
            acceptance_paths: vec!["tests/vm/vm_test.py".to_owned()],
            patch_path: PathBuf::from("/state/repair.patch"),
        };
        let encoded = serde_json::to_value(&event).unwrap();
        assert_eq!(encoded["event"], "unexpected_repair_decision");
        assert_eq!(
            encoded["acceptance_paths"],
            serde_json::json!(["tests/vm/vm_test.py"])
        );
    }

    /// The one phase a repair spends with its chat says everything a Mutator
    /// needs to create, bind and instruct that chat, and nothing optional in
    /// it may simply be left out.
    #[test]
    fn a_repair_chat_phase_round_trips_with_every_field_explicit() {
        let phase = ManagerPhase::RepairingInChat {
            repositories: Vec::new(),
            operation_id: "repair-1".to_owned(),
            operation: GitOperationKind::MergeCanonical,
            proposal_id: None,
            base_oid: "a".repeat(40),
            incoming_oid: Some("b".repeat(40)),
            validation_output_path: None,
            model: RepairModel::CodexAstra,
            attempt: 2,
            instruction_id: Some("550e8400-e29b-41d4-a716-446655440000".to_owned()),
            notice: Some("the result did not contain the canonical commit".to_owned()),
            repair_chat: Some(RepairChatBinding {
                repositories: Vec::new(),
                chat_id: "mutator/0123456789abcdef0123456789abcdef/chat-7".to_owned(),
                worktree: PathBuf::from("/worktrees/chat-7"),
                base_oid: "a".repeat(40),
            }),
        };
        assert!(!phase.is_transactional());
        let encoded = serde_json::to_value(&phase).unwrap();
        assert_eq!(encoded["phase"], "repairing_in_chat");
        assert_eq!(encoded["operation"], "merge_canonical");
        assert_eq!(encoded["model"], "codex-astra");
        assert_eq!(
            serde_json::from_value::<ManagerPhase>(encoded.clone()).unwrap(),
            phase
        );
        let mut missing = encoded;
        missing.as_object_mut().unwrap().remove("instruction_id");
        assert!(serde_json::from_value::<ManagerPhase>(missing).is_err());

        for retired in [
            "repairing",
            "awaiting_conflict_repair",
            "waiting_for_repair_backend",
        ] {
            assert!(
                serde_json::from_value::<ManagerPhase>(serde_json::json!({
                    "phase": retired,
                    "operation_id": "repair-1",
                }))
                .is_err(),
                "{retired} is a retired phase"
            );
        }
    }

    #[test]
    fn a_validating_phase_without_a_failure_count_counts_none() {
        let legacy = serde_json::json!({
            "phase": "validating",
            "oid": "a".repeat(40),
            "attempt": 2,
            "started_unix_ms": 1_725_000_000_123_u64,
            "output_path": "/logs/validation.log",
        });
        assert!(
            matches!(
                serde_json::from_value::<ManagerPhase>(legacy).unwrap(),
                ManagerPhase::Validating {
                    failures_since_merge: 0,
                    ..
                }
            ),
            "a record written before the count was published must count no failures"
        );

        let counted = serde_json::json!({
            "phase": "validating",
            "oid": "a".repeat(40),
            "attempt": 2,
            "started_unix_ms": 1_725_000_000_123_u64,
            "output_path": "/logs/validation.log",
            "failures_since_merge": 3,
        });
        let read = serde_json::from_value::<ManagerPhase>(counted).unwrap();
        let encoded = serde_json::to_value(&read).unwrap();
        assert_eq!(encoded["failures_since_merge"], serde_json::json!(3));
        assert!(matches!(
            serde_json::from_value::<ManagerPhase>(encoded).unwrap(),
            ManagerPhase::Validating {
                failures_since_merge: 3,
                ..
            }
        ));
    }

    #[test]
    fn transactional_phases_are_explicit() {
        let adoption = ManagerPhase::AdoptingCanonical {
            branch: "main".to_owned(),
            oid: "c".repeat(40),
        };
        assert!(adoption.is_transactional());
        assert_eq!(
            serde_json::to_value(&adoption).unwrap(),
            serde_json::json!({
                "phase": "adopting_canonical",
                "branch": "main",
                "oid": "c".repeat(40),
            })
        );
        assert!(ManagerPhase::Landing {
            expected_canonical_oid: "a".repeat(40),
            integration_oid: "b".repeat(40),
        }
        .is_transactional());
        assert!(!ManagerPhase::WaitingForCleanCheckout {
            integration_oid: "b".repeat(40),
        }
        .is_transactional());
    }

    #[test]
    fn recovery_phases_round_trip_with_stable_nontransactional_wire_shapes() {
        let phases = [
            (
                ManagerPhase::WaitingForValidationPrerequisite {
                    oid: "a".repeat(40),
                    reason: "KVM is unavailable".to_owned(),
                    output_path: PathBuf::from("/logs/preflight.log"),
                },
                serde_json::json!({
                    "phase": "waiting_for_validation_prerequisite",
                    "oid": "a".repeat(40),
                    "reason": "KVM is unavailable",
                    "output_path": "/logs/preflight.log",
                }),
            ),
            (
                ManagerPhase::WaitingForRetryableOperation {
                    operation: RetryableOperationKind::IntegrateProposal,
                    proposal_id: Some("proposal-1".to_owned()),
                    oid: "b".repeat(40),
                    reason: "Git index is busy".to_owned(),
                },
                serde_json::json!({
                    "phase": "waiting_for_retryable_operation",
                    "operation": "integrate_proposal",
                    "proposal_id": "proposal-1",
                    "oid": "b".repeat(40),
                    "reason": "Git index is busy",
                }),
            ),
        ];

        for (phase, expected) in phases {
            assert!(!phase.is_transactional());
            let encoded = serde_json::to_value(&phase).unwrap();
            assert_eq!(encoded, expected);
            assert_eq!(
                serde_json::from_value::<ManagerPhase>(encoded).unwrap(),
                phase
            );
        }
    }

    #[test]
    fn activity_round_trips_with_a_stable_wire_shape() {
        let activity = ActivityStream {
            stream_id: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
            source: ActivitySource::Validation {
                oid: "a".repeat(40),
                attempt: 2,
                stage: "validation gate".to_owned(),
            },
            output_path: PathBuf::from("/logs/validation.log"),
            started_unix_ms: 1_700_000_000_000,
            finished: false,
            lines: vec![ActivityLine {
                sequence: 7,
                timestamp_unix_ms: 1_700_000_000_500,
                text: "cargo test".to_owned(),
            }],
        };
        let encoded = serde_json::to_value(ManagerResponse::Activity {
            activity: Box::new(activity.clone()),
        })
        .unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({
                "response": "activity",
                "activity": {
                    "stream_id": "550e8400-e29b-41d4-a716-446655440000",
                    "source": {
                        "source": "validation",
                        "oid": "a".repeat(40),
                        "attempt": 2,
                        "stage": "validation gate",
                    },
                    "output_path": "/logs/validation.log",
                    "started_unix_ms": 1_700_000_000_000_u64,
                    "finished": false,
                    "lines": [{
                        "sequence": 7,
                        "timestamp_unix_ms": 1_700_000_000_500_u64,
                        "text": "cargo test",
                    }],
                }
            })
        );
        assert_eq!(
            serde_json::from_value::<ManagerResponse>(encoded).unwrap(),
            ManagerResponse::Activity {
                activity: Box::new(activity)
            }
        );

        let validation = ActivitySource::Validation {
            oid: "a".repeat(40),
            attempt: 1,
            stage: "validation gate".to_owned(),
        };
        let encoded = serde_json::to_value(&validation).unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({
                "source": "validation",
                "oid": "a".repeat(40),
                "attempt": 1,
                "stage": "validation gate",
            })
        );
        assert_eq!(
            serde_json::from_value::<ActivitySource>(encoded).unwrap(),
            validation
        );
    }

    #[test]
    fn superseded_repair_status_round_trips_with_stable_wire_shape() {
        let encoded = serde_json::to_value(RepairStatus::Superseded).unwrap();
        assert_eq!(encoded, serde_json::json!("superseded"));
        assert_eq!(
            serde_json::from_value::<RepairStatus>(encoded).unwrap(),
            RepairStatus::Superseded
        );
    }

    /// The Flagship models are exactly the picker's top row, the one headed
    /// "Flagship": lower rows, retired models, and legacy records are not.
    #[test]
    fn only_the_pickers_top_row_holds_flagship_models() {
        assert_eq!(crate::agent_models::PICKER_ROWS[0].heading, "Flagship");
        let mut rows = RepairModel::picker_rows();
        for model in rows.next().unwrap() {
            assert!(model.is_flagship(), "{}", model.label());
        }
        for model in rows.flatten() {
            assert!(!model.is_flagship(), "{}", model.label());
        }
        for model in [
            RepairModel::CodexSol,
            RepairModel::ClaudeOpus,
            RepairModel::CursorSol,
            RepairModel::CursorOpus,
            RepairModel::CursorGrok46,
            RepairModel::CursorKimi,
            RepairModel::CursorGrok,
            RepairModel::CursorAuto,
            RepairModel::LegacyUnspecified,
        ] {
            assert!(!model.is_flagship(), "{}", model.label());
        }
    }

    /// Stored snapshots written before Cursor was retired may carry a `cursor`
    /// entry; reading them succeeds and every offered model reads its own
    /// active provider's capacity while retired entries carry no active backend.
    #[test]
    fn retired_cursor_entries_stay_off_the_picker_and_old_snapshots_still_read() {
        let spent = serde_json::json!({
            "read_unix_ms": 1_000,
            "windows": [{
                "label": "weekly",
                "scope": null,
                "used_percent": 100,
                "resets_at_unix_ms": null,
            }],
            "failure": null,
        });
        let snapshot: crate::provider_usage::UsageSnapshot =
            serde_json::from_value(serde_json::json!({
                "schema": crate::provider_usage::USAGE_SNAPSHOT_SCHEMA,
                "codex": spent,
                "claude": spent,
                "cursor": spent,
                "gemini": spent,
            }))
            .unwrap();
        for model in RepairModel::PICKER {
            assert!(
                !model.is_retired_provider(),
                "picker offered retired-provider model {}",
                model.label()
            );
            assert_eq!(
                snapshot.capacity(model, 1_001),
                ProviderCapacity::Unavailable,
                "{}",
                model.label()
            );
        }
        for retired in [
            RepairModel::CursorSol,
            RepairModel::CursorOpus,
            RepairModel::CursorGrok46,
            RepairModel::CursorKimi,
            RepairModel::CursorGrok,
            RepairModel::CursorAuto,
        ] {
            assert_eq!(retired.backend(), None);
            assert_eq!(snapshot.capacity(retired, 1_001), ProviderCapacity::Unknown);
        }
        assert_eq!(
            snapshot.capacity(RepairModel::LegacyUnspecified, 1_001),
            ProviderCapacity::Unknown
        );
    }

    #[test]
    fn backend_only_durable_records_decode_as_legacy_unspecified_models() {
        let proposal = ProposalRecord {
            submitted_automatically: false,
            repositories: Vec::new(),
            proposal_id: "proposal-1".to_owned(),
            chat_id: "chat-1".to_owned(),
            backend: RecordedRepairBackend::RetiredCursor,
            model: RepairModel::CursorAuto,
            title: "legacy proposal".to_owned(),
            worktree: PathBuf::from("/worktree"),
            base_oid: "a".repeat(40),
            commit_oid: "b".repeat(40),
            hot_reloadable: true,
            documentation_only: false,
            approved_unreviewed: false,
            submitted_unix_ms: 1,
            approved_unix_ms: None,
            approval_candidate_id: None,
            approval_activation_token: None,
            person_approved_range: None,
            status: ProposalStatus::Queued,
        };
        let mut encoded = serde_json::to_value(proposal).unwrap();
        assert_eq!(encoded["backend"], "cursor");
        encoded.as_object_mut().unwrap().remove("model");
        encoded
            .as_object_mut()
            .unwrap()
            .remove("submitted_automatically");
        encoded
            .as_object_mut()
            .unwrap()
            .remove("documentation_only");
        encoded
            .as_object_mut()
            .unwrap()
            .remove("approved_unreviewed");
        let decoded = serde_json::from_value::<ProposalRecord>(encoded).unwrap();
        assert_eq!(decoded.backend, RecordedRepairBackend::RetiredCursor);
        assert_eq!(decoded.model, RepairModel::LegacyUnspecified);
        assert!(!decoded.submitted_automatically);
        assert!(!decoded.documentation_only);
        assert!(
            !decoded.approved_unreviewed,
            "a record written before the override describes an ordinary approval"
        );

        let repair = RepairRecord {
            repositories: Vec::new(),
            operation_id: "repair-1".to_owned(),
            operation: GitOperationKind::ValidationFailure,
            proposal_id: Some("proposal-1".to_owned()),
            backend: RecordedRepairBackend::RetiredCursor,
            model: RepairModel::CursorAuto,
            exhausted_terminal_models: vec![RepairModel::CodexSol],
            unknown_usage_terminal_failures: vec![RepairModel::ClaudeOpus],
            clean_validation_retry: true,
            returned_results: 0,
            failure: None,
            before_oid: "b".repeat(40),
            target_oid: "b".repeat(40),
            resulting_oid: None,
            status: RepairStatus::AwaitingEdits,
            attempt: 1,
            created_unix_ms: 2,
            repair_chat: None,
            instruction_id: None,
            notice: None,
        };
        let mut encoded = serde_json::to_value(repair).unwrap();
        assert_eq!(encoded["backend"], "cursor");
        let object = encoded.as_object_mut().unwrap();
        for field in [
            "model",
            "exhausted_terminal_models",
            "unknown_usage_terminal_failures",
            "clean_validation_retry",
            "repair_chat",
            "instruction_id",
            "notice",
        ] {
            object.remove(field);
        }
        let decoded = serde_json::from_value::<RepairRecord>(encoded).unwrap();
        assert_eq!(decoded.backend, RecordedRepairBackend::RetiredCursor);
        assert_eq!(decoded.model, RepairModel::LegacyUnspecified);
        assert!(decoded.exhausted_terminal_models.is_empty());
        assert!(decoded.unknown_usage_terminal_failures.is_empty());
        assert!(!decoded.clean_validation_retry);

        assert!(decoded.repair_chat.is_none());
        assert!(decoded.instruction_id.is_none());
    }

    #[test]
    fn retryable_infrastructure_event_round_trips_with_stable_wire_shape() {
        let event = ManagerEventKind::PauseRequested {
            reason: "inspect the current repair".to_owned(),
        };
        let encoded = serde_json::to_value(&event).unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({
                "event": "pause_requested",
                "reason": "inspect the current repair",
            })
        );
        assert_eq!(
            serde_json::from_value::<ManagerEventKind>(encoded).unwrap(),
            event
        );

        let event = ManagerEventKind::ValidationPrerequisiteUnavailable {
            oid: "a".repeat(40),
            reason: "KVM is unavailable".to_owned(),
            output_path: PathBuf::from("/logs/preflight.log"),
        };
        let encoded = serde_json::to_value(&event).unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({
                "event": "validation_prerequisite_unavailable",
                "oid": "a".repeat(40),
                "reason": "KVM is unavailable",
                "output_path": "/logs/preflight.log",
            })
        );
        assert_eq!(
            serde_json::from_value::<ManagerEventKind>(encoded).unwrap(),
            event
        );

        let event = ManagerEventKind::RepairDelegated {
            operation_id: "repair-1".to_owned(),
            model: RepairModel::CodexSol,
            attempt: 2,
            instruction_id: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
            notice: None,
        };
        let encoded = serde_json::to_value(&event).unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({
                "event": "repair_delegated",
                "operation_id": "repair-1",
                "model": "codex-sol",
                "attempt": 2,
                "instruction_id": "550e8400-e29b-41d4-a716-446655440000",
            })
        );
        assert_eq!(
            serde_json::from_value::<ManagerEventKind>(encoded).unwrap(),
            event
        );
        for retired in [
            "repair_agent_started",
            "repair_agent_finished",
            "repair_backend_unavailable",
            "repair_redirected",
            "repair_required",
        ] {
            assert!(
                serde_json::from_value::<ManagerEventKind>(serde_json::json!({
                    "event": retired,
                    "operation_id": "repair-1",
                }))
                .is_err(),
                "{retired} is a retired event"
            );
        }
    }

    #[test]
    fn an_account_is_named_by_its_given_name_or_a_short_identity() {
        let account = |id: &str, name: Option<&str>| RepairAccount {
            id: id.to_owned(),
            name: name.map(ToOwned::to_owned),
        };
        assert_eq!(
            account("11111111111111111111111111111111", Some("Second"))
                .display(RepairBackend::Claude),
            "Second"
        );
        assert_eq!(
            account("default", None).display(RepairBackend::Codex),
            "the default Codex login"
        );
        assert_eq!(
            account("22222222222222222222222222222222", None).display(RepairBackend::Codex),
            "Codex account 22222222"
        );
    }
}
