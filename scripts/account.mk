SHELL := /bin/sh

.PHONY: run run-fast stop build check vm-build test-vm test-all test-all-profile test-feature-coverage test-fast dependency-updates test-agent-apis-live logs crash-report clean
.PHONY: lockfiles
.PHONY: gate-info
.PHONY: gate-builds
.PHONY: standing-closure
.PHONY: sandbox-sweep
.PHONY: test-job-costs
.PHONY: update-job-estimates

# ACCEPT_KNOWN_ADVISORIES=1 on make run or make run-fast is the person's
# explicit choice to build past a known security advisory of a dependency,
# at their own risk; everything else the dependency check refuses still
# refuses. Only these two recipes read it, and they hand it on as an argument:
# no recipe exports it, and no sub-make inherits it, so make check, make
# test-all, the Flake Gate, focused runs and every other goal never see it.
unexport ACCEPT_KNOWN_ADVISORIES SEEDDESK_ACCEPT_KNOWN_ADVISORIES
MAKEOVERRIDES := $(filter-out ACCEPT_KNOWN_ADVISORIES=% SEEDDESK_ACCEPT_KNOWN_ADVISORIES=%,$(MAKEOVERRIDES))
ACCEPT_KNOWN_ADVISORIES_REFUSAL :=
ACCEPT_KNOWN_ADVISORIES_ARGUMENT :=
ifeq ($(strip $(ACCEPT_KNOWN_ADVISORIES)),1)
ACCEPT_KNOWN_ADVISORIES_ARGUMENT := --accept-known-advisories
else ifneq ($(strip $(ACCEPT_KNOWN_ADVISORIES)),)
ACCEPT_KNOWN_ADVISORIES_REFUSAL := printf '%s\n' 'ACCEPT_KNOWN_ADVISORIES takes only the value 1.' >&2; exit 2;
endif
# ACCEPT_UNREADABLE_AUDITS=1 is the same kind of choice, and travels the same
# way, for a crate only an audit set that could not be read might vouch for.
unexport ACCEPT_UNREADABLE_AUDITS SEEDDESK_ACCEPT_UNREADABLE_AUDITS
MAKEOVERRIDES := $(filter-out ACCEPT_UNREADABLE_AUDITS=% SEEDDESK_ACCEPT_UNREADABLE_AUDITS=%,$(MAKEOVERRIDES))
ACCEPT_UNREADABLE_AUDITS_REFUSAL :=
ACCEPT_UNREADABLE_AUDITS_ARGUMENT :=
ifeq ($(strip $(ACCEPT_UNREADABLE_AUDITS)),1)
ACCEPT_UNREADABLE_AUDITS_ARGUMENT := --accept-unreadable-audits
else ifneq ($(strip $(ACCEPT_UNREADABLE_AUDITS)),)
ACCEPT_UNREADABLE_AUDITS_REFUSAL := printf '%s\n' 'ACCEPT_UNREADABLE_AUDITS takes only the value 1.' >&2; exit 2;
endif
# RESTART_DESKTOP=1 is the choice to restart the SeedDesk desktop on the
# computer's screen from a terminal outside it, as over SSH, although that
# closes the programs open there.
unexport RESTART_DESKTOP
MAKEOVERRIDES := $(filter-out RESTART_DESKTOP=%,$(MAKEOVERRIDES))
RESTART_DESKTOP_REFUSAL :=
RESTART_DESKTOP_ARGUMENT :=
ifeq ($(strip $(RESTART_DESKTOP)),1)
RESTART_DESKTOP_ARGUMENT := --restart-desktop
else ifneq ($(strip $(RESTART_DESKTOP)),)
RESTART_DESKTOP_REFUSAL := printf '%s\n' 'RESTART_DESKTOP takes only the value 1.' >&2; exit 2;
endif

run:
	@$(ACCEPT_KNOWN_ADVISORIES_REFUSAL)$(ACCEPT_UNREADABLE_AUDITS_REFUSAL)$(RESTART_DESKTOP_REFUSAL)./scripts/run.sh $(ACCEPT_KNOWN_ADVISORIES_ARGUMENT) $(ACCEPT_UNREADABLE_AUDITS_ARGUMENT) $(RESTART_DESKTOP_ARGUMENT)

