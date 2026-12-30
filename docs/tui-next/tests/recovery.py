"""Issue #12. Replay interrupted tasks against a loopback streaming provider.

Build Kazi and run with the same Python environment as composer.py. Append
Recovery.test_partial_restart to run just the continuation scenario.
"""

import json
import os
import tempfile
import unittest
from collections import deque
from http.server import ThreadingHTTPServer
from pathlib import Path
from threading import Event, Thread

from application import ALLOW_CATALOG, MODELS, Fixture
from terminal import BINARY, ENTER, ESC, Chat, write_config

INTERRUPT, CLEAR, LEFT = "\x03", "\x15", ESC + "[D"


def tool(name, **args):
    return {
        "tool_calls": [
            {
                "id": "call-1",
                "index": 0,
                "type": "function",
                "function": {"name": name, "arguments": json.dumps(args)},
            }
        ]
    }


class Provider(Fixture):
    """One scripted event per request. Missing responses are an error."""

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.posts.append(body["messages"])
        if not self.server.script:
            self.data(400, {"error": {"message": "Unexpected request"}})
            return
        delta, end = self.server.script.popleft()
        if end == "gate":
            self.server.gate.wait(30)
            end = "finish"
        if end == "reject":
            self.data(400, {"error": {"message": "Invalid parameter"}})
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        if isinstance(delta, str):
            delta = {"content": delta}
        choice = {"index": 0, "delta": {"role": "assistant", **delta}}
        if end == "finish":
            choice["finish_reason"] = "tool_calls" if "tool_calls" in delta else "stop"
        self.wfile.write(
            ("data: " + json.dumps({"choices": [choice]}) + "\n\n").encode()
        )
        if end == "finish":
            self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()
        if end == "hold":
            # Esc must cancel a live HTTP request, not merely close an overlay.
            self.server.release.wait(30)
        # Return without a finish reason or [DONE] to reproduce transport loss.


def users(messages):
    return [m["content"] for m in messages if m["role"] == "user"]


def assistants(messages):
    return [m.get("content") or "" for m in messages if m["role"] == "assistant"]


