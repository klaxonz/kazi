"""Issue #31. Multiple concurrent conversations in one real Windows ConPTY.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/dashboard.py
Use --record or --compare for the two terminal sizes and monochrome captures.
"""

import json
import re
import subprocess
import sys
import unittest
from collections import defaultdict, deque
from pathlib import Path
from threading import Event

import reading
from permissions import cmd, write
from recovery import Provider, assistants, tool, users
from terminal import ENTER, ESC
from turns import COLORS, LARGE, SMALL, line

F11, NEW, SWITCH = ESC + "[23~", "\x0e", "\x12"
PREV, NEXT = ESC + "[1;3D", ESC + "[1;3C"
DOWN, RIGHT = reading.DOWN, reading.RIGHT
A, B, C = "reading", "login", "export"
SYNC, LOGIN, EXPORT = "运行同步测试", "检查登录超时", "检查导出格式"
QUEUED, AGAIN = "再跑一次同步测试", "导出字段齐全吗？"
SYNC_OK, EXPORT_OK = "同步测试通过。", "已检查导出格式。"
COMMAND = "call login.cmd"
DRAFT = "保留草稿"
ANCHOR = "Anchor003 complete"
PANEL = "Dashboard"
SNAPSHOTS = Path(__file__).with_suffix("")


class Response:
    def __init__(self, result, hold):
        self.result = result
        self.started = Event()
        self.release = Event()
        if not hold:
            self.release.set()

    @property
    def messages(self):
        return self.body["messages"]


class Gateway(Provider):
    """Route by last user message, independently of concurrent arrival order."""

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        prompt = users(body["messages"])[-1]
        self.server.posts.append(body)
        if not self.server.responses[prompt]:
            self.data(400, {"error": {"message": f"Unexpected prompt {prompt}"}})
            return
        response = self.server.responses[prompt].popleft()
        response.body = body
        response.started.set()
        if response.result is None:
            self.data(400, {"error": {"message": "Request rejected"}})
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        try:
            self.wfile.write(b": connected\n\n")
            if not response.release.wait(80):
                return
            delta = response.result
            if isinstance(delta, str):
                delta = {"content": delta}
            finish = "tool_calls" if "tool_calls" in delta else "stop"
            item = {
                "index": 0,
                "delta": {"role": "assistant", **delta},
                "finish_reason": finish,
            }
            self.wfile.write(
                (
                    "data: " + json.dumps({"choices": [item]}) + "\n\ndata: [DONE]\n\n"
                ).encode()
            )
            self.wfile.flush()
        except OSError:
            # A cancelled task can close its own connection before late data.
            pass


