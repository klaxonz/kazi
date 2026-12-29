"""Issue #16. Check estimates, limits and preflight against actual HTTP bodies.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/context.py
Append e.g. Context.test_million_threshold for just the large-window boundary.
Tests use temporary sessions and loopback-only OpenAI-compatible gateways.
"""

import json
import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

from discovery import F5, MODELS, Gateway, Handler
from terminal import BINARY, ENTER, ESC, Chat, write_config

FLASH = "auto/deepseek-v4.1-flash"
SMALL = "other/deepseek-v4.1-flash"
ROUTE = "fast/" + FLASH
ASK = "budget check"
DONE = "REQUEST-SERVED"
SUMMARY = "GOAL: compacted-123\nFILES: none\nNEXT: continue"
PANEL = re.compile(r"~(\d+) / (\d+) tokens\s+(\S+%)\s+~(\d+) left")


def flash(window=1000000, cap=None):
    return {
        "id": FLASH,
        "context_window": window,
        "context_length": window,
        "max_input_tokens": cap or window,
        "max_output_tokens": 384000,
    }


def cost(text):
    # Match the estimator's per-message overhead and plain-text rule.
    return 32 + max(1, len(text) // 4)


def count(n):
    if n < 1000:
        return str(n)
    unit, suffix = (1000000, "M") if n >= 1000000 else (1000, "k")
    return f"{(n * 10 // unit) / 10:g}{suffix}"


def check_meter(case, row, used, limit, trigger, *, ascii_only=False, compactions=0):
    """Check the displayed cells against exact /context values, not the rounded percent."""
    full, empty, tick, times = "#-|x" if ascii_only else "━─┃×"
    tenths = used * 1000 // limit
    percent = "<0.1%" if used and not tenths else f"{tenths / 10:g}%"
    match = re.search(r"~(\S+%) ([━─┃#|-]+) ([\d.]+[kM]?)(?: ([×x]\d+))?", row)
    case.assertIsNotNone(match, row)
    case.assertEqual(match[1], percent, row)
    case.assertEqual(match[3], count(limit), row)
    case.assertEqual(match[4], f"{times}{compactions}" if compactions else None, row)
    case.assertNotRegex(row, r"compact (at|due|off)| left|~[\d.]+[kM]?/")
    cells = len(match[2]) - int(trigger is not None)
    case.assertGreaterEqual(cells, 5, row)

    def position(tokens):
        return (min(tokens, limit) * cells + limit // 2) // limit

    filled = max(int(used > 0), position(used))
    expected = full * filled + empty * (cells - filled)
    if trigger is not None:
        ix = position(trigger)
        expected = expected[:ix] + tick + expected[ix:]
    case.assertEqual(match[2], expected, row)
    return match[2]


class BudgetHandler(Handler):
    def do_POST(self):
        srv = self.server
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        srv.posts.append(body)
        if not body.get("stream"):
            self.reply(
                200,
                {
                    "choices": [
                        {
                            "message": {"role": "assistant", "content": SUMMARY},
                            "finish_reason": "stop",
                        }
                    ]
                },
            )
            return
        if srv.fail:
            self.reply(503, {"error": {"message": "primary unavailable"}})
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        frames = [
            {
                "choices": [
                    {
                        "index": 0,
                        "delta": {"role": "assistant", "content": DONE},
                        "finish_reason": "stop",
                    }
                ]
            }
        ]
        if srv.measured:
            frames.append(
                {
                    "choices": [],
                    "usage": {
                        "prompt_tokens": srv.measured,
                        "completion_tokens": 8,
                        "total_tokens": srv.measured + 8,
                    },
                }
            )
        for event in frames:
            self.wfile.write(("data: " + json.dumps(event) + "\n\n").encode())
        self.wfile.write(b"data: [DONE]\n\n")

    def reply(self, status, data):
        payload = json.dumps(data).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


class Context(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="kazi-budget-")
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name)
        self.config = self.home / "config.toml"
        self.session = self.home / "state/sessions/budget.json"
        self.fast, self.backup = Gateway(), Gateway()
        for srv in [self.fast, self.backup]:
            self.addCleanup(srv.stop)
            srv.RequestHandlerClass = BudgetHandler
            srv.measured = None
            srv.fail = False
        self.fast.serve(flash(), {"id": SMALL, "context_length": 32000})
        self.backup.serve({"id": FLASH, "context_length": 24000})
        self.configure()

    def configure(
        self, *, global_limit=None, route_limit=None, both=False, fallback=False
    ):
        write_config(
            self.home,
            "fast",
            {
                "type": "openai",
                "model": FLASH,
                "base_url": self.fast.url,
                "no_auth": True,
            },
        )
        text = self.config.read_text(encoding="utf8")
        agent = "[agent]\nmax_retries = 0"
        if global_limit is not None:
            agent += f"\nmax_context_tokens = {global_limit}"
        if fallback:
            agent += f'\nauto_fallback = true\nfallback = "spare/{FLASH}"'
        if both or fallback:
            text += f'\n[providers.spare]\ntype = "openai"\nmodel = "{FLASH}"\nbase_url = "{self.backup.url}"\nno_auth = true\n'
        if route_limit is not None:
            text += f'\n[models."{ROUTE}"]\ncontext_tokens = {route_limit}\n'
        text += '\n[compaction]\nmode = "percent"\ntrigger = 80\ntarget = 60\n'
        self.config.write_text(text.replace("[agent]", agent), encoding="utf8")

    def start(self, resume=False):
        self.chat = Chat(
            self.home,
            "--resume budget" if resume else "budget",
            width=170,
            height=40,
            binary=os.getenv("KAZI_TEST_EXE", BINARY),
            extra={"NO_PROXY": "127.0.0.1"},
        )
        self.addCleanup(self.chat.close)
        self.chat.wait("deepseek-v4.1-flash", timeout=15)
        return self.chat

    def report(self, budget, *labels, route=ROUTE, estimate=None):
        chat = self.chat
        meter = chat.wait(
            " " + count(budget),
            predicate=lambda f: " " + count(budget) in f.splitlines()[-2],
        )[-2]
        # Wait for the full report. A partial ConPTY frame can still contain
        # the previous composer and omit capability or token breakdown rows.
        rows = chat.step(
            "/context" + ENTER,
            "Context",
            "Pinned",
            f"/ {budget} tokens",
            missing=["/context"],
        )
        panel = "\n".join(rows)
        match = PANEL.search(panel)
        self.assertIsNotNone(match, panel)
        used, limit, left = map(int, match.group(1, 2, 4))
        self.assertEqual(limit, budget, panel)
        self.assertEqual(left, max(0, limit - used))
        if estimate is not None:
            self.assertEqual(used, estimate, panel)
        percent = match.group(3)
        tenths = used * 1000 // limit
        self.assertEqual(
            percent, "<0.1%" if used and not tenths else f"{tenths / 10:g}%"
        )
        compactions = int(re.search(r"Compactions\s+(\d+)", panel)[1])
        check_meter(self, meter, used, limit, budget * 8 // 10, compactions=compactions)
        self.assertEqual("!~" in meter, "Warning " in panel, meter)
        for label in [
            route,
            *labels,
            f"Auto-compact at 80% · {budget * 8 // 10} tokens",
        ]:
            self.assertIn(label, panel)
        if "Not measured yet" in panel:
            parts = [
                int(re.search(kind + r"\s+~(\d+) tokens", panel).group(1))
                for kind in ("System", "History", "Tools")
            ]
            self.assertEqual(sum(parts), used)
            self.assertTrue(parts[0] > 0 and parts[2] > 0)
        chat.step(ESC, "deepseek-v4.1-flash", missing=["Auto-compact at"])
        return panel

    def refresh(self, *models):
        chat = self.chat
        chat.step(MODELS, "Models")
        reply = self.fast.serve(*models)
        chat.step(
            F5, "Live", missing=["Refreshing"], predicate=lambda _: reply.done.is_set()
        )
        chat.step(ESC, "deepseek-v4.1-flash", missing=["Models"])

    def switch(self, route):
        self.chat.step(
            MODELS + route,
            route,
            predicate=lambda f: any(
                "❯" in line and route in line for line in f.splitlines()
            ),
        )
        self.chat.step(ENTER, "deepseek-v4.1-flash", missing=["Models"])

    def test_reserve(self):
        chat = self.start()
        panel = self.report(1000000, "discovered", "live")
        for label, value in [
            ("Window", 1000000),
            ("Max input", 1000000),
            ("Max output", 384000),
            ("Reserved", 0),
        ]:
            self.assertRegex(panel, rf"{label}\s+{value}\b")
        chat.step("/output 64000" + ENTER, "64000")
        self.report(936000, "64000 for this reply")
        chat.step(ASK + ENTER, DONE)
        [body] = self.fast.posts
        self.assertEqual(body["max_tokens"], 64000)
        self.assertEqual(body["model"], FLASH)
        chat.step("/output default" + ENTER, "Output · default")
        self.report(1000000, "0 for this reply")
        self.assertEqual(len(self.fast.gets), 1)

    def test_reduced_output_cap(self):
        self.configure(global_limit=1100000)
        chat = self.start()
        self.report(1000000, "Configured input 1100000 limited to 1000000")
        chat.step("/output 64000" + ENTER, "64000")
        self.refresh({**flash(), "max_output_tokens": 10000})
        chat.wait("Output · 10000 · capped by model", missing=["Output · 64000"])
        self.report(
            990000, "Output reserve 64000 limited to 10000", "10000 for this reply"
        )
        chat.step(ASK + ENTER, DONE)
        self.assertEqual(self.fast.posts[-1]["max_tokens"], 10000)

    def test_narrow(self):
        chat = Chat(
            self.home,
            "narrow",
            binary=os.getenv("KAZI_TEST_EXE", BINARY),
            width=60,
            height=20,
            extra={"NO_PROXY": "127.0.0.1"},
        )
        self.addCleanup(chat.close)
        meter = chat.wait("1M")[-2]
        panel = "\n".join(chat.click("1M", "1000000 tokens", "800000 tokens"))
        match = PANEL.search(panel)
        self.assertIsNotNone(match, panel)
        self.assertIn("~" + match.group(3), meter)
        self.assertEqual(int(match.group(1)) + int(match.group(4)), 1000000)

    def test_measured(self):
        self.fast.measured = 2600
        chat = self.start()
        self.report(1000000, "Not measured yet")
        chat.step(ASK + ENTER, DONE)
        self.report(1000000, "2600 tokens measured", "scale")
        self.assertNotIn("max_tokens", self.fast.posts[0])

    def test_input_cap(self):
        self.fast.serve(flash(140000, 85000))
        chat = self.start()
        self.report(85000, "140000", "max_input_tokens")
        chat.step("/output 40000" + ENTER, "40000")
        self.report(85000, "40000 for this reply")
        chat.step("/output 64000" + ENTER, "64000")
        self.report(76000, "64000 for this reply", "85000")

    def test_global(self):
        self.configure(global_limit=60000)
        self.start()
        self.report(60000, "agent.max_context_tokens", "1000000")

    def test_model_priority(self):
        self.configure(global_limit=50000, route_limit=60000)
        self.start()
        self.report(60000, f'models."{ROUTE}".context_tokens')
        self.refresh(flash(44000))
        self.report(44000, "Configured input", "limited to", "60000")

    def test_bad_fields(self):
        self.fast.serve(
            {
                "id": FLASH,
                "context_length": -3,
                "context_window": 0,
                "max_input_tokens": "many",
                "max_output_tokens": 384000,
            }
        )
        chat = self.start()
        chat.step(MODELS, "Failed", "invalid format")
        chat.step(ESC, "deepseek-v4.1-flash")
        self.report(60000, "built-in default", "input/output limits unknown")
        self.refresh({"id": FLASH, "max_input_tokens": 0, "max_output_tokens": 384000})
        self.report(60000, "built-in default", "unknown", "384000")
        self.refresh(FLASH)
        self.report(60000, "built-in default", "unknown")

    def test_headless_cache(self):
        chat = self.start()
        self.report(1000000, "live")
        chat.close()
        with self.config.open("a", encoding="utf8") as cfg:
            cfg.write(f'\n[models."{ROUTE}"]\nmax_output_tokens = 400000\n')
        env = {k: v for k, v in os.environ.items() if not k.startswith("KAZI_")}
        env.update(
            KAZI_CONFIG=str(self.config),
            KAZI_STATE_DIR=str(self.home / "state"),
            NO_PROXY="127.0.0.1",
        )
        subprocess.run(
            [os.getenv("KAZI_TEST_EXE", BINARY), "run", ASK],
            cwd=chat.project,
            env=env,
            capture_output=True,
            timeout=10,
            check=True,
        )
        self.assertEqual(len(self.fast.gets), 1)
        self.assertEqual(self.fast.posts[0]["max_tokens"], 384000)

    def test_cache(self):
        self.start()
        self.report(1000000, "live")
        self.chat.close()
        denied = self.fast.serve(status=503)
        self.start(resume=True)
        self.report(1000000, "cache", "384000")
        self.assertFalse(denied.started.is_set())
        self.assertEqual(len(self.fast.gets), 1)

    def test_routes(self):
        self.configure(both=True)
        chat = self.start()
        self.report(1000000, "live")
        chat.step(MODELS, "spare/" + FLASH, "fast/" + SMALL, missing=["Refreshing"])
        pending = self.fast.serve(
            flash(170000), {"id": SMALL, "context_length": 32000}, hold=True
        )
        chat.step(F5, "Refreshing")
        chat.step("spare/" + FLASH + ENTER, "deepseek-v4.1-flash", missing=["Models"])
        self.report(24000, route="spare/" + FLASH)
        pending.release.set()
        self.assertTrue(pending.done.wait(3))
        self.report(24000, route="spare/" + FLASH)
        self.switch("fast/" + SMALL)
        self.report(32000, route="fast/" + SMALL)
        self.switch(ROUTE)
        self.report(170000)
        self.assertEqual((len(self.fast.gets), len(self.backup.gets)), (2, 1))

    def stored(self):
        return json.loads(self.session.read_text(encoding="utf8"))

    def seed(self, target):
        """Build an exact preflight estimate, including the next user prompt.

        Derive fixed overhead from the running binary. Keep the large, eligible
        first reply outside the visible replay tail to measure the budget path
        without flooding the terminal with synthetic text.
        """
        chat = self.start()
        chat.wait("1M")
        panel = "\n".join(chat.step("/context" + ENTER, "1000000 tokens"))
        fixed = int(PANEL.search(panel).group(1))
        chat.step(ESC, "deepseek-v4.1-flash")
        chat.close()
        state = self.stored()
        messages = []
        for i in range(402):
            messages.extend(
                [
                    {"role": "user", "content": f"old-{i:04}"},
                    {"role": "assistant", "content": "done"},
                ]
            )

        padding = target - fixed - sum(cost(m["content"]) for m in messages) - cost(ASK)
        self.assertGreater(padding, 0)
        messages[1]["content"] += "abcd" * padding
        state["messages"] = messages
        self.session.write_text(json.dumps(state), encoding="utf8")
        chat = self.start(resume=True)
        chat.wait("old-0401")
        return chat

    def checked_request(self, srv, model, budget, *, compact, route=ROUTE):
        # The streamed answer can paint before the atomic session save.
        self.chat.step(
            ASK + ENTER,
            DONE,
            missing=["■"],
            timeout=20,
            predicate=lambda _: self.stored()["messages"][-1]["content"] == DONE,
        )
        bodies = srv.posts
        self.assertEqual(
            [body["model"] for body in bodies], [model] * (2 if compact else 1)
        )
        self.assertEqual(
            [body["stream"] for body in bodies], [False, True] if compact else [True]
        )
        sent = bodies[-1]
        messages = sent["messages"]
        self.assertEqual(messages[-1]["content"], ASK)
        self.assertTrue(sent["tools"])
        self.assertEqual(messages[0]["role"], "system")
        if compact:
            summary = bodies[0]
            self.assertFalse(summary.get("tools"))
            self.assertIn("old-0000", summary["messages"][-1]["content"])
            self.assertIn("compacted-123", messages[0]["content"])
            self.assertFalse(any(m["content"] == "old-0000" for m in messages))
        else:
            self.assertEqual(messages[1]["content"], "old-0000")
            self.assertNotIn("compacted-123", messages[0]["content"])
        saved = self.stored()
        self.assertEqual(saved["system"], messages[0]["content"])
        self.assertEqual(saved["messages"][:-1], messages[1:])
        self.assertEqual(saved["messages"][-1]["content"], DONE)
        self.report(budget, f"{len(saved['messages'])} messages", route=route)

    def test_just_below_threshold(self):
        self.seed(47999)
        self.refresh(flash(60000))
        self.report(60000, estimate=47999 - cost(ASK))
        # The request itself fits. Its reply then crosses the threshold,
        # so only the post-answer check should summarize the older turns.
        self.chat.step(
            ASK + ENTER,
            DONE,
            missing=["■"],
            timeout=20,
            predicate=lambda _: "compacted-123" in self.stored()["system"],
        )
        self.assertEqual([b["stream"] for b in self.fast.posts], [True, False])
        sent, summary = self.fast.posts
        self.assertEqual(sent["messages"][1]["content"], "old-0000")
        self.assertEqual(sent["messages"][-1]["content"], ASK)
        self.assertIn("old-0000", summary["messages"][1]["content"])
        self.assertEqual(self.stored()["messages"][-1]["content"], DONE)
        self.report(60000)

    def test_million_threshold(self):
        self.seed(800000)
        self.report(1000000, estimate=800000 - cost(ASK))
        self.checked_request(self.fast, FLASH, 1000000, compact=True)

    def test_large_window_below_threshold(self):
        self.seed(48000)
        self.report(1000000, estimate=48000 - cost(ASK))
        self.checked_request(self.fast, FLASH, 1000000, compact=False)

    def test_switch(self):
        self.seed(48000)
        self.switch("fast/" + SMALL)
        self.report(32000, route="fast/" + SMALL)
        self.assertEqual(self.fast.posts, [])
        self.assertEqual(len(self.stored()["messages"]), 804)
        self.checked_request(
            self.fast, SMALL, 32000, compact=True, route="fast/" + SMALL
        )

    def test_refresh(self):
        self.seed(48000)
        before = self.stored()["messages"]
        self.refresh(flash(60000))
        self.report(60000, estimate=48000 - cost(ASK))
        self.assertEqual(self.stored()["messages"], before)
        self.assertEqual(self.fast.posts, [])
        self.checked_request(self.fast, FLASH, 60000, compact=True)
        self.assertEqual(len(self.fast.gets), 2)

    def test_output_compacts(self):
        chat = self.seed(48000)
        self.refresh(flash(72000))
        self.report(72000)
        chat.step("/output 12000" + ENTER, "12000")
        self.report(60000, "12000 for this reply")
        self.checked_request(self.fast, FLASH, 60000, compact=True)
        self.assertEqual(self.fast.posts[-1]["max_tokens"], 12000)

    def test_fallback(self):
        self.configure(fallback=True)
        self.fast.fail = True
        self.seed(48000)
        self.report(1000000)
        self.checked_request(
            self.backup, FLASH, 24000, compact=True, route="spare/" + FLASH
        )
        [primary] = self.fast.posts
        self.assertEqual(primary["messages"][1]["content"], "old-0000")
        self.assertEqual(primary["messages"][-1]["content"], ASK)

    def test_resume(self):
        chat = self.seed(48000)
        chat.close()
        self.configure(global_limit=60000)
        self.start(resume=True)
        self.report(60000, "agent.max_context_tokens", estimate=48000 - cost(ASK))
        self.checked_request(self.fast, FLASH, 60000, compact=True)


if __name__ == "__main__":
    unittest.main(verbosity=2)
