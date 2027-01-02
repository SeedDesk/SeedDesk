#!/bin/sh
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"
. "$ROOT/scripts/source-fingerprint.sh"
LOCK_CONTEXT="$ROOT/scripts/lock_context.py"

# --fast skips unit/lint/harness/VM gates before VT9 takeover; on a clean commit it installs any
# kept build (reporting whether gated) or builds fresh and caches it for subsequent
# launches/restarts.
GATE=full
# ACCEPT_KNOWN_ADVISORIES=1 on make run or make run-fast arrives as
# --accept-known-advisories (scripts/account.mk), never through the
# environment: the person's explicit choice to build past a known security
# advisory. This launch hands it only to the builds it starts itself, never to
# the acceptance gate, which never builds past one.
ACCEPTING_KNOWN_ADVISORIES=no
# ACCEPT_UNREADABLE_AUDITS=1 arrives the same way as --accept-unreadable-audits:
# the choice to build with a crate only an audit set that could not be read
# might vouch for, handed on exactly as the advisory choice is.
ACCEPTING_UNREADABLE_AUDITS=no
# RESTART_DESKTOP=1 arrives as --restart-desktop: the choice to restart a
# SeedDesk desktop this terminal is not part of. The controller decides whether
# it is needed.
RESTART_DESKTOP_ARGUMENT=
while [ "$#" -gt 0 ]; do
    case "$1" in
        --fast) GATE=fast ;;
        --accept-known-advisories) ACCEPTING_KNOWN_ADVISORIES=yes ;;
        --accept-unreadable-audits) ACCEPTING_UNREADABLE_AUDITS=yes ;;
        --restart-desktop) RESTART_DESKTOP_ARGUMENT=--restart-desktop ;;
        *)
            echo "Unknown run.sh argument: $1. The supported entry points are make run and make run-fast." >&2
            exit 1
            ;;
    esac
    shift
done
unset ACCEPT_KNOWN_ADVISORIES SEEDDESK_ACCEPT_KNOWN_ADVISORIES
unset ACCEPT_UNREADABLE_AUDITS SEEDDESK_ACCEPT_UNREADABLE_AUDITS
# Default SEEDDESK_INVOKED_AS for scripts/cargo.sh dependency-refusal hints when unset; root setup's
# nested launch already sets it to reflect sudo make run[-fast].
if [ -z "${SEEDDESK_INVOKED_AS:-}" ]; then
    SEEDDESK_INVOKED_AS="make run"
    [ "$GATE" != fast ] || SEEDDESK_INVOKED_AS="make run-fast"
fi
export SEEDDESK_INVOKED_AS
ACCEPT_KNOWN_ADVISORIES_ASSIGNMENT=
ACCEPT_KNOWN_ADVISORIES_ARGUMENT=
if [ "$ACCEPTING_KNOWN_ADVISORIES" = yes ]; then
    ACCEPT_KNOWN_ADVISORIES_ASSIGNMENT=SEEDDESK_ACCEPT_KNOWN_ADVISORIES=1
    ACCEPT_KNOWN_ADVISORIES_ARGUMENT=--accept-known-advisories
fi
ACCEPT_UNREADABLE_AUDITS_ASSIGNMENT=
ACCEPT_UNREADABLE_AUDITS_ARGUMENT=
if [ "$ACCEPTING_UNREADABLE_AUDITS" = yes ]; then
    ACCEPT_UNREADABLE_AUDITS_ASSIGNMENT=SEEDDESK_ACCEPT_UNREADABLE_AUDITS=1
    ACCEPT_UNREADABLE_AUDITS_ARGUMENT=--accept-unreadable-audits
fi

# The root-work decision happens before a toolchain check or any build. The
# installed helper reads the same host authority as the receiving controller.
SUDO_STEP=no
if [ "$(id -u)" -eq 0 ]; then
    echo "Root setup uses sudo make run-fast; run this account launch without sudo." >&2
    exit 1
