"""Issue #43. Windows ConPTY, temporary Git repositories and a loopback model.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/reviews.py
Use --record / --compare for whole-screen text. The PR fixture uses Windows'
local .NET Framework C# compiler to provide an isolated read-only gh.exe.
"""

import io
import json
import os
import re
import shutil
import subprocess
import sys
import unittest
from collections import deque
from pathlib import Path

import dashboard
import reading
from composer import DOWN, UP
from recovery import users
from terminal import ENTER, ESC, Chat
from turns import LARGE, SMALL

OPEN = ESC + "n"
ANSWER, GIT, PREVIEW = "Answer notes", "Git review", "Feedback draft"
REPEATED = "这是重复段落。"
ITEM = "- 使用认证代理"
CODE = "result = send()"
ARTICLE = f"{REPEATED}\n\n{ITEM}\n\n{REPEATED}\n\n```python\n{CODE}\n```"
SOURCE, KEEP, ASYNC = "请给出处", "保留这项", "这里改成异步处理"
DRAFT, EXTRA = "保留原输入", "请逐项回答。"
NAME = "sync.py"
BASE, COMMIT = "RELEASE = 1", "RELEASE = 2"
RETRY, TIMEOUT = "retry = 0", "timeout = 0"
FIX = "retry = 3"
DEBUG = "print('UNSTAGED-debug')"
STAGED = f"{COMMIT}\n{RETRY}\n{TIMEOUT}\n"
WORKTREE = STAGED + DEBUG + "\n"
PROBLEM, SECOND = "Retries disabled", "Timeout disabled"
FOCUS, QUESTION, REPLY = (
    "请重点核对重试次数",
    "为什么要改这里？",
    "网络错误后无法重试。",
)


def text_of(body):
    return "\n".join(message["content"] for message in body["messages"])


class Gateway(reading.Server):
    def do_POST(self):
        raw = self.rfile.read(int(self.headers["Content-Length"]))
        body = json.loads(raw)
        self.server.requests.append(body)
        if body.get("stream"):
            source, self.rfile = self.rfile, io.BytesIO(raw)
            try:
                super().do_POST()
            finally:
                self.rfile = source
            return
        reply = self.server.responses.popleft()(text_of(body))
        self.data(
            200,
            {
                "choices": [
                    {
                        "message": {"role": "assistant", "content": reply},
                        "finish_reason": "stop",
                    }
                ]
            },
        )


def issues(prompt):
    findings = []
    for old, new, evidence, impact, level in [
        (TIMEOUT, "timeout = 10", SECOND, "May wait forever", "medium"),
        (RETRY, FIX, PROBLEM, "Transient errors fail", "high"),
    ]:
        row = re.search(
            r"(?m)^\s*(\d+) \| sync\.py \| \+" + re.escape(old) + "$", prompt
        )
        if row:
            findings.append(
                {
                    "severity": level,
                    "row": int(row[1]),
                    "evidence": evidence,
                    "impact": impact,
                    "old": old,
                    "replacement": new,
                }
            )
    return json.dumps({"findings": findings})


