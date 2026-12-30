"""Issue #36. Private Windows PTYs, isolated config, loopback provider, no clipboard.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/doctor.py --editor
--editor additionally uses Node and VS Code's installed PTY and headless xterm
packages. It tests the terminal backend, not the GUI keyboard or an OS IME.
"""

import json
import os
import shutil
import subprocess
import sys
import unittest
from pathlib import Path

import reading
from application import MODELS
from permissions import paste
from terminal import ENTER, ESC, Chat, write_config
from turns import LARGE, SMALL
from wcwidth import wcswidth

DOCTOR, OVERVIEW = "/doctor" + ENTER, "Terminal diagnostics"
INPUT, PREVIEW = "Input test", "Report preview"
EDITOR = "Editor terminal (VS Code)"
TOKEN = "synthetic-token-360"
ROUTE = "private-url-361"
TYPED = "private-input-362"
PASTED = "private-paste-363\n第二行"
DRAFT = "private-draft-364"
ALT_R = ESC + "r"
REBIND = '[ui.keys]\n"chat.sessions" = "Alt+R"\n'
CONFLICT = REBIND + '"chat.search" = "Alt+R"\n'
EDITOR_TEST = "--editor" in sys.argv


def input_steps():
    # These are terminal events. A real IME only emits committed text here.
    return [
        (ENTER, ["Enter", "Ctrl+M may look identical"]),
        ("\n", ["Ctrl+J", "New line"]),
        ("\x03", ["Ctrl+C", "Stop task"]),
        ("\x7f", ["Backspace", "Ctrl+H may look identical"]),
        (ALT_R, ["Alt+R", "chat.sessions"]),
        (TYPED, ["Text", "Committed text"]),
        ("中文", ["Text", "CJK"]),
        (paste(PASTED), ["Paste", "2 lines", f"{len(PASTED)} characters"]),
        (paste("KAZI-CLIP-TEST"), ["marker matched"]),
    ]


