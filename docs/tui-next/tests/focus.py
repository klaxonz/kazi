"""Issue #34. Real key routing in a private Windows ConPTY with loopback HTTP.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/focus.py
"""

import tomllib
import unittest

import dashboard
import planning
import steering
from application import F1
from permissions import F2, PROMPT, cmd, paste
from reading import CLEAR, DETAIL, DOWN, FIND, LEFT, SESSIONS
from steering import ANSWER, ASK, BTW, DONE, DRAFT, EXPLAIN, NEXT, QUEUE, TASK
from terminal import ENTER, ESC
from turns import LARGE, SMALL

PALETTE, STOP, ALT_R = "\x0b", "\x03", ESC + "r"
CANCELLED, HINT = "Task cancelled", "Ctrl+C stop task"
HELP = "Keyboard shortcuts"
EDITED = "保留草！稿"


class Focus(unittest.TestCase):
    def setUp(self):
        t = steering.Steering()
        self.addCleanup(t.doCleanups)
        t.setUp()
        self.cfg, self.posts, self.r = t.cfg, t.posts, t.r
        self.start, self.expect, self.received = t.start, t.expect, t.received
        self.prompts, self.history = t.prompts, t.main_history

    def running(self, chat):
        response = self.expect(TASK, ANSWER, hold=True)
        chat.step(TASK + ENTER, TASK, "Thinking", "■")
        self.received(response)
        return response

    def test_sessions(self):
        chat = self.start(SMALL)
        first = self.running(chat)
        chat.step(SESSIONS, "Task running", "Search", "reading")
        chat.step(ESC, TASK, "Thinking", "■", missing=["Search", CANCELLED])
        for _ in range(3):
            chat.step(ESC, TASK, HINT, "■", missing=[CANCELLED, "Quit Kazi?"])
        chat.step(F1, HELP, "Ctrl+C", "Ctrl+R")
        chat.step(ESC, TASK, "Thinking", "■", missing=[HELP])
        chat.step(PALETTE + "quit", "review stopping work", missing=["(Ctrl+C)"])
        chat.step(ESC, "Thinking", missing=["review stopping work"])
        chat.step("/quit" + ENTER, "Quit Kazi?", "Esc stay")
        chat.step(ESC, TASK, "Thinking", missing=["Quit Kazi?", CANCELLED])
        first.release.set()
        chat.wait(ANSWER, missing=["■", CANCELLED])
        self.prompts([TASK])
        self.history(TASK)

    def test_target_only(self):
        chat = self.start(LARGE)
        first = self.running(chat)
        second = self.expect(NEXT, "LATE REPLY", hold=True)
        chat.step(dashboard.NEW, "deepseek-chat", missing=[TASK, "Thinking"])
        chat.step(NEXT + ENTER, NEXT, "Thinking")
        self.received(second)
        chat.step(DRAFT + LEFT, DRAFT, "■")
        chat.step(STOP * 2, DRAFT, CANCELLED, missing=["■", "Quit", "Esc stay"])
        chat.step("！", EDITED, CANCELLED)
        second.release.set()
        chat.step(dashboard.PREV, TASK, "Thinking", missing=[NEXT, CANCELLED])
        first.release.set()
        chat.wait(ANSWER, missing=["■", CANCELLED])
        rows = chat.step(
            dashboard.NEXT, CANCELLED, NEXT, EDITED, missing=["LATE REPLY"]
        )
        self.assertEqual("\n".join(rows).count(CANCELLED), 1)
        self.prompts([TASK], [NEXT])
        self.history(TASK)
        chat.step(STOP, "Esc stay")
        chat.step(ESC, EDITED, missing=["Esc stay"])
        chat.step("中", "保留草！中稿")

    def test_candidates_and_queue(self):
        chat = self.start(SMALL)
        first = self.running(chat)
        self.expect(NEXT, DONE)
        chat.step("/mo", "/model", "■")
        chat.step(DOWN, "/model", "■")
        chat.step(ESC, "/mo", "■", missing=["/model", CANCELLED])
        chat.step(CLEAR + NEXT + ENTER, "1 waiting", NEXT)
        # ConPTY receives committed IME text, not the OS composition window.
        chat.step("保留" + paste("草稿") + LEFT, DRAFT)
        chat.step(QUEUE, "Queue (1)", NEXT)
        chat.step(ENTER, "Edit message", NEXT)
        chat.step("不提交", "不提交", "Edit message")
        chat.step(ESC, "Queue (1)", NEXT, missing=["不提交", "Edit message"])
        chat.step(ESC, DRAFT, "1 paused", "■", missing=["Queue (1)"])
        chat.step(QUEUE, "Queue (1)", "Paused")
        chat.step(F1, "Queue (1)", "p resume")
        chat.step("p", DRAFT, "1 waiting", "■", missing=["Queue (1)"])
        chat.step(ESC, HINT, "■", "1 waiting", DRAFT)
        chat.step("！", EDITED)
        self.prompts([TASK])
        first.release.set()
        chat.wait(ANSWER, DONE, EDITED, missing=[CANCELLED, "■", "1 waiting"])
        self.prompts([TASK], [TASK, NEXT])

    def test_search_reader(self):
        chat = self.start(SMALL)
        self.expect("上次结论", DONE)
        chat.step("上次结论" + ENTER, DONE, missing=["■"])
        first = self.running(chat)
        chat.step(DRAFT + LEFT + FIND + DONE, "Find " + DONE, DRAFT)
        chat.step(DETAIL, "Answer", "match 1/1", DONE, missing=["Find", DRAFT])
        chat.step(FIND, "Find: " + DONE)
        chat.step(ESC, "Answer", "match 1/1", DONE, missing=["Find:"])
        chat.step(ESC, "Find " + DONE, DRAFT, missing=["match 1/1"])
        chat.step(ESC, "Thinking", DRAFT, missing=["Find", CANCELLED])
        chat.step(ESC, HINT, DRAFT)
        chat.step("！", EDITED)
        first.release.set()
        chat.wait(ANSWER, EDITED, missing=["■", CANCELLED])
        self.prompts(["上次结论"], ["上次结论", TASK])

    def test_btw(self):
        chat = self.start(SMALL)
        first = self.running(chat)
        self.expect(BTW, EXPLAIN)
        chat.step(DRAFT + LEFT + ASK + "临时编辑", "BTW", DRAFT, "临时编辑")
        chat.step(ESC, DRAFT, "Thinking", missing=["临时编辑", CANCELLED])
        self.prompts([TASK])
        chat.step(ASK + BTW + ENTER, EXPLAIN, "Add", "■")
        chat.step(ESC, "■", DRAFT, missing=[EXPLAIN, "Alt+A", CANCELLED])
        chat.step(ESC, HINT, DRAFT)
        chat.step("！", EDITED)
        first.release.set()
        chat.wait(ANSWER, EDITED, missing=["■", CANCELLED, EXPLAIN])
        self.prompts([TASK], [TASK, BTW])
        self.history(TASK)

    def test_approval(self):
        chat = self.start(SMALL)
        marker = self.r.project / "marker.txt"
        approval = self.expect(TASK, cmd("echo unwanted>marker.txt"), hold=True)
        followup = self.expect(TASK, ANSWER, hold=True)
        chat.step(TASK + ENTER, "Thinking")
        self.received(approval)
        chat.step(DRAFT + LEFT, DRAFT)
        approval.release.set()
        chat.wait(PROMPT, "F2")
        chat.step(ENTER, PROMPT, "F2")
        chat.step(F2 + DOWN, PROMPT, "Esc deny")
        chat.step(F1, "Approval shortcuts", "allow once")
        chat.step("y" + ENTER, "Approval shortcuts")
        chat.step(ESC, PROMPT, "Esc deny", missing=["Approval shortcuts"])
        chat.step("r", PROMPT, "Esc back to choices")
        chat.step("仅草稿" + ESC, PROMPT, "Esc deny", missing=["仅草稿"])
        self.prompts([TASK])
        self.assertFalse(marker.exists())
        chat.step(ESC, "Thinking", DRAFT, missing=[PROMPT, CANCELLED])
        self.received(followup)
        self.assertIn("declined", followup.messages[-1]["content"])
        self.assertNotIn("仅草稿", followup.messages[-1]["content"])
        chat.step(ESC, HINT, "■", DRAFT)
        chat.step("！", EDITED)
        followup.release.set()
        chat.wait(ANSWER, EDITED, missing=["■", CANCELLED])
        self.assertFalse(marker.exists())

    def test_plan_comment(self):
        chat = self.start(SMALL)
        chat.step("/plan on" + ENTER, "Plan")
        self.expect(TASK, planning.plan(planning.V1))
        first = self.expect(TASK, planning.PROPOSED, hold=True)
        chat.step(TASK + ENTER, "Thinking")
        self.received(first)
        chat.step(DRAFT + LEFT, DRAFT)
        first.release.set()
        chat.wait(planning.REVIEW_TITLE, *planning.V1)
        chat.step(DOWN + "c", "Comment", "v1 step 2")
        chat.step(planning.COMMENT, planning.COMMENT)
        chat.step(F1, "Plan review shortcuts", "save note")
        chat.step(ENTER + ESC, "Comment", planning.COMMENT, missing=["shortcuts"])
        chat.step(ESC, "v1 step 2", "Approve", missing=[planning.COMMENT])
        chat.step("a", "Approve & start", "Confirm")
        chat.step(ESC, planning.REVIEW_TITLE, missing=["Confirm"])
        chat.step(ESC, DRAFT, planning.PROPOSED, missing=[planning.REVIEW_TITLE])
        chat.step("！", EDITED)
        self.prompts([TASK], [TASK])
        self.history(TASK)

    def keys(self):
        return (
            tomllib.loads(self.cfg.read_text(encoding="utf8"))
            .get("ui", {})
            .get("keys", {})
        )

    def test_bindings(self):
        chat = self.start(SMALL)
        self.expect(TASK, ANSWER)
        chat.step(TASK + ENTER, ANSWER, missing=["■"])
        for action in ("chat.sessions", "reader.search"):
            chat.step(
                "/keys set " + action + " Alt+R" + ENTER, "Key saved", action, "Alt+R"
            )
        self.assertEqual(
            self.keys(), {"chat.sessions": "Alt+R", "reader.search": "Alt+R"}
        )
        chat.close()
        chat = self.start(SMALL, resume=True)
        chat.step(F1, HELP, "Alt+R", missing=["Ctrl+R"])
        chat.step(ESC, ANSWER, missing=[HELP])
        palette = chat.step(PALETTE + "resume", "/resume", "Alt+R")
        self.assertTrue(any("/resume" in row and "Alt+R" in row for row in palette))
        chat.step(ESC, ANSWER, missing=["Command"])
        chat.step(SESSIONS, ANSWER, missing=["Sessions", "Search"])
        chat.step(ALT_R, "Sessions", "Search")
        chat.step(ESC, ANSWER, missing=["Search"])
        chat.step("/sessions" + ENTER, "Sessions", "Search")
        chat.step(ESC, ANSWER, missing=["Search"])
        chat.step("/answer" + ENTER, "Answer", ANSWER)
        chat.step(F1, "Alt+R", "Answer")
        chat.step(F1, "Answer", missing=["Alt+R"])
        chat.step(FIND, "Answer", missing=["Find:"])
        chat.step(ALT_R, "Find:", "Answer", missing=["Sessions"])
        chat.step(ESC, "Answer", missing=["Find:"])
        chat.step(ESC, ANSWER, missing=["Answer"])
        chat.step("/keys reset chat.sessions" + ENTER, "Keys reset")
        self.assertEqual(self.keys(), {"reader.search": "Alt+R"})
        chat.step(SESSIONS, "Sessions", "Search")
        chat.step(ESC, ANSWER)
        chat.step("/keys reset" + ENTER, "Keys reset")
        self.assertEqual(self.keys(), {})
        chat.step("/answer" + ENTER, "Answer", ANSWER)
        chat.step(FIND, "Find:")
        self.prompts([TASK])

    def test_invalid(self):
        chat = self.start(LARGE)
        chat.step("/keys set chat.sessions Alt+R" + ENTER, "Key saved", "Alt+R")
        saved = self.cfg.read_bytes()
        for combo, error in [
            ("Alt+R", "Conflict"),
            ("Ctrl+C", "Reserved editing"),
            ("Ctrl+I", "terminal cannot distinguish"),
            ("Ctrl+Shift+R", "Invalid combination"),
            ("bad-key", "Invalid key"),
        ]:
            rows = chat.step("/keys set chat.search " + combo + ENTER, error)
            if error == "Conflict":
                reason = next(r for r in rows if "Conflict" in r)
                self.assertIn("chat.sessions", reason)
                self.assertIn("chat.search", reason)
            self.assertEqual(self.cfg.read_bytes(), saved)
        chat.close()
        with self.cfg.open("a", encoding="utf8") as f:
            f.write('\n"chat.search" = "Ctrl+Shift+R"\n')
        broken = self.cfg.read_bytes()
        self.assertEqual(self.keys()["chat.search"], "Ctrl+Shift+R")
        chat = self.start(LARGE)
        chat.step("/keys" + ENTER, HELP, "Invalid [ui.keys]", "Defaults active")
        self.assertEqual(self.cfg.read_bytes(), broken)
        chat.step(ESC, "deepseek-chat", missing=[HELP])
        chat.step(SESSIONS, "Sessions", "Search")
        chat.step(ESC, "deepseek-chat", missing=["Search"])
        chat.step("/keys reset" + ENTER, "Keys reset")
        self.assertEqual(self.keys(), {})
        self.assertEqual(self.posts, [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
