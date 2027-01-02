"""
Exercise the real Makefile and shell coordinators over recording stand-ins for compilation,
validation, and storage (no desktop installed/run).
The canonical-build Rust tests cover the real gated/ungated store readers.
"""

from __future__ import annotations

from gate_script_fixture import copy_gate_scripts
from pool_host_stand_in import REQUESTER_REACHED, fixture_run, unadmitted_environment
from repo_test_support import (
    ROOT,
    add_worktree,
    commit_all,
    git,
    init_git_repo,
    read_jsonl,
    temp_dir,
    write_file,
    write_host_repositories,
    write_json,
    write_script,
)

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest
from unittest import mock

import sdscheduler_client


def _jsonl_script(leaf: str, expression: str, *, before: str = "", after: str = "") -> str:
    return (
        "import json, os, sys\nfrom pathlib import Path\n"
        f"{before}"
        'target = Path.cwd() / "target"\ntarget.mkdir(exist_ok=True)\n'
        f'with (target / {leaf!r}).open("a") as output:\n'
        f'    output.write(json.dumps({expression}) + "\\n")\n'
        f"{after}"
    )


class MakeFixture(unittest.TestCase):

    _template_dir: tempfile.TemporaryDirectory[str] | None = None
    _template_root: Path | None = None
    _template_head: str | None = None

    @staticmethod
    def _base_env(root: Path) -> dict[str, str]:
        return {
            "PATH": f"{root / 'bin'}:/usr/bin:/bin",
            "HOME": str(root), "LANG": "C.UTF-8",
            "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null",
        }

    @classmethod
    def _ensure_template(cls) -> tuple[Path, str]:
        if (MakeFixture._template_root is not None
                and MakeFixture._template_head is not None
                and MakeFixture._template_root.is_dir()):
            return MakeFixture._template_root, MakeFixture._template_head
        temporary = tempfile.TemporaryDirectory()
        root = Path(temporary.name) / "repository"
        (root / "scripts").mkdir(parents=True)
        shutil.copy2(ROOT / "Makefile", root / "Makefile")
        shutil.copy2(ROOT / "scripts/account.mk", root / "scripts/account.mk")
        copy_gate_scripts(
            root, "build.sh", "check.sh", "canonical-runtime.sh", "focused.sh",
            stand_ins=("cargo.sh", "test-all.sh", "source-fingerprint.sh", "build-timing.sh",
                       "app_catalog.py", "xwayland_server.py", "lock_context.py",
                       "gate_readiness.py", "flake_gate.py", "runtime_components.py", "maintenance_controller.py",
                       "sdscheduler-ensure.sh", "sdscheduler_client.py"),
        )
        write_file(root / ".gitignore", "target/\n")
        write_script(root / "bin/id", "#!/bin/sh\necho 1000\n")
        # What keeps the fixture's goals off every pool: its wrapper, its gate and its
        # requester, written below.
        recorder = _jsonl_script("commands.jsonl", "[Path(sys.argv[0]).name, *sys.argv[1:]]")
        write_file(root / "scripts/record.py", recorder)
        write_script(root / "scripts/sdscheduler-ensure.sh", '''#!/bin/sh
set -eu
python3 scripts/record.py sdscheduler-ensure "$@"
printf '%s\\n' "$PWD/scripts/no-sdscheduler-executable"
''')
        # The requester records the runtime build it is asked for and builds the
        # stand-in runtime; asked for anything else, it stays the tripwire.
        write_file(root / "scripts/sdscheduler_client.py", _jsonl_script(
            "commands.jsonl",
            '["sdscheduler_client.py", *sys.argv[1:]]',
            before=(
                'if __name__ != "__main__" or sys.argv[1:2] != ["build-runtime"]:\n'
                f"    raise SystemExit({REQUESTER_REACHED!r})\n"
                "import shutil\n"
            ),
            after=(
                'if os.environ.get("FIXTURE_CARGO_STATUS", "0") != "0":\n'
                '    sys.exit(int(os.environ["FIXTURE_CARGO_STATUS"]))\n'
                '(target / "release").mkdir(exist_ok=True)\n'
                'shutil.copy2("scripts/manager", target / "release/seeddesk-merge-manager")\n'
            ),
        ))
        for helper in ("app_catalog.py", "xwayland_server.py", "lock_context.py", "gate_readiness.py",
                       "range_offer.py", "maintenance_controller.py"):
            write_file(root / "scripts" / helper, recorder)
        write_file(root / "scripts/flake_gate.py",
                   recorder + 'sys.exit(int(os.environ.get("FIXTURE_FLAKE_STATUS", "0")))\n')
        # Asked for one component job's outputs; keeps none unless told to,
        # and records the store it was pointed at. Placing the runtime data
        # succeeds unless told otherwise.
        write_file(root / "scripts/runtime_components.py", _jsonl_script(
            "commands.jsonl",
            '[Path(sys.argv[0]).name, *sys.argv[1:], os.environ.get("SEEDDESK_COMPONENT_STORE")]',
            after=(
                'if sys.argv[1:] == ["stage-assets"]:\n'
                '    sys.exit(int(os.environ.get("FIXTURE_STAGE_STATUS", "0")))\n'
                'sys.exit(int(os.environ.get("FIXTURE_REUSE_STATUS", "1")))\n'
            ),
        ))
        write_script(root / "scripts/cargo.sh", '''#!/bin/sh
set -eu
python3 scripts/record.py "$@"
if [ "${FIXTURE_CARGO_STATUS:-0}" != 0 ]; then exit "$FIXTURE_CARGO_STATUS"; fi
mkdir -p target/release
cp scripts/manager target/release/seeddesk-merge-manager
''')
        write_script(root / "scripts/manager", '''#!/bin/sh
set -eu
python3 scripts/record.py "$@"
test "$3" = retain-canonical-build
test "$8" = --ungated
if [ "${FIXTURE_RETENTION_STATUS:-0}" != 0 ]; then exit "$FIXTURE_RETENTION_STATUS"; fi
echo ungated >target/retained-kind  # atomic-write: exempt the test reads it after make returned
''')
        write_script(root / "scripts/test-all.sh", '''#!/bin/sh
python3 scripts/record.py gate "$@"
exit "${FIXTURE_GATE_STATUS:-0}"
''')
        write_file(root / "scripts/source-fingerprint.sh",
                   "seeddesk_source_fingerprint() { echo fixture-source; }\n")
        write_file(root / "scripts/build-timing.sh", "build_timing() { :; }\n")
        write_script(root / "scripts/client", '''#!/bin/sh
python3 scripts/record.py "$@"
exit 23
''')
        head = init_git_repo(
            root, branch=None, user_name="Fixture", user_email="fixture@example.invalid",
            commit_message="fixture", env=cls._base_env(root),
        )
        assert head is not None
        MakeFixture._template_dir = temporary
        MakeFixture._template_root = root
        MakeFixture._template_head = head
        return root, head

    def setUp(self) -> None:
        template_root, template_head = self._ensure_template()
        self.base = temp_dir(self)
        self.root = self.base / "repository"
        shutil.copytree(template_root, self.root)
        self.requester = self.root / "scripts/sdscheduler_client.py"
        self.stand_ins = (self.root / "scripts/cargo.sh", self.root / "scripts/test-all.sh", self.requester)
        self.environment = self._base_env(self.root)
        self.head = template_head

    def write(self, name: str, content: str, *, executable: bool = False) -> Path:
        return write_file(self.root / name, content, executable=executable)

    def git(self, *arguments: str) -> str:
        # No time limit: git ends by itself, and a written limit fails the test by the machine's load alone
        # (`git add .` takes longer than 30 s on a loaded machine). A git that hangs keeps the job, which its gate
        # reports as a job that uses no processor time.
        return git(self.root, *arguments, env=self.environment)

    def commit(self, message: str) -> str:
        return commit_all(self.root, message, allow_empty=False, env=self.environment)

    def rev_parse(self, rev: str = "HEAD") -> str:
        return self.git("rev-parse", rev)

    def enter(self, root: Path, stand_ins: tuple[Path, ...]) -> None:
        self.root, self.stand_ins = root, stand_ins
        self.environment["PATH"] = f"{root / 'bin'}:/usr/bin:/bin"

    def enter_worktree(self, name: str, *, branch: str | None = None, start_point: str | None = None,
                       detach: bool = False) -> Path:
        linked = add_worktree(
            self.root, self.base / name, branch=branch, start_point=start_point,
            detach=detach, env=self.environment,
        )
        self.enter(linked, tuple(linked / path.relative_to(self.root) for path in self.stand_ins))
        return linked

    def reset_target(self) -> None:
        shutil.rmtree(self.root / "target", ignore_errors=True)

    def make(self, *arguments: str, admitted: bool = False, clean: bool = False,
             expect_ok: bool | None = None, **environment: str) -> subprocess.CompletedProcess[str]:
        if clean:
            self.reset_target()
        # Unadmitted on purpose unless `admitted=True`, behind the fixture's stand-ins for everything its goals would
        # ask a pool through.
        options = {} if admitted else {"unadmitted_through": self.stand_ins}
        result = fixture_run(["make", "--no-print-directory", *arguments], cwd=self.root,
                             env={**self.environment, **environment}, capture_output=True,
                             text=True, **options)
        # A goal that reached the stand-in requester fails, but never as the failure a test expects.
        self.assertNotIn(REQUESTER_REACHED, result.stdout + result.stderr)
        if expect_ok is True:
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        elif expect_ok is False:
            self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        return result

    def run_script(self, *command: str, clean: bool = False, **environment: str) -> subprocess.CompletedProcess[str]:
        if clean:
            self.reset_target()
        return fixture_run(list(command), cwd=self.root, env={**self.environment, **environment},
                           capture_output=True, text=True, unadmitted_through=self.stand_ins)

    def records(self) -> list[list[str]]:
        return read_jsonl(self.root / "target/commands.jsonl", missing_ok=True)

    def runtime_builds(self) -> list[list[str]]:
        """
        Parse recorded stand-in requester args with the real client CLI parser.
        This prevents scripts/canonical-runtime.sh from drifting to flags sdscheduler_client no
        longer accepts.
        """
        builds = [r[1:] for r in self.records() if r[0] == "sdscheduler_client.py"]
        for arguments in builds:
            try:
                parsed = sdscheduler_client.build_parser().parse_args(arguments)
            except SystemExit:
                self.fail(f"the real scheduler client refuses the runtime build request {arguments}")
            self.assertEqual(parsed.subcommand, "build-runtime", arguments)
        return builds


