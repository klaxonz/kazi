"""Issue #42. Run real Windows commands under private ConPTY in temporary projects.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/user_shell.py
Use --record / --compare for the 80x24 keyboard and 120x34 mouse screens.
"""

import io
import json
import re
import sys
import unittest
from pathlib import Path

import dashboard
import reading
from composer import F9, UP, paste
from recovery import tool, users
from terminal import ENTER, ESC
from turns import LARGE, SMALL

COMMAND, RESULT = "python -u verify.py", "3 tests passed"
ASK, ANSWER = "刚才的结果呢？", "三项测试全部通过。"
EDITOR, CONFIRM = "User command", "Run this command?"
NEXT, LOCAL = "Next message", "Local only"
OUTPUT, STOP = ESC + "j", "\x03"
RECEIPT = "You ran #1"
SECRET = "CMD-only-78af"
PRIVATE = "python -u local.py " + SECRET
FIRST, LAST = "LOCAL-FIRST-5af1", "LOCAL-LAST-7cdf"
SHARE = ["chosen-line-A", "chosen-line-B"]
SUMMARY = "GOAL: preserve local privacy\nFILES: none\nNEXT: continue"


class Gateway(reading.Server):
    """Check complete POST bodies, including the non-streaming compaction call."""

    def do_POST(self):
        raw = self.rfile.read(int(self.headers["Content-Length"]))
        body = json.loads(raw)
        self.server.requests.append(body)
        if not body.get("stream"):
            self.data(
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
        # Reuse the existing scripted SSE server on the same bytes.
        stream, self.rfile = self.rfile, io.BytesIO(raw)
        try:
            super().do_POST()
        finally:
            self.rfile = stream


class UserShell(unittest.TestCase):
    def setUp(self):
        self.d = dashboard.Dashboard()
        self.addCleanup(self.d.doCleanups)
        self.d.setUp()
        self.r = self.d.r
        self.server = self.r.server
        self.server.RequestHandlerClass = Gateway
        self.requests = self.server.requests = []
        self.project = self.r.project
        self.runs = self.project / "runs.log"
        self.script("verify.py", f"print({RESULT!r})")
        self.script(
            "local.py", "print('\\n'.join(" + repr([FIRST, *SHARE, LAST]) + "))"
        )
        self.frames = []

    def script(self, name, code, directory=None):
        root = directory or self.project
        root.mkdir(exist_ok=True)
        (root / name).write_text(
            "import pathlib, sys, time\n"
            "with pathlib.Path('runs.log').open('a') as f:\n"
            "    print(pathlib.Path(__file__).name, file=f)\n" + code + "\n",
            encoding="utf8",
        )

    def start(self, size=LARGE, *, resume=False, mouse=False):
        self.size, self.mouse = size, mouse
        self.chat = self.d.start(size, resume=resume)
        return self.chat

    def capture(self, name, rows):
        frame = self.r.frame(self.size, "dark", name, rows)
        frame = frame.replace(str(Path.home()), r"C:\Users\tester")
        frame = re.sub(
            r"(?<=exit 0 · )\d+ ms +(?=1 / 1)",
            lambda m: "xx ms".ljust(len(m.group())),
            frame,
        )
        self.frames.append(frame)

    def snapshot(self):
        width, height = self.size
        path = Path(__file__).with_suffix("") / f"{width}x{height}.txt"
        text = "".join(self.frames)
        if reading.RECORD:
            path.parent.mkdir(exist_ok=True)
            path.write_text(text, encoding="utf8", newline="\n")
        if reading.COMPARE:
            self.assertEqual(text, path.read_text(encoding="utf8"))

    def action(self, key, label, *present, **options):
        if self.mouse:
            return self.chat.click(label, *present, **options)
        return self.chat.step(key, *present, **options)

    def edit(self, command, *, local=False, directory=None):
        mode = LOCAL if local else NEXT
        return self.chat.step(
            ("!!" if local else "!") + command,
            EDITOR,
            mode,
            command,
            "cwd: " + str(directory or self.project),
            "Enter Review",
        )

    def review(self, command, *, local=False):
        return self.action(
            ENTER, "Review", CONFIRM, command, "y Run once", LOCAL if local else NEXT
        )

    def execute(self, command, *present, local=False):
        count = len(self.requests)
        self.edit(command, local=local)
        self.review(command, local=local)
        rows = self.action("y", "Run once", *present, missing=[CONFIRM])
        self.assertEqual(len(self.requests), count)
        return rows

    def private(self):
        self.execute(PRIVATE, RECEIPT, "exit 0", LAST, local=True)
        self.assertEqual(self.runs.read_text().splitlines(), ["local.py"])

    def assert_private(self):
        state = (self.r.home / "state").rglob("*")
        wire = json.dumps(self.requests, ensure_ascii=False)
        for token in [SECRET, "local.py", FIRST, LAST, *SHARE]:
            self.assertNotIn(token, wire)
        for path in state:
            if path.is_file():
                data = path.read_bytes()
                for token in [SECRET, "local.py", FIRST, LAST, *SHARE]:
                    self.assertNotIn(token.encode(), data, path)

    def walkthrough(self, size, mouse):
        c = self.start(size, mouse=mouse)
        self.capture("Command", self.edit(COMMAND))
        if self.mouse:
            local = c.click("Local only", EDITOR, LOCAL, "Share next", COMMAND)
            self.capture("Local only", local)
            c.click("Share next", EDITOR, NEXT, COMMAND)
        self.capture("Confirmation", self.review(COMMAND))
        self.action(ESC, "Esc Edit", EDITOR, NEXT, COMMAND, missing=[CONFIRM])
        self.assertFalse(self.runs.exists())
        self.review(COMMAND)
        done = self.action(
            "y",
            "Run once",
            RECEIPT,
            "exit 0",
            RESULT,
            "Alt+J Output",
            missing=[CONFIRM],
        )
        self.capture("Completed", done)
        self.assertEqual(self.requests, [])
        self.assertEqual(self.runs.read_text().splitlines(), ["verify.py"])
        viewer = self.action(
            OUTPUT,
            "Output",
            "User command #1",
            COMMAND,
            "exit 0",
            NEXT,
            "stdout",
            RESULT,
        )
        self.capture("Output", viewer)
        self.action(ESC, "Close", RECEIPT, missing=["User command #1"])
        self.r.ask(ASK, ANSWER, ANSWER)
        self.assertEqual(len(self.requests), 1)
        sent = "\n".join(users(self.requests[0]["messages"]))
        for part in [
            ASK,
            "User shell",
            COMMAND,
            RESULT,
            "exit code: 0",
            str(self.project),
        ]:
            self.assertIn(part, sent)
        self.assertEqual(sent.count(RESULT), 1)
        self.assertEqual(self.runs.read_text().splitlines(), ["verify.py"])
        c.step(OUTPUT, "User command #1", "Shared", RESULT)
        c.step(ESC, ANSWER)
        self.snapshot()

    def test_keyboard_80(self):
        self.walkthrough(SMALL, False)

    def test_mouse_120(self):
        self.walkthrough(LARGE, True)

    def test_private_retry_compact_resume(self):
        c = self.start()
        self.private()
        self.assert_private()
        self.r.ask("说明约束。", "不能提交机密信息。" * 200, "不能提交")
        self.server.script.append(("", "reject"))
        c.step("换个例子。" + ENTER, "HTTP 400", "/retry")
        self.r.ask("/retry", "已修正。", "已修正。")
        self.assertEqual(len(self.requests), 3)
        self.assertEqual(
            users(self.requests[1]["messages"]), users(self.requests[2]["messages"])
        )
        self.r.ask("准备压缩。", "可以了。", "可以了。")
        c.step(
            "/compact force" + ENTER,
            missing=["■"],
            predicate=lambda _: SUMMARY in self.r.saved()["system"],
        )
        self.assertEqual(len(self.requests), 5)
        self.assertFalse(self.requests[-1].get("stream"))
        self.assertIn("不能提交", self.requests[-1]["messages"][1]["content"])
        c.close()
        self.assert_private()
        self.start(resume=True)
        self.r.ask("继续上面的对话。", "已恢复。", "已恢复。")
        self.assertEqual(len(self.requests), 6)
        self.assertIn(SUMMARY, self.requests[-1]["messages"][0]["content"])
        self.assert_private()
        self.assertEqual(self.runs.read_text().splitlines(), ["local.py"])

    def test_private_while_busy(self):
        c = self.start()
        self.server.script.append(("首轮完毕。", "gate"))
        c.step("先处理另一件事。" + ENTER, "Thinking", "■")
        try:
            c.step(
                "!!" + PRIVATE + ENTER,
                EDITOR,
                LOCAL,
                SECRET,
                "Session is busy",
                missing=["1 waiting", CONFIRM],
            )
            c.step(STOP, "Thinking", "■", missing=[EDITOR, SECRET, "1 waiting"])
        finally:
            self.server.gate.set()
        c.wait("首轮完毕。", missing=["■", SECRET])
        self.r.ask("继续。", "第二轮完毕。", "第二轮完毕。")
        self.assertEqual(len(self.requests), 2)
        self.assertFalse(self.runs.exists())
        self.assert_private()

    def test_share_only_selection(self):
        c = self.start()
        self.private()
        c.step("只说明 ", "只说明")
        c.step(OUTPUT, "User command #1", LOCAL, FIRST, LAST)
        c.step(reading.DOWN + " " + reading.DOWN, "Lines 2-3", SHARE[0], SHARE[1])
        c.click("Insert", "只说明 " + SHARE[0], SHARE[1], missing=["User command #1"])
        self.assertEqual(self.requests, [])
        self.r.ask("", "已收到两行。", "已收到两行。")
        self.assertEqual(len(self.requests), 1)
        self.assertEqual(
            users(self.requests[0]["messages"]), ["只说明 " + "\n".join(SHARE)]
        )
        for token in [SECRET, FIRST, LAST, "local.py"]:
            self.assertNotIn(token, json.dumps(self.requests))

    def test_nonzero_recall(self):
        c = self.start()
        command = "python -u fail.py"
        self.script(
            "fail.py",
            "print('out-mark')\nprint('err-mark', file=sys.stderr)\nsys.exit(7)",
        )
        self.execute(command, "exit 7", RECEIPT)
        c.step(
            OUTPUT,
            "User command #1",
            "exit 7",
            "stdout",
            "stderr",
            "out-mark",
            "err-mark",
        )
        c.step("r", EDITOR, NEXT, command, "Enter Review")
        self.review(command)
        c.step(ESC, EDITOR, command)
        self.assertEqual(self.runs.read_text().splitlines(), ["fail.py"])
        c.step(STOP, RECEIPT, missing=["Enter Review"])
        self.r.ask(ASK, ANSWER, ANSWER)
        self.assertEqual(len(self.requests), 1)
        sent = "\n".join(users(self.requests[0]["messages"]))
        for part in [command, "exit code: 7", "out-mark", "err-mark"]:
            self.assertIn(part, sent)
        self.assertEqual(self.runs.read_text().splitlines(), ["fail.py"])

    def test_selected_output_remains_literal(self):
        c = self.start()
        text = "/help @private.txt"
        (self.project / "private.txt").write_text("not-chosen")
        self.script("quote.py", f"print({text!r})")
        self.execute("python -u quote.py", RECEIPT, text, local=True)
        c.step(OUTPUT, "User command #1", LOCAL, text)
        c.step(ENTER, text, missing=["User command #1", "Alt+I"])
        self.r.ask("", "收到原文。", "收到原文。")
        self.assertEqual(users(self.requests[0]["messages"]), [text])
        self.assertNotIn("not-chosen", json.dumps(self.requests))

    def test_long_output(self):
        c = self.start()
        command = "python -u long.py"
        self.script("long.py", "for i in range(1200): print(f'CHECK-{i:04}-done')")
        self.execute(command, "exit 0", "CHECK-1199-done")
        c.step(OUTPUT, "User command #1", "CHECK-0000-done")
        c.step(reading.END, "CHECK-1199-done")
        c.step(ESC, RECEIPT)
        self.r.ask(ASK, ANSWER, ANSWER)
        sent = "\n".join(users(self.requests[-1]["messages"]))
        self.assertIn("truncated", sent)
        self.assertGreater(sent.count("CHECK-"), 1)
        self.assertLess(sent.count("CHECK-"), 600)

    def test_interrupt(self):
        c = self.start()
        self.script(
            "wait.py", "print('live-output')\ntime.sleep(20)\nprint('must-not-appear')"
        )
        self.execute("python -u wait.py", "Running", "Ctrl+C Stop", "live-output")
        c.step(STOP, RECEIPT, "Interrupted by user", missing=["Ctrl+C Stop"])
        c.step(
            OUTPUT,
            "User command #1",
            "live-output",
            missing=["must-not-appear", "exit 0"],
        )
        c.step(ESC, RECEIPT)
        self.execute(COMMAND, "You ran #2", "exit 0", RESULT)
        c.step(OUTPUT, "User command #2", RESULT, missing=["live-output"])
        c.click("Older", "User command #1", "live-output", missing=[RESULT])
        c.step(reading.RIGHT, "User command #2", RESULT, missing=["live-output"])
        self.assertEqual(self.runs.read_text().splitlines(), ["wait.py", "verify.py"])

    def test_literal(self):
        c = self.start()
        raw = "!" + COMMAND
        literal = "Enter sends to model"
        c.step(paste(raw), raw, literal, missing=[EDITOR, CONFIRM])
        c.step(F9, "restore draft", missing=[EDITOR])
        c.step(F9, raw, literal, missing=[EDITOR])
        self.r.ask("", "!" + COMMAND + " 模型原文", "模型原文")
        self.assertEqual(users(self.requests[0]["messages"]), [raw])
        c.step(
            UP,
            "restore draft",
            literal,
            missing=[EDITOR, CONFIRM],
            predicate=lambda frame: raw in frame.splitlines()[-1],
        )
        c.step(ESC, missing=["restore draft"])
        self.edit(COMMAND)
        c.step(
            ESC,
            raw,
            literal,
            missing=["Enter Review"],
            predicate=lambda f: raw in f.splitlines()[-1],
        )
        self.r.ask("", "普通文字。", "普通文字。")
        self.assertEqual(users(self.requests[1]["messages"]), [raw, raw])
        self.assertFalse(self.runs.exists())

    def test_no_implicit_approval(self):
        c = self.start()
        self.execute(COMMAND, RECEIPT, "exit 0")
        self.r.tools(tool("run_command", command=COMMAND))
        self.server.script.append(("模型命令已拒绝。", "finish"))
        c.step("再次检查。" + ENTER, "y Allow once", "n Deny", COMMAND)
        c.step("n", "模型命令已拒绝。", missing=["■"])
        self.assertEqual(len(self.requests), 2)
        self.assertEqual(self.runs.read_text().splitlines(), ["verify.py"])

    def test_confirmation_paste(self):
        c = self.start(SMALL)
        c.step("!", EDITOR, NEXT, "Enter Review")
        c.step(paste(COMMAND + "\n" + COMMAND), "Paste one command", missing=[COMMAND])
        # These words are inert script arguments and never get executed.
        command = COMMAND + ' "sudo git push --force"'
        risk = "Force push can overwrite commits."
        c.step(paste(command), EDITOR, command, risk)
        c.step(ENTER, CONFIRM, risk, command, "y Run once")
        c.step(paste("y") + ENTER, CONFIRM, risk, "y Run once")
        c.step(STOP, "deepseek-chat", missing=[CONFIRM, command])
        self.assertFalse(self.runs.exists())
        self.assertEqual(self.requests, [])

    def test_switch_project(self):
        c = self.start()
        other = self.project / "sub"
        self.script("verify.py", "print('subproject-marker')", directory=other)
        self.execute(COMMAND, RECEIPT, RESULT)
        self.server.script.append(("新目录就绪。", "finish"))
        c.step(dashboard.F11, dashboard.PANEL)
        self.d.create("other", "当前目录？", directory=other)
        c.wait("新目录就绪。", missing=[RESULT, RECEIPT])
        self.assertNotIn(RESULT, json.dumps(self.requests))
        self.edit(COMMAND, directory=other)
        self.review(COMMAND)
        c.step("y", "subproject-marker", "exit 0", missing=[RESULT])
        self.r.ask(ASK, "子目录结果。", "子目录结果。")
        self.assertIn("subproject-marker", json.dumps(self.requests[-1]))
        self.assertNotIn(RESULT, json.dumps(self.requests[-1]))
        c.step(dashboard.PREV, RESULT, missing=["subproject-marker"])
        self.r.ask(ASK, ANSWER, ANSWER)
        self.assertIn(RESULT, json.dumps(self.requests[-1]))
        self.assertNotIn("subproject-marker", json.dumps(self.requests[-1]))
        for folder in [self.project, other]:
            self.assertEqual(
                (folder / "runs.log").read_text().splitlines(), ["verify.py"]
            )

    def test_stop_only_active_project(self):
        c = self.start()
        other = self.project / "sub"
        self.script("verify.py", "print('another-project')", directory=other)
        self.script("wait.py", "print('original-running')\ntime.sleep(20)")
        self.server.script.append(("新目录就绪。", "finish"))
        c.step(dashboard.F11, dashboard.PANEL)
        self.d.create("other", "当前目录？", directory=other)
        c.wait("新目录就绪。", missing=["■"])
        c.step(dashboard.PREV, "reading")
        self.execute("python -u wait.py", "original-running", "Ctrl+C Stop")
        c.step(
            dashboard.NEXT, "新目录就绪。", "1 running", missing=["original-running"]
        )
        self.edit(COMMAND, directory=other)
        self.review(COMMAND)
        c.step("y", "another-project", "exit 0", missing=["original-running"])
        c.step(
            dashboard.PREV,
            "original-running",
            "Ctrl+C Stop",
            missing=["another-project"],
        )
        c.click("Stop", "Interrupted by user", "original-running")
        c.step(
            dashboard.NEXT,
            "another-project",
            "exit 0",
            "0 running",
            missing=["Interrupted by user", "original-running"],
        )
        self.assertEqual(len(self.requests), 1)


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
