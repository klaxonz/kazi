"""Issue #14. Real Windows ConPTY + isolated chat state and loopback provider.

uv run --python 3.12 --with pyte --with pywinpty python -B reading.py
Add --record to refresh the full-screen text fixtures or --compare to verify
those recorded on the same platform and profile. Each case can also run
alone, e.g. Reading.test_history. No model key or desktop clipboard needed.
"""

import base64
import json
import mmap
import os
import re
import sys
import tempfile
import time
import unittest
from collections import deque
from http.server import ThreadingHTTPServer
from pathlib import Path
from statistics import median
from threading import Event, Thread

from application import ALLOW_CATALOG, MODELS
from recovery import Provider, tool
from terminal import BINARY, ENTER, ESC, Chat, write_config
from wcwidth import wcswidth

SIZES = [(60, 20), (80, 24), (120, 28), (160, 29)]
FIND, CLEAR, DETAIL, SIDEBAR, SESSIONS = "\x06", "\x15", "\x05", "\x02", "\x12"
LEFT, RIGHT, DOWN = ESC + "[D", ESC + "[C", ESC + "[B"
F3, PREVIOUS = ESC + "OR", ESC + "[1;2R"
PGUP, PGDN, HOME, END = ESC + "[5~", ESC + "[6~", ESC + "[H", ESC + "[F"
EXE = Path(os.getenv("KAZI_TEST_EXE", BINARY)).resolve()
RECORD = "--record" in sys.argv
COMPARE = "--compare" in sys.argv
SNAPSHOTS = Path(__file__).with_suffix("")

STATS = "通过：18 项\n失败：2 项\n跳过：3 项"
TABLE = "名称 | 状态 | 耗时\n--- | --- | ---:\n核心 | 已通过 | 0.2s\n界面 | 失败 | 1.8s"
PIPES = "\n".join(f"| {row} |" for row in TABLE.splitlines())
LINES = """src/main.rs:12
src/lib.rs:45

cargo build
cargo test

状态: Ready
版本: 2.0

首行\x20\x20\n末行"""
FOUR = """模块 | 内容 | 结果 | 用时
--- | --- | --- | ---:
渲染 | 显示窗口中的内容 | 通过 | 120ms
消息 | 保存中文和 English | 失败 | 75ms"""
SIX = """阶段 | 工作区 | 请求 | 失败 | 结果 | 耗时
--- | --- | ---: | ---: | --- | ---:
渲染 | Windows 终端 | 28 | 0 | 通过 | 50ms
恢复 | 临时工作区 | 15 | 1 | 失败 | 129ms"""
CODE = """fn report() {
    let summary = render_report(session, commands, location, Workspace::new("stage"), "the original source stays intact", visible_actions);
    println!("{}", summary);
}"""
FENCE = "~~~rust\n" + CODE + "\n~~~"
PROSE = "阅读器应当根据窗口宽度排列中文和 English，避免标点停在新行的开头。"
LONG = (
    "## 主要结论\n\n"
    + PROSE * 4
    + "\n\n## 复核方法\n\n> 引用内容\n\n- 先检查源文件\n- 再确认 **测试结果**"
)
OSC = re.compile(r"\x1b]52;c;([A-Za-z0-9+/=]+)(?:\x07|\x1b\\)")


class Server(Provider):
    def do_POST(self):
        script = self.server.script
        if not script or script[0][1] != "split":
            return super().do_POST()
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.posts.append(body["messages"])
        chunks, _ = script.popleft()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for i, text in enumerate(chunks):
            if i and not self.server.gate.wait(15):
                return
            choice = {"index": 0, "delta": {"role": "assistant", "content": text}}
            if i + 1 == len(chunks):
                choice["finish_reason"] = "stop"
            self.wfile.write(
                ("data: " + json.dumps({"choices": [choice]}) + "\n\n").encode()
            )
            self.wfile.flush()
        self.wfile.write(b"data: [DONE]\n\n")


