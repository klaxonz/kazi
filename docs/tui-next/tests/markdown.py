"""Issue #25. Whole Windows ConPTY screens plus style samples from actual cells.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/markdown.py
Use --record or --compare for full-screen references.
"""

import re
import sys
import unittest
from pathlib import Path
from threading import Semaphore

import reading
from terminal import ENTER, ESC
from wcwidth import wcswidth

ARTICLE = """## 五、怀旧技术项目：兼容性仍然有现实价值

ReBIOS、32Silicon、NetBSD、以及 Morris 蠕虫源码找回等内容同时上榜，看似分散，其实都与**旧技术的延续、理解和保存**有关。

- **ReBIOS** 关注传统 BIOS 与现代 UEFI 系统之间的兼容；
- **32Silicon** 关注 Apple Silicon 上的旧版 32 位 Mac 应用。

> 文档、维护与质量控制工作，未必获得相称支持。

## 总结：接下来应看什么

| 线索 | 真正的问题 | 接下来应看什么 |
| --- | --- | --- |
| 本地应用 | 模型文件仅有 254 KB，运行成本如何 | 运行依赖、内存占用和实际延迟 |
| Linux man-pages | 谁为关键开源维护工作买单 | 维护者安排、资金来源、受影响范围 |

**一句话总结：** 先看 `timeout` 的实际值，再核对测试结果。

```rust
let timeout = 30;
```"""
TITLE = "五、怀旧技术项目"
SECOND = "总结：接下来应看什么"
STRONG = "旧技术的延续、理解和保存"
BODY = ARTICLE.split("\n\n")[1].replace("**", "")
TABLE = ARTICLE.split("\n\n")[5]
CODE = "let timeout = 30;"
QUESTION = "技术综述"
HEIGHT = 42
SNAPSHOTS = Path(__file__).with_suffix("")


def line(rows, text):
    return next(i for i, row in enumerate(rows) if text in row)


def cell(chat, rows, text):
    y = line(rows, text)
    x = wcswidth(rows[y].split(text, 1)[0])
    return chat.screen.buffer[y][x]


def style(c):
    flags = "".join(k for k in ("bold", "italics", "underscore") if getattr(c, k))
    return f"{c.fg}/{c.bg}" + ("+" + flags if flags else "")


def joined(text):
    return re.sub(r"\s", "", text)


class Steps:
    """The mock SSE handler waits once per fragment after the first."""

    def __init__(self):
        self.ready = Semaphore(0)

    def wait(self, timeout):
        return self.ready.acquire(timeout=timeout)

    def set(self):
        self.ready.release()


