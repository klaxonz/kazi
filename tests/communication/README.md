# 回答与进度对照

[原始系统提示](before.txt)取自 `e7af4a8`。新版仅替换最后一条沟通规则，使用[当前文本](../../src/agent/communication.md)。Rust 测试 `communication_replay_only_changes_the_reporting_rules` 核对组装顺序及项目指令。Kazi 不裁剪模型回答。

本次通过本地兼容网关请求 `remote-magpie/auto/deepseek-v4.1-flash-free`。每组使用相同的项目指令、消息、既有工具调用和结果，固定 temperature 0、top_p 1、非流式、tool_choice none。每份 JSON 保存请求条件和两次完整公开回复。提示调试期间复用首次有效的基线回复，最终九项使用同一版规则。自动路由的底层版本和采样确定性无法独立验证。

| 回放 | 复核结果 |
| --- | --- |
| [简单问题](fact.json) | 两次都只答 30 秒。 |
| [连续追问](follow_up.json) | 回答已有配置值，用一处行号定位。 |
| [常规读取](routine.json) | 新版不再抄写配置行。对照[同屏工具与回答](screens.txt)。 |
| [进度受阻](progress.json) | 区分配置 30 秒与运行时 15 秒，指出访问日志被拒绝。旧回答将 15 秒误解成检查命令超时。新版对阻塞仍有重复说明。 |
| [已验证](verified.json) | 区分两个测试通过和运行值确认。仍提到了无关的重试配置。 |
| [检查失败](failed.json) | 写入成功但检查返回 1，保留 expected 30, got 15。 |
| [未执行](skipped.json) | 拒绝运行验证后，未声称运行时生效。 |
| [结果未知](unknown.json) | 给出已完成的检查与断线证据，未把缺少退出状态算作通过。 |
| [详细说明](detailed.json) | 保留四行检查输出、取舍、尚未覆盖的情形及风险。 |

这些是固定历史之后的回答样本。不能由此推断模型在自主执行时一定不发冗余进度，或所有回复都会变短。整屏对照使用同一个终端版本，分别重放两份回答，文件读取和搜索在临时目录执行。界面中的 deepseek-chat 是回放配置名。

## 复核

在仓库根目录运行。前两条命令离线核对存档和回放，第三条向指定兼容服务发送合成输入并写入新目录。需要鉴权时可用 KAZI_REPLAY_KEY。

```sh
python tests/communication.py
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/replies.py --compare
python tests/communication.py --url http://127.0.0.1:8000/v1 --model MODEL --out target/new-comparison
```
