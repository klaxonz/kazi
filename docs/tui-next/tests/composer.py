"""Issue #10. Exercise the actual Windows input stream and disk state."""

import json
import sys
import tempfile
import time
from contextlib import ExitStack
from http.server import ThreadingHTTPServer
from pathlib import Path
from threading import Thread

from application import ALLOW_CATALOG, MODELS, RELEASE, WAITING
from shortcuts import Requests
from terminal import BINARY, ENTER, ESC, Chat, write_config

UP, DOWN, LEFT = (ESC + "[" + c for c in "ABD")
QUEUE, APPEND = ESC + "[1;3A", ESC + "[1;3B"
DELETE, CLEAR, UNDO, REDO = ESC + "[3~", "\x15", "\x1a", "\x19"
F6, F7, F8, F9, F10 = (ESC + f"[{n}~" for n in range(17, 22))
F2 = ESC + "OQ"


def paste(text):
    return ESC + "[200~" + text + ESC + "[201~"


def state(chat, expected, items, cursor=None):
    def saved(_):
        path = next((chat.home / "state").rglob("queue.json"), None)
        if not path:
            return False
        data = json.loads(path.read_text(encoding="utf8"))["data"]
        return (
            data["draft"] == expected
            and data["cursor"] == (len(expected) if cursor is None else cursor)
            and [entry["text"] for entry in data["items"]] == items
        )

    chat.wait(predicate=saved)


def matrix(chat, posts, mode):
    count = len(posts)
    for sep in ["\n", "\r\n", "\r"]:
        for tail in ["", sep]:
            block = sep.join(["/exit", "", "\t缩进", "gamma  "]) + tail
            normalized = block.replace("\r\n", "\n").replace("\r", "\n")
            chat.step(paste(block), "gamma", "缩进")
            if mode == "edit":
                chat.wait("Enter save")
                state(chat, "", ["B"])
            else:
                state(chat, normalized, [])
            assert len(posts) == count, (mode, repr(block), posts)
            chat.step(UNDO, missing=["gamma"])
            if mode == "edit":
                chat.wait("Type a message", missing=["Enter save"])
            else:
                state(chat, "", [])
    print(f"PASS {mode}: six newline variants, no side effects", flush=True)


def prompts(posts):
    return [post["messages"][-1]["content"] for post in posts]


def long_draft(chat, posts):
    before = prompts(posts)
    chat.step(F9, "F9 restore draft")
    state(chat, "", [])
    block = "\n".join(f"item-{n:02} 中文" for n in range(1, 13))
    chat.step(
        "ab" + LEFT + paste(block), "a[Paste", "12 lines", "chars]b", "F8 show paste"
    )
    state(chat, "a" + block + "b", [], len(block) + 1)
    chat.step("\x7f", "ab", missing=["F8 show paste"])
    state(chat, "ab", [], 1)
    chat.step(UNDO, "12 lines")
    chat.click("F8 show paste", "item-12", "↑6", "F7", missing=["item-01"])
    chat.step("\x01", "item-01", "↓6", missing=["item-12"])
    chat.step(F7, "item-01", "item-12", "F7 shrink")
    for width, height in [(60, 20), (120, 34)]:
        chat.resize(width, height)
        # ConPTY redraws asynchronously. Wait for the bottom edge at the new
        # width before resizing again or sending the next key.
        chat.wait(
            "item-01",
            "F7 shrink",
            predicate=lambda frame, width=width, height=height: (
                "item-12" in frame.splitlines()[-1]
                and chat.screen.buffer[height - 1][width - 3].data == "╯"
            ),
        )
    chat.step(F7 + F8, "12 lines", "F8 show paste")
    chat.step(F9, "草X稿", "F9 swap drafts")
    state(chat, "草X稿", [], 2)
    chat.step(F6, "Input history", "All / Any", "Enter insert")
    chat.step("\t", "Project / Any")
    chat.step("\t", "Session / Any")
    chat.step(F2, "Session / Messages", "notes.txt", missing=["/queue persist on"])
    chat.step(F2, "Session / Commands", "/queue persist on", missing=["notes.txt"])
    chat.step(ESC, "草X稿", missing=["Input history"])
    chat.step(F6 + paste("SEND-DIRECT"), "send-direct", "Input history")
    chat.click("Enter insert", "草Xsend-direct稿", missing=["Input history"])
    state(chat, "草Xsend-direct稿", [], 13)
    chat.step(UNDO, "草X稿")
    assert prompts(posts) == before
    chat.step(F9, "12 lines")
    chat.step(ENTER, "12 lines", "Expand", missing=["■", "F8 show paste", "item-12"])
    chat.click("Expand", "item-05", "Latest")
    # The stashed draft hint occupies a row. Read into the expanded turn.
    chat.step("\x1b[<65;18;24M", "item-06", "Latest")
    chat.click("Latest", "item-12", "Collapse")
    state(chat, "", [])
    assert prompts(posts) == [*before, "a" + block + "b"]
    print(
        "PASS long paste, undo, expanded editing, resize, scoped history and stash",
        flush=True,
    )


