"""No test starts a program that asks for admission without a grant of its own: a `make tree-check` rule.

`scripts/cargo.sh` compiles at once only inside a job the Test Worker Pool admitted
(`SEEDDESK_TEST_WORKER_CPUS`); outside one it asks a pool (`sdscheduler_client.py run`), and every
pool but a stand-in's reads the machine: its CPU load, the desktop's stalls, its free memory and
disk. A test that starts the wrapper with the environment it was itself started with hands it
whatever its shell held: in a gate the job's admission, so nothing waits; run by hand none, so
`test_process_scope.RealCargoTests` waited for a busy server's pool until its own 1800 seconds
ran out. `make`, the Test Jobs tool and `seeddeskctl` reach the same pool or the scheduler.

Unadmitted, such a program asks a pool that reads the machine whenever what it starts is real, in a
gate and by hand alike; with the shell's admission, the outcome depends on the shell. This rule
names, before anything runs, every start of such a program that does not carry a grant of the
test's own, so that the test is written with one (`fixture_run`, `own_admission`) or, where its
subject is the unadmitted path, through `fixture_run(..., unadmitted_through=...)`, which proves
first that what the command would ask is a stand-in of the test's. `make tree-check`, which
runs first in every gate, the Flake Gate and the flake hunt, runs it (`scripts/test_jobs.py
check`). `tests/vm/test_fixture_admission_check.py` tests it and holds the repository to it.

What it refuses
===============

In a Python test under `tests/` (`counted_wait_check.scanned` says which files; the scenario
tools under `tools/` drive a guest's own scheduler on purpose, and the provider doubles are left
out, as "What it leaves out" says), a call that starts a process —
`run`, `Popen`, `call`, `check_call` or `check_output` of `subprocess`,
`create_subprocess_exec` or `create_subprocess_shell` of `asyncio`, an `exec*` or `spawn*` of
`os`, each under the name the file imports it as — whose command names one of `PROGRAMS`
(`cargo.sh`, `make`, `sdscheduler_client.py`, `test_jobs.py`, `seeddeskctl`), unless its `env=`
is built by calling a name the file binds from `own_admission` (`with own_admission(...) as
admitted`, or `admitted = ...(own_admission(...))`): a grant of the test's own. `own_admission` and
`unadmitted_environment` count only as the file imports them from tests/vm/pool_host_stand_in.py
(`HELPERS`), never as a function of the file's own of that name. Everything else
is a finding, each named by what it hands the program: the shell's admission (no `env=`, or the
whole of `os.environ`), a forged one (the admission variable, `SEEDDESK_TEST_WORKER_CPUS` or an
`ADMITTED_ENV`, set to anything but the empty string), none at all (a fresh environment, or one
that sets the admission empty, filters it out with `!=`/`not in`, or removes it with `pop`/`del`),
or an environment the rule cannot follow.

The environment is read through dict displays, `dict(...)`, `.copy()`, a comprehension over
`.items()`, `|`, `a if c else b`, names assigned in the function or the module (and what the
function `update`s them with or stores in them), loop names over a display (unpacked too), what a
function of the same file returns for the arguments of the call, every assignment of a `self`
attribute in the class and its bases in the file, and a parameter of the enclosing function through every call of that
function in the same file (by its name, or as an attribute: `self.name(...)`), with the
parameter's default where a call passes none. A start is accepted only when every way its
environment can be built carries the grant. There is no exemption mark and no list of sites.
Run such a command with `fixture_run` (`tests/vm/pool_host_stand_in.py`), which this rule does
not read as a start: it gives the command a grant of the test's own, or, with
`unadmitted_through=`, runs it unadmitted after proving that the named files lie in the
checkout the command runs in (make's and git's `-C` read; a shell's `-c` line or a command given
as one string, which may change directory, refused) and are stand-ins of the test's (not the real program, a fixture
copy of it, or a copy that keeps most of its lines), that the checkout's requester
(`scripts/sdscheduler_client.py`, through which every way there reaches the scheduler)
is absent or one of them, that a checkout without one names no installed scheduler, and that
the environment carries no admission; a start that cannot go through `fixture_run` (a `Popen`)
takes `env=unadmitted_environment(environment, command, *stand_ins, cwd=...)`, which proves the
same.

How it reads the command: it is the call's first argument (or `args=`). In a list or tuple, the
program is its first element; after an interpreter (`sys.executable`, `python`, `python3`) and
its options, the element after them; after a prefix program (`env` with its options and
assignments, `nice`, `ionice`, `timeout` with its duration, `setsid`, `taskset` with its CPU
list, `stdbuf`, `chrt` with its priority), the element after them; after a shell (`sh`, `bash`,
`dash`) with `-c`, the program a shell line names. An element names a program by the last piece
of text it is built from (`root / "scripts/cargo.sh"`, `f"{root}/scripts/cargo.sh"`, `os.fspath`
around either). A command given as one string, and a shell line, name a program where its name
stands in them as a word. A name holding a command, an element or an environment is followed to
its last assignment above the call in the same function, then in the module; `self.<name>` to
every assignment of it in the class.

What it leaves out
==================

The provider doubles, `PROVIDER_DOUBLES`: the set is the product's own `PROVIDER_DOUBLES` in
crates/seeddesk-mutator/src/frontend/headless/hosted.rs, which `tests/vm/test_fixture_admission_check.py`
holds this one equal to; it is not a list of exempt sites. Until an install carries hosted.rs's
mapping to `py-gate-lanes-4`, a change to hosted.rs's list alone does not rerun that test, so the
full gate is the first to see a mismatch. They are not run by a test: the hosted
Mutator tests copy them alone into a HOME of the test's own, where the chat host starts them as its
provider inside the agent's sandbox, and a VM guest installs them under
/usr/share/seeddesk-vm-doubles. Neither place holds this repository's test helpers, so the repair
this rule asks for, `fixture_run` or `own_admission` from `tests/vm/pool_host_stand_in.py`, cannot be
imported there (`fake_codex.py`'s workspace `make` failed so), and no grant of a test's own exists
there to give. What a double starts runs as an agent's command would: `scripts/cargo.sh` in the
chat's own worktree, unadmitted, hands a command to the chat's broker, but a build, a `--no-run`
test build or a benchmark stays in the sandbox and asks `sdscheduler_client.py run` for the pool of
the checkout it runs in, which reads the machine's load (in a guest, the guest's own).

What it cannot see
==================

A command built elsewhere and passed in (a helper's return value, an attribute of another
object), a start through a helper of the test's own
(`def start(*command): subprocess.run(command)`, `self.start(command)`), `python -m test_jobs`,
programs reached through another script or a Makefile of the test's own, a prefix program it
does not know (`bwrap`, `flock`, `systemd-run`, `unshare`, `xvfb-run`), code held in strings, and
a Rust test's fixture or provider double.
"""