class Reviews(unittest.TestCase):
    def setUp(self):
        self.r = reading.Reading()
        self.addCleanup(self.r.doCleanups)
        self.r.setUp()
        self.home, self.project = self.r.home, self.r.project
        self.path = self.project / NAME
        self.server = self.r.server
        self.server.RequestHandlerClass = Gateway
        self.requests = self.server.requests = []
        self.server.responses = deque()
        self.frames = []
        # The TUI can find the fixture CLI, Git and Windows system utilities.
        # No user GitHub credentials or desktop clipboard are required.
        self.bin = self.home / "bin"
        self.bin.mkdir()
        self.env = {
            "KAZI_OSC52": "only",
            "NO_PROXY": "127.0.0.1",
            "NO_COLOR": "",
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_AUTHOR_DATE": "2025-04-12T10:00:00+00:00",
            "GIT_COMMITTER_DATE": "2025-04-12T10:00:00+00:00",
            "PATH": os.pathsep.join(
                map(
                    str,
                    [
                        self.bin,
                        Path(shutil.which("git")).parent,
                        Path(os.environ["WINDIR"]) / "System32",
                    ],
                )
            ),
        }

    def start(self, size=LARGE, mouse=False):
        self.size, self.mouse = size, mouse
        self.chat = Chat(
            self.home,
            "reading",
            binary=reading.EXE,
            width=size[0],
            height=size[1],
            extra=self.env,
        )
        self.addCleanup(self.chat.close)
        self.addCleanup(self.server.gate.set)
        self.r.chat = self.chat
        self.chat.wait(
            "main" if not self.path.exists() else "feature",
            reading.MODELS[0],
            timeout=12,
        )
        return self.chat

    def git(self, *args):
        return subprocess.check_output(
            [
                "git",
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                *args,
            ],
            cwd=self.project,
            env={**os.environ, **self.env},
        )

    def repo(self, *, dirty=True):
        self.git("init", "--quiet", "-b", "main")
        self.path.write_bytes(f"{BASE}\nretry = 1\ntimeout = 1\n".encode())
        self.git("add", NAME)
        self.git("commit", "--quiet", "-m", "base")
        self.git("switch", "--quiet", "-c", "feature")
        self.path.write_bytes(
            self.path.read_bytes().replace(BASE.encode(), COMMIT.encode())
        )
        self.git("commit", "--quiet", "-am", "release")
        if dirty:
            self.path.write_bytes(STAGED.encode())
            self.git("add", NAME)
            self.path.write_bytes(WORKTREE.encode())
        self.original = self.snapshot_git()

    def snapshot_git(self):
        return (
            self.git("rev-parse", "HEAD"),
            self.git("show", ":" + NAME),
            self.path.read_bytes(),
            self.git("status", "--porcelain"),
        )

    def capture(self, title, rows):
        frame = self.r.frame(self.size, "dark", title, rows)
        self.frames.append(frame.replace(str(Path.home()), r"C:\Users\tester"))

    def snapshot(self, stem):
        width, height = self.size
        path = Path(__file__).with_suffix("") / f"{stem}-{width}x{height}.txt"
        text = "".join(self.frames)
        if reading.RECORD:
            path.parent.mkdir(exist_ok=True)
            path.write_text(text, encoding="utf8", newline="\n")
        if reading.COMPARE:
            self.assertEqual(text, path.read_text(encoding="utf8"))

    def action(self, key, label, *terms, **kwargs):
        if self.mouse:
            return self.chat.click(label, *terms, **kwargs)
        return self.chat.step(key, *terms, **kwargs)

    def answer(self, size, mouse):
        c = self.start(size, mouse)
        # Create a second open session without sending another message.
        self.server.script.append((ARTICLE, "gate"))
        c.step("介绍发送策略" + ENTER, "Thinking")
        c.step(dashboard.NEW, "2 chats", missing=["介绍发送策略"])
        self.server.gate.set()
        c.step(dashboard.PREV, CODE, missing=["■"])
        c.step(DRAFT + OPEN, ANSWER, ITEM, CODE)
        for row, label, comment in [
            (8, CODE, ASYNC),
            (5, REPEATED, KEEP),
            (3, ITEM, "出处"),
        ]:
            if mouse:
                c.click(label, f"Line {row}")
            else:
                c.step(reading.HOME + DOWN * (row - 1), f"Line {row}")
            self.action(ENTER, "Add note", "Add note", "Save")
            c.step(comment + ENTER, ANSWER, comment, missing=["Enter Save"])
        self.action(ENTER, "Edit note", "Edit note", "Save")
        c.step("\x05" + reading.CLEAR + SOURCE + ENTER, ANSWER, "3 notes", SOURCE)
        self.action("]", "Next", "Line 5", KEEP)
        self.action("d", "Delete", "2 notes", "Note deleted")
        restored = self.action("u", "Undo", "3 notes", "Undone")
        self.capture("Notes", restored)
        c.resize(*((120, 34) if size == SMALL else (80, 24)))
        c.step(reading.HOME, ANSWER, "3 notes")
        c.step(ESC, DRAFT, missing=[ANSWER])
        c.step(dashboard.NEXT, "2 chats", missing=[DRAFT, CODE])
        c.step(dashboard.PREV, DRAFT, CODE)
        c.resize(*size)
        c.step(OPEN, ANSWER, "3 notes")
        preview = self.action("p", "Preview", PREVIEW, SOURCE, KEEP, ASYNC)
        self.capture("Feedback", preview)
        c.step("\x05" + EXTRA, EXTRA)
        self.action(ENTER, "Review send", "y Send")
        c.step(ESC, PREVIEW, EXTRA)
        c.step(ESC, ANSWER, "3 notes")
        self.assertEqual(len(self.requests), 1)
        c.step("p", PREVIEW, EXTRA)
        c.step(ENTER, "y Send")
        self.server.script.append(("已收到批注。", "finish"))
        self.action("y", "Send", "已收到批注。", missing=["■"])
        self.assertEqual(len(self.requests), 2)
        feedback = users(self.requests[-1]["messages"])[-1]
        self.assertNotIn(DRAFT, feedback)
        c.wait(DRAFT, predicate=lambda screen: DRAFT in screen.splitlines()[-1])
        for row, label, comment in [
            (3, ITEM, SOURCE),
            (5, REPEATED, KEEP),
            (8, CODE, ASYNC),
        ]:
            self.assertIn(f"Line {row}\n> {label}\nNote: {comment}", feedback)
            self.assertEqual(feedback.count(comment), 1)
        self.assertLess(feedback.index(SOURCE), feedback.index(KEEP))
        self.assertLess(feedback.index(KEEP), feedback.index(ASYNC))
        self.assertIn(EXTRA, feedback)
        self.assertEqual(feedback.count(REPEATED), 1)
        self.snapshot("answer")

    def test_answer_keyboard(self):
        self.answer(SMALL, False)

    def test_answer_mouse(self):
        self.answer(LARGE, True)

    def test_code_block(self):
        c = self.start()
        self.r.ask("介绍发送策略。", ARTICLE, CODE)
        c.step("/review answer" + ENTER, ANSWER, CODE)
        c.step(reading.HOME + DOWN * 7 + "b", "Lines 7-9")
        c.step(ENTER + ASYNC + ENTER, "1 note", ASYNC)
        c.step("p", PREVIEW, ASYNC, "Lines 7-9", CODE, "```python")
        self.assertEqual(len(self.requests), 1)

    def scope(self, target, *present, missing=()):
        rows = self.chat.step(
            "/review " + target + ENTER,
            GIT,
            NAME,
            *present,
            missing=missing,
            timeout=12,
        )
        self.assertEqual(self.requests, [])
        return rows

    def test_ranges(self):
        self.repo()
        c = self.start((160, 46))
        c.step("/review" + ENTER, GIT, "Staged", "Unstaged")
        c.step(ENTER, GIT, "HEAD", "index", "+" + RETRY, missing=[DEBUG])
        c.step(ESC, "deepseek-chat", missing=[GIT])
        for target, present, absent in [
            ("unstaged", ["Unstaged", "+" + DEBUG], ["+" + RETRY]),
            ("worktree", ["Staged", "Unstaged", "+" + RETRY, "+" + DEBUG], []),
            (
                "base main",
                ["Base main...HEAD", "-" + BASE, "+" + COMMIT],
                [DEBUG, RETRY],
            ),
            ("commit HEAD", ["Commit", "-" + BASE, "+" + COMMIT], [DEBUG, RETRY]),
        ]:
            with self.subTest(target=target):
                self.scope(target, *present, missing=absent)
                c.step(ESC, "deepseek-chat", missing=[GIT])
        self.assertEqual(self.snapshot_git(), self.original)

    def test_no_fallback(self):
        self.repo(dirty=False)
        c = self.start()
        c.step("/review staged" + ENTER, "No changes", missing=["Analyze"])
        c.step(ESC, "deepseek-chat", missing=[GIT])
        c.step(
            "/review commit missing" + ENTER, "commit unavailable", missing=["Analyze"]
        )
        c.step(ESC, "deepseek-chat", missing=[GIT])
        c.step("/review base missing" + ENTER, "base unavailable", missing=["Analyze"])
        self.assertEqual(self.requests, [])
        self.assertEqual(self.snapshot_git(), self.original)

    def test_custom_command(self):
        self.repo()
        commands = self.project / ".kazi/commands"
        commands.mkdir(parents=True)
        (commands / "review.md").write_text("CUSTOM-BODY $ARGUMENTS", encoding="utf8")
        before = self.snapshot_git()
        c = self.start()
        c.step(
            "/review" + ENTER,
            GIT,
            "Built-in /review",
            "Staged",
            missing=["CUSTOM-BODY"],
        )
        c.step(ENTER, "Staged", "+" + RETRY, missing=[DEBUG, "CUSTOM-BODY"])
        self.assertEqual(self.requests, [])
        self.assertEqual(self.snapshot_git(), before)
        c.step(ESC, "deepseek-chat", missing=[GIT])
        self.r.ask("/project:review " + NAME, "已调用项目命令。", "已调用项目命令。")
        self.assertEqual(len(self.requests), 1)
        self.assertEqual(users(self.requests[0]["messages"]), ["CUSTOM-BODY " + NAME])
        self.assertEqual(self.snapshot_git(), before)

    def gh_stub(self):
        # Windows CreateProcess needs an .exe for Command::new("gh"). No remote,
        # token, real gh invocation or GitHub API call is involved in this test.
        compiler = (
            Path(os.environ["WINDIR"]) / "Microsoft.NET/Framework64/v4.0.30319/csc.exe"
        )
        source = self.bin / "Fixture.cs"
        source.write_text(
            """
using System;
using System.IO;
class Fixture {
    static int Main(string[] args) {
        string root = AppDomain.CurrentDomain.BaseDirectory;
        string command = String.Join(" ", args);
        File.AppendAllText(root + "calls.txt", command + Environment.NewLine);
        if (command == "pr view 7 --json baseRefOid,headRefOid,url,changedFiles,additions,deletions")
            Console.Write(File.ReadAllText(root + "view.json"));
        else if (command == "pr diff 7 --color never")
            Console.Write(File.ReadAllText(root + "diff.txt"));
        else {
            Console.Error.WriteLine("Access denied");
            return 1;
        }
        return 0;
    }
}
""",
            encoding="utf8",
        )
        subprocess.run(
            [compiler, "/nologo", "/out:gh.exe", source], cwd=self.bin, check=True
        )
        self.assertTrue((self.bin / "gh.exe").is_file())
        meta = {
            "baseRefOid": self.git("rev-parse", "main").decode().strip(),
            "headRefOid": self.git("rev-parse", "HEAD").decode().strip(),
            "url": "https://github.com/fixture/repo/pull/7",
            "changedFiles": 1,
            "additions": 1,
            "deletions": 1,
        }
        (self.bin / "view.json").write_text(json.dumps(meta), encoding="utf8")
        (self.bin / "diff.txt").write_bytes(self.git("diff", "main", "HEAD"))
        return self.bin / "calls.txt"

    def test_pr(self):
        self.repo()
        log = self.gh_stub()
        c = self.start((160, 40))
        self.scope("pr 7", "pull/7", "+" + COMMIT, "-" + BASE, missing=[DEBUG, RETRY])
        c.step(ESC, "deepseek-chat", missing=[GIT])
        c.step("/review pr 9" + ENTER, "PR unavailable", missing=["Analyze"])
        calls = log.read_text().splitlines()
        self.assertEqual(
            [line.split()[:3] for line in calls],
            [
                ["pr", "view", "7"],
                ["pr", "diff", "7"],
                ["pr", "view", "7"],
                ["pr", "view", "9"],
            ],
        )
        self.assertEqual(self.requests, [])
        self.assertEqual(self.snapshot_git(), self.original)

    def analyze(self):
        self.server.responses.append(issues)
        rows = self.action(
            "a",
            "Analyze",
            "Findings",
            "high",
            PROBLEM,
            "Transient errors fail",
            "Evidence",
            "Impact",
        )
        self.assertEqual(len(self.requests), 1)
        self.assertFalse(self.requests[0].get("tools"))
        prompt = text_of(self.requests[0])
        self.assertNotIn(DEBUG, prompt)
        expected = self.git("diff", "--cached").decode().splitlines()
        for i, line in enumerate(expected, 1):
            self.assertIn(f"{i} | {NAME} | {line}", prompt)
        self.assertEqual(self.snapshot_git(), self.original)
        return rows

    def git_walkthrough(self, size, mouse):
        self.repo()
        c = self.start(size, mouse)
        staged = self.scope(
            "staged", "Staged", "+" + RETRY, "+" + TIMEOUT, missing=[DEBUG]
        )
        self.capture("Staged changes", staged)
        if mouse:
            c.click("+" + RETRY, "sync.py:2")
        else:
            c.step(reading.END + UP, "sync.py:2")
        self.action(ENTER, "Add note", "Add note", "Save")
        c.step(FOCUS + ENTER, GIT, "1 note", FOCUS)
        self.action("p", "Preview", PREVIEW, FOCUS, RETRY, missing=[DEBUG])
        c.step(ESC, GIT, "1 note")
        self.assertEqual(self.requests, [])
        self.assertEqual(self.snapshot_git(), self.original)
        self.capture("Findings", self.analyze())
        self.assertIn(FOCUS, text_of(self.requests[0]))
        self.action(ENTER, "Diff", GIT, "sync.py:2", "+" + RETRY)
        self.action("g", "Findings", "Findings", PROBLEM)
        self.server.responses.append(lambda _: REPLY)
        self.action("d", "Discuss", "Discuss", "Enter Ask")
        c.step(QUESTION, QUESTION)
        self.action(ENTER, "Ask", REPLY)
        self.assertEqual(len(self.requests), 2)
        discussion = self.requests[-1]
        self.assertFalse(discussion.get("tools"))
        for item in [QUESTION, PROBLEM]:
            self.assertIn(item, text_of(discussion))
        self.assertNotIn(DEBUG, text_of(discussion))
        self.assertEqual(self.snapshot_git(), self.original)
        self.action(ESC, "Back", "Findings", PROBLEM)
        self.action(DOWN, "medium", SECOND)
        self.action("i", "Ignore", "Ignored")
        self.action(UP, "high", PROBLEM)
        self.action(" ", "Select", "[x]", PROBLEM)
        fixes = self.action("f", "Review fixes", "Review fixes", FIX, "y Apply")
        self.capture("Selected fix", fixes)
        self.assertEqual(self.snapshot_git(), self.original)
        c.step(ESC, "Findings", "[x]")
        self.assertEqual(self.snapshot_git(), self.original)
        c.step("f", "Review fixes", FIX, "y Apply")
        self.action("y", "Apply", "Applied")
        checked = self.action("v", "Recheck", "Resolved", "Still present")
        self.capture("Working tree recheck", checked)
        expected = WORKTREE.replace(RETRY, FIX).encode()
        head, index, worktree, status = self.snapshot_git()
        self.assertEqual(worktree, expected)
        self.assertEqual(
            (head, index, status),
            (self.original[0], self.original[1], self.original[3]),
        )
        self.assertEqual(len(self.requests), 2)
        self.snapshot("git")
        self.path.write_bytes(expected + b"# changed elsewhere\n")
        c.step("v", "Unverified", missing=["Resolved", "Still present"])
        self.assertEqual(self.path.read_bytes(), expected + b"# changed elsewhere\n")
        self.assertEqual(len(self.requests), 2)

    def test_git_keyboard(self):
        self.git_walkthrough(SMALL, False)

    def test_git_mouse(self):
        self.git_walkthrough(LARGE, True)

    def test_stale_fix(self):
        self.repo()
        c = self.start()
        self.scope("staged", "+" + RETRY)
        self.analyze()
        c.step(" f", "Review fixes", "y Apply")
        self.path.write_bytes(WORKTREE.replace(RETRY, "retry = 88").encode())
        self.git("add", NAME)
        newer = self.snapshot_git()
        c.step("y", "Snapshot changed")
        self.assertEqual(self.snapshot_git(), newer)
        self.assertEqual(len(self.requests), 1)

    def test_read_only(self):
        self.repo()
        c = self.start()
        c.step("/permission read-only" + ENTER, "Read-only")
        self.scope("staged", "+" + RETRY)
        self.analyze()
        c.step(" f", "read-only", missing=["y Apply"])
        self.assertEqual(self.snapshot_git(), self.original)

    def test_hunk_and_file_notes(self):
        self.repo()
        c = self.start((140, 46))
        self.scope("staged", "+" + RETRY)
        c.step("h", "sync.py:1-3 · Hunk")
        c.step(ENTER + FOCUS + ENTER, "1 note", FOCUS)
        c.step("f", "sync.py · File")
        c.step(ENTER + "对照配置" + ENTER, "2 notes", "对照配置")
        c.step(
            "p",
            PREVIEW,
            FOCUS,
            "对照配置",
            "sync.py · File",
            "sync.py:1-3 · Hunk",
            missing=[DEBUG],
        )
        c.step(ENTER, "Send feedback?", "y Send")
        self.assertEqual(self.requests, [])
        self.server.responses.append(lambda _: REPLY)
        c.step("y", "Discussion", REPLY)
        self.assertEqual(len(self.requests), 1)
        self.assertFalse(self.requests[0].get("tools"))
        prompt = text_of(self.requests[0])
        for note in [FOCUS, "对照配置"]:
            self.assertIn(note, prompt)
        self.assertNotIn(DEBUG, prompt)
        self.assertEqual(self.snapshot_git(), self.original)

    def test_mismatched_replacement(self):
        self.repo()
        c = self.start()
        self.scope("staged", "+" + RETRY)

        def wrong(prompt):
            data = json.loads(issues(prompt))
            for finding in data["findings"]:
                finding["old"] = "wrong original"
            return json.dumps(data)

        self.server.responses.append(wrong)
        c.step("a", "Findings", PROBLEM, "Manual review")
        c.step(" ", "No exact single-line fix", missing=["[x]"])
        c.step("f", "Select a finding", missing=["y Apply"])
        self.assertEqual(self.snapshot_git(), self.original)

    def test_stale_before_analysis(self):
        self.repo()
        c = self.start()
        self.scope("staged", "+" + RETRY, missing=[DEBUG])
        self.git("add", NAME)
        newer = self.snapshot_git()
        c.step("a", "Snapshot changed", missing=[DEBUG])
        self.assertEqual(self.snapshot_git(), newer)
        self.assertEqual(self.requests, [])


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
