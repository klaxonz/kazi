"""A private Windows ConPTY for the production chat executable."""

import json
import os
import subprocess
import time
from pathlib import Path

import pyte
from winpty import PTY, Backend

ROOT = Path(__file__).resolve().parents[3]
BINARY = ROOT / "target/debug/kazi.exe"
ESC, ENTER = "\x1b", "\r"


class Chat:
    def __init__(self, home, topic, binary=BINARY, width=120, height=34, extra=None):
        self.home = Path(home)
        self.project = self.home / "kazi"
        self.project.mkdir(exist_ok=True)
        state = self.home / "state"
        state.mkdir(exist_ok=True)
        if not (self.project / ".git").exists():
            subprocess.run(
                ["git", "init", "--quiet", "-b", "main"], cwd=self.project, check=True
            )
        env = {k: v for k, v in os.environ.items() if not k.startswith("KAZI_")}
        env.update(
            KAZI_CONFIG=str(self.home / "config.toml"), KAZI_STATE_DIR=str(state)
        )
        env.update(extra or {})
        self.pty = PTY(width, height, backend=Backend.ConPTY)
        self.screen = pyte.Screen(width, height)
        self.stream = pyte.Stream(self.screen)
        if not self.pty.spawn(
            str(binary),
            cmdline="chat " + topic,
            cwd=str(self.project),
            env="\0".join(f"{k}={v}" for k, v in env.items()) + "\0\0",
        ):
            raise RuntimeError("ConPTY failed to start Kazi")

    def rows(self):
        while not self.pty.iseof() and (chunk := self.pty.read(False)):
            self.stream.feed(chunk)
        return [
            "".join(
                self.screen.buffer[y][x].data for x in range(self.screen.columns)
            ).rstrip()
            for y in range(self.screen.lines)
        ]

    def write(self, keys):
        if keys:
            self.pty.write(keys)

    def wait(self, *present, missing=(), timeout=6, predicate=None):
        end = time.monotonic() + timeout
        stable = 0
        while time.monotonic() < end:
            time.sleep(0.04)
            rows = self.rows()
            frame = "\n".join(rows)
            if (
                all(v in frame for v in present)
                and not any(v in frame for v in missing)
                and (not predicate or predicate(frame))
            ):
                stable += 1
                if stable >= 3:
                    return rows
            else:
                stable = 0
            if not self.pty.isalive():
                break
        raise AssertionError(f"Waiting for {present}, absent {missing}.\n{frame}")

    def step(self, keys, *expected, **kwargs):
        self.write(keys)
        return self.wait(*expected, **kwargs)

    def click(self, label, *expected, **kwargs):
        """Send a terminal left click, resolving the label to display cells."""
        rows = self.rows()
        # Search from the editor up. Home examples can also contain "Review".
        y = max(i for i, row in enumerate(rows) if label in row)
        offset = rows[y].index(label)
        used = 0
        for x in range(self.screen.columns):
            value = self.screen.buffer[y][x].data
            if value and used == offset:
                # SGR mouse coordinates are one-based, even for a wide glyph.
                pos = f"{x + 1};{y + 1}"
                return self.step(f"\x1b[<0;{pos}M\x1b[<0;{pos}m", *expected, **kwargs)
            used += len(value)
        raise AssertionError(f"Could not locate {label!r} on {rows[y]!r}")

    def resize(self, width, height):
        self.screen.resize(lines=height, columns=width)
        self.pty.set_size(width, height)

    def close(self):
        for key in ["\x03", "\x03", "\x03"]:
            if not self.pty.isalive():
                break
            self.write(key)
            for _ in range(35):
                if not self.pty.isalive():
                    break
                self.rows()
                time.sleep(0.04)
        assert not self.pty.isalive(), "Chat did not restore the terminal"
        assert self.pty.get_exitstatus() == 0, self.pty.get_exitstatus()


def write_config(home, name, provider, mode="review"):
    root = Path(home)
    values = {
        k: v
        for k, v in provider.items()
        if k in ["type", "model", "base_url", "api_key_env", "models", "no_auth"]
        and v is not None
    }
    fields = "\n".join(f"{k} = {json.dumps(v)}" for k, v in values.items())
    project = root / "kazi"
    project.mkdir(exist_ok=True)
    (root / "config.toml").write_text(
        f"""provider = "{name}"
[agent]
instructions = false
max_rounds = 5
permission_mode = "{mode}"
[tools]
sandbox_root = {json.dumps(str(project))}
allow_commands = []
[providers.{name}]
{fields}
""",
        encoding="utf8",
    )
