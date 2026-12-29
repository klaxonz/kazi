"""End-to-end live delegation and targeted retry in a private Windows ConPTY."""
import json
import sys
import tempfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Event, Thread

from terminal import BINARY, ENTER, ESC, Chat, write_config

F4 = "\x1bOS"
BEGIN, DISPATCH, FINISH = Event(), Event(), Event()
CALLS = []


def delegate(index, title):
    return {
        "id": f"agent_{index}", "index": index, "type": "function",
        "function": {"name": "delegate", "arguments": json.dumps({
            "title": title, "prompt": title, "read_only": True,
        })},
    }


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b'{"data":[{"id":"sample"}]}')

    def emit(self, delta, reason=None):
        item = {"choices": [{"index": 0, "delta": delta, "finish_reason": reason}]}
        self.wfile.write(("data: " + json.dumps(item) + "\n\n").encode())
        self.wfile.flush()

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        last = body["messages"][-1]
        prompt = last["content"] if last["role"] == "user" else "summary"
        CALLS.append(prompt)
        if prompt == "Review tests" and CALLS.count(prompt) == 1:
            self.send_response(400)
            self.end_headers()
            self.wfile.write(b'{"error":{"message":"Worker rejected"}}')
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        if prompt == "study-project":
            assert BEGIN.wait(25)
            self.emit({"tool_calls": [delegate(0, "Check docs")]})
            assert DISPATCH.wait(25)
            self.emit({"tool_calls": [delegate(1, "Review tests")]}, "tool_calls")
        else:
            if prompt == "Check docs":
                assert FINISH.wait(25)
            text = {"summary": "PARENT-DONE", "Review tests": "RETRY-PASSED",
                    "Check docs": "DOCS-DONE"}[prompt]
            self.emit({"content": text}, "stop")
        self.wfile.write(b"data: [DONE]\n\n")


def run(exe):
    with tempfile.TemporaryDirectory(prefix="kazi-workers-") as tmp, \
            ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        Thread(target=server.serve_forever, daemon=True).start()
        write_config(tmp, "local", {
            "type": "openai", "base_url": f"http://127.0.0.1:{server.server_port}/v1",
            "model": "sample", "no_auth": True,
        })
        chat = Chat(tmp, "worker-check", binary=exe, extra={"NO_PROXY": "127.0.0.1"})
        try:
            chat.wait("sample")
            chat.step("\x02", "sample")
            chat.step("study-project" + ENTER, "Thinking", "■", missing=["Preparing agents", "Waiting for model"])
            BEGIN.set()
            chat.wait("Preparing agents", "Workspace")
            chat.step(F4, "Preparing agent requests", "Agents")
            assert CALLS == ["study-project"]
            DISPATCH.set()
            # This is the selected worker's progress event inside the agent panel.
            chat.wait("Check docs", "Review tests", "Running", "Failed", "Waiting for model")
            chat.step("\x1b[B", "Worker rejected", "Retry after task finishes")
            chat.step("r", "Wait for the current task to finish")
            FINISH.set()
            chat.wait("Done", "r retry this agent")
            chat.step(ENTER, "Agent #2", "Worker rejected")
            chat.step(ESC, "r retry this agent")
            rows = chat.step(ESC, "PARENT-DONE", "Workspace")
            assert rows[-1].rstrip().endswith("─╯"), rows[-3:]
            assert len(rows[-1]) >= 116, rows[-3:]
            chat.click("Agents 2", "Check docs", "Review tests", "switch")
            chat.step(ESC, "Workspace")
            chat.step("/agents" + ENTER, "Agents", "Check docs", "Review tests")
            chat.step("\x1b[B", "r retry this agent")
            chat.step("r", "RETRY-PASSED", "PARENT-DONE")
            chat.step(F4, "Done", "Review tests", missing=["Failed"])
            chat.step("\x1b[B", "attempt 2", "RETRY-PASSED")
            chat.step("r", "Retry is available for failed read-only agents only")
            chat.step(ESC, "Workspace")
            chat.step("first line", "first line")
            chat.step("\nsecond line", "first line", "second line")
            for width, height in [(116, 15), (85, 22), (140, 36)]:
                chat.resize(width, height)
                side = ["Agents 2 · F4", "Ctrl+B"] if width >= 116 else []
                hidden = [] if side else ["Workspace", "Agents 2 · F4"]
                rows = chat.wait("first line", "second line", *side, missing=hidden,
                                 predicate=lambda frame: "second line" in frame.splitlines()[-1])
                assert "first line" in rows[-2] and "second line" in rows[-1], rows[-4:]
                assert rows[-1].endswith("─╯") and len(rows[-1]) >= width - 4, rows[-3:]
            chat.step(F4, "Review tests")
            chat.step(ESC, "first line", "second line")
            assert CALLS.count("Check docs") == CALLS.count("summary") == 1, CALLS
            assert CALLS.count("Review tests") == 2 and len(CALLS) == 5, CALLS
            print("PASS", CALLS)
        finally:
            BEGIN.set()
            FINISH.set()
            DISPATCH.set()
            chat.close()
            server.shutdown()


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else BINARY)
