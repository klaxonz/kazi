# kazi 架构与原理

> 这份文档回答一个的问题:**一个 AI Agent 到底是什么,它是怎么跑起来的**。
> kazi 的全部实现都为了把答案讲清楚,不用任何 agent 框架——
> 你读完本文 + 对照源码,应该能自己写一个。

## 1. Agent 的本质:一个循环

LLM 本身只会"输入文本 → 输出文本",它不能真正"执行"任何事。
Agent 的全部魔法来自一个朴素的循环:

```text
用户任务
   ↓
┌────────────────────────────────────────────┐
│  ① 把「历史 + 工具清单」发给模型              │
│  ② 模型回复: 纯文本?→ 结束,返回答案          │
│     工具调用?→ ③                            │
│  ③ 每个 tool_call: 本地执行 → 结果回填历史     │
│  ④ 回到 ① (模型看到结果后决定下一步)           │
└────────────────────────────────────────────┘
```

核心循环实现在 `src/agent/task.rs` 的 `Agent::run_task` 中。

- **termination**: 轮数上限 (`agent.max_rounds`,默认 30),防止模型无限循环调工具
- **失败自纠**: 工具报错不中断循环,把错误文本以 `is_error` 标记回传,模型下一轮自己改参数重试
- **上下文膨胀**: 每轮追加消息会无限膨胀,见 §6 的裁剪

## 2. 多协议:为什么 Provider 要抽象

三种"模型服务"对"工具调用"的表述完全不同。kazi 内部用一套统一类型
(`src/llm/types.rs`),每个 provider 负责自己的双向翻译:

### OpenAI 兼容协议 (`/chat/completions`)

```json
{
  "messages": [
    {"role": "system", "content": "..."},
    {"role": "user", "content": "..."},
    {"role": "assistant", "content": null,
     "tool_calls": [{"id": "call_x", "type": "function",
                     "function": {"name": "read_file",
                                  "arguments": "{\"path\":\"a.txt\"}"}}]},
    {"role": "tool", "tool_call_id": "call_x", "content": "1: hello"}
  ],
  "tools": [{"type": "function", "function": {"name": "...", "parameters": {...}}}]
}
```

注意坑:**arguments 是 JSON 字符串,不是对象**——模型经常写错,解析失败时
kazi 保留原始字符串,让工具报错驱动模型重试。

### Anthropic 协议 (`/v1/messages`)

```json
{
  "system": "...",                      ← 顶层参数,不是消息!
  "messages": [
    {"role": "user", "content": [{"type": "text", "text": "..."}]},
    {"role": "assistant", "content": [
       {"type": "text", "text": "checking"},
       {"type": "tool_use", "id": "tu1", "name": "read_file", "input": {"path": "a.txt"}}
    ]},
    {"role": "user", "content": [      ← tool_result 必须在 user 消息里!
       {"type": "tool_result", "tool_use_id": "tu1",
        "content": [{"type": "text", "text": "1: hello"}], "is_error": false}
    ]}
  ],
  "tools": [{"name": "...", "input_schema": {...}}],
  "max_tokens": 4096                    ← 必填!
}
```

三个协议级差异是 `src/llm/anthropic.rs` `wire()` 的复杂度来源:

1. system 提升为顶层参数
2. 工具调用是 assistant 消息的 content block (tool_use)
3. 工具结果必须合进**一条 user 消息**——kazi 的历史是逐工具追加一条 Tool 消息,
   转 wire 时要把连续的 Tool 消息**分组合并** (否则 422 报错)
4. 严格的 user/assistant 交替——恢复的会话若以 assistant 开头,补一个 stub user

往返正确性由测试锁定:`anthropic.rs` 中的 wire 单测断言了以上每一种形态。

### 模型发现与选择器

`Provider` trait 上还有一个带默认实现的 `list_models()`(默认返回空):
OpenAI 兼容走 `GET {base}/models`,Anthropic 走 `GET {base}/v1/models`,
Ollama 复用前者;`RetryProvider` 直接转发。`/provider`、`/model` 和首次引导
都不再要求手输名字,而是从候选列表里选。

候选由 `llm::merge_catalog()` 合并三处来源并去重(优先级 config > 实时 > 内置):

