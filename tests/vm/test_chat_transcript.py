#!/usr/bin/env python3

from __future__ import annotations

import argparse
import contextlib
import datetime
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))

import atomic_file  # noqa: E402
import chat_transcript  # noqa: E402

CHAT = "0f" * 16
SIBLING = "0f0f0f0f" + "1" * 24
OTHER = "5e" * 16
PROGRESS = "seeddesk:progress-v1:claude:claude-opus-5-5:thinking_1"
PROGRESS_STREAM = "seeddesk:progress-v1:claude:claude-opus-5-5:thinking_2"
BASE = 1_791_000_000_000


def at(second: int) -> int:
    return BASE + second * 1_000


def when(second: int) -> str:
    return chat_transcript.when(at(second))


HEADER = {
    "kind": "created",
    "schema": 2,
    "uuid": CHAT,
    "chat": 7,
    "agent": {"kind": "single", "model": "claude-opus55"},
    "branch": f"mutator/{CHAT}/chat-7",
    "worktree": "/work/chat-7",
    "base_branch": "main",
    "base_oid": "f" * 40,
    "worktrees_on_demand": True,
    "created_unix_ms": at(0),
}

WAKE = (
    "Mutator resumed this conversation from its broker-owned wait for your authoritative gate.\n"
    "Verdict: passed"
)

# Mutator transcript fixture: interleaved answer deltas, re-sent growing progress lines, in-place
# gate notices, wakes, crash-resent user messages, replaced answers, tripled failures, and unknown
# record kinds.
CONVERSATION = [
    HEADER,
    {"kind": "user", "item": "host-command:1", "text": "Review the linked chat.", "at_unix_ms": at(1)},
    {"kind": "delta", "item": "claude:a#1", "text": "I'll read ", "at_unix_ms": at(2)},
    {"kind": "notice", "item": PROGRESS, "text": "Reading", "at_unix_ms": at(3)},
    {"kind": "delta", "item": "claude:a#1", "text": "the transcript"},
    {"kind": "notice", "item": PROGRESS, "text": "Reading the transcript"},
    {"kind": "notice_delta", "item": PROGRESS_STREAM, "text": "Stream", "at_unix_ms": at(3)},
    {"kind": "notice_delta", "item": PROGRESS_STREAM, "text": "ing"},
    {"kind": "delta", "item": "claude:b#1", "text": "Second ", "at_unix_ms": at(4)},
    {"kind": "delta", "item": "claude:a#1", "text": " first."},
    {"kind": "delta", "item": "claude:b#1", "text": "answer."},
    {"kind": "notice", "item": "gate-wait:1", "text": "Agent parked while its gate runs. Elapsed: 3s", "at_unix_ms": at(5)},
    {"kind": "notice_update", "item": "gate-wait:1", "text": "Agent parked while its gate runs. Elapsed: 9s"},
    {"kind": "notice_update", "item": "gate-wait:unknown", "text": "names no notice"},
    {"kind": "instruction", "item": "gate-wait-resume:1", "text": WAKE, "at_unix_ms": at(6)},
    {"kind": "user", "item": "host-command:1", "text": "Review the linked chat.", "at_unix_ms": at(7)},
    {"kind": "delta", "item": "claude:c#1", "text": "Gate pass", "at_unix_ms": at(8)},
    {"kind": "final", "item": "claude:c#1", "text": "Gate passed; here is the report.\n"},
    {"kind": "system", "text": "Continuing with Claude account Second.", "at_unix_ms": at(9)},
    {"kind": "failure", "text": "Could not reach the chat host.", "at_unix_ms": at(10)},
    {"kind": "failure", "text": "Could not reach the chat host.", "at_unix_ms": at(11)},
    {"kind": "failure", "text": "Could not reach the chat host.", "at_unix_ms": at(12)},
    {
        "kind": "retargeted",
        "item": "host-command:2",
        "from": {"kind": "single", "model": "claude-opus55"},
        "to": {"kind": "single", "model": "claude-opus55"},
    },
    {"kind": "a_kind_a_later_mutator_writes", "text": "never shown", "at_unix_ms": at(13)},
    {"kind": "user", "item": "host-command:2", "text": "Thanks.", "at_unix_ms": at(14)},
]
# The record the Mutator was still writing when the transcript was read.
UNFINISHED = '{"kind": "delta", "item": "claude:d#1", "text": "half wri'

