"""Exercise the shipping Kazi executable in a private Windows terminal.

No account is needed. Only the model is scripted (loopback OpenAI SSE).
Session storage, streaming, approvals, tools and the renderer are real.
"""

import json
import subprocess
import sys
import tempfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Event, Thread

from terminal import BINARY, ENTER, ESC, Chat, write_config

MODELS = ["deepseek-chat", "test-spare"]
TITLE = "sample-run"
WAITING, RELEASE = Event(), Event()
STOP_TEST_DONE = Event()
ALLOW_CATALOG = Event()
NATIVE_REQUESTS = []
F1 = "\x1bOP"
TUTORIAL = [
    "Enter Send",
    "Esc Stop",
    "Working…",
    "Queue a follow-up",
    "What should we work on?",
    "Send a new task",
    "Enter Queue",
    "Alt+Up manage",
    "Ctrl+J new line",
    "/ Commands",
    "@ Files",
    "Tab Example",
    "F1 Shortcuts",
    "Ctrl+R Sessions",
    "F2 Settings",
]


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def data(self, status, value):
        body = json.dumps(value).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        ALLOW_CATALOG.wait(4)
        self.data(
            200,
            {
                "data": [
                    {
                        "id": MODELS[0],
                        "reasoning_levels": ["none", "low", "high", "max"],
                        "max_output_tokens": 20000,
                    },
                    {"id": MODELS[1]},
                ]
            },
        )

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = body["messages"]
        prompt = next(m["content"] for m in reversed(messages) if m["role"] == "user")
        if "native-check" in prompt:
            NATIVE_REQUESTS.append(body)
        tool = messages[-1]["role"] == "tool"
        if "cancel-test-" in prompt:
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            self.wfile.write(b": waiting\n\n")
            self.wfile.flush()
            STOP_TEST_DONE.wait(20)
            return
        if "fail-sample" in prompt:
            self.data(400, {"error": {"message": "Sample request rejected."}})
            return
        if "hold-output" in prompt:
            WAITING.set()
            if not RELEASE.wait(25):
                self.send_error(408)
                return
        command = "echo kz-approved"
        function = None
        if "scroll-sample" in prompt:
            answer = "  \n".join(
                f"check-{i:03}   记录 {i:03}   passed" for i in range(1, 121)
            )
        elif "make-marker" in prompt:
            if not tool:
                function = ("write_file", {"path": "marker.txt", "content": "KZ42\n"})
            answer = "SAVED-LINE"
        elif "check-command" in prompt:
            if not tool:
                function = ("run_command", {"command": command})
            answer = (
                "COMMAND-VERIFIED"
                if "kz-approved" in messages[-1]["content"]
                else "DENIED"
            )
        elif "hold-output" in prompt:
            answer = "FIRST-DONE"
        elif "queued-prompt" in prompt:
            answer = "FOLLOWUP-DONE"
        elif "second" in prompt:
            answer = "TWO-READY"
        else:
            answer = "ONE-READY"
        if function:
            name, args = function
            delta = {
                "tool_calls": [
                    {
                        "index": 0,
                        "id": "call-test-" + str(len(messages)),
                        "type": "function",
                        "function": {"name": name, "arguments": json.dumps(args)},
                    }
                ]
            }
        else:
            delta = {"content": answer}
        usage = {
            "prompt_tokens": 2500,
            "completion_tokens": 12,
            "prompt_tokens_details": {"cached_tokens": 512},
        }
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for item in [
            {"choices": [{"index": 0, "delta": {"role": "assistant", **delta}}]},
            {
                "choices": [
                    {
                        "index": 0,
                        "delta": {},
                        "finish_reason": "tool_calls" if function else "stop",
                    }
                ]
            },
            {"choices": [], "usage": usage},
        ]:
            self.wfile.write(("data: " + json.dumps(item) + "\n\n").encode())
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()


def empty_editor(frame):
    return frame.splitlines()[-1].split() == ["╰─", "─╯"]


