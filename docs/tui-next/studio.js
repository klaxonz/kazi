"use strict";
const $ = id => document.getElementById(id);
const el = (tag,cls,value) => {
  const n = document.createElement(tag);
  if(cls) n.className = cls;
  if(value != null) n.textContent = value;
  return n;
};
const paths = {
  plain:"M4 5h16M4 10h10M4 15h16M4 20h12",
  chat:"M8 4h13v5H8zM3 14h12v5H3z",
  work:"M3 4h18v16H3zM14 4v16M6 8h5M6 12h3",
  previous:"M3 12a9 9 0 1 0 2.3-6M3 3v6h6M12 7v5l3 2",
  screen:"M3 4h18v16H3z M3 9h18 M7 6.5h.1 M10 6.5h.1 M7 12l3 2.5L7 17m6 0h4",
  grid:"M3 3h7v7H3z M14 3h7v7h-7z M3 14h7v7H3z M14 14h7v7h-7z",
  palette:"M14 21a9 9 0 1 1 7-10c.4 3.6-2 4.3-5.5 4-2-.3-2.7 1.1-1.2 2.8Q16.4 20 14 21Z M7.2 12h.1 M9.2 7.8h.1 M14 7h.1 M17 10.8h.1",
  keyboard:"M2 5h20v14H2z M5 9h.4m3 0h.4m3 0h.4m3 0h.4m3 0h.4M5 12h.4m3 0h.4m3 0h.4m3 0h.4m3 0h.4M8 15h8",
  play:"M6 3l14 9L6 21z",search:"M17 10a7 7 0 1 1-14 0 7 7 0 1 1 14 0 M15 15l6 6",
  panel:"M3 4h18v16H3z M9 4v16",monitor:"M3 4h18v13H3z M12 17v4 M7 21h10",
  inspect:"M9 4H4v5 M15 4h5v5 M9 20H4v-5 M15 20h5v-5 M9 9h6v6H9z",
  zoom:"M15 3h6v6 M3 15v6h6 M21 3l-7 7 M3 21l7-7",
  left:"M19 12H5m6-6-6 6 6 6",right:"M5 12h14m-6-6 6 6-6 6",down:"M6 9l6 6 6-6",
  arrow:"M9 6l6 6-6 6", close:"M6 6l12 12M6 18 18 6",
  box:"M12 2 3 7v10l9 5 9-5V7z M3 7l9 5 9-5 M12 12v10 M7.5 4.5l9 5",
  info:"M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0 M12 11v5 M12 7.5v.3",
  idle:"M3 11 12 3l9 8v9h-6v-6H9v6H3Z", draft:"M4 16 17 3l4 4L8 20l-5 1z M14 6l4 4",
  commands:"M4 6l6 6-6 6 M13 18h7", mentions:"M16 12a4 4 0 1 1-8 0 4 4 0 1 1 8 0v1a3 3 0 0 0 6 0v-1a10 10 0 1 0-6 9",
  progress:"M2 12h5l3-8 4 16 3-8h5", approval:"M12 2l8 3v6q0 7-8 11-8-4-8-11V5z M8 11l3 3 5-5",
  review_changes:"M4 4h16v16H4z M12 4v16 M6 10h4 M14 14h4 M16 12v4",diff:"M4 4h16v16H4z M7 9h4 M9 7v4 M13 15h4",
  completed:"M21 12a9 9 0 1 1-9-9 M8 11l4 4 9-10",queue:"M4 6h16 M4 12h16 M4 18h11",
  reading:"M3 5q5-2 9 1 4-3 9-1v15q-5-2-9 0-4-2-9 0z M12 6v14",
  sessions:"M4 4h16v12H9l-5 4z M8 8h8m-8 4h5",failure:"M12 3 2 20h20z M12 10v4m0 3v.1",
  settings:"M3 6h6m4 0h8M3 12h12m4 0h2M3 18h4m4 0h10 M9 4h4v4H9z M15 10h4v4h-4z M7 16h4v4H7z",
  branch_point:"M5 5a2 2 0 1 0 4 0 2 2 0 1 0-4 0 M5 19a2 2 0 1 0 4 0 2 2 0 1 0-4 0 M15 5a2 2 0 1 0 4 0 2 2 0 1 0-4 0 M7 7v10m10-10q0 6-10 6",
  tasks:"M6 4h12v16H6z M9 9h6m-6 4h6m-6 4h3",back:"M4 4v6h6M4 10a9 9 0 1 1 2 8",
  other:"M6 4h12v16H6z M9 9h6m-6 4h4", help:"M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0 M9 9a3 3 0 1 1 4 3q-1 .5-1 2m0 3v.2",
};
const alias={arguments:"commands",palette:"grid",prompts:"search",nohits:"search",receipt:"completed",permissions:"approval",conflict:"failure",reader:"screen",shell:"commands",groups:"grid",parallel:"panel",working:"progress",models:"box",session_switch:"sessions",rewind:"back",undo:"back",retrying:"back",recovered:"completed",performance:"progress",exit_draft:"draft"};
function icon(key,n=el("i")){
  const d=paths[alias[key]||key]||paths.other;
  n.innerHTML='<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="'+d+'"/></svg>';
  return n;
}
document.querySelectorAll("[data-icon]").forEach(n=>icon(n.dataset.icon,n));
let data, application, scenes, index, id="idle", tab="scenes", size=3, theme=0, ascii=false, inspect=false, zoom=false;
const single=document.body.hasAttribute("data-flow");
let layout="plain", focusStudy=document.body.dataset.start==="long";
let automatic=true, portraitHeight=0, secondFile=false, panel="", preset=0, modelIndex=0, modeIndex=0;
// Keep the layout comparison at its original size when a conversation
// opens a search result, a patch or a command. The layout buttons take the
// reader straight back to the originating turn.
const studyOrigin=()=>stack.findLastIndex(k=>parentId(k)==="long");
const inStudy=()=>tab==="scenes"&&(current()==="long"||!single&&focusStudy&&studyOrigin()>=0);
const inFlow=()=>single&&focusStudy&&tab==="scenes";
const autoFit=()=>automatic&&(inFlow()||focusStudy&&inStudy());
let bookmark="long";
function openFlow(key){
  // Let Enter act on the terminal after switching from a toolbar button.
  if($("flow").contains(document.activeElement))document.activeElement.blur();
  stack.length=0;
  const pages={long:bookmark,progress:"run_suite",completed:"suite_passed",search:"find_parallel"};
  if(key!=="long")stack.push(bookmark);
  go("scenes",pages[key],false);
}
function bestGrid(){
  if(!autoFit())return false;
  const desk=$("stage"), css=getComputedStyle(desk);
  const aw=Math.max(1,desk.clientWidth-2*parseFloat(css.paddingLeft));
  const ah=Math.max(1,desk.clientHeight-2*parseFloat(css.paddingTop));
  let best=-Infinity, chosen;
  for(const [w,h] of data.sizes.concat(data.portrait)) {
    const cw=Math.min(aw/w,ah/(h*2+2),12);
    const coverage=(cw*w/aw)*(cw*(h*2+2)/ah);
    // Avoid shrinking text to fit a wide grid in a narrow side pane.
    // A large empty margin on either side of a 116-column transcript
    // shouldn't score better than the same text at a comfortable size.
    const unused=single?Math.max(0,w-160)/340:0;
    const score=coverage-Math.max(0,8.35-cw)*.32-Math.abs(cw-9.55)*.078-unused;
    if(score>best){best=score;chosen=[w,h];}
  }
  const i=data.sizes.findIndex(v=>v[0]===chosen[0]);
  const rows=data.sizes[i][1]===chosen[1]?0:chosen[1];
  const changed=i!==size||portraitHeight!==rows;
  size=i;portraitHeight=rows;
  $("autoSize").textContent=chosen.join(" × ");
  return changed;
}
function switchLayout(name) {
  if(!inStudy()||!data.layouts.includes(name))return;
  panel="";
  if($("directions").contains(document.activeElement))document.activeElement.blur();
  layout=name;
  if(current()!=="long"){
    const [origin]=stack.splice(studyOrigin());
    go("scenes",origin,false);
  }else render(false);
}
const stack=[], folds=new Set(), last={};
const names=["石墨黑","纸白","Nord","Solarized","单色"];
const tabs={scenes:"交互稿",app:"程序现版",components:"组件库",style:"设计说明"};
const keyName={ArrowLeft:"Left",ArrowRight:"Right",ArrowUp:"Up",ArrowDown:"Down",Escape:"Esc"," ":"Space"};
const isCompact=()=>matchMedia("(max-width:900px)").matches;
function isScreen(){return tab==="scenes"||tab==="app"}
function sceneFrame(name=id,mode=size,source=tab){
  if(source==="app"){
    const variant=theme===4?8:theme*2+Number(ascii);
    const ids=application.frames[name+"/"+data.sizes[mode][0]+"/"+variant];
    return [ids.map(i=>application.rows[i]),[],[],[]];
  }
  const active=layout==="work"&&secondFile?"work-tests":layout;
  const suffix=(active!=="plain"&&inStudy()&&parentId(name)==="long"?"~"+active:"")
    +(!arguments.length&&autoFit()&&portraitHeight?"@"+portraitHeight:"");
  const frame=data.frames[name+suffix+"/"+data.sizes[mode][0]+"/"+Number(ascii||theme===4)];
  if(arguments.length)return frame;
  let activeFrame=frame;
  if(panel&&frame[4]?.[panel]){
    const [y,lines,hits,keys]=frame[4][panel], rows=frame[0].slice();
    rows.splice(y,lines.length,...lines);
    activeFrame=[rows,hits,frame[2],keys,frame[4]];
  }
  const meta=activeFrame[2].find(t=>t[4]==="StatusLine");
  if((modelIndex||modeIndex)&&meta&&activeFrame[1].some(t=>t[4]==="@switch-model")){
    const k=[data.sizes[mode][0],Number(ascii||theme===4),modelIndex,modeIndex].join("/");
    const [line,targets]=data.choices.variants[k], y=meta[1];
    const rows=activeFrame[0].slice(), hits=activeFrame[1].filter(t=>t[1]!==y);
    rows[y]=line;
    for(const [x,w,a] of targets)hits.push([x,y,w,1,a]);
    activeFrame=[rows,hits,...activeFrame.slice(2)];
  }
  if(preset&&meta){
    // Frame rows are interned across sizes and menus. Copy only this row.
    const y=meta[1], rows=activeFrame[0].slice();
    const marks=ascii||theme===4?data.presets:data.dials;
    rows[y]=rows[y].map(run=>run[0]===marks[0]?[marks[preset],...run.slice(1)]:run);
    activeFrame=[rows,...activeFrame.slice(1)];
  }
  return activeFrame;
}
function paintTheme(){
  const vars=document.documentElement.style;
  data.roles.forEach((role,i)=>vars.setProperty("--"+role,"#"+data.themes[theme][i].toString(16).padStart(6,"0")));
  $("color").style.background="var(--base)";
  $("theme").value=theme;
  $("ascii").disabled=theme===4;
  $("ascii").setAttribute("aria-pressed",ascii||theme===4);
}
function paintLines(node,rows){
  const frag=document.createDocumentFragment();
  for(const row of rows){
    const line=el("div","line");
    for(const [value,w,fg,bg,m] of row){
      const n=el("span");
      n.style.width="calc(var(--cw) * "+w+")";
      if(typeof fg==="string"){
        // Application colours and modifiers come from the actual terminal buffer.
        n.style.color=fg;
        n.style.background=bg;
      }else{
        n.style.color="var(--"+data.roles[fg]+")";
        if(bg) n.style.background="var(--"+data.roles[bg]+")";
      }
      if((/^▄+$|^▀+$/).test(value)&&fg===3&&bg===0){
        const side=value[0]==="▄"?"top":"bottom";
        n.style.background="linear-gradient(to "+side+",var(--selected) 50%,transparent 50%)";
      }else if(value.trim()){
        const run=el("span","run"+(m&1?" strong":"")+(m&2?" underline":""),value);
        if(/^[\u3000-\u303f\u3400-\u9fff\uff01-\uff60]+$/.test(value))run.classList.add("han");
        if(m&4)run.style.opacity=".7";
        if(m&8)run.style.fontStyle="italic";
        if(m&16)run.style.textDecoration="line-through";
        n.append(run);
      }
      line.append(n);
    }
    frag.append(line);
  }
  node.replaceChildren(frag);
}
function scale(node,w,h,cw){
  scaleGroup([[node,w,h,cw]]);
}
function scaleGroup(samples){
  // Size every grid before measuring the text. A comparison page can show
  // fourteen samples and should only have to lay out the page once.
  for(const [node,w,h,cw] of samples){
    node.style.setProperty("--cw",cw+"px");
    node.style.setProperty("--ch",cw*2+"px");
    node.style.setProperty("--fs",cw/0.599+"px");
    node.style.width=cw*w+"px";node.style.height=cw*2*h+"px";
  }
  const scales=[];
  for(const [node] of samples)for(const n of node.querySelectorAll(".run")){
    const width=n.parentNode.getBoundingClientRect().width;
    const measured=n.offsetWidth;
    scales.push([n,width/Math.max(1,measured)]);
  }
  for(const [n,k] of scales)n.style.transform="scaleX("+k+")";
}
function fit(){
  if(!data)return;
  if(!isScreen()){scaleSamples();return;}
  const [w,baseHeight]=data.sizes[size], desk=$("stage"), css=getComputedStyle(desk);
  const h=!peeking&&autoFit()&&portraitHeight?portraitHeight:baseHeight;
  const aw=desk.clientWidth-2*parseFloat(css.paddingLeft);
  const ah=desk.clientHeight-2*parseFloat(css.paddingTop);
  let cw=Math.min(aw/w,ah/(h*2+2),document.body.classList.contains("present")?24:15);
  if(zoom)cw=Math.max(cw,9.6);
  else if(aw<600)cw=Math.max(cw,5.0);
  scale($("screen"),w,h,Math.floor(Math.max(cw,1)*64)/64);
  fitDraft();
}
function region(cls,a,hint,onClick){
  const [x,y,w,h]=a;
  const n=el("button",cls);
  n.title=hint;n.ariaLabel=hint;n.onclick=onClick;
  n.style.cssText="left:calc(var(--cw) * "+x+");top:calc(var(--ch) * "+y+");width:calc(var(--cw) * "+w+");height:calc(var(--ch) * "+h+")";
  return n;
}
function parentId(key){
  const group=index.get(key)?.[1];
  return group?.startsWith("~")?group.slice(1):key;
}
function current(){return isScreen()?parentId(id):id}
function nameOf(key){
  const m=data.choices.models.indexOf(key), p=data.choices.modes.indexOf(key);
  if(m>=0)return ["magpie/deepseek-chat","deepseek/deepseek-chat","ollama/qwen3"][m];
  if(p>=0)return ["审阅","只读","计划","编辑","自动批准"][p]+"模式";
  return index.get(key)?.[2]||({
    "@back":"返回","@shortcuts":panel==="@shortcuts"?"收起快捷键":"展开快捷键",
    "@switch-model":"选择本轮模型","@switch-mode":"选择权限模式 · Ctrl+P","@budget":"查看上下文余量",
    "@apply-choice":"确认选择","@effort":"切换请求档位 · Shift+Tab","@theme":"切换主题","@fixture":"预览 fixtures.rs","@tests":"预览 tests.rs",
    "@context":"选择命令","@model":"选择模型命令","@permission":"选择权限命令",
    "@fixtures":"选择文件","@tests_file":"选择 tests.rs","@cancel":"取消",
    "@quote_fixtures":"引用 fixtures.rs","@quote_tests":"引用 tests.rs"
  })[key]||key;
}
let peeking=false;
function peek(on){
  if(peeking===on || tab!=="scenes" || !data)return;
  peeking=on;
  $("peek").setAttribute("aria-pressed",on);
  $("capture").textContent=on?"程序快照":"本地原型";
  $("screen").ariaLabel=on?"程序界面，只读快照":"终端界面预览";
  paintScreen();
}
// The single-column study also accepts a local draft. Use a real text field
// for selection, wrapping, paste and IME. Nothing leaves the page.
let editor=null;
function beginDraft(){
  editor=el("textarea");
  editor.rows=1;
  editor.placeholder="";
  editor.setAttribute("aria-label","本地试写");
  editor.spellcheck=false;
  editor.autocomplete="off";
  editor.oninput=fitDraft;
  editor.onkeydown=e=>{
    if(e.isComposing||e.keyCode===229)return;
    const k=e.key, ctrl=e.ctrlKey||e.metaKey;
    if(k==="Escape"){
      e.preventDefault();
      if(e.repeat)return;
      if(editor.readOnly)editor.readOnly=false;
      else editor=null;
      paintScreen();return;
    }
    if(!editor.readOnly&&((k==="Enter"&&e.shiftKey)||(ctrl&&k.toLowerCase()==="j"))){
      e.preventDefault();
      editor.setRangeText("\n",editor.selectionStart,editor.selectionEnd,"end");
      fitDraft();
      editor.scrollTop=editor.scrollHeight;
      return;
    }
    if(k==="Enter"){
      e.preventDefault();
      if(!e.repeat&&editor.value.trim()){
        editor.readOnly=!editor.readOnly;
        paintScreen();
      }
      return;
    }
    if(k==="Tab"&&e.shiftKey){
      e.preventDefault();
      if(!e.repeat)activate("@effort");
    }else if(ctrl&&k.toLowerCase()==="p"){
      e.preventDefault();
      activate("@switch-mode");
    }else if(!editor.value&&["/","@","?"].includes(k)){
      e.preventDefault();
      const target=sceneFrame()[3].find(v=>v[0]===k)?.[1];
      if(target)activate(target);
    }
  };
  paintScreen();
}
function mountDraft(node,hits,parts){
  const [x,y,w]=parts.find(p=>p[4]==="StatusLine");
  const width=hits.find(v=>v[4]==="long_draft")[2]-2;
  const box=el("div","trial");
  Object.assign(box.dataset,{x,y,w,width});
  box.style.left="calc(var(--cw) * "+(x-1)+")";
  const mono=ascii||theme===4;
  const left=el("span","wall left"),right=el("span","wall right");
  left.textContent=right.textContent=((mono?"|":"│")+"\n").repeat(Math.ceil(y/3));
  if(editor.readOnly){
    box.classList.add("submitted");
    left.textContent=mono?">":"›";
    const undo=el("button","undo","本地预览    Esc 编辑");
    undo.onclick=()=>{editor.readOnly=false;paintScreen();};
    box.append(undo);
  }else{
    box.append(right);
  }
  box.append(left,editor);
  node.append(box);
  fitDraft();
  editor.focus({preventScroll:true});
}
function fitDraft(){
  if(!editor?.isConnected)return;
  const box=editor.parentElement, node=$("screen");
  const {y,w,width}=box.dataset, top=Number(y), preview=editor.readOnly;
  const ch=parseFloat(node.style.getPropertyValue("--ch"));
  const full=editor.value.length>0;
  const textWidth=Number(full?w:width);
  box.style.width="calc(var(--cw) * "+(textWidth+2)+")";
  // The browser measures wrapped lines at the terminal's current font size.
  const scroll=editor.scrollTop;
  editor.style.height="0px";
  const n=Math.min(Math.floor(top/3),Math.max(1,Math.round(editor.scrollHeight/ch)));
  editor.style.height="calc(var(--ch) * "+n+")";
  editor.scrollTop=scroll;
  box.style.top="calc(var(--ch) * "+(top+2-n-(preview?3:0))+")";
  box.style.setProperty("--extra",n-1);
  const head=2;
  const lines=[...node.querySelectorAll(".line")];
  // Consume unused rows before moving the transcript. Scroll old turns out
  // as a whole instead of leaving the tail of a sentence under the header.
  const last=lines.findLastIndex((l,i)=>i<top&&l.textContent.trim());
  const shift=preview?n+2:n-1;
  const historyShift=Math.max(0,shift-Math.max(0,top-2-last));
  const turns=sceneFrame()[2].filter(p=>p[4]==="UserTurn").map(p=>p[1]);
  const visible=turns.find(i=>i-historyShift>=head)??head+historyShift;
  for(const [i,line] of lines.entries()){
    if(i<head||i>top)continue;
    const delta=i===top?(preview?0:shift):historyShift;
    line.style.translate="0 "+(-delta*ch)+"px";
    line.style.visibility=i<visible?"hidden":"";
  }
  for(const t of node.querySelectorAll(".target")){
    const row=Number(t.dataset.row);
    if(row<head){t.hidden=full&&t.dataset.action==="@shortcuts";continue;}
    if(row<=top){
      const delta=row===top?(preview?0:shift):historyShift;
      t.style.translate="0 "+(-delta*ch)+"px";
      t.hidden=row<visible;
    }else t.hidden=full||t.dataset.action==="long_draft";
  }
}
function paintScreen(){
  const [rows,hits,parts]=peeking?sceneFrame(current(),size,"app"):sceneFrame(), node=$("screen");
  paintLines(node,rows);
  if(inspect){
    for(const part of parts){
      const name=part[4];
      // The status has its own inspector. Keep the complete second line
      // available to open the containing composer, even at a fractional zoom.
      const [x,y,w,h]=part;
      const area=(name==="Composer"||name==="Query")&&h===2?[x,y+1,w,1]:part;
      const n=region("part",area,name+"  "+w+" × "+h,()=>go("components",name));
      n.append(el("small",null,name));node.append(n);
    }
  }else for(const hit of hits){
    const a=hit[4];
    const editable=inFlow()&&!panel&&id==="long"&&a==="long_draft";
    const button=region("target",hit,editable?"试写追问 · 仅本地预览":nameOf(a),editable?beginDraft:()=>activate(a));
    button.dataset.action=a;button.dataset.row=hit[1];
    if(parts.some(p=>p[4]==="StatusLine"&&Math.abs(hit[1]-p[1])<=1))button.classList.add("dock-item");
    node.append(button);
  }
  if(!peeking)$("stage").scrollTo(0,0);
  fit();
  if(editor&&inFlow()&&!panel&&!peeking&&!inspect&&id==="long")mountDraft(node,hits,parts);
}
function list(){
  if(isScreen())return scenes;
  return Object.entries(tab==="components"?patterns:guides).map(([id,v])=>[id,...v]);
}
function tree(scroll=false){
  const query=$("query").value.toLowerCase().trim(), node=$("tree"), groups=new Map();
  for(const item of list()){
    const [key,group,title]=item;
    if(![key,group,title].join(" ").toLowerCase().includes(query))continue;
    if(!groups.has(group))groups.set(group,[]);
    groups.get(group).push(item);
  }
  const frag=document.createDocumentFragment();
  let selected;
  for(const [group,items] of groups){
    const heading=el("button","section");
    heading.append(icon("down"),group,el("span",null,items.length));
    const closed=!query&&folds.has(group);
    heading.setAttribute("aria-expanded",!closed);
    heading.onclick=()=>{if(folds.has(group))folds.delete(group);else folds.add(group);tree();};
    frag.append(heading);
    if(closed)continue;
    for(const [key,,title] of items){
      const n=el("button",null);
      n.append(icon(isScreen()?key:tab==="style"?"palette":"box"),title);
      n.dataset.id=key;
      if(key===current()){n.setAttribute("aria-current","page");selected=n;}
      n.onclick=()=>go(tab,key);
      frag.append(n);
    }
  }
  if(!groups.size)frag.append(el("div","empty","没有找到匹配项"));
  node.replaceChildren(frag);
  if(selected&&scroll)selected.scrollIntoView({block:"nearest"});
}
function render(scroll=true){
  const items=list(),item=items.find(i=>i[0]===current())||items[0];
  if(!item)return;
  const isScene=isScreen();
  const study=inStudy(), flow=inFlow(), focused=flow||study&&focusStudy;
  document.body.classList.toggle("study",focused);
  $("flow").hidden=!flow;
  $("directions").hidden=!study||flow;
  $("crumb").hidden=study||flow;
  if(flow){
    if(study)bookmark=id;
    const buttons=[...$("flow").children];
    const active=id==="suite_stopped"?"progress":[current(),...stack.slice().reverse().map(parentId)].find(k=>buttons.some(b=>b.dataset.page===k));
    for(const b of buttons)b.setAttribute("aria-pressed",b.dataset.page===active);
  }
  $("study").hidden=!study||focused;
  $("menu").title=$("menu").ariaLabel=focused?"打开设计目录":"切换目录";
  for(const button of $("directions").children)button.setAttribute("aria-pressed",button.dataset.layout===layout);
  const detail=isScene?index.get(id)||item:item;
  document.title="kazi · "+item[2]+" — "+tabs[tab];
  $("crumb").replaceChildren(el("span",null,item[1]),icon("arrow"),el("b",null,item[2]));
  $("capture").textContent=tab==="app"?"程序快照":"本地原型";
  const note=tab==="app"?"程序快照，只读。按 Shift + X 回到交互稿。":isScene?(id==="progress"&&size<3?"Tab 查看步骤，Ctrl+O 展开输出。切到 120 × 34 查看侧栏。":detail[3]):tab==="components"?"点击示例标题可回到对应的完整界面。右侧数字表示组件占用的字符列数和行数。":"示例由终端字符网格生成。点击标题查看整屏。";
  $("desc").replaceChildren(icon("info"),note);
  $("counter").textContent=String(items.indexOf(item)+1).padStart(2,"0")+" / "+items.length;
  $("query").placeholder="查找"+(isScene?"场景":tab==="components"?"组件":"规范");
  $("query").ariaLabel=$("query").placeholder;
  for(const n of document.querySelectorAll("nav button"))n.setAttribute("aria-current",n.dataset.tab===tab?"page":"false");
  for(const key of ["stage","inspect","zoom","sizes","present"])$(key).hidden=!isScene;
  $("inspect").hidden=tab!=="scenes";
  $("peek").hidden=tab!=="scenes";
  $("screen").ariaLabel=tab==="app"?"程序界面，只读快照":"终端界面预览";
  $("doc").hidden=isScene;
  document.querySelector(".divider").hidden=!isScene;
  $("inspect").setAttribute("aria-pressed",inspect);
  $("zoom").setAttribute("aria-pressed",zoom);
  $("autoSize").hidden=!focused;
  bestGrid();
  $("size").value=autoFit()?"auto":size;
  paintTheme();tree(scroll);
  if(isScene)paintScreen();else showSample(id);
}
function go(next,key,remember=true){
  if(!data)return;
  panel="";
  if(peeking)peek(false);
  if(remember&&tab==="scenes"&&next==="scenes"&&parentId(key)!==parentId(id))stack.push(id);
  last[tab]=id;
  if(tab!=="scenes"&&next==="scenes"&&key!==last.scenes)inspect=false;
  if(next!=="scenes"&&next!=="app")document.body.classList.remove("present");
  tab=next;id=key;
  const item=list().find(v=>v[0]===current());
  if(!item){id=list()[0]?.[0];if(!id)return;}
  folds.delete((item||list()[0])[1]);
  $("query").value="";
  document.body.classList.remove("show");
  const hash=(tab==="app"?"#app/":"#")+id;
  if(location.hash!==hash)history.replaceState(null,"",hash);
  render();
}
// Shift+X is a persistent comparison. Return to the exact selection, not
// the parent scene, when inspecting an unchecked file or a pending decision.
function compareView(){
  const back=last.scenes;
  if(tab==="app"){
    go("scenes",back && parentId(back)===id ? back : id,false);
  } else {
    go("app",current(),false);
  }
}
function activate(key){
  const {models,modes}=data.choices;
  if(key==="@switch-model")key=models[modelIndex];
  if(key==="@switch-mode")key=modes[modeIndex];
  if(key==="@apply-choice"){
    if(models.includes(panel))modelIndex=models.indexOf(panel);
    if(modes.includes(panel))modeIndex=modes.indexOf(panel);
    panel="";
    paintScreen();
  }
  else if(key==="@effort"){
    preset=(preset+1)%data.presets.length;
    paintScreen();
  }
  else if(key==="@cancel"||tab==="scenes"&&sceneFrame()[4]?.[key]){
    panel=key==="@cancel"||key===panel?"":key;
    paintScreen();
  }
  else if(key==="@theme"){theme=(theme+1)%5;render(false);}
  else if(key==="@fixture"||key==="@tests"){secondFile=key==="@tests";render(false);}
  else if(key==="@back"){
    const previous=stack.pop()||"idle";
    const updated="added_"+previous;
    go("scenes",id==="queue_added"&&index.has(updated)?updated:previous,false);
  }
  else if(index.has(key))go("scenes",key);
}
function step(dir){
  const items=list();
  go(tab,items[(items.findIndex(i=>i[0]===current())+dir+items.length)%items.length][0]);
}
function route(){
  const key=location.hash.slice(1)||document.body.dataset.start||"idle";
  if(key.startsWith("app/"))return go("app",parentId(key.slice(4)),false);
  go(Object.hasOwn(patterns,key)?"components":Object.hasOwn(guides,key)?"style":"scenes",key||"idle",false);
}
function present(){
  if(!isScreen())return;
  document.body.classList.toggle("present");zoom=false;inspect=false;
  render(false);
}
function gallery(){
  if(!$("gallery").open){
    $("category").replaceChildren(new Option("全部分类",""));
    for(const group of new Set(scenes.map(v=>v[1])))$("category").add(new Option(group,group));
    $("gallery").showModal();
  }
  const subset=scenes.filter(v=>!$("category").value||v[1]===$("category").value);
  $("count").textContent=subset.length+" 个场景";
  const fragment=document.createDocumentFragment();
  for(const [key,group,title] of subset){
    const button=el("button","thumbnail");
    button.setAttribute("aria-label",title);button.dataset.scene=key;
    if(key===current())button.setAttribute("aria-current","page");
    const pad=el("div","tile");
    const node=el("div","terminal");
    node.dataset.w=120;node.dataset.h=34;node.ariaHidden="true";
    paintLines(node,sceneFrame(key,3)[0]);pad.append(node);
    const cap=el("span","tileTitle",title);
    cap.append(el("small",null,group));
    button.append(pad,cap);
    button.onclick=()=>{$("gallery").close();inspect=false;go(tab==="app"?"app":"scenes",key)};
    fragment.append(button);
  }
  $("thumbs").replaceChildren(fragment);
  $("thumbs").scrollTo(0,0);fitGallery();
}
function fitGallery(){
  if(!$("gallery").open)return;
  const nodes=$("thumbs").querySelectorAll(".terminal");
  if(!nodes.length)return;
  // A common scale keeps all thumbnails at exactly the same measure.
  const k=nodes[0].parentNode.clientWidth/1080;
  for(const node of nodes){
    node.style.cssText="--cw:9px;--ch:18px;--fs:15px;width:1080px;height:612px;transform:scale("+k+");transform-origin:0 0";
  }
}
function showKeys(){
  const commands=[["上一个 / 下一个","←  →"],["搜索目录","Ctrl + K"],["场景总览","G"],["切换主题","Shift + T"]];
  if(isScreen())commands.push(["程序与原型对照","Shift + X"],["演示模式","P"],["切换原始字号","Z"]);
  if(tab==="scenes")commands.push(["按住查看现版","X"],["组件标注","I"]);
  if(tab==="scenes")for(const [key,target] of sceneFrame()[3]){
    if(["Ctrl+T","Ctrl+R","Ctrl+K","Ctrl+F","Alt+Up"].includes(key))continue;
    commands.push([nameOf(target),key]);
  }
  $("bindings").replaceChildren(...commands.map(([text,k])=>{
    const n=el("div","legend",text);n.append(el("kbd",null,k));return n;
  }));
  $("dialog").showModal();
}
function onkey(e){
  if(e.target.tagName==='TEXTAREA'||!data||$("dialog").open||$("gallery").open||e.isComposing)return;
  if(e.altKey&&e.key!=="ArrowUp")return;
  const k=e.key, ctrl=e.ctrlKey||e.metaKey;
  if(ctrl&&k.toLowerCase()==="k"){
    e.preventDefault();if(document.body.classList.contains("present"))present();
    if(inFlow()||inStudy()&&focusStudy){focusStudy=false;render();}
    document.body.classList.remove("hide");if(isCompact())document.body.classList.add("show");$("query").focus();return;
  }
  if(e.target===$("query")){
    if(k==="Escape"){$("query").value="";tree();$("query").blur();}
    if(k==="Enter"){$("tree").querySelector("[data-id]")?.click();$("query").blur();}
    return;
  }
  if(e.target.tagName==="SELECT")return;
  if(!ctrl&&!e.shiftKey&&k.toLowerCase()==="x"&&tab==="scenes"){e.preventDefault();peek(true);return;}
  if(peeking){e.preventDefault();return;}
  if(!ctrl&&(inFlow()||inStudy())&&/^[1-4]$/.test(k)){
    e.preventDefault();
    if(inFlow())openFlow($("flow").children[+k-1].dataset.page);
    else switchLayout(data.layouts[+k-1]);
    return;
  }
  if(!ctrl&&k==="T"){activate("@theme");return;}
  if(!ctrl&&k.toLowerCase()==="g"){gallery();return;}
  if((k==="Enter"||k===" ")&&e.target.tagName==="BUTTON"&&e.target.matches(":focus-visible"))return;
  if(ctrl&&["r","f","w"].includes(k.toLowerCase()))return;
  if(k==="ArrowRight"||k==="ArrowLeft"){
    e.preventDefault();
    const target=panel&&sceneFrame()[3].find(([name])=>name===keyName[k])?.[1];
    if(target)activate(target);else step(k==="ArrowRight"?1:-1);
    return;
  }
  if(!ctrl&&k==="Escape"&&panel){
    e.preventDefault();
    if(!e.repeat)activate("@cancel");
    return;
  }
  if(!ctrl&&k==="?"&&tab==="scenes"&&sceneFrame()[4]?.["@shortcuts"]){
    e.preventDefault();
    if(!e.repeat)activate("@shortcuts");
    return;
  }
  if(k==="?"&&!ctrl){showKeys();return;}
  if(k==="Escape"&&document.body.classList.contains("present")){present();return;}
  if(k==="Escape"&&document.body.classList.contains("show")){document.body.classList.remove("show");return;}
  if(!isScreen())return;
  if(!ctrl&&e.shiftKey&&k.toLowerCase()==="x"){if(!e.repeat)compareView();return;}
  if(tab==="app"){
    if(!ctrl&&k.toLowerCase()==="p")present();
    if(!ctrl&&k.toLowerCase()==="z")$("zoom").click();
    return;
  }
  const key=e.altKey?"Alt+Up":e.shiftKey&&k==="Tab"?"Shift+Tab":ctrl?"Ctrl+"+(k.length===1?k.toUpperCase():k):keyName[k]||k;
  const target=sceneFrame()[3].find(t=>t[0]===key)?.[1];
  if(e.repeat&&["Enter","Space","Shift+Tab","y","a","n","o"].includes(key)){e.preventDefault();return;}
  if(target){e.preventDefault();activate(target);return;}
  if(!ctrl){
    if(k.toLowerCase()==="p")present();
    if(k.toLowerCase()==="i")$("inspect").click();
    if(k.toLowerCase()==="z")$("zoom").click();
    if(k==="Escape")activate("@back");
  }
}
async function unpack(encoded){
  const bytes=Uint8Array.from(atob(encoded),c=>c.charCodeAt(0));
  const stream=new Blob([bytes]).stream().pipeThrough(new DecompressionStream("gzip"));
  return new Response(stream).json();
}
async function start(){
  [data,application]=await Promise.all([unpack(window.KAZI),unpack(window.KAZI_APP)]);
  for(const frame of Object.values(data.frames))frame[0]=frame[0].map(i=>data.rows[i]);
  delete data.rows;
  scenes=data.catalog.filter(item=>!item[1].startsWith("~"));
  index=new Map(data.catalog.map(item=>[item[0],item]));
  if(matchMedia("(max-width:630px)").matches)size=0;
  else if(matchMedia("(max-width:950px)").matches)size=2;
  const autoSize=new Option("自适应","auto");autoSize.id="autoSize";$("size").add(autoSize);
  $("size").onfocus=()=>{autoSize.textContent="自适应";};
  $("size").onblur=()=>{if(autoFit())bestGrid();};
  for(const [i,n] of data.sizes.entries())$("size").add(new Option(n.join(" × "),i));
  names.forEach((n,i)=>$("theme").add(new Option(n,i)));
  $("size").onchange=e=>{automatic=e.target.value==="auto";if(!automatic)size=+e.target.value;e.target.blur();render(false);};
  // A single trackpad gesture should not jump across the entire transcript.
  let lastScroll=0;
  $("screen").addEventListener("wheel",e=>{
    if(editor?.isConnected||tab!=="scenes"||(current()!=="long"&&!id.startsWith("find_"))||zoom||inspect||peeking||e.ctrlKey||Math.abs(e.deltaY)<=Math.abs(e.deltaX))return;
    e.preventDefault();
    const time=performance.now();
    if(time-lastScroll<150)return;
    const target=sceneFrame()[3].find(t=>t[0]===(e.deltaY<0?"Up":"Down"))?.[1];
    if(target){lastScroll=time;activate(target);}
  },{passive:false});
  $("theme").onchange=e=>{theme=+e.target.value;e.target.blur();render(false);};
  $("ascii").onclick=()=>{ascii=!ascii;render(false);};
  $("inspect").onclick=()=>{inspect=!inspect;render(false);};
  $("zoom").onclick=()=>{zoom=!zoom;render(false);};
  $("query").oninput=()=>tree();
  $("filter").querySelector("kbd").textContent=/Mac/.test(navigator.platform)?"⌘ K":"Ctrl K";
  $("prev").onclick=$("before").onclick=()=>step(-1);
  $("next").onclick=$("after").onclick=()=>step(1);
  $("menu").onclick=()=>{
    if(inFlow()||inStudy()&&focusStudy){
      focusStudy=false;
      document.body.classList.remove("hide");
      if(isCompact())document.body.classList.add("show");
      render();return;
    }
    document.body.classList.toggle(isCompact()?"show":"hide");
  };
  $("study").onclick=()=>{focusStudy=true;if(single)layout="plain";document.body.classList.remove("show");render();};
  for(const button of $("flow").children)button.onclick=()=>openFlow(button.dataset.page);
  for(const button of $("directions").children)button.onclick=()=>switchLayout(button.dataset.layout);
  $("brand").onclick=()=>go(tab==="app"?"app":"scenes","idle");
  for(const n of document.querySelectorAll("nav button"))n.onclick=()=>{
    const next=n.dataset.tab;
    if(next===tab)return;
    if(isScreen()&&(next==="app"||next==="scenes"))compareView();
    else go(next,last[next]);
  };
  $("present").onclick=$("close").onclick=present;
  $("overview").onclick=gallery;
  $("category").onchange=gallery;
  $("dismissGallery").onclick=()=>$("gallery").close();
  $("gallery").onclose=()=>$("thumbs").replaceChildren();
  new ResizeObserver(fitGallery).observe($("gallery"));
  $("keys").onclick=showKeys;$("dismiss").onclick=()=>$("dialog").close();
  let timeout;
  document.addEventListener("pointermove",()=>{
    if(!document.body.classList.contains("present"))return;
    document.body.classList.add("moving");clearTimeout(timeout);
    timeout=setTimeout(()=>document.body.classList.remove("moving"),1500);
  });
  $("desk").addEventListener("click",()=>document.body.classList.remove("show"));
  document.addEventListener("keydown",onkey);
  document.addEventListener("keyup",e=>{if(e.key.toLowerCase()==="x")peek(false)});
  $("peek").onpointerdown=e=>{
    if(e.button!==0)return;
    e.preventDefault();
    $("peek").setPointerCapture(e.pointerId);
    peek(true);
  };
  $("peek").onlostpointercapture=()=>peek(false);
  $("peek").onkeydown=e=>{if(e.key===" "||e.key==="Enter"){e.preventDefault();peek(true)}};
  $("peek").onkeyup=()=>peek(false);
  window.addEventListener("blur",()=>peek(false));
  window.addEventListener("hashchange",route);
  route();
  new ResizeObserver(()=>{if(bestGrid())paintScreen();else fit();}).observe($("desk"));
  document.fonts.ready.then(fit);
}
start().catch(e=>{$("stage").textContent="预览无法载入，请使用支持 DecompressionStream 的新版浏览器打开。";console.error(e);});