def setUpModule() -> None:
    MakeFixture._ensure_template()


def tearDownModule() -> None:
    if MakeFixture._template_dir is not None:
        MakeFixture._template_dir.cleanup()
        MakeFixture._template_dir = None
        MakeFixture._template_root = None
        MakeFixture._template_head = None


class MakeCommandTests(MakeFixture):
    def test_logs_resolves_the_account_controller(self) -> None:
        # Exercise the real Make recipe over the account resolver's reply.
        # No root record, real runtime or journal follower is touched.
        self.write("scripts/seeddesk_locations.py", """import os
class RuntimeLocations:
    @classmethod
    def for_uid(cls, uid):
        assert uid == os.geteuid()
        return cls('account')
    def __init__(self, mode): self.mode=mode
    def resolve(self, name):
        assert name == 'TRUSTED_CONTROLLER_PATH'
        return os.environ['FIXTURE_ROOT']+'/bin/'+self.mode+'-controller'
""")
        self.write('bin/account-controller', '#!/bin/sh\nprintf "account:%s\\n" "$*"\n', executable=True)
        answer = self.make('logs', expect_ok=True, FIXTURE_ROOT=str(self.root))
        self.assertEqual(answer.stdout.strip(), 'account:logs')

    def test_sudo_entry_never_parses_account_recipes(self) -> None:
        # Change only the UID observation in the scratch entry. No real sudo,
        # installation or desktop command runs; both branches run as this test.
        entry = (ROOT / "Makefile").read_text().replace("$(shell /usr/bin/id -u)", "0")
        self.write("Makefile", entry)
        self.write("scripts/account.mk", "$(error Root parsed the account recipes)\n")
        # The copied gate scripts' closure may already hold privileged data
        # under root/.
        (self.root / "root").mkdir(exist_ok=True)
        shutil.copy2(ROOT / "root/Makefile", self.root / "root/Makefile")
        self.write("root/setup.sh", '#!/bin/sh\nprintf "root setup"; printf " <%s>" "$@"; printf "\\n"\n')
        for goals, arguments in (((), "--development"), (("run",), "--development"),
                                  (("run-fast",), "--fast")):
            with self.subTest(goals=goals):
                answer = self.make(*goals, "ARGS=--report-reboot", expect_ok=True)
                self.assertEqual(answer.stdout.strip(), f"root setup <{arguments}> <--report-reboot>")
        answer = self.make("check", expect_ok=False)
        self.assertIn("without sudo", answer.stderr)
        self.assertNotIn("Root parsed", answer.stderr)
        self.write("root/setup.sh", "#!/bin/sh\nexit 41\n")
        answer = self.make("run-fast", expect_ok=False)
        self.assertIn("Error 41", answer.stderr)

    def test_build_compiles_complete_runtime_and_retains_only_ungated(self) -> None:
        self.make("build", expect_ok=True)
        records = self.records()
        non_lock = [r for r in records if r[0] != "lock_context.py"]
        self.assertEqual(non_lock[0], ["record.py", "sdscheduler-ensure", "--repo", str(self.root)])
        self.assertEqual(non_lock[1], ["sdscheduler_client.py", "build-runtime", "--root", str(self.root)])
        self.assertEqual(self.runtime_builds(), [["build-runtime", "--root", str(self.root)]])
        self.assertEqual(non_lock[-2], ["maintenance_controller.py", "--root", str(self.root), "prepare"])
        self.assertEqual(non_lock[-1], ["record.py", "--repo", str(self.root),
                         "retain-canonical-build", "--expected-head", self.head,
                         "--release-directory", str(self.root / "target/release"), "--ungated"])
        self.assertEqual((self.root / "target/retained-kind").read_text(), "ungated\n")
        self.assertFalse(any("gate" in r or "stage" in r or "test-all" in r for r in records))

    def test_a_runtime_build_past_a_known_advisory_asks_for_exactly_that(self) -> None:
        # run-fast's ACCEPT_KNOWN_ADVISORIES=1 reaches the runtime build as an
        # argument, and from there SDScheduler's request and the setup
        # controller's build; make build never asks for it.
        result = self.run_script("sh", "./scripts/canonical-runtime.sh", "--accept-known-advisories",
                                 SEEDDESK_ACCEPT_KNOWN_ADVISORIES="1")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.runtime_builds(), [["build-runtime", "--root", str(self.root),
                                                  "--accept-known-advisories"]])
        self.assertIn(["maintenance_controller.py", "--root", str(self.root), "prepare",
                       "--accept-known-advisories"], self.records())
        self.make("build", clean=True, expect_ok=True)
        self.assertFalse(any("--accept-known-advisories" in record for record in self.records()))

    def test_dirty_build_derives_identity_and_keeps_no_commit_record(self) -> None:
        self.write("uncommitted", "change")
        self.make("build", expect_ok=True)
        self.assertEqual(self.runtime_builds(), [["build-runtime", "--root", str(self.root), "--dirty"]])
        self.assertFalse((self.root / "target/retained-kind").exists())

    def test_build_reports_compiler_and_required_retention_failures(self) -> None:
        for environment in ({"FIXTURE_CARGO_STATUS": "37"},
                            {"FIXTURE_RETENTION_STATUS": "38"}):
            with self.subTest(environment=environment):
                self.make("build", clean=True, expect_ok=False, **environment)
                self.assertFalse((self.root / "target/retained-kind").exists())
                self.assertFalse(any("gate" in r for r in self.records()))

    def test_chat_build_has_no_broker_request_or_canonical_write(self) -> None:
        # The chat's checkout holds the same committed stand-ins; they are what keep its goals off every pool.
        linked = self.enter_worktree("chat", detach=True, start_point=self.head)
        self.make("build", expect_ok=True, **self.chat())
        self.assertEqual(self.runtime_builds(), [["build-runtime", "--root", str(linked)]])
        self.assertFalse(any(r[0] == "lock_context.py" for r in self.records()))
        self.assertFalse((linked / "target/retained-kind").exists())

    def test_a_linked_worktrees_build_takes_no_lock_and_keeps_nothing(self) -> None:
        linked = self.enter_worktree("linked", branch="work", start_point=self.head)
        result = self.make("build", expect_ok=True)
        self.assertEqual(self.runtime_builds(), [["build-runtime", "--root", str(linked)]])
        self.assertFalse(any(r[0] == "lock_context.py" for r in self.records()))
        self.assertFalse(any("retain-canonical-build" in r for r in self.records()))
        self.assertFalse((linked / "target/retained-kind").exists())
        self.assertIn("No canonical state or acceptance proof was changed.", result.stdout)

    def test_check_sends_options_to_the_existing_authenticated_operation(self) -> None:
        for variables, options in ((("GATE_FRESH=1",), ["--fresh"]),
                                   (("GATE_PROFILE=1",), ["--profile"]),
                                   (("GATE_FRESH=1", "GATE_PROFILE=1"), ["--fresh", "--profile"]),
                                   (("KEEP_GOING=1",), ["--keep-going"]),
                                   (("GATE_FRESH=1", "GATE_PROFILE=1", "KEEP_GOING=1"), ["--fresh", "--profile", "--keep-going"])):
            with self.subTest(variables=variables):
                self.make("check", *variables, clean=True, expect_ok=False, **self.chat())
                self.assertEqual(self.records(), [
                    ["record.py", "--seeddesk-mutator-build-client", *options],
                ])

    def test_check_continuation_reaches_the_gate_and_preserves_failure(self) -> None:
        result = self.make("check", "KEEP_GOING=1", "GATE_PROFILE=1", expect_ok=False, FIXTURE_GATE_STATUS="7")
        self.assertIn("Error 7", result.stderr)
        self.assertIn(["record.py", "gate", "--profile=light", "--keep-going"], self.records())
        self.assertFalse((self.root / "target/retained-kind").exists())

    def test_check_rejects_invalid_keep_going_before_starting_the_broker(self) -> None:
        result = self.make("check", "KEEP_GOING=2", expect_ok=False)
        self.assertIn("KEEP_GOING must be 0 or 1", result.stderr)
        self.assertEqual(self.records(), [])

    def test_canonical_check_defers_staging_only_on_provably_fresh_unactivated_hosts(self) -> None:
        spawner = self.base / "host/usr/lib/seeddesk/spawner/seeddesk-spawner"
        uid = os.geteuid()
        check_script = (ROOT / "scripts/check.sh").read_text(encoding="utf-8")
        for old, new in (
            ('spawner = "/usr/lib/seeddesk/spawner/seeddesk-spawner"',
             f'spawner = {json.dumps(os.fspath(spawner))}'),
            ("info.st_uid != 0", f"info.st_uid != {uid}"),
        ):
            self.assertIn(old, check_script)
            check_script = check_script.replace(old, new)
        self.write("scripts/check.sh", check_script, executable=True)
        self.write("scripts/runtime_snapshots.py", "import sys\n")
        self.write(".gitignore", "target/\n.artifacts/\n")
        head = self.commit("wire fixture host root into check.sh")

        def prepare_release() -> None:
            self.reset_target()
            self.write("target/release/seeddesk-desktop", "#!/bin/sh\n", executable=True)
            self.write("target/release/seeddesk-renderer", "#!/bin/sh\n", executable=True)
            self.write("target/release/seeddeskctl", '''#!/bin/sh
set -eu
python3 scripts/record.py seeddeskctl "$@"
if [ "${FIXTURE_STAGE_CTL_STATUS:-0}" != 0 ]; then
    echo "SeedDesk controller failed: fixture refusal" >&2
    exit "$FIXTURE_STAGE_CTL_STATUS"
fi
echo "Staged canonical SeedDesk generation fixture-gen"
''', executable=True)
            self.write("target/release/seeddesk-merge-manager", '''#!/bin/sh
set -eu
python3 scripts/record.py seeddesk-merge-manager "$@"
test "$3" = retain-canonical-build
echo gated >target/retained-kind  # atomic-write: exempt the test reads it after make returned
''', executable=True)

        def write_host_tool(path: Path, body: str, mode: int = 0o755) -> None:
            if path.is_symlink() or path.exists():
                path.unlink()
            write_file(path, "#!/bin/sh\n" + body).chmod(mode)

        # 1. Provably fresh host: the protected spawner reports a missing launch record.
        write_host_tool(spawner, 'echo missing\n')
        prepare_release()
        result = self.make("check", expect_ok=True, FIXTURE_STAGE_CTL_STATUS="1")
        self.assertFalse(any(r[0] == "record.py" and r[1] == "seeddeskctl" for r in self.records()), self.records())
        self.assertIn(["record.py", "seeddesk-merge-manager", "--repo", str(self.root),
                       "retain-canonical-build", "--expected-head", head], self.records())
        self.assertEqual((self.root / "target/retained-kind").read_text(), "gated\n")
        self.assertIn("skipping Super+W generation staging", result.stdout)
        self.assertIn("sudo make run-fast", result.stdout)
        self.assertNotIn("Super+W to activate", result.stdout)

        # 2. Activated account host: stages as usual and retains.
        write_host_tool(spawner, 'echo account-v1\n')
        prepare_release()
        result = self.make("check", expect_ok=True)
        self.assertTrue(any(r[:3] == ["record.py", "seeddeskctl", "stage"] for r in self.records()), self.records())
        self.assertEqual((self.root / "target/retained-kind").read_text(), "gated\n")
        self.assertIn("Staged canonical SeedDesk generation fixture-gen", result.stdout)
        self.assertIn("Super+W to activate", result.stdout)

        # 3. Non-fresh / unverified host conditions must NEVER defer staging.
        def must_attempt_stage(label: str) -> None:
            with self.subTest(case=label):
                prepare_release()
                self.make("check", expect_ok=False, FIXTURE_STAGE_CTL_STATUS="1")
                self.assertTrue(any(r[:3] == ["record.py", "seeddeskctl", "stage"] for r in self.records()),
                                self.records())
                self.assertFalse((self.root / "target/retained-kind").exists())

        write_host_tool(spawner, 'echo other\n')
        must_attempt_stage("other-mode")

        write_host_tool(spawner, 'exit 1\n')
        must_attempt_stage("damaged-record")

        write_host_tool(spawner, 'echo missing\n', mode=0o777)
        must_attempt_stage("world-writable-spawner")

        real_spawner = spawner.with_name("seeddesk-spawner.real")
        write_host_tool(real_spawner, 'echo missing\n')
        spawner.unlink()
        spawner.symlink_to(real_spawner)
        must_attempt_stage("symlinked-spawner")

    def test_only_acceptance_requires_flake_marks(self) -> None:
        for target in ("build", "check"):
            with self.subTest(target=target):
                broker = ({"SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE": "1",
                           "SEEDDESK_ISOLATED_VALIDATION": "1"} if target == "check" else {})
                self.make(target, clean=True, expect_ok=(target == "build"), FIXTURE_FLAKE_STATUS="78",
                          SEEDDESK_MUTATOR_WORKTREE=str(self.root), **broker)
                self.assertFalse(any("--seeddesk-mutator-build-client" in r
                                     for r in self.records()))
                self.assertEqual([r for r in self.records() if r[0] == "flake_gate.py"],
                                 [] if target == "build" else [["flake_gate.py", "check"]])

    def test_installed_old_broker_cannot_accept_compile_only_success(self) -> None:
        for target in ("build", "check"):
            for status in (0, 37):
                with self.subTest(target=target, status=status):
                    self.make(target, clean=True, expect_ok=(status == 0), SEEDDESK_MUTATOR_WORKTREE=str(self.root),
                              SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE="1", SEEDDESK_ISOLATED_VALIDATION="1",
                              FIXTURE_GATE_STATUS=str(status))
                    self.assertEqual(sum(r == ["record.py", "gate"] for r in self.records()), 1)
                    self.assertFalse(any("--release" in r for r in self.records()))
                    self.assertFalse((self.root / "target/retained-kind").exists())

    def test_build_refuses_other_validation_callers_and_gate_options(self) -> None:
        for environment in ({"SEEDDESK_ISOLATED_VALIDATION": "1"},
                            {"SEEDDESK_GATE_BASE_OID": self.head},
                            {"SEEDDESK_ARTIFACT_HANDOFF_SOCKET": "/fixture/socket"},
                            {"SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE": "1"},
                            {"GATE_FRESH": "1"}):
            with self.subTest(environment=environment):
                self.make("build", expect_ok=False, **environment)
                self.assertEqual(self.records(), [])

    def chat(self, **environment: str) -> dict[str, str]:
        return {"SEEDDESK_MUTATOR_WORKTREE": str(self.root),
                "SEEDDESK_MUTATOR_BUILD_CLIENT": str(self.root / "scripts/client"),
                "SEEDDESK_MUTATOR_BUILD_SOCKET": "/fixture/socket",
                "SEEDDESK_MUTATOR_BUILD_CREDENTIAL": "fixture", **environment}

    def test_focused_hands_a_chats_broker_the_exact_command_line(self) -> None:
        # Make expands a `$` in a variable it exports, and the shell would
        # split and expand the line again; the broker is handed it untouched.
        line = ('python3 scripts/record.py "$HOME" \'a  b\' $(echo hi) \\$x '
                '"$(shell touch make-ran-it)" $(')
        result = self.make("focused", f"CMD={line}", **self.chat())
        self.assertFalse((self.root / "make-ran-it").exists(), "make expanded the line")
        # The client's own status, which make reports as its recipe's.
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("Error 23", result.stderr)
        self.assertEqual(self.records(),
                         [["record.py", "--seeddesk-mutator-focused-command-client", line]])

    def test_focused_command_stays_literal_during_early_environment_export(self) -> None:
        # Make 4.4 constructs an exported environment for the UID $(shell ...)
        # before account.mk is read. Make 4.3 lacks that shell-export feature:
        # emulate it with a real recipe environment using only the same prelude.
        prelude = (self.root / "Makefile").read_text().split("ifeq (", 1)[0]
        self.write("early-export.mk", prelude + "probe:\n\t@/usr/bin/id -u\n")
        line = 'echo "$HOME" "$(shell touch make-ran-it)"'
        self.make("-f", "early-export.mk", "probe", "CMD=" + line, expect_ok=True)
        self.assertFalse((self.root / "make-ran-it").exists(), "early export expanded CMD")
        result = self.make("focused", "CMD=" + line, **self.chat())
        self.assertFalse((self.root / "make-ran-it").exists(), "handoff expanded CMD")
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("Error 23", result.stderr)
        self.assertEqual(self.records(),
                         [["record.py", "--seeddesk-mutator-focused-command-client", line]])

    def test_clean_host_focused_shell_can_start_a_single_job(self) -> None:
        self.write("scripts/test_jobs.py", "import json, os, sys\nprint(json.dumps([sys.argv[1:], dict(os.environ)]))\n")
        self.commit("job recorder")
        result = self.make("focused", "CMD=make job ID=tests-core", admitted=True, expect_ok=True)
        arguments, _environment = json.loads(result.stdout.splitlines()[-1])
        self.assertEqual(arguments, ["--root", str(self.root), "job", "tests-core"])

    def test_a_build_job_and_a_recording_submit_their_own_pool_requests_unwrapped(self) -> None:
        # make job ID=<build job> and make footage must submit their own pool requests unwrapped, or
        # builds would compile under ad-hoc admission.
        # The stand-in requester fails the test if wrapped into it.
        self.write("scripts/test_jobs.py", "import json, sys\n"
                   "if sys.argv[3:4] == ['build-job']:\n"
                   "    sys.exit(0 if sys.argv[4].startswith('build-') else 2)\n"
                   "print(json.dumps(sys.argv[1:]))\n")
        self.write("scripts/footage.py", "import json, sys\nprint(json.dumps(sys.argv[1:]))\n")
        self.commit("stand-ins")
        result = self.make("focused", "CMD=make job ID=build-core", expect_ok=True)
        self.assertEqual(json.loads(result.stdout.splitlines()[-1]), ["--root", str(self.root), "job", "build-core"])
        result = self.make("focused", "CMD=make footage SCRIPT=demo.footage", expect_ok=True)
        self.assertEqual(json.loads(result.stdout.splitlines()[-1]), ["--script", "demo.footage"])

    def test_focused_runs_the_command_line_here_outside_a_chat_or_inside_its_sandbox(self) -> None:
        for environment in ({},
                            {"SEEDDESK_MUTATOR_WORKTREE": str(self.root),
                             "SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE": "1"}):
            with self.subTest(environment=environment):
                result = self.make("focused", 'CMD=python3 scripts/record.py "a b" c; exit 7',
                                   admitted=True, clean=True, **environment)
                self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
                self.assertIn("Error 7", result.stderr)
                self.assertEqual(self.records(), [["record.py", "a b", "c"]])

    def test_only_run_and_run_fast_hand_on_the_choice_to_build_past_a_known_advisory(self) -> None:
        # The launch learns it as an argument; no goal's recipe, a focused
        # command's included, inherits either variable.
        self.write("scripts/run.sh", '#!/bin/sh\npython3 scripts/record.py run.sh "$@" '
                   '$(env | grep -o "^[A-Z_]*ACCEPT_KNOWN_ADVISORIES" || true)\n', executable=True)
        self.write("scripts/advisories.py", "import json, os, sys\nprint(json.dumps(sorted("
                   "name for name in os.environ if 'ACCEPT_KNOWN_ADVISORIES' in name)))\n")
        for goal, arguments in (("run", []), ("run-fast", ["--fast"])):
            for variables, environment in ((("ACCEPT_KNOWN_ADVISORIES=1",), {}),
                                           ((), {"ACCEPT_KNOWN_ADVISORIES": "1"})):
                with self.subTest(goal=goal, variables=variables):
                    self.make(goal, *variables, clean=True, expect_ok=True, **environment)
                    self.assertEqual(self.records(), [["record.py", "run.sh", *arguments,
                                                       "--accept-known-advisories"]])
            with self.subTest(goal=goal, value="yes"):
                result = self.make(goal, "ACCEPT_KNOWN_ADVISORIES=yes", clean=True, expect_ok=False)
                self.assertIn("ACCEPT_KNOWN_ADVISORIES takes only the value 1.", result.stderr)
                self.assertEqual(self.records(), [])
        self.make("run-fast", clean=True)
        self.assertEqual(self.records(), [["record.py", "run.sh", "--fast"]])
        result = self.make("focused", "CMD=python3 scripts/advisories.py", "ACCEPT_KNOWN_ADVISORIES=1",
                           admitted=True, expect_ok=True, SEEDDESK_ACCEPT_KNOWN_ADVISORIES="1",
                           ACCEPT_KNOWN_ADVISORIES="1")
        self.assertEqual(json.loads(result.stdout.splitlines()[-1]), [])

    def test_restarting_a_desktop_from_outside_it_is_chosen_for_one_launch_only(self) -> None:
        self.write("scripts/run.sh", '#!/bin/sh\npython3 scripts/record.py run.sh "$@" '
                   '$(env | grep -o "^RESTART_DESKTOP" || true)\n', executable=True)
        for goal, arguments in (("run", []), ("run-fast", ["--fast"])):
            for chosen, expected in (("RESTART_DESKTOP=1",), ["--restart-desktop"]), ((), []):
                with self.subTest(goal=goal, chosen=chosen):
                    self.make(goal, *chosen, clean=True, expect_ok=True)
                    self.assertEqual(self.records(), [["record.py", "run.sh", *arguments, *expected]])
            with self.subTest(goal=goal, value="yes"):
                result = self.make(goal, "RESTART_DESKTOP=yes", clean=True, expect_ok=False)
                self.assertIn("RESTART_DESKTOP takes only the value 1.", result.stderr)
                self.assertEqual(self.records(), [])

    def test_focused_refuses_an_empty_command_or_an_incomplete_broker(self) -> None:
        for arguments, environment in ((("CMD=",), self.chat()),
                                       (("CMD= \t ",), {}),
                                       ((), {}),
                                       (("CMD=true",),
                                        self.chat(SEEDDESK_MUTATOR_BUILD_SOCKET=""))):
            with self.subTest(arguments=arguments, environment=environment):
                self.make("focused", *arguments, expect_ok=False, **environment)
                self.assertEqual(self.records(), [])

    def test_default_goal_help_and_diagnostic_targets_keep_their_meanings(self) -> None:
        result = self.make("-n", expect_ok=True)
        self.assertEqual(result.stdout.strip(), "./scripts/run.sh")
        for target, command in (("run-fast", "./scripts/run.sh --fast"),
                                ("test-all", "./scripts/test-all.sh"),
                                ("test-vm", "./scripts/test-vm.sh"),
                                ("focused", "./scripts/focused.sh"),
                                ("vm-build", "./scripts/vm-build.sh"),
                                ("preview-build", "./scripts/preview-build.sh")):
            self.assertEqual(self.make("-n", target).stdout.strip(), command)
        result = self.make("help", expect_ok=True)
        self.assertIn("make build       Compile", result.stdout)
        self.assertIn("make check       Run the pending Test Jobs", result.stdout)
        self.assertIn("make focused CMD='<command>'", result.stdout)
        self.assertEqual(self.records(), [])

    def test_every_label_a_script_names_a_run_by_is_one_the_scheduler_takes(self) -> None:
        # SDScheduler's validCacheName; it refuses the run before anything starts.
        named = []
        history_keys = []
        for script in sorted([*(ROOT / "scripts").glob("*.sh"), *(ROOT / "scripts").glob("*.py")]):
            text = script.read_text()
            for label in re.findall(r"""--label(?:[= ]|", )["']?([^"'\\\n]+?)["']?(?:,| --| \\|$)""",
                                    text, re.MULTILINE):
                named.append((script.name, re.sub(r"\$\{?\w+\}?", "x", label)))
            for shell_key, list_key in re.findall(
                r"""--history-key(?:[= ]["']?([^"'\\\n ]+?)["']?(?: --| \\|$)|",\s*["']([^"'\\\n]+?)["'])""",
                text, re.MULTILINE,
            ):
                history_keys.append((script.name, re.sub(r"\$\{?\w+\}?", "x", shell_key or list_key)))
        self.assertIn(("vm-build.sh", "vm-lab-setup"), named)
        self.assertIn(("vm-build.sh", "vm-lab-image"), named)
        self.assertIn(("vm-build.sh", "vm-lab-setup"), history_keys)
        for script, label in (*named, *history_keys):
            with self.subTest(script=script, label=label):
                self.assertRegex(label, r"\A[a-z0-9][a-z0-9._-]{0,63}\Z")

    def test_a_preview_is_built_only_by_the_chats_broker(self) -> None:
        # The person's press on Build preview starts it through the broker,
        # which marks its isolated sandbox; an agent or a terminal cannot.
        for environment in ({}, {"SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE": "1"},
                            {"SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE": "1", "SEEDDESK_ISOLATED_VALIDATION": "1",
                             "SEEDDESK_MUTATOR_BUILD_SOCKET": "@broker"}):
            with self.subTest(environment=environment):
                result = subprocess.run([os.fspath(ROOT / "scripts/preview-build.sh")], capture_output=True,
                                        text=True, env={"PATH": os.environ["PATH"], **environment})
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn("A preview is built by a press on Build preview in the Mutator window",
                              result.stderr)


