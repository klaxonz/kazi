"""Issue #40. Command approvals in private Windows ConPTY sessions.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/command_review.py
Use --record or --compare for the full 80x24 and 120x34 screens.
"""

import json
import re
import sys
import unittest
from pathlib import Path

import dashboard
import reading
from permissions import F2, PROMPT, cmd, paste, write
from terminal import ENTER, ESC
from turns import LARGE, SMALL

COMMAND = "python -u verify.py"
PROMPT_TEXT, DONE = "运行验证。", "本次处理完毕。"
SIGNAL = "verified-script"
REASON = "只读取文件，不要执行。"
REVISION = "请先解释验证命令。"
RISK = "Direct execution may bypass file review. Undo is limited."
BACKGROUND = "Direct execution may bypass file review. No automatic undo."
STOP = "Ctrl+C stop entire task"
MORE = "m More"
BACK = "m Back"
CHOICES = {
    "y": "Allow once",
    "n": "Deny",
    "t": "Allow this exact command for this task",
    "a": "Allow this exact command for this session",
    "r": "Give a reason",
    "v": "Request revision",
    "b": "Block task writes and commands",
}
OPTIONAL = list(CHOICES.values())[2:]
SCOPES = {"y": "once", "t": "task exact", "a": "session exact"}
RECORD, COMPARE = "--record" in sys.argv, "--compare" in sys.argv


