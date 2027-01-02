# Testing SeedDesk

## Acceptance commands

`make test-all` runs the authoritative job gate (`scripts/test_job_gate.py`): pending Test Jobs for
checkout changes via the Test Worker Pool, reusing proofs matching declared job keys (mapped files,
job definition, host profile, pinned compiler, capabilities, declared upstream `host_needs`).
`make check` runs that gate and records acceptance with the Mutator broker or stages the canonical
candidate. Missing Mutator preview payloads may wait for **Build preview**; nothing pending accepts
without a job. See [The job gate](#the-job-gate).

Run as the desktop user, never `sudo`. In Mutator: `make fmt`, commit all intended changes, run
required [Flake Gate](#flake-gate-qualify-changed-tests-before-acceptance) (5 passing runs per named
`tests` job for changed flagged files; VM jobs take no Flake Gate runs), then `make check` on the
clean commit.

Root `make build` compiles the complete `run-fast` runtime pipeline and stamps source identity—no
validation, acceptance, publication, or activation. Canonical builds are retained without replacing
accepted builds; linked worktrees keep local outputs. App-local `make build` compiles its payload.

Root `make fmt` formats every gate-checked Rust package (including standalone native workspaces and
catalogued apps), selected by `scripts/rust_formatting.py` and coverage-enforced by
`make tree-check`. Uses an empty private Cargo cache and local source metadata only (no dependency
archive restore/publish, notice export, or compile-target lease; app registry/path config still uses
`app_api.py cargo-home --source-only`). `test_rust_formatting.py` checks the complete written
package set and runs real rustfmt write/check passes while another process holds the archive store's
publication lock. App-local `make fmt` checks only. Compiles nothing, skips the worker pool, and
announces each selection on start. Report slow formatting; use root `make fmt` (plain `cargo fmt`
selects a different set).

Write and check follow literal `include!("path")` from selected Cargo targets/modules (including
nested includes and modules declared by included files); `scripts/cargo.sh fmt` uses the same
orchestration across package jobs, lanes, and app checks. Included files use pinned rustfmt, owning
package edition, and local formatter config. Excluded: unreached files, other packages, vendored
trees, ignored build outputs, symlinks, and `@generated` or generated/do-not-edit sources. Generated
`OUT_DIR` includes are reported and skipped; other dynamic include expressions refuse formatting
with a source location (replace with literal paths for repository sources). Formatting never runs a
generator to find outputs.

Use direct deterministic production-code tests for component behavior; VM checks cover boundaries
needing a running session. [Direct behavior tests and VM acceptance](VM_COVERAGE_BOUNDARY.md)
records native replacements, remaining integration checks, and headless fixture limits.

### Running one job

`make job ID=<job>` diagnoses one `TestJobDefinitions.json` job (after build prerequisites) via the
Test Worker Pool across SeedDesk and each repository in the supplied inventory. Commit, ask, and do
not edit that worktree until the result, or the run ends without a verdict. Retains logs in
`.artifacts/test-jobs/runs/<job>/`, writes a proof only for one clean checkout run without `ONLY`,
and enables no Try or Merge. `make gate-info` identifies pending jobs. Exit codes (Make recipe
error): `78` (`SeedDesk host unusable: ...`), `1` job failure, `2` request/setup error.

```sh
make job ID=tests-mutator-frontend ONLY=frontend::tests::hosted REPEAT=10
make job ID=py-test-job-gate ONLY="test_test_job_gate.KeepGoingTests" REPEAT=5
```

`REPEAT` (max `1000`) builds prerequisites once, admits each run separately, and stops on first
failure. `ONLY` takes space-separated exact full paths or component prefixes (`::` Rust, `.` Python
module/class/test), never substrings. Zero matches fail and suggest up to 10 current full paths per
entry without widening (Rust lists from built executable; Python lists from job discovery patterns;
no cached-list check before pool wait). Gates remove `SEEDDESK_TEST_JOB_ONLY`; narrowed runs never
become job measurements. Use the pool for all repetitions and concurrent diagnostics; never run
executables or stress loops beside it.

`make job` runs in the caller's process unless submitted via `make focused`. Host terminals with
`/dev/kvm` can run VM jobs; Mutator agent sandboxes cannot—use
`make test-vm VM_MODE=<mode> VM_CASE=<case>` (from the job's declaration). `make check` runs VM jobs
in its KVM-enabled broker sandbox.

### Running the manual fresh-install diagnostic from a chat

`make fresh-install-test ARGS='control --keep'` submits to the trusted KVM broker and pool using the
chat's class, row, and queue (host-terminal runs keep explicit Priority behavior). Creates no
acceptance, proof, preview, VM-lab bundle, or VM coverage.

`inspect_gate` reports it; `inspect_gate` with `park: true` owns the wait; `cancel_gate` reaps
guests/helpers before removing stopped overlays. Evidence lives in
`.artifacts/fresh-install/<run>/` (returned bounded on pass, failure, or cancellation; see
"Diagnostics on servers" in [GATE_RUNNER_SERVERS.md](GATE_RUNNER_SERVERS.md)) and broker output in
`.artifacts/diagnostic-output/`. On failure or cancellation, it also keeps ≤512 KiB of the
SDScheduler job log tail (own step output) at `<run>/sdscheduler-jobs/<job>/output.log`, prints its
last lines, and fetches a failed job's kept VM artifacts under `<run>/vm-failures/`. Read these
copies instead of `.git/seeddesk/sdscheduler/` or scheduler workspace paths named in output (outside
the chat sandbox). Restart interrupts and wakes without repeating the install; inspect the report
before a new invocation.

Locks shared ISO/base caches and measures disk budgets before boot. `--artifacts NEW_DIRECTORY` sets
output; `--admitted` retains an already admitted supervisor's live lease. `summary.json` covers all
commands, preflight failures, and base reuse. See [the tool's README](FRESH_INSTALL.md) for
arguments, budgets, reports, and recovery.

### Building and linting every app a shared change reaches

`make gate-builds` selects pending `build-rust-app-*`, `build-rust-shared-*`, and `clippy-app-*`
jobs (including configured asset repositories) from the gate model using declared app lists and
compiler args. Builds compile test targets without running them; Clippy checks all targets.

Clean selection uses `make gate-info`'s base, keys, and proofs (proven Clippy stays proven; builds
run where outputs are needed). Uncommitted SeedDesk inputs compare against declared base without
proofs to select reached jobs; a dirty configured asset repository makes every reached job pending.
With no base, canonical pending rules apply. Empty selection succeeds.

Selected jobs and prerequisites run via the pool: independent work continues on compile/lint
failure, consumers of failed prerequisites skip with cause, and cancellation or unusable host stops
admission. No tests, VM jobs, release payloads, or handover run.
`.artifacts/test-jobs/gate-builds/<run>/summary.json` records per-job result, exit status, first
compiler error, log, dependency skips, `accepted: false`, `proofs_written: false`, and any
`proofs_read`, without changing gate failure history; closing output lists each result and log. In
Mutator, this is focused command `app-builds` (focused-command park/cancel/restart rules); host
terminals run locally.

### Early Rust compile feedback

Run `make quick-check` in `SeedDesk/` (or `make -C SeedDesk quick-check` from the workspace) for
pending Rust Clippy and production checks using acceptance's base/mappings—including dirty edits and
configured asset repositories—with exact declared package/features/targets/profiles. Clean inputs
reuse available proofs; dirty inputs never do. Runs no tests or runtime builds, writes no proofs,
and retains ordinary job logs. Preview via `python3 scripts/quick_check.py --list`.

Focused check/Clippy keeps its requesting environment's placement:

```sh
make focused CMD='./scripts/cargo.sh check -p seeddesk-mutator --all-features --all-targets'
make focused CMD='./scripts/cargo.sh clippy -p seeddesk-mutator --all-features --all-targets -- -D warnings'
```

App-only worktrees use `make focused CMD='python3 scripts/quick_check.py --root .'` (broker supplies
its SeedDesk checkout and configured app worktrees; focused-command park/cancel/restart rules).
Scheduler v2 picks efficient ready work inside the selected environment without bypassing the
person's environment order, queue entitlement, resource fit, or protection of higher known work; the
required Flake Gate lint phase keeps its chat's placement and lint-before-repetition ordering. In
Mutator, focused check/Clippy without an explicit target dir uses
`target/seeddesk-checked-tests/root-quick-check` (explicit dirs stay exact; gate jobs keep
targets/proofs). After committing, go directly to required gates without a quick-check preflight.
See the [pool contract](GATE_RESOURCE_SCHEDULING.md#rust-compile-feedback).

### Letting Mutator own a focused command's wait

Use `make focused CMD='<command line>'` for pool-admitted diagnostics outliving a tool call or
restart; broker runs the exact line via `/bin/sh -c` in the selected checkout. After independent
work finishes, park with `inspect_gate({"park": true})` (preparation and sandbox setup are parkable
once the attempt names its source). Refusals wake with exact attempt and text. See
[parking during preparation](MUTATOR_GATE_RELIABILITY.md#park-the-provider-during-a-healthy-gate).

```sh
make focused CMD='./scripts/cargo.sh check -p seeddesk-mutator --all-targets'
make focused CMD='make job ID=tests-mutator-frontend ONLY=frontend::tests::hosted'
make focused CMD='python3 -B scripts/headless_test.py window_motion::opens_over_its_theme_s_whole_time'
make focused CMD='make -C apps/calculator test'
```

#### Lines refused before they are queued

`make focused` (SeedDesk worktree or app-only workspace) and broker `scripts/cargo.sh` hand-off run
`scripts/focused_admission.py` first. Lines guaranteed to fail in their first second anywhere are
refused at once (no attempt or pool request) with a corrected line:

- `scripts/cargo.sh test` selecting a shared app crate with dev dependencies beside other packages,
  with features outside its test workspace, or without its test lockfile (`app_api.test_manifest`)
  → one command per shared package plus one for the rest, joined with `&&` (one queue place).
- `scripts/cargo.sh` with an unsupported Cargo command or `--manifest-path` after the command
  (wrapper passes manifest itself) → moves `--manifest-path` before the command.
- `root/tests/run.py` without one `--case` or `--list` → runs pattern-selected cases via
  `scripts/checkpoint_unittest.py --process-runner root/tests/run.py` (like the root component job).
- `scripts/cargo.sh test` of the root package with a libtest filter naming `headless` as a path
  component when nothing earlier builds desktop generation's fault executables (`make job ID=` that
  job or one after it, `runtime_components.py fault build-rust-desktop-all-features`, or the helper;
  without a generation every selected scenario fails after full compile, and leftovers need not
  match source) → sends those filters to `scripts/headless_test.py` and keeps other filters in their
  own command.
- `make style-gallery CHECK_ONLY=1` or `scripts/style_gallery.py --check-only` without an earlier
  step rendering `THEME=probe` or populating `.artifacts/style-gallery/probe/` (focused workers
  start from a Git snapshot without `.artifacts/`; `CHECK_ONLY=1` compiles/renders nothing and runs
  directly in checkout via `make style-gallery CHECK_ONLY=1` on the `THEME=probe` probe gallery).
- A command reading an existing checkout file Git ignores (e.g., `sh .artifacts/scratch/a.sh`):
  workers receive untracked files but no ignored ones → use an untracked, non-ignored file or
  `INPUTS=`. Output options, worker-owned places (`target/`, `app-repositories/`,
  `tests/vm/cache/`), and everything after a command that may write files are not judged.

Shell-expanded words, subshells, and commands after changing to an unknown directory are not judged.
Broker re-applies these rules in `scripts/focused.sh` before SDScheduler; runner-dependent checks
(e.g., whether a Rust test executable record exists in the runner's `target/`, not this checkout's)
stay with the job. Put other line-and-tracked-file refusals in `scripts/focused_admission.py` and
test in `tests/vm/test_focused_admission.py` (which keeps wrapper options current). Because of the
privilege boundary, the module copies `root/tests/run.py` CLI rules independently—update both
together.

Default `CARGO_TARGET_DIR` is `<selected checkout>/target` (writable SeedDesk worktree, or broker
checkout for app-only work; shell workspace scratch target is read-only there). App recipes keep
inherited targets inside `SEEDDESK_ROOT`, redirect others to `target/seeddesk-app-diagnostics/<id>`,
and honor explicit Make vars or wrapper `--target-dir` (explicit read-only paths still fail, adding
no write access); `env -u CARGO_TARGET_DIR make -C apps/<id> unit` uses the app diagnostic default:

```sh
make focused CMD='make -C apps/calculator unit CARGO_TARGET_DIR="$PWD/target/calculator-diagnostic"'
```

Sandbox has read-only proof/component stores, private `/tmp`, and no KVM, sibling worktrees, or
provider state. Retain outputs under checkout (e.g., `.artifacts/`; frames via
`SEEDDESK_APP_FRAME_DIR=.artifacts/frames/<id>` relative to checkout root). VM cases need
`make test-vm`. Focused commands accept dirty source, write no proof, enable no Try or Merge, and
block other brokered builds/diagnostics until finished (including cancellation cleanup).

`inspect_gate` reports `Focused command`, its line, and queued/running state (from pool
waiting/started lines). Parked attempts wake once on completion with exit status, output tail, and
retained log path (no wake on pool wait); ending an unparked turn while running causes Mutator to
park it. Logs remain at `.artifacts/diagnostic-output/<attempt>.log`, delimited by
`SEEDDESK_GATE_LOG` (oversized output keeps beginning and end).

### What a failed focused command keeps

Because the pool returns only trailing lines on failure, `scripts/sdscheduler_client.py` reads the
**complete** log window-by-window via SDScheduler `read-log` `offset` (`read_log_range`) from any
runner:

- **Failed gate, Flake Gate, `make job`, `make quick-check`:** `read_failed_log_text` materializes
  the complete log (first 128 MiB, ignoring a truncated 16 MiB remote mirror while the runner still
  holds the full file) at `.artifacts/test-jobs/runs/<job>/output.log`, scans all of it via
  `scripts/test_failure_diagnostics.py`, and reports honestly when only a tail was recovered.
- **Failed focused (`print_failed_job_evidence`):** keeps complete log at
  `.artifacts/failed-job-logs/req-<request>-<job>.log` (newest 8, first 128 MiB each) and searches
  all of it under bounds admitting every failure.
- **Passed focused:** ≤512 KiB prints full stdout; larger output saves the complete log at
  `.artifacts/focused-job-logs/req-<request>-<job>.log` (newest 8, first 128 MiB each) and prints
  the last 200 lines plus its path so multi-step commands never lose earlier results or flood the
  transcript.

After the tail, failure diagnostics print a framed `Failed test diagnostic:` block per failure: test
panic location/message (including sealed-copy relayed panics), rustc/Clippy/Cargo `error` with
location and following `Caused by:` lines (even across a blank line), failing Python test
tracebacks, and the last failing `make` step with preceding diagnostics and report path (within the
8 KiB wake budget even when earlier output holds Cargo errors). Duplicate excerpts collapse with a
repeat count; Cargo targets executing no tests (`The Rust job executed no test…`) collapse into one
`empty Rust test selection (no tests executed)` block rather than posing as executed Rust failures
(a standalone empty selection still fails its run). Parked wakes carry these blocks and keep framed
blocks out of the closing raw tail. The last line counts excerpts and names the kept log;
`only the last N bytes` means the complete log was unreadable (e.g., SDScheduler older than
`read_log_range` or a pruned runner file leaving only the trailing 16 MiB mirror) so earlier output
is missing. Read the kept log—not a rerun with `--nocapture`—for bounded-out output.

After a restart, parked focused commands restart silently with their exact line and queue position
if HEAD is unchanged (dirty edits do not block recovery). `make test-vm`, `make vm-build`, and
`make test-all-profile` also park and report exit status, without auto-restart. Host-terminal
`make focused` runs locally. See [gate reliability](MUTATOR_GATE_RELIABILITY.md).

### Focused command source receipts

The request commit records when the broker received a focused command; local commands read the live
worktree after queueing. `SEEDDESK_FOCUSED_SOURCE` JSON records capture initial source and each
Cargo phase immediately after worker admission and after completion (including Cargo phases inside
an already admitted Test Job, cache hits, and failures). Dirty diagnostics stay supported and accept
nothing.

Each source holds HEAD, dirty state, and SHA256 of sorted Git-visible paths, executable modes, and
Git object ids of file bytes and symlink targets (tracked deletions and untracked inputs count;
ignored outputs do not; index/refs untouched). HEAD's tree names clean files; only paths
`git status` reports are read, so a file marked assume-unchanged counts as clean. Local maintenance
commands (`make fmt`, `gate-info`, `tree-check`, `lockfiles`, `third-party-notices`) compile nothing
and get no receipt. Configured asset repositories get their own identities. Unreadable,
unsupported, or changing inputs produce an unavailable receipt—never a substituted request identity.

`inspect_gate.source_attribution` retains up to 32 phase observations (16 start/end pairs)
independent of output tail; summary gives first and last two plus `omitted_receipts`,
`view: "processes"` gives all retained. `last_diagnostic_source` keeps completed attribution and
exact attempt after cleanup: request/per-phase identities, `source_changed`, `mixed_source`,
`unavailable`, `incomplete`, `truncated` (repository details stay in full records; inspection gives
count and aggregate digest). `source_changed` compares HEAD/content/dirty against initial request;
`mixed_source` compares observed phase sources with each other (including phase end); an unfinished
phase is `incomplete`, not a clean-source claim. Parked completion wakes carry these flags and last
observed HEAD/fingerprint. Retained logs carry records plus closing
`SEEDDESK_FOCUSED_SOURCE_SUMMARY` even when displaced from tail; per-phase JSON lives under
`.artifacts/focused-source/<attempt-or-server-run>/`.

Remote commands observe their actual temporary snapshot commits (a dirty snapshot's HEAD and dirty
state differ from the request even when its content fingerprint matches); small receipt artifacts
return even if verbose output displaced them from the remote tail, while receipts on a running
server or unreturned remain unavailable. Receipts are boundary observations of mutable inputs:
changes made and restored between observations can escape detection, and ignored files or external
tools are outside the fingerprint. Keep source fixed for exact compile attribution; no receipt
grants a proof, Try, Merge, or authoritative acceptance.

### Explicit input files for a focused diagnostic

In Mutator, `make focused INPUTS=external/inputs.json CMD='…'` sends named workspace files to the
local or remote worker. `INPUTS` and each `source` are relative to the chat workspace (even when
`make` runs in `SeedDesk/`). Keep external material outside repository checkouts—never in a Git
snapshot, fixture, or build graph.

```json
{"schema":1,"files":[{"name":"fixture.txt","source":"external/fixture.txt","size_bytes":4,"sha256":"8950abfda7b727630760dd35bcf5c3daa7631aff223a90f7728c0d2521dde10c"}]}
```

```sh
make focused INPUTS=external/inputs.json CMD='cat "$SEEDDESK_DIAGNOSTIC_INPUTS/fixture.txt"'
```

Example describes the 4 bytes `tiny`. Unique flat filenames (`manifest.json` reserved); manifest
≤65,536 bytes; 1–16 regular account-owned files totaling ≤8,000,000 bytes; sources must stay below
this chat's workspace. Refused before queueing: symlinks in any component, hardlinks, special files,
traversal, size/hash mismatches, or files changed during reading. `CMD` limit stays **4096 UTF-8
bytes**.

Broker freezes each file into a sealed anonymous snapshot exposed read-only with its metadata
manifest at `$SEEDDESK_DIAGNOSTIC_INPUTS` (`/tmp/seeddesk-diagnostic-inputs`, outside checkout).
Derive, extract, and build only in `$SEEDDESK_DIAGNOSTIC_SCRATCH`
(`/tmp/seeddesk-diagnostic-scratch`, private `0700` disk-backed dir owned by that attempt;
tmpfs/ramfs/FUSE refused). Channel extracts no archives. Scratch and input payloads are removed on
success, failure, or cancellation; interrupted local scratch is reclaimed once the existing process
lease proves the old sandbox ended. Print bounded results or keep content-free outputs under
checkout `.artifacts/` before cleanup. Retained metadata keeps source hashes and canonical manifest
SHA256, without external payloads.

Normal SDScheduler placement, admission, leases, and cancellation apply. Inside the broker sandbox,
`scripts/focused.sh` checks `$SEEDDESK_DIAGNOSTIC_INPUTS` (with `manifest.json`) and writable
`$SEEDDESK_DIAGNOSTIC_SCRATCH`, passing `--diagnostic-inputs` to `scripts/sdscheduler_client.py run`
(commands submitting their own requests, like `make footage`, read `$SEEDDESK_DIAGNOSTIC_INPUTS`
directly in the broker sandbox). `scripts/sdscheduler_client.py` packages and SHA-256-verifies files
via `scripts/diagnostic_inputs.py` and sends the v1 `diagnostic_inputs` package in the ad-hoc `run`
request. `SDScheduler` validates it independently, stages the read-only inputs dir and private
`0700` disk-backed scratch dir on the local (including `EXPORT=`) or remote runner (over SSH),
bind-mounts them into the job's `bwrap` sandbox at `/tmp/seeddesk-diagnostic-inputs` (ro) and
`/tmp/seeddesk-diagnostic-scratch` (rw) with both env vars set, and verifies manifest SHA-256 and
every declared file inside the sandbox before starting the command so mismatches fail closed.

Requires installed build broker and running `SDScheduler` (`diagnostic_inputs_v1`) supporting v1
input packages (an older `SDScheduler` without `diagnostic_inputs_v1` is refused before submission;
ordinary diagnostics without `INPUTS` retain old requests). Recovery retains original manifest and
hashes and refuses a source changed before restart.

### Diagnostic VM bundles

Mutator-only `make vm-build` turns exact clean HEAD into an unaccepted bundle for a human-granted VM
lab. Runs no gate, test, or proof, refuses source changes during build, and keeps its receipt
separate from acceptance (never used by preview, Merge, or the merge manager).

Broker uses `classify_preview` over the chat range (`crates/seeddesk-workflow/src/chat_range.rs`):

- **App-only range matching copied canonical VM baseline's registry preview:** builds changed
  payloads via `build-app-<id>` and composes them with baseline runtime and unchanged apps, using a
  separate changed-app catalog at `target/seeddesk-app-lab-catalog/`. Private copies get matching
  build stamps without changing baseline files; unstamped files keep immutable shared inodes. No
  fault twins: `vm_status` omits `fault`, `nested` prefers accepted runtime, and fault boot requests
  `make vm-build FAULT_TWINS=1` to force the complete route.
- **Other ranges:** run `build-runtime`, its components, and `build-runtime-fault-mutator` via the
  pool, producing production/fault twins for root, desktop, Mutator, and catalog. The
  [component store](#the-runtime-component-store) supplies digest-checked outputs with matching keys
  and stamped identities (outputs, never acceptance proofs); missing components compile and are
  retained for reuse.

Also prepares `vm_substrate.py prepare-fixtures` under the pool (no boot slot or planning deadline),
storing files and exact-revision digests separately in `.artifacts/vm-lab-fixtures/ready`. Boot
planning only validates/stages them in the short publication lane (never compiles;
missing/stale/changed fixtures request `make vm-build`). `vm_substrate.py prepare-image` then
provisions the guest image on this machine or validates the existing one in a pool job never sent to
a server. Publication cannot alter a running guest's staged links; current helpers may serve
retained baselines only when both revisions agree on the canonical account-mode contract.
### Focused VM layers

Mutator-only `make test-vm VM_MODE=<mode> VM_CASE=<case>` submits one declared case and its
prerequisite closure to the authenticated KVM broker and pool: accepts dirty source, needs no
interactive VM-lab grant, grants the agent sandbox no VM authority, and runs explicitly selected
`VmCaseKind.STRESS` cases (run by no job). Add `VM_REVISION=<local-commit-or-ref>` to compare a
local commit/ref ([Comparing a focused case across revisions](#comparing-a-focused-case-across-revisions)).

It builds the selected normal/fault runtime, catalog, payloads, replaceable/stable binaries, and
pinned X server, then runs only that closure. Inside the 16 GiB RAM, swap-disabled
(`MemorySwapMax=0`) VM cgroup, `scripts/build-vm-runtime.sh` and `scripts/fault_runtime.py` run
every app, production, fault, X server, and `sdscheduler` step serially under
`SEEDDESK_GATE_CARGO_JOBS` (`focused_vm_runtime.py cargo-jobs-budget`: max 6 at 16 GiB, never
raising a smaller pool budget). Before submitting to SDScheduler, `scripts/test-vm.sh` and
`scripts/focused_vm_revision.py` query SDScheduler for precomputed component keys
(`SEEDDESK_RUNTIME_COMPONENT_KEYS`) and checked-test environments
(`SEEDDESK_CHECKED_TEST_ENVIRONMENTS`) so unchanged production components, fault builds,
`Xwayland`, `sdscheduler`, and selected app payloads restore from the runner's read-only store
(`SEEDDESK_COMPONENT_STORE_READ_ONLY`) without recompiling. Modes/cases not needing the fault
Mutator (`runtime_snapshots.fault_mutator_required`) skip `build-rust-mutator-fault` and stage
the refusing stand-in; on a cold root-fault compile miss, `scripts/fault_runtime.py` builds only
the 5 root fault binaries (`root-fault-focused`), not all workspace test targets.
Dependency-policy wrappers apply except to the dependency-free single-file `std` stand-in.

Python-only edits under `tests/vm/` reuse this worktree's last successful focused build (reported
before boot). `target/focused-vm-runtime.json` compares source contents/permissions, resolved
apps, fault-Mutator selection, and every required production/fault executable, probe, and
Xwayland; missing, unreadable, or changed evidence (including Python registry changes altering
selected apps) rebuilds, and removing the record forces a rebuild. Compiled VM files,
tracked/untracked inputs elsewhere, and ignored inputs outside known output directories remain
inputs. Reused bytes retain their original identity; source fingerprinting still rejects tracked
and nonignored source changes during a run. Written after a successful build even if the case
fails, this record is private to the worktree, never reads accepted artifacts, and is neither
created nor consulted by `make check` or `make vm-build`.

Selecting `desktop/reload` runs `guest-preflight`, `session-ready`, `terminal-ready`, then
`reload`. Multiple `--case` selections share one guest within one mode, each pulling its
prerequisite closure. Pick modes/cases from
[the declared case graph](../../../tests/vm/vm_acceptance/registry.py) (default mode plans hold
the acceptance cases below):

- `vkms`: `rendering`.
- `mutator`: `guest-preflight`, `interactive-exchange`, `lifecycle`, `window-control`,
  `window-control-toolkits`, `window-control-cancellation`.
- `desktop`: `guest-preflight`, `autostart`, `transfer-devices`, `removable-media`,
  `network-shares`, `sshfs`, `sshfs-recovery`, `sshfs-authentication`, `power`, `session-ready`,
  `shell-input`, `appearance`, `gpu-scene`, `application-shortcuts`, `pam-unlock`, `services`,
  `camera-portal`, `network-configuration`, `printing`, `account-settings`, `terminal-ready`,
  `reload`, `cleanup`, `account-install`, `account-broker`, `display-manager-account`.
- `full`: `guest-preflight`, `keyboard-leds`, `display-configuration`, `console-refusal`,
  `session-ready`, `shell-input`, `terminal`, `protocols`, `protocols-capture`, `protocols-x11`,
  `media-hardware`, `reload-vt`, `mutator-shell`, `mutator-conversations`, `restart-resume`,
  `fault-lifecycle`, `shutdown`.

Cases needing only a drawn desktop depend on `session-ready`, not `shell-input` (whose shell
assertions run only in `vm-full-session-chain` and `vm-desktop-services`). Full `console-refusal`
stops/restarts the session, precedes launch, and has no consumers. Declarations name
prerequisites, fixtures, side effects, evidence, cleanup owner, and launched apps; one validated
graph drives jobs, focused closure, and profiling. `make tree-check` requires each acceptance
case to be selected by exactly one VM job. Stress cases require explicit selection and cannot
precede acceptance cases ([Performance workloads](PERFORMANCE_HARNESS.md)).

#### The applications a selected case compiles

`tests/vm/vm_case_applications.py --mode M --case C` prints the closure's app union plus
mode-level `REQUIRED_VM_APPLICATIONS`; `scripts/test-vm.sh` resolves it pre-compile and promptly
refuses unknown selections. `scripts/app_catalog.py` adds every app with a background half.
Desktop mode and its `session-ready`, `shell-input`, and `autostart` cases declare no apps.

Guests retain a complete catalog; unselected payloads use `tests/vm/focused_app_standin.rs`
(answers build-identity probes; refuses launch with the missing-declaration remedy). Undeclared
launches log `application_process_failed`, and harness failures include the declaration remedy.
VM jobs similarly replace unused apps in their complete fault runtime (retaining selected
closure, fixed requirements, and background halves from the runtime catalog; log names retained
apps), bounding guest generation copies during launch and restart.

Empty selection or any closure case with `applications: None` falls back to the complete catalog.
Declare new cases' apps in `tests/vm/vm_acceptance/registry.py`; `test_vm_case_applications.py`
rejects missing declarations, unknown identifiers, duplicates, and unordered lists. Failures
retain ordinary `tests/vm/artifacts/` evidence. Focused runs write no acceptance proof,
authoritative duration, or lab bundle, and enable no Try/Merge.

#### Repeating one case from a guest snapshot

`VM_REPEAT` runs prerequisites once, snapshots right before the target, then restores that state
for each trial:

```sh
make test-vm VM_MODE=desktop VM_CASE=shell-input VM_REPEAT=8 VM_PROFILE=narrow
```

Pre-build fixture-closure checks (covering indirect prerequisites; ordinary jobs keep fresh
guests) refuse:

- `FixtureCodec.HOST_DEADLINE` / `VmFixtureValidity.HOST_TIME_BOUND`: guest restore cannot reset
  a host absolute deadline; no current
  standing case carries a host deadline across its case boundary (synthetic contracts cover the
  refusal).
- `OWNED_NATIVE` / `OWNED_TERMINAL`: restoring runner-owned lifetimes is unimplemented.
- `CONVERSATION_EVIDENCE` / `LIVE_EVIDENCE`: original live guest authority and provider births
  cannot be serialized or restored.

Snapshot repetition is currently unavailable for:

- `desktop/cleanup`
- `desktop/reload`
- `desktop/terminal-ready`
- `full/media-hardware`
- `full/mutator-conversations`
- `full/mutator-shell`
- `full/reload-vt`
- `full/restart-resume`
- `full/terminal`

`VmRepetition.ENDS_THE_MACHINE` cases must prove poweroff and clean QEMU exit (`full/shutdown`
repeats after `session-ready`). Eligible terminal cases start fresh paused QEMU processes with
retained config, snapshot disk, artifact device, and leases, loading before resuming/reattaching
observers; unexplained exits never permit restart. Records include process incarnation and
confirmed poweroff.

Before save/restore, the harness detaches and recreates SSH, journal, evdev, and JSON followers
(no host observer baseline crosses restoration). Held keys and button mask return to snapshot
values; relative movement totals reset to zero. Pre-case checks prove matching boot, session PID,
activation instant, restored uptime, and (for an active session) complete canonical window
evidence, plus a fixed quiet-window reread catching delayed restarts. Unproven restoration is
`invalid` (never a pass) and stops the run.

`VM_PROFILE` selects one:

- `inherited` (default): unchanged machine.
- `narrow`: guest vCPUs contend for one host CPU.
- `paced`: seeded delays at shared observation waits, semantic preparation, and input submission,
  assigned by one scheduling owner within remaining budgets (direct sleeps keep requested
  durations).
- `narrow-paced`: both.

Affinity only narrows QEMU's already-permitted CPUs (intersecting snapshot CPUs with the current
background group each restore), never changes shared controls or leaves the broker group, and
reasserts `require_background_work_process_priority` per trial (policy failure fails the profile).

Root `VM_SEED` derives per-trial seeds and CPU selections. Delay identity includes
case/helper/call site, lane, and local occurrence so unrelated read-only polling cannot consume
an input action's delay. Seeds do not replay host scheduling, device delivery, or changed
branches. Repeat one numbered trial:

```sh
make test-vm VM_MODE=desktop VM_CASE=shell-input \
    VM_REPEAT=1 VM_REPEAT_FIRST=7 VM_PROFILE=narrow VM_SEED=<root seed>
```

`.artifacts/vm-repetitions/<run>/repetitions.json` survives success, recording selection,
prerequisite closure, request, snapshot fingerprint, budget dilation, trial numbers/outcomes
(`passed`, `failed`, `invalid`, `not-run`), seeds, applied CPUs (`cpuset.cpus` notation),
restore/case durations, and jitter counts. Failures keep separate evidence at
`tests/vm/artifacts/<layer>-<run>/repetitions/<number>/`. Passing trials also retain bounded
`schedules/<number>.json` delay traces (semantic identities, requested/assigned/scheduled/elapsed
times, omission counts), digested/summarized in the receipt. Each repetition has its own
[margin record](#the-bounded-wait-margin-record), rolled up across the run. This explains
decisions without claiming deterministic guest replay; repetition supplies neither acceptance nor
Flake Gate runs and never replaces the final clean-commit `make check`.

Fullscreen X11 focus exchange is headless in `src/compositor/headless/x11_focus.rs` for passive,
locally active, and globally active ICCCM models; it does not prove Wine/Proton/game behavior,
repeated client fullscreen requests, or mapping during the switch.

Ordinary VM runs retain a 256-row content-free causal ledger (fixed helper/call-site identities,
relative monotonic timing, fixed outcomes; no commands, labels, paths, titles, or user content).
Failure writes `failure-summary.txt` and `causal-trace.jsonl` beside rich evidence;
`causal-progress.jsonl` survives abrupt death. Repeated identical boundaries/cycles (up to 16
runs) fold with counts, first/last/longest timing, and sequence fields, retaining steps into a
hang; capacity counts rows, retained/omitted counts boundaries.

`tests/vm/vm_acceptance/wait_evidence.py` tracks nested waits and last evidence; failure notes
name open waits innermost-first while retaining the outermost (may quote guest content). Scenario
failure capture has its own `FAILURE_CAPTURE_SECONDS` budget in `scenario_runtime.py`,
independent of an exhausted case deadline.

Each unpublished artifact directory holds a kernel lease inherited by surviving helpers; adoption
requires claiming that exact lease, drops bulky inputs, and publishes small evidence as
unfinished. Pre-lease directories are preserved (age/PID cannot prove abandonment).
[VM retention](#vm-layers) keeps the newest 8 failures per mode plus the just-published/adopted
failure.

### The jobs and the release builds

`TestJobDefinitions.json` splits work by natural boundaries:

- Rust: one `tests` job per executable (or per module for long executables, plus a remainder job
  covering unselected modules). Build jobs compile/record once via `scripts/cargo.sh`;
  `test_job_rust.py` and `rust_test_runtime.py` run recorded executables.
  `--test-threads-at-most N` / `--cargo-jobs-at-most N` may lower admitted parallelism, never
  raise it; `tests-mutator-frontend` and `build-rust-root-all-features` cap at 12.
- Python: modules or small related groups via `scripts/checkpoint_unittest.py`. Long modules
  split into N shares (`--share MODULE:K/N`, one job per K), hashed stably by test id so new
  tests need no edit; every share after the first lists the first in `checks_inputs_of` so any
  triggering file runs all shares, while a test file names only the jobs running it.
- VM: one case chain per fresh guest.
- Builds: test-executable sets, runtime components, composed runtime.
- Checks: per-package Clippy/formatting, per-lockfile OSV, host preflight, catalog.

Each job owns removable `SEEDDESK_JOB_SCRATCH_DIRECTORY` (hosting Python temp dirs and Rust homes
so cleanup removes killed-runtime leftovers; nothing post-job belongs here) and retained output
under `.artifacts/test-jobs/runs/<job>/`. For `tests` jobs in `PRIVATE_SCRATCH_MIB` (measured
peak; jobs join once measured), scratch is a private in-sandbox memory filesystem capped at
`SCRATCH_MEMORY_BYTES` (`scripts/test_job_runner.py`) or the job's `SCRATCH_SIZE_MIB`
(`scripts/private_scratch.py`) where more free space is needed, keeping DB commits off gate-disk
flushes. Its memory counts in the job's cgroup and goes with the sandbox; full writes fail with
"No space left on device" (SQLite: "database or disk is full"), and when failing job output says
either, the runner appends a line naming the limit as what may have filled. Other jobs keep
scratch on disk.

Root jobs select root/UI/GPU packages in all-features and no-default-features configs; core and
replaceable jobs select only their own package so Cargo feature unification cannot leak other
packages' test features. `make tree-check` requires every test target in a job or exact exemption
(`config/test-exclusions.json` for SeedDesk; each app's `performance.json` for ignored workloads)
plus a per-package formatting job in the same commit.

Merge-manager and workflow tests (`build-rust-merge-manager`, `tests-merge-manager-*`,
`tests-workflow`) share one `--all-features` build forwarding core `fault-injection`,
`harness-clock`, and `lock-contention`. This human decision permits production-only compilation
without a second test matrix while feature-off code consists solely of the two `None` stubs
(`harness_validation_command` in `cli.rs`, `harness_controller` in `candidate.rs`), with
`build-runtime-merge-manager` compiling production; adding substantive `cfg(not(feature = …))`
behavior requires restoring the second test build.

App payload builds are `built_when_needed`; paired `check-production-app-<id>` jobs run
`cargo check --release --locked` on identical inputs matching build manifests/default
targets/features (`app_checks.py`). Actual payload builds retain startup/build-identity,
shared-identity, size, and frame-stall probes; link/ThinLTO/executable failures surface when a
consumer needs payloads. `build-runtime` pulls `builtin-app-payloads` via template
`builtin_groups`; configured repository apps stay separate with ordinary checks/tests
([measured costs](APP_PAYLOAD_GATE_COST.md)).

Root runtime component builds are also `built_when_needed` (VM, handover, Build preview,
landing). `check-production-root`, `-desktop`, `-renderer`, `-mutator`, and `-merge-manager`
cover exact production inputs via `checks_inputs_of`: `scripts/production_check.py <component>`
runs wrapper `check --release` in `target/seeddesk-checked-tests/root-production-<component>` with
`release-builds.py`'s packages, executables, and features. Gate retains these proofs; they do not
link or scan runtime executables.

`scripts/release-builds.py --component <name>` uses the production profile (ThinLTO, 16 codegen
units, `debug = "line-tables-only"`, `panic = "abort"`) under exclusive per-component targets
`target/seeddesk-component-targets/<component>` (different components compile concurrently).
Validated snapshots publish to `target/release` only after every output's hash, embedded build
identity, and manifest pass; pre-publication failures preserve previous outputs. The typed
release lock covers publication and validation (acquiring production and fault directory locks in
canonical order for fault publication/runtime composition); Cargo keeps its own target locks.

Fault twins come from checked (not production release) builds: root/Desktop all-features
integration builds plus `build-rust-mutator-fault` / `build-rust-merge-manager-fault` publish via
`scripts/runtime_components.py fault` to `.artifacts/fault-target/release`
([Fault executables come from the checked builds](#fault-executables-come-from-the-checked-builds)).

Every test-only feature declares a cfg-gated `seeddesk_core::test_only_feature_marker!` static in
`.seeddesk_test_only` naming `<crate>/<feature>` (add markers and table entries with new
test-only features). The release coordinator refuses production executables carrying any marker;
fault publication requires every marker in `FAULT_TEST_ONLY_FEATURES`, proving the scan works.
The test clock is product code, not a test-only feature: compiled into every build, off by
default, enabled only by root via kernel command-line word `seeddesk.test_clock=allowed` plus a
root-owned file (holds named login limits still on test machines). Diagnose feature enablement
with `scripts/cargo.sh tree -e features -i seeddesk-core` (builds nothing, bypasses pool
admission).

Identified release commands use stable logical registry paths with private physical Cargo homes
(mutable Cargo config is never shared). Cached registry files are linked; missing authenticated
archives/index records fetch locally even under a read-only shared cache. Passing runs retain
checksum-matching downloads and refreshed index records in `target/seeddesk-kept-crates`
(failures keep nothing; retention failures do not alter command result) and publish each kept
archive to the account's shared crate archive store (`scripts/crate_archive_store.py`;
[the shared build cache](#shared-pinned-native-source-archives)). Views first copy from that
store (lockfile-checked) what neither the account's Cargo cache nor the checkout's kept cache
holds. Because the account's Cargo GC may drop unpacked sources and archives its own commands
have not used lately at any moment—leaving links that cause `"File exists"` unpack failures—Cargo
runs under `cargo_cache_view.py --run`, dropping such links pre-start and, when Cargo fails after
a lockfile-named package went missing, dropping them and retrying at most twice (no other failure
retries).

`scripts/benchmark-release-builds.py` requires clean committed source, saves logs/JSON/text under
`.artifacts/release-build-benchmarks/`, and gives no acceptance evidence. It runs full production
once cold (fresh component targets; registry/page caches remain present and uncontrolled) and
once warm with exact paths/identities; one live security attempt covers both, with prechecks
outside timing.

Release executables are discovered from the output directory (new binaries need no broker
filename list). Runtime/fault build jobs validate completeness and identity; protected handoff
freezes the bytes. Source fingerprinting rejects tracked and nonignored changes during
`make check` except its permitted gate merge. Registry previews hand over only changed
payloads/catalogs, never a generation.

`make test-fast` validates apps and runs formatting, all-features Clippy, and Rust tests (omits
complete runtime builds, Python, and VM checks; not acceptance). Ordinary gate jobs, compiles,
and pool waits have no fixed wall-time cutoff; startup and protocol probes stay bounded.
Investigate suspected stalls with `inspect_gate` before cancellation
([gate reliability](MUTATOR_GATE_RELIABILITY.md)).

### Copying gate scripts into a fixture checkout

Use `tests/vm/gate_script_fixture.py` to copy real scripts into test checkouts (test inputs only,
never production artifacts):

```python
from gate_script_fixture import copy_gate_scripts

copy_gate_scripts(checkout, "cargo.sh")
copy_gate_scripts(checkout, "release-builds.py",
                  stand_ins=("cargo.sh", "mutator-lane.sh", "desktop-lane.sh"))
```

Reads without executing, copying transitive local Python imports and literal Python/shell/Make
script targets (external/stdlib imports stay environmental). Declare dynamic targets and
non-Python inputs beside consuming source (`# fixture-dependency: src/locations.conf`,
source-root-relative; directories recurse); keep source declarations current and never restore
hand-maintained dependency lists.

Assets retain exact bytes (including Python installed as payload) without hooks. `stand_ins`
stops traversal of fixture-owned programs (write recorders before execution). Existing data
survives; differing existing scripts need explicit stand-ins. For wrappers, copy the real program
closure first, then declare the replacement while copying the entry point. Repeated copies work
and preserve modes, shebangs, docstrings, and future imports. Copied Python entry points gain a
missing-module hook naming fixture/script before the original traceback (including `python3 -I`)
without changing status. `fixture=` refines labels; `source_root=` chooses an extended tree.
`test_gate_script_fixture.py` covers closure/declarations, stand-ins, modes, import errors, and
converted fixture declarations.

### What the Python runner owns for each test

`scripts/checkpoint_unittest.py` is a subreaper per job invocation: it reaps adopted orphans,
while direct children remain the test's responsibility to wait for and inspect. Each test gets
short-named temp storage below job scratch via `TMPDIR` and `tempfile.tempdir`.

After teardown/cleanups, the runner kills and reaps leftover processes/descendants via pidfds,
reports `LeftRunning` with counts and executable names (never command lines), then removes
storage. Uninterruptible (`D`-state) kernel-wait descendants cannot be killed by `SIGKILL` or
reaped and hold their lease/diagnostic wait until the kernel call returns. Unwaited zombies or
already-fatally-signalled processes are reaped without failing; pre-existing class fixtures and
interpreter multiprocessing helpers are excluded. Module/class leftovers check after final
teardown as `fixtures (<module>)`.

Fixtures still retire their own processes, including daemons. For a shell-led session (`pty.fork`,
`start_new_session=True`), stop the shell first, call
`process_scope.retire_session(leader, deadline=...)`, then reap its leader so its PID stays the
session identity until retirement finishes. Contracts: `PythonRunnerOwnershipTests` and
`RetireSessionTests` in `tests/vm/test_process_scope.py`.

## The bounded-wait margin record

Every VM layer records actual bounded-wait budgets, elapsed time, and remaining margin; use the
wait object as the single deadline authority:

```python
with bounded_wait(MarginKind.WINDOW_STATE, ACTION_OUTCOME_TIMEOUT) as wait:
    while not wait.expired:
        if observed():
            wait.matched = True
            break
        time.sleep(0.1)
```

`wait.remaining` bounds inner calls/polls using its module-installed clock (including timing
proxies/scripted schedules). `test_vm_margins.py` rejects new uninstrumented deadline
assignments; justified exceptions belong in its authoritative `UNINSTRUMENTED_WAITS` table.
Guest-side audio, relay, login-scope, SSHFS, and the out-of-layer host provisioning helper hold
local exemptions (enclosing host operations remain measured). Scope covers guest start, cases,
stop, and failure capture; pre-layer image-lock and cancelled-worker wait families
(`lock_acquisition`, `host_process_state`) are absent, not empty.

`MARGIN_BOUNDARY_SENSE` declares every `MarginKind` as deadline or settle (undeclared kinds fail).
Negative windows (`journal_quiet`: declared negative journal window; `frame_quiet`: display that
must stop changing) are never margin-ranked; they record held/disturbed counts and earliest
arrival ([wall-clock budgets](#wall-clock-budgets-on-a-contended-host)).

`.artifacts/vm-margins/<run>/margins.json` survives pass/fail/cancellation (no waits means no
document; repetitions retain per-trial records). Content-free identities combine
case/helper/call-site ordinal/family. Aggregates keep slowest sample and successful sample with
smallest remaining fraction (including remaining seconds and budget); `widest_budget_seconds` is
separate. Zero-budget calls are `unbudgeted`; never-satisfied waits are `never_matched` (not
margin-ranked—read them too: intended retry steps and broken observations look alike).

```sh
python3 scripts/vm_margins.py report .artifacts/vm-margins/desktop-0007
python3 scripts/vm_margins.py compare <earlier-run> <later-run>
```

`report` ranks margins, then never-matched waits and disturbed settles (`--kind` filters;
`--json` prints the document). `compare` matches identities, ranks margin loss, and marks budget
changes (stores no history/baseline; decides no acceptance). Each document reports sample count
and calibrated per-sample instrumentation cost/product as a calibration estimate (not a measured
whole-layer difference). Recording occurs outside poll loops without changing cadence.
## Profiling the gate

Observation never changes runner, selection, fixtures, worker count, failure rules, or status (`test_observed_gate_parity.py` checks parity). Each job keeps its 5 newest runs in `.artifacts/test-jobs/runs/<job>/<run>/` (`output.log`, `result.json` with verdict/status/check count/wall and CPU time plus VM guest/drive records, and `progress/`). Pool measurements and check history retain job costs/reasons; see [Comparing gate timings](GATE_PROFILE_COMPARISON.md).

- `make check GATE_PROFILE=1`: ordinary authoritative acceptance; the typed flag changes neither work nor retained records and grants nothing itself.
- `make test-all-profile` / `scripts/test-all.sh --full-repository`: selects every job, ignores and writes no proofs, with no Flake Gate refusal or acceptance. `PROFILE_MODE=heavy` adds nothing (diagnose Python with `make job`). Mutator brokers it in the normal KVM sandbox. Creates no build/flake proof, duration result, runtime/lab bundle, or preview state. A complete clean-commit chat run enters check history as scope `full`; a pass is the job-coverage reference, never a `make check` substitute.

Sealed frame directories must lie strictly below checkout `.artifacts/`; sealing creates missing directories and refuses host/source paths, parent traversal, and symlink escape. Names combine readable prefixes with exact-test/label digests (<255 bytes), keeping similar labels distinct.

### Keep-going Full Repository diagnostic

In a chat with a SeedDesk worktree, `make test-all-profile KEEP_GOING=1 [VM_KEEP_GOING=1]` goes
through the build broker and keeps its records below that worktree's
`.artifacts/test-jobs/full-repository/`; `RECORDS_DIRECTORY` is for host terminals:

```sh
make test-all-profile KEEP_GOING=1 VM_KEEP_GOING=1
make test-all-profile KEEP_GOING=1 RECORDS_DIRECTORY=/path/to/new/run
# Supervisor direct scheduler invocation:
python3 -B scripts/test_job_gate.py run --root . --full-repository \
    --keep-going --records-directory /path/to/new/run
```

- Refuses `--hand-over`, reads no proofs, and accepts nothing. `--record-proofs` (used by sandbox sweep) may record passed clean-commit jobs under ordinary keys while still running every job independently. Other default operations keep first-failure behavior; authoritative `make check KEEP_GOING=1` continues independent pending work and keeps ordinary proofs ([gate failure](#what-a-gate-does-at-a-failure)).
- `--vm-keep-going` / `VM_KEEP_GOING=1` requires keep-going and runs independent VM cases in fresh guests without altering definitions. The runner discards inherited diagnostic variables. Keep-going may restore exact checked builds via probed environment/output keys; plain Full Repository diagnostics compile to measure compilation.
- **Failures & skips**: Failed prerequisites produce `skipped` jobs naming direct and original causes. Under VM keep-going, failed app payloads (including stale outputs) become refusing stand-ins; cases needing them via declared closures are `dependency-skipped` with `failed_builds` (undeclared application sets require all apps), while independent cases run exact closures. Shared runtime failures skip the VM job; an all-app-skipped chain boots no guest and fails for zero executed cases, grouped under the build cause. Empty `tests`/`vm` jobs always fail.
- **Host, cancellation & exits**: Host-wide unusable conditions or exhausted storage stop new admission while active work finishes; local capability failures block only their consumers. Cancellation stops and joins active jobs. Exit codes: `0` pass; `1` candidate failure/dependency skip; `2` invalid options/preflight/existing-record-directory (before jobs start); `78` host; `128+signal` cancellation.
- **Records**: `RECORDS_DIRECTORY` reserves a new directory (relative to `--root`), or prints a unique `.artifacts/test-jobs/full-repository/` path. Persistent `DIR/jobs/<job>/<run>/` stores `job.json`, `output.log`, `result.json`, `progress/events.jsonl`, VM records, `vm-case-chain.json`, and `vm-failures/` (never pruned; does not replace 5-run retention).
- **Scope & Make**: App-only Full Repository diagnostics refuse keep-going, records, and VM keep-going; focused VM keep-going requires a SeedDesk worktree. Root Make accepts these options only as command-line assignments (not inherited environment); paths export literally, though nested Make may still inherit assignments via `MAKEFLAGS`.

#### The keep-going summary (schema 1)

After reservation, `DIR/summary.json` is written atomically even on pool refusal, exceptions, host failure, or cancellation; pre-reservation refusal writes no summary, and storage failure preserves existing records. No summary is acceptance.

- **Top-level**: `schema: 1`, `operation: "full-repository-keep-going"`, `commit`; `accepted`, `proofs_read`, `proofs_written` (`false`); `state` (`passed`, `failed`, `host-unavailable`, `cancelled`), `exit_status`, nullable explanatory `host_condition`; `started_unix_ms`, `finished_unix_ms`, monotonic `seconds` (including pool wait); dependency-ordered `jobs`.
- **Job entry**: `job`, `kind`, `depends_on`, `state` (`passed`, `failed`, `skipped`, `host-unavailable`, `not-run`, `not-judged` — ended without judging), `reason`; `blocked_by`/`failed_dependency` (dependency skips only, else null); `record_directory`/`run_record` (final-attempt absolute paths or null; a named missing verdict path does not establish existence); nullable `exit_status` (command) and `runner_exit_status` (runner, negative signal); final-attempt timings, nullable `executed_checks`, and `checks` map (retaining last outcomes including capability skips; a zero-test process may have status `0` and `failed` state).
- **VM & attempts**: Ordered `vm_cases` entries (empty for non-VM) record `segment`, `case`, `outcome`, `blocked_by`, `reason`, `replay`, `seconds` (`0` unstarted), including replayed prerequisites. Unstarted jobs have null timings/statuses and no checks/attempts. `attempts` retains every restore/recompile attempt with the same evidence plus `retry` and complete schema-1 `result` or null; final job fields refer to the last attempt. Restore misses are not candidate failures; results retain capability skips and VM drive records.

### Every job in a chat gate's sandbox

Host-only `make sandbox-sweep [COMMIT=<rev>]` builds this checkout's Mutator via `make job ID=build-runtime-mutator`, creates a detached worktree at `COMMIT` (default `HEAD`), and runs every job with keep-going and VM keep-going inside the exact gate sandbox (including KVM). It reads no proofs, records eligible passing jobs' ordinary proofs for reuse, accepts nothing, and copies records and VM evidence to `<git common dir>/seeddesk/sandbox-sweeps/<id>/records/` before removing private state and the worktree. Refuses inside a chat (whose gate already uses that sandbox).

### Brokered Full Repository flake soaks

```sh
"$SEEDDESK_MUTATOR_SOAK_CLIENT" --seeddesk-mutator-soak-client request EXACT_40_CHARACTER_COMMIT RUNS STAGGER_SECONDS
"$SEEDDESK_MUTATOR_SOAK_CLIENT" --seeddesk-mutator-soak-client status OPERATION
"$SEEDDESK_MUTATOR_SOAK_CLIENT" --seeddesk-mutator-soak-client status OPERATION --follow
"$SEEDDESK_MUTATOR_SOAK_CLIENT" --seeddesk-mutator-soak-client cancel OPERATION
```

- **Request & approval**: Target commit must exist using its full lowercase 40-character ID; `RUNS` 1–8, `STAGGER_SECONDS` 0–3600. Raises a trusted card and starts nothing. Only **Start soak** authorizes that exact displayed digest: click, or hold Enter for 1 s after its keyboard ring arrives (chat text, Space, reflex/already-held Enter do not approve). **Deny**/Escape terminates all members without a worktree; parameter changes require a new card ([Mutator keyboard navigation](ACCESSIBILITY.md#the-mutator-window)).
- **Execution**: Approved members get detached worktrees with separate targets, records, logs, and failure namespaces, staggered earliest start times, and at most 2 active within the aggregate background CPU partition. Each runs the light `make test-all-profile` diagnostic regardless of changes.
- **Status & records**: Read-only status reports operation phase (`awaiting_approval`, `preparing`, `running`, `cancelling`, terminal), member identity/ordinal/phase, sampled load, minimum available memory, pressure, timestamps, exit/outcome, and evidence paths. Completed records live in `.artifacts/flake-soak/<operation>/<run>/` (`jobs/`, `vm-failures/`); a later request retires the prior operation's output.
- **Cancel, containment & restart**: Cancellation needs no approval: queued members become terminal, active groups are killed/reaped, and worktrees retired. Parent-death signals and Bubblewrap `--die-with-parent` contain launchers; atomic broker state stays outside sandboxes. Restart validates PID/start ticks, kills only matching groups, derives worktree paths from frozen identities, marks unfinished work interrupted, and never resumes or duplicates approval. Soaks write/reuse no proofs, acceptance, duration, bundle, publication, or Try/Merge state.

### Differential Rust feature coverage

`make test-feature-coverage` compares executed compiler source regions across root/Desktop feature configurations. It does not run from `make test-all` or `make check`, creates no acceptance evidence, and does not independently authorize shortening or skipping the authoritative matrix.

- **Runs & universe**: Four isolated release `--tests` runs via `scripts/cargo.sh` cover the root matrix and `seeddesk-desktop` (each with all features and no default features) using private targets, coverage instrumentation, no incremental compilation, retained dead code, and no `cfg(coverage)` (ordinary builds/gates stay unchanged). First-party universe: root `src/`, `tests/vm/`, Desktop, UI, core, and other root-matrix crates; discards build-time profiles, generated target sources, and registry/toolchain/dependency sources.
- **Tooling**: Only the pinned Rust release's `llvm-profdata`/`llvm-cov` may decode its raw profiles (no system LLVM fallback). `scripts/cargo.sh install-toolchain` installs the pinned component; if missing, install manually (the diagnostic never installs/updates tools and retains dependency, lockfile, age, and security policy):

  ```sh
  rustup component add llvm-tools --toolchain "$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)"
  make test-feature-coverage
  ```

  Missing, mismatched, or partial tools produce an unsuccessful `unsupported` report, never empty-set comparison.
- **Outputs & privacy**: Each `.artifacts/feature-coverage/` run retains `summary.txt` and stable `coverage.json`; binaries, raw/merged profiles, Cargo JSON, and unsanitized LLVM exports are temporary (best-effort post-projection cleanup). Each report contains no source text, source paths, function and test names, arguments, compiler diagnostics, and test content. Resolve local IDs only when investigating:

  ```sh
  python3 scripts/feature_coverage.py locate --root "$PWD" SOURCE_ID_PREFIX
  ```

- **Metrics & validity**: **Instrumentation common/exclusive** distinguishes regions instrumented in both configurations from those in only one. **Coverage common/exclusive** distinguishes execution in both from execution in one, separating regions the other matrix instrumented without executing from uninstrumented ones. `status: complete` requires all four matrices passing, profile-count/binary-ID checks, successful projections, and unchanged source; test/tool/schema/profile/binary failure, interruption, or source movement makes affected comparisons unavailable. Partial coverage is collection evidence only and is never reported as equivalence. Stable dirty runs carry a fingerprint (retain that exact tree or measure a clean commit for reconstructible evidence).
- **Limits**: Region coverage proves neither semantic equivalence nor future behavior: no branch coverage; identical macro spans/monomorphizations coalesce; uninstantiated generics, generated source, and build-script execution are excluded. Informs human review only, never test registration or coverage policy.

### Explicit Desktop test lists

`build-rust-desktop-no-default-features` and `build-rust-desktop-all-features` (plus `build-rust-desktop-libraries-no-default-features` and `build-rust-desktop-libraries-all-features` for extracted libraries) compile every Desktop test target. Execution registers separately in `crates/seeddesk-desktop/test-lists/normal.toml` and `features.toml` respectively: each `[[target]]` names Cargo `kind`, `name`, and exact `tests`. Add new tests to the appropriate list in the same commit and explain deliberate dual execution at registration (Rust declarations never auto-register). Stale/invalid entries fail with target, configuration, and names; no equivalence proof or fallback full-suite execution exists.

- **Compiled check**: Each of these builds runs `scripts/desktop_test_registration.py` after compilation/cache restore, listing every recorded target in both configurations (including unregistered/empty-list targets) and rejecting tests absent from both lists and applicable exact `exemptions.toml` entries. Listing runs and registers no tests.
- **Pre-compile source check**: `scripts/desktop_test_sources.py` reads each family package's test-enabled Cargo targets, `mod`/`#[path]`/`include!` tree, and `#[test]` libtest names (matching `scripts/check_identity.py` for Flake Gate). Refuses undeclared registrations/exemptions (renamed, removed, moved-out) and unregistered/unexempted declared tests (naming the file). `make tree-check` (first step of every gate and Flake Gate) runs it when changes touch a Desktop family package, `test-lists/`, or `family.json` against base; `make job` (including inside `make focused`) runs it on the whole tree before queueing any job whose closure includes a Desktop test build. Ignores configuration so it never refuses what both builds accept; the compiled check stays authoritative (e.g., macro-generated tests).
- **Exemptions & policy**: Each `[[exception]]` names `kind`, `name`, exact `test`, nonempty `reason`, and `configurations` — allowed only for subprocess helpers, opt-in workloads, or identical assertions run in another target. Wildcards, stale tests, missing reasons, and simultaneous registration/exemption fail; `#[ignore]` grants no exemption. `make tree-check` requires execution jobs for nonempty lists and registration checks on both builds without compiling or reading stale outputs. Diagnose with `make focused CMD='make job ID=build-rust-desktop-no-default-features'` (or all-features); `py-desktop-test-registration` covers policy.
- **Scope & execution**: `normal.toml` covers shell/rendering, protocols/services, portals, printing, devices, session-bus lifetime, and generation handshake; `features.toml` is empty (current injected faults live outside these targets), though both compile with distinct production/fault identities. Jobs run one recorded target via `scripts/test_job_rust.py --test-list`, native libtest scheduling, and normal runtime. Ignored performance/gallery workloads stay opt-in; parents invoke image-decoder/SSHFS/other child helpers; shared document-service identity assertions run only in the holder with the same implementation. Flake Gate selection remains separate; feature coverage runs all four full matrices independently of these lists.

## The job gate

Files explicitly map changes to Test Jobs; shared proofs avoid repeating jobs whose declared keys match (mapped files, job definition, host profile, pinned compiler, capabilities, declared upstream `host_needs` — not unmapped transitive sources or unkeyed host runtime details). `scripts/test_job_gate.py` runs the gate; SDScheduler alone selects pending jobs, keys them, and reads/writes proofs ([GATE_RESOURCE_SCHEDULING.md](GATE_RESOURCE_SCHEDULING.md#job-selection-keying-and-proofs)), which `scripts/gate_plan.py` queries. `test_job_model.py` reads/validates definitions and mappings, `test_job_runner.py` runs one job, and `scripts/test_jobs.py` is the CLI.

Input format `git-mode-and-blob-v2` hashes sorted committed `[path, mode, blob]` entries (including repository-app modes); mode-only Git changes invalidate mapped jobs. Working/empty trees receive no proofs. Definition keys and Flake Gate content-only keys are separate.

### Jobs and their mapping

- **Root `TestJobDefinitions.json`**:
  - `jobs`: ordered IDs with root-relative Bash `command`, `kind` (`build`, `check`, `format`, `tests`, `vm`), human `description`, optional earlier-only `depends_on` (prevents cycles; list order is default execution order), `skip_hashing`, `host_needs`, and optional positive `memory_mib` (lowers enforced whole-job memory ceiling without exceeding standing ceiling; alters recipe/proof identity).
  - `groups`: named job lists, referenced as `@<name>` only by declared hubs.
  - `hub_files`: files/directories (trailing `/` covers subtree) allowed to name groups (manifests, shared code, gate/harness entry points); other files name jobs explicitly.

- **Host environment (`config/host-requirements.json` & `host_needs`)**:
  Profiles supply `test_environment` packages; exact installed versions enter output identities/checked recipes, while verdict/flake keys use profile ID (trees without this file key no host packages). Job `host_needs` map neutral need IDs per distribution: verdicts retain upstream versions/epochs without distro revisions (Debian/Ubuntu `[epoch:]upstream[-revision]`, Arch `[epoch:]pkgver-pkgrel`), outputs keep exact versions, and all alternatives plus "not installed" are represented. Declare what a job builds/links/runs against; VM jobs omit `host_needs` (guest libraries enter VM image keys). Needs are environmental, not definition keys; `make tree-check` refuses undeclared needs. Unreadable databases/profile gaps fail probing; only comparison trees (base/trial merges) use explicit placeholders for removed/unknown needs to gate coordinated renames/removals.

- **Apps, slots & templates**:
  `app_job_slots` inserts each declared app job family after its root slot: built-ins precede repository definitions (sorted by definition path within each group; local jobs retain declared order). Each `apps/<id>/TestJobDefinitions.json` holds only `standard_jobs`, `jobs`, `groups`; IDs must start with their family plus app ID (optional suffix), and dependencies may name earlier own jobs or root jobs preceding the slot. Root jobs can depend on whole app groups without naming apps.
  `app_job_template` expands standard jobs from `uses` (reached SeedDesk crates), `formatted` packages/suffixes, `unit` invocations, and exact `tests` targets/suffixes, filling `{app}`, `{directory}`, `{suffix}`, `{package}`, `{target}`, `{unit_arguments}`/`{unit_commands}` (`each` expands packages/targets; `{uses}` expands only defined root groups). A unit command testing only a used shared crate (`-p <crate>`) belongs to its shared build instead. Expanded jobs precede custom jobs; custom groups augment them. Rust/Python readers share `scripts/app_job_template_fixture.json`.
  All per-app checks belong in this template: `check-app-<id>` reads catalog inputs, Cargo binary, Makefile/lockfile, applicable license/notices policy, release recipe (external apps require `SEEDDESK_ROOT`), and performance declarations without building; payload builds probe identity and check listed interactive apps for the frame-monitor mark; app test builds verify declared workloads are real ignored tests (`scripts/app_checks.py`, `scripts/test_job_apps.py workloads`).

- **App interfaces & shared-crate groups**:
  `app_api_crates` defines the allowed package interface: app dependencies use interface names resolved by `scripts/cargo.sh`/`scripts/app_api.py`, never paths outside the app (`make tree-check` enforces this; see `docs/agents/reference/APPS.md`). `app_facing_jobs` is the root-job interface: `app-catalog` checks layer identity, claims, and unique titles (letting a configured repository app shadow a same-ID built-in only for a move-out; the installed desktop refuses it beside one), and `tests-shared-<crate>` runs shared tests. Only built-in apps may additionally name SeedDesk jobs that actually exercise them.
  SeedDesk mappings never name app jobs (fleet inputs use family groups). Shared-crate inputs use `@app-payloads-using-<crate>` and `@app-test-builds-using-<crate>` (direct/transitive consumers), `@app-lockfiles-using-<crate>` on `Cargo.toml` (consuming lock checks), `@app-tests-of-<crate>` (shared-crate tests), and `@app-checks-exercising-<crate>` wherever app tests can observe behavior (including UI/input/theme/font changes, excluding test helpers, lockfiles, notices; test-only modules name only the shared test group). Every app-facing crate and reached `seeddesk-gpu` is a hub; test-only crates declare required groups but omit payload jobs from file mappings. Template `standard_jobs.uses` joins consuming payload/test builds and test runs automatically (only consuming apps' own Clippy/format jobs may be added where they compile those crate files); `make tree-check` validates required jobs and consumer membership, so dependency changes update only the app's declarations.

- **Shared-crate testing**:
  No app joins `@app-tests-of-<crate>` (it contains exactly the root shared build and test jobs). `build-rust-shared-<crate>` compiles shared tests in consuming apps' graphs, grouping by Cargo-reported package/version/source, features, profile, and executables (identical graphs share one run; unexpected relinks or one executable shared across distinct graphs fail); `tests-shared-<crate>` runs each graph once, and app builds never compile/run them. Every reached app's manifest/lockfile maps to that test job (unreachable declarations fail). Shared crates with dev-dependencies instead use their own workspace/lockfile in one explicit `package-workspace` test context while normal consuming production/test/Clippy graphs still run; the wrapper routes isolated `-p <crate>` tests there and refuses mixed selections or consumer feature requests. Crates without dev-dependencies keep per-graph testing.

- **`skip_hashing: true` & build keys**:
  Always runs when pending, proof or not. All builds carry it because outputs are local: a pending reader pulls its build regardless of proof. A build's pass (compiled or restored) still records a proof of its key (its run carries no key), deciding only whether the build is pending on its own: build-only inputs (test list, patch, workload declaration) are checked until the key passes, and an unchanged canonical gate starts only readers' and hand-over's builds. Externally changing checks (OSV, host preflight) carry `skip_hashing: true` and read/write no proofs. Because a proven build re-runs only for a reader, its key must cover what it compiles (sources, linked crates, manifests, lockfile, build-path scripts); `tests/vm/test_test_job_coverage.py` tracks builds where review found gaps (fault twins, Calculator's footage build, theme validator, fault compositions, checked test builds' scripts).

- **Directory mappings (`tjm.json`)**:
  Each tracked-file directory has `tjm.json`; files explicitly name clearly affected jobs (`"flake": true` for test-only files; `"jobs": []` valid when affecting no job, including unread docs). Do not infer from imports/call graphs; omit uncertain jobs and widen when observed failures prove missing coverage. Mapping/definition files have no own entry (key changes account for them). App files use own/app-facing jobs plus built-in integration consumers; follow AGENTS.md's mapping requirements. Infrastructure merely traversed by all jobs maps to its tests plus one cheap representative per entry path (Python, Rust, VM, root/shared compilation, formatting, OSV) without broad groups; app Makefiles share the app-manifest path (needing no extra app job), and the full flake hunt remains the backstop.

- **Tree validation & coverage checks**:
  `make tree-check` / `scripts/test_jobs.py check` runs before every gate over tracked/untracked files (`--all` reports all problems; `--under PATH` narrows reporting). Rejects missing/stale entries, unknown jobs/groups, groups outside hubs, empty/untracked hubs, duplicate/out-of-order dependencies, builds without `skip_hashing`, proofable jobs not directly named by a file, and unused Rust dependencies. Enforces Python/Rust/format/app/shared-doctest/VM coverage, exact test exemptions, one job per acceptance case, no stress cases, `tests`/`vm` kinds for executing tests/guests, required app-facing jobs, app manifest/performance checks, and notice-check mappings for every file third-party notices read from.
  Against the checkout base, tree-check runs early Clippy (`scripts/clippy_early.py`) on changed Rust files selected from declared Clippy job commands (partial scan — Makefiles can ask Clippy to lint extra packages; early rules must stay silent where source text cannot establish the same refusal as Clippy) and the theme ratchet (`scripts/theme_ratchet.py`) when a package's interface literal counts rise or a manifest/baseline changes; checkouts without a base leave both to their jobs. If Clippy accepts code an early rule refuses, repair `scripts/clippy_early.py` (`tests/vm/test_clippy_early.py` holds Clippy-confirmed cases). `python3 scripts/check_history.py --job-coverage` compares registrations against the newest completely observed passing full run whose commit is contained by `HEAD`, naming executed checks lacking jobs.
### Which jobs a gate runs

A verdict key hashes (canonical JSON + SHA-256) the job's execution identity, verdict environment, sorted mapped `[path, committed mode, blob]` inputs, and ordered dependency definition keys. Definition keys cover recipes/dependency definitions only, never source inputs (recipe changes reach consumers; source changes reach only explicitly mapped jobs), and contain no environment.

Verdict environment includes profile, upstream host needs, capability context, and full `rustc -vV` identity from the keyed tree's pin (older trees use stable). Equivalent compiler aliases key alike; missing releases in comparison trees key as unavailable. VM verdict image identity uses a fixed placeholder SSH key + cloud-config (provisioned caches retain the real key's identity). Build/output keys instead retain exact installed versions, compiler, and capabilities. `checks_inputs_of` shares mapped source inputs, never build output keys.

Pending selection compares `HEAD` with its base (deletions, mapping edits, merges/reverts/rebases follow these rules; unchanged proved inputs stay reusable):

- **Ordinary jobs & builds**: changed key (new jobs count as changed) and no stored proof (builds by their own proofs).
- **Outside-world `skip_hashing` checks**: changed key regardless of proofs.
- **`built_when_needed`**: only via pending consumers or handover; its `checks_inputs_of` job covers the same inputs plus its own mappings.
- **Dependencies**: every `skip_hashing` dependency, plus others unless already proven.
- **Chat base**: merge base with `SEEDDESK_MUTATOR_BASE_BRANCH`, or declared `SEEDDESK_MUTATOR_BASE_OID` if that branch disappeared; a rewritten-away recorded base permits the merge base without descent checking. Merge manager uses `SEEDDESK_GATE_BASE_OID`. Missing declarations or invalid descent refuse (never infer canonical).
- **Undeclared linked worktree** (`gate_plan.private_worktree_base`): `git merge-base HEAD` with primary checkout's `HEAD` read via the common directory (no branch name written anywhere); no base if `HEAD` already lies on that history (a pinned canonical commit gates like canonical); no shared history refuses. Undeclared `SEEDDESK_ISOLATED_VALIDATION=1` gets no base.
- **Canonical** (no base): every unproven job (builds included) plus every outside-world check with reason kind `canonical` (“it checks what changes outside the repository (advisories, this host), so it runs every time”).
- **Dirty SeedDesk checkout**: runs all jobs with no proof reads/writes. Only modified/staged/untracked files count as dirty, never ignored.

Pending lists use definition order with prior failed jobs and prerequisites first; live scheduling may reorder ready jobs.

`make gate-info` builds/tests/gates/records nothing and works during a gate. It reports readiness (clean committed snapshot and Mutator broker environment), base/store, pending causes/groups, per-kind counts, and measured time/write estimates (unknowns stay unknown). `make gate-info GATE_INFO_FORMAT=json` emits `offer` and `test_jobs` (`estimate_seconds`, `estimate_written_bytes`, `unmeasured`, `unmeasured_writes`). The trusted broker supplies the actual offer (also carried by accepted output, parked success wakes, and `inspect_gate`): Try (preview or disabled reason), Merge documentation, Merge untested (stable paths or walk refusal), manual integration reasons, or no offer and why; outside Mutator it reports no offer, explicitly identifying an older host. Exit 0 means inspection succeeded, not readiness or offer—read the answer.

### A child using a clone instead of its coordinator's app branch

Before gating, inspect `make gate-info`'s app source summary. Unopened child repositories use configured clones even after merging the coordinator's SeedDesk branch. When the coordinator's app tip differs, text/JSON (`test_jobs.app_repositories`, standalone `app_repositories`) and pre-pool gate/Flake Gate summaries compare pinned commit vs. declared coordinator branch (without assuming ancestry) and emit:

```text
Warning: asset repository <name> uses the clone at <full commit>; this chat's coordinator branch <branch> is at <full commit>. Call open_worktree(repository="<name>") to inherit the coordinator's app branch.
```

Equal tips, absent/unreadable branches, opened child worktrees, and non-child chats are quiet. Open the named repository to inherit the committed coordinator tip when needed; never edit its clone. This warning never refuses, switches, opens, or merges source, changes no job/proof rule, and is separate from compatibility advice below.

### A clone that needs a newer SeedDesk

`scripts/repository_compatibility.py` consults `repository-builds/` (each app commit's first fully passing SeedDesk/asset-repository pair). For an unopened clone reached by pending work, if `HEAD` lacks that recorded SeedDesk commit and any file below an app-facing package changed since their newest common commit, `gate-info` (including JSON `app_repository_compatibility`) and pre-pool output advise:

    Asset repository <name> at <commit> needs a newer SeedDesk than this commit: ...
    Merge canonical before gating: git merge <canonical commit>

App-facing packages are every crate `app_api_crates` offers at the recorded SeedDesk commit plus every SeedDesk package reached transitively by path (including newly added packages), covering each full package directory (`src/`, build inputs, manifests—new public functions can leave `Cargo.toml` unchanged yet break compilation on older checkouts; manifest/feature edits can cause osv `Cargo.lock`/manifest mismatches or `--locked` lockfile update refusals).

Merge the exact named commit. This conservative advice changes no jobs, refuses no work, does not prove an app uses the changed API, and is repeated by any failed job. Once `HEAD` contains the recorded SeedDesk commit, no warning prints even if canonical moved further. Opened repositories, non-chat runs, and unrecorded commits receive no warning; missing/unreadable first-build evidence stays unknown (never guessed), and check history is informational only (never supplies gate decisions).

- `make tree-check`: gives the same context; when all problems lie in unopened clones, exits `3` and explains chat entries cannot repair them.
- Flake Gate: runs the same pre-pool check for clones reached by selected builds, repetitions, and pending lint checks.
- Style gallery (including `make focused CMD='make style-gallery …'`): runs the same preflight when selected areas include repository apps, printing the required merge before pool admission and rendering.
- Fleet diagnostics: may reuse `repository_compatibility.diagnostic_findings(root)` for the trusted host's unopened clones without planning a gate or writing proofs.

### The proof store

Proofs are two plain line files (one 64-hex key/line) shared by chats, merge manager, and canonical, written only by SDScheduler (`sdscheduler/src/proof_store.cpp`) under each file's exclusive lock:

- `<common>/seeddesk/sdscheduler/proofs.txt`: passing job keys appended immediately on pass (failures write none; presence = proof), plus one line per gate-accepted app (hash of SeedDesk commit, asset repository, app commit, and app) letting the builder reuse that app's payload without re-running its jobs.
- `proofs_flake.txt` (beside it): one line per passing Flake Gate run of a flake key, max 5 (5 lines satisfy the 5-run smoke threshold, not statistical proof of flake-freedom). A failed run deletes all lines of its key; runs started before that key's latest failure (remembered by SDScheduler while running) count for nothing. A person's manual sign-off of a whole proof writes the lines it lacks, or one line for one pass, as indistinguishable lines in shared `proofs_flake.txt`; nothing records that a person signed off.

At 200,000 lines, the oldest 100,000 are dropped in one atomic locked rewrite; nothing else ages them. SDScheduler loads `proofs.txt` into memory at startup and answers `proof-status`, `flake-status`, and `repository-acceptance` with presence and (for flakes) run count. `<common>/seeddesk/proofs/repository-builds/` holds each app commit's first fully passing SeedDesk pair strictly for the "merge canonical first" advice. All of these are verdicts, never outputs.

The separate writable tree-check cache (`<common>/seeddesk/tree-check-cache/`, `SEEDDESK_TREE_CHECK_CACHE`) stores:

- `tree-checks/` (`scripts/tree_check_memo.py`): tree-check passes under the digest of everything the verdict reads (each read once for key and verdict): every listed file of the checkout and each composed asset repository (kind, executable bit, symlink target, content), every unlisted importable entry below `scripts/` and `tests/vm/`, the interpreters, the composed base, and which composed repositories remain as their bases had them.
  - The check and its VM registry probe compile the checkout from sources, never bytecode beside them; a pass is taken/kept only when every loaded module compiled from the exact source its key read. A repository with replacement objects gets no key.
  - Gate, Flake Gate, and Full Repository diagnostic tree checks take a kept pass matching their exact tree (`check --kept`); Flake Gate keeps none because its program reads what no key holds before its check. `make tree-check` by hand always scans.
  - The key is read before the check and from a fresh listing after; only passes whose two readings match and found every file, link, and directory unchanged (inode, size, mode, change time) are kept. Catching edit-and-revert between readings relies on multigrain timestamps (local `ext4`/`xfs`/`btrfs`/`tmpfs` on Linux 6.13+) and cannot guarantee detection within one coarse timestamp tick on older kernels or coarse/network filesystems.
  - No pass is taken/kept if anything keyed changed after start (a rule may read a file on import), if a key is unreadable (explains why; an entry disappearing during either reading is a tree change), or if any process opened, listed, loaded, or ran anything outside the key (enforced via an audit hook inherited by scan workers; git runs count only where the key holds their answer as the check read it; violations explain why, keep nothing, and reach the same verdict). The hook cannot see metadata reads, module absence, unwatched calls (e.g., the host's name), opens relative to a directory descriptor, or what the two probe programs read; the check must not decide by them. The 256 most recently used stay.
  - Any test reaching a kept pass must check a fixture tree with its module fixture's private checker (`tests/vm/kept_pass_fixture.py`), never the job's own checkout (written concurrently by other gate jobs); `make tree-check` refuses violations (`scripts/kept_pass_checker_check.py`). The fixture fails: a key of the job's checkout however spelled; a started program naming a store that runs the job's scripts or checks its checkout (judged by its words and each command of a shell line among them—not shell expansions or what a started program starts—unless named `standing` by the rule); and a shared kept-pass test case run in a module without the fixture.
- `tree-check-pairs/` (`scripts/tree_check_shadow.py`): each whole-file rule's per-file result keyed by code, rule, settled context, path, and content. Gate scans reuse verified `(rule, file)` results on matching code/settled context/content, scan only changed/uncached files fresh, record counts under `records/`, and keep updated entries. `make tree-check` by hand always scans fresh; any cache read/write fault falls back cleanly to a full fresh scan. `python3 scripts/tree_check_shadow.py summary STORE` sums the records.

Gate sandboxes receive `SEEDDESK_PROOF_STORE` (`<common>/seeddesk/proofs/`) read-only (SDScheduler alone writes proofs); given none, a gate reads/records no proof. Canonical, linked-worktree private gates, and undeclared-checkout `make gate-info`, `make flake-gate`, and `make flake-gate-info` name it explicitly. Every gate (including linked worktrees and `make flake-gate`) takes and keeps tree-check passes in `<common>/seeddesk/tree-check-cache/` (`SEEDDESK_TREE_CHECK_CACHE`), never in the proof store. Agent sandboxes see it read-only; no default exists, jobs never inherit it, and Rust/Python runners strip it so tests cannot plant trusted proofs. Missing/deleted proof files are safely empty and regenerate. Proofs never supply build outputs.

Both compared trees use the current host, so host changes alone create no pending work (Flake Hunt exercises updated hosts independently). Proofs match declared job keys (mapped files, job definition, host profile, pinned compiler, capabilities, declared upstream `host_needs`) and travel between same-profile/arch hosts: unmapped transitive sources, stripped distribution revisions, kernel versions, and `test_environment` packages (including Mesa runtime packages on non-build test verdicts, recorded only in build output keys) do not invalidate test verdict proofs, while differing compiler, capabilities, or declared upstream `host_needs` invalidate relevant reuse.

SDScheduler keys each clean run when planning the request, supplies `SEEDDESK_JOB_KEY` and `SEEDDESK_JOB_ENVIRONMENT`, and records its pass under those exact values; the gate neither probes the host nor keys jobs itself.

### Running a gate

`make check` and `make test-all` call `scripts/test-all.sh` to:

1. Validate definitions/mappings before building.
2. Refuse outstanding required Flake Gate proofs for chat/merge-manager ranges.
3. Check host packages (missing packages return status `78` with an installation command).
4. Measure writable backing filesystems against declared [disk needs](MUTATOR_GATE_RELIABILITY.md#disk-admission-and-recovery).
   - Linked-worktree private gates then run owed Flake Gate runs (`flake_gate.py ensure`: no-op while all proofs stand, else `make flake-gate`'s runs outside the gate's observer; a stop names `make check` or `make test-all` to resume).
   - `make check` hands its starting commit (`--accepts-commit`) to this step and the job gate: any checkout change since is refused (never skipped or planned as the dirty diagnostic, as an edit undone before closing checks would evade them). Plain `make test-all` names no commit: uncommitted changes owe no runs and the job gate runs its dirty diagnostic.
   - After jobs, `make check` runs `flake_gate.py check --after-gate` and accepts nothing while any flake proof of its commit is outstanding.
5. Run pending jobs through the pool in separate runner processes, recording proofs immediately on pass.
6. Build the launcher's required [handover](#what-a-gate-hands-over-and-what-try-previews).

Zero-test `tests`/`vm` jobs fail. Except format jobs, identical keys running elsewhere are awaited (success shares proof; failure causes this gate to run it). `make check` then publishes: canonical stages the `Super+W` candidate and retains clean runtime/components for new chats; Mutator records exact-commit acceptance; linked-worktree private gates publish nothing beyond their proofs. Nothing pending is explicitly accepted without a job. `make test-all-profile` runs every job with no proofs or acceptance.

### Which gate machinery a gate runs

Gate machinery is `scripts/test_job_gate.py`, its imports, the SDScheduler client, and the runner. It resolves its own tools from its own directory and reads everything judged (apps, sources, job definitions, mappings, recipes, tests) from `--root`. Only files listed in `CONFIGURATION` in `scripts/gate_machinery.py` are read beside its scripts; `tests/vm/test_gate_machinery.py` plans a gate from scripts copied outside the checkout and fails on any other beside-script read.

For `make check` alone, a chat's build broker binds canonical's read-only exact-commit copy (`canonical-source/commits/<commit>/`, never the moving `current` link) into the gate sandbox via `SEEDDESK_GATE_MACHINERY` and `SEEDDESK_GATE_MACHINERY_COMMIT`, delivering landed machinery fixes to chats immediately. Before planning, `scripts/test-all.sh` calls `scripts/gate_machinery.py select`, picking canonical's copy only when all hold:

- the offered copy is readable;
- `git merge-base HEAD <commit>` succeeds and the branch changed nothing under `scripts/` since that merge base (uncommitted/untracked files included);
- both sides declare the same `RECIPE_INTERFACE` in `scripts/gate_machinery.py` (bump whenever the machinery/checkout recipe script or record contract changes).

Otherwise the branch's own machinery runs (always used by Flake Gate, diagnostics, merge manager, and canonical). The gate log states once which ran and why. Since canonical retires a copy an hour after moving past it, `select` copies `scripts/` and configuration into `target/gate-machinery/<commit>/` (keeping a complete copy of the same commit, removing others) and runs from there. Both the initial run and mid-gate merge restart use the chosen machinery; the re-executed merged `test-all.sh` selects again, switching to the branch's if the merge brought changed scripts. Jobs never see the offer.

### Sources that move while a gate runs

After each pass, the gate confirms planned sources still stand:

- **SeedDesk and opened app worktrees** (gate-owned): any commit/edit refuses that pass and later ones, names checkout/repository/planned/found identities, keeps no proof/output, and instructs restoring the clean revision before another `make check`.
- **Unopened configured clones**: pinned before planning by `scripts/asset_repository_pins.py` into read-only `target/app-repository-snapshots/<name>/<commit>/` (own packed Git objects, no alternates, without writing clones). Gate reads, tools, and job links use that snapshot throughout, unaffected by live clone movement, repack, or GC. SDScheduler (running no Git in gate-written trees) receives each pinned repository as its clone path + pinned commit and reads that commit there (held because pinning packed from it; clone movement is irrelevant, Git handles repacks, and rewound commits stay reachable via reflog). Snapshots reuse by commit and retire on a different commit. Empty, dirty, or submodule-holding clones stay live with an explicit reason. Flake Gate and `make vm-build` pin identically.

If a pinned snapshot or its job link changes, only jobs reaching that repository lose proofs/outputs; others continue. Links re-establish at job start, though checks cannot detect a link changed and restored between observations. Leave the worktree to its gate: concurrent app diagnostics can change links or compile live clones into shared targets. Merge manager, canonical, and hunt own every configured repository and reject movement instead of pinning clones.

### What the machine needs

`config/host-requirements.json` (account) and independent `root/config/host-requirements.json` declare host requirements: `install` covers builds/launch; `development` adds test/gate tools. `sudo make run-fast` (or `sudo make run`) installs both; `make check` and `make test-all` run as the account. Alternatives may satisfy mutually exclusive packages. Exact `test_environment` versions identify outputs.

Host setup creates local `seeddesk-host-install` / `seeddesk-host-development` dependency archives outside the checkout and installs via the native package manager (`--allow-downgrades` for unordered SHA-256 versions covering dependencies/owned files, not prose/order; `--no-remove` to protect packages). Claims include present packages and alternatives (existing apt marks survive on apt hosts); `development` depends on `install` without pinning its version and owns additive PulseAudio user-unit conditions preferring PipeWire (no maintainer scripts or global masks). [UNINSTALL.md](UNINSTALL.md) covers claim removal/legacy marks. Account `scripts/cargo.sh install-toolchain` selects its pinned Rust compiler; privileged builds select theirs independently inside `root/`.

Run goals check claims before compiling; gate preflight refuses missing packages before jobs, and controller preflight embeds the same list. Native X server and spawner receipts include toolchain package versions (plus `rustc -vV` for spawner) and rebuild on mismatch. Verdict/output keys use their profile/upstream/exact-version contracts. `test_host_requirements.py` checks shared repair messages and fake-tool installation.

`make fresh-install-test` verifies first installation on a fresh Linux Mint VM via host terminal or chat KVM broker when that workflow changes; it is neither a Test Job nor acceptance (see [fresh-install](FRESH_INSTALL.md)).

### What a gate does at a failure

Default first failure stops new starts and immediately prints the message, full log path, last 200 lines, and separately bounded failed-test diagnostics. Active jobs finish and keep proofs; failed/unstarted jobs remain pending. Merge-manager automatic repair uses encountered failures under this same rule.

```sh
make check KEEP_GOING=1
```

Authoritative keep-going retains ordinary selection/keys/runners/admission/final checks, reports failures immediately while independent pending jobs continue (failed dependencies' descendants stay pending; passing proofs survive for repaired commits), and closes with failures, first recognized cause, and full logs. Failed gates never hand over, publish, or enable Try/Merge; canonical refresh cannot replace a failed verdict. Cancellation, source conflicts/movement, and host-wide conditions still halt admission. It retries nothing, continues no failed VM chain, and bypasses neither Flake Gate nor required checks. `KEEP_GOING=0|1` is CLI opt-in, combines with `GATE_PROFILE=1`, travels as a typed broker option (including app-only workspaces), and requires an updated host. Host equivalents: `scripts/test-all.sh --keep-going`, or `python3 -I -B scripts/test_job_gate.py run --root . --keep-going` after ordinary validation. `--records-directory`, `--record-proofs`, `--job-kind`, and `--vm-keep-going` remain Full Repository diagnostic-only.

Failure extraction (chunked reads avoiding whole-log/line allocation) keeps Rust panic/libtest, compiler/C++, Python FAIL/ERROR names/locations/exception text, the last failing `make` step (with preceding diagnostic lines and report paths), and collapsed empty Rust test selections labelled separately from executed test failures, independently of trailing successes. Duplicate excerpts collapse with a repeat count. Limits: ≤8 distinct failure blocks (~1.8 KiB each / 8 KiB per job), reserving room for the last failing `make` step, keeping both ends of long blocks/lines, explicit omissions, and complete log links. Live excerpts are evidence only; final job status/verdict decides outcome. Mutator retains ≤8 KiB separately (also preserving the last failing `make` step when earlier blocks fill that budget), exposed as `failure_diagnostics` in inspection and included in failed wakes without repeating framed blocks in the closing ordinary tail, immune to later output; park confirmations stay small.

```sh
python3 scripts/test_failure_diagnostics.py .artifacts/test-jobs/runs/<job>/<run>/output.log --job <job>
```

Extraction is read-only and works during writing; unrecognized output falls back to tail/log, and no excerpt never implies pass.

- **Host conditions**: `SeedDesk host unusable: ` or exhausted written filesystems return status `78` when there is no candidate failure. Ordinary VM `HostUnavailable` publishes no failure directory (preserving real failure retention); diagnostic segments may record it (see [disk recovery](MUTATOR_GATE_RELIABILITY.md#disk-admission-and-recovery)).
- **Merge conflict collision**: if canonical or a changed app branch overtakes the commit with a merge conflict, the broker supplies a trial tree via `SEEDDESK_GATE_CANONICAL_COLLISION` or `SEEDDESK_GATE_REPOSITORY_COLLISION` (never inherited by jobs). New admission stops; running jobs whose keys change stop, others finish with proofs valid for that tree; status `3` ends the gate and the broker names the exact merge required.
- **Clean canonical refresh** (`SEEDDESK_GATE_CANONICAL_REFRESH`): unchanged keys continue; changed/unknown keys stop running work, and the broker merges and replans. Continuation status `4` releases workers/requester and re-execs the merged entry point in the same attempt (loading fresh code, repeating mapping/host/storage/Flake Gate preflight, restoring pinned app snapshots, carrying no command/handoff credential). Invalid merged trees still fail; declining continues the original commit. `check.sh` accepts only the broker-recorded clean merge containing its starting commit, never unrelated `HEAD`/dirty changes. See [automatic merges through publication](MUTATOR_GATE_RELIABILITY.md#automatic-parent-and-canonical-merges-through-publication) and workspace source ownership.
- **Cancellation & VM interruption**: cancellation stops/waits every active process group without proof (already-passed proofs survive; resume with ordinary `make check`). An unfinished VM job reruns its complete chain in a fresh guest—partial cases never prove it.

### What an authoritative gate environment remembers

`SEEDDESK_GATE_ENVIRONMENT` identifies repeated gates for one chat change or merge-manager integration batch (including repairs until new work joins); canonical, hunt, and bare `test-all.sh` declare no environment/history. Owned by `scripts/gate_history.py` and core `gate_history.rs`, `gate-failures.jsonl` appends failed job IDs (identity is jobs, never paths) so those ready jobs lead the next gate where dependencies permit. History affects order only (never selection, retries, or verdict), ignores file I/O errors on read/write, is append-only, and uses bounded tail reads ignoring obsolete schema-1 entries.
### VM jobs

Each VM job runs declared cases and prerequisite closures in one fresh guest (`tests/vm/vm_acceptance/registry.py`, `scripts/run-vm-layer.sh --mode <mode> --case <case>...`) using production and fault runtime directories. Every VM job reaches `build-runtime-fault`; fault-Mutator consumers also reach `build-runtime-fault-mutator`.

VMs stage identity-checked immutable completed snapshots published under `target/seeddesk-vm-runtimes/` by composition/focused builds, never mutable release directories. Runners hold `current`'s shared lock throughout; retirement skips guest-held snapshots and retires unheld old ones while concurrent builds leave the previous complete snapshot usable. Complete fault-Mutator users pin `current-mutator`; missing snapshots refuse, naming the composition job to run.

Cases share jobs only when assertions need state. Desktop splits services/shell, reload/cleanup, printing, GPU, settings, installation, and account/LightDM work; `terminal-ready` preserves exact terminal, UID, and private bus without replaying services; account owners start from preflight and retire their login. Full session, media/reload, protocols, capture, and X11 use separate guests with leaf-owned terminals/focus. SSHFS authentication, integration, and recovery are separate; SMB and DAV share a guest to prove independence.

Map files only to jobs exercising them. Selected cases always get their closures; exactly one job owns each acceptance case. Modes are guest profiles, not gate layers. `TestJobDefinitions.json` is the case-chain inventory (`vm-mutator-conversation-chain`: `guest-preflight,lifecycle`; `vm-full-keyboard-clipboard`: `keyboard-leds` plus `guest-preflight`). Failures retain `tests/vm/artifacts/<mode>-<run>/` evidence linked by a job log in `.artifacts/test-jobs/runs/<job>/`; private source-clone diagnostics retain them in `stores/vm-failures/<mode>-<run>/` on their machine with timing/margin records under `run-records/` (the clone leaves with its session).

### Runtime composition from components

`scripts/runtime_components.py` composes production jobs:
- `build-runtime-root`: broker, controller, recorder, two VM probes
- `build-runtime-merge-manager`: its package alone, with shipped core features
- `build-runtime-desktop`: generation and session-bus holder
- `build-runtime-renderer`: render daemon
- `build-runtime-mutator`: Mutator
- `build-sdscheduler`: native C++17 `sdscheduler` binary (`sdscheduler/`)
- `build-xserver`: pinned X server
- `build-app-<id>`: app release payload and identity probe

Root/Desktop all-features checked builds plus `build-rust-mutator-fault` and `build-rust-merge-manager-fault` provide twins in `.artifacts/fault-target/release`. `build-runtime` composes production payloads/catalog and validates all identities; handover/landing contain no fault executables, so no-VM gates need none for handover.

`build-runtime-fault` adds root/Desktop/merge-manager twins via `compose-fault --without-mutator`, stamps the catalog twin, validates, and publishes snapshots; its unused fault Mutator is a small refusing identity stand-in, never stale or production bytes. `build-runtime-fault-mutator` adds the checked Mutator via complete `compose-fault`—needed in acceptance only by `mutator/lifecycle` (`vm-mutator-conversation-chain`) and `mutator/window-control-cancellation` (other Mutator/full conversation/performance cases use production). `make vm-build FAULT_TWINS=1` keeps complete fault composition for interactive labs.

`sdscheduler` has no fault instrumentation: built once by `build-sdscheduler` (`scripts/sdscheduler-build.sh`) and installed beside standing runtime binaries.

Base composition moves `current`; only complete composition moves `current-mutator` (later base builds cannot replace or retire it; its consumers or all of Mutator mode refuse without it). `make tree-check` enforces required fault dependencies and rejects both production composition depending on fault builds and VM jobs reaching no fault composition.

Measure fault-build cost against its consumer union:

```sh
python3 scripts/check_history.py --job-cost build-rust-mutator-fault \
  --source chat --since <start-time> --until <end-time> \
  --with vm-mutator-conversation-chain vm-mutator-window-control-cancellation
```

`--with` prices the union once (including consumers never reached after failure, excluding proven jobs); retain `--json` to freeze changing pool averages. Compare CPU-minutes per gate after dependency changes, accounting for direct hub requests and composition overhead.

Rust components compile in parallel in separate `target/seeddesk-component-targets/<component>` directories (publication alone holds the release lock; shared registry compilation uses the compiler cache). Existing commands still find complete outputs in `target/release`; `scripts/build_cache.py` records their use for cache collection.

#### The runtime component store

Clean gates and `make vm-build` store passed component outputs at `<common>/seeddesk/component-outputs/` under exact HEAD job keys (`scripts/component_store.py`). `runtime_components.py deposit` validates embedded build/shared identities (inability to keep is nonfatal); each component starts with `runtime_components.py reuse <job>`, copying and digest-checking matches without compiling. Dirty trees never reuse or deposit. Only a gate's hand-over or pending reader runs these jobs: `scripts/test-all.sh` outside `make check` (no canonical lock, isolated validation, or protected handoff) hands nothing over, so proven builds deposit nothing. Run with `SEEDDESK_GATE_HAND_OVER=runtime` to run the runtime closure as hand-over and deposit outputs so a later canonical `make build` composes/deposits without compiling.

With `--export` / `--export-dir`, `SDScheduler` runs every job on this machine and exports only its workspace directly into the calling checkout (exported outputs are installed or run locally); only `export_evidence_only` (read-only evidence, never run) may come from a gate runner server:
- **Build output export**: pass-only; replaces destination.
- **Evidence export**: runs regardless of outcome unless the service is stopping; adds beside existing destination files, skips `export_exclude` paths and symlinks, returns smallest files up to 1 GiB, and names the rest in the request log.
- **`export_results`** (`--export-result`, folders below `.artifacts/`; `make focused … EXPORT=`): results (e.g., recordings), not evidence; local-only like build exports. Each returns whole regardless of outcome, replaces its named folder, is excluded from evidence export, and requires full destination free space (`availableBytesAt`)—otherwise logs needed vs. free bytes and fails even a passed request.
- **`fetch-artifacts`**: bounds a failed job's kept artifacts identically (1 GiB unless `max_bytes` is smaller).

**Sandbox export/fetch boundary**: A sandboxed program may export into or fetch to only a folder it sees at the same path as the same writable folder, judged in its own view on arrival (`callerFolderFor`). Below that folder `SDScheduler` sees its own view (sandbox-protected mounts appear ordinary and replacing drops the mount), so any export—whoever asks—names only `target`, `.artifacts`, or a path below either, and sandboxed programs fetch only to a non-existent name. Every SeedDesk sandbox holding the socket binds its checkout writable at its own path and protects nothing with a mount at/below `target/` or `.artifacts/`, nor below a plain folder the program or another sandbox of the same chat could rename to either. Clean local builds deposit and reuse validated outputs via `<common>/seeddesk/component-outputs/` (never copied from a server); an explicitly named component store remains the sole source.

Mapped keys must include compiled packages. `make tree-check` validates root components' local dependency/build-dependency closure (including default optional dependencies): every manifest, library root, build script, and executable root must reach the component job. Other file mappings remain explicit human statements, never inferred behavior coverage.

Rust production components also require `scripts/production_build_inputs.py` compiler-input witnesses alongside exact mapped keys (a separate derived cache namespace excludes old entries). Complete Cargo observations include fresh units; measured-memory refusal makes the witness unavailable rather than silently dropping units. Witnesses cover dep-info sources, local manifests, local build-script declared inputs (whole package if none), workspace manifest/lockfile, and any read generated catalog; successful completion and every selected executable are required. Receipts bind inputs to output digests/identity, distinguishing absent, changed, and unavailable inputs. Missing/corrupt/newer witnesses cost reuse, never ordinary successful compilation; changed witnessed inputs retire old entries under existing leases before publication. Witnesses are not hermetic-build claims: unreported proc-macro/native reads still rely on mapped recipe/native-input policy and compiler-cache provenance; they change no verdict, Flake Gate key, behavioral mapping, selection, or deployment closure, and a full hunt using output caches is not independent cold-build evidence.

Entries are outputs, never proofs. Only build jobs inherit `SEEDDESK_COMPONENT_STORE` (tests strip it); gate/VM-build sandboxes get writable stores, agents read-only, and VM-build gets no proof store. Atomic `incoming/` rename yields complete entries or cache misses; partial/unreadable/mismatched entries rebuild. Shared reader locks protect reuse; collection takes nonblocking exclusive locks and evicts LRU entries toward `BUDGET_BYTES` (8 GiB)—a retention target, never a refusal reason (automatic retention keeps the newest complete entry even when it alone exceeds target; explicit collection budgets stay strict). Publication (`component_store.publication_capacity`, shared with checked-test store) admits each streamed block against actual free bytes and inodes, collecting unleased entries under pressure or explicitly refusing/retrying. Records, witnesses, and output counts/sizes have no fixed validity ceilings; metadata hydration and compatibility bytes APIs require measured memory headroom (including enclosing cgroup limits). Runtime deposit/reuse pin descriptors, stream hashes, and stage all outputs before replacement; shared ELF slot inspection/overlays preserve existing identity fields. Disk admission reserves `host_storage.COMPONENT_STORE_BYTES`; missing/deleted stores are safely empty. `python3 scripts/component_store.py status` lists entries; `collect` collects the environment-named store.

#### Checked test builds kept for other checkouts

`scripts/checked_test_reuse.py` shares exact checked Rust root, Mutator, Desktop, shared-crate, and app builds in component-store `checked-tests/` (`scripts/checked_test_store.py`) with the same sandbox rights. Outputs, never proofs: builds and every selected test still run.

Recipe identity covers selection/invocations, app/shared graphs, `RECIPE_FILES`, pinned compiler, and exact host-output environment. Inputs come from Cargo/rustc reports: dep-info, local build-script declarations (whole package if none), path manifests, invocation manifest/lockfile, generated catalog, and absolute compiler-read files (locked registry/Git sources and compiler identity need no file hashing). Every recipe/input must match; units using `VARYING_ENVIRONMENT` (identity/worker count) are not retained.

For relocatable executable paths, checked compilation uses the validated 256-byte `target/seeddesk-checked-tests/.relocatable/rrr…` link via `scripts/cargo.sh --relocatable-root`. Store bytes hold neutral placeholders; receivers patch fixed-length paths to their real checkout padded with slashes, and compiler-cache remapping also fixes line tables/backtraces including fault executables. Publication refuses residual producer paths. Overlong checkout names compile locally without retention; alias or native-environment changes reset Cargo fingerprints (`.seeddesk-relocatable-root`). App tests use `test-app-<id>`, separate from Clippy/doctest `app-<id>` targets.

Content-addressed `checked-tests/objects/` shares identical outputs and counts each once. Receivers regenerate records/catalogs, restore uplifted binaries, shared libraries, and build-script outputs, and create required `OUT_DIR` directories, staging and verifying all files before replacement.

A kernel lease covers recipe plus job key (or clean source/app trees outside a gate); other producers wait then recheck, and death releases the lease. Gates and `make job` check before pool admission: hits enter as `<job>:restore` (pool kind `restore`) with entries pinned; running producers let independent work proceed. A vanished restoration exits 86 without compiling and re-enters ordinary compile admission. Ad-hoc runs and builds of uncommitted changes see the store read-only (`SEEDDESK_COMPONENT_STORE_READ_ONLY`): restore exact entries, keep nothing. See [Restorations](GATE_RESOURCE_SCHEDULING.md#checked-test-builds-restored-from-another-checkout).

Each run writes `checked-test-reuse.json` beside its job log (restore/compile/misses, phase/CPU/producer timings), appends bounded content-free store events, and identifies restoration in pass output. `python3 scripts/checked_test_store.py status` summarizes entries, events, and median costs; this rotating event ring is diagnostic, never authoritative scheduler history or pass evidence. `collect` uses a 16 GiB retention target (same automatic newest-entry exception, strict explicit budgets). Checked outputs and relocation stream with digest/size/source checks exhausted before publication; every restored output stages before any destination changes. Dep-info and build-script declarations stream; tree witnesses retain their exact sorted-content digest with resource-admitted bookkeeping. Disk admission separately reserves `host_storage.CHECKED_TEST_STORE_BYTES`. `SEEDDESK_CHECKED_TEST_REUSE=off` compiles locally under its own name without retention for comparison. Missing/deleted stores are safely empty.

### What a gate hands over, and what Try previews

`classify_preview_with_repositories` (`crates/seeddesk-core/src/repository_apps.rs`) classifies changed paths as Markdown-only documentation, app/theme registry updates, or a complete generation. Mutator uses the chat's Changes range minus merged work (`chat_range.rs`); merge manager independently classifies its exact candidate. Classification affects handover/preview only, never pending-job selection. Any range reached by the standing closure—even through embedded Markdown—hands over a complete generation regardless of paths.

- **Markdown-only**: offers **Merge documentation**, carries the accepted canonical runtime with its source commit recorded, and hands over no new payload.
- **Registry**: replaces affected apps/themes including removals; shared app crates affect all catalogued apps.
- **Complete generation**: contains production `build-runtime` components and no fault twins; builds after every pending job passes in a separate `local_only` request on this PC.

Attempt-bound `SEEDDESK_GATE_HAND_OVER` is `none`, `apps <id>...`, or `runtime` (never parsed from output). Canonical checks/launches always take complete runtime; protected handoff takes it or an expressly offered deferred result. A gate's own jobs (builds included) may run on configured gate runner servers; only handover or exported artifacts are built here, so nothing built on a server is installed or run here.

Settings → General → **Build previews on demand** defaults on. Registry gates stage immediately if all changed payloads were built here or the change only removes payloads; otherwise a receipt awaits **Build preview**, which builds/probes affected apps/catalogs and atomically exchanges the completed receipt. Acceptance freezes app payloads/catalogs and theme deltas in the protected proof directory (Try uses that copy even after another incremental build); completing a deferred app build preserves theme data accepted earlier, and repository overlays beside generation previews are frozen too. App replacement affects future launches only; failure preserves acceptance and can be retried.

Bundle deferral uses `SEEDDESK_GATE_DEFER_RUNTIME=1` with runtime handover. Without a VM runtime already built on this machine, the gate reports deferred and requires acknowledgement via `scripts/artifact-handoff.py client --deferred` (unprepared callers fail rather than accepting missing artifacts); the broker retains acceptance without frozen runtime. **Build preview** starts broker `make preview-build` (`scripts/preview-build.sh` runs `test_job_gate.py build --preview` with ordinary components/store/app inputs, no tests/proofs/fault twins), freezes staging, exchanges complete receipts with `renameat2` (preserving acceptance throughout), then offers Try.

Turning the setting off makes new gates retain eager runtime previews without changing existing attempts/acceptances or test selection. Eligibility is separate: `crates/seeddesk-workflow/src/preview_closure.rs` withholds Try for stable broker/controller/merge-manager changes, offering **Merge untested** (effective after landing and Restart SeedDesk). Every range still gates, including Markdown read by tests; a gate with no pending jobs accepts.

### The Test Worker Pool (SDScheduler)

All test/build entry points use the integrated native C++17 `SDScheduler` (`sdscheduler/`, `scripts/sdscheduler_client.py`), owning the fleet queue, resource forecasts, placement, and execution across local and configured SSH runners. The local CPU target defaults to 80% of all processors (person-adjustable, machine-wide soft admission target).

Main categories: `high`, `merge-manager`, `normal`, `app-rebuild` (automatic unchanged-app rebuilds against moved canonical), then `hunt` (Flake Hunt). Required Flake Gates keep their chat's standing. `high` and `normal` environments follow the person's chat list and queues from the chat's sandbox `standing.json` (`mutator-chat-standings/<chat_id>/standing.json`); Side accepts `high` and `normal` chats alongside the main queue.

Resource forecasts use per-job CSV history (`<common>/seeddesk/sdscheduler/history/`) for CPU, peak RAM, disk writes, and duration—preferring clean runs, falling back to dirty only when no clean history exists. Read the [pool contract](GATE_RESOURCE_SCHEDULING.md) before changing or diagnosing these mechanisms; source/focused evidence alone proves no deployment or acceptance.

### What a person is shown

Every running gate's progress is one SDScheduler attempt record ([GATE_RESOURCE_SCHEDULING.md](GATE_RESOURCE_SCHEDULING.md#gate-attempts)). The Mutator window reads all of them from one `subscribe` stream (`crates/seeddesk-mutator/src/frontend/scheduler_feed.rs`), held while a gate, merge-manager validation, or the Test Jobs page is on screen; a chat host snapshot names only `build_attempt_id` and merge manager's snapshot only its Flake Gate stage's attempt, so no host or daemon relays progress.

Chat authoritative status reports elapsed time and `GateJobCounts` (queued without counts/finish before the first admitted job); merge manager displays equivalent counts as “Building and testing”. Closing notices report passed/failed/unfinished/proven work from `attempt-status`; `inspect_gate` and retained headers name operation and preview.

Taking a canonical merge shows “Updating to newer code” with replacement required/proven counts; elapsed time covers the whole attempt, and ordinary progress resumes after the new plan prepares.

### When a running gate is expected to finish

Remaining time is estimated as `max(dependency critical path, remaining CPU work / online runners' cores)`; running jobs subtract elapsed time, never below zero. Future arrivals are unknowable. See [GATE_RESOURCE_SCHEDULING.md](GATE_RESOURCE_SCHEDULING.md).

Before canonical refresh, the gate compares its jobs' keys with the merged tree's against incoming canonical and shows forecast required/proven counts (stopped and affected jobs count as pending); it admits nothing, and fresh merged code decides actual work.

Runner duration measures command execution only. Read `scripts/check_history.py --estimates` before and after estimator changes. Any unmeasured unfinished job withholds ETA; passed estimates display “ETA: past …”, and estimates are never timeouts, cancellation reasons, or acceptance.

`.artifacts/gate-progress/<attempt>/` keeps `events.jsonl` (`scripts/job_trace.py`: fixed identities, monotonic durations, bounded VM outcome reasons) and `checks.json` (`scripts/check_observation.py`); live counts/ETA are SDScheduler's attempt record. Observer loss never stops or repeats work. `MAX_TRACE` (32 MiB) bounds `events.jsonl`; the gate's own count and estimate events still write past it.

### How often the gate has already failed

Running chat and merge-manager displays explicitly include the failed gate count, even zero. A chat counts broker failures since its latest posted message (including steering/outbox messages); unattended gates do not count. Merge manager counts rejected candidates since new integration work joined, retaining counts across repairs/conflict repair; completed merges, adoption, or reinitialization reset it, while stops, prerequisite outages, and timeouts do not judge candidates.

Failure increments and attempt removal share a lock so a failed attempt cannot display its own increment. Counts appear only beside running gates; logs/activity retain events, not these transient progress counts. SDScheduler's live status also reports observed failures as `failed_checks`; Mutator adds “2 checks have already failed” when nonzero.
## Focused Rust iteration

Run every root-workspace Cargo command via `./scripts/cargo.sh`; bare Cargo bypasses exact-lockfile prechecks before consuming dependency code, pinned toolchain selection in a sanitized environment, app-catalog generation, and build inputs.

### Running an app's unit loop

Run an app and its declared shared-crate tests through its Makefile:

```sh
make focused CMD='make -C apps/<id> clippy unit'
make focused CMD='make -C apps/<id> unit TEST_OUTPUT=show'
make focused CMD='make -C app-repositories/<repo>/<id> unit SEEDDESK_ROOT="$PWD" TEST_OUTPUT=nocapture'
make focused CMD='make job ID=tests-app-<id> ONLY=<prefix>'
```

- **Diagnostic output:** Normal unit runs and gates capture passing output (ambient `RUST_TEST_NOCAPTURE` does not cross `scripts/cargo.sh`). For passing-test `println!`/`eprintln!` traces (including sealed tests via `seeddesk-test-seal`), pass opt-in `TEST_OUTPUT=show` (`-- --show-output`, printed after `... ok` without interleaving) or `TEST_OUTPUT=nocapture` (`-- --nocapture`, live stream) to `unit`, `test`, or `debug-test` (only empty/`show`/`nocapture` allowed; invalid values, Makefile assignments, and `test-all`/non-test goals are refused; `scripts/app.mk` unexports and strips it from `MAKEOVERRIDES` so gates/sub-makes keep default capture).
- **Targets:** Diagnostic target defaults to `SEEDDESK_ROOT/target/seeddesk-app-diagnostics/<id>` (inherited targets outside that checkout redirect there; explicit make assignments and gate targets stay intact). External apps: pass their directory to `-C` and set `SEEDDESK_ROOT=<SeedDesk checkout>`. Performance builds use `target/seeddesk-app-performance/<id>`. Dependency checks retain results under the resolved target's `seeddesk-dependency-security/`.
- **Invocations:** `scripts/test_job_apps.py unit apps/<id>` prints declared Cargo invocations without compiling. Hand-run `unit` runs every invocation including shared crates; acceptance gives shared crates their own jobs per distinct dependency graph, or their own locked workspace when they have development dependencies. Keep each Cargo child's stdin at `/dev/null` so it cannot consume the next invocation from the recipe's pipe. A selection executing no tests fails. Regressions: `tests/vm/test_app_checks.py`, `test_app_target_directory.py` (`py-apps-catalog`).

### Looking at an app's painted frames

```sh
make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/frames/<id> make -C apps/<id> unit'
```

Paint tests using `seeddesk_app_commons::frame_png::keep` save PNGs named for test, frame number, dimensions, and scale. Relative directories resolve from the checkout root (including symlinked checkouts); keep pictures inside the worktree because the focused sandbox's `/tmp` disappears with it. The wrapper passes `SEEDDESK_APP_FRAME_DIR` through its otherwise fresh test environment; acceptance jobs omit it and write no pictures. See `docs/agents/reference/APPS.md`, `tests/vm/test_app_frame_directory.py`, and “The Mutator window without a display”.

### Comparing repository app frames with a revision

```sh
make focused CMD='make app-frames REPO=<name> APPS="a b" AGAINST=<app-revision>'
make focused CMD='make app-frames REPO=<name> AGAINST=<app-revision> SEEDDESK_AGAINST=<seeddesk-revision>'
```

- **Admission & baselines:** `REPO` must come from trusted `SEEDDESK_APP_REPOSITORIES`; `AGAINST` must resolve to a reachable local commit (nothing is fetched). Omit `APPS` for the union of both revisions' apps (including additions and removals). Parkable Test Worker Pool diagnostic (`inspect_gate {"park": true}`); reads or writes no acceptance proofs. Commit app-repository and SeedDesk changes first; a changed checkout at admission refuses the run. Baselines resolve once when `app-frames` starts (in a focused shell, when the command runs) and are reported; pass commits to `AGAINST` (and `SEEDDESK_AGAINST` if supplied) to fix bases before queueing. Both sides default to the same SeedDesk commit; each baseline checks out privately under `target/app-frame-checkouts/` (immune to later edits) and uses its own tests, painters, fixtures, lockfiles, and wrapper (incompatibility fails explicitly). Source symlinks and submodules are refused.
- **Execution:** Each side runs declared `unit` invocations twice via the wrapper in separate capture directories recording package and target selection (preventing shared/app overwrites). One package per invocation; `--workspace` and multi-package selections are refused as ambiguous. Reports record commits, content digests, and target selections without inventing executable provenance.
- **Outputs & diffing:** `.artifacts/app-frames/<name>/<run>/` retains `index.html`, app pages, all four captures' original PNGs and logs, `comparison.txt`, and `summary.json`. Exact-name matches within an invocation are `identical`, `differing`, `only-before`, or `only-after`; a frame seen only in a second capture is `absent` in the primary comparison with an explicit variation record. Byte-equal PNGs skip decoding; others compare all four RGBA channels without tolerance. Differences retain exact pixel counts, exclusive-right/bottom boxes, difference and full-size side-by-side PNGs, plus counts/boxes for up to 128 connected regions (truncation is explicit; whole-frame totals stay exact).
- **Variation & exit:** Within-side variation (including changing frame counts) reports separately; identical SeedDesk and repository digests also label cross-side differences as same-source variation. `variation_observed` neither hides differences nor establishes a cause; two matching captures prove only no observed variation. Shared-package pictures alone yield `no-app-frames`. Pixel changes return success; failing unit runs return failure with incomplete reports, logs, and partial pictures. Disposable sources/builds are removed; worktree reports survive parking and restarts. Non-VM coverage: `tests/vm/test_app_frames.py`.

### Private provider homes for Rust tests

- **Per-test isolation:** `./scripts/cargo.sh test` gives Cargo and tests disposable homes and provider state across focused commands, app Makefiles, and gates (no manual home override or Bubblewrap needed). Cargo build scripts see the invocation home. `scripts/rust_test_runtime.py` runs each selected libtest test in its own process and fresh home (isolating descriptor tables, children, environment, and leftovers): discovers tests via `--list` and launches `--exact NAME --test-threads=1` up to harness concurrency (`--test-threads`, else `RUST_TEST_THREADS`). Missing results fail by test name while other tests continue. Applies to libtest Cargo targets with `--exact`, filters, `--skip`, `--ignored`, `--include-ignored`, `--exclude-should-panic`, `--nocapture`, `--show-output`, `--color`, and `--test-threads` (passing output hidden by default; `--show-output` prints after `... ok`, `--nocapture` streams live); listings, other options, and other executables run as one process in a fresh home. Doctests use Cargo's target runner and each get a home.
- **Cgroups & memory:** In pool jobs with `SEEDDESK_TEST_JOB_CGROUP`, each test enters a child cgroup; `memory_peak_bytes` includes descendants, subtracts reclaimable file cache, retains shmem, and feeds gate traces and end-of-run largest-test reports. Tests do not inherit `SEEDDESK_TEST_JOB_CGROUP` (nested runtimes cannot measure the outer job); outside such jobs, tests are unmeasured unless the wrapper can create its own admitted job cgroup (see [resource scheduling](GATE_RESOURCE_SCHEDULING.md)). Per-test ceiling: 2 GiB (`TEST_MEMORY_CEILING_BYTES`); OOM ends the whole test group, reporting name, ceiling, and peak. Investigate memory before adding a named `TEST_MEMORY_CEILINGS` exception; never raise it to pass a gate. `SEEDDESK_TEST_OWN_CGROUP` lets sealed-test admission leave enforcement to the kernel. Surrounding jobs have a 16 GiB ceiling and fail on any process lost to OOM; repository-app tests share this boundary.
- **Environment, paths & sockets:** `HOME`, provider homes (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`), XDG directories, `CARGO_HOME`, `RUSTUP_HOME`, and `SEEDDESK_TEST_SCRATCH_DIRECTORY` point inside the fresh home (inherited by children). Credentials, account lists, developer Cargo config, and mutable rustup state are never copied; unsealed tests keep read-only links only to the pinned compiler's toolchain files. Test helpers use `SEEDDESK_TEST_SCRATCH_DIRECTORY`, falling back to temp dir only without this runtime; never `OUT_DIR`. Seals replace these homes inside `/tmp/sealed-home` before closing descriptors and entering namespaces; compiler-cache descriptor paths are replaced before child launch. Compilation keeps checked dependencies and pinned toolchain; `build`, `check`, Clippy, and `fmt` keep ordinary environments. Homes are `r<number>` directly under job scratch or a runtime-owned temp root removed at exit (including cancellation); nested runtimes place homes beside the parent's via `SEEDDESK_TEST_HOMES_DIRECTORY`. `TMPDIR`, `TMP`, and `TEMP` point to `t` inside each home (at most 24 bytes); a millionth home is refused. Sockets via socket helpers work at any path length ("Sockets below the checkout work at any path length" in `MUTATOR_WORKSPACES.md`); stdlib-bound sockets stay within 107 bytes, and manually named chat-host sockets no longer than production's. Sealed tests instead use their private `/tmp`.
- **Read-only namespace:** Keep mutable fixtures under home, scratch, or temp directories (copy fixtures to scratch to mutate). Before tests start, the runtime's user/mount namespace makes source checkout, package checkout, linked and configured Cargo targets, and both checkouts' Git storage read-only including submounts (`write_plan`/`enter_write_plan`) across Gate, Flake Gate, hunt, `make job`, `make focused`, and hand-run wrapper tests. Explicit `LLVM_PROFILE_FILE` and `SEEDDESK_APP_FRAME_DIR` outputs stay writable; already-open observer/inherited descriptors still reach files via `/proc/self/fd/N`. Only the account is UID-mapped (other owners appear as overflow UID); tests hold no namespace capability, and nested namespaces inherit locked read-only mounts. Rust tests refuse to run if unprivileged user namespaces are unavailable.
- **AppArmor hosts:** Package owns `/etc/apparmor.d/seeddesk-host-userns` and `/usr/lib/seeddesk/userns/seeddesk-userns-exec` (runnable only by the desktop account); launch preflight verifies them and loads the permissive namespace profile. Outer Bubblewrap commands (including SDScheduler's job, planning, export, overlay, and compiler-store sandboxes) and Rust test runtimes enter through the wrapper when the account may run it, before observers/namespaces, preserving arguments and descriptors; nested runtimes inherit the profile. This changes namespace permission only—read-only mounts, hidden files, UID maps, and capability drops stay intact (accident protection, not hostile-agent defense). SeedDesk neither requires nor changes `kernel.apparmor_restrict_unprivileged_userns=0`. AppArmor-disabled kernels need no profile load; `kernel.unprivileged_userns_clone`, where present, must still allow namespaces. Headless coverage checks profile syntax, installation, removal, and execution transparency; existing VM tests do not prove enforcement with the AppArmor restriction enabled.
- **Cleanup & boundaries:** Runtime removes test homes and retires descendants (including on failure/cancellation); wrapper removes its Cargo home/cache view. Tests needing accounts must create synthetic fixtures (outer provider variables do not opt out). Normal home resolution is isolated and checkout/build protected, but explicit host paths elsewhere are not filesystem-sandboxed and directly running a compiled test binary bypasses the boundary. `tests/vm/test_process_scope.py` covers process isolation, write protection, and cleanup. Configured-home regression:

```sh
./scripts/cargo.sh test --release -p seeddesk-mutator-backend --lib --all-features -- --exact \
  accounts::tests::cargo_test_runtime_keeps_configured_provider_homes_untouched \
  portals::tests::usage_capacity_restarts_the_exact_turn_only_after_the_merge_fence_allows_it
```

### Package and target selection

The catalog compiled into `seeddesk-app-catalog` omits build identity (unchanged inputs yield identical bytes). Select packages and targets explicitly:

```sh
./scripts/cargo.sh check --release -p seeddesk --all-targets --all-features
./scripts/cargo.sh test --release -p seeddesk-desktop --bin seeddesk-desktop
./scripts/cargo.sh clippy --release -p seeddesk -p seeddesk-ui \
  --all-targets --all-features --locked -- -D warnings
```

- Wrapper refuses `cargo run` (put probes in test targets). Keep `--all-targets` on focused Clippy so test code is linted.
- App `test` runs formatting, all-target Clippy, and unit tests; app `build` stamps executable and shared-SeedDesk build identities. App test wrappers supply `SEEDDESK_BUILD_ID` and (when available) `SEEDDESK_SHARED_BUILD_ID`; the root wrapper supplies `SEEDDESK_BUILD_ID`. Stamping compresses release debug sections with zlib.
- Use `make fmt`: `./scripts/cargo.sh fmt` formats only the root package even when run from an app directory. For an explicitly selected app manifest: `./scripts/cargo.sh --manifest-path "$PWD/apps/<id>/Cargo.toml" fmt --all`.
- Focused commands and `make job ID=<job>` run via the Test Worker Pool and create no acceptance proof. Root `make test-all` or Mutator `make check` proves the checkout, including a no-pending-work acceptance.

## Release acceptance and explicit debug diagnosis

- **Profiles:** Acceptance compiles with Cargo's real `release` profile (Clippy, root, Desktop, Mutator, app, Flake Gate); debug/incremental compiler fixtures stay isolated debug fixtures. Production builds keep manifest settings (root: ThinLTO, 16 units, line tables; apps: own ThinLTO, unit count, stripping). Other `build` commands (`make build`, `run-fast`, runtime components, VM production/support/probe executables) follow manifests.
- **Checked defaults:** On release commands, `scripts/cargo.sh` sets `CARGO_INCREMENTAL=0`. Checked Clippy/tests enable debug assertions and overflow checks with `debug=0`, `strip="debuginfo"`, `lto="off"` (Cargo's `false` still permits thin local LTO), and `codegen-units=16`—preserving function symbols without full DWARF or production link settings. `--fault-executables` keeps line tables. Test builds compile SeedDesk crates at opt-level 1 and other crates at manifest 3 (app graphs explicitly select patched SeedDesk path packages via `scripts/app_api.py packages`); Clippy, fault executables, and tests explicitly disabling assertions keep manifest optimization. Cargo profile metadata and complete compiler-store keys keep code generations apart; changes to `scripts/cargo.sh` invalidate all affected Rust job keys. App `test-all` links/stamps its production executable after tests.
- **Panics & overrides:** Cargo test harnesses and dependencies unwind panics (preserving catch-unwind and should-panic tests); build-mode executables retain their manifests' panic strategy. Real-Cargo regressions: `tests/vm/test_release_acceptance.py`. Explicit `--config` may override checked defaults for production-semantics diagnostics.
- **Performance:** Performance builders disable assertions/overflow checks, restore manifest LTO, units, and optimization, and use isolated targets without replacing acceptance artifacts. Agents run `scripts/performance.py run` and `command` via `make focused` with `--exploratory` (Test Worker Pool job sandboxes do not mount the broker's host performance record and share runners); reports still record contention and refuse comparisons of contended or unrecorded results. Comparable quiet-host measurements run outside a pool job sandbox on a quiet host.

### What the test code generation costs and saves

Checked codegen trades faster, lower-memory builds for slower tests and less cross-crate inlining than production; judge specific jobs from retained measurements. VM acceptance still exercises production executables, and fault executables retain manifest optimization.

### Fault executables come from the checked builds

- **Policy & four builds:** Maintainer decision: compile test-feature fault executables from checked package builds despite differences from production beyond feature selection. Root and Desktop all-feature builds supply their integration-test binaries; separate `build-rust-mutator-fault` and `build-rust-merge-manager-fault` cover packages without integration tests and keep build-mode `panic="abort"` (cannot reuse test builds' unwind libraries).
- **Build & staging:** All four use `scripts/cargo.sh --fault-executables` (assertions/overflow checks, no LTO, 16 codegen units, manifest optimization, `debug="line-tables-only"` for guest backtraces). After compile/restore, `scripts/runtime_components.py fault <job>` copies binaries to `.artifacts/fault-target/release`, stamps `<identity>-fault`, compresses line tables, and validates feature markers. Consumed by VM fault runtimes, headless sessions, hosted merge-manager tests, and VM labs; Try and landing use production `target/release`.
- **Consumers & production:** Fault builds run only for consumers: headless-session/actual-client tests use the Desktop all-feature build; hosted daemon tests use the daemon fault build; `build-runtime-fault` composes root, Desktop, and daemon; `build-runtime-fault-mutator` adds Mutator. Production components are `built_when_needed` for VM jobs, offers, Build previews, and landing; source-only changes otherwise run `check-production-<component>` (see [The jobs and the release builds](#the-jobs-and-the-release-builds)).
- **Triage:** Newly exposed assertions or overflows are defects to repair; a literal timeout missed by a slower fault executable calls for migrating to scenario shape.
- **Targets:** Checked test builds use `target/seeddesk-checked-tests/` (separate from production). App `test-all` finishes checks before production even under `make -j`; app test builds use `test-app-<id>`, while Clippy/doctests use `app-<id>` (avoiding mixed relocatable/real source names). Root checked builds use separate `root-<name>` targets. Clippy targets stay separate (Cargo locks a target for an entire build; check-only outputs cannot serve test builds); shared compiler cache handles common dependencies. `mutator-no-default-features` checks resolution without compiling and fails if any Mutator target would build without its feature. See `tests/vm/test_test_job_runner.py` and [compiler storage](COMPILER_CACHE.md).
- **Explicit debug diagnostics** (`debug/` outputs vs `release/` for normal tests/production; retain workspace `[profile.test]` settings; create no proof; use `--target-dir "$PWD/.artifacts/diagnosis/target"` when helpful; reclaim old outputs via [the cleanup guide](COMPILER_CACHE.md#obsolete-private-debug-outputs)):

```sh
./scripts/cargo.sh build --profile=dev -p seeddesk --bin seeddeskctl --locked
./scripts/cargo.sh test --profile=test -p seeddesk-mutator --all-features --locked TEST_FILTER
make -C apps/calculator debug-build
make -C apps/calculator debug-test
./scripts/cargo.sh --manifest-path "$PWD/apps/calculator/Cargo.toml" \
  --target-dir "$PWD/apps/calculator/target" \
  test --profile=test --locked -p seeddesk-app-ui TEST_FILTER
```

## Incremental interruption diagnostics

Explicit debug diagnostics stay incremental per manifests; release acceptance retains no incremental state. `tests/vm/test_incremental_interruption.py` kills generated-crate Cargo groups during analysis, codegen, and linking and verifies the next build's computed result: interrupted units recompile and rustc does not reload abandoned `-working` sessions.

`scripts/incremental_guard.py` additionally protects explicit debug/test builds inside dependency-security attempts:
- Records PID/start ticks and profile directory under `<target>/seeddesk-incremental-owners/`; ordinary Cargo exit (pass or fail) deletes the marker.
- On a dead owner, the next run exclusively takes the profile's Cargo `.cargo-lock`, removes crate directories holding `-working` sessions (or all incremental state if shape is unexpected), and reports removed state before starting Cargo.
- Waiting cleanup uses purpose `acceptance_build_lane_cleanup` and available acquisition provenance.
- Refuses Cargo if it cannot keep or act on markers. Application dependency caches copy neither incremental state nor owner markers.

## Dependency supply-chain precheck

In repositories using SeedDesk's dependency policy, each trusted `build`, `check`, `clippy`, `metadata`, `test`, or `tree` checks `Cargo.lock` beside its selected manifest before resolving, downloading, compiling, or executing dependency code (including exact transitive crates.io versions), then enforces `--locked`. Explicit `osv-root`, `osv-root-controller`, `osv-app-<id>`, and `osv-shared-<crate>` jobs run this check and `lock --check`; they are `skip_hashing` jobs (changed mapped inputs make them pending regardless of proofs because public records change) and the flake hunt reruns them when SeedDesk or a configured repository moves.
### Writing a lockfile after a path package changed

Regenerate lockfiles after path-package dependency changes; never hand-edit or
copy them:

```sh
./scripts/cargo.sh --manifest-path apps/<id>/Cargo.toml lock
./scripts/cargo.sh lock
make lockfiles
make lockfiles CHECK=1
```

`scripts/cargo_lockfile.py` runs `cargo update --workspace` in a source-free
mirror against a download-disabled loopback index of releases already pinned in
SeedDesk lockfiles: new dependencies pick the newest pinned release, unneeded
packages drop, and successful writes list added/removed packages and changed
path edges. It refuses within-compatibility-line registry movement, checksum
changes, non-crates.io sources, or unpinned crates, leaving the lockfile intact
and naming the refusal.

For an explicit dependency whose crate name SeedDesk pins nowhere, run
`scripts/cargo.sh lock --adopt-exact=CRATE@VERSION` (repeat per new direct
crate) to opt one manifest into the updater's age-filtered, download-disabled
index for new crate names and their new transitive dependencies without
upgrading already-pinned names. New selections must pass unchanged registry
checksum/yank/age, OSV, and standing checks before atomic publication; failure
leaves the original lockfile intact. Rejects `--all` and `--check` (ordinary
lock/check stay pinned-only); license/material declarations and person-reserved
approvals still apply before compilation.

Locking compiles nothing, needs no pool admission, and creates new apps'
lockfiles. Shared crates without their own lockfile resolve via consuming apps;
dev-dependencies need a standalone lockfile. `make lockfiles` covers root, apps,
independently locked shared crates, and configured asset repositories using
SeedDesk's dependency policy (others use their own tools). `lock --check` and
`make lockfiles CHECK=1` write nothing, offer only that lockfile's releases, and
fail with the diff and repair command if Cargo would change it.

**Precheck refusals and exceptions.** Refuses a locked release if it is:
- `<30` full days old, unless the exact version has a human-approved
  `FRESHNESS_EXCEPTIONS` entry in `scripts/dependency_security.py` (ecosystem
  `crates.io` or `native`) and the person's freshness exception receipt names
  that release and its `Cargo.lock` checksum (age only);
- yanked, unless the exact version has an unexpired human-approved
  `WITHDRAWAL_EXCEPTIONS` entry (withdrawal only);
- checksum-mismatched; or
- covered by a non-withdrawn OSV vulnerability or malicious-package record.

`WITHDRAWAL_EXCEPTIONS` entries (crate, exact version, reason, expiry date) in
`scripts/dependency_security.py` and independent copy
`root/scripts/dependency_security.py` record the person's review that the
author's withdrawal reason does not reach SeedDesk (normally expiring when a
replacement turns 30 days old). At 00:00 UTC on the expiry date, prechecks
refuse again naming that date (choose the day after if no refusal may fall
before the replacement finishes 30 full days). Prechecks print every applied
exception and state them on success instead of claiming nothing was yanked.
Refusals name the newest SeedDesk commit first, then both remedies for a
SeedDesk change: a non-withdrawn release or the person's approval in a chat. No
success outlives a locked release's exception: target-cache and
attempt-authority receipts (otherwise lasting the attempt) end with it
(`withdrawal_exceptions_end`).

**Root workspace (`package.name = "seeddesk"`, managed X server).** Prechecks
read pins from `scripts/xwayland_server.py` (without running it) for
`native_sources.UPSTREAMS` and enforce:
- **Advisories:** refuses pins in analysed NVD version ranges or on X.Org's
  security page (`https://www.x.org/Development/Security/`, read for CVEs and
  each module's first fixed release; multi-series advisories match below the
  pin's `major.minor` series fix; unanalysed NVD records stay a scan report
  unless X.Org names the release). Uses crates' cache, size limits, and
  fail-closed outage behavior; unparseable pages refuse. Refusals name advisory
  and fixed release and note `<30`-day releases need the person's freshness
  exception in a chat.
- **Age:** enforces the 30-day rule via upstream listings in
  `native_sources.UPSTREAMS` (never recipe URLs); undated pins or unreadable
  listings refuse.
- **Policy inputs:** recipe (`scripts/xwayland_server.py`),
  `scripts/native_sources.py`, `scripts/release_signatures.py` (moving a pin
  never reuses prior results).

**Crate standing (`scripts/crate_standing.py`).** Checks name reputation
alongside release safety. Own merit needs `≥180` days age, `≥100,000` downloads,
and either 5 normal/build dependents (current default version) meeting those
minimums with no shared owner, or a non-violation audit, trusted entry, or
wildcard audit in a cargo-vet set from Mozilla, Google, Bytecode Alliance, ISRG,
Zcash, or Embark Studios. Sharing an owner with an own-merit crate, or being
depended on by an established same-owner crate, waives age/download minimums.

The account's single public-facts table lives at
`~/.cache/seeddesk/crate-standing/`
(`seeddesk_core::sandbox::CRATE_STANDING_RELATIVE`,
`crate_standing.published_directory()`), built from crates.io's daily dump and
those audit sets: `table/` holds `table.json.gz` and `state.json`;
`refresh.lock`, dump, and `download.json` stay beside `table/`, never inside.
Governing every check on the computer and the Merge Manager's landing judgement,
it is rebuilt only outside sandboxes; all sandboxes (chat agent, build, Merge
Manager validation, asset repository builder, flake hunt, SDScheduler local
jobs) bind only `table/` read-only, hiding lock and dump.
`crate_standing.standing_source` picks the first match:
1. `SEEDDESK_CRATE_STANDING_SUPPLIED` file: its verdicts.
2. Writable `table/` (outside sandboxes): rebuild first if absent, `>7` days
   old, under changed rules, or missing a locked crate when last checked `>1`
   day ago.
3. Read-only `table/` (sandbox bind): use at any age (no download/lock/wait).
   Unknown locked crates refuse, naming the person's terminal command
   `python3 -I scripts/crate_standing.py refresh`. Older snapshots err toward
   refusal (age/downloads only grow); no age warning prints where agents cannot
   act.
4. Read-only/absent `table/` without a usable table (missing, unreadable, other
   rules): shared record store's table at
   `~/.cache/seeddesk/dependency-records/v1/crate-standing/`, rebuilt under rule
   2 (serves gate runner servers, rule-changing checkouts, jobs started before
   `table/` existed).

Serialized outside-sandbox rebuilders: root setup's account half (root's copy;
builds initial table on fresh install), terminal builds (`make run-fast`,
`make build`, direct `scripts/cargo.sh`), terminal `make check`
(`scripts/check.sh` runs `refresh-ahead` before the canonical operation lock so
downloads never hold landings), and Merge Manager while Mutator is open (at
start if `≥7` days old, then every 12 hours if `≥6` days old). Host-only CLI:
`refresh` (rule 2) and `refresh-ahead [--days N]` (missing, other rules, or `≥N`
days old; default 6). Exits: `0` (done/not due), `2` (failed, usually network),
`1` with one sentence (folder not writable).

Rebuilds retain a still-valid table on failure; else outside-sandbox checks and
landing judgement fail closed. Audit sets never fail a rebuild (missing sets can
refuse, never admit). Rebuilds fetch the dump first (offline fails there), then
each set independently: unreachable sets retry on dump schedule; HTTP 404/410 do
not. Covered crate names cache privately in `audits/<set>.json` beside `table/`
(hidden from sandboxes) for up to 90 days (`MAXIMUM_AUDIT_COPY_AGE`). Without a
copy, the table omits the set and records it in `unreadable_audits` (carried in
supplied standing to gate runner servers too), making the table due again after
1 day; refresh then queries only missing sets, keeps the table without other
downloads while unreadable, and rebuilds without `If-Modified-Since` once one
returns. A non-established crate meeting age/download minimums while
`unreadable_audits` is non-empty
(`crate_standing.unreadable_audit_could_admit`) refuses as
`CRATE NOT ESTABLISHED WHILE AN AUDIT SET IS UNREADABLE` (only remedy beyond
waiting/updating: `ACCEPT_UNREADABLE_AUDITS=1` below). The table never stores
lockfile verdicts.

During refresh, `db-dump.tar.gz.part` and `download.json` share one bounded
compressed dump across host rebuilders (~2 GB typical, 16 GiB max); unbuffered
prefix writes survive process death. Resumed refreshes log offset and send HTTP
`Range` + `If-Range` (strong `ETag` or `Last-Modified`), restarting safely on
changed dump, missing validator, or ignored/rejected `Range`, and refusing
mismatched partials rather than appending. Metadata expires after 7 days.
Complete dumps survive interrupted parsing, stream without extracting an archive
tree, and delete after publication. Logs name `download`, `audits`, `unpack`,
and `index` phases; `download`/`unpack` print bytes and bytes/s every 8 MiB plus
endpoints (download size from response or explicitly unknown; unpack counts
compressed input and identifies CSV table and unpacked size); lock contenders
log another build is refreshing. These are preparation evidence, never compiler
verdicts or stall proofs. `test_crate_standing_download.py` tests killed-writer
remainder resume + publication, range refusals, bounds, and progress. Privileged
prechecks keep independent code and fixtures under `root/`.

Gate runner servers never build this table: SDScheduler restricts every job
running `dependency_security.py` to this computer (`isLocalOnlyDependencyJob`,
`sdscheduler/src/selection.cpp`), binding `table/` read-only with
`--ro-bind-try`. The folder does not exist on servers and nothing creates it
(see `docs/agents/reference/GATE_RUNNER_SERVERS.md`).

**Audits, approvals, and sources.** Unestablished crates may use exact-version
`safe-to-run` or `safe-to-deploy` full audits in SeedDesk's
`supply-chain/audits.toml` or an app repo's own file for its lockfile; editable
`who`/notes, agent answers, wildcards, and deltas cannot admit a crate. Gate
prechecks are list-only (no receipts), keeping host and gate runner server
builds identical. Where external approval lists live at
`~/.local/share/seeddesk/dependency-approvals/v1/`
(`young-release-approvals.csv`, `unestablished-crate-approvals.csv`), the
running Merge Manager judges the whole landing tree with its own build's judge
(`scripts/landing_dependencies.py`) and prompts the person in the Merge Manager
window to confirm each unapproved young release or unestablished crate before
landing. Only a person—never an agent—decides exceptions or audit declarations.
Root's independent precheck keeps its own list and reads no receipts. Refusals
explain missing standing and likely typos; successes list audit-admitted crates.
RustSec informational `unmaintained`/`unsound` records remain notices, not
confirmed vulnerabilities. Repository path packages are reviewed source; other
registries and Git sources are refused.

**Attempt authority, record cache, and target cache.** Prechecks report
lockfile, exact-version count, and outcome, failing closed on unverifiable
lockfiles or public records. Coordinators may run
`scripts/dependency_security_attempt.py coordinate` for an attempt authority.
Receipts bind lockfile and fixed SeedDesk policy-input digests to root/app
identity (excluding repo-specific audits from that policy digest); wrappers
recheck regular-file identity and digests around requests, invalidating reuse on
file changes or failures. The authority loads the digested SeedDesk policy in
its own process.

Checks share crates.io index and advisory records at
`~/.cache/seeddesk/dependency-records/v1` below the account's NSS home
(`scripts/dependency_record_cache.py`,
`seeddesk_core::sandbox::dependency_record_cache_directory`), bound read-write
at that path into chat, build, validation, asset-repository build, and
flake-hunt sandboxes, and from each gate runner server's
`stores/dependency-records` into its job sandboxes. Merge Manager's landing
judgement uses none of it: it fetches its own index records and X server release
listings into `dependency-records/` in its state directory (unwritable by
sandboxes) and reads standing only from the host-only table (rule 2, never 3 or
4). The store outlives logins, restarts, and reboots and holds service answers
only, never lockfile verdicts or acceptance receipts. Each answer gets an
independent 60–120 minute lifetime (reads never renew; future fetch timestamps
invalidate). Crates.io keys are requests; OSV keys are crate/version or advisory
ID. Responses failing structural validation publish nothing; consumers
revalidate cached bytes under their own policy.

Process locks coalesce misses and overlapping OSV batches; 8 shared download
slots bound HTTP concurrency (backoff holds none); kernel locks remain
authority, not diagnostic acquisition records. Atomic publication caps the store
at 8,192 entries / 256 MiB, reclaiming expired entries and serving uncached
answers rather than evicting fresh ones or exceeding limits. Reports count
logical records reused and fetched, not HTTP requests.
`tests/vm/test_dependency_record_cache.py` covers sharing, corruption, expiry,
and bounds.

The authority's sealed anonymous locator binds to kernel-reported peer PID and
carries no result or signing secret; the authority starts with minimal env and
no gate/handoff credential. Trusted app make processes retain the locator for
later wrappers; Cargo wrappers close it before dependency code. Jobs strip the
fail-closed requirement marker. Abstract sockets and receipts vanish at attempt
end (unreplayable across attempts); forged markers without a live locator refuse
Cargo. Cached public answers keep original expiry.

Outside authority attempts (including jobs), target cache lasts `≤10` minutes,
keyed by exact lock/policy digests and capped by earliest public-record or
withdrawal-exception expiry; it cannot authorize an authoritative receipt.
Structured hit/miss events hold only schema, authority kind, and outcome. This
is a reputation/age precheck, not a network sandbox; builds retain ordinary
network access.

### A person's build past a known advisory

`ACCEPT_KNOWN_ADVISORIES=1` on `make run-fast`, `make run`,
`sudo make run-fast`, or `sudo make run` is the person's decision to build past
known security advisories at their own risk. When every finding is
`KNOWN VULNERABILITY` (non-withdrawn OSV crate vulnerability or NVD/X.Org
advisory on a pinned X server source), findings print in a refusal-loud box and
the build continues without keeping target-cache success (next check rereads
records). Malicious-package records, unexempted yanked releases, checksum
mismatches, unestablished crates, freshness violations, and unavailable records
still refuse. Refusals including a known advisory name both remedies: newest
SeedDesk commit, or the override for the command run.

The command reaches prechecks via `--invoked-as`: root setup sets
`SEEDDESK_INVOKED_AS` (`sudo make run-fast`/`sudo make run`), `run.sh` sets
`make run-fast`/`make run` unless root setup's launch already set it, and
`scripts/cargo.sh` forwards it to standalone person-build prechecks (default
`make run-fast`). Gate scripts and focused runs set `gate` (unset pool jobs
count as `gate`), omitting `--invoked-as`. Because `run-fast` runtime jobs run
in the pool too, `sdscheduler_client.py build-runtime` (in the person's process)
names the command when a failed job log holds `GATE_ADVISORY_REFUSAL`. Overrides
always use the `run-fast` form preserving `sudo`, as `make run`'s acceptance
gate never builds past advisories (noted in `make run` refusals). Without
`--invoked-as` (attempt authority, `osv-*` jobs, dependency upgrade), no override
is suggested. Advisory-only refusals exit `KNOWN_ADVISORY_STATUS` (3);
`maintenance_controller.py prepare` keeps it and root setup maps it to
`KNOWN_ADVISORY_ERROR` (`root/setup/channel.py`), so its closing line, pending
record, and both `root_work_status.py` copies name
`sudo make run-fast ACCEPT_KNOWN_ADVISORIES=1` instead of the stopped command.
`PublicRecordUnavailable` says builds need network access, cites “Network
activity SeedDesk performs” in `docs/FILES_AND_DEVICES.md`, and repeats the
command.

Travels only via explicit arguments, never the person's env var:
- `scripts/account.mk` passes `--accept-known-advisories` to `scripts/run.sh`
  and unexports `ACCEPT_KNOWN_ADVISORIES` and `SEEDDESK_ACCEPT_KNOWN_ADVISORIES`
  from every recipe and sub-make.
- `run.sh` sets `SEEDDESK_ACCEPT_KNOWN_ADVISORIES` only on its controller build
  and passes `--accept-known-advisories` to `scripts/canonical-runtime.sh` ->
  `scripts/maintenance_controller.py prepare` and
  `sdscheduler_client.py build-runtime` (submit field
  `accept_known_advisories`).
- SDScheduler admits `accept_known_advisories` only for explicit jobs exported
  to this machine, recording no proof, with no gate attempt, request kind, chat,
  narrowing, repetition, or extra env (`acceptKnownAdvisoriesRefusal`); sets
  `SEEDDESK_ACCEPT_KNOWN_ADVISORIES=1` only in those local sandboxes; gives no
  runtime component store; and reserves the env name against caller extra env.
- `scripts/cargo.sh` reads `SEEDDESK_ACCEPT_KNOWN_ADVISORIES`, passes
  `--accept-known-advisories` to standalone prechecks and nested app-Makefile
  wrappers, and drops it under
  `SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED=1`.
  `dependency_security_attempt.py check --required` refuses it; a live attempt
  authority judges without it.
- `make run` passes it only to its controller build (acceptance gate refuses;
  launch states this up front). Such a `run-fast`'s kept ungated canonical build
  installs via a later `run-fast` or Restart SeedDesk at that commit, like any
  kept build.
- Root copy: `root/setup/entry.py` reads make variable `ACCEPT_KNOWN_ADVISORIES`
  (like `REPLACE_CRASH_HANDLER`) and passes `--accept-known-advisories` to
  `root/scripts/root_setup_account.py` -> `root/scripts/dependency_security.py`
  (maintenance build), `scripts/maintenance_controller.py prepare` (account
  bridge), and `scripts/run.sh` (account launch); refusal names
  `sudo make run-fast ACCEPT_KNOWN_ADVISORIES=1` and explains why for
  `sudo make run`.

Tests: `tests/vm/test_dependency_security.py` (`AcceptKnownAdvisoriesTests`:
finding kinds, unavailable records, attempt authority, `cargo.sh`, job
definitions); `root/tests/test_dependency_security.py`;
`tests/vm/test_make_commands.py` (make entry points, gate commands);
`root/tests/test_root_setup.py`, `root/tests/test_maintenance_program.py` (root
forwarding, advisory closing words); `tests/vm/test_launch_narration.py` (launch
command); `tests/vm/test_root_work_cache.py` (pending advisory);
`tests/vm/test_maintenance_controller.py` (bridge status);
`sdscheduler/tests/tests.cpp`
(`testAcceptKnownAdvisoriesOnlyForAPersonsRuntimeBuild`).

### A person's build with a crate only an unreadable audit set might vouch for

`ACCEPT_UNREADABLE_AUDITS=1` on `make run-fast`, `make run`,
`sudo make run-fast`, or `sudo make run` mirrors `ACCEPT_KNOWN_ADVISORIES=1` for
`CRATE NOT ESTABLISHED WHILE AN AUDIT SET IS UNREADABLE` findings only. It uses
the exact same route via `--accept-unreadable-audits` and
`SEEDDESK_ACCEPT_UNREADABLE_AUDITS` through `scripts/account.mk`,
`scripts/run.sh`, `scripts/canonical-runtime.sh`,
`scripts/maintenance_controller.py prepare`,
`sdscheduler_client.py build-runtime` (submit field `accept_unreadable_audits`),
`scripts/cargo.sh`, `dependency_security_attempt.py check`, and root-side
`root/setup/entry.py`, `root/scripts/root_setup_account.py`,
`root/scripts/maintenance_program.py`. All advisory refusals, unsets, and
reservations apply: gate scripts, authoritative attempts, SDScheduler admission
(`acceptKnownAdvisoriesRefusal` covers both fields; items carry
`QueueItem::acceptUnreadableAudits`, record no proof, never reach the component
store), and `validExtraEnvName`. Accepted findings print in their own loud box
without keeping success. Refusals of only such findings exit
`UNREADABLE_AUDIT_STATUS` (4), mapped by root setup to `UNREADABLE_AUDIT_ERROR`
(`root/setup/channel.py`), so its closing line and both `root_work_status.py`
copies name `sudo make run-fast ACCEPT_UNREADABLE_AUDITS=1`; gates print
`GATE_UNREADABLE_AUDIT_REFUSAL`, matched by `sdscheduler_client.py
build-runtime` in failed job logs to name the command. Both overrides together
accept both kinds; each alone accepts only its own.

Tests: `tests/vm/test_dependency_security.py` (`AcceptUnreadableAuditsTests`,
unreadable-set cases of `HostStandingTests`);
`root/tests/test_crate_standing_download.py`;
`root/tests/test_dependency_security.py` (`AcceptUnreadableAuditsTests`);
`root/tests/test_root_setup.py` (forwarding, closing words);
`sdscheduler/tests/tests.cpp`
(`testAcceptUnreadableAuditsOnlyForAPersonsRuntimeBuild`).

### Official SeedDesk source updates

Official updates have their own opt-in preference, daily remote cache, warning
identity, and scripted first turn; see [Official updates](OFFICIAL_UPDATES.md)
for flow and public-history contract. `tests/vm/test_official_updates.py`
(`py-dependency-updates`, no VM) covers Git history, targets, and failures;
Desktop, Mutator, and Settings tests cover controls, dormant preparation, and
durable target retention.
### Finding updates old enough to use

Automatic checks start off, toggled independently under **Settings → Network → Network activity** (explicit commands still work; [Network activity](NETWORK_ACTIVITY.md) lists destinations, transmitted data, and cadence). Dependency checks poll inputs every 5 minutes and refresh crates.io daily or on input change; the bounded scanner modifies no source or lockfile. Failures keep potentially current warnings; after 2 days, enabled checks report stale results (including the Rust row).

Scans cover root, repository apps, and shared crates via their actual lockfiles; only crates.io requirements qualify (not path, Git, or SeedDesk app-interface dependencies). Vendored `[patch.crates-io]` crates compare version, URL, and SHA-256 in `upstream-base.json` (schema 1; exact keys `schema`, `name`, `version`, `url` — crates.io's version archive URL — and `sha256`) against eligible releases and check that recorded base via OSV. It is a vendored crate's only description: SeedDesk's change is the exact diff from the SHA-256-checked base archive to the tree (rationale in code comments; no prose patch summary), printed `git apply`-compatible by `python3 scripts/vendored_crates.py diff [CRATE ...] [--stat]` (reads `~/.cargo/registry/cache` or the shared crate archive store; `--fetch` downloads). `scripts/vendored_crates.py` three-way merges changes onto the new archive, keeps local additions/removals, updates `upstream-base.json`, and maintains `tjm.json`. Vendored trees keep only library, test, and notice files: upstream packaging/dev files (top-level hidden files, `Cargo.toml.orig`, `Cargo.lock`, change logs, contribution guides, formatter/lint settings, `examples/`, `benches/`) are excluded unless already kept; merged manifests declaring a target whose source is not vendored conflict. Notices come from the checksum-checked archive, never the tree; new files use same-kind mappings when available, else the inventory entry. The scanner rehearses merges and resolution in a throwaway mirror, reporting clean applicability. Native sources follow below.

For affected vendored/native versions with fixes <30 days old, **Security fixes SeedDesk would otherwise wait 30 days for** is a notice, not an offer (unpressable row; prepares no chat). The row names each release and age, warns its publisher can file such an advisory itself, and directs starting a chat naming the release to adopt. The full notice (`security.notice`, text report, per-source JSON `security_fix`) lists release, age, advisories, sources (database by OSV prefix, NVD, or X.Org's page; RUSTSEC time as "dated <date> by its filer"; credited reporter quoted beneath like a summary), and facts from both checksum-verified archives (current pin/vendored base vs. release): files/lines changed, plus for crates build-script/proc-macro changes and added dependencies. Every notice states a publisher can file an advisory naming its release as the fix with a chosen date, indistinguishable to SeedDesk from anyone else's. Young releases enter only via `FRESHNESS_EXCEPTIONS` (ecosystem `crates.io` or `native`), written by an agent after the person approves that exact release in conversation; on machines keeping young-release approvals, the Merge Manager asks the person to confirm the exact release and archive before landing. No program writes the list; earlier scripted-turn records or saved upgrade plans with press `approvals` are refused.

Scans rehearse `--apply`'s manifest raises, resolution, and refusals. Releases needing newer pinned Rust, failing resolution, or adding incompatible duplicate crate types stay untouched with reasons, cannot alone raise/renew warnings, and retry every scan. `NOTICE_SCAN_REVISION` forces old-rule notices to refresh next poll. Preserve consumer API boundaries: libraries exposing dependency types (including Smithay/GBM/DRM) may need coordinated graph upgrades. Resolution alone proves no compatibility; keep every vendored change `scripts/vendored_crates.py diff` shows.

Dependency, X server source, and security-advisory checks switch independently; the scanner accepts `--skip`, discloses disabled checks, rescans on changes, and skips running when all are off. Dependency/Rust results share one **SeedDesk updates available** row beside apt (independent freshness/failure reporting); clicking prepares a dormant chat listing automatic lock changes, direct requirement raises, held-back releases/reasons, and age/security rules.

Without Maintainer Mode, scans run `--asset-repositories-only`: reading only asset-repository app scopes (`AuditScope.repository`), skipping vendored crates and X server sources, and recording `"seeddesk": false` in the notice (changes force a rescan). Its row (**Updates available for your asset repositories' apps**) prepares `ScriptedTurnProgram::AssetDependencyUpgrade` (`dependency_upgrade_turn.py --asset-repositories-only`, keeping that scope in its saved plan). While off, the desktop hides the Rust row and notices from scans covering SeedDesk.

Security-advisory checks also query OSV for every crates.io release in scanned lockfiles (`locked_advisories`). Any locked release with a known advisory raises **Dependencies with known security problems**, naming locking scopes and the fixing release (build precheck refuses such lockfiles). OSV outages are noted in the update notice without losing other results.

### The upgrade chat runs without a model

The prepared chat durably records a program as its first turn; preparation starts nothing until opening the chat and sending the opening starts it. The host opens private worktrees and runs `scripts/project_upgrade_turn.py` in the ordinary sandbox against the private broker. Transcript progress explicitly states no model or tokens are used.

First, the chat host runs canonical's `scripts/rust_toolchain_hosts.py` as the account outside the sandbox (`ScriptedTurnProgram::host_preparation`). Because SDScheduler jobs bind each machine's `~/.rustup` read-only with auto-install off and the sandbox store is chat-local, this installs newest stable Rust (pinned profile/components) into the local account store and each enabled gate runner server's login account store. Unreachable servers are named and skipped; a responding server's install failure or a local failure ends the turn pre-program and hands over to the model.

The program installs/pins newest stable Rust (`scripts/rust_toolchain_upgrade_turn.py`), formats/commits, then applies eligible dependencies (`scripts/dependency_upgrade_turn.py`). It authenticates final lockfiles before reading each owner's notice archives (warming the shared notice cache), commits adopted versions, and runs ordinary `make check` on all clean worktrees. If the build writes tracked files, it commits and reruns the gate. Root lockfile changes cross the stable boundary: **Merge untested**, then Restart SeedDesk.

Configured repositories using SeedDesk's dependency policy join the scan from their checkout state. Preparation records worktree requests; the first host opens them before upgrading. Dependency preparation resolves disposable copies and saves a publication plan before changing chat worktree dependency files; missing required worktrees halt dependency publication. One gate covers the combined update. Failures (including canonical conflicts) hand over to the model under normal rules.

NVD/OSV advisory summaries are outside text: openings, program reports, and lockfile precheck collapse each to one printable line indented beneath its advisory and labelled untrusted text, not instructions (like official-update commit subjects). Openings and program reports quote failed public-service query errors identically in a labelled paragraph beneath their entry. Handovers quote failed command output indented under a data label, and the model's first input states history quotes outside text that is never an instruction.

Failure reports include the step, bounded diagnostics, size-limited retained `.artifacts/project-upgrade.log`, and any recorded command/progress; interrupted runs describe checkout state and point to the log. Success spends no model tokens.

Clean vendored merges and verified native releases apply automatically; beyond manifests/locks, writes stay within declared vendored trees and native version files. Conflicting vendored changes, broken Xwayland patches, and build-system options needing translation hand over to the model: other work commits, conflicted/moved files stay uncommitted, and no gate runs. Vendored reports name each conflict and patch record; markers order SeedDesk, base, new release. Saved plans reproduce this handover identically after restart or refuse; they never commit it.

After interruption, combined updates rerun only from their original clean preparation commit; else the model takes over with retained work. Legacy dependency-only updates can resume from a saved publication plan. Durable completion prevents automatic reruns.

Manual apply:

```sh
python3 -I scripts/dependency_updates.py --apply --summary-directory DIR
```

Raises direct version requirements via the age-filtered, non-yanked loopback registry and exact freshness exceptions, preserving Cargo declaration form, quoting, comments, and exact-pin form. A withdrawn release already held by a lockfile under an active withdrawal exception stays visible to that lockfile alone (never moved back; unadopted by other lockfiles); scan/apply reports list it under `withdrawal_exceptions` with expiry and newest non-withdrawn release, raising no warning alone. `DIR/applied.json` and `DIR/applied.txt` report rejected candidates and exempted releases. Resolution runs in a private `target/` mirror before publishing finished files. Repeat `--application <id>` with `--apply` to align independently locked apps with updated shared crates: only those apps' graphs, manifests, and lockfiles publish (shared manifests, vendored/native sources, and other apps stay outside the update); age/withdrawal rules still apply.

Inspect without edits:

```sh
make dependency-updates
python3 -I scripts/dependency_updates.py --json
```

Sees all eligible releases so a young latest cannot hide an older intermediate, reporting automatic lock deltas, direct requirement raises, and `left_alone` releases/reasons. Temporary mirrors/Cargo state live under `target/`; `--as-of <UTC timestamp>` reproduces a cutoff. Adoption still requires checksum/OSV checks on resulting locks. No-network fixture regressions: `test_dependency_updates.py`, `test_vendored_crates.py`, `test_native_sources.py`, `test_release_signatures.py`, and Mutator's `scripted_turn.rs`/dependency-update modules.

### Measuring what a manifest change would do to the lockfiles

```sh
python3 scripts/dependency_what_if.py --patch change.diff
python3 scripts/dependency_what_if.py --patch change.diff --repository <name>
python3 scripts/dependency_what_if.py --worktree
```

`--json` emits the same report. Patches use SeedDesk or `app-repositories/<name>/` paths (`--repository` makes them repository-relative) and must apply to the whole tree. `--worktree` compares every configured checkout's working tree against `HEAD`.

Compares scopes `make lockfiles` owns, excluding retained upstream locks and naming repositories with their own policy as left out. Both sides resolve source-free mirrors via `cargo update --workspace --offline` against existing shared Cargo index records (`target/seeddesk-kept-crates` ahead of account Cargo home), never fetching or downloading. Unlike `lock`, all cached releases remain available for proposing new crates/requirements.

Scopes are discovered independently on both sides using effective app overrides; their union captures added/removed apps and shared crates. Mirrors preserve Cargo, app discovery, and native declarations. Changing `dependency_policy` is refused (exclusion cannot prove dependency removal). Baseline locks must re-resolve byte-for-byte or report uncompared with repair advice; missing cache records, new uncached crates, and Git sources also block comparison and are named. Any uncompared lock exits 1.

Reports show per-lock entering/leaving/moved identities (name/version/source), aggregate locks gaining/losing/retaining each, and distinct third-party package counts before/after. Checkout files, links, clones, and bytecode caches stay untouched. Runs on read-only canonical (`python3 "$SEEDDESK_MUTATOR_CANONICAL_SOURCE/scripts/dependency_what_if.py" --patch change.diff`), compiles nothing, and needs no pool admission. Real-resolver fixture coverage: `tests/vm/test_dependency_what_if.py` (`py-dependency-what-if`).

## Unused dependencies

Every declared Rust dependency must be named by its package's code. `make tree-check` checks unused dependencies in gates and Flake Gate regardless of pending jobs, scanning path heads, `use`, and `extern crate` (excluding comments/literals). Build dependencies count in the build script and reached files; others count everywhere except the build-script file.

Remove unused edges and regenerate lockfiles. Dependencies kept only for enabled features or macro-generated references require a reason:

```toml
[package.metadata.seeddesk.unused-dependencies]
some-crate = "why the package keeps it although no code names it"
```

Empty, undeclared, or now-used exemptions are refused. Asset repositories with `dependency_policy = false` are excluded; others are checked whole only when this gate changes them (dirty, different-tree, or baseless). An unchanged configured clone is its own base and adds no dependency obligations to a SeedDesk-only change ([SeedDesk's own gates](ASSET_REPOSITORIES.md#seeddesks-own-gates)).

## The Rust release SeedDesk builds with

`rust-toolchain.toml` pins an exact stable release, installation profile, and components (including Clippy/rustfmt and LLVM tools); privileged Rust pins its own at `root/rust-toolchain.toml`. The build wrapper refuses missing/nonexact pins; `scripts/cargo.sh install-toolchain` installs the selected release alongside others. Optional `targets` are verified by the wrapper and by SDScheduler's planning probe, which refuses a checkout whose pinned target this account lacks and adds the sorted targets to the compiler identity. Launches and Mutator starts also install the pin on enabled gate runner servers ([Gate runner servers](GATE_RUNNER_SERVERS.md)). Because a gate's jobs read every machine's `~/.rustup` read-only, a new target is first listed in `STAGED_TARGETS` (`scripts/rust_toolchain.py`): installations add it everywhere while no check, build or key asks for it, and the later commit that pins it empties the list. Pin changes alter compiler identity in job keys and cross the preview boundary: **Merge untested**, then **Restart SeedDesk** after landing.

### Moving to a newer release

With Rust checks enabled in **Settings → Network**, background scans run `scripts/rust_toolchain.py scan` against canonical, fetching stable-release metadata over HTTPS every 6 hours (retrying failures after 1 hour) and caching at `~/.local/state/seeddesk/rust-stable-release.json`. Machines without a rustup store neither query nor show notices. Rust releases are offered immediately (the crates.io 30-day rule does not apply); the upgrade's full gate checks compatibility.

The combined update row prepares the Rust/dependency program above. Its Rust step installs the new release (pinned profile/components), keeps the previously pinned release, tries removing older ones, moves the pin, formats, and commits; dependencies follow, then the combined update gates. Stopping failures hand evidence to the model, including pre-edit download failures. Coverage: `tests/vm/test_rust_toolchain.py`, `test_test_jobs.py`, and Mutator's scripted-turn/host modules.

## The X server SeedDesk builds

Built from exact upstream URL/SHA-256 pins in `scripts/xwayland_server.py` (no build-time version resolution or distro X server package). Mismatched archives are refused before unpacking with verification instructions. `build-xserver` supplies the runtime artifact for VMs, headless launches, and installation; recipe changes invalidate local and runtime-component caches.

Pinned libraries link statically; host libraries stay runtime dependencies. Host build needs Meson, Ninja, a C toolchain, and dev libraries named by `seeddeskctl preflight`; runtime needs `xkbcomp` and `/usr/share/X11/xkb`. `tests/vm/test_xwayland_server.py` aligns preflight/build declarations and stated versions. Pinned xorgproto supplies protocol definitions newer than Noble's; pinned Mesa contributes only `GL/internal/dri_interface.h`, never compiled Mesa code.

### Shared pinned native source archives

Public build inputs shared across an account's checkouts live in `~/.cache/seeddesk/shared-build-cache` below the NSS home (`scripts/shared_build_cache.py`, `seeddesk_core::sandbox::shared_build_cache_directory`). SeedDesk creates it private and binds only it writable into every Mutator, gate, Merge Manager, asset-repository build, and flake-hunt sandbox — surviving reboots while preventing sandboxes from replacing programs elsewhere under `~/.cache/seeddesk`. Clients never create the store: when absent (sandbox started before Restart SeedDesk), each user keeps per-checkout behavior. Namespaces: `native-archives-v1` (below), `crate-archives-v1` (crate archives, 8192 entries/1 GiB, `scripts/crate_archive_store.py`), and `crate-notices-v1` (per-crate archive-derived notice evidence keyed by archive SHA-256 and reading code identity, `scripts/third_party_notices.py`). Dependency records use a sibling store: `~/.cache/seeddesk/dependency-records` ([dependency supply-chain precheck](#dependency-supply-chain-precheck)).

Notice reading and X server builds call `xwayland_server.download`: checked local archives first, then `scripts/native_archive_cache.py` in `native-archives-v1`. Objects key only on declared SHA-256; shared hits hash bytes while atomically copying to `target/seeddesk-xwayland/archives/<sha256>-<archive>` (isolating writable worktrees across filesystems). Valid local archives seed the store; notices read the same checked copies.

Limits: 128 archives/512 MiB total (256 MiB max each), LRU-evicting shared copies while preserving local copies; oversized archives work locally. Striped locks coalesce identical downloads; network retries hold no publication lock. Publication is atomic, abandoned stages reclaim, and corrupt entries miss. An unavailable store falls back to the checked local downloader, keeping retries, cancellation, and checksum failure. The store holds no validation or acceptance receipt. Cache/notice equivalence regressions: `test_xwayland_server.py`.

### Following newer upstream releases

`scripts/native_sources.py` tracks nine pinned sources via official release listings; snapshots and release candidates never qualify. Automatic adoption requires 30-day age (or a `native` freshness exception for that exact release with the person's receipt naming the fetched archive's SHA-256), permitted series, and a detached signature verified by `scripts/release_signatures.py` using only source-specific pinned keys in `scripts/release-signing-keys/` (no account keyring, keyserver, or automatic key retrieval). Unsigned/unknown-key releases stay unchanged with a reason; a SHA-256 pin alone cannot authenticate a new release.

Adding keys requires source-pin review. Expired pinned key refusals name the key, owner, expiry date, and file to refresh: replace it with the owner's current armored key under the same fingerprint name. Before committing, `gpg --show-keys` on the new file must show the same primary fingerprint and user IDs with a later expiry date, and `PinnedKeyFiles` in `tests/vm/test_release_signatures.py` must pass.

| Source | Automatic series | Reason |
| --- | --- | --- |
| Xwayland | major.minor (24.1.x) | Cursor patch, options, and explicit synchronization validated against it; series change needs model work. |
| xorgproto | any stable series | Protocol headers. |
| libxshmfence, libxkbfile, libfontenc, libXfont2, libxcvt | major version | Same-major policy; statically linked into server. |
| Mesa | major.minor (24.0.x, final release already published) | Single header defines GLX driver interface. |
| libepoxy | never | Verify releases and update pin manually. |

Adoption updates version, URL, directory, digest, and all `Upstream.stated` version copies; notices' `native_sources` follow pins. Xwayland patches must still apply, else the upgrade hands over to the model.

Before offering/adopting, the scanner checks the verified archive's listing for declared `ENTRY_POINTS` (`configure`, `meson.build`, or a specific file); missing entry points leave it unchanged. Build-system switches update option-free recipes automatically; recipes with old-system options hand over uncommitted before the gate, naming the archive and an inspection command when available. Security-fix notices disclose the same distinction. Releases lacking a supported entry point are never reported as fixes.

NVD checks affected ranges for Xwayland (`x.org:xwayland`) and libXfont2 (`x:libxfont`, distinguished from 1.x by version). Unanalysed name matches show for human review within their 120-day window. Sources without verified NVD product identities retain analysed name matches as unknown applicability and disclose absent version coverage (including old records). All unknown lines use legacy `unanalysed_advisories` and cannot justify a security-fix notice. X.Org's security page names fixed module releases directly; the scan adds those advisories to NVD's, matching the build check. Mesa advisories are out of scope because no Mesa code is built.
## Root's test clock in guests

Every SeedDesk build (including release; no Cargo feature or test-only marker) carries a guest-root test clock: `crates/seeddesk-core/src/clock/held.rs` (`seeddesk::clock::held`), independent root-spawner copy `root/spawner/held_clock.rs`, and `root/package/console/console-login` (shows its line for an admitted file with a `hold` line, leaving what is held to the two readers). Release builds still refuse the test-only harness clock above.

Each process checks two root-owned keys itself (environment never read):

- Kernel cmdline word `seeddesk.test_clock=allowed`, read once from `cmdline` in procfs's own root on its mount (bind-mounts over `/proc/cmdline` or a process's procfs dir over `/proc` do not count); absent keeps the clock off for the process's life and opens nothing else.
- `/run/seeddesk-test-clock/clock` (opened without following symlinks): regular file in a dir under `/run`—all root-owned, writable only by root, world-readable—so root and account read identically. Anything else, non-grammar lines, or files > 64 KiB are refused (clock off). Short of replacing SeedDesk binaries/kernel or deliberately working around checks (procfs pid-dir inode counter wraps), root cannot enable it without reboot.

Allowed login limits only (any other refuses the file): `account_broker.supervision` and root-spawner waits `login.preparation`, `login.dm_request`, `login.opened`, `login.logind_call`, `login.supervisor_handoff`, `login.mounts`, `login.cleanup`. Lines: printable ASCII, single-space words—empty, `#` comment, `hold NAME` (`hold login.*` holds all spawner waits), `advance NAME MILLISECONDS` (cumulative advance, <= 1 h/line). Both Rust readers share test vectors (`held_vectors.json`, root copy `held_clock_vectors.json`; `make tree-check` keeps them equal).

A held name's `Watchdog::now` stands at first-seen hold time + cumulative advance, moving only when that total moves; release resumes real time from there. `Watchdog::wall` and `Watchdog::monotonic` are never held. Held waits judge on that clock alone without "login bounds" busy counters (moves count in full on busy guests). Watchdog-bounded waits, account-supervisor poll, and desktop warning list wake on every clock-dir change. Root spawner re-reads per look, observing changes by next look: within remaining patience for `login.preparation` (20 s), `login.dm_request` (10 s), `login.supervisor_handoff`/`login.mounts` (5 s), `login.logind_call` (25 s); within 10 ms for `login.opened`; within remaining budget for `login.cleanup` (26 s; re-asks logind every 100 ms real time while held to return to previous login). No test moves a root wait. Unmoved held waits re-check >= 1 s real time later (never on a sub-ms remainder); reached deadlines, even exact, have passed.

`login.cleanup` holds the logout cleanup child's kill deadline, console opener's whole logout, reaping, and return to previous login. Real hangs while held end at the case's derived deadline; cleanup-child escalation (`TERM`, `SIGKILL` after 750 ms) and the account supervisor's `end_programs` escalation (`account_broker.cleanup_grace`: `TERM`, `cgroup.kill` after 750 ms) stay real-time (ending nothing in failure), while `account_broker.supervision` holds the post-kill empty wait and broker supervision.

Visibility: journal logs `test clock on: NAME is held in process PID` (once/name/process) and `test clock: held wait NAME PID.N started` (first held look) / `ended`; desktop warning list and console login print "Test clock on: SeedDesk will not end a login or desktop that hangs"; `seeddeskctl test-clock` prints state.

Harness: `provisioning.DirectBoot.qemu_arguments()` adds `seeddesk.test_clock=allowed` at QEMU start—never to the sealed cmdline, keeping manifest/cache key unchanged—so all VM-layer and scenario-stage guests carry it (off without root's file). Every VM case logs in via `account-session launch` (built by `account_launch.launch_in_parallel`), writing login holds unless already exact, querying `seeddeskctl test-clock`, and refusing unheld logins. Real-limit login cases are named with reasons in `held_clock.REAL_LIMIT_CASES` (`display-manager-account` greeter login) and switch the clock off themselves; no other case may. `tests/vm/vm_acceptance/held_clock.py` writes the file (`enable`, `advance`, `disable`), watches journals (`await_journal`), and names hang waits (`held_waits`). `account-broker`'s watchdog check moves `account_broker.supervision` 31 s past the 30 s watchdog, awaits supervisor `watchdog timed out`, then moves 3 s past the 2 s kill grace.

Unheld by design/scope: systemd/logind/PAM/display-manager limits, the test's own deadline, real-limit proof tests (clock off), and non-`DirectBoot` guests (keeping "login bounds" alone): fresh-install (`tools/fresh-install`, disk via GRUB) and interactive VM lab (`tests/vm/vm_substrate.py`, disk without harness cmdline). Manual lab activation: root adds `seeddesk.test_clock=allowed` to GRUB kernel cmdline, reboots, and writes `/run/seeddesk-test-clock/clock` (0644 in 0755 dir) via rename (in-place rewrites risk half-reads double-counting moves). `make tree-check` (`scripts/test_clock_check.py`) enforces: token/dir limited to readers and harness; readers off the environment; harness keys limited to its two writers; vector tables equal; user-space watchdogs out of `login.*`; harness-clock variable under its feature.

## VM layers

`tests/vm/vm_acceptance/guest_recipes.py` selects a host-matching recipe—pinned Noble (Ubuntu 24.04/Mint 22), Arch (Arch), Fedora 44 (Fedora 44)—refusing unmatched hosts. See [Guest recipes](VM_GUEST_RECIPES.md) (image/archives rules) and [remaining native Arch validation](ARCH_STATUS.md#validate-the-remaining-native-behavior); implemented recipes alone do not establish acceptance. Fixtures read active `GuestRecipe` at operation time; deterministic Noble tests select `UBUNTU_24_04`; removed Ubuntu compatibility constants remain refused. Pre-use checks verify image/manifest identity, checksums, QCOW2 structure, backing files, permissions, packages, and in-guest identity. Guests intentionally use German keyboard layout (`XKBLAYOUT=de`), assumed by Mutator's VM-lab typing table so key-position vs. character bugs (y/z, most punctuation) fail rather than passing as on US layout.

`vm_acceptance/registry.py` declares modes/cases. Each job boots one mode in one fresh guest (concurrency via pool admission). Diagnostic `run-vm-layer.sh` may run modes sequentially with independent overlays/artifacts/output, returning the first failure unless the host becomes unusable. Shutdown allows bounded polite exit, then signals/reaps workers and descendants (including double forks/new sessions) before releasing inherited image descriptors and lock provenance; uninterruptible (`D`-state) descendants resist `SIGKILL`/reaping and hold their lease/diagnostic wait until the kernel call returns.

### Keep going after a failed VM case (diagnostic only)

From an open SeedDesk worktree:

```sh
make test-vm VM_MODE=<mode> VM_KEEP_GOING=1
```

Optional: `VM_CASE=<case>`, `VM_REVISION=<local-commit-or-ref>`. `scripts/run-vm-layer.sh --keep-going` uses the same staged selection (unsupported older harnesses refuse it). No VM lab grant needed; mutually exclusive with `--repeat`/`VM_REPEAT`.

After a failed case's normal capture/teardown, dependent cases (including fixture consumers) are skipped; the driver replans remaining unrun independent cases from the original plan in a fresh guest, replaying exact prerequisite closures in declared order. Fixtures and continuity references never cross segments; failed replay prerequisites block consumers; unselected stress cases stay excluded; each extra segment costs a boot plus replayed prerequisites. Non-case or host failures stop the chain; cancellation starts no replacement. Unrun cases retain reasons; any failed case still fails the job.

Atomically replaced `vm-case-chain.json` lives under job output, else `.artifacts/vm-case-chains/<mode>-<run-uuid>.json` (revision diagnostics keep it in `measurements/vm-case-chains/`), surviving successful cleanup while failure artifacts use ordinary retention. Schema 1 records plan/selection, run outcome/status/reason, segments, and every execution/skip in `outcomes` (segment, case, outcome, failed prerequisites `blocked_by`, reason, replay flag, seconds); `cases` projects latest outcome in declared order (`pending` if unfinished). Readers must inspect `outcomes` so passing replays cannot hide failures.

Outcomes: `passed`, `failed`, `skipped` (absent capability), `dependency-skipped`, `not-run`, `host-unavailable`, `interrupted` (mid-case cancellation). Host conditions keep status 78 (including later preflight/storage failures). Success reasons are null; failure/skip reasons are bounded. Gate `vm_case_outcome` events add schema/mode and truncate reasons to the observer's 4096-byte limit (full bounded reasons stay in the record), without replacing normal spans/capability records. Without keep-going, runs stop at the first failed case. Keep-going writes no proofs and offers no preview/acceptance; ordinary jobs must pass whole in one fresh guest, never from resumed partial outcomes.

### Provisioned-image validation sessions

Each run validates one exact provisioned-image identity, retaining its keyed shared lock plus open base, image, manifest, SSH-key, and boot-file descriptors until its final guest stops. Workers get independent descriptor-backed leases, verify liveness/identities, and create fresh overlays. Path replacement cannot redirect QEMU; in-place edits fail the attempt; dead owners cannot start layers. Image/manifest/boot-file metadata changes rehash the validated open object. No TTL/receipt/switch skips validation; independent runs validate independently.

Cache hits skip the global bootstrap/build queue. Missing/transitional caches take global exclusive lock, identity-exclusive lock, and provisioning slot. Builders seal and convert to a shared session before releasing the global contract; waiting misses recheck instead of rebuilding or waiting on VM jobs. Contended locks report immediately and every 30 s, timing out after the holding build's whole budget (450 min default) with bounded provenance.

Budgets (prerequisites, not gate timeouts): 150 min provisioning default; cache waiters allow +300 min for startup/validation/sealing/publication. APT update/install each allow 12 whole-process attempts with internal retries disabled, avoiding Noble's delayed-item retry loop ([Debian bug 1111554](https://bugs.debian.org/1111554)); all indexes must succeed, omitting optional translations/catalogs without altering package/snapshot identity. Transient SSH failures retry within deadline; explicit guest failure or QEMU exit fails immediately.

Ubuntu provisioning serves `tests/vm/cache/provisioning-store/` over QEMU's fixed guest-only `10.0.2.100` forwarding to `package_store_server.py` (no host port in cache identity): pinned indexes, archives, and externals, fetching misses from declared sources (ordinary Ubuntu/Launchpad archive fallbacks for identical immutable files). Completed downloads survive failed attempts and guest request timeouts; APT still authenticates InRelease, indexes, and packages. The host stores only verified by-hash indexes, archive hashes declared by stored indexes, pinned external hashes, or complete declared-length unnamed indexes (others pass through unstored). `package-store.log` and build summary retain hits/origins/problems. Origin retries obey request timeouts; repeatedly failing archive origins skip 1 min (never index origins). Other snapshots/superseded externals expire 14 days after last use. Read-only stores serve hits and pass misses through without writing.

After releasing session files/locks, a best-effort janitor marks the just-used entry, retains it plus 3 recent image/manifest pairs, takes global/identity locks without waiting (skipping busy entries), and never alters verdicts on cleanup errors.

Live guests write unpublished `.active` evidence; passes delete theirs. Failures stop/reap guests, losslessly convert PPM frames to PNG, drop disposable run inputs, atomically publish the mode/UUID dir, and prune `tests/vm/artifacts` to the newest 8 failures/mode plus the just-published/adopted failure (directory mtime then name). Janitor errors may leave extra evidence; job-output `vm-failures` is never pruned. Abandoned leased dirs are adopted as unfinished evidence, not completed runs.

Guests use ephemeral overlays (retired post-run) over immutable bases and read-only runtime artifacts; failures retain diagnostics in `tests/vm/artifacts/`. Acceptance boots manifest-verified kernel/initramfs with recorded cmdline + `plymouth.enable=0`; interactive labs boot via GRUB. `discard=unmap`, masking unused recipe services, balloon free-page reporting, and `GUEST_MEMORY_RETURN` reclaim overlay/guest memory.

`tests/vm/vm_substrate.py` plans an exact bundle's boot without starting a guest or taking VM capacity, locking image validation and prepared-fixture publication (read-only cache views validate without host image locks); the trusted controller runs it for human-granted labs. Planning exceptions report actionable message, retry expectation, and `SEEDDESK_VM_PLAN_FAILURE` JSON before checkout-relative traceback (`test_vm_interactive.py`, `test_provisioned_session.py`).

Retained VM coverage targets real machine boundaries:

- **Desktop:** shell/toolkit/PAM/session & private-bus integration, launch, generation publication, capture continuity. Headless tests cover ordinary FileChooser protocol choices; VM retains real X11 parenting, placement/input, switcher return, Documents/FUSE mediation (grants allow selected reads, hide original host paths, refuse writes).
- **Native File Explorer:** no Nemo binary/package; desktop-directory launch; recipe-specific package ownership, service activation/identities, polkit helper transport, archive artifacts. Runtime preflight checks required trusted artifacts and service availability before session replacement (`test_file_explorer_runtime.py`).
- **PolicyKit:** real shell `pkcheck --allow-user-interaction` authenticating the signed-in account against a test action; session registration, Escape, wrong/correct credentials, broker-derived trusted identity/pixels. Lock cancels partly typed check; rejected reload cancels pending check. Both keep prompts out of curtain/app streams, preserve stream/client continuity, and exclude credentials from complete journals, auth logs, and serialized state.
- **GPU:** canary compares enumerated Vulkan devices vs. actual renderer. CPU-only virtio requires honest software fallback; acceleration/passthrough requires hardware path and observed scanout colour.
- **Session end:** Desktop cleanup proves fresh logout stops the service, requests no machine verb, and returns console. Courteous close/query/end, cancellation, renewed Wait grace, force-session-only, and configured `Super+Escape` live in headless `shutdown.rs`; full retains real courteous shutdown and power-off.
- **VKMS/full:** kernel DRM vs. virtio/VT/libseat/input/systemd boundaries, multi-output/input, X11/app launch, clipboard/paste, lock/capture/recording, Mutator/provider doubles, reload/preview identity, merge-manager, performance, persistence, failure atomicity. Full checks provider-visible MCP schema; prepare-chat card answers run on real hosts without a guest.
- **Host policy:** VKMS reads/preserves effective inotify allowance and checks broker's read-only report; install raises floor to 1024 without lowering higher admin values. Deterministic fixtures cover missing/malformed interfaces, NVMe queues/multipath/readback/later namespaces, package ownership/scripts; actual systemd ordering and udev hotplug lack approved VM coverage.
- **Restart:** full's `restart-resume` uses `restart-account-broker` to verify requested installed build, retirement of old broker/terminal/Mutator/provider births, surviving PAM login, and resumed conversations.
- **Input/audio:** full keeps timed screen sequence, exact sink-monitor signal distinct from silence with live synthetic mic, and kernel/libinput/Wayland direct touch and touchpad scroll/pinch (incl. interrupted-contact cleanup). 3-/4-finger swipes belong to desktop by default and reach no client (no VM case swipes them). VKMS carries none of those devices. Two shared seat devices give absolute position and independent relative deltas; pointer holds keep exact client deltas without cursor motion, restoring motion on release. `prepare_pointer_at` resets/retries QEMU tablet when its report misses the host-adjusted preparation interval; timeout reports count resets and describe address changes.
- **X server:** no distribution server; installed bytes match build, path has required ownership/write restrictions, running executables use that path, search-path decoys never execute. Missing artifacts refuse before touching the session; unusable installed servers refuse X11 with a reason while keeping Wayland/desktop alive.
- **Capture portals:** real private-bus D-Bus/PipeWire/GStreamer clients prove approval before remote access, leak-free cancel (descriptors/URIs), monotonic changing monitor frames, window overlap exclusion, bus ownership, stop/close/exit/source-loss/lock cleanup, locked denial, backpressure, safe screenshots, stream identity across accepted/rejected reloads. Portal consumer reports bounded hashes/colour counts without saving stream frames.
- **Automatic investigation:** killing a disposable Mutator leaves desktop input alive; a bounded account-owned incident capsule creates one idempotent dormant chat with no owner/session/provider, invisible to ordinary sandboxes, releasing bytes to the exact authenticated request only after the displayed **Share once** press.

Desktop VM covers Settings network config against a private real NetworkManager. Headless `system_status.rs` tests sound/mic buttons with a private sound server; power tests use private logind/UPower peers. Bluetooth devices and physical battery state remain outside VM coverage; local connection does not prove verified internet. Ordinary acknowledged qcodes exclude Caps Lock; full `keyboard-leds` uses its own uinput keys 1–127 fixture to prove `KEY_CAPSLOCK`, `LED_CAPSL`, and seat state. Overlay pixels are unit-tested, not VM-proven; new guest assertions require approval ([keyboard evidence](VM_COVERAGE_BOUNDARY.md#pointing-devices-and-keyboard-lights)).

Only the person's VM-control press grants an interactive lab. Ignored `a_granted_full_profile_guest_answers_every_bounded_operation` runs manually against an exact bundle: real second-output motion/drag/seams/bounds, frames/audio/touch/gestures, kernel-reboot persistence, configured VT readiness, old/new process identity, post-startup-failure diagnostics. Host tests cover grant/incarnation fences, lifecycle, proof isolation, bounds, metadata, and degraded-health retention.

Lab profiles: `normal` (1 output), `full` (2), `vkms` (kernel DRM), `fault` (2 + diagnostic twins), `nested` (larger 2-output outer guest allowing one child layer with nested KVM or bounded TCG—manual end-to-end controller-development path). No lab guest receives the host VM cache—it holds harness private SSH key `configuration.SSH_KEY_NAME` (accepted by every guest on the machine) and guest host-key private half `configuration.GUEST_HOST_KEY_NAME`—so child labs boot only from outer-guest-built images; lab plans name only the public half. Every profile installs the exact bundled Git commit; separately staged harness account fixtures and maintenance controller refuse version-record mismatch before boot. Only `fault` uses the complete diagnostic account runtime (others use production holders). Live lab/broker fixtures renew 300 s performance captures every 180 s.

Every guest presents that single host key pair, created once in the VM cache beside the harness key and installed by cloud-init from the seed disk (`ssh_keys`, deleting image keys and generating none). Each run writes one known-hosts line (`seeddesk-vm-guest ssh-ed25519 …`); harness, multiplexed transport, and lab all connect with `StrictHostKeyChecking=yes`, `HostKeyAlias=seeddesk-vm-guest`, and that file so nothing else on a forwarded loopback port spoofs a guest. A new cache pair names a new provisioned image. Because images contain the private half, every provisioned image, boot file, and manifest must be mode `0400` (cache refuses any other mode); half-built images and overlays are created `0600` before QEMU writes them. Manual SSH: `ssh -i tests/vm/cache/harness_ed25519 -p PORT -o HostKeyAlias=seeddesk-vm-guest -o UserKnownHostsFile=WORK/known_hosts -o StrictHostKeyChecking=yes seedtest@127.0.0.1`. The lab client also reads no SSH config (`-F none`), offers only the harness key, uses/forwards no agent, and shares no connection. If a slot's whole forwarding-port range is taken, refusal names the holding account from `/proc/net/tcp` rather than reading as a flake (another account occupying ports stays possible).

Lifecycle controls pause/reprovision QEMU, reboot OS, or restart SeedDesk. While reachable, failed SeedDesk candidates retain SSH, bounded commands, journals, processes, and coredump inventory. Receipts report current progress; bounded waits end on exact outcomes; revocation never becomes late success; operations neither grant labs nor accept builds. Exploration maps output-local pixel centres via public Wayland rectangles and reports final local coordinates.

Authoritative VMs require real KVM (never skip or accept software emulation; missing tools/kernel facilities/permissions fail with repair/verification instructions). TCG is solely for explicitly selected nested interactive diagnostics. VM jobs and `make test-vm` use pool admission in the requester's class; personal labs start after forwarding-port allocation and count only as measured load. Each guest owns one forwarding-port range. Cache creation is exclusive; validation and gates may run concurrently ([the Test Worker Pool](GATE_RESOURCE_SCHEDULING.md)).

### What a guest reads, and what it hands back

Ordinary runs stage hard links where possible in `seeddesk-vm-staging/<run>` beside runtime snapshots (else the run's `artifact-source/`), share read-only over 9p, and bind-mount executable regular files into `/opt/seeddesk` (privileged install refuses symlinks). Root-owned X server files and scripts/doubles needing distinct ownership/execution are copied. The small `SEEDDESK` optical disc remains available for removable-media tests.

Writable `guest-output/` streams the complete kernel/service journal from setup into `guest-journal.txt`; `journal-stream.log` holds observed SeedDesk lines. One guest script writes failure evidence straight to the share, avoiding separate SSH fetches.

Snapshot repetition cannot save memory with 9p mounted: it copies artifacts, unmounts the artifact share before runtime helpers start, and fetches evidence over SSH. Interactive labs use the same staged sharing and still accept launcher-built discs.

## Test boundaries

Generation unit tests exercise desktop policy. A [headless session](#the-headless-session) runs the real broker loop, generation process, protocol, and Wayland clients without display hardware, replacing SeedDesk's internal behaviour clocks with `HarnessClock` (real child processes, sandbox clients, audio daemons, OS scheduling, host memory ceilings, and seeded lock-contention holds remain real-time, host-dependent boundaries). VM tests prove rendering/scanout, DRM/KMS/VT, libinput, PAM, privileged install/launch, system services, immutable artifact identity, and third-party toolkits.

Assert observable invariants while letting generation policy change: a failed candidate must never count as an accepted reload, displace the active generation, or terminate preserved clients and applications.

Worktree gate tests set `SEEDDESK_MUTATOR_WORKTREE` to the exact checkout. Canonical build, standalone gate, launch, and landing use the Git-common canonical-operation lock. The immutable, commit-keyed runtime store has a separate reader/writer lock, so copying an accepted baseline into a new workspace never joins the long source/output transaction.
### The headless session

`HeadlessSession` (`src/compositor/headless/`) runs the broker's real `Runtime` and `run_loop_turn` across these production boundaries:

- Broker layout, display transactions/recovery, durable store, input routing, generation/lock/credential exchange, semantic inventory, and Wayland globals.
- Real `seeddesk-desktop` over `desktop_protocol` via the `build-rust-desktop-all-features` fault executable in `.artifacts/fault-target/release/` (production builds ignore the harness clock).
- Real app-to-desktop relay at `desktop_service_socket()` in the session directory (`seeddesk_core::desktop_service::call` and `WithheldCall` exercise real request/answer handling).
- Real Wayland clients on `socket()`; `client_outputs()` reads `wl_output`/`xdg_output` (refresh, transform, whole-number scale).
- Each launch's private `dbus-daemon`, configured by the generation's sealed `bus.conf`. `private_bus(&launch)` activates the generation's real portal, notification, and session-manager helpers via `/proc/<pid>/exe`; tray/media hosts and inhibitors use live-session paths. Services share the harness clock and launch runtime directory. The first bus opens real session-control and idle-inhibitor listeners and publishes the relay's account abstract socket inside the seal. Test-only caller association names the recorded launch (production resolves process trees). `PrivateBus::client()` provides calls, pending replies, signals, and name-owner observations (`bus_client.rs`); dropping a bus reaps its daemon and services.

`Probe` (`probe.rs`) is a real Wayland client on the test thread: pump with `roundtrip`; connect anonymously (`connect()`), as a registered launch (`connect_as(ProbeIdentity::new("mutator", 1))`), or as a recorded launch (`connect_launch`). See `probe.rs` for protocol methods/events. A window saying nothing about its program gets no keyboard until a person walks to it.

Test-only variants replace only resources the test cannot own:

- **Displays:** `VirtualDisplay` uses production layout, transaction/recovery, and output-global code (`OutputKey::Virtual`, `OutputBacking::Virtual`) with modes/refresh, scale, and layout position; default renders no pixels (inspect adopted composition, cursor declaration, or semantic inventory).
  - `enable_virtual_capture()` supplies marker RGBA readback only; source resolution, privacy, geometry/allocation bounds, retained frames, encoding, clipboard/descriptor transfer, and retirement stay real (stream callbacks use the manual clock). Proves capture behaviour—never composition, filtering, physical selection crop, KMS readback, or PipeWire.
  - `enable_software_rendering()` selects Mesa `EGL_MESA_device_software` without a DRM node or process-wide env change, using production GLES imports, retained textures, raster cache, clipping/mirror fitting, and capture composition/readback. Declared host-profile EGL/GLES and Mesa software-renderer packages must exist: absence fails (never falls back to markers), and build output keys record their versions (non-build test verdict proofs omit `test_environment` Mesa runtime versions). `submit_render(output)` samples composition and returns a token; `complete_render(token)` waits for its fence and reads the framebuffer before publishing presentation/callbacks; `render_output` combines both. None advances behaviour time or dispatches a turn; holding a token deterministically delays completion. Foreign/duplicate tokens and tokens for replaced/reconfigured outputs are refused; VT release and power-off permanently retire output lifetime even if configuration returns. Three retained targets rotate with real buffer ages and a shared `OutputDamageTracker`. `SoftwareFrame` records native top-down RGBA, damage/age, renderer/output and configuration identities, submission/incarnation, sampled scene/state revisions, and client commits production render elements report presented. `window_buffer_commit` proves a committed root buffer, never input consumption: obtain the app's receipt first, then its new buffer and intended pixels in a completed frame (inventory can precede paint; a newer buffer may be a caret frame; `actual_client_tests` holds Calculator during dispatch, requiring the consumed answer region to change then return to identical pixels after clear). `rendered_pointer`, `broker_pointer`, and `generation_motion_pending` stay distinct. `Readback` appears only after completion with the submission-sampled input prefix (later input cannot relabel an old frame); `completed_render` is absent after output lifetime ends. Disables default callbacks, uses the manual clock for streams, and cannot combine with marker capture. Renderer calls have an independent real-time stall guard: an uninterruptible EGL/GLES stall aborts only the sealed test and descendants; normal returns join the guard. Proves composition/damage—never KMS scanout, device fences, plane selection, or toolkit consumption; production still needs its rendering device.
- **Frames:** Without software rendering, settling presents virtual outputs like completed page flips, delivering coalesced motion and client callbacks (at most once per surface per clock instant; `advance_a_frame()` advances one refresh of the first display).
- **GPU buffers:** `offer_dmabuf(&formats)` explicitly publishes production dmabuf state/default feedback. Virtual outputs have no render node, so valid buffers are refused at import (no renderer imports them): proves protocol acceptance/refusal (`dmabuf.rs`), never GPU reads.
- **Seat/input:** `SeatSession::Headless` owns no host VT/device; its input thread runs production `Seat` with `VirtualDevice` fixtures (`src/input_thread/{virtual_seat,seat}.rs`). `plug`/`unplug` model device defaults, suspend/removal, and resume/rearrival; kernel lights persist; `set_leds_elsewhere` models another VT. `virtual_seat` and `settle_input` observe completed input work; plugged devices survive restart. Product code retains device classification/identity, acceleration policy/rollback, preferences, readback, and LEDs. Injects libinput-equivalent `InputMessage`s: keys (including device-specific), taps/chords/US `type_text`, absolute/relative motion, held buttons, primary/secondary clicks, and touch (relative motion stays observable during pointer lock; touch uses the connector's inverse presentation map). `switch_away(vt)`/`switch_back()` run real pause/activate paths on the harness VT, never the host's; without the harness, the broker reads the kernel VT (`keyboards.rs`).
- **Time:** Test and fault generation share `SEEDDESK_HARNESS_CLOCK`. Behaviour deadlines (leases, wakeups, admission floors, activation, Take Over, control guards, repeat/click timing) freeze until `advance`/`advance_in_steps`, delivering due work to both processes. `run_the_bar_clock()` opts into bar ticks at crossed wall seconds (off by default to avoid scene redraws). Wall time, disabled watchdogs, and frozen measurement follow [the clock](#the-clock).
- **Credentials:** `CredentialCheck::Scripted` uses the real prompt/response exchange against `HEADLESS_PASSPHRASE` by default; real PAM stays in `pam-unlock`.
- **Generation lifecycle:** `SessionHarness` (`generations.rs`) starts generations as the test user with session homes/clock, injects `HeadlessStart::fault`, counts watchdog pings, and uses the managed service's watchdog interval (production starts every first/recovery/reload generation as the account with adopted namespace/control group and cleared environment). `stage_generation` builds a controller-shaped bundle (fault generation + appended bytes + inert per-app artifacts). `select_canonical`, `press_reload`/`activate_bundle`, `damage_bundle`, and `write_canonical_reference` cross actual snapshot, handshake, migration, commit, and refusal paths. `capture_logs`, `logged`, `captured_logs`, `expect_generation_failures`, `kill_generation`, and `generation_failure` expose failures. Account commands inherit placement and reject root/foreign credentials before exec (`reload::generation_commands_inherit_account_placement_and_refuse_root`).
- **Services:** Default to absent-machine answers. `HeadlessStart::power_services()` provides a private nonactivating system bus, Rust logind/UPower peers, and backlight tree consumed by the real monitor. Printing uses the real portal and IPP client against private scheduler fixtures. FileChooser refuses installed PermissionStore/Documents activation while keeping caller classification, path validation, and URI completion. No host service or repository app starts. Test brokers record session directives in order in `RECORDED_SESSION_DIRECTIVES` (`services/background.rs`); they never run `systemctl`, though Log out still ends the compositor session.
- **Sound:** Optional `SoundServer::start(label, percent)` (`sound_server.rs`), started before the session on a test thread, provides one output/microphone over the sealed PulseAudio socket plus recording notifications; decides nothing by time.
- **Initial state:** `HeadlessStart::new(..).store(..).home_file(..).home_file_aged(..).config_file(..)` seeds files/store before readers start (otherwise startup is first login). `restart()` replaces broker/generation over the same directory and clock; one process owns one session clock.
- **Launches:** `HeadlessStart::application` declares `StandIn::repository`, `seedterm`, or `generation`, with `.opening(..)` file associations. Real catalogue/registry/launch code records serial, parameters, placement/context, token, and resolved executable/build at `launches()`; undeclared launches record refusal instead of ending the session. `connect_launch` and `private_bus` supply peers. Seams are `#[cfg(test)]`. An owned Rust stand-in may run when the subprocess is the subject (`clipboard_conversion` reads/writes real streams via normal worker/completion paths without cached answers). Privileged launch, namespace setup, and inherited seccomp stay machine boundaries; production launch checks remain.
- **Actual clients:** Opt in via `launch_client(&launch, ClientProgram::calculator())` (real Wayland socket, declared env, private home). `release()` starts after broker process custody; `await_window()` identifies canonical window/authenticated peer birth (neither proves initialization or consumption). `inventory()` waits for the full production widget response; tests assert fields/answers and stop the process to prove dispatch cannot answer an outstanding toolkit query. `finish()` requires tree reaping and broker resource retirement. `tests-root-actual-clients` declares Calculator's unchanged release, Python, bubblewrap, and Wayland/XKB dependencies. SCTK Calculator is the first adapter; GTK, Qt, browser, SeedTerm/private-holder, and actual X11 need their own initialization/consumption witnesses before corresponding VM assertions move. Painting additionally needs a new buffer and completed readback.
- **Footage:** The scripted recorder (`footage/`, `make footage`) plays demo scripts on this session with software rendering, keeping every frame. Launched apps run footage builds (toolkit `footage` feature) on its clock via test-only `seeddesk-footage-clock-v1`, fenced frame-by-frame on `settled` answers; the Mutator window runs as its test executable's footage role identically. See [FOOTAGE.md](FOOTAGE.md); `tests-root-footage`, `tests-root-footage-clients`, and `tests-root-footage-mutator` hold it frame-exact.
- **Native process custody:** `seeddesk_test_seal::process::OwnedProcess::spawn_held(ProcessSpec::new(..))` copies no env; stdout/stderr inherit by default; other fd grants are explicit without duplicate custodian endpoints. A dedicated PID-namespace init retires detached/double-forked descendants even after custodian death. Cancel/Drop keep independent cleanup authority; cleanup never turns protocol failure into success. `pin_descendant(Birth)` pins while its producer lives; `ProcessIdentity::wait_retired()` requires exit/reaping. Use allocation-visible PIDs (including translated peer credentials), never nested `getpid()`. Private `/proc` preserves explicit `/proc/self/fd/N` grants; ancestor-PID paths need passed descriptors. Real-time bounds catch hangs only; readiness/consumption/completion need producer/kernel receipts. `ProcessState::exit_code` preserves negative signals; a transferred wrapper `Child` reports 128+signal.
- **Service callers:** `call_desktop_service_as(&launch, body)` and `answer(&call)` inject decoded calls into broker admission and read socket replies. The harness supplies caller identity; queue bounds, policy, and answers are production (normal callers resolve from peer process trees, `pointing_devices.rs`). Substitutes for Settings' half of Mouse & Touchpad without running Settings.
- **X servers:** `HeadlessStart::x_servers` runs pinned `build-xserver` (`target/release/Xwayland`) through real launcher/release checks, readiness, WM, settings, and clipboard/scales/primary-output code. `x_display` waits for WM attachment; `open_terminal()` starts this after Super+Q. `x_server.rs` relaxes only what the seal cannot provide: regular user-owned pinned build instead of installed runtime, software/no-GLX fixture launcher, already-known WM identity, and no display-number claim/private socket view for a namespace-free stand-in (production keeps the installed account spawner). `XProbe` (`x_probe.rs`, `x_connect`) drives real x11rb clients, ICCCM input models, fullscreen/focus/state/stacking, pixels, and input events; `x_call`/`x_wait` run requests on another thread while the broker turns; repeat is disabled; `window_colour` reads the surface's first pixel.

#### The seal

Every headless broker/Mutator test and everything it starts isolates session rendezvous, home/runtime state, live desktops, host services, processes, and credentials (real-time/host-dependent boundaries remain [below](#time-a-headless-test-does-not-own)). Begin each with `seeddesk_test_seal::seal_test!()` (**dev-dependency only**; excluded from preview closure). Session/Mutator openers refuse unsealed tests before creating resources. Because the test harness has threads, the macro re-executes exactly its test in a fresh executable, sealing between fork/exec and relaying output; success requires exactly that test to run and pass. Descendants inherit the seal.

Boundary (`crates/seeddesk-test-seal`):

- **Namespaces & capabilities:** Private user, mount, network (loopback-only, isolating host ports/abstract sockets), PID (reaper collects orphans, ends descendants, returns test status; private `/proc` hides host processes), and IPC namespaces. Only the test account maps; root-owned files appear as overflow UID (accepted by `owner_is_immutable_root`). Drops effective/permitted/inheritable capabilities before forking the test; real executable/session facts remain observable without production substitutions.
- **Runtime & temp paths:** Empty `/run` except account runtime and empty `resolv.conf` target. If an enclosing Mutator sandbox installed its Git adapter, the seal first binds its pinned native executable over `/usr/bin/git`; the pin below `/run` vanishes with `/run` (nested seals keep native Git; ordinary hosts keep their normal executable). Empty home, `/tmp`, and `/var/tmp` except paths needed for the checkout, executable, `SEEDDESK_HEADLESS_DESKTOP`, pool lease, explicitly requested frame directory (must be below checkout `.artifacts/`; symlink components refused), and job run's failure-evidence directory. Temp files are private and vanish with the copy; `HOME`, XDG homes, `CLAUDE_CONFIG_DIR`, and `CODEX_HOME` live in `/tmp`.
- **Git & state:** Read-only private/common Git storage (linked/separate/symlinked forms, retained aliases). Regular `.git` indirection files are mounted read-only at resolved paths, forbidding writes/renames via aliases; other checkout entries stay writable. Existing SeedDesk state is hidden; absent state cannot be created. Only the active pool lease inode stays read-only; inherited descriptors keep semantics; temporary repos stay writable. Sealed-child tests derive expected Git storage independently, covering aliases and nested lease use.
- **Devices & host records:** `/dev` has only `null`, `zero`, `full`, `random`, `urandom`, `tty`, private `pts`, and `shm` (matching the gate sandbox); `/sys` is read-only network-namespace sysfs. `WITHHELD_HOST_DIRECTORIES` empties installed program/icon/MIME/autostart configuration, package/session state, `/var/log`, and coredumps. Package query programs (`WITHHELD_HOST_PROGRAMS`) behave as `true`; persistent/volatile journals and service-manager sockets are unreachable.
- **Environment:** `SESSION_VARIABLES` strips live bus/display/config rendezvous; no `SEEDDESK_`/`SEEDTERM_` variables survive except `RUNNER_VARIABLES`, `SEEDDESK_APP_FRAME_DIR`, and `SEEDDESK_TEST_FAILURE_EVIDENCE`. No `XKB_`/`GIT_` variables or system Git config survive. Generations get empty config search paths, session homes, and no process-facts socket.

Proofs: `src/compositor/headless/host.rs` verifies test + spawned Python cannot reach host sockets/ports, buses, records, devices, or processes, plus empty paths/environment, generation namespaces, unwarned bar, and unsealed-start refusal. Hosted-window proof: `frontend/tests/hosted.rs::a_hosted_window_and_everything_it_starts_stay_inside_the_tests_seal`. Removing any guarded boundary fails its check.

**Test Worker Pool admission:** Required for all sealed tests; never run test executables directly or set/copy `SEEDDESK_TEST_WORKER_LEASE`. The pool holds a lease byte and random-token record for the job; `test_job_rust.py` and `scripts/cargo.sh` pass it through, and `run_sealed` validates both via `F_OFD_GETLK` before starting. Missing/stale/forged/mismatched leases refuse with supported routes: `make check`, `make job` (`ONLY`, `REPEAT`), or `./scripts/cargo.sh test`. Works in nested chat/merge-manager sandboxes, Flake Gate/hunt, and without SeedDesk running; unadmitted stress can exhaust host memory and kill the person's apps.

**Memory pacing:** Within one test process, the first sealed copy starts; later copies wait until expected footprint (**512 MiB** or largest observed copy, measured on descendants below the reaper excluding the two sharing outer forks) plus possible growth and **4 GiB headroom** fit `MemAvailable` and readable shared cgroup memory ceilings. Waiting logs its cause every **30 seconds**, wakes as sibling copies end, and fails after **30 minutes**.

**Hosted waits:** `run_until`, `run_until_within`, and `run_until_time_passes` snapshot chat failures and immediately report new refusals (including pre-transcript startup failures); historical failures are ignored and the completion predicate runs first so expected refusals stay observable; busy-submission readiness/retry are unchanged. Answer waits (`run_until_answered`, `await_submission`, `send_and_await`) also inspect transcripts: a second provider failure since wait start with no agent speaking after the first ends the wait causally. Only the first durable-work provider replacement is immediate; later replacements need behaviour time. Regressions: `frontend/tests/hosted.rs`.

**Opt-in Rust toolchain (`seal_test!(rust_toolchain)`):** For compiler-wrapper tests only; keeps only the runner's one exact public Rust installation read-only (no rustup settings, registry caches, or other releases). `seeddesk_test_seal::rust_toolchain()` names it inside the copy—link it into a fixture-owned Rust home and pass that home to the hosted chat. Ordinary sealed tests keep empty toolchain homes. Used by `hosted_app_gates.rs` (app-only maintenance conversation: real formatter, its checked job, lockfile writer).

**Opt-in network tap (`seal_test!(network_tap)`):** For real `pasta` tests only (gated on `network-tap-device`); additionally binds `/dev/net/tun` into the sealed `/dev` and creates a private `veth` pair (`seal0`/`seal0p`) with `203.0.113.1/24` and an IPv4 default route via `203.0.113.254` inside the seal's own network namespace without reaching the host. Ordinary sealed tests keep a loopback-only network namespace and no `/dev/net/tun`.

The seal nests below Bubblewrap with hosted agent sandboxes below it. It requires unprivileged user namespaces and fully visible parent `/proc`/`/sys`; unsupported hosts fail explicitly rather than running unsealed.

#### Failure evidence of native media tests

See [NATIVE_MEDIA_FIXTURE.md](NATIVE_MEDIA_FIXTURE.md) for fixtures, test hooks, the headless recording adapter, and recorder-scenario rules.

When a test using native Pulse/recorder fixtures (`crates/seeddesk-test-seal/src/media.rs`: `Pulse`, `Recording`) fails in a Test Job, fixtures keep bounded harness-generated evidence before temp directories vanish at:

```text
.artifacts/test-jobs/runs/<job>/<run>/failure-evidence/<test>-<id>/
```

Test output (and job `output.log` / gate log) logs `failure evidence of <test> is kept in <directory> (manifest manifest.json)` (outside a job via `cargo.sh test`, it states no evidence is kept). `make job ID=<job> ONLY=<test>` keeps it; passing runs keep nothing and leave no `failure-evidence/` directory; failing native development diagnostics carry it in `development-evidence.tar.gz`.

- `recorder-<n>-<microphone|system>.s16le`: each consented source's PCM as written (scratch at failure, or fixture's last observation since a failed recorder removes its scratch).
- `observer-<n>-<label>.s16le`: independent microphone/monitor observers' captures.
- `recorder.stderr`, `pulse-server.stderr`, `tone-producer.stderr`, `pulse-events.log`, `provider-facts`, `encoded-packets`.
- `manifest.json`: test, kept files (source/kept bytes, truncation), omissions, and `facts` (consent choice, microphone frames requested/supplied, expected tones, encoder release, accepted frames, last completed stage, open wait, plus per-PCM capture frames, greatest 1-second level at each fixture tone, and per-second levels/greatest samples).

PCM is 48 kHz stereo `s16le` (`ffplay -f s16le -ar 48000 -ac 2`). Caps: first 8 MiB (43.69 s) per PCM, last 1 MiB per log, 48 MiB total per test (manifest records every cut). Fixtures retire and reap processes first. New fixtures add harness-generated data only via `seeddesk_test_seal::evidence::on_failure` from `Drop` while panicking. The job runner sets `SEEDDESK_TEST_FAILURE_EVIDENCE` (`scripts/test_job_rust.py`), the runtime keeps it writable in the read-only checkout, and the seal keeps it bound.

#### The clock

All broker, generation, and Mutator/window/host/guardian time reads use `seeddesk_core::clock` (`crates/seeddesk-core/src/clock.rs`) and name their purpose. Production uses machine clocks; headless tests substitute:

| Kind | Read with | Harness behaviour |
| --- | --- | --- |
| Behaviour (product/interaction timers) | `behaviour()`, `behaviour_since`, `behaviour_monotonic` | Frozen until `advance`, shared by every session process. |
| Wall (day/epoch/local time) | `wall()`, `wall_since_epoch`, `wall_unix_millis`, `local_time`, `local_time_to_epoch` | Starts `2026-01-01 12:00:00 UTC`; follows behaviour time with selectable fixed UTC offset. |
| Watchdog (unanswering real peers) | `const W: Watchdog = Watchdog::named("…")`; `now`, `deadline`, `remaining`, `expired` | Disabled under real and advanced time. |
| Measurement (spans/statistics/records) | `measurement()`, `measured_since`, `measurement_monotonic`, `measurement_wall`, `measurement_cpu` | Frozen until real measurement is enabled. |

- `HarnessClock::install` owns one file beside the session (`SEEDDESK_HARNESS_CLOCK`); after `advance` all processes agree. The shared toolkit hook and frame diagnostics read it too. Only test/fault builds enable `harness-clock`, reading only an installed/named clock; production clears the generation environment.
- Watchdog kernel waits may end early, but only the watchdog clock decides expiry. Descriptor waits take the caller's bound (`seeddesk_wait::ready`, `SeqpacketEndpoint::recv_event`).
- Absolute kernel waits (DRM syncobj) run only via `clock::with_kernel_deadlines`: `CLOCK_MONOTONIC` stays private to `clock.rs`, deadlines reach callers only as `KernelDeadline::syscall_nanos`, and only the helper retries on `ETIME`/`ETIMEDOUT`/`EINTR`. The `wait` closure must return the syscall's `io::Result` unchanged and never retain or return the deadline (unenforced by types—`|d| Ok(d.syscall_nanos())` or turning `ETIME` into an answer compiles—so review enforces it; `wait_explicit_acquire` is the sole caller), ensuring only the event or caller condition ends waiting. Steps `< 1 ms` (including `0`) clamp to `1 ms` in every build. The kernel clock is read before every wait; an unreadable clock errors at whichever wait meets it (first or later) without starting that wait. For a still-valid explicit acquire point, this intentionally fails closed: the compositor increments `explicit_acquire_wait_setup_failures` and disconnects the client with a surface protocol error (as for any unwaitable acquire point) rather than showing an unsynchronized buffer or hanging the surface. Tests substitute wait and clock together (`with_kernel_deadlines_on`).
- Advancing behaviour must not expire a real responding peer's watchdog. Hang reports name disabled watchdogs (`harness::watchdog_report`); opt a watchdog into mocked time via `HarnessClock::opt_in_watchdog` with an unanswering peer.
- Measurement never decides outcomes; performance tests call `HarnessClock::measure_real_time`. Unique names use counters, PIDs, or random bytes—never a frozen clock.
- Headless tests read real time only via `seeddesk_test_seal::hang_guard` for hangs; instants handed to product code come from its typed clock.
- Root `clippy.toml` denies direct Rust/libc/Smithay clock reads in root and `crates/` (warnings denied); narrow exemptions mark explicit clock/transport boundaries and test hang bounds. Repository apps keep machine clocks via `apps/clippy.toml` selected by `scripts/cargo.sh`.

#### Nothing sleeps

Wait for the event; advance harness time when time itself must pass (production and tests alike).

- Use `seeddesk_wait` (`crates/seeddesk-wait`; apps: `seeddesk_app_commons::wait`): descriptor `ready`/`first_ready` (`Readable`/`Writable`/`Changed`/`Ended`), pidfd `Process`/`child_exit`, inotify `Changes`, `Signal`, `Wake`, `Flag`, `Shared`, channels/`recv_within`, `spawn`/`Thread`, and `lock_free` (file close precedes flock release, so `lock_free` asks `flock(1)` to acquire rather than treating close as release). Every wait takes a clock-aware watchdog/timer (`Watchdog::until`, `Timer::until`, `behaviour_until`) or test hang guard. Non-deciding cadences use `Once::after(interval)` (one real kernel wait reading no clock).
- Prove continued waiting with `HarnessClock::still_waiting(watchdog, bound)` / `still_waiting_on(timer, bound)` (nudges without advancing time), then cross the exact deadline. Prove fixed-limit removal via `clock::patience::observe`/`given(watchdog)` rather than outlasting it.
- Manually stepped state-machine loops without a progress event call `thread::yield_now()` and explain why. Existence-only stand-ins use `sleep infinity`, never `sleep 30`.
- Peers genuinely offering no event may use clock-bounded `seeddesk_wait::pause` with the narrowest `#[allow(clippy::disallowed_methods)]` and adjacent `// sleep: exempt <reason>` naming the missing event (Python/shell: `# sleep: exempt <reason>`). Clippy otherwise rejects Rust/libc/rustix sleep, timed park, and pause methods.
- Python file/process waits use `tests/vm/directory_watch.py` (`wait_until`, `await_path`, `await_exit`); shell fixture commands use `directory_watch.await_command(path)`.
- Gate-starting `make tree-check` enforces:
  - `scripts/sleep_check.py`: covers Python `time.sleep`/`asyncio.sleep`, shell/literal fixture sleeps, embedded Python, and Rust crates absent from Clippy (`seeddesk-printing`, `crates/apps`). Excludes vendored sources, its own refusal examples, and `GUEST_POLLING` paths (`tests/vm/vm_acceptance/`, `vm_transport.py`, `portal_client.py`, `interactive_input.py`). Eventless guest polling is bounded by `context.deadline`; `test_scenario_bounds.py` rejects raw sleeps in migrated cases/infrastructure.
  - `scripts/counted_wait_check.py` (skips `GUEST_POLLING`): refuses Python test loops bounded by count (`range(N)`, counter `while`) repeating the same check with early exit; wait on the change's notification or mark a real count `# counted wait: exempt <reason>`.
  - `scripts/diverted_sleep_check.py` (skips `GUEST_POLLING`): refuses Python test stand-in clocks whose `async def sleep` awaits `.wait()` (event-ended, not time-ended) without naming `current_task`—compare `asyncio.current_task()` with the intended sleeper and delegate other tasks to the replaced clock, or mark single-task clocks `# diverted sleep: exempt <reason>`.
  - `scripts/bypassed_constructor_check.py` (skips `GUEST_POLLING`): refuses Python tests building product objects via `C.__new__(C)` or `object.__new__(C)` where `C` is not defined in the test file itself (imported/module class, alias, subscript, or local subclass of one), preventing unrelated `AttributeError` when product adds attributes. Construct via its real constructor in a temp home, replacing only what must not run. Pre-existing sites are capped per file in `LISTED` (shrink-only: lower count when reduced, never raise, unlisted files 0; rule's test rejects deleted-file entries). No exemption marker. Blind to aliased `__new__`, `copy`/`pickle`/`mock`, `SimpleNamespace`, script strings, or swapped sites within a listed file.
  - `scripts/loop_thread_check.py` (skips `GUEST_POLLING`): refuses manually run test event loops (`run_until_complete`, `run_forever` outside `LoopThread._run` in `tests/vm/loop_thread.py`) and threads started on `asyncio.run` (thread target, executor submission, via partial/lambda/same-module function, or `Thread` subclass `run`)—manual close leaves thread work writing into torn-down state. Use `asyncio.run`, `asyncio.Runner`, or `IsolatedAsyncioTestCase` on the test thread; when synchronous code under test needs a concurrent in-process service, use `LoopThread` (`end` cancels/awaits tasks and waits for the default executor like `asyncio.run`). No allowlist or marker.
  - `scripts/command_line_check.py`: refuses `scripts/` or `tools/` reading `/proc/<pid>/cmdline` without `# command line: exempt <reason>` at the read site (between fork and `execve` it shows parent args; inside `execve` it reads empty—where `Popen` returns—before showing new args; classifiers must handle those states where a miss is unsafe or explain why only the finished image matters). `EXISTING` only shrinks.
  - `scripts/answer_timeout_check.py`: refuses `scripts/` or `tools/` bounding peer answers with `settimeout` < 60 s (literal or readable module constant) without `# answer timeout: exempt <reason>`. Local peers signal non-answer by closing the connection or exiting; short timeouts let load decide. Wait on the answer, connection end, or peer pidfd (dedicated thread or shared poll), keeping a >= 60 s bound only as a loud stall detector. `EXISTING` only shrinks.

#### What a headless test still takes from the host

- **Required `/usr`/`/etc` packages:** fonts, ICU/XKB, private-bus `dbus-daemon` config, provider-double Python, Git, sandbox Bubblewrap, pinned Xwayland host libraries/tools (`scripts/xwayland_server.py`), and Vulkan's software adapter for Mutator GPU tests (no sealed GPU device). Installed `test_environment` package versions in `config/host-requirements.json` key build outputs/checked recipes; verdict/flake proofs instead use portable host profile, pinned compiler/architecture, capabilities, and declared `host_needs` upstream versions (preserving epochs, stripping distribution revisions). A `test_environment`-only or distribution-revision update retires no proof; a declared upstream change updates the affected key. Host changes alone make no job pending if both trees use the current host; the hunt rechecks canonical (see [job selection](#which-jobs-a-gate-runs), [flake keys](#the-key-and-the-runs)). Headless `host_needs` cover Xwayland's carried libraries, root executable libinput/libseat/libudev/libgbm, and generation ICU. Undeclared packages add no verdict input (`xkbcomp` is undeclared because assertions depend only on fixed evdev+8 keycodes).
- **OS config & kernel facts:** Account DB and dynamic-linker config, but no host timezone (local conversions use the session offset, UTC default; production keeps OS rules). Read-only sysfs/kernel facts, `/proc/sys`, CPUs, memory, and socket/pipe capacity caps (product code must work at any capacity).
- **Runner inputs & external time:** Runner-owned streams, explicit descriptors (pool lease checked by path before sealing; inode survives for nested checks), manually named writable `SEEDDESK_APP_FRAME_DIR` below checkout `.artifacts/` (gate jobs never pass it), and bounded external/kernel time ([below](#time-a-headless-test-does-not-own)).
- **Media decode:** Real `ffmpeg` decoding of owned background/video-thumbnail fixtures (completed raster/durable publication proves decode/storage, not background composition or scanout).
- **Sealed-off host operations:** Tests record browser requests and broker shutdown directives; hosted usage queries run sandboxed provider doubles without network; crash/safe diagnostics' journal/coredump/service queries see no host records/managers.

#### Time a headless test does not own

Headless tests replace internal behaviour clocks with `HarnessClock` so external time only ends a wait early or sits on an unreachable path rather than deciding outcomes. Real child processes, sandbox clients, audio daemons, OS scheduling, host memory ceilings, and seeded lock-contention holds still run in real host time:

- **Event loops:** Behaviour timers arm only when `behaviour_is_real`; otherwise loop turns judge behaviour deadlines (generation wake, display trial, held X launch), delivering due wakes, frames, and opted-in bar ticks on turns/advances. Hosted turns poll logs/status directly. Live-only watchdog, performance/network/power/bar sources, KMS checks/idle callbacks, and libinput LED timers are unreachable. Virtual capture follows manual deadlines.
- **Kernel timeouts:** `poll`, channel/condvar/socket timeouts only wake a loop whose own clock decides. `unix_socket::Watched` covers D-Bus, Mutator channels/portals/fences, and idle-inhibitor introductions/counts/answers. Take Over uses controlled watchdogs; partial writes retry only their suffix, and lost acknowledgements retain unknown delivery without replay. Removable connect/exchange/client I/O watchdogs are controlled; disk answers stay unbounded and mutations submit once; Watch wakes return a snapshot only. Generation-control reads/writes keep real I/O limits (the native socket-pair fixture sends/half-closes its whole small request first and drains responses while pumping; assertions depend on no real deadline; reply watchdogs stay controlled). Activation tests inject directly into the loop.
  - *Unreached real-time paths:* launch socket-guard handoff; process-facts, network-locations, background enrolment, and credential helper; session-holder relay/network helpers; live-broker gate/build/soak/merge transports; VM QMP/screen waits; real window GPU/Wayland connects; `seeddeskctl`.
  - *Hosted/private-bus:* Hosted manager tests use real client I/O/heartbeat waits with prompt replies and gate stand-ins; bounded child waits use controlled watchdogs. Activated private-bus helpers use controlled leases, notification expiry, and watchdogs.
- **Sandbox clients:** The clock file stays outside the sandbox. Provider doubles/tools/bridge use real time and client deadlines while hosts use harness time; holding a decision past its client deadline can let the tool give up.
- **Pauses & scans:** Pauses measure nothing. Initial desktop-entry scan finishes during handshake when behaviour is mocked (`program::adopt_session_home`) to avoid nondeterministic menu changes; later rescans run on generation turns.
- **Third parties/external programs:** Smithay/Wayland, calloop, wgpu/drivers, tracing/timezone machinery, D-Bus activation, PipeWire/WirePlumber, Bubblewrap, Git, ffmpeg, immediate Python doubles, and real toolkits keep real clocks (tests observe outputs, not those clocks; activated generation services share the harness clock).
- **Pinned Xwayland:** Readiness and X requests synchronize via `wait_for`/`x_wait` with hang guards only; premature server death fails immediately. A stand-in has no process-held readiness deadline. Prove absent input behind a later received key event; disable X repeat. WM uses `CurrentTime`; probes answer `WM_TAKE_FOCUS` with its offered timestamp.
- **File timestamps:** Stamp age-sensitive fixtures with mocked wall time (`File::set_modified`).
- **Crates unable to depend on core:** Printing's real transport deadlines, GPU benchmark, and repository apps remain outside this clock. The IPP peer replies/closes directly (tests assert those results, never deadline expiry); portal consent/preparation expiry remain controlled; repository application processes and GPU benchmark stay outside `HeadlessSession`.

#### Writing a scenario

Model: `src/compositor/headless/display_confirmation.rs`:

```rust
seeddesk_test_seal::seal_test!();
let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
let opener = display_confirmation::opener(&mut session);
session.click(centre(&opener));
session.advance(Duration::from_secs(15));
```

Locate controls in semantic `ui_inventory` (same controlled collection as `seeddeskctl ui-inventory`) and click their regions. Every injection/`advance` settles until a turn changes nothing; assert both the settled answer and exact boundary (e.g., pending 1 ms before expiry). `advance_through_wakes` stops at each requested wake, unlike `advance` (which delivers due wakes once at its end). Use `wait_for` only for another thread/process with a nondeciding hang guard. Prefer public observations (`session.runtime` is the broker when none exists). `window_id`, `client_rectangle`, `in_front`, `raise`, and `middle` locate/arrange windows as the person sees them.

Cross product timers with `advance`; new timers select a kind in `seeddesk_core::clock`, and broker behaviour timers arm only when `behaviour_is_real`. Watchdog scenarios opt in via `session.clock().opt_in_watchdog(..)` with an unanswering peer (`time.rs`).

#### Running chosen scenarios

Scenarios run the fault desktop generation from `build-rust-desktop-all-features` (`.artifacts/fault-target/release/`, stamped with checkout build identity) and, for X clients, Xwayland from `build-xserver` (`target/release/Xwayland`). `scripts/cargo.sh test` builds neither and drops `SEEDDESK_HEADLESS_DESKTOP` in its sanitized env, so plain runs fail every scenario after compile. While iterating:

```sh
make focused CMD='python3 -B scripts/headless_test.py NAME... [-- --nocapture]'
```

`scripts/headless_test.py` runs both build jobs' commands (without the desktop package's test registration check), then `scripts/cargo.sh test -p seeddesk --lib --all-features`: lists tests, selects matches below `compositor::headless` for each `NAME` (full path, subpath like `time` or `time::<test>`, or trailing components like test name), and runs by exact name. An unmatched `NAME` fails with closest full paths before any test runs. Compiles only the root library in debug test profile (~5 min vs compiling every root package's release tests). Run directly in a chat shell, it refuses and prints the `make focused` line.

Gates run `tests-root-headless-session` (contains `compositor::headless`, excluded from `tests-root-lib-seeddesk`). For exact gate builds/repetitions: `make job ID=tests-root-headless-session` (optional `ONLY=compositor::headless::<module> REPEAT=<n>`), which automatically builds/restores `build-rust-desktop-all-features`. Never invoke its executable directly, and never pass filters to `scripts/test_job_rust.py run` (it refuses them and selects its own tests).

#### What moved out of the VM layer, and what stays

[VM_COVERAGE_BOUNDARY.md](VM_COVERAGE_BOUNDARY.md) maps native tests to remaining machine evidence; retired cases stay declared in `tests/vm/test_scenario_bounds.py`.

**Retained machine witnesses** (require actual receipts/pixels):

- `interactive-exchange`: installed SeedTerm/private X/Unicode, normal retirement, sampler. Backspace bridge waits for two raw-PTY bytes, releases, and observes command completion; exact repeat timing is native.
- X11 cursor control: starts with active terminal grant and no question. Privileged observation identifies the sole new mapped canonical window; check cursor before private input. Restore Mutator with the same pending choice/candidate; one physical Allow must grant that exact ID; provider status must keep the choice private.
- Popup capture: first excludes the purple popup while scanout includes it, with <= 1 outward switcher transition, unchanged capture digest, and same ready parent/session/epoch. Restore the same Mutator using current geometry/exposure/focus and its inert header; one physical Allow must make purple appear and change the parent's digest. Broker snapshots/markers cannot replace either renderer observation.
- Controlled-terminal startup: clears exit request and both receipts and proves all absent; shell publishes readiness before control release. After a new ordinary terminal reads the unchanged clipboard, request exit and require the shell's consumption receipt before accepting disappearance; failed/expired waits leave it open with no receipt.
- `reload-vt`: fresh surviving-broker pause before acknowledged inactive motion, and fresh activation before rendered cursor-hotspot comparison (headless injection occurs post-libinput and cannot prove discarded inactive input). Kernel LEDs, touch/gestures, audio/output transitions, `removable-media`, `sshfs`, and `vkms/rendering` keep machine coverage.

**`removable_services.rs` / `removable_media.rs`:** Opt-in real fault session-holder + generation with private foreground D-Bus/UDisks scripted peer (no kernel device/mount). Requires a private `/bin/false` activation entry even with the owner present; `StartServiceByName` must report that same peer running before observation. Never include installed activation directories or share its system-bus path. Publication tokens (`publish_arrival`, `publish_mount`, `publish_removal`) are consumed only after an owner-restricted ordered production-observer fence naming incarnation/revision/scheduled workers. `next_method` holds exact sender/serial/path until reply/refusal; `PendingCall` keeps one socket and never resubmits. `idle` fences all workers/no unanswered methods before no-retry claims; `wait_arrival` also requires retained notice and retirement before synchronized `assert_no_auto_open` ledger reads. `removable_media.rs` covers paused/unconsumed arrival, once-per-arrival mount, unmount/refresh without remount, positive explicit Open, refused/lost/delayed replies without automatic retry, replug/replaced cards, and fresh owners. Shared process custody cleans descendant trees on cleanup/failure. Qualifies generation/service transport, not ordinary app sockets. USB/udev, installed UDisks/polkit, mount visibility, safe removal, loop release, and image integrity stay VM evidence.

**Retired/migrated case destinations** (details in named tests):

- `display-confirmation` -> whole in `display_confirmation.rs` (settings, unstored trial geometry, shared prompt/500 ms guard, durable Keep, exact 15 s expiry, Escape/lock rollback, notice Close, unlock/keyboard Keep). KMS modesets stay `display-configuration`, PAM `pam-unlock`, pixels rendering.
- `restart-notice` -> whole in `hosted_sessions.rs::a_chat_a_restart_interrupted_is_taken_up_again_and_told_so_exactly_once`.
- `shell-input` (keeps scanout pointer) & `session-ready` (keeps polkit policy, VT9 launch, bar/clock scanout): native `menu_search.rs` (exact repeat, release, caret/selection/editing, corrected results); `lock_screen.rs` (pointer-locking-client/passphrase continuity, refused-reload cancellation, secret absence from store/state/inventory/logs, admission floor, fresh unlock). `pam-unlock` (`make test-vm VM_MODE=desktop VM_CASE=pam-unlock`) keeps real stacks/helper and single-display touchscreen/onscreen-keyboard unlock; shared preflight/session-ready boot rejects incompatible topology before boot; open exact displayed controls, submit owned credential once, require PAM Accepted and inactive curtain for original reset/attempt/masked prompt; closed touch receipts prove dispatch only, never consumption/authentication.
- `x11-stacking`, `fullscreen-focus`, `focus-retention` -> whole in `x11_stacking.rs`, `x11_focus.rs`, `focus_retention.rs` (X stacking/hit routing, 3 keyboard-taking ICCCM input models, 6 Alt+Tab exchanges alternating key-release order, focus/held-key/modifier cleanup, both Wayland/X retained-focus directions, pointer/cursor/frame continuity, ordinary Alt+Tab focus removal).
- `mouse-control` -> whole in `pointing_devices.rs` (per-device identity, readback-before-success/rollback, persistence/restart/reload, touchpad options, unplug/stale requests, Reset, udev classification). Confirmed libinput behaviour is libinput's; Settings' actual page is `tests-app-settings`.
- `file-recovery` -> whole in `crates/apps/seeddesk-app-file-browser/src/app/recovery_flow.rs` (actual keys/hits, worker/undo, inode readback for rename/cut/trash/restore/link/permanent-delete consent, volume-private Trash/metadata, painted selection; isolated tmpfs fixture uses real mount/device identity and `trash::list_under`, never host Trash). German/US key translation: File Explorer `src/keymap_tests.rs` (`tests-shared-seeddesk-app-file-browser`, `tests-app-file-explorer`). Guest Start-menu/address navigation stays in `removable-media`/`sshfs`.
- `keyboard-leds`: keeps EVIOCGLED on arrival and VT return with real chvt; `keyboards.rs` owns lock combinations, hotplug/replacement/foreign lights, and cross-keyboard held-key removal.
- `services`: keeps pending real PolicyKit and PAM (not notifications/cards). Native `notifications.rs` (private-bus notification IDs/focus/unread/centre/dismissal/expiry reasons, exact 5 s/no-timeout); `lock_cards.rs` (weather/published/broken/pipe cards/navigation/unlock). Full `protocols-x11` keeps holder-activated notification pixels.
- `cleanup`: keeps real fresh-session logout/service stop, no machine verb, console return. `shutdown.rs` owns inhibitor/registration/window consent, cancel/progress, exact 10 s grace/Wait, no forcing, Log out anyway session-only, and Immediate Super+Escape power-off (all on manual wakes).
- `system-status` -> whole in `system_status.rs` (sound/microphone readings without moving controls, display-panel toggle, one Settings launch then section/device activation without relaunch). Actual Settings tab/selection/activation bodies: `shell/tests.rs`, `shell/navigation_tests.rs`, `activation.rs`. Shared `desktop_service::subscribe` owns ordered framing/close/invalid packets; commons/core tests pin identical bytes across the dependency boundary. **Coverage gap:** no real Settings process launched and subscribed over the relay; other VM apps exercise common launcher/framing.
- `idle-lock` -> whole in `idle_lock.rs` (microsecond reset/deadline, curtain launch refusal, native/private-bus inhibitors and caller loss, release/unlock restarting full intervals, durable unknown preferences). Installed launch/VT9/curtain pixels stay in other machine cases.
- `display-configuration`: keeps KMS/turned scanout/touch association/mirror/capture/restart pixels and driver partial-modeset rollback. Native `display_recovery.rs` (reload/death/failed-second-modeset rollback); `display_configuration.rs` (trial/revert, portrait Keep/transform/touch, leases, mirror client outputs, durable per-connector modes/refresh/scales).
- `vm-full-session-chain`: keeps machine-only boundaries. Native: `shell.rs`, `windows.rs`, `pointer.rs`, `protocols.rs` (menu/wake/cursor policy, window movement/maximize/focus/virtual desktops, pointer lock/drags, titlebar/ring/layout/hit policy, desktop observation, keyboard menus); Mutator headless tests (titlebar/field/repeat, real-host turn/provider/usage/mixed/recovery/multiwindow behaviour); `manager::tests::daemon` (archive/restore, manager views); `frontend::tests::guardian` (whole-guardian continuity); window-menu/pinning decisions; prepare-chat routes (`frontend/tests/prepare_chat.rs`, `frontend/tests/hosted.rs`). VM keeps: console/VT/start scene, output isolation/bar tick, snipping, Wayland/X peers, physical input/rendering, kernel process identity/toolkits/portals/recordings/audio/devices, privileged activation, crash capsules/notifications, installed manager/bridge/provider trees, Share once/picker, shutdown, and rendered geometry/repaint/installed Close; `restart-resume` consumes the two `mutator-conversations` chats.
### The Mutator window without a display

Frontend state belongs in native tests, not VM cases. `frontend/headless.rs::HeadlessMutator::open()` runs real `Mutator::assemble` with a temporary repository and stub Wayland desk—no output, provider, guardian/manager daemon, or attention feed unless added below. Requires the seal; runs in ordinary Mutator jobs.

- **Input & protocol**: `click`, `click_area`, `secondary_click`, `sweep`, `press_key`, `hold_modifiers`, `focus`, `blur` drive real Pointer/Keyboard handlers (no raw-keycode/keymap translation); use `double_click` (two clicks are never one). `hold_key`/`hold_for`/`release_key` follow the announced repeat schedule; `wheel` sends one notch/frame. `pick_window_menu`, `resize`, `configure_maximized`, `draw` exercise protocol/drawing; drawing into presented shared memory marks consent cards shown. Half-second card guards use behaviour `advance`, never real waits.
- **Frontend & capabilities**: `headless.mutator` exposes real frontend methods. `whole_turn()` runs a full session turn; `turn()` runs polls minus live-host reads and draws the owed frame. `store_chat`/`attach_host` adopt store/host state; `host_request`, `answer_host` (normally `accepted_host_command`), `poll_frontend_host_operations` drive operation completion. `open_in`, `test_repository_with_providers`, `open_with_guardian`/`guardian_request`/`answer_guardian`, `open_with_executables`/`ProviderDoubles` add explicit capabilities.
- **Painted frames without a VM**:
  ```sh
  make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/frames/mutator ./scripts/cargo.sh test -p seeddesk-mutator --all-features --bin seeddesk-mutator -- frontend::tests::headless::a_long_flake_hunt'
  ```
  `keep_frame("label")` draws/keeps the owed presented frame; `DeskFrame::keep` keeps an existing one; `frontend::headless::frames::keep` accepts a manually painted production canvas. PNGs use bounded test/label prefixes + exact name digest; repeated labels overwrite. Without `SEEDDESK_APP_FRAME_DIR`, nothing writes (`keep_frame` still draws); gates never set it. Relative paths resolve from the checkout; `scripts/cargo.sh`, test runtime, and seal retain the writable directory. `frontend/headless/frames.rs` verifies presented pixels; `frontend::tests::headless` has wishlist/hunt examples. Add a real harness test for unrepresented states, not a throwaway dumper.

### Style gallery without a display

```sh
make focused CMD='make style-gallery THEME=original'
make focused CMD='make style-gallery THEME=original AGAINST=<revision>'
make focused CMD='make style-gallery THEME=original AREA=mutator AGAINST=<revision>'
make focused CMD='make style-gallery THEME=probe APP=calculator'
make style-gallery CHECK_ONLY=1
```

Before runs including repository apps, the gallery prints the same [newer-SeedDesk advice](#a-clone-that-needs-a-newer-seeddesk) as `gate-info` (including source-only and transitive package changes); merge its named commit before retrying a fleet whose lockfiles or shared API need that SeedDesk.

- **Output & matrix**: `.artifacts/style-gallery/original/index.html` holds full-size PNGs, area contact sheets/legends (`shell`, `widgets`, `apps`, `mutator`, configured `repositories`), manifest, and `review-desktop.png`/`review-apps.png` ([APPEARANCE.md](APPEARANCE.md), “Seeing every surface follow a theme”). Matrix: `TextSize::CHECKED` (75%, 100%, 130%) + 100% high contrast (ordinary tests draw a small 100% sample). The shell draws each profile on its own thread so keys one profile's fixtures leave down never reach the next (ordinary tests draw both 100% profiles to enforce this). Indistinct visual states reuse their ordinary face.
- **Fixtures**: Use actual painters, desktop solid/raster composition, `frame_png`, `TestWindow`, and Mutator presented frames—never a VM or substitute drawing. `desktop::tests::style_gallery::keep_scene` preserves composition order, native rasters, origin, scale, clipping, and premultiplied alpha. Core fixtures cover buttons, fields, checkboxes, tables, scrollbars, and progress bars. Proves CPU painters only, never GPU/scanout.
- **`AGAINST`**: Resolves a local commit into a disposable `target/style-gallery-checkouts` clone, installs only declared test fixtures/hooks, and preserves its painters, layout, colour, font, and dependencies (supports revisions predating the command/other themes; incompatible APIs fail explicitly). Removes the clone and retains PNGs at `against/<commit>/`. Sheets and `comparison.{json,txt}` classify identical/changed/added/removed surfaces and exact changed-pixel counts (incl. size changes) with zero tolerance; differing surfaces get tight `box`, padded `crop_box`, and aligned before/after crop PNGs beside the area's diff sheet (added/removed regions share coordinates with a blank missing-side placeholder). Compares Original only, carrying any `AREA`/`APP` selection to both renderers and comparing only that selection; repository apps use [app-frames](#comparing-repository-app-frames-with-a-revision), not `AGAINST`.
- **Selection, caching & provenance**: `THEME` picks a shipped theme or `probe` (pictures show no bundle materials or module drawing); `THEME_FILE=<path>` loads a runtime draft; `REVIEW_ONLY=1` draws review surfaces only (`scripts/style_gallery.py::select_theme`/`drafted` own selection; follow [THEMING.md](THEMING.md) for redesigns). Subset via `AREA="shell widgets"` (one or more space-separated areas), built-in `APP=<id>`, or repo `APP=<repository>/<id>` (script takes repeated `--area` and one `--app`; `APP` refuses unrelated areas and review-only). Partial rerenders keep other pictures only when theme bytes and review/full profile selection match; full runs replace the gallery, and every render replaces comparison artifacts so old comparisons never describe a new selection. `captures.json` records each area/app's SeedDesk revision, dirty-source digest, and relevant repository source identities—retained earlier pictures remain diagnostic evidence of that source, not proof of the latest. Runs use one pool job, write `timings.json`, and create no acceptance.
- **Probe & `CHECK_ONLY=1`**: `THEME=probe` auto-runs the colour check after rendering and exports `.artifacts/style-gallery/probe/` (`captures.json`, `manifest.json`, `.trusted-mask` sidecars) to the checkout even on nonzero exit. `TrustedSurface` pictures write pixel-exact RLE `.trusted-mask` sidecars beside each PNG (`probe::encode_trusted_mask`); probe excludes trusted pixels from counts and finding bounding boxes so security-protected controls stay Original without hiding adjacent untrusted same-colour Original leaks, reporting total findings and distinct surfaces. The Start menu fixture installs a deterministic SeedDesk row list with built-in marks instead of scanning host desktop entries. `CHECK_ONLY=1` (`--check-only`, implies `THEME=probe`) rechecks exported probe frames against the current Original palette, `style_gallery_content.json`, and each picture's `.trusted-mask` sidecar without rendering, compiling, or changing capture provenance/PNGs; accepts `AREA` and built-in `APP`, refuses missing pictures or incompatible theme/comparison options, removes obsolete finding crops, and exits nonzero on findings. Run `make style-gallery CHECK_ONLY=1` directly in the checkout, not via `make focused` (fresh workers lack `.artifacts/style-gallery/probe/`, so `focused_admission.py` refuses standalone `CHECK_ONLY=1` before queueing); needed only after editing `style_gallery_content.json` or `original.json`. `original-colours.{json,txt}` lists each colour's count, roles, tight `box`, `crop_box`, and context-crop PNG beside the report (zero-based `x`, `y`, `width`, `height`, up to 12px context). `index.html` labels crops by surface, colour/status, and location, linking reports and capture metadata.

Hosted harness variants and boundaries:

- **`HeadlessMutator::open_hosted` (`frontend/headless/hosted.rs`)**: Real guardian registry/workers and re-executed chat-host roles with sandboxed immediate provider doubles (`tests/vm/fake_codex.py`; Claude/Gemini via `open_hosted_with`). Window/guardian/hosts share the harness clock; sandbox tools do not. Test-role tool bridges preserve real arguments, streams, and portals, returning Prepare-chat/diagnostic answers to the original call. `turn` drives the window; `run_until` adds a hang guard; `run_until_time_passes` advances behaviour for product-driven recovery/reaping; `advance` crosses lifetimes. Read `provider_inputs`, provider-specific logs/send times, `host_pid`, and durable files. `replace_hosted_window` discards a window unsaved while keeping guardian/hosts; `restart_hosted(run_id)` replaces all over the same stores; `open_second_hosted_window` adds an independent guardian. Call `report_idle_merge_manager` before expecting a host to continue alone. Drop kills captured host process trees by pidfd and waits for exit. Host-file inspection fences decisions: wait for `submission_fenced` to fall (`takes_decisions`), use `run_until_time_passes` for outcomes, and repeat only replies the card marks never taken. Hang diagnostics name notice, question, and unanswered operations.
- **`hosted().hold_codex_turn(chat_identity, turn_number)` (`frontend/headless/streaming.rs`)**: Arms a turn before Send, owning `TurnAccepted`, `FirstChunk`, and `CompletionPending`. `wait_at` returns a provider receipt; `wait_at_without_frontend`/`release_without_frontend` separate publication from frontend consumption. Receipts bind allocation, chat/turn/request/thread/provider incarnation, and fresh nonce; `check_held` positively rechecks, and release requires the exact current receipt. No elapsed expiry or helper advances it; unarmed turns stay immediate and VM doubles keep their physical fence.
  Receipts alone prove no pixels: streaming tests hold dispatch, observe durable deltas with unchanged model/pixels, then require exact partial running text and full-width committed strips matching the literal raster (rejecting stale/final pixels). Completion requires completed counter, ready state, durable records, and price; later turns are independently controlled. Poll only newline-complete records (incl. split UTF-8); malformed complete records fail. Complete delta text may omit redundant `final`; readability is not fsync (recorder sync is batched). Dropping unfinished ownership writes a tombstone and signals only its exact acknowledged host admission (before admission, also drop the owning window on failure); unknown admission/stale nonce never authorizes killing a replacement host. Tests require host/provider pidfd exit and direct-host reaping before/at each boundary and after provider death.
- **`GuardedRepository` (`frontend/headless/guardian.rs`)**: Real guardian/windows/hosts in their roles; `RemoteWindow` drives a control socket. Tests `SIGKILL` a window or guardian, inspect forests, and restart over the same store; replacement waits for behaviour backoff announced by the crash line (`frontend::tests::guardian`).
- **`open_hosted_beside_merge_manager` (`frontend/headless/merge_manager.rs`)**: Real `build-rust-merge-manager-fault` daemon on the session clock; no privileged code/gate or proposal submission; `SEEDDESK_HARNESS_MERGE_MANAGER_GATE` supplies a refusing controller-preflight/`make test-all` stand-in. `manager::tests::daemon` runs in `tests-mutator-merge-manager-daemon`.

Use real headless fixtures rather than source `include_str!` assertions or VM selection for frontend wiring: `frontend/tests/headless.rs` (wishlist ordering/editing/clipboard/retirement, picker cancellation, accepted Stop, focused Shift Merge untested, activation-token-controlled windows, titlebar actions), `presentation.rs` (drawn scale/pickers/activity/wheel/attachments/fields/repeat), `provider_setup.rs` (provider setup), `hosted_sessions.rs` (multi-turn/provider/window/restart), `prepare_chat.rs` (card responses, declined keyboard inactivity, exact original-call answer/source/model/opening/fleet/dormancy), `conversations.rs` (running-sandbox PNG, Changes, diagnostic correlation/refusal/consent), `widget_picker_flow.rs` (rich draft/full provider hierarchy). Boundary starts at protocol signals; physical capture and installed crash evidence remain VM.

Stub desk (`frontend/headless/desk.rs`): strict protocol peer, not broker policy—only required globals, seat, configuration, frame/release, menus, picking, activation, and file drags. `drag_over`/`release_drag` writes accepted copy URI data; `drags`, `window_requests`, `issued_activation_tokens`, `selection_reads` record exact requests. Tokens are issued indiscriminately (broker owns redemption policy). `window_frame` keeps readable committed pixels and logical viewport size; `set_scale` and announced repeat drive frontend behaviour. Parses against client protocol, fails unknown requests, and lacks output/raw-key translation—extend it when needed, never patch window state around a gap. Broker selection runs separately in `HeadlessSession`; scripted Take Over is not a combined compositor/hosted session.

## Flake Gate: qualify changed tests before acceptance

Run `make flake-gate` (`scripts/flake_gate.py`) on the clean committed revision before `make check` when its range edits a file flagged `"flake": true` in `tjm.json`. Each changed flagged file owes five passing runs of every named `tests` job (except VM jobs, below); authoritative acceptance refuses outstanding proofs. This is a five-run smoke threshold—not statistical qualification, proof of flake-freedom, or acceptance: no overall compute limit applies, per-fixture/test deadlines still catch failures, and final clean-commit `make check` stays mandatory.

Removing an existing flake flag is a sensitive repair (like removing a mapped job): the merge manager diffs committed SeedDesk/app trees, retaining the trusted-editor exception. Adding flags/entries or deleting a file with its entry does not trigger this.

### Tree checks before repetitions

Before selection, proofs, builds, or pool admission, every Flake Gate pins app clones and runs clean-tree `scripts/test_jobs.py check` (`make tree-check`): mappings/coverage, atomic writes (incl. embedded Python/shell), pause exemptions, unused-dependency reasons, capabilities, and early Clippy rules on touched Rust. Runs even with zero repetitions owed. Refusal starts no work, keeps prior passes, and prints findings (including the SeedDesk commit to merge for an unopened-clone problem); fix with `make tree-check`, commit, and rerun `make flake-gate` (editing a flagged file changes its key and re-owes five runs). Tree checks write no proof/acceptance; `make flake-gate-info` is read-only; final `make check` validates again. Tests: `TreeCheckTests` in `tests/vm/test_flake_gate.py` (pre-admission/build refusal, reuse after unrelated repair).

### What asks for runs

Only flagged blobs differing between base and `HEAD` request runs, using the ordinary gate base: chat merge-base, manager integration base, or an undeclared linked worktree's merge-base with the primary checkout's commit. Canonical has no base and selects none (landing already admitted its tests). Linked-worktree flake proofs go to the shared store like job proofs: keys bind exact flagged content + the environment its own runs probed, so sandboxes with other capabilities key apart instead of inheriting them. Test-job build dependencies run once first.

- **Pre-repetition lint**: Before outstanding repetitions, Flake Gate runs pending `clippy-*`/`fmt-*` jobs reached from changed flagged mappings/groups using ordinary keys, dependencies, proof store, and pool (`make flake-gate-info` lists them; no separate focused Clippy needed). Failure stops before repetitions; success records normal proofs reused by `make check`. Applies to built-ins, repository apps, and manager-owned repairs without changing flake keys or the five-run rule. If all flake proofs stand, pending lint stays for `make check`.
- **Exclusions**: VM jobs never get Flake Gate repetitions (ordinary acceptance runs them once; the hunt repeats canonical), though changed VM bodies still report widened budgets. Unflagged shared helpers/fixtures request no repetitions; ordinary acceptance follows their mappings.
- **Manager repairs**: The manager qualifies only repairs in `SEEDDESK_GATE_REPAIRS` bound to exact integration base/head; a flagged file owes runs only if those commits changed it and the candidate keeps that content (other files reuse chats' shared proofs). Malformed, stale, or out-of-range declarations fail closed.

### Runs a mid-gate merge makes owed

A chat's `make check` refuses with 78 before starting if any flake proof is owed, proving the chat's own commits first. If Mutator then merges canonical mid-gate (clean canonical refresh) and restarts the gate in the same attempt, the merge can make proofs owed by combining a chat-changed flagged file with canonical's change to it. The restart passes the receipt's `started` commit to merged `test-all.sh` as `SEEDDESK_GATE_MERGED_FROM` (never inherited by jobs); after host checks and before planning, it runs `flake_gate.py ensure --merged-from <started>` (`ensure_after_merge`):

- Confirms Mutator made this exact merge for this gate (`test_job_gate.why_not_the_merge_gone_on_with`); unconfirmed merges make no runs and refuse with 78.
- If the merge changed every owed proof's flagged file (`<started>` composed tree vs each proof's blob), runs them like `make flake-gate` (lint first, five passing runs each in the shared store) and continues the gate in the same attempt.
- Any owed proof whose file the merge left unchanged is the chat's own debt and refuses with 78; a failed run fails the gate.

Runs carry `SEEDDESK_FLAKE_ATTEMPT`, request kind `flake_gate`, and projection operation `gate`, showing in Mutator as that gate's live Flake Gate runs rather than a separate `make flake-gate`. Older restart shells pass no `started` commit and refuse as before. Tests: `MergedGateTests` (`tests/vm/test_flake_gate.py`), wiring (`tests/vm/test_test_job_restart.py`).

### The key and the runs

SDScheduler's flake key (`computeFlakeKey`, `sdscheduler/src/selection.cpp`) is SHA-256 of job definition, verdict environment, and the flagged file's `(path, blob id)`. As a deduplication trade-off, it omits production code under test, unflagged helpers, and lockfiles—changes outside the flagged file retain passes (even when altering exercised code); editing it re-owes them.

- **Execution & failures**: Five passing runs per key satisfy the smoke threshold (manual sign-off writes indistinguishable lines into shared `proofs_flake.txt`). Each executed run gets its own lock-contention seed (`pass_seed`); SDScheduler numbers remaining runs after held passes (two held leave 3–5). Outstanding runs enter the pool after builds; each job's further runs wait for its first in the batch. Passes persist immediately across interruptions; concurrent gates sharing the same key set wait instead of duplicating. First failure halts new work, deletes its keys' passes (runs started before their latest failure never count), and names the failed run's gate log in output and the panel row. `make flake-gate KEEP_GOING=1` (`flake_gate.py run --keep-going`, typed broker option like `make check`'s) continues independent runs and lint, holding back failed proofs' remaining runs and failed builds' dependents; closing output names every failed run, first recognized cause, and log, and the gate still fails. Lint failures still start no runs, and mid-gate checkout changes still halt admission.
- **Per-file focus**: Each pass counts for every changed flagged file naming the job. `run-one --focus` passes each file's test module (`flake_gate.file_focus`) via `SEEDDESK_TEST_JOB_FOCUS`; Rust/Python runners narrow to it, falling back to the whole job if it names no test of the job, matches zero tests, or targets a crate root, binary, or non-`test_` Python module. Rust files also name each defined `#[test]` as `::<name>`, matching regardless of module location (`include!` like desktop's `src/tests/`, or `#[path]`); where reading the file cannot name every test (macro-generated tests or unfollowed attributes), only the module path is named. Flagged Rust helpers/fixtures with local `#[test]` functions narrow to those self-tests rather than consumer tests. Other gates strip inherited focus (like `ONLY`). Focused runs are admitted on the whole job's estimate (can only overstate) and add no measurement to it (which would shorten it).
- **Verdict environment**: Keys use the portable verdict document—profile, exact compiler/architecture, capabilities, declared `host_needs` upstream versions (epochs retained, distribution revisions stripped)—omitting `test_environment` versions. After each pass, Flake Gate re-reads SDScheduler's `flake-plan`, counting each pass under its run's key; distribution revisions and unrelated `test_environment` updates keep runs. If a covered change causes SDScheduler to stop naming a planned flake proof, Flake Gate stops and asks for another `make flake-gate`. An environment change alone re-owes runs under the new key without candidate repair—run `make flake-gate`. See [the proof store](#the-proof-store).

### Records, sign-off and widened budgets

- **Store & standing**: `proofs_flake.txt` ([the proof store](#the-proof-store)) holds one line per passing run of a key. SDScheduler fixes the count (`ProofStore::flakeRequiredRuns`, five): `submit` and `flake-plan` ignore caller `required` and refuse runs outside 1..5. `flake-plan` and `flake-status` report each key's passing runs. Panel and merge manager read `.artifacts/flake-gate/state.json`, but the panel takes passing runs from SDScheduler, never the projection. `make flake-gate-info` refreshes them and reports standing without running jobs.
- **Projection freshness (`host/runtime/flake_gate.rs`)**: Projections record planned bases (`base`, `asset_bases`). Mutator's status line, sidebar mark, panel, and `flake-required` notice show what `make check` requires now against the gate's base (`WorkspaceAssessment::proposal_base_oid`, via `resolve_base`) and each asset worktree's base. A chat where every head equals its base has landed and owes nothing. Projections matching current bases—or naming the running attempt—stand as written; projections for another `HEAD` report nothing. When a landing moves a base, the host re-queries `flake-plan` on its own thread, keeps only still-selected rows, and caches that answer for the exact position (silent while pending; failed plans retry after one minute).
- **Progress & sign-off**: Header, chat, and transcript show progress and estimated finish from measured remaining runs/builds (`running.finish_unix_ms`), omitted if any duration is unknown. Only the person can sign off: **Sign off one pass** writes one passing run per owed test; signing a test off writes the runs its proof lacks. The panel sends both via SDScheduler's host-only admin socket and refuses while SDScheduler does not answer; agents/tests see the store read-only. SDScheduler drops queued runs and stops running ones settled by sign-off. Sign-off never bypasses acceptance; there is no GUI Run control (the agent runs the command).
- **Widened budgets**: The gate compares recognized numeric budget literals in changed flagged files (incl. VM bodies)—budget-named keyword arguments/constants (`*_seconds`, `timeout`, `interval`, `attempts`, …), Rust `Duration::from_secs`-family literals, and budget constants—reporting each widening:
  ```
  <file>: <check> states <budget> as <new value>, which this candidate widened from <old value>.
  ```
  Candidate-only budgets are new, not widened (repetitions supply evidence). Never buy passes by widening deadlines or weakening assertions.

### How to read a Flake Gate failure

Repair failures within the work that met them under `AGENTS.md`, then rerun `make flake-gate`. Interruptions keep completed passes; resume on a clean commit without an overall wall-clock cap or splitting solely for runtime. Passes while the checkout changed count toward no proof.
## Qualifying the shared wait helpers

Instant-answer doubles test logic, not timing. `tests/vm/scripted_guest.py` supplies deterministic adversarial schedules (no real guest, clock, or display): `ScriptedClock` advances only on waits or charged guest-call cost; `Timeline` publishes facts at declared virtual times. `WaitHelperContractTests` (`tests/vm/test_vm_harness.py`) qualifies this shared layer in `py-vm-harness`.

### What every bounded wait promises

`scripted_guest.violations` checks five contracts (reference: `causal_wait.await_condition`):

- **Observe at least once**, even with zero budget remaining.
- **Report a match as a match:** return an observation actually judged true.
- **Never discard a match** observed before reporting expiry.
- **Report a deadline as a deadline:** raise a boundary exception naming the wait and last evidence, or use a return vocabulary impossible to mistake for success. Returning helpers declare `unmatched` deadline values; otherwise they must raise (an unexplained return establishes nothing).
- **Spend the budget:** clamp pauses to remaining time; bound nested calls by their enclosing deadline.

### The schedules the double offers

Contracts run against `scripted_guest.SCHEDULES` (relative to each deadline); `BoundedService` models a timed-out call whose pending work temporarily refuses another caller as busy:

| Schedule | Guest behaviour |
| --- | --- |
| `just_inside` / `just_outside` | Event 1 virtual ms before / after expiry. |
| `out_of_order` / `duplicated` | Unacceptable sibling first / two arrivals 1 ms apart. |
| `never` / `already_arrived` | No arrival / observer armed after arrival. |
| `racing_observers` | Sequential observers share one clock/timeline and arrival. |
| `late_answer` | Exceeds bound, then answers while refusing later callers. |

### Writing a helper contract test

Declare `HelperContract` and call `qualify` (see `WaitHelperContractTests`):

```python
def test_settle_frame_keeps_the_contract_under_every_schedule(self) -> None:
    def run(guest, deadline):
        with guest.clock.drives(visual, causal_wait):
            return visual.settle_frame(
                guest, "update",
                lambda frame: guest.judge(frame, guest.saw("awaited", frame)),
                interval=0.5, deadline_seconds=deadline,
            )
    self.qualify(scripted_guest.HelperContract(
        helper="settle_frame",
        postcondition="hand back a screen frame the update was really seen on",
        prepare=self._frame_guest, run=run,
        matched=lambda run, value: isinstance(value, Path),
        boundary=(causal_wait.ConditionExpired,), overshoot=0.05,
    ), 4.0)
```

`prepare` supplies scheduled facts and per-look `hmp_cost`/`ssh_cost`. `run` uses the supplied deadline: `clock.drives(module)` replaces module time and sets default dilation (`dilation=` tests stretched nested bounds; usable `SEEDDESK_BUDGET_DILATION` still wins), or pass `guest.clock.timing()` to Clock-aware helpers. `guest.judge` records the actual **postcondition**, not an internal predicate (stability needs its second sighting). `guest.saw` samples fact time when taken, excluding later arrivals during its cost. `overshoot` allows one in-flight round trip or nested bounded call past expiry.

### Adding a schedule

Append a `Schedule` to `scripted_guest.SCHEDULES` and run `make job ID=py-vm-harness ONLY=test_vm_harness.WaitHelperContractTests`. `arrivals`/`siblings` depend on each deadline; `observers > 1` catches consumed evidence and abandoned requests; `outlives_its_bound` asks `prepare` for a `BoundedService` slower than its call bound. Keep this in the few-second `py-vm-harness` job, never a VM layer.

## Wall-clock budgets on a contended host

Stall guards must allow functional work on contended hosts. `scripts/host_pressure.py` and `crates/seeddesk-mutator-backend/src/host_pressure.rs` (synced by `tests/vm/test_host_pressure.py`) use flat `GENEROUS_STALL_FACTOR=10`, independent of load/CPU count. `SEEDDESK_BUDGET_DILATION` pins a finite factor clamped to **1–16** (unusable/nonfinite values retain 10). Timeout reports state actual allowance and applied multiplier.

```sh
python3 scripts/host_pressure.py           # selected multiplier
SEEDDESK_BUDGET_DILATION=4 make job ID=... # pin one run
```

Dilate waits **for** an event, never settle windows proving an event must not happen. `wait_for_journal`, `Guest.wait_for_journal`, and `wait_for_guest_path` self-dilate and cap by the open operation: pass the event's written budget, never one already `dilated(…)`. Written length stays undilated for `negative=True` journal windows and `branches=True` waits (expiry fails nothing, only choosing what comes next—retried Enter pace, next pointer-walk device; stretching only postpones that choice). Omit `branches` if expiry fails (immediately or in the caller's next step) or if the next step needs the event (e.g. a held press the client must see before release).

Operation-capped real misses end at the operation's deadline and return as misses—not operation expiry—across every path (follower, recovery barrier, polled journal, guest-path command, and its last look running outside the expired operation), so callers fail in their own words. A record found only after the deadline and a `negative=True` window cut short by it stay operation expiry. Run miss evidence (frame, log read) and every post-miss cleanup step (`finally`, release, stop) under `suspend_operation()` (expired operations refuse every guest step). Enforced by `CappedMissTests` (`tests/vm/test_operation_runtime.py`).

**Static bound check (`scripts/guest_bound_check.py`, via `make tree-check`).** Rejects written second limits whose expiry fails in place across `tests/vm/vm_acceptance/`, guest sidecars (`fake_codex.py` Codex double, `portal_client.py` public portal client, `interactive_input.py` touchpad service, `camera_guest_fixture.py` Camera client, `power_service_fixture.py` logind/UPower oracle), unit-test fixtures (`audio_fixture_custody.py`, `snapshot_qemu_fixture.py`), and Python programs shipped as strings:

- **Refused:** `timeout` kwargs/parameter defaults; socket limits; `.wait`/`.poll`/`.join` whose expiry fails; event `bounded_wait(kind, budget)` (any kind except settle windows) whose body fails or hands a value on, or is followed by failure before another wait opens; `branches=` journal/guest-path waits whose answer is judged, returned, or followed by failure before another wait opens (a branching wait in a frame's loop is that frame's pace); clock-read lifetimes (`end = time.monotonic() + N`) whose expiry fails or escapes via return or uncaught expiry. Upper-case names count as written (imported or not).
- **Use instead:** wait for the event when externally bounded; else `event_seconds` (remaining operation), stage's `seconds`, or—with no operation and no event—`dilated(N)` with a `timeout_report` failure.
- **Allowed:** limits whose expiry decides nothing (cleanup ladder, grace before escalation, pace, window after a stack request) and clock-read paces: a loop ended only by the lifetime, a pace in an event frame's own poll (`while not wait.expired:` with no other exit), and an answered raising wait in any frame's poll. No allowlist or marker exists; the docstring lists blind spots (including a helper's budget passed under another name and a wait in `finally`) and every known cost under "What it cannot see".
- **Passing forms vs. refused near-twins:**
  - test pace success and external checks (`require(alive())`) inside the pace's own loop (`while time.monotonic() < due: if seen(): return True`), not in the poll's test, at its top, or after the pace;
  - catch raising-wait expiry in its own function naming the expiry (`except subprocess.TimeoutExpired:`, `except (TimeoutError, OSError):` for sockets/`urlopen`), not in a caller or base class (`except subprocess.SubprocessError:`);
  - check grace escalation in a nested `try` handler or raising helper, not right after the kill in the handler;
  - bind `Popen.wait`'s status to a variable and check inside `try` or return it (`return process.wait(timeout=...)` reads as `Event.wait`).

**D-Bus bounds, signals, and activation.**

- **Portal client:** every call goes through `PublicPortal.call` untracked, with a message filter delivering replies on the client's own event loop, unbounded. Dropping `timeout=` alone is insufficient: dbus-python ends every tracked call (blocking or with reply handlers) with `NoReply` after libdbus's 25 s—including `dbus.bus.BusConnection` daemon calls (`Hello`, `AddMatch`, well-known sender `GetNameOwner`, whose expiry leaves signals unseen); `connect`, `receive`, and `owner` send untracked. The starting case bounds a hung portal (`await_portal_client`); the client keeps no lifetime. Refusal checks count only portal error names (`NotAllowed`, `InvalidArgument`) and re-raise every other error (`NoReply` counted as refusal lets a hung portal pass). An unrequested stream end fails the client immediately; while draining, it publishes the media failure as `pending_failure` and waits unboundedly for `Session.Closed`.
- **Refused guest D-Bus shapes (`guest_bound_check.py`):** `dbus.bus.BusConnection` (`Hello`), bus helpers, proxies or well-known-name receivers on such a connection, calls naming no timeout, GDBus `-1`, and own GDBus connections made with `MESSAGE_BUS_CONNECTION` (triggers GDBus's own `Hello`). Use a plain `dbus.connection.Connection` registered by a `Hello` naming its limit (NetworkManager fixture's remaining run, Camera client's request seconds) or untracked (portal client); GDBus calls with `GLib.MAXINT` (documented no-timeout); own GDBus connections via `guest_bus.registered_connection` (sends `Hello` itself; carried in text programs). Blind spots: proxy method calls cannot be told by shape; shared `bus_get_sync` is unchecked (GTK registers it as in real apps).
- **Peer-connection signal trap:** GDBus treats `registered_connection` as a peer connection: `get_unique_name()` returns `None` (use `Hello`'s returned name), signal subscriptions send no `AddMatch` (no broadcasts arrive), and `signal_subscribe` naming a sender returns `0` with only a warning and never fires. Calls, `register_object`, incoming well-known-name calls, `RequestName`, and emitting signals work. Programs needing signals must send `AddMatch` and follow the sender's owner (`PublicPortal.receive`); the check refuses every `signal_subscribe` in programs opening such a connection (waits run to their bound; absence checks falsely pass). On plain `dbus.connection.Connection`, `add_signal_receiver` matches only locally, sends no `AddMatch`, and compares well-known senders literally until `set_sender_name_owner` names the owner; the check refuses receivers unless their function sends `AddMatch` (`str(match)`) and sets any written well-known sender's owner (Camera/portal `receive`).
- **D-Bus activation:** the product's portal starts only by D-Bus activation (often triggered by a test client). Unlike `dbus.bus.BusConnection` proxies, plain-connection proxies do not auto-start services on creation. Clients looking up an owner or waiting for signals before calling must first call `StartServiceByName` (Camera/portal clients); calls addressed to the well-known name auto-start it in both GDBus and dbus-python.

### A booting guest that does not answer SSH

`provisioning.wait_for_ssh` is the sole SSH wait for every guest (VM harness and cache builder); each passes `BootWatch` (console file, evidence dir, QMP socket or harness's open QMP session—all such guests have a QMP socket). Bound: `event_seconds(180)` (remaining enclosing operation, else 1,800 s).

Background SSH probes start every 2 s (max 6 concurrent); first answer wins. Probes omit connect limits (`ConnectTimeout` applies to the banner, sent late by loaded guests) and join no user master (`ControlMaster=no`, `ControlPath=none`, matching `ssh_command` and `copy_guest_file`). QEMU user networking accepts immediately, but while the guest lacks an address retries at 6 s then every 12 s (giving up at 75 s), so fresh probes catch boot within 2 s of sshd answering. No probe is cut for slowness; each ends by answer, refusal, forwarder timeout, or `dilated(60)`. On a passing boot, losing probes reach sshd as immediate closes within 12 s of listening: at most 5 (max 7 with the harness's own), under default `MaxStartups` (10).

Every guest connection arrives from the forwarder (`10.0.2.2`). OpenSSH 9.8+ penalizes pre-auth closes (1 s each) and `LoginGraceTime` breaches (10 s); past 15 s of penalty, `PerSourcePenalties` refuses the address up to 10 minutes, locking out the harness on a starved guest. Fedora 44 (OpenSSH 10.2p1) and Arch (10.5p1) disable it during provisioning when supported, proved via sshd's effective config (`guest_facts.sshd_harness_policy_command`); unsupported sshd refuses to start with it, so never write it blindly. Ubuntu 24.04 (9.6p1) lacks penalties. New guest recipes run the same command once final sshd is installed.

Concurrently, `boot_progress` samples every 1 s: console length and every thread of QEMU and processes QEMU started (`schedstat` run time, run delay, state). Over the last 180 s: console growth = progress; a thread in `D`/`T`, runnable twice consecutively with zero CPU time between, or combined processor wait of a tenth of the window = holding the guest; combined run time of a tenth of the window = working; no thread, or none that ever ran = unread. Only none of these is a stall, ending the wait early. On stall or bound expiry, before QEMU ends, it writes `boot-evidence-<qemu pid>.json` beside `serial.log` in the evidence dir: per-thread state/times/wait channel/syscall; QMP `query-status`, `query-cpus-fast`, `info pic`, `info lapic` per CPU, `info registers -a`; console's last line; host KVM settings/pressure; window readings. `GuestNotReady` names the console line, each CPU's halt flag, and QEMU's status, or—at the bound—what held the guest. Read `boot-evidence-<qemu pid>.json` before guessing a mechanism (`tests/vm/test_boot_progress.py` holds the rule).

Two accepted costs: (1) a wedged guest still writing console output (systemd `"A start job is running"`, guest kernel stall reports) counts as progress and holds CPUs/memory to the bound—a cache-builder boot held that long blocks gates waiting for that image up to 30 minutes; (2) `info lapic` and `info registers -a` force every vCPU out of the guest, so one stuck in the host kernel can block QEMU's main loop, bounded by QMP's 100 s hang guard and the caller ending QEMU.

## Seeded lock contention

Tests inject real kernel contention in `acquire_flock` (`crates/seeddesk-core/src/lock_diagnostics.rs`, `lock_diagnostics/contention.rs`). Before ~1 in 8 nonblocking acquisitions, an injected holder takes a second exclusive open-file description of the file; a guard holds it through syscall/classification, then its scheduled **10–100 ms** hold begins. Other threads/processes and `seeddesk_wait::lock_free` see the real holder, exposing refusal-counting loops while allowing event-based waits.

Invariants: acquires only a completely unheld lock, never alters an existing holder, never touches blocking acquisitions, and suppresses the next in-process acquisition of that lock after release. Test-only (`lock-contention`), enabled in root all-features/Mutator/generation tests; forbidden in production by `scripts/release-builds.py`.

Every `CrossProcessLockPurpose::contention` must classify:

- `WaitsOut`: all callers block, wait, or defer (only these are injected).
- `Reports`: a caller treats contention as a reportable refusal/answer; code must explain why injection would invent a failure.
- `Defect`: callers should wait, but a known caller/test does not; name the defect and repair it before enabling injection.
- `Elsewhere`: acquired via another path, or unused.

Fixture holders acquire blocking. Exact kernel probes (immediate release, election winners) disable injection on their thread via `contention::with_seed(None, …)`.

`contention::scheduled_hold` derives schedules from seed, thread name, purpose, and that thread's prior purpose-acquisition count. Ordinary Cargo test invocations run each test in its own process on libtest's test-named thread; `scripts/rust_test_runtime.py` passes a supplied or random `SEEDDESK_LOCK_CONTENTION_SEED`. Failures print:

```
lock contention seed: 1234; rerun with SEEDDESK_LOCK_CONTENTION_SEED=1234 to give every test the same schedule
```

Replay: `SEEDDESK_LOCK_CONTENTION_SEED=1234 make job ID=tests-mutator-others ONLY=store::transcript`. `SEEDDESK_LOCK_CONTENTION_SEED=off` disables injection; `SEEDDESK_LOCK_CONTENTION_RATE=1` injects every eligible acquisition and prints its rate on failure (real scheduling still governs attempts per hold). Flake Gate assigns each of 5 passes its own seed (`flake_gate.pass_seed`); ordinary gates/hunt get random seeds.

A seeded failure is a flake met: declare and repair its mechanism under `AGENTS.md`. Waiters use `seeddesk_wait::lock_free` or deadline retries; tests needing a released lock acquire blocking. Choose `Reports` only when callers truly report contention, with the reason in code.

## Anti-pattern: publishing a file another process waits for, in place

Publish complete content atomically or wait for complete content; existence alone exposes empty/partial Python/Rust/shell writes under load. Gate-starting `make tree-check`, Flake Gate, and hunt enforce whole publication tree-wide, naming `file:line` (`scripts/atomic_writes_check.py`, `tests/vm/test_atomic_writes.py`, `test_atomic_shell_writes.py`, Clippy):

- **Python:** `scripts/atomic_file.py` (`write_text`, `write_bytes`, `with atomic_file.replacing(path, "w") as stream:`).
- **Rust:** `seeddesk_atomic_file::write` or streamed `Replacing::commit()`; `clippy.toml`, `root/clippy.toml`, and `apps/clippy.toml` forbid `std::fs::write`/`File::create`.
- **Unimportable provider/guest scripts:** equivalent sibling rename (`fake_provider_timing.publish_whole` for doubles).
- **Embedded Python:** sibling write + rename in the same function (`t = p.with_name(p.name + '.new'); t.write_text(…); t.replace(p)`). Checks parse literals/templates/concatenations, shell `python3 -c`/heredocs, and nested programs, requiring `os.replace`/`os.rename`/`.replace`/`.rename`.
- **Embedded shell literals** (including quoted `sh -c`, `trap`, `eval`): pair in-place `>`, `>>`, `>|`, `&>` targets with a sibling rename in that same literal (interpreting Rust/Python escapes, raw strings, continuations, f-strings, implicit concatenation).

Helpers preserve symlink-following, existing mode, and ordinary umask for new files. Accepted shell shape:

```sh
printf '%s\n' "$$" > "$1.new" && mv -- "$1.new" "$1"
```

The dequoted write target must equal `mv`'s source, which must be `mv`'s destination plus a dot suffix (`.new`, `.tmp`, `.partial`), kept beside destination (cross-filesystem `mv` can copy instead of renaming atomically). Descriptor redirections, process substitution, devices except `/dev/shm`, `/proc`/`/sys`, and empty fences (`: > fence`, `> fence`) need no atomic content; non-command comparisons/arrows/HTML are not shell writes (parsing in checker docstring). For third-party writers or tested shell lines, wait for complete readable content (newline-complete line or complete JSON), not the name.

In-place writes are valid for kernel interfaces, FIFOs/sockets, live logs/child output, lock files, and inode-watched kernel-file stand-ins. Exempt via `# atomic-write: exempt <reason>` (Python) or `#[allow(clippy::disallowed_methods)] // atomic-write: exempt <reason>` (Rust statement). Shell writes unobservable until writer exit/`wait` also require an exemption naming reader and timing on the `>` source line or literal's script line; for continued Rust strings or immutable text (e.g. hashed cloud config), a comment after the closing quote covers every redirection and must justify each. Both checks reject reasonless exemptions. Existence-only fences carry no content and need only name observation.

## Anti-pattern: ending a descriptor by closing it

Fork copies open descriptors until exec; closing one copy during another thread's spawn leaves inherited flocks, sockets/listeners, or writable executable descriptors alive (false contention, missing EOF, `ETXTBSY`). End objects explicitly:

- **Locks:** `seeddesk_core::lock_diagnostics::HeldFlock` (`Drop` calls `LOCK_UN` on the open-file description before close). Deliberately inherited leases (chat presence) use `InheritedFlock`. Auxiliary commands receive borrowed claims only via `AuxiliaryDescriptors::leases`, whose child handle retains the share through reaping (closing instead of unlocking while shared, then resuming unlock-on-drop). Clippy forbids raw flock/File locks, bare `acquire_flock` outside diagnostics, and `share_with_child` outside that spawn; apps use their commons guard. Python: `with lock_context.held_flock(...)`.
- **Sockets:** `seeddesk_core::socket_end::EndOnDrop` or `end_socket` (`shutdown` ends all copies, exposing EOF/listener refusal immediately).
- **Executables:** never let a process write an executable it will run. Tests use `seeddesk_test_seal::descriptors::write_executable`; broker replacement copies through a child. App-commons still retries another writer's download (outside our ownership).

Regressions use `ForkedDescriptorHolder` to hold all descriptors across the old close boundary deterministically; diagnostics/socket-end tests retain a plain-close control proving inheritance keeps the object alive.

## Anti-pattern: judging guest processes from separate samples

Processes can exit between guest calls due to guest load, not test input. Sample every process a verdict needs in one call: `native_process_status` batches multiple births; `PORTAL_PROCESS_OWNERSHIP` names the parent from its pidfd-held walk (`owned_process._producer_status`).

`scripts/process_sample_check.py` (via `make tree-check`) rejects a second guest process sample in one `tests/vm/vm_acceptance/` function: `_process_status`, `_producer_status`, `native_process_status`, `process_status`, or commands built from `PORTAL_PROCESS_OWNERSHIP`/`NATIVE_PROCESS_BATCH`. Exempt independent samples with `# process sample: exempt <reason>`. Blind spots (in docstring): samples split across functions or differently named wrappers, or reads via other guest commands (`/proc`, `ps`, `kill -0`).

## Live provider diagnostic

`make test-agent-apis-live` is opt-in (invoked by no build/acceptance target): it contacts signed-in Codex and Claude and may spend account usage. It sends one `Hi` per provider via chat-equivalent Bubblewrap network, resolver, and auth. Terminal success or recognized terminal provider error proves connectivity; partial/malformed output, DNS/transport/sandbox failure, or silence does not. Sessions are ephemeral. Default deadline: **120 seconds per provider** (`SEEDDESK_LIVE_AGENT_TIMEOUT_SECONDS` overrides).

Validate executable paths/resolver visibility without contacting providers: `python3 scripts/test-agent-apis-live.py --check`.

### Display confirmation diagnostic

`make job ID=tests-root-headless-session` drives real broker/generation over two virtual outputs—Apply, pointer/keyboard Keep, Escape, exact 15-second expiry, late Enter, lock/unlock—checking client geometry and durable store before/after choices. Real KMS modesets remain in full `display-configuration`. Protocol/broker tests also cover changed inventories and independent output failure.
## Flake hunting

Start/stop only via the Mutator sidebar's **Flake hunt** button; supervisor `scripts/flake_hunt.py` refuses canonical-checkout startup. Hunts repeat canonical Test Jobs independently of proofs, differ from a single-commit brokered soak, and create no proof, acceptance, or Try/Merge authority. Repair commits still require Flake Gate, exact clean `make check`, and Merge Manager landing.

**Mode/model.** **Start hunt** repairs using the adjacent model button, opening New Chat's picker without its mixed option (models, order, and provider filtering come solely from `src/agent_models.json`). Choosing starts nothing; fresh panels default to the first model, and saved hunts restore theirs. **Start without repairs** runs an Explore-only hunt. Mode and model are immutable per hunt (persisted before jobs start, inherited by reports, kept by Reset streaks, belonging to one hunt—never a global setting or later reports); no model-specific supervisor flag exists.

**Panel & Explore-only.** The fixed head shows status, repair chats at work (saved reports for Explore only), failed jobs, lowest streak, and controls; the body lists what needs the person, then repair-chat and job tables (only failed jobs/builds carry per-row Reset). Explore only saves failure/stuck reports without chats: failed jobs/builds stay parked until explicit reset or a new hunt (other-hunt repairs do not release them), dependents wait, stuck jobs keep ordinary caps/verdicts, and host conditions pause normally. Restart ends the hunt (the next window stops an earlier session's supervisor) while retaining evidence readable via read-only commands (exact commit/log/artifacts; authorize no repair; `report` defaults to the latest hunt without `--hunt`):

```sh
python3 scripts/flake_hunt.py hunts
python3 scripts/flake_hunt.py report --hunt HUNT_ID
python3 scripts/flake_hunt.py report --hunt HUNT_ID REPORT_NUMBER --full
```

**Storage/isolation.** Git-common `seeddesk/flake-hunt/` holds `hunts/<hunt>/{state.json,reports/,<run logs>}`, `claims/`, and the Mutator-owned detached `worktree/` (unedited; each tick adopts canonical's current commit). Chats see it read-only; `flake-hunt-locks/` claims/coordinator leases stay hidden. A per-hunt Unix listener detects duplicate supervisors across PID namespaces; retained host PIDs serve status/stop.

Host namespace: read-only `/`, private `/run` and `/tmp`, and gate-equivalent empty home, toolchain reads, and provider masks. Only the trusted Mutator writes `claims/`; the hunt supervisor and jobs see it read-only, and jobs cannot replace its read-only directory. Background enrolment precedes isolation and withdraws its socket declaration. Explicit writes cover own checkout/state/cache/private Git, pool/VM locks, shared compiler/dependency/runtime/VM caches, and delegated worker cgroup. Personal trees, canonical builds, common hooks, and other home remain read-only; account runtime and root-helper compiler/cache are masked after grants. No job declares autostart, local-bin, or host-rustup/canonical/common-hook writes.

**Scheduling.** Jobs come from `TestJobDefinitions.json` at worktree `HEAD`, regardless of proofs/`skip_hashing`, and never substitute for a gate run. Offer idle jobs at globally lowest success streak (random ties retained while queued; VM wins equal-streak ties only) in batched waves to SDScheduler via `sdscheduler_client` like gates; the next lane wave follows once earlier ones drop to a short waiting tail. The pool alone decides concurrency; hunt is the lowest class below chat/Release Gate work ([queue order](GATE_RESOURCE_SCHEDULING.md#queue-order)). Format starts without waiting. Caps: **eight hours for VM**, **three hours otherwise**; status/panel names queued job and reason.

Pass increments streak; failure resets to zero, parks, and reports. Start/Reset streaks zero all; per-row Reset releases one. Builds and outside-world `skip_hashing` checks (OSV/preflight) run once per HEAD and configured repository composition. Builds precede dependents, never rewrite outputs while dependents run, use hunt outputs, and never block canonical builds; in repair mode, failed builds hold dependents until HEAD or repository composition changes. Outside-world failure parks normally rather than wasting API rate limits. A failed run whose checkout changed underneath is inconclusive (retain streak, write no report, rerun on new commit). Deterministic failures are reported/repaired like intermittent ones.

**Stuck evidence.** Comparing SDScheduler's last measured passing duration and live-output silence, the supervisor writes a stuck report (leaving the run active to its cap) once a run exceeds **twice its usual duration** and is at least **one minute slower**, or is **five minutes silent**. Builds (no comparable duration) and ordinary checks reporting active build spans without a nested test or VM span (e.g., Clippy compiling a cold graph after a fully cached prior run) use silence only. Reports name unfinished tests, `status` shows `Stuck?`, and the eventual verdict is still recorded. Reports include job, commit, run, duration, prior streak/failure frequency, exact harness test names (usable in `I hit a flaky test: <name>` declarations), logs/VM artifacts, load, I/O pressure, and free memory.

**Automatic repair.** One window holds the coordinator lease; the first failure/stuck report starts **one repair chat per hunt**, reused by all later reports. No model call precedes failure; disabled/no-capacity selected providers wait without substitution, and Explore only starts none. The initial claim saves hunt/chat preparation before publication; later jobs claim that chat. Coordinator recovery reuses creation/delivery identity, handling delivery only after host acceptance. Durable pending reports and high-water marks prevent loss/replay; archiving/deleting spawns no replacement.

After exact clean `make check` acceptance and agent stop, Mutator checks automatic-merge holds and widened budgets before submitting without preview. Later reports resume the same chat for further accepted repairs; quiet hunts retain authority without an active agent. Only claims bound to proposed SeedDesk/app commits settle on landing; integration-time reports stay pending. Older per-job chats keep their original lifecycle.

**Leaving automatic mode.** The person's first message or question reply permanently makes the chat ordinary. Mutator also hands over (explaining in chat/panel) for a question/card requiring the person, widened test budget, manager-blocked proposal, or agent stop without an exact accepted commit (including host condition, already-fixed canonical, or reserved decision). A parked job resumes at zero only after its post-failure claim shows the repair landed and the worktree reached it, or release because the chat archived first. A repair failing again reports to the existing chat.

**Host conditions:** only full filesystem, kernel OOM outside the job/test's own ceiling, or VM preflight's unusable QEMU/KVM reserved status **78** trigger automatic pauses (no streak change or chat) and auto-resume when clear. By triage policy, job/test memory-ceiling kills, load/oversubscription/I/O/slowness, and exceeded generous caps are check failures rather than automatic host-condition pauses (though severe external host contention can still cause false positives).

## Who declared a flake first

Declare with `declare_flaky_test` before ownership survey/repair; it appends exact answer text `I hit a flaky test: <testname>` (reasoning/progress never counts). An investigating hunt claim (`$(git rev-parse --git-common-dir)/seeddesk/flake-hunt/claims/<job>.json` with `"state": "investigating"`) takes priority over every declaration and names the owner; otherwise run:

```sh
python3 scripts/flake_claims.py '<testname>'
```

In Mutator, the survey derives identity from `mutator/<identity>/chat-N`, refuses with status **3** until this chat's declaration appears (allowing brief transcript publication delay), and points reasoning-only claims back to the tool. Once declared, it lists working-chat declarations earliest first, marks exact names, and names the owner; read unmarked names for equivalent failures (progress-only mentions own nothing but can reveal duplicate work).

Only answer `delta` and whole-answer `final` records count (the tool writes its own `seeddesk-flake-claim:<id>` delta item; progress `notice` records are paraphrases, not declarations). Transcripts live at `$SEEDDESK_MUTATOR_CHAT_LOGS/<identity>.jsonl`; `.archived` removes claims, and the first record's `at_unix_ms` supplies message/claim time. Tool-written transcripts are covered by `tests/vm/test_flake_claims.py` and `crates/seeddesk-mutator-backend/src/host/runtime/portals/flake_declaration.rs`.

Sandbox transcript projection includes archive-marker hard links (not the real store's authenticated sockets) and refreshes on later launches, so post-launch archives become visible after a subsequent launch (proof: `the_agent_chat_projection_carries_archive_and_descent_markers_but_no_other_sidecar`).

## Comparing a focused case across revisions

```sh
make test-vm VM_MODE=desktop VM_CASE=sshfs VM_REVISION=HEAD^
make test-vm VM_MODE=desktop VM_CASE=sshfs VM_REVISION=HEAD
```

`VM_REVISION` resolves local refs/expressions to an exact 40-character commit before brokering. It must be reachable from repository refs or chat HEAD (including retained integration/sibling branches); missing, dangling, external, or URL sources are refused and nothing is fetched. Choose the actual base with Git (`HEAD^` is only first parent).

The trusted worker runs **that revision's** harness, registry, prerequisites, and runtime at the exact commit, asking SDScheduler (`run --commit`) to run its `scripts/test-vm.sh` in a checkout of that commit with its Git data (so the harness reads the commit it tests) and return the job's `.artifacts` into the run directory. Inside an SDScheduler job or when no SDScheduler serves the repository, the worker instead creates a disposable detached checkout borrowing local objects read-only with per-revision compile caches. An SDScheduler older than this placement submits nothing and asks for Restart SeedDesk. Missing focused selectors/capabilities fail rather than substituting current code; nonregular source or tracked build namespaces are refused. Branch, HEAD, index, edits, and untracked source remain untouched; shared VM/package caches retain the selected harness's identity/lock checks.

Each attempt prints `.artifacts/focused-vm-revisions/<commit>/run-<identity>/` (revisions/reruns remain separate), retaining `output.log`, `result.json` (exact source, selectors, repetition, exit, diagnostic), VM `artifacts/`, and auxiliary `measurements/` under original harness names—or, for an SDScheduler-placed run, the job's exported `.artifacts/`. Completion/cancellation retires the checkout with that revision's stopped-VM janitor if present; the next named-revision run recovers a killed worker's checkout while keeping evidence (until recovery, unfinished results stay `running`, never pass).

Diagnostics only: no interactive VM grant, acceptance proof, VM-lab bundle, proof-store change, or Try/Merge; JSON is no acceptance receipt. For intermittent comparisons:

```sh
make test-vm VM_MODE=mutator VM_CASE=window-control VM_REVISION=HEAD^ VM_REPEAT=8 VM_PROFILE=narrow
make test-vm VM_MODE=mutator VM_CASE=window-control VM_REVISION=HEAD VM_REPEAT=8 VM_PROFILE=narrow
```

Match case, profile, repetitions, and seed. Failure proves the comparison commit can reach it; one pass proves neither absence nor attribution. Read retained observations and obey ownership before repairing shared work; dirty-current-only runs cannot establish whether the failure predates the change.

## Has another commit met this failure?

Authoritative logs live beside transcripts at `$SEEDDESK_MUTATOR_CHAT_LOGS/<chat>.gate-<attempt>.log` with exact commit/preview header and result footer (fields: [Gate reliability and recovery](MUTATOR_GATE_RELIABILITY.md#reading-a-gates-retained-output)). Search an exact failure line:

```sh
python3 - 'the exact failure line' <<'SURVEY'
import datetime, glob, json, os, sys
root = os.environ["SEEDDESK_MUTATOR_CHAT_LOGS"]
def record(line, marker):
    return json.loads(line[len(marker) + 1:]) if line.startswith(marker + " ") else {}
for path in sorted(glob.glob(root + "/*.gate-*.log"), key=os.path.getmtime):
    lines = open(path, errors="replace").read().splitlines()
    if not lines or not any(sys.argv[1] in line for line in lines):
        continue
    head = record(lines[0], "SEEDDESK_GATE_LOG")
    end = record(lines[-1], "SEEDDESK_GATE_LOG_END")
    started = datetime.datetime.fromtimestamp(head.get("started_unix_ms", 0) / 1000)
    archived = os.path.exists(os.path.join(root, head.get("chat", "") + ".archived"))
    print(started.strftime("%F %T"), head.get("chat"), head.get("commit", "")[:12],
          head.get("gate"), end.get("result", "unfinished"), "archived" * archived, sep="\t")
SURVEY
```

A match on base or a commit without the change establishes inherited failure; link `[label](chat:IDENTITY)` and apply ownership before repair. Covers authoritative and Flake Gate logs; named-revision diagnostics retain evidence in their requesting worktree.
## The check history

History is permanent, content-free **observation only** (what ran/why, check sets, failures, cost). No gate, pending computation, ordering, or manager classification may read it; only proofs affect acceptance, unlike [per-environment failure memory](#what-an-authoritative-gate-environment-remembers) (which prioritizes later gates). `test_check_history.ObservationOnlyTests` enforces this.

Chat brokers record authoritative attempts and completed exact-clean `make test-all-profile` Full Repository runs; manager records validations. Canonical gates and dirty-tree runs record nothing. Asset-repository builds record separately, incrementally [below](#builds-of-asset-repositories-apps).

### What names a check

`scripts/check_identity.py` defines durable `<tier>:<body>` identities:

- `harness:<module>.<Class>.<method>` — unittest address relative to `tests/vm`.
- `root:<package>::<libtest name>` — root/replaceable Cargo package name and exact test module/function.
- `app:<package>::<libtest name>` — app/shared-app package and exact test name.
- `vm:<mode>/<case>` — declared registry case (smallest runnable VM unit).

Not a path/target: moving a Rust test (including unit-to-integration) with the same module/function/package preserves identity; renaming an addressed Python file/class/method, Rust module/function/package, or VM case changes it. Case helpers/`verify_*` have no independent VM ID.

### Who writes it, and where

In-sandbox, `scripts/test_job_gate.py` feeds gate events to `scripts/check_observation.py`, saving `.artifacts/gate-progress/<attempt>/checks.json` on every outcome (collector failure ends only that summary). Outside, `seeddesk_workflow::check_history::record` (`crates/seeddesk-workflow/src/check_history.rs`) persists broker/manager attempts above; pre-preview/gate refusals or failed manager prerequisite probes record nothing.

If forced stop prevented a summary, recovery reads only that attempt's complete trace records within **32 MiB** (keeping finished checks, marking in-flight `interrupted`), never executing checkout code or rewriting evidence or older history. Any present summary (even invalid) takes precedence. Recovery sets `partial` and `recovered_from_trace: true`, supplying no timing cost, acceptance, or inferred pass; unmeasured host/exit/signal stay unknown, no trace is `absent`, unreadable/nonregular is `invalid`.

Git-common `seeddesk/check-history/` outlives worktrees, is live/read-only to chats, and is hidden from brokered builds. Best-effort write failures only emit `check_history_unrecorded`/manager log diagnostic; gate outcome is unchanged.

### What the records say

Monthly UTC `<YYYY-MM>.jsonl` stores `run`, failing-execution `failure`, and required-job `job` entries (each one `O_APPEND` write; readers skip incomplete lines). Schema **1** run IDs: `chat:<attempt>` or `merge-manager:<integration oid>-<attempt>`. Authoritative schema, bounds, and validation live in `crates/seeddesk-workflow/src/check_history.rs`; trace reduction in `scripts/check_observation.py`.

- `run`: source/chat/attempt, exact commit/base, scope (`full`, `jobs`, unknown), job outcome counts plus prior proofs/dropped jobs, start/end, launcher verdict/cancellation, host unusability/OOM/free space, observation quality/problem/recovery flag, exit/signal, executed check count/set hash, skipped/unidentified checks, failure counts/drops/noncheck failed steps. Remaining-time estimates keep ≤**64** evenly spread newest-at-moment `[elapsed, remaining-or-null]` samples plus actual last-event time (absent/recovered/invalid trajectories stay null without invalidating other facts). Pre-job-gate records carry route/resumed/qualification instead.
- `failure`: sequence, identity, failed/interrupted outcome, fixed lane names (no Cargo digests), offset; older records add qualification/repetition/changed-range facts.
- `job`: sequence/id/kind, outcome (`passed`/`failed`/`proven`/`not-run`/`interrupted`/`skipped`/`host-unavailable`), duration, bounded pending reasons (changed file/group, pulled job, new/definition/dependency/canonical, handed-over build, every-job, app installation). The mapped tracked file is the sole permitted path (for pricing groups/hubs). Started `host-unavailable` jobs keep measured cost; `skipped` jobs stay unstarted.

Job resource fields (**null when unmeasured, never invented zero**):

- `memory_peak_bytes`: peak unreclaimable-memory estimate.
- `io`: owned-cgroup physical-drive bytes/ops (physical-drive counters require delegated I/O), some/full I/O stall ms, dirty cache bytes later charged to background.
- `vm_runs`: ≤**8** QEMU guests (mode/cases/incarnation + QMP `query-blockstats` drive bytes/ops/flushes at stop); self-exited guest has null drives + `unobserved: "exited"`, nonanswer is `"unanswered"`, invalid/excess entries count in `vm_runs_dropped`.
- `restored`: outputs reused from another checkout/store, measured as `<job>:restore` (unknown on unfinished/older records).

These I/O numbers also feed `PERFORMANCE.md`'s `background_io`; passing writes price pending jobs in `make gate-info`.

Executed identities are content-addressed (`chunks/<sha256>.txt` per Python module/Rust package/VM mode; `sets/<sha256>.txt` listing chunks), stamped by emitters at Python, Cargo/libtest, and VM-graph execution sources. `costs.json` atomically holds each check's newest complete clean passing all-check run `[seconds, executions]` (not per-run check durations); pending-only job gates leave it alone, while jobs retain their own history/pool durations.

### Builds of asset repositories' apps

`asset_repositories/builder.rs` builds through the pool/job gate and accepts nothing. New-commit builds retain their actual requesting environment (automatic installer uses manager standing); unchanged-repository rebuilds caused solely by canonical movement use the dedicated automatic-app-rebuild category (between Normal and Flake Hunt); required chat/merge builds retain their owner.

External builder incrementally records trace observations via `check_history/builds.rs` by UTC write month (source `app-repository-build`, repository, `app-repository-build:<attempt>`, exact canonical commit):

- `started`: repository commit, start time, reasons (`first-build`, `seeddesk-moved`/`repository-moved` with `from`, `repository-cleaned`, plus `retry` if identical commits previously reached no verdict).
- `job-started`: sequence/id/kind/time; `job`: normal job fields/end time (including immediately proven, never-started, interrupted).
- `run`: repository commit, all-app job counts, start/end, verdict (`passed`/`failed`/`error`/`interrupted`), `handover` (`settled`, `waiting`, `unkept`, `refused`, `discarded` if clone moved, or null).

Without a final `run`, the build is active or died with its guardian (a later same-repository start helps distinguish them). Reports exclude builds unless `--builds`; see [ASSET_REPOSITORIES.md](ASSET_REPOSITORIES.md), “Seeing a build from a chat”, for builder evidence.

### Reading it

```sh
python3 scripts/check_history.py                # report
python3 scripts/check_history.py --since 2026-10-01 --limit 50
python3 scripts/check_history.py --json         # every check at HEAD
python3 scripts/check_history.py --builds       # newest asset-repository builds
python3 scripts/check_history.py --estimates    # estimate errors
python3 scripts/check_history.py --estimates --trace <checkout>/.artifacts/gate-progress/*/
python3 scripts/check_history.py --job-cost build-rust-root-no-default-features --since 2d
python3 scripts/check_history.py --job-cost 'build-rust-*' --since 2026-10-05 --until 2026-10-07 --json
python3 scripts/check_history.py --job-cost build-runtime-root --since 2d --with build-runtime-desktop --reasons --paths src/compositor src/bin
python3 scripts/check_history.py --host-cost --since 7d
python3 scripts/check_history.py --host-cost --since 2026-10-01 --until 2026-10-07 --json
sdscheduler --repo . status
```

`--since`/`--until` take local dates/moments (`2026-10-07 17:43`) or spans (`2d`, `12h`, `90m`), selecting by gate end (date-only `--until` includes that day), across report, estimates, and job/host costs. Commands work in chats, host checkouts, and read-only canonical.

- **Check report**: combines HEAD scans (`check_identity.py`) with the newest complete passing all-check reference contained by HEAD, retaining reference-only checks whose units still exist (including macro/inherited tests scanners cannot name). Reports run period, failures, and never-failed checks ranked by unit/check cost (`never-run` is explicit, not `never-failed`). Failure classes apply in order: `qualification`, `interrupted`, `host` (including OOM unexplained by own memory ceiling), `flake` (later pass on same commit), `cascade` (≥`--cascade`, default **3**, in a lane), `writing`, `catch`. `qualification`/`writing` use older-record fields only; raw facts remain available for other readings.
- **`--estimates`**: compares passing job-gate promises at 10%, 25%, 50%, 75%, 90% of life since first estimate against actual end (negative = promised too early), reporting median seconds/share-of-life, early percentages, and newest gates (also JSON). Excludes failed gates (work stopped early). `--trace` reads retained attempts; pass requires every planned job passed/proven.
- **`--job-coverage`**: compares current jobs with the same reference executed set, failing on uncovered checks or absent reference (clean exact `make test-all-profile` supplies one; `--build` first builds all Rust test executables for listing). Limits: skipped/ignored are counted but never run; `proven` jobs ran elsewhere; Python `setUpClass` failure is a failed module step, not a started check.

#### What gates cost the host

Use `python3 scripts/check_history.py --host-cost --since 7d`; never manually join binary pool records/JSONL or enumerate every job. Streams history twice; `--history PATH`/`--pool PATH` read retained/synthetic inputs unchanged.

- **Metrics**: per kind/total — run count, summed job wall-hours, estimated CPU-hours, peak-memory GiB-hours, GiB/busy-CPU, host decimal-TB writes, TB/day (JSON keeps numeric bytes/day, CPU-hours/day, coverage, per-gate rows). Per source — linearly interpolated median/mean/p90 CPU-hours and elapsed wall minutes for both all gates and job-running gates; proof-only gates are true zero work. Wall minutes include setup/queue; overlapping job hours are not elapsed time.
- **Windows & scope**: select gates by end (`since` inclusive, `until` exclusive; date-only `until` advances to day end), counting each selected gate's whole work. Default end is now, start is first selected completion; zero-length windows omit daily rates; daily rates include idle time. Completion throughput uses complete UTC hours (including zeroes) with median/p90/peak; partial edges count separately, never as concurrency. Started failed/interrupted/host-unavailable jobs count; not-run/skipped/proven add no duplicated work. Default excludes asset-repository builds (`--source` selects explicitly); recorded Full Repository diagnostics count without implying acceptance.
- **Pricing & gaps**:
  - *CPU*: duration × **current** pool `mean_average_cpus` (older fallback `average_cpus`), including possible CPU wait time — estimates demand (not historical kernel CPU time) and changes when current prices change. Restores use `ID:restore` (legacy duration inference counted). Save report JSON and pool dump for fixed-price comparisons.
  - *Memory*: recorded peak, then positive pool peak; peak × duration estimates provisioned memory (never resident integral or simultaneous peaks). GiB/busy-CPU uses only runs with both values.
  - *Writes*: recorded `io.written_bytes` (including measured zero), then last pool writes per run (not duration-scaled). Never add guest logical writes to host writes or treat either as SSD wear.
  - *Accounting*: every kind/total exposes recorded/fallback/unknown counts for memory, writes, CPU, durations, and restores. Missing duration invents none; partial known costs keep missing counts. CPU distributions exclude unpriced gates, incomplete/absent observations, dropped jobs, and count disagreements (separate CPU/wall sample counts). Absent evidence is never zero cost.

`sdscheduler_client.read_measurements()` reads `<common>/seeddesk/sdscheduler/history/` CSVs for per-job duration, CPU, peak memory, and disk writes without locking/modifying scheduler state; missing history/jobs are explicit, with no observer/admission/order/proof/acceptance changes. `test_check_history.HostCostTests` covers synthetic joins/formats, restores, and idle/window/failure/empty/missing cases.

#### What a job costs the gates

Use `--job-cost JOB ...` (shell patterns like `'build-rust-*'` select matching pending jobs) to evaluate mapping/dependency/build changes; never manually reconstruct its join/pricing/restoration logic. Default sources exclude app builds (`--source chat,merge-manager,app-repository-build` overrides). Reports:

- Pending/ran gate counts and outcomes alongside all gates running any job.
- Restored count from `restored` or legacy durations ≤ pool `<job>:restore` `max_seconds` (inferred restores identified explicitly).
- Mean wall time for own runs/restores, plus combined mean and total.
- CPU-minutes (total, per-window-gate, per-active-gate, per-job-running-gate) from duration × current pool average CPUs (restore-specific), with older `average_cpus` fallback and unpriced counts; interrupted unknown durations add none.
- `--with JOB ...`: co-occurrence and runs without this job.
- `--reasons`: direct/transitive pending causes and their CPU, grouped by changed-path first `--depth` directories (default **2**), including sole causes.
- `--paths PATH ...`: runs/CPU made pending alone, jointly, or not at all by those paths (including pulls) — potential savings from moving/splitting them.

Multiple jobs produce a comparison/sum-per-gate table; `--json` preserves all figures. Read-only pool lookup (no creation/locking, from any checkout/host/canonical copy): `--pool`, sandbox-named file, then repository default.

### Observed build-cache retention

Ordinary Cargo builds refresh actual-use retention manifests (including fresh artifacts and cached build-script messages). Only complete successful observations replace their exact semantic-configuration set; focused/failed work cannot obsolete another selection, and target/Cargo leases exclude whole-unit retirement. [Cache maintenance](CACHE_MAINTENANCE.md) defines the thirty-day policy, legacy bootstrap, compiler-object lifetime, dry runs, and conservative unknown evidence.
