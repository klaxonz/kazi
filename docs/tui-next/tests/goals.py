"""Issue #35. Replay goals through Windows ConPTY and a loopback OpenAI server.

uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/goals.py
"""

import json
import unittest

import planning
import reading
from application import MODELS, Fixture
from compaction import Reply
from permissions import PROMPT, cmd, write
from recovery import tool, users
from terminal import ENTER, ESC
from turns import LARGE, SMALL
from wcwidth import wcswidth

RULE = "保持现有公开接口，不修改测试断言。"
GOAL = "修复同步重试逻辑，直到同步测试全部通过。" + RULE
START = "/goal " + GOAL + ENTER
VERIFY, API = "call verify.cmd", "call api.cmd"
MISSING = r"call .\no-such-kazi-suite-35.cmd"
RETRY, STABLE = "同步重试测试全部通过", "公开接口保持兼容"
REQUIREMENT = "保留断网提示功能。"
FAILED, PASSED = "FAILED sync_retry", "PASS sync_retry"
DECLARED = "同步测试已经全部通过。"
FINISHED = "已复核全部要求。"
FIXED = "retry=3\n"
WAITING = "缺少测试环境凭据。"
PAUSED, COMPLETE, STOPPED = "Goal paused", "Goal complete", "Goal stopped"
DETAILS = "Goal details"


def checks(*pairs):
    return tool(
        "goal_check",
        checks=[
            {"condition": condition, "command": command}
            for condition, command in (pairs or [(RETRY, VERIFY)])
        ],
        constraints=[RULE],
    )


def fix():
    return write("sync.txt", FIXED)


class Gateway(Fixture):
    """Permit one model response per scheduled request. Track every extra call."""

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        server = self.server
        if not body.get("stream"):
            server.summaries.append(body)
            return self.data(
                200,
                {
                    "choices": [
                        {
                            "message": {
                                "role": "assistant",
                                "content": "GOAL: archived-35",
                            },
                            "finish_reason": "stop",
                        }
                    ]
                },
            )
        server.posts.append(body)
        if not server.script:
            return self.data(400, {"error": {"message": "Unexpected goal request"}})
        reply = server.script.popleft()
        reply.started.set()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        try:
            self.wfile.write(b": connected\n\n")
            if not reply.release.wait(40):
                return
            value = reply.value
            delta = {"content": value} if isinstance(value, str) else value
            choice = {
                "index": 0,
                "delta": {"role": "assistant", **delta},
                "finish_reason": "tool_calls" if "tool_calls" in delta else "stop",
            }
            frame = {
                "choices": [choice],
                "usage": {
                    "prompt_tokens": 200,
                    "completion_tokens": 40,
                    "total_tokens": 240,
                },
            }
            self.wfile.write(
                ("data: " + json.dumps(frame) + "\n\ndata: [DONE]\n\n").encode()
            )
        except OSError:
            # Pause, stop and requirement changes can close the active stream.
            pass
        finally:
            reply.done.set()


