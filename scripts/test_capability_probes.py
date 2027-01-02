"""Host capability probes (`KINDS`): `validate` must be tree-only, and `read` returns `{available:
false}` only for genuine absence—errors, crashes, and timeouts return `{broken: reason}`.
"""
from dataclasses import dataclass
from collections.abc import Callable
from typing import Literal
import json
import os
from pathlib import Path
import re
import subprocess
import sys


@dataclass(frozen=True)
class ProbeResult:
    status: Literal['available', 'absent', 'broken']
    reason: str = ''

    def document(self):
        if self.status == 'broken':
            return {'broken': self.reason}
        return {'available': True} if self.status == 'available' else {'available': False, 'reason': self.reason}


def broken(error):
    return ProbeResult('broken', ' '.join(str(error).split())[:2000] or type(error).__name__).document()


@dataclass(frozen=True)
class Probe:
    validate: Callable
    read: Callable


def vulkan_manifests(*, root=Path('/'), environment=None):
    """Follows Khronos `LoaderDriverInterface.md` Driver Discovery precedence (overrides replace
    defaults; additions precede XDG/system dirs) and inspects directory entries including
    dangling/invalid manifests so broken installs fail rather than skip.
    """
    environment = os.environ if environment is None else environment
    def rooted(path):
        path = Path(path)
        return root / str(path).lstrip('/') if path.is_absolute() else path
    override = next((environment[name] for name in ('VK_DRIVER_FILES', 'VK_ICD_FILENAMES')
                     if environment.get(name)), None)
    paths = []
    if override:
        paths.extend(override.split(':'))
    else:
        paths.extend(environment.get('VK_ADD_DRIVER_FILES', '').split(':'))
        home = environment.get('HOME', str(Path.home()))
        directories = [environment.get('XDG_CONFIG_HOME') or home + '/.config',
                       *(environment.get('XDG_CONFIG_DIRS') or '/etc/xdg').split(':'),
                       '/usr/local/etc', '/etc',
                       environment.get('XDG_DATA_HOME') or home + '/.local/share',
                       *(environment.get('XDG_DATA_DIRS') or '/usr/local/share:/usr/share').split(':')]
        paths.extend(path + '/vulkan/icd.d' for path in directories if path)
    manifests = []
    for path in dict.fromkeys(path for path in paths if path):
        candidate = rooted(path)
        if candidate.is_dir():
            manifests.extend(entry for entry in candidate.iterdir() if entry.name.endswith('.json'))
        elif os.path.lexists(candidate):
            manifests.append(candidate)
    return manifests


def validate_kvm(declaration):
    if declaration != {"kind": "kvm"}:
        raise ValueError("KVM probe accepts only its kind")


def read_kvm(_declaration):
    import os
    import stat
    import fcntl
    from test_capabilities import CapabilityError, require
    try:
        metadata = os.stat("/dev/kvm", follow_symlinks=False)
        require(stat.S_ISCHR(metadata.st_mode), "/dev/kvm is not a character device")
        descriptor = os.open("/dev/kvm", os.O_RDWR | os.O_CLOEXEC | os.O_NOFOLLOW)
    except FileNotFoundError:
        return {"available": False, "reason": "this test environment exposes no KVM device"}
    except PermissionError:
        return {"available": False, "reason": "this test environment grants no KVM device access"}
    try:
        require(fcntl.ioctl(descriptor, 0xAE00, 0) == 12, "KVM reported an unsupported API version")
    except OSError as error:
        raise CapabilityError(f"KVM API probe failed: {error}") from error
    finally:
        os.close(descriptor)
    return {"available": True}


#: Colon-separated sandbox devices set by `SDScheduler` on probes and jobs so planning probes see
#: what the running service (including older services passing fewer) provides.
JOB_DEVICES_ENV = "SEEDDESK_JOB_SANDBOX_DEVICES"
NETWORK_TAP_DEVICE = "/dev/net/tun"


def validate_network_tap(declaration):
    if declaration != {"kind": "network-tap"}:
        raise ValueError("network tap probe accepts only its kind")


