"""Capability policy, runner decisions and gate proofs over fixture inputs."""
from __future__ import annotations

from contextlib import ExitStack
from dataclasses import replace
import io
import ctypes
import hashlib
import hmac
import shlex
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(ROOT / "tests/vm"))
import atomic_file
import checkpoint_unittest
import gate_test_progress
import host_requirements
import test_capabilities as caps
import test_capability_probes as probes
import sdscheduler_env_probe as env_probe
import test_job_model as model
import test_job_runner as runner
from process_scope import descendant_scope, subreaper
from vm_acceptance.scenario_graph import VmCase, VmCheck, VmScenarioGraph, vm_case_identity

CAPABILITY = "private-test-audio-server"
AVAILABLE = {CAPABILITY: {"available": True}}
ABSENT = {CAPABILITY: {"available": False, "reason": "fixture cannot launch a private server"}}


def policy(*skips):
    return caps.parse(json.dumps({"schema": 1, "capabilities": {CAPABILITY: "A private real server"},
                                  "skips": list(skips)}))


def skip(runner, **selector):
    return {"runner": runner, "capability": CAPABILITY, "reason": "test must launch a private server", **selector}


class FixtureTree(model.Tree):
    def __init__(self, **contents):
        self.contents = contents

    def files(self):
        return dict.fromkeys(self.contents)

    def read_many(self, paths):
        return {path: self.contents[path] for path in paths}


class ArchiveDecoderCapabilityTests(unittest.TestCase):
    declaration = {'kind': 'system-7zip-rar4'}
    capability = 'archive-rar4-stored-multi-volume'

    @staticmethod
    def inventory(*extra):
        # Both inventory layouts: update properties follow flags only for
        # update-capable handlers; built-in handlers omit the library index.
        return ('7-Zip 26.04 (x64) : fixture\n\nFormats:\n'
                ' 0 C...F..........c.a.m+.. w...0  7z       7z            7 z BC\n'
                ' 0 C...FMG........c.a.m+.. wud.0  zip      zip z01       P K\n'
                ' 0 CK.....................  bzip2    bz2 bzip2      B Z h\n'
                + ''.join(' 0  ...F..................  ' + name + '      rar r00       R a r !\n'
                          for name in extra)
                + '   CK.....O.....XC........  Hash     sha256 sha512\n'
                '\nCodecs:\n 0  ED 0 Copy\n\nHashers:\n 4 1 CRC32\n')

    def read(self, output, *, status=0, stderr=''):
        with mock.patch('private_pulse_server.verified_path', return_value='/fixture/7z') as resolve, \
                mock.patch.object(probes.subprocess, 'run',
                                  return_value=subprocess.CompletedProcess([], status, output, stderr)) as run:
            result = probes.read(self.declaration)
            resolve.assert_called_once_with(['/usr/bin/7z'], label='system archive engine')
            self.assertEqual(run.call_args.args[0], ['/fixture/7z', 'i'])
            self.assertEqual(run.call_args.kwargs['env']['LC_ALL'], 'C')
            self.assertEqual(run.call_args.kwargs['stdin'], subprocess.DEVNULL)
            return result

    def test_only_successful_inventory_without_rar4_proves_absence(self):
        self.assertEqual(self.read(self.inventory('Rar', 'Rar5')), {'available': True})
        # RAR5 support cannot stand in for the stored RAR4 fixtures.
        for inventory in (self.inventory(), self.inventory('Rar5')):
            with self.subTest(inventory=inventory):
                result = self.read(inventory)
                self.assertFalse(result['available'])
                self.assertIn('no RAR4 decoder (Rar)', result['reason'])
        built_in = self.inventory('Rar').replace(' 0 ', '   ')
        self.assertEqual(self.read(built_in), {'available': True})

    def test_failed_or_malformed_inventory_never_manufactures_absence(self):
        inventory = self.inventory()
        bad = ('', 'not an inventory', inventory.replace('Formats:', 'Unknown:'),
               inventory.replace('Codecs:', 'Unknown:'), inventory.split('Hashers:')[0],
               inventory.replace(' 7z ', ' corrupt '),
               inventory.replace('C...FMG........c.a.m+..', 'broken-flags'),
               inventory + 'x' * (128 * 1024))
        for output in bad:
            with self.subTest(output=output[:100]):
                self.assertIn('broken', self.read(output))
        self.assertIn('broken', self.read(inventory, status=2))
        self.assertIn('broken', self.read(inventory, stderr='a codec failed to load'))

    def test_missing_unsafe_or_timed_out_required_engine_is_broken(self):
        from private_pulse_server import ExecutableAbsent
        for error in (ExecutableAbsent('required package missing'),
                      PermissionError('engine inaccessible'), ValueError('unsafe engine alias')):
            with self.subTest(error=error), \
                    mock.patch('private_pulse_server.verified_path', side_effect=error):
                self.assertIn('broken', probes.read(self.declaration))
        with mock.patch('private_pulse_server.verified_path', return_value='/fixture/7z'), \
                mock.patch.object(probes.subprocess, 'run', side_effect=subprocess.TimeoutExpired('7z', 30)):
            self.assertIn('broken', probes.read(self.declaration))
        probes.validate(self.declaration)
        with self.assertRaises(ValueError):
            probes.validate({**self.declaration, 'distribution': 'fixture'})

    def test_exact_rar_selector_preserves_zip_custody_and_distinct_proof_keys(self):
        declared = caps.load(ROOT)
        entry, = [entry for entry in declared.skips if entry['capability'] == self.capability]
        self.assertEqual(entry['package'], 'seeddesk-app-file-ops')
        self.assertEqual(entry['target'], 'lib:seeddesk_app_file_ops')
        self.assertEqual(entry['test'], 'archive::tests::stored_rar4_multi_volume_sets_extract_from_their_volumes_beside_them')
        self.assertEqual(declared.probes[self.capability], self.declaration)
        selector = {'package': entry['package'], 'target': entry['target']}
        absent = {self.capability: {'available': False, 'reason': 'fixture engine omits Rar'}}
        self.assertIsNotNone(declared.decision('rust', absent, **selector, test=entry['test']))
        for name in ('multi_volume_zip_sets_extract_from_their_volumes_beside_them',
                     'the_volumes_of_a_set_are_exactly_the_names_7_zip_looks_for',
                     'the_engine_reads_only_the_volumes_and_reaches_no_home_run_or_network',
                     'the_engine_can_write_neither_the_archive_nor_the_folder_it_compresses',
                     'an_existing_destination_is_never_replaced'):
            self.assertIsNone(declared.decision('rust', absent, **selector, test='archive::tests::' + name))
        self.assertIsNone(declared.decision('rust', {}, **selector, test=entry['test']))


