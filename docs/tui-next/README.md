# Kazi 终端交互设计

[多轮对话](index.html#long) · [120×34 实图](conversation.png) · [新会话与执行中](preview.png) · [七组设计对照](index.html#refinements) · [窄屏对照图](compare.png) · [程序现版](index.html#app/idle)

直接在浏览器打开 `index.html`。按住 **X** 看同尺寸的程序快照，松开回到刚才选中的文件、步骤或审批项。按 **Shift+X** 切换并停留在另一套画面。左右键翻场景，G 打开总览，P 演示，I 标注组件，Z 切换原始字号，Shift+T 换主题。

正式程序和交互稿都采用单栏对话和底部编辑区，共用五套配色、字标和波纹。程序页记录真实组件的输出，交互稿演示固定操作。原型用 Review 演示写入前审阅，程序的权限设置沿用原配置。

## 多轮对话

从首页点第一条最近会话，或打开[多轮对话](index.html#long)。单栏是默认布局。九轮中文问答共用同一条左边线。滚轮或 ↑↓ 按轮翻阅，End 返回最新一轮。按 d 查看文件改动，按 t 查看测试输出，Esc 回到对话。

构建后的 `target/kazi-single.html` 直接打开单栏稿。顶部的对话、执行中、已完成、搜索是评审入口，分别对应数字 1 至 4。切回对话会保留上次读到的轮次。左上角可以打开完整目录。对照布局在目录里的多轮对话和 `target/kazi-conversation.html` 中，原生预览用 F6 切换。

本轮参考本机 OMP 19.8.14 的框式输入区和逐轮用量显示。用独立示例在不同宽度下观察空闲、撰写、多行和回看状态，保留 Kazi 的权限与请求档位。模型、目录、分支、用量、价格及改动均为演示数据。会话的 24% 代表已用 30,720 个 token，上限为 128,000。本轮耗时、输入、输出、缓存和费用放在最新回复下方。排满时把耗时和费用放到回复右边，点击上下文可查其余用量。

- 点击输入框上沿的模型名或权限，选择会在上方展开。方向键或点击只移动选项，按 Enter 或点「选用」后才更新示例。Esc 保留原值。可用 Ctrl+P 打开权限，用 Shift+Tab 在「◐ 均衡、◕ 深入、◔ 快速」间切换。选择只影响可编辑的单栏示例，执行回放和完整设置页使用各自的固定数据。
- 点击右端的上下文，原地看已用和剩余 token。按 Enter 打开用量明细。点击路径看会话，点击分支看补丁。
- 在最新一轮按 **?** 或点标题右端的 **?**，原地查看常用操作。输入区上方显示档位、权限和常用操作，输入行末尾显示命令、文件和收起入口。再按 ? 或 Esc 收起。运行中先收起提示，再按 Esc 才会停止任务。
- 在单栏按 / 选择命令，或按 @ 引用这次改动中的文件。用方向键切换，Enter 选择，Esc 取消，保留当前轮次。示例只展示三个命令和两个文件。
- 在独立单栏页点击底部空白输入行试写。光标和输入行在原位，草稿向上展开。Ctrl+J 或 Shift+Enter 换行，Enter 本地预览，Esc 回到编辑，再按一次 Esc 退出试写。文字只保存在当前页面内存里。原生预览和目录中的交互稿用固定追问演示。
- 按 Tab 试填一条[示例追问](index.html#long_draft)。Esc 清空，Enter 显示「并行」的三处匹配。
- 按 r 回看[执行中](index.html#run_suite)，Tab 就地展开测试日志，Esc 停止，再按 r 重跑。
- 按 v 看[完成回执](index.html#suite_passed)。点文件名查看对应的补丁。
- 按 f 在[原文中查找](index.html#find_parallel)“并行”。↑↓ 切换三处命中，Enter 定位到该轮，Esc 返回。查找使用预设关键词。

在同一段对话末尾切换窗口尺寸。60×20 可以读完两轮，80×24 三轮，120×34 四轮。缩放时保留正在看的那一轮，从它向前逐轮计算折行后的高度。上一轮放不下时，留在回看范围内，屏幕边缘不截半句。这里的轮数取决于示例文字长度。

## 一次任务怎么走

| 场景 | 操作与预期 |
| --- | --- |
| [新会话](index.html#idle) | Tab 填入示例，Enter 开始。按 Enter 审阅改动，或点文件名直接预览。 |
| [审阅](index.html#review_changes) | ↑↓ 切换预览，空格改变写入范围。文件行、预览标题、增删统计和应用数量同时反映当前选择。n 清空后不能提交。a 全选，再按 Enter。 |
| [审批](index.html#approval) | 初始回车无效。y 只允许一次，a 只允许本会话相同目录下的相同命令。n 或 Esc 拒绝，r 查看附理由拒绝。另看[高风险审批](index.html#risk)。 |
| [执行](index.html#progress) | Tab 查看步骤，Ctrl+O 临时轮换四种工具展示模式，Ctrl+B 切换侧栏。Alt+↑ 打开队列，Enter 添加示例追问，Esc 返回。切换单栏时仍有三条追问。按 → 看完成画面。 |
| [回执](index.html#completed) | d 复查补丁，按 [ 和 ] 切换文件，n 切换行号。Esc 回到回执。u 先预览撤销范围。 |
| [异常与恢复](index.html#interrupted) | 有部分结果时先检查已完成的工作。中断会暂停后续消息，[重试队首](index.html#queue)只恢复第一条。 |
| [查找](index.html#search) | ↑↓ 切换命中，Ctrl+E 打开内容，Esc 回到原命中。再按 Esc 恢复草稿。命令、参数和文件引用也支持方向键。 |

除单栏页的自由试写外，交互稿使用预设路径，包括追问和拒绝理由示例。点击目录可重新打开场景，左右键只用于翻页。程序页来自主程序 `Screen::draw` 的固定测试数据，只读。两套样例中的文件、模型和任务编号各自独立。网页不访问用户会话，不连接模型、执行命令或写入文件。浏览器可能占用部分终端快捷键，可点按对应文字或从目录进入。

## 布局与文案

下表描述可操作的原型。正式程序的侧栏、审批、输入和按键以[程序规范](../tui/DESIGN.md)为准，按 `F1` 查看快捷键，按 `Ctrl+P` 打开权限选择器。

| 区域 | 约定 |
| --- | --- |
| 对话 | 单栏对话随窗口铺开，左右各留 2 列。提问、回复、命令和输入文字都从主区内第 3 列开始。提问略加粗，首行前用 › 标记，续行与正文对齐。 |
| 间距 | 段内折行、日志连续排列。问答之间、同一轮的连续回复之间各留 1 行，下一轮提问前留 2 行。回看时在输入区上方至少留 1 行。 |
| 首页和编辑 | 100×30 起字标与最近会话并排，整体最多 112 列。小窗口上下排，优先保留标题和时间。框的上沿展示模型、档位和权限，第二行专供输入。首页显示命令、文件、示例和帮助入口。已有对话的空输入行只保留光标。 |
| 单栏底部 | 状态与输入紧邻，各占一行。上沿左侧依次显示推理图标、模型和权限，右侧显示上下文占比和上限。单栏示例从 88 列起在模型后展示目录和分支，较窄时把它们放回顶栏。正式程序会按模型名和路径的实际宽度调整。空间不足时先缩进度线。命令、引用与快捷键共用框上方的一行，状态值与输入基线保持不动。 |
| 执行 | 先读提问和诊断，再看当前步骤与命令。已完成步骤合成一行，追问队列靠近输入区。默认单栏。执行页满 116 列、26 行时可以按 Ctrl+B 展开侧栏。 |
| 选择与确认 | 设置和会话列表在 100 列起并排显示详情，整体最多 112 列。光标表示正在查看的条目，Current 表示已应用的值。审批面板最多 80 列，命令、目录、影响与授权范围同屏。 |
| 补丁 | 110 列起清单与补丁并排，140 列起对照修改前后。短补丁后直接放操作提示。冲突时撤下普通应用动作，只有 o 明确覆盖。 |

界面里每个事实尽量只出现一次。状态留在对象旁，键位提示说明下一步。涉及写入、权限、暂停或重试的内容保留作用范围和后果。组件示例直接裁取终端字符网格，见[组件库](index.html#Composer)、[布局规范](index.html#grids)和[交互规则](index.html#behavior)。

## 源文件与验证

[原型绘制](src/lib.rs)与[程序组件](../../src/agent/tui/ui/mod.rs)分开维护，共用 [layout.rs](../../src/agent/tui/ui/layout.rs) 的基础网格和断点、[tokens.rs](../../src/agent/tui/ui/tokens.rs) 的颜色、[signature.rs](../../src/agent/tui/ui/signature.rs) 的字标和波纹。九轮中文问答来自[共同样例](../../src/agent/tui/tests/dialogue.rs)。原型不进入主程序的依赖图。程序基线与真实操作约束见[现版规范](../tui/DESIGN.md)。

[目录](scenes.tsv)含 50 个主场景和 119 个交互状态。网页有 7 档标准尺寸，自动适配时另有 13 档纵向尺寸。原型共 8,200 份网格，程序共 3,150 份彩色、ASCII 和单色画面。原生预览从 60×20 起按实际窗口排版。浏览器根据参考色模拟单色模式，真实终端的字体和行距可能不同。

从仓库根目录执行下列命令。原型演示按 q 退出。

```sh
cargo run --locked --manifest-path docs/tui-next/Cargo.toml -- long
cargo test --locked --manifest-path docs/tui-next/Cargo.toml -- --nocapture
cargo clippy --locked --manifest-path docs/tui-next/Cargo.toml --all-targets -- -D warnings
python docs/tui-next/build.py
python docs/tui-next/build.py --check
python docs/tui-next/tests/studio.py
python docs/tui-next/tests/studio.py docs/tui-next/target/kazi-ui.html
python docs/tui-next/tests/studio.py docs/tui-next/target/kazi-conversation.html
python docs/tui-next/tests/studio.py docs/tui-next/target/kazi-single.html
```

- [构建脚本](build.py)重绘原型数据，并在 `docs/tui-next/target/` 下生成三份离线单文件。`kazi-single.html` 打开单栏稿，`kazi-conversation.html` 对照各版布局，`kazi-ui.html` 打开完整目录。`--check` 重新采集程序网格并核对参考数据，不改写基准。只有更新程序基准时使用 `--capture`。
- [契约测试](tests/contracts.rs)检查消息的起始列、实际空行、回看覆盖、文字边界、命中区域、对比度、焦点与键位，并覆盖 126 组断点附近的窗口尺寸。
- [浏览器测试](tests/studio.py)使用 Python Playwright 和 Chromium。已有浏览器可用 `KAZI_PREVIEW_CHROMIUM` 指定路径。设置 `KAZI_PROTOTYPE_IMAGES=docs/tui-next` 刷新三张设计图，设置 `KAZI_PREVIEW_IMAGES=docs/tui` 刷新程序图。

Windows 可用[正式程序回放](tests/application.py)检查编译出的 `kazi.exe`。它在临时 Git 项目中启动独立的 Windows ConPTY，设置 `KAZI_CONFIG` 和 `KAZI_STATE_DIR`，使用本机回环地址提供固定的流式回复。实际操作中文多行草稿、搜索、审批、单文件写入、队列编辑和缩放，向终端发送鼠标事件点击模型、权限、上下文与用量。还会切换临时分支、重开会话核对用量，并用 `/retry edit` 恢复失败的输入。无需模型密钥。[命令回放](tests/commands.py)另外验证候选执行、草稿和光标恢复、权限与主题预览、输出上限、改名和历史分支。

[快捷键回放](tests/shortcuts.py)核对编辑、候选和浏览焦点，检查权限预览、审批、变更审阅和退出保护。模型列表在 40×16 下逐字节比较取消前后的配置，核对重试与测试请求的次数、模型和内容。Windows 独立 ConPTY 已验证上述按键和中文字符输入。测试直接发送字符与转义序列，未覆盖中文输入法组字和选词、终端宿主截获按键，也未验证 macOS、Linux 或 tmux。如果组合键被拦截，可使用命令或点击界面入口。

[并行会话回放](tests/dashboard.py)用门控模型响应和真实命令检查三会话重叠、审批重排、定向停止、排队回复与草稿定位。另测同名文件、共享目录冲突和 Git worktree。[完整画面](tests/dashboard/)覆盖 80×24、120×34 和单色模式。

[摘要回放](tests/thinking.py)检查等待、工具调用前后、回答与追问的[完整画面](tests/thinking/)。兼容接口使用预设的公开演示文字，测试在临时目录读取 `sync.txt`。[显示模式回放](tests/thinking_modes.py)检查 `Alt+S`、`F2` → `s`、单轮展开、历史恢复和模型请求隔离。

[轮次导航回放](tests/navigation.py)使用七轮中文对话，检查原问吸顶、跨轮跳转、历史折叠、查找和输出期间的阅读位置。见[终端画面](tests/navigation/)。

[提问与回答回放](tests/turns.py)在五套主题下对比 [80×24](tests/turns/80x24-dark.txt) 与 [120×34](tests/turns/120x34-dark.txt)。记录四轮短问答和第七轮的多行日志，逐格检查提问底色、选中态和边距。长提问可在历史里展开，复制和检索均使用原文。

[Markdown 回放](tests/markdown.py)用同一篇中英混排回答核对主对话和阅读器。可查看 [80 列](tests/markdown/80x42-dark.txt)、[120 列](tests/markdown/120x42-dark.txt) 和 [212 列](tests/markdown/212x42-dark.txt)，每份末尾记录终端样式。另测浅色、单色、ASCII、窄屏、侧栏切换和分段流式输出。复制回答、表格和代码时与原文逐字比对。

[回答对照](../../tests/communication/)保留九组模型生成的前后样例。[终端回放](tests/replies.py)把存档的短答和实际文件工具放在同一屏，并核对长答复制无损。

[定时检查和事件监听回放](tests/monitors.py)检查[两档终端尺寸](tests/monitors/)、真实进程取消、隔离 GitHub CLI、文件与日志轮转、双会话隔离、退出和历史恢复。测试不访问真实 CI 服务。

[技能调用回放](tests/skills.py)覆盖[两种终端尺寸](tests/skills/)、名称和描述搜索、参数补全、草稿恢复、同名来源、文件变化和只读权限。

[个人偏好回放](tests/memory.py)在两个同名仓库检查[确认与管理页面](tests/memory/)、跨会话有效范围、重复更新、临时例外、过期及删除，并核对实际请求和仓库指令原文。

[回答批注与 Git 审查回放](tests/reviews.py)在隔离仓库核对[双尺寸整屏记录](tests/reviews/)、三处批注与合并反馈、提交和工作树范围、分析请求、逐项修复与失效快照。PR 使用本地 gh 替身，断言只能读取元数据与差异。

[用户命令回放](tests/user_shell.py)在临时目录中运行真实脚本，核对[键鼠操作和输出记录](tests/user_shell/)、执行次数、共享的请求正文、仅本地标记、重试、压缩与恢复。另测中断、项目隔离和粘贴不能触发执行。

[文件引用与图片回放](tests/attachments.py)对照[键盘和鼠标整屏记录](tests/attachments/)，核对项目搜索、行范围、截断、图片字节、队列与实际请求。Ctrl+V 的编辑器测试使用注入的内存图像，避免访问个人剪贴板。

[命令审批回放](tests/command_review.py)对照 [80 × 24 与 120 × 34 整屏记录](tests/command_review/)，用键盘和鼠标分别验证七个操作、权限范围和审计。另查长路径、多行和带引号参数的命令、前后台执行、任务切换和请求失效。

[任务回执回放](tests/receipts.py)在临时项目改写同步超时、追问并运行验证命令。[整屏记录](tests/receipts/)对照 80 × 24 和 120 × 34 下的进度、完成、收起、详细模式和历史恢复。用 `/last` 核对被收起的每次工具结果。

[阅读设置回放](tests/appearance.py)在 80 × 24 和 120 × 34 比较常规和紧凑布局，分别关闭时间、显示简略时间及显示完整时间。[整屏记录](tests/appearance/)覆盖跨日问答、缺少时间的旧消息、中文段落、代码、表格及工具调用。流式测试还会核对首段到达时间、重开、复制和请求正文。

[阅读回放](tests/reading.py)覆盖流式 Markdown、复制、工具归组、四档窗口、不同主题和 200 轮历史。`--compare` 对照[终端文本快照](tests/reading/)，`--record` 更新快照。脚本只在隔离的 ConPTY 里捕获 OSC 52，不接触桌面剪贴板。

[宽度样例](tests/reading/widths.txt)在 80、120、160、200 列终端里展示相同的提问、段落、嵌套列表、引用和长链接。收起侧栏后，示例回答每行最多分别占 72、112、152、192 列。另有流式回放在生成中调整窗口并切换侧栏，逐行对照完成后的排版。

[权限回放](tests/permissions.py)用隔离仓库验证命令执行次数、输入焦点、分段审阅、子代理、模型收到的约束及磁盘内容。可在命令末尾加 `Permissions.test_file_draft` 等名称独立运行。

[模型发现回放](tests/discovery.py)验证分页、缓存隔离、离线启动和延迟刷新。[上下文回放](tests/context.py)使用本机模拟服务检查模型窗口、输出预留、用量校准及切换模型后的实际请求。

[等待回放](tests/waiting.py)分阶段放行模型输出，检查等待、首段、继续生成和完成时的[整屏画面](tests/waiting/)。另测工具间等待、排队、取消和重试，核对复制内容、请求及会话存档。`--compare` 比对样例，`--record` 重新录制。

[用量条回放](tests/meter.py)检查实际触发值在进度条上的位置、压缩次数、窄屏与单色模式。

[压缩回放](tests/compaction.py)对比 100,000 输入预算下用量为 79,999 和 80,000 时的请求，检查策略覆盖、摘要失败、工具结果配对、重启恢复和后台任务取消。脚本同时核对终端面板、服务收到的消息及本地存档。模型报告的用量由测试控制。

[恢复回放](tests/recovery.py)用本机模型服务控制流式中断、只读和写入工具、审批、命令、检查及队列失败。核对真实请求、文件、归档和重启结果，并在 40×16 的终端检查重试后的问题只出现一次。

[输入框回放](tests/composer.py)用独立进程检查空闲、任务运行中和编辑队列三种状态。每种状态各测 LF、CRLF、CR，分别保留或省略末尾换行，核对模拟服务请求、草稿光标和队列文件。随后检查连续取消、删除撤销、暂停时追加与队首插入、最终执行顺序、历史筛选与插入、草稿交换与跨进程光标恢复。用 12 行中英混排文本验证折叠、删除、撤销、展开、窗口缩放与最终请求原文，并在队列编辑器验证文件补全和鼠标定位。

Windows 11 26300 上另用 WezTerm 20240203 的独立 mux 服务执行 `cli send-text`，三种换行均只插入草稿，主动提交后收到一条含中文、制表符和末尾换行的消息。终端须支持并发送括号粘贴标记，未标记的回车与用户主动按键无法可靠区分。

[文件工具回放](tests/files.py)在 [80 列](tests/files/workflow-80.txt) 和 [120 列](tests/files/workflow-120.txt) 检查批量读取、按文件浏览搜索命中和打开补丁。折叠时保留失败原因，展开仍按调用顺序排列。浏览模式中用方向键 `←` 和 `→` 切换搜索文件，按 `e` 查看原始结果。

[失败诊断回放](tests/diagnostics.py)在 [80 列](tests/diagnostics/failure-80.txt) 和 [120 列](tests/diagnostics/failure-120.txt) 保留命令运行、完成和全文定位三种状态。预览中的诊断行、回执的 `View output` 均可打开原文，`d` 回到首条诊断。回放核对原始输出、实际执行次数、同命令重试、独立检查及恢复后状态。

[工具调用回放](tests/tools.py)用本地模型模拟服务驱动真实命令，记录 [80 列](tests/tools/pipeline-80.txt) 和 [120 列](tests/tools/pipeline-120.txt) 整屏。覆盖审批、排队、分段输出、十条连续命令、四种模式的异常状态、主动展开、回看和恢复。按 `Ctrl+O` 临时切换，按 `F2` 再按 `t` 保存默认展示方式。

[Windows 宿主回放](tests/windows_composer.py)在独立窗口站和桌面运行 WezTerm GUI，拒绝使用当前桌面的剪贴板。Windows 11 26300、WezTerm 20240203 实测通过。测试让终端从系统剪贴板读取 CR、LF、CRLF 三组正文，再从 Windows 简体中文转换服务的 `zhongwen` 候选中选取“中文”，通过 `WM_IME_CHAR` 上屏。核对提交前的草稿、空队列、零请求和提交后唯一请求的完整原文。候选由程序选择，未操作可见候选窗或测试第三方输入法的快捷键。安装 WezTerm 后将 `KAZI_TEST_WEZTERM` 指向实际的 `wezterm-gui.exe`，避开包管理器的启动代理。

```sh
cargo build --locked --bin kazi
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/application.py
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/commands.py
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/shortcuts.py
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/composer.py
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/reading.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/appearance.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/monitors.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/skills.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/memory.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/reviews.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/user_shell.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/attachments.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/command_review.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/receipts.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/replies.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/markdown.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/turns.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/navigation.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/dashboard.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/thinking.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/thinking_modes.py
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/permissions.py
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/recovery.py
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/discovery.py
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/context.py
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/meter.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/focus.py
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/goals.py
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/doctor.py --editor
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/planning.py
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/steering.py
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/waiting.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/tools.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/audit.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/diagnostics.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/files.py --compare
uv run --python 3.12 --with pywinpty --with pyte python -B docs/tui-next/tests/compaction.py
uv run --python 3.12 --with pywin32 --with winrt-Windows.Data.Text --with winrt-Windows.Foundation --with winrt-Windows.Foundation.Collections --with pywinpty --with pyte python -B docs/tui-next/tests/windows_composer.py
```

另有[原生原型回放](tests/conpty.py)。它在独立的 ConPTY 中操作原型，检查多轮回看、非预设窗口、审阅、审批、输出、缩放、队列和退出。运行需要 Python 的 pywinpty 和 pyte。

```sh
cargo build --locked --manifest-path docs/tui-next/Cargo.toml
uv run --python 3.12 --with pywinpty --with pyte python docs/tui-next/tests/conpty.py
```