def native_settings(chat):
    chat.wait("◎ " + MODELS[0])
    try:
        chat.step("/effort" + ENTER, "Loading reasoning levels", missing=["◕ high"])
    finally:
        ALLOW_CATALOG.set()
    chat.wait(
        "◕ high", "○ none", "◎ Provider default", missing=["Loading reasoning levels"]
    )
    chat.step(ESC, "◎ " + MODELS[0], missing=["Reasoning effort"])
    chat.step("/output 12000" + ENTER, "Output · 12000")
    chat.step("/effort none" + ENTER, "○ " + MODELS[0])
    chat.step("/effort deep" + ENTER, "Available reasoning settings", "○ " + MODELS[0])
    chat.step("/output 20001" + ENTER, "Model output limit is 20000")
    chat.step("native-check 深度分析" + ENTER, "ONE-READY")
    assert len(NATIVE_REQUESTS) == 1
    body = NATIVE_REQUESTS[0]
    assert body["max_tokens"] == 12000 and body["reasoning_effort"] == "none"
    assert "temperature" not in body
    chat.step("/output default" + ENTER, "Output · default", "○ " + MODELS[0])
    chat.step("/effort default" + ENTER, "◎ " + MODELS[0])
    print(
        "Delayed catalog, explicit none, independent output limit and resets passed.",
        flush=True,
    )


