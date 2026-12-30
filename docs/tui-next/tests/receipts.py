"""Issue #38. Private Windows ConPTY, real files, commands and local model.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/receipts.py
Use --record or --compare for the whole 80x24 and 120x34 screens.
"""

import json
import re
import sys
import time
import unittest
from pathlib import Path

import planning
import reading
from dashboard import NEW, PREV
from permissions import PROMPT, REVIEW, cmd, write
from planning import plan
from recovery import tool, users
from terminal import ENTER, ESC
from turns import LARGE, SMALL

QUESTION = "把 sync.txt 的同步超时改成 30 秒。"
ANSWER = "已将同步超时从 15 秒改为 30 秒。"
FOLLOW, SHORT = "现在是多少？", "30 秒。"
VERIFY, RESULT = "运行验证。", "脚本执行结束。"
COMMAND = "python -u verify.py"
OUTPUT = "sync test passed"
FILE = "sync.txt"
OLD, UPDATED = "timeout = 15\n", "timeout = 30\n"
STEPS = ["读取配置", "修改超时"]
ACTIVE = ["in_progress", "pending"]
DONE = ["completed", "completed"]
PLAN = "2/2 done"
CYCLE = "\x0f"
RECORD, COMPARE = "--record" in sys.argv, "--compare" in sys.argv