class Markdown(unittest.TestCase):
    def start(self, width, theme="dark", height=HEIGHT):
        self.r = r = reading.Reading()
        self.addCleanup(r.doCleanups)
        r.setUp()
        with (r.home / "config.toml").open("a", encoding="utf8") as cfg:
            cfg.write(
                '\n[ui]\ntheme = "' + ("dark" if theme == "ascii" else theme) + '"\n'
            )
        self.chat = r.start(
            (width, height), truecolor=True, ascii_only=theme == "ascii"
        )
        return self.chat

    def ask(self):
        return self.r.ask(QUESTION, ARTICLE, TITLE, CODE, "Open", "Copy")

    def table(self, rows, ascii_only):
        """Reassemble each physical column across line wraps, checking cell boundaries."""
        sep, head, rule = ("|", "=+=", "-+-") if ascii_only else ("│", "═╪═", "─┼─")
        top, bottom = line(rows, "线索"), line(rows, "一句话总结")
        self.assertFalse(rows[top - 1].strip())
        self.assertFalse(rows[bottom - 1].strip())
        grid = rows[top : bottom - 1]
        split = line(grid, rule)
        self.assertIn(head, grid[1])
        self.assertEqual(grid[1].count(head[1]), 2)
        self.assertEqual(grid[split].count(rule[1]), 2)
        columns = []
        for index, group in zip(
            (0, 2, 3), ([grid[0]], grid[2:split], grid[split + 1 :])
        ):
            parts = ["", "", ""]
            for row in group:
                cells = row.split(sep)
                self.assertEqual(len(cells), 3, row)
                columns.append((wcswidth(cells[0]), wcswidth(cells[1])))
                for i, content in enumerate(cells):
                    parts[i] += joined(content)
            expected = TABLE.splitlines()[index]
            self.assertEqual(parts, [joined(s) for s in expected.split("|")[1:-1]])
        self.assertEqual(len(set(columns)), 1, grid)

    def check(self, rows, width, theme):
        text = "\n".join(rows)
        ascii_only = theme in ("mono", "ascii")
        for heading in (TITLE, SECOND):
            y = line(rows, heading)
            self.assertFalse(rows[y - 1].strip(), text)
            self.assertFalse(rows[y + 1].strip(), text)
            self.assertTrue(rows[y + 2].strip(), text)
        body = rows[line(rows, TITLE) + 2 : line(rows, "ReBIOS 关注") - 1]
        self.assertEqual(joined("".join(body)), joined(BODY))
        self.assertIn(STRONG, text)
        self.assertNotIn("关。", [r.strip() for r in body])
        if width == 120:
            self.assertIn("有关。", text)
        if width == 212:
            self.assertGreater(max(map(wcswidth, body)), 105)
        self.assertEqual(line(rows, "32Silicon 关注"), line(rows, "ReBIOS 关注") + 1)
        self.table(rows, ascii_only)
        samples = {
            "heading": TITLE,
            "text": "Morris",
            "strong": STRONG,
            "bullet": "- ReBIOS" if ascii_only else "• ReBIOS",
            "quote": "文档",
            "header": "线索",
            "header-rule": "=+=" if ascii_only else "═╪═",
            "row-rule": "-+-" if ascii_only else "─┼─",
            "cell": "本地应用",
            "inline": "timeout 的",
            "syntax": CODE,
        }
        cells = {key: cell(self.chat, rows, token) for key, token in samples.items()}
        for key in ("heading", "strong", "header"):
            self.assertTrue(cells[key].bold, cells)
        self.assertFalse(cells["quote"].italics, cells)
        bar = ("|" if ascii_only else "▎") + " 文档"
        self.assertEqual(
            rows[line(rows, bar)].index(bar), rows[line(rows, TITLE)].index(TITLE)
        )
        if theme == "mono":
            self.assertEqual({c.fg for c in cells.values()}, {"default"})
        else:
            for key in ("strong", "heading", "bullet", "quote", "header", "inline"):
                self.assertNotEqual(cells[key].fg, cells["text"].fg, cells)
            self.assertNotEqual(cells["heading"].fg, cells["strong"].fg)
        return {key: style(c) for key, c in cells.items()}

    def screens(self, width, theme="dark"):
        chat = self.start(width, theme)
        size = (width, HEIGHT)
        rows = self.ask()
        styles = self.check(rows, width, theme)
        text = self.r.frame(size, theme, "Conversation", rows)
        answer = chat.step("/answer" + ENTER, "Answer", CODE)
        self.assertEqual(self.check(answer, width, theme), styles)
        text += self.r.frame(size, theme, "Reader", answer)
        text += "=== Cell styles in both views (foreground/background) ===\n"
        text += "".join(f"{key}  {value}\n" for key, value in styles.items())
        path = SNAPSHOTS / f"{width}x{HEIGHT}-{theme}.txt"
        if reading.RECORD:
            path.parent.mkdir(exist_ok=True)
            path.write_text(text, encoding="utf8", newline="\n")
        if reading.COMPARE:
            self.assertEqual(text, path.read_text(encoding="utf8"))
        self.assertEqual(self.r.copy(), ARTICLE)
        chat.step("b", "Code", "rust", CODE)
        self.assertEqual(self.r.copy(), CODE)
        chat.step(ESC, "Answer", CODE)
        chat.step("t", "Table", "线索")
        self.assertEqual(self.r.copy(), TABLE)
        chat.step(ESC, "Answer")
        chat.step(ESC, QUESTION)
        chat.click("Open", "Code", CODE)
        self.assertEqual(self.r.copy(), CODE)
        self.assertEqual(len(self.r.server.posts), 1)

    def test_80(self):
        self.screens(80)

    def test_120(self):
        self.screens(120)

    def test_212(self):
        self.screens(212)

    def test_light(self):
        self.screens(120, "light")

    def test_ascii(self):
        self.screens(120, "ascii")

    def test_mono(self):
        self.screens(120, "mono")

    def test_stream(self):
        size = (120, HEIGHT)
        chat = self.start(120)
        once = self.ask()
        palette = self.check(once, 120, "dark")
        reader = chat.step("/answer" + ENTER, "Answer", CODE)
        reference = self.r
        chat.close()
        chat = self.start(120)
        self.r.server.gate = steps = Steps()
        cuts = [
            ARTICLE.index(token) + n
            for token, n in [
                ("## 五、怀旧技术", 10),
                ("**旧技术", 1),
                ("| --- |", 4),
                ("```rust", 2),
                ("30;\n```", 6),
            ]
        ]
        chunks = [ARTICLE[a:b] for a, b in zip([0, *cuts], [*cuts, len(ARTICLE)])]
        self.r.server.script.append((chunks, "split"))
        chat.step(QUESTION + ENTER, "怀旧技术", "■")
        steps.set()
        chat.wait("Morris", "■")
        steps.set()
        early = chat.wait(SECOND, "■")
        steps.set()
        middle = chat.wait("实际值", "■")
        steps.set()
        late = chat.wait(CODE, "■")
        steps.set()
        final = chat.wait(CODE, missing=["■"])
        for rows in (early, middle, late):
            self.assertEqual(
                rows[: line(final, SECOND) + 1], final[: line(final, SECOND) + 1]
            )
        self.assertEqual(self.check(final, 120, "dark"), palette)

        def frame(session, rows):
            return session.frame(size, "dark", "compare", rows)

        self.assertEqual(frame(reference, once), frame(self.r, final))
        self.assertEqual(
            frame(reference, reader),
            frame(self.r, chat.step("/answer" + ENTER, "Answer", CODE)),
        )
        self.assertEqual(self.r.copy(), ARTICLE)

    def test_hierarchy(self):
        chat = self.start(120)
        answer = "# 技术观察\n\n\n## 今日**重点**\n\n\n### 证据\n\n结论很短。\n\n> 引用中的 *作者强调* 应保留。\n\n第一行  \n第二行"
        rows = self.r.ask("层级", answer, "第二行")
        self.assertEqual(line(rows, "今日") - line(rows, "技术观察"), 2)
        self.assertEqual(line(rows, "证据") - line(rows, "今日"), 2)
        self.assertEqual(line(rows, "第二行") - line(rows, "第一行"), 1)
        self.assertEqual(
            style(cell(chat, rows, "今日")), style(cell(chat, rows, "重点"))
        )
        self.assertFalse(cell(chat, rows, "引用中").italics)
        self.assertTrue(cell(chat, rows, "作者强调").italics)
        for view in ("conversation", "reader"):
            if view == "reader":
                rows = chat.step("/answer" + ENTER, "Answer", "第二行")
            self.assertEqual(
                style(cell(chat, rows, "今日")), style(cell(chat, rows, "证据"))
            )
            self.assertTrue(cell(chat, rows, "证据").bold)
            sub = line(rows, "证据")
            self.assertEqual(rows[sub].strip(), "证据")
            self.assertEqual(line(rows, "结论很短") - sub, 1)
            self.assertEqual(rows[sub].index("证据"), rows[sub + 1].index("结论很短"))
        self.assertEqual(self.r.copy(), answer)

    def test_indentation(self):
        chat = self.start(80)
        prose = "路径和字节在这里逐项确认，" * 4
        table = (
            "| 模块 | 次数 | 容量 |\n| --- | ---: | ---: |\n"
            "| 主模块 | 7 | 12 MB |\n| 辅助 | 1253 | 4 MB |"
        )
        code = "fn check() {\n    assert!(true);\n}"
        fence = chr(96) * 3
        answer = (
            f"- 父级正文{prose}\n  - 子级正文{prose}\n\n"
            f"{table}\n\n{fence}rust\n{code}\n{fence}"
        )
        rows = self.r.ask("验证", answer, "assert!")
        parent, child = line(rows, "父级"), line(rows, "子级")
        self.assertEqual(child, parent + 2)
        self.assertGreater(rows[child].index("子级"), rows[parent].index("父级"))
        for i, label in ((parent, "父级"), (child, "子级")):
            offset = rows[i].index(label)
            self.assertEqual(rows[i + 1][:offset], " " * offset)
            self.assertEqual(
                rows[i][offset:] + rows[i + 1][offset:], label + "正文" + prose
            )
        first, last = rows[line(rows, "主模块")], rows[line(rows, "辅助")]
        self.assertEqual(
            wcswidth(first.split("7")[0]) + 1, wcswidth(last.split("1253")[0]) + 4
        )
        self.assertEqual(wcswidth(first), wcswidth(last))
        self.assertEqual(
            rows[line(rows, "assert!")].index("assert!")
            - rows[line(rows, "fn check")].index("fn check"),
            4,
        )
        chat.click("Open", "Code", "assert!")
        self.assertEqual(self.r.copy(), code)

    def test_narrow(self):
        chat = self.start(40, height=48)
        rows = self.r.ask("表格", TABLE, "线索", "Linux")
        text = joined("\n".join(rows))
        for index in (0, 2, 3):
            for field in TABLE.splitlines()[index].split("|")[1:-1]:
                self.assertIn(joined(field), text)
        chat.step("/answer" + ENTER, "Answer", "Linux")
        self.assertEqual(self.r.copy(), TABLE)

    def test_resize(self):
        chat = self.start(212, height=24)
        self.r.submit_edit()
        sections = [ARTICLE.replace("五、", f"Section{i:02d} ") for i in range(12)]
        answer = "\n\n".join(sections) + "\n\n" + BODY * 5 + "\n\n结束。"
        rows = self.r.ask("调整宽度", answer, "结束。", timeout=18)
        self.assertGreater(max(wcswidth(r) for r in rows if "Morris" in r), 165)
        target = "Section04"
        chat.step(reading.FIND + target + ENTER, target, "Latest")
        for size in [(80, 24), (120, 24), (212, 24)]:
            rows = self.r.resize(size, target, "Latest", missing=["结束。"])
            self.assertTrue(all(wcswidth(r) <= size[0] for r in rows))
        chat.step(reading.SIDEBAR, "Workspace", target, "Latest")
        chat.step(reading.SIDEBAR, target, "Latest", missing=["Workspace"])
        chat.step("/answer" + ENTER, "Answer")
        self.assertEqual(self.r.copy(), answer)


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
