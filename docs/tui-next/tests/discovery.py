"""Issue #15. Isolated Windows ConPTY model discovery with two loopback gateways.

Build kazi, then run uv run --python 3.12 --with pywinpty --with pyte python
-B docs/tui-next/tests/discovery.py [Discovery.test_independent_providers].
"""

import json
import os
import tempfile
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Event, Thread

from terminal import BINARY, ENTER, ESC, Chat, write_config

F1, F5, ALL = ESC + "OP", ESC + "[15~", ESC + "[15;2~"
MODELS, CLEAR, DOWN = "\x14", "\x15", ESC + "[B"
ACTIVE = "atlas"
KEY = "local-fixture-key-0731"
ENV = "KAZI_TEST_GATEWAY_KEY"


class Reply:
    def __init__(self, status, body, hold):
        self.status = status
        self.body = body
        self.release = Event()
        self.started = Event()
        self.done = Event()
        if not hold:
            self.release.set()


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        srv = self.server
        reply = srv.reply
        srv.gets.append((self.path, self.headers.get("Authorization")))
        reply.started.set()
        try:
            if not reply.release.wait(15):
                return
            data = json.dumps(srv.pages.get(self.path, reply.body)).encode()
            self.send_response(reply.status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        except OSError:
            # Expected for late replies after a timeout or a provider change.
            pass
        finally:
            reply.done.set()

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.posts.append(body)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        choice = {
            "index": 0,
            "delta": {"role": "assistant", "content": "MODEL-UNCHANGED"},
            "finish_reason": "stop",
        }
        self.wfile.write(
            (
                "data: " + json.dumps({"choices": [choice]}) + "\n\ndata: [DONE]\n\n"
            ).encode()
        )


class Gateway(ThreadingHTTPServer):
    def __init__(self):
        super().__init__(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server_port}/v1"
        self.pages = {}
        self.gets = []
        self.posts = []
        self.replies = []
        self.serve(ACTIVE, "beta")
        Thread(
            target=self.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True
        ).start()

    def serve(self, *models, status=200, body=None, hold=False):
        if body is None:
            body = {"data": [{"id": m} if isinstance(m, str) else m for m in models]}
        self.reply = Reply(status, body, hold)
        self.replies.append(self.reply)
        return self.reply

    def stop(self):
        for reply in self.replies:
            reply.release.set()
        self.shutdown()
        self.server_close()


def model(window, limit, *efforts):
    return {
        "id": ACTIVE,
        "context_window": window,
        "max_output_tokens": limit,
        "reasoning_levels": efforts,
        "supports_tools": True,
        "supports_vision": False,
    }


class Discovery(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="kazi-models-")
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name)
        self.config = self.home / "config.toml"
        self.fast, self.slow = Gateway(), Gateway()
        self.slow.serve("orbit", "moon")
        self.addCleanup(self.fast.stop)
        self.addCleanup(self.slow.stop)

    def configure(
        self, *, gateway=None, manual=(), both=False, auth=False, override=None
    ):
        provider = {
            "type": "openai",
            "model": ACTIVE,
            "base_url": (gateway or self.fast).url,
        }
        if manual:
            provider["models"] = list(manual)
        if auth:
            provider["api_key_env"] = ENV
        else:
            provider["no_auth"] = True
        write_config(self.home, "fast", provider)
        with self.config.open("a", encoding="utf8") as cfg:
            if both:
                cfg.write(
                    f'\n[providers.slow]\ntype = "openai"\nmodel = "orbit"\nbase_url = "{self.slow.url}"\nno_auth = true\n'
                )
            if override:
                cfg.write(f'\n[models."{ACTIVE}"]\ncontext_tokens = {override}\n')

    def start(self, key=KEY, width=120, height=32):
        if not self.config.exists():
            self.configure()
        chat = self.chat = Chat(
            self.home,
            "catalog",
            binary=os.getenv("KAZI_TEST_EXE", BINARY),
            width=width,
            height=height,
            extra={"NO_PROXY": "127.0.0.1", ENV: key},
        )
        self.addCleanup(chat.close)
        chat.wait(ACTIVE)
        return chat

    def counts(self, fast, slow=0):
        self.assertEqual(len(self.fast.gets), fast, self.fast.gets)
        self.assertEqual(len(self.slow.gets), slow, self.slow.gets)
        for path, _ in self.fast.gets + self.slow.gets:
            self.assertEqual(path, "/v1/models")

    def selected(self, label):
        return lambda frame: any(
            "❯" in row and label in row for row in frame.splitlines()
        )

    def test_independent_providers(self):
        self.configure(both=True)
        fast = self.fast.serve(ACTIVE, "only-fast", hold=True)
        slow = self.slow.serve("orbit", "late-slow", hold=True)
        chat = self.start()
        self.assertTrue(fast.started.wait(2))
        self.assertTrue(slow.started.wait(2))
        chat.step("/model" + ENTER, "fast/atlas", "slow/orbit", "Refreshing")
        fast.release.set()
        chat.wait("fast/only-fast", "Live", "Refreshing", timeout=2)
        self.assertFalse(slow.done.is_set())
        chat.step("slow", "slow/orbit", "Refreshing")
        chat.wait("timeout", "slow/orbit", missing=["late-slow"], timeout=8)
        slow.release.set()
        self.assertTrue(slow.done.wait(2))
        chat.step(CLEAR, "fast/only-fast", missing=["late-slow"])
        self.counts(1, 1)

    def test_manual_refresh(self):
        self.configure(both=True)
        chat = self.start()
        chat.step(MODELS, "fast/beta", "slow/moon")
        for _ in range(3):
            chat.step(ESC, ACTIVE, missing=["Models"])
            chat.step(MODELS, "fast/beta", "slow/moon")
        self.counts(1, 1)
        chat.step(F1, "F5 refresh", "Shift+F5 all")
        chat.step(F1, "fast/beta")
        chat.step("slow/moon", "slow/moon", predicate=self.selected("slow/moon"))
        blocked = self.slow.serve("orbit", "moon", "lunar", hold=True)
        chat.step(F5 * 4, "Refreshing", "slow/moon")
        chat.step(ESC, ACTIVE, missing=["Models"])
        chat.step(MODELS, "slow/moon", "Refreshing")
        self.counts(1, 2)
        blocked.release.set()
        chat.wait("slow/lunar")
        self.fast.serve(ACTIVE, "beta", "gamma")
        self.slow.serve("orbit", "moon", "full")
        chat.step(ALL, "fast/gamma", "slow/full", missing=["slow/lunar"])
        self.counts(2, 3)
        chat.step(ESC, ACTIVE)
        chat.step(F5, "Tasks", missing=["Models"])
        self.counts(2, 3)

    def test_focus(self):
        self.fast.serve(ACTIVE, "match-one", "match-two", "match-three")
        chat = self.start()
        chat.step(MODELS, "match-three")
        reply = self.fast.serve(
            ACTIVE, "match-zero", "match-three", "match-two", "new-id", hold=True
        )
        chat.step(F5, "Refreshing")
        chat.step(
            "match-" + DOWN, "Find match-", predicate=self.selected("fast/match-two")
        )
        reply.release.set()
        chat.wait(
            "Find match-",
            "match-zero",
            missing=["match-one", "Refreshing"],
            predicate=self.selected("fast/match-two"),
        )
        chat.step(ENTER, "match-two", missing=["Models"])
        chat.step("run" + ENTER, "MODEL-UNCHANGED")
        self.assertEqual([m["model"] for m in self.fast.posts], ["match-two"])
        self.counts(2)

    def test_scroll_anchor(self):
        ids = [f"entry-{i:02}" for i in range(50)]
        self.fast.serve(ACTIVE, *ids)
        chat = self.start(height=22)
        chat.step(MODELS, "entry-00")
        pending = self.fast.serve(ACTIVE, *ids[8:], hold=True)
        chat.step(F5, "Refreshing")
        before = chat.step(
            "entry-" + DOWN * 25,
            "Find entry-",
            predicate=self.selected("fast/entry-25"),
        )
        pending.release.set()
        after = chat.wait(
            "Find entry-",
            "Live",
            missing=["Refreshing"],
            predicate=self.selected("fast/entry-25"),
        )

        def selected_row(rows):
            return next(
                i for i, row in enumerate(rows) if "❯" in row and "entry-25" in row
            )

        self.assertEqual(selected_row(before), selected_row(after))
        self.counts(2)

    def test_active_dynamic_removed(self):
        self.configure(manual=["manual-model"])
        self.fast.serve("dynamic-a", "beta", ACTIVE)
        chat = self.start()
        chat.step(MODELS, "fast/dynamic-a")
        chat.step("dynamic-a" + ENTER, "dynamic-a", missing=["Models"])
        chat.step(MODELS, "fast/dynamic-a")
        self.fast.serve("beta", "gamma", ACTIVE)
        chat.step(F5, "Current model not listed", "fast/dynamic-a")
        chat.step("gamma", "fast/gamma", "Current model not listed")
        chat.step(ESC, "dynamic-a", missing=["Models"])
        chat.step("check retained selection" + ENTER, "MODEL-UNCHANGED")
        self.assertEqual([m["model"] for m in self.fast.posts], ["dynamic-a"])
        _, cache = self.cache()
        self.assertCountEqual(
            [row["id"] for row in cache["rows"]], ["beta", "gamma", ACTIVE]
        )
        self.counts(2)

    def test_timeout_with_cache(self):
        chat = self.start()
        chat.step(MODELS, "fast/beta")
        pending = self.fast.serve(ACTIVE, "late", hold=True)
        chat.step(F5, "Refreshing", "fast/beta")
        chat.wait("Stale", "timeout", "fast/beta", missing=["fast/late"], timeout=8)
        pending.release.set()
        self.assertTrue(pending.done.wait(2))
        fresh = self.fast.serve(ACTIVE, "recovered")
        chat.step(
            F5,
            "Live",
            "fast/recovered",
            missing=["fast/late", "fast/beta", "Stale"],
            predicate=lambda _: fresh.done.is_set(),
        )
        self.counts(3)

    def test_replace(self):
        self.configure(manual=["manual"])
        self.fast.serve(ACTIVE, "vendor/alpha", "vendor/beta")
        chat = self.start()
        before = self.config.read_bytes()
        rows = chat.step(MODELS, "fast/vendor/alpha", "fast/manual", "Live")
        self.assertTrue(any("fast/manual" in r and "Config" in r for r in rows), rows)
        self.fast.serve("vendor/beta", "vendor/gamma")
        chat.step(
            F5,
            "Current model not listed",
            "fast/vendor/gamma",
            "fast/vendor/beta",
            "fast/manual",
            missing=["fast/vendor/alpha"],
        )
        chat.step("vendor", "Current model not listed", "fast/vendor/beta")
        chat.step(ESC, ACTIVE, missing=["Models"])
        chat.step("verify model" + ENTER, "MODEL-UNCHANGED")
        self.assertEqual([m["model"] for m in self.fast.posts], [ACTIVE])
        self.assertEqual(before, self.config.read_bytes())
        self.counts(2)

    def test_failure_preserves_cache(self):
        chat = self.start()
        chat.step(MODELS, "fast/beta")
        cases = [
            (401, {"error": {"message": "not authorized"}}, "auth"),
            (200, {"data": "oops"}, "invalid"),
            (200, {"data": [{"id": "incomplete"}], "has_more": True}, "incomplete"),
        ]
        for i, (status, body, reason) in enumerate(cases, 2):
            response = self.fast.serve(status=status, body=body)
            chat.step(
                F5,
                "Stale",
                "fast/beta",
                reason,
                missing=["Current model not listed", "fast/incomplete"],
                predicate=lambda _, reply=response: reply.done.is_set(),
            )
            self.counts(i)
        self.fast.serve()
        chat.step(
            F5,
            "Live",
            "empty",
            "Current model not listed",
            missing=["fast/beta", "Stale"],
        )
        self.counts(5)

    def test_no_cache(self):
        self.configure(manual=["manual-only"])
        self.fast.serve(status=401, body={"error": {"message": KEY}})
        chat = self.start()
        chat.step(
            MODELS, "fast/manual-only", "Failed", "auth", "check key", missing=[KEY]
        )
        chat.step("manual", "fast/manual-only")
        chat.step(ENTER, "manual-only", missing=["Models"])
        self.counts(1)

    def test_capabilities(self):
        self.fast.serve(model(124000, 20000, "low", "high"))
        chat = self.start()
        chat.step(MODELS, "Live", "fast/atlas")
        chat.step(ESC, ACTIVE)
        chat.step("/context" + ENTER, "124000")
        chat.step(ESC, ACTIVE)
        chat.step("/output" + ENTER, "Model maximum 20000")
        chat.step(ESC, ACTIVE)
        self.counts(1)
        chat.step(MODELS, "fast/atlas")
        response = self.fast.serve(model(176000, 35000, "medium", "xhigh"), hold=True)
        chat.step(F5, "Refreshing")
        response.release.set()
        chat.wait("Live", missing=["Refreshing"])
        chat.step(ESC, ACTIVE)
        chat.step("/context" + ENTER, "176000", missing=["124000"])
        chat.step(ESC, ACTIVE)
        chat.step("/effort" + ENTER, "xhigh", "medium", missing=[" low"])
        chat.step(ESC, ACTIVE)
        chat.step("/output" + ENTER, "Model maximum 35000", missing=["20000"])
        self.counts(2)

    def cache(self):
        [path] = (self.home / "state/models-v1").glob("*.json")
        return path, json.loads(path.read_text(encoding="utf8"))

    def test_restart(self):
        self.configure(auth=True)
        complete = model(124000, 15000, "low", "high")
        complete["max_input_tokens"] = 115000
        self.fast.serve(complete, "vendor/offline")
        chat = self.start()
        chat.step(MODELS, "fast/vendor/offline")
        chat.step(ESC, ACTIVE)
        chat.close()
        self.counts(1)
        self.assertEqual(self.fast.gets[0][1], "Bearer " + KEY)
        path, cache = self.cache()
        self.assertNotIn(KEY, path.read_text(encoding="utf8"))
        self.assertNotIn("Authorization", path.read_text(encoding="utf8"))
        rows = {m["id"]: m for m in cache["rows"]}
        self.assertEqual(rows[ACTIVE]["max_output_tokens"], 15000)
        self.assertEqual(rows[ACTIVE]["max_input_tokens"], 115000)
        self.assertEqual(rows[ACTIVE]["context_tokens"], 124000)
        self.assertEqual(rows[ACTIVE]["levels"], ["low", "high"])
        self.assertIs(rows[ACTIVE]["tools"], True)
        self.assertIs(rows[ACTIVE]["vision"], False)
        self.assertIsNone(rows["vendor/offline"].get("tools"))
        # Keep a spy listener to detect even failed offline probes.
        blocked = self.fast.serve(status=503, body={"error": "offline"})
        cache["saved_at"] = int(time.time()) - 7100
        path.write_text(json.dumps(cache), encoding="utf8")
        chat = self.start()
        chat.step(MODELS + "offline", "Cached", "ago", "fast/vendor/offline")
        chat.step(ESC, ACTIVE)
        chat.step("/output" + ENTER, "Model maximum 15000")
        self.assertFalse(blocked.started.is_set())
        self.counts(1)

    def test_expired(self):
        chat = self.start()
        chat.step(MODELS, "fast/beta")
        chat.close()
        path, cache = self.cache()
        cache["saved_at"] = int(time.time()) - 7300
        path.write_text(json.dumps(cache), encoding="utf8")
        pending = self.fast.serve(ACTIVE, "gamma", hold=True)
        chat = self.start()
        self.assertTrue(pending.started.wait(2))
        chat.step(MODELS, "Refreshing", "fast/beta", "ago")
        pending.release.set()
        chat.wait("fast/gamma", "Live", missing=["fast/beta"])
        self.counts(2)

    def test_retry_window(self):
        chat = self.start()
        chat.step(MODELS, "fast/beta")
        self.fast.serve(status=401, body={"error": {"message": KEY}})
        chat.step(F5, "Stale", "auth", "fast/beta")
        chat.close()
        path, cache = self.cache()
        self.assertNotIn(KEY, path.read_text(encoding="utf8"))
        self.assertGreaterEqual(cache["failed_at"], cache["saved_at"])
        self.fast.serve(ACTIVE, "new")
        chat = self.start()
        chat.step(MODELS, "Stale", "fast/beta")
        self.counts(2)
        chat.close()
        cache["failed_at"] = int(time.time()) - 75
        cache["saved_at"] = cache["failed_at"] - 10
        path.write_text(json.dumps(cache), encoding="utf8")
        chat = self.start()
        chat.step(MODELS, "fast/new", "Live", missing=["Stale", "fast/beta"])
        self.counts(3)

    def test_account(self):
        self.configure(auth=True)
        chat = self.start()
        chat.step(MODELS, "fast/beta")
        chat.close()
        pending = self.fast.serve(ACTIVE, "other-id", hold=True)
        chat = self.start(KEY + "-other")
        chat.step(MODELS, "Refreshing", missing=["fast/beta"])
        pending.release.set()
        chat.wait("fast/other-id", missing=["fast/beta"])
        self.counts(2)
        self.assertEqual(
            [header for _, header in self.fast.gets],
            ["Bearer " + KEY, "Bearer " + KEY + "-other"],
        )
        chat.close()
        self.fast.serve(status=401, body={"error": KEY})
        self.start().step(MODELS, "fast/beta", "Cached", missing=["fast/other-id"])
        self.counts(2)
        for path in (self.home / "state/models-v1").glob("*"):
            self.assertNotIn(KEY, path.name)
            self.assertNotIn(KEY.encode(), path.read_bytes())

    def test_endpoint_change_while_open(self):
        self.configure()
        late = self.fast.serve(ACTIVE, "obsolete", hold=True)
        chat = self.start()
        chat.step(MODELS, "Refreshing", "fast/atlas")
        self.assertTrue(late.started.wait(2))
        chat.step(ESC, ACTIVE)
        self.slow.serve(ACTIVE, "replacement")
        self.configure(gateway=self.slow, manual=["manual-new"])
        chat.step(MODELS, "fast/replacement", "fast/manual-new")
        late.release.set()
        self.assertTrue(late.done.wait(2))
        chat.wait("fast/replacement", missing=["obsolete"])
        chat.step(ESC, ACTIVE)
        chat.step(MODELS, "fast/replacement", missing=["obsolete"])
        self.counts(1, 1)

    def test_override(self):
        self.configure(override=82000)
        self.fast.serve(model(124000, 15000, "low", "high"))
        chat = self.start()
        chat.step(MODELS, "Live")
        self.fast.serve(model(98000, 11000, "high", "max"))
        chat.step(
            F5,
            "Live",
            predicate=lambda _: len(self.fast.gets) == 2,
            missing=["Refreshing"],
        )
        chat.step(ESC, ACTIVE)
        chat.step(
            "/context" + ENTER,
            "/ 82000 tokens",
            f'models."{ACTIVE}".context_tokens',
            "Window        98000 tokens",
            missing=["/ 98000 tokens", "124000"],
        )
        chat.step(ESC, ACTIVE)
        chat.step("/output" + ENTER, "Model maximum 11000")
        self.counts(2)

    def test_large_catalog(self):
        manual = [f"pinned-{i}" for i in range(5)]
        self.configure(manual=manual)
        ids = [f"group/item-{i:03}" for i in range(281)] + ["one/shared", "two/shared"]
        self.fast.serve(*ids, "one/shared", "two/shared")
        chat = self.start()
        chat.step(MODELS, "289 models", "Current model not listed")
        chat.step("shared", "fast/one/shared", "fast/two/shared")
        chat.step(CLEAR + "pinned-4", "Config", "fast/pinned-4")
        chat.step(CLEAR + "item-280", "Live", "fast/group/item-280")
        self.counts(1)
        _, cache = self.cache()
        self.assertCountEqual([row["id"] for row in cache["rows"]], ids)

    def test_pagination(self):
        self.fast.serve(
            body={
                "data": [{"id": ACTIVE}, {"id": "alpha"}],
                "has_more": True,
                "last_id": "alpha",
            }
        )
        self.fast.pages["/v1/models?after=alpha"] = {
            "data": [{"id": "beta"}],
            "has_more": False,
        }
        chat = self.start()
        chat.step(MODELS, "fast/alpha", "fast/beta", "Live")
        self.assertEqual(
            [path for path, _ in self.fast.gets],
            ["/v1/models", "/v1/models?after=alpha"],
        )
        self.fast.pages["/v1/models?after=alpha"] = {"data": [], "has_more": True}
        chat.step(F5, "Stale", "fast/beta", "incomplete")
        self.assertEqual(len(self.fast.gets), 4)


if __name__ == "__main__":
    unittest.main(verbosity=2)
