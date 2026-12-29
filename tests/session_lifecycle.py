"""Windows ConPTY regression tests. Build with cargo build, then run
uv run --python 3.12 --with pywinpty --with pyte python tests/session_lifecycle.py
Pass Sessions.test_project etc. to run a single scenario.
"""
import json
import os
import subprocess
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pyte
from winpty import PtyProcess

EXE = Path(os.environ.get("KAZI_TEST_EXE", Path(__file__).resolve().parents[1] / "target/debug/kazi.exe")).resolve()


class Model(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b'{"data":[{"id":"local"}]}')

    def do_POST(self):
        messages = json.loads(self.rfile.read(int(self.headers["Content-Length"])))["messages"]
        self.server.requests.append(messages)
        last = messages[-1]
        if last.get("content") == "hold":
            self.server.release.wait(12)
        delta = {"role": "assistant", "content": "test answer"}
        reason = "stop"
        if last.get("role") == "user" and last.get("content") == "write test":
            call = {"name": "write_file", "arguments": json.dumps(
                {"path": "sample.txt", "content": "KZ42"}
            )}
            delta = {"role": "assistant", "tool_calls": [
                {"id": "w1", "index": 0, "type": "function", "function": call}
            ]}
            reason = "tool_calls"
        chunk = {"choices": [{"index": 0, "delta": delta, "finish_reason": reason}]}
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        self.wfile.write(f"data: {json.dumps(chunk)}\n\ndata: [DONE]\n\n".encode())


class Window:
    def __init__(self, cwd, args, env):
        self.screen = pyte.Screen(128, 38)
        self.stream = pyte.Stream(self.screen)
        self.proc = PtyProcess.spawn([str(EXE), "chat", *args], cwd=str(cwd),
                                     env=env, dimensions=(38, 128))
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        while True:
            try:
                self.stream.feed(self.proc.read(8192))
            except (EOFError, OSError):
                return

    def view(self):
        return "\n".join(row.rstrip() for row in self.screen.display)

    def wait(self, predicate):
        end = time.monotonic() + 12
        while time.monotonic() < end:
            try:
                if predicate():
                    return
            except (FileNotFoundError, json.JSONDecodeError):
                pass
            time.sleep(0.08)
        raise AssertionError(self.view())

    def see(self, text):
        self.wait(lambda: text.lower() in self.view().lower())

    def key(self, text):
        self.proc.write(text)
        time.sleep(0.25)

    def send(self, text):
        self.key(text)
        self.key("\r")

    def exit(self):
        self.key("\x03")
        # PtyProcess.isalive() marks the wrapper closed before close() can
        # release its sockets. Poll the ConPTY handle directly instead.
        self.wait(lambda: not self.proc.pty.isalive())

    def close(self):
        self.proc.close(force=True)