from __future__ import annotations

import ast
import os
from pathlib import Path
import re
import sys
from typing import Iterable

if os.fspath(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
import counted_wait_check  # noqa: E402
from tree_check_rule import TreeCheckRule, own_nodes  # noqa: E402

#: The programs that ask SDScheduler for admission when nothing admitted them.
PROGRAMS = ("cargo.sh", "make", "sdscheduler_client.py", "test_jobs.py", "seeddeskctl")
#: The provider doubles the hosted Mutator tests copy into a chat's HOME (`PROVIDER_DOUBLES` in
#: crates/seeddesk-mutator/src/frontend/headless/hosted.rs, held equal by a test) and a VM guest installs:
#: programs of the agent's sandbox, which holds none of this repository's test helpers ("What it leaves out").
PROVIDER_DOUBLES = ("tests/vm/fake_codex.py", "tests/vm/fake_claude.py",
                    "tests/vm/fake_agy.py", "tests/vm/fake_pi.py",
                    "tests/vm/fake_provider_timing.py", "tests/vm/fake_mcp.py")
#: Programs that run the next element of the command: their own options are skipped.
INTERPRETERS = ("python", "python3")
#: Programs that run a command given after their own options, assignments and one leading value.
PREFIXES = ("env", "nice", "ionice", "timeout", "setsid", "taskset", "stdbuf", "chrt")
#: The options of each prefix program that take the next element as their value.
PREFIX_VALUES = {"env": {"-u", "--unset", "-C", "--chdir", "-S", "--split-string"}, "nice": {"-n", "--adjustment"},
                 "ionice": {"-c", "--class", "-n", "--classdata", "-p", "--pid", "-P", "--pgid", "-u", "--uid"},
                 "timeout": {"-s", "--signal", "-k", "--kill-after"}, "setsid": set(), "taskset": {"-p", "--pid"},
                 "stdbuf": {"-i", "-o", "-e", "--input", "--output", "--error"}, "chrt": {"-T", "-P", "-D"}}
#: Shells, whose `-c` argument is a shell line.
SHELLS = ("sh", "bash", "dash")
#: The variable an admitted job carries (set in sdscheduler/src/host.cpp).
ADMISSION = "SEEDDESK_TEST_WORKER_CPUS"
RULE = ("a test that starts scripts/cargo.sh, make, scripts/sdscheduler_client.py, the Test Jobs tool or seeddeskctl "
        "without a grant of its own lets a pool reading the machine's load decide when the program starts, in a "
        "gate and by hand alike (RealCargoTests ran out of its 1800 seconds so): run it with `fixture_run` "
        "(tests/vm/pool_host_stand_in.py) or give it `env=` from `own_admission`; where the test is about the "
        "unadmitted path, run it with `fixture_run(..., unadmitted_through=<the stand-ins that keep it off every "
        "pool>)`")

__all__ = ["ADMISSION", "HELPERS", "INTERPRETERS", "PREFIXES", "PROGRAMS", "PROVIDER_DOUBLES", "RULE", "SHELLS",
           "findings", "scanned", "starts", "tree_findings", "working_tree_findings"]

_STARTERS = {"subprocess": {"run", "Popen", "call", "check_call", "check_output"},
             "asyncio": {"create_subprocess_exec", "create_subprocess_shell"}}
_FUNCTIONS = (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda)
_WORD = re.compile(r"(?:^|[\s/;&|(`'\"])(" + "|".join(re.escape(name) for name in PROGRAMS) + r")(?=$|[\s;&|)`'\"])")
#: A value a prefix program takes before the command: a number, a duration or a CPU list.
_VALUE = re.compile(r"^(?:0x[0-9a-fA-F]+|[0-9][0-9.,:-]*[smhd]?)$")


def scanned(paths: Iterable[str]) -> list[str]:
    """The Python tests under `tests/` (`counted_wait_check.scanned`); the scenario tools under `tools/` drive a
    guest's own scheduler on purpose, and the provider doubles run in a chat's agent sandbox."""
    return [path for path in counted_wait_check.scanned(list(paths))
            if path.startswith("tests/") and path not in PROVIDER_DOUBLES]


def _starter_names(tree: ast.Module) -> tuple[dict[str, set[str]], set[str], set[str]]:
    """The module aliases a start is reached through, the bare names imported as starts, and the names
    `os.environ` is imported as."""
    modules = {"subprocess": {"subprocess"}, "asyncio": {"asyncio"}, "os": {"os"}}
    bare, environ = set(), set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                if alias.name in modules:
                    modules[alias.name].add(alias.asname or alias.name)
        elif isinstance(node, ast.ImportFrom) and node.module in _STARTERS:
            bare.update(alias.asname or alias.name for alias in node.names if alias.name in _STARTERS[node.module])
        elif isinstance(node, ast.ImportFrom) and node.module == "os":
            bare.update(alias.asname or alias.name for alias in node.names
                        if alias.name.startswith(("exec", "spawn", "posix_spawn")))
            environ.update(alias.asname or alias.name for alias in node.names if alias.name == "environ")
    return modules, bare, environ


def _is_start(call: ast.Call, modules: dict[str, set[str]], bare: set[str]) -> bool:
    function = call.func
    if isinstance(function, ast.Name):
        return function.id in bare
    if not (isinstance(function, ast.Attribute) and isinstance(function.value, ast.Name)):
        return False
    owner, name = function.value.id, function.attr
    if owner in modules["os"] and name.startswith(("exec", "spawn", "posix_spawn")):
        return True
    return any(owner in modules[module] and name in names for module, names in _STARTERS.items())


def _texts(node: ast.AST) -> list[str]:
    """The pieces of text an expression is built from, in source order."""
    pieces = [item for item in ast.walk(node) if isinstance(item, ast.Constant) and isinstance(item.value, str)]
    pieces.sort(key=lambda item: (item.lineno, item.col_offset))
    return [item.value for item in pieces]


def _base(text: str) -> str:
    return text.rstrip("/").rsplit("/", 1)[-1]


def _assignments(scope: ast.AST) -> dict[str, list[tuple[int, ast.AST]]]:
    """What names are assigned in one scope, outside nested functions and classes, by line."""
    values: dict[str, list[tuple[int, ast.AST]]] = {}
    stack = list(ast.iter_child_nodes(scope))
    while stack:
        node = stack.pop()
        if isinstance(node, (*_FUNCTIONS, ast.ClassDef)):
            continue
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            values.setdefault(node.targets[0].id, []).append((node.lineno, node.value))
        elif isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name) and node.value is not None:
            values.setdefault(node.target.id, []).append((node.lineno, node.value))
        elif (isinstance(node, (ast.For, ast.AsyncFor)) and isinstance(node.target, ast.Name)
              and isinstance(node.iter, (ast.List, ast.Tuple))):
            # The loop's name holds one of the displayed values at a time.
            values.setdefault(node.target.id, []).append((node.lineno, ast.Starred(value=node.iter)))
        elif (isinstance(node, (ast.For, ast.AsyncFor)) and isinstance(node.target, (ast.Tuple, ast.List))
              and isinstance(node.iter, (ast.List, ast.Tuple))
              and all(isinstance(item, (ast.Tuple, ast.List)) and len(item.elts) == len(node.target.elts)
                      for item in node.iter.elts)):
            # Unpacked from a display of displays: each name holds its position of one of them.
            for index, target in enumerate(node.target.elts):
                if isinstance(target, ast.Name):
                    values.setdefault(target.id, []).append(
                        (node.lineno, ast.Starred(value=ast.Tuple(elts=[item.elts[index] for item in node.iter.elts]))))
        stack.extend(ast.iter_child_nodes(node))
    return values


