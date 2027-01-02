#!/usr/bin/python3
"""A deterministic Pi double for the Mutator's hosted frontend tests.

It speaks the part of Pi's RPC mode SeedDesk uses, in the order and with the
fields Pi 1.12.0 was recorded sending, and reads what Pi reads: the agent
directory in `PI_CODING_AGENT_DIR` with its `models.json`, `auth.json`,
`settings.json`, `mcp.json` and the sessions below `--session-dir`. What Pi
refuses, it refuses in Pi's words. An option it does not know how to follow
ends it, so no test passes on one that had no effect.

A word in the message chooses what the model does (`Pi.script`); any other
message is answered with one line. A message that joins a running turn
chooses again, for the rest of that turn.

Where a test has to see or do something in the middle of a run, it arms a
boundary before it sends the message: a FIFO named `stream`, `tool-1`,
`tool-2`, `retry-1` … or `compaction` in `seeddesk-pi-holds` below the
observations. The run stands there until the test releases it, and commands
are read and answered meanwhile. A boundary nobody armed is passed at once.

Every command is appended to `SEEDDESK_FAKE_INPUT_LOG` as one JSON record.
A message is recorded without the send time the Mutator puts in front of it;
the times go to a log of their own beside it, line by line.
"""

from __future__ import annotations

from collections.abc import Callable, Generator, Iterator
from dataclasses import dataclass, field
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import queue
import re
import sys
import threading
import time
from typing import Any
import uuid

sys.path.insert(0, "/usr/share/seeddesk-vm-doubles")
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fake_mcp
import fake_provider_timing


VERSION = "1.12.0"
AGENT_DIR = Path(
    os.environ.get("PI_CODING_AGENT_DIR", str(Path.home() / ".pi" / "agent"))
)
OBSERVATIONS = Path(os.environ.get("SEEDDESK_FAKE_OBSERVATIONS", str(AGENT_DIR)))
HOLDS = OBSERVATIONS / "seeddesk-pi-holds"
DOCS = "/usr/lib/node_modules/@earendil-works/pi-coding-agent/docs"
LOGIN_HELP = (
    "Use /login to log into a provider via OAuth or API key. See:\n"
    f"  {DOCS}/providers.md\n  {DOCS}/models.md"
)
NO_MODELS = f"No models available. {LOGIN_HELP}"
BUSY = (
    "Agent is already processing. Specify streamingBehavior ('steer' or "
    "'followUp') to queue the message."
)
SEND_TIME = re.compile(
    r"\[Sent \d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2} [+-]\d{2}:\d{2}\]\n\n"
)
PLAIN_ANSWER = "Hello from fake Pi"
MAX_RETRIES = 3
# What a session names as its model while Pi has none to use.
UNKNOWN_MODEL: dict[str, Any] = {
    "id": "unknown",
    "name": "unknown",
    "api": "unknown",
    "provider": "unknown",
    "baseUrl": "",
    "reasoning": False,
    "input": [],
    "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
    "contextWindow": 0,
    "maxTokens": 0,
}
NO_USAGE = {
    "input": 0,
    "output": 0,
    "cacheRead": 0,
    "cacheWrite": 0,
    "totalTokens": 0,
    "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
}
USAGE = {
    "input": 100,
    "output": 10,
    "cacheRead": 0,
    "cacheWrite": 0,
    "reasoning": 0,
    "totalTokens": 110,
    "cost": {
        "input": 0,
        "output": 0,
        "cacheRead": 0,
        "cacheWrite": 0,
        "total": 0,
        "totalFromProvider": False,
    },
}
SWITCHES = {
    "--version": "version",
    "-v": "version",
    "--approve": "approve",
    "-a": "approve",
    "--no-approve": "no-approve",
    "-na": "no-approve",
    "--offline": "offline",
    "--verbose": "verbose",
    "--no-extensions": "no-extensions",
    "-ne": "no-extensions",
    "--no-skills": "no-skills",
    "-ns": "no-skills",
    "--no-prompt-templates": "no-prompt-templates",
    "-np": "no-prompt-templates",
    "--no-themes": "no-themes",
    "--no-context-files": "no-context-files",
    "-nc": "no-context-files",
}
VALUES = {
    "--mode",
    "--provider",
    "--model",
    "--session-dir",
    "--session-id",
    "--session",
    "--append-system-prompt",
}


@dataclass
class Arguments:
    switches: set[str] = field(default_factory=set)
    values: dict[str, str] = field(default_factory=dict)
    instructions: list[str] = field(default_factory=list)
    list_models: str | bool | None = None
    unknown: list[str] = field(default_factory=list)
    errors: list[str] = field(default_factory=list)


@dataclass
class Call:
    """One tool the model calls. `server` names the MCP server a tool belongs
    to, and `script` is the call a codemode script makes."""

    name: str
    arguments: dict[str, Any]
    hold: str | None = None
    output: str = ""
    exit_code: int = 0
    server: str | None = None
    script: Call | None = None
    identifier: str = field(default_factory=lambda: f"call_{uuid.uuid4().hex[:8]}")


@dataclass
class Reply:
    """One response of the model: its blocks in order, then how it ends."""

    blocks: list[tuple[str, list[str] | Call]] = field(default_factory=list)
    error: str | None = None
    # Pi asks again after an error that can pass, such as a server that is
    # down, and gives up at once on one that cannot, such as a wrong key.
    passing: bool = False
    hold: str | None = None


