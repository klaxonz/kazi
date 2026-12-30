"""Issue #17. Check compaction against HTTP traffic and persisted sessions.

Run uv run --python 3.12 --with pywinpty --with pyte python -B
docs/tui-next/tests/compaction.py [Compaction.test_exact_threshold].
All writes use a temporary git project. Neither gateway can reach a real model.
"""

import json
import os
import tempfile
import tomllib
import unittest
from collections import deque
from pathlib import Path
from threading import Event

from context import PANEL, BudgetHandler, cost, count
from discovery import MODELS, Gateway
from recovery import tool
from terminal import BINARY, ENTER, ESC, Chat, write_config

DOWN, F6, F7 = ESC + "[B", ESC + "[17~", ESC + "[18~"
MAIN = "auto/alpha"
BIG = "auto/large"
SMALL = "tiny"
ROUTE = "fast/" + MAIN
ASK = "Keep the original tests."
ANSWER = "TASK-DONE"
GOAL = "Preserve AUTH-73 and the test suite."
SUMMARY = """GOAL: preserve AUTH-73
CONSTRAINTS: do not remove tests
DECISIONS: reuse the existing storage
FILES: plan.txt was reviewed
CHECKS: smoke tests passed
OPEN: verify the release
NEXT: run integration tests"""
OVERFLOW = {
    "error": {
        "message": "maximum context length exceeded",
        "code": "context_length_exceeded",
    }
}


class Reply:
    """One response per summary or conversation request. Release to finish."""

    def __init__(self, value, hold=False):
        self.value = value
        self.started = Event()
        self.release = Event()
        self.done = Event()
        if not hold:
            self.release.set()


class Script(BudgetHandler):
    def do_POST(self):
        srv = self.server
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        srv.posts.append(body)
        stream = body.get("stream", False)
        queue = srv.conversation if stream else srv.summaries
        srv.record.append((srv.name, "chat" if stream else "summary", body))
        if not queue:
            self.reply(400, {"error": {"message": "Unexpected request"}})
            return
        reply = queue.popleft()
        reply.started.set()
        try:
            if not reply.release.wait(20):
                return
            value = reply.value
            if isinstance(value, int):
                self.reply(
                    value,
                    OVERFLOW if value == 400 else {"error": {"message": "unavailable"}},
                )
            elif stream:
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                delta = {"content": value} if isinstance(value, str) else value
                choice = {
                    "index": 0,
                    "delta": {"role": "assistant", **delta},
                    "finish_reason": "tool_calls" if "tool_calls" in delta else "stop",
                }
                self.wfile.write(
                    (
                        "data: "
                        + json.dumps({"choices": [choice]})
                        + "\n\ndata: [DONE]\n\n"
                    ).encode()
                )
            else:
                text, reason = value if isinstance(value, tuple) else (value, "stop")
                self.reply(
                    200,
                    {
                        "choices": [
                            {
                                "message": {"role": "assistant", "content": text},
                                "finish_reason": reason,
                            }
                        ]
                    },
                )
        except OSError:
            # The client closes the socket when a delayed summary is cancelled.
            pass
        finally:
            reply.done.set()


