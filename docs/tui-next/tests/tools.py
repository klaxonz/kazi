"""Issue #21. Drive real Windows shell tools, permissions and display settings.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/tools.py
Add --record to refresh full screens, --compare to check a recorded build.
"""

import json
import re
import sys
import time
import tomllib
import unittest
from pathlib import Path
from threading import Event

import reading
from permissions import DOWN, PROMPT, cmd
from recovery import tool
from terminal import ENTER, ESC

CYCLE = "\x0f"
SMALL, LARGE = (80, 30), (120, 36)
STREAM = "call check.cmd"
PURPOSE = "Check the build"
DONE = "All checks finished."
RECORD = "--record" in sys.argv
COMPARE = "--compare" in sys.argv


class Pipeline(reading.Server):
    def do_GET(self):
        if not self.path.startswith("/step/"):
            return super().do_GET()
        step = int(self.path[-1])
        self.server.started[step].set()
        if self.server.advance[step].wait(45):
            try:
                self.data(200, {})
            except OSError:
                pass  # A cancelled process disconnected.


class Tools(unittest.TestCase):
    def setUp(self):
        self.r = reading.Reading()
        self.addCleanup(self.r.doCleanups)
        self.r.setUp()
        self.root = self.r.project
        self.cfg = self.r.home / "config.toml"
        self.server = self.r.server
        self.server.RequestHandlerClass = Pipeline
        self.server.started = [Event(), Event()]
        self.server.advance = [Event(), Event()]
        for event in self.server.advance:
            self.addCleanup(event.set)
        # Pause the subprocess itself between two flushed writes. No test
        # marker files, fixed delays or external network access are needed.
        (self.root / "check.cmd").write_text(
            f'@echo off\n"{sys.executable}" -S -u check.py\n', encoding="utf8"
        )
        (self.root / "check.py").write_text(
            "from http.client import HTTPConnection\n"
            "for index in range(2):\n"
            "    print('TEST-STAGE-' + str(index),flush=True)\n"
            f"    c=HTTPConnection('127.0.0.1',{self.server.server_port},timeout=50)\n"
            "    c.request('GET','/step/' + str(index))\n"
            "    c.getresponse().read()\n"
            "    c.close()\n"
            "print('VERIFIED-BUILD')\n",
            encoding="utf8",
        )
        (self.root / "part.cmd").write_text("@echo off\necho output-%1\n")
        (self.root / "broken.cmd").write_text(
            "@echo off\necho MISSING-DEPENDENCY 1>&2\nexit /b 7\n"
        )
        self.frames = []

    def start(self, size=LARGE, mode=None, allow=(), *, truecolor=False):
        config = self.cfg.read_text(encoding="utf8").replace(
            "allow_commands = []", f"allow_commands = {json.dumps(allow)}"
        )
        if mode:
            config += f'\n[ui]\ntools = "{mode}"\n'
        self.cfg.write_text(config, encoding="utf8")
        return self.r.start(size, truecolor=truecolor)

    def capture(self, size, label, rows):
        text = self.r.frame(size, "default", label, rows)
        # Keep real coordinates, masking only the temporary user path,
        # timer digits and the spinner's sampled animation phase.
        text = text.replace(str(Path.home()), r"C:\Users\tester")
        text = re.sub(r"[⠁-⣿]", "⠋", text)
        text = re.sub(r"[✴✶✳](?= Thinking)", "✳", text)
        text = re.sub(
            r"\b\d+(?:\.\d+)? ?(?:ms|s)\b", lambda m: re.sub(r"\d", "x", m[0]), text
        )
        self.frames.append(text)

    def snapshot(self, name, *, folder=None):
        path = (folder or Path(__file__).with_suffix("")) / f"{name}.txt"
        text = "".join(self.frames)
        if RECORD:
            path.parent.mkdir(exist_ok=True)
            path.write_text(text, encoding="utf8", newline="\n")
        if COMPARE:

            def stable(screen):
                # Require the time alongside the exit code, allowing its width
                # to vary across ms/s boundaries. Keep both card edges fixed.
                timer = r"x+(?:ms|(?:\.x)?s)"
                screen = re.sub(r"(exit \d+  )" + timer + r"\n", r"\1TIME\n", screen)
                return re.sub(
                    r"─+ ((?:exit \d+ · )?)" + timer + " ─╮",
                    lambda m: f" {m[1]}TIME ─╮".rjust(len(m[0]), "─"),
                    screen,
                )

            self.assertEqual(stable(text), stable(path.read_text(encoding="utf8")))

    def outputs(self):
        return [m["content"] for m in self.server.posts[-1] if m["role"] == "tool"]

    def ten(self, size):
        chat = self.start(size, allow=["call part.cmd"])
        commands = [f"call part.cmd unit-{n:02}" for n in range(1, 11)]
        self.r.tools(*(cmd(command, intent="Run tests") for command in commands))
        rows = self.r.ask("Run the suite", DONE, DONE, timeout=30)
        text = "\n".join(rows)
        for command in commands:
            self.assertEqual(text.count(command), 1, text)
            row = next(line for line in rows if command in line)
            self.assertIn("Run tests", row)
            self.assertIn("exit 0", row)
        self.assertNotRegex(text, r"Thinking|Queued|[⠁-⣿]")
        self.assertNotIn("output-unit-", text)
        self.assertEqual(text.count("Auto ×10"), 1, text)
        self.assertEqual(text.count("Limited undo"), 1, text)
        self.assertIn("/task 1", text)
        self.assertNotIn("permission records", text)
        self.assertEqual(text.count("✓"), 10, text)
        results = self.outputs()
        self.assertEqual(len(results), 10)
        for n, result in enumerate(results, 1):
            self.assertIn(f"output-unit-{n:02}", result)
        self.capture(size, "Ten successful commands", rows)
        self.snapshot(f"ten-{size[0]}")
        chat.step("/last" + ENTER, "output-unit-10")
        chat.step(ESC, DONE)
        chat.click(commands[4], "output-unit-05", "Full output")
        chat.click("Full output", "output-unit-05", commands[4])
        chat.step(ESC, DONE)
        self.assertEqual(len(self.server.posts), 2)

    def test_ten_80(self):
        self.ten(SMALL)

    def test_ten_120(self):
        self.ten(LARGE)

    def pipeline(self, size):
        chat = self.start(size, allow=["call part.cmd"])
        self.r.tools(
            cmd(STREAM, intent=PURPOSE), cmd("call part.cmd lint", intent=PURPOSE)
        )
        self.server.script.append((DONE, "gate"))
        chat.step(
            "Check this project" + ENTER,
            PROMPT,
            STREAM,
            "Queued",
            "lint",
            PURPOSE,
            missing=["Thinking"],
            timeout=18,
        )
        self.assertFalse(self.server.started[0].wait(1.1))
        self.assertEqual(len(self.server.posts), 1)
        pending = chat.wait(
            PROMPT, "Awaiting approval", "Queued", STREAM, f"Purpose (model): {PURPOSE}"
        )
        waiting_for_approval = next(
            row for row in pending if "Awaiting approval" in row
        )
        self.assertIn(STREAM, waiting_for_approval)
        self.assertIn(
            "call part.cmd lint", next(row for row in pending if "Queued" in row)
        )
        for row in pending:
            if STREAM in row or "lint" in row:
                self.assertNotRegex(row, r"\b\d+s\b")
        self.capture(size, "Approval and queue", pending)
        approved = time.monotonic()
        chat.write("y")
        self.assertTrue(self.server.started[0].wait(10))
        first = chat.wait(
            "TEST-STAGE-0",
            "Queued",
            "lint",
            "■",
            missing=["Thinking", PROMPT, "Awaiting approval"],
        )
        title = next(i for i, row in enumerate(first) if STREAM in row)
        self.assertEqual("\n".join(first).count(STREAM), 1)
        elapsed = re.search(r"\b(\d+)s\b", first[title])
        if elapsed:
            self.assertLessEqual(int(elapsed[1]), time.monotonic() - approved)
        self.server.advance[0].set()
        self.assertTrue(self.server.started[1].wait(10))
        more = chat.wait(
            "TEST-STAGE-0",
            "TEST-STAGE-1",
            "■",
            missing=["Thinking"],
            predicate=lambda f: bool(re.search(r"\b\d+s\b", f.splitlines()[title])),
        )
        self.assertEqual("\n".join(more).count(STREAM), 1)
        self.assertIn(STREAM, more[title])
        self.capture(size, "Live output", more)
        self.server.advance[1].set()
        waiting = chat.wait(
            "Thinking", STREAM, "lint", missing=["Queued", "TEST-STAGE-1"], timeout=12
        )
        self.capture(size, "Next response", waiting)
        self.server.gate.set()
        done = chat.wait(DONE, missing=["Thinking", "■", "Queued", "TEST-STAGE-1"])
        self.assertNotRegex("\n".join(done), r"[⠁-⣿]")
        self.assertEqual(
            next(i for i, row in enumerate(waiting) if "Thinking" in row),
            next(i for i, row in enumerate(done) if DONE in row),
        )
        self.capture(size, "Completed", done)
        self.assertEqual(len(self.outputs()), 2)
        self.assertIn("VERIFIED-BUILD", self.outputs()[0])
        self.assertIn("output-lint", self.outputs()[1])
        original = self.cfg.read_bytes()
        for mode in ("Detailed", "Compact", "Hidden", "Smart"):
            rows = chat.step(CYCLE, "Tools · " + mode, DONE)
            text = "\n".join(rows)
            self.assertEqual(text.count("Limited undo"), 1, text)
            self.assertIn("/task 1", text)
            self.assertNotRegex(
                text, r"checkpointed for /undo|Auto-approved ·|--- end \("
            )
            if mode == "Detailed":
                self.assertIn("VERIFIED-BUILD", text)
            else:
                self.assertNotIn("VERIFIED-BUILD", text)
            if mode == "Hidden":
                self.assertNotIn("call part.cmd lint", text)
            else:
                self.assertIn("call part.cmd lint", text)
            self.capture(size, mode, rows)
        self.assertEqual(self.cfg.read_bytes(), original)
        self.assertEqual(len(self.server.posts), 2)
        self.snapshot(f"pipeline-{size[0]}")

    def test_pipeline_80(self):
        self.pipeline(SMALL)

    def test_pipeline_120(self):
        self.pipeline(LARGE)

    def outcomes(self, mode):
        chat = self.start(mode=mode)
        (self.root / "deny.cmd").write_text("@echo off\necho unwanted>unwanted.txt\n")
        self.r.tools(cmd("call deny.cmd", intent="Inspect settings"))
        self.server.script.append(("Refusal received.", "finish"))
        chat.step(
            "Reject this operation" + ENTER,
            PROMPT,
            "call deny.cmd",
            "Purpose (model): Inspect settings",
            missing=["Thinking"],
        )
        chat.step("n", "Refusal received.", missing=[PROMPT, "■"])
        self.assertFalse((self.root / "unwanted.txt").exists())
        self.assertIn("declined", self.outputs()[-1].lower())
        self.assertIn("denied", "\n".join(chat.rows()).lower())
        self.r.tools(cmd("call broken.cmd", intent="Tests passed"))
        self.server.script.append(("Error received.", "finish"))
        chat.step(
            "Fail a command" + ENTER,
            PROMPT,
            "call broken.cmd",
            "Purpose (model): Tests passed",
        )
        failed = chat.step(
            "y",
            "Error received.",
            "MISSING-DEPENDENCY",
            missing=["Thinking", PROMPT, "■"],
        )
        self.assertIn("MISSING-DEPENDENCY", self.outputs()[-1])
        self.assertIn("exit 7", "\n".join(failed))
        chat.step("/last" + ENTER, "MISSING-DEPENDENCY")
        chat.step(ESC, "Error received.")
        self.r.tools(cmd(STREAM))
        chat.step("Cancel a command" + ENTER, PROMPT, STREAM)
        chat.write("y")
        self.assertTrue(self.server.started[0].wait(12))
        chat.wait("■", missing=[PROMPT, "Thinking"])
        chat.step("\x03", "Task cancelled", missing=["■", "Thinking", PROMPT])
        self.server.advance[0].set()
        self.assertEqual(len(self.server.posts), 5)
        tasks = self.r.session.with_suffix(".state") / "tasks.json"
        self.assertEqual(
            json.loads(tasks.read_bytes())["data"][-1]["status"], "Cancelled"
        )
        self.assertEqual(
            tomllib.loads(self.cfg.read_text(encoding="utf8"))["ui"]["tools"], mode
        )

    def test_smart(self):
        self.outcomes("smart")

    def test_detailed(self):
        self.outcomes("detailed")

    def test_compact(self):
        self.outcomes("compact")

    def test_hidden(self):
        self.outcomes("hidden")

    def test_persistent(self):
        chat = self.start(allow=["call part.cmd"])
        chat.step("/settings" + ENTER, "Settings")
        chat.step("t", "Tool previews", "Smart", "Detailed", "Compact", "Hidden")
        chat.step(DOWN + ENTER, "Tool previews saved", "Detailed")
        chat.step(ESC, "deepseek-chat", missing=["Tool previews saved"])
        original = self.cfg.read_bytes()
        self.assertEqual(
            tomllib.loads(original.decode("utf8"))["ui"]["tools"], "detailed"
        )
        self.r.tools(cmd("call part.cmd persist"))
        self.r.ask("Test persistence", DONE, DONE, "output-persist")
        chat.step(CYCLE, "Tools · Compact", missing=["output-persist"])
        chat.step(CYCLE, "Tools · Hidden", missing=["output-persist"])
        self.assertEqual(self.cfg.read_bytes(), original)
        chat.close()
        chat = self.r.start(LARGE, resume=True)
        chat.wait("call part.cmd persist", "output-persist", DONE)
        self.assertEqual(len(self.server.posts), 2)
        self.assertEqual(self.cfg.read_bytes(), original)

    def test_expand(self):
        chat = self.start(allow=[STREAM])
        self.r.tools(cmd(STREAM, intent=PURPOSE))
        self.server.script.append((DONE, "gate"))
        chat.step("Expand the command" + ENTER, "TEST-STAGE-0", STREAM)
        chat.click(STREAM, "TEST-STAGE-0")
        self.server.advance[0].set()
        chat.wait("TEST-STAGE-1")
        self.r.resize(SMALL, "TEST-STAGE-1", STREAM)
        self.server.advance[1].set()
        chat.wait("VERIFIED-BUILD", "Thinking")
        self.server.gate.set()
        chat.wait(
            "TEST-STAGE-0",
            "TEST-STAGE-1",
            "VERIFIED-BUILD",
            DONE,
            missing=["Thinking", "■"],
        )
        self.r.resize(LARGE, STREAM, "VERIFIED-BUILD")
        self.assertEqual(len(self.server.posts), 2)

    def test_history(self):
        self.r.seed(70)
        chat = self.r.start(LARGE, resume=True)
        self.r.submit_edit()
        self.r.tools(cmd(STREAM))
        self.server.script.append((DONE, "finish"))
        chat.step("Study history" + ENTER, PROMPT)
        chat.step("y", "TEST-STAGE-0")
        chat.step(
            reading.FIND + "Anchor023" + ENTER,
            "Anchor023 complete",
            "Latest",
            "■",
            timeout=20,
        )
        self.server.advance[0].set()
        self.assertTrue(self.server.started[1].wait(10))
        # The next stdout line is unread even while the tool card is folded.
        chat.step(CYCLE, "Anchor023 complete", "1 new", "■")
        chat.step(reading.SIDEBAR, "Workspace", "Anchor023 complete", "1 new", "■")
        self.r.resize(SMALL, "Anchor023 complete", "1 new", "■", missing=["Workspace"])
        self.server.advance[1].set()
        chat.wait("Anchor023 complete", " new", missing=["■", DONE])
        rows = self.r.resize(
            LARGE, "Anchor023 complete", "Workspace", " new", missing=[DONE]
        )
        chat.click(re.search(r"\d+ new", "\n".join(rows))[0], DONE, "VERIFIED-BUILD")
        chat.close()
        resumed = self.r.start(LARGE, resume=True)
        resumed.wait(STREAM, DONE)
        resumed.step(reading.FIND + "Anchor023" + ENTER, "Anchor023 complete", "Latest")

    def test_project(self):
        chat = self.start(allow=["call part.cmd"])
        path = self.root / "config.txt"
        path.write_text("threshold=30\n")
        self.r.tools(tool("read_file", path=path.name, intent="Inspect config"))
        self.r.tools(tool("search_files", pattern="threshold", glob="*.txt"))
        self.r.tools(tool("write_file", path=path.name, content="threshold=35\n"))
        self.r.tools(cmd("call part.cmd config", intent="Verify config"))
        rows = self.r.ask(
            "Update the configuration", DONE, DONE, "config.txt", "threshold"
        )
        self.assertEqual(path.read_text(), "threshold=35\n")
        self.assertIn("call part.cmd config", "\n".join(rows))
        chat.step(CYCLE, "output-config", "threshold=35", "Tools · Detailed")
        self.assertEqual(len(self.server.posts), 5)
        self.assertEqual(len(self.outputs()), 4)


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