# What every gate helper the canonical commands run records: its command, the
# host input it was handed and what that file held, and the processes it ran
# under, so a test can tell which process the clones were held for.
REPOSITORIES_RECORDER = _jsonl_script(
    "repositories.jsonl",
    '{"command": [Path(sys.argv[0]).name, *sys.argv[1:]], "named": named, "content": content, "ancestors": ancestors}',
    before='''named = os.environ.get("SEEDDESK_APP_REPOSITORIES")
content = None
if named:
    try:
        content = Path(named).read_text()
    except OSError:
        content = "unreadable"
ancestors = []
process = os.getpid()
while process > 1:
    ancestors.append(process)
    process = int(Path(f"/proc/{process}/stat").read_text().rsplit(")", 1)[1].split()[1])
''',
    after='sys.exit(int(os.environ.get("FIXTURE_" + Path(sys.argv[0]).stem.upper() + "_STATUS", "0")))\n',
)

STORES_RECORDER = _jsonl_script(
    "gate.jsonl",
    '{"command": [Path(sys.argv[0]).name, *sys.argv[1:]], '
    '"proof_store": os.environ.get("SEEDDESK_PROOF_STORE"), '
    '"component_store": os.environ.get("SEEDDESK_COMPONENT_STORE"), '
    '"canonical_lock": os.environ.get("SEEDDESK_CANONICAL_OPERATION_LOCK_HELD"), '
    '"own_lock": os.environ.get("SEEDDESK_TEST_ALL_CANONICAL_LOCK_HELD"), '
    '"repositories": os.environ.get("SEEDDESK_APP_REPOSITORIES"), '
    '"tree_check": os.environ.get("SEEDDESK_GATE_TREE_CHECK"), '
    # Whatever could let a build past a known security advisory.
    '"invoked_as": os.environ.get("SEEDDESK_INVOKED_AS"), '
    '"advisories": sorted([name for name in os.environ if "ACCEPT_KNOWN_ADVISORIES" in name] '
    '+ [word for word in sys.argv if "advisor" in word])}',
    after='''# The checkout changing while the job gate runs: what make check must refuse
# to accept afterwards.
change = os.environ.get("FIXTURE_GATE_CHANGE") if Path(sys.argv[0]).name == "test_job_gate.py" else None
if change in ("commit", "reset"):
    import subprocess
    subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit",
                    "-q", "--allow-empty", "-m", "made while the gate ran"] if change == "commit"
                   else ["git", "reset", "-q", "--hard", "HEAD~1"], check=True)
elif change == "edit":
    (Path.cwd() / "made-while-the-gate-ran.txt").write_text("uncommitted\\n")  # atomic-write: exempt the test only asks make check what it accepts afterwards
if Path(sys.argv[0]).name == "flake_gate.py" and sys.argv[1:2] == ["check"]:
    sys.exit(int(os.environ.get("FIXTURE_FLAKE_CHECK_STATUS", "0")))
sys.exit(int(os.environ.get("FIXTURE_" + Path(sys.argv[0]).stem.upper() + "_STATUS", "0")))
''',
)

