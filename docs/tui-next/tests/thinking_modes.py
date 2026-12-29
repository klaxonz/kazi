"""Issue #30. Windows ConPTY, local session files and loopback HTTP requests.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/thinking_modes.py
"""

import io
import json
import tomllib
import unittest

import reading
import thinking
import waiting
from recovery import assistants, tool, users
from terminal import ENTER, ESC
from thinking import (
    ANSWER,
    FIRST,
    GROUP,
    IDLE,
    MORE,
    NOTE_A,
    NOTE_B,
    QUESTION,
    READ,
    REPLY,
    TITLE_A,
    TITLE_B,
    summary,
)
from turns import LARGE, SMALL, line

ALT_S, F1, F2 = ESC + "s", ESC + "OP", ESC + "OQ"
CTRL_T, CTRL_O, CTRL_K = "\x14", "\x0f", "\x0b"
A, B = f"**{TITLE_A}**\n{NOTE_A}", f"**{TITLE_B}**\n{NOTE_B}"
C = "复核启动时的读取逻辑。"
RAW = "1: timeout = 15"
DRAFT = "请另存一份草稿"
PLAIN, RESULT = "还有其他配置吗？", "此文件中没有其他配置。"
VISIBLE = [TITLE_A, NOTE_A, TITLE_B, NOTE_B]
HIDDEN = [GROUP, *VISIBLE]


class Requests(waiting.Stream):
    def do_POST(self):
        raw = self.rfile.read(int(self.headers["Content-Length"]))
        self.server.requests.append(json.loads(raw))
        self.rfile = io.BytesIO(raw)
        super().do_POST()


