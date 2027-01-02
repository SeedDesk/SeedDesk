#!/usr/bin/env python3
"""Replay Mutator chat transcripts from SEEDDESK_MUTATOR_CHAT_LOGS (<git common
dir>/seeddesk/mutator-chats) identically to apply_transcript_record
(crates/seeddesk-mutator-backend/src/store/transcript/record.rs); tool calls live separately in
.activity.jsonl. Shared by scripts/flake_claims.py via read() so transcript interpretation stays in
sync; provenance limits are documented in docs/agents/reference/MUTATOR_WORKSPACES.md.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import datetime
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from typing import Iterable, Iterator, TextIO

IDENTITY = re.compile(r"^[0-9a-f]{32}$")
# The shortest start of an identity accepted in its place: other chats
# abbreviate one to its first eight characters.
SHORTEST_PREFIX = 8
PROGRESS_NOTICE_PREFIX = "seeddesk:progress-v1:"
LOGS_ENV = "SEEDDESK_MUTATOR_CHAT_LOGS"

# Who a message is from, in the Mutator's own words (`Speaker`). A notice and
# a progress line are both `system` messages that carry an item; the
# Mutator's plain system lines carry none.
USER = "user"
AGENT = "agent"
SYSTEM = "system"
FAILURE = "failure"
INSTRUCTION = "instruction"

# Every TranscriptRecord kind written by
# crates/seeddesk-mutator-backend/src/store/transcript/record.rs. Kept in sync with that enum by
# tests/vm/test_chat_transcript.py.
RECORD_KINDS = frozenset(
    {
        "created",
        "user",
        "delta",
        "final",
        "notice",
        "notice_update",
        "notice_delta",
        "system",
        "failure",
        "instruction",
        "mixed",
        "solo",
        "retargeted",
    }
)


@dataclass
class Message:

    speaker: str
    text: str
    item: str | None = None
    # When the message began. Only the record that starts a message carries
    # one, and histories older than timestamps carry none at all.
    at_unix_ms: int | None = None
    # The model that wrote an answer, recorded only in a chat several models
    # answer.
    model: str | None = None

    @property
    def is_progress(self) -> bool:
        return self.speaker == SYSTEM and (self.item or "").startswith(PROGRESS_NOTICE_PREFIX)

    @property
    def is_notice(self) -> bool:
        return self.speaker == SYSTEM and self.item is not None and not self.is_progress


@dataclass
class Conversation:
    identity: str
    header: dict
    messages: list[Message]
    archived: bool = False


def records_of(lines: Iterable[str]) -> Iterator[dict]:
    """Every complete record, skipping the line a writer has not finished yet."""
    for line in lines:
        try:
            record = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(record, dict):
            yield record


def _integer(value: object) -> int | None:
    return value if isinstance(value, int) and not isinstance(value, bool) else None


def _string(record: dict, key: str) -> str | None:
    value = record.get(key)
    return value if isinstance(value, str) else None


def _repeats(standing: str, base: str) -> int | None:
    if standing == base:
        return 1
    match = re.fullmatch(re.escape(base) + r" \(repeated (\d+) times\)", standing)
    return int(match.group(1)) if match else None


def replay(records: Iterable[dict]) -> tuple[dict, list[Message]]:
    """Rebuild header and messages matching apply_transcript_record: records naming a speaker+item
    update that message in place, others append at the end. Unknown record kinds are skipped for
    forward compatibility.
    """
    header: dict = {}
    messages: list[Message] = []
    carrying: dict[tuple[str, str], Message] = {}

    def start(speaker: str, text: str, item: str | None, at: int | None, model: str | None = None) -> None:
        message = Message(speaker, text, item, at, model)
        messages.append(message)
        if item is not None:
            carrying[(speaker, item)] = message

    # The model a mixed chat became solo on, which wrote every answer after
    # that record without naming itself.
    solo: str | None = None
    for record in records:
        kind = record.get("kind")
        if kind == "created":
            if not header:
                header = record
            continue
        if kind == "mixed":
            # Everything answered before it was the chat's first model's.
            earlier = _string(record, "from")
            for message in messages:
                if message.speaker == AGENT and message.model is None:
                    message.model = earlier
            solo = None
            continue
        if kind == "solo":
            solo = _string(record, "model")
            continue
        text = _string(record, "text")
        item = _string(record, "item")
        at = _integer(record.get("at_unix_ms"))
        model = _string(record, "model")
        if text is None:
            continue
        if kind in (USER, INSTRUCTION):
            if item is None or (kind, item) not in carrying:
                start(kind, text, item, at)
        elif kind in ("delta", "final", "notice", "notice_delta"):
            if item is None:
                continue
            speaker = SYSTEM if kind in ("notice", "notice_delta") else AGENT
            message = carrying.get((speaker, item))
            if message is None:
                start(speaker, text, item, at, (model or solo) if speaker == AGENT else None)
            elif kind in ("delta", "notice_delta"):
                message.text += text
            else:
                message.text = text
        elif kind == "notice_update":
            message = carrying.get((SYSTEM, item)) if item is not None else None
            if message is not None:
                message.text = text
        elif kind == SYSTEM:
            start(SYSTEM, text, None, at)
        elif kind == FAILURE:
            # A stuck retry can record one refusal hundreds of times; the
            # Mutator collapses the run into one message that counts them.
            last = messages[-1] if messages else None
            repeats = _repeats(last.text, text) if last is not None and last.speaker == FAILURE else None
            if last is not None and repeats is not None:
                last.text = f"{text} (repeated {repeats + 1} times)"
            else:
                start(FAILURE, text, None, at)
    return header, messages


def chat_of(path: Path) -> str:
    return path.name[: -len(".jsonl")]


def read(path: Path) -> Conversation:
    with path.open(errors="replace") as lines:
        header, messages = replay(records_of(lines))
    return Conversation(
        identity=chat_of(path),
        header=header,
        messages=messages,
        archived=path.with_suffix(".archived").exists(),
    )


def default_logs() -> Path | None:
    """The transcript directory: the chat's own, else the repository's."""
    configured = os.environ.get(LOGS_ENV)
    if configured:
        return Path(configured)
    try:
        common = subprocess.run(
            ["git", "rev-parse", "--path-format=absolute", "--git-common-dir"],
            capture_output=True,
            text=True,
            check=False,
        ).stdout.strip()
    except OSError:
        return None
    return Path(common) / "seeddesk" / "mutator-chats" if common else None


def resolve(logs: Path, wanted: str) -> Path:
    identity = wanted.strip().removeprefix("chat:").rstrip("…").rstrip(".").lower()
    if not re.fullmatch(rf"[0-9a-f]{{{SHORTEST_PREFIX},32}}", identity):
        raise LookupError(
            f"Not a chat identity: {wanted}. Give the 32-character identity from the chat's "
            f"link or transcript name, or a start of it at least {SHORTEST_PREFIX} characters long."
        )
    if IDENTITY.match(identity):
        path = logs / f"{identity}.jsonl"
        if path.is_file():
            return path
        raise LookupError(f"No chat {identity} has a transcript in {logs}.")
    found = sorted(
        path for path in logs.glob(f"{identity}*.jsonl") if IDENTITY.match(chat_of(path))
    )
    if len(found) == 1:
        return found[0]
    if not found:
        raise LookupError(f"No chat whose identity starts with {identity} has a transcript in {logs}.")
    names = ", ".join(chat_of(path) for path in found)
    raise LookupError(f"{len(found)} chats' identities start with {identity}: {names}. Give more of it.")


def named_paths(logs: Path, wanted: Iterable[str]) -> list[Path]:
    """Each chat named, once, in the order given."""
    return list(dict.fromkeys(resolve(logs, name) for name in wanted))


def when(at_unix_ms: int) -> str:
    return datetime.datetime.fromtimestamp(at_unix_ms / 1000).strftime("%Y-%m-%d %H:%M:%S")


def since_unix_ms(text: str, now: datetime.datetime | None = None) -> int:
    """A local moment: ``YYYY-MM-DD``, ``YYYY-MM-DD HH:MM[:SS]``, or ``HH:MM[:SS]`` today."""
    try:
        moment = datetime.datetime.fromisoformat(text.strip())
    except ValueError:
        try:
            moment = datetime.datetime.combine(
                (now or datetime.datetime.now()).date(), datetime.time.fromisoformat(text.strip())
            )
        except ValueError:
            raise argparse.ArgumentTypeError(
                f"not a local time: {text!r}; give YYYY-MM-DD, 'YYYY-MM-DD HH:MM[:SS]' or HH:MM[:SS]"
            ) from None
    return int(moment.timestamp() * 1000)


def agent_of(header: dict) -> str | None:
    agent = header.get("agent")
    if isinstance(agent, dict):
        if agent.get("kind") == "mixed":
            return "several models"
        if isinstance(agent.get("model"), str):
            return agent["model"]
    # Histories older than one field naming both spelled them apart.
    model = _string(header, "model")
    return model or _string(header, "backend")


def header_lines(conversation: Conversation) -> list[str]:
    header = conversation.header
    number = header.get("chat")
    title = [f"Chat {number} {conversation.identity}" if isinstance(number, int) else f"Chat {conversation.identity}"]
    agent = agent_of(header)
    if agent:
        title.append(f"started on {agent}")
    created = _integer(header.get("created_unix_ms"))
    if created is not None:
        title.append(f"created {when(created)}")
    if conversation.archived:
        title.append("archived")
    lines = [" · ".join(title)]
    branch = _string(header, "branch")
    if branch:
        line = f"Branch {branch}"
        base_branch = _string(header, "base_branch")
        base_oid = _string(header, "base_oid")
        if base_branch:
            line += f", from {base_branch}"
        if base_oid:
            line += f" at {base_oid[:12]}"
        lines.append(line)
    directory = _string(header, "worktree")
    if directory:
        lines.append(f"{'Workspace' if header.get('worktrees_on_demand') else 'Worktree'} {directory}")
    if isinstance(header.get("repair"), dict):
        lines.append("A merge manager repair chat")
    source = _string(header, "duplicated_from")
    if source:
        lines.append(f"Duplicated from chat {source}")
    return lines


def label(message: Message) -> str:
    if message.speaker == USER:
        return "User"
    if message.speaker == AGENT:
        return f"Agent ({message.model})" if message.model else "Agent"
    if message.speaker == INSTRUCTION:
        return "Mutator → agent"
    if message.speaker == FAILURE:
        return "Failure"
    if message.is_progress:
        return "Progress"
    if message.is_notice:
        return "Notice"
    return "Mutator"


def select(
    messages: list[Message],
    *,
    answers_only: bool = False,
    notices: bool = False,
    progress: bool = False,
    since: int | None = None,
    until: int | None = None,
    last: int | None = None,
    grep: re.Pattern[str] | None = None,
) -> list[Message]:
    """Select messages to print in order. Untimed messages inherit the preceding timed message's
    timestamp (earliest possible), and those before any timed message are treated as older than
    every --since.
    """
    chosen = []
    began = None
    for message in messages:
        if message.at_unix_ms is not None:
            began = message.at_unix_ms
        if answers_only:
            wanted = message.speaker == AGENT
        elif message.is_progress:
            wanted = progress
        elif message.is_notice:
            wanted = notices
        else:
            wanted = True
        if wanted and (grep is None or grep.search(message.text)) and (since is None or (began is not None and began >= since)) and (
            until is None or (began is not None and began < until)
        ):
            chosen.append(message)
    return chosen[-last:] if last else chosen


@dataclass
class Origin:
    kind: str
    evidence: str
    chat: str | None = None


@dataclass
class Entry:
    chat: str
    title: str
    archived: bool
    ordinal: int
    message: Message
    origin: Origin
    context: Message | None = None


PERSON_ORIGINS = frozenset({"person", "person_answer"})
COORDINATOR_OPENING = re.compile(
    r"^\[The coordinator chat ([0-9a-f]{32}) started this chat and wrote its opening; "
    r"the person did not press anything\. Gate mode: (?:no_gates|mandatory|child_decides)\."
)
CHAT_LINK = re.compile(r"\(chat:([0-9a-f]{32})\)")


def sidecar_text(logs: Path, identity: str, suffix: str, limit: int = 4096) -> str | None:
    """Optional decorations; unavailable metadata never proves an author."""
    try:
        with (logs / f"{identity}{suffix}").open(encoding="utf-8") as stream:
            text = stream.read(limit + 1)
        return text.strip() if len(text) <= limit else None
    except (OSError, UnicodeError):
        return None


def opening_origin(conversation: Conversation, logs: Path) -> Origin:
    parent = sidecar_text(logs, conversation.identity, ".spawned-by", 256)
    if parent and IDENTITY.fullmatch(parent):
        return Origin("prepared", "durable preparing-chat marker", parent)
    first = next((m for m in conversation.messages if m.speaker == USER), None)
    coordinator = COORDINATOR_OPENING.match(first.text) if first else None
    if coordinator:
        return Origin("prepared", "recorded coordinator opening", coordinator[1])
    if isinstance(conversation.header.get("repair"), dict):
        return Origin("template", "merge-manager repair binding")
    group = sidecar_text(logs, conversation.identity, ".group", 256)
    if group and IDENTITY.fullmatch(group) and group != conversation.identity:
        return Origin("fleet", "durable opening-copy group", group)
    if sidecar_text(logs, conversation.identity, ".prepared-from-command-line", 256) == "command-line":
        return Origin("prepared", "command-line preparation; author not recorded")
    crash = sidecar_text(logs, conversation.identity, ".prepared-from-application-crash", 256)
    if crash and IDENTITY.fullmatch(crash):
        return Origin("template", "application-crash preparation")
    crash = sidecar_text(logs, conversation.identity, ".prepared-from-appearance-crash", 256)
    if crash and IDENTITY.fullmatch(crash):
        return Origin("template", "appearance-crash preparation")
    return Origin("unknown", "opening author was not recorded")


def origin_of(message: Message, *, opening: bool, source: Origin) -> Origin:
    item = message.item or ""
    if message.speaker in (USER, INSTRUCTION) and item.startswith("parent-message:"):
        linked = CHAT_LINK.search(message.text.split("\n", 1)[0])
        return Origin("held", "recorded message from another chat", linked[1] if linked else None)
    if message.is_notice and item.startswith("question-reply-"):
        # QuestionCard::reply_text writes the question and answer together.
        # Routed agents have a distinct linked heading. A provider closing
        # its card can cancel it too, so cancellation proves no person acted.
        if "[Cancelled by the user]" in message.text:
            return Origin("unknown", "question cancellation does not record its initiator")
        if message.text.startswith(("Reply to the agent's questions:\n", "You accepted:", "You declined")):
            return Origin("person_answer", "recorded question-card reply")
        linked = CHAT_LINK.search(message.text.split("\n", 1)[0])
        if linked:
            return Origin("agent_answer", "recorded routed question-card reply", linked[1])
        return Origin("unknown", "unrecognized question-card reply")
    if message.speaker == INSTRUCTION:
        return Origin("mutator", "Mutator instruction record")
    if message.speaker == USER:
        if opening:
            return source
        if item.startswith(("user:", "host-command:")):
            return Origin("person", "user submission after the opening turn")
        return Origin("unknown", "legacy user record without submission provenance")
    return Origin(message.speaker, "transcript speaker")


def entries_of(conversation: Conversation, logs: Path, *, with_context: bool = False) -> Iterator[Entry]:
    """Attribute messages without inferring authorship from boilerplate. Unprovenanced pre-answer
    user blocks stay unknown even if handwritten-looking, and copied messages in duplicate chats are
    excluded from person-only selection.
    """
    source = opening_origin(conversation, logs)
    first = next((m.text for m in conversation.messages if m.speaker == USER), "")
    title = sidecar_text(logs, conversation.identity, ".name")
    if title and ("\n" in title or "\r" in title):
        title = None
    title = title or next((line.strip().lstrip("#").strip() for line in first.splitlines() if line.strip()), "no opening yet")
    title = title[:120]
    opening = True
    previous_answer = None
    copied = _integer(conversation.header.get("duplicated_messages")) or 0
    duplicate = _string(conversation.header, "duplicated_from")
    for ordinal, message in enumerate(conversation.messages):
        origin = origin_of(message, opening=opening, source=source)
        if duplicate and ordinal < copied:
            origin = Origin("copied", "copied conversation in a duplicate", duplicate)
        yield Entry(conversation.identity, title, conversation.archived, ordinal, message, origin,
                    previous_answer if with_context else None)
        if message.speaker == AGENT:
            opening = False
            previous_answer = message


def collect(
    logs: Path, paths: Iterable[Path], *, include_archived: bool, person_only: bool,
    include_unknown: bool, first_only: bool, with_context: bool, since: int | None,
    until: int | None, answers_only: bool, notices: bool, progress: bool,
    grep: re.Pattern[str] | None = None,
) -> tuple[list[Entry], int, int]:
    chosen = []
    unknown = undated = 0
    for path in paths:
        if not include_archived and path.with_suffix(".archived").exists():
            continue
        conversation = read(path)
        first_user = next((i for i, m in enumerate(conversation.messages) if m.speaker == USER), None)
        selected = {id(m) for m in select(conversation.messages, answers_only=answers_only,
                                         notices=notices, progress=progress)}
        for entry in entries_of(conversation, logs, with_context=with_context):
            message = entry.message
            if first_only and entry.ordinal != first_user:
                continue
            if person_only:
                if entry.origin.kind not in PERSON_ORIGINS and not (
                    entry.origin.kind == "unknown" and message.speaker == USER
                ):
                    continue
            elif id(message) not in selected:
                continue
            if grep is not None and not grep.search(message.text):
                continue
            # Cross-chat ordering never borrows a neighboring message's time.
            # Untimed records are explicit and cannot satisfy a date range.
            began = message.at_unix_ms
            if began is None and (since is not None or until is not None):
                undated += 1
                continue
            if since is not None and began < since:
                continue
            if until is not None and began >= until:
                continue
            if person_only and entry.origin.kind == "unknown" and not include_unknown:
                unknown += 1
                continue
            chosen.append(entry)
    chosen.sort(key=lambda e: (e.message.at_unix_ms is None, e.message.at_unix_ms or 0, e.chat, e.ordinal))
    return chosen, unknown, undated


def bounded(text: str, max_chars: int | None) -> str:
    return text if max_chars is None or len(text) <= max_chars else text[:max_chars] + "\n[truncated]"


def write_entries(entries: list[Entry], out: TextIO, *, max_chars: int | None, as_json: bool) -> None:
    for entry in entries:
        message = entry.message
        if as_json:
            row = {
                "chat": entry.chat, "title": entry.title, "archived": entry.archived,
                "at_unix_ms": message.at_unix_ms,
                "local_time": when(message.at_unix_ms) if message.at_unix_ms is not None else None,
                "speaker": message.speaker, "origin": entry.origin.kind,
                "origin_evidence": entry.origin.evidence, "source_chat": entry.origin.chat,
                "text": bounded(message.text, max_chars),
                "truncated": max_chars is not None and len(message.text) > max_chars,
            }
            if message.model:
                row["model"] = message.model
            if entry.context:
                row["context"] = {"text": bounded(entry.context.text, max_chars),
                                  "at_unix_ms": entry.context.at_unix_ms}
            out.write(json.dumps(row, ensure_ascii=False) + "\n")
            continue
        at = when(message.at_unix_ms) if message.at_unix_ms is not None else "time not recorded"
        origin = entry.origin.kind + (f" from chat {entry.origin.chat}" if entry.origin.chat else "")
        archived = " · archived" if entry.archived else ""
        out.write(f"\n=== {label(message)} · {at} · chat {entry.chat} · {entry.title} · origin={origin}{archived} ===\n")
        if entry.context:
            out.write(f"--- Preceding agent reply ---\n{bounded(entry.context.text, max_chars).rstrip()}\n--- Message ---\n")
        out.write(bounded(message.text, max_chars).rstrip() + "\n")


def write(conversation: Conversation, messages: list[Message], out: TextIO, *, max_chars: int | None = None) -> None:
    out.write("\n".join(header_lines(conversation)) + "\n")
    for message in messages:
        heading = label(message)
        if message.at_unix_ms is not None:
            heading += f" · {when(message.at_unix_ms)}"
        out.write(f"\n=== {heading} ===\n{bounded(message.text, max_chars).rstrip()}\n")


def positive(text: str) -> int:
    value = int(text)
    if value < 1:
        raise argparse.ArgumentTypeError("give a count of at least 1")
    return value


def pattern(text: str) -> re.Pattern[str]:
    try:
        return re.compile(text, re.IGNORECASE)
    except re.error as error:
        raise argparse.ArgumentTypeError(f"not a regular expression: {text!r}: {error}") from None


def main(argv: list[str] | None = None, out: TextIO | None = None) -> int:
    out = out or sys.stdout
    parser = argparse.ArgumentParser(
        description="Read Mutator conversations, or use --all --person-only to find the person's "
        "messages across chats by date. Origins without durable evidence stay unknown."
    )
    parser.add_argument(
        "chat",
        nargs="*",
        help="the chat's 32-character identity, its chat: link, or a unique start of it; "
        "several are read one after another",
    )
    parser.add_argument(
        "--status",
        action="store_true",
        help="print what each chat is doing now, each part with the time it last changed, instead of its conversation",
    )
    parser.add_argument(
        "--commits",
        action="store_true",
        help="with --status: list all commits since each coordinator child's recorded starting commit, including merged history, oldest first; default: count and five recent first-parent commits with bounded subjects (also in JSON)",
    )
    parser.add_argument(
        "--prepared-by", "--children-of",
        nargs="?",
        const="",
        metavar="IDENTITY",
        help="with --status: every chat this chat, or the chat named, prepared or started as a coordinator (--children-of is an alias)",
    )
    parser.add_argument("--json", action="store_true", help="one JSON object per message; with --status: JSON")
    parser.add_argument("--all", action="store_true", help="read every chat once, sorted by message time (working chats by default)")
    parser.add_argument("--person-only", action="store_true", help="only confirmed person messages and question-card replies; uncertain openings are excluded")
    parser.add_argument("--include-unknown", action="store_true", help="with --person-only: also show user records with unknown authorship, labelled unknown")
    parser.add_argument("--include-archived", action="store_true", help="with --all: also read archived chats")
    parser.add_argument("--first-only", action="store_true", help="with --all or --person-only: only each chat's first user message, before date/origin filtering")
    parser.add_argument("--max-chars", type=positive, metavar="N", help="keep at most N characters of each message and context, with a truncation marker")
    parser.add_argument("--grep", type=pattern, metavar="REGEX", help="only messages whose text matches this regular expression, upper or lower case alike; --last counts the matches")
    parser.add_argument("--with-context", action="store_true", help="with --person-only: include the preceding replayed agent reply; card replies already contain their questions")
    parser.add_argument("--answers-only", action="store_true", help="print the answers alone")
    parser.add_argument("--notices", action="store_true", help="also print the Mutator's notices: gate bubbles, waits, stalls")
    parser.add_argument("--progress", action="store_true", help="also print the agent's progress lines")
    parser.add_argument(
        "--since",
        type=since_unix_ms,
        metavar="TIME",
        help="only what began at or after this local time: YYYY-MM-DD, 'YYYY-MM-DD HH:MM[:SS]' or HH:MM[:SS] today",
    )
    parser.add_argument("--last", type=positive, metavar="N", help="only the last N of the messages chosen: of each chat named, or of all together with --all or --person-only")
    parser.add_argument("--until", type=since_unix_ms, metavar="TIME", help="only what began before this local time (exclusive); a date means midnight at its start")
    parser.add_argument(
        "--logs",
        type=Path,
        help=f"the transcript directory (default: ${LOGS_ENV}, else <git common dir>/seeddesk/mutator-chats)",
    )
    args = parser.parse_args(argv)
    entries_mode = args.all or args.person_only
    if not args.status and args.prepared_by is not None:
        parser.error("--prepared-by goes with --status")
    if args.commits and not args.status:
        parser.error("--commits goes with --status")
    if args.status and (entries_mode or args.include_archived or args.first_only or args.max_chars or args.with_context or args.include_unknown or args.grep or args.until is not None):
        parser.error("conversation filters do not go with --status")
    if args.all and args.chat:
        parser.error("--all takes no chat identities")
    if args.include_archived and not args.all:
        parser.error("--include-archived goes with --all")
    if args.first_only and not entries_mode:
        parser.error("--first-only goes with --all or --person-only")
    if (args.include_unknown or args.with_context) and not args.person_only:
        parser.error("--include-unknown and --with-context go with --person-only")
    if args.person_only and (args.answers_only or args.notices or args.progress):
        parser.error("--person-only selects person messages and card replies; it cannot be combined with --answers-only, --notices or --progress")
    if args.since is not None and args.until is not None and args.until <= args.since:
        parser.error("--until must be later than --since")
    if args.status and not args.chat and args.prepared_by is None:
        parser.error("name a chat, or give --prepared-by")
    if not args.status and not args.all and not args.chat:
        parser.error("name a chat, or give --all")
    logs = args.logs or default_logs()
    if logs is None or not logs.is_dir():
        print(f"No transcript directory: set {LOGS_ENV}, run this inside the repository, or pass --logs.", file=sys.stderr)
        return 1
    if args.status:
        import chat_status

        parent = None
        if args.prepared_by is not None:
            parent = args.prepared_by.strip().removeprefix("chat:").lower() or chat_status.own_identity()
            if parent is None:
                print("--prepared-by needs a chat's identity outside a Mutator chat.", file=sys.stderr)
                return 1
            if not IDENTITY.match(parent):
                try:
                    parent = chat_of(resolve(logs, parent))
                except LookupError as error:
                    print(error, file=sys.stderr)
                    return 1
        return chat_status.report(logs, args.chat, parent, args.json, out, sys.stderr, all_commits=args.commits)
    if entries_mode:
        try:
            paths = (sorted(p for p in logs.iterdir() if p.suffix == ".jsonl" and IDENTITY.fullmatch(chat_of(p)))
                     if args.all else named_paths(logs, args.chat))
            chosen, unknown, undated = collect(
                logs, paths, include_archived=args.include_archived or not args.all,
                person_only=args.person_only, include_unknown=args.include_unknown,
                first_only=args.first_only, with_context=args.with_context, since=args.since,
                until=args.until, answers_only=args.answers_only, notices=args.notices, progress=args.progress,
                grep=args.grep,
            )
        except (LookupError, OSError) as error:
            print(error, file=sys.stderr)
            return 1
        if unknown:
            print(f"Excluded {unknown} user records with unknown authorship in this selection. "
                  "Use --include-unknown to inspect them; an opening labelled User is not proof the person wrote it.", file=sys.stderr)
        if undated:
            print(f"Excluded {undated} undated messages: their dates cannot be established for this range.", file=sys.stderr)
        write_entries(chosen[-args.last:] if args.last else chosen, out, max_chars=args.max_chars, as_json=args.json)
        return 0
    try:
        conversations = [read(path) for path in named_paths(logs, args.chat)]
    except (LookupError, OSError) as error:
        print(error, file=sys.stderr)
        return 1
    for position, conversation in enumerate(conversations):
        chosen = select(
            conversation.messages,
            answers_only=args.answers_only,
            notices=args.notices,
            progress=args.progress,
            since=args.since,
            until=args.until,
            last=args.last,
            grep=args.grep,
        )
        if args.json:
            wanted = {id(message) for message in chosen}
            entries = [entry for entry in entries_of(conversation, logs) if id(entry.message) in wanted]
            write_entries(entries, out, max_chars=args.max_chars, as_json=True)
            continue
        if position:
            out.write("\n")
        write(conversation, chosen, out, max_chars=args.max_chars)
    return 0


if __name__ == "__main__":
    try:
        status = main()
        sys.stdout.flush()
    except BrokenPipeError:
        # A reader such as `head` stopped reading; what it took was printed.
        os.dup2(os.open(os.devnull, os.O_WRONLY), sys.stdout.fileno())
        status = 0
    sys.exit(status)