def exercise(chat, posts):
    chat.wait("Review")
    chat.step("/queue persist on" + ENTER, "Draft and queue saved")
    matrix(chat, posts, "idle")
    text = "/tmp/example.txt\n\t中文  \n"
    chat.step(paste(text.replace("\n", "\r\n")), "example.txt", "中文")
    chat.step(ENTER, "ONE-READY")
    assert prompts(posts) == [text], prompts(posts)
    chat.step("hold-output" + ENTER, "■")
    assert WAITING.wait(2)
    matrix(chat, posts, "busy")
    chat.step("abc" + LEFT + UP, "restore draft")
    chat.step(DOWN, "abc")
    chat.step(UP, "restore draft", "■")
    chat.step(ESC, "abc", "■", missing=["restore draft"])
    chat.step("X", "abXc")
    chat.step("\x05" + CLEAR + "B" + ENTER, "1 waiting")
    chat.step(QUEUE, "Queue (1)")
    chat.step(ENTER + CLEAR, "Type a message")
    matrix(chat, posts, "edit")
    chat.step("C", "Enter save")
    RELEASE.set()
    chat.wait("Starts on close")
    chat.step(ESC, "Paused", "Queue (1)", "p resume")
    chat.step(ESC, "1 paused")
    state(chat, "", ["B"])
    assert prompts(posts) == [text, "hold-output"]
    chat.step("D", "Send now", "Alt+Down")
    chat.step(APPEND, "2 paused")
    state(chat, "", ["B", "D"])
    chat.step("send-direct" + ENTER, "send-direct", "2 paused", missing=["■"])
    state(chat, "", ["B", "D"])
    assert prompts(posts) == [text, "hold-output", "send-direct"]
    chat.step("front", "F10 queue first")
    chat.step(F10, "3 paused")
    state(chat, "", ["front", "B", "D"])
    chat.step(QUEUE, "Queue (3)")
    chat.step(ENTER + CLEAR + paste("q\n" * 8), "F8 show paste", "Enter save")
    chat.step(F8, "F8 fold paste")
    chat.step(F7, "F7 shrink")
    (chat.project / "reference-example.txt").write_text("sample", encoding="utf8")
    chat.step("\x05" + CLEAR + "@reference-ex\t", "@reference-example.txt")
    chat.click("example.txt", "@reference-example.txt")
    chat.step("X", "@reference-Xexample.txt")
    chat.step(UNDO, "@reference-example.txt")
    chat.step(ESC, "Queue (3)", "Paused")
    chat.step(DELETE, "Queue (2)")
    chat.step(ESC, "2 paused")
    state(chat, "", ["B", "D"])
    chat.step(QUEUE, "Queue (2)")
    chat.step(DELETE, "undo removal", "Queue (1)")
    state(chat, "", ["D"])
    chat.step(UNDO, "Queue (2)")
    state(chat, "", ["B", "D"])
    chat.step(ENTER + CLEAR + paste("C\r\nfinal") + ENTER, "Queue (2)")
    state(chat, "", ["C\nfinal", "D"])
    chat.step("p", "final", missing=["■", "waiting", "paused", "Queue (2)"])
    state(chat, "", [])
    assert prompts(posts) == [text, "hold-output", "send-direct", "C\nfinal", "D"], (
        prompts(posts)
    )
    disk = (chat.home / "state" / "history.txt").read_text(encoding="utf8")
    history = [json.loads(line.split("\t", 1)[1]) for line in disk.splitlines()]
    assert [e["text"] for e in history] == ["/queue persist on", *prompts(posts)], (
        history
    )
    assert [e["command"] for e in history] == [True] + [False] * len(posts)
    assert all(e["session"] == "original" and e["project"] for e in history)
    chat.step(
        UP + UP, "restore draft", predicate=lambda f: "final" in f.splitlines()[-1]
    )
    chat.step(UP + UP, predicate=lambda f: "send-direct" in f.splitlines()[-1])
    chat.step(ESC, missing=["restore draft"])
    print(
        "PASS cancellation, removal undo, explicit append, order and live history",
        flush=True,
    )

    mixed = "  check C:\\new\\notes.txt\n\tprint('\\n')  "
    chat.step("  X" + LEFT + paste(mixed[2:]), "notes.txt")
    state(chat, mixed + "X", [], len(mixed))
    chat.step(UNDO, predicate=lambda f: "X" in f.splitlines()[-1])
    state(chat, "  X", [], 2)
    chat.step(REDO + DELETE + ENTER, "notes.txt", missing=["■"])
    state(chat, "", [])
    assert prompts(posts)[-1] == mixed, repr(prompts(posts)[-1])
    chat.step("草稿" + LEFT, "草稿")
    state(chat, "草稿", [], 1)
    chat.step(UP, "restore draft")
    time.sleep(0.55)
    state(chat, "草稿", [], 1)
    return mixed


