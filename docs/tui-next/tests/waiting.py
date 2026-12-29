"""Issue #20. Replay controlled SSE phases through Windows ConPTY and actual Kazi.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/waiting.py
Add --record to update the four-stage terminal captures or --compare to verify them.
"""

import json
import re
import sys
import time
import unittest
from pathlib import Path
from threading import Event

import reading
from recovery import assistants, tool, users
from terminal import ENTER, ESC

QUESTION = "帮我检查一下这个项目"
FIRST = "项目中有三个模块。"
NEXT = "\n\n编译成功，正在检查测试结果。"
LAST = "\n\n全部测试通过。"
OLD = ["Waiting for model", "Receiving response"]
IDLE = [*OLD, "Thinking", "■", "[x]"]
RECORD = "--record" in sys.argv
COMPARE = "--compare" in sys.argv


class Stream(reading.Server):
    """Stop at each boundary until the terminal has actually shown the prior stage."""

    def do_POST(self):
        script = self.server.script
        if not script or script[0][1] != "steps":
            return super().do_POST()
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.posts.append(body["messages"])
        events, _ = script.popleft()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        try:
            self.wfile.write(b": connected\n\n")
            for i, (gate, text) in enumerate(events):
                if not gate.wait(40):
                    return
                delta = {"content": text} if isinstance(text, str) else text
                item = {"index": 0, "delta": {"role": "assistant", **delta}}
                if i == len(events) - 1:
                    item["finish_reason"] = (
                        "tool_calls" if "tool_calls" in delta else "stop"
                    )
                self.wfile.write(
                    ("data: " + json.dumps({"choices": [item]}) + "\n\n").encode()
                )
                self.wfile.flush()
            self.wfile.write(b"data: [DONE]\n\n")
        except OSError:
            # Cancellation or session close has already closed this connection.
            pass


