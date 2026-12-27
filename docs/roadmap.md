# kazi 产品方向与路线图

> 0.19 至 0.28 已发布。**0.29.0 本地候选**已实现可审计协作工作流，见 [§13.7 交付差异](#137-实际交付与差异)和 [§13.8 性能实测](#138-性能实测)。
> 这份文档只回答一个问题:**每个版本还缺什么,先做哪个,为什么先做它**。
> 原则(§3)、0.19 的六个支柱(§5)与「明确不做」(§7)是本文的可执行部分;
> 版本口径遵循 [VERSIONING.md](VERSIONING.md)(pre-1.0:MINOR = 功能批)。
>
> **0.19 实际交付**(对照 §5):P0 三项(§5.1 权限单元 + 审批身份、§2.8 重定向防护)、
> 审阅模式(§5.2)、档位(§5.3)、成本/缓存(§5.4)、上下文(/pin + 三段 + 摘要 schema,
> §5.5)、工具面(`delete_file` / `move_file` / PDF 文本,§5.6)、会话检索(§5.7)。
> **0.20 实际交付**:§5.6 的图片附件(`@x.png` → user 消息的 image part,两条 wire 各自编码,
> `[providers.*] vision = false` 在请求前拒绝)。
> **0.21 实际交付**:§6 的背景作业(`run_command background=true`、`job_output`/`job_kill`、
> `/jobs`、页脚计数、Windows 进程树 kill)。
> **0.22 实际交付**:§6 的 MCP 补全(`mcp_resources` / `mcp_prompts` 两个只读工具、
> 两条 transport 都实现 `resources/*` 与 `prompts/*`、`/mcp` 概览)。
> §6 的其余项(`fetch_url` 直接返回附件、全文索引 + 正则 `/find`)仍未开工。
> **0.23 实际交付**:§6(0.21 主题)的**项目约定**(§5 里 `KAZI.md`/`AGENTS.md` 的发现、
> 预算、来源标注与 `/instructions`)与**自定义命令**(`.kazi/commands/*.md`、
> front-matter、`$ARGUMENTS`/`$1..$9`、进补全与 `/help`、`kazi run` 同步展开)。
> **0.24 实际交付**:0.21 主题的**技能**(§6：目录只放 name + description,正文由
> `use_skill` 按需加载,/skills 查看,32 KiB 上限、近者优先)。
> **0.25 实际交付**:0.21 主题的 **hook**(`[[hooks]]` 的 pre_tool 拒绝 / post_tool /
> post_task 报告,stdin JSON + 退出码,超时算失败,/hooks 查看)。
> **0.26 实际交付**:0.21 主题的 **profile**(`--profile` / `KAZI_PROFILE`,叠一层
> `profiles/<name>.toml`)与 **`kazi::prelude` 冻结**(公开 Agent / Provider / Tool /
> Approver / Reviewer / 消息类型 / 配置 + 技能与 hook 类型)。
> 0.21 主题至此全部落地。
> **0.27 实际交付**(2026-11-18):§11 0.27 批的自适应工作台(状态线三区、圆角输入卡、
> 树状工具行、压暗浮层、`>= 116` 列的 `◆ workspace` 边栏、浏览模式、`/init`、多任务
> `/undo`)。
> **0.28 实际交付**(2026-11-18):§11 0.28 批的**计划模式**(第五档 `plan`,写工具与
> 命令拒绝并回传「propose, don't edit」+ `todo_write` 指引,Shift+Tab 从 plan 一键落
> edit)、**`/rewind [n]`**(按会话回放磁盘检查点,并把 agent history 截回该任务开始处,
> 边界经 head-drop 折算,跨会话/跨进程的 epoch 自动跳过)与 **epoch 元数据**(meta.json:
> 任务文案、边界、时间、会话名、launch id;/undo 报告与 changeset 标题共用 task 编号)。
> **0.26 之后的账面**:0.19 的六个支柱、0.20 的外部接口、0.21 的可扩展工作台全部发布
> (0.19.0 → 0.26.0,共 10 个版本)。仅剩 §6 的两条尾巴**有意不做**,理由见 §9。

## 1. 现状:0.18 的 kazi 是什么

一句话:**一个能干活、看得清、但不完全听你的终端 agent**。

| 维度 | 现在有的 | 成熟度 |
|------|----------|--------|
| 引擎 | 单循环 + 工具并行(默认 4)+ 失败回传自纠 | 稳 |
| 协议 | OpenAI 兼容 / Anthropic / Ollama + SSE 自研解码 | 稳 |
| 工具 | 读/写/补丁/搜索/glob/命令/抓网页 + MCP + delegate + todo | 够用,边界清楚 |
| TUI | markdown、语法高亮、工具卡、diff、浮层、鼠标、主题 | 同行前列 |
| 上下文 | 4 字符≈1 token 估算 + 整轮裁剪 + /compact 摘要 | 可用,不诚实 |
| 会话 | 单文件 JSON,无索引,无全文检索 | 25 个以内还行 |
| 控制权 | 三档权限(只读/编辑/yolo)+ 审批 + 检查点 /undo | **有漏洞(§2)** |
| 接入 | MCP(stdio + HTTP)、本地 auth store、no_auth 网关 | 够 |
| 扩展 | **无**:没有项目约定文件、没有自定义命令、没有技能、没有 hook | **空白** |

## 2. 证据:最近的 bug 和空白点在哪

下列每一条都在代码里核对过,不是猜测。

### 2.1 P0 — 子代理会把父会话切成只读(已复现)

`delegate` 构造子代理时执行 `let mut ctx = self.base_ctx.clone()` 然后
`ctx.permission.set(ReadOnly)`(src/agent/mod.rs:245-251)。但
`ToolCtx.permission` 是一个 `Arc<AtomicU8>` 的句柄(src/tools/mod.rs:142-172),
clone 只复制句柄、共享同一个原子变量 —— 子代理一旦跑了只读子任务,
**父会话的权限模式也被改成只读**,而且 UI 上的 `screen.mode` 不会更新,
用户在头部看到的仍是 edit,下一次命令却整批被拒。

我用一个临时集成测试验证过(测试已删除):

```text
cloned_tool_ctx_shares_the_permission_cell ... FAILED
  left: ReadOnly   right: Edit
```

### 2.2 P0 — 审批没有身份:会被覆盖,也会被无声吞掉

TUI 只建了一个 `ask_tx/ask_rx`(src/agent/tui.rs:1966),`TuiApprover` 拿到的是它的
clone(:1972),/provider、/model 在后台重建 agent 时又用同一个 `ask_tx_rebuild`
(:2904)。事件循环收到任何一条 ask,就无条件塞进唯一的 `pending_approval`
(:3179-3188)。而弹窗只有一个槽位 `pending_approval: Option<..>`(:723)。
于是在「任务 A 正在等审批 + 后台切换 provider 时新 agent 又发一条 + 子代理再发一条」的
组合下:第二条 ask 直接覆盖第一条,第一条的 oneshot 被丢弃 → `decide()` 收到 Err
→ 静默 Deny(fail-closed,不会误批),但**屏幕上没有任何信息说明这条审批属于哪个任务、
哪个 agent**。用户看到的可能是子代理的命令,却以为在批准主任务;或者一条本该弹出的
审批被无声吞掉,模型只收到「被拒绝」而用户从未做过决定。两者都是安全模型里不该有的
模糊。

### 2.3 P1 — 「编辑模式」其实没有任何写入前确认

只有 `run_command` 有 `approval_summary`(src/tools/shell.rs:87-106)。
`write_file` / `apply_patch` 在 edit 模式下**直接落盘**,只有事后 /undo 兜底。
对「让它改 30 个文件」的场景,用户没有一次性看全、逐块取舍的机会。

### 2.4 P1 — 上下文是「砍+摘要」,但不告诉你砍了什么

估算值是「字符数/4」(src/agent/context.rs:49-53),裁剪按整轮丢弃,摘要是自由文本
(context.rs:156-162)。/context 只能给一个预算百分比。实际后果:长任务里模型
突然开始重复劳动,而用户无法判断是「它忘了」还是「它没用工具」。

### 2.5 P1 — 无法给模型调参

`AgentCfg` 只有轮数/上下文/并发/重试/权限/feedback(src/config.rs:94-108)。
没有 temperature、没有 max_tokens(Anthropic 的 4096 写死在 src/llm/anthropic.rs:172)、
没有 reasoning effort、没有超时。想「这次要它稳一点」只能换模型。

### 2.6 P1 — 提示缓存完全没用上

全仓 `cache_control` 命中 0 次。Anthropic 的 system + 工具 schema + 历史前缀
每轮都是全价;OpenAI 兼容端点的自动缓存也只靠运气(前缀必须逐字节稳定)。
长会话的 token 账单里,这一项通常占大头。

### 2.7 P2 — 工具面缺几块「日常必需」

- **删/移文件**:除 `run_command` 之外没有路径;模型只能 del/move,被审批挡(正确但慢)。
- **图片/PDF**:`fetch_url` 剥成纯文本并 1 MiB 封顶(src/tools/fetch.rs:16-18);
  拖入 `note.png` 的 @ 引用会被当二进制拒绝。截图类问题是当前最常见的「我帮不了」。
- **会话检索**:`list_summaries` 每次把目录里所有 JSON 全量解析(src/agent/session.rs:100),
  没有索引、没有跨会话搜索。
- **系统提示与并行矛盾**:提示词写「一次只调一个工具」(src/agent/mod.rs:286),
  引擎却支持并发 4(:370、:624)。并行能力被自己的提示词废掉了。

### 2.8 P1 — `fetch_url` 的私网防护可被一条 302 绕过(已核对)

`fetch_url` 只检查**首个 URL** 的 host(src/tools/fetch.rs:121-128),随后用 reqwest
的默认客户端发请求。reqwest 0.12 的默认重定向策略是 `Policy::limited(10)`
(已在本地 0.12.28 源码确认),而自定义 `Client::builder()` 里没有 `redirect(...)`。
所以 `https://attacker.example/302→http://169.254.169.254/latest/meta-data` 会被跟随,
私网判定完全不参与重定向链。SSRF 防护是 kazi 对外的少数安全承诺之一,这一条必须堵。

修法:`redirect(Policy::custom(...))`,每一跳重新跑 `is_private_host` + 协议检查,
超限直接报错(而不是静默截断)。测试用本地 `TcpListener` 伪造两跳(现有 MCP HTTP 测试
已有同类手写服务器可复用)。

### 2.9 P2 — 扩展面是空的

没有 KAZI.md / 项目约定、没有 .kazi/commands/、没有技能、没有 hook;MCP 只桥接
tools(不读写 resources/prompts)。命令表是静态常量 `COMMANDS`(src/agent/console.rs:827),
面板是写死的 `Overlay::Palette`(src/agent/tui/overlay.rs:154)。

## 3. 产品原则(带判据,不是口号)

1. **默认拒绝,且每一次放行都能溯源。**
   判据:任何能改磁盘或联网的动作,要么在白名单里透明通过,要么有一张能被指认的
   「这张卡对应这条命令」的审批;审批队列不允许模糊。
2. **界面永不等待 I/O。**
   判据:任何网络/模型/子进程操作都有 loading 态,且首帧立刻画出(0.16.0 的教训)。
3. **一个概念,一个入口。**
   判据:同一件事不允许同时存在「命令」「快捷键」「配置文件」三套不同语义;新增入口
   必须先删掉旧的(0.17 删 REPL 是正例)。
4. **错误是数据,不是异常。**
   判据:模型侧的失败必须回传可读原因,不得静默;UI 侧的失败必须给出下一步动作。
5. **诚实优于聪明。**
   判据:上下文、费用、缓存命中、被裁掉的内容,数字必须可核对;不允许「看起来省了」。
6. **扩展点必须能写成三个文件。**
   判据:给项目加一条自定义命令、一个技能、一条约定,各自不超过一个文件、不需要写 Rust。

## 4. 路线图总览

| 版本 | 主题 | 一句话 | 预估改动 |
|------|------|--------|----------|
| **0.19** | 你说了算的会话 | 先修审批/权限的正确性,再给用户三样控制权:写入审阅、模型档位、成本可见 | ~3.5k 行,6 个支柱 |
| 0.20 | 外部世界的接口 | 后台作业、MCP resources/prompts、图片与 PDF 输入、跨会话检索 | ~2.5k 行 |
| 0.21 | 可扩展的工作台 | 项目约定文件、自定义命令、技能、hook、profile;为 1.0 的库 API 定契约 | ~3k 行 |

顺序理由:0.19 全部是**正确性与信任**。审批答错问题、子代理偷改权限,这两个 bug 会让
后面所有「更强能力」变成风险放大器;写入审阅、档位、成本则是用户每天都会碰的三件事,
而且都能复用现有基础设施(diff 卡片、set_ui_setting 回写、Usage)。

## 5. 0.19 详细设计:你说了算的会话

### 5.0 先做正确性:三个 P0(不带新功能,单独可发布)

这一节的三件事都是既有承诺的修补,不引入新概念;按 VERSIONING 的口径它们本身只够
PATCH,但会和 0.19 的功能一起走 MINOR(见该文件「一次批次里既有修复又有功能」一行)。

| # | 问题 | 修法 | 验收 |
|---|------|------|------|
| 1 | 子代理写坏父会话权限(§2.1)| `ToolCtx::derive` 新开权限单元 | 集成测试:delegate 只读子任务后父会话仍可写 |
| 2 | 审批没有身份(§2.2)| ask 带 id/task/origin,弹窗排队而不是覆盖 | 并发两条 ask 时两条都能被逐一回答 |
| 3 | `fetch_url` 重定向绕过私网检查(§2.8)| 自定义 redirect 策略,每一跳复检 | 两跳测试:第二跳指向 127.0.0.1 必须失败 |

### 5.1 P0 审批与权限的正确性(先做,不带新功能)

**目标**:审批与它对应的那条命令永远一一对应;任何子作用域都不能改变父作用域的权限。

设计:

```rust
// 审批请求带身份,UI 不再靠 FIFO 猜
pub struct ApprovalAsk {
    pub id: u64,                 // 单调递增
    pub task: u64,               // 哪个任务发起的
    pub origin: AskOrigin,       // Main | SubAgent { label: String }
    pub tool: String,
    pub summary: String,
}

impl ToolCtx {
    /// 子上下文:换一个独立的权限单元,绝不借用父的原子变量
    pub fn derive(&self, mode: PermissionMode) -> ToolCtx {
        let mut c = self.clone();
        c.permission = Permission::new(mode); // 新 Arc,新原子量
        c
    }
}
```

- `SubAgentRunnerImpl::run_sub` 改用 `self.base_ctx.derive(ReadOnly)`(或 `derive(Edit)`),
  父会话的模式不再被写坏;子代理的审批在弹窗标题上标 `[sub-agent]`。
- 每个 agent 一个 `TuiApprover` 实例(provider 切换时随新 agent 新建),
  `ApprovalAsk` 带 `id` / `task` / `origin`;`PendingApproval` 由单槽改为 `VecDeque`,
  弹窗按 id 回答、按队列顺序显示(`审批 2/3 · 任务 #12 · [sub-agent]`),不再互相覆盖。
- 任务结束时把该任务留下的 ask 统一 `Deny("task already finished")`,而不是留下孤立的框;
  被拒绝的那一方拿到的是一条明确的工具错误,而不是无声的默认值。
- 弹窗同时显示当前命令的**影响范围**:涉及路径、是否含 `;` / `|` / `$(` 、是否会删除。
  已有的整串 `approval_key` 记忆(0.18)不变。
- 回归测试:`derive_does_not_touch_the_parent`、`queued_approvals_are_answered_by_id`、
  `subagent_approval_carries_the_origin`。

### 5.2 写入审阅:edit 模式从「先斩后奏」变成「先看后批」

**目标**:默认路径不变(写就写),但当模型一轮要动多个文件时,用户能一次看全、逐块取舍。

设计:

- 新增一档 `review`(在 `edit` 与 `read-only` 之间,四档循环):
  `write_file`/`apply_patch` 不落盘,先把「计划改动」(路径 + 统一 diff)交给引擎暂存;
  一轮结束时 TUI 弹出 **changeset 审阅**:整份 diff 可滚动,`a` 全部接受、
  `space` 切单个文件、`r` 拒绝该文件、`Enter` 提交。被拒绝的路径以 `is_error` 回传
  (`user rejected this change; keep the rest of the plan`),模型可以继续。
- 实现挂点:工具轮收口处(mod.rs 的 JoinSet 收尾)已经知道每个 call 的 `edited_path`
  与 diff,不需要新协议;审阅模式下的写工具只返回「pending」。
- /undo 语义细化:changeset 被接受后仍记一个检查点 epoch;被拒绝的路径不产生 epoch,
  这样「接受一半」也能整体回滚。
- 默认不开启(保持 0.18 手感),`/permission review` 或 `agent.permission_mode = "review"` 启用。
- 测试:`review_stages_instead_of_writing`、`partial_acceptance_leaves_other_files_untouched`、
  `rejected_file_reports_back_to_the_model`。

### 5.3 模型档位:一次按键换「快/准」

**目标**:调参不需要背配置,而且选择在重启后还在(照抄 [ui] theme 的回写路径)。

设计:

```toml
[agent]
preset = "balanced"            # fast | balanced | deep

[agent.presets.deep]
temperature = 0.2
max_tokens = 8192
reasoning_effort = "high"      # 支持的端点透传,不支持的忽略
```

- `AgentCfg` 增加 `preset` 与 `presets: BTreeMap<String, Preset>`;解析后并入
  `ProviderSettings`(请求级字段,不污染 provider 条目)。
- UI:`/effort [fast|balanced|deep]`,写回 `[agent] preset`(复用 `config::set_ui_setting`
  的行内回写,注释保留);头部在模型名旁挂一个 `· deep` 徽标;Tab 补全档位名。
- `max_tokens` 取代 anthropic.rs:172 的常量;OpenAI 侧同样显式发送。超长回答的截断
  要变成可识别事件(`FinishReason::Length` → `answer truncated by max_tokens`,并提示
  `/effort deep`)。
- 测试:`preset_reaches_the_wire`、`preset_is_written_back_without_losing_comments`。

### 5.4 成本与缓存:把「花了多少」变成可核对的数字

**目标**:每个任务结束后,用户知道这次花了多少钱、缓存省了多少;超预算会停。

设计:

- `Usage` 已带 in/out(src/llm/types.rs:146);增加 `cache_read`/`cache_write`(Anthropic
  的 `cache_creation_input_tokens` / `cache_read_input_tokens`,OpenAI 的
  `prompt_tokens_details.cached_tokens`)。
- **提示缓存**:
  - Anthropic:`cache_control: {type: "ephemeral"}` 打在 system 块、最后一个工具 schema
    块、以及历史末尾的「稳定前缀」上;保证 system 与工具目录**逐字节稳定**(现在
    `system_prompt` 里带 cwd,可接受;压缩摘要追加在末尾会破坏前缀 → 摘要改为插到
    消息流第一条 user 之前,而不是拼进 system)。
  - OpenAI 兼容:前缀稳定即可享受自动缓存,不额外发送字段。
- **价格表**(用户可覆盖,不内置会过期的价格):
  ```toml
  [usage.prices."commandcode/deepseek-v4-pro"]
  input = 0.28      # USD / 1M tokens
  output = 0.42
  cache_read = 0.028
  ```
  未配置价格的模型显示 token 数,**绝不猜钱**。
- UI:`/cost`(本次 / 本会话 / 按模型三行)、页脚在任务结束追加 `· $0.013`(仅在价格已知时),
  `kazi run --output json` 增加 `cost` 对象;`agent.max_usd_per_task` 触发时中断并保留历史。
- 测试:`cache_breakpoints_are_byte_stable`、`unknown_price_never_prints_money`、
  `budget_guard_stops_between_rounds`。

### 5.5 上下文诚实化

**目标**:模型忘事时,用户能看出是「被裁了」还是「它没记住」;裁剪不再随机砍掉关键约定。

设计:

- 裁剪从「从头砍」改为 **保留三段**:头部(项目约定 + 前几条任务的关键句)、
  最近的 N 轮、以及**被丢弃轮次的结构化摘要**(文件路径、决策、未完成项),
  中间才是可裁区。/context 画出三段占比,并标出「即将丢弃」的条目。
- 新增 `/pin [n]`(`Ctrl+P`):把某条消息标为不可裁;UI 在条目左侧画 `◆`。
  这解决「这句约束必须一直生效」的真实需求,比反复 `/compact force` 可靠。
- 摘要器提示词重写为固定 schema(files / decisions / open / next),失败时明确
  标注 lossy(已有行为,保留)。
- 顺带修正 src/agent/mod.rs:286 的「一次只调一个工具」:改成「无依赖的调用请**同一轮
  并列发出**」,与引擎的 4 路并发对齐,并给出反例(先 glob 再读)。
- 测试:`pinned_message_survives_trimming`、`summary_is_structured_and_labeled`、
  `parallel_instruction_matches_the_engine`。

### 5.6 工具面补齐(小而硬)

| 新增 | 说明 | 安全 |
|------|------|------|
| `delete_file` | 单文件删除,`dry_run` 返回将被删的路径 | 先快照到检查点,可 /undo;目录禁止(要求逐文件) |
| `move_file` | 改名/移动,跨目录受 sandbox 约束 | 目标已存在 → 除非 `overwrite`,否则报错回传 |
| 图片附件(`@img.png`) | 作为**消息附件**发给模型,不新增同名工具 —— 文本工具无法传图 | 只读、上限 5 MiB、png/jpg/webp/gif 白名单 |
| `fetch_url` 增强 | `Content-Type: application/pdf` → 抽取文本(零依赖:只支持文本型 PDF) | 仍拒绝内网;超限截断并注明 |

- 附件走 `Message`,这是 wire 层改动:`Message.parts: Vec<Part>`,其中
  `Part::Image { media_type, base64 }`;OpenAI 发 `image_url` data URL,Anthropic 发
  `{type:"image", source:{type:"base64", ...}}`,Ollama 走 OpenAI 形态。老会话 JSON 不含
  `parts` 时按纯文本读(向后兼容,不加 version 字段)。
- 不支持视觉的模型收到图片时,**不发请求就报错**:「当前模型不接受图片输入,已移除附件;
  可用 /model 换成支持视觉的模型」。绝不静默丢。
- 测试:`image_parts_roundtrip_both_wires`、`old_session_without_parts_still_loads`、
  `visionless_model_refuses_with_actionable_text`。

### 5.7 会话检索(把文件变成资料库)

- 写会话时同步维护 `<data-dir>/kazi/index.json`(name、mtime、消息数、cwd、首条任务、
  token 总量),浏览/列表 O(1);索引缺失或版本不符时回退到现在的全量扫描。
- `/find <text>` 跨会话搜索(只搜 user/assistant 文本,不搜工具输出),命中行显示
  `session · 时间 · 片段`,Enter 打开并跳到该条。`kazi sessions --find` 同一实现。
- 测试:`index_survives_a_corrupt_file`、`find_reports_session_and_offset`。

### 5.8 0.19 的界面收尾

- 头部:模型后加档位徽标;成本(已知时)与缓存命中率进 /status。
- 帮助浮层 `KEY_BINDINGS`(src/agent/tui/overlay.rs:22)与 `COMMANDS` 表同步新增项;
  `key_help_and_commands_stay_in_sync` 已锁定这个不变量,新增命令必须一起改。
- 新命令:`/effort`、`/cost`、`/pin`、`/find`;全部进 Tab 补全与 `works_while_busy` 白名单
  (后三个只读 UI,可在任务进行中执行)。

### 5.9 0.19 验收

```text
cargo fmt --check                                  零 diff
cargo clippy --all-targets -- -D warnings          零警告
cargo test                                         全绿(预计 249 → ~300)
cargo package --no-verify                          0 警告
手工:review 模式改 3 个文件 → 只批 2 个 → /undo 恢复被批的 2 个
手工:delegate 跑完只读子任务后,父会话仍能写文件(0.18 的回归)
手工:断网启动 → /model、/sessions、/cost 都不卡(原则 2)
```

## 6. 0.20 / 0.21 概要

### 0.20 外部世界的接口
- **后台作业**:`run_command { background: true }` → job id;`/jobs` 列表(运行中/退出码/
  输出尾部),`job_output` / `job_kill` 工具;TUI 一条常驻状态栏。解决「起个 dev server
  就把整个循环卡死」。
- **MCP 补全**:`resources/list` + `resources/read` 作为只读工具;`prompts/list` 作为
  `/mcp-prompt` 的来源;`tools/list_changed` 收到后热更新目录(现在是握手一次定终身)。
- **图片/PDF 的第二种来源**:`fetch_url` 直接返回附件而不只是文本。
- **跨会话检索**升级为全文索引(仍零依赖:按行分块 + 倒排落盘),/find 支持正则。

### 0.21 可扩展的工作台(也是 1.0 的 API 契约)
- **项目约定**:从 cwd 向上找 `KAZI.md` / `AGENTS.md`,再加 `~/.config/kazi/KAZI.md`;
  以「来源标注 + 分段」注入 system,`/instructions` 查看与就地编辑。
- **自定义命令**:`.kazi/commands/<name>.md`,front-matter 声明参数与描述,
  正文里 `$ARGUMENTS` / `$1` 模板;自动进入命令面板的第二段(内置 / 项目 / 技能)。
- **技能**:`.kazi/skills/<name>/SKILL.md`(描述 + 触发条件 + 步骤),`/skills` 列出,
  模型可通过 `use_skill` 工具按需加载正文 —— 与 DSH 的 skill 模型同构,用户换工具不用换写法。
- **hook**:`[[hooks]] event = "pre_tool" | "post_tool" | "post_task"`,命令 + 超时 + 失败策略;
  `pre_tool` 返回非零即拒绝(把审批策略交给项目)。
- **profile**:`--profile work` 叠一层 config,解决「家里 Ollama、公司网关」的切换。
- **库 API 冻结**:公开 `kazi::prelude`,明确 Agent / Provider / Tool / Approver 的兼容承诺,
  写进 docs/architecture.md 与 README。

## 7. 明确不做(以及为什么)

| 不做 | 理由 |
|------|------|
| 图形界面 / 常驻 daemon | 违背「一个二进制、终端里的工具」的定位;需要 GUI 就用别的产品 |
| 内置向量检索 / 嵌入模型 | 依赖重、离线不可控;结构化摘要 + 全文检索已覆盖绝大多数场景 |
| 自动生成并执行迁移脚本 | 不可审计;`run_command` 的审批是最后一道人类关卡 |
| 默认开启遥测 | 与「密钥只在本地」的承诺冲突;要统计就显式 `--telemetry` |
| 把 API key 写进 config.toml | 现有 auth store + env 的双通道已经够,且可被审计 |
| 为兼容保留 REPL / `--tui` 开关 | 0.17 已证明:砍干净比留影子模式便宜 |

## 8. 风险与开放问题

1. **review 模式会不会拖慢常用流?** 缓解:只在「一轮改动 ≥2 个文件」或显式开启时弹出,
   单文件小改仍直接落盘;`/permission` 一键切回 edit。
2. **缓存断点会不会让不支持字段的网关 400?** 缓解:仅对 `type = "anthropic"` 发送;
   OpenAI 兼容侧只做「前缀稳定」,不发新字段。
3. **价格表由谁维护?** 用户自己填,项目只提供 `[usage.prices]` 的样例与校验;
   绝不内置会过期的数字(§3 原则 5)。
4. **0.19 的体量**:六个支柱一起做约 3.5k 行,接近 0.18 的规模。若必须拆,
   先 P0(§5.1)+ 工具面(§5.6),其余按 0.19.1、0.19.2 走 —— 但 PATCH 不夹带功能,
   所以拆也只能拆 MINOR。

## 9. 一页总结

0.18 把「能看见」做完了,0.19 要把「能相信」做完:
审批必须答对问题,权限不能被偷偷改写,改动可以先看再批,参数和花费可以核对,
上下文裁了什么要说得出来。这五件事做完,后面加多少能力都不会放大风险。

## 10. 收尾:0.26 之后还剩什么,以及为什么先不做

0.19 到 0.26 把这份文档里**承诺过的主题全部交付**了(0.19.0 → 0.26.0,10 个版本)。
只剩 §6 的两条尾巴,它们被**有意推迟**,不是遗漏:

| 待办 | 为什么现在还值得缓一缓 |
|------|------------------------|
| `fetch_url` 直接返回图片/附件 | 本地图片已经通过 `@shot.png` 进入消息(走 `Message::images`,一条干净的通道)。让**工具结果**携带 image part 需要把 `ToolOutcome` 改成多模态载荷,牵动每个工具和每次事件回放;而从 URL 抓图的收益小于 `@file` + `fetch_url` 文本 + `read_file` 的现成组合。真要做,就做成"附件"这一等公民,而不是给 fetch 开特例。 |
| 会话全文索引 + 正则 `/find` | 现在的 `/find` 线性扫会话文件,几百个会话仍是毫秒级;而索引是**要版本化的磁盘格式**(损坏、迁移、并发写),正则要引入新依赖。等有人抱怨慢、或子串语义真的不够用时再做 —— 那时才知道该建什么索引。 |

**1.0 之前真正值得做的**,按顺序:双模型委派、显式 `--telemetry`、会话格式迁移
工具、把 §13「为什么不用框架」写成可跑的基准。1.0 的判据不是功能数量,而是:
`kazi run` 的 JSON 契约、`kazi::prelude`、配置文件与 hook 协议在连续两个 MINOR
里**零破坏**。

## 11. 0.27 之后:界面、计划、多模型(2026-10-22 重排)

0.26 已经把「能力」补齐;从这里开始,判断标准只有一个:**每天开工到收工之间的
摩擦还剩多少**。界面重做是第 0 步,后面三批按用户真正会卡住的地方排。

### 0.27 「界面与手感」——已发布(0.27.0)

- **自适应双栏工作台 + 一条状态线**(见 [docs/tui/DESIGN.md](tui/DESIGN.md)):
  全宽对话与圆角输入卡片、宽屏(`>= 116` 列)右侧 `◆ workspace` 边栏(`Ctrl+B` /
  `/sidebar [on|off]`)、树状导轨工具行与语义底色 diff、压暗背景的模态浮层、
  没有常驻快捷键墙、提示只在「此刻能按」时出现。
- **`/init [force]`**:扫描仓库写 `KAZI.md`(构建/测试命令、目录、约定、禁区),
  以普通任务执行,review 模式下可先看后批;已有文件默认不覆盖。
- **`/undo [n]`**:一次回退 n 个任务的检查点。已回放的 epoch 会被标记并跳过,
  所以第二次 `/undo 2` 会继续往前走,而不是把手工修好的文件再盖回去。

验收:327 个单元测试(+ 2 个文档测试)全绿;九场景 × 六尺寸快照重拍;安装二进制冒烟。

### 0.28 「计划与回退」——已发布(0.28.0)

目标:**动手之前先看计划,回退的时候连上下文一起退。**

1. **计划模式**:新增只读的 `plan` 档(或 `/plan mode on`),写工具整批拒绝并回传
   「plan mode: propose, don't edit」;计划本身用现有 `todo_write`;用户确认后
   一键切 `edit`。复用现有 `Permission` 单元,不新造审批通道。
2. **`/rewind [n]`(会话级)**:checkpoint epoch 增加 meta(任务文案、消息条数、
   时间),回退时同时截断 agent history 到该任务开始处,让「磁盘」和「模型记得
   的东西」一致。现在的 `/undo` 只回磁盘,是这一批要补的诚实性缺口。
3. **changeset 与 undo 共用 epoch 标签**,审阅框里能看到「这是第几个任务」。

验收:计划模式在一个只读会话里跑完不落盘;rewind 之后下一轮模型不再引用被
回退的文件内容。

实际交付与设计的差异:计划模式没有做 `/plan mode on` 子命令(原则 3「一个概念
一个入口」——档位的入口就是 Shift+Tab / `/permission` / 启动参数);`/rewind` 的
epoch meta 除设计里的三项外,补了**会话名 + launch id** 两个字段——跨会话与
跨进程的 epoch 不经识别就按其边界截断历史会切错对话,识别是正确性的前提而非
锦上添花。`/undo` 保持全局语义(跨重启的安全网),不受会话过滤影响。

### 0.29 「多模型与可靠性」原计划

- **双模型委派**:`delegate` 接受 `model` / `preset`,主模型规划、子代理用便宜
  模型执行;子代理事件在 TUI 里带 `[sub]` 前缀。
- **失败降级**:`[agent] fallback = "provider/model"`,连续失败切换;已经流式输出
  过的轮次不重放(沿用现有 retry 的「不重放已发内容」语义)。
- **`kazi run --output json` 契约**:补 `usage` / `cost` / `tool_calls` 字段并加
  快照测试 —— 这是脚本用户的接口,不能再靠人工核对。
- **回合级观测(速度与缓存)**:双模型要可比,先得有数字。`RoundEnd` 增加
  `latency_ms` 与首 token 延迟;`/usage` 补上 cache_read 与命中率
  (cache_read / (cache_read + input));页脚在任务结束追加 `· 34 tok/s · 缓存 72%`
  (仅当缓存非零)。顺带:retry 的退避改为先读 429 的 `Retry-After` 头
  (src/llm/retry.rs 现在只有盲目的指数退避),服务端明说的等待优先。
- **上下文窗口对齐**:预算从全局常量(60k,src/agent/mod.rs:34)改为按模型覆盖
  (`[models."provider/model"] context_tokens = 200_000`,未配置沿用现值);
  每回合拿 API 返回的真实 `input_tokens` 校准 4字符≈1token 的估算(维护一个比例
  系数),`/context` 同时显示「估算/实测」两个数,误差超过阈值时以实测为准重算预算。
  200k 窗口的模型不该被 60k 的默认值偷偷砍掉一半记忆。

### 0.30 「多模态与会话库」候选方向

这两件是 §10 推迟的尾巴,前提条件现在成熟了:

- **工具结果携带附件**:`ToolOutcome` 支持 image part,`fetch_url` 的图片/PDF
  变成真正的附件(走已有 `Message` parts,不新开通道)。
- **会话索引 + 正则 `/find`**:索引格式带版本号,附 `kazi sessions --reindex`
  迁移命令;正则能力用最小实现(不引入新依赖)。

### 1.0 判据(不变)

`kazi run` 的 JSON、`kazi::prelude`、配置文件与 hook 协议,连续两个 MINOR 零破坏;
外加三个可复现基准:冷启动、十万行仓库首轮定位、200 轮会话的内存与延迟。

## 12. 减少提示、管理队列和加速会话搜索

2026-12-12 完成本轮实现。以下对照 `b123a71` 记录改动前的表现、实现范围和本机测量结果。§10 和 §11 关于索引、工具附件及页脚的设想以本节为准。

### 改动前的实测发现

在 80×24 的新会话中，使用临时配置，未向模型发送请求。

| 操作 | 当前表现 | 影响 |
|---|---|---|
| 按两次 `Ctrl+B` | 依次出现 `sidebar -> hidden · saved` 和 `sidebar -> shown · saved` | 80 列放不下侧栏，却提示已显示。第一条提示还挤掉了欢迎页和示例 |
| 按一次 `Ctrl+T`、两次 `Ctrl+O` | 对话多出三条设置记录 | 当前没有任何工具结果，切换两次预览密度后画面里的有效内容没有变化 |
| 输入 `/permission re`，按三次 `Tab` | `matches: read-only, review` 出现三次 | 同一组候选占三行，草稿仍未补全 |
| 未搜索时按两次 `F3` | 重复两次 `press Ctrl+F to search` | 同一个引导反复占行 |
| `Ctrl+F` 搜索 `sidebar`，再上翻后重复开关 | 搜索命中两条设置记录，开关又使新输出计数增加 2 | 用户无法从计数判断有没有新回答 |

原因在 [对话记录](../src/agent/tui/transcript.rs) 和 [渲染逻辑](../src/agent/tui/render.rs)。`push_notice` 创建的条目和回答共享 800 条显示上限，参与当前对话搜索。渲染器还把显示行数的增长计为新输出，切换侧栏造成的折行也可能触发计数。`Ctrl+R` 的已保存会话搜索有独立数据源。

### P0 · 清理提示，保住阅读位置

| 场景 | 当前行为 | 保留的信息 |
|---|---|---|
| `Ctrl+B`、`/sidebar show\|hide`、主题、工具预览、设置面板 | 成功后只更新界面和设置值。侧栏标题行放一个可点击的收起按钮，去掉底部常驻的 `Ctrl+B hide sidebar` | `F1` 和设置里保留快捷键。写盘失败说明本次已生效、重启后会丢失，附具体原因 |
| 参数补全、未搜索时按 `F3`、忙碌时提交不可用命令 | 候选复用输入框上方的列表。`F3` 直接打开搜索。忙碌时沿用输入框的禁用说明并保留草稿 | 补全只填入，执行仍需确认。错误参数就近给出可用选项 |
| 复制、测试连接、保存默认或备用模型 | 复制成功只在当前视图短显一次 `Copied`。测试原位更新。`F6`、`F7` 更新选择器里的标记 | 失败原因可查看。更换备用导致自动降级关闭时，明确显示已转为手动 |
| 取消、自动压缩、MCP 连接、子代理、检查与 hook | 过程用输入框上沿或已有工具行。MCP 就绪静默。成功的检查和子代理统计放入 `/task` 或 `/usage models` | 取消结果、检查失败、连接失败、摘要失败导致旧消息被丢弃等后果须可追溯 |
| 手动切模型、自动降级 | 手动切换更新模型栏。短名相同或窄屏隐藏模型时，短暂显示能区分来源的路径 | 自动切换保留一次原因和实际接收请求的模型。审批、拒绝、撤销、文件写入结果仍可查看 |

[偏好设置](../src/agent/tui/preferences.rs) 统一处理快捷键、命令和设置面板。按事件用途决定显示位置，`Info` 和 `Success` 仍可承载用户主动查询的结果。临时反馈只显示一条，三秒后自动消失。审批、停止、重试和恢复队列入口优先。

**验收**

- 60、80、120 和 160 列下分别验证空会话、有改动的会话和上翻中的会话。反复切换设置、补全和复制，新增对话条目、搜索命中和新输出计数均为零。宽度变化后仍能看到原来正在读的消息。
- 只读配置模拟保存失败。设置仍在本次会话生效，用户看得到原因。无配置文件的会话不报写入失败。
- 调整 `ui_choices_are_persisted_to_the_config_file`，独立断言配置已写入和对话未增加条目。补充真实按键序列、宽度变化和失败路径测试，复核现有终端快照。

### P1 · 让任务和会话可控

1. **会话保存失败可恢复。** [自动保存](../src/agent/tui/runtime.rs) 先写临时文件再替换，失败时提供 `/save` 重试和 `/export` 另存入口。切换前重试失败的写入，退出时只报告最终写入结果。空会话不生成文件。
2. **可以检查和编辑的队列。** 入队时只更新数量，开始执行时才展示正文。点击计数或用 `/queue` 查看目标模型、编辑、排序、移除和恢复。打开面板期间暂缓出队。失败或用户取消后暂停。草稿和队列随会话在内存中隔离，退出进程后清除。
3. **按需查看的报告。** `/status`、`/context`、`/usage`、`/usage models`、`/cost`、`/plan` 复用可滚动阅读器。关闭后恢复原草稿、光标和阅读位置。恢复会话时将会话名、总条数和实际回放范围合并到一行。

### P2 · 补齐脚本接口和性能验证

当前代码已有模型委派、可选降级、延迟和缓存统计、`Retry-After`、按模型配置上下文，以及会话全文搜索和收藏。速度和缓存继续在 `/usage` 查看，取消原计划中的常驻页脚指标。

- `kazi run --output json` 保留按发生顺序记录的事件，新增按发起顺序排列的 `tool_calls`。未完成调用的结果和耗时为 `null`。[契约测试](../src/cli.rs) 覆盖成功、失败、未定价、委派、降级和并行完成顺序。
- `/find --regex <pattern>` 和 `kazi sessions --find <pattern> --regex` 共用匹配逻辑。`kazi sessions --reindex` 按需建立本地明文缓存，包含元数据和问答内容。未启用时不写索引。文件变化自动回源，损坏或版本不兼容时扫描源文件。
- `fetch_url` 默认返回文本或图片元数据。模型可以用 `attach=true` 请求上限 1 MiB 的 PNG、JPEG、GIF、WebP 或 PDF。附件随历史保存，事件和搜索索引排除二进制部分。`vision = false` 阻止发送。协议测试覆盖两种请求编码，具体格式支持取决于服务端。

### 会话浏览器基准

Windows 本机优化构建，关闭 LTO，优化级别 2，16 个代码生成单元。每个合成会话包含一条提问、一条工具输出和一条回复，10% 的会话包含 `timeout`。首帧包含目录读取、构造列表与预览和绘制 120×24 测试终端。建索引耗时另计，未纳入首帧。输入延迟按依次键入七个字符后每次筛选和绘制计时。峰值工作集覆盖同一进程内生成数据、扫描、建索引及读取两个阶段。

| 会话数 | 扫描首帧 | 索引首帧 | 扫描输入中位 / 最大 | 索引输入中位 / 最大 | 峰值工作集 |
|---:|---:|---:|---:|---:|---:|
| 100 | 68.1 ms | 13.3 ms | 0.50 / 0.96 ms | 0.55 / 0.71 ms | 11.3 MiB |
| 1,000 | 922.3 ms | 25.5 ms | 2.84 / 4.89 ms | 3.62 / 5.17 ms | 13.2 MiB |
| 10,000 | 1892.5 ms | 108.4 ms | 10.43 / 28.04 ms | 9.74 / 16.20 ms | 29.4 MiB |

本次单次样本中，收益主要在打开面板。两条路径打开后都在内存中筛选。文件系统缓存、会话长度和机器负载会影响结果。复测时设置 `KAZI_BENCH_SESSIONS` 为 `100`、`1000` 或 `10000`，运行 `cargo test --release --lib benchmark_session_browser -- --ignored --nocapture`。

## 13. 下一版建议:可审计协作工作流

当前工作区已经具备多模型委派、失败降级、队列编辑、正则会话搜索、
会话索引缓存、工具附件和按模型用量统计。下一版不再继续堆叠零散命令，
建议用一个主功能把这些能力串起来，再安排三组直接改善日常手感的优化。

### 13.1 版本目标

**目标:**让一次代码任务可以被检查、暂停、恢复、导出和复盘，
同时让长会话保持流畅，模型失败也不会造成重复执行或状态丢失。

建议版本名为 **0.29「可审计协作工作流」**。它仍属于 pre-1.0
的 MINOR 功能批次，当前 `Unreleased` 中已经落地的功能先作为这一版的
基线发布，再加入下面的增量。

### 13.2 新功能

| 优先级 | 功能 | 设计重点 | 验收 |
|---|---|---|---|
| P0 | 任务变更集 | 把一次任务的文件、统一 diff、检查结果、审批和回退边界收成一个可追踪对象。复用现有 `review`、checkpoint、`/undo`、`/rewind`，不再另造一套写入机制 | `/task` 能查看完整变更集，外部文件被改动时提交前给出冲突，导出结果可用于代码审阅 |
| P0 | 可恢复任务队列 | 将队列从进程内存提升为会话级可选持久化。记录目标模型、preset、权限、草稿和完成状态，重启后从暂停状态恢复 | 进程退出后队列不自动执行，恢复会话后可逐项继续、编辑或删除，失败项不会跳过 |
| P1 | MCP 能力生命周期 | 支持 server 重连、健康状态、`tools/list_changed` 和资源能力变化。工具目录更新时保留正在执行的调用 | `/mcp` 能显示连接状态和最近错误，单个 server 故障不阻塞其它 server，活动任务不丢工具结果 |
| P1 | 会话分支 | 从当前会话复制一份历史作为新会话，保留原会话不变。分支点和来源写入会话元数据 | 分支后的新任务不会修改源会话，浏览器能显示来源和分支时间，旧版本会话仍可打开 |

变更集是这一版的主功能。它把当前分散在工具卡、checkpoint、changeset
和 task receipt 中的信息合并到同一个任务视角，用户可以先审阅，再决定
是否导出、继续或回退。外部冲突检测只负责阻止覆盖，不自动合并，也不自动
提交 Git。

### 13.3 优化项

| 优先级 | 优化 | 处理方式 | 验收 |
|---|---|---|---|
| P0 | TUI 转录渲染 | 转录只保留结构化状态，按可见窗口延迟渲染 Markdown、代码高亮和工具详情。设置反馈、补全提示和复制结果继续走临时反馈通道 | 200 轮会话上翻、切主题、切预览密度不会新增对话记录，输入响应不受历史长度明显影响 |
| P0 | 会话索引增量更新 | 保留现有版本化索引，保存会话时只更新受影响记录，浏览器先显示摘要，预览内容按需读取 | 1,000 和 10,000 个会话下，打开浏览器和输入筛选都不重新解析未变化的 JSON |
| P1 | 模型路由熔断 | 在已有 retry 和 `Retry-After` 基础上增加短暂冷却窗口、失败原因分类和单任务切换上限，避免多个并发任务重复撞击故障 provider | 同一 provider 连续失败后进入冷却，fallback 只发生一次，已经产生文本或工具调用的轮次不重放 |
| P1 | 工具执行背压 | 为读操作、写操作和后台作业分别设定并发与取消边界。任务取消时停止排队调用，并回传未启动调用的明确状态 | 取消、切模型和切会话时没有孤儿作业、悬挂审批或未说明的工具调用 |
| P2 | 上下文预算报告 | 将估算、实测、裁剪轮次、固定消息和摘要来源合并到一个报告，压缩失败时明确保留原历史的范围 | `/context` 能回答“还剩多少、裁掉什么、为什么裁”，不同模型的预算不再共用隐含默认值 |

### 13.4 分批交付

1. **0.29.0 稳定基线**
   完成当前 `Unreleased` 的兼容性审计，锁定 `kazi run --output json`、
   会话索引和 `kazi::prelude` 的契约。补齐失败保存、并发取消、降级重放
   和附件回放的回归测试，再发布现有能力。
2. **0.29.1 变更集与恢复队列**
   先实现任务变更集和外部冲突检测，再接入可选持久化队列。优先复用
   `/task`、`/diff`、`/undo`、`/rewind`，避免新增同义入口。
3. **0.29.2 MCP 生命周期与会话分支**
   加入 server 重连和能力刷新，随后实现会话分支。两项都需要补充
   文件格式版本和旧数据兼容测试。
4. **0.29.x 性能收尾**
   处理转录虚拟渲染、索引增量更新、provider 熔断和工具背压。
   每项优化都先加入可重复基准，再改实现。

### 13.5 兼容与安全边界

- 继续保持默认不联网、不自动 fallback、不自动提交 Git。
- `kazi::prelude` 只新增可选能力，不修改已有函数签名。`AgentEvent`
  若必须扩展，优先使用兼容的事件载荷或在版本说明中明确 breaking change。
- 会话队列、分支和索引都使用独立版本字段。损坏或未知版本回退到只读扫描，
  不覆盖原文件。
- 变更集提交前必须比较文件快照。检测到外部修改时停止并展示差异，
  由用户选择重新读取、覆盖或放弃。
- 不在这一版加入 GUI、常驻 daemon、内置向量数据库、自动 Git commit/push
  和默认遥测。它们会扩大部署和隐私边界，暂时不如任务可恢复性直接。

### 13.6 发布判据

- `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、
  `cargo test` 和 `cargo package --no-verify` 全部通过。
- `kazi run --output json` 的成功、失败、取消、并行工具、委派和降级场景
  都有契约快照。
- 变更集、队列恢复、MCP 重连、会话分支和外部冲突各有端到端测试。
- 1,000 和 10,000 个会话的首屏、筛选、预览分别记录冷缓存和热缓存结果。
- 200 轮会话在 60、80、120、160 列终端中保持可滚动、可搜索和可取消，
  不出现重复提示或丢失审批。

### 13.7 实际交付与差异

按 [版本规则](VERSIONING.md)，新增功能统一进入 **0.29.0** 这个 MINOR 候选。
§13.4 保留原分批计划，0.29.1 和 0.29.2 没有作为功能版发布。

- `/task [id]` 按会话任务号查看检查、审批、边界与冻结补丁。`/diff task [epoch]`
  按检查点编号查看，`/export task [id] [path]` 新建 Markdown 文件。CLI 每个会话保存
  最近 800 份任务记录。单文件读取上限 4 MiB，每份记录共享 256 KiB 文本额度，超限时
  可仅保留元数据。历史档案可查看、导出，不能据此直接撤销。`/undo` 仍可跨会话恢复文件，
  `/rewind` 只接受本次启动和当前会话的边界。
- `review` 检测到外部编辑时显示磁盘到拟写入内容的差异。`r` 重读、`o` 明确覆盖所选文件、
  `Esc` 放弃。整批预检后逐文件复核和写入，不提供跨文件事务、自动合并或 Git 操作。
- 队列与草稿默认只留内存。`/queue persist on` 开启本地保存，恢复后暂停，中断和失败项
  回到队首。`/queue next` 单步执行，`t` 允许选中项使用当前模型、档位、权限和目录。
  `/branch [name]` 复制历史并记录来源和分支时间，审批、收藏、队列、草稿和档案各自独立。
- 会话格式不变，任务、队列和分支各自使用版本化明文文件。损坏或不支持的版本保留原件。
  搜索沿用 `search-v1.index`，只重算受影响记录，仍整份读写索引文件。命中有效记录时
  直接用缓存正文筛选并按需格式化预览。异常索引回退扫描，不会自动重建覆盖。
- `/mcp` 查看状态和错误。支持指定服务器刷新及重连，保留在途调用，任务空闲时更新工具目录。
  stdio 和 HTTP 响应流可接收工具、资源与提示模板的变化通知。HTTP 没有单独的 GET 推送流，
  可用 `/mcp refresh` 同步空闲期间的变化。
- 转录按可见条目生成样式行，最多缓存 48 个条目。`/context` 说明预算来源、估算和实测、
  余量、固定轮、裁剪与摘要来源，压缩失败时列出保留范围。可重试请求连续两次耗尽重试后，
  同一目标冷却 5 至 60 秒。自动降级仍需显式开启，首轮尚未输出或执行工具时最多切换一次。
- 每轮只读工具默认并发 4，写操作按顺序串行，后台启动并发 2，每会话最多 8 个存活作业。
  取消区分执行中断与尚未启动。切换模型、会话和退出时停止作业。
- `kazi run --output json` 有成功、失败、取消、并行工具、委派和降级六组契约快照。
  `kazi::prelude` 保留既有名称和函数签名。`ToolOutcome` 字面量和 `AgentEvent` 穷尽匹配
  的迁移要求见 [CHANGELOG](../CHANGELOG.md)。

### 13.8 性能实测

Windows x64，`rustc 1.99.1`，`x86_64-pc-windows-gnu`，优化级别 2，关闭 LTO，
16 个代码生成单元。以下是本机合成负载的单次运行结果。应用冷、热缓存分别测量，未清空
操作系统文件缓存。计时不包含模型服务延迟。

**会话浏览器**使用 120×24 测试终端。每个会话含一条用户消息、一条工具输出和一条回复，
其中 10% 的提问含 `timeout`。冷首屏从目录扫描，热首屏读取已有索引，均包括列表、首项预览和绘制。
建索引时间另计。筛选记录逐字输入 `timeout` 的七次筛选与重绘。预览选取 20 项，分别测量清空
格式化缓存后选中和再次选中的耗时，不含绘制。

| 会话数 | 冷首屏 ms | 热首屏 ms | 冷筛选中位 / 最大 ms | 热筛选中位 / 最大 ms | 冷预览中位 µs | 热预览中位 µs |
|---:|---:|---:|---:|---:|---:|---:|
| 1,000 | 959.1163 | 10.3862 | 0.8694 / 1.2422 | 0.7796 / 0.9760 | 2.5 | 0.7 |
| 10,000 | 1143.3487 | 26.1351 | 4.2087 / 7.0585 | 3.9090 / 6.5174 | 2.5 | 0.7 |

**转录窗口**每种宽度独立加载 200 轮、440 条记录，终端高 24 行，滚动 40 次。
首帧与切换主题各渲染 3 条，追加时渲染 5 条。下表均为微秒。

| 列宽 | 首帧 | 滚动中位 | 滚动最大 | 搜索 | 切换主题 | 追加 | 按键 |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 60 | 454.0 | 72.4 | 116.4 | 182.6 | 111.3 | 114.8 | 69.2 |
| 80 | 306.4 | 87.6 | 191.0 | 166.2 | 122.5 | 125.5 | 81.6 |
| 120 | 351.7 | 118.0 | 152.5 | 192.7 | 169.2 | 162.8 | 109.0 |
| 160 | 387.9 | 145.0 | 227.0 | 246.2 | 192.8 | 200.6 | 137.1 |

**预算与调度**。`/context` 各采样 20 次。1,000 条消息的最小值和中位数为 0.101 和
0.118 ms，10,000 条为 0.295 和 0.324 ms。模拟连续两次 503 后，1,000 个冷却期请求
全部本地拒绝，转发 0 次，共 357 µs。虚拟时钟推进 5 秒后恢复探测。

| 调度样本 | 单次模拟耗时 ms | 实测并发峰值 | 总耗时 ms |
|---|---:|---:|---:|
| 6 次读，配置上限 2 | 25 | 2 | 91.4240 |
| 3 次写 | 40 | 1 | 138.9618 |
| 3 次后台启动 | 25 | 2 | 72.3103 |

用 Bash 复测时执行以下命令。

```sh
export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_OPT_LEVEL=2 CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
export KAZI_BENCH_CONTEXT_MSGS=1000,10000
KAZI_BENCH_SESSIONS=1000 cargo test --release --lib benchmark_ -- --ignored --nocapture --test-threads=1
KAZI_BENCH_SESSIONS=10000 cargo test --release --lib benchmark_session_browser -- --ignored --nocapture
cargo test --release --lib -- scaled_read_round_benchmark write_tools_are_serialized background_job_starts_have --nocapture --test-threads=1
```