@dataclass
class Finished:
    """What a hold or a tool's work hands back to the run waiting for it."""

    token: object
    value: object = None


#: What a run asks for when it pauses: nothing but that waiting commands are
#: read, a boundary by its name, or work done beside the command loop.
Pause = str | Callable[[], object] | None
Run = Generator[Pause, object, object]


def emit(message: dict[str, Any]) -> None:
    print(json.dumps(message, separators=(",", ":")), flush=True)


def respond(command: str, request_id: object, data: object = None) -> None:
    answer: dict[str, Any] = {
        "id": request_id,
        "type": "response",
        "command": command,
        "success": True,
    }
    if data is not None:
        answer["data"] = data
    emit(answer)


def refuse(command: str, request_id: object, message: str) -> None:
    emit(
        {
            "id": request_id,
            "type": "response",
            "command": command,
            "success": False,
            "error": message,
        }
    )


def complain(text: str) -> None:
    print(text, file=sys.stderr, flush=True)


def record(entry: dict[str, Any]) -> None:
    path = os.environ.get("SEEDDESK_FAKE_INPUT_LOG")
    if path:
        with open(path, "a", encoding="utf-8") as log:
            log.write(json.dumps(entry, separators=(",", ":")) + "\n")


def record_send_time(sent_at: str) -> None:
    path = os.environ.get("SEEDDESK_FAKE_INPUT_LOG")
    if path:
        with open(f"{path}-send-times", "a", encoding="utf-8") as log:
            log.write(sent_at + "\n")


def split_send_time(text: str) -> tuple[str, str]:
    """The send time and the message, as the other doubles split them: a
    message without one is `unstamped`, so its absence stays visible."""
    stamp = SEND_TIME.match(text)
    if stamp is None:
        return "unstamped", text
    return stamp.group().strip(), text[stamp.end() :]


def milliseconds() -> int:
    return time.time_ns() // 1_000_000


def timestamp() -> str:
    now = datetime.now(timezone.utc)
    return now.strftime("%Y-%m-%dT%H:%M:%S.") + f"{now.microsecond // 1000:03d}Z"


def parse(arguments: list[str]) -> Arguments:
    parsed = Arguments()
    position = 0
    while position < len(arguments):
        argument = arguments[position]
        following = arguments[position + 1] if position + 1 < len(arguments) else None
        position += 1
        if argument in SWITCHES:
            parsed.switches.add(SWITCHES[argument])
        elif argument == "--list-models":
            parsed.list_models = True
            if following is not None and not following.startswith(("-", "@")):
                parsed.list_models = following
                position += 1
        elif argument in VALUES and following is not None:
            position += 1
            if argument == "--append-system-prompt":
                parsed.instructions.append(following)
            else:
                parsed.values[argument] = following
        elif argument.startswith("--"):
            parsed.unknown.append(argument.partition("=")[0])
            if "=" not in argument and following is not None:
                if not following.startswith(("-", "@")):
                    position += 1
        elif argument.startswith("-"):
            parsed.errors.append(f"Unknown option: {argument}")
    return parsed


def read_json(path: Path) -> dict[str, Any]:
    """One of Pi's own files: absent is empty, and a broken one is a warning
    Pi goes on without."""
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return {}
    try:
        document = json.loads(text)
    except json.JSONDecodeError as error:
        complain(
            f"Warning: {path.name} error: Failed to parse {path.name}: {error}\n\n"
            f"File: {path}"
        )
        return {}
    return document if isinstance(document, dict) else {}


def configured_models() -> list[dict[str, Any]]:
    """Every model of `models.json` whose provider has a key, there or in
    `auth.json`. Pi offers no other."""
    keys = read_json(AGENT_DIR / "auth.json")
    models: list[dict[str, Any]] = []
    for provider, entry in dict(read_json(AGENT_DIR / "models.json").get("providers", {})).items():
        if not entry.get("apiKey") and provider not in keys:
            continue
        for model in entry.get("models", []):
            models.append(
                {
                    "id": model["id"],
                    "name": model.get("name", model["id"]),
                    "provider": provider,
                    "baseUrl": entry.get("baseUrl", ""),
                    "input": model.get("input", ["text"]),
                    "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
                    "api": entry.get("api", "openai-completions"),
                    "reasoning": model.get("reasoning", False),
                    "contextWindow": model.get("contextWindow", 128000),
                    "maxTokens": model.get("maxTokens", 16384),
                }
            )
    return models


def token_count(count: int) -> str:
    for size, unit in ((1_000_000, "M"), (1_000, "K")):
        if count >= size:
            amount = count / size
            return f"{amount:.0f}{unit}" if count % size == 0 else f"{amount:.1f}{unit}"
    return str(count)


def list_models(pattern: str | bool) -> None:
    models = configured_models()
    if not models:
        print(NO_MODELS)
        return
    if isinstance(pattern, str):
        models = [
            model
            for model in models
            if pattern.lower() in f"{model['provider']} {model['id']}".lower()
        ]
        if not models:
            print(f'No models matching "{pattern}"')
            return
    models.sort(key=lambda model: (model["provider"], model["id"]))
    rows = [("provider", "model", "context", "max-out", "thinking", "images")] + [
        (
            model["provider"],
            model["id"],
            token_count(model["contextWindow"]),
            token_count(model["maxTokens"]),
            "yes" if model["reasoning"] else "no",
            "yes" if "image" in model["input"] else "no",
        )
        for model in models
    ]
    widths = [max(len(row[column]) for row in rows) for column in range(len(rows[0]))]
    for row in rows:
        print("  ".join(cell.ljust(width) for cell, width in zip(row, widths)))


