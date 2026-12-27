# Kazi 终端界面对照

用浏览器打开[程序界面](index.html#app/idle)或[交互原型](index.html#idle)，按 `Shift+X` 切换，同一场景的尺寸、主题和字形保持不变。另有[实装预览](../tui/preview.png)、[审批与文件审阅](../tui/review.png)及[设计稿预览](preview.png)。

- **程序界面**来自主程序的 `Screen::draw`。每个场景使用固定样例数据，逐格保留前景、底色、字重与显示宽度。此页只读，实际操作请运行 `kazi chat`。
- **交互原型**可以按预设路径演示，使用示例编号与结果。这里的场景说明和点击区域用于演示。浏览器不会连接模型、执行命令、写入文件或读取用户会话。
- **组件库与视觉规范**说明设计意图。正式的 [Rust 组件库](../../src/agent/tui/ui/mod.rs)、[接入方法和布局规则](../tui/DESIGN.md)与[程序快照](../tui/README.md)随应用维护。

## 在交互原型中走一遍主流程

| 想检查什么 | 操作与可见结果 |
| --- | --- |
| 从哪里开始 | [新会话](index.html#idle)在顶部展示最近记录，输入区固定在底部。按 Tab 填入示例，Enter 进入分析。 |
| 写入的范围 | 再按 Enter 进入[审查](index.html#review_changes)。上下键切换预览，空格改变勾选，n 清空，a 全选。空选时不提供应用。 |
| 命令有没有启动 | 全选后按 Enter 到[审批](index.html#approval)。再按 Enter 不提交。方向键选择后才可确认，y 仅同意本次，n 或 Esc 拒绝，r 填写示例理由。另可查看[高风险命令](index.html#risk)。 |
| 运行期间怎么查看进度 | [执行中](index.html#progress)按 Ctrl+B 比较单栏和工作区。点文件看补丁，点队列看目标模型。方向右键进入完成回执。 |
| 能否查清改动 | [完成回执](index.html#completed)按 d 查看补丁，按 [ 或 ] 换文件，n 切换行号。Esc 回到回执。撤销前还要看范围。 |
| 出错后的去向 | 对照[请求失败](index.html#failure)、[输出中断](index.html#interrupted)和[中断队列](index.html#queue)。已经产生结果时先复查，不直接重发。 |
| 返回是否丢失内容 | [搜索](index.html#search)按 Ctrl+E 预览，Esc 退回查找，再按 Esc 看恢复的草稿。[回退](index.html#rewind)先选问题，再选对话、文件或两者。 |

页面顶部的**总览**提供 50 个场景缩略图。左右方向键翻页，P 进入演示，I 标注组件，Z 切换原始字号，Shift+T 换主题。当前画面占用小写快捷键时可用大写。浏览器会占用部分终端键位，直接点文字或从目录进入相同场景。蓝色标注可点进组件规范，示例标题可返回整屏。进入终端原型后按 q 退出。

## 版式决策

1. **首页和对话共用底部输入区。** 第一行显示目录和会话名，字标、波纹及最近会话从上往下排列。进入对话后，消息取代欢迎内容。单行输入位置不变，多行草稿向上展开。最后一行显示快捷键。
2. **任务、操作和结果分层。** 用户消息有浅底，回答排在原底色上。工具按动词、对象和结果对齐。运行期间只保留最新输出，结束后以检查状态、变更文件和复查入口收尾。
3. **临时查找贴近输入，大量内容独立阅读。** 命令、文件、参数和搜索共用筛选行。会话、设置、任务历史和回退共用列表与说明。源代码、补丁使用整页。执行命令时，风险、目录与授权范围始终在同一视区。
4. **颜色只做辅助。** 石墨黑为默认提案。青柠色标焦点与操作，蓝色标代码信息，薄荷色表示成功和新增，琥珀色表示等待和风险，珊瑚色表示失败和删除。保留文字、符号、行号和下划线。另有纸白、Nord、Solarized、单色与 ASCII 回退。

| 网格或阈值 | 排布 |
| --- | --- |
| 60×20、80×24 | 单栏，首行保留目录和会话入口。执行时计划和队列压成单行。列表与补丁上下排列。 |
| 100×30 | 设置、任务和会话可左右看列表及详情。命令候选与原草稿仍各自占行。 |
| 110 列起 | 文件列表与补丁左右并排。复选框只控制应用范围，光标只控制预览。 |
| 116 列起 | 执行样例展开 30 至 36 列的工作区。保留 Ctrl+B 单栏切换。 |
| 140 列起 | 补丁以修改前、修改后对照显示。较高窗口额外显示本次修改的局部预览。 |
| 160×44、210×57 | 页面不留外边距。顶栏、单栏对话、输入区和整页工具分别使用 160 列或 210 列。 |

评审页有 7 档实际字符网格。终端演示选取能容纳的最大一档并居中。正式布局还会考虑实际可用高度、动态内容和已有偏好。原型示例选择 Review，程序保留原来的默认权限 Edit。

## 组件如何复用

[组件库](index.html#Composer)列出 36 个可检查的区域与状态组合。每个示例直接引用整屏中的区域，尺寸按列和行标注。切换主题时，页面与组件读取[同一组色值](src/theme.rs)。[视觉规范](index.html#colors)同时给出角色、色值、对比度、网格、字形和交互原则。

| 层次 | 当前可用的代码 | 原型中的职责 |
| --- | --- | --- |
| 色彩与基础绘制 | [theme.rs](src/theme.rs)、[kit.rs](src/kit.rs) | 20 个颜色角色、显示宽度、选择行、按键、点击区域、组件边界。每次绘制检查越界和文字覆盖。 |
| 终端输出 | [native.rs](src/native.rs) | `Preview` 实现 Ratatui 的 `Widget`，绘制时将语义色转换为终端颜色。 |
| 会话与编辑 | [brand.rs](src/brand.rs)、[shell.rs](src/shell.rs)、[input.rs](src/input.rs) | 页头、输入、提问、回答、筛选与草稿保留。 |
| 执行与反馈 | [work.rs](src/work.rs)、[activity.rs](src/activity.rs) | 任务进度、工具结果、命令输出、队列、错误、回执。 |
| 选择、审批、阅读 | [picker.rs](src/picker.rs)、[review.rs](src/review.rs)、[reader.rs](src/reader.rs) | 共享列表与说明，风险决策区，文件勾选与补丁，代码、表格和帮助。 |
| 评审工具 | [scenes.tsv](scenes.tsv)、[library.js](library.js)、[studio.js](studio.js) | 场景目录、组件用法、浏览器导航。以 `~` 开头的分组指向所属页面，不重复计入主场景。 |

原型和主程序共用[页面布局与侧栏分配](../../src/agent/tui/ui/layout.rs)、[tokens.rs](../../src/agent/tui/ui/tokens.rs) 与 [signature.rs](../../src/agent/tui/ui/signature.rs)。主程序使用自己的键盘、鼠标与状态管理，审批、冲突、撤销和回退保留请求身份、文件校验和事务逻辑。浏览器不参与真实授权。组件库当前作为 Kazi 内部模块维护。

## 构建与复核

直接看网页不需要安装任何依赖。独立的 Cargo 包不会进入主程序的依赖图。

从仓库根目录运行 `python docs/tui-next/build.py --check` 可以重新绘制两套画面，对照参考文本、场景目录和已打包的浏览器数据。检查只在构建目录生成临时文件，不改写参考文件。若已完成当前版本的采集，可加 `--frames target/tui-gallery` 复用。

确认改动符合预期后，按[评审方式](../tui/DESIGN.md)更新参考文本。下列命令可演示原型、检查组件、重新打包评审页。

```sh
cargo run --locked --manifest-path docs/tui-next/Cargo.toml -- progress
cargo test --locked --manifest-path docs/tui-next/Cargo.toml -- --nocapture
cargo clippy --locked --manifest-path docs/tui-next/Cargo.toml --all-targets -- -D warnings
python docs/tui-next/build.py --capture
```

[build.py](build.py) 通过 `--capture` 调用主项目的快照测试，读取 `target/tui-gallery` 下的终端格子，按行去重后写出 `application.js`。使用 `--frames <目录>` 可复用同版本的 `KAZI_TUI_FRAMES` 数据。不带参数时保留已有程序画面，仅重建原型数据 `frames.js` 并打包单文件 `target/kazi-ui.html`。浏览器需支持 `DecompressionStream`。用 `KAZI_PREVIEW_IMAGES=docs/tui` 运行下面的浏览器测试可刷新截图。

[契约测试](tests/contracts.rs) 对照当前仓库中的快照名称，检查所有预设的文字边界、区域、键位去向、颜色和单色字形。另用 Ratatui TestBackend 比较绘制结果。安装 Python Playwright 和 Chromium 的环境可运行以下浏览器检查。使用已有浏览器时可把 `KAZI_PREVIEW_CHROMIUM` 指向可执行文件。

```sh
python docs/tui-next/tests/studio.py
python docs/tui-next/tests/studio.py docs/tui-next/target/kazi-ui.html
```

程序界面与交互原型各有 50 个主场景、7 档尺寸。程序界面包含 4 套彩色主题的常规与 ASCII 字形，以及单色模式，共 3,150 份渲染结果。原型另有 65 个演示状态，共 1,610 份网格。浏览器按参考色显示单色模式，实际终端的默认颜色、字体和行距可能不同。