# The same cleanup and launch without the unit, lint, harness, or VM
# acceptance layers. A clean checkout standing at exactly the commit some build
# is kept for installs those bytes without rebuilding anything, and says
# whether a gate accepted them; any other source state builds fresh artifacts
# through scripts/canonical-runtime.sh, which keeps a clean commit's result as
# a build no gate accepted so the next launch or Restart SeedDesk here needs no
# build. For quick iteration on a change the full gate has recently covered;
# make run stays the validated path; root work due names the explicit sudo step.
run-fast:
	@$(ACCEPT_KNOWN_ADVISORIES_REFUSAL)$(ACCEPT_UNREADABLE_AUDITS_REFUSAL)$(RESTART_DESKTOP_REFUSAL)./scripts/run.sh --fast $(ACCEPT_KNOWN_ADVISORIES_ARGUMENT) $(ACCEPT_UNREADABLE_AUDITS_ARGUMENT) $(RESTART_DESKTOP_ARGUMENT)

# Takes the newest official SeedDesk commit into a checkout with no commits
# of its own: lists the incoming commits, asks, fast-forwards to exactly the
# checked commit, installs its pinned Rust release and runs make run-fast.
# A checkout with its own commits is told to use the Warnings row's chat.
.PHONY: update
update:
	@exec /usr/bin/python3 -I -B scripts/official_updates.py apply --root "$(CURDIR)"

# Prints the root-owned command that stops the running SeedDesk session; this
# checkout helper never receives privileges itself.
stop:
	@./scripts/stop.sh

# These helpers stay unprivileged. System uninstall is a controller operation;
# the per-user report never removes anything.
.PHONY: uninstall uninstall-report load-build
uninstall:
	@./scripts/uninstall.sh

uninstall-report:
	@python3 -B scripts/user_footprint.py report

# List or load saved SeedDesk builds through the independent host-package helper.
# Defaults to `list` when ARGS is empty; pass e.g. `make load-build ARGS="load 1"`.
load-build:
	@exec /usr/lib/seeddesk/seeddesk-saved-build $(if $(strip $(ARGS)),$(ARGS),list)

# One file describing this machine's SeedDesk installation, for a chat to
# diagnose a failed installation or launch from. Unprivileged; changes nothing.
# Re-running a failed step through it keeps the step's output too:
#   python3 scripts/install_report.py -- sudo make run-fast
.PHONY: install-report
install-report:
	@python3 -B scripts/install_report.py

# The job gate: the Test Jobs this revision makes pending, through the host's
# Test Worker Pool, then acceptance and publication. A job that passed for
# identical inputs in any gate is proven and does not run again, so a repeated
# gate runs only what has not passed. Neither flag changes which jobs run:
# GATE_FRESH=1 is still accepted and changes nothing, since no successful job
# is ever discarded, and GATE_PROFILE=1 notes where every job's own timings
# are kept (below .artifacts/test-jobs/runs/).
# Example: make check GATE_PROFILE=1
GATE_FRESH ?= 0
GATE_PROFILE ?= 0
# The shell make starts for this line becomes check.sh, so make's own
# termination reaches it and through it the job gate (scripts/check.sh).
check:
	@GATE_FRESH="$(GATE_FRESH)" GATE_PROFILE="$(GATE_PROFILE)" KEEP_GOING="$(KEEP_GOING)" exec ./scripts/check.sh

# Compile the same complete runtime used by run-fast. No acceptance or staging.
build:
	@./scripts/build.sh

