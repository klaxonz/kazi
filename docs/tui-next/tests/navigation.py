"""Issue #27. Real ConPTY turn navigation, sticky headers, folding and live output.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/navigation.py
Pass --record or --compare for full-screen fixtures.
"""

import re
import sys
import unittest
from pathlib import Path

import reading
from permissions import PROMPT as APPROVAL
from permissions import cmd, paste, write
from recovery import tool
from terminal import ENTER, ESC
from turns import COLORS, DIAGNOSIS, FOLLOWUP, LARGE, LOG, LONG, SHORT, SMALL, line
from wcwidth import wcswidth

import tools

PROMPT = "整理一下同步异常的处理方案。请分别说明断网、重复请求和数据冲突该怎么处理，尤其要说明哪些操作会修改用户已经保存的本地内容。"
SECTIONS = [
    "断网时保存",
    "恢复连接",
    "重复请求",
    "数据冲突",
    "验证恢复后的内容",
    "本地更新",
]
ANSWER = (
    "\n\n".join(
        f"### {i}. {title}\n\n"
        + "\n".join(
            f"- 步骤{i}-{j}：保留本地副本，记录冲突原因。" for j in range(1, 10)
        )
        for i, title in enumerate(SECTIONS, 1)
    )
    + "\n\n处理方案完毕。"
)
LAST = "请保留冲突记录。"

ANCHOR = "步骤4-2"
FIRST = PROMPT.split("。")[0]
BACK = "Back to question"
COUNT = "Turn 5/7"
SOURCE = [q for q, _ in SHORT] + [PROMPT, FOLLOWUP, LOG]
CACHE = "检查缓存"
ERROR = "MISSING-DEPENDENCY"


def at(chat, rows, token):
    y = line(rows, token)
    x = wcswidth(rows[y].split(token, 1)[0])
    return chat.screen.buffer[y][x]


def body(rows):
    # Exclude the scroll thumb (the document height changes when new messages arrive).
    return [row.rstrip(" │┃|") for row in rows[2:-3]]