fi
RUN_USER=$(id -un)
USER_HOME=$(getent passwd "$RUN_USER" | cut -d: -f6)
USER_PATH="$USER_HOME/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
RUN_RESOURCE_CLASS=background
[ "$GATE" != fast ] || RUN_RESOURCE_CLASS=foreground
as_user() {
    env HOME="$USER_HOME" PATH="$USER_PATH" SEEDDESK_RESOURCE_CLASS="$RUN_RESOURCE_CLASS" "$@"
}
# sudo make run-fast and sudo make run both install the development claim,
# so both launches check it: a requirement change reaches every host through
# the same sudo make run-fast, before make check would refuse.
REQUIREMENTS_TIER=development
PREFLIGHT_MODE=run
[ "$GATE" != fast ] || PREFLIGHT_MODE=run-fast
root_work_status() {
    ROOT_STATUS_EXIT=0
    ROOT_STATUS=$(as_user /usr/bin/python3 -I -B ./scripts/root_work_status.py \
        --root "$ROOT" --tier "$REQUIREMENTS_TIER" --json --fresh) || ROOT_STATUS_EXIT=$?
    case "$ROOT_STATUS_EXIT" in
        0 | 3) ;;
        *)
            ROOT_STATUS_REPAIR=yes
            ROOT_STATUS_REASON=$(status_value reason 2>/dev/null) || ROOT_STATUS_REASON="The status helper could not finish. Run sudo make run-fast in the canonical checkout to repair it."
            case "$ROOT_STATUS_REASON" in
                *"sudo make run-fast"*) ;;
                *) ROOT_STATUS_REASON="${ROOT_STATUS_REASON%.}. Run sudo make run-fast in the canonical checkout to repair it." ;;
            esac
            ROOT_STATUS=$(/usr/bin/python3 -I -B -c 'import json,sys; print(json.dumps(dict(due=True,package_due=True,selected=False,reason=sys.argv[1])))' "$ROOT_STATUS_REASON")
            printf '%s\n' "$ROOT_STATUS_REASON" >&2
            [ "$SUDO_STEP" = yes ] || exit "$ROOT_STATUS_EXIT"
            ;;
    esac
}
status_value() {
    printf '%s\n' "$ROOT_STATUS" | /usr/bin/python3 -I -B -c \
        'import json,sys; d=json.loads(sys.stdin.read().splitlines()[-1]); v=d.get(sys.argv[1], False); print(int(v) if isinstance(v,bool) else v)' "$1"
}
root_work_status
ROOT_REASON=$(status_value reason)
ROOT_DUE=$(status_value due)
ROOT_PACKAGE_DUE=$(status_value package_due)
[ "${ROOT_STATUS_REPAIR:-no}" != yes ] || ROOT_PACKAGE_DUE=1
ROOT_ACCOUNT_SELECTED=$(status_value selected)
if [ "$SUDO_STEP" = no ] && { [ "$ROOT_DUE" -eq 1 ] || [ "$ROOT_ACCOUNT_SELECTED" -eq 0 ]; }; then
    printf '%s\n' "$ROOT_REASON" >&2
    exit 3
fi
if [ "$(status_value pending)" -eq 1 ] && [ "$ROOT_ACCOUNT_SELECTED" -eq 0 ] && [ "$ROOT_DUE" -eq 0 ]; then
    printf '%s\n' "$ROOT_REASON" >&2
    exit 3
fi
[ -z "$ROOT_REASON" ] || printf '%s\n' "$ROOT_REASON"
# Newly granted audio/render groups require a reboot to reach this session; check before building
# and exit 0 when missing so make does not follow the reboot notice with a failure line.
for DEVICE_GROUP in audio render; do
    case " $(id -Gn "$RUN_USER") " in *" $DEVICE_GROUP "*) ;; *) continue ;; esac
    case " $(id -Gn) " in
        *" $DEVICE_GROUP "*) ;;
        *)
            echo "SeedDesk's sound and render setup is complete and nothing is wrong; it only needs one reboot. Reboot, then run the same command again. Why: SeedDesk needs your account in the audio and render groups, and newly added groups take effect only after a reboot."
            exit 0
            ;;
    esac
done
echo "Preparing this checkout's runtime as $RUN_USER."
if [ "$ACCEPTING_KNOWN_ADVISORIES" = yes ]; then
    if [ "$GATE" = fast ]; then
        echo "ACCEPT_KNOWN_ADVISORIES=1: this launch builds SeedDesk even if a dependency has a known security advisory, at your own risk. Every such advisory is listed when the build meets it."
    else
        echo "ACCEPT_KNOWN_ADVISORIES=1: this launch builds its controller even if a dependency has a known security advisory, at your own risk. The acceptance gate of make run never builds past one, so with such an advisory it stops; make run-fast ACCEPT_KNOWN_ADVISORIES=1 builds without the gate."
    fi