class PolicyTests(unittest.TestCase):
    def test_states_are_shared_and_omission_never_infers_absence(self):
        declared = policy(skip("python", module="test_audio"))
        self.assertIsNone(declared.decision("python", {}, module="test_audio"))
        self.assertIsNone(declared.decision("python", AVAILABLE, module="test_audio"))
        self.assertEqual(declared.decision("python", ABSENT, module="test_audio")["reason"], ABSENT[CAPABILITY]["reason"])
        for states in ({"unknown": {"available": False, "reason": "missing"}},
                       {CAPABILITY: {"available": False}}, {CAPABILITY: {"available": 1}},
                       {CAPABILITY: {"available": True, "reason": "contradiction"}}):
            with self.subTest(states=states), self.assertRaises(caps.CapabilityError):
                declared.absent(states)

    def test_declarations_reject_unknown_capabilities_missing_reasons_and_distribution_selectors(self):
        good = skip("python", module="test_audio")
        for entry in ({**good, "capability": "unknown"}, {**good, "reason": ""},
                      {**good, "distribution": "fixture"}, {**good, "runner": "other"}):
            with self.subTest(entry=entry), self.assertRaises(caps.CapabilityError):
                policy(entry)
        with self.assertRaises(caps.CapabilityError):
            policy(good, good)

    def test_the_checker_reads_every_profile_without_selecting_the_host(self):
        document = json.loads((ROOT / "config/host-requirements.json").read_bytes())
        document["profiles"][-1]["capabilities"] = {"unknown": {"available": True}}
        tree = FixtureTree(**{caps.POLICY_FILE: (ROOT / caps.POLICY_FILE).read_bytes(),
                              caps.EXCLUSIONS_FILE: b'{"schema":1,"rust_ignored":[]}',
                              host_requirements.REQUIREMENTS_FILE: json.dumps(document).encode()})
        with mock.patch.object(host_requirements, "read_os_release", side_effect=AssertionError("real host")):
            problems = caps.checker_problems(tree)
        self.assertTrue(any("unknown capability" in str(problem) for problem in problems), problems)

    def test_local_skip_calls_are_detected_but_fixture_strings_are_not(self):
        for source in ("import unittest\n@unittest.skipIf(True, 'local')\ndef test_a(): pass\n",
                       "from unittest import SkipTest as Local\nraise Local('local')\n",
                       "def test_a(self): self.skipTest('local')\n"):
            self.assertTrue(caps.source_findings("test_fixture.py", source.encode()))
        self.assertEqual(caps.source_findings("test_fixture.py", b"source = \"self.skipTest('fixture')\"\n"), [])

    def test_rust_participation_inventory_is_exact_and_ignores_comment_and_string_fixtures(self):
        source = b'// #[ignore]\nconst S: &str = "#[ignore]";\n#[test]\n#[ignore = "owned subprocess entry"]\nfn child() {}\n'
        self.assertEqual(caps.rust_exclusions({"src/lib.rs": source}), [
            {"path": "src/lib.rs", "function": "child", "reason": "owned subprocess entry"}])
        tree = FixtureTree(**{caps.POLICY_FILE: b'{"schema":1,"capabilities":{},"skips":[]}',
                              caps.EXCLUSIONS_FILE: b'{"schema":1,"rust_ignored":[]}', "src/lib.rs": source})
        self.assertTrue(any("Rust #[ignore]" in str(problem) for problem in caps.checker_problems(tree)))

    def test_rust_selector_is_exact_and_rejects_a_test_that_does_not_exist(self):
        entry = skip("rust", package="fixture", target="lib:fixture", test="tests::audio")
        tree = FixtureTree(**{"Cargo.toml": b'[package]\nname="fixture"\nversion="0.1.0"\n',
                              "src/lib.rs": b'mod tests { #[test] fn audio() {} }'})
        caps.validate_selectors(policy(entry), tree)
        with self.assertRaises(caps.CapabilityError):
            caps.validate_selectors(policy({**entry, "test": "tests::absent"}), tree)

    def test_rust_selector_needs_the_whole_name_of_a_test_that_runs(self):
        entry = skip("rust", package="fixture", target="lib:fixture", test="tests::audio")
        manifest = b'[package]\nname="fixture"\nversion="0.1.0"\n'
        for source in (b'mod tests { #[test] fn audio_longer() {} }',
                       b'mod tests { #[test] #[ignore = "manual diagnostic"] fn audio() {} }',
                       b'mod other { #[test] fn audio() {} }',
                       b'mod tests { fn audio() {} }'):
            with self.subTest(source=source), self.assertRaises(caps.CapabilityError):
                caps.validate_selectors(policy(entry), FixtureTree(**{"Cargo.toml": manifest, "src/lib.rs": source}))
        # A module reached by its path and named in a file without the test is found all the same.
        tree = FixtureTree(**{"Cargo.toml": manifest, "src/lib.rs": b'#[path = "checks.rs"] mod tests;',
                              "src/checks.rs": b'#[test] fn audio() {}'})
        caps.validate_selectors(policy(entry), tree)
        # The declarations a caller already read are the ones the walk takes.
        import check_identity
        source = tree.contents["src/lib.rs"].decode()
        caps.validate_selectors(policy(entry), tree, {"src/lib.rs": check_identity.rust_declarations(source)})
        with self.assertRaises(caps.CapabilityError):
            caps.validate_selectors(policy(entry), tree, {"src/lib.rs": []})

    def test_the_checker_read_file_by_file_reports_what_it_reports_whole(self):
        lib = (b'#[cfg(test)]\nmod tests {\n#[test]\n#[ignore = "owned subprocess entry"]\nfn child() {}\n'
               b'#[test]\nfn optional() { if std::env::var("X").is_err() { return; } assert!(true); }\n}\n')
        contents = {caps.POLICY_FILE: b'{"schema":1,"capabilities":{},"skips":[]}',
                    "src/lib.rs": lib, "tests/test_a.py": b"def test_a(self):\n    self.skipTest('x')\n"}
        for exclusions in (b'{"schema":1,"rust_ignored":[]}',
                           b'{"schema":1,"rust_ignored":[{"path":"src/lib.rs","function":"child",'
                           b'"reason":"owned subprocess entry"}]}',
                           b'{"schema":1,"rust_ignored":[{"path":"src/lib.rs","function":"child","reason":"none"}]}'):
            tree = FixtureTree(**contents, **{caps.EXCLUSIONS_FILE: exclusions})
            whole = caps.checker_problems(tree)
            parts = caps.TreeCapabilities(tree)
            reads = {path: parts.read(path, tree.contents[path]) for path in parts.source_paths()}
            parts.check_selectors(reads)
            with self.subTest(exclusions=exclusions):
                self.assertTrue(whole)
                self.assertEqual(parts.problems(reads), whole)

    def test_rust_filtering_does_not_catch_a_test_containing_the_same_name(self):
        declared = policy(skip("rust", package="fixture", target="lib:fixture", test="tests::audio"))
        environment = {"CARGO_PKG_NAME": "fixture", "SEEDDESK_RUST_TEST_TARGET": "lib:fixture"}
        with mock.patch("sys.stdout", io.StringIO()) as report:
            retained = caps.rust_selection(["tests::audio", "tests::audio_longer"], environment,
                                           policy=declared, capabilities=ABSENT)
        self.assertEqual(retained, ["tests::audio_longer"])
        self.assertIn(CAPABILITY, report.getvalue())
        self.assertEqual(caps.rust_selection(["tests::audio"], {"CARGO_PKG_NAME": "other"}, policy=declared),
                         ["tests::audio"], "unrelated standalone targets must not become libtest executors")

    def test_unselected_rust_requirements_do_not_read_the_host_from_a_nested_runner(self):
        declared = policy(skip("rust", package="fixture", target="lib:fixture", test="tests::audio"))
        environment = {"CARGO_PKG_NAME": "fixture", "SEEDDESK_RUST_TEST_TARGET": "lib:fixture"}
        with mock.patch.dict(os.environ, {"SEEDDESK_TEST_FIXTURE_IDENTITIES": "1"}), \
                mock.patch.object(caps, "host_capabilities", side_effect=AssertionError("real host")) as lookup:
            for names in ([], ["tests::plain"], ["tests::audio_longer", "tests::plain"]):
                with self.subTest(names=names):
                    self.assertEqual(caps.rust_selection(names, environment, policy=declared), names)
            lookup.assert_not_called()

    def test_selected_rust_requirement_still_resolves_and_reports_its_absence(self):
        declared = policy(skip("rust", package="fixture", target="lib:fixture", test="tests::audio"))
        environment = {"CARGO_PKG_NAME": "fixture", "SEEDDESK_RUST_TEST_TARGET": "lib:fixture"}
        with mock.patch.object(caps, "host_capabilities", return_value=ABSENT) as lookup, \
                mock.patch.object(caps, "report") as report:
            self.assertEqual(caps.rust_selection(["tests::plain", "tests::audio"], environment,
                                                 policy=declared), ["tests::plain"])
            lookup.assert_called_once()
            report.assert_called_once()
            self.assertEqual(report.call_args.kwargs["name"], "tests::audio")

    def test_partial_vm_check_is_exact_and_leaves_case_and_dependencies_running(self):
        asserted = mock.Mock(side_effect=RuntimeError("real invariant failed"))
        one = VmCase("one", lambda guest: None, checks=(VmCheck("content", asserted),))
        two = VmCase("two", lambda guest: None, depends_on=("one",))
        declared = policy(skip("vm", mode="full", case="one", check="content"))
        self.assertEqual(caps.vm_selection((one, two), "full", ABSENT, policy=declared), (one, two))
        output = io.StringIO()
        with caps.vm_check_scope("full", one, ABSENT, policy=declared), mock.patch("sys.stdout", output):
            self.assertFalse(caps.vm_check("content", "document"))
            with self.assertRaisesRegex(caps.CapabilityError, "unknown VM check"):
                caps.vm_check("content-typo")
        asserted.assert_not_called()
        record = json.loads(next(line.removeprefix(caps.REPORT_PREFIX) for line in output.getvalue().splitlines()
                                 if line.startswith(caps.REPORT_PREFIX)))
        self.assertEqual(record["test"], vm_case_identity("full", "one") + ":check:content")
        with caps.vm_check_scope("full", one, AVAILABLE, policy=declared):
            with self.assertRaisesRegex(RuntimeError, "real invariant failed"):
                caps.vm_check("content", "document")
        asserted.assert_called_once_with("document")
        with self.assertRaisesRegex(caps.CapabilityError, "active case scope"):
            caps.vm_check("content")

    def test_partial_vm_selector_must_name_a_real_registered_check(self):
        registry = b"""VmScenarioGraph('full', (
 VmCase('one', phase, checks=(VmCheck('content', require_content),)),
 VmCase('two', phase, depends_on=('one',)),
))"""
        tree = FixtureTree(**{"tests/vm/vm_acceptance/registry.py": registry})
        caps.validate_selectors(policy(skip("vm", mode="full", case="one", check="content")), tree)
        for case, check in (("one", "unknown"), ("two", "content"), ("missing", "content")):
            with self.subTest(case=case, check=check), self.assertRaises(caps.CapabilityError):
                caps.validate_selectors(policy(skip("vm", mode="full", case=case, check=check)), tree)
        for checks in ((VmCheck("content", None),), (VmCheck("content", lambda: None),) * 2):
            with self.assertRaisesRegex(ValueError, "named checks"):
                VmScenarioGraph("full", (VmCase("one", lambda guest: None, checks=checks),))

    def test_vm_dependencies_cannot_silently_disappear_and_all_skipped_fails(self):
        one = VmCase("one", lambda guest: None)
        two = VmCase("two", lambda guest: None, depends_on=("one",))
        declared = policy(skip("vm", mode="full", case="one"))
        with self.assertRaisesRegex(caps.CapabilityError, "depends on skipped"):
            caps.vm_selection((one, two), "full", ABSENT, policy=declared)
        both = policy(skip("vm", mode="full", case="one"), skip("vm", mode="full", case="two"))
        with mock.patch("sys.stdout", io.StringIO()), self.assertRaisesRegex(caps.CapabilityError, "executed no case"):
            caps.vm_selection((one, two), "full", ABSENT, policy=both)
        self.assertEqual(caps.vm_selection((one, two), "full", AVAILABLE, policy=both), (one, two))

    def test_each_revision_keys_its_own_policy_host_and_guest_states(self):
        document = json.loads((ROOT / "config/host-requirements.json").read_bytes())
        profile = document["profiles"][0]
        profile["capabilities"] = ABSENT
        declaration = {"schema": 1, "capabilities": policy().vocabulary,
                       "skips": [skip("vm", mode="full", case="one")]}
        recipe = ("class Parent:\n @property\n def capabilities(self): return " + repr(ABSENT) +
                  "\nclass Recipe(Parent):\n name = 'fixture'\nRECIPE = Recipe()\n").encode()
        tree = FixtureTree(**{caps.POLICY_FILE: json.dumps(declaration).encode(),
                              host_requirements.REQUIREMENTS_FILE: json.dumps(document).encode(),
                              "tests/vm/vm_acceptance/fixture_guest.py": recipe,
                              "tests/vm/vm_acceptance/guest_recipes.py": b"from .fixture_guest import RECIPE\nRECIPES = (RECIPE,)\n"})
        release = profile["releases"][0]["id"]
        context = caps.tree_key_context(tree, release, "fixture")
        self.assertEqual(context["host_absent"], context["guest_absent"])
        self.assertEqual(context["declaration"], declaration["skips"])
        tree.contents["tests/vm/vm_acceptance/fixture_guest.py"] = recipe.replace(repr(ABSENT).encode(), b'{}')
        self.assertEqual(caps.tree_key_context(tree, release, "fixture")["guest_absent"], {})
        tree.contents[caps.POLICY_FILE] = json.dumps({**declaration, "skips": []}).encode()
        self.assertIsNone(caps.tree_key_context(tree, release, "fixture"))

    def test_vm_context_probes_and_judges_only_the_guest(self):
        entry = skip("vm", mode="full", case="one")
        document = json.loads((ROOT / "config/host-requirements.json").read_bytes())
        document["profiles"][0]["capabilities"] = ABSENT
        tree = FixtureTree(**{caps.POLICY_FILE: json.dumps({"schema": 1, "capabilities": policy().vocabulary,
                              "skips": [entry], "probes": {CAPABILITY: {"kind": "user-xattrs"}}}).encode(),
                              host_requirements.REQUIREMENTS_FILE: json.dumps(document).encode()})
        probe = mock.Mock(side_effect=AssertionError("VM capability probed on host"))
        with mock.patch.object(caps, "recipe_states", return_value={}):
            context = caps.tree_key_context(tree, document["profiles"][0]["releases"][0]["id"], "fixture", probe=probe)
        probe.assert_not_called()
        job = model.Job("vm-fixture", "vm", "runner --mode full --case one", "fixture")
        selected = caps.context_for_job({**context, "host_broken": {CAPABILITY: "host mismatch"}}, job)
        self.assertNotIn("host_absent", selected)
        self.assertNotIn("host_broken", selected)
        self.assertNotIn("probes", selected)
        self.assertIsNone(caps.host_condition({'test_capabilities': selected}))
        record = {'test': vm_case_identity('full', 'one'), 'capability': CAPABILITY}
        self.assertIsNotNone(caps.inconsistent_skips({'test_capabilities': context}, [record]))
        self.assertIsNone(caps.inconsistent_skips({'test_capabilities': {**selected,
                                      'guest_absent': {CAPABILITY: 'guest absent'}}}, [record]))
        with mock.patch.object(caps, "recipe_states", return_value=ABSENT):
            historical = caps.tree_key_context(tree, 'unregistered-host', 'fixture', probe=probe)
        historical = caps.context_for_job(historical, job)
        self.assertNotIn('host_profile_unavailable', historical)
        self.assertEqual(historical['guest_absent'], {CAPABILITY: ABSENT[CAPABILITY]['reason']})
        self.assertIsNone(caps.inconsistent_skips({'test_capabilities': historical}, [record]))
        probe.assert_not_called()

    def test_current_ubuntu_profile_and_image_identity_are_pinned(self):
        from vm_acceptance.guest_recipes import UBUNTU_24_04
        document = json.loads((ROOT / 'config/host-requirements.json').read_bytes())
        # The family profile keeps its validated release's identity in keys.
        release = document['profiles'][0]['releases'][0]['id']
        self.assertEqual(release, UBUNTU_24_04.name)
        # Capabilities keep the pinned image hash unchanged: includes acl (namespace-entry grant),
        # libglib2.0-bin (sandboxed file-type check), stock CUPS, sshd refuses password logins
        # (guest_facts.SSHD_LOGIN_DROP_IN), and seeded SSH host key.
        self.assertEqual(UBUNTU_24_04.cache_identity('ssh-ed25519 fixture')[0],
                         'efb78f8a5361eb2f2097cbb566c8251bd84b86cb1e98212e576585876208a47e')

    def test_only_selection_defers_probes_to_the_executor(self):
        job = model.Job("fixture", "tests", "python3 scripts/checkpoint_unittest.py --start-directory .", "fixture")
        with mock.patch.object(caps, "host_capabilities", side_effect=AssertionError("unselected probe")):
            self.assertIsNone(caps.runtime_job_context(ROOT, job, only=('test_plain.Case.test_one',)))

    def test_skip_reason_vocabulary_comes_from_profiles_and_package_paths(self):
        document = json.loads((ROOT / "config/host-requirements.json").read_bytes())
        tree = FixtureTree(**{'crates/seeddesk-host-paths/src/package_paths.rs':
                              (ROOT / 'crates/seeddesk-host-paths/src/package_paths.rs').read_bytes()})
        vocabulary = caps.distribution_vocabulary(tree, document)
        self.assertTrue({'debian', 'mint', 'noble', 'pacman', 'apt', 'dpkg', 'ubuntu-24.04', 'arch'} <= vocabulary)
        document['profiles'][0]['family'].append({'id': 'future-os', 'release_from': 'version_id'})
        document['profiles'][0]['releases'][0]['matches'].append({'id': 'future-os', 'ubuntu_codename': 'future-code'})
        self.assertTrue({'future-os', 'future-code'} <= caps.distribution_vocabulary(tree, document))
        for profile in document['profiles']:
            profile['capabilities'] = {}
        tree.contents['tests/vm/test_fixture.py'] = b'import unittest\nclass Case(unittest.TestCase):\n def test_one(self): pass\n'
        for word in (None, 'debian', 'mint', 'noble', 'pacman', 'apt', 'dpkg', 'future-os', 'future-code', 'rpm', 'apt-get'):
            entry = skip('python', module='test_fixture')
            if word is not None:
                entry['reason'] = 'Requires ' + word
            declaration = {"schema": 1, "capabilities": policy().vocabulary, "skips": [entry]}
            tree.contents.update({caps.POLICY_FILE: json.dumps(declaration).encode(),
                                  host_requirements.REQUIREMENTS_FILE: json.dumps(document).encode(),
                                  caps.EXCLUSIONS_FILE: b'{"schema":1,"rust_ignored":[]}'})
            problems = caps.checker_problems(tree)
            if word is None:
                self.assertEqual(problems, [])
            else:
                self.assertTrue(any('skip names a distribution' in str(problem) for problem in problems),
                                (word, problems))

    def test_silent_optional_setup_returns_are_refused_and_fixture_strings_are_ignored(self):
        for source in ("#[test] fn gpu() { let Some(gpu) = oracle() else { return; }; assert!(gpu.ready()); }",
                       "#[test] fn bus() { if !Path::new(BWRAP).is_file() { return; } }",
                       '#[test] fn oracle() { eprintln!("skipping: fixture unavailable"); }'):
            self.assertTrue(caps.source_findings("src/tests.rs", source.encode()))
        self.assertEqual(caps.source_findings("src/tests.rs", b'const S: &str = "let Some(gpu) = probe() else { return; };";'), [])
        self.assertTrue(caps.source_findings("test_case.py", b"def test_x():\n if not probe(): return\n assert True\n"))
        self.assertEqual(caps.source_findings("test_case.py", b"fixture = 'if not probe(): return'\n"), [])
        self.assertEqual(caps.source_findings("src/tests.rs", b'#[test] fn test_x() { let Some(child) = isolated_test("x") else { return; }; assert!(child.ready()); }'), [])
        self.assertEqual(caps.source_findings("src/tests.rs", b'#[test] fn test_x() { let Some(child) = outside_seeddesk_test("x") else { return; }; assert!(child.ready()); }'), [])

    def test_host_identity_source_guard_allows_paths_but_refuses_direct_reads(self):
        self.assertTrue(caps.source_findings("src/tests.rs", b'#[test] fn test_x() { fs::read_to_string("/etc/os-release").unwrap(); }'))
        self.assertEqual(caps.source_findings("src/tests.rs", b'#[test] fn test_x() { let expected = PathBuf::from("/etc/os-release"); }'), [])
        parent = b'#[test] fn child() { let Some(value) = parent_fixture() else { return; }; }'
        self.assertTrue(caps.source_findings("src/tests.rs", parent))
        self.assertEqual(caps.source_findings("src/tests.rs", parent, parent_helpers=("child",)), [])

    def test_exclusion_reason_requires_a_participation_contract(self):
        for reason in ("needs an X server", "missing drivers", "not installed", "cannot run here"):
            self.assertFalse(caps.exclusion_reason(reason), reason)
        reasons = [entry["reason"] for entry in json.loads((ROOT / caps.EXCLUSIONS_FILE).read_bytes())["rust_ignored"]]
        for reason in reasons:
            self.assertTrue(caps.exclusion_reason(reason), reason)

    def test_rendering_requires_the_loader_and_software_driver_on_every_host(self):
        declared = caps.load(ROOT)
        self.assertNotIn("vulkan-rendering", declared.vocabulary)
        self.assertNotIn("vulkan-rendering", declared.probes)
        self.assertFalse(any(entry["capability"] == "vulkan-rendering" for entry in declared.skips))
        for declared_profile in host_requirements.load_profiles(ROOT).values():
            present = {package.name for package in declared_profile.packages}
            # A declared gap refuses the gate by itself; the rendering needs
            # are checked with the profile's gaps exempted.
            gaps = [package.need_id for package in declared_profile.packages if package.gap is not None]
            refusal = host_requirements.gate_refusal(declared_profile, present.__contains__)
            for gap in gaps:
                self.assertIn(gap, refusal)
            requirements = replace(declared_profile, packages=tuple(
                replace(package, gap=None, not_applicable=package.gap) if package.gap is not None else package
                for package in declared_profile.packages))
            self.assertIsNone(host_requirements.gate_refusal(requirements, present.__contains__))
            for need in ("test-vulkan-loader", "test-vulkan-driver"):
                with self.subTest(profile=requirements.profile_id, need=need):
                    package = next(package for package in requirements.packages if package.need_id == need)
                    self.assertEqual(package.tier, "development")
                    self.assertIn(package.name, requirements.test_environment)
                    incomplete = present - {package.name}
                    self.assertEqual(host_requirements.missing(requirements, ["install"], incomplete.__contains__), ())
                    refusal = host_requirements.gate_refusal(requirements, incomplete.__contains__)
                    self.assertIn(package.name, refusal)

    def test_probe_registration_is_validated_without_reading_the_host(self):
        definition = probes.Probe(lambda value: self.assertEqual(value, {"kind": "fixture"}),
                                  lambda value: {"available": False, "reason": "fixture absent"})
        document = {"schema": 1, "capabilities": {CAPABILITY: "fixture"}, "probes": {CAPABILITY: {"kind": "fixture"}},
                    "skips": [skip("python", module="test_fixture")]}
        with mock.patch.dict(probes.KINDS, fixture=definition):
            declared = caps.parse(json.dumps(document))
            self.assertEqual(caps.probed_capabilities(declared, {}, probe=probes.read)[CAPABILITY]["reason"], "fixture absent")
            with mock.patch.dict(probes.KINDS, fixture=probes.Probe(definition.validate, mock.Mock(side_effect=RuntimeError("broken installed support")))):
                states = caps.probed_capabilities(declared, {}, probe=probes.read)
                self.assertIn("broken installed support", states[CAPABILITY]["broken"])
                self.assertEqual(declared.absent(states), {})
                with self.assertRaisesRegex(caps.CapabilityHostUnavailable, "broken installed support"):
                    declared.decision("python", states, module="test_fixture")
        with self.assertRaisesRegex(caps.CapabilityError, "unknown capability probe"):
            caps.parse(json.dumps(document))
        with self.assertRaises(caps.CapabilityError):
            caps.parse(json.dumps({**document, "probes": {CAPABILITY: {"kind": "user-xattrs", "host": "fixture"}}}))

    def test_cups_scheduler_probe_reports_account_access_without_skipping_readable_hosts(self):
        from private_pulse_server import ExecutableAbsent
        declaration = {"kind": "installed-cups-scheduler-access"}
        with mock.patch("private_pulse_server.verified_path", return_value="/fixture/cupsd") as resolve, \
                mock.patch.object(probes.os, "access", return_value=True) as access:
            self.assertEqual(probes.read(declaration), {"available": True})
            resolve.assert_called_once_with(['/usr/sbin/cupsd', '/usr/bin/cupsd'], account_access=False)
            access.assert_called_once_with("/fixture/cupsd", os.R_OK | os.X_OK, effective_ids=True)
            access.return_value = False
            denied = probes.read(declaration)
            self.assertFalse(denied["available"])
            self.assertIn("ordinary account cannot read and execute", denied["reason"])
        with mock.patch("private_pulse_server.verified_path", side_effect=ExecutableAbsent("scheduler absent")):
            self.assertFalse(probes.read(declaration)["available"])
        for error in (ValueError("unsafe preferred scheduler"), OSError("broken scheduler metadata")):
            with self.subTest(error=error), mock.patch("private_pulse_server.verified_path", side_effect=error):
                self.assertIn("broken", probes.read(declaration))
        for extra in ({"host": "fixture"}, {"path": "/fixture/cupsd"}):
            with self.assertRaises(ValueError):
                probes.validate({**declaration, **extra})

    def test_policy_parser_probe_distinguishes_absent_relocated_and_unusable(self):
        from private_pulse_server import ExecutableAbsent
        declaration = {'kind': 'apparmor-policy-parser'}
        with mock.patch('private_pulse_server.verified_path',
                        side_effect=ExecutableAbsent('parser missing')):
            absent = probes.read(declaration)
            self.assertFalse(absent['available'])
            self.assertIn('no AppArmor policy parser', absent['reason'])
        for path in ('/usr/sbin/apparmor_parser', '/usr/bin/apparmor_parser'):
            with mock.patch('private_pulse_server.verified_path', return_value=path) as resolve, \
                    mock.patch.object(probes.subprocess, 'run',
                                      return_value=subprocess.CompletedProcess([], 0, '', '')) as run:
                self.assertEqual(probes.read(declaration), {'available': True})
                resolve.assert_called_once_with(['/usr/sbin/apparmor_parser', '/usr/bin/apparmor_parser'])
                self.assertEqual(run.call_args.args[0], [path, '--version'])
                run.return_value = subprocess.CompletedProcess([], 1, '', 'unusable parser')
                self.assertIn('unusable parser', probes.read(declaration)['broken'])
        for error in (ValueError('unsafe installed parser'), PermissionError('parser denied'),
                      subprocess.TimeoutExpired('parser', 30)):
            with mock.patch('private_pulse_server.verified_path', side_effect=error):
                self.assertIn('broken', probes.read(declaration))
        with self.assertRaises(ValueError):
            probes.validate({**declaration, 'distribution': 'fixture'})

    def test_policy_parser_skip_is_one_syntax_selector_for_both_feature_jobs(self):
        declared = caps.load(ROOT)
        entry, = [entry for entry in declared.skips if entry['capability'] == 'apparmor-policy-parser']
        self.assertEqual(entry['target'], 'bin:seeddeskctl')
        self.assertEqual(entry['test'], 'user_namespaces::tests::namespace_policy_parses_without_loading_policy')
        states = {'apparmor-policy-parser': {'available': False, 'reason': 'fixture parser absent'}}
        self.assertIsNotNone(declared.decision('rust', states, package='seeddesk',
                                              target='bin:seeddeskctl', test=entry['test']))
        self.assertIsNone(declared.decision('rust', states, package='seeddesk', target='bin:seeddeskctl',
                                           test='user_namespaces::tests::namespace_installation_is_owned_and_recorded'))
        self.assertIsNone(declared.decision('rust', {'apparmor-policy-parser': {'available': True}},
                                           package='seeddesk', target='bin:seeddeskctl', test=entry['test']))

    def test_compiler_trace_probe_retains_missing_refused_and_broken_facts(self):
        import compiler_trace
        declaration = {'kind': 'compiler-trace'}
        with mock.patch.object(compiler_trace.shutil, 'which', return_value=None):
            absent = probes.read(declaration)
            self.assertFalse(absent['available'])
            self.assertIn('strace is not installed', absent['reason'])
        for status, stderr, outcome in (
                (0, '', 'available'),
                (1, 'strace: ptrace(PTRACE_TRACEME): Operation not permitted', 'refused'),
                (1, 'strace: seccomp: Permission denied', 'refused'),
                (1, "strace: unrecognized option '--seccomp-bpf'", 'filter'),
                (0, 'strace: --seccomp-bpf cannot be enabled, because ptrace is restricted', 'filter'),
                (2, 'unexpected probe failure', 'broken')):
            with self.subTest(stderr=stderr), \
                    mock.patch.object(compiler_trace.shutil, 'which', return_value='/fixture/strace'), \
                    mock.patch.object(compiler_trace.subprocess, 'run',
                                      return_value=subprocess.CompletedProcess([], status, '', stderr)) as run:
                result = probes.read(declaration)
                if outcome == 'available':
                    self.assertEqual(result, {'available': True})
                    self.assertEqual(compiler_trace.available(), '/fixture/strace')
                elif outcome == 'broken':
                    self.assertIn('unexpected probe failure', result['broken'])
                else:
                    self.assertFalse(result['available'])
                    self.assertIn('refuses seccomp/ptrace' if outcome == 'refused' else
                                  'cannot supply seccomp filtering', result['reason'])
                    self.assertIsNone(compiler_trace.available())
                self.assertIn('--seccomp-bpf', run.call_args.args[0])
                self.assertEqual(run.call_args.kwargs['timeout'], 30)
        for error in (OSError('installed tracer cannot start'), subprocess.TimeoutExpired('trace', 30)):
            with mock.patch.object(compiler_trace.shutil, 'which', return_value='/fixture/strace'), \
                    mock.patch.object(compiler_trace.subprocess, 'run', side_effect=error):
                self.assertIn('broken', probes.read(declaration))
                self.assertIsNone(compiler_trace.available())
        declared = caps.load(ROOT)
        self.assertEqual(declared.probes['compiler-trace'], declaration)
        with self.assertRaises(ValueError):
            probes.validate({**declaration, 'path': '/fixture/strace'})

    def test_cups_metadata_lookup_preserves_alias_order_and_trust_before_account_access(self):
        import private_pulse_server as server
        from types import SimpleNamespace
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            program = root / "scheduler"
            atomic_file.write_text(program, "fixture")
            program.chmod(0o700)
            alias = root / "alias"
            alias.symlink_to(program.name)
            real = Path.lstat
            def metadata(path):
                value = real(path)
                return SimpleNamespace(st_uid=os.getuid(), st_mode=value.st_mode & ~0o022)
            with mock.patch.object(Path, "lstat", metadata), mock.patch.object(server.os, "access", return_value=False):
                with self.assertRaisesRegex(ValueError, "not executable"):
                    server.verified_path([str(alias)], owner=os.getuid())
                self.assertEqual(server.verified_path([str(alias)], owner=os.getuid(), account_access=False), str(program))
                program.chmod(0o600)
                with self.assertRaisesRegex(ValueError, "not executable"):
                    server.verified_path([str(alias)], owner=os.getuid(), account_access=False)
                program.chmod(0o700)
                def unsafe(path):
                    value = metadata(path)
                    if path == alias:
                        value.st_uid = os.getuid() + 1
                    return value
                with mock.patch.object(Path, "lstat", unsafe):
                    with self.assertRaisesRegex(ValueError, "unsafe"):
                        server.verified_path([str(alias), str(program)], owner=os.getuid(), account_access=False)
                alias.unlink()
                alias.symlink_to('missing')
                with self.assertRaisesRegex(server.ExecutableBroken, "dangling"):
                    server.verified_path([str(alias), str(program)], owner=os.getuid(), account_access=False)

    def test_device_and_filesystem_probes_distinguish_absence_from_broken_support(self):
        import stat
        import fcntl
        import errno
        for error in (FileNotFoundError(), PermissionError()):
            with mock.patch.object(os, "stat", side_effect=error):
                self.assertFalse(probes.read_kvm({})["available"])
        with mock.patch.object(os, "stat", return_value=mock.Mock(st_mode=stat.S_IFCHR)), \
                mock.patch.object(os, "open", return_value=17), mock.patch.object(os, "close") as close, \
                mock.patch.object(fcntl, "ioctl", return_value=12) as ioctl:
            self.assertTrue(probes.read_kvm({})["available"])
            close.assert_called_once_with(17)
            ioctl.return_value = 11
            with self.assertRaisesRegex(caps.CapabilityError, "API version"):
                probes.read_kvm({})
        with mock.patch.object(os, "stat", return_value=mock.Mock(st_mode=stat.S_IFREG)):
            with self.assertRaisesRegex(caps.CapabilityError, "character device"):
                probes.read_kvm({})
        with mock.patch.object(os, "setxattr"), mock.patch.object(os, "getxattr", return_value=b"fixture"):
            self.assertTrue(probes.read_xattrs({})["available"])
        for error, absent in ((OSError(errno.EOPNOTSUPP, "unsupported"), True),
                              (OSError(errno.EIO, "broken"), False)):
            with mock.patch.object(os, "setxattr", side_effect=error):
                if absent:
                    self.assertFalse(probes.read_xattrs({})["available"])
                else:
                    with self.assertRaises(caps.CapabilityError):
                        probes.read_xattrs({})

    def test_the_network_tap_device_is_available_only_where_the_pool_passes_it_into_jobs(self):
        import stat
        passed = {probes.JOB_DEVICES_ENV: "/dev/kvm:/dev/net/tun"}
        device = mock.Mock(st_mode=stat.S_IFCHR)
        with mock.patch.object(os, "stat", return_value=device), \
                mock.patch.object(os, "open", return_value=17), mock.patch.object(os, "close") as close:
            # An older service passes no such device, however usable the machine's own is.
            for environment in ({}, {probes.JOB_DEVICES_ENV: "/dev/kvm"}):
                state = probes.read_network_tap({}, environment=environment)
                self.assertFalse(state["available"])
                self.assertIn("passes no network tap device", state["reason"])
            self.assertTrue(probes.read_network_tap({}, environment=passed)["available"])
            close.assert_called_once_with(17)
        for error in (FileNotFoundError(), PermissionError()):
            with mock.patch.object(os, "stat", side_effect=error):
                self.assertFalse(probes.read_network_tap({}, environment=passed)["available"])
        with mock.patch.object(os, "stat", return_value=mock.Mock(st_mode=stat.S_IFREG)):
            with self.assertRaisesRegex(caps.CapabilityError, "character device"):
                probes.read_network_tap({}, environment=passed)
        probes.validate({"kind": "network-tap"})
        with self.assertRaises(ValueError):
            probes.validate({"kind": "network-tap", "path": "/dev/net/tun"})
        # The service's request names the devices to the probes it starts.
        environment = {probes.JOB_DEVICES_ENV: "stale"}
        env_probe.name_job_devices({"job_devices": ["/dev/kvm", "/dev/net/tun"]}, environment)
        self.assertEqual(environment, passed)
        env_probe.name_job_devices({}, environment)
        self.assertEqual(environment, {})

    def test_vulkan_manifest_fixture_locations_and_loader_alias(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            environment = {'HOME': '/home/fixture'}
            paths = ['/etc/vulkan/icd.d', '/usr/share/vulkan/icd.d', '/etc/xdg/vulkan/icd.d',
                     '/usr/local/share/vulkan/icd.d', '/home/fixture/.config/vulkan/icd.d',
                     '/home/fixture/.local/share/vulkan/icd.d']
            self.assertEqual(probes.vulkan_manifests(root=root, environment=environment), [])
            for path in paths:
                directory = root / path.lstrip('/')
                directory.mkdir(parents=True)
                atomic_file.write_text(directory / 'fixture.json', '{}')
            self.assertEqual(len(probes.vulkan_manifests(root=root, environment=environment)), len(paths))
            for variable in ('XDG_CONFIG_HOME', 'XDG_CONFIG_DIRS', 'XDG_DATA_HOME', 'XDG_DATA_DIRS'):
                directory = root / variable / 'vulkan/icd.d'
                directory.mkdir(parents=True)
                atomic_file.write_text(directory / 'fixture.json', '{}')
                self.assertIn(directory / 'fixture.json', probes.vulkan_manifests(root=root,
                               environment={**environment, variable: '/' + variable}))
            override = root / 'override.json'
            atomic_file.write_text(override, '{}')
            self.assertEqual(probes.vulkan_manifests(root=root, environment={**environment,
                'VK_DRIVER_FILES': '/override.json', 'VK_ICD_FILENAMES': '/missing.json'}), [override])
            self.assertEqual(probes.vulkan_manifests(root=root, environment={**environment,
                'VK_ICD_FILENAMES': '/override.json'}), [override])
            self.assertIn(override, probes.vulkan_manifests(root=root, environment={**environment,
                'VK_ADD_DRIVER_FILES': '/override.json'}))

    def test_isolated_probe_failures_are_broken_and_never_run_a_probe_in_the_parent(self):
        failures = [subprocess.CompletedProcess([], -11, "", "probe crash"),
                    subprocess.CompletedProcess([], 0, "not JSON", ""),
                    subprocess.TimeoutExpired("probe", 60), OSError("cannot spawn")]
        for result in failures:
            options = {"side_effect": result} if isinstance(result, Exception) else {"return_value": result}
            with self.subTest(result=result), mock.patch.object(probes.subprocess, "run", **options), \
                    mock.patch.object(probes, "read", side_effect=AssertionError("probe in parent")):
                state = probes.read_subprocess({"kind": "user-xattrs"})
                self.assertIn("broken", state)
        read = mock.Mock(return_value={"available": True})
        cache = caps.CachedProbes(read)
        self.assertEqual(cache({"kind": "user-xattrs"}), cache({"kind": "user-xattrs"}))
        read.assert_called_once()
        with mock.patch.dict(os.environ, {caps.CONTEXT_ENV: json.dumps({"host_absent": {}, "host_broken": {CAPABILITY: "broken fixture"}}),
                                         caps.HOST_CONDITION_ENV: 'fixture guest unavailable'}), \
                mock.patch.object(caps, "probe_state", side_effect=AssertionError("runner reprobed")):
            states, condition = caps.consume_runner_context()
            self.assertEqual(states[CAPABILITY], {"broken": "broken fixture"})
            self.assertEqual(condition, 'fixture guest unavailable')
            self.assertNotIn(caps.CONTEXT_ENV, os.environ)
            self.assertNotIn(caps.HOST_CONDITION_ENV, os.environ)

    def test_only_requested_capabilities_are_probed_and_broken_does_not_select_a_skip(self):
        declared = caps.Policy({CAPABILITY: "fixture", "other": "another fixture"},
                              (skip("python", module="test_audio"),),
                              {CAPABILITY: {"kind": "user-xattrs"}, "other": {"kind": "kvm"}})
        reader = mock.Mock(side_effect=ValueError("broken ownership metadata"))
        states = caps.probed_capabilities(declared, {}, probe=reader, needed=())
        self.assertEqual(states, {})
        reader.assert_not_called()
        states = caps.probed_capabilities(declared, {}, probe=reader, needed={CAPABILITY})
        reader.assert_called_once_with({"kind": "user-xattrs"})
        self.assertEqual(declared.absent(states), {})
        with self.assertRaisesRegex(caps.CapabilityHostUnavailable, "broken ownership"):
            declared.decision("python", states, module="test_audio")
        self.assertIsNone(declared.decision("python", states, module="test_other"))

    def test_audio_absence_excludes_dangling_aliases_and_unreadable_ownership_metadata(self):
        import private_pulse_server as audio
        for failure in (FileNotFoundError("overflow uid"), ValueError("bad uid map")):
            with mock.patch.object(Path, "read_text", side_effect=failure):
                self.assertIn("broken", probes.read({"kind": "private-pulse-server", "backend": "pipewire"}))
        with mock.patch.object(audio, "verified_path", side_effect=audio.ExecutableAbsent("missing protocol")):
            self.assertFalse(probes.read({"kind": "private-pulse-server", "backend": "pipewire"})["available"])
        with mock.patch.object(audio, "verified_path", side_effect=["/fixture/pipewire-pulse", audio.ExecutableAbsent("missing policy")]):
            self.assertIn("lacks required support", probes.read({"kind": "private-pulse-server", "backend": "pipewire"})["broken"])
        with tempfile.TemporaryDirectory() as temporary:
            alias = Path(temporary) / "alias"
            alias.symlink_to("gone")
            real = Path.lstat
            def trusted(path):
                metadata = real(path)
                from types import SimpleNamespace
                return SimpleNamespace(st_uid=os.getuid(), st_mode=metadata.st_mode & ~0o022)
            with mock.patch.object(Path, "lstat", trusted):
                with self.assertRaisesRegex(audio.ExecutableBroken, "dangling"):
                    audio.verified_path([str(alias), "/usr/bin/true"], owner=os.getuid())
                with self.assertRaises(audio.ExecutableAbsent):
                    audio.verified_path([str(alias.parent / "absent")], owner=os.getuid())
                directory_alias = alias.parent / "directory-alias"
                directory_alias.symlink_to(alias.parent, target_is_directory=True)
                with self.assertRaises(audio.ExecutableAbsent):
                    audio.verified_path([str(directory_alias / "absent")], owner=os.getuid())

    def test_vm_identity_failure_is_typed_and_cached_arch_planning_never_fetches(self):
        from dataclasses import replace
        from vm_acceptance import arch_guest
        with mock.patch.object(env_probe.subprocess, "run", return_value=subprocess.CompletedProcess([], 78, "", "SeedDesk host unusable: missing fixture metadata")):
            image = env_probe.vm_image_identity(ROOT)
        self.assertEqual(image, {"guest_unavailable": "missing fixture metadata"})
        self.assertEqual(caps.host_condition({"vm_image": image}), "guest unavailable: missing fixture metadata")
        pin = replace(arch_guest.DATABASES[0], repository="fixture", date="2026/10/05", sha256="a" * 64)
        with tempfile.TemporaryDirectory() as temporary, \
                mock.patch.object(arch_guest, "DATABASES", (pin,)), \
                mock.patch.object(arch_guest, "ORIGIN", "https://fixture.invalid"), \
                mock.patch.object(arch_guest.urllib.request, "urlopen") as download:
            path = Path(temporary) / "database"
            diagnostic = ("VM job keys are unknown until make check prepares authenticated pinned Arch "
                          "fixture (2026/10/05, SHA-256 " + "a" * 64 + ") databases from "
                          "https://fixture.invalid. Missing or corrupt input: " + str(path))
            with self.assertRaises(arch_guest.PlanningInputsUnavailable) as missing:
                arch_guest.pinned_download(path, "https://fixture.invalid/db", "a" * 64, 1024, cached_only=True)
            self.assertIs(type(missing.exception), arch_guest.PlanningInputsUnavailable)
            self.assertEqual(str(missing.exception), diagnostic)
            atomic_file.write_bytes(path, b"fixture database")
            self.assertEqual(arch_guest.pinned_download(path, "https://fixture.invalid/db", hashlib.sha256(path.read_bytes()).hexdigest(), 1024, cached_only=True), b"fixture database")
            with self.assertRaises(arch_guest.PlanningInputsUnavailable) as corrupt:
                arch_guest.pinned_download(path, "https://fixture.invalid/db", "a" * 64, 1024, cached_only=True)
            self.assertIs(type(corrupt.exception), arch_guest.PlanningInputsUnavailable)
            self.assertEqual(str(corrupt.exception), diagnostic)
            self.assertEqual(path.read_bytes(), b"fixture database")
            download.assert_not_called()

    def test_probe_absences_change_only_participating_job_keys(self):
        entry = skip("python", module="test_audio")
        context = {"declaration": [entry], "host_absent": {}, "probes": {CAPABILITY: {"kind": "fixture"}},
                   "job_declarations": {"tests-audio": [entry]}}
        absent = {**context, "host_absent": {CAPABILITY: "fixture absent"}}
        audio = model.Job("tests-audio", "tests", "fixture", "fixture")
        other = model.Job("tests-other", "tests", "fixture", "fixture")
        build = model.Job("build-fixture", "build", "fixture", "fixture")
        # The context SDScheduler's environment probe hands it for each job, which its key then covers.
        self.assertNotEqual(caps.context_for_job(context, audio), caps.context_for_job(absent, audio))
        for job in (other, build):
            self.assertFalse(caps.context_for_job(context, job))
            self.assertFalse(caps.context_for_job(absent, job))

    def test_a_historical_tree_without_this_hosts_profile_cannot_match_a_skip_proof(self):
        document = {"schema": 1, "capabilities": policy().vocabulary, "skips": [skip("python", module="test_audio")]}
        tree = FixtureTree(**{caps.POLICY_FILE: json.dumps(document).encode()})
        context = caps.tree_key_context(tree, "new-profile")
        self.assertEqual(context["host_profile_unavailable"], "new-profile")

    def test_live_recipe_export_validates_computed_states_without_selecting_the_host(self):
        recipe = b"class Recipe:\n name='fixture'\n @property\n def capabilities(self): return {'unknown': {'available': True}}\nRECIPES=(Recipe(),)\n"
        tree = FixtureTree(**{caps.POLICY_FILE: b'{"schema":1,"capabilities":{},"skips":[]}',
                              caps.EXCLUSIONS_FILE: b'{"schema":1,"rust_ignored":[]}',
                              "tests/vm/vm_acceptance/guest_recipes.py": recipe})
        self.assertTrue(any("unknown capability" in str(problem) for problem in caps.checker_problems(tree)))

    def test_recipe_key_export_refuses_implicit_real_host_selection(self):
        tree = FixtureTree(**{"tests/vm/vm_acceptance/guest_recipes.py":
                              b"from pathlib import Path\nidentity = Path('/etc/os-release').read_text()\n"})
        with self.assertRaisesRegex(caps.CapabilityError, "real host identity"):
            caps.recipe_states(tree, "")

    def test_real_host_identity_reads_fail_while_injected_files_remain_readable(self):
        with tempfile.TemporaryDirectory() as temporary:
            fixture = Path(temporary) / "os-release"
            atomic_file.write_text(fixture, "ID=fixture\n")
            with caps.fixture_identities_only():
                self.assertEqual(fixture.read_text(), "ID=fixture\n")
                for path in ("/etc/os-release", "/usr/lib/os-release"):
                    with self.assertRaisesRegex(caps.CapabilityError, "inject"):
                        Path(path).read_text()

    def test_unsigned_forged_and_replayed_skip_lines_are_never_proof_records(self):
        record = {"test": "harness:fixture.test_a", "capability": CAPABILITY, "reason": "absent", "requires": "a server"}
        payload = json.dumps(record, sort_keys=True)
        key = b"fixture signing secret"
        signature = hmac.new(key, payload.encode(), hashlib.sha256).hexdigest()
        with tempfile.TemporaryDirectory() as temporary:
            log = Path(temporary) / "output"
            atomic_file.write_text(log, caps.REPORT_PREFIX + "not json\n" + caps.REPORT_PREFIX + payload + "\n" +
                           caps.AUTH_PREFIX + "0" * 64 + " " + payload + "\n" +
                           (caps.AUTH_PREFIX + signature + " " + payload + "\n") * 2)
            self.assertEqual(caps.read_report(log, key), (record,))
            self.assertEqual(caps.read_report(log, b"another run"), ())


class DelegatedCgroupCapabilityTests(unittest.TestCase):
    def setUp(self):
        from types import SimpleNamespace
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.group = self.root / "cgroups/system.slice/seeddesk-background-work.service"
        self.host = SimpleNamespace(background_group=lambda: self.group)
        self.group.mkdir(parents=True)
        for name, value in {"cgroup.subtree_control": "memory cpu\n", "cgroup.procs": "",
                            "cgroup.kill": ""}.items():
            atomic_file.write_text(self.group / name, value)
        self.definition = {"kind": "delegated-test-cgroups"}

    def read(self, environment=None):
        return probes.read_delegated_test_cgroups(self.definition, host=self.host,
                                                  environment={} if environment is None else environment)

    def test_probe_requires_actual_writable_delegation_and_never_mutates_it(self):
        before = {path.name: path.read_bytes() for path in self.group.iterdir()}
        self.assertEqual(self.read(), {"available": True})
        self.assertEqual({path.name: path.read_bytes() for path in self.group.iterdir()}, before)
        with mock.patch.object(os, "access", return_value=False):
            absent = self.read()
        self.assertFalse(absent["available"])
        self.assertIn("writable", absent["reason"])
        atomic_file.write_text(self.group / "cgroup.subtree_control", "cpu\n")
        self.assertFalse(self.read()["available"], "global cgroup support is insufficient without delegated memory")

    def test_explicit_pool_delegation_wins_and_admitted_parent_is_never_a_probe_input(self):
        # The fixed provisioning path remains valid. An explicitly absent pool
        # delegation must not silently fall back to it or to a hidden job root.
        self.assertFalse(self.read({"SEEDDESK_TEST_WORKER_CGROUP": str(self.root / "absent"),
                                    "SEEDDESK_TEST_WORKER_TEST_CGROUP": str(self.group)})["available"])
        moved = self.root / "explicit-delegation"
        self.group.rename(moved)
        with mock.patch.object(self.host, "background_group", side_effect=AssertionError("ignored explicit group")):
            self.assertEqual(self.read({"SEEDDESK_TEST_WORKER_CGROUP": str(moved),
                                       "SEEDDESK_TEST_WORKER_TEST_CGROUP": "/never-read-hidden-parent"}),
                             {"available": True})

    def test_genuine_absence_is_distinct_from_broken_provisioning(self):
        (self.group / "cgroup.kill").unlink()
        self.assertFalse(self.read()["available"])
        (self.group / "cgroup.kill").mkdir()
        with self.assertRaisesRegex(caps.CapabilityError, "retirement control"):
            self.read()
        with mock.patch.object(Path, "read_text", side_effect=OSError("read failed")), \
                self.assertRaisesRegex(OSError, "read failed"):
            self.read()
        (self.group / "cgroup.kill").rmdir()
        (self.group / "cgroup.procs").unlink()
        with self.assertRaises(FileNotFoundError):
            self.read()
        with mock.patch.dict(probes.KINDS, {self.definition["kind"]: probes.Probe(
                probes.validate_delegated_test_cgroups, lambda _: self.read())}):
            state = probes.read(self.definition)
            self.assertIn("broken", state)
            self.assertNotIn("available", state)

    def test_a_job_declares_only_capabilities_of_modules_it_discovers(self):
        # Guard against py-root-components inheriting tests/vm module declarations, whose host
        # probes made Flake keys differ between gate client and scheduler.
        declared = caps.load(ROOT)
        jobs = {job["id"]: model.Job(job["id"], job["kind"], job["command"], job["description"])
                for job in json.loads((ROOT / "TestJobDefinitions.json").read_bytes())["jobs"]}
        module_under = caps._tree_module_under(model.WorkingTree(ROOT))
        self.assertTrue(caps.declarations_for_job(declared.skips, jobs["py-root-components"]))
        self.assertEqual(caps.declarations_for_job(declared.skips, jobs["py-root-components"], module_under=module_under), [])

class RunnerTests(unittest.TestCase):
    def setUp(self):
        lifetime = ExitStack()
        self.addCleanup(lifetime.close)
        lifetime.enter_context(subreaper())
        lifetime.enter_context(descendant_scope())
        self.root = Path(lifetime.enter_context(tempfile.TemporaryDirectory()))

    def test_python_handoff_is_private_and_only_ignores_an_unselected_broken_requirement(self):
        from gate_script_fixture import copy_gate_scripts
        copy_gate_scripts(self.root, 'scripts/checkpoint_unittest.py')
        suite = self.root / 'suite'
        suite.mkdir()
        plain = 'test_context_plain_fixture'
        device = 'test_context_device_fixture'
        declaration = {"schema": 1, "capabilities": policy().vocabulary,
                       "skips": [skip('python', module=device)], "probes": {CAPABILITY: {'kind': 'user-xattrs'}}}
        atomic_file.write_text(self.root / caps.POLICY_FILE, json.dumps(declaration))
        body = """import os, shutil, subprocess, sys, unittest
from pathlib import Path
sys.path.insert(0, str(Path.cwd() / 'scripts'))
import test_capabilities as caps
import test_job_runner as runner
import atomic_file
from test_job_model import Job
class Case(unittest.TestCase):
 def test_one(self):
  for name in (caps.CONTEXT_ENV, caps.HOST_CONDITION_ENV):
   assert name not in os.environ, name
  child = subprocess.run([sys.executable, '-c', "import os; assert 'SEEDDESK_TEST_CAPABILITY_CONTEXT' not in os.environ; assert 'SEEDDESK_TEST_JOB_HOST_CONDITION' not in os.environ"], check=False)
  assert child.returncode == 0
  # A nested runner must discover this empty fixture's states rather than the outer handoff.
  import tempfile
  with tempfile.TemporaryDirectory() as directory:
   root = Path(directory)
   assert caps.host_capabilities(root, policy=caps.Policy({}, ())) == {}
   shutil.copytree(Path.cwd() / 'scripts', root / 'scripts')
   (root / 'suite').mkdir()
   atomic_file.write_text(root / 'suite/test_nested.py', 'import unittest\\nclass Case(unittest.TestCase):\\n def test_one(self): self.assertTrue(True)\\n')
   result = runner.run_job(root, Job('nested', 'tests', sys.executable + ' scripts/checkpoint_unittest.py --start-directory suite', 'fixture'))
   assert result.passed, (result.message, (result.output_directory / runner.LOG_NAME).read_text())
   assert result.executed == 1
"""
        atomic_file.write_text(suite / (plain + '.py'), body)
        atomic_file.write_text(suite / (device + '.py'),
                               'import unittest\nclass Case(unittest.TestCase):\n def test_one(self): raise AssertionError("unselected body")\n')
        command = f'{shlex.quote(sys.executable)} scripts/checkpoint_unittest.py --start-directory suite'
        handed = {'host_absent': {}, 'host_broken': {CAPABILITY: 'outer driver mismatch'}}
        with mock.patch.dict(os.environ, {caps.CONTEXT_ENV: json.dumps(handed)}):
            result = runner.run_job(self.root, model.Job('fixture', 'tests', command, 'fixture'),
                                    only=(plain + '.Case.test_one',))
        self.assertTrue(result.passed, (result.message, (result.output_directory / runner.LOG_NAME).read_text()))
        self.assertEqual(result.executed, 1)
        self.assertEqual(result.capability_skips, ())

    def test_rust_runtime_consumes_context_before_listing_or_launching_children(self):
        import rust_test_runtime as runtime
        handed = {'host_absent': {CAPABILITY: ABSENT[CAPABILITY]['reason']}}
        def execute(executable, arguments, directories, environment, observer, **options):
            for name in (caps.CONTEXT_ENV, caps.HOST_CONDITION_ENV):
                self.assertNotIn(name, os.environ)
                self.assertNotIn(name, environment)
            self.assertEqual(options['capabilities'], ABSENT)
            return 0
        with mock.patch.dict(os.environ, {caps.CONTEXT_ENV: json.dumps(handed), caps.HOST_CONDITION_ENV: ''}), \
                mock.patch.object(runtime, 'per_test_plan', return_value=None), \
                mock.patch.object(runtime, 'enter_write_plan'), mock.patch.object(runtime, 'write_plan'), \
                mock.patch.object(runtime, 'run_whole', side_effect=execute), \
                mock.patch.object(caps, 'rust_target', return_value='lib:fixture'):
            self.assertEqual(runtime.run(['fixture']), 0)

    def test_python_skips_each_selected_method_without_module_fixtures_and_all_skipped_fails(self):
        suite = self.root / "suite"
        suite.mkdir()
        module = "test_capability_fixture"
        atomic_file.write_text(suite / (module + ".py"),
                               "import unittest\ndef setUpModule(): raise AssertionError('fixture ran')\n"
                               "class Case(unittest.TestCase):\n"
                               " def test_one(self): raise AssertionError('body ran')\n"
                               " def test_two(self): raise AssertionError('body ran')\n")
        observer = gate_test_progress.TestObserver()
        with mock.patch.object(unittest, "defaultTestLoader", unittest.TestLoader()), \
                mock.patch("sys.stdout", io.StringIO()) as output, mock.patch("sys.stderr", io.StringIO()):
            try:
                status = checkpoint_unittest.run(str(suite), ["test_*.py"], [], observer, self.root,
                                                 policy(skip("python", module=module)), ABSENT)
            finally:
                sys.modules.pop(module, None)
        self.assertEqual(status, 1)
        records = [json.loads(line[len(caps.REPORT_PREFIX):]) for line in output.getvalue().splitlines()
                   if line.startswith(caps.REPORT_PREFIX)]
        self.assertEqual([record["test"] for record in records],
                         [f"harness:{module}.Case.test_one", f"harness:{module}.Case.test_two"])

    def test_python_capabilities_resolve_only_after_discovery_and_only_selection(self):
        suite = self.root / "suite"
        suite.mkdir()
        plain_module = "test_plain_selection_fixture"
        device_module = "test_device_selection_fixture"
        for module in (plain_module, device_module):
            atomic_file.write_text(suite / (module + ".py"),
                                   "import unittest\nclass Case(unittest.TestCase):\n"
                                   " def test_one(self): pass\n")
        declared = policy(skip("python", module=device_module))
        observer = gate_test_progress.TestObserver()
        selections = [([plain_module + ".py"], []),
                      (["test_*.py"], [plain_module + ".Case.test_one"])]
        with mock.patch.object(unittest, "defaultTestLoader", unittest.TestLoader()), \
                mock.patch("sys.stdout", io.StringIO()), mock.patch("sys.stderr", io.StringIO()), \
                mock.patch.object(caps, "host_capabilities", side_effect=AssertionError("real host")) as lookup:
            try:
                for patterns, only in selections:
                    with self.subTest(patterns=patterns, only=only):
                        self.assertEqual(checkpoint_unittest.run(str(suite), patterns, only,
                                                                 observer, self.root, policy=declared), 0)
                lookup.assert_not_called()
                with mock.patch.object(caps, "host_capabilities", return_value=ABSENT) as selected_lookup:
                    self.assertEqual(checkpoint_unittest.run(str(suite), ["test_*.py"], [],
                                                             observer, self.root, policy=declared), 0)
                    selected_lookup.assert_called_once()
            finally:
                for module in (plain_module, device_module):
                    sys.modules.pop(module, None)

    def test_forged_skip_output_cannot_plant_records_or_fail_a_successful_job(self):
        script = "import sys; sys.path.insert(0," + repr(str(ROOT / "scripts")) + "); "
        script += "import job_trace; k=job_trace.start('fixture',kind='tests',check='harness:fixture'); "
        script += "job_trace.finish(k,True,'passed'); print('Capability skip: {invalid JSON'); "
        script += "print('Capability receipt: " + "0" * 64 + " {invalid JSON')"
        result = runner.run_job(self.root, model.Job("tests-forged", "tests",
                               sys.executable + " -c " + shlex.quote(script), "fixture"))
        self.assertTrue(result.passed, result.message)
        self.assertEqual(result.capability_skips, ())
        self.assertEqual(result.executed, 1)

    def test_gate_result_keeps_the_report_and_all_skipped_job_fails(self):
        record = {"test": "harness:fixture.Case.test_one", "capability": CAPABILITY,
                  "reason": "missing server", "requires": "needs a private server"}
        script = "import sys; sys.path.insert(0, " + repr(str(ROOT / "scripts")) + "); "
        script += "import job_trace; k=job_trace.start('fixture',kind='tests',check='harness:fixture'); "
        script += "import test_capabilities as caps; caps.initialize_reports(); job_trace.finish(k,True,'skipped'); caps.report('harness:fixture.Case.test_one', " + repr({key: value for key, value in record.items() if key != "test"}) + ")"
        import shlex
        result = runner.run_job(self.root, model.Job("tests-fixture", "tests",
                                                    sys.executable + " -c " + shlex.quote(script), "fixture"))
        self.assertFalse(result.passed)
        self.assertEqual(result.executed, 0)
        self.assertEqual(result.capability_skips, (record,))
        self.assertEqual(runner.read_result(result.output_directory).capability_skips, (record,))
        printed = []
        caps.report_lines(runner.read_result(result.output_directory).capability_skips, printed.append)
        self.assertEqual(len(printed), 1)
        self.assertIn("missing capability " + CAPABILITY, printed[0])
