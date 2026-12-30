"""Issue #32. Exercise Kazi's running composer against controlled loopback HTTP.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/steering.py
"""

import io
import json
import sys
import unittest

import dashboard
import reading
from permissions import PROMPT, cmd, paste, write
from recovery import assistants, tool, users
from terminal import ENTER, ESC
from turns import LARGE, SMALL, line

MODE, WITHDRAW = ESC + "m", ESC + "u"
ASK, COPY, CLOSE, ADD = (ESC + key for key in "bcxa")
QUEUE, FRONT = ESC + "[1;3A", ESC + "[21~"
MOVE_UP, MOVE_DOWN, DELETE = ESC + "[1;2A", ESC + "[1;2B", ESC + "[3~"
TASK = "检查同步超时配置。"
STEER = "只查超时，先不要改重试次数。"
NEXT = "补充同步失败的测试。"
ANSWER, DONE = "已确认超时是十五秒。", "测试已补齐。"
REPLACE, REPLACED = "停下，改查日志。", "已改查日志。"
BTW, EXPLAIN = "重试和超时有什么区别？", "超时限制等待，重试再次发起请求。"
PRIORITY = "先核对线上配置。"
MULTI = "列出同步相关文件。\n不要删除原始记录。"
LONG = (
    "检查各阶段的用时。\n"
    + "\n".join(f"第{i}项，重点确认网络状态、同步时长和退出码。" for i in range(24))
    + "\n完整粘贴的尾行。"
)
DRAFT = "保留草稿"
PENDING, DELIVERED = "Steer pending", "Steer delivered"
MISSING = "Not delivered"
READ = "Read sync.txt"


class Gateway(dashboard.Gateway):
    """Use the concurrent SSE fixture for tasks and plain completions for /btw."""

    def do_POST(self):
        raw = self.rfile.read(int(self.headers["Content-Length"]))
        body = json.loads(raw)
        if body.get("stream"):
            self.rfile = io.BytesIO(raw)
            return super().do_POST()
        prompt = users(body["messages"])[-1]
        self.server.posts.append(body)
        if not self.server.responses[prompt]:
            return self.data(400, {"error": {"message": "Unexpected side question"}})
        response = self.server.responses[prompt].popleft()
        response.body = body
        response.started.set()
        if response.release.wait(60):
            result = response.result
            message = {
                "role": "assistant",
                **(result if isinstance(result, dict) else {"content": result}),
            }
            try:
                self.data(
                    200, {"choices": [{"message": message, "finish_reason": "stop"}]}
                )
            except OSError:
                # The popup may have timed out or closed while the answer was held.
                pass


