"""Verify display-only summaries in kazi run text and JSON against a local gateway."""

import json
import os
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

A = "核对同步配置"
B = "确认超时值"
ANSWER = "同步超时为 15 秒，配置在 sync.txt 中。"


class Gateway(BaseHTTPRequestHandler):
    def do_POST(self):
        requests = self.server.requests
        requests.append(
            json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        )
        first = len(requests) == 1
        title = A if first else B
        deltas = [{"reasoning_content": s} for s in (title[:2], "", title[2:])]
        if first:
            call = {"name": "read_file", "arguments": json.dumps({"path": "sync.txt"})}
            deltas.append(
                {
                    "tool_calls": [
                        {"index": 0, "id": "r", "type": "function", "function": call}
                    ]
                }
            )
        else:
            deltas.append({"content": ANSWER})
        events = [{"delta": d} for d in deltas]
        events.append({"delta": {}, "finish_reason": "tool_calls" if first else "stop"})
        data = (
            "".join(
                "data: " + json.dumps({"choices": [e]}, ensure_ascii=False) + "\n\n"
                for e in events
            )
            + "data: [DONE]\n\n"
        )
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        self.wfile.write(data.encode())

    def log_message(self, *args):
        pass


def verify(exe, mode, public):
    with (
        tempfile.TemporaryDirectory() as folder,
        ThreadingHTTPServer(("127.0.0.1", 0), Gateway) as server,
    ):
        root = Path(folder)
        (root / "sync.txt").write_text("timeout = 15", encoding="utf8")
        cfg = root / "config.toml"
        cfg.write_text(
            f"""[providers.fixture]
type = "openai"
model = "demo"
base_url = "http://127.0.0.1:{server.server_port}/v1"
no_auth = true
[models."fixture/demo"]
reasoning_content_is_summary = {str(public).lower()}
""",
            encoding="utf8",
        )
        server.requests = []
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            proc = subprocess.run(
                [
                    exe,
                    "run",
                    "--config",
                    cfg,
                    "--provider",
                    "fixture",
                    "--output",
                    mode,
                    "查一下 sync.txt，同步超时是多少？",
                ],
                check=False,
                cwd=root,
                timeout=30,
                capture_output=True,
                text=True,
                encoding="utf8",
                env=dict(
                    os.environ, KAZI_STATE_DIR=str(root / "state"), NO_PROXY="127.0.0.1"
                ),
            )
        finally:
            server.shutdown()
        assert proc.returncode == 0, proc.stderr
        assert len(server.requests) == 2, server.requests
        sent = json.dumps(server.requests[1], ensure_ascii=False)
        assert "timeout = 15" in sent and A not in sent and B not in sent, sent
        if mode == "json":
            report = json.loads(proc.stdout)
            assert report["answer"] == ANSWER, report
            summaries = "".join(
                e["text"] for e in report["events"] if e["kind"] == "summary_delta"
            )
            assert summaries == (A + B if public else ""), report
        else:
            assert ANSWER in proc.stdout, proc.stdout
            assert all(s not in proc.stdout + proc.stderr for s in (A, B))
        print(mode, "declared" if public else "undeclared", "ok")


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve()
    for output, declared in (("text", True), ("json", True), ("json", False)):
        verify(binary, output, declared)
