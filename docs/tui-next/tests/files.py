"""Issue #24. Exercise file operations in a private Windows ConPTY and NTFS folder.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/files.py
Pass --record to capture complete screens or --compare to replay those captures.
"""

import _winapi
import ctypes
import json
import re
import sys
import unittest
from contextlib import contextmanager
from pathlib import Path

from permissions import move, write
from reading import FIND, LEFT, RIGHT
from recovery import tool
from terminal import ENTER, ESC
from wcwidth import wcswidth

import tools

NAMES = ["config.py", "zeta.py", "missing.py", "alpha.py", "cache.py", "reader.py"]
EXISTING = [name for name in NAMES if name != "missing.py"]
SCOPE = 'Search "timeout" in src (*.py)'
TOTAL = "10 matches in 5 files"
MORE = "7 more matches"
DONE = "Saved changes."
TARGET = "src/config.py"


def body(name, timeout=15):
    return f"# {name}\ntimeout = {timeout}\n\nvalue = timeout\n"


def read(name, **args):
    return tool("read_file", path=f"src/{name}", **args)


def search(pattern="timeout", path="src", **args):
    return tool("search_files", pattern=pattern, path=path, glob="*.py", **args)


def results(post):
    return [m for m in post if m["role"] == "tool"]


@contextmanager
def pause_read(path):
    """Hold an exclusive oplock on one test file, until a second reader arrives.

    Windows keeps the other open pending until the lock owner closes its handle.
    This lets us check the scheduler without racing file I/O or adding sleeps.
    """
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    overlapped = 0x40000000
    handle = _winapi.CreateFile(str(path), 0x80000000, 7, 0, 3, overlapped, 0)
    request = ctypes.create_string_buffer(32)  # OVERLAPPED on Win64
    size = ctypes.c_uint()
    try:
        # FSCTL_REQUEST_OPLOCK_LEVEL_1 completes asynchronously.
        ok = kernel.DeviceIoControl(
            ctypes.c_void_p(handle),
            0x90000,
            None,
            0,
            None,
            0,
            ctypes.byref(size),
            request,
        )
        if not ok and ctypes.get_last_error() != 997:  # ERROR_IO_PENDING
            raise ctypes.WinError(ctypes.get_last_error())
        yield
    finally:
        _winapi.CloseHandle(handle)