def run(binary):
    with (
        tempfile.TemporaryDirectory(prefix="kazi-composer-") as tmp,
        ThreadingHTTPServer(("127.0.0.1", 0), Requests) as server,
        ExitStack() as cleanup,
    ):
        server.posts = []
        ALLOW_CATALOG.set()
        Thread(target=server.serve_forever, daemon=True).start()
        cleanup.callback(server.shutdown)
        write_config(
            tmp,
            "local",
            {
                "type": "openai",
                "no_auth": True,
                "models": MODELS,
                "model": MODELS[0],
                "base_url": f"http://127.0.0.1:{server.server_port}/v1",
            },
        )

        def start(topic):
            return Chat(tmp, topic, binary=binary, extra={"NO_PROXY": "127.0.0.1"})

        chat = start("original")
        try:
            mixed = exercise(chat, server.posts)
        finally:
            RELEASE.set()
            chat.close()
        chat = start("--resume original")
        try:
            chat.wait("草稿")
            chat.step("X", "草X稿")
            chat.step(UP, "restore draft", "notes.txt")
            chat.step(ENTER, missing=["■", "restore draft"])
            state(chat, "草X稿", [], 2)
            assert prompts(server.posts) == [
                "/tmp/example.txt\n\t中文  \n",
                "hold-output",
                "send-direct",
                "C\nfinal",
                "D",
                mixed,
                mixed,
            ], prompts(server.posts)
            print(
                "PASS cross-process draft, cursor, literal backslashes and real newlines"
            )
            long_draft(chat, server.posts)
        finally:
            chat.close()
        chat = start("--resume original")
        try:
            chat.wait("F9 restore draft")
            chat.step(F9 + "!", "草X!稿")
            state(chat, "草X!稿", [], 3)
            print("PASS stashed caret survives restart")
        finally:
            chat.close()


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else BINARY)