.PHONY: help
help:
	@printf '%s\n' \
		'make app-frames REPO=<name> AGAINST=<app-revision> [APPS="a b"] [SEEDDESK_AGAINST=<revision>]  Compare isolated app frames; diagnostic only.' \
		'make style-gallery THEME=<name> [AREA="shell widgets apps mutator repositories"] [APP=<id>] [AGAINST=<revision>]  Render selected headless fixtures; diagnostic only.' \
		'make style-gallery CHECK_ONLY=1 [AREA=<area>] [APP=<id>]  Recheck exported probe pictures directly in this checkout (not make focused) after allowance edits; no rendering or compilation.' \
		'make footage SCRIPT=<path> [OUT=<dir below .artifacts>] [VERIFY=1]  Record a demo script as lossless footage with per-frame geometry (VERIFY=1: twice, compared); diagnostic only.' \
		'make build       Compile the complete runtime; no tests, acceptance or activation.' \
		'make check       Run the pending Test Jobs and accept/publish this exact result.' \
		'make fmt         Format Rust sources. Ordinary workflow: format, commit, check.' \
		'make stop        Print the command that stops the running SeedDesk session.' \
		'make update      Show the newest official SeedDesk commits, then, if you agree, update this unmodified checkout and run make run-fast.' \
		'make uninstall   Print the installed controller command and uninstall options.' \
		"make uninstall-report  Report this account's files and repository storage; remove nothing." \
		'make install-report  Write one file describing this installation, for diagnosing a failed install.' \
		'make run         Validate, install and start as the account (the default); root work due names sudo.' \
		'make run-fast    Install/start or restart as the account without validation; reuse a kept runtime or build.' \
		'make run-fast ACCEPT_KNOWN_ADVISORIES=1  Build even if a dependency has a known security advisory, at your own risk; gates never do.' \
		'make run-fast ACCEPT_UNREADABLE_AUDITS=1  Build even if a crate only an unreadable audit list might vouch for, at your own risk; gates never do.' \
		'make run-fast RESTART_DESKTOP=1  From a terminal outside it, as over SSH, restart the SeedDesk desktop on the screen; closes the programs open there.' \
		'make load-build [ARGS="list | load <n-or-id>"]  List or load saved SeedDesk builds via the host helper.' \
		'sudo make run-fast / sudo make run  Perform root work: install or update everything SeedDesk and its development need.' \
		'make test-all    Run the pending Test Jobs; no publication.' \
		'make test-fast   Run non-VM checks; diagnostic only.' \
		'make test-vm VM_MODE=<mode>  Run a focused VM diagnostic.' \
		'make vm-build    Build a diagnostic Mutator VM bundle; no acceptance.' \
		'make gate-info   Describe the pending Test Jobs and what this chat'\''s range is offered (Try or which merge), without running anything.' \
		'make quick-check  Check affected Rust packages with Clippy and production checks at this chat'\''s standing; no acceptance.' \
		'make gate-builds  Build and lint pending app/shared Rust jobs, including dirty edits; report every failure. Parkable diagnostic, no acceptance.' \
		'make standing-closure [BELOW=<path>] [SINCE=<rev>] [REVISION=<rev>] [ROOT_ONLY=1]  List what the standing binaries are built from, by the running walk.' \
		'make sandbox-sweep [COMMIT=<rev>]  Run every Test Job once, kept going, in the sandbox a chat'"'"'s gate gets; diagnostic only.' \
		'make tree-check   Check the working tree before anything builds: job definitions, every tjm.json, the repository'"'"'s file rules and Clippy'"'"'s commonest refusals.' \
		'make test-job-costs  List files by the measured test time a change to each makes pending; ARGS="--file PATH" for one.' \
		'make update-job-estimates  Refresh fallback estimated_ram_mib and estimated_disk_mib in TestJobDefinitions.json from local SDScheduler history.' \
		'make job ID=<job>  Run one Test Job with its build dependencies; diagnostic only.' \
		'make job ID=<job> ONLY=<tests> REPEAT=<n>  Repeat one test or module of a tests job through the pool.' \
		'  ONLY takes full paths or prefixes: Rust frontend::tests::hosted; Python test_sample.Case.' \
		'  An empty ONLY selection fails and suggests up to 10 full paths per entry from that job.' \
		"make focused CMD='<command>' [EXPORT=<folder below .artifacts>]  Run one focused command; in a chat the broker owns its wait and it can be parked. EXPORT comes back whole however it ends." \
		'make flake-gate  Run the jobs of changed test files 5 times before check; no acceptance.' \
		'make flake-gate KEEP_GOING=1  Continue independent runs after failures; the Flake Gate still fails.' \
		'make flake-gate-info  List the flake proofs this commit needs, without running any.' \
		'make check GATE_FRESH=1  The same as make check: a job that passed for these inputs never runs again.' \
		'make check KEEP_GOING=1  Continue independent pending jobs after failures; the gate still fails.' \
		'make check GATE_PROFILE=1  The same as make check, and says where the timings of each job are kept.' \
		'make test-all-profile  Run every Test Job once, ignoring proofs and writing none; no acceptance.' \
		'make lockfiles [CHECK=1]  Write every lockfile a path package change left stale, moving no registry release.' \
		'make third-party-notices  Read the third-party notices of every owner and assemble the distribution notices.' \
		'make fresh-install-test ARGS=...  Run the manual fresh-install diagnostic; chats use their KVM broker.'

# Read what check/test-all would do without launching either command:
# whether each would get as far as its jobs, then the Test Jobs the Git
# comparison makes pending, why each one is, their counts by kind and the time
# they are expected to take, and last, in a Mutator chat, what the chat's range
# is offered once a gate accepts it — Try this version, Merge documentation,
# Merge untested with every path that withholds Try, or manual integration —
# as the chat's own build broker classifies it (scripts/range_offer.py). That
# question builds, gates and records nothing, and is answered while a gate
# runs. In the canonical checkout the canonical proof store counts, as it does
# for make check. For bounded machine-readable output, use: make gate-info
# GATE_INFO_FORMAT=json, which prints one JSON object: the readiness report,
# with the offer added as its offer member and the pending jobs as its
# test_jobs member.
GATE_INFO_FORMAT ?= human