class Waiting(unittest.TestCase):
    def setUp(self):
        self.r = reading.Reading()
        self.addCleanup(self.r.doCleanups)
        self.r.setUp()
        self.r.server.RequestHandlerClass = Stream
        self.posts = self.r.server.posts

    def delayed(self, *parts):
        gates = [Event() for _ in parts]
        for gate in gates:
            self.addCleanup(gate.set)
        self.r.server.script.append((list(zip(gates, parts)), "steps"))
        return gates

    def clean(self):
        for data in (self.r.saved(), self.posts):
            text = json.dumps(data, ensure_ascii=False)
            for phrase in [*OLD, "Thinking…", "Thinking..."]:
                self.assertNotIn(phrase, text)

    def stages(self, size, style):
        r = self.r
        if style == "mono":
            with (r.home / "config.toml").open("a", encoding="utf8") as cfg:
                cfg.write('\n[ui]\ntheme = "mono"\n')
        truecolor = size == (160, 27)
        chat = r.start(size, ascii_only=style == "ascii", truecolor=truecolor)
        stop = "■" if style == "dark" else "[x]"
        thinking = "Thinking…" if style == "dark" else "Thinking..."
        first, second, end = self.delayed(FIRST, NEXT, LAST)
        initial = chat.step(QUESTION + ENTER, QUESTION, stop, missing=OLD)
        self.assertIn(thinking, initial[4], initial)
        self.assertNotRegex(initial[4], r"\d+s")
        self.assertFalse(initial[-3].strip())
        # Observe actual changes before normalising the random spinner phase
        # for the text replay. The label stays in place throughout.
        marks, colours = set(), set()
        deadline = time.monotonic() + 1.2
        while time.monotonic() < deadline:
            rows = chat.rows()
            self.assertTrue(rows[4][7:].startswith(thinking), rows)
            self.assertIn(stop, rows[-1])
            marks.add(rows[4][5])
            colours.add(tuple(chat.screen.buffer[4][x].fg for x in range(7, 15)))
            time.sleep(0.05)
        self.assertGreater(len(marks), 1, marks)
        if truecolor:
            self.assertGreater(len(colours), 1)
            self.assertTrue(any(len(set(row)) > 1 for row in colours))
        frames = []

        def capture(stage, rows):
            self.assertIn(QUESTION, rows[2])
            self.assertFalse(rows[3].strip())
            self.assertTrue(rows[4].startswith("     ") and rows[4][5] != " ", rows[4])
            self.assertFalse(rows[-3].strip(), rows[-3:])
            frames.append(r.frame(size, style, stage, rows))

        waiting = chat.wait(thinking, "2s", stop, missing=OLD)
        self.assertEqual("\n".join(waiting).count(thinking), 1)
        capture("Waiting", waiting)
        self.assertEqual(users(self.posts[0]), [QUESTION])
        first.set()
        received = chat.wait(FIRST, stop, missing=[*OLD, "Thinking"])
        self.assertEqual(received[4].strip(), FIRST)
        capture("First text", received)
        if truecolor:
            # The old footer was delayed by one second. Keep the stream
            # open past that delay without sending another chunk.
            time.sleep(1.1)
            self.assertEqual(chat.rows(), received)
        second.set()
        more = chat.wait("正在检查", stop, missing=[*OLD, "Thinking"])
        self.assertEqual(received[4], more[4])
        self.assertEqual(more[6].strip(), NEXT.strip())
        capture("Streaming", more)
        end.set()
        done = chat.wait("全部测试通过", missing=IDLE)
        self.assertEqual(more[4:7], done[4:7])
        self.assertEqual(done[8].strip(), LAST.strip())
        capture("Completed", done)
        path = Path(__file__).with_suffix("") / f"{size[0]}x{size[1]}-{style}.txt"
        if RECORD:
            path.parent.mkdir(exist_ok=True)
            path.write_text("".join(frames), encoding="utf8", newline="\n")
        if COMPARE:

            def stable(screen):
                # Only the spinner phase is nondeterministic.
                return re.sub(r"(?m)^(     )\S(?= Thinking)", r"\1*", screen)

            self.assertEqual(
                stable("".join(frames)), stable(path.read_text(encoding="utf8"))
            )

    def test_delayed(self):
        self.stages((160, 27), "dark")
        r = self.r
        answer = FIRST + NEXT + LAST
        self.assertEqual(assistants(r.saved()["messages"]), [answer])
        r.chat.step("/answer" + ENTER, "Answer", "全部测试通过")
        self.assertEqual(r.copy(), answer)
        r.chat.step(ESC, QUESTION, missing=["Answer"])
        r.ask("复核", "复核通过。", "复核通过。")
        self.assertEqual(assistants(self.posts[-1]), [answer])
        self.clean()

    def test_narrow(self):
        self.stages((60, 20), "dark")

    def test_mono(self):
        self.stages((80, 24), "mono")

    def test_ascii(self):
        self.stages((80, 24), "ascii")

    def test_immediate(self):
        self.r.start((160, 27))
        rows = self.r.ask(QUESTION, FIRST, FIRST)
        self.assertEqual(rows[4], "     " + FIRST)
        self.assertFalse(rows[3].strip() or rows[5].strip())
        self.assertNotIn("Thinking", "\n".join(rows))
        self.clean()

    def test_queue(self):
        chat = self.r.start()
        [one] = self.delayed("first complete")
        [two] = self.delayed("second complete")
        chat.step("first question" + ENTER, "Thinking", "■")
        queued = chat.step("second question" + ENTER, "1 waiting", "Thinking", "■")
        self.assertEqual("\n".join(queued).count("Thinking"), 1)
        self.assertEqual(len(self.posts), 1)
        one.set()
        active = chat.wait(
            "first complete",
            "second question",
            "Thinking",
            "■",
            missing=["1 waiting", *OLD],
        )
        prompt = next(i for i, line in enumerate(active) if "second question" in line)
        self.assertIn("Thinking", active[prompt + 2])
        self.assertEqual("\n".join(active).count("Thinking"), 1)
        two.set()
        rows = chat.wait("second complete", missing=IDLE)
        self.assertEqual(rows[prompt + 2].strip(), "second complete")
        self.assertEqual(
            [users(p) for p in self.posts],
            [["first question"], ["first question", "second question"]],
        )
        self.clean()

    def test_cancel(self):
        chat = self.r.start()
        [late] = self.delayed("too late")
        chat.step(QUESTION + ENTER, "Thinking", "■")
        chat.step("/mo", "/model", "■")
        chat.click("■", "Task cancelled", "/mo", missing=IDLE)
        late.set()
        chat.close()
        self.assertNotIn("too late", json.dumps(self.r.saved()))
        chat = self.r.start(resume=True)
        chat.wait("Task cancelled", missing=[*IDLE, "too late"])
        self.clean()

    def test_failure_retry(self):
        chat = self.r.start()
        self.r.server.script.append((None, "reject"))
        chat.step(QUESTION + ENTER, "HTTP 400", "/retry", missing=IDLE)
        [retry] = self.delayed("retry succeeded")
        chat.step("/retry" + ENTER, "Thinking", "■", missing=OLD)
        retry.set()
        chat.wait("retry succeeded", missing=IDLE)
        self.assertEqual([users(p) for p in self.posts], [[QUESTION]] * 2)
        chat.step("/new fresh" + ENTER, "fresh", missing=[*IDLE, "retry succeeded"])
        chat.step("/resume reading" + ENTER, "retry succeeded", missing=IDLE)
        self.clean()

    def test_history(self):
        r = self.r
        r.seed(50)
        chat = r.start((160, 27), resume=True)
        r.submit_edit()
        [release] = self.delayed("finished at bottom")
        chat.step(QUESTION + ENTER, "Thinking", "■")
        chat.step(
            reading.FIND + "Anchor023" + ENTER,
            "Anchor023 complete",
            "Latest",
            "Running",
            "■",
            missing=["Thinking", *OLD],
        )
        r.resize((80, 24), "Anchor023 complete", "Running", "Latest", "■")
        r.resize((160, 27), "Anchor023 complete", "Running", "Latest", "■")
        chat.step(
            reading.SIDEBAR, "Workspace", "Anchor023 complete", "Running", "Latest", "■"
        )
        chat.step("保留草稿", "保留草稿", "Anchor023 complete", "Running", "■")
        rows = chat.click(
            "Latest", "Thinking", "保留草稿", "■", missing=["Running", "Latest", *OLD]
        )
        self.assertEqual("\n".join(rows).count("Thinking"), 1)
        release.set()
        chat.wait("finished at bottom", "保留草稿", missing=[*IDLE, "Running"])
        self.clean()

    def test_tools(self):
        r = self.r
        cfg = r.home / "config.toml"
        cfg.write_text(
            cfg.read_text(encoding="utf8").replace(
                "allow_commands = []", 'allow_commands = ["call hold.cmd"]'
            ),
            encoding="utf8",
        )
        chat = r.start((120, 38))  # Leave room for the shell audit receipt.
        (r.project / "hold.cmd").write_text(
            f'@echo off\n"{sys.executable}" -S hold.py\n', encoding="utf8"
        )
        (r.project / "hold.py").write_text(
            "from pathlib import Path\nimport time\n"
            "Path('started').touch()\n"
            "for i in range(300):\n"
            "    if Path('finish').exists(): break\n"
            "    time.sleep(0.05)\n"
            "print('COMMAND_DONE')\n",
            encoding="utf8",
        )
        r.tools(tool("run_command", command="call hold.cmd"))
        [next_tool] = self.delayed(tool("read_file", path="hold.py"))
        answer, finish = self.delayed("verified tools", ".")
        chat.step(
            "run both" + ENTER,
            "hold.cmd",
            "■",
            missing=["Thinking", *OLD],
            predicate=lambda _: (r.project / "started").exists(),
        )
        (r.project / "finish").touch()
        chat.wait("Thinking", "hold.cmd", "■", missing=OLD)
        next_tool.set()
        waiting = chat.wait(
            "hold.py",
            "Thinking",
            "■",
            missing=OLD,
            predicate=lambda _: len(self.posts) == 3,
        )
        self.assertEqual("\n".join(waiting).count("Thinking"), 1)
        answer.set()
        first = chat.wait("verified tools", "■", missing=["Thinking", *OLD])
        y = next(i for i, s in enumerate(waiting) if "Thinking" in s)
        self.assertEqual(first[y], "     verified tools")
        finish.set()
        done = chat.wait("verified tools", missing=IDLE)
        self.assertEqual(done[y], "     verified tools.")
        outputs = [m["content"] for m in self.posts[-1] if m["role"] == "tool"]
        self.assertEqual(len(outputs), 2)
        self.assertIn("COMMAND_DONE", outputs[0])
        self.assertIn("from pathlib", outputs[1])
        self.clean()


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