1. `config.toml` 里该 provider 的 `models = [...]`(用户显式列出)
2. 端点实时返回的模型 id
3. `llm::default_models(kind)` 的内置回退清单

TUI 先通过 `console::model_choices_static()` 打开列表，再由 `console::all_model_choices()`
并发获取各提供商的目录。`Picker` 用完整模型标识保留当前选择。目录只提供候选名。
`model_switch.rs` 记录当前进程中每个模型最近的请求或测试结果。用户在模型列表按 `F9` 时，
`Agent::probe_provider` 只发送 `ping`，测试不占用任务历史。迟到的测试结果不能覆盖
更新的请求结果。`agent.fallback` 指定优先候选，`Enter` 只切换模型，`F8` 展示失败任务和目标模型。按 `y` 确认后再次核对选择器和任务编号才重发。`Ctrl+R` 打开会话浏览器。

`F6` 和 `F7` 分别预览启动默认模型与备用模型的配置变更，按 `y` 保存，`Esc` 取消。`config/model_settings.rs`
对当前配置或所选 profile 做局部 TOML 编辑，保留注释，再用同目录临时文件替换。
最近使用的六个模型按配置路径保存在本机数据目录，健康状态只在本次运行中有效。

`RetryProvider` 按 `Provider::describe()` 在进程内共享最多 64 条故障记录。
同一目标连续两次耗尽可重试请求后，冷却时间从 5 秒起步，后续失败依次延长到
10、20、40、60 秒。冷却期间请求在本地返回带等待时间的 503，成功后清零。

只有明确打开 `agent.auto_fallback` 才允许向备用模型发送原请求。常规重试结束后，
首轮尚无流事件、未执行工具且未取消时，连接错误、限流、冷却或 HTTP 404、408、429、5xx
可触发一次切换。备用模型沿用历史、取消标志和任务检查点，重新计算预算与校准。
`ModelFallback` 同步更新终端和统计归属。后续轮次或已输出的请求不会重放。

`delegate` 只允许指定目标 `model`，不接受推理档位、温度或输出长度覆盖。父模型只能选当前模型、`agent.delegate_model`
或 `agent.delegate_models` 中明确列出的模型。子任务使用独立历史与权限单元，
工具执行期间通过 Tokio 任务局部通道上报开始、完成、用量和费用。
流式工具名到达后，`PreparingAgents` 只传递准备中的数量，完整参数通过校验后才能调度。`SubAgentStarted`、`SubAgentProgress` 和 `SubAgentDone` 以父工具调用 ID 关联。每个子任务独立报告重试等待、工具进度和轮次。`F4` 和 `/agents` 展示最近一次委派任务的实时列表。主任务结束后可按 `r` 重试失败的只读子任务，先从历史核对原调用和失败结果，再校验模型授权。新调用使用独立 ID，沿用正常的审批、钩子、取消和用量统计路径，直接返回报告。
`RoundDone` 保留主模型用量，`Agent::usage()` 与 `Agent::cost_usd()` 合并子任务。
`/usage models` 按完整模型标识汇总成功率、首字延迟、速度、Token 和已知费用。

## 3. 流式输出

`src/agent/output.rs` 根据停止原因决定续写、重建工具批次或结束任务。文本达到输出上限时，后续请求关闭工具，附加临时续写指令，答案合并到同一条历史。损坏的工具批次在钩子、审批和调度前整批丢弃。每次连续恢复最多追加三轮，仍受任务总轮数与费用限制。超限保留已有文本并返回失败。所有步骤均被标为完成时，最后一项等答案完整返回才在计划面板中完成。

`/effort` 读取当前提供商模型目录中的原生档位。没有列出档位时不作推断。`default` 表示省略参数，原生 `none` 会原样传递。`/output` 独立设置每次响应的输出上限。两者以提供商和完整模型 ID 为键，写入当前配置文件。任务内容、并发委派、重试和续写均不改变这些设置。同模型子任务复用父请求配置，其他模型按各自完整标识查找。

两个协议都用 SSE,但格式不同 (`src/llm/sse.rs` 是共用的 ~80 行解码器,含义注释齐全):