# The existing focused-command broker owns the complete diagnostic and its
# pool waits, cancellation, retained output and restart recovery. The fixed
# command line also works from a host terminal, without another broker API.
gate-builds: export SEEDDESK_FOCUSED_COMMAND = /usr/bin/python3 -I -B scripts/test_job_gate.py app-builds --root .
gate-builds:
	@. ./scripts/canonical-asset-repositories.sh; \
	canonical_asset_repositories "$(CURDIR)"; \
	exec ./scripts/focused.sh

.PHONY: quick-check
quick-check: export SEEDDESK_FOCUSED_COMMAND = /usr/bin/python3 -I -B scripts/quick_check.py --root .
quick-check:
	@. ./scripts/canonical-asset-repositories.sh; \
	canonical_asset_repositories "$(CURDIR)"; \
	exec ./scripts/focused.sh

gate-info:
	@status=0; \
	if [ -z "$${SEEDDESK_PROOF_STORE:-}" ] && [ -z "$${SEEDDESK_MUTATOR_WORKTREE:-}" ] && \
		[ -z "$${SEEDDESK_GATE_BASE_OID:-}" ]; then \
		SEEDDESK_PROOF_STORE="$$(git -C "$(CURDIR)" rev-parse --path-format=absolute --git-common-dir)/seeddesk/proofs"; \
		export SEEDDESK_PROOF_STORE; \
	fi; \
	. "$(CURDIR)/scripts/canonical-asset-repositories.sh"; \
	canonical_asset_repositories "$(CURDIR)"; \
	if [ "$(GATE_INFO_FORMAT)" = json ]; then \
		readiness=$$(/usr/bin/python3 -I -B scripts/gate_readiness.py \
			--root "$(CURDIR)" --describe json) || status=$$?; \
		printf '%s\n' "$$readiness" | /usr/bin/python3 -I -B scripts/range_offer.py \
			--root "$(CURDIR)" offer --format json --extend-stdin | \
			/usr/bin/python3 -I -B scripts/test_jobs.py \
			--root "$(CURDIR)" pending --format json --extend-stdin || status=$$?; \
	else \
		/usr/bin/python3 -I -B scripts/gate_readiness.py \
			--root "$(CURDIR)" \
			--describe "$(GATE_INFO_FORMAT)" || status=$$?; \
		/usr/bin/python3 -I -B scripts/test_jobs.py --root "$(CURDIR)" pending \
			--format "$(GATE_INFO_FORMAT)" || status=$$?; \
		/usr/bin/python3 -I -B scripts/range_offer.py --root "$(CURDIR)" offer \
			--format "$(GATE_INFO_FORMAT)" || status=$$?; \
	fi; \
	exit $$status

# The files the standing binaries — the broker, the privileged controller, the
# merge-manager daemon and the host spawner — are built from at a committed
# revision, as the running Mutator's own walk reads it, one per line: the walk
# that withholds Try from a range that changes one of them. REVISION names the
# revision (HEAD by default), BELOW keeps only paths below one or more
# prefixes, SINCE lists only the files that differ between that revision and
# REVISION, and ROOT_ONLY=1 asks about the binaries that run as root. Runs in a
# Mutator chat through its trusted client; reads Git and changes nothing.
# Every Test Job once, kept going past every failure, inside the exact build
# sandbox a Mutator chat's gate runs in, built by this checkout's own Mutator.
# A canonical make check runs on the host and cannot see what that sandbox
# hides. Diagnostic only: it accepts nothing and writes no proof.
sandbox-sweep:
	@$(MAKE) --no-print-directory job ID=build-runtime-mutator
	@./target/release/seeddesk-mutator --seeddesk-mutator-sandbox-sweep $(COMMIT)

standing-closure:
	@/usr/bin/python3 -I -B scripts/range_offer.py --root "$(CURDIR)" closure \
		$(if $(REVISION),--revision "$(REVISION)") $(if $(SINCE),--since "$(SINCE)") \
		$(foreach prefix,$(BELOW),--below "$(prefix)") $(if $(ROOT_ONLY),--root-only)

