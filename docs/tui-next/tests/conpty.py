"""Optional Windows smoke test against the isolated Rust prototype.

Run after building the preview. Only the demo executable is launched.
"""
import os
import sys
import time
from pathlib import Path

import pyte
from winpty import Backend, PTY


def check(binary, scene="idle"):
    terminal = PTY(120, 34, backend=Backend.ConPTY)
    if not terminal.spawn(str(binary), cmdline=scene, cwd=str(binary.parent)):
        raise RuntimeError(f"Could not start {binary}")
    screen = pyte.Screen(120, 34)
    stream = pyte.Stream(screen)

    def rows():
        # ConPTY can replace a double-width glyph one cell at a time.
        # pyte's display accessor indexes the empty continuation cell during
        # that update. Use the buffer cells directly, including right padding.
        return ["".join(screen.buffer[y][x].data for x in range(screen.columns))
                for y in range(screen.lines)]

    def cap(key, label):
        return f"{key} {label}"

    def step(key, *expected, missing=()):
        if key:
            terminal.write(key)
        deadline = time.monotonic() + 4
        stable = 0
        while time.monotonic() < deadline:
            time.sleep(0.04)
            while data := terminal.read(False):
                stream.feed(data)
            frame = "\n".join(rows())
            if all(v in frame for v in expected) and not any(v in frame for v in missing):
                # A no-op such as Enter with no selection should survive the next draw.
                stable += 1
                if stable == 3:
                    return
            else:
                stable = 0
        raise AssertionError((repr(key), expected, missing, rows()))

    def resize(columns, rows):
        terminal.set_size(columns, rows)
        screen.resize(rows, columns)

    enter = "\r"
    escape = "\x1b"
    alt_up = "\x1b[1;3A"
    try:
        if scene == "long":
            step(None, "fixtures.rs", "context::compact", "继续提问", missing=["You "])
            step("?", "收起", "改动", "测试", "查找", "deepseek-chat", "Shift+Tab", "Ctrl+P", "24%")
            step(escape, "快捷键", "magpie/deepseek-chat", "30.7k", "128k", "24%", "main", "写入前审阅", missing=["收起"])
            saved = rows()
            step("\x1b[Z", "深入", missing=["均衡"])
            assert rows()[:-3] == saved[:-3] and rows()[-2:] == saved[-2:]
            step("/", "深入", "上下文用量")
            step("\x1b[Z", "快速", "上下文用量")
            step(escape, "快速", "快捷键")
            step("\x1b[Z", "均衡", "快捷键")
            assert rows() == saved
            step("/", "上下文用量")
            step(enter, "已用", "30,720", "97,280", "明细")
            step(escape, "快捷键")
            step("/", "上下文用量")
            step("\x1b[C","模型选择")
            step(enter, "magpie", "ollama", "选用")
            step("\x1b[D","ollama/qwen3","magpie/deepseek-chat","本机")
            step(enter, "ollama/qwen3","快捷键",missing=["magpie/"])
            step("\x10", "审阅", "只读", "选用")
            step("\x1b[C","只读文件", "写入前审阅")
            step(enter, "只读", "快捷键",missing=["写入前审阅"])
            step("\x10", "只读文件")
            step("\x1b[D","写入前看补丁")
            step(enter, "写入前审阅", "快捷键")
            step("/", "上下文用量")
            step("\x1b[C","模型选择")
            step(enter, "ollama/qwen3", "本机")
            step("\x1b[C","magpie/deepseek-chat", "远程")
            step(enter, "magpie/deepseek-chat", "快捷键")
            assert rows() == saved
            step("\t", "帮我找一下", "发送", missing=["快捷键"])
            step(enter, "3 / 3", "切换", "退出")
            step(escape, "帮我找一下", "发送")
            step(escape, "继续提问", "快捷键")
            step("/", "上下文用量", "/permission", "取消", "context::compact")
            step("\x1b[C", "模型选择", "/model")
            step(escape, "继续提问", "快捷键", missing=["/model"])
            step("@", "引用", "fixtures.rs", "tests.rs")
            step("\t", "引用", "tests.rs")
            step(enter, "@src/agent/context/tests.rs", "发送")
            step(escape, "继续提问", "快捷键")
            cycle = "\x1b[17~"  # F6
            step(cycle, "fixtures.rs", "继续提问", missing=["shared_tempdir", "View diff"])
            step(cycle, "shared_tempdir", "fixtures.rs")
            step("\t", "let path = dir.path()")
            step(cycle, "View diff", "Ask a follow-up")
            step(cycle, "继续提问", missing=["View diff"])
            step("r", "正在跑完整的库测试", "8.2s", missing=["全部通过"])
            step("\t", "running 48 tests")
            step("?", "收起", "查找", "文件", missing=["停止"])
            step(escape, "停止", "running 48 tests", missing=["库测试已停止"])
            step("/", "/model", "running 48 tests", "取消")
            step(escape, "停止", "running 48 tests", missing=["库测试已停止"])
            step(escape, "库测试已停止", "重新运行", missing=["全部通过"])
            step("r", "正在跑完整的库测试", "8.2s")
            step("v", "全部通过", "src/agent/context/fixtures.rs")
            step("f", "查找", "3 / 3")
            step("\x1b[A", "2 / 3", "串行")
            step(enter, "3 轮", "End")
            step("\x1b[F", "继续提问", "cargo test --lib -- context::pinned context::compact")
            step("\x1b[A", "fixtures.rs", "1 轮", "End")
            step("\x1b[A", "2 轮", "fixtures.rs")
            resize(93, 33)
            step(None, "2 轮", "fixtures.rs", "End")
            assert "2 轮" in rows()[-2], rows()
            assert "~/Code/kazi" in rows()[1]
            assert rows()[1].endswith("main  "), rows()[1]
            resize(60, 20)
            step(None, "2 轮", "tests.rs", "End")
            assert "继续提问" in rows()[-2] and not rows()[-4].strip()
            assert all(s in rows()[-3] for s in ["deepseek-chat","30.7k","128k","24%"])
            assert "End" in rows()[-2]
            step("/", "/permission", "取消")
            step(escape, "2 轮", "End")
            step("\x1b[B", "1 轮", missing=["2 轮"])
            step("\x1b[F", "继续提问", "cargo test --lib -- context::pinned context::compact")
            step("t", "Exit 0", "48 passed")
            step(escape, "继续提问", "context::pinned")
            print("ConPTY passed: layouts, multi-turn replay, exact 93 x 33 layout, narrow reflow and return.")
            return
        step(None, "Recent sessions", cap("Tab", "Example"))
        step("\t", "Fix the flaky test", cap("Enter", "Send"))
        step(enter, "Nothing written", "Review changes")
        step(enter, "2 of 2 selected", "fixtures.rs")
        step("\x1b[B", "tests.rs", "let dir = fixture")
        step(" ", "1 of 2 selected", "Excluded", "Apply 1 file")
        step("n", "0 of 2 selected", missing=["Enter Apply"])
        step(enter, "0 of 2 selected", missing=["Enter Apply"])
        step("a", "2 of 2 selected", "Apply 2 files")
        step(enter, "Run tests?", "No default")
        step(enter, "Run tests?", "No default", missing=["Running"])
        step("r", "Reason for denial")
        step(escape, "Run tests?", "No default")
        step("y", "Running", "8.2s", "2 queued", missing=["Hide sidebar"])
        step("\x0f", "running 48 tests", "Running")
        step("\x02", "Hide sidebar", "Run clippy")
        step(alt_up, "Summarize the results", cap("Enter", "Queue"))
        step(enter, "3 queued", "Added")
        step(escape, "Summarize the results", "running 48 tests")
        resize(60, 20)
        step(None, "3 queued", "Less output", "test context::setup")
        resize(49, 16)
        step(None, "Preview needs 60 x 20", missing=[cap("Esc", "Stop")])
        resize(140, 40)
        step(None, "running 48 tests", "Hide sidebar", "Summarize the results")
        step("\x02", "3 queued", missing=["Hide sidebar"])
        step(escape, "3 paused", "File changes kept")
        step(alt_up, "Retry #1", "Run clippy")
        step("p", "2 paused", "Retrying #1 only")
    finally:
        if terminal.isalive():
            terminal.write("q")
        for _ in range(50):
            if not terminal.isalive():
                break
            time.sleep(0.04)
        assert terminal.get_exitstatus() == 0
    print("ConPTY passed: review, approval, live output, resize, queue and exit.")


if __name__ == "__main__":
    root = Path(__file__).resolve().parents[1]
    preview = root / "target" / "debug" / "kazi-ui-preview.exe"
    binary = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else preview
    check(binary, "long")
    check(binary)