- **OpenAI**: 每个数据块是一个 `chunk`,内容在 `choices[0].delta.content`;
  工具调用是**增量碎片**——`delta.tool_calls[].function.arguments` 按序号分片拼接,
  结束标记 `data: [DONE]`
- **Anthropic**: 带名字的事件 (`event: content_block_delta`),
  文本增量 `{delta:{type:"text_delta", text}}`,
  工具参数增量 `{delta:{type:"input_json_delta", partial_json}}` 按 block index 累积

Provider trait 只要求 `complete_stream(req, tx)`——内部发 `StreamEvent::TextDelta`,
结束时一次性返回完整 `LlmResponse` (含重组好的 tool_calls)。
核心循环把 delta 转发给 UI (`AgentEvent`),拿到完整响应后走工具执行。

## 4. 工具系统

`src/tools/mod.rs`:

```rust
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn description(&self) -> &str;
    fn parameters(&self) -> Value;   // 手写 JSON Schema,一个可见处
    async fn run(&self, args: &Value, ctx: &ToolCtx) -> Result<String, ToolError>;
}
```

约定:

- 工具返回 `String` 永远是给模型看的文本;错误 `Err(ToolError)` 会被标记 `is_error`
- **错误是数据不是异常**: 不知情就中断的 agent 永远学不会自纠
- schema 手写不代码生成——一个工具的自契约只在一个地方

全部注册在 `tools/builtin()`,与模型可见的 catalog 同源:
`list_dir` / `glob` (按 `*`/`?`/`**` 找文件) / `read_file` (行号分页+二进制拒绝) /
`apply_patch` (唯一性 find-replace) / `write_file` / `run_command` (§5) /
`fetch_url` (§8),外加由 MCP 服务器注入的工具 (§9)。

## 5. run_command 的安全模型

模型会请求执行真正的 shell 命令——这是最小权限设计的重点:

```text
命令请求 (如 "cargo test")
  ├─ 命中 allowlist 且无 shell 分隔符 (; & | < > ` 换行 → 自动放行)
  ├─ 否则终端确认 y/N (kazi chat) 或拒绝 (headless 未加 --yolo)
  └─ 拒绝的信息也回传模型:「不要重试,换一种方法」