def conversation(chat):
    marker = chat.project / "marker.txt"
    marker.write_text("original\n", encoding="utf8")
    rows = chat.wait(
        "⑂ main",
        "Review",
        MODELS[0],
        "60k",
        missing=TUTORIAL,
        predicate=empty_editor,
    )
    assert not rows[-3].strip()
    assert "◎ " + MODELS[0] in rows[-2] and "📁 " in rows[-2] and "⑂ main" in rows[-2]
    assert "⑂ main" not in rows[0]
    # The reset action and native "none" are distinct.
    for dial, name, target in [
        ("◎", "high", "◕"),
        ("◕", "low", "◔"),
        ("◔", "max", "●"),
        ("●", "none", "○"),
        ("○", "default", "◎"),
    ]:
        chat.click(
            dial,
            "Reasoning effort",
            "◔ low",
            "◕ high",
            "● max",
            "○ none",
            "◎ Provider default",
            "Saves to config",
        )
        label = target + " " + ("Provider default" if name == "default" else name)
        chat.click(label, "❯ " + label)
        chat.step(ENTER, target + " " + MODELS[0], missing=["Reasoning effort"])
        saved = (chat.home / "config.toml").read_text(encoding="utf8")
        assert (
            "local/deepseek-chat" in saved and f'reasoning_effort = "{name}"' in saved
        )
    # The path appears temporarily above the draft. Wait for that feedback
    # to clear before comparing the two Settings frames across an F1 toggle.
    chat.click(
        "📁", predicate=lambda frame: str(chat.project) in frame.splitlines()[-3]
    )
    chat.wait(
        "◎ " + MODELS[0], predicate=lambda frame: not frame.splitlines()[-3].strip()
    )
    settings = chat.step(
        "\x1bOQ", "Settings", "Theme", missing=["Enter open", "Esc close", "in chat"]
    )
    chat.click("F1", "Enter open", "Esc close", "Settings")
    restored = chat.step(F1, "Theme", missing=["Enter open", "Esc close"])
    assert settings == restored, [(a, b) for a, b in zip(settings, restored) if a != b]
    chat.step(F1, "Enter open")
    chat.step(ESC, "Review", missing=["Theme", *TUTORIAL], predicate=empty_editor)
    for label, expected in [
        ("60k", ("60000 tokens", "measured")),
        (MODELS[0], (MODELS[1],)),
        ("Review", ("Read-only", "Plan")),
        ("F1", ("Ctrl+P", "Ctrl+J")),
    ]:
        chat.click(label, *expected)
        chat.step(ESC, "Review", "⑂ main", missing=TUTORIAL, predicate=empty_editor)
    chat.step("\x10", "Permissions", "Review edits")
    chat.step(ESC + "[B" + ENTER, "Read-only", missing=["Permissions"])
    chat.step("/mo", "/model", missing=[*TUTORIAL, "Enter insert", "Esc hide"])
    chat.step(ESC, "/mo", missing=["/model"])
    chat.step("\x15", "60k", missing=TUTORIAL, predicate=empty_editor)
    chat.step("@mar", "marker.txt", missing=["Tab/Enter insert", "Esc hide"])
    chat.step(ESC, "@mar", missing=["marker.txt"])
    chat.step("\x15", "60k", missing=TUTORIAL, predicate=empty_editor)
    chat.step(
        "/model" + ENTER,
        "test-spare",
        "deepseek-chat",
        missing=["Enter select", "F9 test", "Esc close"],
    )
    chat.step("spare", "test-spare", "Find", missing=["Enter select", "F9 test"])
    chat.step(F1, "test-spare", "F9 test")
    chat.step(F1, "test-spare", missing=["F9 test"])
    chat.step(ESC, "60k", missing=["test-spare", *TUTORIAL], predicate=empty_editor)
    rows = chat.step("起点 first", "起点 first", "↑", missing=TUTORIAL)
    assert not rows[-3].strip()
    chat.step(ENTER, "ONE-READY", missing=["■", "2.5k", "512", "Enter Send", "You "])
    chat.step("/task" + ENTER, "2500 in", "12 out", "512 cached")
    chat.step(ESC, "ONE-READY", missing=["2500 in"])
    chat.step("/reading" + ENTER, "Density", "Input tokens")
    down = ESC + "[B"
    chat.step(down * 3 + " " + down + " " + down + " ", "3.1k", "2.3k")
    chat.step(ENTER, "ONE-READY", "2.5k", "512", "Reading saved")
    rows = chat.wait(
        "ONE-READY", "2.5k", "512", missing=["Reading saved", "Enter Send", "You "]
    )
    assert not rows[-3].strip() and "60k" in rows[-2] and "Read-only" in rows[-2], rows[
        -3:
    ]
    chat.click("2.5k", "2500 in", "12 out", "512 cached")
    chat.step(ESC, "ONE-READY", missing=["2500 in"])
    chat.step("second", "second", missing=TUTORIAL)
    chat.step("\n" + "另一行", "second", "另一行")
    chat.step(
        "\x0b", "Command", "Draft", "另一行", missing=["Enter insert", "Esc close"]
    )
    chat.click("Draft", "second", "另一行", "60k", missing=["Draft", "Enter Send"])
    chat.resize(60, 20)
    draft = chat.wait("ONE-READY", "60k", "Read-only", "另一行", "second")
    assert "second" in draft[-2] and "另一行" in draft[-1], draft[-4:]
    chat.click("60k", "Context", "60000", " left", "2500 tokens measured", "/compact")
    chat.step(ESC, "second", "另一行", missing=[*TUTORIAL, "Context"])
    for width, height in [(210, 57), (270, 72), (120, 34)]:
        chat.resize(width, height)
        rows = chat.wait(
            "ONE-READY",
            "second",
            "另一行",
            missing=TUTORIAL,
            predicate=lambda _, h=height, w=width: (
                chat.screen.buffer[h - 1][w - 3].data == "╯"
            ),
        )
        edge = chat.screen.buffer[height - 3]
        assert edge[2].data == "╭" and edge[width - 3].data == "╮", rows[-3:]
        assert all(edge[x].data == " " for x in (0, 1, width - 2, width - 1))
        assert rows[-2].index("second") == rows[-1].index("另一行") == 5
        assert next(row for row in rows if "ONE-READY" in row).index("ONE-READY") == 5
    rows = chat.click(
        "↑",
        "TWO-READY",
        "ONE-READY",
        "起点",
        "second",
        "另一行",
        "2.5k",
        missing=["■", *TUTORIAL],
        predicate=empty_editor,
    )
    positions = [
        next(i for i, line in enumerate(rows) if v in line)
        for v in ("起点", "ONE-READY", "second", "另一行", "TWO-READY", "2.5k")
    ]
    a, b, c, d, e, receipt = positions
    assert sum("2.5k" in r for r in rows) == 1
    assert (
        b == a + 2 and c == b + 2 and d == c + 1 and e == d + 2 and receipt == e + 2
    ), (positions, rows)
    assert (
        rows[a].index("起点")
        == rows[b].index("ONE")
        == rows[c].index("second")
        == rows[e].index("TWO")
    )
    chat.step(F1, "Ctrl+J", "Ctrl+P", "F1 in a menu")
    chat.step(ESC, "TWO-READY", "60k")
    chat.step("/context" + ENTER, "60000 tokens", " left", "measured")
    chat.step(ESC, "TWO-READY", "60k", missing=["measured"])
    chat.step("/tasks" + ENTER, "Tasks", "second")
    chat.step(ENTER, "2500 in", "12 out", "512 cached")
    chat.step(ESC, "Tasks", missing=["2500 in"])
    chat.step(ESC, "TWO-READY", "60k")
    chat.step(
        "\x06",
        "Find",
        "Recent prompts",
        missing=["Enter jump", "Esc close", "Draft  Empty"],
    )
    chat.step("READY", "ONE-READY", "TWO-READY", missing=["Enter jump", "Esc close"])
    chat.click("F1", "Enter jump", "Ctrl+U clear", "TWO-READY")
    chat.step(
        F1, "READY", "ONE-READY", "TWO-READY", missing=["Enter jump", "Ctrl+U clear"]
    )
    chat.step(ESC, "60k", missing=["Find"])
    chat.step(
        "\x12", TITLE, "Sessions", missing=["Esc close", "F3 preview", "Tab stars"]
    )
    chat.step(ESC, "TWO-READY", missing=["Sessions"])
    print(
        "Production chat, shortcuts, Chinese draft, spacing, resize and search passed.",
        flush=True,
    )


