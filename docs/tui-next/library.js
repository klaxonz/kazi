// group, label, contract, state examples, renderer, constraint
// Examples are rectangular regions of actual frames, not reimplemented in CSS.
const patterns = {
  Composer:["输入与导航","输入区","上沿交代下一次提问会用到的设置。输入文字、问题和回答从同一列开始。","long long_draft idle draft progress","dock::Dock","两行起步，输入时收起行尾提示。独立单栏页可在本地试写，换行时向上生长。等待授权时收起输入区。"],
  Signature:["输入与导航","品牌字标","首页保留方块字标。宽屏将波纹收在字标下方，为最近会话留出独立一列。","idle idle:0","brand::signature + wave","字标为 26 列、5 行。波纹使用 2 × 4 点阵字符。ASCII 模式只保留字符字标和产品名。"],
  WorkspaceHeader:["输入与导航","工作区标题","会话名与切换入口固定在左，右侧按宽度显示路径或改动与费用。","idle progress progress:0","shell::header","主栏在 100 列起两侧留 4 列，最多 116 列。超过 24 行时顶部留一行。待确认时保留位置，隐藏无关导航。"],
  RecentSessions:["输入与导航","最近会话","标题和时间在同一行。宽屏将摘要放在标题下方，缩窄时再移到标题旁。","idle idle:0","shell::welcome","100 × 30 起左右排布，整个欢迎区最多 112 列。60 列保留标题和时间。"],
  Query:["输入与导航","筛选行","在对话里查找，沿用原来的输入行和阅读列。查找结果直接标记在上下文里。","find_parallel find_serial:1 search prompts sessions","conversation::replay / input::dock / picker::lists","左侧保留查询和光标，右侧显示当前位置与命中总数。方向键切换，Enter 定位，Esc 退出。"],
  SavedDraft:["输入与导航","保留的草稿","打开命令面板或查找后，草稿变为可返回的低强调预览。","palette search:0","input::dock","暂时移除输入焦点。退出时恢复原有光标，不把查询文字带回草稿。"],
  KeyStrip:["输入与导航","操作提示","按操作优先级排列键位，首先展示决定、返回和必要的安全出口。","review_changes permissions exit_draft commands:0","kit::Sheet::actions","键位和标签视作同一个点击区域。整项放不下就收起，保留其按键绑定。"],
  KeyMap:["输入与导航","快捷键索引","按键和说明分列。完整帮助容纳不适合长期驻留在状态行的操作。","help help_commands","reader::info","命令与键位共用起点，Tab 切换，Esc 返回。"],
  UserTurn:["对话与工具","用户消息","提问首行前有一个小箭头，正文略加粗。续行跟文字对齐，省去发言人标签。","long_8:0 long:3 working:0","conversation::question","与输入文字同列，距主区左边 2 格。短句只占 1 行，长句按可用列宽折行。"],
  Reply:["对话与工具","助手回答","回答直接排在主背景上，与提问左对齐。回复里的命令单独一行。","long:1 progress completed interrupted","conversation::answer","段内换行连续。同一轮的两条消息之间空 1 行，下一轮提问前空 2 行。"],
  ToolGroup:["对话与工具","工具摘要","按并发状态或操作类型归组，失败与停止单独计数。","progress groups parallel","work::workspace / activity::tools","计数以实际调用为单位。取消、拒绝、未开始不计入失败。"],
  ToolRows:["对话与工具","调用明细","成功调用一行带过，失败时就地给出一行可追踪的诊断。","parallel expanded groups","activity::tools","操作、路径、状态分列对齐。不要用并发调用时间之和表示用户等待的时间。"],
  CommandOutput:["对话与工具","命令输出","命令左对齐，状态和耗时放在行末。预览保留最新几行，结束后以正式结果替换。","run_suite run_log:1 progress shell progress:0","conversation::replay / work::command","单栏回放默认显示两行日志。Tab 在原处展开，Esc 停止，已写入的改动保留。"],
  WorkspaceRail:["对话与工具","工作区侧栏","把会反复检查的状态集中到右侧，主列只保留正在阅读的内容。","sidebar","work::rail","默认收起。满 116 列、26 行时按 Ctrl+B 展开，宽 30 至 36 列。收起后计划与队列回到主列。"],
  PlanLine:["对话与工具","当前步骤","单栏时只显示完成数、当前步骤和查看全部的入口。","progress working","work::workspace","完成数在前，正在做的事紧跟其后。进度线只在侧栏出现。"],
  QueueLine:["对话与工具","队列摘要","暂停状态和正在等待的消息不能与草稿混在一起。","progress followups","work::workspace / activity::queue","单栏执行时固定在输入上方。中断时保留暂停总数和管理入口。"],
  StatusLine:["对话与工具","状态行","左边是模型、请求档位和权限，右边是上下文已用量、上限和百分比。","long long:0 long_draft run_suite long_7:1 find_parallel","dock::session / dock::expand","108 列起目录和分支移到两组之间。Shift+Tab 换档，Ctrl+P 选权限，? 查看常用键。展开时保留整行会话信息。"],
  Latest:["对话与工具","最新消息","回看时显示下方还有几轮，按 End 回到末尾。","long_7 browse","conversation::transcript / reader::browse","窗口缩放时保持当前轮次，按消息折行后的实际高度重新排版。"],
  ReviewNotice:["审查与反馈","待审查提示","在写入发生前说明待审查数量，并给出进入文件列表的入口。","working working:0","work::workspace","显示拟改动状态。只有收到写入结果后才可以显示已修改。"],
  FileList:["审查与反馈","文件选择","将当前预览目标和应用范围分开。文件名切换预览，复选框单独控制写入。","review_changes review_one:0 review_none:0","review::patch","110 列起放左侧，紧凑时移到上方。空选时撤下应用操作。"],
  Patch:["审查与反馈","补丁预览","行号、正负号、行底色三层提示，单色模式也能读清增删。","diff diff_two diff:4 diff_plain","review::patch + compare","140 列起并排对照修改前后。删除行使用旧行号，新增与上下文行使用新行号。切换文件保留操作区。"],
  ApprovalHeader:["审查与反馈","审批标题","用具体动词说明请求。标题与任务号同一行，Pending 表示尚未运行。","approval risk:0","review::approval","不在审批前展示进程耗时。任务编号不能替代执行内容。"],
  RiskSummary:["审查与反馈","风险摘要","审批所需的命令、执行位置与可能后果并置。","risk approval","review::approval","风险说明写出影响对象和动作。真实命令过长时应换行或滚动，不能静默截断。"],
  DecisionList:["审查与反馈","授权选项","初始无选择。只有明确选定后，Enter 才能提交决定。一次性与会话授权分开。","approval allow deny","review::approval","普通拒绝与附理由拒绝分开。Esc 拒绝，不能回落为默认允许。"],
  Confirm:["审查与反馈","确认面板","标出对象、损失范围和能保留的内容，再展示操作。","undo exit_draft","picker::confirm","撤销文件不截断对话。退出时对未发送内容给出保存范围，默认保留现场。"],
  Receipt:["审查与反馈","任务回执","验证结果优先于文件统计。通过回执直接进入补丁、历史或撤销预览。","completed completed:0","work::report","检查命令、测试结果和耗时同一行。文件与复查入口按组排列。"],
  FailureNote:["审查与反馈","错误反馈","错误先解释发生了什么，再给出可执行的下一步。","failure interrupted","activity::problem","无输出可以重试。已有输出时先复查，避免重复副作用。"],
  RetryStatus:["审查与反馈","重试状态","退避倒计时和次数占用固定位置，避免在对话中反复追加消息。","retrying","activity::problem","倒计时从真实重试事件读取。设计稿冻结在第二次重试。"],
  Notice:["审查与反馈","短反馈","成功反馈不与任务正文竞争。复制后复用一行，跨页结果明确说明保留内容。","copied saved undone","reader::browse / picker::result","临时提示不改变任务状态，模拟操作不会改动系统剪贴板或文件。"],
  ChoiceList:["选择与阅读","选择列表","同一个光标和行底纹用于命令、模型、会话和历史，当前值另有文字标记。","commands models permissions scope queue_live","kit::Sheet::option","预览焦点与已应用状态独立。空间不足时保留任务名和当前值，再裁掉次要说明。"],
  SelectionDetail:["选择与阅读","选择说明","在决定前展示选中项的影响和作用范围。","permissions scope:0 models:0","picker::lists","100 列起置于列表右侧。窄屏移到列表下方，不覆盖底部操作。"],
  EmptyState:["选择与阅读","空结果","无结果时保留关键词、清空入口和原草稿。","nohits","input::dock","Enter 不能意外发送原草稿。Ctrl+U 清空查询，Esc 退出。"],
  Code:["选择与阅读","代码块","区分语法、行号与搜索命中。原文不含工具栏、提示或行号。","reading reader code_plain","reader::code","内联保留 Open 与 Copy，全文阅读可开关行号，命中同时加下划线。"],
  DataTable:["选择与阅读","数据表格","列宽不足时转换为字段和值，数字保留单位。","reading reading:0 performance","reader::reading / reader::info","中英混排使用显示宽度。用量表缺少价格时显示 Unpriced。"],
  RawOutput:["选择与阅读","原始输出","将原始响应和界面生成的解释分开，保留缩进和换行。","diagnostic","reader::info","原文阅读保持独立，回到上一层后恢复原选择。"],
  Meter:["选择与阅读","用量指示","数值是主信息，旁边的进度线供快速扫读。","performance performance:0","kit::Sheet::bar","同时显示已用、总量和百分比。未知总量时不显示估算进度。"]
};
const guides = {
  refinements:["设计评审","本轮调整","两组画面使用相同的尺寸和配色，样例内容各自独立。点击「程序现版」或「交互稿」查看整屏。"],
  colors:["视觉规范","语义色板","切换右上角主题，查看同一组角色在不同配色下的变化。"],
  grids:["视觉规范","版式与断点","选取真实浏览、执行和审查场景，对照字符宽度变化后的布局。"],
  typography:["视觉规范","字形与层级","整个终端只用一个字号。层级来自字重、缩进、留白与字形。"],
  behavior:["视觉规范","交互与安全","所有演示都只切换离线样稿。后续接入时，应继续由现有业务状态决定真实授权与写盘。"]
};
function crop(rows,[x,y,w,h]){
  return rows.slice(y,y+h).map(line=>{
    const cells=[];let at=0;
    for(const [v,n,...style] of line){
      const a=Math.max(x,at),b=Math.min(x+w,at+n);
      if(a<b){
        // Part boundaries may cut through empty space, never a double-width glyph.
        const text=at===a&&at+n===b?v:v.slice(a-at,v.length-(at+n-b));
        cells.push([text,b-a,...style]);
      }
      at+=n;
    }
    return cells;
  });
}
function specimen(key,mode,part,source="scenes",labelText){
  const [rows,,boxes]=sceneFrame(key,mode,source);
  const [w,h]=data.sizes[mode];
  const bounds=part?boxes.findLast(b=>b[4]===part):[0,0,w,h];
  if(!bounds)throw Error(part+" missing in "+key);
  const section=el("section","spec");
  const label=el("div","caption");
  const jump=el("button",null,labelText||nameOf(key));
  jump.append(icon("arrow"));
  jump.onclick=()=>{size=mode;inspect=false;go(source,key)};
  label.append(jump,el("code",null,bounds[2]+" × "+bounds[3]));
  const block=el("div","surface");
  const node=el("div","terminal");
  node.dataset.w=bounds[2];node.dataset.h=bounds[3];
  paintLines(node,crop(rows,bounds));
  if(part&&bounds[2]<55)block.classList.add("small");
  block.append(node);section.append(label,block);
  return section;
}
function scaleSamples(){
  const samples=Array.from($("doc").querySelectorAll(".terminal"),n=>{
    const p=n.parentNode, padding=parseFloat(getComputedStyle(p).paddingLeft);
    const cw=(p.clientWidth-padding*2)/Number(n.dataset.w);
    return [n,Number(n.dataset.w),Number(n.dataset.h),Math.max(4,Math.min(9.75,Math.floor(cw*64)/64))];
  });
  scaleGroup(samples);
}
function ratio(a,b){
  function luminance(v){
    const [r,g,b]=[v>>16,(v>>8)&255,v&255].map(c=>{
      c/=255;return c<=.04045?c/12.92:((c+.055)/1.055)**2.4;
    });
    return .2126*r+.7152*g+.0722*b;
  }
  const l=luminance(a),m=luminance(b);
  return (Math.max(l,m)+.05)/(Math.min(l,m)+.05);
}
function colors(doc){
  const labels=["主背景","分区底","输入底","选中底","分隔线","正文","次要信息","辅助信息","焦点与键位","信息与代码","通过与新增","等待与风险","失败与删除","新增底","删除底","风险底","强调底上的字","波纹暗部","波纹中间色","波纹亮部"];
  const shades=data.themes[theme];
  const grid=el("div","swatches");
  for(const [i,v] of shades.entries()){
    const cell=el("section","swatch");
    const sample=el("div","paint");
    const bg=([0,1,2,3,13,14,15].includes(i)), hex="#"+v.toString(16).padStart(6,"0").toUpperCase();
    const foreground=bg?5:i,background=i===16?8:bg?i:0;
    sample.style.background=hex;
    if(i!==4&&i<17){
      sample.style.color="var(--"+data.roles[bg?5:background]+")";
      sample.textContent="Aa";
      sample.append(el("small",null,ratio(shades[foreground],shades[background]).toFixed(2)+" ∶ 1"));
    }
    const body=el("div","swatchlabel");
    body.append(el("b",null,labels[i]),el("code",null,data.roles[i]+"   "+hex));
    cell.append(sample,body);grid.append(cell);
  }
  doc.append(grid);
}
function notes(doc,items){
  const table=el("div","rules");
  for(const [key,value] of items){
    const line=el("div");line.append(el("b",null,key),el("p",null,value));table.append(line);
  }
  doc.append(table);
}
function showSample(key){
  const page=el("article"), intro=el("div","intro"), def=(tab==="components"?patterns:guides)[key];
  const heading=el("h1",null,def[1]);
  if(tab==="components")heading.append(el("code",null,key));
  intro.append(heading,el("p",null,def[2]));page.append(intro);
  if(tab==="components"){
    const examples=el("div","examples");
    for(const item of def[3].split(" ")){
      const [scene,mode=3]=item.split(":");
      const compact=matchMedia("(max-width:630px)").matches&&!item.includes(":")&&sceneFrame(scene,0)[2].some(b=>b[4]===key);
      examples.append(specimen(scene,compact?0:+mode,key));
    }
    page.append(examples);
    notes(page,[["布局约束",def[5]],["Rust 入口",def[4]]]);
  }else if(key==="refinements"){
    const cases=[
      ["long",1,"单栏里分清每一轮问答","提问、回复和输入沿同一列排。段内换行连续，消息之间空一行，新问题前空两行。按 ↑ 回看，End 回到最新一轮。"],
      ["progress",1,"运行时先看当前命令","已完成的步骤收在一行。按 Tab 回看步骤，按 Ctrl+O 展开输出，运行状态不变。"],
      ["review_changes",0,"把预览和写入范围分开","用方向键看另一个文件，再按空格。只有勾选变化时，写入数量和增删统计才变。"],
      ["risk",0,"让授权范围和后果同屏","命令和目录放在一起。首次回车不会批准，按 r 查看拒绝理由，Esc 退回。"],
      ["commands",1,"让说明靠近命令","命令和用途按两列左对齐。上下键移动，Enter 只补全，Esc 取回原草稿。"],
      ["settings",1,"移动光标时先看影响","当前值留在列表里，说明跟随选择。进入权限页后试着上下移动，观察 Current 的位置。"],
      ["completed",1,"检查结果紧跟命令","检查、文件和复查入口相邻。按 d 查看差异，切换文件后用 Esc 回到回执。"]
    ];
    for(const [scene,mode,title,note] of cases){
      const block=el("section","revision");
      block.append(el("h2",null,title),el("p",null,note));
      const pair=el("div","pair");
      pair.append(specimen(scene,mode,null,"app","程序现版"),specimen(scene,mode,null,"scenes","交互稿"));
      block.append(pair);page.append(block);
    }
  }else if(key==="colors"){
    colors(page);
    notes(page,[["对比度","色值与 Ratatui 共用。底色以正文为对照，前景色以主背景为对照，onFocus 以 focus 为对照。文字目标至少 4.5∶1，装饰和分隔线不传递唯一信息。"],["单色模式","使用 ASCII、缩进、强调和动作名称。此处以黑白示意，实际终端的颜色由用户配置决定。"]]);
  }else if(key==="grids"){
    notes(page,[["60 × 20 / 80 × 24","标题一行，审查与列表改成上选下读。窄屏先保留队列总数与队首，输入框占 2 行。"],["100 × 30","首页、会话和设置左右分栏。文件审查仍上下排列，对话保留单列。"],["120 × 34 及以上","110 列起文件和补丁左右分栏，116 列起可展开工作区，侧栏占 30 至 36 列。140 列起并排比较修改前后。"],["160 × 44 / 210 × 57","单栏对话和输入区最大宽度 144 列，居中排布。欢迎内容和选择列表最多 112 列，授权面板最多 80 列。输入区随主列伸缩。"]]);
    for(const k of ["long","progress","review_changes","sessions"]){
      const pair=el("div","pair");pair.append(specimen(k,0),specimen(k,3));page.append(pair);
    }
  }else if(key==="typography"){
    page.append(specimen("idle",3,"Signature"));
    notes(page,[["等宽网格","终端字号由使用者选择。正文与行号沿同一基线排列，中文通常占 2 列，不能按字节长度截断。"],["一级","风险标题和当前步骤用粗体。提问和回答省去署名，正文与输入区对齐。用底纹标记当前行，用短轨提示输入或运行状态。"],["二级","正文使用 text。操作结果附带状态词或正负号，搜索命中增加下划线。"],["三级","路径、计数和时间使用 sub 或 muted。整组工具之间留一行，组内明细紧排。"],["ASCII","完成 +，失败 x，运行 >，等待 o，风险 !，工具组 > 或 v。用户输入和中文内容保留原文。"]]);
    for(const [k,n] of [["working","UserTurn"],["progress","Reply"],["search","ChoiceList"],["reader","Code"]])page.append(specimen(k,3,n));
  }else{
    notes(page,[["发现与提交","Tab 插入示例，Enter 才发送。选择缩写时先补全。查找、预览和返回都保留原草稿。"],["命令审批","没有默认选项。键位 y 只允许一次，a 只记住本会话的精确命令，n 和 Esc 拒绝，r 说明理由。"],["文件审查","选中预览和勾选写入分开。未勾选任何文件时不能应用。外部冲突时必须重新读取或明确覆盖。"],["中断与重试","无输出时可直接重试。已执行工具或有部分结果时先复查。队列首项重试不恢复其余任务。"],["回退与退出","先选消息，再核对恢复范围。私有草稿不能被默认写盘，退出时须区分保留、保存、丢弃。"]]);
    for(const k of ["risk","conflict"])page.append(specimen(k,3));
  }
  $("doc").replaceChildren(page);$("doc").scrollTo(0,0);scaleSamples();
}