def _parameters(function: ast.AST) -> set[str]:
    if not isinstance(function, _FUNCTIONS):
        return set()
    arguments = function.args
    names = {item.arg for item in (*arguments.posonlyargs, *arguments.args, *arguments.kwonlyargs)}
    names.update(item.arg for item in (arguments.vararg, arguments.kwarg) if item is not None)
    return names


class _Scope:
    """Where a start stands: its function, the class around it and the module, for following names."""

    def __init__(self, module: dict[str, list[tuple[int, ast.AST]]], function: ast.AST | None,
                 attributes: dict[str, list[ast.AST]]):
        self.function = function
        self.local = _assignments(function) if function is not None else {}
        self.module = module
        self.parameters = _parameters(function)
        self.attributes = attributes

    def before(self, name: str, line: int) -> ast.AST | None:
        for values in (self.local, self.module):
            earlier = [(at, value) for at, value in values.get(name, ()) if at < line or values is self.module]
            if earlier:
                return max(earlier, key=lambda item: item[0])[1]
        return None


def _attributes(owner: ast.ClassDef | None) -> dict[str, list[ast.AST]]:
    """What every method of a class assigns to `self.<name>`."""
    attributes: dict[str, list[ast.AST]] = {}
    if owner is not None:
        for node in ast.walk(owner):
            if isinstance(node, ast.Assign):
                for target in node.targets:
                    if (isinstance(target, ast.Attribute) and isinstance(target.value, ast.Name)
                            and target.value.id == "self"):
                        attributes.setdefault(target.attr, []).append(node.value)
    return attributes


