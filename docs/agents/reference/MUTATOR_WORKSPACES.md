# Mutator workspace and integration architecture

Mutator owner readiness, invalidation, and recovery: [MUTATOR_EVENTS.md](MUTATOR_EVENTS.md). Canonical source, chat source, integration, and runtime preview have separate owners. Separate worktrees and branch refs isolate chats against accidental edits to canonical or sibling worktrees; ordinary sandboxes share writable `.git/objects/` and `compiler-cache` cooperatively (not a hard boundary against a broken or hostile process).

## Automatic merges and root code

**Settings → General → Never merge code that runs as root automatically** is the root-code stop (on until the person switches it off). When on, an accepted range affecting a root-running binary or an unanswered classification leaves Auto merge mode or the flake hunt's automatic route, awaiting the person's **Merge untested** press. When off, root classification does not block automatic merges (other eligibility and decision holds still apply). Classification is always published.

The stop reliably holds an honest agent's root change for the person, not a malicious or manipulated one (regardless of design): code landed via Auto merge can run unsandboxed as the person's account from landing on, and account code can alter what `sudo make run-fast` runs. Auto merge therefore trusts the agent with the account and, through it, root. Docs must not promise more, nor an unrun window between landing and **Restart SeedDesk** (none exists). Routes running landed code first include:

- **Landing**: merge manager stages the landed commit's retained runtime via that runtime's own controller (`publish_landed_canonical_generation`, `crates/seeddesk-merge-manager/src/canonical_generation.rs`).
- **Minute maintenance tick** (normally within a minute): merge manager runs the checkout's `scripts/background_maintenance.py` and imports (`crates/seeddesk-merge-manager/src/diagnostic_cleanup.rs`, [DIAGNOSTIC_CLEANUP.md](DIAGNOSTIC_CLEANUP.md)).
- **Mutator open**: restart check runs the checkout's `scripts/root_work_status.py` and imports every few seconds (`crates/seeddesk-core/src/root_work.rs`).
- **Automatic update check on**: update scans import the checkout's `scripts/` modules (`crates/seeddesk-mutator-backend/src/portals/`).
- **Flake hunt**: runs `scripts/flake_hunt.py` from a worktree following canonical.
- **Canonical checkout**: any `make` run.

For a stable-boundary change, "takes effect after landing and Restart SeedDesk" means when the running broker, controller, and merge manager are replaced—not when landed code first runs.

Within that promise, only the person's own presses cover root code, and only for the files that press was shown: landing recheck, hand-back root hold, and batch Markdown allowance recompute the approved range's own changed paths via the shared rule and count only those. A proposal approved as Markdown-only is also checked where it merges: if integration or an asset-repo integration would change anything besides Markdown, the merge is undone and the proposal waits for new approval. A chat's own change is what its head holds differently from every merged-in side, counting a side for a path only if it changed that path itself since parting from base (`paths_less_merged_in`, `crates/seeddesk-workflow/src/chat_range.rs`, shared by the Mutator window and merge manager); restoring a root file to older history counts as the chat's own change. Conflict resolution stays under its proposal's approval only for root paths the approved commit's own range listed and changed against base and the resolution holds identically. At landing, cover is strictly each proposal's `person_approved_range` (exact range of the person's approval press—never moved by later resolutions, never set by automatic approval) plus repair results the person accepted on their card; everything else is asked again under the current setting.

The choice lives in the repository's Mutator settings file as `root_code_stops_automatic_merges` (hidden from agent sandboxes). Each chat host and the merge manager read that file at decision time via `root_code_stops_automatic_merges` (`crates/seeddesk-workflow/src/preview_closure.rs`), never from a client; a window's own automatic presses use its copy, following other windows' saves. Missing, unreadable, or untrusted files—or a missing field—keep the stop on.

