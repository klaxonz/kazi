"""Slash completion, palette and command dialogs in the shipping Windows TUI."""

import json
import sys
import tempfile
from http.server import ThreadingHTTPServer
from pathlib import Path
from threading import Thread

from application import ALLOW_CATALOG, MODELS, RELEASE, WAITING, Fixture, empty_editor
from terminal import BINARY, ENTER, ESC, Chat, write_config

UP, DOWN, LEFT = ESC + "[A", ESC + "[B", ESC + "[D"
PALETTE, CLEAR, TAB = "\x0b", "\x15", "\t"


def commands(chat):
    chat.wait("Review", MODELS[0])
    chat.step("first" + ENTER, "ONE-READY")
    chat.step("/new other" + ENTER, "other", missing=["ONE-READY"])
    chat.step("second" + ENTER, "TWO-READY")

    # Only the second Enter can switch chats.
    for keys in ("/resume", "/res", "/re" + DOWN, PALETTE + "resume"):
        chat.step(keys + ENTER, "Sessions", "original", "other")
        chat.step(
            ESC, "other", "TWO-READY", missing=["Sessions"], predicate=empty_editor
        )
    chat.step("/re", "/resume [prefix]")
    chat.click("browse or resume", "Sessions", "original", "other")
    chat.step("origin", "original", "Sessions", "ONE-READY")
    chat.step(ENTER, "original", "ONE-READY", missing=["Sessions", "TWO-READY"])
    chat.step("/res" + TAB, "/resume ", "Enter run", missing=["Sessions"])
    chat.step("oth" + ENTER, "other", "TWO-READY", missing=["Sessions"])
    chat.step("/mo" + ENTER, "Models", MODELS[1])
    chat.step(ESC, "TWO-READY", missing=["Models"])
    for prefix, label in [
        ("/sta", "Status"),
        ("/pro", "select provider"),
        ("/eff", "Reasoning effort"),
        ("/sess", "Sessions"),
        ("/rew", "Step 1 of 2"),
        ("/und", "Skip empty checkpoints?"),
    ]:
        chat.step(prefix + ENTER, label)
        chat.step(ESC, "TWO-READY", "other", missing=[label], predicate=empty_editor)
    chat.step(PALETTE + "clear" + ENTER, "/clear", "TWO-READY")
    chat.step(ESC, "TWO-READY", predicate=empty_editor)
    chat.step("draft" + LEFT, "draft")
    chat.step(PALETTE + "model", "Command model", "Draft")
    chat.click("/model", "Models", MODELS[1])
    chat.step(ESC, "draft", missing=["Models"])
    chat.step(PALETTE + "resume" + TAB, "/resume ", missing=["Sessions"])
    chat.step(ESC, "draft", missing=["/resume"])
    chat.step(PALETTE + "yolo" + ENTER, "/yolo", "Review")
    chat.step(ESC, "draft", missing=["/yolo"])
    chat.step("X", "drafXt")
    chat.step(ESC + "[F" + CLEAR, "Review", predicate=empty_editor)
    for prefix, verb in [
        ("/cl", "/clear"),
        ("/exi", "/exit"),
        ("/yo", "/yolo"),
        ("/ret", "/retry"),
    ]:
        chat.step(
            prefix + ENTER, verb, "TWO-READY", "Review", "Enter run", missing=["■"]
        )
        chat.step(CLEAR, "Review", predicate=empty_editor)
    chat.step("/permission re" + TAB, "read-only", "review")
    chat.step(ENTER, "/permission read-only", "Review", missing=["Permissions"])
    chat.step(CLEAR, "Review", predicate=empty_editor)
    (chat.project / "marker.txt").write_text("file", encoding="utf8")
    chat.step("@mar", "marker.txt", "Files")
    chat.step(ENTER, "@marker.txt", missing=["Files", "■"])
    chat.step(CLEAR, "Review", predicate=empty_editor)
    chat.write("hold-output" + ENTER)
    assert WAITING.wait(7)
    try:
        chat.step("/mo" + ENTER, "Wait for the task to finish", "■", missing=["Models"])
        chat.step(CLEAR, "■", missing=["/model"])
    finally:
        RELEASE.set()
    chat.wait("FIRST-DONE", "Review", missing=["■"])
    print(
        "PASS command selection, explicit resume, drafts, guarded actions, arguments, files and busy state",
        flush=True,
    )


