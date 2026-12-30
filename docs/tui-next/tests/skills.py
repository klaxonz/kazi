"""Issue #45. Direct skill tasks through Windows ConPTY and a loopback model.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/skills.py
Use --record or --compare for whole-screen keyboard and mouse replays.
"""

import json
import sys
import unittest
from pathlib import Path

import dashboard
import reading
from attachments import LINE1, LINE4, MIDDLE, SOURCE
from commands import CLEAR, PALETTE, TAB
from composer import LEFT, paste
from recovery import tool, users
from terminal import ENTER, ESC, Chat
from turns import LARGE, SMALL

SKILL, PROJECT, GLOBAL = (
    "/skill:release",
    "/skill:project:release",
    "/skill:global:release",
)
DESC = "Shipcheck release readiness"
BODY = "PROJECT-STEP-73: Check build artifacts."
GLOBAL_BODY = "GLOBAL-STEP-82: List release gates."
CUSTOM = "CUSTOM-STEP-91"
HINT = "[check|publish] <file>"
ARGS = "只检查 0.33.0 的发布准备情况"
TASK = SKILL + " " + ARGS
PANEL = "Skill preview"
SENT = "已核对发布准备情况。"
TOKEN = "# User-selected skill:"
DRAFT = "保留草稿"


class Skills(unittest.TestCase):
    def setUp(self):
        self.d = dashboard.Dashboard()
        self.addCleanup(self.d.doCleanups)
        self.d.setUp()
        self.r = self.d.r
        self.project, self.home = self.r.project, self.r.home
        self.config = self.home / "config.toml"
        self.local = self.project / ".kazi/skills"
        self.shared = self.home / "shared"
        self.shared.mkdir()
        self.server = self.r.server
        self.server.RequestHandlerClass = reading.Server
        self.posts = self.server.posts
        self.frames = []
        self.path = self.install(front=f'argument-hint: "{HINT}"')
        (self.project / "sync.txt").write_bytes(SOURCE.encode())
        (self.project / "example.txt").write_bytes((TASK + "\n").encode())

    def install(self, name="release", body=BODY, *, desc=DESC, root=None, front=""):
        path = (root or self.local) / name / "SKILL.md"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            f"---\ndescription: {desc}\n{front}\n---\n{body}\n",
            encoding="utf8",
            newline="\n",
        )
        return path

    def start(self, size=LARGE, mouse=False):
        self.size, self.mouse = size, mouse
        self.chat = self.d.chat = self.r.chat = Chat(
            self.home,
            "skills",
            binary=reading.EXE,
            width=size[0],
            height=size[1],
            extra={
                "NO_PROXY": "127.0.0.1",
                "KAZI_OSC52": "only",
                "NO_COLOR": "",
                "KAZI_SKILLS_DIR": str(self.shared),
            },
        )
        self.addCleanup(self.chat.close)
        self.addCleanup(self.leave_preview)
        self.chat.wait("main", reading.MODELS[0], timeout=12)
        return self.chat

    def leave_preview(self):
        if self.chat.pty.isalive() and PANEL in self.chat.rows()[0]:
            self.chat.step(ESC, missing=[PANEL])

    def capture(self, stage, rows):
        frame = self.r.frame(self.size, "dark", stage, rows)
        self.frames.append(frame.replace(str(Path.home()), r"C:\Users\tester"))

    def snapshot(self):
        width, height = self.size
        path = Path(__file__).with_suffix("") / f"{width}x{height}.txt"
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

    def send(self, name=SKILL, args=ARGS, body=BODY, scope="Project", path=None):
        count = len(self.posts)
        done = f"{SENT} {count + 1}"
        self.server.script.append((done, "finish"))
        self.action(ENTER, "Enter Send", done, missing=["■", PANEL])
        self.assertEqual(len(self.posts), count + 1)
        message = users(self.posts[-1])[-1]
        for label in [
            f"{TOKEN} {name}",
            "Source: " + scope,
            str(path or self.path),
            body,
            "Skill instructions:",
            "User arguments:",
            args,
        ]:
            self.assertIn(label, message)
        self.assertEqual(message.count(body), 1)
        self.assertEqual(message.count(args), 1)
        return message

    def walkthrough(self, size, mouse):
        c = self.start(size, mouse)
        if mouse:
            c.step(DRAFT + LEFT, DRAFT)
        rows = c.step((PALETTE if mouse else "/") + "shipcheck", SKILL, DESC, "Project")
        self.capture("Description search", rows)
        preview = self.action(
            ENTER,
            SKILL,
            PANEL,
            "Loaded",
            DESC,
            "Project",
            BODY,
            HINT,
            "Arguments",
            "Enter Send",
        )
        self.capture("Loaded", preview)
        choices = c.step("ch", "Suggestions", "check")
        self.capture("Argument suggestions", choices)
        self.action(TAB, "❯ check", PANEL, "▎check")
        c.step(" " + ARGS + " @sync", "Files", "sync.txt")
        self.action(TAB, "sync.txt", "@sync.txt", missing=["Files"])
        ref = "@sync.txt:2-3"
        rows = c.step("\x7f:2-3", ref, "check " + ARGS, "Enter Send")
        self.capture("Review arguments", rows)
        self.assertEqual(self.posts, [])
        message = self.send(args=f"check {ARGS} {ref}")
        self.assertIn("[attached " + ref, message)
        self.assertIn(MIDDLE, message)
        self.assertNotIn(LINE1, message)
        self.assertNotIn(LINE4, message)
        self.assertNotIn(DRAFT, message)
        self.assertFalse((self.project / ".kazi/commands").exists())
        if mouse:
            c.step("！", "保留草！稿")
        self.snapshot()

    def test_keyboard_80(self):
        self.walkthrough(SMALL, False)

    def test_mouse_120(self):
        self.walkthrough(LARGE, True)

    def test_structured_parameters(self):
        self.install(
            front="arguments:\n  - name: mode\n    choices: [check, publish]\n  - name: target\n    enum: [dev, prod]"
        )
        c = self.start()
        c.step(SKILL + " check p" + ENTER, PANEL, "Suggestions", "check prod")
        c.step(TAB, "▎check prod")
        c.step(" " + ARGS, ARGS)
        self.assertEqual(self.posts, [])
        self.send(args="check prod " + ARGS)

    def test_inspect_cancel_and_paste(self):
        c = self.start()
        c.step("/skills" + ENTER, "release", DESC, "SKILL.md")
        c.step("/skills release" + ENTER, DESC, BODY, "SKILL.md")
        c.step(DRAFT + LEFT + PALETTE + "release", SKILL, DESC)
        c.click(SKILL, PANEL, BODY)
        c.step(ARGS, ARGS)
        c.click("Cancel", DRAFT, missing=[PANEL])
        c.step("！", "保留草！稿")
        c.step("\x05" + CLEAR, missing=[DRAFT])
        c.step("/skill:rel" + TAB, SKILL, missing=[PANEL])
        c.step(
            CLEAR,
            missing=[PANEL],
            predicate=lambda screen: SKILL not in screen.splitlines()[-1],
        )
        c.step(paste(TASK), TASK, missing=[PANEL, "■"])
        self.assertEqual(self.posts, [])
        self.r.ask("", "已看到示例。", "已看到示例。")
        self.assertEqual(users(self.posts[0]), [TASK])
        self.assertNotIn(BODY, json.dumps(self.posts[0]))
        c.step("解释 @example.txt 。", "Ready")
        self.r.ask("", "文件已读。", "文件已读。")
        self.assertIn(TASK, users(self.posts[-1])[-1])
        self.r.tools(tool("read_file", path="example.txt"))
        self.r.ask("再读取该文件。", "读取完毕。", "读取完毕。")
        self.assertEqual(len(self.posts), 4)
        self.assertEqual(self.posts[-1][-1]["role"], "tool")
        self.assertIn(TASK, self.posts[-1][-1]["content"])
        self.assertNotIn(TOKEN, json.dumps(self.posts))

    def test_scopes_and_custom_command(self):
        other = self.install(
            body=GLOBAL_BODY, root=self.shared, desc="Public release checks"
        )
        commands = self.project / ".kazi/commands"
        commands.mkdir()
        (commands / "release.md").write_text(CUSTOM + " $ARGUMENTS", encoding="utf8")
        c = self.start()
        c.step("/skill:", PROJECT, GLOBAL, "Project", "Global")
        c.step(
            CLEAR + TASK + ENTER, "Ambiguous", PROJECT, GLOBAL, TASK, missing=[PANEL]
        )
        self.assertEqual(self.posts, [])
        c.step(
            CLEAR + PROJECT + " " + ARGS + ENTER,
            PANEL,
            "Project",
            ARGS,
            BODY,
            missing=[GLOBAL_BODY],
        )
        first = self.send(PROJECT)
        self.assertNotIn(GLOBAL_BODY, first)
        c.step(
            GLOBAL + " " + ARGS + ENTER,
            PANEL,
            "Global",
            ARGS,
            GLOBAL_BODY,
            missing=[BODY],
        )
        second = self.send(GLOBAL, body=GLOBAL_BODY, scope="Global", path=other)
        self.assertNotIn(BODY, second)
        self.r.ask("/release 0.33", "项目命令已调用。", "项目命令已调用。")
        self.assertEqual(users(self.posts[-1])[-1], CUSTOM + " 0.33")
        self.assertEqual(len(self.posts), 3)

    def test_changed_or_deleted(self):
        c = self.start()
        c.step(DRAFT + LEFT + PALETTE + "shipcheck" + ENTER, PANEL, BODY)
        c.step(ARGS, ARGS)
        self.install(body="NEW-CONTENT")
        c.step(ENTER, PANEL, ARGS, "changed")
        self.assertEqual(self.posts, [])
        c.step(ESC, DRAFT, missing=[PANEL])
        c.step(
            PALETTE + "shipcheck" + ENTER, PANEL, "NEW-CONTENT", ARGS, missing=[BODY]
        )
        self.path.unlink()
        c.step(ENTER, PANEL, ARGS, "Unavailable", missing=["■"])
        self.assertEqual(self.posts, [])
        c.step(ESC, DRAFT, missing=[PANEL])
        c.step(PALETTE + "shipcheck", "shipcheck", missing=[SKILL, DESC])
        c.step(ESC, DRAFT, missing=["shipcheck"])
        c.step("！", "保留草！稿")
        self.assertEqual(self.posts, [])

    def test_read_only(self):
        self.install(body="WRITE-STEP: Create blocked.txt with write_file.")
        c = self.start()
        c.step("/permission read-only" + ENTER, "Read-only")
        c.step(TASK + ENTER, PANEL, ARGS, "WRITE-STEP", "Free text")
        self.r.tools(tool("write_file", path="blocked.txt", content="blocked"))
        self.server.script.append(("权限拒绝写入。", "finish"))
        c.step(ENTER, "权限拒绝写入。", "Read-only", missing=["■", "Review changes"])
        self.assertEqual(len(self.posts), 2)
        text = users(self.posts[0])[-1]
        self.assertIn("WRITE-STEP", text)
        self.assertIn(ARGS, text)
        self.assertIn("read-only", self.posts[1][-1]["content"].lower())
        self.assertFalse((self.project / "blocked.txt").exists())

    def test_builtin_and_literal_body(self):
        body = "UI-STEP: Example only: @sync.txt /skill:release"
        path = self.install(
            "instructions",
            body,
            desc="Manual helper",
            front="disable-model-invocation: true",
        )
        c = self.start()
        c.step("/instructions" + ENTER, "Personal preferences", missing=[PANEL, body])
        c.step("/skill:instructions " + ARGS + ENTER, PANEL, body, ARGS)
        self.assertEqual(self.posts, [])
        message = self.send("/skill:instructions", body=body, path=path)
        self.assertNotIn("[attached", message)
        self.assertNotIn(LINE1, message)
        self.assertNotIn(BODY, message)
        self.assertNotIn("Manual helper", self.posts[-1][0]["content"])

    def test_bad_file_argument(self):
        c = self.start()
        bad = "检查 @sync.txt:6-8 。"
        c.step(SKILL + " " + bad + ENTER, PANEL, bad)
        c.step(ENTER, PANEL, bad, "Not sent")
        self.assertEqual(self.posts, [])
        c.step(CLEAR + ARGS, PANEL, ARGS, missing=[bad])
        message = self.send()
        self.assertNotIn("cannot attach", message)

    def test_bad_and_hidden(self):
        self.install("internal", desc="Internal tool", front="user-invocable: false")
        self.install("broken", body="").write_bytes(b"---\ndescription: invalid\n")
        self.install("corrupt").write_bytes(b"\xff\xfe")
        self.install("oversize", body="x" * 33000)
        c = self.start()
        c.step("/skill:", SKILL, missing=["/skill:internal"])
        c.step(CLEAR, missing=[PANEL])
        c.step("/skill:internal " + ARGS + ENTER, "unavailable", ARGS, missing=[PANEL])
        c.step(CLEAR, reading.MODELS[0])
        for name, why in [
            ("broken", "Incomplete front matter"),
            ("corrupt", "Invalid UTF-8"),
            ("oversize", "Skill too large"),
        ]:
            with self.subTest(name=name):
                c.step("/skill:" + name + " " + ARGS + ENTER, PANEL, ARGS, why)
                c.step(ENTER, why, ARGS, missing=["■"])
                c.step(ESC, missing=[PANEL])
                c.step(CLEAR, reading.MODELS[0])
        self.assertEqual(self.posts, [])

    def test_switch_project(self):
        other = self.home / "another"
        body = "LAYOUT-STEP: read the terminal output."
        path = self.install(
            "ui-review",
            body,
            desc="Review terminal layout",
            root=other / ".kazi/skills",
        )
        self.config.write_text(
            self.config.read_text(encoding="utf8").replace(
                json.dumps(str(self.project)), json.dumps(str(self.home))
            ),
            encoding="utf8",
        )
        c = self.start()
        c.step("/skill:", SKILL, missing=["/skill:ui-review"])
        c.step(CLEAR + dashboard.F11, dashboard.PANEL)
        self.server.script.append(("切换完毕。", "finish"))
        self.d.create("second", "切换到另一个项目", directory=other)
        c.wait("切换完毕。", missing=["■"])
        c.step("/skill:", "/skill:ui-review", missing=[SKILL, DESC])
        c.step(ENTER, PANEL, body)
        c.step("检查当前终端布局", "检查当前终端布局")
        self.send("/skill:ui-review", "检查当前终端布局", body, path=path)
        c.step(dashboard.PREV, "skills")
        c.step("/skill:", SKILL, missing=["/skill:ui-review"])
        self.assertEqual(len(self.posts), 2)


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