def work(chat):
    marker = chat.project / "marker.txt"
    chat.wait("TWO-READY", "Review", "⑂ main")
    chat.step("/task 1" + ENTER, "起点 first", "2500 in", "12 out", "512 cached")
    chat.step(ESC, "TWO-READY", "60k", missing=["2500 in"])
    # The same terminal must pick up changes made outside the chat.
    subprocess.run(
        ["git", "switch", "--quiet", "-c", "ui-check"], cwd=chat.project, check=True
    )
    chat.step(
        "make-marker" + ENTER, "Review changes", "1 of 1 selected", "original", "KZ42"
    )
    chat.wait("Enter review 1", "Esc discard")
    chat.step(F1, "Space toggle", "Enter review 1")
    chat.step(F1, "Enter review 1", "Esc discard")
    chat.step(" ", "0 of 1 selected", "Enter review 0")
    chat.step(ENTER, "Confirm changes", "Discard", "marker.txt")
    assert marker.read_text(encoding="utf8") == "original\n"
    chat.step(ESC, "0 of 1 selected")
    chat.step(" ", "1 of 1 selected", "Enter review 1")
    chat.step(ENTER, "Confirm changes", "y apply", "marker.txt")
    assert marker.read_text(encoding="utf8") == "original\n"
    chat.step("y", "SAVED-LINE", "marker.txt", "Details", missing=["Review changes"])
    assert marker.read_text(encoding="utf8") == "KZ42\n"
    chat.wait("⑂ ui-check", "SAVED-LINE", missing=["⑂ main"])
    chat.step("/diff" + ENTER, "marker.txt", "KZ42", "original")
    chat.step(ESC, "SAVED-LINE", "60k")
    chat.step("check-command" + ENTER, "Run this command?", "echo kz-approved")
    chat.step(ENTER, "Run this command?", missing=["COMMAND-VERIFIED"])
    chat.step("y", "COMMAND-VERIFIED", missing=["Run this command?"])
    chat.write("hold-output" + ENTER)
    assert WAITING.wait(7), "Model did not receive the running turn"
    rows = chat.wait("■", missing=TUTORIAL)
    assert not rows[-3].strip() and rows[-1].split() == ["╰─", "■", "─╯"], rows[-3:]
    rows = chat.step("queued-prompt", "Queue  ■", missing=TUTORIAL)
    assert not rows[-3].strip() and "queued-prompt" in rows[-1], rows[-3:]
    chat.click("Queue", "1 waiting", "queued-prompt", "■", missing=TUTORIAL)
    chat.step(
        "\x1b[1;3A", "queued-prompt", "Queue (1)", missing=["Enter edit", "Esc close"]
    )
    chat.step(F1, "queued-prompt", "Enter edit")
    chat.step(ENTER, "Ctrl+J", "Enter save")
    chat.step("\nupdated", "updated", "Enter save")
    chat.step(ENTER, "updated", "Enter edit")
    chat.step(ESC, "1 waiting", "■", missing=TUTORIAL)
    chat.step("\x02", "queued-prompt", "Workspace")
    chat.resize(60, 20)
    chat.wait("1 waiting", "■", missing=["Workspace", *TUTORIAL])
    chat.resize(140, 40)
    chat.wait("Workspace", "queued-prompt")
    chat.step("\x02", "1 waiting", missing=["Workspace"])
    RELEASE.set()
    chat.wait(
        "FIRST-DONE",
        "FOLLOWUP-DONE",
        missing=["■", "1 waiting", *TUTORIAL],
        predicate=empty_editor,
    )
    chat.step("fail-sample" + ENTER, "HTTP 400", "Details")
    chat.step("/tasks" + ENTER, "fail-sample", "Tasks")
    chat.step(ESC, "HTTP 400", "60k")
    rows = chat.step(
        "/retry edit" + ENTER,
        "fail-sample",
        missing=TUTORIAL,
        predicate=lambda frame: "fail-sample" in frame.splitlines()[-1],
    )
    assert "fail-sample" in rows[-1], rows[-3:]
    chat.step(
        "\x15",
        "60k",
        missing=TUTORIAL,
        predicate=lambda frame: "fail-sample" not in frame.splitlines()[-1],
    )
    print(
        "Usage restored, Git refreshed, selective apply, diff, approval, queue, sidebar and retry edit passed.",
        flush=True,
    )