```

执行细节: Windows 走 `cmd /C`,Unix 走 `sh -c`;超时强杀 (`tools.command_timeout_secs`),
stdout/stderr 各截断一半输出预算,非零退出码 → `is_error=true` (模型会感知失败)。

`--yolo` 是唯一跳过确认的途径,写进了 README 的风险提示——**默认拒绝是底线**。

## 6. 上下文管理

Token 计数用**字符估算** (4 chars ≈ 1 token + 每条消息 32 overhead):
决策精度足够,零依赖 (`src/agent/context.rs`)。每轮拿 wire 返回的真实
prompt tokens 与估算核对,维护一个比例系数 (`token_calib`,夹在 0.25–4.0,
小于 2048 token 的轮不参与);预算条、auto-compact 阈值与 `/context` 的
「估算/实测」都用校准后的数字 (`src/agent/compaction.rs` 的 `observe_prompt_tokens`)。

预算优先级:`[models."<model>"] context_tokens` > `agent.max_context_tokens`
> 内置 60k 默认(`context_budget`)——200k 窗口的模型不再被默认值砍掉记忆。

裁剪策略:超过预算丢**整轮对话** (user + 它的所有 assistant/tool 往返),
而不是丢单条消息——因为 Anthropic 拒绝「tool_result 没有对应 tool_use
父消息」的历史,单条裁剪会制造幽灵。最新一轮永不丢弃。

`/compact` 在超预算时尝试摘要，`/compact force` 主动压缩可摘要的旧轮次。
收到有效摘要后才替换历史。`/context` 同时列出预算来源、剩余量、估算与实测、
校准、固定轮、最近裁剪和摘要来源。压缩失败时报告保留范围。轮次从 1 开始，
`/pin` 仍使用当前保留消息中从 0 开始的下标。切换会话时重置本次报告的统计。

## 7. 会话持久化

`/find` 与 `Ctrl+R` 共用会话浏览器。后台读取会话，在内存中缓存匹配行号，按可视窗口绘制。
默认按字面量搜索，`/find --regex <pattern>` 和 `kazi sessions --find <pattern> --regex`
按行匹配，忽略大小写。模式最多 4096 字节，NFA 限制为 2 MiB。收藏使用同名 `.favorite` 文件。
列表恢复与删除只使用选中项的完整 ID。`--resume` 和 `/resume` 都优先精确匹配 ID 或用户指定的标题，其次接受唯一前缀。

`kazi sessions --reindex` 在会话目录生成可删除的 `search-v1.index`。其中包括元数据和用户、助手正文。
工具输出与附件字节不进入索引。目录仍是会话清单的来源，大小或修改时间变化的记录从源文件读取。
保存和删除仅重算或移除相应记录，仍需反序列化并原子替换整份索引。浏览器复用记录中的
正文，按选中项生成并缓存预览。索引缺失、损坏或版本不兼容时回到扫描。损坏和未知版本
即使显式执行 `--reindex` 也会保留，移开旧文件后可重新生成。

`sessions/<id>.json` 的文件名是稳定 ID。`/rename` 只改标题，自动标题取自首个问题。
`--continue` 和最近列表都按项目内未归档会话的活动时间排序。保存时间记在 `saved_at`，
最后查看时间单独存入 `<id>.viewed`。查看、改名和无改动退出都不改变活动时间。

跨项目打开前显示两边的目录，可回原目录、在当前目录复制聊天、只读预览或取消。
切换前先从目标项目重建指令、工具上下文和文件访问范围，再核对会话。切换时清除会话审批，
自动批准降为 Edit。`/branch` 和列表分支都先选择起点再确认名称。选中历史问题时只复制此前的
完整轮次，问题放入新草稿。`<id>.branch` 记录来源与分支点。分支不还原文件，不复制待执行队列。

任务记录存放在 `<id>.state/tasks.json`，可选的持久化队列和草稿存放在同目录的 `queue.json`。
会话、分支关系和两份状态文件都是本地明文。写入时持有跨进程锁，先检查打开时的聊天快照、
任务与队列版本，再按需替换状态文件和聊天。单文件替换是原子的，后续写入报错时尝试回滚。
冲突时保留内存内容，可用 `/saveas` 保存本地副本，或通过 `/reload` 确认重新加载磁盘内容。
无法识别的状态文件保留在磁盘上。恢复时队列暂停。

`/task` 按会话任务号查看，`/diff task` 按检查点编号查看，`/export task` 只新建文件。
每个任务共享 256 KiB 差异文本额度，单文件读取上限 4 MiB。`/undo` 默认限于当前会话，
`/undo --all` 才包含其他会话。`/rewind` 按问题定位，通过会话、消息边界、任务和检查点
核对文件范围。匹配失败时仍可只回退对话。确认时重新检查预览，截断前创建独立聊天分支，
文件写入前在 `checkpoints/recovery` 保存现场。多文件恢复可能部分完成，`/undo restore`
可预览并恢复本会话最近一次文件回退前的内容。

## 8. fetch_url 的网络边界

- 只允许 https;localhost/回环/私网 IP (RFC1918/5737/6598…) 一律拒绝 (基础 SSRF 防护)
- 1 MiB 字节上限 + 30 秒墙钟上限,双保险读流
- HTML 粗蜕壳成文本 (剥 script/style + 标签),模型消费的是文字不是浏览器
- `attach=true` 允许按签名识别 PNG、JPEG、GIF、WebP 和 PDF。图片或 PDF 的声明类型与签名冲突时返回错误。
  附件通过 `ToolOutcome.attachments` 进入工具消息，事件和预览只显示类型与大小。
  OpenAI 兼容编码先写完全部并行工具结果，再用带调用编号的多模态消息发送附件。
  Anthropic 编码将 `image` 或 `document` 块放进对应的 `tool_result`。
  `vision = false` 阻止附件进入请求。上下文估算暂按每张图片 1024、每份 PDF 4096 个 token 预留，实际用量取决于模型与文件。

## 9. 并行工具与 MCP(stdio + Streamable HTTP)

每轮先按调用顺序发送 `ToolStart`，串行进行项目钩子和审批。`RoundLedger` 跟踪每项调用，
拒绝、取消和正常完成都只发一次 `ToolEnd`。已暂存的写操作等审阅完成后才报告最终结果。
四组流独立限制并发。调用实际获得名额时发送 `ToolRunning`，最终按请求顺序回填模型历史。
只读子任务独享历史和权限，不能操作父任务的后台作业，也不能再委派。子任务完整报告进入父任务历史，界面预览仍有大小限制。

| 类别 | 上限 | 范围 |
|---|---:|---|
| 已知只读调用 | `agent.max_parallel_tools`，默认 4 | 每轮 |
| 只读委派 | `agent.max_parallel_agents`，默认 4 | 每轮，每个子任务各自限制只读工具并发 |
| 写入、前台命令、可写委派、普通 MCP 工具等 | 1 | 每轮，按调用顺序启动 |
| 后台命令启动 | 2 | 每轮 |
| 存活的后台作业 | 8 | 每会话，超时但未退出的进程仍占名额 |

取消时区分未启动与执行中断，停止会话作业并清理待答审批。切换会话或模型、退出时也停止作业。
前台命令、检查和钩子共用进程树清理逻辑。Windows 使用 `taskkill /T`，Unix 使用独立进程组。

`McpLifecycle` 统一管理 stdio 与 Streamable HTTP。`/mcp` 显示每台服务器的连接、就绪、
降级或失败状态及最近错误。`/mcp refresh [name]` 刷新能力，`/mcp reconnect [name]`
重新握手。不同服务器最多四台并发，同一台串行。工具、资源、提示模板并行列举，工具目录
成功后才替换连接和目录。失败保留已有连接。TUI 按修订号接收更新，在任务空闲时安装，
在途调用持有原连接直至返回。

- stdio 子进程按行传递 JSON-RPC，后台读取器按请求 ID 分发结果，处理 ping 和列表变化通知。
  EOF 会释放等待者，最后一个连接引用释放时结束子进程。
- HTTP 每次请求使用 POST，响应支持 JSON 或 SSE。后续请求带回 `Mcp-Session-Id`。
  `Authorization` 的值来自配置指定的环境变量。仅消费响应流中的列表变化通知，空闲时可用
  `/mcp refresh` 主动同步。没有单独的 GET 推送流。

回环测试覆盖握手、列表、乱序调用、超时、SSE 通知和更新期间的在途结果。

## 10. 添加一个新工具 (30 行以内)

```rust
// src/tools/weather.rs
pub struct GetWeather;