class Reading(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="reading-")
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name)
        self.project = self.home / "kazi"
        self.session = self.home / "state/sessions/reading.json"
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Server)
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.server.gate = Event()
        self.server.release = Event()
        self.server.posts = []
        self.server.script = deque()
        ALLOW_CATALOG.set()
        Thread(target=self.server.serve_forever, daemon=True).start()
        write_config(
            self.home,
            "local",
            {
                "type": "openai",
                "models": MODELS,
                "model": MODELS[0],
                "no_auth": True,
                "base_url": f"http://127.0.0.1:{self.server.server_port}/v1",
            },
            mode="edit",
        )

    def start(self, size=SIZES[2], resume=False, ascii_only=False):
        extra = {"NO_PROXY": "127.0.0.1", "KAZI_OSC52": "only"}
        if ascii_only:
            extra["KAZI_ASCII"] = "1"
        chat = self.chat = Chat(
            self.home,
            "--resume reading" if resume else "reading",
            binary=EXE,
            width=size[0],
            height=size[1],
            extra=extra,
        )
        self.addCleanup(chat.close)
        self.addCleanup(self.server.gate.set)
        self.addCleanup(self.server.release.set)
        self.wire = ""
        feed = chat.stream.feed

        def capture(data):
            self.wire = (self.wire + data)[-200000:]
            feed(data)

        chat.stream.feed = capture
        chat.wait(MODELS[0])
        return chat

    def copy(self, key="c"):
        # An old build would run clip.exe even with KAZI_OSC52 set.
        with (
            EXE.open("rb") as f,
            mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as exe,
        ):
            self.assertNotEqual(exe.find(b"KAZI_OSC52=only"), -1, "Need OSC-only build")
        self.wire = ""
        self.chat.step(key, predicate=lambda _: OSC.search(self.wire) is not None)
        payload = OSC.search(self.wire).group(1)
        return base64.b64decode(payload, validate=True).decode("utf8")

    def tools(self, *actions):
        calls = [
            {**action["tool_calls"][0], "index": i, "id": f"call-{i}"}
            for i, action in enumerate(actions)
        ]
        self.server.script.append(({"tool_calls": calls}, "finish"))

    def ask(self, question, answer, *labels, **options):
        self.server.script.append((answer, "finish"))
        return self.chat.step(question + ENTER, *labels, missing=["■"], **options)

    def resize(self, size, *labels, **options):
        if size != (self.chat.screen.columns, self.chat.screen.lines):
            self.chat.resize(*size)
            self.chat.write("\x0c")  # wake idle ConPTY without moving the cursor

        # Wait for the actual resized header, not the old frame padded by pyte.
        def ready(frame):
            title = frame.split("\n", 1)[0]
            return title.endswith("F1") and wcswidth(title) >= size[0] - 5

        return self.chat.wait(*labels, predicate=ready, **options)

    def saved(self):
        return json.loads(self.session.read_text(encoding="utf8"))

    def seed(self, n):
        """A real saved session with n deterministic user/assistant pairs."""
        self.start().close()
        data = self.saved()
        data["messages"] = []
        for i in range(1, n + 1):
            answer = f"Answer {i:03}\n\n" + PROSE * 2 + f"\n\nAnchor{i:03} complete"
            data["messages"].extend(
                [
                    {"role": "user", "content": f"Question {i:03}"},
                    {"role": "assistant", "content": answer},
                ]
            )
        self.session.write_text(json.dumps(data), encoding="utf8")

    def test_lines(self):
        chat = self.start()
        answer = STATS + "\n\n" + LINES
        lines = [line.rstrip() for line in answer.splitlines() if line]
        rows = self.ask("逐行结果", answer, "末行")

        def check(rows):
            display = [row.strip() for row in rows]
            self.assertEqual(
                [row for row in display if row in lines], lines, "\n".join(rows)
            )

        check(rows)
        chat.close()
        self.assertEqual(self.saved()["messages"][-1]["content"], answer)
        chat = self.start(resume=True)
        check(chat.wait("末行"))
        chat.step("/answer" + ENTER, "Answer", "末行")
        self.assertEqual(self.copy(), answer)
        chat.step("m", "Answer", "末行")
        self.assertEqual(self.copy(), answer)

    def test_stream_table(self):
        chat = self.start()
        header, body = TABLE.split("\n", 1)
        self.server.script.append(((header, "\n" + body), "split"))
        chat.step("无外框" + ENTER, "名称", "状态", "耗时", missing=["核心"])
        self.server.gate.set()

        def records(rows):
            result = [
                row.strip()
                for row in rows
                if any(s in row for s in ("名称", "核心", "界面"))
            ]
            self.assertEqual(len(result), 3, "\n".join(rows))
            self.assertIn("0.2s", result[1])
            self.assertIn("1.8s", result[2])
            self.assertFalse(any("--- |" in row for row in rows))
            return result

        first = records(chat.wait("1.8s", missing=["■"]))
        chat.close()
        self.assertEqual(self.saved()["messages"][-1]["content"], TABLE)
        chat = self.start(resume=True)
        self.assertEqual(records(chat.wait("1.8s")), first)
        second = self.ask(
            "带边框", PIPES, "带边框", predicate=lambda f: f.count("1.8s") == 2
        )
        self.assertEqual(
            records(
                second[next(i for i, row in enumerate(second) if "带边框" in row) :]
            ),
            first,
        )

    def test_paragraph(self):
        chat = self.start(SIZES[1])
        paragraph = "第一段：内容 **A**。"
        answer = "# 目录\n\n" + paragraph + "\n\n第二段。\n\n" + PROSE * 12
        self.ask("原文", answer, "阅读器")
        chat.step("/answer" + ENTER, "第一段")
        chat.step("j", "第一段")
        self.assertEqual(self.copy("p"), paragraph)
        chat.step("j", "第二段")
        self.assertEqual(self.copy("p"), "第二段。")
        chat.step(ESC, "阅读器")
        malformed = "首列 | 次列\n--- | --- | ---\n第一条 | 第二条\n第三条 | 第四条"
        rows = self.ask("表格边界", malformed, "第四条")
        self.assertTrue(set(malformed.splitlines()) <= {r.strip() for r in rows}, rows)

    def test_reflow(self):
        self.seed(40)
        chat = self.start(SIZES[1], resume=True)
        chat.step(FIND + "Anchor023" + ENTER, "Anchor023 complete", "Latest")
        frames = []
        for size in [SIZES[1], SIZES[2], SIZES[0], SIZES[3]]:
            rows = self.resize(
                size, "Anchor023 complete", "Latest", missing=["Anchor040"]
            )
            frames.append(self.frame(size, "default", "Turn 23 of 40", rows))
        self.snapshot("history", frames)
        chat.step("/theme mono" + ENTER, "v Latest", "Anchor023 complete")
        chat.step("/theme dark" + ENTER, "↓ Latest", "Anchor023 complete")
        self.assertEqual(len(self.saved()["messages"]), 80)

    def test_history(self):
        self.seed(200)
        chat = self.start(SIZES[1], resume=True)
        chat.wait("Anchor200")
        samples = []
        # Record event-to-render latency without Chat.wait's stable-frame delay.
        for _ in range(18):
            before = chat.rows()
            start = time.perf_counter()
            chat.write(PGUP)
            while True:
                rows = chat.rows()
                if rows[1:-3] != before[1:-3] and any(
                    "Anchor" in row for row in rows[1:-3]
                ):
                    break
                self.assertLess(time.perf_counter() - start, 4, "\n".join(rows))
                time.sleep(0.005)
            samples.append((time.perf_counter() - start) * 1000)
            text = "\n".join(rows)
            anchors = re.findall(r"Anchor(\d+)", text)
            self.assertEqual(anchors, sorted(set(anchors)), text)
            self.assertNotIn("Anchor200", text)
        print(
            f"BASELINE 200 turns · 80x24 · 18 PgUp · median {median(samples):.1f} ms · max {max(samples):.1f} ms",
            flush=True,
        )
        self.tools(tool("write_file", path="history.txt", content="tracked"))
        self.ask("write", "latest tool response", "latest tool response")
        chat.step("草稿" + LEFT, "草稿")
        chat.step(F3, "Find")
        chat.step("Anchor023", "Anchor023 complete")
        chat.step(DETAIL, "Anchor023 complete", "match 1/1")
        chat.step(ESC, "Find Anchor023")
        chat.step(ENTER, "Anchor023 complete", "Latest")
        for size in [SIZES[1], SIZES[2], SIZES[0], SIZES[3]]:
            self.resize(size, "Anchor023 complete", "Latest", missing=["Anchor200"])
        chat.step(SIDEBAR, "Workspace", "Anchor023 complete")
        chat.step(SIDEBAR, "Anchor023 complete", missing=["Workspace"])
        chat.step(FIND + CLEAR + "nowhere-549", "No matches")
        chat.step(ESC, "Anchor023 complete", "Latest", missing=["No matches"])
        chat.step(SESSIONS, "Sessions")
        chat.step(F3, "session preview")
        chat.step(ESC, "Sessions")
        chat.step(ESC, "Anchor023 complete", "Latest")
        chat.step("X", "草X稿", "Anchor023 complete")
        self.assertEqual(len(self.saved()["messages"]), 404)

    def test_stream_history(self):
        self.seed(200)
        chat = self.start(resume=True)
        self.server.script.append(
            (
                ("Before stream", "\n\n" + "streaming row  \n" * 40 + "last item"),
                "split",
            )
        )
        chat.step("append" + ENTER, "Before stream")
        chat.step(FIND + "Anchor023" + ENTER, "Anchor023 complete", "Latest")
        self.server.gate.set()
        rows = chat.wait("Anchor023 complete", " new", missing=["■", "last item"])
        count = re.search(r"\d+ new", "\n".join(rows)).group()
        chat.step(FIND + CLEAR + "unmatched-618", "No matches")
        chat.step(ESC, "Anchor023 complete", count)
        self.resize(SIZES[1], "Anchor023 complete", count)
        chat.click(count, "last item", missing=[count])
        self.server.script.append(("pending answer", "hold"))
        chat.step("stop" + ENTER, "pending answer")
        chat.step(FIND + CLEAR + "Anchor023" + ENTER, "Anchor023 complete", "Latest")
        chat.step("\x03", "Anchor023 complete", missing=["■"])
        self.server.release.set()
        rows = chat.step(PGDN, " new", missing=["Task cancelled", "Anchor023 complete"])
        count = re.search(r"\d+ new", "\n".join(rows)).group()
        chat.click(count, "Task cancelled", "pending answer")
        self.assertEqual(len(self.server.posts), 2)

    def test_readers(self):
        chat = self.start()
        (self.project / "sample.txt").write_text("before")
        self.tools(tool("write_file", path="sample.txt", content="after"))
        self.ask("patch", "ready", "ready")
        for command, heading, term in [
            ("context", "Context", "tokens"),
            ("usage", "Usage", "tokens"),
            ("cost", "Cost", "tokens"),
            ("task", "Task 1 details", "Goal"),
            ("last", "tool output", "wrote"),
            ("diff", "diff", "after"),
        ]:
            with self.subTest(command=command):
                chat.step("/" + command + ENTER, heading, term)
                chat.step(PGDN + END + PGUP + HOME, heading)
                chat.step(FIND + term + ENTER, heading, "match")
                chat.step(F3, heading, "match")
                chat.step(PREVIOUS, heading, "match")
                chat.step(ESC, "ready", missing=["match "])

    def test_blocks(self):
        chat = self.start(SIZES[1])
        answer = LONG + "\n\n" + FENCE + "\n\n" + SIX
        self.ask("show source", answer, "129ms")
        chat.step("/answer" + ENTER, "Answer", "主要结论")
        self.assertEqual(self.copy(), answer)
        chat.step("i", "Contents", "主要结论", "复核方法")
        chat.step(DOWN + ENTER, "heading 2/2", "复核方法")
        chat.step("{", "heading 1/2")
        chat.step("}", "heading 2/2")
        chat.step("m", "Markdown source", "## 复核方法")
        chat.step("m", "复核方法", missing=["Markdown source"])
        chat.step("b", "Code", "Workspace", "w unwrap")
        self.assertEqual(self.copy(), CODE)
        chat.step("w", "w wrap", missing=["visible_actions"])
        chat.step(RIGHT * 12, "visible_actions")
        self.assertEqual(self.copy(), CODE)
        chat.step(ESC, "Answer")
        chat.step("t", "Table", "工作区")
        self.assertEqual(self.copy(), SIX)
        chat.step(ESC, "Answer")
        chat.step(ESC, "129ms")
        self.assertEqual(len(self.server.posts), 1)

    def test_table_details(self):
        chat = self.start()
        row = (
            r"核心 | a\|b | "
            + chr(96)
            + "cargo test"
            + chr(96)
            + " | [文档](https://example.org/docs)"
        )
        table = (
            "模块 | 状态 | 命令 | 说明\n--- | --- | --- | ---\n"
            + row
            + "\n界面 | | restart | 空单元"
        )
        answer = "普通句子中的 A | B 是一个选项。\n\n" + table
        rows = self.ask("表格", answer, "空单元", "cargo test", "A | B")
        self.assertTrue(
            any("核心" in r and "a|b" in r and "文档" in r for r in rows), rows
        )
        chat.step("/answer" + ENTER, "Answer", "空单元")
        chat.step("t", "Table", "核心", "空单元")
        self.assertEqual(self.copy(), table)

    def submit_edit(self):
        self.before = (
            'let original = ["' + '", "'.join(f"old{i}" for i in range(16)) + '"];'
        )
        self.after = self.before.replace("original", "updated").replace("old", "new")
        path = self.project / "list.rs"
        path.write_text(self.before)
        self.tools(tool("write_file", path=path.name, content=self.after))
        rows = self.ask("更新数组", "数组已更新。", "数组已更新。", "Undo")
        self.assertEqual(path.read_text(), self.after)
        return rows

    def test_copy_diff(self):
        chat = self.start()
        self.submit_edit()
        chat.step("/diff" + ENTER, "original", "updated")
        patch = f"@@ -1,1 +1,1 @@\n-{self.before}\n+{self.after}"
        for size in [SIZES[0], SIZES[-1]]:
            self.resize(size, "original", "updated")
            self.assertEqual(self.copy(), patch)

    def test_browse(self):
        chat = self.start()
        for i in range(1, 4):
            self.ask(
                f"追问 {i}", f"答复 {i}\n\n" + PROSE * 7 + f"\n\n结尾 {i}", f"结尾 {i}"
            )
        chat.step(ESC, "结尾 3")
        chat.step("[", "追问 2")
        chat.step("]", "追问 3")
        chat.step("a", "答复 3")
        chat.step("e", "Answer", "答复 3")
        chat.step(ESC, "答复 3", missing=["Answer"])
        self.assertEqual(len(self.server.posts), 3)

    def reads(self):
        for i in range(1, 8):
            (self.project / f"note{i}.txt").write_text(f"content {i}")
        self.tools(*(tool("read_file", path=f"note{i}.txt") for i in range(1, 9)))
        rows = self.ask(
            "检查文件",
            "读完七份文件。最后一份不存在。",
            "最后一份不存在",
            "1 failed",
            "note8.txt",
        )
        self.assertNotIn("note1.txt", "\n".join(rows))
        results = [m for m in self.server.posts[-1] if m["role"] == "tool"][-8:]
        self.assertEqual(
            [m["tool_call_id"] for m in results], [f"call-{i}" for i in range(8)]
        )
        for i, m in enumerate(results[:7], 1):
            self.assertIn(f"content {i}", m["content"])
        return rows

    def test_group(self):
        chat = self.start(SIZES[-1])
        self.reads()
        rows = chat.click("Read 7 files", "note1.txt", "note7.txt")
        names = re.findall(r"[├└][─✗] note(\d)\.txt", "\n".join(rows))
        self.assertEqual(names, list("12345678"), "\n".join(rows))
        chat.step(FIND + "content 4", "content 4")
        chat.step(DETAIL, "content 4", "match 1/1")
        chat.step(ESC, "Find content 4")
        chat.step(ESC, "note4.txt")

    def screens(self, size, style="default"):
        width, height = size
        chat = self.start(size, ascii_only=style == "ascii")
        if style == "mono":
            cfg = self.home / "config.toml"
            chat.step(
                "/theme mono" + ENTER,
                predicate=lambda _: 'theme = "mono"' in cfg.read_text(encoding="utf8"),
            )
        frames = []

        def capture(name, rows):
            frames.append(self.frame(size, style, name, rows))

        rows = self.ask("测试概览", STATS + "\n\n" + TABLE, "1.8s")
        self.assertTrue(set(STATS.splitlines()) <= {r.strip() for r in rows})
        capture("Summary", rows)
        if style == "default":
            rows = self.ask("按模块", FOUR, "75ms", "显示窗口中的内容")
            self.assertFalse(any(r.strip() == "容" for r in rows))
            capture("Four columns", rows)
            rows = self.ask("展开记录", SIX, "129ms", "请求")
            self.assertFalse(any(r.strip() in ("求", "失", "果") for r in rows))
            capture("Six columns", rows)
            chat.step("/answer" + ENTER, "Answer", "129ms")
            capture("Table reader", chat.step("t", "Table", "129ms"))
            chat.step(ESC, "Answer")
            chat.step(ESC, "129ms", missing=["Answer"])
            rows = self.ask("审阅结果", LONG, "测试结果")
            capture("Prose", rows)
            if width >= 120:
                body = rows[
                    next(i for i, row in enumerate(rows) if "主要结论" in row)
                    + 1 : next(i for i, row in enumerate(rows) if "复核方法" in row)
                ]
                self.assertTrue(all(wcswidth(row.strip()) <= 104 for row in body), body)
                self.assertFalse(
                    any(row.strip().startswith(("，", "。", "）")) for row in body)
                )
            rows = self.ask("显示代码", FENCE, "Workspace", "println!")
            capture("Code", rows)
            chat.step("/answer" + ENTER, "Answer", "Workspace")
            capture("Code reader", chat.step("b", "Code", "Workspace", "println!"))
            chat.step(ESC, "Answer")
            chat.step(ESC, "Workspace", missing=["Answer"])
        capture("Grouped tools", self.reads())
        rows = self.submit_edit()
        self.assertEqual("\n".join(rows).count("1 file changed"), 1)
        capture("Changed file", rows)
        if width == 160:
            capture(
                "Sidebar",
                chat.step(
                    SIDEBAR,
                    "list.rs",
                    predicate=lambda frame: re.search(r"Workspace(?!::)", frame),
                ),
            )
            chat.step(
                SIDEBAR,
                "数组已更新。",
                predicate=lambda frame: not re.search(r"Workspace(?!::)", frame),
            )
        capture("Patch", chat.step("/diff" + ENTER, "original", "updated"))
        chat.step(ESC, "数组已更新。")
        self.server.script.append((None, "reject"))
        capture("Request failure", chat.step("继续" + ENTER, "HTTP 400", "/retry"))
        self.snapshot(f"{width}x{height}-{style}", frames)

    def frame(self, size, style, name, rows):
        width, height = size
        self.assertEqual(len(rows), height)
        self.assertTrue(all(wcswidth(row) <= width for row in rows), rows)
        screen = "\n".join(rows).replace(self.home.name, "reading-snapshot")
        # Mask only task durations. The benchmark table's 0.2s/1.8s are data.
        screen = re.sub(r"(?m)(^ +| [·|] )\d+\.\d+s$", r"\g<1>x.xs", screen)
        return f"=== {width}x{height} · {style} · {name} ===\n{screen}\n"

    def snapshot(self, basename, frames):
        if RECORD or COMPARE:
            path = SNAPSHOTS / f"{basename}.txt"
            text = "".join(frames)
            if RECORD:
                path.parent.mkdir(exist_ok=True)
                path.write_text(text, encoding="utf8", newline="\n")
            if COMPARE:
                self.assertEqual(text, path.read_text(encoding="utf8"))

    def test_60(self):
        self.screens(SIZES[0])

    def test_80(self):
        self.screens(SIZES[1])

    def test_120(self):
        self.screens(SIZES[2])

    def test_160(self):
        self.screens(SIZES[3])

    def test_mono(self):
        self.screens(SIZES[1], "mono")

    def test_ascii(self):
        self.screens(SIZES[1], "ascii")


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