.PHONY: tree-check job
# Check the working tree before anything builds, as every gate does first:
# TestJobDefinitions.json and every tjm.json (every file has its entry, every
# entry names defined jobs, only hub files name groups, dependencies point
# backwards, and no hashed job goes unnamed), the rules every file keeps
# (whole writes, no pauses, no unused dependency), and Clippy's commonest
# refusals in the Rust the checkout changes (scripts/clippy_early.py). Beside
# it, and keeping nothing, no file may name a private detail of this computer
# (scripts/private_terms_check.py), a check that is off unless the owner keeps
# ~/.config/seeddesk/private-terms.json.
tree-check:
	@status=0; /usr/bin/python3 -I -B scripts/test_jobs.py --root "$(CURDIR)" check || status=$$?; \
	/usr/bin/python3 -I -B scripts/private_terms_check.py --root "$(CURDIR)" || status=1; exit $$status

# Run one Test Job with the build jobs it depends on, for diagnosis. It writes
# no proof and accepts nothing. Example: make job ID=tests-root-lib-seeddesk
# REPEAT=<n> runs the job itself n times, each admitted by the Test Worker Pool,
# until one fails; ONLY narrows a tests job to the tests at or below each name,
# separated by spaces. This is how one test or module is repeated: never beside
# the pool. Example:
#   make job ID=tests-mutator-frontend ONLY=frontend::tests::hosted REPEAT=10
job:
	@test -n "$(ID)" || { echo "usage: make job ID=<job> [ONLY=<tests>] [REPEAT=<n>]" >&2; exit 2; }
	@/usr/bin/python3 -I -B scripts/test_jobs.py --root "$(CURDIR)" job "$(ID)" \
		$(if $(REPEAT),--repeat "$(REPEAT)") $(foreach name,$(ONLY),--only "$(name)")

.PHONY: fmt
# Rewrite every Rust source whose formatting the authoritative gate checks:
# the root workspace, the desktop generation and Mutator packages, every
# shared application crate below crates/apps/, and every application below
# apps/. The gate's formatting jobs check the same set, and
# scripts/rust_formatting.py derives it in one place so a package the gate
# checks can never be one this command leaves alone.
#
# In a Mutator chat the useful order is `make fmt`, then commit, then
# `make check`: require_exact_mutator_snapshot in scripts/gate_readiness.py
# refuses a dirty worktree, so formatting after committing only trades a
# rustfmt diff for a second commit.
fmt:
	@python3 scripts/rust_formatting.py write \
		--root "$(CURDIR)" \
		--target-directory "$(CURDIR)/target" \
		--wrapper "$(CURDIR)/scripts/cargo.sh"

.PHONY: flake-gate flake-gate-info
# Five passing runs of every tests job a changed test file names (a file
# whose tjm.json entry carries "flake": true), recorded as flake proofs;
# make check refuses to start while one is outstanding. It accepts nothing.
# KEEP_GOING=1 (command line only, as for check) continues independent runs
# after a failure, so one attempt names every failing run; any failure still
# fails it.
flake-gate:
	@KEEP_GOING="$(KEEP_GOING)" ./scripts/flake-gate.sh

# What a change to each file costs a gate, longest first: its tjm.json jobs
# and their builds, priced by the Test Worker Pool's measurements. Runs and
# writes nothing. ARGS passes options, e.g. ARGS="--under src --limit 0" or
# ARGS="--file src/lib.rs".
test-job-costs:
	@/usr/bin/python3 -B scripts/test_job_costs.py --root "$(CURDIR)" $(ARGS)

# The flake proofs this commit needs and where each stands, without running
# anything. It also refreshes what the Mutator's Flake Gate panel shows. Like
# gate-info, a checkout handed no store reads the shared one its gates write.
flake-gate-info:
	@if [ -z "$${SEEDDESK_PROOF_STORE:-}" ] && [ -z "$${SEEDDESK_MUTATOR_WORKTREE:-}" ] && \
		[ -z "$${SEEDDESK_GATE_BASE_OID:-}" ]; then \
		SEEDDESK_PROOF_STORE="$$(git -C "$(CURDIR)" rev-parse --path-format=absolute --git-common-dir)/seeddesk/proofs"; \
		export SEEDDESK_PROOF_STORE; \
	fi; \
	exec /usr/bin/python3 -I -B scripts/flake_gate.py --root "$(CURDIR)" status

# Compile an exact clean Mutator revision into a diagnostic VM bundle without
# accepting it. This never stages, previews, merges, or replaces `make check`.
# It compiles only what the revision changed: application changes are composed
# over the chat's copied canonical runtime, and other ranges take every runtime
# component the shared component store keeps. FAULT_TWINS=1 always builds the
# complete runtime with the fault-instrumented twins the fault profile boots.
vm-build:
	@./scripts/vm-build.sh

# Build the release runtime of an accepted revision whose gate deferred it, for
# Try this version. Only a chat's build broker runs it, on the person's press
# on Build preview in the Mutator window; it runs no test and writes no proof.
.PHONY: preview-build
preview-build:
	@./scripts/preview-build.sh

