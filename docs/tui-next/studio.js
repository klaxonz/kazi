"use strict";
const $ = id => document.getElementById(id);
const el = (tag,cls,value) => {
  const n = document.createElement(tag);
  if(cls) n.className = cls;
  if(value != null) n.textContent = value;
  return n;
};
const paths = {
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
const stack=[], folds=new Set(), last={};
const names=["石墨黑","纸白","Nord","Solarized","单色"];
const tabs={scenes:"交互原型",app:"程序界面",components:"组件库",style:"视觉规范"};
const keyName={ArrowUp:"Up",ArrowDown:"Down",Escape:"Esc"," ":"Space"};
const isCompact=()=>matchMedia("(max-width:900px)").matches;
function isScreen(){return tab==="scenes"||tab==="app"}
function sceneFrame(name=id,mode=size){
  if(tab==="app"){
    const variant=theme===4?8:theme*2+Number(ascii);
    const ids=application.frames[name+"/"+data.sizes[mode][0]+"/"+variant];
    return [ids.map(i=>application.rows[i]),[],[],[]];
  }
  return data.frames[name+"/"+data.sizes[mode][0]+"/"+Number(ascii||theme===4)];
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
      if(value.trim()){
        const run=el("span","run"+(m&1?" strong":"")+(m&2?" underline":""),value);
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
  node.style.setProperty("--cw",cw+"px");
  node.style.setProperty("--ch",cw*2+"px");
  node.style.setProperty("--fs",cw/0.599+"px");
  node.style.width=cw*w+"px";node.style.height=cw*2*h+"px";
  const scales=[];
  for(const n of node.querySelectorAll(".run")){
    const width=n.parentNode.getBoundingClientRect().width;
    const measured=n.offsetWidth;
    scales.push([n,width/Math.max(1,measured)]);
  }
  for(const [n,k] of scales)n.style.transform="scaleX("+k+")";
}
function fit(){
  if(!data)return;
  if(!isScreen()){scaleSamples();return;}
  const [w,h]=data.sizes[size], desk=$("stage"), css=getComputedStyle(desk);
  const aw=desk.clientWidth-2*parseFloat(css.paddingLeft);
  const ah=desk.clientHeight-2*parseFloat(css.paddingTop);
  let cw=Math.min(aw/w,ah/(h*2+2),document.body.classList.contains("present")?24:15);
  if(zoom)cw=Math.max(cw,9.6);
  else if(aw<600)cw=Math.max(cw,5.0);
  scale($("screen"),w,h,Math.floor(Math.max(cw,1)*64)/64);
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
function nameOf(key){return index.get(key)?.[2]||({"@back":"返回","@theme":"切换主题"})[key]||key}
function paintScreen(){
  const [rows,hits,parts]=sceneFrame(), node=$("screen");
  paintLines(node,rows);
  if(inspect){
    for(const part of parts){
      const name=part[4];
      const n=region("part",part,name+"  "+part[2]+" × "+part[3],()=>go("components",name));
      n.append(el("small",null,name));node.append(n);
    }
  }else for(const hit of hits){
    const a=hit[4];
    node.append(region("target",hit,nameOf(a),()=>activate(a)));
  }
  $("stage").scrollTo(0,0);
  fit();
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
  const detail=isScene?index.get(id)||item:item;
  document.title="kazi · "+item[2]+" — "+tabs[tab];
  $("crumb").replaceChildren(el("span",null,item[1]),icon("arrow"),el("b",null,item[2]));
  $("capture").textContent=tab==="app"?"程序快照":"本地原型";
  const note=tab==="app"?"只读画面，来自 Kazi 的 Screen::draw。按 Shift + X 对照同场景的交互原型。":isScene?(id==="progress"&&size<3?"单栏时当前步骤回到对话上方，队列靠近输入区。切到 120 × 34 可查看右栏。":detail[3]):tab==="components"?"点击示例标题可回到对应的完整界面。右侧数字表示组件占用的字符列数和行数。":"从同一份 Rust 布局和颜色定义生成。切换主题或字形可对照查看。";
  $("desc").replaceChildren(icon("info"),note);
  $("counter").textContent=String(items.indexOf(item)+1).padStart(2,"0")+" / "+items.length;
  $("query").placeholder="查找"+(isScene?"场景":tab==="components"?"组件":"规范");
  $("query").ariaLabel=$("query").placeholder;
  for(const n of document.querySelectorAll("nav button"))n.setAttribute("aria-current",n.dataset.tab===tab?"page":"false");
  for(const key of ["stage","inspect","zoom","sizes","present"])$(key).hidden=!isScene;
  $("inspect").hidden=tab!=="scenes";
  $("screen").ariaLabel=tab==="app"?"程序界面，只读快照":"终端界面预览";
  $("doc").hidden=isScene;
  document.querySelector(".divider").hidden=!isScene;
  $("inspect").setAttribute("aria-pressed",inspect);
  $("zoom").setAttribute("aria-pressed",zoom);
  $("size").value=size;
  paintTheme();tree(scroll);
  if(isScene)paintScreen();else showSample(id);
}
function go(next,key,remember=true){
  if(!data)return;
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
function activate(key){
  if(key==="@theme"){theme=(theme+1)%5;render(false);}
  else if(key==="@back")go("scenes",stack.pop()||"idle",false);
  else if(index.has(key))go("scenes",key);
}
function step(dir){
  const items=list();
  go(tab,items[(items.findIndex(i=>i[0]===current())+dir+items.length)%items.length][0]);
}
function route(){
  const key=location.hash.slice(1);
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
  if(tab==="scenes")commands.push(["组件标注","I"]);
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
  if(!data||$("dialog").open||$("gallery").open||e.isComposing)return;
  if(e.altKey&&e.key!=="ArrowUp")return;
  const k=e.key, ctrl=e.ctrlKey||e.metaKey;
  if(ctrl&&k.toLowerCase()==="k"){
    e.preventDefault();if(document.body.classList.contains("present"))present();
    document.body.classList.remove("hide");if(isCompact())document.body.classList.add("show");$("query").focus();return;
  }
  if(e.target===$("query")){
    if(k==="Escape"){$("query").value="";tree();$("query").blur();}
    if(k==="Enter"){$("tree").querySelector("[data-id]")?.click();$("query").blur();}
    return;
  }
  if(e.target.tagName==="SELECT")return;
  if(!ctrl&&k==="T"){activate("@theme");return;}
  if(!ctrl&&k.toLowerCase()==="g"){gallery();return;}
  if((k==="Enter"||k===" ")&&e.target.tagName==="BUTTON"&&e.target.matches(":focus-visible"))return;
  if(ctrl&&["r","f","w"].includes(k.toLowerCase()))return;
  if(k==="ArrowRight"||k==="ArrowLeft"){e.preventDefault();step(k==="ArrowRight"?1:-1);return;}
  if(k==="?"&&!ctrl){showKeys();return;}
  if(k==="Escape"&&document.body.classList.contains("present")){present();return;}
  if(k==="Escape"&&document.body.classList.contains("show")){document.body.classList.remove("show");return;}
  if(!isScreen())return;
  if(!ctrl&&e.shiftKey&&k.toLowerCase()==="x"){go(tab==="app"?"scenes":"app",current(),false);return;}
  if(tab==="app"){
    if(!ctrl&&k.toLowerCase()==="p")present();
    if(!ctrl&&k.toLowerCase()==="z")$("zoom").click();
    return;
  }
  const key=e.altKey?"Alt+Up":ctrl?"Ctrl+"+k.toUpperCase():keyName[k]||k;
  const target=sceneFrame()[3].find(t=>t[0]===key)?.[1];
  if(e.repeat&&["Enter","Space","y","a","n","o"].includes(key)){e.preventDefault();return;}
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
  for(const [i,n] of data.sizes.entries())$("size").add(new Option(n.join(" × "),i));
  names.forEach((n,i)=>$("theme").add(new Option(n,i)));
  $("size").onchange=e=>{size=+e.target.value;e.target.blur();render(false);};
  $("theme").onchange=e=>{theme=+e.target.value;e.target.blur();render(false);};
  $("ascii").onclick=()=>{ascii=!ascii;render(false);};
  $("inspect").onclick=()=>{inspect=!inspect;render(false);};
  $("zoom").onclick=()=>{zoom=!zoom;render(false);};
  $("query").oninput=()=>tree();
  $("filter").querySelector("kbd").textContent=/Mac/.test(navigator.platform)?"⌘ K":"Ctrl K";
  $("prev").onclick=$("before").onclick=()=>step(-1);
  $("next").onclick=$("after").onclick=()=>step(1);
  $("menu").onclick=()=>document.body.classList.toggle(isCompact()?"show":"hide");
  $("brand").onclick=()=>go(tab==="app"?"app":"scenes","idle");
  for(const n of document.querySelectorAll("nav button"))n.onclick=()=>{
    const next=n.dataset.tab;
    if(next!==tab)go(next,isScreen()&&(next==="app"||next==="scenes")?current():last[next]);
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
  window.addEventListener("hashchange",route);
  route();
  new ResizeObserver(fit).observe($("desk"));
  document.fonts.ready.then(fit);
}
start().catch(e=>{$("stage").textContent="预览无法载入，请使用支持 DecompressionStream 的新版浏览器打开。";console.error(e);});