def settings(chat):
    config = chat.home / "config.toml"
    before = config.read_bytes()
    chat.step("/per" + ENTER, "Permissions", "Review edits", "current")
    chat.step(DOWN, "Read files", "No edits or commands")
    chat.step(ESC, "Review", missing=["Permissions", "Read-only"])
    chat.step(
        "/permission" + ENTER + DOWN + ENTER, "Read-only", missing=["Permissions"]
    )
    chat.step("/permission review" + ENTER, "Review", missing=["Read-only"])
    chat.step("\x10", "Permissions", "Review edits")
    chat.step(DOWN + ENTER, "Read-only", missing=["Permissions"])
    chat.step("/permission review" + ENTER, "Review")
    chat.step("/th" + ENTER, "Theme", "❯ Dark", "current")
    dark = chat.screen.buffer[12][15].bg
    chat.step(
        DOWN, "❯ Light", "current", predicate=lambda _: chat.screen.buffer[12][15].bg != dark
    )
    assert chat.screen.buffer[12][15].bg != dark
    chat.step(
        ESC, "Review", missing=["Theme"], predicate=lambda _: chat.screen.buffer[12][15].bg == dark
    )
    assert chat.screen.buffer[12][15].bg == dark
    assert config.read_bytes() == before
    chat.step(
        "/theme" + ENTER + DOWN + ENTER,
        "Review",
        missing=["Theme"],
        predicate=lambda _: 'theme = "light"' in config.read_text(encoding="utf8"),
    )
    assert 'theme = "light"' in config.read_text(encoding="utf8")
    chat.step("\x14", "Models", "This session only")
    chat.step(ESC, "Review", missing=["Models"])
    assert 'theme = "light"' in config.read_text(encoding="utf8")
    # Review is already visible before either command reaches the input loop.
    for theme in ("nord", "dark"):
        expected = f'theme = "{theme}"'
        chat.step(
            f"/theme {theme}" + ENTER,
            "Review",
            predicate=lambda _, value=expected: (
                value in config.read_text(encoding="utf8")
            ),
        )
        assert expected in config.read_text(encoding="utf8")

    chat.resize(40, 16)
    chat.step("/out" + ENTER, "Current · default", "Model maximum 20000")
    chat.resize(120, 34)
    chat.wait("Model maximum 20000", "Tab default")
    chat.step("0" + ENTER, "❯ 0", "positive token count or use default")
    chat.step(CLEAR + "20001" + ENTER, "❯ 20001", "Model output limit is 20000")
    chat.step(ESC, "Review", missing=["Model maximum"])
    chat.step("/output" + ENTER, "Current · default")
    chat.step("12000" + ENTER, "Output · 12000")
    chat.step("/output" + ENTER + TAB, "Current · 12000", "❯ default")
    chat.step(ESC, "Review", missing=["Model maximum"])
    chat.step("/output" + ENTER, "Current · 12000")
    chat.click("Tab default", "❯ default")
    chat.step(ENTER, "Output · default", missing=["Model maximum"])
    chat.step("/output 8000" + ENTER, "Output · 8000")
    chat.step("/output default" + ENTER, "Output · default")
    print(
        "PASS permissions, theme preview and persistence, token validation and defaults",
        flush=True,
    )


def sessions(chat):
    folder = chat.home / "state" / "sessions"
    source = folder / "other.json"
    original = source.read_bytes()
    names = set(folder.iterdir())
    chat.step("/ren" + ENTER, "Rename session", "Session ID · other")
    chat.step("??" + ENTER, "❯ ??", "letters or numbers")
    chat.step(CLEAR + "original" + ENTER, "❯ original", "Name in use")
    chat.step(ESC, "other", "FIRST-DONE", missing=["Rename session"])
    chat.step("/br" + ENTER, "Branch from other", "Continue after the last message")
    chat.step(ENTER, "New branch", "Current progress")
    chat.step("discard", "discard")
    chat.step(ESC, "Branch from other", missing=["New branch"])
    chat.step(ESC, "other", "FIRST-DONE", missing=["Branch from"])
    assert names == set(folder.iterdir()) and source.read_bytes() == original

    chat.step("/rename" + ENTER + "renamed" + ENTER, "Renamed to renamed")
    renamed = json.loads(source.read_bytes())
    assert renamed["messages"] == json.loads(original)["messages"]
    assert renamed["meta"]["title"] == "renamed" and names == set(folder.iterdir())
    chat.step("/rename final-chat" + ENTER, "Renamed to final-chat")
    assert json.loads(source.read_bytes())["meta"]["title"] == "final-chat"
    chat.step("/branch --from" + ENTER, "Branch from other", "Choose a starting point")
    chat.step(ESC, "FIRST-DONE", missing=["Branch from"])
    chat.step("/branch" + ENTER + UP + ENTER, "Before question 2", "hold-output")
    chat.step("original" + ENTER, "Name in use", "❯ original")
    chat.step(
        CLEAR + "new-fork" + ENTER,
        "new-fork",
        "hold-output",
        "TWO-READY",
        missing=["FIRST-DONE", "New branch"],
    )
    branch = json.loads((folder / "new-fork.json").read_text(encoding="utf8"))
    assert branch["messages"] == json.loads(original)["messages"][:2]
    assert (
        json.loads((folder / "new-fork.branch").read_text(encoding="utf8"))["parent"]
        == "other"
    )
    chat.step(CLEAR, "new-fork", predicate=empty_editor)
    chat.step("/branch named" + ENTER, "New branch", "named")
    assert not (folder / "named.json").exists()
    chat.step(ENTER, "Branched from new-fork", "named")
    assert (folder / "named.json").exists()
    print(
        "PASS rename, branch cancellation, explicit commands, selected history and unsent prompt",
        flush=True,
    )


def run(exe):
    with (
        tempfile.TemporaryDirectory(prefix="kazi-commands-") as tmp,
        ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server,
    ):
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
            commands(chat)
            settings(chat)
            sessions(chat)
        finally:
            RELEASE.set()
            chat.close()
            server.shutdown()


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else BINARY)