fi
if [ "$ACCEPTING_UNREADABLE_AUDITS" = yes ]; then
    if [ "$GATE" = fast ]; then
        echo "ACCEPT_UNREADABLE_AUDITS=1: this launch builds SeedDesk even if only an audit list that cannot be read might vouch for a crate, at your own risk. Every such crate is listed when the build meets it."
    else
        echo "ACCEPT_UNREADABLE_AUDITS=1: this launch builds its controller even if only an audit list that cannot be read might vouch for a crate, at your own risk. The acceptance gate of make run never accepts such a crate, so with one it stops; make run-fast ACCEPT_UNREADABLE_AUDITS=1 builds without the gate."
    fi
fi
echo "Checking that this machine has the packages and toolchain this launch needs."
# The controller preflight below prints an unvalidated release's notice.
as_user /usr/bin/python3 -I -B ./scripts/host_requirements.py --root "$ROOT" check --tier "$REQUIREMENTS_TIER" --defer-release-notice --no-toolchain

echo "Checking the Rust toolchain and that this is the primary canonical checkout."
# An update can move rust-toolchain.toml's pin (release or targets). Installing
# the pinned toolchain into this account is what the repair would say, so do it rather than stop.
if ! as_user ./scripts/cargo.sh version >/dev/null 2>&1; then
    echo "Installing the Rust toolchain this checkout's rust-toolchain.toml pins, for $RUN_USER."
    as_user ./scripts/cargo.sh install-toolchain
fi
as_user ./scripts/cargo.sh version >/dev/null
# The same release, components and targets on every enabled gate runner server,
# whose jobs cannot install them. Servers already verified for this exact pin
# are not asked again, and no server problem stops a launch.
if [ -z "${SEEDDESK_MERGE_TOOLCHAIN_ROOT:-}${SEEDDESK_JOB_ID:-}" ]; then
    as_user /usr/bin/python3 -I -B ./scripts/rust_toolchain_hosts.py \
        --root "$ROOT" --pinned --cached --best-effort-servers ||
        echo "The gate runner servers' Rust toolchain could not be checked; the next launch tries again." >&2
fi

RUN_GIT_DIRECTORY=$(as_user git rev-parse --absolute-git-dir)
RUN_GIT_COMMON_DIRECTORY=$(as_user git rev-parse --path-format=absolute --git-common-dir)
if [ "$RUN_GIT_DIRECTORY" != "$RUN_GIT_COMMON_DIRECTORY" ]; then
    echo "make run must launch from SeedDesk's primary canonical checkout, never from a linked worktree." >&2
    exit 1
fi

