"""Issue #22. Check real stdout, stderr, audit and undo in a private Windows ConPTY.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/audit.py
Add --record to capture the live, finished and audit screens, --compare to replay.
"""

import json
import re
import sys
import unittest
from pathlib import Path

from permissions import DOWN, PROMPT, cmd
from reading import END
from terminal import ENTER, ESC
from wcwidth import wcswidth

import tools

VERIFY = "python -u verify.py"
ANSWER = "Verification complete."
META = ("--- end (", "Auto-approved", "Shell ·", "checkpointed for /undo")
OUT = [f"OUT-{i:02}" for i in range(1, 20)]
ERR = [f"ERR-{i:02}" for i in range(1, 20)]


class Audit(unittest.TestCase):
    def setUp(self):
        self.fixture = tools.Tools()
        self.addCleanup(self.fixture.doCleanups)
        self.fixture.setUp()
        self.r = self.fixture.r
        self.server = self.fixture.server

    def prepare(
        self,
        stdout=(),
        stderr=(),
        *,
        code=0,
        size=tools.LARGE,
        manual=False,
        hold=False,
        change=False,
    ):
        # Write whole records with LF in binary mode, so the clipboard check
        # can distinguish application content from synthetic separators.
        self.lines = [*stdout, *stderr]

        def send(stream, lines):
            if not lines:
                return ""
            data = ("\n".join(lines) + "\n").encode("utf8")
            return f"sys.{stream}.buffer.write({data!r})\nsys.{stream}.flush()\n"

        script = "import sys\n" + send("stdout", stdout) + send("stderr", stderr)
        if change:
            script += (
                "from pathlib import Path\nPath('result.txt').write_text('checked')\n"
            )
        if hold:
            script += (
                "from http.client import HTTPConnection\n"
                f"c=HTTPConnection('127.0.0.1',{self.server.server_port},timeout=45)\n"
                "c.request('GET','/step/0')\nc.getresponse().read()\nc.close()\n"
            )
        script += f"raise SystemExit({code})\n"
        (self.r.project / "verify.py").write_text(script, encoding="utf8")
        self.chat = self.fixture.start(
            size, allow=[] if manual else [VERIFY], truecolor=True
        )
        return self.chat

    def submit(self, n=1, background=False):
        self.r.tools(*(cmd(VERIFY, background=background) for _ in range(n)))
        self.server.script.append((ANSWER, "finish"))
        self.chat.write("Verify the project" + ENTER)

    def complete(self):
        return self.chat.wait(ANSWER, missing=["■", "Thinking", PROMPT], timeout=20)

    def assert_clean(self, rows):
        for token in META:
            self.assertNotIn(token, "\n".join(rows))
        self.assertNotIn("permission records", "\n".join(rows))

    def preview(self, rows):
        text = "\n".join(rows)
        self.assert_clean(rows)
        self.assertIn("14 lines omitted", text)
        result = re.findall(r"(?:OUT|ERR)-\d\d", text)
        self.assertEqual(result, self.lines[-5:], text)
        self.assertEqual(sum(bool(re.search(r"(?:OUT|ERR)-\d\d", r)) for r in rows), 5)

    def ink(self, rows, token):
        y = next(i for i, row in enumerate(rows) if token in row)
        x = wcswidth(rows[y].split(token, 1)[0])
        cell = self.chat.screen.buffer[y][x]
        self.assertEqual(cell.data, token[0])
        return cell.fg

    def copy(self, *, background=False):
        text = self.r.copy().replace("\r\n", "\n")
        if background:
            self.assertCountEqual(text.splitlines(), self.lines)
        else:
            self.assertEqual(text, "".join(line + "\n" for line in self.lines))
        self.chat.step(ESC, ANSWER)

    def details(self):
        return self.chat.step("/allow history" + ENTER, "Approval history", VERIFY)

    def records(self):
        # The metadata is local. It must not be serialized as provider fields.
        for post in self.server.posts:
            self.assertFalse(any("command_record" in m for m in post))
        return [
            m["command_record"]
            for m in self.r.saved()["messages"]
            if m["role"] == "tool"
        ]

    def mixed(self, size):
        chat = self.prepare(OUT[:16], ERR[-3:], code=7, size=size, hold=True)
        self.submit()
        self.assertTrue(self.server.started[0].wait(12))
        live = chat.wait(
            VERIFY,
            "OUT-16",
            "ERR-19",
            "■",
            missing=[PROMPT, "Thinking"],
            predicate=lambda f: re.search(r"verify\.py.*\b\d+s\b", f),
        )
        self.assertNotEqual(self.ink(live, "OUT-16"), self.ink(live, "ERR-19"))
        self.fixture.capture(size, "Streaming", live)
        self.server.advance[0].set()
        done = self.complete()
        self.preview(done)
        [record] = self.records()
        self.assertEqual(record["stdout"].splitlines(), OUT[:16])
        self.assertEqual(record["stderr"].splitlines(), ERR[-3:])
        self.assertEqual(record["code"], 7)
        self.assertGreaterEqual(record["elapsed_ms"], 1000)
        self.assertTrue(record["automatic"])
        self.assertIn("allow_commands", record["source"])
        self.assertIn("checkpoint", record["impact"])
        self.assertNotEqual(self.ink(done, "OUT-16"), self.ink(done, "ERR-19"))
        for label in ("exit 7", "Auto", "Limited undo", "/task 1"):
            self.assertIn(label, "\n".join(done))
        self.fixture.capture(size, "Completed", done)
        history = self.details()
        for label in ("Auto", "allow_commands", "checkpoint", "limited"):
            self.assertIn(label, "\n".join(history))
        self.fixture.capture(size, "Approval history", history)
        chat.step(ESC, ANSWER)
        self.fixture.snapshot(f"mixed-{size[0]}", folder=Path(__file__).with_suffix(""))
        first = chat.step("/last" + ENTER, "stdout", "OUT-01")
        normal = self.ink(first, "OUT-01")
        last = chat.step(END, "stderr", "ERR-19")
        self.assertNotEqual(normal, self.ink(last, "ERR-19"))
        self.copy()
        chat.click(VERIFY, "Full output")
        chat.click("Full output", "stdout", "OUT-01")
        self.copy()
        self.assertEqual(len(self.server.posts), 2)

    def test_mixed_80(self):
        self.mixed(tools.SMALL)

    def test_mixed_120(self):
        self.mixed(tools.LARGE)

    def test_stdout(self):
        chat = self.prepare(OUT, size=tools.SMALL)
        self.submit()
        smart = self.complete()
        self.assert_clean(smart)
        self.assertNotIn("OUT-19", "\n".join(smart))
        self.preview(chat.step(tools.CYCLE, "Tools · Detailed", "OUT-19"))
        chat.step("/last" + ENTER, "OUT-01")
        self.copy()

    def test_stderr(self):
        chat = self.prepare(stderr=ERR, code=7, size=tools.SMALL)
        self.submit()
        self.preview(self.complete())
        chat.step("/last" + ENTER, "ERR-01")
        self.copy()

    def test_legacy(self):
        chat = self.prepare(OUT, code=7)
        self.submit()
        self.complete()
        chat.close()
        # Before #22 the session retained the same result envelope, but no
        # per-stream record. Replay that format without synthesising output.
        old = self.r.saved()
        [message] = [m for m in old["messages"] if m["role"] == "tool"]
        message.pop("command_record")
        self.assertIn("Shell ·", message["content"])
        self.assertIn("Auto-approved", message["content"])
        self.r.session.write_text(json.dumps(old), encoding="utf8")
        self.chat = self.r.start(tools.LARGE, resume=True)
        self.preview(self.chat.wait(ANSWER, "OUT-19"))
        self.chat.step("/last" + ENTER, "OUT-01")
        self.assertEqual(self.r.copy().splitlines(), OUT)
        self.assertEqual(len(self.server.posts), 2)

    def test_empty(self):
        chat = self.prepare()
        self.submit()
        smart = self.complete()
        detailed = chat.step(tools.CYCLE, "Tools · Detailed", VERIFY)
        for rows in [smart, detailed]:
            self.assert_clean(rows)
            self.assertFalse(any("│" in row or "╭─" in row for row in rows[:-3]), rows)
            self.assertNotIn("omitted", "\n".join(rows))

    def test_literal_markers(self):
        data = [
            "Shell · 0 file(s) checkpointed for /undo",
            'Auto-approved · allow_commands prefix "verify"',
            "--- stderr ---",
            "exit code: 0",
            "--- end (999 ms) ---",
        ]
        chat = self.prepare(data, code=7)
        self.submit()
        rows = self.complete()
        for text in data:
            self.assertIn(text, "\n".join(rows))
        chat.step("/last" + ENTER, *data)
        self.copy()
        chat.close()
        self.chat = self.r.start(tools.LARGE, resume=True)
        self.chat.step("/last" + ENTER, *data)
        self.copy()

    def test_repeated(self):
        chat = self.prepare(["verified"], size=(104, 36))
        self.submit(n=3)
        rows = self.complete()
        self.assert_clean(rows)
        text = "\n".join(rows)
        self.assertEqual(text.count(VERIFY), 3, text)
        self.assertEqual(text.count("Limited undo"), 1, text)
        self.assertIn("Auto ×3", text)
        self.assertIn("/task 1", text)
        self.assertEqual(len(self.fixture.outputs()), 3)
        records = self.records()
        self.assertEqual(len(records), 3)
        for record in records:
            self.assertEqual(record["command"], VERIFY)
            self.assertIn(str(self.r.project), record["cwd"])
            self.assertIn("allow_commands", record["source"])
            self.assertIn("checkpoint", record["impact"])
        for output in self.fixture.outputs():
            self.assertIn("verified", output)
        for resume in (False, True):
            if resume:
                chat.close()
                self.chat = chat = self.r.start((120, 50), resume=True)
                chat.wait(ANSWER, "Auto ×3", "Limited undo")
                self.assertEqual(self.records(), records)
            history = "\n".join(self.details())
            # The rule and the executed command happen to have the same
            # text. Check them separately in each decision, across wraps.
            events = "".join(history.split()).split("#1Auto")[1:]
            self.assertEqual(len(events), 3, history)
            for event in events:
                self.assertIn('allow_commandsprefix"python-uverify.py"', event)
                self.assertIn(
                    "".join(str(self.r.project).split()) + '·"python-uverify.py"', event
                )
                self.assertIn("checkpointed", event)
            chat.step(ESC, ANSWER)
            chat.step(
                "/task 1" + ENTER,
                "Task 1 details",
                "allow_commands",
                "checkpoint",
                "View task record",
            )
            chat.step(
                DOWN + ENTER,
                "Activity and approvals",
                "Command call-0",
                "allow_commands",
                "Command (foreground) · " + VERIFY,
                "checkpointed for /undo",
            )
            chat.step(ESC, "Task 1 details")
            chat.step(ESC, ANSWER)
        self.assertEqual(len(self.server.posts), 2)

    def test_manual(self):
        chat = self.prepare(["updated"], manual=True, change=True)
        file = self.r.project / "result.txt"
        file.write_text("before")
        self.submit()
        chat.wait(PROMPT, VERIFY, "Direct execution", "Undo is limited")
        self.assertEqual(file.read_text(), "before")
        chat.write("y")
        rows = self.complete()
        self.assertEqual(file.read_text(), "checked")
        self.assertIn("Manual", "\n".join(rows))
        self.assertIn("Limited undo", "\n".join(rows))
        history = "\n".join(self.details())
        for label in (
            "Manual",
            "1 file(s) checkpointed",
            "limited",
            "not reliably tracked",
        ):
            self.assertIn(label, history)
        chat.step(ESC, ANSWER)
        chat.step("/undo" + ENTER, file.name, "y confirm")
        chat.step("y", predicate=lambda _: file.read_text() == "before")
        self.assertEqual(len(self.server.posts), 2)

    def test_denied(self):
        chat = self.prepare(["not run"], manual=True, change=True)
        self.submit()
        chat.wait(PROMPT, VERIFY)
        chat.write("n")
        rows = self.complete()
        self.assertIn("denied", "\n".join(rows).lower())
        self.assertFalse((self.r.project / "result.txt").exists())
        self.assertIn("declined", self.fixture.outputs()[0])
        self.assertIn("Denied", "\n".join(self.details()))

    def test_background(self):
        chat = self.prepare(["BUILD-WORKER"], ["CHECK-WARNING"], manual=True, hold=True)
        self.submit(background=True)
        chat.wait(PROMPT, VERIFY, "Background")
        chat.write("y")
        self.assertTrue(self.server.started[0].wait(12))
        rows = self.complete()
        self.assertIn("No automatic undo", "\n".join(rows))
        self.assertIn("/task 1", "\n".join(rows))
        self.server.advance[0].set()
        history = "\n".join(self.details())
        self.assertIn("Manual", history)
        self.assertIn("Background effects untracked", history)
        chat.step(ESC, ANSWER)
        job = chat.step("/jobs 1" + ENTER, "Job #1", *self.lines)
        self.assertNotEqual(self.ink(job, self.lines[0]), self.ink(job, self.lines[1]))
        self.copy(background=True)


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