class Navigation(unittest.TestCase):
    def setUp(self):
        self.fixture = tools.Tools()
        self.addCleanup(self.fixture.doCleanups)
        self.fixture.setUp()
        self.r = self.fixture.r
        self.server = self.fixture.server

    def start(self, size=LARGE, theme="dark", allow=()):
        self.theme = theme
        self.size = size
        with self.fixture.cfg.open("a", encoding="utf8") as cfg:
            cfg.write(f'\n[ui]\ntheme = "{theme}"\n')
        self.chat = self.fixture.start(size, allow=allow, truecolor=True)
        return self.chat

    def capture(self, name, rows):
        self.fixture.frames.append(self.r.frame(self.size, self.theme, name, rows))

    def sticky(self, rows):
        title = rows[0]
        self.assertIn("Turn 5", title)
        self.assertIn(FIRST, title)
        self.assertIn(BACK, title)
        self.assertFalse(any(BACK in row or FIRST in row for row in rows[1:]))
        self.assertEqual(sum(1 for r in rows if ANCHOR in r), 1)
        colors = COLORS[self.theme]
        for token, fg in [
            ("Turn 5", colors.sub),
            (FIRST, colors.sub),
            (BACK, colors.focus),
        ]:
            char = at(self.chat, rows, token)
            self.assertEqual((char.fg, char.bg), (fg, colors.base))
        hit = at(self.chat, rows, ANCHOR)
        self.assertEqual(hit.bg, colors.selected)
        self.assertEqual(hit.reverse, self.theme == "mono")

    def locate(self):
        return self.chat.step(
            reading.FIND + reading.CLEAR + ANCHOR + ENTER, ANCHOR, BACK, "Latest"
        )

    def seven(self):
        for q, a in SHORT:
            self.r.ask(q, a, a)
        # Real file changes enable the workspace and add a tool round and receipt.
        self.r.tools(write("plan.txt", "backup\n"))
        self.r.ask(PROMPT, ANSWER, "处理方案完毕。", timeout=12)
        self.r.ask(FOLLOWUP, LAST, LAST)
        return self.r.ask(paste(LOG), DIAGNOSIS, DIAGNOSIS)

    def intact(self):
        self.assertEqual(len(self.server.posts), 8)
        for messages in [self.server.posts[-1], self.r.saved()["messages"]]:
            users = [m["content"] for m in messages if m["role"] == "user"]
            self.assertEqual(users, SOURCE)
            self.assertEqual([m.get("content") for m in messages].count(ANSWER), 1)

    def replay(self, size, theme="dark"):
        chat = self.start(size, theme)
        latest = self.seven()
        self.assertIn("处理方案完毕。", "\n".join(latest))
        self.assertEqual("\n".join(latest).count("plan.txt"), 1)
        self.assertNotIn(BACK, latest[0])
        self.capture("Mixed turns", latest)
        pinned = self.locate()
        self.sticky(pinned)
        self.capture("Single turn", pinned)
        prompt = chat.click(BACK, FIRST, "断网时保存", missing=[BACK, "plan.txt"])
        self.assertNotIn(FIRST, prompt[0])
        self.assertIn("F1", prompt[0])
        self.assertIn(COUNT, prompt[-3])
        selected = at(chat, prompt, FIRST)
        self.assertEqual(selected.bg, COLORS[theme].selected)
        self.assertEqual(selected.reverse, theme == "mono")
        if theme == "dark":
            self.assertEqual(at(chat, prompt, "断网时保存").bg, "191d1a")
            self.assertEqual(at(chat, prompt, "步骤1-1").bg, "191d1a")
        self.capture("Back to question", prompt)
        chat.step(ESC, missing=[COUNT])
        self.locate()
        browsing = chat.step(ESC, COUNT, BACK, ANCHOR)
        self.assertEqual(body(browsing), body(pinned))
        self.assertTrue(at(chat, browsing, ANCHOR).underscore)
        self.capture("Browse", browsing)
        back = chat.step("p", COUNT, FIRST, missing=[BACK])
        self.assertIn("F1", back[0])
        folded = chat.step("z", COUNT, "Expand", FOLLOWUP, missing=["plan.txt", BACK])
        self.capture("Folded", folded)
        chat.click("Expand", COUNT, FIRST, "断网时保存", missing=["Expand"])
        chat.step("a", COUNT, "断网时保存")
        chat.step("e", "Answer", "断网时保存")
        self.assertEqual(self.r.copy(), ANSWER)
        chat.step(ESC, COUNT, "断网时保存")
        chat.step("]", "Turn 6/7", FOLLOWUP)
        chat.step("]", "Turn 7/7", DIAGNOSIS)
        self.intact()
        self.fixture.snapshot(
            f"{size[0]}x{size[1]}-{theme}", folder=Path(__file__).with_suffix("")
        )

    def test_80(self):
        self.replay(SMALL)

    def test_120(self):
        self.replay(LARGE)

    def test_mono(self):
        self.replay(SMALL, "mono")

    def test_narrow(self):
        chat = self.start(SMALL)
        self.r.ask(PROMPT, ANSWER, "处理方案完毕。")
        chat.resize(28, 20)
        chat.write("\x0c")
        rows = chat.wait("Turn 1", "Alt+P Back")
        self.assertLessEqual(wcswidth(rows[0]), 28)
        chat.click("Back", "整理一下", missing=["Alt+P Back"])
        self.assertEqual(len(self.server.posts), 1)

    def test_navigation(self):
        chat = self.start(SMALL)
        self.seven()
        chat.step(ESC, "Turn 7/7")
        for key, numbers in [("[", range(6, 0, -1)), ("]", range(2, 8))]:
            for number in numbers:
                q = SOURCE[number - 1].split("。")[0].split("\n")[0]
                rows = chat.step(key, f"Turn {number}/7", q)
                self.assertEqual(at(chat, rows, q).bg, COLORS["dark"].selected)
        chat.step("[", "Turn 6/7", FOLLOWUP)
        chat.step("[", COUNT, FIRST)
        chat.step("j", COUNT, "plan.txt")
        chat.step("a", COUNT, "断网时保存")
        chat.step("e", "Answer", "断网时保存")
        chat.step(ESC, COUNT)
        chat.step(ESC, missing=[COUNT])
        self.locate()
        for size in [LARGE, (160, 38)]:
            chat.resize(*size)
            chat.write("\x0c")
            rows = chat.wait(ANCHOR, BACK)
            self.sticky(rows)
        chat.step(reading.SIDEBAR, "Workspace", ANCHOR, BACK)
        chat.step(reading.SIDEBAR, ANCHOR, BACK, missing=["Workspace"])
        chat.step(ESC + "p", FIRST, "断网时保存", missing=[BACK, "plan.txt"])
        chat.click("Latest", DIAGNOSIS, missing=[BACK])
        self.intact()

    def test_failure(self):
        chat = self.start(allow=["call broken.cmd"])
        (self.r.project / "broken.cmd").write_text(
            "@echo off\necho error: MISSING-DEPENDENCY 1>&2\nexit /b 7\n"
        )
        for n in range(6):
            (self.r.project / f"memo{n}.txt").write_text(f"field-{n}")
        self.r.tools(*(tool("read_file", path=f"memo{n}.txt") for n in range(6)))
        self.r.tools(cmd("call broken.cmd"))
        self.r.ask(CACHE, "验证没有通过。", "验证没有通过", ERROR, timeout=18)
        self.r.ask("还有其他说明吗？", "请复核配置。", "请复核配置")
        chat.click("Read 6 files", "memo4.txt")
        original = self.r.saved()["messages"]
        chat.step(ESC, "Turn 2/2")
        chat.step("[", "Turn 1/2", CACHE)
        folded = chat.step(
            "z", "Expand", "1 failed", CACHE, missing=[ERROR, "memo4.txt"]
        )
        self.assertTrue(
            any(CACHE in r and "failed" in r and "Expand" in r for r in folded)
        )
        chat.step(ENTER, "memo4.txt", ERROR, "Turn 1/2", "View output")
        chat.step("z", "Expand", "1 failed", missing=[ERROR])
        chat.step(ESC, missing=["Turn 1/2"])
        chat.step(reading.FIND + ERROR, "Find " + ERROR)
        chat.step(reading.DETAIL, ERROR, "match")
        chat.step(ESC, "Find " + ERROR)
        chat.step(ENTER, ERROR, "memo4.txt", missing=["Find " + ERROR, "Expand"])
        self.assertEqual(self.r.saved()["messages"], original)
        chat.step(ESC, "Turn 1/2")
        chat.step("z", "Expand", missing=[ERROR])
        chat.step(ESC, missing=["Turn 1/2"])
        self.r.ask("继续检查", "保留了记录。", "保留了记录")
        self.assertEqual(self.r.saved()["messages"][: len(original)], original)
        self.assertEqual(len(self.server.posts), 5)
        tools_sent = [
            m["content"] for m in self.server.posts[-1] if m["role"] == "tool"
        ]
        self.assertEqual(len(tools_sent), 7)
        self.assertIn(ERROR, tools_sent[-1])

    def test_incomplete(self):
        chat = self.start()
        self.server.script.append(("未完成的检查", "hold"))
        chat.step("中断任务" + ENTER, "未完成的检查", "■")
        chat.step("\x03", "Task cancelled", missing=["■"])
        self.r.ask("再问一项", "下个答复。", "下个答复")
        chat.step(ESC, "Turn 2/2")
        chat.step("[", "Turn 1/2")
        chat.step("z", "incomplete", "Expand", missing=["未完成的检查"])
        chat.step("a", "未完成的检查", "Turn 1/2")
        self.assertEqual(len(self.server.posts), 2)

    def test_long_prompt(self):
        chat = self.start()
        self.r.ask(paste(LONG), DIAGNOSIS, DIAGNOSIS, "13 lines")
        self.r.ask(FOLLOWUP, LAST, LAST)
        chat.click("Expand", "trace_id=7391", "Collapse")
        chat.step(ESC, "Turn 2/2")
        chat.step("[", "Turn 1/2", "trace_id=7391")
        chat.step(
            "z",
            "Expand",
            "Turn 1/2",
            LAST,
            missing=["13 lines", "trace_id=7391", DIAGNOSIS],
        )
        chat.step("z", "Turn 1/2", "13 lines", "Collapse", "trace_id=7391", DIAGNOSIS)
        self.assertEqual(self.r.copy("y"), LONG)
        self.assertEqual(len(self.server.posts), 2)

    def test_live(self):
        chat = self.start(SMALL)
        self.seven()
        # Gate the real subprocess and the next SSE response independently.
        self.r.tools(cmd(tools.STREAM))
        self.server.script.append((("模型继续处理。", "\n\n末条答复。"), "split"))
        chat.step("运行检查" + ENTER, APPROVAL, "Ctrl+C")
        chat.step("z", APPROVAL, "Ctrl+C")
        chat.step("y", "TEST-STAGE-0", "■", timeout=15)
        initial = self.locate()
        baseline = body(initial)
        self.server.advance[0].set()
        self.assertTrue(self.server.started[1].wait(15))
        current = chat.wait(ANCHOR, BACK, "■", " new")
        self.assertEqual(body(current), baseline)
        self.server.advance[1].set()
        chat.wait(
            ANCHOR,
            " new",
            "■",
            predicate=lambda _: len(self.server.posts) == 10,
            timeout=15,
        )
        self.server.gate.set()
        current = chat.wait(ANCHOR, BACK, " new", missing=["■", "末条答复"])
        self.assertEqual(body(current), baseline)
        unread = re.search(r"\d+ new", "\n".join(current))[0]
        chat.click(unread, "末条答复。", "模型继续处理。", missing=[BACK, unread])
        chat.step("/last" + ENTER, "TEST-STAGE-0", "TEST-STAGE-1", "VERIFIED-BUILD")
        self.assertEqual(
            self.r.copy().splitlines(),
            ["TEST-STAGE-0", "TEST-STAGE-1", "VERIFIED-BUILD"],
        )
        self.assertEqual(len(self.server.posts), 10)


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