class Modes(unittest.TestCase):
    def setUp(self):
        t = thinking.Thinking()
        self.addCleanup(t.doCleanups)
        t.setUp()
        self.r = t.r
        self.server = t.r.server
        self.server.requests = []
        self.server.RequestHandlerClass = Requests
        self.cfg = self.r.home / "config.toml"
        self.flow, self.delayed, self.ordered = t.flow, t.delayed, t.ordered

    def one(self):
        for gate in self.flow():
            gate.set()
        return self.r.chat.step(QUESTION + ENTER, ANSWER, READ, missing=IDLE)

    def three(self):
        self.one()
        for gate in self.delayed(summary(C), REPLY):
            gate.set()
        self.r.chat.step(MORE + ENTER, REPLY, missing=IDLE)
        return self.r.ask(PLAIN, RESULT, RESULT)

    def saved(self):
        messages = self.r.saved()["messages"]
        self.assertEqual(users(messages), [QUESTION, MORE, PLAIN])
        self.assertEqual(assistants(messages), ["", ANSWER, REPLY, RESULT])
        self.assertEqual(
            [m.get("summaries") for m in messages],
            [None, [A], None, [B], None, [C], None, None],
        )
        self.assertEqual(messages[2]["content"], RAW + "\n")

    def requests(self, count, effort=None):
        self.assertEqual(len(self.server.requests), count)
        for body in self.server.requests:
            self.assertEqual(body["model"], reading.MODELS[0])
            self.assertEqual(body.get("reasoning_effort"), effort)
            for message in body["messages"]:
                self.assertNotIn("summaries", message)
            wire = json.dumps(body, ensure_ascii=False)
            for phrase in (*VISIBLE, C, GROUP):
                self.assertNotIn(phrase, wire)

    def test_active(self):
        chat = self.r.start(LARGE)
        chat.step("/effort high" + ENTER, "◕ " + reading.MODELS[0])
        original = self.cfg.read_bytes()
        head, note, read, after, first, end = self.flow()
        chat.step(QUESTION + ENTER, "Thinking…")
        head.set()
        note.set()
        chat.wait(NOTE_A, "■")
        chat.step(DRAFT + ALT_S, DRAFT, "Expanded", NOTE_A, "■")
        chat.step(ALT_S, "Hidden", "Thinking…", DRAFT, "■", missing=HIDDEN)
        chat.step(ALT_S, "Auto", NOTE_A, DRAFT, missing=["Thinking…"])
        read.set()
        after.set()
        chat.wait(TITLE_A, READ, NOTE_B, "■", missing=[NOTE_A])
        live = chat.step(ALT_S, "Expanded", NOTE_A, NOTE_B, DRAFT)
        self.ordered(live, NOTE_A, READ, NOTE_B)
        first.set()
        chat.wait(FIRST, NOTE_A, NOTE_B, DRAFT, "■", missing=[GROUP])
        chat.step(ALT_S, "Hidden", READ, FIRST, DRAFT, "■", missing=HIDDEN)
        chat.step(ALT_S, "Auto", "2 parts", READ, FIRST, DRAFT, missing=VISIBLE)
        end.set()
        chat.wait(ANSWER, "2 parts", READ, DRAFT, missing=IDLE)
        chat.step("！", DRAFT + "！", "◕ " + reading.MODELS[0])
        chat.step(reading.CLEAR, ANSWER, missing=[DRAFT])
        # A second turn starts hidden. Restore its running and completed state.
        chat.step("/thinking hidden" + ENTER, "Hidden", ANSWER, missing=HIDDEN)
        live, done = self.delayed(summary(C), REPLY)
        live.set()
        chat.step(MORE + ENTER, "Thinking…", "■", missing=[C, *HIDDEN])
        chat.step(ALT_S, "Auto", "2 parts", C, missing=[NOTE_A, NOTE_B])
        done.set()
        chat.wait("1 part", REPLY, missing=IDLE)
        self.ordered(
            chat.step(ALT_S, "Expanded", NOTE_A, NOTE_B, C, missing=[GROUP]),
            NOTE_A,
            READ,
            NOTE_B,
            ANSWER,
            MORE,
            C,
            REPLY,
        )
        chat.step(ALT_S, "Hidden", REPLY, READ, missing=[C, *HIDDEN])
        chat.step(ALT_S, "Auto", "2 parts", "1 part", missing=[C, *VISIBLE])
        self.assertEqual(original, self.cfg.read_bytes())
        self.requests(3, "high")
        self.assertEqual(self.server.posts[1][-1]["content"], RAW + "\n")

    def test_individual(self):
        chat = self.r.start((120, 40))
        self.assertEqual("\n".join(self.three()).count(GROUP), 2)
        chat.click(READ, RAW, "2 parts", "1 part")
        chat.step(DRAFT, DRAFT)
        mouse = chat.click("2 parts", NOTE_A, NOTE_B, "1 part", RAW, DRAFT, missing=[C])
        self.ordered(
            mouse, NOTE_A, READ, RAW, NOTE_B, ANSWER, MORE, GROUP, REPLY, RESULT
        )
        chat.step("！", DRAFT + "！")
        chat.click(TITLE_A, "2 parts", "1 part", RAW, missing=[*VISIBLE, C])
        chat.step(ESC, "i edit")
        chat.step("Gk", "Turn 2/3", "Enter expand")
        chat.step(ENTER, "2 parts", RAW, C, RESULT, missing=[*VISIBLE, "1 part"])
        chat.step(ENTER, "2 parts", "1 part", RAW, missing=[*VISIBLE, C])
        chat.step("g", "Turn 1/3")
        chat.step("z", "Expand", "1 part", missing=[READ, ANSWER, "2 parts"])
        chat.click("1 part", "Expand", C, REPLY, RESULT, missing=[READ, ANSWER])
        chat.step("i", DRAFT + "！", missing=["i edit"])
        chat.click("Expand", READ, RAW, "2 parts", C, REPLY, RESULT)
        self.requests(4)

    def test_persistence(self):
        chat = self.r.start(LARGE)
        self.three()
        chat.step(F2, "Settings")
        chat.step("s", "Summaries", "Auto", "Expanded", "Hidden")
        chat.step(reading.DOWN + ENTER, "Summaries saved", "Expanded")
        chat.step(ESC, NOTE_A, NOTE_B, C, RESULT, missing=[GROUP])
        config = self.cfg.read_bytes()
        self.assertEqual(tomllib.loads(config.decode())["ui"]["summaries"], "expanded")
        chat.step(ALT_S, "Hidden", ANSWER, RESULT, missing=[*HIDDEN, C])
        chat.step("/new other" + ENTER, "other", missing=[RESULT])
        self.ordered(self.one(), NOTE_A, READ, NOTE_B, ANSWER)
        chat.step(ALT_S, "Hidden", ANSWER, missing=HIDDEN)
        chat.step("/resume reading" + ENTER, NOTE_A, NOTE_B, C, RESULT, missing=[GROUP])
        chat.step(ALT_S, "Hidden", RESULT, missing=[*HIDDEN, C])
        chat.close()
        self.saved()
        self.assertEqual(self.cfg.read_bytes(), config)
        chat = self.r.start(LARGE, resume=True)
        rows = chat.wait(NOTE_A, NOTE_B, C, RESULT, missing=[GROUP])
        self.ordered(
            rows, TITLE_A, NOTE_A, READ, TITLE_B, NOTE_B, ANSWER, C, REPLY, RESULT
        )
        chat.step("/thinking auto" + ENTER, "2 parts", "1 part", missing=[*VISIBLE, C])
        self.r.ask("再核对一次", "核对完毕。", "核对完毕。")
        self.requests(7)
        self.assertEqual(assistants(self.server.posts[-1]), ["", ANSWER, REPLY, RESULT])

    def test_legacy(self):
        self.r.seed(5)
        chat = self.r.start(LARGE, resume=True)
        for mode in ("Expanded", "Hidden", "Auto"):
            chat.step(ALT_S, mode, "Anchor005 complete", missing=[GROUP])
        chat.close()
        self.assertTrue(all("summaries" not in m for m in self.r.saved()["messages"]))
        self.requests(0)

    def test_anchors(self):
        chat = self.r.start(SMALL)
        self.one()
        long_answer = "\n\n".join(f"记录-{i:02} 本地时间" for i in range(60))
        self.r.ask(MORE, long_answer, "记录-59")
        anchor = "记录-26"
        before = chat.step(reading.FIND + anchor + ENTER, anchor, "Latest")
        chat.step(DRAFT, anchor, DRAFT)
        for mode in ("Expanded", "Hidden", "Auto"):
            rows = chat.step(ALT_S, anchor, DRAFT, mode, missing=["记录-59"])
            self.assertEqual(line(before, anchor), line(rows, anchor))
        chat.step(ESC, "i edit")
        chat.step("g", "Turn 1/2", GROUP, READ)
        chat.step(ALT_S, "Turn 1/2", NOTE_A, NOTE_B, READ)
        chat.step(ALT_S, "Turn 1/2", READ, ANSWER, missing=[*HIDDEN, "记录-59"])
        chat.step("i", DRAFT, missing=["i edit"])
        chat.click("Latest", DRAFT, "记录-59", missing=["记录-26"])
        self.requests(3)

    def test_keys_and_copy(self):
        chat = self.r.start((120, 42))
        self.one()
        chat.step(F1, "Keyboard shortcuts", "Ctrl+O", "Alt+S", "Ctrl+T")
        chat.step(ESC, ANSWER, missing=["Keyboard shortcuts"])
        chat.step(CTRL_K + "thinking", "Command", "/thinking", "Alt+S")
        chat.step(ESC, ANSWER, missing=["Command"])
        chat.step(CTRL_T, "Models", "This session only")
        chat.step(ESC, GROUP, ANSWER, missing=["Models"])
        chat.step(CTRL_O, "Tools · Detailed", GROUP, READ, RAW)
        for mode in ("auto", "expanded", "hidden"):
            chat.step("/thinking " + mode + ENTER, mode.title(), READ, RAW, ANSWER)
            chat.step(ESC, "i edit")
            self.assertEqual(self.r.copy("n"), ANSWER)
            chat.step(ESC, ANSWER, missing=["i edit"])
            chat.step("/answer" + ENTER, "Answer", ANSWER)
            self.assertEqual(self.r.copy(), ANSWER)
            chat.step(ESC, ANSWER, missing=["Answer"])
        chat.step(CTRL_O, "Tools · Compact", READ, ANSWER, missing=[RAW, *HIDDEN])
        self.requests(2)

    def test_no_reexecution(self):
        count = self.r.project / "count.txt"
        (self.r.project / "count.cmd").write_text("@echo off\necho ran>>count.txt\n")
        self.cfg.write_text(
            self.cfg.read_text(encoding="utf8").replace(
                "allow_commands = []", 'allow_commands = ["call count.cmd"]'
            ),
            encoding="utf8",
        )
        chat = self.r.start(LARGE)
        for gate in self.delayed(
            summary(C), tool("run_command", command="call count.cmd")
        ):
            gate.set()
        self.r.ask("记一次", "记录完成。", "记录完成。", "1 part")
        chat.step(ALT_S, C, "Expanded")
        chat.step(ALT_S, "Hidden", "记录完成。", missing=[GROUP, C])
        chat.step(ALT_S, "Auto", "1 part")
        chat.click(GROUP, C)
        chat.click(C, "1 part")
        chat.close()
        self.r.start(LARGE, resume=True).wait("1 part", "记录完成。")
        self.assertEqual(count.read_text().splitlines(), ["ran"])
        self.requests(2)


if __name__ == "__main__":
    unittest.main(verbosity=2)