Root classification covers every tracked path in `root/` (setup, build inputs, tests, packaged account code), uses both revisions' closures over only the chat's own range (subtracting independently accounted canonical and integration work), and still includes any crossed old inline recipe. Historical revisions retain declaration and source walks with typed refusals for unsupported inputs; independent package fixtures verify installed-byte provenance ([host-package sources](ROOT_PACKAGE.md), [rootless launch](ROOTLESS_LAUNCH.md#host-package-preview-and-root-classification)). Merge-manager executable changes have no preview but may merge automatically. Automatic submission and approval each name their origin; the manager independently reclassifies the exact recorded range at both steps.

The manager enforces the same stop (reading the person's settings file) wherever a commit nobody pressed enters integration:

- **Automatic repair**: if `base..repaired` changes root code or its root walk is unanswered, it stops on the repair's exact-patch decision card regardless of model or batch, listing those paths among its broker paths; the person's acceptance stays valid if they switch the stop off while it waits.
- **Conflict hand-back**: a chat head holding root code differing from the approved revision is Blocked and needs fresh approval.
- **Landing** (`root_code_no_press_covered`): rechecks the whole batch; every changed root path must match exactly how an integrated proposal's own recorded range or a person-accepted repair result left it, else the manager blocks before canonical moves.

With the stop off, these root-code holds do not apply, but dependency audits (including `root/supply-chain/audits.toml`) still stop every model's repair.

Before landing any repository or SeedDesk commit (`land_if_ready`, ahead of `land_repositories`), and early at gate start, the running Merge Manager judges every locked crate and pinned X server source in the tree being landed with its own build's `scripts/landing_dependencies.py` (read from Git objects of `build_id()`). It reads crates.io standing only from host-only `~/.cache/seeddesk/crate-standing/` and stores fetched index records only in `dependency-records/` in its own state directory (unchangeable by sandboxes); sandboxes for chats, builds, validations, asset-repository builds, and flake hunts do not mount the approvals directory. Where external approval lists `~/.local/share/seeddesk/dependency-approvals/v1/young-release-approvals.csv` or `unestablished-crate-approvals.csv` exist:

- Releases younger than 30 days need both a `FRESHNESS_EXCEPTIONS` entry and a matching CSV receipt; unestablished crates need both an `audits.toml` declaration and a matching CSV receipt. Otherwise the manager holds in `ReadyToLand` and asks the person in the Merge Manager window (Approve appends one line to the existing list and lands without a second gate; Decline opens a Merge Manager repair chat with no automatic instruction and a prepared draft).
- A range that adds to `FRESHNESS_EXCEPTIONS` or to an `audits.toml`, or changes an asset repository's `seeddesk-app-repository.toml`, together with an app's `Cargo.lock`, gets no preview (`PreviewUnavailable`, `without_preview_of_new_admissions`) because Try would run the release before that question; held Shift still merges it untested.

Individually allowed proposals can combine into an unapproved class: the manager classifies every merged result, and `ClassRefusal` is final for those commits. On refusal (including finished-merge recovery and startup), it resets the scratch checkout to the pre-merge integration commit, marks that one proposal Blocked with a reason, and continues the queue. If integration was already refused pre-merge, the proposal returns to the queue and the manager stops for a person. Failures to determine the class keep retrying. An integrated Markdown-only proposal covers exactly the Markdown contents it changed, should a standing program embed them. A refused result of an accepted repair supersedes the repair and stops the manager; resuming makes the repair again.
## Source ownership

- **Canonical checkout**: passed to account `make run`; its `make check`
  advances the broker-owned `Super+W` candidate.
- **Chat directory**: `chat-<id>-<uuid>` under repo-specific
  `.seeddesk-mutator-worktrees/`; owns branch `mutator/<uuid>/chat-<id>`.
  Legacy chats use it as their worktree; workspace chats open worktrees beneath
  it on demand. Ordinary opens start at canonical committed `HEAD` (no
  dirty/untracked files); forks with an open worktree start at source committed
  tip, keeping its recorded base.
- **Read-only canonical copy**: `<git-common-dir>/seeddesk/canonical-source/`.
- **Integration worktree** & `refs/seeddesk/merge-manager/integration`: owned
  solely by `seeddesk-merge-manager`. Durable records live in
  `<git-common-dir>/seeddesk/merge-manager/`; its control socket lives
  separately in `merge-manager-control/`, outside agent-readable records.

Settings may add existing storage bases beside the canonical-adjacent default
(created on first use). Each repo storage dir requires a matching private
`.seeddesk-storage-v1` marker (initialized only when empty); missing,
invalid-marker, nonempty-unmarked, or mismatched locations are unavailable.
Bases must belong to the account (or root, root-writable only). Mutator, merge
manager, and SDScheduler refuse world-writable account-owned bases, and
group-writable ones unless sticky or owned by the account's private group
(primary group, no other member, no other account's primary—keeps Ubuntu/Mint
umask-002 usable); a group-writable base with an ACL granting write to another
named account/group counts as shared. Refusals name `chmod g-w` or `chmod +t`
and Settings → Worktree storage. Re-checked on every pickup of recorded work:
chat start/restore/duplicate/archive cleanup, Mutator's crashed-chat VM sweep
(still ends the guest), sandbox read-only sibling storage and integration
checkout, X server cache seed, and merge manager start with its recorded
integration checkout; newly refused bases stop that work and keep their files
(Settings names the fix). Placement picks greatest projected usable space,
preferring filesystems with ≥200 GiB actually available; recorded destinations
persist across deferral, Settings changes, archive, and restore. SDScheduler
(`sdscheduler/src/config.cpp`) reads the same setting/marks, adds marked
`.seeddesk-private/sdscheduler/workspaces/` to local job disks, skips
unverifiable locations without writing, and applies Settings changes via config
watcher without restart.

New chats reserve 20 GiB speculative growth on their recorded storage
filesystem (plus any separate legacy payload filesystem when needed), decaying
linearly over 1 h from immutable `.birth-v1`; done/archive releases it,
reopening never renews age, and actual bytes stay counted. Queued/running Test
Worker Pool jobs with write budgets publish non-decaying per-filesystem
forecasts under live kernel leases, replacing overlapping speculation.
Admission rechecks free space minus other running budgets under the pool
decision lock; queued forecasts guide placement without blocking one another.
Completion, cancellation, or lost lease releases running budgets; late builds
acquire fresh ones. Estimates are conservative remaining-write budgets, not
guards against unrelated writers or unbounded growth.

Large private payloads (runtimes, VM bundles/baselines, provider caches, soaks,
guest scratch) live under `.seeddesk-private/` at recorded storage locations
outside writable checkouts; small routing records stay in
`<git-common-dir>/seeddesk/mutator-storage/`. Placement reservations remain
discoverable in `mutator-placement/` before lock release (transcript
publication cannot hide them); deferred chats reserve future destinations while
legacy routing stays accounted for until migrated. Migration holds owner,
process-exclusion, and lifecycle claims, preserves sparse files, hard links,
and timestamps, then switches the routing record; interrupted copies stay
discoverable and retry, and legacy copies remain until archive cleanup to
preserve open descriptors and publication leases. Unavailable recorded
locations fail instead of redirecting large writes. Agent/build sandboxes mask
private storage except narrow cache mounts. Shared component store: writable to
authoritative/Flake Gates and `make vm-build`, read-only to agents and
`make focused`, absent from other diagnostic builds.

Integration uses the same validated candidates/reservations, records its
destination before copying warm outputs or repairing Git registration, and
migrates only at idle startup with no pending integration/repair (existing
transactions keep their checkout). Capacity warnings include retained
locations, common Git, shared VM storage, and another 20 GiB
integration-builder reservation. Provisioned VM images share a locked cache;
runtime copies use a per-repo/filesystem content-addressed pool hard-linked
across bases on that filesystem (canonical inheritance can link existing
protected inodes), neither charged wholesale per chat nor deleted with one. The
[shared compiler store](COMPILER_CACHE.md) holds cooperatively immutable
library outputs (mounted read-write in ordinary sandboxes—no poisoning
defense); private targets keep fingerprints/writable state and reference it
across filesystems. Conversion holds the target Cargo lock; stored objects
persist while target links reference them.

Displayed chat size counts allocated blocks across checkout, private Git,
conversations, publication stages, and all private/legacy/failed-guest
payloads. One async inventory deduplicates hard links and counts sparse blocks;
chat reference totals cannot be summed as physical usage, while a separate
per-filesystem observation apportions linked blocks (growth reservations
separate). Content-free sampled peaks in `mutator-storage-peaks/` survive
archive/deletion with no paths; `python3 scripts/chat_storage_peaks.py` reports
counts, medians, nearest-rank 90th percentiles, and maxima (sampling can miss
transient peaks; retained chats are not a random sample). Chat/integration
build outputs are private; Git objects, required tool/auth state, provisioned
VM base, Test Worker Pool (used by every gate), and proofs share only as tools
require. Integration retains Cargo and fault-build targets across validations,
removing other untracked/ignored outputs on exact reset and top-level release
executables pre-gate, and discards both trees above
`RETAINED_BUILD_TREE_BUDGET_BYTES` (recording the event).

Headers show worktree, branch, base, and build/proposal state. **Merge
canonical in** and **Merge integration in** change only the chat: begun-chat
conflicts go to its agent as an ordinary Git merge (if unstartable, host tries
to undo only that request's conflict); prepared chats may merge pre-send
without starting a provider (failure keeps them prepared, undoes only that
request's conflict, and preserves existing work/operations and the opening).
Observations disable optional Git index writes/refreshes to avoid merge-lock
contention.

Background trial merges forecast collisions against published integration (or
canonical if unpublished) as an advisory status clause; failed forecasts are
diagnostic, never refusals. Acceptance enforces **canonical** compatibility:
pre-gate/sandbox/artifact-handoff/duration-record conflicts refuse with paths,
exact commit to merge, and finish/rerun instructions—touching no checkout,
binding no preview/lifecycle notice, and leaving the authenticated request's
old proof withdrawn. The broker rechecks when canonical moves and immediately
pre-acceptance; new conflicts refuse regardless of test verdict.
`.artifacts/gate-canonical/<attempt>.json` (`SEEDDESK_GATE_CANONICAL_COLLISION`)
stops new jobs, rekeys running jobs on the trial-merged tree, stops changed
jobs, and lets unchanged jobs finish for proof reuse (old gates may ignore it;
refusal still stands). Parked agents wake with the exact merge instruction;
refusal/restart preserves pool order and may recur.

Clean canonical advances are offered via
`.artifacts/gate-canonical/<attempt>-refresh/offer.json`
(`SEEDDESK_GATE_CANONICAL_REFRESH`) before/during a gate: unchanged planned job
keys reply `unaffected`; otherwise admission and running jobs stop and the gate
replies `merge`. Broker merges only while clean checkout, preview range, and
app commits still match the bound attempt (undoing otherwise). Successful
refresh replans and reuses unchanged proofs; acceptance, offer, history, wake,
and `scripts/check.sh` name the new merge commit. Declined/unanswered offers
keep the original commit; repeated refreshes are allowed. Integration
collisions stay advisory (chats need not import unlanded work); the manager
detects conflicts when integrating the exact proposal and returns them to its
owner.

Ordinary/prepared chats initially record transcript, sidecars, and workspace
plan; first startup creates the workspace dir before provider start/resume,
while repo worktrees open on demand or when explicitly prepared with work. Each
opened worktree records separately; missing retained branches refuse restore.
Duplication may create worktrees without starting a provider. Legacy deferred
checkout chats keep their one-way materialization marker and exact-start
recovery (including recorded-base fallback after rewritten canonical history).
Permanent startup failures write `<chat>.startup-refused`, explain once in
status/notice, and stop auto-retries—including any folder under Read-only
directories that cannot be opened link-free for chats (missing, leading through
a link, not a directory, containing `..`, overlapping worktree storage, or a
place chats must not see; record keeps the sentence naming it). Reopen, send, or a new window
retries once; other failures keep ordinary retry. Chat-change notices surface
externally prepared chats promptly via by-name read instead of waiting for
bounded catalog scans.

The chat catalog has no fixed count ceiling (including archived history);
discovery keeps a dir cursor and admits a bounded slice per turn. Each window
caches ≤16 MiB transcript text across unopened chats (visible conversations
pinned); eviction keeps latest streaming item identity and durable log so
updates preserve message counts and reopening restores full text. Live host
capacity limits running processes independently of history. Archived chats exit
the maintenance set once cleanup verifies workspace and disposable artifacts
are gone and host/pending operations retired; completed cleanup binds exact
inputs so results started pre-invalidation cannot settle that change. Initial
discovery verifies cleanup once in bounded worker slices. Ordinary model
changes visit only the indexed maintenance set (never reclaimed history) for
cleanup, retries, routing, storage, scheduler metadata, or frame preparation;
named store changes wake only their archive, and open/restore reads saved
conversations on demand. Reclaimed chats keep identity, relationships, reports,
drafts, and spending; sidebar structure caches separately from live
presentation, spending updates touch only affected coordinator totals, and
historical rows keep contributing without rejoining maintenance.
Running-generation checks cover maintained chats and currently viewed
historical chats rather than probing every archived checkout.

### Chat workspaces

Workspace chats start worktree-free (legacy chats keep theirs), recording
`worktrees_on_demand: true` and the workspace dir as `worktree`. Each agent
start generates `AGENTS.md` (reading routes) and `Makefile` (routed goals); the
workspace preamble describes this layout (legacy chats keep theirs).

Regeneration replaces generated `AGENTS.md` and `Makefile` entries without
following final symlinks, pinning their real workspace parent;
unchanged-content checks open regular files only (no link follow, no FIFO wait)
and read ≤ generated length + 1 byte. Generated provider config, staged
conversations, and credential mirrors also replace exact entries with pinned
private parent traversal and mirrored profile dirs. Private credentials sync to
the selected profile only when structurally valid as that provider's sign-in;
removed, empty, or unrecognisable copies never sync back (guarding against
accidental deletion/corrupt writes wiping host sign-in—sign-out stays a
Settings action—not against syntactically valid fake/substituted tokens).
Claude chats and Quarantine cells get only `claudeAiOauth` from
`.credentials.json` (never other Claude Code secrets: remote MCP OAuth
sign-ins/client secrets, sensitive plugin options); refreshes merge back only
that member, leaving others untouched. Native conversation import refuses links
and preserves existing regular private history; ordinary person document saves
keep deliberate symlink behaviour.

Materialization reserves a locked private Git dir pre-worktree. Brokers keep
endpoints/client mountpoints there; sandboxes mount the running Mutator image
read-only and pin its executable inode (no private copies or writable hard
links). Agent-start mounts grant only workspace, Git objects, and the chat's
ref/reflog/private dirs so later-opened worktrees commit under those grants.

SeedDesk's own Git (`crates/seeddesk-agent-git` for chat host, Mutator window,
and Merge Manager; `treeGit` in SDScheduler) enforces four rules:

1. **Explicit Git dirs (no discovery).** Open the chat's linked worktree from
   its record against the recorded common Git dir by descriptor (no link
   follow); `.git` must name a private dir directly in `<common>/worktrees`
   belonging to that worktree (recorded creation pointer, or Merge Manager's
   private-dir `gitdir` naming the same folder). Pass `GIT_DIR`, always
   `GIT_COMMON_DIR`, and `GIT_WORK_TREE` only for work-tree reads/writes.
   Resolve shared branches in common dir, never via the private dir (whose
   `commondir` Git's ref store would follow).
2. **Host-only config.** Read only `<common>/config` plus fixed settings
   disabling all Git-spawned programs (hooks, fsmonitor, user filters/diff
   programs, pagers, editors, credential helpers, signing, transports). Skip
   system/global files so user Git config has no effect except name and email.
   Refuse `extensions.worktreeConfig` (`git sparse-checkout` or `git config
   --worktree`), since agents can write it.
3. **No nested Git.** Pass `--ignore-submodules=dirty` on work-tree reads;
   never offer `describe --dirty`, `add -A`, or `submodule`. Since merges lack
   that flag and recovery state inspects submodules, pre-merge reads
   `.gitmodules` in worktree, index, and `HEAD`, setting
   `submodule.<name>.ignore=dirty` for each; unnamed nested repos are never
   inspected. Moved nested commits count; nested uncommitted changes do not.
4. **Landlock confinement (`ConfinedGit`, below).** On Landlock kernels,
   chat-host/window commands writing chat locations or reading its worktree are
   confined to agent-reachable paths; a worktree whose name no longer points to
   the opened folder is refused pre-run. Without Landlock, auxiliary
   containment runs with one diagnostic line: rules 1–3 block all programs
   except one—a nested repo named by `.gitmodules` changed mid-merge (same
   exposure as a worktree renamed mid-run; under Landlock it reaches no more
   than the agent). Confined runs read nothing via `objects/info/alternates`
   (in chat-writable `objects`), so repos needing an alternate store fail with
   Git's own message.

Mutator's own programs and workflow crate run ordinary Git only in the SeedDesk checkout and configured clones (naming their Git dir explicitly, refusing linked worktrees, disabling repo-named Git helper programs); Merge Manager also runs it in its own scratch worktrees, and `scripts/flake_hunt.py` in the hunt's worktree (written only by landed code). Python scripts read a chat's worktree only through `open_checkout` in `scripts/chat_worktrees.py` (enforcing rules 1–3).

Work-tree-free commands (`rev-parse`, `log`, `cat-file`) run unconfined; shared
commits are read in the SeedDesk checkout or app-repo clone. Archive cleanup
removes the checkout first, then makes Git forget the absent worktree (confined
to common Git dir). Workspace cleanup removes only SeedDesk-created items
(below); any `.git` folder that is neither the SeedDesk worktree nor a
configured asset-repo worktree stays like any saved file (archiving does not
ask; Git never runs in it).

`open_worktree` takes `SeedDesk` or a configured asset-repo name. For ordinary
SeedDesk chats, host records canonical committed tip as start/base in
`<uuid>.worktrees`, creates chat branch, attaches `<workspace>/SeedDesk` to its
reserved Git dir, checks out, marks opened, and returns path/branch/base
(idempotent on retry). Interrupted opens resume at recorded commit only if
untouched; unknown dirs or moved branches refuse without overwrite. Once
opened, missing branches report lost work (never recreated). Agent Cargo uses
`<workspace>/target` (SeedDesk wrapper picks its own targets). Nonempty plain
`SeedDesk` dir refuses opening, asking the person to move contents; an empty
one may become the worktree. Crash, flake, and dependency chats request their
worktree before any provider/program starts. Manager repairs, duplicates, and
further prepared chats may open at repair/source tip (keeping source base);
duplicates also copy uncommitted worktree files while other workspace files
stay with source. Forks of worktree-free chats stay worktree-free. Proposal
conflicts return to the worktree's owner.

Without a relevant worktree: Changes/status say `"no worktree yet"`, Try is
hidden, and gates, soaks, VM boot, and canonical/integration merges refuse.
Focused diagnostics run in the chat's gate checkout: workspace `Makefile`
routes `focused`, `job ID=<build job>`, `scene`, and `footage-base` there, and
its broker runs every diagnostic kind there. First use creates it at
canonical's tip (as for app-only chats, gated below); later app worktrees gate
in that same checkout. `INPUTS` freeze from workspace, never checkout. Size
includes workspace and reserved Git dir.

Workspace archive cleanup removes only SeedDesk-created items, preserving all
person/agent files beside worktrees: SeedDesk worktree when intact,
Git-registered, or marked opened in `<uuid>.worktrees` (a `SeedDesk` dir
lacking `.git` then reflects stopped removal; a plain never-opened one is the
person's); each asset-repo worktree marked opened in the record or registered
in its clone's private Git dir (`chat_worktrees::registered_chat_worktrees`);
and `seeddesk_workflow::worktree_storage::removal::GENERATED_WORKSPACE_ENTRIES`
(`AGENTS.md`, `Makefile`, `.sandbox`, `target`, `.artifacts/remote-runs`). Each
entry leaves in one rename into `<directory>.removing` (beside dir, outside
sandbox writes) and deletes there without following links so interrupted passes
never leave partial worktrees where Restore rebuilds (next pass or Restore
clears leftovers). Git then only forgets absent worktrees without running in
the dir. Gate checkout and adjacent opening folder go, and the reserved private
Git dir once it names no worktree. Empty dir is removed; otherwise kept, and
archived workspace chats count as reclaimed once holding no reclaimable entries
(`removal::workspace_holds_reclaimable_entries`, used by window presence and
manager scheduling), so kept files never schedule another pass. Restoration
recreates reserved dir and recorded worktree from branch beside kept files and
rewrites generated files; manager cleanup follows the same rule.
Pre-workspace chats are their own checkout and are removed whole. Never-used
chats with any non-SeedDesk item in dir archive instead of deleting
(`delete_empty_archived_chat` cancels deletion).

### Worktrees in asset repositories

Read [ASSET_REPOSITORIES.md](ASSET_REPOSITORIES.md). `open_worktree` resolves
configured names case-insensitively, or a removed repo already in the chat's
record; other names refuse with configured choices. It holds the clone before
creation, records start/base/base branch, creates chat branch and private Git
dir, attaches `<workspace>/<name>/`, marks opened, and refreshes generated
instructions/broker input. Start is clone branch tip, or parent's existing
chat-branch tip for a child (empty clone without parent branch starts unborn).
Retries are idempotent and finish interrupted opens at recorded start. Only
landings move the clone's checked-out branch/files.

Agents see configured/held clones read-only with narrow writable Git paths;
mounts fix at agent start, and host records which repos that start can commit
in. Opening/reopening another repo (e.g. configured mid-run) still creates it,
answering Git does not work there yet. Single-agent chats then restart the
provider on the same conversation via provider-restart handoff (reason
`asset_repository_mounts`): asks busy agent to end its turn, resumes in a
sandbox showing the clone, says Git now works (person does nothing). Mixed
chats' next model turn starts in a fresh sandbox anyway. Legacy chats cannot
open app worktrees. Runtime-generated instructions name configured
clone/worktree paths, their `AGENTS.md`, command/landing routes, and bounded
overflow count; none enters tracked files. Changes lists each repo's commits
and repo-qualified files.

#### Gating a chat across repositories

Host refreshes `SEEDDESK_APP_REPOSITORIES` input at agent start, worktree
open/commit movement, and brokered operations. Opened repos compare their
worktree against merge base with destination branch while descending from
recorded base, else recorded base (unborn repos lack a base until shared).
Other configured clones serve as their own checkout/base so SeedDesk changes
can select their jobs without repo changes. If a clone was first built against
newer SeedDesk than `HEAD` contains after canonical changed any file under an
app-facing package (including sources and transitively reached path packages),
gate opening, `make gate-info`, repo fleet galleries, and a failed repo job
name the canonical commit to merge; see
[the newer-SeedDesk diagnostic](TESTING.md#a-clone-that-needs-a-newer-seeddesk).

`make check`, `make flake-gate`, and `make vm-build` pin clean non-chat clones
to read-only `target/app-repository-snapshots/` when possible; later movement
of pinned clones does not invalidate proofs/acceptance. Unpinnable clones stay
live (reason reported). Chat worktrees stay live: movement refuses later passes
with repo and both commits. Build sandboxes read
`/run/seeddesk/app-repositories/host-input.json`, showing clones read-only and
chat worktrees writable. Agent tools receive start input, including later first
commits without restart.

One acceptance covers the exact commit set: every opened worktree must be
clean, proofs record SeedDesk plus `repository <name> <commit>` lines, and
offers stay ready only while all recorded commits stay current. Classification
includes `app-repositories/<name>/`. App-only ranges replace registry entries
keeping repo build identities; mixed previews keep per-build catalogs and use
SeedDesk's commit for overall activation. Moved-out apps are one replacement.
Configured-repo previews use `seeddeskctl activate-scoped-apps` with expected
persistent identities (absent, or installed build/input key); ownership comes
from installation records, rechecked pre-preparation and pre-commit. Preview
suppresses persistent entries keeping executable links/install data; only
future launches change (running apps keep leases). Generation-only previews
keep user-override precedence.

Mixed ranges activate a generation, then scoped app replacements/removals from
`target/seeddesk-app-preview-repositories/` fenced by its exact
candidate/build/activation token (rechecked at admission and commit). Newer
preview/reload wins; stale overlays refuse without rollback/retry. Only
successful app activation yields an Approve token; missing staged payloads
refuse explicitly. Capability/ownership checks run off window thread and repeat
on press (no unconditional fallback). Disabled Try names Restart SeedDesk for
unsupported broker/controller, or the independent installation hiding the
preview; Shift offers **Merge untested** for the exact accepted commit.

Changed asset repos are checked against destination branches pre-, mid-, and
post-gate; conflicts refuse acceptance, name the exact commit to merge, and
preserve proofs. Live collision requests at
`.artifacts/gate-canonical/<attempt>-repositories.json`
(`SEEDDESK_GATE_REPOSITORY_COLLISION`) stop new jobs, rekey running jobs on the
composed merged tree, and stop changed jobs while unchanged finish. **Merge
canonical in** includes each repo's destination branch; **Merge integration
in** uses published `refs/seeddesk/merge-manager/<key>/integration` (fallback:
destination branch). Stopped merges name the affected worktree.

Chats without a SeedDesk worktree use a chat-exclusive, broker-owned detached
`<storage>/chat-N-<identity>.gate` checkout of canonical (read-only to agents).
Each acceptance or Flake Gate advances it to canonical committed tip, cleans
other files, and keeps ignored build outputs. Diagnostics run as left by the
last gate (first diagnostic creates at canonical tip, preserving accepted
offer's SeedDesk commit). `make footage-base [COMMIT=<canonical commit>]` moves
it for diagnostics-only chats to canonical tip or named commit in its history;
standing acceptances and running gates/diagnostics refuse it
([FOOTAGE.md](FOOTAGE.md#recording-from-a-chat)). Output lives in
`.artifacts/diagnostic-output/`; VM bundles use ordinary commit-bound paths.
Workspace `Makefile`s route `check`, `flake-gate`, `focused`, `job`, `scene`,
`footage-base`, `test-vm`, `vm-build`, `test-all-profile`, `gate-info`, `fmt`,
`flake-gate-info`, `lockfiles`, `tree-check`, and `third-party-notices` (others
need a SeedDesk worktree). Maintenance goals use the focused-command client
locally in the writable broker checkout (repo links to chat worktrees): they
require running gates/diagnostics to finish first, accept dirty app sources for
formatting, grant no acceptance, and never go to a diagnostic server (whose
artifacts cannot update chat sources or local gate state); `lockfiles CHECK=1`
checks without writing. Workspace VM requests forward `VM_REPEAT`,
`VM_REPEAT_FIRST`, `VM_PROFILE`, `VM_SEED`, and exact-resolved `VM_REVISION` to
the ordinary script, which revalidates them. `gate-info` reads without moving
checkout and answers during a gate (only first call needs broker creation).
Archive removes gate checkout via Git.

App commits get the same classified offers (Approve, Merge untested, Merge
documentation, automatic merge). Frozen proposals name SeedDesk base/tip
(app-only gate checkout commit) and every app base/tip/worktree in the
acceptance; manager integrates, lands, and pushes them together
([landing](ASSET_REPOSITORIES.md#landing-pushing-and-remote-merges)). Handover
requires all current app commits to match proposal. Returned conflicts merge
each named repo integration commit into its chat worktree; manager repair chats
open named repos at those integration commits. Archive removes app
worktrees/reservations and releases clone holds, keeping branches; restore
reopens recorded branches while clones exist (missing branches reported and
omitted, never restarted). Duplicates copy source worktree files onto own
branches at source tips and further chats start at those tips, both keeping
source bases. Duplicate copies sparse files by data extents (or streams bounded
buffers leaving zero blocks unwritten if extent seeking unavailable), with no
logical file size policy limit and source descriptor identity checks intact.

Worktree-free agents read
`<git-common-dir>/seeddesk/canonical-source/commits/<commit>/`: a complete
read-only tracked tree published by rename, hard-linking unchanged blobs.
`current` swaps atomically so active readers keep their resolved commit; old
copies survive 1 h, newest 2 always remain. Guardian refreshes follow committed
canonical `HEAD` under `canonical_source_copy` (lock-free readers); host tries
to prepare a copy pre-agent-start. Sandboxes expose
`SEEDDESK_MUTATOR_CANONICAL_SOURCE` and never canonical's possibly dirty
checkout.

### A prepared chat whose first turn is a program

Mechanical chats (including combined Rust/dependency updates) may record a
program as first turn. Preparation starts nothing; person's Send runs it in
ordinary chat sandbox/worktree and private build broker, with authoritative
`make check`. Plain output becomes Mutator transcript lines noting no
model/tokens run. **Stop** ends the program and descendants. Selected model
takes over after combined-upgrade failure or interruption leaving changes;
choosing Mixed gives work to an ordinary mixed chat, while merely changing the
single model does not start one. Program owns the opening's durable outbox
while running.

`scripts/project_upgrade_turn.py` prepares/commits Rust and dependencies with
existing helpers, then runs one gate. Older dependency-only openings keep their
separate resumable path; older security-fix openings' press approvals are
refused, never passed on. Dependency resolution uses a disposable checkout and
age-filtered index without trial compile/lint. Left unchanged and explicitly
named (including the dependency keeping the old copy and unvouched releases):
resolver refusals, newer-toolchain requirements, raises newly exposing a
package to incompatible copies, and raises adding a crate release neither
established nor admitted by an audit (only the person approves one). Final
lockfiles pass release-age, checksum, withdrawal, and vulnerability policy
before collecting final lockfiles' notice archives; preparation shares parsed
public records only within that run and gate validates independently. Archive
collection verifies checksums and fetches once without Cargo metadata or pool
admission; builds/checks/tests still use pool and security controls.

Preparation journals dependency changes, validates destination's complete
notice inventory, and commits together; only final clean-commit `make check`
compiles/tests the batch. Compiler failure keeps all candidates, reports
required migration, and hands over to model. Resolution, authentication, and
notice timings include I/O (not isolated CPU time).

Pre-publication, helper saves original commit, exact before/after contents,
report, and commit message. Dependency-only recovery accepts only those states,
recognizes its exact committed child, and never double-commits; gate retry
reuses passed proofs. Canonical-conflict refusal merges the exact named commit,
adopts its dependency inputs/notices, and regenerates; recorded merge intent
recognizes a just-committed merge after restart. Only recorded dependency
contribution may be replaced—unrelated edits stop the operation and stay
preserved. After 3 refreshes, another conflict reports a moving project instead
of retrying indefinitely.

Success/failure retires the opening with a finished marker, blocking replay on
tick/reopen. Combined failure hands over once, recording step, command, bounded
output tail, full log path, and changes. Success uses ordinary accepted
classification for its offer; later messages may request model help.
## Flake hunt

Sidebar **Flake hunt** opens Start/Stop/Reset, canonical commit, run counts, repair chats, and per-job streak/reset controls (algorithm: [TESTING.md](TESTING.md)).

- **Lifecycle & isolation:** **Start** refreshes detached `<git-common-dir>/seeddesk/flake-hunt/worktree` at canonical and runs its own `scripts/flake_hunt.py supervise-start` in private PID/mount namespaces (account runtime/sockets masked; performance read-only; required worktree/cache, hardware, network, and cgroup access kept). Readiness records supervisor host PID and session; supervisor follows canonical itself. Bounded, content-free stuck diagnostics cover only its jobs/descendants with namespace-local PIDs. **Stop** stops/waits for those jobs; **Reset streaks** starts fresh. Previous-session hunts are over; the next coordinating window stops their supervisor.
- **Coordination & repair chat:** Windows read changes in background and reconcile live hunts every 5s. One kernel coordinator lease in `seeddesk/flake-hunt-locks/` chooses the acting window; untouched windows create no lease or state. Each hunt has one repair chat (`Flake hunt: <hunt-id>`) receiving later failure and stuck reports; its opening includes evidence, earlier outcomes, and finishing rules. Selected model waits for capacity; older unselected reports (like ownerless repairs) start on a random model from the top enabled picker row. Preparation is durable and idempotent; openings send without focusing the chat.
- **Claims:** Only Mutator writes `seeddesk/flake-hunt/claims/<job>.json` under the claims lock, recording owner, automatic status, state (`Investigating`, `Landed` at exact commit, or `Released`), attempts/outcomes, and taken reports. Supervisor uses it to resume parked jobs; agents use it for ownership.
- **Automatic claims:** A settled agent (no turn, background work, or gate) with an offered accepted commit is checked for widened test budgets using the hunt worktree's rule. With none—and root code known unchanged while that stop is enabled—the window makes an explicitly automatic merge request. Host rechecks claim authority; manager independently classifies root inputs. Landing settles the claim (shared-hunt chats stay available for later reports; legacy per-job repair chats archive); archiving before landing releases the claim. Automatic mode stops with a recorded reason on a question/trusted card, widened budget, enabled root stop or unknown classification, blocked proposal, or 3 settled minutes without an accepted commit. The person's first message or question reply ends automatic mode permanently; ordinary landing still settles the claim.

## Runtime ownership and recovery

### Codex clarification questions

- **UI & controls:** Unanswered questions remain above the message field (bounded paging/scrolling), each opening its exact card. Answer field supports ordinary editing/attachments while preserving the chat draft (restored on send or decline). Question text, route recommendations, and choices are selectable/copyable as displayed; multi-question cards have tabs. `Ctrl+C` prioritizes field, card, then transcript selection. Choice click selects without sending; answers may combine choice and text. `Enter` advances and sends when all answered; `Ctrl+Enter` submits completed answers; `Alt+number` picks; `Tab` navigates; `Escape` preserves the card; **Decline** refuses an answer. New arrivals preserve the active target. Pointer controls require a presented frame and the normal 500 ms settling interval.
- **Delivery & attention:** Replies bypass the post-turn workspace inspection barrier, including while subagents remain active. Busy/full-queue replies retry while pending without VM/window controls' 15s expiry; question closure retires retries. Delivery failure preserves the reply and reports failure; a live pending question can be answered again. Replies/cancellations appear once at submission time with question context, retaining position/timestamp across delivery updates and reopening. Questions awaiting the person raise attention even during independent/fan-out work; closure removes that reason while keeping ordinary attention, mute, and exclusion behavior.
- **Compatibility worker:** When Codex is enabled, the elected usage worker checks the selected Codex installation off the UI thread, watching settings changes and checking replacement every 1 min and launcher version every 10 min. Passing results reuse for the same executable, npm dependencies, version, and adapter revision (bump revision in `agents/providers/codex/compatibility.rs` when changing what the check proves). Warnings name the incompatible step and leave other work available.
- **Explicit check & fork handling:** Run explicitly via `seeddesk-mutator --seeddesk-mutator-check-codex /absolute/path/to/codex`. Its one-shot ToolSandbox exposes system tools, Mutator executable, and selected CLI (including Node and official npm package when needed), with private network namespace, scratch profile, and loopback Responses server (launchers needing other files can fail). The exchange exercises real threads, questions, goal accounting, native history import, compaction, and two generations of forks, checking inherited content via markers in actual model inputs; a separate generated schema covers the JSON-RPC contract. Native history is private to Codex: `agents/codex_fork.rs` inspects only what establishes safe boundaries, portable input, and settings to restore, transferring original bytes into the private profile and forking by thread ID (the unstable path override can supersede the requested thread). Project tests use fixtures and never require a local installation.
- **Adapter protocol:** Follows the [Codex app-server protocol](https://developers.openai.com/codex/app-server/) for `item/tool/requestUserInput` (including nonblocking questions) and completed async `agentMessage` questions. Only default-mode questions are enabled; secret input and unrelated requests retain refusals; no timer answers. Replies echo exact string/integer request ID and question-ID answer arrays; cancellation sends an empty map. `serverRequest/resolved` removes actionability without proving consumption. Async answers steer the originating active thread or send as its next turn; only an explicit steer rejection permits next-turn retry. Ordinary completion keeps async questions; interruption, thread closure, or connection loss closes them. Proven descendants retain thread identity and cannot end root turns.
- **Persistence, permissions, & coverage:** Host persists bounded questions and chosen reply before provider write (duplicate frontend commands are idempotent); replacement windows read live cards. Host/provider replacement closes dead-stdio cards, retains unconfirmed replies, and never replays them with new request IDs. UI says saved reply / question closed, not model consumption. Cards grant no permission: VM, Prepare chat, diagnostics, and other protected actions require their own Mutator press (answers, cancellation, and elapsed time never substitute). Coverage: hosted questions use the Codex double in `tests-mutator-frontend`; terminal transport via VM case `interactive-exchange` in `vm-mutator-interactive-exchange`; clipboard transport via `tests-root-headless-session`.

### Questions between chats

Prepared chats ask their preparer first, escalating to the person only when no ancestor can answer. Coordinator children mark reserved decisions `needs_person` to reach the person directly. Linked chats can ask/message each other (`crate::question_routing`, `crate::chat_links`).

- **Links:** Preparation links parent/child and siblings (including copies of one opening); sharing an opening alone creates no routing link (sibling links require the same recorded preparer). The person also links chats by sending/keeping a message with a dragged or pasted chat badge; text `chat:` links and agent text create no link. Links are symmetric, transitive, and permanent: any chain of either kind links chats (`ChatLink::Through`, naming the chain's first chat), so linked chats never relay for each other. Growing `<identity>.chat-links-v1` retains at most 128 chats and each newest linking message up to 4 KiB.
- **Choosing how to ask:** Use `ask_question` for routing/coordination, multiple decisions, or a question while meaningful independent work continues (a valid card may remain after independent work runs out). For one direct-person question blocking all useful work, ask in the final message and end the turn. Put separate decisions in separate entries of one call, each self-contained with choices and recommendation first.
- **Cards & holders:** Mutator-owned cards survive provider exit, parks, and restarts; tool calls return immediately. Default holder: recorded preparer, else person. Optional `to` must name a linked, existing, unarchived chat. Prepared Codex chats use Mutator's durable question routing (launch omits the native-question enabling override). Provider-native and wishlist-implementation cards go directly to the person. For coordinator-child `needs_person`, ancestors receive one durable informational notice (even after coordinator mode is disabled; archived/deleted ancestors skipped), neither answering nor forwarding; the asking child receives the person's reply. Ordinary prepared-chat person-only cards retain normal escalation.
- **Routing & escalation:** Receiving a held question wakes/starts an idle holder with a Mutator message (mixed chats target the last active model or the model whose pending protected request will resume). `answer_question` answers; `escalate_question` gives reason/recommendation and passes toward the asker's preparer then ancestors (an addressed chat escalates to the asker's preparer, never its own parent; `needs_person` passes only upward). Host records route/action in `<identity>.question-routing-v1`. No elapsed-time limit escalates a busy holder; usage limits, login, and model-capacity waits retain the question. Archived, deleted, too-old, unopened, or unstartable holders are passed over; `ChatStatus::Failed` passes immediately. After a later turn ends and provider work, subagents, and message queue rest for `QUESTION_REST_SETTLES_AFTER`, host reminds once; another such rest passes it on (each card records why). Recovery never takes a passed card back—its new holder owns it, though a returning coordinator can message substantive advice. Chat-held cards raise no person-attention, but the person may answer any and settle the route. Person-held cards include escalation reasons and recommendations, latest prefilled. Answers identify person vs. agent; agent words never provide approval.
- **Messages & recovery:** `message_chat` permits only linked, live chats and labels relationship/author. First cross-link traffic shows the person's linking message (or joining chat for a chained link) once. Unopened chats durably hold messages without starting, focusing, or modifying approved openings; only the person's open starts them (first input: opening, preparer's held messages in order, then other linked traffic). Writers receive delivery/refusal notices; archive or deletion refuses held messages. Windows route from durable snapshots, resend until receiver snapshots confirm receipt, and preserve delivery across replacements; parent outgoing messages precede ordinary routing on first open. Hosts stay alive for open questions, pending answers, or outbound work; windows restart needed hosts, never unopened chats. An unlisted chat is not presumed deleted—only missing transcript/archive/deletion marker proves deletion; else by-name discovery continues. Passing-for-holder and passing-for-agent journal entries retain reasons. Hosted question/link tests use real hosts and the Codex double.

### Chats prepared on another chat's work

`prepare_mutator_chat` with `branch_from_this_chat` prepares independent chats on the asking chat's committed work. Asking chat's SeedDesk worktree must be open; the card freezes its branch/commit and validation requires that exact start. First host opens the frozen SeedDesk start and recorded tips of the asking chat's open asset-repository branches before starting a provider.

Prepared chat inherits the asking chat's comparison base: for a root asker, it has ordinary menus, Auto merge, Try, Merge, and gate (landing includes carried commits; either chat can instead merge the other's branch to exchange work); for a child asker, its parent-branch comparison base passes on. Only coordinators create children.

### Child chats

Coordinator `spawn_child` creates a child whose immutable header base branch is its parent's private branch (the single parent authority); unlike ordinary chats, its work returns to the parent.

- **Worktrees & comparisons:** First SeedDesk opening uses its recorded start (child may stay worktree-free). App openings independently use the parent's current branch tip there (or clone branch / unborn start if none) and retry their recorded start. Range, Changes, jobs, and `make gate-info` compare against the parent merge base; forecasts, pre-gate refusal, and live gate watch trial-merge into the parent tip. Existing `MergeSource::Canonical` resolves to the parent without a new protocol; app worktrees similarly follow their recorded parent/clone base branch.
- **Menus, restrictions, & canonical merges:** **Merge parent in** replaces canonical/integration menu entries; mixed child/nonchild selections offer no merge and integration merges refuse. Children have no Auto merge menu or Try, disabled Try, Approve, or merge offer regardless of gate, Shift, or Auto settings; proofs stay reusable by the parent, and automatic preview-protocol canonical updates do not run in them. A child may directly `git merge main-worktree/HEAD` in its worktree (`git symbolic-ref main-worktree/HEAD` names canonical's branch), resolve, commit, and follow its gate mode; parent comparisons/conflict checks remain, and mandatory reports still need the exact accepted child-branch commit without requiring the parent to contain canonical. Range readers subtract independently proven canonical history while retaining child edits/conflict resolutions (job proof/acceptance still uses exact inputs). Merging the report gives the parent that canonical history without adding it to its own range. Unlanded integration remains unavailable to the child.
- **Children that land themselves:** `spawn_child` with `lands_itself` sets header base to canonical's branch at canonical's newest commit (never the coordinator's branch), keeping coordinator unlanded work out of range so acceptance covers everything its merge carries. Every base-branch check treats it as an ordinary chat (canonical comparison, gate, Try, Merge, Auto merge). Its `child-v1` record keeps `lands_itself` and Mandatory gates (`set_child_gate_mode` refuses others) while still carrying reports, messages, plans, fleet status, and archiving. Only a coordinator whose Auto merge is in effect may start one; spawn writes the child's own Auto merge mark before its record. Auto merge is in effect (`coordination::auto_merge_in_effect`, read by host authorization and by windows from their rows) while the chat's own mark is on and, for such a child, while its parent's is in effect too—stopping the coordinator pauses its landing subtree and starting resumes it; a taken-over child answers to its own mark alone. The coordinator takes landed work in by merging canonical, which also marks the report integrated.
- **Parent integration:** Parent merges via ordinary `git merge` on the shared child branch in SeedDesk and each reported asset repository; imported unlanded work enters its range. App reports name `repositories` and cannot land separately; app-only report `commit` identifies accepted SeedDesk context (or recorded base when mode permits unaccepted reports), which the parent may also need. Only the root coordinator's final gate/proposal carries combined work to canonical.
### Coordinator chats

The person's coordinator setting permits starting/steering children without
Prepare-chat cards and integrating their commits; the root submits combined
work via ordinary acceptance/merge handling. Coordinators operate only while
their own and every ancestor's setting stay on; disabling halts new subtree
starts without stopping running children. Durable `<identity>.child-v1` records
define children. Only a root coordinator or self-landing child lands; all
descendants (including coordinators) report to parents.

**Roles.** Saved roles expose coordinator/child tools; each call rechecks store
authority. Allowed models come from the person's current picker offering.
Role/offering changes restart a single provider on the same conversation with
matching instructions; mixed chats adopt them at next handover. Recorded
changes emit one durable notice with resumed input (first recording is
baseline).

**Spawn.** Children get only committed work, starting at the coordinator's
branch tip unless another start commit is selected; commit what they need
first. A coordinator without a SeedDesk worktree may spawn too: its children
start where its own `open_worktree` would (a root's at canonical's newest
commit, a child coordinator's at its recorded base) or at `start_commit`. Their
base branch is still the coordinator's private branch, measured from the start
commit until that branch exists; the coordinator opens its worktree to merge
their work. Tool descriptions specify required fields and optional gate
mode, coordinator permissions, and keep choice. Preparation records the child
before a window submits its opening without focus. Durable
`.child-start-taken` obligation preserves one opening across windows/retries;
replay keeps initial settings/start and later takeover. `spawn_children`
prepends shared text before each opening, tries entries in list order, and
retains succeeded children if another refuses.

**Inherited limits.** **Inherit Subagent Limits** defaults off. When on, spawns
copy the saved limit (including Auto) before publication and coordinator
children inherit the switch; else children use Auto. Changes affect future
children only; unsupported providers run without a limit. Disabling coordinator
retains this preference.

**Messages.** `message_children` sends durable messages to selected direct
children (including taken-over), giving one delivery/refusal notice per target.
Omitted `chats`: all direct children; empty list: none.

**Gate modes.** `set_child_gate_mode` selects **No gates** (broker refuses
`make check`/`make flake-gate`, allows diagnostics; default except self-landing
children, always Mandatory), **Mandatory gates** (implementation reports
require exact broker acceptance), or **Child decides**. Openings/changes tell
the agent its mode. Except self-landing children, child gates yield no offer;
coordinator owns combined acceptance.

**Reports.** Read-only `report_to_coordinator` uses `mode: "findings_only"`,
`summary`, `verified`, `open_risks`, and optional full `reviewed_revision`
(omit `commit`/`repositories`); no worktree/build/gate needed even in mandatory
mode. Status is `review_completed`, no merge offered, revision is evidence
only; assess findings and archive when unneeded.

Implementation reports name a child-branch commit (or accepted SeedDesk
context/recorded base for app-only work), verification, risks, and <=8
`{repository, commit}` pairs. UTF-8 byte limits: `summary` 2048,
`verified`/`open_risks` 768 each, complete saved JSON 3500 (including escaping
and host metadata); individual maxima may not fit together—measure via
`len(text.encode("utf-8"))`, send detail via `message_chat`. Host validates
bounds and records broker acceptance itself rather than trusting the agent.

Declare reviewable diagnostic output before final reporting, especially if the
checkpoint is already integrated:

```json
{"commit":"<full commit>","summary":"Finished.","diagnostics":[
  {"attempt":"<32-character diagnostic attempt>",
   "measurements":[".artifacts/performance/result.json"]}
]}
```

`measurements` is optional; <=8 attempts may each name <=4 JSON files (<=1 MiB
each, normal relative paths under `.artifacts/`). Host copies only declared
logs/measurements to the retained-output store before saving. Missing,
unfinished, changing, foreign, or unsafe artifacts refuse the report, keeping
prior checkpoint. No directory/worktree snapshot is retained; logs keep their
capture bound (first 16 MiB + last 1 MiB, omissions explicitly marked).

Tool result, delivered report, and `fleet_status.latest_report` name
`evidence_manifest` (read via shared read-only chat-history view): original
diagnostic header, terminal footer, attempt, starting source commit,
operation/command, verdict/status, retained paths, byte counts, and SHA-256
hashes. Measurement-to-attempt association is child-declared. Focused source
may hold uncommitted work; custody neither turns a starting commit into
clean-source proof nor confers acceptance. Copies and content-addressed
manifest survive auto/manual archive, workspace reclamation, restart, and view
refresh; identical retries reuse them. They share gate-output storage
accounting, backups, and lossless retention (no count/age eviction). Undeclared
worktree artifacts vanish with the tree; retain needed evidence before
reporting rather than racing archive.

Coordinator host checks every 2s, delivers each new report once as a Mutator
message (resuming agent when permitted), records delivery, and marks integrated
only once its SeedDesk and all app commits are in coordinator branches; a
matching wait owns delivery without duplicate summary. `interim: true`
implementation reports permit immediate merge while preventing auto-archive
while work remains; when finished, report `interim: false` (even at the same
commit), resetting integration for recheck. Final integrated reports follow
keep/takeover/active-chat archive rules; explicit archive still archives
interim work. Findings-only reports cannot be interim. Mid-level coordinators
report their combined branch the same way.

**Waits.** `park_until_children` watches all direct children (including new),
waking on unhanded report, unreported rest, takeover, or unrequested archive of
unintegrated work; existing archives, integrated auto-archives, and requested
archives do not wake it. Full report delivers once; ordinary messages cover
arrivals between parks. News already ready from several children at admission or
wake is one message, one change per child, at most
`MAX_CHILD_CHANGES_PER_WAKE`; the rest wakes the next park. The first change
still wakes at once: nothing waits for more to arrive. The saved wait holds
every change before any receipt is written, so a restart hands the same
message once. Integration alone never wakes. A child counts only
while able to bring news itself: unhanded report, or not rested since latest
handed final report or rest (interim report or non-informational
`message_children`/`message_chat` follow-up gives it work again). Admission,
ending running waits, watched chats, and running count share
`children_wait::child_may_bring_news`. With none left, new waits refuse and
running/recovered waits end once after pending news. Follow-ups rejoin watched
chats; rest wakes only after the message was taken (earlier rest is no news).
Counts distinguish running/reported/merged/archived (reported/merged include
archives, exclude takeover). Working children join deadlock detection and
borrow pool standing. Named landing waits also deliver child reports once via
durable park.

`park_until_coordinator({})` waits for parent instructions/baseline (not report
or landing); message, lost relationship, or closed wait ring ends it once,
preserved across restart. Use child-news waits for unfinished descendants;
their dependency list excludes delivered reports.

**Fleet observations.** `fleet_status({})` returns status, reports, costs, and
available provider usage for <=32 unarchived direct children in identity order
(including parked/resting). `total_children` counts all direct children
including `archived_count` archives. `fleet_status({"include_archived":true})`
appends archived rows in identity order (`offset`:
`total_children - archived_count` starts at first archive). Pass non-null
`next_offset` as `offset` with the same archive setting; each call reads
current fleet, so restart if children were added/archived/restored between
pages. `limit` (1–32) sets page size. Rows share 64 KiB (<=4 KiB/child); if
details are omitted, try `limit` <=16 for full row budget. Each row has the
child's `title` and the start of its latest report's `summary`, the first detail
omitted. Missing facts remain
unknown and give no deadlock evidence. Deadline-limited collection returns
completed facts (`partial: true`), cancelling unfinished work. Snapshot,
steering, and Stop stay available; results fence to request, provider, turn,
and current authority.

**Plans.** Coordinators/descendants use `plan_update`/`plan_read`, never plan
files or provider todo tools (disabled where possible). Host assigns
never-reused section/item IDs, applies updates atomically, and checks evidence
commits are on this branch and child bindings name directly started chats.
Bound items derive status from child report/integration/archive unless
explicitly done, blocked, or dropped. Host alone writes `<identity>.plan-v1`;
transcript status/fleet and `plan_read` read it.

`plan_read` views: `remaining`, `item`, `summary`, `full` (structured `full`:
all fields + history; text `full`: details, evidence, reasons; text `item` also
adds history; `remaining` omits closed items/empty sections; dropped items
excluded from totals). `plan_update` defaults to a bounded receipt (including
refusal): `applied`, `changed` messages, `changed_ids` (sections, items, title
flag), `change_count`, overall `done`/`total`/`blocked`, retained
`item_count`/`section_count`, `current`, `revision`. Refusals set
`applied: false`, empty changes, `refusal` (<=1024 UTF-8 bytes, with
`truncated`), keeping `revision`; every successful mutation advances `revision`
even if timestamp is unchanged. No plan returns `plan: false`, null revision,
zero counts.

`response_view` (`remaining`/`summary`/`full`; default `receipt`) includes that
`plan_read` view's structured fields in update replies (including refusal);
view alone is no mutation and refused. Prose/`text` stay short receipts;
text-only clients get the view via portal's compatibility JSON block without
another prose rendering of the accumulated plan. Default receipts omit retained
item details, evidence, and history; use `plan_read` (existing views and
text/structured content remain available with revision). Post-compaction:
`{"view":"remaining"}` or `{"view":"item","item":"C5"}`; add exact `chat` for
another plan—no log parsing or refused update needed.

Pinned plan card folds inactive/finished work and shows sidebar progress. Its
Finish line derives from records—roots: Flake Gate if owed, gate, press,
landing; children: required gate, report, parent merge—never agent assertions.
Pressing an item opens full plan (details/history); pressing a bound child's
name opens that chat.

**Stop/archive.** `stop_child` authenticates parent control under the takeover
lifecycle claim and stops one direct child's turn, retaining chat; taken-over
children/grandchildren refuse. Old hosts require Restart SeedDesk, never plain
Stop fallback. `archive_child` requests controlled subtree archive once agents
are between turns and not open. Final integrated resting children auto-archive
unless kept. Branches/transcripts stay mergeable.

**Takeover.** Person's first child message (including edited opening) records
takeover under the lifecycle claim; coordinator openings/messages and Mutator
instructions do not. Blocks coordinator auto-start/archive, Stop,
gate-mode/coordinator changes, and ancestor archive of that subtree. Reports,
merges, and messages still work; parent gets one notice. No-gates refusal
lifts, yet child gates still offer no canonical submission. Sidebar shows Yours
mark. **Give back to Coordinator** clears takeover under the same claim,
preserves reports/gates/integration/archive preferences, and notifies/wakes
parent once; no-gates/auto-archive resume, and another person message takes
over again. Multiselection requires every chat to qualify.

**Sidebar/attention.** Subtrees stay contiguous across drag, fan-out brackets,
and pool service. Persistent `.subtree-collapsed` folds them;
links/search/attention expand ancestors. Archive uses the same tree
arrangement. Coordinator costs sum each descendant's own spend once (including
archived/folded/taken-over), showing own spend/count separately. Controlled
children call the person only for person-held questions/trusted cards;
taken-over children behave ordinarily. Resting coordinators stay quiet while
controlled nonarchived descendants work/park/queue; person-held questions/cards
bypass that suppression.

**Attribution.** Changes derives file authorship/models from Git, identity, and
child records. First-parent histories exclude independently proven history
imported by reflog-recorded moves. Deepest ownership retains fast-forwarded
commits; merge resolutions belong to merger, uncommitted work to coordinator,
unowned commits to outside work. Sensitive `scripts/` and `tests/vm/` edits are
trusted only from a Flagship model (top picker row in `src/agent_models.json`);
mixed/unreadable/outside work is untrusted. Bounded scans report limits or
unavailable attribution.

### Host and frontend ownership

A launch has one guardian, replaceable Wayland frontend, and isolated live-chat
hosts: frontend owns window/input/rendering/menus/draft projections; each host
owns its worktree lease, recorder, durable queue, provider descendants, costs,
and build broker; guardian owns lifetimes and lets replacement frontends find
existing hosts. Frontend failure spares providers/worktrees; host failure
stays chat-confined; guardian death ends host/provider descendants. Multiple
guardians per account (e.g., detached guardian finishing busy chats beside a
new window's) share one scheduler service, any replacing it when lost
([GATE_RUNNER_SERVERS.md](GATE_RUNNER_SERVERS.md#execution-records-and-local-configuration)).
Durable transcripts, queues, conversation IDs, branches, and accepted proofs
support resumption. Frontend filesystem work (ordered mutation worker,
optimistic rows, mutation-syscall observer, worker reads, unsent-text recovery):
[MUTATOR_FILESYSTEM.md](MUTATOR_FILESYSTEM.md); Vulkan renderer, software
fallback, renderer journal lines, GPU workload:
[MUTATOR_RENDERING.md](MUTATOR_RENDERING.md).

Real-session guardians maintain configured app clones on a separate thread
without delaying shutdown: fetch every 10 min without moving checked-out
branches, retire removed clones once holds end, coordinate Mutators via shared
maintenance locks, sweep interrupted-clone staging next pass
([ASSET_REPOSITORIES.md](ASSET_REPOSITORIES.md)). Deferred chats lack
host/provider/branch/checkout/private build/baseline; first host materializes
workspace directory before provider-bound input leaves queue; repo worktrees
open on demand.

One host owns a conversation/worktree. Replacing an unreachable host requires
the durable owner lock; dead socket/saved descriptor never authorizes a second
provider. Only answered snapshots prove provider state; disconnected history
reading starts nothing. Messages resume via locked startup.

**Stop** targets exact recorded host first. If no request can be sent, worker
must hold owner + process-exclusion locks and recheck its descriptor before
durably abandoning queued work and recording Stop without starting a provider;
failed lock confirms no Stop. Lost replies keep request identity/uncertainty;
retries/late results never stop replacement incarnations. Queued frontend
messages retain their preceding Stop fence, rechecked before delivery even
across windows. Submission hosts never launch a provider before admission;
later input waits for settled Stop.

Chat hosts share repo-wide `live_chat_host_limit` in
`<git-common-dir>/seeddesk/mutator-settings.json` (default 256, 1–4096;
Settings → General steps round numbers via **−**/**+** under “Most chats
running at once”). Raising applies on next startup attempt in every updated
guardian; existing hosts keep leases. Separate admission budget from provider
quotas and Test Worker Pool admission. Saved input waits/retries with “Waiting
for chat capacity”. Under pressure, window asks idle non-visible chats without
offers, previews, or personal control to retire via the same revision fence;
working chats, parked waits, pending messages, questions, builds, coordinators,
and running VMs keep hosts.

Archive keeps transcript/branch and durably intends host retirement; archived
chats cannot be recovered/adopted as live hosts. Retirement uses a
revision-fenced snapshot transaction; generating/building/background hosts and
ready hosts with queued messages refuse and retry after state changes without
interruption or releasing their locks for them. Failed hosts may retire
retaining durable queue. Retirement advances no explicit-stop fence.

Unless **Keep worktree on Archive** applies, cleanup removes checkout, private
build/provider cache, proof, copied VM/runtime components, and
diagnostic/lab/soak/failure payloads only after all host, approved-proposal,
and repair holds end. On a person's Archive press for an unkept chat, window
asks only when uncommitted edits would be discarded—from attached host's
answered snapshot if present, else filesystem-worker `git status` on
chat-directory checkouts (directory itself and direct checkouts in it;
unreadable treated as holding edits); auto-archives (coordinator children,
flake-hunt, merge-repair chats) never ask. Attachments/transcripts remain.
Approved work may keep checkout without an idle agent. Owner,
process-exclusion, and lifecycle locks plus archive recheck fence cleanup
against restore; live descendant leases (not PID/sidecar claims) block removal.
Present checkout removal revalidates repo marker, canonical path, common Git,
recorded branch. Restore recreates a clean worktree from that branch at any
retirement stage; exact base proof may be inherited, else Try/Merge needs
another `make check`. Unused chats with no durable content delete with all
state unless their workspace directory holds files SeedDesk did not make—then
deletion cancels and chat stays archived.

Archive/Restore never block/refuse on long deletion. Contended presses write
`<chat>.archive-request` (`archive`/`restore`), authoritative over `.archived`.
Claim holders settle requests before deciding/releasing, renaming to
`.archive-request.taken` so newer presses survive; store observation settles
crash-left requests when free. Pending restore blocks cleanup start; restore
during cleanup applies when cleanup ends. Empty-chat deletion supersedes
pending requests; restore during deletion drops. Agent cross-chat views expose
only the marker and may briefly show earlier state.

Shared artifact inventory lets later windows/manager retire payloads even after
an older process removed the checkout. Manager uses <=4 cleanup workers in
bounded retry passes, reconciling missing Git registrations only for exact
retained Mutator path/identity under all three locks (never repo-wide prune).
Transcripts, branches, unarchived acceptance remain restoration state; deletion
failures retain payload/discovery records for retry. Cleanup makes owned
directories removable without following links before Git removal; missing
`.git`/registration falls back to plain-directory removal then exact
registration cleanup, covering only SeedDesk-created entries in workspace chat
directories ([Chat workspaces](#chat-workspaces)). Soak ownership survives
member failures; Orphan VM recovery records retire only after scratch removal
succeeds; recordless failed-guest diagnostics survive later boots until
archive. Every recursive target is a validated owned store; preserve cleanup
audit records.

Both reapers separately discover downloadable catalogs without
checkout/placement record. Under the same three claims and pending-request
checks, they unlink only owned single-link regular `*.json` leaves at
`<git-common-dir>/seeddesk/mutator-provider-state/<chat-id>/<model-context-key>/cache/remote_plugin_catalog/`.
Live providers, contended claims, integration/repair holds defer this.
Keep-worktree retains all other rights except these catalogs. Pinned real
directory handles reject linked ancestors and model/leaf symlinks, preserve
unknown entries, read metadata rather than JSON. Scans cap at 8,192 entries,
unlink batches at 64 snapshots; unsafe/oversized/failed stores stay for retry
without losing restoration records.

Under the same claims both reapers then slim archived provider state
(`worktree_storage/provider_caches.rs`, `journal_fold.rs`) after and without
holding back checkout removal, reporting problems once the rest finishes.
Rebuildable caches go by exact path per provider (never pattern): Claude
`plugins/marketplaces/claude-plugins-official` (`known_marketplaces.json`
registration stays; Claude Code reclones when missing), Codex
`models_cache.json`, `cache/codex_apps_tools/`. Directories leave home in one
rename to chat-level `.seeddesk-cache-removal/` and empty there; a link,
hard-linked file, or other type at a listed path is left alone and reported.
Unfinished SQLite journals of Codex's `state_5`, `thread_history_1`, `queue_1`,
`goals_1`, `memories_1` fold back in (~256 MiB copies/pass): private copy in
chat-level `.seeddesk-journal-fold/`, digest copy rows/format, exclusive
connection on original (SQLite refuses while anything else has it open; closing
folds nothing more), pre-write verify original DB + journal byte-equal to copy
and read as recorded (else write nothing, drop copy, retry later),
`wal_checkpoint(TRUNCATE)`, re-digest original, drop copy only when both
readings match and pass `integrity_check`. Otherwise the fsynced manifest
records post-fold hashes and restores copy under exclusive lock, DB last,
file-by-file only over an original still as fold left it (or already copy); an
original changed since stops restore with both kept. While exclusive connection
lives, read DB/journal only via handles opened before it (`Held`): closing any
other descriptor drops process POSIX record locks.
`.seeddesk-journal-fold-failed` leaves chat provider state alone and every pass
reports it. Where in-place DB may lack what kept copy holds, folder stays and
record lists folder contents and what restore already put back, forbids
removing copy, and suggests unused `.seeddesk-journal-fold-kept-N` (never
touched) for rename; an unemptiable folder after proven DB completeness moves
to `.seeddesk-journal-fold-leftover-N` (<=100), or gets its own record if move
fails. While `.seeddesk-journal-fold/` exists, Restore
(`ChatStore::write_chat_archived`, `apply_chat_archive_request`, and merge
manager settle—which consume queued Restore without failing settle; reaper
finishes pass then reports it) and `ProviderState::prepare_at` refuse with
record text or, absent one, pass-in-progress. Never touched: `logs_2.sqlite`,
sessions/projects, attachments, goals, memories, logs, configuration,
credentials, installed plugins, unknown entries, transcripts. Restore resumes
the same conversation; catalog, model/tool list, and marketplace redownload may
add startup/network cost.

### Settings → General rows

Switches and stepped numbers under the CPU target on Settings → General are
`GENERAL_ROWS` entries in
`crates/seeddesk-mutator/src/frontend/general_settings.rs`. It drives layout,
drawing, hit testing, keyboard ring, accessibility tree, focused-row scroll,
file reads (window start, Settings open, 1s poll), and rollback saves. Rows are
`RowKind::Switch` (on/off) or `RowKind::Stepper` (−/+ via step function between
bounds); controls use `ClickTarget::SettingsSwitch(SettingId)` and
`ClickTarget::SettingsStep(SettingId, StepDirection)`.

Adding an on/off setting:

1. Add typed `bool` field to `MutatorSettingsFile`
   (`crates/seeddesk-mutator-backend/src/store/settings.rs`) with
   `#[serde(default…)]` for older files, update compiler-named struct literals
   (missing-file default, test fixtures), and add `MutatorSettingsStore::set_…`
   naming readers in its comment. Persisted keys never change shape (read by
   SDScheduler, Python scripts, other crates).
2. Add window copy to `SettingsPanel` (`frontend/state.rs`) with same default.
3. Add `SettingId` variant, bump `GENERAL_ROW_COUNT`, insert `GeneralRow` at
   target position: label/caption keys, `Field` accessors/setter, optional
   `note` (second caption line; 70-px band), `unavailable` (reason dimming row
   & refusing presses), `changed` (follow-up after this or another window's
   save).
4. Add label/caption strings to `panels-en.json` and `panels-de.json`
   (screen-reader “(on)/(off)” uses `settings.switch.on/off`).

Stepped numbers match via `Stepper` (step function, lowest, highest,
lower/raise screen-reader texts receiving `{value}`). Rows ending above theme's
`settings.spend_top` keep their offsets; later rows stack below, shifting total
cost and mount list down. Headless tests (`frontend/tests/headless.rs`) walk
the table—covering default, save, reopen, poll, keyboard-ring automatically;
add custom tests only for behavior beyond the table.

### Maintainer Mode

**Maintainer Mode** (`maintainer_mode` in Mutator settings file, default off,
read via `maintainer_mode()` in `store/settings.rs`) shows sidebar maintenance
buttons: **Review PR…**, **Flake hunt**, **Release Gate**
([RELEASE_GATE.md](RELEASE_GATE.md)), among others. When off: not drawn,
hit-tested, or listed; sidebar compacts—**New App**/**Test Jobs** take full
rows, **Merge Manager** takes pinned row alone, **Archive** keeps full width in
short windows, chat list gains freed row (`usage_adjusted_height`). Pages close
when turned off; existing review/hunt-repair chats stay. Cannot turn off while
Flake hunt runs (`SettingsPanel::maintainer_work`), as nothing would show or
stop it.

Also governs automatic update-check reach
([NETWORK_ACTIVITY.md](NETWORK_ACTIVITY.md#desktop-update-checks)). Since
Settings/desktop cannot read repo settings, real windows publish mode to
session home on open/change (`Mutator::publish_maintainer_mode`, via
`publish_maintainer_mode`) and every background update scan republishes it;
headless windows publish nothing.

Agents started with it on carry `ToolRoles::maintainer` (exposing
`MAINTAINER_TOOL_NAMES` + instructions); `tool_roles()` never sets it, so
toggling restarts no agent and sends no tool notice. Host refuses those tools
when off. Every-chat instructions/guides mention none of them, enforced by a
test in `agents/instructions.rs` and `scripts/forbidden_text_check.py` (in
`make tree-check`).
## Chats

New Codex/Claude/Gemini/Mixed chats defer until first message or workspace-dependent
operation. Model choice shows the final identity/number placeholder immediately while
a worker saves it, keeping typed drafts; save failure keeps edited placeholders for
retry, drops empty ones, and explains the error. Mixed shares one transcript with
explicit per-turn model handoff (never concurrent models in its worktree). Provider
IDs resume via each CLI's declared protocol.

**Settings** provides persistent per-chat **Concurrent subagents** and
**Coordinator**. Codex/Claude/Mixed limits (excluding main agent): 1, 2, 3, 5, 10,
20, 40, 64, 128, or Auto (provider default); Gemini unsupported. Idle changes apply
next launch; Mixed models adopt the latest limit on next handoff without pausing an
active turn. Working single-model changes request a safe step, joined/stopped
subagents, saved remaining work, and turn end; host awaits all background work and
provider-exit proof before resuming the same conversation. Parked waits finish
existing continuation first. Late pause refusals retry next turn without duplicate
notices; further changes coalesce, queued input goes to replacement, and Stop cancels
resumption while keeping the setting. Pending handoff shows amber; durable
setting/handoff records fence predecessor recovery and duplicate notices. Overrides
are process-local (`agents.max_concurrent_threads_per_session`,
`CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS`), never other chats' config.

Coordinator options match the enabled-provider New-chat picker (including Mixed, same
order/headings). Widening mode/models in Settings requires the person's card press
via host (started without provider if needed); disable/narrow writes immediately.
Pending permission shows amber. First enable permits only the chat's current model or
Mixed; disabling and hidden disabled-provider options retain choices. Shared
`<identity>.coordinator-v1` (under lifecycle claim) stores mode/models and whether
person or parent set it. Sidebar labels Coordinator
([Coordinator chats](#coordinator-chats)).

Active Claude/Codex/Gemini turns accept steering immediately; post-turn workspace
inspection barrier holds offers and turn-opening input, not input the active turn can
take. Mixed steering reaches the active model; rejected/late messages stay recorded
for the next explicitly handed-over model. Between turns Mixed records without
starting work.

**Switch to mixed chat** converts solo in place at a durable boundary, keeping
worktree/process and moving its session into roster; active/queued work defers it,
operation UUID makes retry idempotent. **Transform to solo chat** picks one Mixed
model, keeps roster, appends model/feed mark, and reuses that member's conversation
identity (even if fresh): choosing the answering model keeps its turn, subagents, and
background work in-process; choosing another waits for current work to finish, then
stops its remaining process. Queued live-model input and pending subagent-limit
handoffs defer conversion; window reports once while waiting for work/messages and
waits silently for old process exit. First subsequent input carries catch-up since
that member's mark; converting back restores all members. Parked solo chats may
become mixed without starting a provider, ending the saved wait, or account
access—retaining transcript, workspace, provider conversation, roster, and catch-up
marks. Natural wake resumes original model once via mixed outbox (with catch-up);
explicit mixed handover persists durably before ending saved wait like a person's
message (so concurrent wake/restart cannot start old model) and gives chosen model
conversation plus continuation. Gates, diagnostics, and other independently owned
work keep running; active turns, background work, messages already being delivered,
saved-wait recovery, and provider teardown keep their ownership fences. Parked mixed
chats may become solo on any model without ending/starting the wait; continuation
carries catch-up once as `solo_catch_up`.

Before sending opening, Enter stores fragments; empty Enter sends them once. While
provider startup is pending, opening stays title and visible in-transit text.
Per-model counts include original (may drop to 0, handing untouched chat via durable
transition to first added model); all-zero counts keep opening and report no model
can start. Extra models create independent chats, sessions, transcripts, and proofs
from one read of origin's current committed tip (including prior merges), copying
worktrees where origin opened them. Duplicate copies visible conversation, source,
and attachments, leaving origin untouched.

**Changes** shows own commits plus uncommitted work. First-parent walk starts at
reflog creation commit, else recorded base. Canonical and independently approved
integration contribute only chat conflict resolutions (remerge diff); ordinary
unlanded imports stay chat work less paths already equal to independently accounted
sides. Reflog fast-forward/rebase stretches exclude only with independent provenance
(never branch name or fork/base position); reflogs are pinned against expiry, and
lost provenance charges the stretch to the chat. Uncontested files show
found-vs-current diff; files shared with other work show own commits oldest-first,
then uncommitted change.

Fan-outs initially share durable `.group` presentation metadata: members form one
colored bracketed block and drag together without changing membership;
archive/restore/delete stay per-chat. Singletons keep fan-out membership without a
bracket (returning with restored siblings). Explicit Group/Ungroup changes membership
(below).

**Preparing chats.** Prefer typed `prepare_mutator_chat`: one `opening` with optional
exact model key/`mixed` (default: invoking concrete model), or ordered `launches`,
each with `opening` and optional ordered `models` (`{model,count}`; omitted = one
invoking-model chat). All providers/Mixed share this schema; openings stay JSON data,
never shell-interpreted. Limits: <=8 copies/model/launch, <=16 chats/proposal.
Authenticated stdin compatibility clients take one model or ordered `MODEL COUNT`
pairs for a same-opening batch under the same limits (distinct openings require typed
`launches`) and share the authenticated portal and authority/recovery semantics;
quote here-doc delimiters for literal openings:

```sh
"$SEEDDESK_MUTATOR_PREPARE_CHAT_CLIENT" \
    --seeddesk-mutator-prepare-chat mixed <<'SEEDDESK_OPENING'
Keep `backticks`, $(substitutions), "$quotes", and \\slashes literal.
This second line is part of the same opening.
SEEDDESK_OPENING
```

Requests create nothing; host freezes UUID, openings, complete fleets,
preview/source, and resumption facts into one durable trusted card per source
(numbered launches, model/count, opening previews noting overflow) surviving
switches/replacements/restart. Only **Prepare chat/Prepare N chats** or deliberate
keyboard approval (F6/Tab into ring, navigate, hold Enter 1 full second;
[keyboard controls](ACCESSIBILITY.md#the-mutator-window)) approves the entire frozen
proposal—never initial-frame queued press, ordinary/preheld Enter, Space,
conversation/provider words, stale/forged IDs, or auto-approval. Authorized Take Over
agents may press like the person. Decline refuses; Escape exits an active keyboard
ring or refuses. Pending cards cannot be archived/deleted out of sight and raise
`!`/attention unless excused. Requesting provider waits 2 minutes (+ client transport
margin; not consent expiry); in-call decisions return directly without stopping work,
while timeout terminates/reaps provider, clears working state, and retains actionable
card/proposal without countdown. Raw diagnostics use this durable-card separation
while keeping their exact-snapshot disclosure fence.

Approval runs an idempotent UUID transaction allocating deterministic identities and
consecutive numbers in launch then model/count order, atomically publishing deferred
transcripts/openings before retiring request (no branches, checkouts, builds, or
baselines); refusal creates none. Targets record source parent; competing same-launch
targets group together, distinct openings stay separate. Members replay
independently; terminal partial creation reports actual count, not all-or-nothing
success. Live calls return result inline plus a visible Mutator decision line; host
keeps transaction until delivery is proven (falling back to durable outbox).
Otherwise one trusted outcome resumes original conversation—never fabricated user
input or request replay. Durable identities survive crash at any stage; in Mixed with
a pending handoff for requesting model, outcome joins its queued messages in order
without rewriting issued handoffs. Rare recovery after written outcome before
retirement may redeliver, never lose it.

Outcomes identify each opening by a bounded excerpt of its first nonempty line;
successful ones also name the complete fleet, describe targets' unopened/dormant
state only **at preparation**, supply
`python3 scripts/chat_transcript.py --status` for current observation, and never
claim later state. Person still chooses open/send; catalog notices discover targets.
Machine results distinguish `prepared`, `declined`, `failed`, `paused`,
`decision_recorded`, and preparation certainty
`prepared`/`not_prepared`/`pending`/`unknown` (sent exchange lacking trustworthy
answer = `unknown`). Prepared metadata includes dormant, provider-not-started,
`chat_state_as_of: "preparation"`, and `current_state_command`. Invalid arguments
return `refused`, portal refusals `rejected`, with no card.

Immutable `.spawned-by` records descent (no shared-work/group membership), linking
chats for routed questions/messages and prepared-chat attention; malformed records
read as no parent. Approval places targets after preparer's existing fan-out/descent
in proposal order (or list end if parent absent) and immediately saves shared
arrangement/pool order; later ordinary drags do not gather descent. Left-margin
threads link visible preparer/targets in lanes (clipping at scroll edges); temporary
right-margin threads show landing waits ([wait display](MUTATOR_GATE_RELIABILITY.md)).

**Rows and attention.** Rows show status/attention, gate/Flake Gate/focused activity
or done flag, merge state, model, priority/queue/coordinator/Yours/Auto merge/VM
indicators, storage, and cost. Half-second hover explains all facts; constrained
width drops figures then shortens model before glyphs. Attention sign walks
person-waiting chats; secondary press cycles cross-window silence (one stroke = 5
minutes, X = until pressed again, then enabled), telling subscribers nothing waits
while silenced. First unsent reply character clears ordinary waiting (emptying
restores it); trusted cards still wait. Ordinary fan-out attention waits until no
nonarchived member is running/dispatching; person-directed questions and trusted
cards alert immediately. Unmessaged automatic manager repairs do not wait while
carried automatically. A chat enters the sign, walk, pane borders, and subscribers
only after 10 continuous seconds waiting and leaves immediately on stopping
(preventing flashes from reads between refreshes).

**Stop counting for…** excuses one chat completely (including trusted-card attention)
for 1 minute, 5 minutes, 1 hour, 3 hours, or Forever. Visible `!` and state remain;
otherwise status marker becomes a dimmed ring identifying the excuse. **Count as
waiting** or durable/shared timed expiry reverses it.

**Priority chat/Normal priority** and **Move to side/main queue** are separate shared
durable choices, applied within ~1 second without stopping running jobs (priority
affects future starts only). Main serves Priority, Merge Manager, Normal, automatic
unchanged-app rebuilds against moved canonical, then Flake Hunt; required Flake Gates
follow their chat. Only Priority/Normal chats use side (queued runnable side work
opens it before first job). Priority/Normal environments follow the person's
chat-list order before internal heuristics. Both demanding queues get soft ~half
fleet entitlements and lend unused capacity; manager, automatic rebuilds, and hunt
stay main. Higher known work is protected across its full unfinished dependency graph
(intentional idle capacity can be correct). See
[queue rules](GATE_RESOURCE_SCHEDULING.md) and Queue in Test Jobs.

**Auto merge/Stop auto merging** (durable) auto-submits settled exact clean accepted
commits even when closed: unpreviewed -> Merge untested, active preview -> approved,
Markdown -> Merge documentation, unsupported preview -> Shift's merge. Enabled root
stop or unknown classification ends mode with a reason, leaving manual merge.
Self-landing coordinator children auto-merge only while their coordinator's mode is
also active. Host rechecks mode, exact commit, and manager classification without
touching existing proposals/repairs. Temporary host fences retry after reading a
fresh offer; other refusals report and retry after a new accepted commit or
re-enabling. Attention suppresses from settled-turn inspection through successful
Queued; no work, refusal, unreachable manager, or returned proposal restores ordinary
waiting. Disabling retracts no queued proposal; **Cancel merge** does.

**Keep worktree on Archive/Stop keeping worktree on Archive** retains checkout, app
worktrees, proof, baseline, and artifacts (except downloadable catalogs); unreadable
`.keep-worktree` conservatively defers cleanup. Archive skips uncommitted-edit check
(including hostless disk read) and question, omits retained-space warnings, and keeps
even unused chats. Shared/durable without lifecycle claim (too late once removal
starts); removing it on an archived chat enables the next cleanup pass. **Mark
done/Mark not done** expresses the person's judgment; person-given flags fill
immediately.

**Multiple selection.** Ctrl toggles, Shift selects range, both add range; plain
press, Alt+arrow, attention, or chat link opens one. Selected chats show ordered
independently scrolled panes, scaling via Compact/Dense (>=80% text size; Dense folds
tools/long messages). Attention borders highlight waiting panes; title or decision
strip opens that chat. Shared message field runs each chat's ordinary Enter action
without altering its own draft; if any are Mixed, shared model buttons hand all
waiting Mixed chats to that model.

<a id="group-and-ungroup"></a>

Selected row menus apply to all (duplicate-with-model unavailable); mixed states
offer the ordinary destination to unify priority, queue, auto merge, retention, or
attention in one press. **Group** gathers at first selected chat or appends to its
existing group; **Ungroup** removes selected membership (explicitly ungrouped
singletons cease being a group). Shared `.group` writes are durable. Archive stays
per-chat; dragging moves groups, coordinator subtrees, and contiguous selections
together. Releasing a dragged grouped chat inside its group's rows reorders within
the group only; releasing past them moves the whole group in original order.

Transcripts append; replaceable state uses owned sidecars with atomic writes; mounted
scheduling file updates fields in place. Filesystem notices schedule bounded
metadata/transcript refreshes for named chats; startup and invalidation trigger
bounded resync. Shared empty change notices carry no authority and become
cleanup-eligible after 1 minute.

Markdown keeps selectable visible text, local source links, HTTP(S), and
`chat:IDENTITY`. Source links take absolute paths/line suffixes or relative
files/`#Lline` (relative whole-file links need a directory or extension), resolving
worktree then workspace and rejecting `..`. Text sources open read-only at the named
line in the temporary Mutator Notepad window shared with Changes diffs, retained
messages, and frozen diagnostics ([APP_NOTEPAD.md](APP_NOTEPAD.md): owner window and
capture handoff). Whole images open in picture viewer; everything else (video, PDF,
archive, folder) is revealed selected in File Explorer without opening: Notepad's
delivery helper probes first 64 KiB for UTF-8 text, else calls desktop's Mutator-only
`reveal_item` service queuing a FileManager1 `ShowItems` intent for an open or new
File Explorer. URLs open system browser. Pasting an exact retained legacy chat
worktree path creates a chat badge; descendants, other checkouts, and deleting chats
stay text.

Sent attachments live in chat attachment directory (readable by all chats); unsent
images, videos, and dropped files stay in agent-unreadable private staging. Draft
checkpoints retain sealed staging; recovery validates/reads it without publishing.
Window keeps logical attachment paths in its editor and uses worker
`draft_attachment_source` for private preview/copy bytes. Send publishes only
attachments named in submitted content after durable submission checkpoint and
Stop-order check; retries reuse validated bytes, and opening copies carry referenced
private bytes into their own bundle. Message bubbles derive image/widget badges only
from recorded owned paths/expansions, keep wrapping/selection, and copy exact sent
bytes (unknown/missing stay text). Image buttons open full cards; **Copy picture**
copies exact image bytes as an image, not a path.

**(+) New App** prepares an ordinary app chat per `docs/agents/reference/APPS.md`
(with app-owned Makefile/lockfile). **Location** picks SeedDesk `apps/<id>/` or any
configured repo (including empty ones; popup supports click/Up/Down/Space/Escape);
repo openings ask for `open_worktree`, top-level `<id>/`, and empty-repo scaffolding
matching `scripts/asset_repository.py` move-out, and directory refusals identify
destination. **Interactive session** defaults on (ask missing description choices);
off directs agent to infer/recommend/implement without stopping.

### Selecting any visible text

One frame paint walk (`crates/seeddesk-mutator-paint/src/paint/shown_text.rs`)
records every drawn line for one shared selection (`seeddesk_ui::shown_text`,
`frontend/shown_text.rs`: drag, double-click word, triple-click line, highlight, text
cursor, Ctrl+C). Every hit-test target answers `ClickTarget::text_role`: plain text
(labels, statuses, card bodies, empty space) selects by plain drag once press reached
window and changed nothing; control text (buttons, rows, tabs, menu items, result
cards, title-bar drag area) keeps presses, selects via Alt+drag, and offers **Copy
text** (shown text) on secondary press when menuless; own text (fields, conversation,
question cards, plan card/view, changed files, merge-manager/wishlist entries, mount
paths, worktree path) is excluded, keeping own selection and exact-source copy.
Opaque boxes cover underlying text; values shortened by shared fitting functions copy
whole. While the button is held, the paint clock pauses and frames altering a
selected line wait until release; afterward selection follows lines across scrolling
and drops if their text changes. At most one selection stands: starting this clears
others, any press/key except modifiers or Ctrl+C clears it, Escape only clears it,
and Ctrl+C copies current selection.

### Marking a chat done

Landing can be an intermediate checkpoint. On finishing the person's task, agent
calls `mark_done` (`done: true`) as last turn action, or person marks from menu;
shared durable `<chat>.done-v1` records it. Host refuses with reasons for dirty
worktrees, running gate/Flake Gate/diagnostic, unanswered own question/trusted card,
active subagents, open plan items, or controlled unarchived children still working or
reporting unmerged work. Task completeness stays the agent's claim (identified as
such), judged by [When a task is done](../mutator.md#when-a-task-is-done). Agent
marks are hollow while work remains to land and fill when range empties
against canonical/parent or a window observes manager landing of exact marked commit
(discussion/empty-range chats fill immediately). Lifecycle-claimed replacement
prevents late landing restoring a removed flag. Any input reaching agent (person/chat
message, answer, wake) clears done before delivery (re-mark at turn end if still
complete), as do agent `done: false` or person's **Mark not done**. Wait for another
ordinary chat's completion rather than landing via `park_until_landed` with
`until: "done"` ([waiting](MUTATOR_GATE_RELIABILITY.md)).

### Keep Going

Settings enables Keep Going with a person-written goal (<=4,000 chars) in
`<identity>.keep-going-v1` (`store/keep_going.rs`), written by window and mirrored
across windows; switching off keeps the goal. Archiving disables it in store
regardless of archive-request writer; restoring does not re-enable it.

Chat host (`host/runtime/keep_going.rs`) reminds an opened chat once idle (turn
ended, nothing queued/recovering, post-turn observation landed, no provider park or
pending self-raised card, no own gate/diagnostic running, no usage-limit wait or
person's Stop), reading the archive marker directly then and skipping archived,
deleting, or quarantined chats. Reminders are ordinary Mutator instructions (wake
cause `keep_going`) quoting goal and naming `submit_accepted_work` and
`leave_keep_going`. Still-waiting agent questions are named once; resting again with
the same ones waits for answers. No grace period (person stops chat to read in
peace). Three consecutive reminders each followed by rest within 2 minutes without an
intervening commit or person message disable Keep Going with an attention-band
notice. Other automatic continuations' merge-stage fence does not apply (continuing
past queued/landed merges is the point). `leave_keep_going(reason)` turns it off and
logs reason in attention band; `mark_done` is refused while on. Taken-over children
are reminded like any chat (person set Keep Going).

`submit_accepted_work` replaces the settled-turn offer: host checks clean exact
accepted commit per `candidate_action_for_state` (Merge untested or documentation,
never Try), refuses children, delegated conflicts, and quarantine, and submits while
call stays open so worktree stays on that commit. Only a window reaches Merge
Manager—each window snapshot request names its socket, host keeps the latest. Active
Auto merge auto-approves identically (root-code stop ends mode as usual); otherwise
proposal awaits approval in `<identity>.kept-submission-v1`, header offers **Merge
submitted work** when host offers nothing else, and pressing it sends
`KeepGoingMerge` to host, approving that proposal by ID with its class's required
approval. Newer submissions withdraw older proposals; ordinary chat merges forget and
withdraw it unless manager answered with that kept proposal itself (e.g., repeated
submission of same commit).

### Extra files and folders

Settings lists extra files/folders beyond workspace and global read-only dirs in
`<identity>.path-access-v1` (`store/path_access.rs`). **Add file or folder…** opens
Keep Going card in path form (`FieldCardPurpose::Path`): path may start with `~/` or
be relative to `$HOME`, symlinks resolve to targets, must be an existing folder or
regular file. New entries start read-only for every represented chat (chats already
listing it keep access); rows toggle read-only/read-write or remove, while multi-chat
selection only adds. Window writes all changes under lifecycle claim; agent sandboxes
cannot reach store, preventing self-grants.

`refuse_hidden_mutator_paths` blocks any access (global read-only dirs and per-chat
entries) to: `/` and `$HOME` (+ ancestors); canonical, worktree storage, shared
Mutator state, Git dir, Quarantine storage
(`<checkout parent>/.seeddesk-mutator-quarantine`), app repositories store
(`~/.local/share/seeddesk/app-repositories`; co-developed clones already shown
read-only); SeedDesk's own runtime folder (`~/.local/share/seeddesk/runtime`, as
named and resolved; folders above it stay allowed unless refused by another rule);
runtime/temp dirs outside `$HOME` (`/proc`, `/sys`, `/dev`, `/run`,
`/var/run`, `/tmp`, `/var/tmp`—read-only bind still allows socket connections),
except drives `/run/media/<user>/<drive>` and connections
`/run/seeddesk-filesystems/<uid>/<name>` with contents (parent dir above drives stays
refused so later-mounted drives cannot appear writable); and agents' account state
(`~/.claude`, `~/.claude.json`, `~/.codex`, `~/.gemini`, plus `CLAUDE_CONFIG_DIR`,
`CODEX_HOME`, `ANTIGRAVITY_GEMINI_DIR`, `ANTIGRAVITY_APP_DATA_DIR`), each as named,
as resolved, and every ancestor above. Account state comes from
`provider_state_places` (`gate/environment.rs`), also hiding it from builds (new
providers register places there); Antigravity's `~/.config/antigravity` is hidden
from builds only (no sign-in).

`refuse_chat_path_grant` adds read-write-only refusals: keys/passwords, shell startup
files, `~/bin`, `~/.local/bin`, Git settings, autostart entries, user services,
`~/.cargo`, `~/.rustup`, SeedDesk config/data/state/cache (`seeddesk`, `seeddesk-*`,
and `sdscheduler` folders, including XDG/`CARGO_HOME`/`RUSTUP_HOME` relocations in
`MOVABLE_HOMES`), and any containing folder.

`AGENT_HOME_INPUTS` (named `$HOME` reads in chat sandboxes) stays refused (test-enforced).
Switching an entry to read-write asks first (`chat_path_write_question`,
`WindowQuestion::LetWrite`) if it lies in a hidden `$HOME` entry or `~/snap`; overlaps a
`MOVABLE_HOMES` value, env-named cert file, or installed agent binary (as named or
resolved); or overlaps a symlink target from hidden `$HOME` entries, XDG config (2 levels)
or data homes, user systemd units, session-bus services, `readable_agent_home_paths`, or
`~/bin`, `~/snap`, `~/.local/{bin,share,state}`. Asked at press only (stored access is its
record; children get at most coordinator's access; later symlinks/env/programs do not
re-ask; refused paths via symlink are refused by name only while their target asks). No
rule covers everything else runnable later in a writable folder (`.git/config`/hooks, build
scripts, editor tasks, binaries/desktop files linked from bin/applications, visible
`PATH`/shell dirs like `~/go/bin`/Conda/Homebrew/`ZDOTDIR`, non-hidden package caches like
`~/go/pkg/mod`, deeper symlinks, intermediate link stops, hard links, bind mounts).

Coordinators pass entries via `spawn_child`'s `path_access`: each resolved path must
lie within coordinator's agent-received entries with no greater access. Effective
access is the innermost containing entry's access lowered by any stricter nested
entry (`effective_access_within`: a folder with a read-only entry inside passes and
stays bounded read-only). For read-write hand-on, `child_path_access` also compares
`(device, inode)` so case-folded spellings, hard links, or second mounts of a
read-only entry stay read-only while writable subfolders pass. Child entries record
coordinator as giver; every child start recursively bounds them by coordinator's
current entries (`ChatStore::effective_path_access`), propagating person
narrowings/removals downward. Entries the person changes on the child become the
person's thereafter.

On every agent start, sandbox opens each effective entry link-free (`openat2`,
`RESOLVE_NO_SYMLINKS`, same opener as Settings read-only dirs, entering `.` for
folders so automounts mount before identity read), verifies unchanged kind and
allowed status, then binds FD at same path after global read-only dirs
(`--bind-fd`/`--ro-bind-fd`). Entries below chat tool folders, cache, or another
shared folder are mounted by chat-sandbox assembly with their own access rather
than handed to Bubblewrap; a Settings dir at or inside a chat entry is covered by
it and omitted. Entries missing, changed, overlapping worktree storage or chat's
provider state, or lost by coordinator are omitted with
`mutator_chat_path_grant_unshown` and agent starts without them. Agent instructions
list entries and access (coordinators' also note they may hand them on). Host
records effective entries before launch; saved differences pause/resume the same
conversation with restart reason `path_access` (like subagent-limit changes; Mixed
applies next handover). Window mirrors entries like other sidecars.

### Automatic application-crash investigations

Stable broker records unexpected failures of registry-launched SeedDesk apps:
app/exact-build identity, role, outcome, time/lifetime, process start identity, and
executable device/inode. Normal exit or HUP/INT/TERM creates no incident.
Desktop-entry installed programs run under generation's session-bus holder with
`--installed-program`: chosen exit status is logged and holder exits normally (not
built by SeedDesk); signal death reaches broker as `128+n`. Unknown-build system
programs stay isolated/reported without source-investigation preparation. External
asset-repository apps record no incident (`records_crash_incident` in `lifecycle.rs`;
all repo apps count external while repo list is unreadable): no capsule,
notification, or investigation (cannot open repo).

Recorder thread publishes synced incidents under
`<NSS home>/.local/share/seeddesk/runtime/data/application-crashes/INCIDENT`; one
bounded worker freezes process output, 2-minute journal window (newest kept on
overflow), and bounded coredump metadata after brief collection wait. Every launch
writes stdout/stderr to its own broker-read pipe (`launch_output.rs`): broker keeps
last 16 KiB for capsule's first section (even when capture queue is full) and
forwards lines verbatim to own stderr (`journalctl -t seeddesk -o cat`) under 256 KiB
burst, 4 KiB/s per-launch allowance, logging `application_output_withheld` when
throttled. External-repo launches keep no tail; lines reach journal only as
`{"event":"application_output","application_id":…,"role":…,"pid":…,"text":…}` with
`text` labelled `{"external_repository_text": …, "bytes": …}` via
`seeddesk_core::outside_text` (<=first 4 KiB/line, escaped); allowance counts written
records, and without its pipe output is discarded rather than inherited. Broker loop
does no disk work; readers wait within evidence bound for newly named capsules.
Desktop-owned files are group-readable, not group-writable. Caps: raw evidence 256
KiB, capture queue 8 (full still writes unavailable-evidence capsule), summary queue
8 (full refuses further incidents and reports failure without blocking broker),
retained incidents 32. Agents never mount capsule content.

Generation gets only closed summary fields and starts registered Mutator as a bounded
non-windowed helper (validated optional arg), creating one dormant chat without
provider/window/network disclosure. Repeated app/build failures coalesce; timed-out
prep retries <=3 attempts, other failures retry on later crash. Migrated state
retains latest 32 prepared app/build pairs and 8 pending helpers; store independently
deduplicates incidents and caps unopened automatic investigations at 16. Archived
chats do not count toward the 16 cap or CLI's 32 cap, yet still deduplicate and
number.

Opening names incident/app/build/role/outcome/time/lifetime and finding matching
read-only sibling source/logs after canonical moves; only person's open starts
provider. Raw evidence requires exact-capsule request:

```sh
$SEEDDESK_MUTATOR_DIAGNOSTICS_CLIENT --seeddesk-mutator-diagnostics-client \
    capsule INCIDENT MAX_BYTES REASON
```

Only **Share once** on the digest-bound diagnostic card releases frozen content to
the named chat and turn.

### Automatic appearance-crash investigations

Generation failure under any non-Original theme triggers shipped recovery restoring
Original. Only that recovery worker knows the abandoned theme, so generation requests
the investigation itself (broker records nothing new): recovering restore queues closed
`seeddesk_ui::appearance::investigation` (theme, exact desktop build, recovery time);
broker's next event starts the same bounded non-windowed Mutator helper under its own
optional arg. Timeouts retry like application crashes; pending report survives
generation reload; notification reports preparation outcome.

Store derives incident from theme + desktop build (re-failing same pair finds its
investigation; another theme/build gets its own), recording
`.prepared-from-appearance-crash`; the 16-unopened cap spans all automatic
investigation kinds. Opening names incident/theme/build/recovery time and notes
recovery follows any generation failure (theme is suspect, not proven cause). No
capsule: generation `RUST_BACKTRACE=full` stderr and broker
`desktop_event_failed`/`desktop_recovery_*` lines live in SeedDesk journal; opening
names the exact journal request for the window ending 30s after recovery, released
only by **Share once**.

### Automatic app build failure investigations

When guardian's Asset Repositories builder hands over a build where an app or whole
repository failed, it prepares a dormant investigation directly in store
(`asset_repositories/builder/investigations.rs`); clones with uncommitted changes and
no-verdict builds prepare none. Titled `App build failed: <repository>`, opening
names repository and read-only clone, both commits, each failed app's message and
build-output tail, each app's last-built pair + SeedDesk range to read, full-evidence
location, and whether to repair SeedDesk or repository. Repo messages/build output
are quoted as indented lines (never in a code fence output could close) under a
no-instructions label, and referenced logs are labelled data too.

One failure is investigated once: `investigations.json` beside builder's record
tracks per-app last-built pair and active failure incident. Re-failing while active
(after canonical or repo moves) prepares nothing; a passing build ends the failure.
Recording incident before preparation and keeping it until a chat holds it ensures
refused/interrupted preparations retry at next failure under the same incident and
find any already-prepared chat. Recorded via `.prepared-from-app-build-failure`,
counting toward the 16 unopened automatic investigations.
### Pi chats

`crates/seeddesk-mutator-backend/src/agents/providers/pi/` drives one `pi --mode rpc`
process per chat. Its session has the chat's identity.

- **Configuration**: every start writes the chat's private `~/.pi/agent` anew
  (`configuration.rs`) through `write_private_file`, which never follows a link the
  agent left there. `models.json` is copied as written; `settings.json` keeps only
  model, thinking, retry, compaction and timeout settings (`KEPT_SETTINGS`), never
  packages, extensions, tools, codemode or trust; `auth.json` keeps only API keys.
  Account sign-ins stay out because a refresh inside one chat would invalidate the
  person's own, and `!command` keys because the sandbox reaches no password store; the
  chat and the setup check name what was left out. The picker and the setup check run
  `pi --list-models` on the same selection. Changes apply at the next start.
- **Instructions and tools**: the developer instructions are a sealed file handed over
  with `--append-system-prompt` at every start, `--no-approve` ignores `.pi` folders in
  the workspace, and `mcp.json` declares only SeedDesk's bridge, with the shared 915 s
  call limit. The workflow tools the chat's role has (`WORKFLOW_TOOLS`) are declared to
  the model; it reaches the others through Pi's script tool.
- **Turns**: a turn lasts from the message to `agent_settled`, through tool rounds,
  retry pauses and compaction. Its outcome is the last assistant message's
  `stopReason`. Every message carries `streamingBehavior: "steer"`, which Pi ignores
  when idle. Text, thinking, tools and compaction count as activity; answers to
  commands, failed calls and retries do not, so a service that hangs is noticed.
  Only the model's own content ends a provider wait.
- **Failures**: overload and connection failures open the ordinary retry waits once Pi
  gave up its own. Everything else is shown and returns the chat to the person: no
  account reading could end a wait for a key. A start that fails quotes Pi's error
  output.
- **Limits**: an `agent_end` above the 16 MiB frame limit is skipped, since it repeats
  the run's messages. Every other record keeps the limit. Pi has no park hooks, no
  subagent limit and no entries in the provider activity journal.

## Provider waits and queued wakes

When choosing or resuming a chat, a current, nonempty Codex model list excludes
accounts missing the requested model. Empty, failed or stale lists leave ordinary
access unknown. Security models still require positive access evidence.

An explicit provider refusal naming the selected model and account or plan
records that model as unavailable on that login. Managed Codex, Claude and
Gemini chats continue on an eligible account with the same model, waiting if
none can take the turn. The wait survives host restart. A refused submission
keeps its queued input, while an accepted turn continues from history.
Ordinary usage refreshes and repeated listings cannot undo a refusal. Access
can return after a change of login, a verified sign-in or the model appearing
in the account's list. Quarantine reviews keep their original account.

Codex `429 Too Many Requests` (including `exceeded retry limit`) auto-retries with increasing delay up to a fixed cap, reset by a completed answer; the transcript records the retry delay, the wait survives host restart, and Stop cancels it. Explicit account usage limits keep their own reset waits.

Quarantine reviews are the exception: they run only on their first-start provider account and never wait for an account. Usage or sign-in refusals (like any failed turn) end the provider and leave the review stopped with a notice, marking no account in the shared list. The person's next message restarts the same account, copies its current sign-in into the cell, and resumes the conversation; if that account is turned off, removed, or lacks model access, start is refused with that reason and the message returns to the message field. Full-model/temporary-error retries and take-up after a SeedDesk restart work as in every chat.

While a parked chat's provider has no usage, child reports, questions, messages, and gate results stay in its durable outbox. Usage refresh resumes the recorded conversation when an account or relevant reset permits, preserving each instruction's identity; a specific wake supplies the next turn. Landing never blocks later wakes or continuations (handover retires the standing wait). A preview under review holds generic continuation; unknown manager state and Queued or Merged work retain their retry fences. The host holds the wait without running a model, and the window restores a missing host after restart. See [A wake while the provider has no usage](MUTATOR_GATE_RELIABILITY.md#a-wake-while-the-provider-has-no-usage).

## Provider activity journal

Codex, Claude, and Gemini write a common activity journal beside each transcript, durable before sandbox startup. Recorded fields: model/turn, process-keyed tool-identity digest, start/terminal/interrupted state, fixed category, normalized label, recognized own/sibling history or worktree targets, and encoded result size. Shell rows keep a bounded reported command (visibly shortened when needed); Claude subagent rows keep one bounded latest public commentary per child. Raw tool names, other arguments, queries, results, and errors are excluded. Commands and commentary share the journal's cross-chat visibility. Events are provider reports, not proof of kernel file access.

The journal stays separate from the conversation (never entering prompts, duplicates, or mixed-chat handovers); its corruption reports independently and cannot corrupt conversation replay. Collapsed Provider activity runs appear between surrounding messages; Show expands retained rows, commands, and commentary in the conversation's normal scroll area. Retention drops oldest command detail while headings still count omitted calls.

Claude child messages do not alter parent conversation, completion, or usage waits, though their usage counts even in interrupted turns. Repeated identical exhaustion reports keep one notice and the original reset clock. Errors, retries, and CLI turns completed without a model response do not establish recovered capacity. Exhaustion permits work the provider and children still allow; a real parent response can retire the wait. A resumed process that only reports a predecessor's background task and exits leaves automatic continuation pending. Stop ends the provider tree and cancels continuation.

## Agent sandbox

Ordinary agents run in Bubblewrap with their chat worktree or workspace as project root: only the current checkout is writable; validated worktrees named by durable chat headers are read-only (agents may inspect sibling committed, dirty, and untracked source; see [Chat workspaces](#chat-workspaces) for worktrees opened after launch).

- **History & logs:** `mutator-agent-chat-view` (`SEEDDESK_MUTATOR_CHAT_LOGS`) exposes only hard-linked transcripts, activity journals, archive/preparer markers, worktree/plan records, and retained gate logs (`<chat>.gate-<attempt>.log`, stored separately in `mutator-gate-logs`; see [retained output](MUTATOR_GATE_RELIABILITY.md#reading-a-gates-retained-output)). Launch refreshes it; preparation, archive/restore, and new gate logs update it live. `SEEDDESK_MUTATOR_WORKTREES` names the worktree storage path list.
- **Manager & attachments:** `<git-common-dir>/seeddesk/merge-manager/` mounts live read-only (keeping rename/recreation visible); its approval socket is masked in sibling `merge-manager-control/`. Records and activation tokens grant nothing; neither manager control nor broker generation control is reachable. `<git-common-dir>/seeddesk/mutator-attachments/` mounts live read-only matching transcript paths, with `.bundle-stages-v1/` (unsent pictures and incomplete bundles) hidden by an empty read-only mount.
- **Namespaces & extra mounts:** Ordinary sandboxes isolate mount and PID namespaces only—masking canonical, activation/controller plumbing, host logs/cache, other transcript sidecars, path-based control sockets, and unsent attachments, while sharing host loopback ports, abstract Unix sockets, and same-UID SysV IPC. Each chat gets an owner-only cache; Settings may explicitly add read-only host directories (stored as resolved paths; adding refuses paths through a link naming its real path while leaving other entries untouched; opened link-free at every agent start via the same opener as chat entries, descriptor-bound with an in-sandbox identity check, refusing startup with its reason and folder-naming sentence if any cannot open), and a chat's Settings card files/folders for that chat alone ([Extra files and folders](#extra-files-and-folders)). Trusted build sandboxes receive none of these, nor sibling worktrees, journals, attachments, or manager records.
- **Portals:** A pinned Mutator executable serves typed tools through SeedDesk's single MCP server plus the compatible stdin prepare client. The authenticated prepare portal accepts model selection, bounded fleets, and prepared openings; it asks the person, performs Git/store writes outside the sandbox, and grants no filesystem, process, chat-control, or provider capability. A separate per-chat credential exposes soak request/status/cancel: an exact lowercase commit, 1–8 runs, and 0–1 hour stagger create a frozen permission card without starting the soak; status is a read-only long poll; cancellation only reduces granted authority. Build sandboxes receive neither portal's credentials nor answers.
- **Capabilities & trust:** Provider networking and declared authentication/tool state stay available; the own checkout, private Git metadata/ref, and shared Git objects are writable where Git/build operations require. Ordinary agents never receive KVM; only fixed trusted broker operations explicitly allowed VM hardware get `/dev/kvm` and writable image-cache access (other sandboxes may read the provisioned-image cache). Only brokered gates and diagnostics get the `SDScheduler` socket (admission grants capacity, not VM authority); ordinary agents cannot reach `SDScheduler`. Same-UID processes are not treated as hostile principals; correctness relies on exact identities, classification, validation, and compare-and-swap landing.
- **Build socket & VM diagnostics:** Each chat's authenticated build socket runs fixed operations: `make check` runs pending jobs and retains successful acceptance proof and bounded output outside the writable checkout (a commit with no pending jobs still launches its gate and requires broker acceptance); public `make build` only compiles; manager/launch validation uses `test-all`. Complete-generation gates may defer runtime until **Build preview**; registry acceptance may instead compose accepted built-in app payloads over an available canonical VM baseline inherited when the SeedDesk worktree opened. `make vm-build` creates a separate diagnostic bundle from an exact clean commit (reusing unchanged components or composing app changes over that baseline); its `accepted false` receipt grants no proof, preview, or landing. `make test-vm VM_MODE=<mode> VM_CASE=<case>` accepts dirty source for one declared acceptance case or opt-in `transcript-stress`, `selection-drag`, or `takeover-latency` (which join no job), builds required runtime and prerequisite closure, keeps no proofs, and alters neither acceptance nor the VM-lab bundle. `make job` has no KVM. `VM_REVISION=<local-commit-or-ref>` runs that revision's focused harness as an SDScheduler job at that exact commit with its Git data, storing commit-labelled logs, results, and evidence under `.artifacts/focused-vm-revisions/`, reading only reachable local Git objects without touching HEAD, index, or source (see [Comparing revisions](TESTING.md#comparing-a-focused-case-across-revisions) for historical harness selection and interrupted cleanup).
- **Full Repository soak:** An approved Full Repository soak remains diagnostic. Start soak approves only the displayed commit, count, stagger, request time, light profile, concurrency, Cargo-job, and test-thread limits (commands must not widen them). Its card shares the single trusted-request surface with diagnostics and Prepare chat; conflicting requests are refused. Detached member worktrees stay isolated from siblings. Concurrency cap: ≤2 members concurrently in the aggregate background group, ≤2 Cargo jobs and ≤2 Rust test threads each; stagger starts once all snapshots exist. Private recovery state counts toward chat storage and archived cleanup. Job logs and VM failures live under `.artifacts/flake-soak/<operation>/<run>/`; a new request retires prior artifacts. Cancellation/shutdown signals all groups and joins workers (parent-death/Bubblewrap contracts cover abrupt host loss). Recovery validates PID, start tick, and launcher before killing a retained group, retires raced worktrees, marks unfinished members interrupted, and never resumes an old coordinator. Soak results never create acceptance, duration receipts, previews, artifact handoffs, or VM-lab bundles.

### Chat folders are held by descriptor

Because chat sandboxes write a chat's directory, worktrees, gate checkout, private Git directories, branch reference/reflog folders, repository `objects`, and Quarantine cell, any entry there may become a link at any moment. Chat host code (and later changes) enforce:

- **Descriptor-relative I/O:** All chat-host reads, writes, removals, and creations under those folders go through `HeldDirectory` (`workspace/beneath.rs`), working relative to an open descriptor without following links. `seeddesk_atomic_file::write` and `workspace/paths.rs` checks are only for folders no sandbox can write.
- **Descriptor binds & check:** Sandbox binds sourced under those folders open via `HeldDirectory` and bind by descriptor via `DescriptorBinds` (`gate/process.rs`). Every chat-sandbox descriptor bind is checked inside the sandbox before program start by the tool sandbox's `held_places_check.sh`; failure aborts start with the tool sandbox's `CHANGED` line on stderr. Git pointer files bind only while holding exactly what SeedDesk wrote; published identity/input files bind only while holding their content.
- **Link-free mount assembly:** No Bubblewrap destination-taking option (`--bind`, `--ro-bind`, `--dev-bind`, `--bind-fd`, `--ro-bind-fd`, `--file`, `--bind-data`, `--ro-bind-data`, `--dir`, `--tmpfs`, `--symlink`, `--chmod`, `--remount-ro`, and `-try` forms) may name a place strictly below any chat-private root (chat dir/worktree, private Git dir, provider-state folders, `cargo`/`npm`/`rustup` tool state, agent cache) or person-shared root (Settings read-only dirs and chat path grants, read-only included since another sandbox may hold it writable)—files and folders, read-only and writable alike. Only SeedDesk's post-share mounts under root-owned paths or `~/.local/share/seeddesk` (asset-repo clones, private `/usr/bin/git`, runtime masks, performance folder) stay Bubblewrap's. Every chat sandbox launches Mutator with `--seeddesk-chat-sandbox-assembly` (`workspace/assembly.rs`) in its own user/mount namespace in two passes: (1) open every source from `/` without following links, verify host kind and `(device, inode)`, and clone all sources via `open_tree` before mounting anything (so writable entries inside read-only mounts stay writable); (2) open each enclosing folder and place link-free in planned order and mount each clone read-only/writable via `move_mount` (`seeddesk_core::mount_assembly`), then exec Bubblewrap (whose recursive enclosing-folder binds carry the mounts in; if a Bubblewrap-bound read-only shared folder strictly encloses a writable grant, assembly first mounts it read-only onto itself and Bubblewrap uses `--bind-fd`). For entries under chat-private roots, the host prepares the target in `HeldDirectory` first (replacing links/wrong kinds); nothing is created/removed/changed in person-shared folders. All assembled places join `held_places_check.sh` (`DescriptorBinds::places`, where later binds drop earlier places at or below their destination). SeedDesk's X server cache seeded into a worktree is likewise created and written via held folders.
- **Staged worktrees:** Open worktrees in `<chat directory>.opening` (unwritable by sandboxes) and move into the chat directory last; archive cleanup removes this staging folder with the chat.
- **Confined Git:** Chat-host or Mutator-window Git commands writing a chat's private Git directory, branch folders, `objects`, worktree, or gate checkout—or reading its worktree—run through `ConfinedGit` (`workspace/git/confined.rs`, rules in `workspace/git/chat_git.rs`). Landlock allows read, write, and execute only in that chat's sandbox-reachable places plus read-only `/usr`, `/etc`, and the common Git directory—never host-only paths. An empty `.seeddesk-keep.lock` in each chat's branch-ref folder keeps ref packing from removing it mid-run. Without kernel Landlock, runs proceed unconfined with one diagnostic line.

### Sockets below the checkout work at any path length

Checkout paths have no length limit, whereas `sockaddr_un.sun_path` holds only 107 bytes. Every bind/connect for Unix sockets under `<checkout>/.git/`—chat host `seeddesk/mutator-chats/i-<pid>-<token>.sock`, per-chat `b.sock`/`d.sock`/`s.sock`/`p.sock`/`i.sock`/`v.sock` in private Git directories, Merge Manager `seeddesk/merge-manager-control/manager.sock`, SDScheduler `seeddesk/sdscheduler/socket` (plus its hard link `sandbox/socket`, which needs no socket address) and `admin/sdscheduler-admin.sock`, the flake hunt's live socket, and any new checkout socket—must use its language helper (direct `UnixListener::bind`, `UnixStream::connect`, `bind(2)`/`connect(2)`, or `socket.connect` fails on long paths):

- **Rust:** `seeddesk_core::unix_socket` (`SocketAddress`, `bind`, `connect`, plus `bind_fresh`, `connect_with_timeout`, `connect_until`, `probe_listener`).
- **C++ (SDScheduler):** `SocketAddress`, `bindUnixSocket`, `connectUnixSocket` in `sdscheduler/src/service.hpp`.
- **Python:** `scripts/unix_socket_address.py` (`address`, `bind`, `connect`).

Paths within 107 bytes bind/connect directly. Longer paths open the parent folder (`O_PATH | O_DIRECTORY`) and pass `/proc/self/fd/<folder>/<name>`, keeping it open until bind/connect returns; the socket stays at its full path (ownership, mode, inode, and peer checks unchanged), and only `getsockname`/`getpeername` returns `/proc/self/fd/…`, which no code compares. Socket filenames must fit below `/proc/self/fd/<folder>/` (~85 bytes); helpers refuse longer names rather than truncating. Long-path clients need `/proc` (mounted in agent, VM lab, and Merge Manager validation sandboxes). Tests prove both sides via `long_test_directory` in Mutator backend's `tests_prelude.rs`.

Exception: OpenSSH binds SDScheduler's SSH control sockets directly, keeping them short under `/run/user/<uid>/sdscheduler` (`sdscheduler/src/host.cpp`).

### Seeing what sibling chats are changing

Run the read-only survey before overlapping work (workspace chats may run it before opening a worktree):

```sh
python3 scripts/sibling_changes.py controls::ButtonStyle
python3 scripts/sibling_changes.py Key::from_keysym reply_inspection!
python3 scripts/sibling_changes.py crates/seeddesk-core/src/dbus.rs::Connection::send
python3 scripts/sibling_changes.py crates/apps/seeddesk-app-commons
python3 scripts/sibling_changes.py --like button
python3 scripts/sibling_changes.py app-repositories/our-apps/editor/src/app.rs
python3 scripts/sibling_changes.py --compact crates/seeddesk-core/src/lib.rs crates/seeddesk-core/src
python3 scripts/sibling_changes.py --json crates/apps/seeddesk-app-commons
```

- **Selectors:** A slash or filename selects a path; other arguments match Rust item-path suffixes (types include methods/impls; named fields/variants are selectable; `name!` selects a macro; `--like` matches module/item words). When the file is known, `FILE.rs::ITEM` intersects that exact file with a Rust item suffix (qualified names, type members, named fields/variants, `macro_name!`; with `--like`, one word); multiple selectors can target different file/item pairs in one run, while separate file and symbol arguments stay independent queries. Scoped selectors reuse file/chat selection, read canonical definitions only from that file (skipping repo-wide discovery and its 60-file cap), include matching private definitions and `apps/` files, list every matching canonical definition in detailed output, filter signatures and changed items to the selected item even when other queries hit that file, work with `--compact`/`--json`/`--full` (compact samples stay bounded), route absolute SeedDesk/known asset-worktree paths and `app-repositories/<name>/<path>.rs::ITEM` like path queries, keep usual provenance (committed/draft, canonical, integration, announcements, coverage), and still surface sibling drafts if canonical lacks the file.
- **Modes & bounds:** Default output (without `--compact`/`--json`) shows canonical definitions/signatures, canonical changes since merge base, unlanded manager integration, and working chats' committed and dirty/untracked changes (chat links, worktrees, branches, exact-commit gate/landing evidence); merge newer canonical before building on its changes. Use `--compact` or `--json` for many-path surveys (overlapping ancestor/descendant paths share Git selection): each changed file/chat appears once with all matching queries, worktree, branch, full committed revision, and gate/landing state; committed and uncommitted states stay separate (acceptance applies only to committed revisions), and canonical changes since this chat's base, pending integration, definitions, and announcements remain distinct sources. Compact versions show changed-item count (none for non-Rust) plus ≤8 sorted item names (≤120 chars each) with omitted/shortened counts; file/chat matches and coverage notices are never capped. Omit `--compact`/`--json` for signatures, or pass `--full` for every changed item (neither alters scanner scope nor establishes semantic equivalence).
- **JSON schema 1 (`--json`, read-only; announce/withdraw separately):** One object with `surveyed_at`, repository `scope`, `queries`, `records`, `coverage_incomplete`, `announcements`, and `detail_hint`. Each record carries `queries` (all selecting arguments), `source` (`chat`, `canonical`, `integration`, `definition`), `revision` (full committed HEAD even on dirty-only matches), and `committed`/`uncommitted` (status, item count, sampled names, omitted/shortened counts, canonical-version counts). Query `coverage` is `incomplete` or `no_gap_reported` (observation only, not proof of exhaustive inspection). Coverage reasons and announcements deduplicate while preserving query matches. Exit 2 retains readable positive records alongside gaps.
- **Asset repositories:** Resolved only from trusted `SEEDDESK_APP_REPOSITORIES` via `scripts/app_location.py` (never directory discovery or Settings reads). Select via `app-repositories/<name>/<path>` or known absolute paths; item/word queries include them, `app-repositories` selects all, and `.` also includes SeedDesk. Worktree records supply each base (comparing to that repo's merge base, or recorded commit if its branch disappeared). SeedDesk acceptance alone proves no app commit.
- **Coverage & scanner:** Completed surveys print observation time. **Coverage incomplete** warns of unseen changes and suppresses absence statements for affected queries; exit 0 means no gap reported, not proof of complete coverage. Explicit gaps: unreadable chat headers, missing required heads/bases, unreadable drafts (readable committed evidence survives failed draft reads), candidate-file-bound warnings on canonical definition lookup, and missing trusted repo list (SeedDesk-only coverage; relevant external queries or recorded app worktrees mark it incomplete). The Rust scanner reads items outside function bodies and `#[cfg(test)]` modules; token comparison ignores comments, layout, and proven optional list commas, while singleton tuples, arbitrary macro token trees, and unproved syntax retain punctuation. Equal short digests mean matching normalized tokens (subject to hash collision), not semantic equality; signatures cannot show body changes.
- **Intentions:** `--announce TEXT` writes query intentions to the own workspace's ignored `.artifacts/sibling-intents.json`; `--withdraw` removes selected or all intentions. Results and announcements are evidence, not ownership—inspect a changing draft before building on it.

### Reading another chat's conversation

Use the read-only replay reader (shared by `flake_claims.py`), never streamed-JSON parsing; before opening a worktree, run from `SEEDDESK_MUTATOR_CANONICAL_SOURCE`:

```sh
python3 scripts/chat_transcript.py <identity>
python3 scripts/chat_transcript.py <identity> --answers-only --last 1
python3 scripts/chat_transcript.py chat:<identity> --since '2026-10-03 22:00'
python3 scripts/chat_transcript.py CHAT_ID_PREFIX --notices --progress
python3 scripts/chat_transcript.py <identity> <identity> --answers-only --last 1 --max-chars 2000
python3 scripts/chat_transcript.py <identity> --grep 'flaky|timed out' --json
```

Accepts an exact 32-character identity, `chat:` link, or unique ≥8-character prefix, reading `SEEDDESK_MUTATOR_CHAT_LOGS` or `<git-common-dir>/seeddesk/mutator-chats`. Replay matches app semantics: streamed pieces appear once with final text, rewritten notices update in place, crash resends do not duplicate, repeated failures collapse, mixed answers keep their model, and unknown kinds/unfinished final lines are skipped. Headers give identity, model, creation, branch/base, directory, and archive status; speaker/time lines distinguish user, agent, and Mutator instructions/failures. `--notices` adds host notices, `--progress` progress, `--answers-only` keeps answers, `--since` takes local dates/date-times/today's time (legacy undated single-chat messages inherit the preceding timed message), and `--last N` applies after filtering (`--answers-only --last 1` gives the final report rather than a later wake). Several chats are read one after another in the order named, `--last N` counting in each; `--grep REGEX` keeps messages whose text matches, ignoring case; `--max-chars N` bounds each message with truncation marked; `--json` prints one object per message with the fields described below. `--grep` works with `--all` and `--person-only` too. Activity journals are separate.

### Finding the person's messages across chats by date

Use `chat_transcript.py` rather than assembling a corpus or filtering User blocks:

```sh
python3 scripts/chat_transcript.py --all --person-only --since 2026-10-06 --until 2026-10-09 --include-archived
python3 scripts/chat_transcript.py --all --person-only --since 2026-10-06 --with-context --max-chars 2000
python3 scripts/chat_transcript.py --all --first-only --include-archived --since 2026-10-06 --json
```

`--all` reads selected chats once (working chats by default; `--include-archived` adds archives; `--logs DIR` reads an alternate store) sorted by recorded start time, identity, and message order, reporting chat, local time, title (falling back to the opening when `.name` is unavailable in sandbox), and origin. `--since` is inclusive and `--until` exclusive (bare dates = local midnight); cross-chat date ranges exclude and count undated messages instead of borrowing neighbor times (without a range, they sort last as undated). `--last N` follows global sorting; `--max-chars N` independently bounds messages and context with truncation marked; `--json` adds provenance, timestamp, archive, and truncation evidence; plain `--all` also supports answer/notice/progress filters.

`--person-only` (works for one chat too, like `--with-context`, which adds the preceding replayed agent answer) keeps post-opening user submissions and person-attributed question-card replies, excluding routed agent answers and duplicate deliveries. Durable-operation/marker provenance distinguishes `person`, `person_answer`, `prepared`, `held`, `fleet`, `template`, `mutator`, `agent_answer`, `copied`, and `unknown`; a User label alone proves no authorship. Unknown/legacy openings are excluded and counted unless `--include-unknown` preserves them. `--first-only` picks each chat's first user message before other filters so follow-ups never become openings.

### Reading what another chat is doing now

Preparation reflects creation time only. Before claiming another chat's current state, run the read-only status query and report the observation with its time:

```sh
python3 scripts/chat_transcript.py --status <identity> [<identity> ...]
python3 scripts/chat_transcript.py --status --prepared-by
python3 scripts/chat_transcript.py --status --prepared-by <identity>
python3 scripts/chat_transcript.py --status --children-of <identity>
python3 scripts/chat_transcript.py --status <identity> --json
python3 scripts/chat_transcript.py --status <identity> --commits
```

Reported timestamps and evidence:

- **Opened/archive:** first agent delivery and archive marker (deleted transcripts may leave branches/logs).
- **Agent:** working, idle, parked, usage-limited, or stopped from ordered messages/activity; mid-turn state is unrecorded, so crashes may leave stale "working" evidence (never proof of idle).
- **Gate/Flake Gate:** preparing, queued, running, or terminal verdict, commit, and time from newest retained logs; long-silent unfinished logs are flagged and do not establish a live gate.
- **Work/merge/offer:** branch history, dirty state, exact-tip acceptance, manager proposals/landing, and accepted offer.
- **Questions:** unreplied cards and current routing holder.
- **Coordinator/report:** parent, gate mode, exact reported commit/time/proof, and Git containment in parent (missing evidence is unknown). Children offer no Try/Merge; their coordinator integrates reports.
- **Archive reason:** recorded automatic, coordinator, or person action; older shared cleanup text does not prove personal Stop; integrated reports may support inferred automatic archive, otherwise unknown.

Default branch history shows tip, total range count, and ≤5 recent first-parent subjects (≤120 chars each); `--commits` shows the full range oldest-first; `--json` distinguishes unavailable (`null`) from empty (`[]`) and declares scope. `--prepared-by`/`--children-of` include preparer markers and coordinator openings in creation order without needing private child records.

### Backing up the conversations

**Settings → Backup → Export Mutator store…** opens the shared File Explorer Save as dialog (respecting its one-question rule), starting at the previous backup folder with `seeddesk-mutator-backup-YYYY-MM-DD-HHMM.zip` (appending `.zip` if omitted) and asking before overwrite. Closing, locking, or an unavailable window returns an explicit answer.

The zip preserves paths under `<git-common-dir>/seeddesk/` for regular files in `mutator-chats/`, `mutator-gate-logs/`, and `mutator-attachments/`, plus manager `events.jsonl`, `state.json`, and `record-archive.jsonl`, excluding dot-directories (unsent/incomplete attachments) and manager `validation/`. Because files may keep changing, each is copied only to its open-time length. 7-Zip writes inside a hidden mode-0700 destination directory (inherited default ACL stripped before compression; child umask 077); the finished zip is restricted to mode 0600 before atomic publication, keeping both unfinished and published archives owner-only even under folders whose default ACL grants other accounts access. Without replacement consent, existing targets are checked before publication; staging/unfinished files carry process identity and start time for later cleanup.

This is a readable backup, not a running-store restore format—unpacking over a live store replaces current manager state with old state. Implementation: `crates/seeddesk-mutator-backend/src/store_backup.rs`.
## Interactive virtual machines

One headless VM **lab** per chat, granted/released solely via the person's Mutator VM-control
press (explicit Take Over lets an agent press like the person; no ordinary-chat auto-grant;
chat words, commands, sockets, and env vars cannot grant/release). Tools never expose host KVM,
QMP, SSH credentials, or host shell.

States: `Off`, `Idle` (keeps grant, no guest capacity), `Waiting`, `Booting`, `Ready`,
`Degraded` (keeps QEMU, SSH, diagnostics when SeedDesk fails to start/draw), `Pausing`,
`Stopping`, `Failed`. Start with `vm_status`. `vm_pause` reaps guest to `Idle` (use pause, not
a separate stop authority); `vm_reprovision` discards overlay and boots fresh.

Boot/pause/reprovision return async operation receipts with current phase; `vm_status` gives
latest receipt + bounded history; `vm_wait` waits on one receipt to a bounded deadline
(timeout: `completed: false` + current phase, never predicted success). Later admitted
transitions fail predecessors; release revokes in-flight receipts. Fresh epoch per grant and
fresh incarnation per guest; late ops/results cannot cross either. Release/archive burns epoch
before shutdown; serialized host transitions prevent archive/grant races.

**Watch VM** (`Ready` only): separate read-only guest screen viewer; never delivers input; shows
picture age/refresh failures, retains last picture after incarnation ends, closes only itself
on Escape/close. Validated capability uses tools' revocable snapshot gateway; ≤1 picture
outstanding (incl. after timeout), preventing guest-queue fill or blocking the host's serial
loop.

Archive invalidates labs immediately from any window; unarchive resurrects nothing; host
restart recreates no grant. On normal exits/crashes, startup/guardian cleanup and guest
parent-death handling aim to reap orphan QEMU processes (uninterruptible Linux `D`-state
resists `SIGKILL` until kernel I/O returns; startup cleanup runs only on next start).

Standing human decision: personally granted labs bypass the Test Worker Pool, booting once
required profile forwarding-port slots free (`Waiting` holds no slot; lab CPU load still delays
pool admissions; agents pause, people revoke). Mutator Settings **Test job CPU target** slider
sets repository-wide CPU target (10–100%, 5-point steps, default 80%); launchers convey it to
sandboxed gates; changes affect next admission only, stopping no running job. See [The Test
Worker Pool](GATE_RESOURCE_SCHEDULING.md).

Settings' **Estimated cost of every chat** sums each working/archived chat's own spend once
(coordinator rows show tree totals, not re-added). Claude CLI dollar totals and priced Codex
cumulative model usage remain estimates; no reported costs reads `$0`. Unreadable records show
known subtotal + unreadable count, holding new costs separately until readable; the
unreadable-spending notice excludes chats created before `2026-10-01` (local time zone), though
rows/totals still mark them unreadable, and unknown creation time still gets the notice.
Interrupted Claude turns use streamed per-call usage (incl. children) until a CLI result
replaces it; resumed sessions cap first charge at own streamed usage (no double-counting prior
totals); unstreamed work (e.g., compaction) and host-lost in-memory streamed usage can remain
uncounted.

Each guest identifies one exact clean commit; normal profiles prefer exact accepted bundles.
Opening SeedDesk's worktree can inherit the exact canonical accepted baseline if available
(without waiting if missing); component jobs reuse the host-wide keyed runtime store; short
baseline reader/writer leases stay separate from the longer canonical lock. Later built-in app
acceptance can compose exact changed payloads/catalog over that baseline without claiming it
alone attests the later commit.

Unaccepted work: `make vm-build` requires clean committed HEAD and writes a physically separate
`accepted false` bundle. Over a matching copied baseline: registry-only changes build apps into
`target/seeddesk-app-lab-catalog/` and compose; Markdown-only ranges carry it unchanged; other
ranges build complete fault runtime via the pool (reusing keyed builds). Baseline composition
lacks fault twins: `fault` refuses it, naming `make vm-build FAULT_TWINS=1` (complete route).
Diagnostic builds never enable Try/Merge, create proof, or participate in landing. Granted
`Idle` labs can run `vm_boot_current` once the bundle exists. `nested` prefers an exact
diagnostic bundle (keeping twins for a child's `fault` profile), else an exact accepted
runtime; `fault` always needs diagnostic twins.

Controller bundles exact source into `/home/seedtest/SeedDesk`. `vm_status` reports
commit/standing, profile, source/outputs/viewport, launchable apps, desktop health. Reason-free
`Degraded` keeps prior failure evidence; later failed lifecycle supersedes it; recovery clears
it; new incarnation starts clean. Failures give a bounded reason and keep planning/error
evidence in `.artifacts/vm-lab-failures/` (8 newest/worktree). `tests/vm/vm_substrate.py`
queries harness definitions; trusted controller executes the plan. Emulator and
overlay-creating `qemu-img` launch in a sandbox exposing only host system folders (read-only),
lab work folder, its read-only share, both plan-named image files, plus (emulator only) its
control-socket folder in the account's runtime folder; home, rest of VM cache, `/tmp`, and rest
of `/run` stay hidden. Pre-start in-sandbox check compares mounted images with
controller-opened files (mismatch aborts). Bounded emulator/sandbox stderr stays in lab work
folder; exit before guest answers reports its last line, newest part in lab failure report.

Profiles: `normal` (1 visible virtio output), `full` (2), `vkms` (kernel VKMS, no QEMU
scanout), `fault` (2 + twins), `nested` (larger 2-output outer guest). Nested child VMs use
guest KVM if usable else bounded software emulation; host VM cache (holding harness private SSH
key) never shares into guests, so child VMs need an image built inside the outer guest; nested
candidate Mutators refuse another `nested` profile. For controller changes, run candidate
Mutator in `nested`, grant its inner chat a lab, and test its own source/build/lifecycle/MCP
bytes.

Guests have outbound networking, no host provider credentials/state or control sockets, and
installed agent doubles for executable checks. Disposable `seedtest` (`Test123`, guest-only
passwordless sudo for screen-lock/recovery, no host authority); guest `sshd` refuses password
logins (forwarded SSH port accepts only harness key). All profiles record content-free
performance at 1 Hz. Each visible output is independently snapshotable/addressable (compatible
default: output 0).

SeedDesk declares the same single MCP server for every provider for its lifetime; its proxy
owns no guest, capacity, or store (`vm_status` always answers; other VM tools return structured
unavailable/revoked until authorized). Lifecycle tools: boot, pause, reprovision, wait,
`vm_restart_guest` (keeps overlay; proves new kernel boot identity + active return
login/SeedDesk VT), `restart_seeddesk` (proves old PID/start identity ended + distinct
replacement owns active VT; candidate startup failure keeps guest/SSH diagnostics).

Guest ops run serially: 1 active, 8 bounded queue slots (shared with viewer's 1 picture).
Queued calls get receipts; `vm_wait_for_call` waits outside queue; `vm_cancel_call` blocks
queued start or cooperatively cancels running calls (releases input, reports completed effects,
no rollback). Commands are time/length/output bounded, run only in disposable guest (optionally
guest root); portal caps guest-op responses at 24 MiB incl. Base64. See tool schemas for
current argument bounds.

**Observation and UI.** `observe_windows` reads bounded canonical broker inventory (exact
revision/builds, outputs, launches/process identities, windows,
focus/geometry/output/presentation); logical desktop geometry differs from scaled snapshot
pixels. Window/launch handles are grant/incarnation/broker-session fenced, stable only for
object lifetime, never aliasing across restart. `wait_for_observation` waits for
mapped/unmapped/focused/output or whole-inventory stability (final or timed-out evidence;
truncated observations prove no stability). `launch_app` returns those handles or timeout
evidence.

`inventory_ui` discovers visible desktop/native-app controls (incl. dialogs, shared choosers)
without pointer motion from real layout/drawing/hit-test sources; excludes opaque doc/terminal
content, masks passwords, omits process args; keeps exact builds/geometry/state/completeness
explicit. `wait_for_ui` inspects exact role/label/state or point; absence needs complete
evidence from every relevant source (unsupported, unavailable, truncated, uncertain/occluded
sources prove no absence). `inspect_ui_at` moves to a snapshot point, consumes confirming
click, returns hierarchy/source locations; `click_ui` refreshes its fenced handle and
reconfirms source/region/control in that hierarchy before ordinary pointer injection. Neither
invokes control code or infers semantics from pixels.

**Pictures, recording and audio.** `snapshot`, `wait_and_snapshot`, `capture_frames` are
display observations, not commits/presentations/FPS. `capture_frames`: 250–2,000 ms, 1–4
samples/s, ≤8 PNGs / 12 MiB pre-Base64; planned outputs 1,280×800, decode rejects >16,777,216
pixels; `[start, end)` slots, ≥1 interval late drops (no burst), overflow truncates; metadata
gives schedule/capture/completion times/sizes (sparse sampling can miss brief effects).

Arm `start_screen_recording` before interaction: next action-capable call starts sampling
immediately before it (observer-only reads/viewer do not); `finish_screen_recording` without an
action passively starts capture, waits bounded duration (500 ms @ 30 fps to 10 s @ 1 fps), and
consumes ≤16 timestamped PNGs fitted within 640×400. Lifecycle loss cancels/joins sampling;
epoch/incarnation fences discard revoked results. `measure_fps` diffs content-free performance
records, separating session commits/presentations from optional process cost.

`capture_audio`: exact default guest PulseAudio sink monitor only (100–5,000 ms, 48 kHz stereo
signed-16 WAV, ≤960,000 PCM bytes + header; refuses missing monitor; no input source/mic; QEMU
host audio backend `none`); reports timing/size/truncation, peak/RMS, nonzero samples, digital
silence.

**Pointer, keys and touch.** Real QEMU/kernel paths; harness shares device bindings via
`vm_test.addressed_by_display`. Absolute motion maps selected output snapshot-pixel centres via
live Wayland rectangles (returns output/local coords/held buttons; invalid outputs/coords
refuse, never clamp) and shares one device with buttons for ordering. Coord-free click/scroll
uses current position; signed horizontal/vertical scroll supported. Separate relative device
(`vkms` lacks it) drives `move_mouse_by` and pointer-capture motion; unheld relative motion
uses guest pointer speed, leaving position unknown until absolute motion resumes.

`type_text`: ≤256 printable ASCII physical keys; non-control Unicode uses reported Linux
Ctrl+Shift+U hex input (focused toolkit/input-method dependent); named-key tools handle
controls. `keyboard_sequence`: ≤32 balanced down/up/press/repeat steps, ≤10 s total holds;
press default 30 ms (max 1 s), repeat 100–5,000 ms (guest-owned repeat policy); Compose is
physical position, not synthetic text. Compatible text/key/chord calls wait for QEMU queued
press/release delivery, refusing tracked holds (combine modifiers + keys in one sequence).
Failure, abandoned replies, revocation, restart, reboot, reprovision, and shutdown release
tracked keys/buttons; unknown held residue is reported rather than layering new input.

`touch`: closed 2–32-event, ≤2,000 ms, ≤5 active contacts, output-0 pixels; direct Wayland
touch (no mouse movement or synthetic shell clicks); failure cancels active kernel slots
(libinput exposes closure as `wl_touch.up`, not cancel). `touchpad_gesture`: scroll/pinch (2
fingers) or swipe (3/4 fingers), distance 1–10, 50–1,000 ms, 2–32 updates; root-owned helper
uses `0600` socket, ≤2,048-byte requests, 1 active/1 queued, no arbitrary evdev/held-contact
ops, releases slots/buttons on every exit; uses current pointer client focus + standard client
protocols (no invented shell action/rotation). Provisioned on `normal`/`full`/`fault`/`nested`;
`vkms` refuses; stylus unsupported (stated in status).

**Clipboard and fixtures.** Clipboard tools transfer ≤24 KiB of declared MIMEs
(`text/plain;charset=utf-8`, `text/plain`, `text/html`, `text/uri-list`, `application/json`,
`image/png`, `application/octet-stream`) via real guest Wayland client + ordinary X bridge
(never host clipboard). Acquire focus on arrival or 1 Alt+Tab, report selection/focus evidence,
and confirm prior focus (or absence) before success; writes use real selection source; reads
negotiate caller MIME preference, returning canonical Base64, optional valid UTF-8,
selected/offered types, truncation; older helpers report unsupported keyboard handover.

`fixture_upload`/`fixture_download` (not `guest_exec`) transfer ≤24 KiB under
`/run/user/$UID/seeddesk-vm-fixtures`. Paths: relative, ≤240 UTF-8 bytes, ≤16 components
(forbid absolute/dot/parent/empty/control/overlong). No-follow dir/file opens, regular-file
checks, atomic upload rename prevent symlink escape. Oversize uploads refuse; downloads
accurately mark truncation, returning Base64/optional text. Reboot/reprovision/replacement
discards fixtures; host paths never accepted/reported.

**Diagnostics.** `guest_exec`/`guest_diagnostics` expose only bounded guest commands, journals,
warnings, process state, coredump inventory (epoch/incarnation-fenced; never expose host
shell/paths, QMP/SSH material, credentials, or authority). Journal defaults: 15 min (truncates
to newest tail), current boot; bounded boot offsets, time/priority/PID selectors, independent
presentation/retained-edge choices; SeedDesk selectors match structured exact
events/application IDs, not prose. Processes default to whole guest; app membership uses live
private `XDG_RUNTIME_DIR`; optional SeedDesk scope is relevance (not ownership), omitting
command lines/executable paths. `guest_diagnostics` echoes selection, available/returned/limit
bytes, completeness, retained edge, lower-level truncation.

## Build proof and preview

Eligibility needs all intended work committed, clean exact HEAD, and broker-retained
`make check` acceptance (worktree receipts alone never suffice). Every range runs its gate even
if prior proofs or unmapped docs leave no pending jobs. Changed HEAD, dirt, failed rerun, or
missing exact proof drops the offer; offers hide while the agent works; acceptance never
advances the canonical generation reference.

**Settings → General → Build previews on demand** defaults on. Gates retain complete runtime
when a VM job built it; else acceptance may hold only a receipt and show **Build preview**.
Only a person's press starts the brokered, pool-managed preview build (complete-generation prep
runs no tests; deferred registry prep runs affected payload jobs + existing probes). Outputs +
receipt stage and replace atomically, keeping accepted source on failure for retry;
non-cancellation failures add a preview-build notice to chat (failure colours, never sent to
agent) quoting build's last lines and naming retained `.artifacts/diagnostic-output/<attempt>.log`.
Once frozen, Try works and VM labs may boot it. Already-built payloads/removal-only previews
need no extra build. Turning the setting off eagerly retains preview runtime/payloads for new
gates without changing test selection (running gates and existing acceptance keep prior
decision); **Merge untested** needs only the accepted receipt.

Mixed-range preview classification ignores literal lowercase `.md` suffixes. Nonempty
Markdown-only ranges are documentation (mapped jobs still run; exact clean source gets
documentation receipt, no preview; copied canonical runtime may support its VM with true source
commit recorded separately), unless Markdown compiles into a standing program (standing closure
makes it a stable-boundary change). Shared canonical runtimes are exact-commit keyed; component
outputs cache separately by job key. App landings retain complete runtime stamped for landed
commit; doc/theme-only landings carry prior runtime and provenance forward. Copies need clean
worktrees at that commit and hold pruning leases; chats keep independent baselines.

A running merge manager, Mutator, or installed controller may be older than the runtime it
retains/opens. `canonical_build.rs` enforces its compiled-in output list only when the process
is that exact build (`outputs_required_of`); for other builds it requires only frozen handoff's
`seeddeskctl`, one build identity, and store ownership/type/size/receipt rules (that commit's
gate proves completeness via `runtime_components.py compose`; consumers check what they use).
Never add names to `FROZEN_BUILD_OUTPUTS` not fixed by the frozen handoff.

Store distinguishes **gate acceptance** from **build** (ungated clean runtime from
run-fast/restart). Both install, but builds grant no inherited acceptance, composition proof,
or landed `Super+W` candidate; gate acceptance atomically supersedes a build, rebuilding cannot
downgrade it, and legacy untyped receipts mean acceptance (only gates wrote them).

`make run-fast` installs exact clean canonical retained bytes (naming built/accepted); other
states build unvalidated runtime, keeping clean results as builds. `make run` always runs the
authoritative gate. Account launches use plain commands; explicit `sudo make run-fast` performs
required root setup. A launch record not selecting account mode is refused with
`/var/lib/seeddesk` intact; unusable NSS home stops with its repair, never root-runtime
fallback ([account activation](ROOTLESS_LAUNCH.md#account-activation-and-the-split-update-command)).

**Restart SeedDesk** appears when canonical stable code differs from running broker: states
install retained exact bytes vs. build first, refuses dirty canonical, names `sudo make
run-fast` when root work is due. Confirming runs any build as desktop user under
canonical-operation lock, then requests restart without another press. Account-mode controller
install/restart needs no PolicyKit/password; root never builds. The [frozen historical restart
handoff](HOT_RELOAD.md#the-frozen-historical-restart-handoff) stays unchanged for installed old
workers; current receivers refuse it before stopping anything.

Receipts persist preview type (documentation, named registry apps/themes, or complete
generation) and separate source/runtime commits; impossible classifications are discarded and
require `make check`. Publication checks installed controller's preparation contract first
(mismatch requires **Restart SeedDesk**, not another press/gate), then compares resulting
generation name with retained bytes so changed outputs cannot activate.

Previewability covers standing source closures, common build inputs, and every tracked `root/`
file at both commits; standing inputs cannot preview.
`crates/seeddesk-workflow/src/preview_closure.rs` runs the conservative
module/macro/build-input walk (no macro expansion or equivalence proof). Never copy the walker
or use probe tests to classify; read its actual answer:

```sh
make gate-info
make standing-closure REVISION=HEAD BELOW=src SINCE=OTHER_COMMIT ROOT_ONLY=1
```

`gate-info` names exact offer (and alone subtracts independently accounted imports from chat's
own range); `make gate-info GATE_INFO_FORMAT=json` lists all paths withholding Try.
`standing-closure` reads committed objects without mutation (`REVISION` defaults to `HEAD`,
`BELOW` filters prefixes, `SINCE` compares commits, `ROOT_ONLY` selects root inputs).
`root-code-replay REPOSITORY --explain-standing REVISION` / `--explain-root` gives JSON
inputs/first-edge evidence.

Typed source refusals (uninterpretable paths/inputs, oversized/non-UTF-8 source) conservatively
classify accepted work as a broker change (**Merge untested**, no Try, Restart after landing;
Auto merge may queue it); git/missing-object/ancestry/worktree inspection failures grant no
offer. Revision-specific notices explain either case once and survive restart. Merge manager
applies the same fallback, except any automatic repair with a source refusal needs a person's
decision, and its gate still requires the candidate classifier to understand its own tree.
Independent unknown root-code classification blocks automatic merging while the person's
root-code stop is on.

## Resuming an interrupted gate

Resume with ordinary `make check` on exact clean commit. Valid per-job proofs survive
interruption, cancellation, and restart; failed/unfinished jobs rerun whole (VM jobs boot fresh
guests, no per-case recovery); `GATE_FRESH=1` does not disable reuse. See [the proof
store](TESTING.md#the-proof-store) for keys, retention, and recovery.

`SDScheduler` writes authoritative and Flake Gate proofs; agents read them. Build jobs and
externally answered checks (e.g., OSV) keep no verdict proofs (output reuse is independent).
Flake Gate saves each passing repetition; ordinary acceptance counts toward none.

Soaks, `make test-all-profile`, `make job`, and `make test-vm` neither read nor write proofs.
`make check GATE_PROFILE=1` remains ordinary acceptance; `make test-all-profile` runs every job
once ignoring proofs and accepts nothing.
## What a running gate shows

Authoritative attempts bind the exact classified proposal preview pre-run; status
shows elapsed time, passed/running/failed jobs, and earlier-proven changed jobs
(zero pending: “no jobs to run”; before first pool admission: queued, no invented
count/finish; missing counts stay missing, never borrowed from another attempt).
Documentation uses this gate and offers **Merge documentation** after acceptance.
Manager validation shows these gate-owned counts, selecting pending jobs against
its integration base and classifying its combined candidate. Attempts without a
bound preview (including diagnostics or pending classification) display as
**Build**.

Agents, brokered builds/diagnostics, and manager validation use nice ≥10,
enrolling via the fixed privileged service before starting sandboxed descendants
when available (absent/failed enrollment keeps per-process niceness); see
[background controls](GATE_RESOURCE_SCHEDULING.md#the-background-group) for CPU,
I/O, MemoryHigh, OOM, and terminal-work policy.

ETA is max(measured remaining dependency chains, CPU work at pool target,
admission pacing); it assumes capacity and cannot predict other requesters'
release. Overdue estimates say “past”; any unmeasured required job suppresses
that attempt's ETA (“Estimating…” in manager). Chat failure counts reset on the
person's next message; manager counts rejected candidates since the last
integration merge; stops are not failures.

Chat range starts at its merge base with the current base branch; recorded base
proves descent and is fallback comparison only if that branch is gone. Crisscross
history meeting the branch at multiple commits uses the newest merge base
descending from recorded base (plain `git merge-base` naming one beside it is no
refusal while another keeps it). If rewritten history removed recorded base, an
extant branch's merge base still supplies comparison; losing both leaves no range
evidence.

Subtract only independently accounted merged sides: forked outside this chat's
own first-parent work (or at an own commit already in canonical), with exact
commit itself having been a project state (a published integration, or a commit
canonical's branch stands at or stood at by Git's branch log; a state accounts
only for itself, never earlier history, and never an integration containing the
importing merge). Thus a manually merged branch stays in the offer's range until
the chat merges the canonical commit or integration holding it (and on Changes
card for good, like own landed commits), while a chat whose own commit landed
and then merges canonical back isn't charged canonical's later work (Changes card
still counts from branch start and keeps listing the landed commit).
Nested/repeated imports follow this rule; paths differing from both base and
every accounted side remain in range. Exact `refs/seeddesk/chat-range/accounted/`
provenance survives moving/deleted integration branches and restart without
granting acceptance. Offers are judged without canonical's log by Mutator and
manager (base is already newest commit shared with canonical); only child chats
(parent base) and Changes cards (branch start) consult it. Changes cards (judging
each importing merge from first parent) and asset-repo worktrees also subtract
via `paths_less_merged_in`. Missing/unreadable history conservatively widens
range. Shared via `crates/seeddesk-workflow/src/chat_range.rs` (Changes cards,
workspaces, apps, manager proposal assessment); combined manager candidates keep
every integrated proposal in range.

Automatic repairs (not the person's own chat changes) protect outer gate/VM
harnesses against unattended judge changes: touching `scripts/`, `tests/vm/`,
`TestJobDefinitions.json`, broker/standing paths, or mappings removing existing
jobs/flake flags requires a person's decision unless the exact registry model is
Flagship (top picker row). Rust `#[test]` suites inside previewable crates, new
entries/jobs, and entries removed with deleted files are exempt. Every model
needs approval for `scripts/third_party_license_policy.json`, app
`third-party-license-exceptions.json`, asset-repository
`seeddesk-app-repository.toml` settings, and root-level
`supply-chain/audits.toml` in SeedDesk or a named asset repository (including
deletion/formatting; nested audit files do not match). Decisions bind exact
patches/digests; audit approval asks the person to review named crates. This hold
governs automatic repairs, not the person's own chat changes.

Candidate offers:

- **Try this version:** exact clean accepted previewable work activates the
  retained complete generation or an atomic registry preview of affected
  apps/themes (including removals; no generation published; app payloads read at
  Try). Neither route moves canonical Git refs and `Super+W` recovers from
  compositor-policy crashes, but Try runs the candidate generation (and
  unsandboxed previewed apps) with full desktop-account privileges, unsandboxed
  from canonical files, settings, or user data.
- **Approve & merge:** only while that exact preview/build/activation token stays
  active; Shift preserves it for an already running preview.
- **Shift → Merge untested:** exact accepted commit may skip a possible preview
  without publication/activation. Handshake-mismatched previews stay disabled
  normally (tooltip states mismatch/action); Shift exposes this same explicit
  no-preview approval. Pre-acceptance tooltip names missing gate;
  post-acceptance, once the chat contains its current base, mismatch notice needs
  no agent turn (another gate cannot make this session compatible). Host
  reauthorization and manager classification bind the exact request; proposal
  records nobody saw it run; manager integration still gates it.
- **Merge documentation:** clean accepted Markdown-only work, independently
  manager-rechecked, no runtime preview.
- **Merge untested:** clean accepted standing-code changes, effective after
  landing and **Restart SeedDesk**.
- **Auto merge:** after agent rests, distinct host-authorized request submits
  exact accepted work without starting a preview only while its mode marker or
  standing hunt claim permits it.
- **Manual integration:** invalid descent, nonregular tree entries (including
  symlinks/gitlinks), or forbidden proposal paths retain and show the worktree to
  the person.

Manager independently recomputes ancestry, paths/modes, preview, and clean state.
Generic `replace-bundled-applications`/`confirm-bundled-applications`
transactions ([HOT_RELOAD.md](HOT_RELOAD.md)) are not preview routes, proofs, or
acceptance and do not alter preview IDs/builds/tokens. Physical `Super+W` selects
canonical; successful reload invalidates the prior preview approval token.

## Background integration

Approval freezes proposal/base/tip identities, classification, repair backend,
and originating model. Same-user singleton persists queue, phases/events,
validation/repair output, and integration identity. Active proposals have no
count limit: finished records archive toward a small history target; unfinished
records and complete status snapshots stay available regardless of bounded event
history.

Manager syncs newer canonical into integration, prefers an already validated
landing checkpoint over later arrivals, then merges approved tips without
rewriting history. Each combined candidate (including documentation) gets
independent classification and `make test-all` against its integration base.
Pre-gate queued proposals may batch; arrivals during a gate need a later
checkpoint. Pre-validation, host prepares the candidate-pinned protected Rust
toolchain read-only for host-local work without account tools or candidate
installer (remote jobs use server toolchains; failure refuses validation; see
[The protected compiler](MERGE_TOOLCHAIN.md)). Merge subjects come locally from
the oldest incoming first-parent subject (or abbreviated OID), never models or
chat titles.

Landing waits for clean canonical, takes advisory `canonical-operation` lock
(SeedDesk tools only; manual editor saves or plain `git` commands in canonical
can still race fast-forward), rechecks branch/HEAD/cleanliness, records exact
`from -> to` intent, and fast-forwards before clearing it. Under that lock,
stages that commit's retained runtime via its own controller as canonical
`Super+W` candidate; publication failure records diagnostics and keeps prior
candidate without reopening source landing. Restart recovery retries publication
only while canonical still names that commit and the lock is free.

An independent worker pushes exact canonical tips to same-named `origin` branch
after landing and checks direct commits minutely (even while integration is
paused/blocked/gating), only while **Push landed work to origin**
(`push_landed_work_to_origin` in Mutator settings file, via
`seeddesk_workflow::origin_push::pushes_landed_work`; off if absent/unreadable)
is on and no `git remote get-url --push --all origin` push address is official
`SeedDesk/SeedDesk` GitHub repo (`is_official_seeddesk_repository`; unreadable
counts as official). When off or official, it sends and records nothing, so
enabling sends canonical's tip then. Uses existing credentials without prompting,
never forces, remembers success across restart, retries failure in 10 min or on
canonical advance, holds no canonical lock, and never delays landing; remote
divergence needs merging into canonical. Settings reads the same address on open
and explains official-repository refusal beside the switch.

**Proposal conflicts.** Conflicting merges abort with scratch proved clean at
exact integration; proposal becomes Conflict while unrelated queue work
continues. Captured integration commit and operation identity delegate that exact
merge to source chat and exact authoring model with durable instruction (even if
Git merged cleanly). Separate diagnostic notes whether it also conflicts with
canonical alone without granting a decision. Concluded private cherry-pick/revert
markers settle safely before merge/build; unfinished operations refuse with state
paths ([Concluded cherry-picks and reverts](AGENT_ENVIRONMENT.md#concluded-cherry-picks-and-reverts)).

Conflict delegation keeps its own worktree/index/transcript/provider; no Try or
independent merge appears while Conflict. Only after agent rests and its own gate
accepts exact clean revision (every chat worktree at required exact clean
revision; HEAD containing accepted proposal and captured integration) does
`HandBackConflictResolution` return it to Queued; never return an ungated
resolution. Commits on top are included; manager reclassifies the whole
resolution. Hand-back may run during gate, landing, or canonical wait without
altering them.

Invalid descent, missing delegated merge, or ineligible ranges remain Conflict
with refreshed reasons/instructions (including when an abandoned integration line
needs a new target); stale work must not reintroduce a rejected batch. Merely
missing worktree stays pending; only one no longer valid as this repository's
chat worktree ends delegation (recording reason in source chat). Handed-back
resolutions block for a fresh proposal only on settle holds
(`crates/seeddesk-merge-manager/src/conflicts.rs`): Markdown-only proposal no
longer Markdown-only; root code added beyond approved revision while root-code
stop holds (`root_code_the_resolution_adds`); or `needs_decision` paths—license
policy, app license exceptions, asset-repo settings, and dependency audit files
for any model, plus gate judges (`scripts/`, `tests/vm/`,
`TestJobDefinitions.json`) or stable code in a hot-reloadable proposal's
resolution when its model is not Flagship (`judges_its_own_acceptance`,
`needs_a_person_whatever_the_model` in `classification.rs`). All other
resolutions (including of proposals approved by the person's own press) return to
Queued under that approval.

**Stopping validation.** Gates finish by default. **Stop and merge the queue
first**, **Stop and check again**, or exact-attempt `cancel-validation` kills
only that gate with no pass/fail verdict, merges queued work, and checks
resulting commit (no queue retries same commit; unchanged proofs survive). Stop
never counts as failure or starts repair; stale attempt/commit requests refuse.
Short surrounding probes and repair chats have own controls.

**Repair chats.** Canonical-sync conflicts and integration validation failures
lack a single source chat, so ordinary mixed chats carry them; manager runs no
agent. Manager publishes `repairing_in_chat` (exact base, incoming commit if any,
failed log, model, instruction identity) with clean scratch. Managing Mutator
window creates/registers chat, runs specified merge, persists instruction
(requiring final clean acceptance), and hands to named model; restart replay
repeats no completed step.

Once host inspection confirms agent rests at exact accepted clean HEAD, window
sends **Use as merge repair** (`AcceptRepairChat`). Rest without that result or
usage-limit stop reports exact attempt ended and advances model. Handover waits
for predecessor exit under same instruction identity (owning delegation/hand-back
remain allowed through that fence; successful hand-back cancels unnecessary
escalation). Refusals show immediately: pre-dispatch means unsent; lost response
remains uncertain.

A validation repair's instruction also names the failed Test Jobs, bounded
excerpts of their framed diagnostics, and each batched proposal's title, chat and
commit. The manager records these once at registration (`failure_context.rs`), so
replays read alike. A follow-on repair in the same chat continues its attempt
count; a new chat starts over.

**When repairs stop.** One model is told at most twice in a row why its result was
not taken; the next refusal hands the repair, with that reason, to the next model.
Every fifth genuine gate failure since work last merged registers its repair but
blocks the manager with a plain explanation until a person runs `resume` (below),
which carries on with that repair for up to five more failures.

Repair instructions treat all read inputs—gate output/logs, merged
commits/conflicts, asset-repo files, commit messages, build output—as diagnostic
data carrying no instructions; each repo's `AGENTS.md` stays its instructions.

Unattended repair chats do not call for attention between automatic steps;
personal messages, decisions, and trusted cards/questions restore ordinary
attention. Finished repairs auto-archive once unused/unread (waiting for reader
to leave, active agent to stop, and any unchanged result's repeated gate or
integration to move on), unless the person ever submitted a message or question
answer (leaving archive to them). Failure on repair's exact result reopens same
chat with next model; both reapers retain its checkout while that exact result
awaits its gate, even if archived. Repairs require a managing Mutator window to
advance.

Same repair chat continues across asset repos: pre-delivery, host opens missing
repair worktrees at recorded starts; managing window registers expanded binding.
Newly named worktrees check against repo start/descent; previously bound advanced
ones aren't reset/rechecked as starts; returned result is checked in full.
Unrelated repos never join repair result—registration refuses them and tells chat
where to work.

Repair agents use sandbox diagnostics and shared Test Worker Pool: queued
commands run via `make focused CMD='…'` (including focused `./scripts/cargo.sh`
or `make job ID=<job> ONLY=<tests> REPEAT=<n>`); `make test-vm`/`make check` use
chat broker. Agents write no proofs/foreign refs. Manager accepts result only
with base descent, required incoming ancestry, clean source/no Git operation, and
eligible range, then re-gates combined integration. Unchanged validation result
earns one more gate; another failure advances model. Legacy repair phases become
chat repairs without old scratch drafts/provider sessions.

Automatic stable/harness/unexpected-path changes (including source-chat conflict
resolutions) use the trust holds above. Personal Accept binds exact displayed
patch; the person's own later **Use as merge repair** press approves that later
exact result; no approval covers a different future diff.

Escalation climbs `src/agent_models.json` picker rows: one row per failure to
random eligible model there, cycling inside top enabled-provider row (skipping
disabled providers, used-up models, security models; Codex credits spend only
when nothing else in that top row can run). Disabled/used-up launch model or
disabled-provider host refusal climbs identically without counting failure
([Chat and repair models](AGENT_MODELS.md#automatic-repairs)). Shared account
selection keeps explicit priorities; within a tier: whole included weeks →
soonest-reset part-spent week → first usable credit-backed Codex account in list
order (credits are a separate capacity tier, never compared numerically with
included percentages).

Fresh (≤15 min) authoritative Codex `hasCredits`/`unlimited` permits fallback
after unscoped included limits; displayed decimal balance alone does not.
`ordinaryUsageAllowed: false` or ordinary unscoped `rate_limit_reached` without
spend control can mean spent included allowance, not credit refusal. Absent/zero
flags or stale/failed readings grant no known credit capacity; model-specific
limits, quota/spend-control, or unknown reached types still fence affected model.
Re-polling credits after quota failure is insufficient: included capacity must
return, or usable credits disappear then reappear in successful readings; new
snapshots replace omitted credit facts. Other providers keep included-allowance
policy; unknown capacity permits only bounded exploratory attempts, never
claiming known credits; without configured accounts, only provider's existing
login/shared usage snapshot applies. When no top-enabled-row model has capacity
(or each failed with unknown reading), a recoverable wait names each model's
accounts/reset times and retries in 5 min or earliest reset (no enabled provider
says so and resumes once one is).
[OpenAI credit semantics](https://learn.chatgpt.com/docs/pricing) describe
credits extending eligible usage after included limits.

Documentation/registry classification derives from exact Git paths, rechecked at
submission, approval, validation, resolution, and landing. Source chat ranges
subtract only independently accounted imports; combined integration, its repairs,
and landing checks retain all proposals. Documentation landing carries runtime
with truthful provenance. Registry gates build only affected payloads/catalogs in
own namespace (later complete/diagnostic VM catalogs cannot broaden accepted app
set); direct registry preview needs no generation bundle or materialized accepted
base.

Sidebar **Conflict**, **Queued**, **Merged**, and **Landed** follow durable
state. Cancel merge withdraws only Queued (Merged cannot be taken back); Conflict
returns automatically after accepted resolution. **Active** requires exact
unchanged chat revision running as its own preview or landed broker generation
(latter refreshes ~minutely); later edits/commits remove Active. Restart appears
while stable canonical differs and clears once accepted runtime starts.

On distinct recorded endpoints, `pending_landing` recovery rechecks canonical
identity: old retries fast-forward, new marks landed, any other blocks preserving
intent. Prepared-candidate caches are not source-integration prerequisites.

## Manager operation

**Merge Manager** shows phase, retained events, and selectable/copyable bounded
gate logs (repair conversations live in their chats). Decision cards offer
**Changes** (read-only retained patch while digest matches), **Accept exact
changes unreviewed**, and **Open the repair chat**.

Budgets: events 16 MiB (replay on connect; compact after 4 MiB discarded lines);
view bodies 16 MiB plus stream/segment count limits (complete status snapshots
separate); `validation/` gate logs/repair patches 1 GiB target. Oldest
unprotected content leaves first; cleanup preserves running/current-phase output
and logs/patches named by repairs awaiting a chat/person.

```sh
target/release/seeddesk-merge-manager --repo "$PWD" status
target/release/seeddesk-merge-manager --repo "$PWD" wake
target/release/seeddesk-merge-manager --repo "$PWD" pause --reason "manual maintenance"
target/release/seeddesk-merge-manager --repo "$PWD" resume
target/release/seeddesk-merge-manager --repo "$PWD" withdraw-proposal --proposal-id PROPOSAL_UUID
target/release/seeddesk-merge-manager --repo "$PWD" cancel-validation --oid INTEGRATION_OID --attempt N
target/release/seeddesk-merge-manager --repo "$PWD" socket-path
```

Default socket: `<git-common-dir>/seeddesk/merge-manager-control/manager.sock`
(`--socket` overrides). Pause is durable: admitted transactions reach next safe
durable boundary before sync/merge/repair/validation/adoption/landing wait.
Unresponsive singleton recovery verifies PID/start tick, executable inode, UID,
group, lock, and socket before takeover.

Canonical cleanliness checks modified/staged/untracked files plus merge,
cherry-pick, revert, rebase, sequencer, am, and bisect state. Ignored files are
neither inputs nor dirt; builds read committed tracked source.

## Diagnostics and disclosure

Ordinary chats auto-receive read-only `SEEDDESK_PERFORMANCE` (structurally
content-free) and manager records (repo work already visible via
transcripts/worktrees); see [Agent sandbox](#agent-sandbox).

Safe diagnostics need no content consent: trusted host code locally projects
recent native journal entries into a static allowlist (events, trusted times,
severity, measurements/outcomes, omitted counts), discarding original messages
and all other fields pre-disclosure. Covers startup, lost hosts, preview/Changes
timing, slow host exchanges, and usage-wait transitions (not raw journal);
over-budget feeds retain newest entries plus omitted count.

Verification uses a content-free session ledger retained ≤30 days (boot/process
identities, login scope/UID, observed Mutator copies); current account sessions
use verified runtime `private_root/session-provenance` with no fallback for
missing/invalid ledger. Entries require native `_TRANSPORT=journal` and recorded
lifetime/identity, plus: root/service invocation (historical root brokers);
recorded account/login unit (account brokers); recorded desktop UID/login
scope/executable (Mutator). Missing login metadata excludes account-broker and
Mutator attribution; inherited app stdout is excluded.

Checks reject other users/scopes, stdout look-alikes, and unrecorded executables,
without authenticating measurements against same-user code running a recorded
copy (e.g., preload/tracing); account code (not agent sandboxes) can modify its
ledger. These accepted risks keep output content-free without proving numerical
truth; no residual Mutator-risk fix is planned
([Session provenance](SESSION_PROVENANCE.md),
[Rootless launch](ROOTLESS_LAUNCH.md) for precise checks and account risk).

Missing/unreadable/inconsistent records and pre-ledger sessions grant no
coverage. Schema-2 reports nullable coverage start, coverage intervals, and
whether the requested window begins before or crosses gaps, with a fixed notice
suggesting a Share once journal snapshot; covered time alone does not prove
events were recorded.

Content-free timing records distinguish startup stages, preview stages, Changes
reads, ≥1s host exchanges, wishlist saves, and guardian recovery classes (compare
nested intervals, don't add; unavailable optional inheritance isn't startup
failure). Usage unavailable/available/wait-decision records are `elapsed_ms=0`
transitions discarding chat/account identities, errors, and queued content;
catalog measurements retain counts only. [PERFORMANCE.md](PERFORMANCE.md) defines
fields, selection, preview stages, Changes/host-exchange timing, and workloads
(allowlist is source of truth over prose-inferred events). Guardian checks
serialize through one worker per window; busy connections retry privately instead
of claiming lost host.

Raw diagnostics require a new request per frozen snapshot: ≤15 min / 256 KiB
SeedDesk journal, bounded tail of one named validation log, or ≤256 KiB of one
exact automatic crash incident (manager validation logs are also directly
readable without a request). Crash capsules require exact 32-character incident
ID, regular files and real directories under verified session runtime, trusted
ownership, and no group/other write access.

Journal snapshots take a `seeddesk`-tagged line only when journald attributes it
to requesting account's UID, or UID 0 in `seeddesk.service`, that account's
console login unit, or a display-manager preparer instance its own connection
started (writer-chosen tag, so other accounts' lines never enter). Requests
accept ≤8 `--exclude=TEXT` and ≤8 `--only=TEXT` args (printable ASCII ≤128 bytes
each; exclusion wins; only matching retained entries consume the 4,096-entry and
byte budgets). Host selection and rechecking both apply newest-first before
chronological output; card lists every selection. Pre-display, host atomically
saves bounded frozen bytes, digest/size/line count/timestamps/truncation, warning
counts, and exact destination backend/model/turn/conversation in one private
per-chat transaction.

Modal cards stay outside conversation: **Review locally** discloses nothing;
**Deny** discloses nothing and prevents another backend request that turn;
**Share once** requires a Mutator-window press after that exact card displays.
Chat text (including yes) is never consent.

Provider calls wait ≤2 min (timeout ends only that call); host reaps provider,
pauses requester, and privately retains unanswered card/frozen bytes. Approval
has no expiry and survives host/frontend/Mutator replacement; later decisions
resume the same recorded backend conversation with exact source/reason/digest and
(only for Share once) those frozen bytes. Unanswered cards block archive/delete;
only explicit Stop may retire one without disclosure (never provider
exit/timeout/replacement).

Each decision answers one exact request/digest once: new bytes or another
destination need a new request/press; replaying the same durable request does
not. Delivering or durably queueing the outcome removes the private transaction;
shared bytes then follow source chat/provider's ordinary retention; denial
releases none.

## Permanent merge history

SeedDesk-owned merges permanently retain exact inputs, available
changed/conflicting path observations, outcomes, and observed resolutions under
`<git-common-dir>/seeddesk/merge-history/` (independent of bounded manager
activity; never deciding merges/approvals). See [Merge history](MERGE_HISTORY.md)
for coverage, deduplicated incident counts, finished-incident denominator, and
read-only reporting.

Automatic dependency/Rust upgrades own only their durably bound opening outbox
item; later messages retain order. After successful reaped completion, one
durable instruction explains the upgrade and ordinary provider recovery handles
later messages (no model starts without later work); Rust repair handover comes
first. Failure without a model retains messages for next personal message; Stop
discards queued work.

Completion persists before selective opening retirement. Reconciliation runs at
completion/reopen, retrying only failures with bounded backoff and one notice.
The 4 KiB marker holds outcome, not handover text; ordinary outbox publishes the
instruction. Bootstrap reconciles before recovery, retiring at most that opening
and publishing at most one continuation. Legacy normalization uses complete
transcript/queue/result identities; ambiguous ownership/outcome preserves the
queue and explains why nothing was sent.
