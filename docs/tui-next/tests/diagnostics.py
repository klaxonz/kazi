"""Issue #23. Failed commands, diagnostic navigation and task receipts in ConPTY.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/diagnostics.py
Add --record to capture whole screens or --compare to check them against a build.
"""

import json
import re
import sys
import unittest
from pathlib import Path

from permissions import PROMPT, cmd, write
from reading import END, HOME
from terminal import ENTER, ESC

import tools

VERIFY = "python -u verify.py"
FAULT = "FAILED api.py:2 expected 30, got 15"
STATS = "16 passed, 1 failed"
CASES = [f"PASS case_{i}" for i in range(16)]
EDIT = write("api.py", "def timeout():\n    return 15\n")
ANSWER = "One test failed."
REPRO = f"""import time
print("starting tests", flush=True)
print("{FAULT}", flush=True)
time.sleep(1.9)
for i in range(16):
    print(f"PASS case_{{i}}")
print("{STATS}")
raise SystemExit(1)
"""


def script(out=(), err=(), code=1):
    return (
        "import sys\n"
        + "".join(f"print({line!r})\n" for line in out)
        + "".join(f"print({line!r}, file=sys.stderr)\n" for line in err)
        + f"raise SystemExit({code})\n"
    )


class Diagnostics(unittest.TestCase):
    def setUp(self):
        self.fixture = tools.Tools()
        self.addCleanup(self.fixture.doCleanups)
        self.fixture.setUp()
        self.r = self.fixture.r
        self.server = self.fixture.server
        self.counter = self.r.home / "attempts"
        (self.r.project / "api.py").write_text("def timeout():\n    return 30\n")

    def start(self, program, size=tools.LARGE, *, check=None, manual=False):
        # Count actual executions outside the work tree, including any
        # accidental retries triggered by opening a view or restoring state.
        (self.r.project / "verify.py").write_text(
            "from pathlib import Path\n"
            f"attempts = Path({str(self.counter)!r})\n"
            "with attempts.open('a') as f: f.write('x')\n" + program,
            encoding="utf8",
        )
        if check is not None:
            cfg = self.fixture.cfg
            cfg.write_text(
                cfg.read_text(encoding="utf8").replace(
                    "[agent]", f'[agent]\nfeedback_command = "cmd.exe /c exit {check}"'
                ),
                encoding="utf8",
            )
        allow = [] if manual else [VERIFY, "call part.cmd"]
        self.chat = self.fixture.start(size, allow=allow, truecolor=True)
        return self.chat

    def execute(self, *actions):
        self.r.tools(*actions)
        return self.r.ask(
            "Review the project", "Report ready.", "Report ready.", timeout=15
        )

    def status(self, expected="Completed"):
        path = self.r.session.with_suffix(".state") / "tasks.json"
        [task] = json.loads(path.read_bytes())["data"]
        self.assertEqual(task["status"], expected)
        return task

    def executions(self, expected=1):
        self.assertEqual(self.counter.read_text(), "x" * expected)
        self.assertEqual(len(self.server.posts), 2)

    def preview(self, rows, *labels):
        card = "\n".join(r for r in rows if "│" in r)
        for label in labels:
            self.assertIn(label, card, "\n".join(rows))
        return card

    def failed(self, rows):
        text = "\n".join(rows)
        for label in ("1 command failed", "View output", "exit 1"):
            self.assertIn(label, text)
        for label in (
            "✓ Task",
            "Task failed",
            "command recovered",
            "No check configured",
        ):
            self.assertNotIn(label, text)
        self.status()

    def copy(self, expected):
        self.assertEqual(self.r.copy().replace("\r\n", "\n").splitlines(), expected)

    def click_diagnostic(self, rows, *expected):
        # Target the preview, even when the receipt repeats the same evidence.
        y = next(i for i, r in enumerate(rows) if "│" in r and FAULT in r)
        pos = f"{rows[y].index(FAULT) + 1};{y + 1}"
        return self.chat.step(f"\x1b[<0;{pos}M\x1b[<0;{pos}m", FAULT, *expected)

    def reproduce(self, size):
        chat = self.start(REPRO, size)
        self.r.tools(EDIT, cmd(VERIFY))
        self.server.script.append((ANSWER, "finish"))
        live = chat.step(
            "Change timeout and test" + ENTER,
            FAULT,
            "■",
            predicate=lambda frame: re.search(r"verify\.py.*\b\d+s\b", frame),
        )
        self.fixture.capture(size, "Running", live)
        done = chat.wait(ANSWER, "View output", missing=["■"], timeout=12)
        self.failed(done)
        self.preview(done, FAULT, STATS)
        text = "\n".join(done)
        self.assertIn("1 file changed", text)
        self.assertNotIn("Check passed", text)
        self.assertRegex(text, r"exit 1 · \d+\.\d+s")
        self.fixture.capture(size, "Finished", done)
        logs = chat.click("View output", "Diagnostic · stdout:2", FAULT)
        self.fixture.capture(size, "Diagnostic", logs)
        self.fixture.snapshot(
            f"failure-{size[0]}", folder=Path(__file__).with_suffix("")
        )
        self.assertEqual(chat.step(ESC, ANSWER, "View output"), done)
        chat.click(
            "Details",
            "Task 1 details",
            "1 command failed",
            missing=["No check configured"],
        )
        chat.step(ESC, ANSWER)
        chat.close()
        self.chat = chat = self.r.start(size, resume=True, truecolor=True)
        restored = chat.wait(ANSWER, "View output", "1 file changed")
        self.failed(restored)
        self.preview(restored, FAULT, STATS)
        chat.step("/task 1" + ENTER, "Task 1 details", "1 command failed")
        chat.step(ESC, ANSWER)
        chat.click("View output", "Diagnostic · stdout:2", FAULT)
        self.copy(["starting tests", FAULT, *CASES, STATS])
        self.executions()

    def test_repro_80(self):
        self.reproduce(tools.SMALL)

    def test_repro_120(self):
        self.reproduce(tools.LARGE)

    def test_middle_and_duplicates(self):
        out = [f"processed item {i}" for i in range(60)]
        err = [*out[:30], FAULT, *out, FAULT, FAULT, *CASES, STATS]
        chat = self.start(script(out, err), tools.SMALL)
        rows = self.execute(cmd(VERIFY))
        self.failed(rows)
        card = self.preview(rows, FAULT, STATS)
        self.assertEqual(card.count(FAULT), 1)
        target = "Diagnostic · stderr:31"
        logs = self.click_diagnostic(rows, target, "processed item 29")
        y = next(i for i, row in enumerate(logs) if FAULT in row)
        cell = chat.screen.buffer[y][logs[y].index(FAULT)]
        self.assertTrue(cell.bold and cell.underscore, cell)
        chat.step(END, STATS, missing=["processed item 29"])
        chat.step("d", target, FAULT, "processed item 29", missing=[STATS])
        self.assertEqual(chat.step(ESC, "View output"), rows)
        chat.step("/last" + ENTER, target, FAULT, "processed item 29")
        self.copy(out + err)
        self.executions()

    def test_end(self):
        out = [*CASES, STATS, FAULT]
        chat = self.start(script(out))
        rows = self.execute(cmd(VERIFY))
        self.failed(rows)
        self.preview(rows, FAULT, STATS)
        chat.click("View output", "Diagnostic · stdout:18", FAULT)
        self.copy(out)
        self.executions()

    def test_scrolled_history(self):
        chat = self.start(script([FAULT, *CASES, STATS]), tools.SMALL)
        self.execute(cmd(VERIFY))
        self.r.ask(
            "Describe the change",
            "\n\n".join(f"Line {i}" for i in range(1, 32)),
            "Line 31",
        )
        self.assertNotIn(FAULT, "\n".join(chat.rows()))
        rows = chat.step(ESC + HOME, FAULT, "Latest", missing=["Line 31"])
        self.click_diagnostic(rows, "Diagnostic · stdout:1")
        self.assertEqual(
            chat.step(ESC, FAULT, "Latest", missing=["Diagnostic ·"]), rows
        )
        self.assertEqual(self.counter.read_text(), "x")
        self.assertEqual(len(self.server.posts), 3)

    def probe(self, lines):
        chat = self.start(script(lines))
        text = "\n".join(self.execute(cmd(VERIFY)))
        self.assertIn("1 command · exit 1", text)
        for label in ("command failed", "Task failed", "Check passed", "recovered"):
            self.assertNotIn(label, text)
        chat.click("View output", "exit code: 1", *lines[-1:], missing=["Diagnostic ·"])
        if lines:
            self.copy(lines)
        self.status()
        self.executions()

    def test_unclassified(self):
        self.probe(["checking prerequisites", "no matches"])

    def test_empty(self):
        self.probe([])

    def test_recovered(self):
        chat = self.start(
            "if attempts.read_text() == 'xx':\n"
            "    print('17 passed')\n    raise SystemExit(0)\n" + script([FAULT, STATS])
        )
        rows = self.execute(cmd(VERIFY), cmd(VERIFY))
        text = "\n".join(rows)
        self.assertIn("1 command recovered", text)
        self.assertNotIn("1 command failed", text)
        self.assertNotIn("Check passed", text)
        self.preview(rows, FAULT)
        logs = self.click_diagnostic(rows, "Diagnostic · stdout:1")
        self.assertNotIn("17 passed", "\n".join(logs))
        self.copy([FAULT, STATS])
        chat.step(ESC, "1 command recovered")
        chat.step("/task 1" + ENTER, "Task 1 details", "recovered", "exit 1")
        self.status()
        self.executions(2)

    def test_unrelated_success(self):
        chat = self.start(script([FAULT, STATS]))
        rows = self.execute(cmd(VERIFY), cmd("call part.cmd version"))
        self.failed(rows)
        self.assertIn("exit 0", "\n".join(rows))
        chat.click(
            "View output", FAULT, "Diagnostic · stdout:1", missing=["output-version"]
        )
        self.copy([FAULT, STATS])
        self.executions()

    def check(self, result, edit, label):
        chat = self.start(script([FAULT, STATS]), check=result)
        rows = self.execute(*([EDIT] if edit else []), cmd(VERIFY))
        self.failed(rows)
        self.assertIn(label, "\n".join(rows))
        task = self.status()
        if edit:
            self.assertEqual(task["check"]["passed"], result == 0)
            self.assertIn("1 file changed", "\n".join(rows))
        else:
            self.assertIsNone(task.get("check"))
        chat.step("/task 1" + ENTER, "Task 1 details", "1 command failed", label)
        chat.close()
        self.chat = chat = self.r.start(tools.LARGE, resume=True)
        restored = chat.wait("Report ready.", label, "View output")
        self.failed(restored)
        chat.click("Details", "Task 1 details", "1 command failed", label)
        chat.step(ESC, "Report ready.")
        chat.click("View output", FAULT, "Diagnostic · stdout:1")
        self.executions()

    def test_check_not_run(self):
        self.check(0, False, "Check configured but not run")

    def test_check_failed(self):
        self.check(1, True, "Check failed")

    def test_check_passed_command_failed(self):
        self.check(0, True, "Check passed")

    def test_denied(self):
        chat = self.start(script([FAULT]), manual=True)
        self.r.tools(cmd(VERIFY))
        self.server.script.append(("No operation.", "finish"))
        chat.step("Check the project" + ENTER, PROMPT)
        chat.step(
            "n", "No operation.", "denied", missing=["■", "command failed", "exit 1"]
        )
        self.assertFalse(self.counter.exists())
        self.assertEqual(len(self.server.posts), 2)

    def test_cancelled(self):
        chat = self.start(REPRO)
        self.r.tools(cmd(VERIFY))
        chat.step("Check the project" + ENTER, "■", FAULT)
        chat.step("\x03", "Task cancelled", missing=["■", "command failed", "exit 1"])
        self.status("Cancelled")
        self.assertEqual(len(self.server.posts), 1)


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