HEADING = (
    f"Chat 7 {CHAT} · started on claude-opus55 · created {when(0)}\n"
    f"Branch mutator/{CHAT}/chat-7, from main at ffffffffffff\n"
    "Workspace /work/chat-7\n"
)


class ChatTranscriptTest(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory()
        self.logs = Path(self.directory.name)

    def tearDown(self) -> None:
        self.directory.cleanup()

    def write(self, chat: str, records: list[dict], tail: str = "") -> Path:
        path = self.logs / f"{chat}.jsonl"
        with atomic_file.replacing(path) as transcript:
            for record in records:
                transcript.write(json.dumps(record) + "\n")
            transcript.write(tail)
        return path

    def run_reader(self, *argv: str) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stderr(err):
            status = chat_transcript.main([*argv, "--logs", os.fspath(self.logs)], out=out)
        return status, out.getvalue(), err.getvalue()

    def test_the_conversation_is_printed_in_order_with_each_answer_whole(self) -> None:
        self.write(CHAT, CONVERSATION, UNFINISHED)
        status, out, err = self.run_reader(CHAT)
        self.assertEqual((status, err), (0, ""))
        self.assertEqual(
            out,
            HEADING
            + f"\n=== User · {when(1)} ===\nReview the linked chat.\n"
            + f"\n=== Agent · {when(2)} ===\nI'll read the transcript first.\n"
            + f"\n=== Agent · {when(4)} ===\nSecond answer.\n"
            + f"\n=== Mutator → agent · {when(6)} ===\n{WAKE}\n"
            + f"\n=== Agent · {when(8)} ===\nGate passed; here is the report.\n"
            + f"\n=== Mutator · {when(9)} ===\nContinuing with Claude account Second.\n"
            + f"\n=== Failure · {when(10)} ===\nCould not reach the chat host. (repeated 3 times)\n"
            + f"\n=== User · {when(14)} ===\nThanks.\n",
        )

    def test_notices_and_progress_lines_appear_once_with_their_last_text(self) -> None:
        self.write(CHAT, CONVERSATION, UNFINISHED)
        _, out, _ = self.run_reader(CHAT, "--notices", "--progress")
        headings = re.findall(r"^=== (.*) ===$", out, re.M)
        self.assertEqual(
            headings,
            [
                f"User · {when(1)}",
                f"Agent · {when(2)}",
                f"Progress · {when(3)}",
                f"Progress · {when(3)}",
                f"Agent · {when(4)}",
                f"Notice · {when(5)}",
                f"Mutator → agent · {when(6)}",
                f"Agent · {when(8)}",
                f"Mutator · {when(9)}",
                f"Failure · {when(10)}",
                f"User · {when(14)}",
            ],
        )
        self.assertIn(f"=== Progress · {when(3)} ===\nReading the transcript\n", out)
        self.assertIn(f"=== Progress · {when(3)} ===\nStreaming\n", out)
        self.assertIn(f"=== Notice · {when(5)} ===\nAgent parked while its gate runs. Elapsed: 9s\n", out)
        self.assertNotIn("Elapsed: 3s", out)
        self.assertNotIn("names no notice", out)
        _, only_progress, _ = self.run_reader(CHAT, "--progress")
        self.assertIn("=== Progress", only_progress)
        self.assertNotIn("=== Notice", only_progress)

    def test_the_last_answer_is_the_final_report_not_the_wake_after_it(self) -> None:
        self.write(CHAT, CONVERSATION)
        status, out, _ = self.run_reader(CHAT, "--answers-only", "--last", "1")
        self.assertEqual(status, 0)
        self.assertEqual(out, HEADING + f"\n=== Agent · {when(8)} ===\nGate passed; here is the report.\n")
        _, answers, _ = self.run_reader(CHAT, "--answers-only")
        self.assertEqual(re.findall(r"^=== (\w+)", answers, re.M), ["Agent", "Agent", "Agent"])

    def test_since_keeps_what_began_at_or_after_it(self) -> None:
        self.write(CHAT, CONVERSATION)
        _, out, _ = self.run_reader(CHAT, "--since", when(8))
        self.assertEqual(
            re.findall(r"^=== (.*) ===$", out, re.M),
            [f"Agent · {when(8)}", f"Mutator · {when(9)}", f"Failure · {when(10)}", f"User · {when(14)}"],
        )
        _, tail, _ = self.run_reader(CHAT, "--since", when(4), "--last", "2")
        self.assertEqual(re.findall(r"^=== (.*) ===$", tail, re.M), [f"Failure · {when(10)}", f"User · {when(14)}"])

    def test_an_untimed_message_began_with_the_timed_one_before_it(self) -> None:
        self.write(
            CHAT,
            [
                HEADER,
                {"kind": "user", "text": "Older than any time."},
                {"kind": "user", "text": "Timed.", "at_unix_ms": at(5)},
                {"kind": "user", "text": "Untimed after it."},
            ],
        )
        _, out, _ = self.run_reader(CHAT, "--since", when(5))
        self.assertNotIn("Older than any time.", out)
        self.assertIn(f"=== User · {when(5)} ===\nTimed.\n", out)
        self.assertIn("\n=== User ===\nUntimed after it.\n", out)

    def test_a_time_of_day_means_today(self) -> None:
        now = datetime.datetime(2026, 10, 4, 9, 0)
        self.assertEqual(
            chat_transcript.since_unix_ms("12:30", now=now),
            int(datetime.datetime(2026, 10, 4, 12, 30).timestamp() * 1000),
        )
        self.assertEqual(
            chat_transcript.since_unix_ms("2026-10-03 22:00"),
            int(datetime.datetime(2026, 10, 3, 22, 0).timestamp() * 1000),
        )
        with self.assertRaisesRegex(argparse.ArgumentTypeError, "not a local time"):
            chat_transcript.since_unix_ms("yesterday")

    def test_a_mixed_chat_names_the_model_of_every_answer(self) -> None:
        # The answers before the chat became mixed name no model: the record
        # that made it mixed says whose they were.
        self.write(
            CHAT,
            [
                {**HEADER, "agent": {"kind": "single", "model": "codex-astra"}},
                {"kind": "delta", "item": "codex:1", "text": "First.", "at_unix_ms": at(1)},
                {"kind": "mixed", "from": "codex-astra"},
                {"kind": "delta", "item": "claude:2", "text": "Second.", "model": "claude-opus55", "at_unix_ms": at(2)},
            ],
        )
        _, out, _ = self.run_reader(CHAT)
        self.assertIn(f"=== Agent (codex-astra) · {when(1)} ===\nFirst.\n", out)
        self.assertIn(f"=== Agent (claude-opus55) · {when(2)} ===\nSecond.\n", out)

    def test_a_chat_made_solo_again_names_its_one_model_on_the_answers_after(self) -> None:
        # Answers written once a mixed chat became solo name no model either:
        # the record that made it solo says whose they are.
        self.write(
            CHAT,
            [
                {**HEADER, "agent": {"kind": "mixed"}},
                {"kind": "delta", "item": "claude:1", "text": "Mixed.", "model": "claude-opus55", "at_unix_ms": at(1)},
                {"kind": "solo", "model": "codex-astra", "fed": 1},
                {"kind": "delta", "item": "2", "text": "Solo.", "at_unix_ms": at(2)},
            ],
        )
        _, out, _ = self.run_reader(CHAT)
        self.assertIn(f"=== Agent (claude-opus55) · {when(1)} ===\nMixed.\n", out)
        self.assertIn(f"=== Agent (codex-astra) · {when(2)} ===\nSolo.\n", out)

    def test_the_header_says_where_the_chat_worked_and_whether_it_is_archived(self) -> None:
        legacy = {key: value for key, value in HEADER.items() if key not in ("agent", "worktrees_on_demand")}
        self.write(OTHER, [{**legacy, "uuid": OTHER, "model": "claude-opus45"}])
        (self.logs / f"{OTHER}.archived").touch()
        _, out, _ = self.run_reader(OTHER)
        self.assertEqual(
            out,
            f"Chat 7 {OTHER} · started on claude-opus45 · created {when(0)} · archived\n"
            f"Branch mutator/{CHAT}/chat-7, from main at ffffffffffff\n"
            "Worktree /work/chat-7\n",
        )

    def test_a_chat_is_named_by_its_identity_its_link_or_a_unique_start(self) -> None:
        self.write(CHAT, [HEADER])
        self.write(SIBLING, [{**HEADER, "uuid": SIBLING}])
        self.write(OTHER, [{**HEADER, "uuid": OTHER}])
        (self.logs / f"{OTHER}.activity.jsonl").touch()
        for name in (OTHER, f"chat:{OTHER}", OTHER[:8], f"{OTHER[:8]}…", OTHER.upper()):
            with self.subTest(name=name):
                self.assertEqual(chat_transcript.resolve(self.logs, name), self.logs / f"{OTHER}.jsonl")
        with self.assertRaisesRegex(LookupError, f"2 chats' identities start with 0f0f0f0f: {CHAT}, {SIBLING}"):
            chat_transcript.resolve(self.logs, "0f0f0f0f")
        with self.assertRaisesRegex(LookupError, "at least 8 characters"):
            chat_transcript.resolve(self.logs, OTHER[:7])
        with self.assertRaisesRegex(LookupError, "No chat whose identity starts with"):
            chat_transcript.resolve(self.logs, "abcdef01")
        with self.assertRaisesRegex(LookupError, "has a transcript"):
            chat_transcript.resolve(self.logs, "a" * 32)
        status, out, err = self.run_reader("0f0f0f0f")
        self.assertEqual((status, out), (1, ""))
        self.assertIn("Give more of it.", err)

    def test_the_program_reads_the_chat_logs_its_environment_names(self) -> None:
        self.write(CHAT, CONVERSATION)
        environment = {**os.environ, chat_transcript.LOGS_ENV: os.fspath(self.logs)}
        command = [sys.executable, "-B", os.fspath(ROOT / "scripts/chat_transcript.py")]
        shown = subprocess.run(
            [*command, CHAT[:10], "--answers-only", "--last", "1"],
            capture_output=True,
            text=True,
            env=environment,
            timeout=60,
            check=False,
        )
        self.assertEqual((shown.returncode, shown.stderr), (0, ""))
        self.assertTrue(shown.stdout.endswith("===\nGate passed; here is the report.\n"))
        missing = subprocess.run(
            [*command, "a" * 32], capture_output=True, text=True, env=environment, timeout=60, check=False
        )
        self.assertEqual(missing.returncode, 1)
        self.assertIn("has a transcript", missing.stderr)

    def test_every_record_kind_the_mutator_writes_is_known(self) -> None:
        # A kind the Mutator starts writing must be taught to the replay
        # here, or its messages would silently go missing from every reading.
        source = (ROOT / "crates/seeddesk-mutator-backend/src/store/transcript/record.rs").read_text(encoding="utf-8")
        declaration = '#[serde(tag = "kind", rename_all = "snake_case")]\npub enum TranscriptRecord {'
        self.assertIn(declaration, source)
        body = source.split(declaration, 1)[1].split("\n}\n", 1)[0]
        variants = re.findall(r"^    ([A-Z]\w*)\b", body, re.M)
        kinds = {re.sub(r"(?<!^)(?=[A-Z])", "_", variant).lower() for variant in variants}
        self.assertIn("notice_update", kinds)
        self.assertIn("notice_delta", kinds)
        self.assertEqual(kinds, chat_transcript.RECORD_KINDS)

    def history_fixture(self) -> None:
        self.write(CHAT, [
            HEADER,
            {"kind": "user", "text": "Opening with no recorded author", "at_unix_ms": at(1)},
            {"kind": "delta", "item": "answer", "text": "Which ", "at_unix_ms": at(2)},
            {"kind": "notice", "item": PROGRESS, "text": "thinking", "at_unix_ms": at(3)},
            {"kind": "delta", "item": "answer", "text": "option?"},
            {"kind": "final", "item": "answer", "text": "Which option: A or B?"},
            {"kind": "user", "item": "host-command:reply", "text": "A", "at_unix_ms": at(5)},
            {"kind": "user", "item": "host-command:reply", "text": "A", "at_unix_ms": at(6)},
            {"kind": "notice", "item": "question-reply-person", "text": "Reply to the agent's questions:\n\nKeep the setting?\nYes\n", "at_unix_ms": at(8)},
            {"kind": "notice", "item": "question-reply-agent", "text": f"[The chat that prepared this one](chat:{OTHER}) answered the agent's questions:\n\nKeep it?\nNo\n", "at_unix_ms": at(9)},
            {"kind": "notice", "item": "question-reply-cancelled", "text": "Reply to the agent's questions:\n\nKeep it?\n[Cancelled by the user]\n", "at_unix_ms": at(10)},
            {"kind": "instruction", "item": "question-answer:person", "text": "The person answered the question you asked with `ask_question`.\n\nKeep the setting?\nAnswer: Yes\n", "at_unix_ms": at(11)},
            {"kind": "instruction", "item": "parent-message:held", "text": f"[The chat that prepared this one](chat:{OTHER}) writes to you.\nHeld message", "at_unix_ms": at(12)},
        ], UNFINISHED)
        self.write(OTHER, [
            {**HEADER, "uuid": OTHER},
            {"kind": "user", "text": "An agent prepared this opening", "at_unix_ms": at(0)},
            {"kind": "delta", "item": "answer", "text": "Ready", "at_unix_ms": at(2)},
            {"kind": "user", "item": "user:Archived-persons-follow-up", "text": "Archived person's follow-up", "at_unix_ms": at(4)},
        ])
        atomic_file.write_text(self.logs / f"{OTHER}.spawned-by", CHAT)
        (self.logs / f"{OTHER}.archived").touch()
        atomic_file.write_text(self.logs / f"{OTHER}.name", "Archived title")
        self.write(SIBLING, [
            {**HEADER, "uuid": SIBLING, "repair": {"operation_id": "repair"}},
            {"kind": "user", "text": "Templated repair opening", "at_unix_ms": at(3)},
            {"kind": "instruction", "text": "Mutator repair instructions", "at_unix_ms": at(7)},
        ])
        # Companion activity files must not be read as conversations.
        atomic_file.write_text(self.logs / f"{CHAT}.activity.jsonl", '{"kind":"user","text":"tool payload"}\n')

    def history_rows(self, *argv: str) -> tuple[list[dict], str]:
        status, out, err = self.run_reader("--all", "--json", *argv)
        self.assertEqual(status, 0, err)
        return [json.loads(line) for line in out.splitlines()], err

    def test_cross_chat_person_history_keeps_replies_and_question_context_once(self) -> None:
        self.history_fixture()
        rows, err = self.history_rows("--person-only", "--include-archived", "--with-context",
                                     "--since", when(0), "--until", when(10))
        self.assertEqual([r["text"] for r in rows], [
            "Archived person's follow-up", "A", "Reply to the agent's questions:\n\nKeep the setting?\nYes\n",
        ])
        self.assertEqual([r["origin"] for r in rows], ["person", "person", "person_answer"])
        self.assertEqual(rows[0]["chat"], OTHER)
        self.assertEqual(rows[0]["title"], "Archived title")
        self.assertTrue(rows[0]["archived"])
        self.assertEqual(rows[1]["context"]["text"], "Which option: A or B?")
        self.assertEqual(rows[1]["at_unix_ms"], at(5))
        self.assertIn("unknown authorship", err)
        active, _ = self.history_rows("--person-only")
        self.assertEqual([r["text"] for r in active], ["A", rows[2]["text"]])

    def test_origin_labels_use_durable_evidence_and_never_boilerplate(self) -> None:
        self.history_fixture()
        fleet = "1a" * 16
        self.write(fleet, [{**HEADER, "uuid": fleet},
                           {"kind": "user", "text": "Fleet opening", "at_unix_ms": at(6)}])
        atomic_file.write_text(self.logs / f"{fleet}.group", CHAT)
        rows, _ = self.history_rows("--include-archived", "--notices", "--first-only")
        self.assertEqual([r["origin"] for r in rows], ["prepared", "unknown", "template", "fleet"])
        self.assertEqual(rows[0]["source_chat"], CHAT)
        self.assertEqual(rows[3]["source_chat"], CHAT)
        all_rows, _ = self.history_rows("--notices")
        self.assertIn("held", [r["origin"] for r in all_rows])
        self.assertIn("mutator", [r["origin"] for r in all_rows])
        self.assertIn("agent_answer", [r["origin"] for r in all_rows])
        # A typed-looking opening is unknown; text copied from a template is
        # also unknown without provenance. Neither is silently called person.
        unknown, _ = self.history_rows("--person-only", "--include-unknown", "--first-only")
        self.assertEqual([r["origin"] for r in unknown], ["unknown"])

    def test_coordinator_opening_and_copied_conversation_are_not_person_typing(self) -> None:
        prefix = (f"[The coordinator chat {OTHER} started this chat and wrote its opening; "
                  "the person did not press anything. Gate mode: mandatory.]\n")
        self.write(CHAT, [HEADER, {"kind": "user", "text": prefix + "Build it", "at_unix_ms": at(1)}])
        copied = "2b" * 16
        self.write(copied, [
            {**HEADER, "uuid": copied, "duplicated_from": CHAT, "duplicated_messages": 3},
            {"kind": "user", "text": "copied opening", "at_unix_ms": at(1)},
            {"kind": "delta", "item": "answer", "text": "copied answer", "at_unix_ms": at(2)},
            {"kind": "user", "item": "user:copied-follow-up", "text": "copied follow-up", "at_unix_ms": at(3)},
            {"kind": "user", "item": "user:fresh-follow-up", "text": "fresh follow-up", "at_unix_ms": at(4)},
        ])
        rows, _ = self.history_rows()
        self.assertEqual(rows[0]["origin"], "prepared")
        self.assertEqual(rows[0]["source_chat"], OTHER)
        people, _ = self.history_rows("--person-only")
        self.assertEqual([r["text"] for r in people], ["fresh follow-up"])

    def test_cross_chat_dates_are_half_open_and_untimed_messages_stay_explicit(self) -> None:
        self.write(CHAT, [HEADER,
            {"kind": "user", "text": "untimed opening"},
            {"kind": "delta", "item": "a", "text": "ready", "at_unix_ms": at(1)},
            {"kind": "user", "item": "user:start", "text": "start", "at_unix_ms": at(2)},
            {"kind": "user", "item": "user:no-timestamp", "text": "no timestamp"},
            {"kind": "user", "item": "user:end", "text": "end", "at_unix_ms": at(3)},
        ])
        rows, err = self.history_rows("--person-only", "--since", when(2), "--until", when(3))
        self.assertEqual([r["text"] for r in rows], ["start"])
        self.assertIn("2 undated", err)
        all_rows, _ = self.history_rows("--person-only")
        self.assertEqual([r["text"] for r in all_rows], ["start", "end", "no timestamp"])
        self.assertIsNone(all_rows[-1]["local_time"])
        status, out, _ = self.run_reader(CHAT, "--until", when(3))
        self.assertEqual(status, 0)
        self.assertNotIn("\nend\n", out)

    def test_cross_chat_scan_reads_each_transcript_once_and_limits_each_message(self) -> None:
        self.history_fixture()
        with mock.patch.object(chat_transcript, "read", wraps=chat_transcript.read) as reads:
            rows, _ = self.history_rows("--include-archived", "--person-only", "--last", "1",
                                       "--max-chars", "7", "--with-context")
        self.assertEqual(reads.call_count, 3)
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["text"], "Reply t\n[truncated]")
        self.assertTrue(rows[0]["truncated"])
        self.assertEqual(rows[0]["context"]["text"], "Which o\n[truncated]")
        _, out, _ = self.run_reader("--all", "--person-only", "--with-context", "--max-chars", "40")
        self.assertIn(f"chat {CHAT}", out)
        self.assertIn("origin=person_answer", out)
        self.assertIn("--- Preceding agent reply ---\nWhich option: A or B?", out)

    def test_history_argument_errors_do_not_silently_change_selection(self) -> None:
        for argv in (("--all", CHAT), ("--all", "--status"), (CHAT, "--include-archived"),
                     (CHAT, "--first-only"), ("--all", "--include-unknown"),
                     ("--all", "--with-context"), ("--all", "--person-only", "--answers-only"),
                     ("--all", "--since", when(2), "--until", when(2)),
                     ("--all", "--max-chars", "0"), (), ("--status", CHAT, "--grep", "x"),
                     (CHAT, "--grep", "(unclosed")):
            with self.subTest(argv=argv), contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as error:
                self.run_reader(*argv)
            self.assertEqual(error.exception.code, 2)

    def test_one_chat_is_read_as_json_with_each_message_bounded(self) -> None:
        self.write(CHAT, CONVERSATION, UNFINISHED)
        status, out, err = self.run_reader(CHAT, "--json", "--max-chars", "6")
        self.assertEqual((status, err), (0, ""))
        rows = [json.loads(line) for line in out.splitlines()]
        _, text, _ = self.run_reader(CHAT)
        self.assertEqual(len(rows), text.count("\n=== "))
        self.assertEqual({row["chat"] for row in rows}, {CHAT})
        self.assertEqual((rows[0]["speaker"], rows[0]["text"], rows[0]["truncated"], rows[0]["at_unix_ms"]),
                         ("user", "Review\n[truncated]", True, at(1)))
        self.assertEqual((rows[-1]["text"], rows[-1]["truncated"]), ("Thanks\n[truncated]", True))
        _, whole, _ = self.run_reader(CHAT, "--json", "--answers-only", "--last", "1")
        [answer] = [json.loads(line) for line in whole.splitlines()]
        self.assertEqual((answer["speaker"], answer["truncated"]), ("agent", False))
        self.assertIn("here is the report", answer["text"])
        _, plain, _ = self.run_reader(CHAT, "--max-chars", "6")
        self.assertTrue(plain.startswith(HEADING))
        self.assertIn(f"=== User · {when(1)} ===\nReview\n[truncated]\n", plain)

    def test_grep_is_a_case_insensitive_expression_and_last_counts_its_matches(self) -> None:
        self.write(CHAT, CONVERSATION, UNFINISHED)

        def texts(*argv: str) -> list[str]:
            status, out, err = self.run_reader(CHAT, "--json", *argv)
            self.assertEqual((status, err), (0, ""))
            return [json.loads(line)["text"].strip() for line in out.splitlines()]

        self.assertEqual(texts("--grep", "SECOND answer"), ["Second answer."])
        self.assertEqual(texts("--grep", "^(thanks|review)"), ["Review the linked chat.", "Thanks."])
        self.assertEqual(texts("--grep", "^(thanks|review)", "--last", "1"), ["Thanks."])
        self.assertEqual(texts("--grep", "elapsed"), [])
        self.assertEqual(texts("--grep", "elapsed", "--notices"), ["Agent parked while its gate runs. Elapsed: 9s"])
        self.assertEqual(texts("--grep", "no such words"), [])

    def test_grep_filters_the_cross_chat_history_too(self) -> None:
        self.history_fixture()
        rows, _ = self.history_rows("--include-archived", "--grep", "OPENING")
        self.assertTrue(rows)
        self.assertTrue(all("opening" in row["text"].lower() for row in rows), rows)
        people, _ = self.history_rows("--include-archived", "--person-only", "--grep", "follow-up")
        self.assertEqual([row["text"] for row in people], ["Archived person's follow-up"])

    def test_several_chats_are_read_one_after_another_in_the_order_named(self) -> None:
        self.write(CHAT, CONVERSATION, UNFINISHED)
        self.write(OTHER, [{**HEADER, "uuid": OTHER, "chat": 8},
                           {"kind": "user", "text": "Other opening", "at_unix_ms": at(0)},
                           {"kind": "delta", "item": "o", "text": "Other report", "at_unix_ms": at(1)}])
        singles = [self.run_reader(name)[1] for name in (OTHER, CHAT)]
        status, out, err = self.run_reader(OTHER[:8], f"chat:{CHAT}", OTHER)
        self.assertEqual((status, err), (0, ""))
        self.assertEqual(out, "\n".join(singles))
        # --last is each chat's own: this prints every chat's final report.
        _, reports, _ = self.run_reader(CHAT, OTHER, "--answers-only", "--last", "1", "--json")
        self.assertEqual([(row["chat"], row["text"].strip()) for row in map(json.loads, reports.splitlines())],
                         [(CHAT, "Gate passed; here is the report."), (OTHER, "Other report")])
        status, out, err = self.run_reader(CHAT, "a" * 32)
        self.assertEqual((status, out), (1, ""))
        self.assertIn("has a transcript", err)

    def test_missing_or_invalid_provenance_never_proves_a_person_wrote_an_opening(self) -> None:
        self.write(CHAT, [HEADER,
            {"kind": "user", "item": "host-command:opening", "text": "Handwritten-looking opening", "at_unix_ms": at(1)},
            {"kind": "delta", "item": "a", "text": "ready", "at_unix_ms": at(2)},
            {"kind": "user", "text": "Legacy follow-up without an operation", "at_unix_ms": at(3)},
        ])
        atomic_file.write_text(self.logs / f"{CHAT}.spawned-by", "not an identity")
        atomic_file.write_text(self.logs / f"{CHAT}.name", "bad\nname")
        rows, err = self.history_rows("--person-only")
        self.assertEqual(rows, [])
        self.assertIn("Excluded 2 user records", err)
        rows, _ = self.history_rows("--person-only", "--include-unknown")
        self.assertEqual([r["origin"] for r in rows], ["unknown", "unknown"])
        self.assertEqual(rows[0]["title"], "Handwritten-looking opening")
        atomic_file.write_text(self.logs / f"{CHAT}.spawned-by", OTHER)
        atomic_file.write_text(self.logs / f"{CHAT}.prepared-from-command-line", "command-line")
        rows, _ = self.history_rows("--first-only")
        self.assertEqual(rows[0]["source_chat"], OTHER)
        (self.logs / f"{CHAT}.spawned-by").unlink()
        rows, _ = self.history_rows("--first-only")
        self.assertEqual(rows[0]["origin"], "prepared")
        (self.logs / f"{CHAT}.prepared-from-command-line").unlink()
        atomic_file.write_text(self.logs / f"{CHAT}.prepared-from-application-crash", OTHER)
        rows, _ = self.history_rows("--first-only")
        self.assertEqual(rows[0]["origin"], "template")
        (self.logs / f"{CHAT}.prepared-from-application-crash").unlink()
        atomic_file.write_text(self.logs / f"{CHAT}.prepared-from-appearance-crash", OTHER)
        rows, _ = self.history_rows("--first-only")
        self.assertEqual(rows[0]["origin"], "template")