class Files(unittest.TestCase):
    def setUp(self):
        self.fixture = tools.Tools()
        self.addCleanup(self.fixture.doCleanups)
        self.fixture.setUp()
        self.r = self.fixture.r
        self.server = self.fixture.server
        self.src = self.r.project / "src"
        self.src.mkdir()
        for name in EXISTING:
            (self.src / name).write_text(body(name), encoding="utf8", newline="\n")
        self.config = self.src / "config.py"

    def start(self, size=tools.LARGE):
        self.chat = self.fixture.start(size, truecolor=True)
        return self.chat

    def run_tools(self, *actions):
        self.r.tools(*actions)
        return self.r.ask("Inspect the project", "Done.", "Done.")

    def verify_calls(self, rounds):
        posts = self.server.posts
        self.assertEqual(len(posts), 1 + len(rounds))
        for post, actions in zip(posts[1:], rounds):
            assistant = next(m for m in reversed(post) if m.get("tool_calls"))
            expected = [a["tool_calls"][0]["function"] for a in actions]
            calls = assistant["tool_calls"]
            self.assertEqual(
                [c["function"]["name"] for c in calls], [e["name"] for e in expected]
            )
            for call, spec in zip(calls, expected):
                self.assertEqual(
                    json.loads(call["function"]["arguments"]),
                    json.loads(spec["arguments"]),
                )
            outputs = results(post)[-len(actions) :]
            self.assertEqual(
                [m["tool_call_id"] for m in outputs], [c["id"] for c in calls]
            )
        return [m["content"] for m in results(posts[-1])]

    def workflow(self, size):
        chat = self.start(size)
        updated = body("config.py", 30)
        rounds = [[read(n) for n in NAMES], [search()], [write(TARGET, updated)]]
        for actions in rounds:
            self.r.tools(*actions)
        self.server.script.append((DONE, "gate"))
        live = chat.step(
            "Adjust configuration" + ENTER,
            "Thinking",
            "■",
            "- timeout = 15",
            "+ timeout = 30",
        )
        self.fixture.capture(size, "Writing", live)
        self.server.gate.set()
        done = chat.wait(DONE, TOTAL, MORE, "Undo", missing=["Thinking", "■"])
        self.fixture.capture(size, "Finished", done)
        text = "\n".join(done)
        self.assertRegex(text, r"Read 5 files.*1 failed.*6 total")
        self.assertRegex(text, r"Read src/missing\.py.*failed.*file not found")
        self.assertIn(SCOPE, text)
        self.assertRegex(text, r"src/config\.py.*\+1\s+-1")
        self.assertEqual(text.count("+1 -1"), 1)
        self.assertIn("View diff", text)
        self.assertEqual(self.config.read_text(), updated)
        # Check the three hits inside the search card, outside the read/write rows.
        excerpt = text.split(SCOPE)[1].split(MORE)[0]
        names = re.findall(r"\b\w+\.py\b", excerpt)
        self.assertEqual(len(set(names)), 3, excerpt)
        self.assertEqual(excerpt.count("timeout = 15"), 3)
        self.assertNotIn("value = timeout", excerpt)
        hits = [i for i, row in enumerate(done) if "timeout = 15" in row]
        self.assertEqual(len({done[i].index("timeout") for i in hits}), 1)
        for i in hits:
            keyword = chat.screen.buffer[i][done[i].index("timeout")]
            self.assertTrue(keyword.bold)
            self.assertNotEqual(
                keyword.fg, chat.screen.buffer[i][done[i].index("15")].fg
            )
        expanded = chat.click(
            "Read 5 files", "Read (6)", "src/zeta.py", "src/reader.py"
        )
        group = "\n".join(expanded).split("Read (6)")[1].split(SCOPE)[0]
        self.assertEqual(re.findall(r"\b\w+\.py\b", group), NAMES)
        self.assertIn("file not found", group)
        self.fixture.capture(size, "Read group", expanded)
        chat.click("Read (6)", "Read 5 files", missing=["src/zeta.py"])
        selected = chat.click(names[0], "value = timeout")
        self.assertEqual("\n".join(selected).count("value = timeout"), 1)
        self.fixture.capture(size, "One search file", selected)
        raw = self.verify_calls(rounds)
        self.assertEqual(len(raw), 8)
        for name, text in zip(NAMES, raw[:6]):
            if name == "missing.py":
                self.assertIn("missing.py", text)
                self.assertIn("os error 2", text)
            else:
                self.assertEqual(
                    text, f"1: # {name}\n2: timeout = 15\n3: \n4: value = timeout\n"
                )
        self.assertCountEqual(
            raw[-2].splitlines(),
            [
                f"{name}:{line}"
                for name in EXISTING
                for line in ("2: timeout = 15", "4: value = timeout")
            ],
        )
        self.assertIn(f"wrote {len(updated)} bytes", raw[-1])
        self.assertIn("src/config.py", raw[-1])
        chat.click("Full output", "alpha.py:2:", "zeta.py:4:")
        self.assertEqual(self.r.copy(), raw[-2])
        chat.step(ESC, "value = timeout", missing=["Copied"])
        chat.click(names[0], MORE, missing=["value = timeout"])
        chat.click("View diff", "-timeout = 15", "+timeout = 30")
        chat.step(ESC, DONE, "View diff")
        self.fixture.snapshot(
            f"workflow-{size[0]}", folder=Path(__file__).with_suffix("")
        )
        self.assertEqual(self.verify_calls(rounds), raw)

    def test_workflow_80(self):
        self.workflow(tools.SMALL)

    def test_workflow_120(self):
        self.workflow(tools.LARGE)

    def parallel(self, cancel):
        cfg = self.fixture.cfg
        cfg.write_text(
            cfg.read_text(encoding="utf8").replace(
                "[agent]", "[agent]\nmax_parallel_tools=2"
            ),
            encoding="utf8",
        )
        names = [*EXISTING, "worker.py"]
        (self.src / names[-1]).write_text(body(names[-1]))
        actions = [read(n) for n in names]
        chat = self.start(tools.SMALL)
        self.r.tools(*actions)
        self.server.script.append(("Finished.", "finish"))
        with pause_read(self.src / names[1]), pause_read(self.src / names[2]):
            with pause_read(self.src / names[0]):
                chat.step(
                    "Read the files" + ENTER,
                    "Read (6)",
                    "0/6 done",
                    "2 running",
                    "4 queued",
                    timeout=18,
                )
            chat.wait(
                "Read (6)",
                "1/6 done",
                "2 running",
                "3 queued",
                timeout=18,
            )
            if cancel:
                chat.step("\x03", "Task cancelled", "5 stopped", missing=["■"])
        if cancel:
            rows = chat.wait("Read 1 file", "5 stopped", missing=["queued", "running"])
            read_rows = [r for r in rows if ".py" in r]
            self.assertEqual(sum("cancelled" in r for r in read_rows), 2)
            self.assertEqual(sum("not started" in r for r in read_rows), 3)
            self.assertEqual(len(self.server.posts), 1)
        else:
            chat.wait("Finished.", "Read 6 files", missing=["running", "queued", "■"])
            raw = self.verify_calls([actions])
            self.assertEqual(
                [s.splitlines()[0] for s in raw], [f"1: # {n}" for n in names]
            )

    def test_parallel(self):
        self.parallel(False)

    def test_cancel(self):
        self.parallel(True)

    def test_blocked(self):
        chat = self.start()
        actions = [read(n) for n in EXISTING] + [read("../../not_allowed.py")]
        self.run_tools(*actions)
        chat.wait("Read 5 files", "6 total", "not_allowed.py", "sandbox")
        raw = self.verify_calls([actions])
        self.assertIn("outside the sandbox root", raw[-1])

    def test_no_match(self):
        chat = self.start()
        call = search("never-used")
        self.run_tools(call)
        chat.wait("no matches", missing=["failed", "truncated"])
        self.assertIn("no matches", self.verify_calls([[call]])[0])

    def test_search_error(self):
        chat = self.start()
        call = search(path="other")
        self.run_tools(call)
        chat.wait("failed", missing=["no matches"])
        self.assertIn("does not exist", self.verify_calls([[call]])[0])

    def test_truncated(self):
        chat = self.start()
        call = search(max_results=4)
        self.run_tools(call)
        chat.wait("4+ matches in 2+ files", "truncated")
        [raw] = self.verify_calls([[call]])
        self.assertIn("stopped at 4 hits", raw)
        chat.step("/last" + ENTER, "stopped at 4 hits")
        self.assertEqual(self.r.copy(), raw)

    def test_paths(self):
        chat = self.start(tools.SMALL)
        paths = []
        for parent in ("甲", "乙"):
            path = self.src / ("long_module_" * 7) / parent / "共享.py"
            path.parent.mkdir(parents=True)
            path.write_text("参数 = 1\n超时 = 参数\n", encoding="utf8")
            paths.append(path.relative_to(self.src))
        call = search("超时")
        rows = self.run_tools(call)
        screen = "\n".join(rows)
        self.assertIn("2 matches in 2 files", screen)
        for label in ("甲", "乙", "共享.py"):
            self.assertIn(label, screen)
        self.assertTrue(all(wcswidth(row) <= 80 for row in rows))
        [text] = self.verify_calls([[call]])
        for path in paths:
            self.assertIn(str(path), text)
        chat.step("/last" + ENTER, "超时")
        self.assertEqual(self.r.copy(), text)

    def test_review(self):
        chat = self.start()
        chat.step("/permission review" + ENTER, "Review")
        action = write(TARGET, body("config.py", 30))
        self.r.tools(action)
        self.server.script.append(("Declined.", "finish"))
        chat.step(
            "Propose changes" + ENTER,
            "Review changes",
            "config.py",
            "-timeout = 15",
            "+timeout = 30",
        )
        self.assertEqual(self.config.read_text(), body("config.py"))
        chat.step(ESC, "Declined.", "denied", "not written", missing=["Undo"])
        self.assertEqual(self.config.read_text(), body("config.py"))
        self.assertIn("NOT written", self.verify_calls([[action]])[0])

    def test_undo(self):
        chat = self.start()
        action = write(TARGET, body("config.py", 30))
        self.run_tools(action)
        chat.click("Undo", "y restore this task's files", "config.py")
        chat.step("y", "y confirm", "-timeout = 30", "+timeout = 15")
        self.assertEqual(self.config.read_text(), body("config.py", 30))
        chat.step("y", "Task #1 changes", missing=["y confirm", "y restore"])
        chat.step(
            ESC, "1 file reverted", "View diff", missing=["Undo", "Write src/config.py"]
        )
        chat.step(
            "/details detailed" + ENTER,
            "Write src/config.py",
            "undone",
            "1 file reverted",
        )
        self.assertEqual(self.config.read_text(), body("config.py"))
        self.verify_calls([[action]])

    def test_create_move_delete(self):
        chat = self.start()
        actions = [
            write("src/fresh.py", "created\n"),
            move("src/zeta.py", "src/moved.py"),
            tool("delete_file", path="src/cache.py"),
        ]
        self.r.tools(*actions)
        self.server.script.append(("Done.", "finish"))
        chat.step("Update the project" + ENTER, "Allow delete_file?", "src/cache.py")
        self.assertTrue((self.src / "cache.py").exists())
        chat.step(
            "y",
            "Done.",
            "4 files changed",
            "View diff",
            "Undo",
            missing=["■", "Move src/zeta.py"],
        )
        chat.step(
            "/details detailed" + ENTER,
            "Done.",
            "Create src/fresh.py",
            "Move src/zeta.py",
            "moved.py",
            "Delete src/cache.py",
            missing=["■"],
        )
        self.assertTrue((self.src / "fresh.py").is_file())
        self.assertTrue((self.src / "moved.py").is_file())
        self.assertFalse((self.src / "cache.py").exists())
        self.assertFalse((self.src / "zeta.py").exists())
        self.verify_calls([actions])

    def test_browse(self):
        chat = self.start(tools.SMALL)
        reads = [read(name, offset=2, limit=1) for name in NAMES]
        self.run_tools(*reads)
        chat.step(ESC, "i edit")
        chat.step("g" + ENTER, "Read (6)", "zeta.py:2+1")
        chat.step(" ", "Read 5 files")
        chat.step(ESC, missing=["i edit"])
        chat.step(FIND + "zeta.py", "Find zeta.py", "read_file src/zeta.py:2+1")
        chat.step(ENTER, "src/zeta.py:2+1", "Read (6)", missing=["Find zeta.py"])
        self.assertIn("2: timeout = 15", self.verify_calls([reads])[1])

    def test_keyboard_search(self):
        chat = self.start(tools.SMALL)
        self.run_tools(search())
        # Scroll the entire result out of view before navigating back by keyboard.
        self.r.ask("More", "\n\n".join(f"Line {i}" for i in range(32)), "Line 31")
        self.assertNotIn(TOTAL, "\n".join(chat.rows()))
        chat.step(ESC, "i edit")
        chat.step("g" + RIGHT, TOTAL, "▾ alpha.py", "value = timeout", "Latest")
        chat.step(RIGHT, "▾ cache.py", "6 more matches")
        before = chat.step(LEFT, "▾ alpha.py", "▸ cache.py")
        chat.step("e", "alpha.py:2:", "zeta.py:4:")
        self.assertEqual(chat.step(ESC, TOTAL, "Latest"), before)
        self.assertEqual(len(self.server.posts), 3)

    def test_find_hidden_match(self):
        chat = self.start(tools.SMALL)
        rows = self.run_tools(search())
        self.assertNotIn("zeta.py", "\n".join(rows))
        chat.step(FIND + "zeta.py", "Find zeta.py")
        chat.step(ENTER, "▾ zeta.py", "value = timeout", missing=["Find zeta.py"])
        self.assertEqual(len(self.server.posts), 2)


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
