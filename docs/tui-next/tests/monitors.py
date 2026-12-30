"""Issue #46. Windows ConPTY, real files and jobs, private gh.exe and chat API.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/monitors.py
Use --record or --compare for full keyboard and mouse screen replays.
The CI cases use only a temporary executable built by Windows' .NET Framework.
"""

import ctypes
import itertools
import json
import os
import shutil
import subprocess
import sys
import time
import unittest
from ctypes import wintypes
from pathlib import Path

import dashboard
import reading
from permissions import cmd
from terminal import ENTER, ESC, Chat
from turns import LARGE, SMALL

STATUS = "/loop 1s status status.txt"
LOG = "/watch log deploy.log --match ERROR --every 1s"
CI = "/loop 1s ci"
DETAILS = "/jobs checks 1" + ENTER
NOTICE = "Check #1 ·"
PROBE = "databaseId,status,conclusion"
LIST = "run list --branch main --limit 1 --json " + PROBE
VIEW = "run view 42 --json " + PROBE

# Each invocation can only read the synthetic run state. Use a file lock to
# detect concurrent checks even when start times happen to look sequential.
GH = r"""
using System;
using System.IO;
using System.Diagnostics;
using System.Threading;
class Fixture {
    static int Main(string[] args) {
        string root = AppDomain.CurrentDomain.BaseDirectory;
        string command = String.Join(" ", args);
        FileStream locked;
        try {
            locked = File.Open(root + "busy", FileMode.OpenOrCreate, FileAccess.Write, FileShare.None);
        } catch (IOException) {
            File.WriteAllText(root + "overlap", command);
            return 3;
        }
        using (locked) {
            string calls = root + "calls.txt";
            File.AppendAllText(calls, DateTime.UtcNow.Ticks + " " +
                Process.GetCurrentProcess().Id + " " + command + Environment.NewLine);
            int n = File.ReadAllLines(calls).Length;
            string mode = File.ReadAllText(root + "mode");
            if (mode == "slow") Thread.Sleep(1550);
            if (mode == "hold") Thread.Sleep(18000);
            bool done = n >= 3;
            string data = "{\"databaseId\":42,\"status\":\"" +
                (done ? "completed" : "in_progress") + "\",\"conclusion\":\"" +
                (done ? "success" : "") + "\"}";
            Console.Write(command.StartsWith("run list ") ? "[" + data + "]" : data);
        }
        return 0;
    }
}
"""