# Run the cases of one VM mode through a Mutator chat's trusted KVM broker.
# It is how a chat runs a VM case at all: `make job` runs in the chat's own
# sandbox, which has no KVM. It is an iterative diagnostic: it neither accepts
# the revision nor enables a preview, and it proves no job. VM_CASE may select
# one declared case, acceptance or stress, plus its fixture prerequisites.
# VM_REPEAT additionally runs that closure once, snapshots the guest, and
# repeats only the selected case from that snapshot, each repetition under the
# declared machine VM_PROFILE with a recorded VM_SEED. VM_REPEAT_FIRST numbers
# the first repetition, which is how one exact earlier repetition is replayed.
# Examples: make test-vm VM_MODE=full
#           make test-vm VM_MODE=desktop VM_CASE=reload
#           make test-vm VM_MODE=desktop VM_CASE=sshfs VM_REVISION=HEAD^
#           make test-vm VM_MODE=desktop VM_CASE=appearance VM_REPEAT=25 VM_PROFILE=narrow
test-vm:
	@./scripts/test-vm.sh

# Run one focused command line — a scripts/cargo.sh check, clippy or test, a
# make job, an application's make goal, a scripts/performance.py run — that
# may wait a long time in the Test Worker Pool. In a Mutator chat the chat's
# build broker runs it from this worktree in its build sandbox, which is shown
# nothing the agent's own sandbox is not: inspect_gate sees it, inspect_gate
# with park true parks the agent on it until it ends, its exit status and
# retained output resume the agent, and a SeedDesk restart starts it again.
# It is a diagnostic: it accepts nothing and never enables Try or Merge.
# Anywhere else the command line simply runs here. The script is handed CMD's
# text exactly as written, under another name: make expands a variable it
# exports, which would empty a `$HOME` and run a `$(shell ...)` in the line,
# so CMD itself is never exported. Make cannot unexport for one target alone,
# and nothing else here reads CMD. EXPORT names the one folder below
# .artifacts/ holding the command's result, such as a recording: it comes back
# whole however the command ends, and the command then runs on this machine
# (scripts/focused.sh).
# Example: make focused CMD='./scripts/cargo.sh check -p seeddesk-mutator --all-targets'
# Example: make focused CMD='make footage SCRIPT=my.footage OUT=.artifacts/footage/take-1' EXPORT=.artifacts/footage/take-1
.PHONY: focused
unexport CMD
focused: export SEEDDESK_FOCUSED_COMMAND := $(value CMD)
focused: export SEEDDESK_FOCUSED_INPUT_MANIFEST := $(value INPUTS)
focused: export SEEDDESK_FOCUSED_EXPORT := $(value EXPORT)
focused:
	@./scripts/focused.sh

test-all:
	@./scripts/test-all.sh

# Opt-in Full Repository diagnostic form of the gate: every Test Job once,
# regardless of this checkout's changes, ignoring proofs and writing none, on
# the same job runner and pool as make check. In a Mutator worktree its
# dedicated broker operation supplies the same isolated KVM capability as
# acceptance without creating acceptance evidence. It never accepts anything.
PROFILE_MODE ?= light
ifneq ($(origin KEEP_GOING),command line)
override KEEP_GOING := 0
endif
KEEP_GOING ?= 0
ifneq ($(origin VM_KEEP_GOING),command line)
override VM_KEEP_GOING := 0
endif
ifneq ($(origin RECORDS_DIRECTORY),command line)
override RECORDS_DIRECTORY :=
endif
RECORDS_DIRECTORY ?=
test-all-profile: export KEEP_GOING := $(KEEP_GOING)
test-all-profile: export VM_KEEP_GOING := $(VM_KEEP_GOING)
# Capture once as a simple variable: later environment construction must not
# expand the literal dollar signs or Make functions in the path again.
unexport RECORDS_DIRECTORY
test-all-profile: export SEEDDESK_FULL_REPOSITORY_RECORDS_DIRECTORY := $(value RECORDS_DIRECTORY)
test-all-profile:
	@./scripts/test-all-profile.sh "$(PROFILE_MODE)"

# Opt-in diagnostic follow-up for comparing the source regions exercised by
# the root and desktop all-features/no-default-features test matrices. It uses
# isolated instrumented test artifacts and never changes the gate graph or its
# acceptance evidence.
test-feature-coverage:
	@/usr/bin/env -i \
		PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
		LANG=C.UTF-8 LC_ALL=C.UTF-8 TMPDIR=/tmp TMP=/tmp TEMP=/tmp \
		/usr/bin/python3 -I scripts/feature_coverage.py run --root "$(CURDIR)"