def stop(chat):
    chat.wait("60k", "⑂ ui-check", predicate=empty_editor, missing=TUTORIAL)
    chat.step("cancel-test-key" + ENTER, "Thinking", "■", missing=TUTORIAL)
    chat.step("/mo", "/model", "■", missing=TUTORIAL)
    chat.step(ESC, "/mo", "■", missing=["/model", "Task cancelled", *TUTORIAL])
    chat.step("\x15", "■", missing=["/mo", *TUTORIAL])
    chat.step(ESC, "■", "Ctrl+C stop task", missing=["Task cancelled", *TUTORIAL])
    chat.step(
        "\x03", "Task cancelled", missing=["■", *TUTORIAL], predicate=empty_editor
    )
    chat.step("cancel-test-click" + ENTER, "■", missing=TUTORIAL)
    draft = "下一步检查日志"
    chat.step(draft, draft, "Queue  ■", missing=TUTORIAL)
    rows = chat.click(
        "■",
        draft,
        "Task cancelled",
        "↑",
        missing=["■", "Queue  ", *TUTORIAL],
        predicate=lambda frame: draft in frame.splitlines()[-1],
    )
    assert rows[-1].strip().startswith("╰─ " + draft)
    print(
        "Escape dismissed suggestions before cancellation. Stop click preserved the draft.",
        flush=True,
    )