def _element_text(element: ast.AST, scope: _Scope, line: int) -> list[str] | None:
    if isinstance(element, ast.Name):
        assigned = scope.before(element.id, line)
        if assigned is None:
            return None
        element = assigned
    texts = _texts(element)
    return texts or None


def _line_program(text: str) -> str | None:
    match = _WORD.search(text)
    return match.group(1) if match else None


def program(command: ast.AST, scope: _Scope, line: int) -> str | None:
    """The program of `PROGRAMS` a start's command names, or None."""
    if isinstance(command, ast.Name):
        assigned = scope.before(command.id, line)
        if assigned is None:
            return None
        command = assigned
    if isinstance(command, (ast.Constant, ast.JoinedStr)):
        return _line_program(" ".join(_texts(command)))
    if not isinstance(command, (ast.List, ast.Tuple)):
        return None
    elements: list[ast.AST] = []
    for element in command.elts:
        if isinstance(element, ast.Starred):
            assigned = scope.before(element.value.id, line) if isinstance(element.value, ast.Name) else None
            if not isinstance(assigned, (ast.List, ast.Tuple)) or elements:
                break
            elements.extend(assigned.elts)
        else:
            elements.append(element)
    skipping, shell, value_left, prefix, option_value = None, False, False, None, False
    for element in elements:
        if isinstance(element, ast.Starred):
            return None
        if (isinstance(element, ast.Attribute) and element.attr == "executable"
                and isinstance(element.value, ast.Name) and element.value.id == "sys"):
            skipping = "interpreter"
            continue
        texts = _element_text(element, scope, line)
        if texts is None:
            return None
        word = texts[-1]
        if shell:
            return _line_program(" ".join(texts))
        if option_value:
            option_value = False
            continue
        name = _base(word)
        if skipping == "shell" and word.startswith("-"):
            shell = "c" in word.lstrip("-")
            continue
        if word.startswith("-"):
            option_value = skipping == "prefix" and word in PREFIX_VALUES.get(prefix, ())
            continue
        if skipping == "prefix" and ("=" in word or (value_left and _VALUE.match(word))):
            continue
        if name in INTERPRETERS or name.startswith("python3."):
            skipping, value_left = "interpreter", False
            continue
        if name in PREFIXES:
            skipping, value_left, prefix = "prefix", True, name
            continue
        if name in SHELLS:
            skipping, value_left = "shell", False
            continue
        return name if name in PROGRAMS else None
    return None


