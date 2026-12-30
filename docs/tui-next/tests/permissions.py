"""Issue #13. Check approval boundaries against an isolated Windows ConPTY.

Run individual cases with e.g. permissions.py Permissions.test_yolo_restore.
Each case owns a temporary git repository, config, session store and local SSE
server. All commands and file tools run in that repository.
"""

import json
import os
import tempfile
import unittest
from collections import deque
from http.server import ThreadingHTTPServer
from pathlib import Path
from threading import Event, Thread

from application import ALLOW_CATALOG, MODELS
from recovery import Provider, tool
from terminal import BINARY, ENTER, ESC, Chat, write_config

F2, DOWN, LEFT = ESC + "OQ", ESC + "[B", ESC + "[D"
PROMPT, REVIEW = "Run this command?", "Review changes"


def paste(text):
    return ESC + "[200~" + text + ESC + "[201~"


def cmd(command="call counter.cmd", **options):
    return tool("run_command", command=command, **options)


def write(path, content):
    return tool("write_file", path=path, content=content)


def move(before, after, overwrite=False):
    return tool("move_file", **{"from": before, "to": after, "overwrite": overwrite})


class Permissions(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="kazi-approval-")
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name)
        self.project = self.home / "kazi"
        self.sessions = self.home / "state/sessions"
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.server.gate = Event()
        self.server.script = deque()
        self.posts = self.server.posts = []
        self.serial = 0
        ALLOW_CATALOG.set()
        Thread(target=self.server.serve_forever, daemon=True).start()

    def start(self, mode="review", *, allow=(), resume=False, narrow=False, home=None):
        home = home or self.home
        home.mkdir(exist_ok=True)
        write_config(
            home,
            "local",
            {
                "type": "openai",
                "models": MODELS,
                "model": MODELS[0],
                "no_auth": True,
                "base_url": f"http://127.0.0.1:{self.server.server_port}/v1",
            },
            mode=mode,
        )
        cfg = home / "config.toml"
        if allow:
            cfg.write_text(
                cfg.read_text(encoding="utf8").replace(
                    "allow_commands = []", f"allow_commands = {json.dumps(allow)}"
                ),
                encoding="utf8",
            )
        (home / "kazi/counter.cmd").write_text(
            "@echo off\necho counted>>runs.txt\necho COUNTER-RAN\n"
        )
        chat = self.chat = Chat(
            home,
            "--resume original" if resume else "original",
            binary=os.getenv("KAZI_TEST_EXE", BINARY),
            width=40 if narrow else 120,
            height=16 if narrow else 34,
            extra={"NO_PROXY": "127.0.0.1", "KAZI_STATE_DIR": str(self.home / "state")},
        )
        self.addCleanup(chat.close)
        self.addCleanup(self.server.gate.set)
        chat.wait("Saved project" if resume and home != self.home else MODELS[0])
        return chat

    def request(self, *actions, gate=False):
        calls = []
        for i, action in enumerate(actions):
            self.serial += 1
            call = action["tool_calls"][0]
            calls.append({**call, "id": f"call-{self.serial}", "index": i})
        self.server.script.append(({"tool_calls": calls}, "gate" if gate else "finish"))

    def reply(self, text="MODEL-DONE"):
        self.server.script.append((text, "finish"))

    def results(self, request=-1):
        messages = self.posts[request]
        start = max(
            i
            for i, m in enumerate(messages)
            if m["role"] == "assistant" and m.get("tool_calls")
        )
        calls = messages[start]["tool_calls"]
        results = [m for m in messages[start + 1 :] if m["role"] == "tool"]
        self.assertEqual([m["tool_call_id"] for m in results], [c["id"] for c in calls])
        return [m["content"] for m in results]

    def runs(self, root=None):
        counter = (root or self.chat.project) / "runs.txt"
        return counter.read_text().splitlines() if counter.exists() else []

    def mode(self, command, label):
        self.chat.step(command + ENTER, predicate=lambda f: label in f.splitlines()[-2])

    def test_yolo_restore(self):
        chat = self.start("read-only")
        for mode, label in [("read-only", "Read-only"), ("review", "Review")]:
            self.mode("/permission " + mode, label)
            self.mode("/yolo off", label)
            self.mode("/yolo on", "Auto-approve")
            self.mode("/yolo on", "Auto-approve")
            self.mode("/yolo off", label)
            self.request(write("blocked.txt", "not yet"))
            self.reply(mode + "-done")
            if mode == "review":
                chat.step("ask again" + ENTER, REVIEW)
                chat.step(ESC, mode + "-done")
            else:
                chat.step("try writing" + ENTER, mode + "-done", missing=[REVIEW])
                self.assertIn("read-only", self.results()[0].lower())
            self.assertFalse((self.project / "blocked.txt").exists())
        self.assertEqual(len(self.posts), 4)

    def test_read_only_blocks_before_prompt(self):
        chat = self.start("read-only", allow=["call counter.cmd"])
        path = self.project / "kept.txt"
        path.write_text("protected")
        self.request(
            tool("delete_file", path="kept.txt"), cmd(), move("kept.txt", "other.txt")
        )
        self.reply()
        chat.step(
            "blocked operations" + ENTER,
            "MODEL-DONE",
            missing=[PROMPT, REVIEW, "Allow delete_file?"],
        )
        self.assertEqual(path.read_text(), "protected")
        self.assertEqual(self.runs(), [])
        self.assertFalse((self.project / "other.txt").exists())
        self.assertEqual(len(self.posts), 2)
        for result in self.results():
            self.assertIn("read-only", result.lower())
        chat.step("/allow history" + ENTER, "Blocked", "delete_file")

    def test_plan_restore(self):
        chat = self.start("read-only")
        for label in ("Read-only", "Review", "Auto-approve"):
            self.mode("/plan on", "Plan")
            self.request(cmd())
            self.reply(label + "-done")
            chat.step("try while planning" + ENTER, label + "-done", missing=[PROMPT])
            self.assertIn("plan", self.results()[0].lower())
            self.assertEqual(self.runs(), [])
            self.mode("/plan off", label)
            if label == "Read-only":
                self.mode("/permission review", "Review")
            elif label == "Review":
                self.mode("/yolo on", "Auto-approve")
        self.mode("/yolo off", "Review")

    def test_yolo_switch(self):
        chat = self.start()
        self.mode("/yolo on", "Auto-approve")
        chat.step(
            "/new fresh" + ENTER,
            predicate=lambda _: (self.sessions / "fresh.json").exists(),
        )
        for name in ["fresh", "original", "fork"]:
            self.request(cmd())
            self.reply(name + "-done")
            chat.step("ask from " + name + ENTER, PROMPT)
            chat.step(ESC, name + "-done")
            self.assertEqual(self.runs(), [])
            if name == "fresh":
                self.mode("/yolo on", "Auto-approve")
                chat.step(
                    "/resume original" + ENTER, "original", missing=["Auto-approve"]
                )
            elif name == "original":
                self.mode("/yolo on", "Auto-approve")
                chat.step("/branch fork" + ENTER, "New branch")
                chat.step(
                    ENTER, predicate=lambda _: (self.sessions / "fork.json").exists()
                )
        self.assertEqual(len(self.posts), 6)

    def test_session_scope_and_restart(self):
        chat = self.start()
        self.request(cmd())
        self.reply("first-done")
        chat.step("grant session" + ENTER, PROMPT)
        chat.step("a", "first-done")
        self.assertEqual(self.runs(), ["counted"])
        self.request(cmd())
        self.reply("second-done")
        chat.step("same request" + ENTER, "second-done", missing=[PROMPT])
        self.assertEqual(self.runs(), ["counted"] * 2)
        self.assertIn("COUNTER-RAN", self.results()[0])
        chat.step("/allow history" + ENTER, "Manual", "Auto", "counter.cmd")
        chat.step(ESC, "second-done")
        chat.close()
        resumed = self.start(resume=True)
        self.request(cmd())
        self.reply("third-done")
        resumed.step("after restart" + ENTER, PROMPT)
        resumed.step(ESC, "third-done")
        self.assertEqual(self.runs(), ["counted"] * 2)
        self.assertEqual(len(self.posts), 6)

    def test_once_only(self):
        chat = self.start()
        self.request(cmd())
        self.request(cmd())
        self.reply()
        chat.step("single approval" + ENTER, PROMPT)
        chat.step("y", PROMPT, "F2", predicate=lambda _: len(self.posts) == 2)
        self.assertEqual(self.runs(), ["counted"])
        self.assertIn("COUNTER-RAN", self.results()[0])
        chat.step(F2, "Allow once")
        chat.step("n", "MODEL-DONE")
        self.assertIn("declined", self.results()[0])
        self.assertEqual(self.runs(), ["counted"])

    def test_command_identity(self):
        chat = self.start()
        sub = self.project / "folder"
        sub.mkdir()
        (sub / "counter.cmd").write_bytes((self.project / "counter.cmd").read_bytes())
        self.request(cmd())
        self.reply("granted")
        chat.step("remember one command" + ENTER, PROMPT)
        chat.step("a", "granted")
        for i, action in enumerate(
            [cmd(cwd="folder"), cmd(background=True), cmd("call counter.cmd extra")]
        ):
            self.request(action)
            self.reply(f"denied-{i}")
            chat.step(f"changed-{i}" + ENTER, PROMPT)
            chat.step(ESC, f"denied-{i}")
            self.assertIn("declined", self.results()[0])
        self.assertEqual(self.runs(), ["counted"])
        self.assertEqual(self.runs(sub), [])
        self.assertEqual(len(self.posts), 8)

    def test_task_scope_ends_at_queue(self):
        chat = self.start()
        self.request(cmd(), gate=True)
        self.request(cmd())
        self.reply("first-task-done")
        self.request(cmd())
        self.reply("queue-done")
        chat.step("first task" + ENTER, predicate=lambda _: len(self.posts) == 1)
        chat.step("follow-up" + ENTER, "1 waiting")
        self.server.gate.set()
        chat.wait(PROMPT)
        chat.step("t", PROMPT, predicate=lambda _: len(self.posts) == 4)
        self.assertEqual(self.runs(), ["counted"] * 2)
        chat.step(ESC, "queue-done")
        self.assertIn("declined", self.results()[0])
        self.assertEqual(self.runs(), ["counted"] * 2)
        self.assertEqual(len(self.posts), 5)

    def test_cross_project_copy(self):
        chat = self.start()
        self.mode("/yolo on", "Auto-approve")
        self.request(cmd())
        self.reply("original-result")
        chat.step("original task" + ENTER, "original-result", missing=[PROMPT])
        self.assertEqual(self.runs(), ["counted"])
        chat.close()
        other = self.start(resume=True, home=self.home / "other")
        other.step("h", "original-result", missing=["Saved project"])
        self.request(cmd())
        self.reply("copied-result")
        other.step("try here" + ENTER, PROMPT)
        other.step(ESC, "copied-result")
        self.assertEqual(self.runs(), [])
        self.assertEqual(self.runs(self.project), ["counted"])

    def test_subagent_not_yolo(self):
        chat = self.start()
        self.mode("/yolo on", "Auto-approve")
        self.request(
            tool("delegate", title="Worker", prompt="child task", read_only=False)
        )
        self.request(cmd())
        self.reply("worker-done")
        self.reply("parent-done")
        chat.step("delegate work" + ENTER, PROMPT)
        self.assertEqual(len(self.posts), 2)
        self.assertEqual(self.posts[1][-1]["content"], "child task")
        chat.step(ESC, "parent-done")
        self.assertEqual(len(self.posts), 4)
        self.assertIn("declined", self.results(2)[0])
        self.assertEqual(self.runs(), [])

    def test_config_clear(self):
        chat = self.start(allow=["call counter.cmd"])
        cfg = self.home / "config.toml"
        before = cfg.read_bytes()
        chat.step(
            "/allow" + ENTER,
            "Effective permissions",
            "allow_commands",
            "call counter.cmd",
        )
        chat.step(ESC, missing=["Effective permissions"])
        self.request(cmd())
        self.reply("auto-done")
        chat.step("configured command" + ENTER, "auto-done", missing=[PROMPT])
        self.assertIn("allow_commands", self.results()[0])
        self.assertEqual(self.runs(), ["counted"])
        chat.step("/allow clear" + ENTER, "Cleared")
        self.request(cmd())
        self.reply("manual-done")
        chat.step("same command" + ENTER, PROMPT)
        chat.step(ESC, "manual-done")
        self.assertEqual(self.runs(), ["counted"])
        self.assertEqual(cfg.read_bytes(), before)
        chat.step(
            "/allow history" + ENTER,
            "Approval history",
            "allow_commands",
            "Auto",
            "Denied",
        )
        chat.step(ESC, missing=["Approval history"])
        chat.step(
            "/allow history denied" + ENTER,
            "Approval history",
            "Denied",
            missing=["allow_commands"],
        )

    def test_project_exact(self):
        chat = self.start()
        chat.step("/allow add call counter.cmd" + ENTER, "Project exact")
        chat.close()
        chat = self.start(resume=True)
        self.request(cmd())
        self.reply("persisted")
        chat.step("trusted" + ENTER, "persisted", missing=[PROMPT])
        self.assertEqual(self.runs(), ["counted"])
        self.request(cmd("call counter.cmd extra"))
        self.reply("altered")
        chat.step("change arguments" + ENTER, PROMPT)
        chat.step(ESC, "altered")
        chat.step("/allow revoke 2" + ENTER, "Main task only")
        self.request(cmd())
        self.reply("revoked")
        chat.step("trusted again" + ENTER, PROMPT)
        chat.step(ESC, "revoked")
        self.assertEqual(self.runs(), ["counted"])

    def test_reason(self):
        chat = self.start()
        self.request(cmd("call counter.cmd", purpose="check file", background=True))
        self.reply()
        rows = chat.step(
            "request" + ENTER,
            PROMPT,
            str(self.project),
            "Background",
            "check file",
            "task #",
        )
        self.assertEqual("\n".join(rows).count("task #"), 1)
        reason = "只读文件，不要执行任何命令"
        chat.step("r", "Reason")
        chat.step(reason + ENTER, "MODEL-DONE")
        result = self.results()[0]
        self.assertIn(reason, result)
        self.assertIn("declined", result)
        self.assertNotIn("retry", result.lower())
        self.assertEqual(self.runs(), [])

    def test_revise(self):
        chat = self.start(allow=["call counter.cmd"])
        self.request(cmd("echo first"))
        self.request(cmd())
        self.reply()
        chat.step("first plan" + ENTER, PROMPT)
        chat.step("v", "Revise")
        reason = "Use the original script"
        chat.step(
            reason + ENTER, PROMPT, "F2", predicate=lambda _: len(self.posts) == 2
        )
        self.assertIn("revised plan", self.results()[0])
        self.assertIn(reason, self.results()[0])
        self.assertEqual(self.runs(), [])
        chat.step(F2, "Allow once")
        chat.step("y", "MODEL-DONE")
        self.assertEqual(self.runs(), ["counted"])

    def test_task_block(self):
        chat = self.start(allow=["call counter.cmd"])
        self.request(cmd("echo first"))
        self.request(
            cmd(),
            write("blocked.txt", "x"),
            tool("delegate", title="Worker", prompt="child", read_only=False),
        )
        self.reply()
        chat.step("begin" + ENTER, PROMPT)
        chat.step("b", "MODEL-DONE", missing=[PROMPT, REVIEW])
        self.assertEqual(len(self.posts), 3)
        for result in self.results(1) + self.results(2):
            self.assertIn("blocked", result)
        self.assertEqual(self.runs(), [])
        self.assertFalse((self.project / "blocked.txt").exists())
        self.request(cmd())
        self.reply("new-done")
        chat.step("next task" + ENTER, "new-done")
        self.assertEqual(self.runs(), ["counted"])

    def test_cancel(self):
        chat = self.start()
        self.request(cmd(), cmd())
        chat.step("stop this task" + ENTER, PROMPT, "Ctrl+C stop entire task")
        chat.step("\x03", "Task cancelled", missing=[PROMPT])
        self.assertEqual(self.runs(), [])
        self.assertEqual(len(self.posts), 1)

    def interrupt_draft(self, *calls, panel=PROMPT):
        self.request(*calls, gate=True)
        self.reply()
        chat = self.chat
        chat.step("start" + ENTER, predicate=lambda _: len(self.posts) == 1)
        chat.step("草稿" + LEFT, "草稿")
        self.server.gate.set()
        chat.wait(panel, "F2")
        chat.step(ENTER * 2, panel, "F2")
        self.assertEqual(len(self.posts), 1)
        self.assertEqual(self.runs(), [])

    def test_command_draft(self):
        chat = self.start()
        self.interrupt_draft(cmd())
        chat.step(F2, "Allow once")
        chat.step("n", "MODEL-DONE", "草稿")
        chat.step("X", "草X稿")
        self.assertEqual(self.runs(), [])
        self.assertEqual(len(self.posts), 2)

    def test_paste(self):
        chat = self.start()
        self.request(cmd())
        self.reply()
        chat.step("check paste" + ENTER, PROMPT)
        chat.step(paste("yaya") + ENTER, PROMPT, "F2")
        self.assertEqual(len(self.posts), 1)
        self.assertEqual(self.runs(), [])
        chat.click("F2", "Allow once")
        chat.step(ESC, "MODEL-DONE", "yaya")
        self.assertEqual(self.runs(), [])

    def test_repeat_narrow(self):
        chat = self.start(narrow=True)
        self.request(cmd(), cmd("call counter.cmd extra"))
        self.reply()
        chat.step(
            "review" + ENTER, "Esc deny this", "Ctrl+C stop entire task", "counter.cmd"
        )
        chat.step("yyyy", "F2", "extra")
        chat.step(ENTER * 2, "F2", "extra")
        self.assertEqual(len(self.posts), 1)
        chat.step(F2, "Esc deny this")
        chat.step(ESC, "MODEL-DONE")
        self.assertEqual(self.runs(), ["counted"])
        first, second = self.results()
        self.assertIn("COUNTER-RAN", first)
        self.assertIn("declined", second)

    def test_file_draft(self):
        chat = self.start()
        self.interrupt_draft(write("a.txt", "A"), write("b.txt", "B"), panel=REVIEW)
        a, b = self.project / "a.txt", self.project / "b.txt"
        self.assertFalse(a.exists() or b.exists())
        chat.step(F2, "review 2")
        chat.step(" ", "review 1")
        chat.step(ENTER, "Confirm changes", "Apply", "Discard", "a.txt", "b.txt")
        self.assertFalse(a.exists() or b.exists())
        chat.step("y", "MODEL-DONE", "草稿", "Partially completed", "1 denied/blocked")
        self.assertFalse(a.exists())
        self.assertEqual(b.read_text(), "B")
        denied, kept = self.results()
        self.assertIn("NOT written", denied)
        self.assertIn("reviewed + written", kept)
        chat.step("X", "草X稿")
        self.assertEqual(len(self.posts), 2)

    def test_file_feedback(self):
        chat = self.start()
        self.request(write("a.txt", "A"), write("b.txt", "B"))
        self.reply()
        chat.step("split verdict" + ENTER, REVIEW, "review 2")
        chat.step(DOWN + "f", "File feedback")
        reason = "Keep the second file unchanged"
        chat.step(reason + ENTER, "review 1")
        chat.step(ENTER, "Confirm changes", "Apply", "Discard", "a.txt", "b.txt")
        chat.step("y", "MODEL-DONE")
        self.assertEqual((self.project / "a.txt").read_text(), "A")
        self.assertFalse((self.project / "b.txt").exists())
        kept, denied = self.results()
        self.assertNotIn(reason, kept)
        self.assertIn(reason, denied)
        self.assertIn("NOT written", denied)
        chat.step("/allow history" + ENTER, "Denied", "Manual", "a.txt", "b.txt")

    def test_file_revision(self):
        chat = self.start()
        path = self.project / "a.txt"
        self.request(write("a.txt", "A"))
        self.request(write("a.txt", "B"))
        self.reply()
        chat.step("review proposal" + ENTER, REVIEW)
        chat.step("v", "Revise proposal")
        chat.step(
            "Use B" + ENTER, REVIEW, "F2", predicate=lambda _: len(self.posts) == 2
        )
        self.assertIn("Use B", self.results()[0])
        self.assertIn("revised proposal", self.results()[0])
        self.assertFalse(path.exists())
        chat.step(F2, "review 1")
        chat.step(ENTER, "Confirm changes")
        self.assertFalse(path.exists())
        chat.step("y", "MODEL-DONE")
        self.assertEqual(path.read_text(), "B")

    def test_move(self):
        chat = self.start()
        a, b = self.project / "before.txt", self.project / "after.txt"
        a.write_text("moved-content")
        self.request(move(a.name, b.name))
        self.reply()
        chat.step("rename" + ENTER, REVIEW, a.name, b.name)
        chat.step(ENTER, "Confirm changes", a.name, b.name)
        self.assertEqual(a.read_text(), "moved-content")
        self.assertFalse(b.exists())
        chat.step("y", "MODEL-DONE")
        self.assertFalse(a.exists())
        self.assertEqual(b.read_text(), "moved-content")
        self.assertIn("reviewed + moved", self.results()[0])

    def test_move_overwrite(self):
        chat = self.start()
        a, b = self.project / "before.txt", self.project / "after.txt"
        a.write_text("source")
        b.write_text("destination")
        self.request(move(a.name, b.name, True))
        self.reply()
        chat.step(
            "replace target" + ENTER, REVIEW, a.name, b.name, "source", "destination"
        )
        chat.step(ENTER, "Confirm changes", a.name, b.name)
        self.assertEqual(a.read_text(), "source")
        self.assertEqual(b.read_text(), "destination")
        chat.step("y", "MODEL-DONE")
        self.assertFalse(a.exists())
        self.assertEqual(b.read_text(), "source")
        chat.step("/undo" + ENTER, "y confirm", a.name, b.name)
        chat.step("y", missing=["y confirm"], predicate=lambda _: a.exists())
        self.assertEqual(a.read_text(), "source")
        self.assertEqual(b.read_text(), "destination")

    def test_conflict(self):
        chat = self.start()
        path = self.project / "conflict.txt"
        path.write_text("initial")
        self.request(write(path.name, "proposed"))
        self.reply()
        chat.step("change file" + ENTER, REVIEW, "initial", "proposed")
        chat.step(ENTER, "Confirm changes")
        path.write_text("external edit")
        chat.step("y", "Conflict", "F2")
        self.assertEqual(path.read_text(), "external edit")
        chat.step(F2, "Conflict", missing=["F2"])
        chat.step(ESC, "MODEL-DONE")
        self.assertIn("NOT written", self.results()[0])
        self.assertEqual(path.read_text(), "external edit")

    def test_delete_preview(self):
        chat = self.start()
        path = self.project / "keep.txt"
        path.write_text("untouched")
        self.request(tool("delete_file", path=path.name, dry_run=True))
        self.request(tool("delete_file", path=path.name))
        self.reply()
        chat.step(
            "check delete" + ENTER,
            "Allow delete_file?",
            "Preview deletion",
            path.name,
            missing=["this session"],
        )
        # A hidden session grant key must not turn this preview into permission.
        chat.step("a", "Allow delete_file?", "Preview deletion")
        chat.step("y", REVIEW, "F2", path.name)
        self.assertIn("would delete", self.results()[0])
        self.assertEqual(path.read_text(), "untouched")
        chat.step(F2, "review 1")
        chat.step(ESC, "MODEL-DONE")
        self.assertIn(path.name, self.results()[0])
        self.assertNotIn("run this command", self.results()[0])
        self.assertEqual(path.read_text(), "untouched")
        self.assertEqual(len(self.posts), 3)

    def test_delete_preview_edit(self):
        chat = self.start("edit")
        path = self.project / "kept.txt"
        path.write_text("untouched")
        self.request(tool("delete_file", path=path.name, dry_run=True))
        self.request(tool("delete_file", path=path.name))
        self.reply()
        chat.step(
            "check delete" + ENTER, "Allow delete_file?", "Preview deletion", path.name
        )
        chat.step("a", "Allow delete_file?", "Preview deletion")
        chat.step(
            "y",
            "Allow delete_file?",
            "Delete",
            path.name,
            "F2",
            missing=["Preview deletion of"],
        )
        self.assertIn("would delete", self.results()[0])
        self.assertEqual(path.read_text(), "untouched")
        chat.step(F2, "Allow once")
        chat.step(ESC, "MODEL-DONE")
        self.assertIn("denied delete_file", self.results()[0])
        self.assertEqual(path.read_text(), "untouched")
        self.assertEqual(len(self.posts), 3)

    def test_delete(self):
        chat = self.start()
        path = self.project / "remove.txt"
        path.write_text("old contents")
        self.request(tool("delete_file", path=path.name))
        self.reply()
        chat.step("delete" + ENTER, REVIEW, path.name, "old contents")
        chat.step(ENTER, "Confirm changes", path.name)
        self.assertEqual(path.read_text(), "old contents")
        chat.step("y", "MODEL-DONE")
        self.assertIn("reviewed + deleted", self.results()[0])
        self.assertFalse(path.exists())

    def test_shell_tracking(self):
        chat = self.start()
        path = self.project / "new.txt"
        command = "echo marker>new.txt"
        self.request(cmd(command, purpose="write marker"))
        self.reply()
        chat.step(
            "shell write" + ENTER,
            PROMPT,
            "write marker",
            command,
            "Foreground",
            "Direct execution",
            "Undo is limited",
        )
        self.assertFalse(path.exists())
        chat.step("y", "MODEL-DONE")
        self.assertEqual(path.read_text().strip(), "marker")
        self.assertIn("1 file(s) checkpointed", self.results()[0])
        self.assertIn("not reliably tracked", self.results()[0])
        chat.step("/undo" + ENTER, path.name, "marker", "y confirm")
        chat.step("y", predicate=lambda _: not path.exists())
        self.assertEqual(len(self.posts), 2)

    def test_shell_untracked(self):
        chat = self.start()
        self.request(cmd(background=True))
        self.reply()
        chat.step("start job" + ENTER, PROMPT, "Background")
        chat.step("y", "MODEL-DONE", predicate=lambda _: self.runs() == ["counted"])
        self.assertIn("Background effects untracked", self.results()[0])
        chat.step("/allow history" + ENTER, "Background effects untracked", "Manual")

    def test_hunks(self):
        chat = self.start()
        path = self.project / "changes.txt"
        middle = "".join(f"unchanged line {i}\n" for i in range(30))
        path.write_text("old top\n" + middle + "old bottom\n", newline="\n")
        self.request(write(path.name, "new top\n" + middle + "new bottom\n"))
        self.reply()
        chat.step("partial" + ENTER, REVIEW, "new top")
        chat.step("]", "new bottom")
        chat.step("h" + ENTER, "Confirm changes")
        chat.step("y", "MODEL-DONE")
        self.assertEqual(path.read_text(), "new top\n" + middle + "old bottom\n")
        self.assertIn("1 of 2 hunks", self.results()[0])


if __name__ == "__main__":
    unittest.main(verbosity=2)