class Goals(unittest.TestCase):
    def setUp(self):
        self.r = reading.Reading()
        self.addCleanup(self.r.doCleanups)
        self.r.setUp()
        self.r.server.RequestHandlerClass = Gateway
        self.posts = self.r.server.posts
        self.summaries = self.r.server.summaries = []
        self.serial = 0
        project = self.r.project
        self.config = self.r.home / "config.toml"
        self.sync = project / "sync.txt"
        self.sync.write_text("retry=0\n")
        self.log = project / "runs.txt"
        self.verifier = project / "verify.cmd"
        self.verifier.write_text(
            "@echo off\n"
            "echo verify>>runs.txt\n"
            'set "setting="\n'
            'set /p "setting=" <sync.txt\n'
            f'if not "%setting%"=="retry=3" (echo {FAILED}& exit /b 1)\n'
            f"echo {PASSED}\nexit /b 0\n"
        )
        self.api = project / "api.cmd"
        self.api.write_text("@echo off\necho api>>runs.txt\necho PASS api\nexit /b 0\n")
        self.original = [f.read_bytes() for f in (self.verifier, self.api)]

    def start(self, size=LARGE, *, rounds=12, cost=None, allow=True, resume=False):
        if not resume:
            cfg = self.config.read_text(encoding="utf8")
            cfg = cfg.replace("max_rounds = 5", f"max_rounds = {rounds}")
            if cost is not None:
                cfg = cfg.replace("[agent]", f"[agent]\nmax_usd_per_task = {cost}")
                cfg += (
                    f'\n[usage.prices."{MODELS[0]}"]\ninput = 100.0\noutput = 100.0\n'
                )
            if allow:
                cfg = cfg.replace(
                    "allow_commands = []",
                    f"allow_commands = {json.dumps([VERIFY, API, MISSING])}",
                )
            self.config.write_text(cfg, encoding="utf8")
        self.chat = self.r.start(size, resume=resume)
        return self.chat

    def reply(self, *items, hold=False):
        for value in items:
            if isinstance(value, dict):
                self.serial += 1
                value["tool_calls"][0]["id"] = f"call-{self.serial}"
            response = Reply(value, hold)
            self.addCleanup(response.release.set)
            self.r.server.script.append(response)
        return response

    def runs(self, *expected):
        actual = self.log.read_text().splitlines() if self.log.exists() else []
        self.assertEqual(actual, list(expected))
        self.assertEqual(
            self.original, [f.read_bytes() for f in (self.verifier, self.api)]
        )

    def tools(self, index):
        return {spec["function"]["name"] for spec in self.posts[index]["tools"]}

    def messages(self, index):
        return "\n".join(m.get("content") or "" for m in self.posts[index]["messages"])

    def result(self, index):
        messages = self.posts[index]["messages"]
        self.assertEqual(messages[-1]["role"], "tool")
        self.assertEqual(
            messages[-1]["tool_call_id"], messages[-2]["tool_calls"][0]["id"]
        )
        return messages[-1]["content"]

    def status(self, status, count):
        # On long answers the sticky question takes the header, so require
        # the complete goal summary in the receipt or the header.
        self.chat.wait(
            status,
            missing=["■", "Thinking…"],
            predicate=lambda frame: any(
                status in row and " verified" in row for row in frame.splitlines()
            ),
            timeout=15,
        )
        self.assertEqual(len(self.posts), count, self.chat.rows())

    def details(self, *terms, click=False):
        if click:
            prefix, _ = self.chat.rows()[0].split("Goal", 1)
            x = wcswidth(prefix) + 1
            return self.chat.step(f"\x1b[<0;{x};1M\x1b[<0;{x};1m", DETAILS, *terms)
        return self.chat.step("/goal" + ENTER, DETAILS, *terms)

    def test_failure_repair_retest(self):
        chat = self.start()
        self.reply(checks(), cmd(VERIFY), DECLARED, fix(), cmd(VERIFY), FINISHED)
        chat.write(START)
        self.status(COMPLETE, 6)
        self.assertIn("goal_check", self.tools(0))
        self.assertEqual(users(self.posts[0]["messages"]), [GOAL])
        self.assertIn(FAILED, self.result(2))
        self.assertIn(PASSED, self.result(5))
        self.assertEqual(self.sync.read_text(), FIXED)
        self.runs("verify", "verify")
        self.details(GOAL, RULE, RETRY, VERIFY, "Passed", "exit 0", "Evidence")
        evidence = self.r.copy().split("\nEvidence\n")[1].split("\n\n")[0]
        self.assertIn("Round 2 · Failed · call verify.cmd · exit 1", evidence)
        self.assertIn("Round 5 · Passed · call verify.cmd · exit 0", evidence)
        chat.step(ESC, COMPLETE, FINISHED)
        self.reply("普通问答结束。")
        chat.step("普通提问" + ENTER, "普通问答结束。", missing=["■"])
        self.assertNotIn("goal_check", self.tools(-1))
        self.assertEqual(len(self.posts), 7)

    def test_false_claim(self):
        chat = self.start(SMALL)
        self.reply(checks(), DECLARED, DECLARED)
        chat.write(START)
        self.status(PAUSED, 3)
        self.details("No progress", "Not run", VERIFY, RETRY)
        chat.step(reading.PGDN, "Next", "Verify · " + VERIFY)
        self.runs()

    def test_frozen_check(self):
        chat = self.start()
        self.reply(checks(), cmd(VERIFY), checks((RETRY, API)), cmd(VERIFY))
        chat.write(START)
        self.status(PAUSED, 4)
        self.assertIn("frozen", self.result(3))
        self.details("Repeated failure", VERIFY, RULE)
        self.assertNotIn(API, self.r.copy())
        self.runs("verify", "verify")

    def test_repeated_failure(self):
        chat = self.start()
        self.reply(checks(), cmd(VERIFY), cmd(VERIFY))
        chat.write(START)
        self.status(PAUSED, 3)
        self.details("Repeated failure", "Failed", VERIFY, "exit 1", RETRY, RULE)
        self.runs("verify", "verify")

    def test_denied(self):
        chat = self.start(allow=False)
        self.reply(checks(), cmd(VERIFY))
        chat.step(START, PROMPT, VERIFY)
        self.runs()
        chat.write("n")
        self.status(PAUSED, 2)
        self.details("Permission denied", "Unverified", VERIFY, RETRY)
        self.runs()

    def test_cannot_run(self):
        chat = self.start()
        self.reply(checks((RETRY, MISSING)), cmd(MISSING))
        chat.write(START)
        self.status(PAUSED, 2)
        self.details("Unable to verify", "Unverified", MISSING, RETRY)
        self.runs()

    def test_check_protected(self):
        chat = self.start()
        self.reply(checks(), cmd(VERIFY), write("verify.cmd", "@exit /b 0\n"))
        chat.write(START)
        self.status(PAUSED, 3)
        self.details("Protected test or verification file", VERIFY, RULE, "exit 1")
        self.runs("verify")

    def test_needs_input(self):
        chat = self.start()
        self.reply(tool("goal_check", blocked=WAITING))
        chat.write(START)
        self.status(PAUSED, 1)
        self.details(WAITING, "Next")
        self.runs()

    def test_round_limit(self):
        chat = self.start(rounds=2)
        self.reply(checks(), cmd(VERIFY))
        chat.write(START)
        self.status(PAUSED, 2)
        self.details("Round budget exhausted", "Failed", VERIFY, "exit 1")
        chat.step(ESC, PAUSED)
        chat.write("/goal resume" + ENTER)
        self.status(PAUSED, 2)
        self.details("Round budget exhausted", "Failed", VERIFY)
        self.assertEqual(len(self.posts), 2)
        self.runs("verify")

    def test_cost_limit(self):
        # At $100 per million, two calls cost $0.048. The second call's
        # command must never execute, including after an explicit resume.
        chat = self.start(cost=0.04)
        self.reply(checks(), cmd(VERIFY))
        chat.write(START)
        self.status(PAUSED, 2)
        self.details("Cost budget exhausted", "Not run", VERIFY, "$0.0480")
        chat.step(ESC, PAUSED)
        chat.write("/goal resume" + ENTER)
        self.status(PAUSED, 2)
        self.details("Cost budget exhausted", "Not run", VERIFY, "$0.0480")
        self.assertEqual(len(self.posts), 2)
        self.runs()

    def test_question(self):
        chat = self.start(SMALL)
        self.sync.write_text(FIXED)
        self.reply(planning.question(), checks(), cmd(VERIFY), FINISHED)
        chat.step(START, planning.FIRST, planning.ONE)
        chat.step("2c", "Conditions")
        chat.step(planning.CONDITION + ENTER + ENTER, planning.TWO)
        chat.step("1" + ENTER, planning.THREE)
        chat.step(planning.TIMEOUT + ENTER, planning.FINAL, planning.MANUAL)
        self.assertEqual(len(self.posts), 1)
        self.runs()
        chat.write("y")
        self.status(COMPLETE, 4)
        self.assertIn(planning.CONDITION, self.result(1))
        self.assertIn(planning.MANUAL, self.result(1))
        self.runs("verify")

    def test_question_cancel(self):
        chat = self.start(SMALL)
        self.reply(planning.question())
        chat.step(START, planning.FIRST)
        chat.step("2", planning.MANUAL)
        chat.write(ESC)
        self.status(PAUSED, 1)
        self.details("Waiting for input", "Not run")
        self.assertNotIn(planning.MANUAL, self.r.copy())
        self.runs()

    def test_stop(self):
        chat = self.start()
        stale = self.reply(fix(), hold=True)
        chat.step(START, "Thinking", predicate=lambda _: stale.started.is_set())
        chat.write("/goal stop" + ENTER)
        self.status(STOPPED, 1)
        stale.release.set()
        self.assertTrue(stale.done.wait(4))
        chat.close()
        chat = self.start(resume=True)
        self.status(STOPPED, 1)
        self.details(GOAL)
        chat.step(ESC, STOPPED)
        self.reply("独立回答。")
        chat.step("继续聊天" + ENTER, "独立回答。", missing=["■"])
        self.assertNotIn("goal_check", self.tools(1))
        self.assertEqual(len(self.posts), 2)
        self.assertEqual(self.sync.read_text(), "retry=0\n")

    def test_live_progress(self):
        chat = self.start()
        stale = self.checkpoint(chat)
        chat.step(planning.DRAFT + planning.LEFT, "Goal running", "1/2 verified")
        self.details(RETRY, VERIFY, "Passed", API, "Not run", "Next", click=True)
        chat.step(ESC, planning.DRAFT, "1/2 verified", "■")
        chat.step("！", "保留草！稿", "■")
        self.assertEqual(len(self.posts), 3)
        self.reply(FINISHED)
        stale.release.set()
        self.status(COMPLETE, 4)
        chat.wait("2/2 verified", "保留草！稿", FINISHED)
        self.runs("verify", "api")

    def checkpoint(self, chat):
        self.sync.write_text(FIXED)
        self.reply(checks((RETRY, VERIFY), (STABLE, API)), cmd(VERIFY))
        stale = self.reply(cmd(API), hold=True)
        chat.step(START, "Thinking", predicate=lambda _: stale.started.is_set())
        self.runs("verify")
        self.assertIn(PASSED, self.result(-1))
        return stale

    def test_change(self):
        chat = self.start()
        stale = self.checkpoint(chat)
        chat.write("/goal add " + REQUIREMENT + ENTER)
        self.status(PAUSED, 3)
        stale.release.set()
        self.assertTrue(stale.done.wait(4))
        self.runs("verify")
        self.details(REQUIREMENT, VERIFY, API, RULE, "Unverified", "Not run")
        chat.step(ESC, PAUSED)
        self.reply(cmd(VERIFY), cmd(API), FINISHED)
        chat.write("/goal resume" + ENTER)
        self.status(COMPLETE, 6)
        self.assertIn(REQUIREMENT, self.messages(3))
        self.details(REQUIREMENT, "Passed", RETRY, STABLE, RULE)
        self.runs("verify", "verify", "api")

    def test_pause_resume(self):
        chat = self.start()
        self.reply("旧的历史消息。\n" + "Earlier information. " * 800)
        chat.step("旧问题" + ENTER, "Earlier information", missing=["■"])
        stale = self.checkpoint(chat)
        chat.write("/goal pause" + ENTER)
        self.status(PAUSED, 4)
        stale.release.set()
        self.assertTrue(stale.done.wait(4))
        self.runs("verify")
        self.details("Paused by user", "Passed", "Not run", RETRY, STABLE)
        chat.step(ESC, PAUSED)
        chat.step(
            "/compact force" + ENTER,
            missing=["■"],
            predicate=lambda _: "archived-35" in self.r.saved()["system"],
            timeout=12,
        )
        self.assertEqual(len(self.summaries), 1)
        chat.close()
        chat = self.start(resume=True)
        self.status(PAUSED, 4)
        self.details(GOAL, RULE, "Passed", VERIFY, "Not run", API, "exit 0")
        chat.step(ESC, PAUSED)
        self.reply(cmd(API), FINISHED)
        chat.write("/goal resume" + ENTER)
        self.status(COMPLETE, 6)
        for phrase in (GOAL, RETRY, STABLE, VERIFY, API):
            self.assertIn(phrase, self.messages(4))
        self.runs("verify", "api")
        self.details("Passed", RETRY, STABLE, "exit 0")


if __name__ == "__main__":
    unittest.main(verbosity=2)