# Repository apps run their own test-all targets; this then checks the root
# workspace in separate Cargo selections: the stable root package with the
# shared core and the crates checked beside it, the merge-manager daemon with the
# library only it and the Mutator use, and each replaceable process in its own
# lane. None of the last three depends on the root package, and Cargo unifies
# features across every package one invocation selects, so selecting one of
# them beside the root would compile the crates they share with it, the core
# among them, with the features the root package asks of those crates.
test-fast:
	@python3 scripts/app_catalog.py check --root "$(CURDIR)" --target-directory "$(CURDIR)/target" --wrapper "$(CURDIR)/scripts/cargo.sh"
	@./scripts/cargo.sh fmt -p seeddesk -p seeddesk-merge-manager -p seeddesk-workflow -p seeddesk-locale -p seeddesk-printing -p seeddesk-filesystem -p seeddesk-ui -p seeddesk-appearance -p seeddesk-text -p seeddesk-interaction -p seeddesk-accessibility -p seeddesk-gpu -p seeddesk-scene -p seeddesk-render -p seeddesk-renderer -p seeddesk-theme-sdk -p seeddesk-theme-kit -p seeddesk-theme-wasm -p seeddesk-test-seal -p seeddesk-atomic-file -p seeddesk-private-text -p seeddesk-tool-sandbox -p seeddesk-agent-git -p seeddesk-wait -p seeddesk-sound -p seeddesk-pipewire -p seeddesk-lock-card -p seeddesk-asset-repositories -p seeddesk-asset-approvals -p seeddesk-protocol-clients -p seeddesk-client-input -p seeddesk-service-wire -p seeddesk-host-paths -p seeddesk-contract-source -p seeddesk-stall-client -p seeddesk-performance-support -p seeddesk-proptest -p seeddesk-ui-contract -p seeddesk-accessibility-bus -p seeddesk-desktop-contract -p seeddesk-core -- --check
	@./scripts/cargo.sh clippy --release -p seeddesk -p seeddesk-ui -p seeddesk-appearance -p seeddesk-text -p seeddesk-interaction -p seeddesk-accessibility -p seeddesk-gpu -p seeddesk-scene -p seeddesk-render -p seeddesk-renderer -p seeddesk-atomic-file -p seeddesk-wait -p seeddesk-sound -p seeddesk-asset-repositories -p seeddesk-protocol-clients -p seeddesk-core --all-targets --all-features --locked -- -D warnings
	@./scripts/cargo.sh test --release -p seeddesk -p seeddesk-ui -p seeddesk-appearance -p seeddesk-text -p seeddesk-interaction -p seeddesk-accessibility -p seeddesk-gpu -p seeddesk-scene -p seeddesk-render -p seeddesk-renderer -p seeddesk-atomic-file -p seeddesk-wait -p seeddesk-sound -p seeddesk-asset-repositories -p seeddesk-core --all-targets --all-features --locked
	@./scripts/cargo.sh clippy --release -p seeddesk-merge-manager -p seeddesk-workflow --all-targets --all-features --locked -- -D warnings
	@./scripts/cargo.sh test --release -p seeddesk-merge-manager -p seeddesk-workflow --all-targets --all-features --locked
	@./scripts/desktop-lane.sh --check-only --target-dir "$(CURDIR)/target"
	@./scripts/mutator-lane.sh --check-only --target-dir "$(CURDIR)/target"

# Resolve against a temporary crates.io index which contains only non-yanked
# releases old enough for SeedDesk. The checkout's manifests and lockfiles are
# read-only inputs; the report's candidate lockfiles live only in target/. With
# the host's list of asset repositories (SEEDDESK_APP_REPOSITORIES), their apps'
# lockfiles are reported too.
dependency-updates:
	@/usr/bin/env -i \
		PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
		LANG=C.UTF-8 LC_ALL=C.UTF-8 TMPDIR=/tmp TMP=/tmp TEMP=/tmp \
		$(if $(SEEDDESK_APP_REPOSITORIES),SEEDDESK_APP_REPOSITORIES="$(SEEDDESK_APP_REPOSITORIES)") \
		/usr/bin/python3 -I scripts/dependency_updates.py --root "$(CURDIR)"

# Write every lockfile that keeps SeedDesk's dependency policy after a path
# package changed -- a new SeedDesk crate, a shared crate gaining or losing a
# dependency, an app taking up a shared crate -- at the crates.io releases
# SeedDesk's lockfiles already pin, never moving a release a lockfile holds
# (scripts/cargo_lockfile.py). CHECK=1 writes nothing and fails naming each
# lockfile that does not match its manifests. One lockfile alone:
# ./scripts/cargo.sh --manifest-path <its Cargo.toml> lock [--check].
CHECK ?= 0
lockfiles:
	@./scripts/cargo.sh lock --all $(if $(filter 1,$(CHECK)),--check)