def read_network_tap(_declaration, *, environment=None):
    import os
    import stat
    from test_capabilities import require
    environment = os.environ if environment is None else environment
    if NETWORK_TAP_DEVICE not in (environment.get(JOB_DEVICES_ENV) or "").split(":"):
        return {"available": False,
                "reason": "the Test Worker Pool passes no network tap device into its jobs"}
    try:
        metadata = os.stat(NETWORK_TAP_DEVICE, follow_symlinks=False)
        require(stat.S_ISCHR(metadata.st_mode), f"{NETWORK_TAP_DEVICE} is not a character device")
        descriptor = os.open(NETWORK_TAP_DEVICE, os.O_RDWR | os.O_CLOEXEC | os.O_NOFOLLOW)
    except FileNotFoundError:
        return {"available": False, "reason": "this machine has no network tap device"}
    except PermissionError:
        return {"available": False, "reason": "this account may not open the network tap device"}
    os.close(descriptor)
    return {"available": True}


def validate_xattrs(declaration):
    if declaration != {"kind": "user-xattrs"}:
        raise ValueError("user-xattrs probe accepts only its kind")


def read_xattrs(_declaration):
    import os
    import errno
    import tempfile
    from test_capabilities import CapabilityError
    with tempfile.TemporaryDirectory(prefix="cap-xattrs-") as directory:
        try:
            os.setxattr(directory, "user.seeddesk-capability", b"fixture")
        except OSError as error:
            if error.errno == errno.EOPNOTSUPP:
                return {"available": False, "reason": "the fixture filesystem supports no user extended attributes"}
            raise CapabilityError(f"user attribute probe failed: {error}") from error
        if os.getxattr(directory, "user.seeddesk-capability") != b"fixture":
            raise CapabilityError("user attribute probe returned a different value")
    return {"available": True}


def validate_private_pulse_server(declaration):
    if set(declaration) != {'kind', 'backend'} or declaration['backend'] not in ('pulse', 'pipewire'):
        raise ValueError('private-pulse-server probe needs only its kind and a pulse or pipewire backend')


def read_private_pulse_server(declaration):
    from private_pulse_server import backend_executables, ExecutableAbsent
    try:
        backend_executables(declaration['backend'])
    except ExecutableAbsent as error:
        return {'available': False, 'reason': str(error)}
    return {'available': True}


def validate_delegated_test_cgroups(declaration):
    if declaration != {"kind": "delegated-test-cgroups"}:
        raise ValueError("delegated-test-cgroups accepts only its kind")


def _default_background_cgroup() -> Path:
    return Path("/sys/fs/cgroup/system.slice/seeddesk-background-work.service")


def read_delegated_test_cgroups(_declaration, *, environment=None, host=None):
    """Checks cgroup delegation before admission without creating cgroups or reading an admitted
    job's hidden parent (even standalone); global cgroup-v2 support is insufficient and
    post-admission provisioning remains a strict fixture check.
    """
    import stat
    from test_capabilities import require

    environment = os.environ if environment is None else environment
    declared = environment.get("SEEDDESK_TEST_WORKER_CGROUP")
    if declared:
        group = Path(declared)
    elif host is not None and hasattr(host, "background_group"):
        group = host.background_group()
    else:
        group = _default_background_cgroup()
    try:
        entry = group.stat(follow_symlinks=False)
    except FileNotFoundError:
        return {'available': False, 'reason': 'the Test Worker Pool has no delegated cgroup in this environment'}
    require(stat.S_ISDIR(entry.st_mode), 'the Test Worker Pool delegation is not a directory')
    processes = (group / 'cgroup.procs').stat(follow_symlinks=False)
    require(stat.S_ISREG(processes.st_mode), 'the Test Worker Pool process control is not a regular kernel file')
    controllers = (group / 'cgroup.subtree_control').read_text(encoding='ascii').split()
    if 'memory' not in controllers:
        return {'available': False, 'reason': 'the Test Worker Pool delegation enables no memory controller for children'}
    # Match Host.delegated's actual child-creation and process-move permissions,
    # with strict reads above so I/O failures never manufacture an absence.
    if (not os.access(group, os.W_OK | os.X_OK, effective_ids=True)
            or not os.access(group / 'cgroup.procs', os.W_OK, effective_ids=True)):
        return {'available': False, 'reason': 'this account has no writable Test Worker Pool child delegation'}
    try:
        retirement = (group / 'cgroup.kill').stat(follow_symlinks=False)
    except FileNotFoundError:
        return {'available': False, 'reason': 'the kernel exposes no cgroup subtree retirement control'}
    require(stat.S_ISREG(retirement.st_mode), 'the cgroup subtree retirement control is not a regular kernel file')
    return {'available': True}