def find_model(
    models: list[dict[str, Any]], provider: object, identifier: object
) -> dict[str, Any] | None:
    return next(
        (
            model
            for model in models
            if model["provider"] == provider and model["id"] == identifier
        ),
        None,
    )


def requested_model(
    parsed: Arguments, models: list[dict[str, Any]]
) -> tuple[dict[str, Any] | None, str | None]:
    """The model named on the command line, or why Pi does not start."""
    provider = parsed.values.get("--provider")
    wanted = parsed.values.get("--model")
    if wanted is None:
        if provider is None:
            return None, None
        return None, (
            "--provider requires --model (for example: "
            f"--provider {provider} --model <pattern>)"
        )
    if not models:
        return None, (
            "No models available. Check your installation or add models to models.json."
        )
    if provider is None:
        provider, separator, rest = wanted.partition("/")
        if separator and any(model["provider"] == provider for model in models):
            wanted = rest
        else:
            chosen = next((model for model in models if model["id"] == wanted), None)
            if chosen is not None:
                return chosen, None
            return None, (
                f'Model "{wanted}" not found. Use --list-models to see available models.'
            )
    offered = [model for model in models if model["provider"] == provider]
    if not offered:
        return None, (
            f'Unknown provider "{provider}". Use --list-models to see available '
            "providers/models."
        )
    chosen = find_model(offered, provider, wanted)
    if chosen is None:
        # Pi takes a model its provider does not list for one it does not
        # know yet, and leaves it to the endpoint to refuse it.
        complain(
            f'Warning: Model "{wanted}" not found for provider "{provider}". '
            "Using custom model id."
        )
        chosen = {**offered[0], "id": wanted, "name": wanted}
    return chosen, None


class Session:
    """One of Pi's session files: nothing is written before the first message,
    and everything noted until then goes into the file with it."""

    def __init__(self, identifier: str, directory: Path) -> None:
        self.identifier = identifier
        self.directory = directory
        self.path = self.stored()
        self.resumed = self.path is not None
        self.entries: list[dict[str, Any]] = []
        if self.path is not None:
            self.entries = [
                json.loads(line)
                for line in self.path.read_text(encoding="utf-8").splitlines()
            ]
        else:
            created = timestamp()
            self.path = directory / f"{re.sub('[:.]', '-', created)}_{identifier}.jsonl"
            self.entries = [
                {
                    "type": "session",
                    "version": 3,
                    "id": identifier,
                    "timestamp": created,
                    "cwd": os.getcwd(),
                }
            ]
        self.flushed = self.resumed

    def stored(self) -> Path | None:
        """This identity's file, if this very folder's conversation wrote it."""
        if not self.directory.is_dir():
            return None
        for path in sorted(self.directory.glob("*.jsonl")):
            with path.open(encoding="utf-8") as source:
                header = json.loads(source.readline() or "{}")
            if header.get("id") == self.identifier and header.get("cwd") == os.getcwd():
                return path
        return None

    def append(self, kind: str, **fields: object) -> dict[str, Any]:
        parent = self.entries[-1]["id"] if len(self.entries) > 1 else None
        entry: dict[str, Any] = {
            "type": kind,
            "id": uuid.uuid4().hex[:8],
            "parentId": parent,
            "timestamp": timestamp(),
            **fields,
        }
        self.entries.append(entry)
        assert self.path is not None
        if self.flushed:
            with self.path.open("a", encoding="utf-8") as log:
                log.write(json.dumps(entry, separators=(",", ":")) + "\n")
        elif any(message["role"] in ("user", "assistant") for message in self.messages()):
            fake_provider_timing.private_directory(self.directory, exist_ok=True)
            fake_provider_timing.publish_whole(
                self.path,
                "".join(
                    json.dumps(entry, separators=(",", ":")) + "\n"
                    for entry in self.entries
                ),
            )
            self.flushed = True
        return entry

    def messages(self) -> list[dict[str, Any]]:
        return [
            entry["message"]
            for entry in self.entries
            if entry["type"] == "message"
        ]

    def model(self) -> tuple[object, object] | None:
        """The model last chosen in this conversation."""
        for entry in reversed(self.entries):
            if entry["type"] == "model_change":
                return entry["provider"], entry["modelId"]
        return None

    def first_message(self) -> str:
        for message in self.messages():
            if message["role"] == "user":
                return split_send_time(text_of(message))[1]
        return "nothing"


def text_of(message: dict[str, Any]) -> str:
    return "".join(
        block.get("text", "")
        for block in message["content"]
        if block["type"] == "text"
    )