# The Mutator's command-line copy: writes the host input it is asked for,
# names the process it would hold the clones for, and says what it left out.
FIXTURE_MUTATOR_CLI = '''#!/bin/sh
set -eu
[ "$1" = --seeddesk-app-repositories-host-input ] || exit 2
printf '%s %s\\n' "$PPID" "$2" >>"$FIXTURE_CLI_LOG"  # atomic-write: exempt the test reads it after make returned
echo "The asset repository not-cloned has no clone yet, so this gate leaves it out."
if [ -n "${FIXTURE_CLI_NOTHING:-}" ]; then exit 0; fi
printf '{"schema":1,"repositories":[{"name":"our-apps","checkout":"/fixture/our-apps"}]}\\n' >"$2"  # atomic-write: exempt the gate helpers read it after the copy exited
'''


class RealGateFixture(MakeFixture):
    """A checkout with the real gate entry points and the Mutator's asset-repository copy."""

    gate_recorder: str
    gate_helpers: tuple[str, ...]

    def setUp(self) -> None:
        super().setUp()
        (self.root / "scripts/test-all.sh").unlink()
        copy_gate_scripts(
            self.root, "test-all.sh", "flake-gate.sh", "canonical-asset-repositories.sh",
            stand_ins=("test_jobs.py", "gate_readiness.py", "flake_gate.py", "test_job_gate.py",
                       "host_requirements.py", "host_storage.py", "build-timing.sh", "lock_context.py",
                       "sdscheduler_client.py"),
        )
        for helper in self.gate_helpers:
            self.write("scripts/" + helper, self.gate_recorder)
        self._configure_real_gate()
        self.stand_ins = (*(self.root / "scripts" / name for name in
                            ("cargo.sh", "test_jobs.py", "test_job_gate.py", "flake_gate.py")), self.requester)
        self.commit("the real gate commands")
        self.state = Path(self.git("rev-parse", "--path-format=absolute", "--git-common-dir"), "seeddesk")
        self.cli = write_script(self.state / "mutator-cli", FIXTURE_MUTATOR_CLI)
        self.environment["FIXTURE_CLI_LOG"] = str(self.base / "cli.log")

    def _configure_real_gate(self) -> None:
        pass

    def asked(self) -> list[tuple[int, str]]:
        log = Path(self.environment["FIXTURE_CLI_LOG"])
        if not log.exists():
            return []
        return [(int(holder), path) for holder, path in (line.split(" ", 1) for line in log.read_text().splitlines())]

    def gate_records(self) -> list[dict]:
        return read_jsonl(self.root / "target/gate.jsonl", missing_ok=True)

    def helper(self, name: str) -> list[dict]:
        return [record for record in self.gate_records() if record["command"][0] == name]


