// group, label, contract, state examples, renderer, constraint
// Examples are rectangular regions of actual frames, not reimplemented in CSS.
const patterns = {
  Composer:["输入与导航","输入区","新会话和对话共用底部输入区，多行输入向上展开。空闲时发送新任务，运行时进入队列，审批期间把决策权交给审批区。","idle draft progress followups","shell::composer","常规占 5 行，紧凑占 3 行。左轨表示输入焦点，末行容纳权限、模型、上下文和当前动作。"],
  Signature:["输入与导航","品牌字标","首页用半格方块拼出字标，点阵波纹只在首次输入前占用空间。","idle idle:0","brand::signature + wave","字标为 26 列、5 行。波纹使用 2 × 4 点阵字符。ASCII 模式只保留字符字标和产品名。"],
  WorkspaceHeader:["输入与导航","工作区标题","让路径、会话名与切换入口始终能被定位。","idle progress progress:0","shell::header","从终端第一行开始，与对话、输入区共用完整列宽。宽度不足时右端仅保留 Ctrl+R。"],
  RecentSessions:["输入与导航","最近会话","用一行区分收藏、标题、摘要和最后活跃时间。未发送的草稿不出现在摘要中。","idle idle:0","shell::welcome","首次启动无记录时省略整组。紧凑状态先隐藏摘要，再减少到两行记录。"],
  Query:["输入与导航","筛选行","查询与草稿独立。更换筛选条件不改变原来的编辑位置。","search prompts sessions","input::dock / picker::lists","左侧固定查询提示和光标，右侧预留结果数。输入后先更新列表，不执行命令。"],
  SavedDraft:["输入与导航","保留的草稿","打开命令面板或查找后，草稿变为可返回的低强调预览。","palette search:0","input::dock","暂时移除输入焦点。退出时恢复原有光标，不把查询文字带回草稿。"],
  KeyStrip:["输入与导航","操作提示","按操作优先级排列键位，首先展示决定、返回和必要的安全出口。","review_changes permissions exit_draft commands:0","kit::Sheet::actions","键位和标签视作同一个点击区域。整项放不下就收起，保留其按键绑定。"],
  KeyMap:["输入与导航","快捷键索引","按键和说明分列。完整帮助容纳不适合长期驻留在状态行的操作。","help help_commands","reader::info","命令与键位共用起点，Tab 切换，Esc 返回。"],
  UserTurn:["对话与工具","用户消息","用窄轨、浅底和 You 标出新一轮，消息和发言人共用一行。","progress working:0","shell::question","常规留上下各 1 行。紧凑时只占 1 行，保留发言人。"],
  Reply:["对话与工具","助手回答","先给出可读结论，再展开工具证据。正文直接排在画布上。","progress completed interrupted","shell::answer","只强调回答起点。正文使用 text，工具细节使用 sub 或 muted。"],
  ToolGroup:["对话与工具","工具摘要","按并发状态或操作类型归组，失败与停止单独计数。","progress groups parallel","work::workspace / activity::tools","计数以实际调用为单位。取消、拒绝、未开始不计入失败。"],
  ToolRows:["对话与工具","调用明细","成功调用一行带过，失败时就地给出一行可追踪的诊断。","parallel expanded groups","activity::tools","操作、路径、状态分列对齐。不要用并发调用时间之和表示用户等待的时间。"],
  CommandOutput:["对话与工具","命令输出","真实进程开始后再显示耗时。预览只呈现收到的行，结束后以正式结果替换。","progress shell progress:0","work::command","命令和结果同框，右侧固定状态或耗时。空间不足时从较早的输出开始裁减。"],
  WorkspaceRail:["对话与工具","工作区侧栏","把会反复检查的状态集中到右侧，主列只保留正在阅读的内容。","progress","work::rail","执行预设在 116 列以上展开，宽 30 至 36 列。紧凑视图改用 PlanLine 与 QueueLine。"],
  PlanLine:["对话与工具","当前步骤","单栏时只显示完成数、当前步骤和查看全部的入口。","focus working","work::workspace","保留当前步骤的动词和数值。进度线仅辅助理解，不单靠颜色表达。"],
  QueueLine:["对话与工具","队列摘要","暂停状态和正在等待的消息不能与草稿混在一起。","focus followups","work::workspace / activity::queue","单栏执行时固定在输入上方。中断时保留暂停总数和管理入口。"],
  StatusLine:["对话与工具","状态行","运行时给实际动作和停止键让位，结束后恢复查找与会话入口。","progress working completed","work::workspace","长度不足时隐藏次要提示，保留操作主体与 Esc。"],
  Latest:["对话与工具","最新消息","回看历史时，新增数量占据独立的末端位置。","browse","reader::browse","返回最新消息后才重新跟随输出。折行变化不能增加数字。"],
  ReviewNotice:["审查与反馈","待审查提示","在写入发生前说明待审查数量，并给出进入文件列表的入口。","working working:0","work::workspace","显示拟改动状态。只有收到写入结果后才可以显示已修改。"],
  FileList:["审查与反馈","文件选择","将当前预览目标和应用范围分开。文件名切换预览，复选框单独控制写入。","review_changes review_one:0 review_none:0","review::patch","110 列起放左侧，紧凑时移到上方。空选时撤下应用操作。"],
  Patch:["审查与反馈","补丁预览","行号、正负号、行底色三层提示，单色模式也能读清增删。","diff diff_two diff:4 diff_plain","review::patch + compare","140 列起并排对照修改前后。删除行使用旧行号，新增与上下文行使用新行号。切换文件保留操作区。"],
  ApprovalHeader:["审查与反馈","审批标题","必须先声明正在等待决定，并展示请求所属的任务。","approval risk:0","review::approval","不在审批前展示进程耗时。任务编号不能替代执行内容。"],
  RiskSummary:["审查与反馈","风险摘要","审批所需的命令、执行位置与可能后果并置。","risk approval","review::approval","风险说明写出影响对象和动作。真实命令过长时应换行或滚动，不能静默截断。"],
  DecisionList:["审查与反馈","授权选项","初始无选择。只有明确选定后，Enter 才能提交决定。一次性与会话授权分开。","approval allow deny","review::approval","普通拒绝与附理由拒绝分开。Esc 拒绝，不能回落为默认允许。"],
  Confirm:["审查与反馈","确认面板","标出对象、损失范围和能保留的内容，再展示操作。","undo exit_draft","picker::confirm","撤销文件不截断对话。退出时对未发送内容给出保存范围，默认保留现场。"],
  Receipt:["审查与反馈","任务回执","验证结果优先于文件统计。通过回执直接进入补丁、历史或撤销预览。","completed completed:0","work::report","保留任务号、耗时、实际变更和检查结果。普通问答不需要额外回执。"],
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
function specimen(key,mode,part){
  const [rows,,boxes]=sceneFrame(key,mode);
  const [w,h]=data.sizes[mode];
  const bounds=part?boxes.findLast(b=>b[4]===part):[0,0,w,h];
  if(!bounds)throw Error(part+" missing in "+key);
  const section=el("section","spec");
  const label=el("div","caption");
  const jump=el("button",null,nameOf(key));
  jump.append(icon("arrow"));
  jump.onclick=()=>{size=mode;go("scenes",key)};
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
  for(const n of $("doc").querySelectorAll(".terminal")){
    const p=n.parentNode, padding=parseFloat(getComputedStyle(p).paddingLeft);
    const cw=(p.clientWidth-padding*2)/Number(n.dataset.w);
    scale(n,Number(n.dataset.w),Number(n.dataset.h),Math.max(4,Math.min(9.75,Math.floor(cw*64)/64)));
  }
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
  }else if(key==="colors"){
    colors(page);
    notes(page,[["对比度","色值与 Ratatui 共用。底色以正文为对照，前景色以主背景为对照，onFocus 以 focus 为对照。文字目标至少 4.5∶1，装饰和分隔线不传递唯一信息。"],["单色模式","使用 ASCII、缩进、强调和动作名称。此处以黑白示意，实际终端的颜色由用户配置决定。"]]);
  }else if(key==="grids"){
    notes(page,[["60 × 20 / 80 × 24","标题一行，内容尽量用满。审查与列表改成上选下读，队列只预览第一项。"],["100 × 30","查找与设置开始左右分栏，文件审查仍上下排列。对话保留单列。"],["120 × 34 及以上","110 列起文件和补丁左右分栏，116 列起可展开工作区，侧栏占 30 至 36 列。140 列起并排比较修改前后。"],["160 × 44 / 210 × 57","顶栏和单栏对话分别用满 160 或 210 列。210 列打开侧栏时，对话与输入区共用左侧 171 列。"]]);
    for(const k of ["progress","review_changes","sessions"]){
      const pair=el("div","pair");pair.append(specimen(k,0),specimen(k,3));page.append(pair);
    }
  }else if(key==="typography"){
    page.append(specimen("idle",3,"Signature"));
    notes(page,[["等宽网格","终端字号由使用者选择。正文与行号沿同一基线排列，中文通常占 2 列，不能按字节长度截断。"],["一级","问题、风险标题和当前步骤使用粗体。只给当前焦点一条短轨或一行底纹。"],["二级","正文使用 text。操作结果附带状态词或正负号，搜索命中增加下划线。"],["三级","路径、计数和时间使用 sub 或 muted。整组工具之间留一行，组内明细紧排。"],["ASCII","完成 +，失败 x，运行 >，等待 o，风险 !，工具组 > 或 v。用户输入和中文内容保留原文。"]]);
    for(const [k,n] of [["working","UserTurn"],["progress","Reply"],["search","ChoiceList"],["reader","Code"]])page.append(specimen(k,3,n));
  }else{
    notes(page,[["发现与提交","Tab 插入示例，Enter 才发送。选择缩写时先补全。查找、预览和返回都保留原草稿。"],["命令审批","没有默认选项。键位 y 只允许一次，a 只记住本会话的精确命令，n 和 Esc 拒绝，r 说明理由。"],["文件审查","选中预览和勾选写入分开。未勾选任何文件时不能应用。外部冲突时必须重新读取或明确覆盖。"],["中断与重试","无输出时可直接重试。已执行工具或有部分结果时先复查。队列首项重试不恢复其余任务。"],["回退与退出","先选消息，再核对恢复范围。私有草稿不能被默认写盘，退出时须区分保留、保存、丢弃。"]]);
    for(const k of ["risk","conflict"])page.append(specimen(k,3));
  }
  $("doc").replaceChildren(page);$("doc").scrollTo(0,0);scaleSamples();
}
