"""Issue #9: focus, keyboard safety and actual side effects in Windows ConPTY."""

import io
import json
import sys
import tempfile
import tomllib
from http.server import ThreadingHTTPServer
from pathlib import Path
from threading import Thread

from application import ALLOW_CATALOG, MODELS, STOP_TEST_DONE, Fixture, empty_editor
from terminal import BINARY, ENTER, ESC, Chat, write_config

TAB, BACKTAB, CLEAR = "\t", ESC + "[Z", "\x15"
LEFT, DOWN = ESC + "[D", ESC + "[B"
F5, F6, F7, F8, F9 = [ESC + f"[{n}~" for n in (15, 17, 18, 19, 20)]
PERMISSIONS, MODELS_KEY, SESSIONS, INTERRUPT = "\x10", "\x14", "\x12", "\x03"


class Requests(Fixture):
    def do_POST(self):
        raw = self.rfile.read(int(self.headers["Content-Length"]))
        body = json.loads(raw)
        self.server.posts.append(body)
        if body["messages"][-1]["content"] == "ping":
            self.data(
                200,
                {
                    "choices": [
                        {
                            "index": 0,
                            "message": {"role": "assistant", "content": "pong"},
                            "finish_reason": "stop",
                        }
                    ],
                    "usage": {
                        "prompt_tokens": 1,
                        "completion_tokens": 1,
                        "total_tokens": 2,
                    },
                },
            )
            return
        if (
            body["messages"][-1]["content"] == "missing-model"
            and body["model"] == MODELS[0]
        ):
            self.data(404, {"error": {"message": "Model not found"}})
            return
        self.rfile = io.BytesIO(raw)
        super().do_POST()


def editor(chat):
    chat.step("first" + ENTER, "ONE-READY")
    chat.step("second" + ENTER, "TWO-READY")
    chat.step("\x0c\x06ONE-READY", "Find", "ONE-READY", missing=["No matches"])
    chat.step("\x05", "ONE-READY", missing=["Find"])
    chat.step(ESC, "Find", "ONE-READY")
    chat.step(ESC, "TWO-READY", missing=["Find"])
    chat.step("abcd\x01\x05X", "abcdX")
    chat.step(LEFT + "\x0b", "Command", "Draft")
    chat.step(ESC, "abcdX", missing=["Command"])
    chat.step(ESC, "abcdX", "edit")
    chat.step("i!", "abcd!X")
    chat.step(ESC + "[1;3A", "abcd!X", "Queue is empty")
    chat.step("\x18", "abcd!", missing=["abcd!X"])
    chat.step(LEFT + "\x0e", "/new", "Restore draft")
    chat.step(ESC, "abcd!", missing=["/new"])
    chat.step("Z", "abcdZ!")
    chat.step(F5, "Tasks", "first", "second")
    chat.step(ESC, "abcdZ!", missing=["Tasks"])
    chat.step("\x05" + CLEAR + "abc\nxyz", "abc", "xyz")
    chat.step(ESC + "[1;2A" + "1", "abc1", "◎ " + MODELS[0])
    chat.step(ESC + "[1;2B" + "2", "xyz2", "◎ " + MODELS[0])
    chat.step("\x05" + CLEAR, "Review", predicate=empty_editor)

    for filename in ("marker-a.txt", "marker-b.txt"):
        (chat.project / filename).write_text("original", encoding="utf8")
    for prefix, first, second in [
        ("/re", "/rewind", "/resume"),
        ("/permission re" + TAB, "read-only", "review"),
        ("@mar", "marker-a.txt", "marker-b.txt"),
    ]:
        chat.step(prefix, "❯ " + first)
        chat.step(TAB, "❯ " + second)
        chat.step(BACKTAB, "❯ " + first, "◎ " + MODELS[0])
        chat.step(ESC, prefix.rstrip(TAB), missing=["❯ " + first])
        chat.step(CLEAR, "Review", predicate=empty_editor)
    chat.step("/re" + TAB + ESC + "[C", "/resume ", "Enter run", missing=["Sessions"])
    chat.step(CLEAR, "Review", predicate=empty_editor)
    print("PASS search, caret, history, focus and three completion lists", flush=True)


