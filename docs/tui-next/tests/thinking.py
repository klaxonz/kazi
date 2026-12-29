"""Issue #29. Real Windows ConPTY with a loopback, step-controlled OpenAI stream.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/thinking.py
Use --record to refresh the six-stage screens, --compare to check them.
"""

import json
import re
import sys
import unittest
from pathlib import Path

import reading
import waiting
from recovery import assistants, tool, users
from terminal import ENTER, ESC
from turns import COLORS, LARGE, SMALL, line
from wcwidth import wcswidth

QUESTION = "查一下 sync.txt，同步超时是多少？"
TITLE_A, TITLE_B = "核对同步配置", "确认超时值"
NOTE_A = "读取 sync.txt，确认同步超时的设置。"
NOTE_B = "已读到 timeout = 15，正在核对单位。"
FIRST, LAST = "同步超时为 15 秒，", "配置在 sync.txt 中。"
ANSWER = FIRST + LAST
MORE, REPLY = "需要重启吗？", "文件中未说明是否需要重启。"
READ = "Read sync.txt"
GROUP = "Thinking summary"
STARS = "✳✴✶"
SPIN = re.compile(r"(?m)^     [✳✴✶*|/\\-] ")
IDLE = ["Thinking…", "Thinking...", "Running", "■", "[x]"]
SNAPSHOTS = Path(__file__).with_suffix("")


def summary(text):
    return {"reasoning_content": text}


