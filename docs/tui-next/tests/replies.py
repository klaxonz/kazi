"""Issue #39. Show the archived answers with real TUI tool rows, offline."""

import json
import unittest
from pathlib import Path

import reading
from terminal import ENTER
from turns import SMALL

DATA = Path(__file__).resolve().parents[3] / "tests" / "communication"


class Replies(unittest.TestCase):
    def test_replay(self):
        screens = []
        for version in ("before", "after"):
            r = reading.Reading()
            self.addCleanup(r.doCleanups)
            r.setUp()
            chat = r.start(SMALL)
            (r.project / "sync.txt").write_text(
                "timeout = 30\nretries = 2\n", encoding="utf8"
            )
            for case in ("follow_up", "routine"):
                sample = json.loads((DATA / f"{case}.json").read_text(encoding="utf8"))
                for message in sample["messages"]:
                    if message["role"] == "user":
                        question = message["content"]
                    elif message["role"] == "assistant":
                        if calls := message.get("tool_calls"):
                            fn = calls[0]["function"]
                            self.assertIn(fn["name"], ["read_file", "search_files"])
                            r.tools(
                                reading.tool(fn["name"], **json.loads(fn["arguments"]))
                            )
                        else:
                            r.ask(question, message["content"], "30 秒")
                answer = sample[version]["text"]
                rows = r.ask(
                    question,
                    answer,
                    "重试次数是" if case == "routine" else "30 秒",
                    predicate=lambda f: f.count("30 秒") >= 2,
                )
                self.assertEqual(r.saved()["messages"][-1]["content"], answer)
            self.assertIn("Read sync.txt", "\n".join(rows))
            self.assertIn("Search", "\n".join(rows))
            screens.append(
                r.frame(SMALL, version, "Follow-up and routine lookup", rows)
            )
            detailed = json.loads((DATA / "detailed.json").read_text(encoding="utf8"))[
                version
            ]["text"]
            r.ask("请展示详细说明", detailed, detailed[-5:])
            self.assertEqual(r.copy("/copy" + ENTER), detailed)
            chat.close()
        output = "".join(screens) + "=== End ===\n"
        if reading.RECORD:
            (DATA / "screens.txt").write_text(output, encoding="utf8", newline="\n")
        if reading.COMPARE:
            self.assertEqual(output, (DATA / "screens.txt").read_text(encoding="utf8"))


if __name__ == "__main__":
    unittest.main(argv=["replies"], verbosity=2)
