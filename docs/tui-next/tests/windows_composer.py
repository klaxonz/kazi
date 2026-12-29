"""Exercise WezTerm's Windows clipboard and IME character path off-screen."""

import ctypes
import json
import os
import shutil
import subprocess
import tempfile
import time
from http.server import ThreadingHTTPServer
from pathlib import Path
from threading import Thread

import win32api
import win32clipboard as clipboard
import win32con as keys
import win32gui
import win32job
import win32process
import win32service
from application import ALLOW_CATALOG, MODELS
from shortcuts import Requests
from terminal import BINARY, write_config
from winrt.windows.data.text import TextConversionGenerator

CONFIG = """
local wezterm = require 'wezterm'
return {
    front_end = 'Software',
    check_for_updates = false,
    automatically_reload_config = false,
    keys = {
       {key='F4', mods='NONE', action=wezterm.action.PasteFrom 'Clipboard'},
       {key='F5', mods='NONE', action=wezterm.action.SendString '/queue persist on\\r'},
       {key='F6', mods='NONE', action=wezterm.action.SendString '\\x15'},
       {key='F7', mods='NONE', action=wezterm.action.SendString '\\r'},
    },
}
"""


def name(handle):
    buf = ctypes.create_unicode_buffer(1024)
    if not ctypes.windll.user32.GetUserObjectInformationW(
        ctypes.c_void_p(int(handle)), 2, buf, ctypes.sizeof(buf), None
    ):
        raise ctypes.WinError()
    return buf.value


def isolate():
    # An alternate desktop alone would share the user's clipboard.
    original = name(win32service.GetProcessWindowStation())
    station = win32service.CreateWindowStation(None, 0, 0x02000000, None)
    if name(station) == original or not name(station).startswith("Service-"):
        raise RuntimeError("No separate window station")
    station.SetProcessWindowStation()
    desktop = win32service.CreateDesktop(
        f"KaziTest{os.getpid()}", 0, keys.GENERIC_ALL, None
    )
    desktop.SetThreadDesktop()
    if name(win32service.GetProcessWindowStation()) != name(station):
        raise RuntimeError("Window station did not change")
    if ctypes.windll.user32.CountClipboardFormats():
        raise RuntimeError("Private clipboard already in use")
    return station, desktop


def wait(condition, seconds=12):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        result = condition()
        if result:
            return result
        time.sleep(0.08)
    raise AssertionError(f"Timeout waiting for {condition}")