#[async_trait]
impl Tool for GetWeather {
    fn name(&self) -> &'static str { "get_weather" }
    fn description(&self) -> &str { "Get current weather for a city" }
    fn parameters(&self) -> Value {
        json!({"type": "object",
               "properties": {"city": {"type": "string"}},
               "required": ["city"]})
    }
    async fn run(&self, args: &Value, _ctx: &ToolCtx) -> Result<String, ToolError> {
        let city = super::arg_str(args, "city")?;
        Ok(format!("{city}: 22C cloudy"))  // 接真 API 时替换
    }
}

// 注册: ToolRegistry::builtin() 里加一行
//      .register(Arc::new(weather::GetWeather))
```

schema 会自动进入下一轮请求;模型调用它时循环零改动。

## 11. TUI:结构化转录 + 渲染管线

- `Transcript` 保存结构化条目、Markdown 原文、工具结果、diff 和任务收据。
  `ReadingPosition` 记录首个可见条目与行偏移。渲染器只测量窗口需要的条目，未测量的
  高度用于估算滚动范围。`LineCache` 最多缓存 48 个条目，按可见行记录点击目标。
  纯配色变化保留高度，宽度、字形或详情密度变化按需重排。流式输出单独绘制。
- **markdown.rs** 把标题、列表、引用、表格、代码块和内联样式变成带样式的行;
  换行在这里完成(而不是交给 `Paragraph`),因为滚动位置要按真实屏幕行计算。
  宽字符按显示宽度处理,未知语法原样保留。
- **highlight.rs** 是逐行 tokenizer(关键字/字符串/注释/数字/函数/JSON key,
  含跨行块注释),零依赖。
- [ui 组件库](../src/agent/tui/ui/mod.rs) 负责终端格子布局、分隔线、进度、选择器、菜单、快捷键、点击区域和补丁对照。视觉角色和首页字标由产品与原型共享。
  [theme.rs](../src/agent/tui/theme.rs) 为五个主题分配颜色，支持 `KAZI_ASCII`。主题、预览、侧栏和铃声的选择可写回配置。
- [overlay.rs](../src/agent/tui/overlay.rs) 分派独立页面、停靠式过滤器和确认面板。完整页面不重绘遮挡的对话。列表只把可见行范围和行距交给事件循环。键盘与鼠标共用选择状态，审批还会校验请求编号。
- **编辑器**(`tui.rs::Input`)自己维护按「编辑段」合并的 undo/redo、按词移动、
  软换行与点击命中(`caret_at_visual` 与 `visual_rows` 共用 `wrap_ranges`,保证
  点击位置和实际绘制的行一致);命令只写了一半时在光标后画暗色 ghost 补全。
- 转录搜索命中后跳转的 Entry 会用选中色高亮一帧(下一次按键清除);`/usage`
  的会话累计 token 由 `finish_task_usage` 在每个任务结束时并入总量。
- 每次绘制时，`hit_owner` 记录屏幕行对应的 Entry 下标。左键打开工具结果或任务详情，
  右键复制该条。`composer_hits` 记录当前帧可点击的提示、侧栏条目和会话信息。
  点击快捷键提示与按键共用事件处理逻辑。弹窗和审批面板打开时，底层操作暂停。

### 自适应布局与交互

- `Screen::draw` 先划分导航、工作区和编辑区。空会话时 `welcome.rs` 在正文顶部展示字标及同项目的最近记录或示例，与对话页共用底部编辑区。加载会话目录在后台进行，只采纳当前请求的结果。点击最近记录会在浏览器选中它，由用户确认恢复。
- `composer.rs` 将目录和会话放在页头。权限、模型、推理档位、上下文和当前操作在草稿下方。正文最多六行，宽度不足时按完整字段收起次要信息。
- 顶栏、正文及输入框占满终端宽度。顶栏和快捷键分别使用首行和末行。窗口至少 116×15 且有实际内容时，右侧默认分配 30 至 36 列。侧栏与正文底部对齐，滚动条位于两栏之间，状态行和输入框在下方占满可用宽度。单栏滚动条使用末列的空格，滑块以整字下划线标记占满行尾的文字。`Ctrl+B` 和 `/sidebar [on|off]` 控制侧栏。
- [计划与作业](../src/agent/tui/overlay/work.rs) 使用同一个列表组件。作业按编号保留选中项，只读取选中作业的输出。打开全文后使用固定内容，返回时恢复刷新。
- [补丁对照](../src/agent/tui/ui/comparison.rs) 先匹配同一修改区域的逻辑行，再将换行片段映射到可视行。查找、跳转与复制使用原始文本。待审阅补丁和全文阅读器共用该逻辑。
- `/` 打开命令建议。按 `Enter` 补全缩写，完整命令再按 `Enter` 执行。`Ctrl+K`
  搜索内置与项目命令。`F1` 和 `/help` 分别打开快捷键与命令说明，`Tab` 切换页面。
- 审批面板占用输入区，长命令可滚动查看。审批到达时若用户正在输入，草稿继续接收
  按键，按 `Tab` 后才切换到审批选项。
- `failure.rs` 从任务错误中提取原因和可用操作。`TaskStatus::Failed` 将错误与任务
  绑定，完整诊断留在任务详情里。渲染时记录操作行和每个按钮的列范围，滚动后只给
  当前可见的操作注册鼠标事件。后续任务开始时，前一条错误收成单行。
- `Screen` 记录本轮是否已经输出文本或启动工具。部分完成的任务先打开详情供用户判断
  是否重跑。失败时后续队列暂停。`RetryProvider` 用任务内的 `watch` 通道报告退避
  截止时间，输入框上沿随时钟刷新。重试状态独立于回复流和 CLI 事件。

- 设置成功直接更新界面。复制等短反馈在三秒后过期。上翻时记录首个可见条目和偏移，重排与新增输出分别计数。
- `/queue` 打开时暂停出队。默认在内存中保留草稿和等待项。`/queue persist on` 后，草稿变动
  等待 350 毫秒再保存，取出任务时先保存运行状态。重启时运行项标为中断并放回队首，恢复后
  队列暂停。失败、检查失败、取消也会保留队首并暂停。模型、档位、权限或目录变化需按 `t`
  明确更新目标。`/queue next` 只执行一项。等待项启动时才进入共享输入历史。
- `/status`、`/context`、`/usage`、`/usage models`、`/cost` 和计划全文共用可滚动的报告阅读器。

布局和色板详见[终端界面设计](tui/DESIGN.md)。[渲染快照](tui/README.md)覆盖
23 个场景和 6 种终端尺寸（60×20 至 160×44）。设置 `KAZI_TUI_SNAPSHOT=1` 后
运行 `cargo test tui_snapshots` 可重新生成，普通测试不会写入快照。

### 事件里的工具信息

为了画出卡片,`AgentEvent` 从「名字 + 一行预览」扩展为:

```rust
ToolStart { id, name, summary }                 // summary = tools::call_summary()
ToolEnd   { id, name, is_error, preview,
            output,      // 完整输出(封顶 32k),供展开查看
            diff,        // write_file/apply_patch 的 unified diff
            elapsed_ms }