class CanonicalAssetRepositoryTests(RealGateFixture):
    """
    Canonical gate targets (gate-info, flake-gate, test-all, check) must receive configured asset
    repositories via scripts/canonical-asset-repositories.sh,
    each held for the process it runs under.
    """

    gate_recorder = REPOSITORIES_RECORDER
    gate_helpers = (
        "test_jobs.py", "gate_readiness.py", "flake_gate.py", "test_job_gate.py",
        "host_requirements.py", "host_storage.py",
    )

    def handed(self) -> list[dict]:
        return read_jsonl(self.root / "target/repositories.jsonl", missing_ok=True)

    def run_command(self, target: str, *, expect_ok: bool | None = None,
                    **environment: str) -> subprocess.CompletedProcess[str]:
        Path(self.environment["FIXTURE_CLI_LOG"]).unlink(missing_ok=True)
        # make check stops at its gate rather than staging what nothing built.
        return self.make(target, clean=True, expect_ok=expect_ok, FIXTURE_TEST_JOB_GATE_STATUS="9", **environment)

    def test_each_canonical_gate_command_sees_the_clones_held_for_the_process_it_runs_under(self) -> None:
        for target, helpers in (("gate-info", {"gate_readiness.py", "test_jobs.py"}),
                                ("flake-gate", {"flake_gate.py"}),
                                ("test-all", {"test_jobs.py", "host_requirements.py", "host_storage.py",
                                              "test_job_gate.py"}),
                                ("check", {"test_jobs.py", "host_requirements.py", "host_storage.py",
                                           "test_job_gate.py"})):
            with self.subTest(target=target):
                result = self.run_command(target, expect_ok=True if target in ("gate-info", "flake-gate") else None)
                # Asked once, even where make check runs test-all.sh.
                [(holder, path)] = self.asked()
                self.assertEqual(Path(path), self.state / "canonical-app-repositories" / f"{holder}.json")
                handed = self.handed()
                self.assertEqual({record["command"][0] for record in handed}, helpers)
                for record in handed:
                    self.assertEqual(record["named"], path, record)
                    self.assertIn("our-apps", record["content"], record)
                    # Held for a process the helper runs under, which lives
                    # for as long as the command does.
                    self.assertIn(holder, record["ancestors"], record)
                self.assertIn("not-cloned has no clone yet", result.stderr)
                if target == "gate-info":
                    # The offer is the chat's own answer and needs no clone.
                    self.assertIn(["range_offer.py", "--root", str(self.root), "offer",
                                   "--format", "human"], self.records())

    def test_a_json_gate_info_keeps_its_document_alone_on_standard_output(self) -> None:
        result = self.run_command("gate-info", expect_ok=True, GATE_INFO_FORMAT="json")
        self.assertEqual(result.stdout, "")
        self.assertIn("not-cloned has no clone yet", result.stderr)
        self.assertTrue(all(record["content"] for record in self.handed()))

    def test_without_a_mutator_or_a_repository_the_commands_see_seeddesk_alone(self) -> None:
        for situation, environment in (("no repository configured", {"FIXTURE_CLI_NOTHING": "1"}),
                                       ("no Mutator", {})):
            with self.subTest(situation=situation):
                if situation == "no Mutator":
                    self.cli.unlink()
                result = self.run_command("gate-info", expect_ok=True, **environment)
                self.assertTrue(self.handed())
                for record in self.handed():
                    self.assertEqual(record["named"], "", record)
                if situation == "no Mutator":
                    self.assertIn("This gate tests SeedDesk alone", result.stderr)

    def test_a_chat_a_validation_or_a_named_host_input_is_never_asked_about(self) -> None:
        named = write_host_repositories(self.base / "named.json", ())
        for environment, expected in (({"SEEDDESK_MUTATOR_WORKTREE": str(self.root)}, None),
                                      ({"SEEDDESK_GATE_BASE_OID": self.head}, None),
                                      ({"SEEDDESK_ISOLATED_VALIDATION": "1"}, None),
                                      ({"SEEDDESK_APP_REPOSITORIES": str(named)}, str(named)),
                                      ({"SEEDDESK_APP_REPOSITORIES": ""}, "")):
            with self.subTest(environment=environment):
                self.run_command("gate-info", expect_ok=True, **environment)
                self.assertEqual(self.asked(), [])
                for record in self.handed():
                    self.assertEqual(record["named"], expected, record)

    def test_a_command_never_rewrites_a_live_commands_file_and_clears_an_ended_ones(self) -> None:
        directory = self.state / "canonical-app-repositories"
        live = write_file(directory / f"{os.getpid()}.json", "a gate still reads this\n")
        ended_process = subprocess.Popen(["/bin/true"])
        ended_process.wait()
        ended = write_file(directory / f"{ended_process.pid}.json", "left by a gate that ended\n")
        self.run_command("gate-info", expect_ok=True)
        self.assertEqual(live.read_text(), "a gate still reads this\n")
        self.assertFalse(ended.exists())
        [(holder, path)] = self.asked()
        self.assertNotEqual(Path(path), live)

    def test_every_gate_names_its_proof_store_to_its_tree_check_and_a_tree_check_by_hand_none(self) -> None:
        # The tree check takes and keeps its passes in the proof store the gate names (scripts/tree_check_memo.py),
        # and says how long it took to the gate's account of its steps; by hand it names none.
        for helper in ("test_jobs.py", "test_job_gate.py"):
            self.write("scripts/" + helper, STORES_RECORDER)
        shared = os.fspath(self.state / "proofs")
        shared_tree_cache = os.fspath(self.state / "tree-check-cache")
        handed = os.fspath(self.base / "handed-proofs")
        handed_tree_cache = os.fspath(self.base / "handed-tree-check-cache")

        def run_recorded(*command: str, **environment: str) -> None:
            if command[0] == "make":
                self.run_command(command[1], **environment)
            else:
                self.run_script(*command, clean=True, **environment)

        root = str(self.root)
        for case, command, environment, kept, expected_proof_store in (
                ("canonical make check", ("make", "check"), {}, [shared_tree_cache, "canonical's gate"], shared),
                ("canonical make test-all", ("make", "test-all"), {}, [shared_tree_cache, "canonical's gate"], shared),
                # A proof store is no tree-check cache: handed none, the tree check keeps and takes no pass.
                ("a validation handed a store", ("make", "test-all"),
                 {"SEEDDESK_GATE_BASE_OID": self.head, "SEEDDESK_PROOF_STORE": handed}, None, handed),
                # The merge manager names the worktree it validates in, as a chat's gate does, and its base besides.
                ("a validation in a worktree", ("make", "test-all"),
                 {"SEEDDESK_MUTATOR_WORKTREE": root, "SEEDDESK_GATE_BASE_OID": self.head,
                  "SEEDDESK_PROOF_STORE": handed, "SEEDDESK_TREE_CHECK_CACHE": handed_tree_cache},
                 [handed_tree_cache, "a merge-manager validation"], handed),
                ("a chat's gate", ("make", "test-all"),
                 {"SEEDDESK_MUTATOR_WORKTREE": root, "SEEDDESK_PROOF_STORE": handed,
                  "SEEDDESK_TREE_CHECK_CACHE": handed_tree_cache},
                 [handed_tree_cache, "a chat's gate"], handed),
                ("a validation handed none", ("make", "test-all"), {"SEEDDESK_GATE_BASE_OID": self.head}, None, None)):
            with self.subTest(case=case):
                run_recorded(*command, **environment)
                [check] = self.helper("test_jobs.py")
                expected = ["test_jobs.py", "--root", root, "check"]
                self.assertEqual(check["command"], expected + ([] if kept is None else
                                                               ["--kept", kept[0], "--kept-by", kept[1]]))
                self.assertEqual(check["proof_store"], expected_proof_store)
                [gate] = self.helper("test_job_gate.py")
                began, ended = (float(word) for word in gate["tree_check"].split())
                self.assertLessEqual(began, ended)
        run_recorded("make", "tree-check")
        self.assertEqual([record["command"] for record in self.helper("test_jobs.py")],
                         [["test_jobs.py", "--root", root, "check"]])
        # The Full Repository diagnostic runs its tree check itself, beside its capture; in the canonical
        # checkout it names the shared tree-check cache for it, though its jobs read and write no proof.
        run_recorded("./scripts/test-all.sh", "--full-repository")
        self.assertEqual(self.helper("test_jobs.py"), [])
        [gate] = self.helper("test_job_gate.py")
        self.assertIn("--full-repository", gate["command"])
        self.assertEqual(gate["command"][gate["command"].index("--tree-check"):][:3],
                         ["--tree-check", "--tree-check-store", shared_tree_cache])
        self.assertIsNone(gate["proof_store"])