class Dashboard(unittest.TestCase):
    def setUp(self):
        self.r = reading.Reading()
        self.addCleanup(self.r.doCleanups)
        self.r.setUp()
        self.server = self.r.server
        self.server.RequestHandlerClass = Gateway
        self.server.responses = defaultdict(deque)
        self.serial = 0
        self.cfg = self.r.home / "config.toml"
        self.project = self.r.project
        self.sessions = self.r.home / "state/sessions"
        self.mouse = False
        self.mono = False
        self.frames = []

    def start(self, size=LARGE, *, resume=False):
        self.size = size
        if self.mono:
            with self.cfg.open("a", encoding="utf8") as f:
                f.write('\n[ui]\ntheme = "mono"\n')
        self.chat = self.r.start(size, resume=resume, truecolor=True)
        return self.chat

    def expect(self, prompt, result, hold=False):
        if isinstance(result, dict):
            for call in result.get("tool_calls", []):
                self.serial += 1
                call["id"] = f"call-{self.serial}"
        response = Response(result, hold)
        self.addCleanup(response.release.set)
        self.server.responses[prompt].append(response)
        return response

    def received(self, *responses):
        for response in responses:
            self.assertTrue(response.started.wait(8), "\n".join(self.chat.rows()))

    def saved(self, name):
        return json.loads((self.sessions / f"{name}.json").read_text(encoding="utf8"))

    def panel(self):
        if self.mouse:
            return self.chat.step("\x1b[<0;4;1M\x1b[<0;4;1m", PANEL, "New task")
        return self.chat.step(F11, PANEL, "New task")

    def action(self, key, label, *terms, **kwargs):
        if self.mouse:
            return self.chat.click(label, *terms, **kwargs)
        return self.chat.step(key, *terms, **kwargs)

    def select(self, name):
        marker = ">" if self.mono else "❯"

        def selected(frame):
            return any(marker in row and name in row for row in frame.splitlines())

        if self.mouse:
            rows = self.chat.wait(PANEL, name)
            y = next(
                i for i, row in enumerate(rows) if re.match(rf"^\s*❯?\s*{name}\s", row)
            )
            point = f"{rows[y].index(name) + 1};{y + 1}"
            return self.chat.step(
                f"{ESC}[<0;{point}M{ESC}[<0;{point}m", name, predicate=selected
            )
        rows = self.chat.step(reading.HOME, PANEL, name)
        for _ in range(8):
            if selected("\n".join(rows)):
                return rows
            rows = self.chat.step(DOWN, PANEL, name)
        self.fail(f"Could not select {name}.\n" + "\n".join(rows))

    def create(
        self, title, prompt, *, stay=False, directory=None, worktree=False, model=None
    ):
        chat = self.chat
        self.action("n", "New task", "Prompt", "Directory", "Permission")
        chat.step(prompt, prompt)
        self.action("\t", "Title", "Title")
        chat.step(reading.CLEAR + title, title)
        if directory:
            chat.step("\t" + reading.CLEAR + str(directory), directory.name)
            chat.step("\t", "Worktree")
            if worktree:
                chat.step(RIGHT, "Yes")
            chat.step("\t", "Model")
            if model:
                chat.step(reading.CLEAR + model, model)
        if stay:
            self.action("\t" * 5 + RIGHT, "After start", "Stay here")
            return self.action(ENTER, "Start", PANEL, title, missing=["After start"])
        return self.action(ENTER, "Start", prompt, missing=["After start", PANEL])

    def capture(self, stage, rows):
        if self.mouse:
            return
        style = "mono" if self.mono else "dark"
        self.frames.append(self.r.frame(self.size, style, stage, rows))

    def snapshots(self):
        if self.mouse:
            return
        style = "mono" if self.mono else "dark"
        path = SNAPSHOTS / f"{self.size[0]}x{self.size[1]}-{style}.txt"
        # Mask only the animation phase, elapsed seconds and machine-local user.
        text = "".join(self.frames)
        text = re.sub(
            r"(?m)^     [⠁-⣿|\\/\-] Running \(\d+s\) +",
            lambda m: ("     " + ("|" if self.mono else "⠋") + " Running (xs)").ljust(
                len(m[0])
            ),
            text,
        )
        text = re.sub(r"(?m) +\d+s$", lambda m: "xs".rjust(len(m[0])), text)
        text = re.sub(
            r"(\\Users\\)([^\\\s.…]+)",
            lambda m: m[1] + "tester".ljust(len(m[2]), "x")[: len(m[2])],
            text,
        )
        text = re.sub(
            r"reading-([a-z0-9_]{1,7})(?=…|\.\.\.)",
            lambda m: "reading-" + "snapshot"[: len(m[1])],
            text,
        )
        if reading.RECORD:
            SNAPSHOTS.mkdir(exist_ok=True)
            path.write_text(text, encoding="utf8", newline="\n")
        if reading.COMPARE:
            self.assertEqual(text, path.read_text(encoding="utf8"))

    def replay(self, size, *, mono=False, mouse=False):
        self.mono, self.mouse = mono, mouse
        self.r.seed(8)
        (self.project / "login.cmd").write_text(
            "@echo off\necho LOGIN-CHECK>>runs.txt\necho LOGIN-ONLY\n"
        )
        runs = self.project / "runs.txt"
        a = self.expect(SYNC, SYNC_OK, hold=True)
        b = self.expect(LOGIN, cmd(COMMAND), hold=True)
        c = self.expect(EXPORT, EXPORT_OK, hold=True)
        pending = self.expect(LOGIN, "STALE LOGIN REPLY", hold=True)
        queued = self.expect(QUEUED, "重复测试通过。")
        chat = self.start(size, resume=True)
        chat.step(SYNC + ENTER, SYNC, "Thinking")
        self.received(a)
        before = chat.step(reading.FIND + "Anchor003" + ENTER, ANCHOR, "Latest")
        chat.step(DRAFT + reading.LEFT, DRAFT, ANCHOR)
        self.panel()
        self.create(B, LOGIN, stay=True)
        self.received(b)
        self.create(C, EXPORT, stay=True)
        self.received(c)
        self.assertFalse(any(g.release.is_set() for g in (a, b, c)))
        self.select(A)
        self.action(ENTER, "Open", DRAFT, ANCHOR, missing=[PANEL])
        b.release.set()
        notice = chat.wait(ANCHOR, DRAFT, B, missing=["Run this command?"])
        self.assertEqual(line(notice, ANCHOR), line(before, ANCHOR))
        self.capture("Background approval", notice)
        self.panel()
        self.select(B)
        waiting = chat.wait("Waiting", "Running", COMMAND, B, A, C)
        selected = chat.screen.buffer[line(waiting, COMMAND)]
        palette = COLORS["mono" if mono else "dark"]
        self.assertEqual(selected[2].fg, palette.focus)
        self.assertEqual(selected[4].bg, palette.selected)
        self.assertEqual(selected[4].reverse, mono)
        self.assertTrue(selected[4].bold)
        self.capture("Three tasks", waiting)
        c.release.set()
        moved = chat.wait("Completed", "Waiting", COMMAND, A, B, C)
        self.capture("Completion while login selected", moved)
        ready = self.action(
            "a",
            "Review",
            "Allow once",
            "Deny",
            COMMAND,
            B,
            "kazi",
            "Scope",
            "Directory",
        )
        self.capture("Review after reorder", ready)
        self.assertFalse(runs.exists())
        self.action("y", "Allow once", PANEL, B, missing=["Allow once"])
        self.received(pending)
        self.assertEqual(runs.read_text().splitlines(), ["LOGIN-CHECK"])
        self.assertIn("LOGIN-ONLY", pending.messages[-1]["content"])
        self.assertEqual(users(pending.messages), [LOGIN])
        self.select(C)
        self.action(ENTER, "Open", EXPORT_OK, missing=[PANEL, DRAFT, SYNC, LOGIN])
        self.panel()
        self.select(A)
        self.action("r", "Reply", A, "Send")
        chat.step(QUEUED, QUEUED)
        self.action(ENTER, "Send", PANEL, "1 queued")
        self.assertFalse(queued.started.is_set())
        self.select(B)
        self.action("x", "Stop", "Confirm stop", B)
        self.action("y", "Confirm stop", "Stopped", B, "Running")
        pending.release.set()
        self.select(A)
        restored = self.action(ENTER, "Open", DRAFT, ANCHOR, missing=[PANEL])
        self.assertEqual(line(restored, ANCHOR), line(before, ANCHOR))
        draft = "保留草！稿"
        chat.step("！", draft, ANCHOR)
        a.release.set()
        self.received(queued)
        held = chat.wait(ANCHOR, draft, " new", missing=["■", "[x]"])
        self.assertEqual(line(held, ANCHOR), line(before, ANCHOR))
        self.action(ESC + "[1;5F", " new", SYNC_OK, "重复测试通过。", draft)
        self.assertEqual(users(queued.messages)[-2:], [SYNC, QUEUED])
        self.assertEqual(assistants(queued.messages)[-1], SYNC_OK)
        self.panel()
        self.select(B)
        self.action(
            ENTER, "Open", "Task cancelled", LOGIN, missing=["STALE LOGIN REPLY", PANEL]
        )
        self.assertEqual(len(self.server.posts), 5)
        self.assertEqual(users(self.saved(B)["messages"]), [LOGIN])
        self.assertEqual(users(self.saved(C)["messages"]), [EXPORT])
        self.assertEqual(assistants(self.saved(C)["messages"]), [EXPORT_OK])
        self.assertNotIn("STALE LOGIN REPLY", json.dumps(self.saved(B)))
        self.snapshots()

    def test_small(self):
        self.replay(SMALL)

    def test_large(self):
        self.replay(LARGE)

    def test_mono(self):
        self.replay(SMALL, mono=True)

    def test_mouse_small(self):
        self.replay(SMALL, mouse=True)

    def test_mouse_large(self):
        self.replay(LARGE, mouse=True)

    def test_switch(self):
        chat = self.start()
        a = self.expect(SYNC, SYNC_OK, hold=True)
        b = self.expect(LOGIN, "登录测试通过。", hold=True)
        chat.step(SYNC + ENTER, SYNC, "Thinking")
        self.received(a)
        chat.step(DRAFT, DRAFT)
        chat.step(NEW, "deepseek-chat", missing=[SYNC, DRAFT, "busy", "Thinking"])
        chat.step(LOGIN + ENTER, LOGIN, "Thinking")
        self.received(b)
        self.assertFalse(a.release.is_set())
        chat.step(PREV, DRAFT, SYNC, "Thinking", missing=[LOGIN])
        chat.step(NEXT, LOGIN, "Thinking", missing=[SYNC, DRAFT])
        chat.step(SWITCH, A, "Search")
        chat.step(A + ENTER, SYNC, DRAFT, "Thinking", missing=["Search", LOGIN])
        b.release.set()
        chat.step(NEXT, "登录测试通过。", missing=[DRAFT, SYNC, "Thinking"])
        chat.step("/dashboard" + ENTER, PANEL, "Running", "Completed")
        self.select(A)
        chat.step(ENTER, DRAFT, SYNC, "Thinking")
        a.release.set()
        chat.wait(SYNC_OK, DRAFT, missing=["Thinking", "■"])
        self.assertEqual([users(r.messages) for r in (a, b)], [[SYNC], [LOGIN]])

    def test_reordered_approvals(self):
        chat = self.start()
        log = self.project / "runs.txt"
        for name in ("alpha", "beta"):
            (self.project / f"{name}.cmd").write_text(
                f"@echo off\necho {name}>>runs.txt\necho completed-{name}\n"
            )
        a = self.expect(SYNC, cmd("call alpha.cmd"), hold=True)
        denied = self.expect(SYNC, "第一项已拒绝。")
        self.expect(LOGIN, cmd("call beta.cmd"))
        allowed = self.expect(LOGIN, "第二项已批准。")
        chat.step(SYNC + ENTER, "Thinking")
        self.received(a)
        self.panel()
        self.create(B, LOGIN, stay=True)
        chat.wait("Waiting", "call beta.cmd")
        self.select(B)
        chat.step("\x03", "Quit Kazi?", A, B, "Confirm quit", "2 active")
        old = chat.step("n", PANEL, "call beta.cmd", "Running")
        self.assertFalse(log.exists())
        # A now takes B's old position. Review must still act on B.
        a.release.set()
        moved = chat.wait("2 Waiting", "call alpha.cmd", "call beta.cmd")
        self.assertNotEqual(line(old, "call beta.cmd"), line(moved, "call beta.cmd"))
        chat.step("a", "Allow once", "call beta.cmd", B, missing=["call alpha.cmd"])
        chat.resize(*SMALL)
        chat.wait("Allow once", "call beta.cmd", "Deny", missing=["call alpha.cmd"])
        chat.step("yy", PANEL, "Completed", "call alpha.cmd", "第二项已批准。")
        self.received(allowed)
        self.assertEqual(log.read_text().splitlines(), ["beta"])
        self.assertFalse(denied.started.is_set())
        self.select(A)
        chat.click("Review", "call alpha.cmd", "Deny", A)
        chat.click("Deny", PANEL, "第一项已拒绝。")
        self.received(denied)
        self.assertIn("declined to run this command", denied.messages[-1]["content"])
        self.assertIn("completed-beta", allowed.messages[-1]["content"])
        self.assertEqual(log.read_text().splitlines(), ["beta"])
        chat.step(ESC, "第一项已拒绝。")

    def test_permissions(self):
        chat = self.start()
        local, foreign = self.project / "sync.txt", self.project / "login.txt"
        self.expect(LOGIN, write(foreign.name, "proposed"))
        self.expect(LOGIN, "已放弃更改。")
        self.expect(SYNC, write(local.name, "applied"))
        self.expect(SYNC, SYNC_OK)
        self.panel()
        chat.step("n", "Permission", "Prompt")
        chat.step(LOGIN + "\t" + B + "\t" * 4 + RIGHT, "review", "Permission")
        chat.step(ENTER, "Review changes", foreign.name)
        self.assertFalse(foreign.exists())
        chat.step(PREV, "Edit", missing=["Review changes"])
        chat.step(SYNC + ENTER, SYNC_OK, "Edit", local.name)
        self.assertEqual(local.read_text(), "applied")
        chat.step(NEXT, "Review changes", foreign.name)
        chat.step(ESC, "已放弃更改。", missing=["Review changes"])
        self.assertFalse(foreign.exists())
        self.assertEqual(local.read_text(), "applied")

    def test_retry_and_close(self):
        chat = self.start()
        self.expect(LOGIN, None)
        retry = self.expect(LOGIN, "登录验证通过。", hold=True)
        self.expect(AGAIN, "导出字段齐全。")
        self.expect(EXPORT, None)
        chat.step(LOGIN + ENTER, "HTTP 400", "/retry")
        self.panel()
        chat.step("t", "Running", A)
        self.received(retry)
        retry.release.set()
        chat.wait("登录验证通过。", "Completed")
        chat.step("p", A, "Pinned", "Unpin")
        chat.step("e", "Rename")
        chat.step(reading.CLEAR + B + ENTER, B, "Completed")
        chat.step("g", "Group by status", B)
        chat.step("/" + B, B, "Find")
        chat.step(ESC, B)
        chat.step("r", "Send")
        chat.step(AGAIN + ENTER, "导出字段齐全。")
        self.assertEqual(users(self.server.posts[-1]["messages"]), [LOGIN, AGAIN])
        self.create(C, EXPORT)
        chat.wait("HTTP 400")
        self.panel()
        self.select(B)
        chat.step("d", "Close", B)
        chat.step("y", C, missing=[B])
        chat.step(ESC, "HTTP 400")
        chat.step(SWITCH, B)

    def directory(self, worktree):
        cfg = self.cfg.read_text(encoding="utf8")
        cfg = re.sub(r"(?m)^sandbox_root = .*\n", "", cfg)
        cfg = cfg.replace("instructions = false", "instructions = true")
        cfg = cfg.replace(
            "allow_commands = []", 'allow_commands = ["call location.cmd"]'
        )
        self.cfg.write_text(cfg, encoding="utf8")
        destination = self.r.home / ("separate-tree" if worktree else "second-project")

        def git(root, *args):
            return subprocess.run(
                ["git", "-c", "core.hooksPath=", *args],
                cwd=root,
                check=True,
                capture_output=True,
                text=True,
            ).stdout.strip()

        def project(root, tag):
            root.mkdir(exist_ok=True)
            git(root, "init", "-q", "-b", "main")
            (root / "sample.txt").write_text(tag, encoding="utf8")
            (root / "AGENTS.md").write_text(f"RULES-{tag}", encoding="utf8")
            (root / "location.cmd").write_text(
                "@echo off\necho %CD%\ntype sample.txt\n"
            )

        project(self.project, "SOURCE")
        source = self.project / "sample.txt"
        dest = destination / "sample.txt"
        if worktree:
            git(self.project, "add", "sample.txt", "AGENTS.md", "location.cmd")
            git(
                self.project,
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--no-gpg-sign",
                "-qm",
                "Baseline",
            )
            source.write_text("LOCAL-ONLY")
        else:
            project(destination, "TARGET")
        baseline = source.read_text()
        expected = "SOURCE" if worktree else "TARGET"
        chat = self.start()
        a = self.expect(SYNC, tool("read_file", path="sample.txt"))
        last = self.expect(SYNC, SYNC_OK, hold=True)
        b = self.expect(LOGIN, tool("read_file", path="sample.txt"))
        command = self.expect(LOGIN, cmd("call location.cmd"))
        change = self.expect(LOGIN, write("sample.txt", "REPLACEMENT"))
        done = self.expect(LOGIN, "更新完毕。")
        chat.step(SYNC + ENTER, "Read sample.txt", "Thinking")
        self.received(last)
        self.panel()
        self.create(
            B, LOGIN, directory=destination, worktree=worktree, model="local/test-spare"
        )
        chat.wait("更新完毕。", "sample.txt  +1 -1", "call location.cmd · exit 0", "test-spare", timeout=12)
        self.received(a, b, command, change, done)
        self.assertEqual(a.body["model"], reading.MODELS[0])
        self.assertEqual(b.body["model"], reading.MODELS[1])
        self.assertIn("RULES-SOURCE", a.messages[0]["content"])
        self.assertIn("RULES-" + expected, b.messages[0]["content"])
        self.assertIn(baseline, last.messages[-1]["content"])
        self.assertIn(expected, command.messages[-1]["content"])
        output = change.messages[-1]["content"]
        self.assertIn(str(destination).lower(), output.lower())
        self.assertIn(expected, output)
        self.assertEqual(source.read_text(), baseline)
        self.assertEqual(dest.read_text(), "REPLACEMENT")
        chat.step("/undo" + ENTER, "y confirm", "REPLACEMENT", expected)
        chat.step(
            "y", missing=["y confirm"], predicate=lambda _: dest.read_text() == expected
        )
        self.assertEqual(source.read_text(), baseline)
        if worktree:
            self.assertEqual(
                git(destination, "rev-parse", "--abbrev-ref", "HEAD"), "HEAD"
            )
        last.release.set()
        chat.wait("更新完毕。", missing=["y confirm", "i edit"])
        self.expect(AGAIN, tool("read_file", path=str(source)))
        blocked = self.expect(AGAIN, "无法跨项目读取。")
        chat.step(AGAIN + ENTER, "无法跨项目读取。")
        self.assertIn("outside the sandbox", blocked.messages[-1]["content"])
        chat.step(PREV, SYNC_OK, "deepseek-chat", missing=["更新完毕。"])
        chat.close()
        self.assertEqual(dest.read_text(), expected)

    def test_two_projects(self):
        self.directory(False)

    def test_worktree(self):
        self.directory(True)

    def test_shared_conflict(self):
        path = self.project / "sample.txt"
        path.write_text("BASE")
        chat = self.start()
        self.expect(SYNC, write("sample.txt", "SYNC-VALUE"))
        a = self.expect(SYNC, SYNC_OK, hold=True)
        self.expect(LOGIN, write("sample.txt", "LOGIN-VALUE"))
        b = self.expect(LOGIN, "修改检查完毕。")
        chat.step(SYNC + ENTER, "sample.txt", "Thinking")
        self.received(a)
        self.assertEqual(path.read_text(), "SYNC-VALUE")
        self.panel()
        self.create(B, LOGIN)
        chat.wait("Shared file conflict", "sample.txt", A)
        self.assertEqual(path.read_text(), "SYNC-VALUE")
        path.write_text("MANUAL")
        chat.step("y", "修改检查完毕。")
        self.received(b)
        self.assertEqual(path.read_text(), "MANUAL")
        self.assertNotIn("Wrote", b.messages[-1]["content"])
        a.release.set()
        chat.step(PREV, SYNC_OK)
        chat.step("/undo" + ENTER, "MANUAL", "sample.txt")
        self.assertEqual(path.read_text(), "MANUAL")


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