```

`id` 是 wire 上的 call id——并行工具因此不会串卡。**diff 在引擎里生成**:
执行前按 `tools::edited_path(call)` 读旧内容,成功后读新内容,交给
`src/diff.rs`(去公共前后缀 + LCS,失败退化为整块替换)输出带 `@@` 的 hunk。
TUI 只负责上色;`kazi run --output json` 也顺带得到全部信息。

## 12. 0.19 的三处结构性改动

这一版没有新增协议,但改了三件事的**所有权**,值得单独说明。

### 12.1 权限单元:clone 不等于共享

`ToolCtx` 是 `Clone`,但里面的 `permission` 是 `Arc<AtomicU8>`。0.18 之前,
`delegate` 克隆上下文后直接把副本设为只读——因为共享同一个原子量,**父会话也被
静默切成只读**。修法是 `ToolCtx::derive(mode)`:`/delegate`、子代理这类
"另一个作用域"必须走它,副本拿到新的权限单元;其余字段仍共享(审批器、检查点、
待办本来就应该共享)。回归测试 `derived_ctx_does_not_touch_the_parent_permission`
锁死这条。

### 12.2 审批的身份:队列,而不是最后一个

审批请求 `ApprovalAsk` 带 `id` / `task` / `origin`(主任务或 `[sub-agent]`)。
TUI 端从"一个槽位"改成 `VecDeque`:先到的先答,弹窗上写清是哪条任务、哪个来源、
还有几条在等。任务结束时,仍然挂着的审批统一 `Deny("task already finished")`,
不会留下一个没人回答的 oneshot。

### 12.3 审阅模式:写工具只"登记",引擎统一落盘

`review` 权限下,`write_file` / `apply_patch` 不碰磁盘:它们把
`StagedChange { path, before, after }` 放进 `ctx.staged`(`Staging`,同一路径后写覆盖
前写,后续 patch 基于**已登记的内容**而不是旧盘面),然后返回 "staged"。

一轮工具结束后,引擎(`run_task`)取走整批:

```text
staging.take() → Reviewer::review_current(cwd, changes)
                   ├─ TUI 逐文件取舍，检测到外部修改时显示刷新后的差异
                   └─ 默认委托已有的 review 实现，AutoReviewer 接受全部
