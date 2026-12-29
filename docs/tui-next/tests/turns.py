"""Issue #26. Check role colors and turn geometry in a private Windows ConPTY.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/turns.py
Pass --record or --compare for screens with measured cell coordinates.
"""

import sys
import unittest
from pathlib import Path
from typing import NamedTuple

import reading
from permissions import paste
from terminal import ENTER, ESC
from wcwidth import wcswidth

SMALL, LARGE = (80, 24), (120, 34)
LOG = """这段日志是什么意思？

> Sync failed
retry_count=3
last_error=timeout"""
DIAGNOSIS = "同步失败，已重试三次。"
SHORT = [
    ("备份完成了吗？", "已完成。"),
    ("数据有变化吗？", "新增两条记录。"),
    ("还需要同步吗？", "需要。"),
    ("同步成功了吗？", "没有，连接超时。"),
]
HEADINGS = "### 3. 检查备份\n\n验证完整性。\n\n### 5. 验证恢复后的内容\n\n核对记录。"
FOLLOWUP = "第三点呢？"
LONG = (
    LOG
    + "\n\n  保留缩进\n    **原始日志**\n# build\n> retry\n\ntrace_id=7391\n  finished"
)
WRAPPED = reading.QUESTION + "\n\n> printed as text\n    value = **35**\nend-of-log"
SNAPSHOTS = Path(__file__).with_suffix("")


class Palette(NamedTuple):
    base: str
    panel: str
    selected: str
    text: str
    sub: str
    focus: str


# Match the Base, Panel, Selected, Text, Sub and Focus roles in ui/tokens.rs.
COLORS = {
    "dark": Palette("101214", "181b1e", "2a3426", "eff2f1", "c3cace", "c0f876"),
    "light": Palette("fafbf8", "f0f2ef", "d9eac6", "151c1b", "37423d", "31620e"),
    "nord": Palette("242b38", "2c3443", "324559", "f2f6ff", "d2deec", "94e8fc"),
    "solarized": Palette("fdf6e3", "f4ecd6", "e4dfc6", "002b36", "284b54", "005d72"),
    "mono": Palette(*["default"] * 6),
}


def line(rows, token):
    return next(i for i, row in enumerate(rows) if token in row)