#: The module that holds the grant and the proof (tests/vm/pool_host_stand_in.py).
HELPERS = "pool_host_stand_in"


def _helpers(tree: ast.Module) -> tuple[dict[str, str], set[str]]:
    """The names the file binds to `own_admission` and `unadmitted_environment` by importing them from `HELPERS`,
    and the names it imports that module as. A name the file also defines or assigns itself is neither: a function
    merely named like the helper proves nothing."""

    bound, modules = {}, set()
    for node in ast.walk(tree):
        if isinstance(node, ast.ImportFrom) and node.module == HELPERS:
            bound.update({alias.asname or alias.name: alias.name for alias in node.names
                          if alias.name in ("own_admission", "unadmitted_environment")})
        elif isinstance(node, ast.Import):
            modules.update(alias.asname or alias.name for alias in node.names if alias.name == HELPERS)
    own = {node.name for node in ast.walk(tree)
           if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef))}
    own.update(target.id for node in ast.walk(tree) if isinstance(node, (ast.Assign, ast.AnnAssign))
               for target in (node.targets if isinstance(node, ast.Assign) else [node.target])
               if isinstance(target, ast.Name))
    return {name: helper for name, helper in bound.items() if name not in own}, modules - own


def _calls_helper(function: ast.AST, helper: str, helpers: tuple[dict[str, str], set[str]]) -> bool:
    """Whether a call's function is `helper` of `HELPERS`, as the file imported it."""
    bound, modules = helpers
    if isinstance(function, ast.Name):
        return bound.get(function.id) == helper
    return (isinstance(function, ast.Attribute) and function.attr == helper and isinstance(function.value, ast.Name)
            and function.value.id in modules)


def _admission_names(tree: ast.Module, helpers: tuple[dict[str, str], set[str]]) -> set[str]:
    """The names the file binds to the function `own_admission` yields."""
    def own(node: ast.AST) -> bool:
        return any(isinstance(item, ast.Call) and _calls_helper(item.func, "own_admission", helpers)
                   for item in ast.walk(node))

    names = set()
    for node in ast.walk(tree):
        if isinstance(node, (ast.With, ast.AsyncWith)):
            names.update(item.optional_vars.id for item in node.items
                         if isinstance(item.optional_vars, ast.Name) and own(item.context_expr))
        elif isinstance(node, ast.Assign) and own(node.value):
            names.update(target.id for target in node.targets if isinstance(target, ast.Name))
    return names


def _names_admission(node: ast.AST) -> bool:
    return ((isinstance(node, ast.Constant) and node.value == ADMISSION)
            or (isinstance(node, ast.Attribute) and node.attr == "ADMITTED_ENV")
            or (isinstance(node, ast.Name) and node.id == "ADMITTED_ENV"))


def _settles(expression: ast.AST) -> str | None:
    """How an environment expression names the admission: "forged" where it sets a value that is not empty,
    "unadmitted" where it sets it empty or filters it out (`!=`, `not in`), None otherwise. A filter that keeps it
    (`==`, `in`) settles nothing."""
    seen = None
    for node in ast.walk(expression):
        pairs = []
        if isinstance(node, ast.Dict):
            pairs = [(key, value) for key, value in zip(node.keys, node.values) if key is not None]
        elif isinstance(node, ast.Call):
            pairs = [(ast.Constant(item.arg), item.value) for item in node.keywords if item.arg is not None]
        elif isinstance(node, ast.Compare):
            named = any(_names_admission(item) for item in (node.left, *node.comparators))
            if named and all(isinstance(op, (ast.NotEq, ast.NotIn)) for op in node.ops):
                seen = "unadmitted"
        elif (isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.Not) and isinstance(node.operand, ast.Call)
              and isinstance(node.operand.func, ast.Attribute) and node.operand.func.attr == "startswith"
              and len(node.operand.args) == 1 and isinstance(node.operand.args[0], ast.Constant)
              and isinstance(node.operand.args[0].value, str) and ADMISSION.startswith(node.operand.args[0].value)):
            # A filter that drops every name with the admission's prefix drops the admission.
            seen = "unadmitted"
        for key, value in pairs:
            if _names_admission(key):
                if not (isinstance(value, ast.Constant) and value.value == ""):
                    return "forged"
                seen = "unadmitted"
    return seen