def validate_installed_cups_scheduler_access(declaration):
    if declaration != {"kind": "installed-cups-scheduler-access"}:
        raise ValueError("installed-cups-scheduler-access accepts only its kind")


def read_installed_cups_scheduler_access(_declaration):
    from private_pulse_server import verified_path, ExecutableAbsent
    try:
        # The ordered aliases match PrintingServices' trusted scheduler lookup.
        # Resolve metadata first: root-only mode is genuine account absence,
        # while an unsafe, dangling or non-executable installed path is broken.
        path = verified_path(['/usr/sbin/cupsd', '/usr/bin/cupsd'], account_access=False)
    except ExecutableAbsent:
        return {'available': False, 'reason': 'no installed CUPS scheduler exists at the known aliases'}
    if not os.access(path, os.R_OK | os.X_OK, effective_ids=True):
        return {'available': False,
                'reason': 'the ordinary account cannot read and execute the installed CUPS scheduler for a private copy'}
    return {'available': True}


def validate_apparmor_policy_parser(declaration):
    if declaration != {"kind": "apparmor-policy-parser"}:
        raise ValueError("apparmor-policy-parser accepts only its kind")


def read_apparmor_policy_parser(_declaration):
    from private_pulse_server import verified_path, ExecutableAbsent
    try:
        # Same ordered aliases as the scratch-root syntax check. Relocation
        # is available; unsafe aliases and installed but unusable tools fail.
        path = verified_path(['/usr/sbin/apparmor_parser', '/usr/bin/apparmor_parser'])
    except ExecutableAbsent:
        return {'available': False, 'reason': 'no AppArmor policy parser is installed at the known aliases'}
    result = subprocess.run([path, '--version'], stdin=subprocess.DEVNULL,
                            capture_output=True, text=True, timeout=30, check=False)
    if result.returncode != 0:
        return broken(f'installed AppArmor policy parser {path} exited {result.returncode}: '
                      + result.stderr[-1000:])
    return {'available': True}


def validate_archive_rar4(declaration):
    if declaration != {"kind": "system-7zip-rar4"}:
        raise ValueError("system-7zip-rar4 accepts only its kind")