class Sessions(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.a, self.b = self.root / "alpha", self.root / "beta"
        for project in (self.a, self.b):
            project.mkdir()
            (project / "KAZI.md").write_text("instruction-" + project.name)
            (project / "sample.txt").write_text("original")
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Model)
        self.server.requests = []
        self.server.release = threading.Event()
        self.addCleanup(self.server.release.set)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        config = self.root / "config.toml"
        config.write_text(f"""provider="local"
[providers.local]
type="openai"
model="local"
api_key_env="KAZI_TEST_KEY"
base_url="http://127.0.0.1:{self.server.server_port}/v1"
[tools]
sandbox_root="."
""")
        self.env = dict(os.environ, KAZI_CONFIG=str(config), KAZI_TEST_KEY="local",
                        KAZI_STATE_DIR=str(self.root / "state"), NO_PROXY="127.0.0.1",
                        KAZI_PROVIDER="local", KAZI_MODEL="local")
        self.store = self.root / "state/sessions"

    def window(self, cwd, *args):
        win = Window(cwd, args, self.env)
        self.addCleanup(win.close)
        win.see(cwd.name)
        return win

    def data(self, name="topic"):
        return json.loads((self.store / f"{name}.json").read_bytes())

    def test_lifecycle(self):
        win = self.window(self.a, "same")
        win.send("/new same")
        win.wait(lambda: self.data("same-2"))
        win.send("/new same")
        win.wait(lambda: self.data("same-3"))
        win.send("third")
        win.wait(lambda: len(self.data("same-3")["messages"]) == 2)
        win.send("/rename renamed")
        win.wait(lambda: self.data("same-3")["meta"]["title"] == "renamed")
        self.assertFalse((self.store / "renamed.json").exists())
        win.send("/clear")
        win.wait(lambda: "third" not in win.view())
        win.send("/clear")
        win.see("third")
        win.send("/branch child")
        win.see("New branch")
        self.assertFalse((self.store / "child.json").exists())
        win.key("\x1b")
        win.key("\x1b")
        win.exit()
        old = self.window(self.a, "--resume", "same-2")
        old.exit()
        latest = self.window(self.a, "--continue")
        latest.see("third")
        latest.exit()
        for name in ("sam", "missing"):
            run = subprocess.run([EXE, "chat", "--resume", name], env=self.env, cwd=self.a,
                                 capture_output=True, timeout=12)
            self.assertNotEqual(run.returncode, 0)
            self.assertIn(name.encode(), run.stderr + run.stdout)
            if name == "sam":
                self.assertIn(b"same-2", run.stderr + run.stdout)
            self.assertFalse((self.store / f"{name}.json").exists())

    def test_windows(self):
        for order in ("old-first", "new-first"):
            one = self.window(self.a, order)
            one.send("first")
            one.wait(lambda: len(self.data(order)["messages"]) == 2)
            one.send("/queue persist on")
            one.wait(lambda: (self.store / f"{order}.state/queue.json").exists())
            two = self.window(self.a, "--resume", order)
            two.see("first")
            one.send("second")
            one.wait(lambda: len(self.data(order)["messages"]) == 4)
            one.key("draft text")
            queue = self.store / f"{order}.state/queue.json"
            one.wait(lambda: json.loads(queue.read_bytes())["data"]["draft"] == "draft text")
            saved = [self.store / f"{order}.json", queue, queue.parent / "tasks.json"]
            before = [(file.read_bytes(), file.stat().st_mtime_ns) for file in saved]
            if order == "old-first":
                two.exit()
                one.exit()
            else:
                one.exit()
                two.exit()
            self.assertEqual(before, [(file.read_bytes(), file.stat().st_mtime_ns) for file in saved])
            self.assertEqual(len(self.data(order)["messages"]), 4)
            tasks = json.loads((self.store / f"{order}.state/tasks.json").read_bytes())
            self.assertEqual(len(tasks["data"]), 2)
            reopened = self.window(self.a, "--resume", order)
            reopened.see("second")
            reopened.see("draft text")
            reopened.exit()

    def test_conflict(self):
        one = self.window(self.a, "topic")
        one.send("first")
        one.wait(lambda: len(self.data()["messages"]) == 2)
        two = self.window(self.a, "--resume", "topic")
        two.see("first")
        one.send("second")
        one.wait(lambda: len(self.data()["messages"]) == 4)
        two.send("independent")
        two.see("/saveas")
        two.send("/save")
        two.see("/saveas")
        two.send("/saveas local-copy")
        two.wait(lambda: len(self.data("local-copy")["messages"]) == 4)
        self.assertEqual(self.data("local-copy")["messages"][2]["content"], "independent")
        self.assertEqual(self.data()["messages"][2]["content"], "second")
        two.send("/resume topic")
        two.see("second")
        one.send("third")
        one.wait(lambda: len(self.data()["messages"]) == 6)
        two.send("discard me")
        two.see("/saveas")
        two.send("/reload")
        two.see("discard local changes")
        two.key("\x1b")
        two.see("discard me")
        two.send("/reload")
        two.see("discard local changes")
        two.key("y")
        two.see("third")
        self.assertNotIn("discard me", two.view())
        self.assertEqual(self.data()["messages"][4]["content"], "third")
        one.exit()
        two.exit()

    def test_busy(self):
        one = self.window(self.a, "topic")
        one.send("original topic")
        one.wait(lambda: len(self.data()["messages"]) == 2)
        one.send("/new working")
        one.wait(lambda: self.data("working"))
        one.send("/queue persist on")
        queue = self.store / "working.state/queue.json"
        one.wait(lambda: queue.exists())
        one.send("hold")
        one.wait(lambda: len(self.server.requests) == 2)
        one.send("do not run")
        one.wait(lambda: len(json.loads(queue.read_bytes())["data"]["items"]) == 1)
        one.send("/find topic")
        one.see("Task running")
        one.key("\r")
        one.see("original topic")
        one.send("back again")
        one.wait(lambda: len(self.data()["messages"]) == 4)
        self.assertFalse(self.server.release.is_set())
        self.assertEqual(len(self.server.requests), 3)
        self.assertEqual(json.loads(queue.read_bytes())["data"]["items"][0]["text"], "do not run")
        self.server.release.set()
        one.wait(lambda: len(self.data("working")["messages"]) == 4)
        one.send("/resume working")
        one.see("do not run")
        self.assertEqual(len(self.server.requests), 4)
        self.assertEqual(self.server.requests[-1][-1]["content"], "do not run")
        one.key("\x03")
        one.see("Quit all")
        one.exit()

    def test_manage(self):
        one = self.window(self.a, "topic")
        one.send("manage me")
        one.wait(lambda: len(self.data()["messages"]) == 2)
        one.send("/new other")
        one.wait(lambda: self.data("other"))
        one.send("/find topic")
        one.see("manage me")
        one.key("\x1b[17~")  # F6
        one.see("Rename")
        one.send("retitled")
        one.wait(lambda: self.data()["meta"]["title"] == "retitled")
        one.key("\x1b[19~")  # F8
        export = self.a / "topic.md"
        one.wait(lambda: export.exists())
        self.assertIn("manage me", export.read_text(encoding="utf-8"))
        one.key("\x1b[18~")  # F7
        one.wait(lambda: self.data()["meta"]["archived"])
        for _ in range(3):
            one.key("\x1b[15~")  # F5
        one.see("Archived sessions")
        one.see("retitled")
        one.key("\x1b[18~")
        one.wait(lambda: not self.data()["meta"]["archived"])
        one.key("\x1b")
        one.exit()

    def test_project(self):
        one = self.window(self.a, "topic")
        one.send("first")
        one.wait(lambda: len(self.data()["messages"]) == 2)
        one.exit()
        two = self.window(self.b, "other")
        two.send("/resume topic")
        two.see("Saved project")
        two.key("p")
        two.see("Read-only preview")
        two.key("\x1b")
        two.key("\x1b")
        self.assertEqual(len(self.server.requests), 1)
        two.send("/resume topic")
        two.see("Saved project")
        two.key("o")
        two.see("first")
        two.send("write test")
        two.wait(lambda: len(self.server.requests) >= 3)
        two.wait(lambda: len(self.data()["messages"]) >= 6)
        prompt = self.server.requests[-1][0]["content"]
        self.assertIn(str(self.a), prompt)
        self.assertIn("instruction-alpha", prompt)
        self.assertNotIn("instruction-beta", prompt)
        self.assertEqual((self.a / "sample.txt").read_text(), "KZ42")
        self.assertEqual((self.b / "sample.txt").read_text(), "original")
        two.send("/new fresh")
        two.wait(lambda: self.data("fresh"))
        two.send("fresh question")
        two.wait(lambda: len(self.data("fresh")["messages"]) == 2)
        self.assertEqual(self.data("fresh")["meta"]["project"], str(self.a))
        self.assertIn("instruction-alpha", self.server.requests[-1][0]["content"])
        self.assertNotIn("instruction-beta", self.server.requests[-1][0]["content"])
        two.exit()
        copy = self.window(self.b, "--resume", "topic")
        copy.see("Saved project")
        copy.key("h")
        copy.send("check copy")
        copy.wait(lambda: len(self.data("topic-copy")["messages"]) == 8)
        self.assertIn("instruction-beta", self.server.requests[-1][0]["content"])
        self.assertEqual(self.data("topic-copy")["meta"]["project"], str(self.b))
        copy.exit()

    def test_branch(self):
        one = self.window(self.a, "topic")
        one.send("first question")
        one.wait(lambda: len(self.data()["messages"]) == 2)
        one.exit()
        two = self.window(self.b, "other")
        two.send("/find topic")
        two.see("first question")
        two.key("\x1bOS")  # F4
        two.see("Branch from topic")
        two.key("\t")
        two.key("\x1b[A")
        two.key("\r")
        two.see("New branch")
        two.key("child")
        two.key("\x1b")
        self.assertFalse((self.store / "child.json").exists())
        two.key("\r")
        two.see("New branch")
        two.send("child")
        two.wait(lambda: self.data("child"))
        two.see("first question")
        self.assertEqual(self.data("child")["messages"], [])
        self.assertEqual(self.data("child")["meta"]["project"], str(self.b))
        self.assertEqual(len(self.server.requests), 1)
        self.assertEqual((self.b / "sample.txt").read_text(), "original")
        two.key("\x15")
        two.exit()

    def test_project_unavailable(self):
        one = self.window(self.a, "topic")
        one.send("original chat")
        one.wait(lambda: len(self.data()["messages"]) == 2)
        one.exit()
        self.a.rename(self.root / "moved")
        two = self.window(self.b, "other")
        two.send("/resume topic")
        two.see("Saved project")
        two.key("o")
        two.see("Project unavailable")
        two.key("\x1b")
        two.key("\x1b")
        two.send("still here")
        two.wait(lambda: len(self.data("other")["messages"]) == 2)
        self.assertEqual(len(self.data()["messages"]), 2)
        self.assertIn("instruction-beta", self.server.requests[-1][0]["content"])
        self.assertEqual((self.b / "sample.txt").read_text(), "original")
        two.exit()

    def test_rewind(self):
        one = self.window(self.a, "topic")
        path = self.a / "sample.txt"
        one.send("write test")
        one.wait(lambda: len(self.data()["messages"]) == 4)
        self.assertEqual(path.read_text(), "KZ42")
        one.exit()
        one = self.window(self.a, "--resume", "topic")
        path.write_text("later independent edit")
        for change in ("cancel", "change", "confirm"):
            one.send("/rewind 1")
            one.see("Rewind")
            self.assertEqual(len(self.data()["messages"]), 4)
            one.key("\r")
            one.see("Files and chat")
            one.key("\x1b[B")
            one.key("\x1b[B")
            one.see("Later edit will be overwritten")
            one.see(path.read_text())
            if change == "cancel":
                one.key("\x1b")
                one.key("\x1b")
                self.assertEqual(path.read_text(), "later independent edit")
                continue
            if change == "change":
                path.write_text("edited again")
                one.key("\r")
                one.see("changed")
                self.assertEqual(path.read_text(), "edited again")
                one.key("\x1b")
                one.key("\x1b")
                continue
            one.key("\r")
        one.wait(lambda: not self.data()["messages"])
        self.assertEqual(path.read_text(), "original")
        self.assertEqual(len(self.data("topic-before-rewind")["messages"]), 4)
        one.key("\x15")
        one.send("/undo restore")
        one.see("edited again")
        one.key("y")
        one.wait(lambda: path.read_text() == "edited again")


if __name__ == "__main__":
    unittest.main(verbosity=2)
