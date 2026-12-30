"""Issue #41. Private Windows ConPTY, real workspace and loopback vision API.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/attachments.py
Use --record or --compare for full screens. No system clipboard access:
these tests use generated PNG fixtures, while Rust tests cover screenshot input.
"""

import base64
import json
import struct
import sys
import unittest
import zlib
from pathlib import Path

import reading
import waiting
from composer import CLEAR, QUEUE, paste
from dashboard import NEW, PREV
from terminal import ENTER, ESC
from turns import LARGE, SMALL

OPEN = ESC + "i"
PANEL, FILES = "Attachments", "Files"
LINE1, LINE2, LINE3, LINE4 = "MARK_ONE", "MARK_TWO", "MARK_THREE", "MARK_FOUR"
MIDDLE = f"{LINE2}\n{LINE3}\n"
SOURCE = f"{LINE1}\n{MIDDLE}{LINE4}\n"
ASK = "仅解释 @sync.txt:2-3 这两行"
FINISH = "已收到指定内容。"
RECORD, COMPARE = "--record" in sys.argv, "--compare" in sys.argv


def png(width, height, rgb):
    def chunk(kind, data):
        return (
            struct.pack(">I", len(data))
            + kind
            + data
            + struct.pack(">I", zlib.crc32(kind + data))
        )

    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    pixels = (b"\x00" + bytes(rgb) * width) * height
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(pixels))
        + chunk(b"IEND", b"")
    )


class Vision(waiting.Stream):
    def do_GET(self):
        self.data(
            200,
            {
                "data": [
                    {"id": model, "vision": self.server.vision}
                    for model in reading.MODELS
                ]
            },
        )