class Monitors(unittest.TestCase):
    def setUp(self):
        self.d = dashboard.Dashboard()
        self.addCleanup(self.d.doCleanups)
        self.d.setUp()
        self.r = self.d.r
        self.home, self.project = self.r.home, self.r.project
        self.server = self.r.server
        self.server.RequestHandlerClass = reading.Server
        self.posts = self.server.posts
        self.sessions = self.home / "state/sessions"
        self.bin = self.home / "bin"
        self.log = self.project / "deploy.log"
        self.status = self.project / "status.txt"
        self.status.write_bytes(b"running\n")
        self.log.write_bytes(b"ERROR pre-existing\n")
        self.frames = []

    def stub(self, mode):
        self.bin.mkdir()
        compiler = (
            Path(os.environ["WINDIR"]) / "Microsoft.NET/Framework64/v4.0.30319/csc.exe"
        )
        source = self.bin / "Fixture.cs"
        source.write_text(GH, encoding="utf8")
        subprocess.run(
            [compiler, "/nologo", "/out:gh.exe", source], cwd=self.bin, check=True
        )
        self.assertTrue((self.bin / "gh.exe").is_file())
        (self.bin / "mode").write_text(mode, encoding="utf8")

    def calls(self):
        path = self.bin / "calls.txt"
        if not path.exists():
            return []
        try:
            lines = path.read_text(encoding="utf8").splitlines()
        except PermissionError:
            return []
        return [line.split(" ", 2) for line in lines if line.count(" ") >= 2]

    def start(self, size=LARGE, *, mouse=False, resume=False):
        self.size, self.mouse = size, mouse
        env = {"NO_PROXY": "127.0.0.1", "NO_COLOR": "", "KAZI_OSC52": "only"}
        if self.bin.is_dir():
            # Do not fall through to the host's installed GitHub CLI.
            env["PATH"] = os.pathsep.join(
                map(
                    str,
                    [
                        self.bin,
                        Path(shutil.which("git")).parent,
                        Path(os.environ["WINDIR"]) / "System32",
                    ],
                )
            )
        self.chat = self.r.chat = self.d.chat = Chat(
            self.home,
            "--resume checks" if resume else "checks",
            binary=reading.EXE,
            width=size[0],
            height=size[1],
            extra=env,
        )
        self.addCleanup(self.chat.close)
        self.chat.wait("main", reading.MODELS[0], timeout=12)
        return self.chat

    def capture(self, name, rows):
        frame = self.r.frame(self.size, "dark", name, rows)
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

    def check(self, number=1, session="checks"):
        path = self.sessions / f"{session}.state/checks.json"
        try:
            data = json.loads(path.read_bytes())
        except (FileNotFoundError, PermissionError):
            return {}
        return next((i for i in data["checks"] if i["id"] == number), {})

    def wait_for(self, *, number=1, session="checks", timeout=8, **expected):
        def ready(_):
            record = self.check(number, session)
            return all(record.get(key) == value for key, value in expected.items())

        try:
            return self.chat.wait(predicate=ready, timeout=timeout)
        except AssertionError as e:
            self.fail(f"{expected}, observed {self.check(number, session)}\n{e}")

    def action(self, key, label, *terms, **kwargs):
        if self.mouse:
            return self.chat.click(label, *terms, **kwargs)
        return self.chat.step(key, *terms, **kwargs)

    def append(self, *lines):
        with self.log.open("ab") as stream:
            for line in lines:
                stream.write((line + "\n").encode())

    def process(self, pid):
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        kernel.OpenProcess.restype = wintypes.HANDLE
        kernel.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
        kernel.WaitForSingleObject.restype = wintypes.DWORD
        kernel.CloseHandle.argtypes = [wintypes.HANDLE]
        handle = kernel.OpenProcess(0x00100000, False, pid)  # SYNCHRONIZE only
        self.assertTrue(handle, ctypes.get_last_error())
        self.addCleanup(kernel.CloseHandle, handle)
        self.assertEqual(kernel.WaitForSingleObject(handle, 0), 258)
        return lambda: kernel.WaitForSingleObject(handle, 3000) == 0

    def preview(self, command):
        title = "Start loop?" if command.startswith("/loop") else "Start watch?"
        return self.chat.step(command + ENTER, title, "y Start", "Esc Cancel")

    def create(self, command, number=1):
        self.preview(command)
        self.action("y", "Start", "Checks", f"#{number}", "Count", "Latest")
        self.action(ESC, "Close", reading.MODELS[0], missing=["Esc Close"])

    def count(self):
        return self.check().get("count", 0)

    def next_check(self, timeout=5):
        prior = self.count()
        self.chat.wait(timeout=timeout, predicate=lambda _: self.count() > prior)

    def notifications(self, token, expected=1):
        def matching(frame):
            return sum(NOTICE in row and token in row for row in frame.splitlines())

        rows = self.chat.wait(
            timeout=6, predicate=lambda frame: matching(frame) >= expected
        )
        self.assertEqual(matching("\n".join(rows)), expected)
        return rows

    def walkthrough(self, size, mouse):
        c = self.start(size, mouse=mouse)
        command = STATUS + " --count 4 --for 1m"
        rows = self.preview(command)
        frame = "\n".join(rows)
        for token in [
            "status.txt",
            "Session  checks",
            "kazi",
            "1s",
            "4 checks or 1m",
            "No model calls",
            "Stops on terminal exit",
            "never restarts automatically",
        ]:
            self.assertIn(token, frame)
        self.capture("Start", rows)
        self.action(ESC, "Cancel", reading.MODELS[0])
        self.assertEqual(self.check(), {})
        self.create(command)
        c.step("待发送" + reading.LEFT, "待发送", missing=[NOTICE])
        # Stage the update before poll #2. Swap it in atomically as soon as
        # that poll sees "running", before waiting for another rendered frame.
        update = self.status.with_suffix(".next")
        update.write_bytes(b"success\n")
        deadline = time.monotonic() + 6
        while self.count() < 2 and time.monotonic() < deadline:
            time.sleep(0.02)
        self.assertEqual(self.count(), 2)
        update.replace(self.status)
        self.wait_for(count=3, state="Stopped", reason="success")
        self.notifications("success")
        c.step("！", "待发！送")
        time.sleep(1.2)
        self.assertEqual(self.count(), 3)
        self.notifications("success")
        c.step("\x05" + reading.CLEAR, missing=["待发！送"])
        details = c.step(
            DETAILS, "Checks", "Stopped", "success", "Reason", "Count", "History"
        )
        self.capture("Stopped", details)
        self.action(ESC, "Close", reading.MODELS[0])
        self.assertEqual(self.posts, [])
        self.snapshot()

    def test_keyboard_80(self):
        self.walkthrough(SMALL, False)

    def test_mouse_120(self):
        self.walkthrough(LARGE, True)

    def test_pause_and_cancel(self):
        c = self.start()
        self.create(STATUS)
        c.step("/loop" + ENTER, "Checks", "Running", "Next")
        c.click("Pause", "Paused", "Resume")
        self.wait_for(state="Paused")
        count = self.count()
        time.sleep(1.2)
        self.assertEqual(self.count(), count)
        c.click("Resume", "Running")
        c.wait(predicate=lambda _: self.count() > count)
        c.step("c", "y Confirm")
        c.step(ESC, "Running", missing=["y Confirm"])
        c.click("Cancel", "y Confirm")
        c.click("Confirm", "Stopped", "cancelled")
        self.wait_for(state="Stopped", reason="cancelled")
        count = self.count()
        c.step(ESC, reading.MODELS[0])
        self.status.write_bytes(b"success\n")
        time.sleep(1.3)
        self.assertEqual(self.count(), count)
        self.assertNotIn("success", "\n".join(c.rows()))
        self.assertEqual(self.posts, [])

    def test_limits_and_restart(self):
        c = self.start()
        self.create(STATUS + " --count 2")
        self.wait_for(count=2, state="Stopped", reason="check limit reached")
        self.create("/loop 5s status status.txt --for 2s", 2)
        self.wait_for(number=2, count=1, state="Stopped", reason="lifetime reached")
        self.create(LOG, 3)
        self.wait_for(number=3, state="Running")
        c.close()
        self.assertEqual(self.check(3)["reason"], "terminal closed")
        before = self.check(3)["count"]
        self.append("ERROR from-closed-session")
        c = self.start(resume=True)
        c.step("/jobs checks 3" + ENTER, "Checks", "Stopped", "terminal closed")
        time.sleep(1.3)
        self.assertEqual(self.check(3)["count"], before)
        c.step(ESC, reading.MODELS[0], missing=["from-closed-session"])
        for i, reason in [(1, "check limit reached"), (2, "lifetime reached")]:
            self.assertEqual(self.check(i)["reason"], reason)
        self.assertEqual(self.posts, [])

    def test_logs(self):
        c = self.start()
        self.create(LOG)
        self.wait_for(state="Running")
        self.append("INFO ordinary-line", "ERROR first", "ERROR first")
        self.notifications("ERROR first")
        self.append("ERROR first")
        self.next_check()
        self.notifications("ERROR first")
        self.append("ERROR second")
        self.notifications("ERROR second")
        rotated = self.project / "previous.log"
        self.log.rename(rotated)
        c.wait(
            predicate=lambda _: "unavailable" in self.check().get("latest", "").lower()
        )
        self.log.write_bytes(rotated.read_bytes() + b"ERROR third\n")
        self.notifications("ERROR third")
        self.notifications("ERROR first")
        self.notifications("ERROR second")
        self.append("recovered", "ERROR first")
        rows = self.notifications("ERROR first", 2)
        for secret in ["ordinary-line", "pre-existing"]:
            self.assertNotIn(secret, "\n".join(rows))
        c.step("/watch" + ENTER, "Checks", "History", "Running")
        c.step(ESC, reading.MODELS[0])
        self.assertEqual(self.posts, [])

    def test_file_and_failures(self):
        c = self.start()
        self.create("/watch file status.txt --every 1s")
        self.wait_for(state="Running")
        self.status.write_bytes(b"private-file-contents\n")
        self.notifications("File changed")
        self.status.unlink()
        c.wait(
            timeout=10,
            predicate=lambda _: (
                self.check().get("reason", "").startswith("3 consecutive failures")
            ),
        )
        self.wait_for(state="Stopped")
        count = self.count()
        c.step(
            DETAILS,
            "Checks",
            "Stopped",
            "3 consecutive failures",
            missing=["private-file-contents"],
        )
        c.step(ESC, reading.MODELS[0])
        self.status.write_bytes(b"resurrected\n")
        time.sleep(1.3)
        self.assertEqual(self.count(), count)
        self.notifications("File changed")
        self.assertEqual(self.posts, [])

    def test_background_job(self):
        (self.project / "wait.py").write_text(
            "import time, pathlib\n"
            "for _ in range(200):\n"
            "    if pathlib.Path('release').exists(): break\n"
            "    time.sleep(0.1)\n"
            "else: raise SystemExit(7)\n"
            "print('finished')\n",
            encoding="utf8",
        )
        c = self.start()
        self.r.tools(cmd("python -u wait.py", background=True))
        self.server.script.append(("任务已启动。", "finish"))
        c.step("启动进程。" + ENTER, "Run this command?", "Background")
        c.step("y", "任务已启动。", missing=["■"])
        self.assertEqual(len(self.posts), 2)
        self.create("/watch job 1 --every 1s")
        (self.project / "release").touch()
        self.wait_for(state="Stopped")
        self.notifications("Job #1")
        self.assertIn("exited 0", self.check()["reason"] + " " + self.check()["latest"])
        self.assertEqual(len(self.posts), 2)

    def test_dashboard(self):
        c = self.start()
        another = self.project / "sub"
        another.mkdir()
        other = another / "status.txt"
        other.write_bytes(b"running\n")
        self.create(STATUS)
        self.server.script.append(("切换完毕。", "finish"))
        c.step(dashboard.F11, dashboard.PANEL)
        self.d.create("other", "打开第二个项目", directory=another)
        c.wait("切换完毕。", missing=["■"])
        self.create(STATUS)
        self.wait_for(session="other", state="Running")
        self.status.write_bytes(b"success\n")
        self.wait_for(state="Stopped", reason="success")
        c.step(DETAILS, "Running", "status.txt", missing=["success"])
        c.step(ESC, reading.MODELS[0], missing=[NOTICE])
        c.step(dashboard.PREV, "success")
        self.notifications("success")
        other.write_bytes(b"failed\n")
        self.wait_for(session="other", state="Stopped", reason="failed")
        c.wait("success", missing=["failed"])
        c.step(dashboard.NEXT, "failed", missing=["success"])
        self.notifications("failed")
        self.assertEqual(len(self.posts), 1)

    def test_ci(self):
        self.stub("slow")
        c = self.start()
        self.create(CI + " --count 4 --for 1m")
        c.wait(timeout=10, predicate=lambda _: len(self.calls()) == 2, missing=[NOTICE])
        self.assertEqual(self.posts, [])
        c.wait(timeout=18, predicate=lambda _: self.check().get("reason") == "success")
        rows = self.notifications("success")
        self.assertEqual("\n".join(rows).count(NOTICE), 1)
        self.assertEqual(self.count(), 3)
        time.sleep(1.3)
        calls = self.calls()
        self.assertEqual([i[2] for i in calls], [LIST, VIEW, VIEW])
        starts = [int(i[0]) for i in calls]
        for a, b in itertools.pairwise(starts):
            # Simulated check sleeps 1550 ms, followed by a full 1s interval.
            self.assertGreaterEqual((b - a) / 10_000_000, 2.45)
        self.assertFalse((self.bin / "overlap").exists())
        self.assertEqual(self.posts, [])

    def held_check(self):
        self.stub("hold")
        c = self.start()
        self.create(CI)
        c.wait(predicate=lambda _: len(self.calls()) == 1)
        return c, self.process(int(self.calls()[0][1]))

    def test_ci_revoke(self):
        c, stopped = self.held_check()
        c.step("/permission read-only" + ENTER, "Read-only")
        self.wait_for(state="Stopped", count=1, reason="permission denied")
        self.notifications("permission denied")
        self.assertTrue(stopped(), "Permission revocation left a running gh process")
        self.assertEqual(self.posts, [])

    def test_ci_quit(self):
        c, stopped = self.held_check()
        c.close()
        self.assertTrue(stopped(), "Closing chat left a running gh process")
        self.assertEqual(self.check()["reason"], "terminal closed")
        self.assertEqual(self.posts, [])

    def test_ci_cancel(self):
        c, stopped = self.held_check()
        c.step(DETAILS, "Running")
        c.step("c", "y Confirm")
        c.step("y", "Stopped", "cancelled")
        self.assertTrue(stopped(), "Cancelled check left a running gh process")
        self.assertEqual(len(self.calls()), 1)
        c.step(ESC, reading.MODELS[0])
        self.assertEqual(self.posts, [])

    def test_permissions(self):
        self.stub("normal")
        c = self.start()
        c.step("/permission read-only" + ENTER, "Read-only")
        self.preview(CI)
        c.step("y", "permission denied", "CI checks need command access")
        c.step(ESC, reading.MODELS[0])
        self.assertEqual(self.calls(), [])
        self.preview(STATUS.replace("status.txt", "missing.log"))
        c.step("y", "Missing source")
        c.step(ESC, reading.MODELS[0])
        self.assertEqual(self.check(), {})
        self.create(STATUS + " --count 1")
        self.wait_for(state="Stopped", count=1)
        self.assertEqual(self.calls(), [])
        self.assertEqual(self.posts, [])


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