# Hold one outer lock across the gate and binary install so the merge manager cannot land a newer
# commit between test-all releasing its lock and seeddeskctl copying binaries.
GIT_COMMON_DIRECTORY=$(as_user git rev-parse --git-common-dir)
case "$GIT_COMMON_DIRECTORY" in
    /*) ;;
    *) GIT_COMMON_DIRECTORY="$ROOT/$GIT_COMMON_DIRECTORY" ;;
esac
CANONICAL_LOCK_DIRECTORY="$GIT_COMMON_DIRECTORY/seeddesk"
as_user mkdir -p "$CANONICAL_LOCK_DIRECTORY"
CANONICAL_LOCK_PATH="$CANONICAL_LOCK_DIRECTORY/canonical-operation.lock"
CANONICAL_LOCK_PURPOSE=canonical_launch
as_user touch "$CANONICAL_LOCK_PATH"
exec 9<>"$CANONICAL_LOCK_PATH"
if python3 "$LOCK_CONTEXT" acquire-flock --fd 9 --purpose "$CANONICAL_LOCK_PURPOSE" --mode exclusive --nonblocking; then
    :
else
    LOCK_STATUS=$?
    if [ "$LOCK_STATUS" -ne 75 ]; then
        exit "$LOCK_STATUS"
    fi
    CANONICAL_LOCK_CONTEXT=$(python3 "$LOCK_CONTEXT" describe --path "$CANONICAL_LOCK_PATH" || true)
    echo "Waiting for the exclusive canonical operation lock; a running make build, make check, make test-all, merge-manager landing, or build of the flake hunt holds it, and launch continues automatically once it is released. Published acquisition context: ${CANONICAL_LOCK_CONTEXT:-unavailable}."
    python3 "$LOCK_CONTEXT" acquire-flock --fd 9 --purpose "$CANONICAL_LOCK_PURPOSE" --mode exclusive
fi
python3 "$LOCK_CONTEXT" clear-holders --path "$CANONICAL_LOCK_PATH"
python3 "$LOCK_CONTEXT" publish-exclusive \
    --fd 9 \
    --purpose "$CANONICAL_LOCK_PURPOSE" \
    --provenance fork_inherited_process_tree_origin \
    --pid "$$"
SOURCE_FINGERPRINT=$(as_user sh ./scripts/source-fingerprint.sh --print)

LAUNCH_CONTROLLER=
BOOTSTRAP_EXEC_DIRECTORY=
LAUNCH_ARTIFACT_DIRECTORY=
ARTIFACT_HANDOFF_PID=
# What this launch asked of the running Mutator for its working chats, and
# whether the session has been handed to the controller; both are set just
# before the handover at the end.
MUTATOR_COMMAND_LINE_CLIENT="$GIT_COMMON_DIRECTORY/seeddesk/mutator-cli"
LAUNCH_RESTART_REQUEST=
LAUNCH_HANDED_OVER=
withdraw_launch_restart() {
    [ -n "$LAUNCH_RESTART_REQUEST" ] || return 0
    as_user "$MUTATOR_COMMAND_LINE_CLIENT" --seeddesk-mutator-launch-restart withdraw \
        "$LAUNCH_RESTART_REQUEST" || true
    LAUNCH_RESTART_REQUEST=
}
cleanup_bootstrap() {
    if [ -n "$ARTIFACT_HANDOFF_PID" ]; then
        kill "$ARTIFACT_HANDOFF_PID" >/dev/null 2>&1 || true
        wait "$ARTIFACT_HANDOFF_PID" >/dev/null 2>&1 || true
        ARTIFACT_HANDOFF_PID=
    fi
    case "$LAUNCH_ARTIFACT_DIRECTORY" in
        /tmp/seeddesk-launch-artifacts.*) rm -rf -- "$LAUNCH_ARTIFACT_DIRECTORY" ;;
        '') ;;
        *) echo "Refusing to clean unexpected launch artifact path $LAUNCH_ARTIFACT_DIRECTORY" >&2 ;;
    esac
    case "$BOOTSTRAP_EXEC_DIRECTORY" in
        /tmp/seeddesk-controller-exec.*) rm -rf -- "$BOOTSTRAP_EXEC_DIRECTORY" ;;
        '') ;;
        *) echo "Refusing to clean unexpected bootstrap executable path $BOOTSTRAP_EXEC_DIRECTORY" >&2 ;;
    esac
    # Only withdraw the Mutator restart request on cleanup before handover; after handover,
    # session-teardown signals hit this terminal and only settle_launch_restart decides withdrawal.
    [ -n "$LAUNCH_HANDED_OVER" ] || withdraw_launch_restart
}
trap cleanup_bootstrap EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

# Under the canonical lock, run-fast reuses a clean commit's kept build (gated or ungated;
# Markdown-only landings retain the prior runtime); any refusal prints the resolver's error before
# falling back so store defects aren't hidden as slow builds.
RETAINED_LAUNCH_DIRECTORY=
RETAINED_LAUNCH_KIND=
if [ "$GATE" = fast ]; then
    FAST_HEAD=$(as_user git rev-parse --verify 'HEAD^{commit}')
    if [ -n "$(as_user git status --porcelain --untracked-files=normal)" ]; then
        echo "run-fast: the checkout has uncommitted changes, so no kept build can match it; building fresh artifacts."
    else
        RETAINED_CANDIDATE="$GIT_COMMON_DIRECTORY/seeddesk/canonical-builds/$FAST_HEAD"
        if [ -f "$RETAINED_CANDIDATE/seeddesk-merge-manager" ] && [ -x "$RETAINED_CANDIDATE/seeddesk-merge-manager" ]; then
            echo "run-fast: checking the build kept for exact commit $FAST_HEAD."
            RESOLVER_REPORT=$(mktemp /tmp/seeddesk-run-fast-resolution.XXXXXX)
            if RETAINED_LAUNCH_KIND=$(as_user env SEEDDESK_CANONICAL_OPERATION_LOCK_HELD=1 \
                "$RETAINED_CANDIDATE/seeddesk-merge-manager" \
                --repo "$ROOT" \
                resolve-canonical-build \
                --expected-head "$FAST_HEAD" 2>"$RESOLVER_REPORT"); then
                cat -- "$RESOLVER_REPORT"
                RETAINED_LAUNCH_DIRECTORY="$RETAINED_CANDIDATE"
            else
                RETAINED_LAUNCH_KIND=
                echo "run-fast: the build kept for $FAST_HEAD cannot be installed, because:" >&2
                sed 's/^/    /' -- "$RESOLVER_REPORT" >&2
                echo "run-fast: no launch repairs a kept build, so this one is building fresh artifacts for $FAST_HEAD instead: every component a gate already built for this commit's inputs is taken from the runtime component store, and only the rest compiles, which on a cold build can take a long time."
            fi
            rm -f -- "$RESOLVER_REPORT"
        else
            echo "run-fast: no build is kept for this commit; building fresh artifacts, taking every component a gate already built for this commit's inputs from the runtime component store."
        fi
    fi
fi

# What the launch says about the bytes it installs, in the words each kind
# deserves. Only a gated build was tested; saying so of one that was merely
# built for the commit would be the launch telling the person a gate ran.
case "$RETAINED_LAUNCH_KIND" in
    gated) RETAINED_LAUNCH_DESCRIPTION="the release output its gate accepted" ;;
    ungated) RETAINED_LAUNCH_DESCRIPTION="the build kept for it, which no gate accepted" ;;
    '') RETAINED_LAUNCH_DESCRIPTION= ;;
    *)
        echo "The retained build store reported an unknown kind of build." >&2
        exit 1
        ;;
esac

# The identity every artifact this launch installs must answer with.
if [ -n "$RETAINED_LAUNCH_DIRECTORY" ]; then
    # A documentation-only landing advances the accepted source commit but
    # deliberately keeps the preceding runtime. Ask the already validated
    # retained binary for the identity embedded in every retained artifact.
    EXPECTED_BUILD_ID=$(as_user "$RETAINED_LAUNCH_DIRECTORY/seeddesk-merge-manager" --seeddesk-build-id)
    if [ -z "$EXPECTED_BUILD_ID" ]; then
        echo "The retained merge manager returned an empty build identity." >&2
        exit 1
    fi
else
    EXPECTED_BUILD_ID=$(as_user git rev-parse --verify HEAD)
    if [ -n "$(as_user git status --porcelain --untracked-files=normal)" ]; then
        EXPECTED_BUILD_ID="$EXPECTED_BUILD_ID-dirty"
    fi
fi

# Always overwrite with this checkout's controller and run root only from a root-owned copy (never
# user-owned target/proof dirs); copy and preflight before the gate so contract failures reject
# immediately.
if [ -n "$RETAINED_LAUNCH_DIRECTORY" ]; then
    echo "Taking this launch's controller from $RETAINED_LAUNCH_DESCRIPTION."
    LAUNCH_CONTROLLER_SOURCE="$RETAINED_LAUNCH_DIRECTORY/seeddeskctl"
else
    echo "Building the privileged controller (seeddeskctl) that carries out this launch."
    echo "The locked-dependency precheck runs before its compilation."
    as_user env $ACCEPT_KNOWN_ADVISORIES_ASSIGNMENT $ACCEPT_UNREADABLE_AUDITS_ASSIGNMENT ./scripts/cargo.sh --build-id "$EXPECTED_BUILD_ID" build --release --locked --no-default-features --bin seeddeskctl
    LAUNCH_CONTROLLER_SOURCE="$ROOT/target/release/seeddeskctl"
fi
if [ ! -f "$LAUNCH_CONTROLLER_SOURCE" ] || [ -L "$LAUNCH_CONTROLLER_SOURCE" ]; then
    echo "The launch controller $LAUNCH_CONTROLLER_SOURCE is not a real regular file." >&2
    exit 1
fi
BOOTSTRAP_EXEC_DIRECTORY=$(mktemp -d /tmp/seeddesk-controller-exec.XXXXXX)
chmod 0711 "$BOOTSTRAP_EXEC_DIRECTORY"
/usr/bin/install -m 0555 -- \
    "$LAUNCH_CONTROLLER_SOURCE" "$BOOTSTRAP_EXEC_DIRECTORY/seeddeskctl"
LAUNCH_CONTROLLER="$BOOTSTRAP_EXEC_DIRECTORY/seeddeskctl"
if [ -z "$("$LAUNCH_CONTROLLER" --seeddesk-controller-api-version)" ]; then
    echo "This launch's controller returned an empty compatibility token." >&2
    exit 1
fi
# The kernel's caller session and the running service decide the route, not
# inherited XDG variables. The original parallel-desktop launch is unchanged.
LAUNCH_HEAD=$(as_user git rev-parse --verify 'HEAD^{commit}')
COMMIT_SUBJECT=$(as_user git show -s --format=%s "$LAUNCH_HEAD" 2>/dev/null || true)
LAUNCH_CONTEXT=$("$LAUNCH_CONTROLLER" launch-context --project-root "$ROOT" $RESTART_DESKTOP_ARGUMENT)
ACCOUNT_RESTART=no
RESTART_CONSEQUENCE=
RUNTIME_RETENTION_ARGUMENT=
case "$LAUNCH_CONTEXT" in
    console) ;;
    account-restart | account-restart-from-outside)
        ACCOUNT_RESTART=yes
        PREFLIGHT_MODE=run-restart
        [ "$GATE" != fast ] || PREFLIGHT_MODE=run-fast-restart
        RUNTIME_RETENTION_ARGUMENT=--require-retention
        if [ "$LAUNCH_CONTEXT" = account-restart ]; then
            RESTART_CONSEQUENCE="this terminal will close"
            echo "This command will restart the registered account broker inside its login and preserve its lock state."
        else
            RESTART_CONSEQUENCE="the programs open there will close, this terminal stays open"
            echo "RESTART_DESKTOP=1: this command will restart the SeedDesk desktop on this computer's screen, which closes the programs open there. It preserves the lock state, and this terminal stays open."
        fi
        ;;
    *) echo "The controller returned an unknown launch route; nothing was replaced." >&2; exit 1 ;;
esac
echo "Checking this host's runtime software contract with this launch's controller preflight."
"$LAUNCH_CONTROLLER" preflight "$PREFLIGHT_MODE" --project-root "$ROOT"

LAUNCH_COMPOSITOR="$ROOT/target/release/seeddesk"
LAUNCH_CONTROLLER_ARTIFACT="$ROOT/target/release/seeddeskctl"
LAUNCH_DESKTOP="$ROOT/target/release/seeddesk-desktop"
LAUNCH_RENDERER="$ROOT/target/release/seeddesk-renderer"
LAUNCH_X_SERVER="$ROOT/target/release/Xwayland"
if [ -n "$RETAINED_LAUNCH_DIRECTORY" ]; then
    echo "run-fast: installing $RETAINED_LAUNCH_DESCRIPTION for this exact commit. Nothing is rebuilt, and no acceptance layer reruns before it takes over VT9."
    LAUNCH_COMPOSITOR="$RETAINED_LAUNCH_DIRECTORY/seeddesk"
    LAUNCH_CONTROLLER_ARTIFACT="$RETAINED_LAUNCH_DIRECTORY/seeddeskctl"
    LAUNCH_DESKTOP="$RETAINED_LAUNCH_DIRECTORY/seeddesk-desktop"
    LAUNCH_RENDERER="$RETAINED_LAUNCH_DIRECTORY/seeddesk-renderer"
    LAUNCH_X_SERVER="$RETAINED_LAUNCH_DIRECTORY/Xwayland"
elif [ "$GATE" = fast ]; then
    echo "run-fast: skipping the acceptance gate. No unit, lint, or VM layer validates these artifacts before they take over VT9."
    # Call scripts/canonical-runtime.sh just like Mutator's Restart SeedDesk so launch and restart
    # never install different runtimes for a commit and clean commits cache in the canonical store.
    as_user env SEEDDESK_CANONICAL_OPERATION_LOCK_HELD=1 \
        sh ./scripts/canonical-runtime.sh --build-id "$EXPECTED_BUILD_ID" $RUNTIME_RETENTION_ARGUMENT \
        $ACCEPT_KNOWN_ADVISORIES_ARGUMENT $ACCEPT_UNREADABLE_AUDITS_ARGUMENT
else
    # The VM harness runs as the desktop UID and is intentionally capable of
    # executing arbitrary guest orchestration. Snapshot every executable in
    # the release output first in a root-owned directory, then make the harness
    # test those exact read-only bytes and retain them for later installation.
    echo "Starting the complete acceptance gate; nothing reaches VT9 before it passes."
    echo "It builds the release binaries, freezes the exact bytes this launch installs, and runs every unit, lint, harness, and VM layer against them."
    LAUNCH_ARTIFACT_DIRECTORY=$(mktemp -d /tmp/seeddesk-launch-artifacts.XXXXXX)
    ARTIFACT_QUARANTINE="$LAUNCH_ARTIFACT_DIRECTORY/release"
    mkdir "$ARTIFACT_QUARANTINE"
    # Keep parent dir 0711 (traverse-only) so its random name stays secret, while quarantine is 0755
    # so the unprivileged gate can glob generation apps; artifacts are 0555 root-owned copies so
    # validated bytes cannot be altered.
    chmod 0711 "$LAUNCH_ARTIFACT_DIRECTORY"
    chmod 0755 "$ARTIFACT_QUARANTINE"
    ARTIFACT_HANDOFF_SOCKET="@seeddesk-launch-$(tr -d '\n-' </proc/sys/kernel/random/uuid)"
    ARTIFACT_HANDOFF_CREDENTIAL=$(tr -d '\n-' </proc/sys/kernel/random/uuid)
    # The server says it listens on a FIFO, whose read also ends the moment
    # the server ends without saying so.
    ARTIFACT_HANDOFF_READY="$LAUNCH_ARTIFACT_DIRECTORY/ready"
    mkfifo -m 0600 "$ARTIFACT_HANDOFF_READY"
    INVOKING_UID=$(id -u "$RUN_USER")
    SEEDDESK_ARTIFACT_HANDOFF_SERVER_CREDENTIAL="$ARTIFACT_HANDOFF_CREDENTIAL" \
    python3 ./scripts/artifact-handoff.py server \
        --socket "$ARTIFACT_HANDOFF_SOCKET" \
        --credential-environment \
        --expected-uid "$INVOKING_UID" \
        --source-directory "$ROOT/target/release" \
        --destination-directory "$ARTIFACT_QUARANTINE" \
        --ready-fd 3 3>"$ARTIFACT_HANDOFF_READY" &
    ARTIFACT_HANDOFF_PID=$!
    handoff_ready=
    IFS= read -r handoff_ready <"$ARTIFACT_HANDOFF_READY" || true
    if [ "$handoff_ready" != ready ]; then
        wait "$ARTIFACT_HANDOFF_PID"
        echo "The protected launch artifact handoff exited before becoming ready." >&2
        exit 1
    fi
    as_user env \
        SEEDDESK_CANONICAL_OPERATION_LOCK_HELD=1 \
        SEEDDESK_ARTIFACT_HANDOFF_SOCKET="$ARTIFACT_HANDOFF_SOCKET" \
        SEEDDESK_ARTIFACT_HANDOFF_CREDENTIAL="$ARTIFACT_HANDOFF_CREDENTIAL" \
        SEEDDESK_ARTIFACT_QUARANTINE="$ARTIFACT_QUARANTINE" \
        ./scripts/test-all.sh
    wait "$ARTIFACT_HANDOFF_PID"
    ARTIFACT_HANDOFF_PID=
    LAUNCH_COMPOSITOR="$ARTIFACT_QUARANTINE/seeddesk"
    LAUNCH_CONTROLLER_ARTIFACT="$ARTIFACT_QUARANTINE/seeddeskctl"
    LAUNCH_DESKTOP="$ARTIFACT_QUARANTINE/seeddesk-desktop"
    LAUNCH_RENDERER="$ARTIFACT_QUARANTINE/seeddesk-renderer"
    # The gate built the X server beside the release binaries, so the frozen
    # snapshot holds the exact bytes every VM layer just hosted X11
    # applications on.
    LAUNCH_X_SERVER="$ARTIFACT_QUARANTINE/Xwayland"
fi

if [ ! -f "$LAUNCH_X_SERVER" ] || [ ! -x "$LAUNCH_X_SERVER" ]; then
    echo "SeedDesk's own X server is missing from $LAUNCH_X_SERVER; X11 applications cannot be hosted without it and this launch installs no substitute." >&2
    exit 1
fi

if [ "$(as_user sh ./scripts/source-fingerprint.sh --print)" != "$SOURCE_FINGERPRINT" ]; then
    echo "The canonical checkout changed while the launch gate was running; refusing to install artifacts from a mixed source state." >&2
    exit 1
fi

# Retain the root-owned quarantine output for pristine Mutator chats before teardown (bootstrapping
# proof retention on upgrade); dirty or --fast launches are excluded because they are not accepted
# clean commits.
if [ "$GATE" = full ]; then
    CANONICAL_HEAD=$(as_user git rev-parse --verify 'HEAD^{commit}')
    CANONICAL_STATUS=$(as_user git status --porcelain=v1 --untracked-files=all)
    if [ -z "$CANONICAL_STATUS" ]; then
        as_user env SEEDDESK_CANONICAL_OPERATION_LOCK_HELD=1 \
            "$ARTIFACT_QUARANTINE/seeddesk-merge-manager" \
            --repo "$ROOT" \
            retain-canonical-build \
            --expected-head "$CANONICAL_HEAD" \
            --release-directory "$ARTIFACT_QUARANTINE"
        if [ "$(as_user sh ./scripts/source-fingerprint.sh --print)" != "$SOURCE_FINGERPRINT" ]; then
            echo "The canonical checkout changed while its launch build was retained; refusing to install artifacts from a mixed source state." >&2
            exit 1
        fi
    else
        echo "Canonical source is not a clean commit; its launch generation cannot seed pristine Mutator chats."
    fi
fi

# Ask a running Mutator via mutator-cli to persist working chats before session replacement; exit 3
# (no window/timeout) leaves nothing to withdraw, while other errors keep LAUNCH_RESTART_REQUEST for
# withdrawal.
if [ "$ACCOUNT_RESTART" = yes ] || systemctl is-active --quiet seeddesk.service; then
    if [ -x "$MUTATOR_COMMAND_LINE_CLIENT" ]; then
        echo "Asking the Mutator to continue its working chats once SeedDesk is back."
        LAUNCH_RESTART_REQUEST=$(tr -d '\n-' </proc/sys/kernel/random/uuid)
        ARM_STATUS=0
        as_user "$MUTATOR_COMMAND_LINE_CLIENT" --seeddesk-mutator-launch-restart arm \
            "$LAUNCH_RESTART_REQUEST" || ARM_STATUS=$?
        case "$ARM_STATUS" in
            0) ;;
            3) LAUNCH_RESTART_REQUEST= ;;
            *) echo "The running Mutator could not be asked, so chats working now will not continue by themselves after the restart." ;;
        esac
    fi
fi

# Withdraw the Mutator restart request only on non-zero, non-signal exits (1..127), meaning launch
# returned or failed without replacing the session; signals (>=128) may mean the session tore down
# around this terminal.
settle_launch_restart() {
    if [ "$1" -gt 0 ] && [ "$1" -lt 128 ]; then
        withdraw_launch_restart
    fi
}

# Account Restart reacquires the canonical lock and rechecks this exact commit.
# Explicitly unlock the inherited open-file description before handing over:
# closing this shell's copy alone leaves locks held by forked descendants.
if [ "$ACCOUNT_RESTART" = yes ]; then
    echo "Preparation passed. Restarting the registered account broker; $RESTART_CONSEQUENCE, and the account worker will finish the replacement or restore the previous runtime."
    python3 "$LOCK_CONTEXT" release-flock --fd 9
    exec 9>&-
    LAUNCH_HANDED_OVER=1
    RESTART_STATUS=0
    "$LAUNCH_CONTROLLER" account-restart --project-root "$ROOT" --expected-head "$LAUNCH_HEAD" || RESTART_STATUS=$?
    settle_launch_restart "$RESTART_STATUS"
    exit "$RESTART_STATUS"
fi

# Long acceptance tests may have changed physical session state. The controller
# revalidates the exact parallel graphical session selected by preflight before
# it stops the old SeedDesk service or hands the configured target VT over.
echo "Installing the requested runtime, verifying that VT9 is free, and starting the SeedDesk session there."
set -- "$LAUNCH_CONTROLLER" launch \
    --compositor "$LAUNCH_COMPOSITOR" \
    --controller "$LAUNCH_CONTROLLER_ARTIFACT" \
    --desktop "$LAUNCH_DESKTOP" \
    --renderer "$LAUNCH_RENDERER" \
    --xwayland "$LAUNCH_X_SERVER" \
    --project-root "$ROOT" \
    --expected-build-id "$EXPECTED_BUILD_ID" \
    --source-head-oid "$LAUNCH_HEAD" \
    --commit-subject="$COMMIT_SUBJECT"
RUNTIME_APPLICATIONS=$(as_user /usr/bin/python3 -B "$ROOT/scripts/runtime_snapshots.py" applications "$(dirname -- "$LAUNCH_DESKTOP")")
for APPLICATION in "$(dirname -- "$LAUNCH_DESKTOP")"/seeddesk-*; do
    [ -f "$APPLICATION" ] && [ -x "$APPLICATION" ] || continue
    case " $RUNTIME_APPLICATIONS " in
        *" ${APPLICATION##*/} "*) ;;
        *) continue ;;
    esac
    ARTIFACT=${APPLICATION##*/seeddesk-}
    set -- "$@" --application "$ARTIFACT=$APPLICATION"
done
LAUNCH_HANDED_OVER=1
LAUNCH_STATUS=0
"$@" || LAUNCH_STATUS=$?
settle_launch_restart "$LAUNCH_STATUS"
exit "$LAUNCH_STATUS"