class Attachments(unittest.TestCase):
    def setUp(self):
        self.w = waiting.Waiting()
        self.addCleanup(self.w.doCleanups)
        self.w.setUp()
        self.r = self.w.r
        self.posts = self.w.posts
        self.server = self.r.server
        self.server.RequestHandlerClass = Vision
        self.server.vision = True
        self.project = self.r.project
        for path in ["sync.txt", "src/settings.rs", "ignore/settings.rs"]:
            self.file(path, SOURCE)
        self.file(".gitignore", "ignore/\n")
        self.first = png(96, 24, (180, 30, 20))
        self.second = png(32, 40, (20, 150, 225))
        (self.project / "first.png").write_bytes(self.first)
        (self.project / "second.png").write_bytes(self.second)
        self.frames = []

    def file(self, name, text):
        path = self.project / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf8", newline="\n")
        return path

    def start(self, size=LARGE):
        self.size = size
        self.chat = self.r.start(size, truecolor=True)
        return self.chat

    def frame(self, title, rows):
        self.frames.append(self.r.frame(self.size, "dark", title, rows))

    def snapshot(self):
        width, height = self.size
        path = Path(__file__).with_suffix("") / f"{width}x{height}.txt"
        text = "".join(self.frames)
        if RECORD:
            path.parent.mkdir(exist_ok=True)
            path.write_text(text, encoding="utf8", newline="\n")
        if COMPARE:
            self.assertEqual(text, path.read_text(encoding="utf8"))

    def sent(self):
        self.assertEqual(self.posts[-1][-1]["role"], "user")
        return self.posts[-1][-1]["content"]

    def send(self):
        before = len(self.posts)
        self.server.script.append((FINISH, "finish"))
        self.chat.step(ENTER, FINISH, missing=["■", PANEL], timeout=12)
        self.assertEqual(len(self.posts), before + 1)
        return self.sent()

    def excerpt(self, prompt, ref, body=MIDDLE):
        self.assertEqual(
            self.sent(),
            f"{prompt}\n\n[attached {ref}: {len(body.encode())} bytes]\n{body}",
        )

    def walkthrough(self, size, mouse):
        c = self.start(size)
        path = "src/settings.rs"
        rows = c.step(
            "检查 @settings",
            FILES,
            path,
            missing=["ignore/settings.rs", "Loading", "not readable"],
        )
        self.frame("Nested filename", rows)
        if mouse:
            c.click(path, "检查 @" + path, "Ready", missing=[FILES])
        else:
            c.step("\t", "检查 @" + path, "Ready", missing=[FILES])
        c.step("两行", "两行", "Alt+I", "Ready")
        preview = (
            c.click("Alt+I", PANEL, LINE1, LINE4)
            if mouse
            else c.step(OPEN, PANEL, LINE1, LINE4)
        )
        self.frame("Source", preview)
        if mouse:
            c.click(LINE2, "Lines  2-")
            c.click(LINE3, path + ":2-3", LINE2, LINE3, missing=[LINE1, LINE4])
        else:
            c.step("s2-4", "Enter apply", "2-4")
            c.step(ESC, PANEL, LINE1, LINE4, missing=["Enter apply"])
            c.step(
                "s2-3" + ENTER,
                PANEL,
                path + ":2-3",
                LINE2,
                LINE3,
                missing=[LINE1, LINE4],
            )
        self.frame("Selected lines", c.wait(PANEL, LINE2, LINE3, "Ready"))
        ref = "@" + path + ":2-3"
        prompt = "检查 " + ref + " 两行"
        if mouse:
            c.click("Done", prompt, missing=[PANEL])
        else:
            c.step(ESC, prompt, missing=[PANEL])
        self.assertEqual(self.posts, [])
        self.send()
        self.excerpt(prompt, ref)
        self.snapshot()

    def test_keyboard_80(self):
        self.walkthrough(SMALL, False)

    def test_mouse_120(self):
        self.walkthrough(LARGE, True)

    def test_exact_range(self):
        c = self.start(SMALL)
        c.step(ASK, "Alt+I", "Ready", "sync.txt:2-3")
        c.step(OPEN, PANEL, "2  " + LINE2, "3  " + LINE3, missing=[LINE1, LINE4])
        c.step(ENTER, ASK, missing=[PANEL])
        self.send()
        self.excerpt(ASK, "@sync.txt:2-3")

    def test_large_and_duplicate(self):
        self.file("large.txt", ("ignored-" + "x" * 71000 + "\n") + MIDDLE + LINE4)
        c = self.start()
        ref = "@large.txt:2-3"
        prompt = f"仅解释 {ref} 和 {ref} 。"
        c.step(paste(prompt), "Ready", "Alt+I")
        c.step(
            OPEN, PANEL, "1 / 1", LINE2, LINE3, missing=["Truncated", "ignored-", LINE4]
        )
        c.step(ENTER, "Ready")
        self.send()
        self.excerpt(prompt, ref)

    def test_truncated(self):
        self.file("large.txt", LINE1 + "\n" + "z" * 70000 + "\n" + LINE3)
        c = self.start()
        prompt = "阅读 @large.txt:2 。"
        c.step(prompt, "Truncated", "64 KiB")
        c.step(OPEN, PANEL, "Truncated", "zzzzzz", missing=[LINE1, LINE3])
        c.step(ESC, prompt)
        sent = self.send()
        self.assertEqual(
            sent,
            prompt
            + "\n\n[attached @large.txt:2: 70001 bytes, truncated]\n"
            + "z" * 65536,
        )

    def test_spaces_and_windows_paths(self):
        a, b = "甲 目录/同步.txt", "乙 目录/同步.txt"
        self.file(a, "ALPHA\n")
        self.file(b, "BETA\n")
        c = self.start()
        c.step("读取 @同步", FILES, a, b)
        c.click(b, '@"' + b + '"', "Ready")
        windows = r'@"甲 目录\同步.txt"'
        c.step(windows + " 对比", "对比", "Ready")
        c.step(OPEN, "1 / 2", "BETA", missing=["ALPHA"])
        c.step(reading.DOWN, "2 / 2", "ALPHA", missing=["BETA"])
        c.step(ENTER, "Ready", missing=[PANEL])
        text = self.send()
        self.assertIn(f'[attached @"{b}": 5 bytes]\nBETA\n', text)
        self.assertIn(f"[attached {windows}: 6 bytes]\nALPHA\n", text)
        self.assertLess(text.index("BETA"), text.index("ALPHA"))

    def test_recent_files(self):
        a, b = "a/helper.rs", "b/helper.rs"
        self.file(a, "ALPHA\n")
        self.file(b, "BETA\n")
        c = self.start()
        before = "\n".join(c.step("读 @helper", FILES, a, b))
        self.assertLess(before.index(a), before.index(b))
        c.click(b, "@" + b, "Ready")
        self.assertIn("[attached @b/helper.rs: 5 bytes]\nBETA\n", self.send())
        after = "\n".join(c.step("读 @helper", FILES, a, b))
        self.assertLess(after.rindex(b), after.rindex(a))

    def test_errors_keep_draft(self):
        (self.project / "bad.png").write_bytes(b"not an image")
        self.file("binary.txt", "abc\0def")
        self.file("../outside.txt", "PRIVATE")
        c = self.start()
        for ref, message in [
            ("sync.txt:3-2", "invalid line range"),
            ("sync.txt:1-8", "out of range"),
            ("missing.txt", "not readable"),
            ("ignore/settings.rs", "ignored"),
            ("../outside.txt", "outside project"),
            ("binary.txt", "binary"),
            ("bad.png", "Invalid image"),
        ]:
            with self.subTest(ref=ref):
                prompt = "检查 @" + ref + " 。"
                c.step(paste(prompt), "Alt+I", message)
                c.step(ENTER, prompt, message, missing=["■", "PRIVATE"])
                self.assertEqual(self.posts, [])
                c.step(CLEAR, missing=[prompt, "Alt+I"])

    def test_changed_file(self):
        c = self.start()
        c.step(ASK + reading.LEFT, "Alt+I", "Ready")
        self.file("sync.txt", SOURCE.replace(LINE2, "NEW_DATA"))
        c.step(ENTER, ASK, "changed", missing=["■"])
        self.assertEqual(self.posts, [])
        c.step(OPEN, PANEL, LINE2)
        c.step("r", PANEL, "Ready", "NEW_DATA", missing=[LINE2])
        c.step(ESC, ASK)
        edited = ASK[:-1] + "个关键" + ASK[-1]
        c.step("个关键", edited, "Ready")
        self.send()
        self.excerpt(edited, "@sync.txt:2-3", "NEW_DATA\n" + LINE3 + "\n")

    def test_images(self):
        c = self.start(SMALL)

        def color(rows, expected):
            y = next(i for i, line in enumerate(rows) if "▀" in line)
            cell = c.screen.buffer[y][rows[y].index("▀")]
            self.assertEqual((cell.fg, cell.bg), (expected, expected))

        c.step(
            paste("甲 @first.png @second.png 乙") + reading.LEFT,
            "Alt+I",
            "96x24",
            "32x40",
        )
        first = c.step(
            OPEN, PANEL, "1 / 2", "96x24 Ready", "32x40 Ready", "▀", missing=["s Lines"]
        )
        color(first, "b41e14")
        color(c.step(reading.DOWN, "2 / 2", "▀"), "1496e1")
        color(c.click("first.png", "1 / 2", "▀"), "b41e14")
        color(
            c.click("Remove", "1 / 1", "32x40 Ready", missing=["first.png", "96x24"]),
            "1496e1",
        )
        color(c.click("Reload", "1 / 1", "32x40 Ready", "▀"), "1496e1")
        c.click("Done", "@second.png", missing=["first.png", PANEL])
        c.step("！", "！乙")
        text, image = self.send()
        self.assertIn("@second.png ！乙", text["text"])
        self.assertNotIn("first.png", text["text"])
        self.assertEqual(image["type"], "image_url")
        self.assertEqual(
            image["image_url"]["url"],
            "data:image/png;base64," + base64.b64encode(self.second).decode(),
        )
        self.assertNotIn(base64.b64encode(self.first).decode(), json.dumps(self.posts))

    def test_no_vision(self):
        self.server.vision = False
        c = self.start()
        prompt = "看 @first.png 。"
        c.step(prompt, "Ready", "96x24")
        c.step(ENTER, prompt, "does not support images", missing=["■"])
        c.step(OPEN, PANEL, "does not support images")
        c.step("d", "看", missing=[PANEL, "96x24"])
        self.assertEqual(self.posts, [])

    def test_loading(self):
        (self.project / "big.png").write_bytes(png(3200, 2400, (100, 120, 140)))
        c = self.start()
        prompt = "较大 @big.png 。"
        c.step(paste(prompt) + ENTER, prompt, "Loading", missing=["■"])
        c.wait("3200x2400 Ready", timeout=25)
        self.assertEqual(self.posts, [])
        c.step(OPEN, PANEL, "▀")
        c.step("d", "较大", missing=[PANEL, "3200x2400"])

    def test_queue(self):
        c = self.start()
        [finish] = self.w.delayed("先前任务结束。")
        c.step("等一下" + ENTER, "Thinking")
        c.step("占位" + ENTER, "1 waiting")
        c.step(QUEUE, "Queue (1)")
        c.step(ENTER + CLEAR, "Type a message")
        c.step("检查 @sync.txt:5 。", "out of range")
        c.step(ENTER, "Enter save", "out of range")
        c.step(CLEAR + "检查 @settings", "Files", "src/settings.rs")
        c.step("\t", "Ready", "@src/settings.rs")
        c.step("两行", "两行")
        c.step(OPEN, PANEL, LINE1, LINE4)
        c.step("s2-3" + ENTER, "Ready", LINE2, LINE3, missing=[LINE1, LINE4])
        c.step(ESC, "Enter save")
        c.step(ENTER, "Queue (1)", "src/settings.rs:2-3")
        self.assertEqual(len(self.posts), 1)
        c.step(ESC, "1 waiting")
        self.server.script.append((FINISH, "finish"))
        finish.set()
        c.wait(FINISH, missing=["■"])
        self.assertEqual(len(self.posts), 2)
        self.excerpt("检查 @src/settings.rs:2-3 两行", "@src/settings.rs:2-3")

    def test_queue_loading(self):
        (self.project / "big.png").write_bytes(png(3200, 2400, (100, 120, 140)))
        c = self.start()
        [finish] = self.w.delayed("先前任务结束。")
        c.step("等一下" + ENTER, "Thinking")
        c.step("占位" + ENTER, "1 waiting")
        c.step(QUEUE, "Queue (1)")
        c.step(ENTER + CLEAR, "Type a message")
        prompt = "较大 @big.png 。"
        c.step(paste(prompt) + ENTER, prompt, "Loading", "Edit message 1 of 1")
        c.wait("3200x2400 Ready", timeout=25)
        c.step(OPEN, PANEL, "▀")
        c.step("d", "较大", missing=[PANEL, "3200x2400"])
        c.step(ESC, "Queue (1)", "占位")
        c.step(ESC, "1 paused")
        finish.set()
        c.wait("先前任务结束。", "1 paused", missing=["■"])
        self.assertEqual(len(self.posts), 1)

    def test_queue_changed_file(self):
        c = self.start()
        [finish] = self.w.delayed("先前任务结束。")
        c.step("等一下" + ENTER, "Thinking")
        c.step(ASK, "Ready")
        c.step(ENTER, "1 waiting")
        self.file("sync.txt", SOURCE.replace(LINE2, "NEW_DATA"))
        finish.set()
        c.wait("先前任务结束。", "@sync.txt:2-3 changed", "1 paused", missing=["■"])
        c.step(QUEUE, "Queue (1)", ASK)
        c.step(ENTER, "Enter save", ASK, "Ready")
        c.step(OPEN, PANEL, LINE2, LINE3, missing=[LINE1, "NEW_DATA", LINE4])
        c.step("r", PANEL, "NEW_DATA", LINE3, missing=[LINE1, LINE2, LINE4])
        self.assertEqual(len(self.posts), 1)

    def test_session_switch(self):
        c = self.start()
        [finish] = self.w.delayed("结束。")
        c.step("后台任务" + ENTER, "Thinking")
        c.step(ASK, "Ready", "Alt+I")
        c.step(NEW, "deepseek-chat", missing=[ASK, "Alt+I", "Thinking"])
        c.step("读 @second.png 。", "32x40 Ready", missing=[ASK])
        c.step(PREV, ASK, "Ready", missing=["second.png"])
        c.step(OPEN, PANEL, LINE2, LINE3, missing=["second.png"])
        c.step(ESC, ASK)
        finish.set()
        c.wait("结束。", ASK, missing=["■"])
        self.assertEqual(len(self.posts), 1)


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