def _changes_in_scope(name: str, scope: _Scope) -> tuple[str | None, list[ast.AST]]:
    """What the function does to the environment held in `name` after building it: "unadmitted" where it removes
    the admission or sets it empty, "forged" where it sets another value, and the mappings it `update`s it with."""
    if scope.function is None:
        return None, []
    settled, merged = None, []
    for node in ast.walk(scope.function):
        if (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                and isinstance(node.func.value, ast.Name) and node.func.value.id == name):
            if node.func.attr == "pop" and node.args and _names_admission(node.args[0]):
                settled = settled or "unadmitted"
            elif node.func.attr == "update":
                merged.extend(node.args)
                if node.keywords:
                    merged.append(ast.Dict(keys=[None if item.arg is None else ast.Constant(item.arg)
                                                 for item in node.keywords],
                                           values=[item.value for item in node.keywords]))
        targets = node.targets if isinstance(node, (ast.Assign, ast.Delete)) else ()
        for target in targets:
            if (isinstance(target, ast.Subscript) and isinstance(target.value, ast.Name) and target.value.id == name
                    and _names_admission(target.slice)):
                if isinstance(node, ast.Delete) or (isinstance(node.value, ast.Constant) and node.value.value == ""):
                    settled = settled or "unadmitted"
                else:
                    return "forged", merged
    return settled, merged


def _is_environ(node: ast.AST, environ: set[str]) -> bool:
    return ((isinstance(node, ast.Attribute) and node.attr == "environ" and isinstance(node.value, ast.Name)
             and node.value.id == "os") or (isinstance(node, ast.Name) and node.id in environ))


class _File:
    """What the rule knows of one file: its module's names, the environment's names, the names bound to
    `own_admission`'s grant, and every call with the scope it stands in, for following a parameter to its callers."""

    def __init__(self, tree: ast.Module, environ: set[str], admissions: set[str]):
        self.module = _assignments(tree)
        self.environ = environ
        self.admissions = admissions
        self.scopes: dict[ast.AST, _Scope] = {}
        self.calls: list[tuple[ast.Call, _Scope]] = []
        self.functions: dict[str, list[ast.AST]] = {}

        classes = {node.name: node for node in ast.walk(tree) if isinstance(node, ast.ClassDef)}

        def inherited(owner: ast.ClassDef, seen: frozenset = frozenset()) -> dict[str, list[ast.AST]]:
            """A class's `self` attributes with those of its bases defined in the same file."""
            attributes = {name: list(values) for name, values in _attributes(owner).items()}
            for base in owner.bases:
                if isinstance(base, ast.Name) and base.id in classes and base.id not in seen:
                    for name, values in inherited(classes[base.id], seen | {owner.name}).items():
                        attributes.setdefault(name, []).extend(values)
            return attributes

        def visit(node: ast.AST, scope: _Scope, attributes: dict[str, list[ast.AST]]) -> None:
            for child in ast.iter_child_nodes(node):
                if isinstance(child, _FUNCTIONS):
                    inner = _Scope(self.module, child, attributes)
                    self.scopes[child] = inner
                    if not isinstance(child, ast.Lambda):
                        self.functions.setdefault(child.name, []).append(child)
                    visit(child, inner, attributes)
                elif isinstance(child, ast.ClassDef):
                    owned = inherited(child)
                    visit(child, _Scope(self.module, None, owned), owned)
                else:
                    if isinstance(child, ast.Call):
                        self.calls.append((child, scope))
                    visit(child, scope, attributes)

        self.top = _Scope(self.module, None, {})
        visit(tree, self.top, {})

    def callers(self, function: ast.AST) -> list[tuple[ast.Call, _Scope]]:
        name = getattr(function, "name", None)
        return [(call, scope) for call, scope in self.calls
                if name is not None and ((isinstance(call.func, ast.Name) and call.func.id == name)
                                         or (isinstance(call.func, ast.Attribute) and call.func.attr == name))]