class Thinking(unittest.TestCase):
    def setUp(self):
        fixture = waiting.Waiting()
        self.addCleanup(fixture.doCleanups)
        fixture.setUp()
        self.r = fixture.r
        self.delayed = fixture.delayed
        self.posts = fixture.posts
        (self.r.project / "sync.txt").write_text("timeout = 15", encoding="utf8")
        with (self.r.home / "config.toml").open("a", encoding="utf8") as f:
            f.write(f'\n[models."local/{reading.MODELS[0]}"]\n')
            f.write("reasoning_content_is_summary = true\n")

    def flow(self):
        return (
            *self.delayed(
                summary("**核对"),
                summary("同步配置**\n" + NOTE_A),
                tool("read_file", path="sync.txt"),
            ),
            *self.delayed(
                summary(f"**{TITLE_B}**\n{NOTE_B}"),
                FIRST,
                LAST,
            ),
        )

    def ordered(self, rows, *tokens):
        screen = "\n".join(rows)
        for token in tokens:
            self.assertEqual(screen.count(token), 1, screen)
        positions = [line(rows, token) for token in tokens]
        self.assertEqual(positions, sorted(set(positions)), screen)
        return positions

    def replay(self, size, style):
        if style == "mono":
            with (self.r.home / "config.toml").open("a", encoding="utf8") as f:
                f.write('\n[ui]\ntheme = "mono"\n')
        chat = self.r.start(size, ascii_only=style == "ascii", truecolor=True)
        mono = style == "mono"
        p = COLORS["mono" if mono else "dark"]
        ascii_only = style != "dark"
        stop, label = ("[x]", "Thinking...") if ascii_only else ("■", "Thinking…")
        folded, ok = (">", "+") if ascii_only else ("▸", "✓")
        frames = []

        def capture(stage, rows, active=False):
            self.assertIn(QUESTION, rows[2])
            self.assertFalse(rows[3].strip())
            marks = SPIN.findall("\n".join(rows))
            self.assertEqual(len(marks), int(active), rows)
            frames.append(self.r.frame(size, style, stage, rows))

        def preview(rows, title, note):
            y = line(rows, title)
            self.assertEqual(rows[y][7:], title)
            self.assertIn(rows[y][5], "*" if ascii_only else STARS)
            self.assertEqual(rows[y + 1], "       " + note)
            buf = chat.screen.buffer
            self.assertEqual(buf[y][5].fg, p.focus)
            for j, start in ((y, 5), (y + 1, 7)):
                for x in range(start, wcswidth(rows[j])):
                    cell = buf[j][x]
                    if cell.data.strip():
                        self.assertEqual(cell.bg, p.base)
                        self.assertFalse(cell.italics)
                        if x >= 7:
                            self.assertEqual(cell.fg, p.sub)
            self.assertTrue(buf[y][7].bold)
            self.assertFalse(buf[y + 1][7].bold)
            return y

        head, note, read, after, first, end = self.flow()
        rows = chat.step(QUESTION + ENTER, label, stop, "2s")
        self.assertIn(label, rows[4])
        capture("Waiting", rows, active=True)
        head.set()
        note.set()
        rows = chat.wait(TITLE_A, NOTE_A, stop, missing=[label])
        self.assertEqual(preview(rows, TITLE_A, NOTE_A), 4)
        capture("Summary before read", rows, active=True)
        if not ascii_only:
            # A live preview still animates while the gateway sends no new bytes.
            old = rows[4][5]
            chat.wait(TITLE_A, NOTE_A, stop, predicate=lambda frame: old not in frame)
        read.set()
        rows = chat.wait(READ, label, stop, missing=[NOTE_A])
        self.ordered(rows, TITLE_A, READ, label)
        self.assertEqual(rows[4], f"     {folded} {TITLE_A}")
        self.assertEqual(self.posts[1][-1]["content"], "1: timeout = 15\n")
        after.set()
        rows = chat.wait(TITLE_B, NOTE_B, stop, missing=[label, NOTE_A])
        self.ordered(rows, TITLE_A, f"{ok} {READ}", TITLE_B, NOTE_B)
        preview(rows, TITLE_B, NOTE_B)
        capture("Summary after read", rows, active=True)
        first.set()
        hidden = [TITLE_A, NOTE_A, TITLE_B, NOTE_B]
        rows = chat.wait(GROUP, "2 parts", READ, FIRST, stop, missing=[label, *hidden])
        _, _, answer_row = self.ordered(rows, GROUP, READ, FIRST)
        self.assertTrue(rows[4].startswith(f"     {folded} {GROUP}"))
        self.assertEqual(rows[answer_row], "     " + FIRST)
        capture("Answer starts", rows)
        end.set()
        done = chat.wait(ANSWER, GROUP, "2 parts", READ, missing=[*IDLE, *hidden])
        self.assertEqual(done[:answer_row], rows[:answer_row])
        self.assertEqual(done[answer_row], "     " + ANSWER)
        capture("Completed", done)
        follow = self.r.ask(MORE, REPLY, REPLY)
        _, _, _, y, q, a = self.ordered(
            follow, QUESTION, GROUP, READ, ANSWER, MORE, REPLY
        )
        self.assertEqual((y, a), (answer_row, q + 2))
        self.assertFalse(follow[q + 1].strip())
        capture("Follow-up without summary", follow)

        self.assertEqual(len(self.posts), 3)
        self.assertEqual(users(self.posts[-1]), [QUESTION, MORE])
        self.assertEqual(assistants(self.posts[-1]), ["", ANSWER])
        self.assertEqual(assistants(self.r.saved()["messages"]), ["", ANSWER, REPLY])
        for text in hidden:
            self.assertNotIn(text, json.dumps(self.posts, ensure_ascii=False))

        def stable(text):
            # The exact spinner phase is arbitrary. Check its type before masking.
            return SPIN.sub("     * " if ascii_only else "     ✳ ", text)

        path = SNAPSHOTS / f"{size[0]}x{size[1]}-{style}.txt"
        text = stable("".join(frames))
        if reading.RECORD:
            path.parent.mkdir(exist_ok=True)
            path.write_text(text, encoding="utf8", newline="\n")
        if reading.COMPARE:
            self.assertEqual(text, path.read_text(encoding="utf8"))

    def test_small(self):
        self.replay(SMALL, "dark")

    def test_large(self):
        self.replay(LARGE, "dark")

    def test_ascii(self):
        self.replay(SMALL, "ascii")

    def test_mono(self):
        self.replay(SMALL, "mono")

    def test_expand(self):
        chat = self.r.start(SMALL)
        *progress, first, end = self.flow()
        for gate in progress:
            gate.set()
        chat.step(QUESTION + ENTER, TITLE_A, TITLE_B, READ, NOTE_B, missing=[NOTE_A])
        chat.click(TITLE_A, NOTE_A, NOTE_B, "■")
        first.set()
        chat.wait(NOTE_A, NOTE_B, FIRST, "■", missing=[GROUP])
        end.set()
        expanded = chat.wait(NOTE_A, NOTE_B, ANSWER, missing=[GROUP, *IDLE])
        self.ordered(expanded, TITLE_A, NOTE_A, READ, TITLE_B, NOTE_B, ANSWER)
        folded = chat.click(
            TITLE_A, GROUP, "2 parts", READ, ANSWER, missing=[NOTE_A, NOTE_B]
        )
        self.assertEqual(chat.click(GROUP, NOTE_A, NOTE_B, ANSWER), expanded)
        self.assertEqual(chat.click(TITLE_B, GROUP), folded)
        chat.step(ESC, "i edit")
        chat.step("g" + ENTER, NOTE_A, NOTE_B, READ, ANSWER)
        chat.step(ENTER, GROUP, "2 parts", missing=[NOTE_A, NOTE_B])
        chat.step(ESC, missing=["i edit"])
        chat.step("/answer" + ENTER, "Answer", ANSWER)
        self.assertEqual(self.r.copy(), ANSWER)

    def test_long_without_title(self):
        chat = self.r.start(SMALL)
        parts = [
            "继续核对本地配置、默认配置和命令行传入的参数。" * 6 + f"进度{i}。"
            for i in range(10)
        ]
        *chunks, answer = self.delayed(
            *({"reasoning_summary": part} for part in parts), ANSWER
        )
        chat.step(QUESTION + ENTER, "Thinking…")
        for i, gate in enumerate(chunks):
            gate.set()
            rows = chat.wait(f"进度{i}。", "■", missing=["Thinking…", GROUP, "Running"])
            self.assertIn(QUESTION, rows[2])
            self.assertIn(rows[4][5], STARS)
            self.assertEqual(len(SPIN.findall("\n".join(rows))), 1)
            tail = line(rows, f"进度{i}。")
            self.assertLessEqual(tail, 5)
            self.assertFalse(any(rows[tail + 1 : -2]), rows)
            self.assertTrue(
                all(wcswidth(row) <= SMALL[0] - 3 for row in rows[4 : tail + 1])
            )
        answer.set()
        done = chat.wait("1 part", ANSWER, missing=["进度", *IDLE])
        self.ordered(done, QUESTION, GROUP, ANSWER)
        self.assertEqual(assistants(self.r.saved()["messages"]), [ANSWER])

    def test_parallel_and_consecutive(self):
        chat = self.r.start(SMALL)
        gates = []
        for batch in range(2):
            calls = []
            for i in range(3):
                path = f"config{batch}-{i}.txt"
                (self.r.project / path).write_text(
                    f"value = {batch}{i}", encoding="utf8"
                )
                call = tool("read_file", path=path)["tool_calls"][0]
                calls.append(dict(call, index=i, id=f"read-{batch}-{i}"))
            gates.append(
                self.delayed(summary(f"检查批次{batch}"), {"tool_calls": calls})
            )
        after, answer = self.delayed(summary("各文件均已读取。"), "共读了六个文件。")
        chat.step(QUESTION + ENTER, "Thinking…")
        for i, (note, batch) in enumerate(gates):
            note.set()
            live = chat.wait(f"检查批次{i}", "■", missing=["Thinking…"])
            self.assertEqual(len(SPIN.findall("\n".join(live))), 1)
            batch.set()
            chat.wait(
                "Thinking…", "■", predicate=lambda _, n=i + 2: len(self.posts) == n
            )
        after.set()
        rows = chat.wait("各文件均已读取。", "■", missing=["Thinking…"])
        self.assertEqual(len(SPIN.findall("\n".join(rows))), 1)
        answer.set()
        done = chat.wait(
            "3 parts",
            "Read 6 files",
            "共读了六个文件。",
            missing=["检查批次", "各文件均已读取。", *IDLE],
        )
        self.ordered(done, QUESTION, GROUP, "Read 6 files", "共读了六个文件。")
        results = {
            m["tool_call_id"]: m["content"]
            for m in self.posts[-1]
            if m["role"] == "tool"
        }
        self.assertEqual(
            results,
            {
                f"read-{b}-{i}": f"1: value = {b}{i}\n"
                for b in range(2)
                for i in range(3)
            },
        )
        chat.click(GROUP, "检查批次0", "检查批次1", "各文件均已读取。")
        self.assertEqual(chat.click("检查批次0", "3 parts", "Read 6 files"), done)

    def test_scroll(self):
        self.r.seed(35)
        chat = self.r.start(SMALL, resume=True)
        head, note, read, after, first, end = self.flow()
        chat.step(QUESTION + ENTER, "Thinking…")
        head.set()
        note.set()
        chat.wait(NOTE_A, "■")
        anchor = "Anchor023 complete"
        before = chat.step(
            reading.FIND + "Anchor023" + ENTER, anchor, "Latest", "Running"
        )
        read.set()
        held = chat.wait(
            anchor,
            " new",
            "Running",
            missing=[TITLE_A, READ],
            predicate=lambda _: len(self.posts) == 2,
        )
        self.assertEqual(before[2:-4], held[2:-4])
        after.set()
        chat.click(" new", NOTE_B, READ, "■", missing=[anchor, "Running"])
        first.set()
        chat.wait(GROUP, READ, FIRST, "■", missing=[NOTE_B, "Latest"])
        end.set()
        chat.wait(GROUP, READ, ANSWER, missing=[*IDLE, "Latest", anchor])

    def interrupted(self, cancel):
        chat = self.r.start(LARGE)
        # A real connection held open after an SSE delta, then closed without [DONE].
        self.r.server.script.append((summary(NOTE_A), "hold"))
        chat.step(QUESTION + ENTER, NOTE_A, "■", missing=["Thinking…"])
        if cancel:
            chat.write("\x03")
            error = "Task cancelled"
        else:
            self.r.server.release.set()
            error = "Response interrupted"
        stopped = chat.wait(GROUP, "1 part", error, "/retry", missing=[*IDLE, NOTE_A])
        self.assertFalse(SPIN.search("\n".join(stopped)))
        self.assertNotIn("✓", "\n".join(stopped))
        self.r.server.release.set()
        chat.click(GROUP, NOTE_A, error)
        chat.click(NOTE_A, GROUP, error)
        retry, answer = self.delayed(summary(TITLE_B), ANSWER)
        chat.step("/retry" + ENTER, "Thinking…", "■")
        retry.set()
        active = chat.wait(TITLE_B, "■", missing=[NOTE_A, "Thinking…"])
        self.assertEqual(len(SPIN.findall("\n".join(active))), 1)
        answer.set()
        done = chat.wait(ANSWER, GROUP, "1 part", missing=[*IDLE, error, "2 parts"])
        self.ordered(done, QUESTION, GROUP, ANSWER)
        self.assertEqual([users(p) for p in self.posts], [[QUESTION], [QUESTION]])
        self.assertEqual(assistants(self.r.saved()["messages"]), [ANSWER])
        chat.click(GROUP, TITLE_B, ANSWER, missing=[NOTE_A])

    def test_cancel(self):
        self.interrupted(True)

    def test_disconnect(self):
        self.interrupted(False)

    def test_direct(self):
        chat = self.r.start(SMALL)
        rows = self.r.ask(QUESTION, ANSWER, ANSWER)
        self.assertEqual(rows[4], "     " + ANSWER)
        self.assertNotIn(GROUP, "\n".join(rows))
        for i, empty in enumerate(
            (summary(""), summary("   "), {"signature": "opaque"})
        ):
            prompt, text = f"复核{i}", f"核对完毕{i}"
            gate, reply = self.delayed(empty, text)
            gate.set()
            chat.step(prompt + ENTER, "Thinking…", missing=[GROUP])
            reply.set()
            rows = chat.wait(text, missing=[*IDLE, GROUP])
            y = line(rows, prompt)
            self.assertFalse(rows[y + 1].strip())
            self.assertEqual(rows[y + 2], "     " + text)


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