class Compaction(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="kazi-compact-")
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name)
        self.project = self.home / "kazi"
        self.sessions = self.home / "state/sessions"
        self.config = self.home / "config.toml"
        self.record = []
        self.fast, self.spare = Gateway(), Gateway()
        for srv, name in [(self.fast, "fast"), (self.spare, "spare")]:
            self.addCleanup(srv.stop)
            srv.name = name
            srv.record = self.record
            srv.RequestHandlerClass = Script
            srv.conversation = deque()
            srv.summaries = deque()
        self.fast.serve(
            {"id": MAIN, "context_window": 100000, "max_output_tokens": 30000},
            {"id": BIG, "context_window": 300000},
            {"id": SMALL, "context_window": 40000},
        )
        self.spare.serve({"id": MAIN, "context_window": 100000})
        self.configure()

    def configure(self, *, routes=None, fallback=False, reserve=0, **settings):
        write_config(
            self.home,
            "fast",
            {
                "type": "openai",
                "base_url": self.fast.url,
                "model": MAIN,
                "no_auth": True,
            },
            mode="edit",
        )
        text = self.config.read_text(encoding="utf8")
        agent = "[agent]\nmax_retries = 0"
        if fallback:
            agent += f'\nfallback = "spare/{MAIN}"\nauto_fallback = true'
            text += f'\n[providers.spare]\ntype = "openai"\nbase_url = "{self.spare.url}"\nmodel = "{MAIN}"\nno_auth = true\n'
        text = text.replace("[agent]", agent).replace(
            "max_rounds = 5", "max_rounds = 10"
        )
        text = text.replace(
            "allow_commands = []",
            'allow_commands = ["call counter.cmd"]\noutput_limit = 500000',
        )
        if reserve:
            text += f'\n[models."{ROUTE}"]\nmax_output_tokens = {reserve}\n'
        global_policy = {
            "enabled": True,
            "mode": "percent",
            "trigger": 80,
            "target": 60,
            "methods": ["summary"],
            "prepare": False,
            "idle": False,
            **settings,
        }

        def section(table, options):
            return f"\n[{table}]\n" + "".join(
                f"{key} = {json.dumps(value)}\n" for key, value in options.items()
            )

        text += section("compaction", global_policy)
        for route, options in (routes or {}).items():
            text += section(f'compaction.routes."{route}"', options)
        self.config.write_text(text, encoding="utf8")

    def schedule(self, *responses, summary=False, hold=False, backup=False):
        srv = self.spare if backup else self.fast
        queue = srv.summaries if summary else srv.conversation
        for value in responses:
            reply = Reply(value, hold)
            self.addCleanup(reply.release.set)
            queue.append(reply)
        return reply

    def summarise(self, value=SUMMARY, **kwargs):
        return self.schedule(value, summary=True, **kwargs)

    def start(self, resume=False, limit=100000, profile=None, *, extra=None):
        self.chat = Chat(
            self.home,
            "--resume compact" if resume else "compact",
            binary=os.getenv("KAZI_TEST_EXE", BINARY),
            width=170,
            height=46,
            extra={
                "NO_PROXY": "127.0.0.1",
                **({"KAZI_PROFILE": profile} if profile else {}),
                **(extra or {}),
            },
        )
        self.addCleanup(self.chat.close)
        self.chat.wait("alpha", count(limit), timeout=12)
        return self.chat

    def path(self, name="compact"):
        return self.sessions / (name + ".json")

    def saved(self, name="compact"):
        return json.loads(self.path(name).read_text(encoding="utf8"))

    def archive(self):
        return [
            json.loads(p.read_text(encoding="utf8"))
            for p in (self.home / "state/context-archive").glob("*/*.json")
        ]

    def seed(self, usage, limit=100000, *, extra=None):
        """Create an exact estimate, keeping the newest 400 turns short."""
        chat = self.start(limit=limit)
        fixed = self.used(f"/ {limit} tokens")
        chat.close()
        data = self.saved()
        self.original = []
        for i in range(412):
            self.original.extend(
                [
                    {"role": "user", "content": GOAL if not i else f"user-{i:03}"},
                    {"role": "assistant", "content": "done"},
                ]
            )
        padding = usage - fixed - sum(cost(m["content"]) for m in self.original)
        self.assertGreater(padding, 0)
        each, remainder = divmod(padding, 12)
        for i in range(12):
            self.original[2 * i + 1]["content"] += "abcd" * (each + (i < remainder))
        data["messages"] = self.original
        self.path().write_text(json.dumps(data), encoding="utf8")
        return self.start(resume=True, limit=limit, extra=extra)

    def sequence(self, *expected):
        self.assertEqual([kind for _, kind, _ in self.record], list(expected))

    def report(self, *labels):
        rows = self.chat.step(
            "/context" + ENTER, "Context", "Pinned", *labels, missing=["/context"]
        )
        text = "\n".join(rows)
        self.chat.step(ESC, missing=["Last prompt"])
        return text

    def used(self, *labels):
        text = self.report(*labels)
        return int(PANEL.search(text).group(1))

    def ask(self, question=ASK, answer=ANSWER):
        return self.chat.step(
            question + ENTER,
            answer,
            timeout=15,
            missing=["■"],
            predicate=lambda _: self.saved()["messages"][-1].get("content") == answer,
        )

    def check_applied(self):
        state = self.saved()
        self.assertIn("AUTH-73", state["system"])
        self.assertIn("smoke tests passed", state["system"])
        self.assertTrue(any(m.get("content") == "user-411" for m in state["messages"]))
        self.assertFalse(any(m.get("content") == GOAL for m in state["messages"]))
        self.assertTrue(any(GOAL in str(entry["messages"]) for entry in self.archive()))
        [summary] = [body for _, kind, body in self.record if kind == "summary"]
        self.assertFalse(summary.get("tools"))
        self.assertIn(GOAL, summary["messages"][1]["content"])

    def test_exact_threshold(self):
        chat = self.seed(80000 - cost(ASK))
        self.assertEqual(
            self.used("80%", "80000 tokens", "60000 tokens"), 80000 - cost(ASK)
        )
        self.summarise()
        self.schedule(ANSWER)
        self.ask()
        self.sequence("summary", "chat")
        self.check_applied()
        sent = self.fast.posts[-1]["messages"]
        store = self.saved()
        self.assertEqual(sent[0]["content"], store["system"])
        self.assertEqual(sent[1:], store["messages"][:-1])
        used = self.used("Compactions   1", "Last result", "0 trims")
        self.assertLessEqual(used, 60000 + cost(ANSWER))
        released = 80000 - (used - cost(ANSWER))
        chat.close()
        self.start(resume=True)
        self.check_applied()
        self.assertEqual(
            self.used(
                "Compactions   1",
                f"~{released} tokens released",
                "Last result",
                "0 trims",
            ),
            used,
        )
        self.schedule("RESUMED")
        self.ask("Continue from the saved summary", "RESUMED")
        self.sequence("summary", "chat", "chat")
        next_messages = self.fast.posts[-1]["messages"]
        self.assertIn("AUTH-73", next_messages[0]["content"])
        self.assertEqual(next_messages[1:-1], store["messages"])
        [archive] = self.archive()
        self.assertEqual(archive["messages"][: len(self.original)], self.original)

    def test_below_threshold(self):
        chat = self.seed(79999 - cost(ASK) - cost(ANSWER))
        self.schedule(ANSWER)
        self.ask()
        self.sequence("chat")
        self.assertEqual(self.used("80000 tokens", "60000 tokens"), 79999)
        self.assertEqual(self.saved()["messages"][:-2], self.original)
        self.assertTrue(chat.pty.isalive())

    def test_after_answer(self):
        self.seed(80000 - cost(ASK) - cost(ANSWER))
        self.schedule(ANSWER)
        self.summarise()
        self.ask()
        self.sequence("chat", "summary")
        self.check_applied()
        self.assertLessEqual(self.used(), 60000)

    def test_reserved_output(self):
        self.configure(reserve=20000)
        self.fast.serve(
            {"id": MAIN, "context_window": 120000, "max_output_tokens": 30000}
        )
        self.seed(80000 - cost(ASK), limit=100000)
        self.assertEqual(
            self.used("80000 tokens", "60000 tokens", "20000 for this reply"),
            80000 - cost(ASK),
        )
        self.summarise()
        self.schedule(ANSWER)
        self.ask()
        self.sequence("summary", "chat")
        self.assertEqual(self.fast.posts[-1]["max_tokens"], 20000)
        self.check_applied()

    def switch(self, route):
        self.chat.step(
            MODELS + route,
            route,
            predicate=lambda f: any(
                "❯" in row and route in row for row in f.splitlines()
            ),
        )
        self.chat.step(ENTER, missing=["Models", "Find "])

    def test_fixed(self):
        self.configure(mode="tokens", trigger=50000, target=30000)
        self.seed(50000 - cost(ASK))
        self.report("50000 tokens", "30000 tokens")
        self.switch("fast/" + BIG)
        self.report("/ 300000 tokens", "50000 tokens", "30000 tokens")
        self.summarise()
        self.schedule(ANSWER)
        self.ask()
        self.sequence("summary", "chat")
        self.check_applied()
        self.switch("fast/" + SMALL)
        self.report("/ 40000 tokens", "32000 tokens", "24000 tokens", "50000")
        self.switch(ROUTE)
        self.report("50000 tokens", "30000 tokens")

    def test_route_priority(self):
        routes = {
            "fast/*": {"trigger": 75, "target": 55},
            "fast/auto/*": {"trigger": 72, "target": 52},
            ROUTE: {"trigger": 68, "target": 48},
        }
        self.configure(routes=routes)
        chat = self.start()
        self.report("68000 tokens", "48000 tokens", "Policy from", ROUTE)
        self.switch("fast/" + BIG)
        self.report("216000 tokens", "156000 tokens", "fast/auto/*")
        self.switch("fast/" + SMALL)
        self.report("30000 tokens", "22000 tokens", "fast/*")
        self.switch(ROUTE)
        self.report("68000 tokens", "48000 tokens")
        chat.close()
        self.start(resume=True)
        self.report("68000 tokens", "48000 tokens")

    def test_fallback(self):
        self.configure(fallback=True, routes={"spare/*": {"trigger": 50, "target": 40}})
        self.seed(59000)
        self.schedule(503)
        self.summarise(backup=True)
        self.schedule(ANSWER, backup=True)
        self.ask()
        self.sequence("chat", "summary", "chat")
        self.assertEqual([srv for srv, _, _ in self.record], ["fast", "spare", "spare"])
        self.assertIn(GOAL, self.fast.posts[0]["messages"][1]["content"])
        self.assertIn("AUTH-73", self.spare.posts[-1]["messages"][0]["content"])
        self.report("spare/*", "50000 tokens", "40000 tokens")
        self.check_applied()

    def test_controls(self):
        chat = self.start()
        original = self.config.read_bytes()
        chat.step("/settings" + ENTER, "Settings")
        chat.step("c", "Context management", "Global", "80000", "60000")
        chat.step(DOWN * 3 + ENTER + "85" + ENTER, "Target must be positive")
        chat.step(F6, "Target must be positive", "Context management")
        self.assertEqual(self.config.read_bytes(), original)
        chat.step(ENTER + "45" + ENTER, "80000", "45000")
        chat.step(F6, "Settings", "Context saved")
        chat.step(
            ESC, "alpha", predicate=lambda frame: "alpha" in frame.splitlines()[-2]
        )
        self.report("80000 tokens", "45000 tokens")
        policy = tomllib.loads(self.config.read_text(encoding="utf8"))["compaction"]
        self.assertEqual(policy["trigger"], 80)
        self.assertEqual(policy["target"], 45)
        chat.step("/settings" + ENTER, "Settings")
        chat.step("c", "Context management")
        chat.step(F7, "60000")
        chat.step(F6, "Settings", "Context saved")
        chat.step(
            ESC, "alpha", predicate=lambda frame: "alpha" in frame.splitlines()[-2]
        )
        self.report("80000 tokens", "60000 tokens")

    def test_profile_reset(self):
        """Removing a profile override must immediately reveal the base model policy."""
        self.configure(
            routes={
                "fast/*": {"trigger": 75, "target": 55},
                ROUTE: {"trigger": 68, "target": 48},
            }
        )
        original = self.config.read_bytes()
        profile = self.home / "profiles/work.toml"
        profile.parent.mkdir(exist_ok=True)
        profile.write_text(
            f'[compaction.routes."{ROUTE}"]\ntrigger=65\ntarget=45\n', encoding="utf8"
        )
        chat = self.start(profile="work")
        self.report("65000 tokens", "45000 tokens")
        chat.resize(40, 16)
        chat.step("/settings" + ENTER, "Settings")
        chat.step("c", "Global")
        chat.step("\t", "Current", "65000", "45000")
        chat.step(F7, "Inherit base model on save", "68000", "48000")
        chat.step(F6, "Context saved", "Current (base)")
        saved = tomllib.loads(profile.read_text(encoding="utf8"))
        self.assertNotIn(ROUTE, saved.get("compaction", {}).get("routes", {}))
        self.assertEqual(self.config.read_bytes(), original)
        chat.step(ESC, "alpha")
        chat.resize(120, 34)
        self.report("68000 tokens", "48000 tokens")

    def test_automatic_mode(self):
        self.configure(mode="auto", target=55)
        self.start()
        self.report("90000 tokens", "55000 tokens")
        self.switch("fast/" + SMALL)
        self.report("32000 tokens", "22000 tokens")

    def test_disabled(self):
        self.configure(enabled=False)
        chat = self.seed(85000)
        self.schedule(ANSWER)
        self.ask()
        self.sequence("chat")
        self.assertEqual(self.saved()["messages"][:-2], self.original)
        self.report("Auto-compact off")
        self.summarise()
        chat.step(
            "/compact" + ENTER,
            missing=["■"],
            predicate=lambda _: "AUTH-73" in self.saved()["system"],
        )
        self.sequence("chat", "summary")
        self.check_applied()

    def test_manual_force(self):
        self.configure(enabled=False)
        chat = self.seed(51000)
        self.summarise()
        chat.step(
            "/compact force" + ENTER,
            missing=["■"],
            predicate=lambda _: "AUTH-73" in self.saved()["system"],
        )
        self.sequence("summary")
        self.assertIn("AUTH-73", self.saved()["system"])
        self.assertIn("Auto-compact off", self.report())

    def test_protected(self):
        self.configure(keep_recent=35000, target=30)
        chat = self.seed(79999)
        chat.step("/pin 4" + ENTER, "pinned")
        self.summarise()
        self.schedule(ANSWER)
        self.ask()
        self.sequence("summary", "chat")
        sent = self.fast.posts[-1]["messages"]
        for idx in [4, 5, -2, -1]:
            self.assertTrue(
                any(row["content"] == self.original[idx]["content"] for row in sent)
            )
        saved = self.saved()["messages"]
        self.assertTrue(any(row.get("content") == "user-002" for row in saved))
        self.assertEqual(saved[-4:-2], self.original[-2:])
        self.report("Pinned", "Above target 30000", "protected")

    def read(self, index, lines=130):
        name = f"result-{index}.txt"
        data = (
            f"begin-tool-{index}\n" + ("x" * 990 + "\n") * lines + f"end-tool-{index}\n"
        )
        (self.project / name).write_text(data, encoding="utf8")
        action = tool("read_file", path=name)
        action["tool_calls"][0]["id"] = f"read-{index}"
        return action

    def check_tools(self, body):
        outstanding = []
        for m in body["messages"]:
            if m["role"] == "tool":
                self.assertTrue(outstanding)
                self.assertEqual(m["tool_call_id"], outstanding.pop(0))
            else:
                self.assertFalse(outstanding)
                outstanding.extend(call["id"] for call in m.get("tool_calls", []))
        self.assertFalse(outstanding)

    def test_large_tool(self):
        self.seed(74000)
        self.schedule(self.read(1), ANSWER)
        self.summarise()
        self.ask()
        self.sequence("chat", "summary", "chat")
        self.check_applied()
        body = self.fast.posts[-1]
        self.check_tools(body)
        self.assertIn(ASK, [m.get("content") for m in body["messages"]])
        self.assertEqual(body["messages"][-1]["tool_call_id"], "read-1")
        self.assertIn("end-tool-1", body["messages"][-1]["content"])
        self.assertIn("AUTH-73", body["messages"][0]["content"])

    def test_rounds(self):
        self.start()
        self.schedule(self.read(1), self.read(2), self.read(3), ANSWER)
        self.summarise()
        self.ask()
        self.sequence("chat", "chat", "chat", "summary", "chat")
        for body in self.fast.posts:
            if body["stream"]:
                self.check_tools(body)
        first = self.fast.posts[3]["messages"][1]["content"]
        self.assertIn("result-1.txt", first)
        self.assertIn("end-tool-1", first)
        final = self.fast.posts[-1]["messages"]
        self.assertIn(ASK, [m.get("content") for m in final])
        self.assertEqual(final[-1]["tool_call_id"], "read-3")
        self.assertIn("end-tool-3", final[-1]["content"])

    def test_huge_result(self):
        # The file reader caps a single read at 256 KiB. A 40k window is
        # small enough for a complete, untruncated result to exceed it.
        self.fast.serve({"id": MAIN, "context_window": 40000})
        self.start(limit=40000)
        self.schedule(self.read(1, 235), ANSWER)
        self.summarise()
        self.ask()
        self.sequence("chat", "summary", "chat")
        transcript = self.fast.posts[1]["messages"][1]["content"]
        self.assertIn("end-tool-1", transcript)
        self.check_tools(self.fast.posts[2])
        final = self.fast.posts[2]["messages"]
        self.assertIn(ASK, [m.get("content") for m in final])
        self.assertEqual(final[-1]["tool_call_id"], "read-1")
        self.assertLess(len(final[-1]["content"]), 10000)
        self.assertIn("end-tool-1", str(self.archive()))

    def unchanged(self):
        self.assertEqual(self.saved()["messages"], self.original)
        self.assertNotIn("Context summary", self.saved()["system"])

    def manual_failure(self, value, reason, *, timeout=False, cancel=False):
        self.configure(timeout_seconds=1 if timeout else 12)
        chat = self.seed(58000)
        reply = self.summarise(value, hold=timeout or cancel)
        chat.write("/compact force" + ENTER)
        self.assertTrue(reply.started.wait(4))
        if cancel or timeout:
            chat.wait("Compacting")
        if cancel:
            chat.write("\x03")
        chat.wait("alpha", reason, missing=["■"], timeout=6)
        reply.release.set()
        self.assertTrue(reply.done.wait(2))
        self.sequence("summary")
        self.unchanged()
        self.report("0 trims")
        self.schedule(ANSWER)
        self.ask()
        self.sequence("summary", "chat")
        self.assertEqual(self.fast.posts[-1]["messages"][1:-1], self.original)

    def test_empty(self):
        self.manual_failure("   ", "empty summary")

    def test_cutoff(self):
        self.manual_failure((SUMMARY, "length"), "output limit")

    def test_expansion(self):
        self.manual_failure(SUMMARY + "\n" + "expanded " * 31000, "did not reduce")

    def test_cancel(self):
        self.manual_failure(SUMMARY, "Compaction cancelled", cancel=True)

    def test_timeout(self):
        self.manual_failure(SUMMARY, "timeout", timeout=True)

    def test_methods_fail(self):
        self.configure(methods=["structured", "summary"])
        chat = self.seed(51000)
        self.summarise("invalid structure")
        last = self.summarise(("truncated", "length"))
        chat.write("/compact force" + ENTER)
        self.assertTrue(last.done.wait(5))
        chat.wait("alpha", missing=["■"])
        self.sequence("summary", "summary")
        self.unchanged()
        self.report("0 trims", "Last result")

    def test_methods_fallback(self):
        self.configure(methods=["structured", "summary"])
        self.seed(80000 - cost(ASK))
        self.summarise("invalid structure")
        self.summarise()
        self.schedule(ANSWER)
        self.ask()
        self.sequence("summary", "summary", "chat")
        self.assertIn("AUTH-73", self.fast.posts[-1]["messages"][0]["content"])
        self.assertIn("STRICT FORMAT", self.fast.posts[0]["messages"][0]["content"])
        self.assertNotIn("STRICT FORMAT", self.fast.posts[1]["messages"][0]["content"])
        self.report("Last method   Structured", "Summary", "summary", "0 trims")

    def test_no_repeat(self):
        self.seed(85000)
        self.summarise(("truncated", "length"))
        self.schedule(ANSWER)
        self.ask()
        self.sequence("summary", "chat")
        self.assertEqual(self.fast.posts[-1]["messages"][1:-1], self.original)
        self.assertEqual(self.saved()["messages"][:-2], self.original)
        self.report("0 trims")

    def test_failure_over_budget(self):
        chat = self.seed(101000)
        self.summarise("  ")
        chat.step(
            ASK + ENTER,
            "Context",
            missing=["■"],
            predicate=lambda _: len(self.record) > 0,
        )
        self.sequence("summary")
        self.assertEqual(self.saved()["messages"][: len(self.original)], self.original)
        self.assertNotIn("Context summary", self.saved()["system"])

    def test_repeated_overflow(self):
        self.configure(keep_recent=512)
        chat = self.seed(65000)
        self.schedule(400, 400)
        self.summarise()
        chat.step(
            ASK + ENTER,
            "context",
            missing=["■"],
            predicate=lambda _: len(self.record) >= 3,
        )
        self.sequence("chat", "summary", "chat")
        self.check_applied()
        self.assertEqual(self.fast.posts[-1]["messages"][-1]["content"], ASK)

    def test_retry_without_repeating_write(self):
        self.configure(keep_recent=512)
        self.seed(65000)
        marker = self.project / "count.txt"
        (self.project / "counter.cmd").write_text(
            "@echo off\necho counted>>count.txt\necho COUNTER-RAN\n"
        )
        action = tool("run_command", command="call counter.cmd")
        self.schedule(action, 400, ANSWER)
        self.summarise()
        self.ask()
        self.sequence("chat", "chat", "summary", "chat")
        self.check_applied()
        final = self.fast.posts[-1]
        self.check_tools(final)
        self.assertEqual(final["messages"][-1]["role"], "tool")
        self.assertIn("COUNTER-RAN", final["messages"][-1]["content"])
        self.assertEqual(marker.read_text().splitlines(), ["counted"])

    def test_archive_restore(self):
        chat = self.seed(82000)
        self.summarise()
        self.schedule(ANSWER)
        self.ask()
        self.check_applied()
        saved = self.saved()["messages"]
        existing = set(self.sessions.glob("*.json"))
        chat.step(
            "/compact restore" + ENTER,
            predicate=lambda _: set(self.sessions.glob("*.json")) != existing,
        )
        [path] = set(self.sessions.glob("*.json")) - existing
        restored = json.loads(path.read_text(encoding="utf8"))
        self.assertEqual(restored["messages"][: len(self.original)], self.original)
        self.assertEqual(self.saved()["messages"], saved)
        self.sequence("summary", "chat")

    def test_pause(self):
        self.configure(auto_continue=False)
        chat = self.seed(80000 - cost(ASK))
        self.summarise()
        chat.step(ASK + ENTER, "/retry continue", missing=["■"])
        self.sequence("summary")
        self.schedule(ANSWER)
        self.ask("/retry continue")
        self.sequence("summary", "chat")
        messages = self.fast.posts[-1]["messages"]
        self.assertEqual(
            [m["content"] for m in messages if m.get("content") == ASK], [ASK]
        )

    def test_preparation_reused(self):
        self.configure(prepare=True)
        self.summarise()
        chat = self.seed(79999)
        chat.wait("Summary ready", timeout=6)
        self.sequence("summary")
        self.unchanged()
        self.assertFalse(self.archive())
        self.schedule(ANSWER)
        self.ask()
        self.sequence("summary", "chat")
        self.check_applied()
        self.assertIn("AUTH-73", self.fast.posts[-1]["messages"][0]["content"])

    def test_preparation_stale(self):
        self.configure(prepare=True)
        pending = self.summarise(hold=True)
        chat = self.seed(74000)
        self.assertTrue(pending.started.wait(5))
        chat.step("/new fresh" + ENTER, predicate=lambda _: self.path("fresh").exists())
        pending.release.set()
        self.assertTrue(pending.done.wait(2))
        self.schedule(ANSWER)
        chat.step("new request" + ENTER, ANSWER, missing=["■"])
        self.sequence("summary", "chat")
        self.assertNotIn("AUTH-73", str(self.fast.posts[-1]))
        self.assertNotIn("AUTH-73", self.saved("fresh")["system"])
        self.unchanged()

    def test_idle_interrupted(self):
        self.configure(idle=True, idle_seconds=1, idle_min_tokens=30000)
        pending = self.summarise(hold=True)
        chat = self.seed(66000)
        self.assertTrue(pending.started.wait(6))
        self.schedule(ANSWER)
        chat.step(ASK + ENTER, ANSWER, missing=["■"])
        pending.release.set()
        self.assertTrue(pending.done.wait(2))
        self.sequence("summary", "chat")
        self.assertEqual(self.fast.posts[-1]["messages"][1:-1], self.original)
        chat.wait(predicate=lambda _: self.saved()["messages"][-1]["content"] == ANSWER)
        self.assertNotIn("Context summary", self.saved()["system"])

    def test_idle(self):
        self.configure(idle=True, idle_seconds=1, idle_min_tokens=50000)
        self.summarise()
        chat = self.seed(66000)
        chat.wait(predicate=lambda _: "AUTH-73" in self.saved()["system"], timeout=6)
        self.sequence("summary")
        self.check_applied()
        self.report("0 trims")
        self.sequence("summary")


if __name__ == "__main__":
    unittest.main(verbosity=2)