def _argument(function: ast.AST, parameter: str, call: ast.Call) -> ast.AST | None:
    """The expression a call passes for `parameter`, None where it passes none, or a `**` dict display (keys
    None splat a mapping) for the function's `**` parameter. "unknown" stands for what cannot be told."""
    arguments = function.args
    named = [item.arg for item in (*arguments.posonlyargs, *arguments.args, *arguments.kwonlyargs)]
    if arguments.kwarg is not None and arguments.kwarg.arg == parameter:
        extra = [item for item in call.keywords if item.arg not in named]
        return ast.Dict(keys=[None if item.arg is None else ast.Constant(item.arg) for item in extra],
                        values=[item.value for item in extra])
    if arguments.vararg is not None and arguments.vararg.arg == parameter:
        return ast.Constant("unknown")
    for item in call.keywords:
        if item.arg == parameter:
            return item.value
    positional = [item.arg for item in (*arguments.posonlyargs, *arguments.args)]
    if positional and positional[0] in ("self", "cls") and isinstance(call.func, ast.Attribute):
        positional = positional[1:]
    if any(isinstance(item, ast.Starred) for item in call.args) or any(item.arg is None for item in call.keywords):
        return ast.Constant("unknown")
    if parameter in positional and positional.index(parameter) < len(call.args):
        return call.args[positional.index(parameter)]
    return None


def _default(function: ast.AST, parameter: str) -> ast.AST | None:
    arguments = function.args
    positional = [item.arg for item in (*arguments.posonlyargs, *arguments.args)]
    defaults = dict(zip(positional[len(positional) - len(arguments.defaults):], arguments.defaults))
    defaults.update({item.arg: value for item, value in zip(arguments.kwonlyargs, arguments.kw_defaults)
                     if value is not None})
    return defaults.get(parameter)


def _combine(verdicts: list[str], settled: str | None) -> str:
    """One verdict for an environment from those of what it is built of (`verdicts`) and what it does to the
    admission itself (`settled`): a forged part forges it; clearing the admission leaves it unadmitted whatever
    it was built of; otherwise a part from the shell, one the rule cannot follow, or one without an admission
    decides; only when every part carries a grant of the test's own is it "own"."""
    if "forged" in verdicts or settled == "forged":
        return "forged"
    if settled == "unadmitted":
        return "unadmitted"
    for verdict in ("shell", "unknown", "unadmitted", "fresh"):
        if verdict in verdicts:
            return verdict
    return "own" if verdicts else "fresh"


def _environment(expression: ast.AST | None, scope: _Scope, line: int, file: _File, depth: int = 0,
                 bindings: dict | None = None, following: frozenset = frozenset()) -> str:
    """What an environment expression hands the program: "own" (accepted), or "fresh", "unadmitted", "shell",
    "forged" or "unknown" (refused). It reads dict displays, `dict(...)`, `.copy()`, comprehensions over
    `.items()`, `|`, names assigned in the function or the module (and what the function `update`s them with),
    loop names over a display, `self` attributes, what a function of the same file returns for the arguments of
    this call, and a parameter through the call that bound it or through every call of its function in the
    file."""
    bindings = bindings or {}
    if expression is None or (isinstance(expression, ast.Constant) and expression.value is None):
        return "shell"
    if isinstance(expression, ast.Constant) and expression.value == "unknown":
        return "unknown"
    if depth > 8:
        return "unknown"
    settled = _settles(expression)

    def follow(node: ast.AST, where: _Scope = scope, at: int = line, bound: dict | None = None,
               seen: frozenset = following) -> str:
        return _environment(node, where, at, file, depth + 1, bindings if bound is None else bound, seen)

    if _is_environ(expression, file.environ):
        return _combine(["shell"], settled)
    if isinstance(expression, ast.Starred) and isinstance(expression.value, (ast.List, ast.Tuple)):
        return _combine([follow(item) for item in expression.value.elts], settled)
    if isinstance(expression, ast.Dict):
        return _combine([follow(value) for key, value in zip(expression.keys, expression.values) if key is None],
                        settled)
    if isinstance(expression, ast.IfExp):
        return _combine([follow(expression.body), follow(expression.orelse)], settled)
    if isinstance(expression, ast.BinOp) and isinstance(expression.op, ast.BitOr):
        return _combine([follow(expression.left), follow(expression.right)], settled)
    if isinstance(expression, ast.DictComp):
        source = expression.generators[0].iter if len(expression.generators) == 1 else None
        if (isinstance(source, ast.Call) and isinstance(source.func, ast.Attribute)
                and source.func.attr == "items" and not source.args):
            return _combine([follow(source.func.value)], settled)
        return _combine(["unknown"], settled)
    if isinstance(expression, ast.Call):
        function = expression.func
        if isinstance(function, ast.Name) and function.id in file.admissions:
            return _combine(["own"], settled)
        if _calls_helper(function, "unadmitted_environment", file.helpers):
            # Unadmitted behind stand-ins the helper proves first (tests/vm/pool_host_stand_in.py).
            return "own"
        if isinstance(function, ast.Name) and function.id == "dict":
            parts = [follow(expression.args[0])] if expression.args else []
            parts += [follow(item.value) for item in expression.keywords if item.arg is None]
            return _combine(parts, settled)
        if isinstance(function, ast.Attribute) and function.attr == "copy" and not expression.args:
            return _combine([follow(function.value)], settled)
        name = function.id if isinstance(function, ast.Name) else (
            function.attr if isinstance(function, ast.Attribute) and isinstance(function.value, ast.Name)
            and function.value.id in ("self", "cls") else None)
        defined = file.functions.get(name, []) if name is not None else []
        if len(defined) == 1 and id(defined[0]) not in following:
            helper = defined[0]
            inner = file.scopes[helper]
            bound = dict(bindings)
            for parameter in inner.parameters:
                passed = _argument(helper, parameter, expression)
                bound[(id(helper), parameter)] = ((passed, scope, line) if passed is not None
                                                  else (_default(helper, parameter), inner, helper.lineno))
            returned = [node.value for node in _own_nodes(helper) if isinstance(node, ast.Return)]
            return _combine([follow(value, inner, value.lineno, bound, following | {id(helper)})
                             for value in returned] or ["shell"], settled)
        return _combine(["unknown"], settled)
    if isinstance(expression, ast.Name):
        changed, merged = _changes_in_scope(expression.id, scope)
        settled = changed if changed == "forged" or settled is None else settled
        parts = [follow(value) for value in merged]
        function = scope.function
        key = (id(function), expression.id)
        assigned = scope.before(expression.id, line)
        if assigned is not None:
            return _combine([follow(assigned), *parts], settled)
        if function is not None and expression.id in scope.parameters:
            if key in bindings:
                passed, where, at = bindings[key]
                return _combine([follow(passed, where, at) if passed is not None else "shell", *parts], settled)
            if key in following:
                return _combine(["fresh", *parts], settled)
            callers = file.callers(function)
            if not callers:
                return _combine(["unknown", *parts], settled)
            verdicts = []
            for call, outer in callers:
                passed = _argument(function, expression.id, call)
                verdicts.append(follow(passed, outer, call.lineno, {}, following | {key}) if passed is not None
                                else follow(_default(function, expression.id), scope, function.lineno, {},
                                            following | {key}))
            return _combine([*verdicts, *parts], settled)
        return _combine(["unknown", *parts], settled)
    if (isinstance(expression, ast.Attribute) and isinstance(expression.value, ast.Name)
            and expression.value.id == "self"):
        assigned = scope.attributes.get(expression.attr, [])
        return _combine([follow(value) for value in assigned] or ["unknown"], settled)
    return _combine(["unknown"], settled)