class Review(unittest.TestCase):
    def start(self, size=LARGE, mouse=False):
        d = self.d = dashboard.Dashboard()
        self.addCleanup(d.doCleanups)
        d.setUp()
        self.project = d.project
        self.counter = d.r.home / "runs.jsonl"
        self.script = (
            "from pathlib import Path\n"
            "import json,sys\n"
            f"with Path({str(self.counter)!r}).open('a') as f:\n"
            "    print(json.dumps([str(Path.cwd()), *sys.argv[1:]]), file=f)\n"
            f"print({SIGNAL!r})\n"
        )
        self.install(self.project)
        self.size = size
        self.mouse = mouse
        self.frames = []
        self.chat = d.start(size)
        return self.chat

    def install(self, root):
        root.mkdir(parents=True, exist_ok=True)
        (root / "verify.py").write_text(self.script, encoding="utf8")

    def runs(self):
        if not self.counter.exists():
            return []
        return [json.loads(line) for line in self.counter.read_text().splitlines()]

    def capture(self, stage, rows):
        # Verify the real path before masking the machine-local prefix.
        self.assertIn(str(self.project), "\n".join(rows))
        frame = self.d.r.frame(self.size, "dark", stage, rows)
        self.frames.append(frame.replace(str(Path.home()), r"C:\Users\tester"))

    def snapshot(self):
        width, height = self.size
        path = Path(__file__).with_suffix("") / f"{width}x{height}.txt"
        text = "".join(self.frames)
        if RECORD:
            path.parent.mkdir(exist_ok=True)
            path.write_text(text, encoding="utf8", newline="\n")
        if COMPARE:
            self.assertEqual(text, path.read_text(encoding="utf8"))

    def action(self, key, label, *present, **options):
        if self.mouse:
            return self.chat.click(label, *present, **options)
        return self.chat.step(key, *present, **options)

    def first(self, key, *, command=COMMAND):
        rows = self.chat.step(
            key,
            PROMPT,
            "Awaiting approval",
            "task #1",
            "$ " + command,
            "cwd: ",
            "Foreground",
            "No purpose provided",
            RISK,
            "y Allow once",
            "n Deny",
            MORE,
            "Esc deny this",
            STOP,
            missing=[*OPTIONAL, "PgUp/PgDn", BACK],
        )
        text = "\n".join(rows)
        self.assertIn("cwd: " + str(self.project), text)
        self.assertEqual(text.count("task #1"), 1)
        self.assertEqual(text.count(RISK), 1)
        self.assertNotRegex(
            text, r"Runs directly|Undo coverage limited|impossible to undo"
        )
        self.assertEqual(self.runs(), [])
        return rows

    def more(self):
        return self.action(
            "m",
            MORE,
            PROMPT,
            BACK,
            *OPTIONAL,
            "Same directory and execution mode",
            STOP,
            "Esc back",
            missing=[MORE],
        )

    def replay(self, size, mouse):
        c = self.start(size, mouse)
        self.d.expect(PROMPT_TEXT, cmd(COMMAND))
        denied = self.d.expect(PROMPT_TEXT, DONE)
        first = self.first(PROMPT_TEXT + ENTER)
        self.capture("Review command", first)
        extended = self.more()
        self.capture("More choices", extended)
        self.assertFalse(denied.started.is_set())
        back = self.action("m", BACK, "y Allow once", MORE, missing=OPTIONAL)
        self.assertEqual(back, first)
        self.more()
        c.step(reading.DOWN, BACK, "Allow this exact command for this task")
        c.step(ESC, MORE, "Esc deny this", missing=OPTIONAL)
        # Leaving the second level must also clear a highlighted grant.
        c.step(ENTER, PROMPT, MORE, missing=OPTIONAL)
        self.assertEqual(self.runs(), [])
        self.assertFalse(denied.started.is_set())
        c.step(ESC, DONE, "denied", missing=[PROMPT, "Task cancelled"])
        self.assertIn("declined", denied.messages[-1]["content"])
        self.assertEqual(self.runs(), [])
        self.snapshot()

    def test_repro_80(self):
        self.replay(SMALL, False)

    def test_repro_120(self):
        self.replay(LARGE, True)

    def decide(self, key, mouse):
        # A fresh process for each choice prevents a previous exact grant or
        # deny from affecting the next test. Only the script writes a run.
        c = self.start(SMALL if mouse else LARGE, mouse)
        self.d.expect(PROMPT_TEXT, cmd(COMMAND))
        follow = {"y": cmd(COMMAND), "t": cmd(COMMAND), "b": write("blocked.txt", "x")}
        if key in follow:
            extra = self.d.expect(PROMPT_TEXT, follow[key])
        final = self.d.expect(PROMPT_TEXT, DONE)
        self.first(PROMPT_TEXT + ENTER)
        # Exercise the original direct hotkeys as well as the revealed menu.
        if key not in "yn" and mouse:
            self.more()
        if key in "rv":
            label, button, text = (
                ("Reason", "Deny with reason", REASON)
                if key == "r"
                else ("Revise", "Request revision", REVISION)
            )
            self.action(key, CHOICES[key], label, button)
            c.step(text, label, text)
            self.action(ENTER, button, DONE, missing=[PROMPT])
        elif key == "y":
            self.action(key, CHOICES[key], PROMPT, "F2")
            self.assertEqual(self.runs(), [[str(self.project)]])
            # A held key, repeated Enter or a paste cannot approve another call.
            c.step("yy" + ENTER * 2 + paste("y"), PROMPT, "F2")
            self.assertFalse(final.started.is_set())
            self.action(F2, "F2", "Allow once", MORE)
            self.action("n", CHOICES["n"], DONE)
            c.step(
                reading.CLEAR,
                DONE,
                predicate=lambda text: "y" not in text.splitlines()[-1],
            )
        else:
            self.action(key, CHOICES[key], DONE, missing=[PROMPT])
        rows = c.step("/allow history" + ENTER, "Approval history", "run_command")
        audit = "\n".join(rows)
        messages = final.messages
        tools = [m["content"] for m in messages if m["role"] == "tool"]
        self.assertEqual(len(tools), 2 if key in follow else 1)
        if key in follow:
            self.assertEqual(extra.messages[-1]["content"], tools[0])
        if key in SCOPES:
            self.assertIn(SIGNAL, tools[0])
            self.assertIn(f"Manual · main · {SCOPES[key]}", audit)
            self.assertIn("Executed", audit)
            if key == "y":
                self.assertIn("declined", tools[1])
                self.assertIn("Denied", audit)
            if key == "t":
                self.assertIn(SIGNAL, tools[1])
                self.assertIn("Auto", audit)
        else:
            self.assertIn("Denied", audit)
            self.assertNotIn("Executed", audit)
            if key == "b":
                self.assertTrue(all("blocked" in result for result in tools))
                self.assertFalse((self.project / "blocked.txt").exists())
            else:
                self.assertIn("revised plan" if key == "v" else "declined", tools[0])
            if key in "rv":
                self.assertIn(text, tools[0])
                self.assertIn(text, re.sub(r"\s+", "", audit))
        count = {"y": 1, "t": 2, "a": 1}.get(key, 0)
        self.assertEqual(self.runs(), [[str(self.project)]] * count)
        c.step(ESC, DONE)
        if key in "tab":
            self.d.expect("下一轮", cmd(COMMAND))
            next_answer = self.d.expect("下一轮", "第二轮结束。")
            if key == "a":
                c.step("下一轮" + ENTER, "第二轮结束。", missing=[PROMPT])
                self.assertIn(SIGNAL, next_answer.messages[-1]["content"])
                self.assertEqual(self.runs(), [[str(self.project)]] * 2)
            else:
                c.step("下一轮" + ENTER, PROMPT, MORE)
                self.action("n", CHOICES["n"], "第二轮结束。")
                self.assertIn("declined", next_answer.messages[-1]["content"])
                self.assertEqual(self.runs(), [[str(self.project)]] * count)
        c.close()

    def test_keyboard(self):
        for key in CHOICES:
            with self.subTest(key=key):
                self.decide(key, False)

    def test_mouse(self):
        for key in CHOICES:
            with self.subTest(key=key):
                self.decide(key, True)

    def test_cancel_reason(self):
        c = self.start(SMALL)
        self.d.expect(PROMPT_TEXT, cmd(COMMAND))
        self.first(PROMPT_TEXT + ENTER)
        self.more()
        c.step("r", "Reason")
        c.step(REASON, REASON)
        c.step(ESC, BACK, "Give a reason", missing=[REASON])
        c.step("v", "Revise")
        c.step("\x03", "Task cancelled", missing=[PROMPT])
        self.assertEqual(self.runs(), [])
        self.assertEqual(len(self.d.server.posts), 1)

    def test_scope(self):
        c = self.start()
        sub = self.project / "test folder"
        self.install(sub)
        self.d.expect(PROMPT_TEXT, cmd(COMMAND))
        self.d.expect(PROMPT_TEXT, DONE)
        self.first(PROMPT_TEXT + ENTER)
        c.step("a", DONE)
        self.assertEqual(self.runs(), [[str(self.project)]])
        for index, (action, label) in enumerate(
            [
                (cmd(COMMAND, cwd=sub.name), str(sub)),
                (cmd(COMMAND + ' "extra flag"'), '"extra flag"'),
                (cmd(COMMAND, background=True), "Background"),
            ]
        ):
            question = f"variant-{index}"
            self.d.expect(question, action)
            result = self.d.expect(question, "declined-" + question)
            c.step(
                question + ENTER,
                PROMPT,
                MORE,
                label,
                BACKGROUND if label == "Background" else RISK,
            )
            c.step("n", "declined-" + question)
            self.assertIn("declined", result.messages[-1]["content"])
        c.close()
        c = self.d.start(LARGE, resume=True)
        self.d.expect("restart", cmd(COMMAND))
        self.d.expect("restart", "restart-done")
        c.step("restart" + ENTER, PROMPT, MORE, COMMAND)
        c.step("n", "restart-done")
        self.assertEqual(self.runs(), [[str(self.project)]])

    def test_foreground_arguments(self):
        c = self.start(SMALL)
        quoted = COMMAND + ' "sync files" "dry run"'
        self.d.expect(PROMPT_TEXT, cmd(quoted))
        self.d.expect(PROMPT_TEXT, DONE)
        self.first(PROMPT_TEXT + ENTER, command=quoted)
        c.step("y", DONE, "exit 0")
        self.assertEqual(self.runs(), [[str(self.project), "sync files", "dry run"]])

    def test_background(self):
        c = self.start()
        sub = self.project / "test folder"
        self.install(sub)
        quoted = COMMAND + ' "sync files"'
        purpose = "Check the project folder"
        self.d.expect(
            PROMPT_TEXT, cmd(quoted, cwd=sub.name, background=True, purpose=purpose)
        )
        result = self.d.expect(PROMPT_TEXT, DONE)
        rows = c.step(
            PROMPT_TEXT + ENTER,
            PROMPT,
            "$ " + quoted,
            str(sub),
            "Background",
            "Purpose",
            purpose,
            BACKGROUND,
            MORE,
            missing=["Foreground", RISK],
        )
        self.assertNotIn(purpose, next(r for r in rows if "$ " in r))
        c.click(
            "Allow once",
            DONE,
            "No automatic undo",
            predicate=lambda _: (
                self.counter.exists() and self.counter.stat().st_size > 0
            ),
        )
        self.assertEqual(self.runs(), [[str(sub), "sync files"]])
        self.assertIn("job", result.messages[-1]["content"].lower())
        c.step("/allow history" + ENTER, "Manual", "once", "background", "Executed")

    def test_long_command(self):
        c = self.start(SMALL)
        relative = (
            Path("project files " + "a" * 32) / ("tests " + "b" * 40) / "目标目录"
        )
        root = self.project / relative
        self.install(root)
        commands = [f'{COMMAND} "test number {n:02}"' for n in range(1, 27)]
        purpose = "Check all numbered cases"
        self.d.expect(
            PROMPT_TEXT, cmd("\n".join(commands), cwd=str(relative), purpose=purpose)
        )
        result = self.d.expect(PROMPT_TEXT, DONE)
        rows = c.step(PROMPT_TEXT + ENTER, PROMPT, "PgUp/PgDn", commands[0], MORE, RISK)
        seen = []
        previous = 0
        while True:
            text = "\n".join(rows)
            bounds = re.search(r"scroll (\d+)-(\d+)/(\d+)", text)
            self.assertIsNotNone(bounds, text)
            start, end, total = map(int, bounds.groups())
            self.assertLessEqual(start, previous + 1)
            self.assertGreater(end, previous)
            self.assertEqual(text.count(RISK), 1)
            self.assertIn(STOP, text)
            self.assertIn(MORE, text)
            seen.extend(
                row.strip()
                for row in rows[
                    1 + next(i for i, r in enumerate(rows) if PROMPT in r) :
                ]
                if row.strip()
            )
            if end == total:
                break
            previous = end
            rows = c.step(reading.PGDN, PROMPT, "PgUp/PgDn", missing=[bounds[0]])
        for line in commands:
            self.assertTrue(any(line in row for row in seen), (line, seen))
        # The wrapper breaks at spaces, which ConPTY trims at the right edge.
        self.assertIn(str(root), " ".join(seen))
        self.assertIn(purpose, "\n".join(seen))
        c.step(reading.PGUP, PROMPT, RISK, missing=[bounds[0]])
        c.step("n", DONE)
        self.assertIn("declined", result.messages[-1]["content"])
        self.assertEqual(self.runs(), [])

    def test_untrusted_text(self):
        c = self.start(LARGE)
        # Continuation lines and model text cannot replace real metadata or
        # supply a risk warning unrelated to the executable command.
        command = COMMAND + "\ncwd: fake-directory"
        purpose = "Preview only\nsudo status"
        self.d.expect(PROMPT_TEXT, cmd(command, purpose=purpose))
        self.d.expect(PROMPT_TEXT, DONE)
        rows = c.step(
            PROMPT_TEXT + ENTER,
            PROMPT,
            MORE,
            RISK,
            "$ " + COMMAND,
            "| cwd: fake-directory",
            "cwd: " + str(self.project),
            r"Preview only\nsudo status",
            missing=["requests elevated privileges"],
        )
        self.assertEqual(sum(row.strip().startswith("cwd: ") for row in rows), 1)
        c.step("n", DONE)
        self.assertEqual(self.runs(), [])

    def test_multiple_warnings(self):
        # Literal script arguments are never executed. Detect all risks from
        # the actual command, independently of the model's reassuring purpose.
        c = self.start(SMALL)
        command = COMMAND + ' "sudo git push --force" "git reset --hard"'
        self.d.expect(PROMPT_TEXT, cmd(command, purpose="Read only"))
        self.d.expect(PROMPT_TEXT, DONE)
        warnings = [
            RISK,
            "Force push can overwrite commits.",
            "This command may be destructive.",
            "This requests elevated privileges.",
        ]
        rows = c.step(
            PROMPT_TEXT + ENTER, PROMPT, MORE, command, "Read only", *warnings
        )
        for warning in warnings:
            self.assertEqual("\n".join(rows).count(warning), 1)
        c.step("n", DONE)
        self.assertEqual(self.runs(), [])

    def test_dashboard_invalidation(self):
        # Two pending requests share one workspace. A third task changes the
        # list order while the More page is open. Cancel that exact request.
        c = self.start()
        d = self.d
        one, two = COMMAND + " first", COMMAND + " second"
        first = d.expect("first", cmd(one), hold=True)
        result = d.expect("first", "first-done")
        second = d.expect("second", cmd(two), hold=True)
        stale = d.expect("second", "should-not-appear")
        other = d.expect("other", "third-done", hold=True)
        c.step("first" + ENTER, "Thinking")
        d.panel()
        d.create("login", "second", stay=True)
        d.create("export", "other", stay=True)
        d.received(first, second, other)
        first.release.set()
        second.release.set()
        c.wait("2 Waiting", one, two)
        d.select("login")
        c.step(ENTER, PROMPT, MORE, two)
        self.more()
        other.release.set()
        c.step(dashboard.F11, "Dashboard", "Completed", "2 Waiting", one, two)
        d.select("login")
        c.step("x", "Confirm stop", "login")
        c.step("y", "Stopped", "1 Waiting", one)
        self.assertFalse(stale.started.is_set())
        self.assertFalse(result.started.is_set())
        self.assertEqual(self.runs(), [])
        d.select("reading")
        c.step(ENTER, PROMPT, MORE, one, missing=[two, BACK])
        c.step(ENTER, PROMPT, MORE, one)
        self.assertFalse(result.started.is_set())
        c.click("Allow once", "first-done")
        self.assertIn(SIGNAL, result.messages[-1]["content"])
        self.assertEqual(self.runs(), [[str(self.project), "first"]])
        self.assertFalse(stale.started.is_set())
        self.assertEqual(len(d.server.posts), 4)


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