class Recovery(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="kazi-recovery-")
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name)
        self.sessions = self.home / "state/sessions"
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.server.release = Event()
        self.server.gate = Event()
        self.server.script = deque()
        self.posts = self.server.posts = []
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

    def start(self, resume=False, width=120, height=34):
        self.chat = Chat(
            self.home,
            "--resume recovery" if resume else "recovery",
            binary=os.getenv("KAZI_TEST_EXE", BINARY),
            width=width,
            height=height,
            extra={"NO_PROXY": "127.0.0.1"},
        )
        self.addCleanup(self.chat.close)
        self.addCleanup(self.server.release.set)
        self.addCleanup(self.server.gate.set)
        self.chat.wait("Edit")
        return self.chat

    def answer(self, delta="", end="finish"):
        self.server.script.append((delta, end))

    def messages(self):
        return json.loads((self.sessions / "recovery.json").read_bytes())["messages"]

    def saved(self, name):
        path = self.sessions / f"recovery.state/{name}.json"
        return json.loads(path.read_bytes())["data"] if path.exists() else None

    def queue(self):
        state = self.saved("queue")
        return [i["text"] for i in state["items"]] if state else []

    def finished(self, count, *labels):
        def done(_):
            tasks = self.saved("tasks")
            return tasks and len(tasks) == count

        return "\n".join(self.chat.wait(*labels, predicate=done))

    def test_before_first_token(self):
        self.answer(end="hold")
        self.answer("fresh response")
        chat = self.start()
        chat.step(
            "cold start" + ENTER, "cold start", predicate=lambda _: len(self.posts) == 1
        )
        chat.write(INTERRUPT)
        self.finished(1, "Task cancelled", "/retry")
        chat.write("/retry" + ENTER)
        frame = self.finished(2, "fresh response")
        self.assertEqual(frame.count("cold start"), 1)
        self.assertEqual([users(post) for post in self.posts], [["cold start"]] * 2)
        self.assertEqual(users(self.messages()), ["cold start"])

    def test_partial_restart(self):
        self.answer("baseline")
        self.answer("first half", "hold")
        self.answer("second half")
        chat = self.start()
        chat.write("prior" + ENTER)
        self.finished(1, "baseline")
        chat.step("new question" + ENTER, "first half")
        chat.write(INTERRUPT)
        self.finished(2, "Task cancelled", "Partial answer saved")
        chat.close()
        saved = self.messages()
        self.assertEqual(users(saved), ["prior", "new question"])
        self.assertIn("first half", " ".join(assistants(saved)))
        self.assertEqual(self.saved("tasks")[-1]["status"], "Cancelled")
        resumed = self.start(resume=True)
        resumed.wait("new question", "first half", "Task cancelled")
        self.assertEqual(len(self.posts), 2)
        resumed.write("继续" + ENTER)
        self.finished(3, "second half")
        self.assertEqual(len(self.posts), 3)
        self.assertEqual(users(self.posts[-1]), ["prior", "new question", "继续"])
        self.assertIn("first half", " ".join(assistants(self.posts[-1])))

    def test_failed_continuation_regenerate(self):
        self.answer("saved fragment", "disconnect")
        self.answer(end="reject")
        self.answer("new answer")
        chat = self.start()
        chat.write("original question" + ENTER)
        self.finished(1, "Partial answer saved")
        chat.write("/retry continue" + ENTER)
        self.finished(2, "HTTP 400")
        self.assertIn("saved fragment", " ".join(assistants(self.posts[-1])))
        chat.write("/retry" + ENTER)
        frame = self.finished(3, "new answer")
        self.assertEqual(frame.count("original question"), 1)
        self.assertEqual(len(self.posts), 3)
        self.assertEqual(users(self.posts[-1]), ["original question"])
        self.assertNotIn("saved fragment", json.dumps(self.posts[-1]))
        self.assertEqual(assistants(self.messages()), ["new answer"])

    def test_stream_failure_regenerate(self):
        # A partial tool-call body must never run or survive as a completed call.
        interrupted = tool("write_file", path="unsafe.txt", content="unconfirmed")
        interrupted["tool_calls"][0]["function"]["arguments"] = '{"path": "unsafe.txt",'
        self.answer({"content": "cut short", **interrupted}, "disconnect")
        self.answer("replacement")
        chat = self.start()
        chat.write("regenerate this" + ENTER)
        self.finished(1, "cut short", "Partial answer saved")
        self.assertFalse((chat.project / "unsafe.txt").exists())
        saved = self.messages()
        self.assertIn("cut short", " ".join(assistants(saved)))
        self.assertFalse(any(m.get("tool_calls") or m["role"] == "tool" for m in saved))
        chat.write("/retry" + ENTER)
        frame = self.finished(2, "replacement")
        self.assertEqual(frame.count("regenerate this"), 1)
        self.assertEqual(len(self.posts), 2)
        self.assertEqual(users(self.posts[-1]), ["regenerate this"])
        self.assertNotIn("cut short", json.dumps(self.posts[-1]))
        self.assertEqual(assistants(self.messages()), ["replacement"])
        first, latest = self.saved("tasks")
        self.assertIn("Failed", first["status"])
        self.assertIn("cut short", "\n".join(first["audit"]["notes"]))
        self.assertEqual(latest["audit"]["retry_of"], first["id"])
        chat.step("/task 2" + ENTER, "Previous attempt", "/task 1")
        chat.step(ESC, "replacement")
        chat.step("/task 1" + ENTER, "regenerate this", "Earlier attempt")
        self.assertEqual(len(self.posts), 2)

    def test_attempt_list(self):
        self.answer(end="reject")
        self.answer("success")
        chat = self.start()
        chat.write("probe" + ENTER)
        self.finished(1, "HTTP 400")
        chat.write("/retry" + ENTER)
        self.finished(2, "success")
        grouped = chat.step(
            ESC + "[15~",
            "Tasks",
            "F2 show attempts",
            "Retry of #1",
            missing=["Earlier ·"],
        )
        expanded = chat.step(
            ESC + "OQ", "F2 group attempts", "Earlier ·", "Retry of #1"
        )
        for rows, count in [(grouped, 1), (expanded, 2)]:
            shown = [
                row for row in rows if ("#1 " in row or "#2 " in row) and "probe" in row
            ]
            self.assertEqual(len(shown), count, rows)
        chat.step(ESC + "[B" + ENTER, "Task 1 details", "HTTP 400", "Invalid parameter")
        self.assertEqual(len(self.posts), 2)

    def test_narrow_retry(self):
        self.answer(end="reject")
        self.answer("success")
        chat = self.start(width=40, height=16)
        chat.write("first run" + ENTER)
        self.finished(1, "/retry", "More")
        chat.click("More", "Task 1 details")
        chat.step(ESC, "More", missing=["Task 1 details"])
        self.assertEqual(len(self.posts), 1)
        chat.write("/retry" + ENTER)
        frame = self.finished(2, "success")
        self.assertEqual(frame.count("first run"), 1)
        self.assertEqual([users(p) for p in self.posts], [["first run"]] * 2)
        self.assertEqual(users(self.messages()), ["first run"])
        self.assertIn("Failed", self.saved("tasks")[0]["status"])
        self.assertEqual(self.saved("tasks")[1]["status"], "Completed")

    def file_attempt(self, cancel):
        self.answer(tool("write_file", path="marker.txt", content="KZ42"))
        self.answer(end="hold" if cancel else "reject")
        chat = self.start()
        path = chat.project / "marker.txt"
        path.write_text("original", encoding="utf8")
        chat.step("change my file" + ENTER, predicate=lambda _: len(self.posts) == 2)
        if cancel:
            chat.write(INTERRUPT)
        self.finished(
            1, "Task cancelled" if cancel else "HTTP 400", "1 file", "/retry edit"
        )
        self.assertEqual(path.read_text(), "KZ42")
        self.assertEqual(self.posts[1][-1]["role"], "tool")
        self.assertEqual(self.posts[1][-1]["tool_call_id"], "call-1")
        chat.step("草稿" + LEFT, "草稿")
        chat.click(
            "/retry edit", predicate=lambda f: "change my file" in f.splitlines()[-1]
        )
        chat.step(ESC, predicate=lambda f: "草稿" in f.splitlines()[-1])
        chat.step("X", "草X稿")
        chat.step("\x05" + CLEAR, missing=["草X稿"])
        self.assertEqual(len(self.posts), 2)
        self.assertEqual(path.read_text(), "KZ42")
        return chat, path

    def test_write_failure(self):
        chat, path = self.file_attempt(cancel=False)
        chat.step("/retry" + ENTER, "May repeat work")
        chat.step(ESC, missing=["May repeat work"])
        self.assertEqual(len(self.posts), 2)
        chat.step(
            "/retry edit" + ENTER,
            predicate=lambda f: "change my file" in f.splitlines()[-1],
        )
        chat.step(
            " differently" + ENTER,
            "May repeat work",
            "Run edited prompt",
            "change my file differently",
        )
        chat.step(ESC, "differently", missing=["May repeat work"])
        chat.step(ESC, missing=["differently"])
        self.assertEqual(len(self.posts), 2)
        chat.step("/undo" + ENTER, "marker.txt", "KZ42", "original", "y confirm")
        path.write_text("later edit", encoding="utf8")
        chat.step("y", "Undo stopped", missing=["y confirm"])
        self.assertEqual(path.read_text(), "later edit")
        chat.step(
            "/undo" + ENTER, "Later edit will be overwritten", "later edit", "original"
        )
        chat.step("y", predicate=lambda _: path.read_text() == "original")
        self.assertEqual(len(self.posts), 2)

    def test_write_stop_continue(self):
        chat, path = self.file_attempt(cancel=True)
        self.answer("continued safely")
        chat.write("/retry continue" + ENTER)
        self.finished(2, "continued safely")
        self.assertEqual(len(self.posts), 3)
        post = self.posts[-1]
        self.assertEqual(users(post).count("change my file"), 1)
        self.assertEqual([m for m in post if m["role"] == "tool"], [self.posts[1][-1]])
        self.assertEqual(path.read_text(), "KZ42")

    def test_check_failure(self):
        cfg = self.home / "config.toml"
        cfg.write_text(
            cfg.read_text(encoding="utf8").replace(
                "[agent]", '[agent]\nfeedback_command = "cmd.exe /c exit 1"'
            ),
            encoding="utf8",
        )
        self.answer(tool("write_file", path="marker.txt", content="checked"))
        self.answer("finished edits")
        chat = self.start()
        chat.write("check the change" + ENTER)
        self.finished(1, "finished edits", "Check failed", "1 file")
        task = self.saved("tasks")[0]
        self.assertEqual(task["status"], "Completed")
        self.assertFalse(task["check"]["passed"])
        self.assertIn("[feedback]", self.posts[1][-1]["content"])
        chat.step(
            "/retry edit" + ENTER,
            predicate=lambda f: "check the change" in f.splitlines()[-1],
        )
        chat.step(ESC, predicate=lambda f: "check the change" not in f.splitlines()[-1])
        self.assertEqual(len(self.posts), 2)

    def test_read_only_retry(self):
        self.answer(tool("read_file", path="notes.txt"))
        self.answer(end="reject")
        self.answer("read again")
        chat = self.start()
        (chat.project / "notes.txt").write_text("unchanged", encoding="utf8")
        chat.write("inspect notes" + ENTER)
        self.finished(1, "HTTP 400")
        self.assertIn("unchanged", self.posts[1][-1]["content"])
        chat.write("/retry" + ENTER)
        self.finished(2, "read again")
        self.assertEqual(len(self.posts), 3)
        self.assertEqual(users(self.posts[-1]), ["inspect notes"])
        self.assertFalse(any(m["role"] == "tool" for m in self.posts[-1]))

    def test_approval(self):
        # The command must not run for either action.
        call = tool("run_command", command="echo wrong>not-allowed.txt")
        self.answer(call)
        self.answer("request denied")
        self.answer(call)
        chat = self.start(width=48, height=18)
        for prompt, key in [("decline", ESC), ("stop task", INTERRUPT)]:
            chat.step(prompt + ENTER, "Esc deny this", "Ctrl+C stop entire task")
            chat.write(key)
            if key == ESC:
                self.finished(1, "request denied")
                self.assertEqual(len(self.posts), 2)
                self.assertEqual(self.posts[1][-1]["role"], "tool")
                self.assertIn("declined", self.posts[1][-1]["content"])
            else:
                self.finished(2, "Task cancelled")
                self.assertEqual(len(self.posts), 3)
            self.assertFalse((chat.project / "not-allowed.txt").exists())

    def test_command_warning(self):
        self.answer(tool("run_command", command="echo done>>effects.txt"))
        self.answer(end="reject")
        self.answer("fresh run")
        chat = self.start()
        chat.step("run once" + ENTER, "Run this command?")
        chat.write("y")
        self.finished(1, "HTTP 400")
        path = chat.project / "effects.txt"
        self.assertEqual(path.read_text().strip(), "done")
        chat.step(
            "/retry" + ENTER,
            "May repeat work",
            "cannot reverse external effects",
            "effects.txt",
        )
        self.assertEqual(len(self.posts), 2)
        chat.write("y")
        self.finished(2, "fresh run")
        self.assertEqual(len(self.posts), 3)
        self.assertEqual(users(self.posts[-1]), ["run once"])
        self.assertFalse(any(m["role"] == "tool" for m in self.posts[-1]))
        self.assertEqual(path.read_text().strip(), "done")

    def test_continuation_keeps_command_risk(self):
        self.answer(tool("run_command", command="echo done>>effects.txt"))
        self.answer(end="reject")
        self.answer(end="reject")
        chat = self.start()
        chat.step("run once" + ENTER, "Run this command?")
        chat.write("y")
        self.finished(1, "HTTP 400")
        chat.write("/retry continue" + ENTER)
        self.finished(2, "HTTP 400")
        self.assertEqual(len(self.posts), 3)
        chat.step("/retry" + ENTER, "May repeat work", "effects.txt")
        chat.step(ESC, missing=["May repeat work"])
        self.assertEqual(len(self.posts), 3)
        self.assertEqual((chat.project / "effects.txt").read_text().strip(), "done")

    def test_stopped_command(self):
        self.answer(
            tool(
                "run_command",
                command="echo started>pending.txt & powershell.exe -NoProfile -NonInteractive -Command Start-Sleep -Seconds 20",
            )
        )
        chat = self.start()
        chat.step("interrupt command" + ENTER, "Run this command?")
        chat.step("y", predicate=lambda _: (chat.project / "pending.txt").exists())
        chat.write(INTERRUPT)
        self.finished(1, "Task cancelled", "result unknown")
        self.assertEqual(len(self.posts), 1)
        self.assertIn("result unknown", self.messages()[-1]["content"])
        chat.step("/retry" + ENTER, "May repeat work", "result unknown")
        chat.step(ESC, missing=["May repeat work"])
        self.assertEqual(len(self.posts), 1)

    def test_direct_stop_leaves_queue_paused(self):
        self.answer(end="hold")
        self.answer("direct success")
        chat = self.start()
        chat.step("/queue persist on" + ENTER, "Draft and queue saved")
        chat.step("direct" + ENTER, predicate=lambda _: len(self.posts) == 1)
        chat.step("later" + ENTER, predicate=lambda _: self.queue() == ["later"])
        chat.write(INTERRUPT)
        self.finished(1, "Task cancelled", "paused")
        self.assertFalse(self.saved("tasks")[0]["audit"]["queued"])
        chat.write("/retry" + ENTER)
        self.finished(2, "direct success")
        self.assertEqual([users(post) for post in self.posts], [["direct"], ["direct"]])
        self.assertEqual(self.queue(), ["later"])

    def start_queue(self, interrupted=False):
        self.answer("base done", "gate")
        if interrupted:
            self.answer("head partial", "hold")
        else:
            self.answer(end="reject")
        chat = self.start()
        chat.step("/queue persist on" + ENTER, "Draft and queue saved")
        chat.step("base" + ENTER, predicate=lambda _: len(self.posts) == 1)
        chat.step("head" + ENTER, predicate=lambda _: self.queue() == ["head"])
        chat.step("tail" + ENTER, predicate=lambda _: self.queue() == ["head", "tail"])
        self.server.gate.set()
        if interrupted:
            chat.wait("head partial")
            chat.write(INTERRUPT)
        self.finished(2, "Queue paused", "head")
        self.assertEqual(self.queue(), ["head", "tail"])
        self.assertEqual(self.saved("queue")["items"][0]["last_attempt"], 2)
        self.assertEqual(len(self.posts), 2)
        return chat

    def test_retry_current_only(self):
        chat = self.start_queue()
        chat.step("/retry edit" + ENTER, "Enter save", "head")
        chat.step(ESC, missing=["Enter save"])
        chat.step(ESC, "Queue paused")
        self.assertEqual(len(self.posts), 2)
        self.answer("head succeeded")
        chat.write("/retry" + ENTER)
        self.finished(3, "head succeeded")
        chat.wait(predicate=lambda _: self.queue() == ["tail"])
        chat.close()
        resumed = self.start(resume=True)
        resumed.wait("Queue paused")
        self.assertEqual(self.queue(), ["tail"])
        self.assertEqual(
            [users(p) for p in self.posts],
            [["base"], ["base", "head"], ["base", "head"]],
        )

    def test_interrupted_queue_restart(self):
        chat = self.start_queue(interrupted=True)
        self.finished(
            2, "Task cancelled", "Queue paused", "/retry only", "/retry queue"
        )
        chat.close()
        resumed = self.start(resume=True)
        resumed.wait("Task cancelled", "head partial", "Queue paused")
        self.assertEqual(len(self.posts), 2)
        self.assertEqual(self.queue(), ["head", "tail"])
        self.answer("head completed")
        resumed.write("/retry" + ENTER)
        self.finished(3, "head completed")
        self.assertEqual(len(self.posts), 3)
        self.assertEqual(users(self.posts[-1]), ["base", "head"])
        self.assertNotIn("head partial", json.dumps(self.posts[-1]))
        self.assertEqual(self.queue(), ["tail"])

    def test_failed_continuation_keeps_queue_identity(self):
        chat = self.start_queue(interrupted=True)
        self.answer(end="reject")
        chat.write("/retry continue" + ENTER)
        self.finished(3, "Queue paused")
        self.assertEqual(len(self.posts), 3)
        self.assertIn("head partial", " ".join(assistants(self.posts[-1])))
        self.assertEqual(self.queue(), ["head", "tail"])
        self.assertEqual(self.saved("queue")["items"][0]["last_attempt"], 3)
        chat.step("/retry edit" + ENTER, "Enter save", "head")
        self.assertEqual(len(self.posts), 3)

    def test_skip_queue_head(self):
        chat = self.start_queue()
        self.answer("tail succeeded")
        chat.step("/retry skip" + ENTER, "Next · tail")
        chat.step(ESC, missing=["Next · tail"])
        self.assertEqual(self.queue(), ["head", "tail"])
        self.assertEqual(len(self.posts), 2)
        chat.step("/retry skip" + ENTER, "Next · tail")
        chat.write("y")
        self.finished(3, "tail succeeded")
        self.assertEqual(self.queue(), [])
        self.assertEqual([users(p)[-1] for p in self.posts], ["base", "head", "tail"])

    def test_retry_then_resume_queue(self):
        chat = self.start_queue()
        self.answer(end="reject")
        chat.write("/retry queue" + ENTER)
        self.finished(3, "Queue paused")
        self.assertEqual(self.queue(), ["head", "tail"])
        self.assertEqual(len(self.posts), 3)
        self.answer("head succeeded")
        self.answer("tail succeeded")
        chat.write("/retry queue" + ENTER)
        self.finished(5, "tail succeeded")
        self.assertEqual(self.queue(), [])
        self.assertEqual(
            [users(p) for p in self.posts],
            [
                ["base"],
                ["base", "head"],
                ["base", "head"],
                ["base", "head"],
                ["base", "head", "tail"],
            ],
        )
        self.assertEqual(users(self.messages()), ["base", "head", "tail"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