class Pi:
    def __init__(
        self,
        session: Session,
        models: list[dict[str, Any]],
        chosen: dict[str, Any] | None,
        instructions: list[str],
        servers: dict[str, dict],
    ) -> None:
        self.session = session
        self.models = models
        self.instructions = instructions
        self.servers = servers
        self.model = chosen or self.initial_model()
        # A resumed conversation already tells its model which one it is.
        self.announced = self.model["id"] if session.resumed else None
        self.inbox: queue.Queue[dict[str, Any] | Finished | None] = queue.Queue()
        self.run: Run | None = None
        self.waiting: object | None = None
        self.steering: list[str] = []
        self.aborts: list[object] = []
        self.aborting = False
        self.compacting = False
        self.attempt = 0
        self.replies: Iterator[Reply] = iter(())
        self.compacts = False
        self.run_messages: list[dict[str, Any]] = []
        self.calls: list[Call] = []
        self.error_can_pass = False
        if not session.resumed and self.model is not UNKNOWN_MODEL:
            self.record_selection()
            session.append("thinking_level_change", thinkingLevel="off")

    def initial_model(self) -> dict[str, Any]:
        """The conversation's own model, then the configured default, then the
        first one there is."""
        previous = self.session.model() if self.session.resumed else None
        if previous is not None:
            model = find_model(self.models, *previous)
            if model is not None:
                return model
            complain(f"Warning: Could not restore model {previous[0]}/{previous[1]}.")
        settings = read_json(AGENT_DIR / "settings.json")
        default = find_model(
            self.models, settings.get("defaultProvider"), settings.get("defaultModel")
        )
        if default is not None:
            return default
        if self.models:
            return self.models[0]
        complain(f"Warning: {NO_MODELS}")
        return UNKNOWN_MODEL

    def record_selection(self) -> None:
        if self.session.model() != (self.model["provider"], self.model["id"]):
            self.session.append(
                "model_change",
                provider=self.model["provider"],
                modelId=self.model["id"],
            )

    # Commands, and the run between them. One thread does both: a run is a
    # generator that stops wherever a real one would let a command in.

    def serve(self) -> None:
        threading.Thread(target=self.read_commands, daemon=True).start()
        while True:
            if self.run is not None and self.waiting is None:
                try:
                    item = self.inbox.get_nowait()
                except queue.Empty:
                    self.advance(None)
                    continue
            else:
                item = self.inbox.get()
            if item is None:
                return
            if not isinstance(item, Finished):
                self.handle(item)
            elif item.token is self.waiting:
                self.waiting = None
                self.advance(item.value)

    def read_commands(self) -> None:
        for line in sys.stdin:
            try:
                command = json.loads(line)
            except json.JSONDecodeError as error:
                command = {"type": "parse", "error": str(error)}
            self.inbox.put(command)
        self.inbox.put(None)

    def advance(self, value: object) -> None:
        assert self.run is not None
        try:
            request = self.run.send(value)
        except StopIteration:
            self.run = None
            return
        if request is None or self.aborting:
            return
        if isinstance(request, str):
            boundary = HOLDS / request
            if not boundary.exists():
                return
            work: Callable[[], object] = lambda: released(boundary)
        else:
            work = request
        token = self.waiting = object()
        threading.Thread(
            target=lambda: self.inbox.put(Finished(token, work())), daemon=True
        ).start()

    def handle(self, command: dict[str, Any]) -> None:
        kind = command.get("type")
        request_id = command.get("id")
        if kind == "parse":
            refuse("parse", None, f"Failed to parse command: {command['error']}")
            return
        if kind == "prompt":
            self.prompt(command)
            return
        record(command)
        if kind == "get_state":
            respond("get_state", request_id, self.state())
        elif kind == "get_available_models":
            respond("get_available_models", request_id, {"models": self.models})
        elif kind == "set_model":
            provider, identifier = command.get("provider"), command.get("modelId")
            model = find_model(self.models, provider, identifier)
            if model is None:
                refuse("set_model", request_id, f"Model not found: {provider}/{identifier}")
                return
            self.model = model
            self.record_selection()
            respond("set_model", request_id, model)
        elif kind == "abort":
            if self.run is None:
                respond("abort", request_id)
                return
            # Answered once the run has settled, as Pi answers it.
            self.aborts.append(request_id)
            self.aborting = True
            if self.waiting is not None:
                self.waiting = None
                self.advance(None)
        elif kind != "extension_ui_response":
            refuse(str(kind), request_id, f"Unknown command: {kind}")

    def state(self) -> dict[str, Any]:
        return {
            "model": self.model,
            "thinkingLevel": "off",
            "isStreaming": self.run is not None,
            "isCompacting": self.compacting,
            "steeringMode": "one-at-a-time",
            "followUpMode": "one-at-a-time",
            "sessionFile": str(self.session.path),
            "sessionId": self.session.identifier,
            "autoCompactionEnabled": True,
            "messageCount": len(self.session.messages()),
            "pendingMessageCount": len(self.steering),
        }

    def prompt(self, command: dict[str, Any]) -> None:
        request_id = command.get("id")
        text = str(command.get("message", ""))
        sent_at, body = split_send_time(text)
        record(
            {
                **command,
                "message": body,
                "model": f"{self.model['provider']}/{self.model['id']}",
            }
        )
        record_send_time(sent_at)
        if "PI_HANDLED" in body:
            # An extension of the person's took the message: no run starts.
            respond("prompt", request_id, {"disposition": "handled"})
        elif self.run is not None:
            if command.get("streamingBehavior") != "steer":
                refuse("prompt", request_id, BUSY)
                return
            self.steering.append(text)
            self.announce_queue()
            respond("prompt", request_id, {"disposition": "queued"})
        elif all(model["provider"] != self.model["provider"] for model in self.models):
            named = self.model["provider"]
            whose = "the selected model" if named == "unknown" else named
            refuse("prompt", request_id, f"No API key found for {whose}.\n\n{LOGIN_HELP}")
        else:
            self.aborting = False
            self.run = self.whole_run(text)
            respond("prompt", request_id, {"disposition": "started"})

    def announce_queue(self) -> None:
        emit({"type": "queue_update", "steering": list(self.steering), "followUp": []})

    # One run: what follows a prompt until `agent_settled`.

    def whole_run(self, text: str) -> Run:
        self.record_selection()
        self.read_script(text)
        opening = [self.user_message(text)]
        if self.announced != self.model["id"]:
            opening.insert(0, self.system_message())
            self.announced = self.model["id"]
        while True:
            last = yield from self.agent_loop(opening)
            opening = []
            if self.aborting:
                self.end_retry("Retry cancelled")
                break
            if self.will_retry(last):
                if not (yield from self.wait_to_retry(last)):
                    break
                continue
            if last["stopReason"] == "error":
                self.end_retry(last["errorMessage"])
            if self.compacts:
                self.compacts = False
                if not (yield from self.compact()):
                    break
            if not self.steering:
                break
        emit({"type": "agent_settled", "aborted": self.aborting})
        for request_id in self.aborts:
            respond("abort", request_id)
        self.aborts.clear()

    def agent_loop(
        self, opening: list[dict[str, Any]]
    ) -> Generator[Pause, object, dict[str, Any]]:
        """Model rounds until the model asks for no more tools. Each round ends
        with its own `turn_end`; a message that joined comes in between two."""
        self.run_messages = []
        emit({"type": "agent_start"})
        emit({"type": "turn_start"})
        for message in opening:
            self.deliver(message)
        while True:
            if self.steering:
                text = self.steering.pop(0)
                self.announce_queue()
                self.deliver(self.user_message(text))
                self.read_script(text)
            message = yield from self.respond_as_model(
                next(self.replies, Reply([("text", [PLAIN_ANSWER])]))
            )
            results = []
            if message["stopReason"] == "toolUse":
                for call in self.calls:
                    results.append((yield from self.use_tool(call)))
            emit({"type": "turn_end", "message": message, "toolResults": results})
            ended = message["stopReason"] in ("error", "aborted")
            if ended or not (results or self.steering):
                emit(
                    {
                        "type": "agent_end",
                        "messages": self.run_messages,
                        "willRetry": self.will_retry(message),
                    }
                )
                return message
            emit({"type": "turn_start"})

    def will_retry(self, message: dict[str, Any]) -> bool:
        return (
            message["stopReason"] == "error"
            and self.error_can_pass
            and not self.aborting
            and self.attempt < MAX_RETRIES
        )

    def wait_to_retry(
        self, message: dict[str, Any]
    ) -> Generator[Pause, object, bool]:
        self.attempt += 1
        emit(
            {
                "type": "auto_retry_start",
                "attempt": self.attempt,
                "maxAttempts": MAX_RETRIES,
                "delayMs": 1000 * 2**self.attempt,
                "errorMessage": message["errorMessage"],
            }
        )
        failed = self.session.entries[-1]["id"]
        entry = self.session.append("context_edit", targetId=failed, replacement=None)
        emit({"type": "entry_appended", "entry": entry})
        yield f"retry-{self.attempt}"
        if self.aborting:
            self.end_retry("Retry cancelled")
        return not self.aborting

    def end_retry(self, error: str | None = None) -> None:
        if self.attempt == 0:
            return
        ended: dict[str, Any] = {
            "type": "auto_retry_end",
            "success": error is None,
            "attempt": self.attempt,
        }
        if error is not None:
            ended["finalError"] = error
        emit(ended)
        self.attempt = 0

    def compact(self) -> Generator[Pause, object, bool]:
        self.compacting = True
        emit({"type": "compaction_start", "reason": "threshold"})
        yield "compaction"
        self.compacting = False
        ended: dict[str, Any] = {"type": "compaction_end", "reason": "threshold"}
        if not self.aborting:
            result = {
                "summary": "Summary of it.",
                "firstKeptEntryId": self.session.entries[-1]["id"],
                "tokensBefore": 110,
                "usage": USAGE,
                "details": {"readFiles": [], "modifiedFiles": []},
            }
            self.session.append("compaction", **result, fromHook=False)
            ended["result"] = {**result, "estimatedTokensAfter": 1597}
        emit({**ended, "aborted": self.aborting, "willRetry": False})
        return not self.aborting

    # Messages.

    def deliver(self, message: dict[str, Any]) -> None:
        emit({"type": "message_start", "message": message})
        self.complete(message)

    def complete(self, message: dict[str, Any]) -> None:
        emit({"type": "message_end", "message": message})
        self.session.append("message", message=message)
        self.run_messages.append(message)

    def user_message(self, text: str) -> dict[str, Any]:
        return {
            "role": "user",
            "content": [{"type": "text", "text": text}],
            "timestamp": milliseconds(),
        }

    def system_message(self) -> dict[str, Any]:
        name = self.model["name"]
        about = f"id: {self.model['id']}, provider: {self.model['provider']}"
        sections = {
            "model": f"<model>\nYou are powered by the model {name} ({about}).\n</model>"
        }
        message: dict[str, Any] = {"role": "system", "content": "", "sections": sections}
        if self.announced is None:
            sections["preamble"] = (
                "You are a coding assistant running inside pi, a coding agent harness."
            )
            if self.instructions:
                sections["addendum"] = "\n\n".join(self.instructions)
            sections["cwd"] = f"<cwd>\n{os.getcwd()}\n</cwd>"
            message["toolsAdded"] = [
                {"name": name, "description": name, "parameters": {"type": "object"}}
                for name in ("read", "bash", "edit", "write")
            ]
        return {**message, "timestamp": milliseconds()}

    def assistant_message(self) -> dict[str, Any]:
        return {
            "role": "assistant",
            "content": [],
            "api": self.model["api"],
            "provider": self.model["provider"],
            "model": self.model["id"],
            "usage": NO_USAGE,
            "stopReason": "pending",
            "timestamp": milliseconds(),
        }

    def respond_as_model(
        self, reply: Reply
    ) -> Generator[Pause, object, dict[str, Any]]:
        message = self.assistant_message()
        self.calls = []
        self.error_can_pass = reply.passing
        if self.aborting or (reply.error is not None and not reply.blocks):
            # The request failed before the model said anything, so its
            # message starts with its end.
            message["stopReason"] = "aborted" if self.aborting else "error"
            message["errorMessage"] = (
                "This operation was aborted" if self.aborting else reply.error
            )
            message.update(durationMs=20, thinkingLevel="off")
            self.deliver(message)
            return message
        emit({"type": "message_start", "message": dict(message)})
        content: list[dict[str, Any]] = []
        for index, (kind, block) in enumerate(reply.blocks):
            if isinstance(block, Call):
                self.calls.append(block)
                self.update("toolcall_start", index, id=block.identifier, toolName=block.name)
                self.update("toolcall_delta", index, delta=json.dumps(block.arguments))
                content.append(
                    {
                        "type": "toolCall",
                        "id": block.identifier,
                        "name": block.name,
                        "arguments": block.arguments,
                    }
                )
                continue
            chunks = list(block)
            self.update(f"{kind}_start", index)
            for chunk in chunks:
                self.update(f"{kind}_delta", index, delta=chunk)
            finished = {"type": kind, kind: "".join(chunks)}
            if kind == "thinking":
                finished["thinkingSignature"] = "reasoning_content"
            content.append(finished)
        yield reply.hold
        if self.aborting:
            # What was still being said ends where it stands, and a tool call
            # the model had not finished is never made.
            content = [block for block in content if block["type"] != "toolCall"]
        message["content"] = content
        if self.aborting or reply.error is None:
            for index, block in enumerate(content):
                if block["type"] == "toolCall":
                    self.update("toolcall_end", index, toolCall=block)
                else:
                    kind = block["type"]
                    self.update(f"{kind}_end", index, content=block[kind])
        message["usage"] = USAGE
        if self.aborting:
            message.update(stopReason="aborted", errorMessage="Request was aborted")
        elif reply.error is not None:
            message.update(stopReason="error", errorMessage=reply.error)
        else:
            message.update(
                stopReason="toolUse" if self.calls else "stop",
                rawStopReason="tool_calls" if self.calls else "stop",
            )
        message.update(
            responseId="c", responseModel="m", durationMs=20, thinkingLevel="off"
        )
        self.complete(message)
        if message["stopReason"] != "error" and not self.aborting:
            self.end_retry()
        return message

    def update(self, kind: str, index: int, **fields: object) -> None:
        emit(
            {
                "type": "message_update",
                "usage": USAGE,
                "assistantMessageEvent": {"type": kind, "contentIndex": index, **fields},
            }
        )

    # Tools.

    def use_tool(self, call: Call) -> Generator[Pause, object, dict[str, Any]]:
        """Runs one tool call and delivers its result to the model."""
        start = {"toolCallId": call.identifier, "toolName": call.name, "args": call.arguments}
        emit({"type": "tool_execution_start", **start})
        nested: dict[str, Any] = {}
        if call.script is not None:
            result, failed, nested = yield from self.run_script(call, call.script, start)
        elif call.server is not None:
            result, failed = yield from self.server_result(call.server, call.name, call.arguments)
        else:
            emit({"type": "tool_execution_update", **start, "partialResult": {"content": []}})
            yield call.hold
            result, failed = self.bash_result(call)
            if not failed and not self.aborting:
                partial = {"content": result["content"], "details": {}}
                emit({"type": "tool_execution_update", **start, "partialResult": partial})
        if self.aborting:
            result, failed = {"content": said("Command aborted"), "details": {}}, True
            nested = {}
        ended = {"toolCallId": call.identifier, "toolName": call.name, "result": result}
        emit({"type": "tool_execution_end", **ended, "isError": failed, "durationMs": 10})
        message: dict[str, Any] = {
            "role": "toolResult",
            "toolCallId": call.identifier,
            "toolName": call.name,
            "content": result["content"],
            "isError": failed,
            **nested,
            "durationMs": 10,
            "timestamp": milliseconds(),
        }
        if "details" in result:
            message["details"] = result["details"]
        self.deliver(message)
        return message

    def bash_result(self, call: Call) -> tuple[dict[str, Any], bool]:
        failed = call.exit_code != 0
        shown = call.output or "(no output)"
        if failed:
            shown += f"\n\nCommand exited with code {call.exit_code}"
        result: dict[str, Any] = {
            "content": said(shown),
            "structuredContent": {
                "output": call.output,
                "truncated": False,
                "exit_code": call.exit_code,
                "wall_time_seconds": 0,
            },
        }
        if failed:
            result["isError"] = True
        return result, failed

    def server_result(
        self, server: str, name: str, arguments: dict[str, Any]
    ) -> Generator[Pause, object, tuple[dict[str, Any], bool]]:
        """What the declared MCP server itself answers a call with."""
        tool = name.removeprefix(server_prefix(server))
        called = yield lambda: self.call_server(server, tool, arguments)
        if not isinstance(called, dict):
            return {"content": said(str(called or "")), "details": {}}, True
        content = [block for text in called["text"] for block in said(text)]
        outcome: dict[str, Any] = {"content": content}
        if called["structured"] is not None:
            outcome["structuredContent"] = called["structured"]
        result = {
            "content": content,
            "details": {"server": server, "tool": tool},
            "structuredContent": outcome,
        }
        return result, bool(called["is_error"])

    def call_server(
        self, server: str, tool: str, arguments: dict[str, Any]
    ) -> object:
        """Calls one tool and records the whole answer for the test, beside
        the input log and under the name the Codex double gives such a record."""
        declared = self.servers[server]
        document: dict[str, Any]
        answer: object
        try:
            probed = fake_mcp.probe(
                declared["command"],
                list(declared.get("args", [])),
                dict(declared.get("env", {})),
                call=tool,
                call_arguments=arguments,
            )
            document = {"tool_result": probed}
            answer = probed["call"]
        except (fake_mcp.McpProbeError, OSError, ValueError, KeyError) as error:
            answer = f"{type(error).__name__}: {error}"
            document = {"probe_error": answer}
        fake_provider_timing.publish_whole(
            OBSERVATIONS / f"seeddesk-mutator-tool-{tool}",
            json.dumps(document, sort_keys=True) + "\n",
        )
        return answer

    def run_script(
        self, call: Call, script: Call, start: dict[str, Any]
    ) -> Generator[Pause, object, tuple[dict[str, Any], bool, dict[str, Any]]]:
        """The one tool call a codemode script makes. Pi reaches every MCP tool
        this way that its configuration does not declare to the model."""
        assert script.server is not None
        name, identifier = script.name, f"{call.identifier}/1"
        made = {"id": identifier, "name": name, "args": json.dumps(script.arguments)}
        inner = {
            "toolCallId": identifier,
            "toolName": name,
            "parentToolCallId": call.identifier,
        }

        def progress(calls: list[dict[str, Any]]) -> None:
            partial = {"content": [], "details": {"calls": calls}}
            emit({"type": "tool_execution_update", **start, "partialResult": partial})

        progress([])
        emit({"type": "tool_execution_start", **inner, "args": script.arguments})
        progress([{**made, "status": "running"}])
        result, failed = yield from self.server_result(
            script.server, name, script.arguments
        )
        ended = {**inner, "result": result, "isError": failed, "durationMs": 10}
        emit({"type": "tool_execution_end", **ended})
        status = "error" if failed else "ok"
        calls: list[dict[str, Any]] = [{**made, "status": status}]
        progress(calls)
        # A tool that answers with an error still answers the script; only one
        # that answers nothing ends it.
        broken = "structuredContent" not in result
        head = "Script failed" if broken else "Script completed"
        shown = (
            f"Script error:\nError: {text_of(result)}"
            if broken
            else json.dumps(result["structuredContent"])
        )
        outcome: dict[str, Any] = {
            "content": said(f"{head}\nWall time 0.1 seconds\nOutput:\n") + said(shown),
            "details": {"calls": calls},
        }
        if broken:
            outcome["isError"] = True
        summary = {"id": identifier, "name": name, "status": status, "durationMs": 10}
        nested_calls = {
            "calls": [{**summary, "arguments": script.arguments}],
            "complete": True,
        }
        return outcome, broken, {"nestedCalls": nested_calls}

    def server_call(self, text: str) -> Call:
        """`PI_CALL_TOOL name {arguments}`, called the way this configuration
        lets the model reach that tool."""
        _, _, request = text.partition("PI_CALL_TOOL ")
        tool, _, rest = request.partition(" ")
        arguments = json.JSONDecoder().raw_decode(rest.strip() or "{}")[0]
        server = next(iter(self.servers), None)
        if server is None:
            return Call("bash", {"command": f"call {tool}"}, exit_code=127)
        name = server_prefix(server) + re.sub(r"[^A-Za-z0-9_]", "_", tool)
        called = Call(name, arguments, server=server)
        if exposure(self.servers[server], tool) == "direct":
            return called
        code = f"return await tools.{name}({json.dumps(arguments)});"
        return Call("codemode", {"code": code}, script=called)

    # What the model does.

    def read_script(self, text: str) -> None:
        body = split_send_time(text)[1]
        self.replies = self.script(body)
        self.compacts = "PI_COMPACTION" in body

    def script(self, text: str) -> Iterator[Reply]:
        if "PI_TOOL_ROUNDS" in text:
            first = Call("bash", {"command": "echo one"}, hold="tool-1", output="one\n")
            yield Reply([("text", ["Let me look."]), ("call", first)])
            # A command that fails is the model's to deal with, not an error.
            second = Call("bash", {"command": "false"}, hold="tool-2", exit_code=1)
            yield Reply([("text", ["Now a second check."]), ("call", second)])
            yield Reply([("text", ["All done: ", "final answer."])])
        elif "PI_WRONG_KEY" in text:
            yield Reply(error='401: {"message":"Invalid API key","type":"auth"}')
        elif "PI_SERVER_DOWN" in text:
            # counted wait: exempt the first attempt and every retry each get one refusal
            for _ in range(1 + MAX_RETRIES):
                refused = "Connection error.: connect ECONNREFUSED 127.0.0.1:9"
                yield Reply(error=refused, passing=True)
        elif "PI_RETRY" in text:
            yield Reply(error='500: {"message":"Internal Server Error"}', passing=True)
            yield Reply([("text", ["Recovered answer."])])
        elif "PI_DROPPED" in text:
            dropped = "terminated: other side closed (UND_ERR_SOCKET)"
            yield Reply([("text", ["Half an ans"])], error=dropped, passing=True)
            yield Reply([("text", ["Whole answer."])])
        elif "PI_STREAM" in text:
            yield Reply([("text", ["Begin "])], hold="stream")
        elif "PI_THINKING" in text:
            thoughts = ["The person greets me. ", "I should greet back."]
            yield Reply([("thinking", thoughts), ("text", ["Hello!"])])
        elif "PI_CALL_TOOL" in text:
            yield Reply([("call", self.server_call(text))])
            yield Reply([("text", ["The tool answered."])])
        elif "PI_RECALL" in text:
            first_message = self.session.first_message()
            yield Reply([("text", [f"Your first message was {first_message}."])])
        else:
            yield Reply([("text", [PLAIN_ANSWER])])


