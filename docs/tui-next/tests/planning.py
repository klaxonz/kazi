"""Issue #33. Real Windows ConPTY and controlled, local model replies.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/planning.py
Use --record to capture the full screens or --compare to replay them.
"""

import sys
import unittest
from pathlib import Path

import dashboard
import reading
import waiting
from permissions import F2, PROMPT, REVIEW, cmd, write
from recovery import assistants, tool, users
from terminal import ENTER, ESC
from thinking_modes import Requests
from turns import LARGE, SMALL

LEFT, RANGE = ESC + "[D", ESC + "[1;2B"
TASK = "请制定修改同步超时的计划。"
ONE = "超时后希望如何处理？"
TWO = "需要哪些提醒？"
THREE = "超时值设为多少？"
AUTO, MANUAL, FAIL = "自动重试", "提示用户手动重试", "直接报错"
WHY = "避免重复请求。"
CONDITION = "只在有网络时显示重试按钮"
ALERT, LOG, MAIL = "界面提示", "写入日志", "邮件提醒"
TIMEOUT = "三十秒"
DRAFT = "保留草稿"
CHECK, CHANGE, TEST = "检查配置", "修改超时和重试次数", "运行测试"
INSERT, REVISED = "核对网络状态", "修改超时，重试次数不变"
V1 = [CHECK, CHANGE, TEST]
V2 = [CHECK, INSERT, REVISED]
COMMENT = "只改超时，重试次数保持不变"
FEEDBACK = "补上联网检查"
REVIEW_TITLE = "Plan review"
PROPOSED = "已准备初版方案。"
UPDATED = "方案已更新。"
FINISHED = "本次执行结束。"
FIRST = "Question 1/3"
FINAL = "Review answers"


def question():
    return tool(
        "ask_user",
        questions=[
            {
                "type": "single",
                "question": ONE,
                "options": [
                    {"label": AUTO},
                    {"label": MANUAL, "recommended": True, "reason": WHY},
                    {"label": FAIL},
                ],
            },
            {
                "type": "multiple",
                "question": TWO,
                "options": [{"label": name} for name in (ALERT, LOG, MAIL)],
            },
            {"type": "text", "question": THREE},
        ],
    )


def plan(steps, statuses=None):
    statuses = statuses or ["pending"] * len(steps)
    return tool(
        "todo_write",
        todos=[
            {"content": text, "status": status}
            for text, status in zip(steps, statuses, strict=True)
        ],
    )