# Deliberately standalone: this spends real Codex and Claude usage and must
# never become a prerequisite of build, test-all, test-fast, or another target.
test-agent-apis-live:
	@python3 scripts/test-agent-apis-live.py

logs:
	@controller=$$(/usr/bin/python3 -c 'import os,sys; sys.path.insert(0,"scripts"); import seeddesk_locations as locations; layout=locations.RuntimeLocations.for_uid(os.geteuid()); print(layout.resolve("TRUSTED_CONTROLLER_PATH"))') && "$$controller" logs

crash-report:
	@./scripts/crash-report.sh

clean:
	@./scripts/cargo.sh clean

# Opt-in performance diagnostics. No acceptance target depends on these.
.PHONY: perf perf-list perf-observe
PERF_SELECT ?= all
perf:
	@python3 scripts/performance.py run --select "$(PERF_SELECT)"

perf-list:
	@python3 scripts/performance.py list "$(PERF_SELECT)"

perf-observe:
	@python3 scripts/performance.py observe

# Take the VM performance measurements for real, alone, with measurement on.
# No gate runs these opt-in stress cases, and a shared busy host cannot time a
# benchmark fairly; this is the one target that turns the measurement on, and
# it runs nothing but the stress cases. Build the release first.
.PHONY: measure-vm-performance
measure-vm-performance:
	@./scripts/measure-vm-performance.sh

# The end-to-end check of a first installation on a freshly installed Linux
# Mint, in a virtual machine (docs/agents/reference/FRESH_INSTALL.md). No Test Job runs
# it and it accepts nothing. In a chat its broker owns the KVM run and wait;
# from a host terminal it remains a manual Priority run.
# Examples: make fresh-install-test ARGS=base
#           make fresh-install-test ARGS="run --answer-prompt"
.PHONY: fresh-install-test
fresh-install-test:
	@python3 -B tools/fresh-install/fresh_install.py $(if $(ARGS),$(ARGS),run)

.PHONY: third-party-notices
# Read every owner's notices from its lockfile's checked archives and its own
# files, and assemble recipient files. Nothing of it is committed; this output
# is generated, never a proposal input or a gate-route exception.
third-party-notices:
	@/usr/bin/python3 -I -B scripts/third_party_notices.py aggregate --root "$(CURDIR)"

# Picture diagnostic only; no Test Job proof or acceptance.
.PHONY: style-gallery
THEME ?= $(if $(CHECK_ONLY),probe,original)
style-gallery:
	/usr/bin/python3 -B scripts/style_gallery.py $(if $(THEME_FILE),--theme-file "$(THEME_FILE)" $(if $(filter command line,$(origin THEME)),--theme "$(THEME)",),--theme "$(THEME)") $(if $(REVIEW_ONLY),--review-only,) $(if $(AGAINST),--against "$(AGAINST)",) $(foreach area,$(AREA),--area "$(area)") $(if $(APP),--app "$(APP)",) $(if $(CHECK_ONLY),--check-only,)

# Record a demo script frame by frame in the headless session
# (docs/agents/reference/FOOTAGE.md); run through make focused. Diagnostic only.
.PHONY: footage
footage:
	@test -n "$(SCRIPT)" || { echo "usage: make footage SCRIPT=<path> [OUT=<dir below .artifacts>] [VERIFY=1]" >&2; exit 2; }
	/usr/bin/python3 -B scripts/footage.py --script "$(SCRIPT)" $(if $(OUT),--output "$(OUT)",) $(if $(VERIFY),--verify,)

# Compare revision-pinned repository app paint frames without holding edits.
.PHONY: app-frames
app-frames:
	/usr/bin/python3 -B scripts/app_frames.py --repository "$(REPO)" --against "$(AGAINST)" --apps "$(APPS)" $(if $(SEEDDESK_AGAINST),--seeddesk-against "$(SEEDDESK_AGAINST)",)

# Refresh fallback RAM and disk usage estimates (`estimated_ram_mib`, `estimated_disk_mib`)
# in TestJobDefinitions.json (and custom built-in app job definitions) from local SDScheduler
# CSV history. Pass ARGS="--check" or ARGS="--history-dir PATH" to customize.
update-job-estimates:
	@/usr/bin/python3 -I -B scripts/update_job_resource_estimates.py --root "$(CURDIR)" $(ARGS)