def said(text: str) -> list[dict[str, Any]]:
    return [{"type": "text", "text": text}]


def released(boundary: Path) -> None:
    """Opening the FIFO tells the test that the run stands here, and the test
    closing its end lets the run go on."""
    with boundary.open("rb", buffering=0) as hold:
        hold.read(1)


def server_prefix(server: str) -> str:
    return f"mcp__{re.sub(r'[^A-Za-z0-9_]', '_', server)}__"


def exposure(server: dict, tool: str) -> str:
    """How the model reaches `tool`: an exact name wins over a pattern, the
    first matching pattern over the server's own setting."""
    declared = dict(server.get("toolExposure", {}))
    if tool in declared:
        return declared[tool]
    for pattern, chosen in declared.items():
        if re.fullmatch(".*".join(map(re.escape, pattern.split("*"))), tool):
            return chosen
    return server.get("exposure", "codemode")


def declared_servers() -> dict[str, dict]:
    """The servers of `mcp.json`. They are started once and asked what they
    offer, as the other doubles do with the one SeedDesk declares to them."""
    servers = {
        name: server
        for name, server in dict(
            read_json(AGENT_DIR / "mcp.json").get("mcpServers", {})
        ).items()
        if server.get("enabled", True)
    }
    fake_mcp.record(OBSERVATIONS, {"backend": "pi", "servers": servers})
    return servers