def _own_nodes(function: ast.AST):
    """The nodes of a function outside the functions and classes nested in it."""
    return own_nodes(function, stop=(*_FUNCTIONS, ast.ClassDef), include_stop=False)


def starts(source: str, path: str = "<test>") -> list[tuple[int, str, str]]:
    """Every start of a program of `PROGRAMS` whose environment does not settle its admission, as
    (line, program, "shell", "forged" or "unknown")."""
    if not any(name in source for name in PROGRAMS):
        return []
    tree = ast.parse(source, filename=path)
    modules, bare, environ = _starter_names(tree)
    helpers = _helpers(tree)
    file = _File(tree, environ, _admission_names(tree, helpers))
    file.helpers = helpers
    found = []
    for call, scope in file.calls:
        if not _is_start(call, modules, bare):
            continue
        command = call.args[0] if call.args else next((item.value for item in call.keywords if item.arg == "args"),
                                                      None)
        name = None if command is None else program(command, scope, call.lineno)
        if name is None:
            continue
        environment = next((item.value for item in call.keywords if item.arg == "env"), None)
        verdict = _environment(environment, scope, call.lineno, file)
        if verdict != "own":
            found.append((call.lineno, name, verdict))
    return sorted(found)


def _python_findings(path: str, source: str) -> list[tuple[str, str]]:
    found = starts(source, path)
    lines = source.splitlines()
    words = {"shell": "with its shell's admission", "forged": "with a forged admission",
             "unknown": "with an environment the rule cannot follow",
             "fresh": "unadmitted, with an environment of its own", "unadmitted": "unadmitted on purpose"}
    return [(f"{path}:{line}: starts {name} {words[verdict]}: {lines[line - 1].strip()}", RULE)
            for line, name, verdict in found]


_DRIVER = TreeCheckRule(scanned, analyze=_python_findings, unreadable="its starts cannot be checked",
                        parallel=True, namespace=globals())
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

if __name__ == "__main__":
    sys.exit(_DRIVER.cli())