def interruptions(chat):
    chat.step(PERMISSIONS, "Permissions", "Review edits", "current")
    chat.step(DOWN + ENTER, "Read-only", missing=["Permissions"])
    chat.step("cancel-test-focus" + ENTER, "Read-only", "■")
    chat.step(PERMISSIONS * 2, "Permissions", "Read files", "current")
    chat.step(DOWN, "No prompts for edits or commands")
    chat.step(ESC, "Read-only", "■", missing=["Permissions"])
    chat.click("Read-only", "Permissions", "Read files")
    chat.step(ESC, "Read-only", "■", missing=["Permissions"])
    chat.step("/re", "❯ /rewind", "■")
    chat.step(INTERRUPT, "Task cancelled", "/re", missing=["■", "Thinking"])
    chat.step(ESC, "/re", missing=["❯ /rewind"])
    chat.step(CLEAR, "Read-only", predicate=empty_editor)
    chat.step("/permission review" + ENTER, "Review", missing=["Read-only"])
    marker = chat.project / "marker.txt"
    marker.write_text("original\n", encoding="utf8")
    for key in (ESC, INTERRUPT):
        chat.step("check-command" + ENTER, "Run this command?")
        chat.step(PERMISSIONS, "Run this command?", missing=["Permissions"])
        chat.step(
            key,
            "DENIED" if key == ESC else "Task cancelled",
            missing=["Run this command?", "■", "COMMAND-VERIFIED"],
        )
        chat.step("make-marker" + ENTER, "Review changes", "Esc discard")
        chat.step(key, "Review", missing=["Review changes", "■"])
        assert marker.read_text(encoding="utf8") == "original\n"
    chat.step("draft" + LEFT, "draft")
    chat.step("\x07", "marker.txt", missing=["╰─"])
    chat.step(ESC, "draft")
    chat.step("\x05" + "!", "draft!")
    chat.step(LEFT + "\x04" + LEFT, "draft", missing=["draft!"])
    chat.step(INTERRUPT, "Esc stay", "Ctrl+C")
    chat.step(ESC, "draft", missing=["Esc stay"])
    chat.step("中", "draf中t")
    chat.step("\x05" + CLEAR, "Review", predicate=empty_editor)
    print(
        "PASS permission preview, approval, review, interruption and exit protection",
        flush=True,
    )


def models(chat, posts):
    config = chat.home / "config.toml"
    before = config.read_bytes()
    count = len(posts)
    chat.step("missing-model" + ENTER, "HTTP 404", "Switch model")
    assert len(posts) == count + 1
    chat.resize(40, 16)
    chat.step("draft" + LEFT + MODELS_KEY, "Models", "Failed task #")
    chat.step("spare", "local/test-spare")
    chat.step(F5, "Failed task #", "local/test-spare", missing=["Tasks"])
    chat.step(SESSIONS, "Sessions")
    chat.step(ESC, "Failed task #", "local/test-spare")
    for key, label in [
        (F6, "Save launch default"),
        (F7, "Save backup model"),
        (F8, "Retry task #"),
    ]:
        action = "y retry" if key == F8 else "y save"
        chat.step(key, label, "local/test-spare", action, "Esc cancel")
        chat.step(ENTER, label, "missing-model" if key == F8 else "Writes to config")
        chat.step(ESC, "Failed task #", missing=[action])
        assert config.read_bytes() == before and len(posts) == count + 1
    chat.step(ENTER, "draft", MODELS[1], missing=["Models"])
    assert config.read_bytes() == before and len(posts) == count + 1
    chat.step(MODELS_KEY, "Failed task #", "local/test-spare")
    chat.step("spare", "F8 retry")
    chat.click("F8 retry", "Retry task #", "missing-model", "y retry")
    chat.click("y retry", "ONE-READY", "draft", missing=["■", "Retry task #"])
    assert len(posts) == count + 2 and posts[-1]["model"] == MODELS[1]
    assert posts[-1]["messages"][-1]["content"] == "missing-model"
    assert config.read_bytes() == before
    chat.step("X", "drafXt")
    chat.step(MODELS_KEY, "Models", "This session only")
    chat.step("spare" + F6, "Save launch default", "y save")
    chat.step("y", "This session only", missing=["y save"])
    assert (
        tomllib.loads(config.read_text(encoding="utf8"))["providers"]["local"]["model"]
        == MODELS[1]
    )
    chat.step(
        CLEAR + "deepseek" + F7, "Save backup model", "local/deepseek-chat", "y save"
    )
    chat.click("y save", "backup", missing=["y save"])
    assert (
        tomllib.loads(config.read_text(encoding="utf8"))["agent"]["fallback"]
        == "local/deepseek-chat"
    )
    assert len(posts) == count + 2
    chat.step(F9, "Ready", "local/deepseek-chat")
    assert len(posts) == count + 3 and posts[-1]["model"] == MODELS[0]
    assert [m["content"] for m in posts[-1]["messages"]] == ["ping"]
    assert not posts[-1].get("tools")
    chat.step(ESC, "drafXt", missing=["Models"])
    print(
        "PASS 40-column model choices, exact POST counts and config bytes", flush=True
    )


def run(exe):
    with (
        tempfile.TemporaryDirectory(prefix="kazi-keys-") as tmp,
        ThreadingHTTPServer(("127.0.0.1", 0), Requests) as server,
    ):
        server.posts = []
        ALLOW_CATALOG.set()
        Thread(target=server.serve_forever, daemon=True).start()
        write_config(
            tmp,
            "local",
            {
                "type": "openai",
                "base_url": f"http://127.0.0.1:{server.server_port}/v1",
                "model": MODELS[0],
                "models": MODELS,
                "no_auth": True,
            },
        )
        chat = Chat(
            tmp,
            "original",
            binary=exe,
            extra={
                "NO_PROXY": "127.0.0.1",
                "NO_COLOR": "",
                "TERM": "xterm-256color",
                "COLORTERM": "truecolor",
            },
        )
        try:
            chat.wait("Review", "◎ " + MODELS[0])
            editor(chat)
            interruptions(chat)
            models(chat, server.posts)
        finally:
            STOP_TEST_DONE.set()
            chat.close()
            server.shutdown()


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else BINARY)