def scrolling(chat):
    """Drive the actual terminal mouse protocol, including off-axis drags."""

    def check_frame(keys, *labels, **options):
        # The meter has its own vertical tick. It must not leak into the gutter.
        rows = chat.step(keys, "┃", *labels, **options)
        assert "┃" in rows[-2] and "\n".join(rows).count("┃") == 1, rows
        return rows

    chat.wait("60k", "⑂ ui-check", predicate=empty_editor)
    check_frame("scroll-sample" + ENTER, "check-120", missing=["■", "│", "▐"])
    draft = "看下失败的用例"
    tail = check_frame(draft, draft, "↑", missing=["│", "Ctrl+End"])
    cols, rows = chat.screen.columns, chat.screen.lines
    last = rows - 3

    def mouse(button, y, x=cols, suffix="M"):
        return f"\x1b[<{button};{x};{y}{suffix}"

    def thumb(active=False, top=False):
        # Look at actual terminal cells, not string indices after wide glyphs.
        gutter = []
        for y in range(2, last):
            row = chat.screen.buffer[y]
            assert row[cols - 3].data == row[cols - 1].data == " "
            mark = row[cols - 2]
            assert mark.data in (" ", "│")
            if mark.data == "│":
                gutter.append((y + 1, mark.fg, mark.bold))
        assert len({bold for _, _, bold in gutter}) == 1
        if active:
            assert len(gutter) == last - 2
            assert len({color for _, color, _ in gutter}) == 2
            track = gutter[-1 if top else 0][1]
            return [y for y, color, _ in gutter if color != track]
        assert len(gutter) < last - 2
        return [y for y, _, _ in gutter]

    def body(lines):
        return [line.split("check-")[1][:3] for line in lines if "check-" in line]

    def release(y, x=cols):
        return mouse(0, y, x, "m")

    hover = chat.step(mouse(35, 7), draft, "│", "check-120")
    initial = thumb(active=True)
    assert body(hover) == body(tail) and initial[-1] == last
    assert check_frame(mouse(35, 8, 10), draft, missing=["│"]) == tail
    wheel = check_frame(mouse(64, 8, 14), "↓ Latest", draft, "│", missing=["Ctrl+End"])
    assert int(body(wheel)[0]) + 3 == int(body(tail)[0])
    assert thumb()[-1] < last and len(thumb()) == len(initial)
    assert chat.click("↓ Latest", "check-120", missing=["│", "Latest"]) == tail
    page = check_frame(mouse(0, 5) + release(5), "↓ Latest", "│")
    assert body(page)[-1] == body(tail)[0]
    assert chat.step("\x1b[1;5F", "check-120", missing=["│", "Latest"]) == tail
    chat.step(mouse(0, last), "│", "check-120")
    assert thumb(active=True) == initial
    chat.step(
        mouse(32, rows // 2, cols - 17),
        "│",
        "↓ Latest",
        draft,
        missing=["check-001", "check-120"],
    )
    assert thumb(active=True)[-1] == rows // 2
    chat.step(mouse(32, 1, 3), "check-001", "│", "↓ Latest", draft)
    assert thumb(active=True, top=True)[0] == 3
    chat.step(mouse(32, rows, 3), "│", "check-120", draft, missing=["Latest"])
    assert thumb(active=True) == initial
    assert check_frame(release(rows, 3), "check-120", missing=["│"]) == tail
    print(
        "Scroll hover, wheel, paging, dragging, follow and draft preservation passed.",
        flush=True,
    )


def run(exe):
    with (
        tempfile.TemporaryDirectory(prefix="kazi-chat-") as tmp,
        ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server,
    ):
        Thread(target=server.serve_forever, daemon=True).start()
        provider = {
            "type": "openai",
            "base_url": f"http://127.0.0.1:{server.server_port}/v1",
            "model": MODELS[0],
            "models": MODELS,
            "no_auth": True,
        }
        write_config(tmp, "local", provider)
        try:
            for test, args in [
                (native_settings, "native-settings"),
                (conversation, TITLE),
                (work, "--resume " + TITLE + " --permission-mode review"),
                (stop, "stop-control"),
                (scrolling, "scroll-check"),
            ]:
                env = {"NO_PROXY": "127.0.0.1"}
                if test is scrolling:
                    env.update(
                        NO_COLOR="", TERM="xterm-256color", COLORTERM="truecolor"
                    )
                chat = Chat(tmp, args, binary=exe, extra=env)
                try:
                    test(chat)
                finally:
                    if test is work:
                        RELEASE.set()
                    if test is stop:
                        STOP_TEST_DONE.set()
                    chat.close()
        finally:
            server.shutdown()


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else BINARY)