class Doctor(unittest.TestCase):
    def setUp(self):
        self.r = reading.Reading()
        self.addCleanup(self.r.doCleanups)
        self.r.setUp()
        self.requests = 0
        self.cfg = self.r.home / "config.toml"
        self.hidden = [
            TOKEN,
            ROUTE,
            TYPED,
            "private-paste",
            "第二行",
            DRAFT,
            self.r.home.name,
            str(self.r.home),
        ]

    def configure(
        self,
        *,
        settings=REBIND,
        editor=False,
        basic=False,
        ascii_only=False,
        no_color=False,
    ):
        write_config(
            self.r.home,
            "local",
            {
                "type": "openai",
                "model": MODELS[0],
                "models": MODELS,
                "api_key_env": "DOCTOR_TEST_TOKEN",
                "base_url": f"http://127.0.0.1:{self.r.server.server_port}/{ROUTE}",
            },
        )
        with self.cfg.open("a", encoding="utf8") as f:
            f.write("\n" + settings)
        self.original = self.cfg.read_bytes()
        env = {
            "NO_PROXY": "127.0.0.1",
            "DOCTOR_TEST_TOKEN": TOKEN,
            "KAZI_OSC52": "only",
            "TERM_PROGRAM": "vscode" if editor else "",
            "TERM": "dumb" if basic else "xterm-256color",
            "COLORTERM": "truecolor",
            "NO_COLOR": "1" if no_color else "",
        }
        if ascii_only:
            env["KAZI_ASCII"] = "1"
        return env

    def start(self, size=LARGE, **kwargs):
        chat = Chat(
            self.r.home,
            "doctor",
            binary=reading.EXE,
            width=size[0],
            height=size[1],
            extra=self.configure(**kwargs),
        )

        def close():
            # A failed assertion may leave the input test active. It deliberately
            # consumes Ctrl+C, including the teardown shortcut used by Chat.
            for _ in range(2):
                top = "\n".join(chat.rows()[:4])
                if not any(title in top for title in (INPUT, PREVIEW, OVERVIEW)):
                    break
                chat.step(ESC)
            chat.close()

        self.addCleanup(close)
        self.wire = ""
        feed = chat.stream.feed

        def capture(chunk):
            self.wire = (self.wire + chunk)[-50000:]
            self.assertNotIn(ESC + "]52;", self.wire)
            feed(chunk)

        chat.stream.feed = capture
        chat.wait(MODELS[0], timeout=12)
        return chat

    def tearDown(self):
        self.assertEqual(len(self.r.server.posts), self.requests)
        if hasattr(self, "original"):
            self.assertEqual(self.cfg.read_bytes(), self.original)

    def exercise(self, editor):
        chat = self.start(editor=editor)
        chat.step(DRAFT + reading.LEFT + "\x0bdoctor", "Command", "/doctor", DRAFT)
        overview = chat.step(
            ENTER,
            OVERVIEW,
            "Terminal",
            "Unknown",
            "Keys",
            "Alt+R sessions",
            "Input",
            "Manual",
            "Clipboard",
            "OSC 52 only",
            "Display",
            "Preview",
            missing=self.hidden,
        )
        if editor:
            self.assertIn(EDITOR, "\n".join(overview))
        else:
            self.assertNotIn(EDITOR, "\n".join(overview))
        chat.step("i", INPUT, "IME", "No event?", "/keys")
        for key, terms in input_steps():
            chat.step(
                key,
                INPUT,
                *terms,
                missing=[*self.hidden, "Quit Kazi?", "Task cancelled"],
            )
        chat.step(ESC, OVERVIEW, "Retest")
        chat.step(
            "p",
            PREVIEW,
            "Copy report",
            "Clipboard [Manual]",
            "Keys [OK]",
            "Received event types",
            "Multiline paste",
            "CJK",
            "Backspace",
            missing=self.hidden,
        )
        chat.step(ESC, OVERVIEW)
        chat.click("Retest", "Retested", "cleared")
        chat.click("Preview", PREVIEW, "Events not tested", missing=self.hidden)
        chat.click("Back", OVERVIEW)
        chat.click("Close", DRAFT, missing=[OVERVIEW])
        chat.step("！", DRAFT[:-1] + "！" + DRAFT[-1])
        chat.step("\x05" + reading.CLEAR, MODELS[0], missing=[DRAFT])

    def test_standalone(self):
        self.exercise(False)

    def test_simulated_editor(self):
        self.exercise(True)

    def test_busy(self):
        chat = self.start(SMALL)
        self.requests = 1
        self.r.server.script.append(("正常回答。", "gate"))
        self.addCleanup(self.r.server.gate.set)
        chat.step(
            "保持连接" + ENTER,
            "Thinking",
            predicate=lambda _: bool(self.r.server.posts),
        )
        chat.step(DOCTOR, OVERVIEW)
        chat.step("i", INPUT)
        chat.step(ENTER, INPUT, "Ctrl+M may look identical")
        chat.step("\x03", INPUT, "Ctrl+C", "Stop task")
        chat.step(ESC, OVERVIEW)
        chat.step(ESC, "Thinking", "■", missing=["Task cancelled", "1 waiting"])
        self.r.server.gate.set()
        chat.wait("正常回答。", missing=["Task cancelled", "■", "1 waiting"])

    def test_conflict(self):
        chat = self.start(settings=CONFLICT)
        chat.step(
            DOCTOR,
            OVERVIEW,
            "Limited",
            "Conflict",
            "chat.sessions",
            "chat.search",
            "/keys reset",
        )
        chat.step("i", INPUT)
        chat.step(ALT_R, "Alt+R", "No matching chat shortcut")
        chat.step(reading.SESSIONS, "Ctrl+R", "chat.sessions")
        chat.step(ESC, OVERVIEW)
        chat.step(
            "p",
            PREVIEW,
            "Keys [Limited]",
            "Conflict",
            "Defaults active",
            missing=self.hidden,
        )
        chat.step(ESC, OVERVIEW)
        chat.step(ESC, MODELS[0], missing=[OVERVIEW])
        chat.step(reading.SESSIONS, "Sessions", "Search")

    def test_limited_channel(self):
        chat = self.start(basic=True)
        chat.step(
            DOCTOR, OVERVIEW, "Limited", "OSC 52 only", "Shift+drag", "KAZI-CLIP-TEST"
        )
        chat.step(
            "p",
            PREVIEW,
            "Clipboard [Limited]",
            "may ignore OSC 52",
            "Shift+drag",
            missing=self.hidden,
        )
        chat.step(ESC, OVERVIEW)
        chat.step(ESC, MODELS[0])

    def display(self, *, mono=False, ascii_only=False, no_color=False):
        chat = self.start(
            SMALL,
            settings='[ui]\ntheme = "mono"\n' if mono else "",
            ascii_only=ascii_only,
            no_color=no_color,
        )
        simple = mono or ascii_only
        side = "|" if simple else "│"
        marks = (
            ["+ OK", "^ Warn", "x Error"] if simple else ["✓ OK", "▲ Warn", "✗ Error"]
        )
        chat.step(
            DOCTOR,
            OVERVIEW,
            "No color (NO_COLOR)" if no_color else "No color" if mono else "Color",
            "ASCII" if simple else "Unicode",
        )
        rows = chat.step(
            reading.END,
            f"{side} 中文对齐 {side}",
            f"{side} 12345678 {side}",
            "+----------+" if simple else "╭──────────╮",
            *marks,
        )
        buf = chat.screen.buffer

        def columns(text):
            y = next(i for i, row in enumerate(rows) if text in row)
            return [x for x in range(80) if buf[y][x].data == side]

        self.assertEqual(columns("中文对齐"), columns("12345678"))
        colors = set()
        for mark in marks:
            y = next(i for i, row in enumerate(rows) if mark in row and "Warn" in row)
            x = wcswidth(rows[y].split(mark)[0])
            colors.add(buf[y][x].fg)
        self.assertEqual(len(colors), 1 if mono or no_color else 3)
        chat.resize(40, 16)
        chat.step(reading.HOME, OVERVIEW, "Terminal", "Unknown")
        chat.step(reading.END, "中文对齐", "12345678", *marks)
        chat.step("i", INPUT)
        chat.step("中", "CJK")
        chat.step(ESC, OVERVIEW)
        chat.step(ESC, "Review", missing=[OVERVIEW])

    def test_color(self):
        self.display()

    def test_mono(self):
        self.display(mono=True)

    def test_no_color(self):
        self.display(no_color=True)

    def test_ascii(self):
        self.display(ascii_only=True)

    @unittest.skipUnless(EDITOR_TEST, "Pass --editor for the VS Code backend")
    def test_editor_backend(self):
        # Do not run code.cmd or Code.exe. Locate the packaged components
        # from the install directory, independently of any editor profile.
        if directory := os.environ.get("VSCODE_APP_DIR"):
            app = Path(directory)
        else:
            code = shutil.which("code.cmd")
            self.assertIsNotNone(code, "Set VSCODE_APP_DIR to VS Code's resources/app")
            root = Path(code).parents[1]
            app = next(
                p
                for p in [root / "resources/app", *root.glob("*/resources/app")]
                if (p / "package.json").exists()
            )
        node = shutil.which("node.exe")
        self.assertIsNotNone(node)
        env = self.configure(editor=True)
        for name in ("SystemRoot", "ComSpec", "PATH", "PATHEXT", "WINDIR"):
            env[name] = os.environ[name]
        for name in ("USERPROFILE", "HOME", "TEMP", "TMP", "APPDATA", "LOCALAPPDATA"):
            env[name] = str(self.r.home)
        state = self.r.home / "state"
        state.mkdir(exist_ok=True)
        env.update(KAZI_CONFIG=str(self.cfg), KAZI_STATE_DIR=str(state))
        steps = [
            ["", [MODELS[0]], []],
            [DOCTOR, [OVERVIEW, EDITOR, "中文对齐", "12345678"], self.hidden],
            ["i", [INPUT], []],
            *[[key, [INPUT, *terms], self.hidden] for key, terms in input_steps()],
            [ESC, [OVERVIEW], []],
            ["p", [PREVIEW, "Multiline paste", "CJK"], self.hidden],
            [ESC, [OVERVIEW], []],
            [ESC, [MODELS[0]], [OVERVIEW]],
        ]
        run = subprocess.run(
            [
                node,
                Path(__file__).with_name("doctor_editor.cjs").resolve(),
                app,
                reading.EXE,
            ],
            check=False,
            cwd=self.r.project,
            env=env,
            input=json.dumps({"steps": steps}),
            capture_output=True,
            encoding="utf8",
            errors="replace",
            timeout=50,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
        self.assertEqual(run.returncode, 0, run.stderr[-3000:])
        self.assertIn("@xterm/headless", run.stdout)
        print(run.stdout.strip())


if __name__ == "__main__":
    if EDITOR_TEST:
        sys.argv.remove("--editor")
    unittest.main(verbosity=2)