def run(root, server, station, desktop):
    config = root / "wezterm.lua"
    config.write_text(CONFIG, encoding="utf-8")
    write_config(
        root,
        "local",
        {
            "type": "openai",
            "no_auth": True,
            "models": MODELS,
            "model": MODELS[0],
            "base_url": f"http://127.0.0.1:{server.server_port}/v1",
        },
    )
    env = {
        k: v for k, v in os.environ.items() if not k.startswith(("KAZI_", "WEZTERM_"))
    }
    env.update(
        KAZI_CONFIG=str(root / "config.toml"),
        KAZI_STATE_DIR=str(root / "state"),
        NO_PROXY="127.0.0.1",
        WEZTERM_CONFIG_FILE=str(config),
    )
    host = os.getenv("KAZI_TEST_WEZTERM") or shutil.which("wezterm-gui.exe")
    if not host:
        raise RuntimeError("Set KAZI_TEST_WEZTERM to the path of wezterm-gui.exe")
    args = [
        host,
        "--config-file",
        str(config),
        "start",
        "--always-new-process",
        "--cwd",
        str(root / "kazi"),
        "--",
        str(BINARY),
        "chat",
        "native",
    ]
    si = win32process.STARTUPINFO()
    si.lpDesktop = name(station) + "\\" + name(desktop)
    job = win32job.CreateJobObject(None, "")
    flags = win32job.JobObjectExtendedLimitInformation
    info = win32job.QueryInformationJobObject(job, flags)
    info["BasicLimitInformation"]["LimitFlags"] = (
        win32job.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    )
    win32job.SetInformationJobObject(job, flags, info)
    proc, thread, pid, _ = win32process.CreateProcess(
        host,
        subprocess.list2cmdline(args),
        None,
        None,
        False,
        0x08000004,
        env,
        str(root),
        si,
    )
    try:
        win32job.AssignProcessToJobObject(job, proc)
        win32process.ResumeThread(thread)
    except Exception:
        win32process.TerminateProcess(proc, 1)
        raise

    def terminal():
        if win32process.GetExitCodeProcess(proc) != 259:
            raise RuntimeError(
                f"WezTerm stopped ({win32process.GetExitCodeProcess(proc)})"
            )
        try:
            windows = desktop.EnumDesktopWindows()
        except win32api.error as error:
            # The desktop can have no top-level windows during startup.
            if error.winerror:
                raise
            return None
        for hwnd in windows:
            if (
                win32process.GetWindowThreadProcessId(hwnd)[1] == pid
                and win32gui.GetClassName(hwnd) == "org.wezfurlong.wezterm"
            ):
                return int(hwnd)
        return None

    def press(key):
        bits = win32api.MapVirtualKey(key, 0) << 16 | 1
        win32gui.PostMessage(hwnd, keys.WM_KEYDOWN, key, bits)
        win32gui.PostMessage(hwnd, keys.WM_KEYUP, key, bits | 0xC0000000)

    def draft():
        if queue.exists():
            saved = json.loads(queue.read_bytes())["data"]
            assert not saved["items"]
            return saved["draft"]
        return None

    queue = root / "state/sessions/native.state/queue.json"
    submitted = root / "state/sessions/native.json"
    sequence = None
    try:
        hwnd = wait(terminal)
        print("Terminal", win32gui.GetClassName(hwnd), flush=True)
        wait(submitted.exists)
        time.sleep(1)
        press(keys.VK_F5)
        wait(lambda: draft() == "")
        for newline in ("\r", "\n", "\r\n"):
            data = newline.join(["alpha", "\t中文", "gamma", ""])
            clipboard.OpenClipboard(hwnd)
            try:
                if (
                    ctypes.windll.user32.CountClipboardFormats()
                    and sequence != ctypes.windll.user32.GetClipboardSequenceNumber()
                ):
                    raise RuntimeError("Private clipboard in use")
                clipboard.EmptyClipboard()
                clipboard.SetClipboardData(keys.CF_UNICODETEXT, data)
            finally:
                clipboard.CloseClipboard()
            sequence = ctypes.windll.user32.GetClipboardSequenceNumber()
            press(keys.VK_F4)
            wait(lambda: draft() == "alpha\n\t中文\ngamma\n")
            assert not server.posts
            print("PASS clipboard", repr(newline), flush=True)
            if newline != "\r\n":
                press(keys.VK_F6)
                wait(lambda: draft() == "")
        converter = TextConversionGenerator("zh-Hans-CN")
        choices = list(converter.get_candidates_async("zhongwen").get())
        word = choices[choices.index("中文")]
        for char in word:
            win32gui.PostMessage(hwnd, 0x0286, ord(char), 1)  # WM_IME_CHAR
        expected = "alpha\n\t中文\ngamma\n" + word
        wait(lambda: draft() == expected)
        assert not server.posts
        press(keys.VK_F7)
        wait(lambda: server.posts)
        wait(lambda: len(json.loads(submitted.read_bytes())["messages"]) == 2)
        assert [r["messages"][-1]["content"] for r in server.posts] == [expected]
        assert draft() == ""
        print("PASS", converter.resolved_language, "candidate", word, flush=True)
    finally:
        try:
            if sequence is not None:
                clipboard.OpenClipboard(hwnd)
                try:
                    if ctypes.windll.user32.GetClipboardSequenceNumber() == sequence:
                        clipboard.EmptyClipboard()
                finally:
                    clipboard.CloseClipboard()
        finally:
            win32job.TerminateJobObject(job, 0)
            time.sleep(0.5)


if __name__ == "__main__":
    station, desktop = isolate()
    with (
        tempfile.TemporaryDirectory() as folder,
        ThreadingHTTPServer(("127.0.0.1", 0), Requests) as server,
    ):
        ALLOW_CATALOG.set()
        server.posts = []
        Thread(target=server.serve_forever, daemon=True).start()
        try:
            run(Path(folder), server, station, desktop)
        finally:
            server.shutdown()