def read_archive_rar4(_declaration):
    """Query the same required system engine as archive extraction.

    Only a complete successful format inventory without Rar proves absence.
    Missing/broken packages or unrecognized output must not hide test failures.
    Rar5 alone does not supply the RAR4 stored multi-volume fixture decoder.
    """
    from private_pulse_server import verified_path
    from test_capabilities import require
    path = verified_path(['/usr/bin/7z'], label='system archive engine')
    result = subprocess.run([path, 'i'], stdin=subprocess.DEVNULL,
                            capture_output=True, text=True, encoding='utf-8',
                            env={**os.environ, 'LC_ALL': 'C'}, timeout=30, check=False)
    require(result.returncode == 0 and not result.stderr.strip(),
            f'system archive engine inventory failed (status {result.returncode})')
    require(len(result.stdout) <= 128 * 1024, 'system archive engine inventory is oversized')
    require(re.search(r'^7-Zip \d+\.\d+ ', result.stdout, re.MULTILINE),
            'system archive engine inventory has no version banner')
    require(result.stdout.count('\nFormats:\n') == 1 and result.stdout.count('\nCodecs:\n') == 1,
            'system archive engine inventory has no complete format table')
    require(result.stdout.count('\nHashers:\n') == 1
            and result.stdout.split('\nCodecs:\n', 1)[1].split('\nHashers:\n', 1)[0].strip()
            and result.stdout.split('\nHashers:\n', 1)[1].strip(),
            'system archive engine inventory has an incomplete codec table')
    formats = result.stdout.split('\nFormats:\n', 1)[1].split('\nCodecs:\n', 1)[0]
    names = set()
    for line in formats.splitlines():
        if not line.strip():
            continue
        fields = line.split()
        if fields[0].isdigit():
            fields.pop(0)  # Loaded-library index, omitted by built-in handlers.
        require(fields and re.fullmatch(r'[A-Za-z.+]{22,23}', fields[0]),
                'system archive engine inventory has an unrecognized format row')
        fields.pop(0)  # Handler flags; update-capable formats also print property flags.
        if fields and re.fullmatch(r'[w.][u.][d.][nm.][0-9]', fields[0]):
            fields.pop(0)
        require(len(fields) >= 2 and re.fullmatch(r'[A-Za-z0-9]+', fields[0]),
                'system archive engine inventory has an incomplete format row')
        names.add(fields[0])
    require({'7z', 'zip'} <= names, 'system archive engine inventory lacks required base formats')
    if 'Rar' in names:
        return {'available': True}
    return {'available': False,
            'reason': 'the installed system 7-Zip format inventory has no RAR4 decoder (Rar); '
                      'stored multi-volume RAR extraction is unavailable'}


def validate_compiler_trace(declaration):
    if declaration != {"kind": "compiler-trace"}:
        raise ValueError("compiler-trace accepts only its kind")


def read_compiler_trace(_declaration):
    import compiler_trace
    result = compiler_trace.availability()
    if result.broken:
        return broken(result.reason)
    return ({'available': True} if result.tracer else
            {'available': False, 'reason': result.reason})


KINDS = {"apparmor-policy-parser": Probe(validate_apparmor_policy_parser, read_apparmor_policy_parser),
         "system-7zip-rar4": Probe(validate_archive_rar4, read_archive_rar4),
         "compiler-trace": Probe(validate_compiler_trace, read_compiler_trace),
         "delegated-test-cgroups": Probe(validate_delegated_test_cgroups, read_delegated_test_cgroups),
         "installed-cups-scheduler-access": Probe(validate_installed_cups_scheduler_access, read_installed_cups_scheduler_access),
         "private-pulse-server": Probe(validate_private_pulse_server, read_private_pulse_server),
         "kvm": Probe(validate_kvm, read_kvm), "network-tap": Probe(validate_network_tap, read_network_tap),
         "user-xattrs": Probe(validate_xattrs, read_xattrs)}


def validate(declaration):
    if not isinstance(declaration, dict) or not isinstance(declaration.get("kind"), str):
        raise ValueError("probe needs a registered kind")
    kind = declaration["kind"]
    if kind not in KINDS:
        raise ValueError(f"unknown capability probe kind {kind!r}")
    KINDS[kind].validate(declaration)


def read(declaration):
    validate(declaration)
    try:
        return KINDS[declaration["kind"]].read(declaration)
    except Exception as error:
        return broken(error)


def read_subprocess(declaration):
    """Run probes outside a gate or Python runner that later forks tests."""
    validate(declaration)
    environment = dict(os.environ)
    environment.pop('SEEDDESK_TEST_FIXTURE_IDENTITIES', None)
    try:
        completed = subprocess.run(
            [sys.executable, '-I', '-B', str(Path(__file__).resolve()), json.dumps(declaration)],
            env=environment, capture_output=True, text=True, timeout=60, check=False)
        if completed.returncode:
            return broken(f"{declaration['kind']} probe ended with status {completed.returncode}: "
                          + completed.stderr.strip()[-1000:])
        return json.loads(completed.stdout)
    except Exception as error:
        return broken(error)


if __name__ == '__main__':
    # Isolated Python omits this script's directory from its import search.
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    print(json.dumps(read(json.loads(sys.argv[1]))))