def appended_instructions(sources: list[str]) -> list[str]:
    """Each is the name of a file when there is one, and the text otherwise."""
    texts = []
    for source in sources:
        try:
            texts.append(Path(source).read_text(encoding="utf-8"))
        except OSError:
            texts.append(source)
    return texts


def rpc(parsed: Arguments, arguments: list[str]) -> int:
    directory = Path(parsed.values.get("--session-dir", str(AGENT_DIR / "sessions")))
    named = parsed.values.get("--session")
    identifier = named or parsed.values.get("--session-id") or str(uuid.uuid4())
    if named is not None and "--session-id" in parsed.values:
        complain("Error: --session-id cannot be combined with --session")
        return 1
    if re.fullmatch(r"[A-Za-z0-9](?:[A-Za-z0-9._-]*[A-Za-z0-9])?", identifier) is None:
        complain(
            "Error: Session id must be non-empty, contain only alphanumeric characters, "
            "'-', '_', and '.', and start and end with an alphanumeric character"
        )
        return 1
    session = Session(identifier, directory)
    if not session.resumed:
        # Pi makes the session `--session-id` names, and only opens the one
        # `--session` names.
        if named is not None:
            complain(f"No session found matching '{named}'")
            return 1
        if "--session-id" in parsed.values:
            complain(
                f"Warning: No project session found with id '{identifier}'; "
                "creating a new session with that id."
            )
    models = configured_models()
    chosen, problem = requested_model(parsed, models)
    if parsed.unknown:
        plural = "s" if len(parsed.unknown) > 1 else ""
        complain(f"Error: Unknown option{plural}: {', '.join(parsed.unknown)}")
        return 1
    if problem is not None:
        complain(f"Error: {problem}")
        return 1
    instructions = appended_instructions(parsed.instructions)
    fake_provider_timing.private_directory(OBSERVATIONS, exist_ok=True)
    fake_provider_timing.publish_whole(
        OBSERVATIONS / "seeddesk-fake-pi-instructions", "\n\n".join(instructions)
    )
    record(
        {
            "type": "startup",
            "arguments": arguments,
            "session": session.identifier,
            "resumed": session.resumed,
        }
    )
    Pi(session, models, chosen, instructions, declared_servers()).serve()
    return 0


def main() -> int:
    arguments = sys.argv[1:]
    parsed = parse(arguments)
    for error in parsed.errors:
        complain(f"Error: {error}")
    if parsed.errors:
        return 1
    if "version" in parsed.switches:
        print(VERSION)
        return 0
    if parsed.list_models is not None:
        list_models(parsed.list_models)
        return 0
    if parsed.values.get("--mode") == "rpc":
        return rpc(parsed, arguments)
    complain(f"unsupported fake Pi invocation: {arguments!r}")
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