class Turns(unittest.TestCase):
    def setUp(self):
        self.r = reading.Reading()
        self.addCleanup(self.r.doCleanups)
        self.r.setUp()

    def start(self, size=LARGE, theme="dark"):
        self.theme = theme
        self.palette = COLORS[theme]
        self.mark = ">" if theme == "mono" else "›"
        with (self.r.home / "config.toml").open("a", encoding="utf8") as cfg:
            cfg.write(f'\n[ui]\ntheme = "{theme}"\n')
        self.chat = self.r.start(size, truecolor=True)
        return self.chat

    def check_history(self, *prompts, tool_rounds=0):
        self.assertEqual(len(self.r.server.posts), len(prompts) + tool_rounds)
        for data in (self.r.server.posts[-1], self.r.saved()["messages"]):
            self.assertEqual(
                [m["content"] for m in data if m["role"] == "user"], list(prompts)
            )

    def surface(self, y, bg, *, sidebar=0, reverse=False):
        """Assert every cell, including wide glyph continuations and blank columns."""
        right = self.chat.screen.columns - 3 - sidebar
        row = self.chat.screen.buffer[y]
        self.assertEqual({row[x].bg for x in range(3, right)}, {bg}, y)
        self.assertEqual({row[x].reverse for x in range(3, right)}, {reverse}, y)
        for x in (2, right):
            self.assertEqual(row[x].bg, self.palette.base, (x, y))

    def prompt(self, rows, text):
        p = self.palette
        y = line(rows, text.splitlines()[0])
        for offset, source in enumerate(text.splitlines()):
            prefix = ("   " + self.mark + " ") if not offset else " " * 5
            self.assertEqual(rows[y + offset], (prefix + source).rstrip())
            self.surface(y + offset, p.panel)
            if source:
                ink = self.chat.screen.buffer[y + offset][5]
                self.assertEqual(ink.fg, p.text)
                self.assertFalse(ink.bold)
        self.assertEqual(self.chat.screen.buffer[y][3].fg, p.sub)
        self.surface(y - 1, p.base)
        self.surface(y + len(text.splitlines()), p.base)
        return y

    def reply(self, rows, text, *, heading=False, background=None):
        y = line(rows, text)
        self.surface(y, background or self.palette.base)
        self.assertEqual(rows[y], " " * 5 + text)
        char = self.chat.screen.buffer[y][5]
        self.assertEqual(char.fg, self.palette.focus if heading else self.palette.text)
        self.assertEqual(char.bold, heading)
        return y

    def capture(self, rows, label, y, answer, heading=None):
        size = (self.chat.screen.columns, self.chat.screen.lines)
        text = self.r.frame(size, self.theme, label, rows)
        buf = self.chat.screen.buffer
        fields = [("marker", 3, y), ("user", 5, y), ("answer", 5, answer)]
        if heading is not None:
            fields.append(("h3", 5, heading))
        text += (
            "Cells (1-based column,row)  "
            + "  ".join(
                f"{name}({x + 1},{i + 1}) {buf[i][x].fg}/{buf[i][x].bg}"
                + (" bold" if buf[i][x].bold else "")
                for name, x, i in fields
            )
            + "\n"
        )
        if self.theme != "mono":
            for i in range(2, size[1] - 3):
                panel = [
                    x + 1 for x in range(size[0]) if buf[i][x].bg == self.palette.panel
                ]
                if panel:
                    self.assertEqual(panel, list(range(4, size[0] - 2)))
                    text += f"Panel row {i + 1}  columns {panel[0]}-{panel[-1]}\n"
        return text

    def snapshot(self, name, text):
        path = SNAPSHOTS / f"{name}.txt"
        if reading.RECORD:
            path.parent.mkdir(exist_ok=True)
            path.write_text(text, newline="\n", encoding="utf8")
        if reading.COMPARE:
            self.assertEqual(text, path.read_text(encoding="utf8"))

    def replay(self, theme):
        chat = self.start(SMALL, theme)
        frames = {}
        for q, a in SHORT:
            self.r.ask(q, a, a)
        for size in (SMALL, LARGE):
            rows = self.r.resize(size, SHORT[-1][1])
            for q, a in SHORT:
                first = self.prompt(rows, q)
                last = self.reply(rows, a)
                self.assertEqual(last - first, 2)
            frames[size] = self.capture(rows, "Four turns", first, last)
        self.r.ask("如何恢复？", HEADINGS, "核对记录。")
        self.r.ask(FOLLOWUP, "保留原始文件。", "保留原始文件。")
        self.r.ask(paste(LOG), DIAGNOSIS, DIAGNOSIS)
        for size in (LARGE, SMALL):
            rows = self.r.resize(size, FOLLOWUP, DIAGNOSIS)
            self.prompt(rows, FOLLOWUP)
            h = self.reply(rows, "5. 验证恢复后的内容", heading=True)
            q = self.prompt(rows, LOG)
            a = self.reply(rows, DIAGNOSIS)
            self.assertEqual(a - q, 6)
            frames[size] += self.capture(rows, "Headings and pasted log", q, a, h)
            self.snapshot(f"{size[0]}x{size[1]}-{theme}", frames[size])
        self.check_history(*(q for q, _ in SHORT), "如何恢复？", FOLLOWUP, LOG)
        chat.step(ESC, "i edit")
        selected = chat.step("[", FOLLOWUP, "i edit")
        self.surface(
            line(selected, FOLLOWUP), self.palette.selected, reverse=theme == "mono"
        )
        chat.step(ESC, missing=["i edit"])
        self.prompt(chat.rows(), FOLLOWUP)

    def test_dark(self):
        self.replay("dark")

    def test_light(self):
        self.replay("light")

    def test_nord(self):
        self.replay("nord")

    def test_solarized(self):
        self.replay("solarized")

    def test_mono(self):
        self.replay("mono")

    def test_long(self):
        chat = self.start()
        count = f"{len(LONG.splitlines())} lines"

        def capture(rows, label, selected=False):
            top = line(rows, LOG.splitlines()[0])
            bottom = line(rows, count)
            background = self.palette.selected if selected else self.palette.panel
            for i in range(top, bottom + 1):
                self.surface(i, background)
            self.surface(bottom + 1, self.palette.base)
            self.reply(rows, DIAGNOSIS, background="191d1a" if selected else None)
            return self.r.frame(LARGE, "dark", label, rows) + (
                f"Background {chat.screen.buffer[top][3].bg}  rows {top + 1}-{bottom + 1}"
                f"  columns 4-{LARGE[0] - 3}\n"
            )

        first = self.r.ask(paste(LONG), DIAGNOSIS, DIAGNOSIS, count, "Expand")
        frames = capture(first, "Folded")
        self.assertNotIn("trace_id", "\n".join(first))
        expanded = chat.click("Expand", count, "Collapse", "trace_id=7391")
        frames += capture(expanded, "Expanded")
        y = line(expanded, LOG.splitlines()[0])
        for i, source in enumerate(LONG.splitlines()):
            self.assertEqual(expanded[y + i][5:], source)
        chat.click("Collapse", "Expand", missing=["trace_id=7391"])
        chat.step(ESC, "i edit")
        selected = chat.step("g" + ENTER, "Collapse", "trace_id=7391")
        frames += capture(selected, "Selected", selected=True)
        self.assertEqual(self.r.copy("y"), LONG)
        chat.step("e", "Question", "trace_id=7391")
        self.assertEqual(self.r.copy(), LONG)
        chat.step(ESC, "Collapse")
        chat.step(ENTER, "Expand", missing=["trace_id=7391"])
        self.assertEqual(self.r.copy("y"), LONG)
        chat.step(ESC, missing=["i edit"])
        chat.step(reading.FIND + "trace_id", "Find trace_id")
        hit = chat.step(
            ENTER, "trace_id=7391", "Collapse", missing=["Find trace_id", "Copied"]
        )
        y = line(hit, "trace_id")
        for x in range(3, LARGE[0] - 3):
            bg = self.palette.selected if 5 <= x < 13 else self.palette.panel
            self.assertEqual(chat.screen.buffer[y][x].bg, bg)
        frames += self.r.frame(LARGE, "dark", "Search hit", hit)
        frames += (
            f"Background {chat.screen.buffer[y][5].bg}  row {y + 1}  columns 6-13\n"
        )
        self.snapshot("long-120x34", frames)
        self.check_history(LONG)
        chat.close()
        self.chat = self.r.start(LARGE, resume=True, truecolor=True)
        self.chat.wait(DIAGNOSIS, count)
        self.check_history(LONG)

    def test_stream(self):
        chat = self.start((160, 40))
        self.r.submit_edit()
        self.r.server.script.append((("首段。", "\n\n已完成。"), "split"))
        chat.step(paste(WRAPPED) + ENTER, "首段。", "■")

        def verify(rows, rail=0):
            first = line(rows, "我们准备")
            last = line(rows, "end-of-log")
            for y in range(first, last + 1):
                self.surface(y, self.palette.panel, sidebar=rail)
            self.surface(last + 1, self.palette.base, sidebar=rail)
            self.surface(line(rows, "首段。"), self.palette.base, sidebar=rail)
            end = self.chat.screen.columns - 3 - rail
            for y in range(first, last + 1):
                self.assertTrue(wcswidth(rows[y]) <= self.chat.screen.columns)
            text = "".join(
                "".join(
                    self.chat.screen.buffer[y][x].data for x in range(5, end)
                ).rstrip()
                for y in range(first, last + 1)
            )
            self.assertEqual(text, WRAPPED.replace("\n", ""))

        verify(chat.rows())
        verify(chat.step(reading.SIDEBAR, "Workspace", "■"), 39)
        verify(self.r.resize((120, 40), "Workspace", "■"), 33)
        verify(self.r.resize((80, 40), "首段。", "■", missing=["Workspace"]))
        verify(self.r.resize((160, 40), "Workspace", "■"), 39)
        verify(chat.step(reading.SIDEBAR, "首段。", "■", missing=["Workspace"]))
        self.r.server.gate.set()
        verify(chat.wait("已完成。", missing=["■"]))
        self.check_history("更新数组", WRAPPED, tool_rounds=1)


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
