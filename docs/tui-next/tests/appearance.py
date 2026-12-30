"""Issue #37. Compare reading preferences on a Windows pseudoterminal."""

import json
import sys
import time
import unittest
from pathlib import Path

import reading
from terminal import ENTER, ESC
from turns import LARGE, SMALL

MIDNIGHT = 1735689600
SIZES = SMALL, LARGE


class Appearance(unittest.TestCase):
    def setUp(self):
        self.r = reading.Reading()
        self.addCleanup(self.r.doCleanups)
        self.r.setUp()
        self.config = self.r.home / "config.toml"
        self.base = self.config.read_text(encoding="utf8")

    def configure(self, density, timestamps):
        self.config.write_text(
            self.base
            + f'\n[ui.reading]\ndensity = "{density}"\ntimestamps = "{timestamps}"\n',
            encoding="utf8",
        )

    def save(self, data):
        self.r.session.write_text(json.dumps(data), encoding="utf8")

    def matrix(self, name, marker):
        frames = []
        counts = {}
        for density in ("normal", "compact"):
            for stamp in ("off", "brief", "full"):
                self.configure(density, stamp)
                sizes = SIZES if name == "dialog" else (LARGE, SMALL)
                chat = self.r.start(sizes[0], resume=True)
                for size in sizes:
                    rows = self.r.resize(size, marker)
                    frame = self.r.frame(size, density, stamp, rows)
                    frames.append(frame)
                    if stamp == "off":
                        self.assertNotIn("UTC", frame)
                    if name == "dialog":
                        counts[size, stamp, density] = frame.count("已完成")
                        if stamp != "off":
                            self.assertIn("2025-01-01", frame)
                            self.assertIn("23:59", frame)
                        if density == "compact":
                            self.assertGreater(
                                counts[size, stamp, density],
                                counts[size, stamp, "normal"],
                                frame,
                            )
                    else:
                        self.assertIn("通过", frame)
                        self.assertIn("report()", frame)
                chat.close()
        path = Path(__file__).with_suffix("") / f"{name}.txt"
        output = "".join(frames) + "=== End ===\n"
        if reading.RECORD:
            path.parent.mkdir(exist_ok=True)
            path.write_text(output, encoding="utf8", newline="\n")
        if reading.COMPARE:
            self.assertEqual(path.read_text(encoding="utf8"), output)

    def test_dialog(self):
        self.r.seed(1)
        data = self.r.saved()
        data["messages"] = []
        for i in range(1, 16):
            for role, text in (
                ("user", f"检查第{i}项"),
                ("assistant", f"已完成第{i}项"),
            ):
                message = {"role": role, "content": text}
                if i != 13:
                    message["timestamp"] = (
                        MIDNIGHT + 5 * (i - 15) + int(role == "assistant")
                    )
                data["messages"].append(message)
        self.save(data)
        self.matrix("dialog", "已完成第15项")

    def test_blocks(self):
        r = self.r
        r.start(LARGE)
        (r.project / "note.txt").write_text("sample", encoding="utf8")
        r.tools(reading.tool("read_file", path="note.txt"))
        answer = f"{reading.PASSAGE}\n\n{reading.FENCE}\n\n{reading.PIPES}\n\n复核完毕"
        r.ask("检查文档", answer, "复核完毕")
        r.chat.close()
        data = r.saved()
        for i, m in enumerate(data["messages"]):
            if "timestamp" in m:
                m["timestamp"] = MIDNIGHT + i
        self.save(data)
        self.matrix("blocks", "复核完毕")

    def test_stream_and_copy(self):
        r = self.r
        chat = r.start(LARGE)
        chat.step("/timestamps full" + ENTER, "Timestamps", "full")
        r.server.script.append((("开头", "收尾"), "split"))
        before = int(time.time())
        chat.step("第一问" + ENTER, "开头", "UTC", "■")
        first = int(time.time())
        time.sleep(1.1)
        r.server.gate.set()
        chat.wait("开头收尾", missing=["■"])
        chat.close()
        saved = r.saved()["messages"]
        for m in saved:
            self.assertTrue(before <= m["timestamp"] <= first, m)
        self.configure("compact", "full")
        chat = r.start(LARGE, resume=True)
        stamp = time.strftime(
            "%Y-%m-%d %H:%M:%S UTC", time.gmtime(saved[-1]["timestamp"])
        )
        chat.step("/answer" + ENTER, "Answer", stamp)
        self.assertEqual(r.copy(), "开头收尾")
        chat.step(ESC, "第一问")
        r.ask("第二问", "第二答", "第二答")
        messages = r.server.posts[-1]
        self.assertFalse(any("timestamp" in m for m in messages))
        self.assertIn("开头收尾", [m.get("content") for m in messages])
        self.assertNotIn(stamp, json.dumps(messages))

    def test_anchor(self):
        r = self.r
        r.seed(45)
        chat = r.start(SMALL, resume=True)
        chat.step("草稿" + reading.LEFT, "草稿")
        chat.step(reading.F3 + "Anchor023", "Anchor023 complete")
        chat.step(ENTER, "Anchor023 complete", "Latest")
        for cmd in ("compact-mode", "timestamps", "compact-mode"):
            chat.step("\x0b" + cmd, "/" + cmd)
            chat.step(ENTER, "Anchor023 complete", "草稿", missing=["Anchor045"])
        chat.step("X", "草X稿", "Anchor023 complete")
        self.assertEqual(r.server.posts, [])

    def test_save(self):
        r = self.r
        r.seed(2)
        chat = r.start(SMALL, resume=True)
        chat.step("/reading" + ENTER, "Density", "Normal")
        chat.step(" " + reading.DOWN + " " + reading.DOWN + " ", "Compact", "Brief")
        chat.step(ENTER, "Reading", "Question")
        chat.close()
        chat = r.start(SMALL, resume=True)
        chat.step(ESC + "OQ", "Settings")
        chat.step("r", "Density", "Compact", "Brief")
        chat.step("d", "Normal")
        chat.step(ENTER, "Settings")
        chat.step(ESC, "Question")
        chat.step("/reading" + ENTER, "Normal", "Off", missing=["Compact"])


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