class LinkedWorktreeGateTests(RealGateFixture):
    """
    Undeclared linked worktrees run a private gate (no exclusive canonical lock so gates run
    concurrently, nothing staged/kept, shared proof/component stores, asset repos, and flake_gate.py
    ensure first).
    The primary checkout's make check retains its exclusive lock.
    """

    gate_recorder = STORES_RECORDER
    gate_helpers = ("test_jobs.py", "flake_gate.py", "test_job_gate.py", "host_requirements.py", "host_storage.py")

    def _configure_real_gate(self) -> None:
        # Whether make check may accept this checkout is the real rule's to say,
        # after a gate whose observer keeps its records below .artifacts/ as well.
        shutil.copy2(ROOT / "scripts/gate_readiness.py", self.root / "scripts/gate_readiness.py")
        self.write(".gitignore", "target/\n.artifacts/\n")

    def setUp(self) -> None:
        super().setUp()
        self.shared = self.state
        self.primary = (self.root, self.stand_ins)
        self.enter_worktree("linked", branch="work")
        self.write("README.md", "work of its own\n")
        self.commit("work")

    def assert_private(self, record: dict) -> None:
        self.assertEqual(record["proof_store"], str(self.shared / "proofs"), record)
        self.assertEqual(record["component_store"], str(self.shared / "component-outputs"), record)
        self.assertIsNone(record["canonical_lock"], record)
        self.assertIsNone(record["own_lock"], record)

    def test_check_in_a_linked_worktree_runs_a_private_gate(self) -> None:
        head = self.rev_parse()
        result = self.make("check", expect_ok=True)
        # make check tells its Flake Gate step and its job gate the one clean
        # commit they may gate, and asks after the jobs that no flake proof
        # of that commit is outstanding.
        flake, backstop = self.helper("flake_gate.py")
        self.assertEqual(flake["command"][1:], ["ensure", "--accepts-commit", head])
        self.assert_private(flake)
        self.assertEqual(backstop["command"][1:], ["check", "--after-gate"])
        self.assertEqual(backstop["proof_store"], str(self.shared / "proofs"))
        [gate] = self.helper("test_job_gate.py")
        self.assertEqual(gate["command"][1:], ["run", "--root", str(self.root), "--accepts-commit", head],
                         "a private gate hands nothing over: nothing takes its outputs")
        self.assert_private(gate)
        # When the tree check began and ended is the job gate's alone to read (`test_job_gate.GateTimes`): the Flake
        # Gate before it, which publishes a gate of its own, is no part of this one.
        self.assertIsNone(flake["tree_check"], flake)
        self.assertEqual(len(gate["tree_check"].split()), 2, gate)
        [tree_check] = [record for record in self.helper("test_jobs.py") if "check" in record["command"]]
        self.assertEqual(tree_check["command"][1:], ["--root", str(self.root), "check", "--kept",
                                                     str(self.shared / "tree-check-cache"), "--kept-by",
                                                     "a linked worktree's own gate"])
        self.assertEqual([r for r in self.records() if r[0] == "lock_context.py"], [])
        self.assertFalse(any("stage" in r or "retain-canonical-build" in r for r in self.records()))
        self.assertIn("Nothing was staged", result.stdout)
        self.assertNotIn("Super+W to activate", result.stdout)
        [(holder, _)] = self.asked()
        self.assertEqual(gate["repositories"], str(self.shared / "canonical-app-repositories" / f"{holder}.json"))

    def test_no_gate_is_handed_the_choice_to_build_past_a_known_advisory(self) -> None:
        # ACCEPT_KNOWN_ADVISORIES=1 (and SEEDDESK_ACCEPT_KNOWN_ADVISORIES) is allowed only for make
        # run / make run-fast; it must never reach make check, test-all, Flake Gate, merge-manager,
        # or broker helpers,
        # even when SEEDDESK_INVOKED_AS="make run" is set (nor appear in refusals).
        override = {"ACCEPT_KNOWN_ADVISORIES": "1", "SEEDDESK_ACCEPT_KNOWN_ADVISORIES": "1",
                    "SEEDDESK_INVOKED_AS": "make run"}
        for command, arguments, environment in (
                (("make", "check"), ("ACCEPT_KNOWN_ADVISORIES=1",), {}),
                (("make", "check"), (), override),
                (("make", "test-all"), ("ACCEPT_KNOWN_ADVISORIES=1", "SEEDDESK_ACCEPT_KNOWN_ADVISORIES=1"), {}),
                (("make", "test-all"), (), {**override, "SEEDDESK_GATE_BASE_OID": self.head}),
                (("make", "flake-gate"), ("ACCEPT_KNOWN_ADVISORIES=1",), override),
                (("./scripts/test-all.sh",), (), override),
                (("./scripts/flake-gate.sh",), (), override)):
            with self.subTest(command=command, arguments=arguments, environment=environment):
                if command[0] == "make":
                    result = self.make(command[1], *arguments, clean=True, **environment)
                else:
                    result = self.run_script(*command, clean=True, **environment)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                records = self.gate_records()
                self.assertTrue(records)
                for record in records:
                    self.assertEqual(record["advisories"], [], record)
                    self.assertEqual(record["invoked_as"], "gate", record)

    def test_keep_going_reaches_the_flake_gate_and_the_job_gate(self) -> None:
        self.make("check", "KEEP_GOING=1", expect_ok=True)
        head = self.rev_parse()
        self.assertEqual([r["command"][1:] for r in self.helper("flake_gate.py")],
                         [["ensure", "--keep-going", "--accepts-commit", head], ["check", "--after-gate"]])
        self.assertIn("--keep-going", self.helper("test_job_gate.py")[0]["command"])

    def test_a_failed_flake_gate_stops_the_private_gate_before_its_jobs(self) -> None:
        self.make("check", expect_ok=False, FIXTURE_FLAKE_GATE_STATUS="1")
        self.assertEqual(len(self.helper("flake_gate.py")), 1)
        self.assertEqual(self.helper("test_job_gate.py"), [])

    def test_check_in_a_linked_worktree_refuses_uncommitted_changes(self) -> None:
        self.write("notes.txt", "not committed\n")
        result = self.make("check", expect_ok=False)
        self.assertIn("clean committed snapshot", result.stderr)
        self.assertEqual(self.gate_records(), [], "nothing runs for a snapshot it could not accept")

    def test_check_runs_only_on_the_commit_its_launcher_named(self) -> None:
        head = self.rev_parse()
        self.make("check", expect_ok=True, SEEDDESK_GATE_ACCEPTS_COMMIT=head)
        [gate] = self.helper("test_job_gate.py")
        self.assertEqual(gate["command"][-2:], ["--accepts-commit", head])

        named = self.rev_parse("HEAD~1")
        result = self.make("check", clean=True, expect_ok=False, SEEDDESK_GATE_ACCEPTS_COMMIT=named)
        self.assertIn(f"started for commit {named}", result.stderr)
        self.assertEqual(self.gate_records(), [], "nothing runs for a commit nobody named")

    def test_test_all_in_a_linked_worktree_holds_no_canonical_lock(self) -> None:
        self.make("test-all", expect_ok=True)
        # Plain make test-all gates whatever the checkout holds, its dirty
        # diagnostic included: it names no commit and accepts nothing.
        self.assertEqual([r["command"][1:] for r in self.helper("flake_gate.py")], [["ensure"]])
        [gate] = self.helper("test_job_gate.py")
        self.assertEqual(gate["command"][1:], ["run", "--root", str(self.root)])
        self.assert_private(gate)
        self.assertEqual([r for r in self.records() if r[0] == "lock_context.py"], [])

    def test_a_flake_proof_outstanding_after_the_jobs_refuses_acceptance(self) -> None:
        result = self.make("check", expect_ok=False, FIXTURE_FLAKE_CHECK_STATUS="78")
        self.assertIn("Error 78", result.stderr)
        self.assertEqual(len(self.helper("test_job_gate.py")), 1)
        self.assertEqual(self.helper("flake_gate.py")[-1]["command"][1:], ["check", "--after-gate"])
        self.assertNotIn("passed every pending acceptance job", result.stdout)

    def test_the_commit_marker_is_make_checks_word_to_a_linked_worktree_alone(self) -> None:
        head = self.rev_parse()
        self.enter(*self.primary)
        result = self.make("test-all", expect_ok=False, SEEDDESK_GATE_ACCEPTS_COMMIT=head)
        self.assertIn("SEEDDESK_GATE_ACCEPTS_COMMIT", result.stderr)
        self.assertEqual(self.helper("test_job_gate.py"), [])

    def test_the_flake_gate_commands_of_a_linked_worktree_name_the_shared_store(self) -> None:
        for target, arguments in (("flake-gate", ["run"]), ("flake-gate-info", ["--root", None, "status"])):
            with self.subTest(target=target):
                self.make(target, clean=True, expect_ok=True)
                [flake] = self.helper("flake_gate.py")
                self.assertEqual(flake["command"][1:], [str(self.root) if value is None else value
                                                        for value in arguments])
                self.assertEqual(flake["proof_store"], str(self.shared / "proofs"))

    def test_the_primary_checkout_keeps_its_exclusive_lock_and_owes_no_flake_runs(self) -> None:
        self.enter(*self.primary)
        # The gate fails, so make check stops before staging what nothing built.
        self.make("check", expect_ok=False, FIXTURE_TEST_JOB_GATE_STATUS="9")
        locks = [r for r in self.records() if r[0] == "lock_context.py" and r[1] == "acquire-flock"]
        self.assertTrue(locks, self.records())
        self.assertIn("canonical_build", locks[0])
        self.assertIn("exclusive", locks[0])
        [gate] = self.helper("test_job_gate.py")
        self.assertEqual(gate["canonical_lock"], "1")
        self.assertEqual(self.helper("flake_gate.py"), [])

    def test_a_host_condition_refuses_before_any_flake_gate_run(self) -> None:
        """A missing host package or too little disk is a host condition,
        status 78, never a verdict: the private gate says so before it spends
        a single Flake Gate repetition on a host that cannot finish."""
        for helper in ("HOST_REQUIREMENTS", "HOST_STORAGE"):
            with self.subTest(helper=helper):
                result = self.make("check", clean=True, expect_ok=False, **{f"FIXTURE_{helper}_STATUS": "78"})
                self.assertIn("Error 78", result.stderr)
                self.assertEqual(self.helper("flake_gate.py"), [])
                self.assertEqual(self.helper("test_job_gate.py"), [])

    def test_the_private_gate_accepts_only_the_clean_commit_it_ran_for(self) -> None:
        """If HEAD moves (commit/reset) or the tree becomes dirty while the job gate is running,
        make check must refuse to accept.
        """
        head = self.rev_parse()
        for change, refusal in (("commit", f"moved from {head}"), ("reset", f"moved from {head}"),
                                ("edit", "clean committed snapshot")):
            with self.subTest(change=change):
                result = self.make("check", clean=True, expect_ok=False, FIXTURE_GATE_CHANGE=change)
                self.assertEqual(len(self.helper("test_job_gate.py")), 1)
                self.assertIn(refusal, result.stderr)
                self.assertNotIn("passed every pending acceptance job", result.stdout)
                self.git("reset", "-q", "--hard", head)
                (self.root / "made-while-the-gate-ran.txt").unlink(missing_ok=True)

    def test_a_validation_declared_in_a_linked_worktree_keeps_its_own_path(self) -> None:
        head = self.rev_parse()
        self.make("check", expect_ok=False, SEEDDESK_GATE_BASE_OID=head)
        self.assertEqual(self.gate_records(), [])
        self.make("test-all", expect_ok=True, SEEDDESK_GATE_BASE_OID=head)
        self.assertEqual([r["command"][1:] for r in self.helper("flake_gate.py")], [["check"]])
        [gate] = self.helper("test_job_gate.py")
        self.assertEqual(gate["own_lock"], "1")
        self.assertIsNone(gate["proof_store"], "a validation is handed its store by whoever started it")