→ apply_reviewed() 整批预检，逐文件复核，接受的文件先 checkpoint 再写
→ 每个 staged call 的工具结果被改写成「reviewed + written」或「NOT written: 原因」
```

冲突时 `Enter` 无效，`r` 重读、`o` 明确覆盖选中项、`Esc` 放弃。不可读、二进制、超限或
经过符号链接的路径拒写。整批预检失败时不会写入任何文件。随后逐个写入，无法保证跨文件
事务或阻止外部程序在最后一次检查之后同时写入。拒绝的路径以 `is_error` 回传。
提交后才计算 `wrote`,所以 `feedback_command` 不会为一次被拒绝的改动白跑一遍。

### 12.4 成本与缓存:数字必须可核对

- `ProviderSettings.tuning` 分别保存推理档位和输出上限。CLI 不设置温度。OpenAI 兼容协议发送显式选择的 `reasoning_effort` 和 `max_tokens`。Anthropic 通过 `output_config.effort` 传递档位，必填的 `max_tokens` 在未指定时沿用 4096。
- `Usage` 带 `cache_read_tokens` / `cache_write_tokens` / `prompt_total_tokens`
  (Anthropic = input+cache_read+cache_write;OpenAI = `prompt_tokens`),命中率
  由此在两条 wire 上都精确;`RoundDone` 事件带 `latency_ms` 与首 token 延迟,
  页脚与 `/usage` 显示 tok/s 与缓存率。Anthropic 的 `cache_control` 打在**稳定的
  system 块**和**工具目录的最后一项**上,压缩摘要单独成块、不进缓存前缀,所以一次
  `/compact` 不会让整段前缀失效。
- 429 的 `Retry-After` 头被解析(纯秒数,封顶两分钟)并由 retry 优先采用
  (`LlmError::RateLimited { retry_after_ms }`),否则才走指数退避。
- 价格来自用户配置的 `[usage.prices]`;没配置就只显示 token。`/cost`、页脚、
  `kazi run` 和 `--output json` 用同一份数字,`agent.max_usd_per_task` 在轮与轮
  之间中断(`AgentError::BudgetExceeded`,历史保留)。

### 12.5 后台作业:所有权在会话,不在某一轮

`run_command { background: true }` 把进程交给会话级的 `JobTable`(存在 `ToolCtx` 里,
随 clone 共享),立刻返回 job id。表里每个 `Job` 有:

- 一个 256 KiB 的输出环形缓冲(stdout/stderr 两个 drain task 写同一个缓冲);
- 一个 `try_wait` 轮询的 waiter(所以 `kill` 能拿同一把锁,而不是把 `Child` 移走);
- 状态机 `Running / Exited(code) / Killed / Failed`。

关键取舍:

1. **jobs 跟着会话走**。provider/model 重建会 clone `ToolCtx`,表还是同一张;
   只有最后一个引用消失(进程退出)时 `Drop` 才 kill 剩下的子进程 —— 不留孤儿
   server。
2. **Windows 的进程树**。`cmd /C server` 的子进程不属于 shell 的句柄,只 kill
   shell 会留下占着端口的 server;所以 `job_kill` 在 Windows 上再补一发
   `taskkill /PID <pid> /T /F`。测试里用单进程的 `powershell Start-Sleep` 而不是
   `ping`,正是为了不把「孙进程还活着」误判成测试慢。
3. **超时不杀,只报告**。`tools.command_timeout_secs` 对后台作业只是「跑太久了」
   的提示(模型会收到 `job_kill` 的建议),因为它的语义是前台调用的墙钟上限。

### 12.6 MCP 的可选能力

MCP 把 `resources` 和 `prompts` 标成可选能力,所以 `McpSession` 的这四个方法有**默认实现**:
返回「这个 server 不提供 resources」而不是空列表。好处是——一个只暴露 tools 的 server
(a) 不会被当成坏 server,(b) 模型不会把「空」误读成「确实没有资源」。两个 transport
(stdio JSON-RPC 与 Streamable HTTP)各自实现了真实的 `resources/list|read` 与
`prompts/list|get`;聚合层 `McpRegistry` 按配置昵称寻址,于是只有**两个**新工具
(`mcp_resources` / `mcp_prompts`)而不是每个 server 各两个。

## 13. 为什么不用框架

现有的 agent 框架 (LangChain/rig/Swarm…) 提供的是**包装**,购买的是接入速度,
付出的代价是:层数深了以后,你不知道一次 422 是哪里产生的、流式碎片在哪里被拼坏、
 tool 结果为什么没进历史。kazi 证明这些"平台能力"其实只有 ~3k 行——
协议翻译 (§2)、SSE 解析 (§3)、循环 (§1)、安全门控 (§5)、上下文 (§6)。

当框架的抽象挡住你的时候,读 kazi 的对应部分,然后自己抄/改都不用付学费。