class Planning(unittest.TestCase):
    def setUp(self):
        fixture = waiting.Waiting()
        self.addCleanup(fixture.doCleanups)
        fixture.setUp()
        self.r, self.delayed = fixture.r, fixture.delayed
        self.r.server.RequestHandlerClass = Requests
        self.posts = self.r.server.requests = []
        self.script = self.r.server.script
        self.serial = 0
        self.mouse = False
        self.frames = []

    def start(self, size=LARGE, mode="edit", resume=False):
        self.size = size
        if mode != "edit":
            cfg = self.r.home / "config.toml"
            cfg.write_text(
                cfg.read_text(encoding="utf8").replace(
                    'permission_mode = "edit"', f'permission_mode = "{mode}"'
                ),
                encoding="utf8",
            )
        self.chat = self.r.start(size, resume=resume)
        return self.chat

    def reply(self, *items):
        for item in items:
            if isinstance(item, dict):
                self.serial += 1
                item["tool_calls"][0]["id"] = f"step-{self.serial}"
            self.script.append((item, "finish"))

    def action(self, key, label, *expected, **options):
        if self.mouse:
            return self.chat.click(label, *expected, **options)
        return self.chat.step(key, *expected, **options)

    def frame(self, label, rows):
        self.frames.append(self.r.frame(self.size, "dark", label, rows))

    def output(self, index):
        messages = self.posts[index]["messages"]
        self.assertEqual(messages[-1]["role"], "tool")
        self.assertEqual(
            messages[-1]["tool_call_id"], messages[-2]["tool_calls"][0]["id"]
        )
        return messages[-1]["content"]

    def answer(self):
        chat = self.chat
        self.frame("Single", chat.wait(FIRST, ONE, AUTO, MANUAL, FAIL))
        count = len(self.posts)
        self.action("1", AUTO, ONE)
        self.action(ENTER, "Next", "Question 2/3", TWO, ALERT, LOG, MAIL)
        self.action("1", ALERT, TWO)
        self.action("2", LOG, TWO)
        self.action(LEFT, "Back", FIRST, ONE)
        self.action("2", MANUAL, ONE, WHY)
        self.action("c", "Conditions", "Conditions")
        chat.step(CONDITION + ENTER, CONDITION)
        self.frame("Multiple", self.action(ENTER, "Next", "Question 2/3", TWO))
        self.action(ENTER, "Next", "Question 3/3", THREE)
        self.frame("Text", chat.step(TIMEOUT, TIMEOUT))
        review = self.action(
            ENTER, "Review", FINAL, MANUAL, ALERT, LOG, TIMEOUT, CONDITION
        )
        self.frame("Check responses", review)
        self.assertEqual(len(self.posts), count)
        self.action("y", "Submit", missing=[FINAL])
        chat.wait(predicate=lambda _: len(self.posts) > count)
        answer = self.output(count)
        for phrase in (
            ONE,
            TWO,
            THREE,
            MANUAL,
            ALERT,
            LOG,
            TIMEOUT,
            CONDITION,
            AUTO,
            FAIL,
            MAIL,
            WHY,
        ):
            self.assertIn(phrase, answer)
        selections = "\n".join(row for row in answer.splitlines() if "Answer" in row)
        for choice in (MANUAL, ALERT, LOG, TIMEOUT):
            self.assertIn(choice, selections)
        self.assertNotIn(AUTO, selections)
        self.assertNotIn(MAIL, selections)
        return answer

    def test_question_session(self):
        chat = self.start(SMALL)
        chat.step(dashboard.F11, "Dashboard")
        chat.step("n", "New task", "Title")
        chat.step("\tstandby" + ENTER, "standby", missing=["New task"])
        chat.step(dashboard.PREV, "reading")
        [release] = self.delayed(question())
        self.reply("已保存选择。")
        chat.step(TASK + ENTER, "Thinking")
        chat.step(DRAFT + ESC + "[D", DRAFT)
        release.set()
        chat.wait(FIRST, ONE, MANUAL)
        chat.step("2" + ENTER, TWO, "Question 2/3")
        chat.step(dashboard.NEXT, "standby", missing=[ONE, TWO, DRAFT])
        chat.step(dashboard.F11, "Dashboard", "1 Waiting", "Question · " + TWO)
        chat.step(ESC, "standby", missing=["Dashboard"])
        chat.step(dashboard.PREV, "Question 2/3", TWO)
        chat.step(LEFT, FIRST)
        answer = self.answer()
        chat.wait("已保存选择。", DRAFT, missing=["■"])
        chat.step("！", "保留草！稿")
        self.assertEqual(len(self.posts), 2)
        self.assertEqual(users(self.posts[1]["messages"]), [TASK])
        self.assertEqual(self.r.saved()["messages"][-2]["content"], answer)

    def test_cancel(self):
        chat = self.start()
        self.reply(question(), "没有选定处理方式。")
        chat.step(TASK + ENTER, FIRST, MANUAL)
        chat.step("2", MANUAL)
        chat.step(ESC, "没有选定处理方式。", missing=["■"])
        self.assertEqual(len(self.posts), 2)
        result = self.output(1)
        self.assertIn("No answer was submitted", result)
        for option in (MANUAL, AUTO, FAIL):
            self.assertNotIn(option, result)
        plain = f"{ONE}\n\n1. {AUTO}\n2. {MANUAL}\n3. {FAIL}"
        self.r.ask("以文字列出", plain, AUTO, MANUAL, FAIL)
        self.assertEqual(assistants(self.r.saved()["messages"])[-1], plain)
        self.assertNotIn(FIRST, "\n".join(chat.rows()))

    def revise(self, size, mouse):
        self.mouse = mouse
        chat = self.start(size)
        chat.step("/plan on" + ENTER, "Plan")
        self.reply(question(), plan(V1), PROPOSED)
        chat.step(TASK + ENTER, FIRST, ONE)
        self.assertIn(
            "ask_user", {t["function"]["name"] for t in self.posts[0]["tools"]}
        )
        answer = self.answer()
        first = chat.wait(REVIEW_TITLE, "v1", *V1, MANUAL, CONDITION, TIMEOUT)
        self.frame("Original", first)
        self.assertEqual(len(self.posts), 3)
        self.action("2", CHANGE, CHANGE)
        self.action("c", "Comment", "v1 step 2")
        chat.step(COMMENT + ENTER, COMMENT)
        self.action("g", "g Feedback", "Feedback · v1")
        chat.step(FEEDBACK + ENTER, FEEDBACK)
        chat.step(ESC, PROPOSED, "Plan", missing=[REVIEW_TITLE])
        self.assertEqual(len(self.posts), 3)
        self.frame(
            "Reopened with comments",
            chat.step("/plan" + ENTER, REVIEW_TITLE, "v1", COMMENT, FEEDBACK),
        )
        self.reply(plan(V2), UPDATED)
        self.action("r", "Revise", "Request revision", "v1")
        self.assertEqual(len(self.posts), 3)
        self.action(ENTER, "Confirm", REVIEW_TITLE, "v2")
        revised = chat.wait(
            "Added  " + INSERT,
            "Changed  " + REVISED,
            "Removed  v1 step 3 · " + TEST,
            "v1 step 2 · " + CHANGE,
            "Previous feedback",
            "v1 step 2 · " + COMMENT,
            MANUAL,
            CONDITION,
        )
        self.frame("Revision", revised)
        self.assertEqual(len(self.posts), 5)
        turns = users(self.posts[3]["messages"])
        self.assertEqual(len(turns), 2)
        self.assertTrue(turns[-1].startswith("Revise plan v1"), turns[-1])
        for text in (MANUAL, CONDITION, "v1 step 2", COMMENT, FEEDBACK, CHANGE):
            self.assertIn(text, turns[-1])
        self.assertNotIn("v1 step 3 · " + COMMENT, turns[-1])
        chat.step("[", "Historical version", "v1", *V1, COMMENT)
        chat.step("a", "Historical version", missing=["Confirm"])
        self.assertEqual(len(self.posts), 5)
        chat.step("]", "v2", INSERT, REVISED)
        self.action("a", "Approve", "Approve & start", "v2", "Confirm")
        chat.step(ESC, REVIEW_TITLE, "v2", missing=["Confirm"])
        chat.step(ESC, UPDATED, missing=[REVIEW_TITLE])
        self.assertEqual(len(self.posts), 5)
        chat.close()
        self.assertIn(answer, [m.get("content") for m in self.r.saved()["messages"]])
        chat = self.start(size, resume=True)
        chat.step("/last 3" + ENTER, "ask_user", ONE, CONDITION)
        self.assertEqual(self.r.copy(), answer)
        chat.step(ESC, UPDATED, missing=["tool output"])
        chat.step("/plan" + ENTER, REVIEW_TITLE, "v2", INSERT, REVISED)
        chat.step("[", "Historical version", COMMENT, FEEDBACK)
        chat.step("]", "v2", INSERT, REVISED)
        self.reply(plan(V2, ["completed", "in_progress", "pending"]), FINISHED)
        self.frame(
            "Approval after restart",
            self.action("a", "Approve", "Approve & start · v2", "Confirm"),
        )
        self.action(ENTER, "Confirm", FINISHED, missing=["■"])
        self.assertEqual(len(self.posts), 7)
        accepted = users(self.posts[5]["messages"])[-1]
        self.assertTrue(accepted.startswith("Approved plan v2"), accepted)
        self.assertIn(INSERT, accepted)
        self.assertIn(REVISED, accepted)
        self.assertIn(MANUAL, accepted)
        self.assertIn(CONDITION, accepted)
        self.assertNotIn(CHANGE, accepted)
        chat.close()
        chat = self.start(size, resume=True)
        self.frame("Progress", chat.step("/todos" + ENTER, "1 of 3 complete", *V2))
        self.assertEqual(len(self.posts), 7)
        self.r.snapshot(f"{size[0]}x{size[1]}-dark", [*self.frames, "=== End ===\n"])

    def test_keyboard(self):
        self.revise(SMALL, False)

    def test_mouse(self):
        self.revise(LARGE, True)

    def test_range(self):
        chat = self.start()
        chat.step("/plan on" + ENTER, "Plan")
        self.reply(plan(V1), PROPOSED)
        chat.step(TASK + ENTER, REVIEW_TITLE, *V1)
        chat.step("1" + RANGE + "c", "v1 steps 1-2")
        chat.step(COMMENT + ENTER, COMMENT, "v1 steps 1-2")
        chat.step("r", "Request revision", "v1")
        chat.step(ESC, REVIEW_TITLE, missing=["Confirm"])
        chat.step(ESC, PROPOSED, missing=[REVIEW_TITLE])
        self.assertEqual(len(self.posts), 2)
        chat.step("/plan" + ENTER, "v1 steps 1-2", COMMENT)
        self.reply(plan(V2), UPDATED)
        chat.step("r" + ENTER, REVIEW_TITLE, "v2")
        revised = users(self.posts[2]["messages"])[-1]
        self.assertEqual(revised.count(COMMENT), 1)
        self.assertIn("v1 steps 1-2 · " + COMMENT, revised)

    def test_restore_without_auto_grant(self):
        chat = self.start()
        chat.step("/yolo on" + ENTER, "Auto-approve")
        chat.step("/plan on" + ENTER, "Plan")
        self.reply(plan(V1), PROPOSED)
        chat.step(TASK + ENTER, REVIEW_TITLE, *V1)
        chat.step(ESC, PROPOSED, missing=[REVIEW_TITLE])
        chat.close()
        chat = self.start(mode="read-only", resume=True)
        chat.step("/plan" + ENTER, REVIEW_TITLE, *V1)
        self.reply(write("blocked.txt", "never write"), FINISHED)
        chat.step("a" + ENTER, FINISHED, "Read-only", missing=["■", REVIEW])
        self.assertIn("read-only", self.output(3).lower())
        self.assertFalse((self.r.project / "blocked.txt").exists())

    def permissions(self, mode):
        chat = self.start(mode=mode)
        if mode == "yolo":
            chat.step("/yolo on" + ENTER, "Auto-approve")
        marker, count = self.r.project / "settings.txt", self.r.project / "runs.txt"
        (self.r.project / "check.cmd").write_text("@echo off\necho checked>>runs.txt\n")
        command = "call check.cmd"
        chat.step("/plan on" + ENTER, "Plan")
        self.reply(write(marker.name, "too early"), cmd(command), plan(V1), PROPOSED)
        chat.step(TASK + ENTER, REVIEW_TITLE, *V1, missing=[PROMPT, REVIEW])
        self.assertEqual(len(self.posts), 4)
        for i in (1, 2):
            self.assertIn("plan", self.output(i).lower())
        self.assertFalse(marker.exists() or count.exists())
        chat.step("a", "Confirm")
        chat.step(ESC, REVIEW_TITLE, missing=["Confirm"])
        self.assertEqual(len(self.posts), 4)
        self.reply(cmd(command), write(marker.name, "approved"), FINISHED)
        chat.step("a", "Confirm")
        chat.write(ENTER)
        if mode == "review":
            chat.wait(PROMPT, command)
            self.assertFalse(marker.exists() or count.exists())
            chat.step("n", REVIEW, marker.name, "approved", "F2")
            self.assertFalse(marker.exists() or count.exists())
            chat.step(F2, "review 1")
            chat.step(ENTER, "Confirm changes")
            chat.write("y")
        chat.wait(FINISHED, missing=[PROMPT, REVIEW, "■"])
        self.assertEqual(len(self.posts), 7)
        self.assertTrue(
            users(self.posts[4]["messages"])[-1].startswith("Approved plan v1")
        )
        if mode == "read-only":
            for i in (5, 6):
                self.assertIn("read-only", self.output(i).lower())
            self.assertFalse(marker.exists())
        else:
            self.assertEqual(marker.read_text(), "approved")
        if mode == "yolo":
            self.assertEqual(count.read_text().splitlines(), ["checked"])
        else:
            self.assertFalse(count.exists())

    def test_read_only(self):
        self.permissions("read-only")

    def test_review(self):
        self.permissions("review")

    def test_yolo(self):
        self.permissions("yolo")


if __name__ == "__main__":
    reading.SNAPSHOTS = Path(__file__).with_suffix("")
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