class Steering(unittest.TestCase):
    def setUp(self):
        d = dashboard.Dashboard()
        self.addCleanup(d.doCleanups)
        d.setUp()
        self.r, self.project, self.cfg = d.r, d.project, d.cfg
        self.start, self.expect, self.received = d.start, d.expect, d.received
        self.posts = d.server.posts
        d.server.RequestHandlerClass = Gateway
        (self.project / "sync.txt").write_text("timeout = 15", encoding="utf8")

    def prompts(self, *expected):
        self.assertEqual([users(p["messages"]) for p in self.posts], list(expected))

    def main_history(self, *expected):
        self.assertEqual(users(self.r.saved()["messages"]), list(expected))

    def read(self):
        return self.expect(TASK, tool("read_file", path="sync.txt"), hold=True)

    def check_steer(self, messages):
        self.assertEqual(
            [m["role"] for m in messages[-4:]], ["user", "assistant", "tool", "user"]
        )
        call = messages[-3]["tool_calls"][0]
        self.assertEqual(call["function"]["name"], "read_file")
        self.assertEqual(messages[-2]["tool_call_id"], call["id"])
        self.assertEqual(messages[-2]["content"], "1: timeout = 15\n")
        self.assertEqual(messages[-1], {"role": "user", "content": STEER})

    def test_delivery(self):
        chat = self.start(SMALL)
        first = self.read()
        second = self.expect(STEER, ANSWER, hold=True)
        self.expect(NEXT, DONE)
        chat.step(TASK + ENTER, "Thinking", "■")
        self.received(first)
        chat.step(STEER + MODE, "Steer", STEER)
        chat.step(ENTER, PENDING, missing=["1 waiting", DELIVERED])
        chat.step(NEXT + ENTER, "1 waiting", NEXT, PENDING)
        self.prompts([TASK])
        first.release.set()
        chat.wait(DELIVERED, STEER, READ, "1 waiting", missing=[PENDING])
        self.received(second)
        self.check_steer(second.messages)
        self.prompts([TASK], [TASK, STEER])
        second.release.set()
        chat.wait(ANSWER, DONE, missing=["1 waiting", "■"])
        self.prompts([TASK], [TASK, STEER], [TASK, STEER, NEXT])
        self.assertEqual(assistants(self.posts[-1]["messages"])[-1], ANSWER)
        self.main_history(TASK, STEER, NEXT)

    def queue(self, size):
        chat = self.start(size)
        first = self.expect(TASK, ANSWER, hold=True)
        changed, last = MULTI + "已核实。", LONG + "已编辑。"
        self.expect(changed, "清单已完成。")
        self.expect(NEXT, DONE)
        self.expect(last, "所有用时已核对。")
        initial = chat.step(TASK + ENTER, "Thinking", missing=["waiting", "Queue"])
        self.received(first)
        self.assertFalse(any(initial[5:-2]))

        def compact(count, first_line, *others, state="waiting"):
            label = f"{count} {state}"
            rows = chat.wait(label, first_line, missing=others)
            self.r.frame(size, "dark", label, rows)
            y = line(rows, label)
            self.assertIn("Queue", rows[y])
            self.assertIn(first_line, rows[y])
            self.assertEqual(line(rows, "Thinking"), 4)
            self.assertFalse(any(rows[5:y]), rows)
            self.assertNotRegex("\n".join(rows), r"(?m)^\s+[23]\. ")
            return rows

        chat.write(NEXT + ENTER)
        compact(1, NEXT)
        chat.write(paste(MULTI) + ENTER)
        compact(2, NEXT, "列出同步")
        chat.write(paste(LONG) + ENTER)
        compact(3, NEXT, "列出同步", "检查各阶段")
        chat.write(PRIORITY + FRONT)
        compact(4, PRIORITY, NEXT, "列出同步", "检查各阶段")
        chat.step(DRAFT + reading.LEFT, DRAFT, "4 waiting")
        chat.click("4 waiting", "Queue (4)", PRIORITY, NEXT, "列出同步", "检查各阶段")
        chat.step(DELETE, "Queue (3)", NEXT, missing=[PRIORITY])
        chat.step(ESC, DRAFT, "3 waiting")
        compact(3, NEXT, "列出同步", "检查各阶段")
        chat.step(QUEUE + reading.DOWN * 2 + MOVE_UP * 2, "1. 检查各阶段")
        chat.step(ESC, DRAFT, "3 waiting")
        compact(3, "检查各阶段", "完整粘贴的尾行", NEXT, "列出同步")
        chat.step(QUEUE + MOVE_DOWN * 2, "1. " + NEXT)
        chat.step(ESC, DRAFT, "3 waiting")
        chat.step(QUEUE + MOVE_DOWN, "1. 列出同步", "2. " + NEXT)
        chat.step(ESC, "3 waiting", DRAFT)
        compact(3, "列出同步", NEXT)
        chat.step(QUEUE + ENTER, "Edit message", "列出同步", "不要删除")
        chat.step("已核实。" + ENTER, "Queue (3)")
        chat.step(reading.DOWN * 2 + ENTER, "Edit message", "完整粘贴的尾行")
        chat.step("已编辑。" + ENTER, "Queue (3)")
        chat.step("p", "Paused")
        chat.step(ESC, DRAFT, "3 paused")
        compact(3, "列出同步", NEXT, state="paused")
        chat.step("！", "保留草！稿")
        first.release.set()
        chat.wait(ANSWER, "3 paused", "保留草！稿", missing=["■"])
        self.prompts([TASK])
        chat.step(
            QUEUE + "p",
            "所有用时已核对。",
            "保留草！稿",
            missing=["waiting", "■"],
            timeout=15,
        )
        order = [TASK, changed, NEXT, last]
        self.prompts(*(order[:i] for i in range(1, 5)))
        self.main_history(*order)

    def test_queue_small(self):
        self.queue(SMALL)

    def test_queue_large(self):
        self.queue(LARGE)

    def test_failed_queue(self):
        chat = self.start()
        first = self.expect(TASK, ANSWER, hold=True)
        self.expect(NEXT, None)
        self.expect(NEXT, DONE)
        self.expect(MULTI, "末项成功。")
        chat.step(TASK + ENTER, "Thinking")
        chat.step(NEXT + ENTER, "1 waiting")
        chat.step(paste(MULTI) + ENTER, "2 waiting")
        first.release.set()
        chat.wait("Queue paused", NEXT, "/retry queue", "HTTP 400", missing=["■"])
        self.prompts([TASK], [TASK, NEXT])
        chat.step(
            "/retry queue" + ENTER, "末项成功。", DONE, missing=["■", "Queue paused"]
        )
        self.prompts([TASK], [TASK, NEXT], [TASK, NEXT], [TASK, NEXT, MULTI])
        self.main_history(TASK, NEXT, MULTI)

    def test_withdraw_and_finish(self):
        chat = self.start(SMALL)
        first = self.expect(TASK, ANSWER, hold=True)
        chat.step(TASK + ENTER, "Thinking")
        chat.step(STEER + MODE + ENTER, PENDING)
        chat.step(WITHDRAW, STEER, missing=[PENDING, DELIVERED])
        chat.step(MODE + ENTER, PENDING)
        first.release.set()
        chat.wait(ANSWER, MISSING, missing=[PENDING, DELIVERED, "■"])
        chat.step(WITHDRAW, STEER, missing=[MISSING])
        self.prompts([TASK])
        self.main_history(TASK)

    def test_turn_ended(self):
        chat = self.start(SMALL)
        first = self.expect(TASK, ANSWER, hold=True)
        chat.step(TASK + ENTER, "Thinking")
        chat.step(STEER + MODE, "Steer", STEER)
        first.release.set()
        chat.wait(ANSWER, STEER, missing=["■"])
        chat.step(ENTER, "Turn ended", "not delivered", STEER, missing=[DELIVERED])
        self.prompts([TASK])
        self.main_history(TASK)
        self.expect(STEER, DONE)
        chat.step(ENTER, DONE, missing=["■"])
        self.prompts([TASK], [TASK, STEER])

    def test_stale_interrupt_does_not_stop_the_next_task(self):
        chat = self.start(SMALL)
        first = self.expect(TASK, ANSWER, hold=True)
        second = self.expect(NEXT, DONE, hold=True)
        chat.step(TASK + ENTER, "Thinking")
        chat.step(NEXT + ENTER, "1 waiting")
        chat.step(STEER + MODE * 2, "Stop & send", STEER)
        first.release.set()
        self.received(second)
        chat.wait(ANSWER, "Turn ended", "■", STEER)
        chat.step(ENTER, "not delivered", STEER, "■", missing=[PENDING])
        second.release.set()
        chat.wait(DONE, STEER, missing=["■", "Task cancelled"])
        self.prompts([TASK], [TASK, NEXT])
        self.main_history(TASK, NEXT)

    def test_queue_anchor(self):
        self.r.seed(10)
        chat = self.start(SMALL, resume=True)
        first = self.expect(TASK, ANSWER, hold=True)
        self.expect(NEXT, DONE)
        chat.step(TASK + ENTER, "Thinking")
        anchor = "Anchor004 complete"
        before = chat.step(reading.FIND + "Anchor004" + ENTER, anchor, "Latest")
        chat.step(NEXT + ENTER, anchor, "1 waiting")
        chat.step(DRAFT + reading.LEFT, anchor, DRAFT)
        chat.step(QUEUE + "p", "Paused", NEXT)
        paused = chat.step(ESC, anchor, DRAFT, "1 paused")
        self.assertEqual(line(paused, anchor), line(before, anchor))
        first.release.set()
        chat.wait(anchor, "1 paused", DRAFT, missing=["■"])
        chat.step("！", "保留草！稿", anchor)
        chat.step(
            QUEUE + "p",
            anchor,
            "保留草！稿",
            missing=["1 paused", "■"],
            predicate=lambda _: len(self.posts) == 2,
        )
        chat.click(" new", DONE, "保留草！稿")

    def test_approval(self):
        chat = self.start()
        self.expect(TASK, cmd("call marker.cmd"))
        (self.project / "marker.cmd").write_text("@echo off\necho ran>>runs.txt\n")
        second = self.expect(STEER, ANSWER)
        chat.step(TASK + ENTER, PROMPT, "marker.cmd")
        chat.step(MODE, "Steer")
        chat.step(STEER + ENTER, DELIVERED, ANSWER, missing=[PROMPT, "■"])
        self.prompts([TASK], [TASK, STEER])
        self.assertIn("not started", second.messages[-2]["content"].lower())
        self.assertFalse((self.project / "runs.txt").exists())

    def test_unstarted_write(self):
        chat = self.start()
        first = self.expect(TASK, write("sync.txt", "retry = 5"), hold=True)
        second = self.expect(STEER, ANSWER)
        chat.step(TASK + ENTER, "Thinking")
        chat.step(STEER + MODE + ENTER, PENDING)
        first.release.set()
        chat.wait(DELIVERED, ANSWER, missing=["■"])
        self.assertIn("not started", second.messages[-2]["content"].lower())
        self.assertEqual((self.project / "sync.txt").read_text(), "timeout = 15")
        self.prompts([TASK], [TASK, STEER])

    def start_command(self):
        self.cfg.write_text(
            self.cfg.read_text(encoding="utf8").replace(
                "allow_commands = []", 'allow_commands = ["call hold.cmd"]'
            ),
            encoding="utf8",
        )
        (self.project / "hold.cmd").write_text(
            f'@echo off\n"{sys.executable}" -S hold.py\n'
        )
        (self.project / "hold.py").write_text(
            "from pathlib import Path\nimport time\n"
            "with open('runs.txt', 'a') as f: f.write('started\\n')\n"
            "for i in range(600):\n"
            "    if Path('release').exists(): break\n"
            "    time.sleep(0.05)\n"
            "print('COMMAND-COMPLETED')\n"
        )
        self.marker = self.project / "runs.txt"
        self.release = self.project / "release"
        self.addCleanup(self.release.touch)
        self.expect(TASK, cmd("call hold.cmd"))
        chat = self.start()
        chat.step(
            TASK + ENTER, "hold.cmd", "■", predicate=lambda _: self.marker.exists()
        )
        return chat

    def test_running_command(self):
        chat = self.start_command()
        second = self.expect(STEER, ANSWER)
        chat.step(STEER, "Alt+M", "Queue")
        chat.click("Alt+M", "Steer", STEER)
        chat.click("Steer", PENDING, "■", missing=[DELIVERED])
        self.prompts([TASK])
        self.release.touch()
        chat.wait(ANSWER, DELIVERED, missing=["■"])
        self.assertIn("COMMAND-COMPLETED", second.messages[-2]["content"])
        self.prompts([TASK], [TASK, STEER])
        self.assertEqual(self.marker.read_text().splitlines(), ["started"])

    def test_unknown_effect(self):
        chat = self.start_command()
        chat.step(REPLACE + MODE * 2, "Stop & send", REPLACE)
        chat.step(ENTER, "result unknown", MISSING, missing=["■"])
        chat.step(WITHDRAW, REPLACE, missing=[MISSING])
        self.assertEqual(self.marker.read_text().splitlines(), ["started"])
        self.prompts([TASK])

    def test_interrupt(self):
        chat = self.start(SMALL)
        late = self.expect(TASK, "STALE-REPLY", hold=True)
        replacement = self.expect(REPLACE, REPLACED, hold=True)
        chat.step(TASK + ENTER, "Thinking")
        self.received(late)
        chat.step(REPLACE, "Alt+M", "Queue")
        chat.click("Alt+M", "Steer")
        chat.click("Alt+M", "Stop & send")
        chat.click(
            "Stop & send",
            REPLACE,
            "■",
            predicate=lambda _: replacement.started.is_set(),
        )
        late.release.set()
        replacement.release.set()
        chat.wait(REPLACED, missing=["■", "STALE-REPLY"])
        self.assertEqual(len(self.posts), 2)
        self.assertEqual(users(replacement.messages).count(REPLACE), 1)
        self.assertNotIn("STALE-REPLY", json.dumps(self.r.saved()))

    def test_btw(self):
        chat = self.start(SMALL)
        earlier = "之前的问题"
        self.expect(earlier, "之前的回答")
        chat.step(earlier + ENTER, "之前的回答", missing=["■"])
        first = self.expect(TASK, ANSWER, hold=True)
        side = self.expect(BTW, EXPLAIN, hold=True)
        self.expect(NEXT, DONE)
        chat.step(TASK + ENTER, "Thinking")
        self.received(first)
        chat.step("/btw " + BTW + ENTER, "Asking", "Thinking", "■")
        self.received(side)
        self.assertFalse(side.body.get("tools"))
        self.assertEqual(users(side.messages), [earlier, TASK, BTW])
        self.assertEqual(assistants(side.messages), ["之前的回答"])
        chat.step(DRAFT + reading.LEFT, DRAFT, "Asking")
        side.release.set()
        chat.wait("BTW", EXPLAIN, DRAFT, "Thinking", missing=["Asking", "waiting"])
        self.assertEqual(self.r.copy(COPY), EXPLAIN)
        chat.step(CLOSE, DRAFT, "Thinking", missing=[EXPLAIN, "BTW"])
        chat.step("！", "保留草！稿")
        chat.step("\x05" + reading.CLEAR + NEXT + ENTER, "1 waiting", NEXT)
        first.release.set()
        chat.wait(ANSWER, DONE, missing=["■"])
        self.main_history(earlier, TASK, NEXT)
        self.assertEqual(users(self.posts[-1]["messages"]), [earlier, TASK, NEXT])
        for data in (self.posts[-1], self.r.saved()):
            for text in (BTW, EXPLAIN):
                self.assertNotIn(text, json.dumps(data, ensure_ascii=False))

    def test_btw_add(self):
        chat = self.start()
        first = self.expect(TASK, ANSWER, hold=True)
        self.expect(BTW, EXPLAIN)
        added = f"BTW question:\n{BTW}\n\nBTW answer:\n{EXPLAIN}"
        self.expect(added, "已纳入说明。")
        chat.step(TASK + ENTER, "Thinking")
        chat.step(BTW + MODE * 3, "BTW", "Alt+M")
        chat.step(ENTER, "Add", EXPLAIN, "■")
        rows = chat.click(
            "Add", "1 waiting", "BTW question", "BTW answer", missing=["Alt+X", "Alt+A"]
        )
        self.assertEqual(line(rows, "1 waiting"), line(rows, "BTW answer"))
        self.assertEqual(len(self.posts), 2)
        first.release.set()
        chat.wait(ANSWER, "已纳入说明。", missing=["■"])
        self.prompts([TASK], [TASK, BTW], [TASK, added])
        self.main_history(TASK, added)

    def test_btw_close(self):
        chat = self.start()
        first = self.expect(TASK, ANSWER, hold=True)
        late = self.expect(BTW, "STALE-SIDE", hold=True)
        again = self.expect("另一个问题", EXPLAIN, hold=True)
        chat.step(TASK + ENTER, "Thinking")
        chat.step(DRAFT + reading.LEFT + ASK, DRAFT, "BTW")
        chat.step(BTW + ENTER, "Asking", "■")
        self.received(late)
        chat.click("Close", DRAFT, "Thinking", missing=["Asking"])
        chat.step(ASK + "另一个问题" + ENTER, "Asking")
        self.received(again)
        late.release.set()
        first.release.set()
        chat.wait(ANSWER, DRAFT, "Asking", missing=["■", "STALE-SIDE"])
        again.release.set()
        chat.wait(ANSWER, EXPLAIN, DRAFT, missing=["STALE-SIDE"])
        chat.step(CLOSE + "！", "保留草！稿", missing=[EXPLAIN])
        self.main_history(TASK)

    def test_btw_timeout(self):
        chat = self.start()
        first = self.expect(TASK, ANSWER, hold=True)
        late = self.expect(BTW, "STALE-SIDE", hold=True)
        chat.step(TASK + ENTER, "Thinking")
        chat.step("/btw " + BTW + ENTER, "Asking")
        self.received(late)
        chat.step(DRAFT + reading.LEFT, DRAFT)
        chat.wait("Timed out", "Thinking", "■", DRAFT, timeout=38)
        late.release.set()
        chat.step(CLOSE + "！", "保留草！稿", missing=["STALE-SIDE", "Timed out"])
        first.release.set()
        chat.wait(ANSWER, missing=["■", "STALE-SIDE"])
        self.main_history(TASK)

    def test_btw_rejects_tools(self):
        chat = self.start()
        self.expect(BTW, write("sync.txt", "modified"))
        chat.step("/btw " + BTW + ENTER, "Tool use unavailable", "Nothing was executed")
        self.assertEqual((self.project / "sync.txt").read_text(), "timeout = 15")
        self.prompts([BTW])

    def test_sessions(self):
        with self.cfg.open("a", encoding="utf8") as f:
            f.write('\n[ui]\nbusy_enter = "steer"\n')
        chat = self.start()
        first = self.read()
        second = self.expect(STEER, ANSWER)
        self.expect(NEXT, DONE)
        late = self.expect("另一会话", "STALE-SESSION", hold=True)
        chat.step(TASK + ENTER, "Thinking")
        chat.step(STEER, "Alt+M", "Steer")
        chat.step(ENTER, PENDING)
        chat.step(NEXT + MODE * 3 + ENTER, NEXT, "1 waiting", PENDING)
        chat.step(DRAFT, DRAFT)
        chat.step(dashboard.NEW, "deepseek-chat", missing=[PENDING, DRAFT, "1 waiting"])
        chat.step("另一会话" + ENTER, "Thinking")
        self.received(late)
        chat.step("\x03", "Task cancelled", missing=[DRAFT, PENDING])
        chat.step(dashboard.PREV, DRAFT, NEXT, PENDING, "1 waiting")
        late.release.set()
        first.release.set()
        chat.wait(ANSWER, DONE, DRAFT, missing=["■", "STALE-SESSION", "Task cancelled"])
        self.check_steer(second.messages)
        self.prompts([TASK], ["另一会话"], [TASK, STEER], [TASK, STEER, NEXT])
        self.main_history(TASK, STEER, NEXT)


if __name__ == "__main__":
    unittest.main(verbosity=2)
