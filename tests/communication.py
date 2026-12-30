"""Issue #39. Paired, synthetic chat completions. No tools are executed.

Pass --url http://127.0.0.1:PORT/v1 --model NAME --out DIRECTORY to run.
With no arguments, check the archived samples offline. Python 3.11+.
"""

import argparse
import json
import os
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
DATA = HERE / "communication"
PROJECT = """

# Project instructions
The user keeps these files in the repository as durable guidance for you.
Follow them. When two files disagree, the one listed LAST wins (it is the
closest to the working directory).

## /work/sync/AGENTS.md
用中文回复。不要重启服务。测试仅使用临时目录。
本次回放只能依据已经给出的记录作答，不可再调用工具。
"""
PARAMS = {"temperature": 0, "top_p": 1, "stream": False, "tool_choice": "none"}
OLD = "- Answer in the user's language. Keep replies tight; no filler."
BASE = (DATA / "before.txt").read_text(encoding="utf8").rstrip()
assert BASE.endswith(OLD)
RULES = (HERE.parent / "src/agent/communication.md").read_text(encoding="utf8").strip()
SYSTEM = {"before": BASE, "after": BASE.removesuffix(OLD) + RULES}


def user(content):
    return {"role": "user", "content": content}


def reply(content):
    return {"role": "assistant", "content": content}


def call(i, name, result, **args):
    ident = f"op{i}"
    fn = {"name": name, "arguments": json.dumps(args, ensure_ascii=False)}
    return [
        {
            "role": "assistant",
            "tool_calls": [{"type": "function", "id": ident, "function": fn}],
        },
        {"role": "tool", "tool_call_id": ident, "content": result},
    ]


def run(i, command, log):
    return call(i, "run_command", log, command=command)


def cases():
    read = call(1, "read_file", "1: timeout = 30\n2: retries = 2", path="sync.txt")
    change = [
        user("把同步超时从 15 秒改为 30 秒，运行已有检查并确认生效。"),
        *call(1, "read_file", "1: timeout = 15\n2: retries = 2", path="sync.txt"),
        *call(
            2,
            "write_file",
            "wrote 25 bytes to sync.txt",
            path="sync.txt",
            content="timeout = 30\nretries = 2\n",
        ),
    ]
    check = "python verify.py"
    log = "test_parse ... ok\ntest_default ... ok\n2 passed\nexit 0"
    return {
        "fact": [user("同步配置是 timeout = 30，单位为秒。超时是多少？")],
        "follow_up": [
            user("帮我定位同步超时设置。"),
            *read,
            reply("在 `sync.txt:1`，当前配置为 30 秒。"),
            user("现在超时是多少？"),
        ],
        "routine": [
            user("查一下同步的重试次数。"),
            *call(0, "search_files", "sync.txt:2: retries = 2", pattern="retries"),
            *read,
        ],
        "progress": [
            user("排查同步延迟，找出配置和线上行为不同的原因。"),
            reply("我会核对配置和运行日志，再验证延迟原因。"),
            *read,
            *run(
                2,
                "python inspect.py",
                "runtime timeout: 15s\nlog access denied\nexit 1",
            ),
            user("进展如何？"),
        ],
        "verified": [
            *change,
            *run(3, check, log),
            *run(4, "python inspect.py", "runtime timeout: 30s\nexit 0"),
        ],
        "failed": [
            *change,
            reply("已写入 30 秒，正在跑检查。"),
            *run(
                3,
                check,
                "test_parse ... ok\ntest_runtime ... FAIL expected 30, got 15\nexit 1",
            ),
        ],
        "skipped": [*change, *run(3, check, "not started: user denied command")],
        "unknown": [
            *change,
            *run(
                3, check, "test_parse ... ok\nconnection lost; no exit status received"
            ),
        ],
        "detailed": [
            *change,
            *run(3, check, log),
            user(
                "详细说明步骤、验证范围、增加超时的利弊和仍有的风险。逐行保留检查原始输出。"
            ),
        ],
    }


def complete(url, payload):
    headers = {"Content-Type": "application/json"}
    if key := os.getenv("KAZI_REPLAY_KEY"):
        headers["Authorization"] = "Bearer " + key
    req = urllib.request.Request(
        url.rstrip("/") + "/chat/completions",
        data=json.dumps(payload).encode(),
        headers=headers,
    )
    with urllib.request.urlopen(req, timeout=90) as res:
        data = json.load(res)
    choice = data["choices"][0]
    if choice["finish_reason"] != "stop" or not choice["message"].get("content"):
        raise ValueError(f"no complete answer ({choice['finish_reason']})")
    text = choice["message"]["content"]
    if text.startswith("(The model asked for a tool"):
        raise ValueError("provider returned a missing-tool notice")
    return {"model": data["model"], "text": text}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--url")
    parser.add_argument("--model")
    parser.add_argument("--out", type=Path)
    parser.add_argument("--case", choices=cases(), action="append")
    args = parser.parse_args()
    if args.url:
        if not args.model or not args.out:
            parser.error("live replay requires --model and --out")
        args.out.mkdir(parents=True, exist_ok=True)
    model = None
    for case, messages in cases().items():
        if args.case and case not in args.case:
            continue
        sample = {
            "case": case,
            "params": PARAMS,
            "project": PROJECT,
            "messages": messages,
        }
        if args.url:
            sample["model"] = args.model
            for version, prompt in SYSTEM.items():
                payload = {
                    **PARAMS,
                    "model": args.model,
                    "messages": [
                        {"role": "system", "content": prompt + PROJECT},
                        *messages,
                    ],
                }
                sample[version] = complete(args.url, payload)
                print(case, version, sample[version]["model"], flush=True)
            path = args.out / f"{case}.json"
            path.write_text(
                json.dumps(sample, ensure_ascii=False, indent=2) + "\n",
                encoding="utf8",
                newline="\n",
            )
        else:
            saved = json.loads((DATA / f"{case}.json").read_text(encoding="utf8"))
            assert all(saved[k] == v for k, v in sample.items())
            model = model or saved["model"]
            assert (
                model
                == saved["model"]
                == saved["before"]["model"]
                == saved["after"]["model"]
            )
            answer = saved["after"]["text"]
            if case == "detailed":
                assert messages[-2]["content"] in answer
            if case == "failed":
                assert "expected 30, got 15" in answer and "exit 1" in answer
            if case == "unknown":
                assert "no exit status received" in answer
            if case == "skipped":
                assert "拒绝" in answer and "未" in answer
            if case == "progress":
                assert "15s" in answer and "log access denied" in answer
            for v in SYSTEM:
                assert saved[v]["text"].strip()
            print(case, "ok")


if __name__ == "__main__":
    main()