class Receipts(unittest.TestCase):
    def setUp(self):
        self.p = planning.Planning()
        self.addCleanup(self.p.doCleanups)
        self.p.setUp()
        self.r = self.p.r
        self.posts = self.p.posts
        self.target = self.r.project / FILE
        self.target.write_text(OLD, encoding="utf8")
        self.counter = self.r.home / "executions"
        (self.r.project / "verify.py").write_text(
            "from pathlib import Path\n"
            f"with Path({str(self.counter)!r}).open('a') as f: f.write('x')\n"
            "import sys\n"
            "if '--fail' in sys.argv:\n"
            "    print('error: sync test failed')\n"
            "    sys.exit(7)\n"
            f"print({OUTPUT!r})\n",
            encoding="utf8",
        )
        self.frames = []
        self.maxDiff = None

    def start(self, size=LARGE, mode="edit", *, check=False):
        cfg = self.r.home / "config.toml"
        text = cfg.read_text(encoding="utf8").replace(
            "allow_commands = []", f'allow_commands = ["{COMMAND}"]'
        )
        if check:
            text = text.replace(
                "[agent]", '[agent]\nfeedback_command = "cmd /c exit 0"'
            )
        cfg.write_text(text, encoding="utf8")
        self.chat = self.p.start(size, mode)
        self.size = size
        return self.chat

    def capture(self, title, rows):
        frame = self.r.frame(self.size, "dark", title, rows)
        # Keep the positions, card contents and count of measured operations.
        frame = re.sub(r"[✳✴✶] Thinking…(?:  \d+s)?", "✳ Thinking…", frame)
        frame = re.sub(r"(?m)  \d+(?:\.\d+)?(?:ms|s)$", "  TIME", frame)
        self.frames.append(frame)

    def snapshot(self):
        width, height = self.size
        path = Path(__file__).with_suffix("") / f"{width}x{height}.txt"
        text = "".join(self.frames)
        if RECORD:
            path.parent.mkdir(exist_ok=True)
            path.write_text(text, encoding="utf8", newline="\n")
        if COMPARE:
            self.assertEqual(text, path.read_text(encoding="utf8"))

    def once(self, rows, pattern):
        text = "\n".join(rows)
        self.assertEqual(len(re.findall(pattern, text)), 1, text)

    def net_change(self, rows):
        self.once(rows, r"\+1\s+-1")
        self.once(rows, r"sync\.txt\s+\+1\s+-1")
        self.assertNotRegex(
            "\n".join(rows), r"Update plan|todo_write|Task #\d+ completed"
        )

    def run_change(self):
        self.p.reply(plan(STEPS, ACTIVE))
        [gate] = self.p.delayed(tool("read_file", path=FILE))
        self.p.reply(write(FILE, UPDATED), plan(STEPS, DONE), ANSWER)
        active = self.chat.step(QUESTION + ENTER, "0/2 done", STEPS[0], "■", "Thinking")
        self.assertNotIn("Update plan", "\n".join(active))
        self.capture("Working", active)
        gate.set()
        complete = self.chat.wait(
            ANSWER, PLAN, "View diff", "Details", "Undo", missing=["■"]
        )
        self.assertEqual(self.target.read_text(encoding="utf8"), UPDATED)
        self.net_change(complete)
        self.capture("Completed plan", complete)
        settled = self.chat.wait(ANSWER, "Undo", missing=[PLAN], timeout=8)
        self.net_change(settled)
        self.capture("Collapsed", settled)
        self.assertEqual(len(self.posts), 5)
        self.assertEqual(users(self.posts[-1]["messages"]), [QUESTION])
        saved = self.r.saved()["messages"]
        tools = [m["content"] for m in saved if m["role"] == "tool"]
        self.assertEqual(len(tools), 4)
        self.assertEqual(tools[0], "1. [>] 读取配置\n2. [ ] 修改超时")
        self.assertEqual(tools[1], "1: " + OLD)
        self.assertIn("wrote 13 bytes", tools[2])
        self.assertEqual(tools[3], "1. [x] 读取配置\n2. [x] 修改超时")
        self.assertEqual(saved[-1]["content"], ANSWER)
        self.assertEqual([self.p.output(n) for n in range(1, 5)], tools)
        path = self.r.session.with_suffix(".state") / "tasks.json"
        [record] = json.loads(path.read_bytes())["data"]
        self.assertEqual(
            [op["name"] for op in record["audit"]["tools"]],
            ["todo_write", "read_file", "write_file", "todo_write"],
        )
        return saved, tools

    def inspect_change(self, saved, tools):
        c = self.chat
        details = c.click("Details", "Task 1 details", "read_file", "write_file")
        self.assertEqual("\n".join(details).count("todo_write"), 2)
        for step in STEPS:
            self.assertIn("[x] " + step, "\n".join(details))
        c.step(ESC, ANSWER)
        c.click("View diff", "-timeout = 15", "+timeout = 30")
        c.step(ESC, ANSWER)
        c.step("/plan" + ENTER, "2 of 2 complete", *STEPS)
        c.step(ESC, ANSWER, missing=[PLAN])
        for n, raw in enumerate(reversed(tools), 1):
            c.step(f"/last {n}" + ENTER, f"tool output {n} of 4")
            self.assertEqual(self.r.copy(), raw)
            c.step(ESC, ANSWER)
        self.assertEqual(self.r.copy("/copy" + ENTER), ANSWER)
        c.step(CYCLE, "Tools · Detailed", "Update plan", "Write sync.txt")
        detailed = c.wait(ANSWER, "1. [x]", "2. [x]", missing=["Tools ·", "Copied"])
        self.capture("Detailed", detailed)
        c.step(ESC + reading.HOME, "Read sync.txt", "1. [>]", "timeout = 15")
        c.step(reading.END, ANSWER)
        c.step(ESC, ANSWER, missing=["i edit"])
        for mode in ["Compact", "Hidden", "Smart"]:
            rows = c.step(CYCLE, "Tools · " + mode, "View diff", "Undo", "Details")
            self.net_change(rows)
        self.assertEqual(self.r.saved()["messages"], saved)
        self.assertEqual(len(self.posts), 5)
        c.wait(ANSWER, missing=["Tools ·"])

    def command(self, rows):
        self.once(rows, "exit 0")
        text = "\n".join(rows)
        self.assertNotRegex(
            text, r"Task #\d+ completed|Check passed|Update plan|2/2 done"
        )
        for label in [COMMAND, "Auto", "Limited undo", "View output", "Details"]:
            self.assertIn(label, text)

    def reproduce(self, size):
        c = self.start(size)
        saved, tools = self.run_change()
        self.inspect_change(saved, tools)
        follow = self.r.ask(FOLLOW, SHORT, FOLLOW, "     " + SHORT)
        self.assertNotRegex(
            "\n".join(follow), r"2/2 done|Task #\d+ completed|Update plan"
        )
        self.capture("Follow-up", follow)
        self.p.reply(cmd(COMMAND))
        rows = self.r.ask(VERIFY, RESULT, RESULT, "View output")
        self.command(rows)
        self.capture("Successful command", rows)
        c.click("View output", "stdout", OUTPUT)
        self.assertEqual(self.r.copy().splitlines(), [OUTPUT])
        c.step(ESC, RESULT)
        c.click("Details", "Task 3 details", COMMAND, "exit 0")
        c.step(ESC, RESULT)
        request = self.posts[-1]["messages"]
        self.assertEqual(users(request), [QUESTION, FOLLOW, VERIFY])
        self.assertEqual(
            [m["content"] for m in request if m["role"] == "tool"][:-1], tools
        )
        self.assertEqual(
            [
                m["content"]
                for m in request
                if m["role"] == "assistant" and m.get("content")
            ],
            [ANSWER, SHORT],
        )
        self.assertIn(OUTPUT, self.p.output(7))
        history = self.r.saved()["messages"]
        self.assertEqual(history[: len(saved)], saved)
        c.close()
        c = self.r.start(size, resume=True)
        restored = c.wait(RESULT, "View output", "Details", missing=[PLAN])
        self.command(restored)
        self.capture("Resumed", restored)
        c.click("View output", OUTPUT)
        c.step(ESC, RESULT)
        c.step("/plan" + ENTER, "2 of 2 complete", *STEPS)
        c.step(ESC, RESULT, missing=[PLAN])
        self.assertEqual(self.r.saved()["messages"], history)
        self.assertEqual(self.counter.read_text(), "x")
        self.assertEqual(len(self.posts), 8)
        self.snapshot()

    def test_repro_80(self):
        self.reproduce(SMALL)

    def test_repro_120(self):
        self.reproduce(LARGE)

    def test_undo_and_history(self):
        c = self.start(SMALL)
        self.run_change()
        c.close()
        c = self.r.start(SMALL, resume=True)
        rows = c.wait(ANSWER, "Details", "View diff", missing=[PLAN])
        self.net_change(rows)
        c.click("View diff", "-timeout = 15", "+timeout = 30")
        c.step(ESC, ANSWER)
        self.assertIn("View only", "\n".join(rows))
        self.assertNotIn("Undo", "\n".join(rows))
        self.assertEqual(len(self.posts), 5)

    def undo(self, c, label):
        c.click("Undo", "y restore this task's files", FILE)
        c.step("y", "y confirm", "-timeout = 30", "+timeout = 15")
        self.assertEqual(self.target.read_text(encoding="utf8"), UPDATED)
        c.step("y", "Task #1 changes", missing=["y confirm", "y restore"])
        c.step(ESC, label)
        self.assertEqual(self.target.read_text(encoding="utf8"), OLD)

    def test_net_change(self):
        c = self.start(SMALL)
        self.p.reply(write(FILE, "timeout = 20\n"), write(FILE, UPDATED))
        rows = self.r.ask(QUESTION, ANSWER, "View diff", "Details", "Undo")
        self.net_change(rows)
        self.assertEqual(self.target.read_text(encoding="utf8"), UPDATED)
        c.click("View diff", "-timeout = 15", "+timeout = 30", missing=["timeout = 20"])
        c.step(ESC, ANSWER)
        self.undo(c, "1 file reverted")
        self.assertEqual(len(self.posts), 3)

    def test_multiple_files(self):
        c = self.start()
        self.r.tools(write(FILE, UPDATED), write("more.txt", "extra\n"))
        rows = self.r.ask(
            "更新两份文件。", "更新完毕。", "2 files changed", "View diff"
        )
        self.once(rows, r"\+2\s+-1")
        c.click("View diff", FILE, "more.txt", "extra", "timeout = 30")
        c.step(ESC, "2 files changed")
        self.undo(c, "2 files reverted")
        self.assertFalse((self.r.project / "more.txt").exists())

    def test_command_modes(self):
        c = self.start(SMALL)
        self.p.reply(cmd(COMMAND))
        self.command(self.r.ask(VERIFY, RESULT, "View output"))
        c.step(CYCLE, "Tools · Detailed", OUTPUT, "exit 0", "Limited undo")
        for mode in ["Compact", "Hidden", "Smart"]:
            rows = c.step(CYCLE, "Tools · " + mode, "View output", missing=[OUTPUT])
            self.command(rows)
        c.click("View output", OUTPUT)
        self.assertEqual(self.r.copy().splitlines(), [OUTPUT])
        self.assertEqual(self.counter.read_text(), "x")
        self.assertEqual(len(self.posts), 2)

    def test_partial_write(self):
        c = self.start(mode="review")
        self.r.tools(write("other.txt", "skip\n"), write(FILE, UPDATED))
        self.p.reply("本次已处理。")
        c.step("处理文件。" + ENTER, REVIEW, "review 2")
        c.step(" ", "review 1")
        c.step(ENTER, "Confirm changes", "Apply", "Discard", "other.txt", FILE)
        c.step(
            "y",
            "本次已处理。",
            "Partially completed",
            "1 denied/blocked",
            "1 file changed",
            "Undo",
            "Details",
            missing=["■"],
        )
        self.assertFalse((self.r.project / "other.txt").exists())
        self.assertEqual(self.target.read_text(encoding="utf8"), UPDATED)
        denied, kept = [
            m["content"] for m in self.posts[-1]["messages"] if m["role"] == "tool"
        ]
        self.assertIn("NOT written", denied)
        self.assertIn("reviewed + written", kept)

    def test_failed_command_and_unrun_check(self):
        c = self.start(check=True)
        self.r.tools(cmd(COMMAND + " --fail"), cmd(COMMAND))
        rows = self.r.ask(
            VERIFY,
            RESULT,
            "1 command failed",
            "Check configured but not run",
            "Limited undo",
            "View output",
            "Details",
            "exit 0",
        )
        self.assertNotIn("Check passed", "\n".join(rows))
        self.assertIn("exit 7", "\n".join(rows))
        c.click("View output", "error: sync test failed", missing=[OUTPUT])
        c.step(ESC, RESULT)
        c.click("Details", "1 command failed", "Check configured but not run", "exit 7")
        self.assertEqual(self.counter.read_text(), "xx")

    def test_approval_and_retry(self):
        c = self.start()
        self.p.script.append((None, "reject"))
        c.step(VERIFY + ENTER, "HTTP 400", "/retry", missing=["■"])
        self.p.reply(cmd("call verify.cmd"), RESULT)
        (self.r.project / "verify.cmd").write_text("@echo off\necho manual-result\n")
        c.step("/retry" + ENTER, PROMPT, "call verify.cmd")
        c.step("y", RESULT, "Manual", "Limited undo", "View output", missing=["■"])
        c.click("View output", "manual-result")
        self.assertEqual(len(self.posts), 3)

    def test_scroll(self):
        c = self.start(SMALL)
        self.p.reply(plan(STEPS, DONE))
        long_answer = "  \n".join(f"第 {n:02} 行，检查阅读位置。" for n in range(1, 61))
        self.r.ask("逐行检查。", long_answer, PLAN, "第 60 行")
        up = c.step(reading.PGUP, PLAN, "Latest", missing=["第 60 行"])
        # A taller viewport may lengthen the scrollbar by one cell.
        before = [row.rstrip(" │") for row in up if "检查阅读位置" in row]
        self.assertGreater(len(before), 8)
        collapsed = c.wait("Latest", missing=[PLAN, "第 60 行"])
        after = [row.rstrip(" │") for row in collapsed if "检查阅读位置" in row]
        self.assertEqual(before[0], after[0])
        self.assertEqual(before, after[: len(before)])
        c.click("Latest", "第 60 行")
        self.assertEqual(self.r.copy("/copy" + ENTER), long_answer)
        self.assertEqual(len(self.posts), 2)

    def test_immediate_follow_up(self):
        c = self.start(SMALL)
        self.p.reply(plan(STEPS, DONE))
        self.r.ask(QUESTION, ANSWER, PLAN)
        [finish] = self.p.delayed(SHORT)
        c.step(FOLLOW + ENTER, FOLLOW, "■", missing=[PLAN], timeout=1.6)
        finish.set()
        c.wait("     " + SHORT, missing=[PLAN, "■"])
        self.assertEqual(len(self.posts), 3)

    def test_new_plan_and_switch(self):
        c = self.start(SMALL)
        self.p.reply(plan(STEPS, DONE))
        self.r.ask("执行第一份计划。", "已完成甲。", PLAN)
        self.p.reply(plan(["更新备份", "检查版本"], ACTIVE))
        [finish] = self.p.delayed("请确认版本。")
        c.step("执行第二份计划。" + ENTER, "更新备份", "0/2 done", "■", missing=[PLAN])
        c.step(NEW, "deepseek-chat", missing=["更新备份", "0/2 done", "■"])
        self.p.reply(plan(["整理报告", "检查格式"], ACTIVE))
        self.r.ask("处理报告。", "等待审阅。", "整理报告", "0/2 done")
        # Both new plans must outlive the original two-second collapse timer.
        time.sleep(2.25)
        c.wait("整理报告", "0/2 done", missing=["更新备份", PLAN])
        c.step(PREV, "更新备份", "0/2 done", "■", missing=["整理报告", PLAN])
        finish.set()
        c.wait("请确认版本。", "更新备份", "0/2 done", missing=["■"])
        self.assertEqual(len(self.posts), 6)

    def test_pin_and_restart(self):
        c = self.start(SMALL)
        self.p.reply(plan(STEPS, DONE))
        self.r.ask("完成清单。", "已处理。", PLAN)
        c.step("/plan pin" + ENTER, "Plan pinned", PLAN)
        self.r.ask(FOLLOW, SHORT, FOLLOW, PLAN)
        c.close()
        c = self.r.start(SMALL, resume=True)
        c.wait(PLAN, FOLLOW)
        c.step("/plan unpin" + ENTER, "Plan unpinned")
        c.wait(FOLLOW, missing=[PLAN])
        c.step("/plan" + ENTER, "2 of 2 complete", *STEPS)
        self.assertEqual(len(self.posts), 3)

    def test_failed_plan_stays(self):
        c = self.start(SMALL)
        self.p.reply(plan(STEPS, DONE))
        self.p.script.append((None, "reject"))
        # The last item remains open until the provider actually finishes.
        pending = "1/2 done · " + STEPS[1]
        c.step("执行任务。" + ENTER, "HTTP 400", "/retry", pending, missing=["■"])
        time.sleep(2.25)
        c.wait(pending, "/retry", "HTTP 400")
        self.assertEqual(len(self.posts), 2)


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
