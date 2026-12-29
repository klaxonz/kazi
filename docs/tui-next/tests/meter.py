"""Issue #19. Compare the live meter with /context in a Windows ConPTY.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/meter.py
Use --record to refresh the full screens and --compare to verify them.
"""

import sys
import unittest
from pathlib import Path

import compaction as cp
from context import PANEL, check_meter, count
from terminal import ENTER, ESC
from wcwidth import wcswidth

SIZES = [(60, 20), (80, 24), (120, 28), (160, 29)]
DRAFT = "保留输入内容"
RECORD = "--record" in sys.argv
COMPARE = "--compare" in sys.argv


class Meter(unittest.TestCase):
    def setUp(self):
        self.session = cp.Compaction()
        self.addCleanup(self.session.doCleanups)
        self.session.setUp()

    def inspect(
        self, trigger, target, *, limit=100000, used=None, source="global", runs=0
    ):
        """Read both surfaces before changing the model, settings or history."""
        session = self.session
        row = session.chat.wait(
            " " + count(limit),
            predicate=lambda f: " " + count(limit) in f.splitlines()[-2],
        )[-2]
        panel = session.report(
            f"/ {limit} tokens", f"Compactions   {runs}", "Policy from", source
        )
        if trigger is None:
            self.assertIn("Auto-compact off", panel)
        else:
            self.assertIn(f"{trigger} tokens", panel)
            self.assertIn(f"{target} tokens", panel)
        match = PANEL.search(panel)
        self.assertIsNotNone(match, panel)
        actual = int(match[1])
        if used is not None:
            self.assertEqual(actual, used)
        self.assertEqual(int(match[4]), limit - actual)
        self.assertIn("~" + match[3], row)
        scale = check_meter(self, row, actual, limit, trigger, compactions=runs)
        print(
            f"{actual}/{limit} · trigger {trigger} · {scale} · {runs} compactions",
            flush=True,
        )
        return scale

    def test_fixed_switch(self):
        session = self.session
        session.configure(mode="tokens", trigger=70000, target=50000)
        session.fast.serve(
            {"id": cp.MAIN, "context_window": 100000},
            {"id": cp.BIG, "context_window": 200000},
        )
        session.seed(32000)
        first = self.inspect(70000, 50000, used=32000)
        session.switch("fast/" + cp.BIG)
        second = self.inspect(70000, 50000, limit=200000)
        self.assertLess(second.index("┃"), first.index("┃"))
        session.switch(cp.ROUTE)
        self.assertEqual(self.inspect(70000, 50000, used=32000), first)
        session.sequence()

    def test_model_policy(self):
        session = self.session
        session.configure(
            mode="auto",
            target=40,
            routes={cp.ROUTE: {"mode": "percent", "trigger": 50, "target": 40}},
        )
        session.seed(32000)
        self.inspect(50000, 40000, used=32000, source=cp.ROUTE)
        session.switch("fast/" + cp.SMALL)
        self.inspect(32000, 16000, limit=40000)
        session.sequence()

    def test_before(self):
        self.session.seed(79999)
        self.inspect(80000, 60000, used=79999)
        self.session.sequence()

    def test_at(self):
        self.session.seed(80000)
        self.inspect(80000, 60000, used=80000)
        self.session.sequence()

    def test_after_and_compacted(self):
        session = self.session
        chat = session.seed(92000)
        self.assertIn("┃━", self.inspect(80000, 60000, used=92000))
        session.summarise()
        session.schedule(cp.ANSWER)
        session.ask()
        session.sequence("summary", "chat")
        session.check_applied()
        self.inspect(80000, 60000, runs=1)
        session.summarise(cp.SUMMARY.replace("AUTH-73", "AUTH-74"))
        chat.step("/compact force" + ENTER, "100k ×2", missing=["■"])
        session.sequence("summary", "chat", "summary")
        self.inspect(80000, 60000, runs=2)
        chat.wait("100k ×2", missing=["Last prompt"])
        chat.click("×2", "Compactions   2", "Last result", "tokens released")

    def test_disabled(self):
        self.session.configure(enabled=False)
        self.session.seed(92000)
        self.inspect(None, None, used=92000)
        self.session.sequence()

    def test_narrow(self):
        chat = self.session.seed(32000, extra={"NO_COLOR": "1"})
        chat.resize(24, 20)
        rows = chat.step("note", "~32%", "Edit", "note", missing=["100k"])
        self.assertIn("note", rows[-1])
        self.assertIn("~32%", rows[-2])
        chat.click("~32%", "Context", "32000", "100000")
        chat.step(ESC, "note", "~32%", missing=["Last prompt"])
        self.session.sequence()

    def test_screens(self):
        session = self.session
        colour = {"NO_COLOR": "", "TERM": "xterm-256color", "COLORTERM": "truecolor"}
        chat = session.seed(32000, extra=colour)
        screens = []
        for style in ("dark", "ascii", "mono"):
            if style != "dark":
                chat.close()
                if style == "mono":
                    with session.config.open("a", encoding="utf8") as cfg:
                        cfg.write('\n[ui]\ntheme = "mono"\n')
                env = {**colour, "KAZI_ASCII": "1"} if style == "ascii" else colour
                chat = session.start(resume=True, extra=env)
            chat.step(DRAFT, DRAFT)
            for width, height in SIZES:
                chat.resize(width, height)
                chat.write("\x0c")
                rows = chat.wait(
                    "~32%",
                    DRAFT,
                    "100k",
                    "Edit",
                    "alpha",
                    predicate=lambda f, width=width: (
                        wcswidth(f.splitlines()[0]) >= width - 5
                    ),
                )
                self.assertIn(DRAFT, rows[-1])
                self.assertIn("alpha", rows[-2])
                self.assertIn("Edit", rows[-2])
                self.assertTrue(all(wcswidth(row) <= width for row in rows))
                scale = check_meter(
                    self, rows[-2], 32000, 100000, 80000, ascii_only=style != "dark"
                )
                # The same shape is readable with all colours removed.
                start = wcswidth(rows[-2].split(scale, 1)[0])
                cells = chat.screen.buffer[height - 2]
                self.assertEqual(
                    cells[start].fg == cells[start + len(scale) - 1].fg, style == "mono"
                )
                screen = "\n".join(rows).replace(
                    session.home.name, "kazi-compact-snapshot"
                )
                screens.append(f"=== {width}x{height} · {style} ===\n{screen}\n")
                chat.click(
                    "~32%",
                    "~32000 / 100000 tokens",
                    "~68000 left",
                    "80000 tokens",
                    "60000 tokens",
                    "Policy from",
                )
                chat.step(ESC, DRAFT, "~32%", missing=["Last prompt"])
        session.sequence()
        path = Path(__file__).with_suffix("") / "widths.txt"
        if RECORD:
            path.parent.mkdir(exist_ok=True)
            path.write_text("".join(screens), encoding="utf8", newline="\n")
        if COMPARE:
            self.assertEqual("".join(screens), path.read_text(encoding="utf8"))


if __name__ == "__main__":
    for flag in ("--record", "--compare"):
        if flag in sys.argv:
            sys.argv.remove(flag)
    unittest.main(verbosity=2)