class TerminatedGateTests(MakeFixture):
    """A terminated make check leaves nothing of its job gate running: make
    signals only the shell of its recipe line."""

    def test_a_terminated_check_ends_its_job_gate(self) -> None:
        import select
        import signal
        target = self.root / "target"
        target.mkdir(exist_ok=True)
        for name in ("gate-ready", "gate-hold"):
            os.mkfifo(target / name)
        # The job gate stand-in says who it is, then waits for good: only a
        # signal ends it.
        self.write("scripts/test-all.sh", """#!/bin/sh
exec python3 -c 'import os, signal, sys
with open(sys.argv[1], "w") as ready:  # atomic-write: exempt a FIFO the test reads
    ready.write("%d %d\\n" % (os.getpid(), signal.getsignal(signal.SIGINT) is signal.default_int_handler))
open(sys.argv[2]).read()' target/gate-ready target/gate-hold
""", executable=True)
        log = (target / "make.log").open("wb")  # atomic-write: exempt live output of make, read after it ends
        self.addCleanup(log.close)
        make = subprocess.Popen(["make", "--no-print-directory", "check"], cwd=self.root,
                                env=unadmitted_environment(self.environment, ["make", "--no-print-directory", "check"],
                                                           *self.stand_ins, cwd=self.root),
                                stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        self.addCleanup(make.wait)
        ready = os.open(target / "gate-ready", os.O_RDONLY | os.O_NONBLOCK)
        self.addCleanup(os.close, ready)
        # The stand-in answers as soon as it runs. No time limit decides this wait: it ends when the stand-in has
        # written, or when make ended without ever starting it, which fails here with make's own output (a FIFO
        # that no writer opens never becomes readable).
        ended = os.pidfd_open(make.pid)
        self.addCleanup(os.close, ended)
        if ready not in select.select([ready, ended], [], [])[0]:
            self.fail("make check ended before its job gate started:\n"
                      + (target / "make.log").read_text(errors="replace"))
        pid, interrupts = map(int, os.read(ready, 64).split())
        gate = os.pidfd_open(pid)
        self.addCleanup(os.close, gate)
        def stop_survivor() -> None:
            if not select.select([gate], [], [], 0)[0]:
                signal.pidfd_send_signal(gate, signal.SIGKILL)
        self.addCleanup(stop_survivor)
        self.assertEqual(interrupts, 1, "the job gate does not stop on an interrupt as an ordinary child does")
        # What the scenario stages and a person's kill do: signal make alone.
        os.kill(make.pid, signal.SIGTERM)
        self.assertNotEqual(make.wait(), 0, (target / "make.log").read_text(errors="replace"))
        # make waits for its shell, so whatever the shell waited for has ended too.
        self.assertTrue(select.select([gate], [], [], 0)[0], "a terminated make check left its job gate running")


class BackgroundWorkStatusClientTests(unittest.TestCase):
    def test_sdscheduler_client_refuses_heavy_jobs_when_background_work_unavailable(self) -> None:
        sds = sdscheduler_client
        tmp_path = temp_dir(self)
        status_path = tmp_path / sds.BACKGROUND_WORK_STATUS_NAME
        self.enterContext(mock.patch.dict(os.environ, {sds.BACKGROUND_WORK_STATUS_ENV: os.fspath(status_path)}))

        # Missing status file leaves standalone callers unblocked.
        sds.require_background_work_for_heavy_job("scheduled test or build job")

        # Unavailable status refuses submit() and run_adhoc() before touching any socket.
        write_json(status_path, {"schema": 1, "available": False, "reason": "cgroup absent"})
        for fn in (
            lambda: sds.submit(tmp_path, auto_start=False),
            lambda: sds.run_adhoc(tmp_path, "true", auto_start=False),
        ):
            with self.assertRaises(sds.SchedulerError) as raised:
                fn()
            message = str(raised.exception)
            self.assertIn("background work protection is unavailable", message)
            self.assertIn("cgroup absent", message)
            self.assertIn("Retry", message)

        # Malformed JSON and symlinks fail closed.
        write_file(status_path, "{broken")
        with self.assertRaises(sds.SchedulerError):
            sds.require_background_work_for_heavy_job("scheduled test or build job")

        real_target = write_json(tmp_path / "real.json", {"schema": 1, "available": True})
        status_path.unlink()
        status_path.symlink_to(real_target)
        with self.assertRaises(sds.SchedulerError):
            sds.require_background_work_for_heavy_job("scheduled test or build job")
        status_path.unlink()

        write_json(status_path, {"schema": 1, "available": True})
        sds.require_background_work_for_heavy_job("scheduled test or build job")
