"""Optional offline browser acceptance. Run with Playwright's Python bindings."""
from pathlib import Path
import os
import sys

from playwright.sync_api import sync_playwright

root = Path(__file__).resolve().parents[1]
url = Path(sys.argv[1]).resolve().as_uri() if len(sys.argv) > 1 else (root / "index.html").as_uri()

with sync_playwright() as p:
    browser = p.chromium.launch(executable_path=os.getenv("KAZI_PREVIEW_CHROMIUM"))
    page = browser.new_page(viewport={"width": 1440, "height": 900}, offline=True,
                            device_scale_factor=1.5 if os.getenv("KAZI_PROTOTYPE_IMAGES") else 1)
    page.set_default_timeout(4000)
    load_timeout = 20000
    page.set_default_navigation_timeout(load_timeout)
    failures = []
    page.on("pageerror", lambda error: failures.append(str(error)))
    page.on("request", lambda r: failures.append(r.url) if r.url.startswith("http") else None)
    page.goto(url)
    # Opening a file finishes before the asynchronous gzip streams and
    # first terminal paint. Both belong to startup, not the next keystroke.
    page.wait_for_selector("#screen .line", timeout=load_timeout)

    def at(expected):
        assert page.url.endswith("#" + expected), (page.url, expected, failures)

    def key(press, expected):
        page.keyboard.press(press)
        at(expected)

    def open_scene(name):
        page.locator(f'#tree [data-id="{name}"]').click()
        at(name)

    def check_shortcuts():
        def content():
            return page.locator("#screen .line").all_text_contents()

        original, rect = content(), page.locator("#screen").bounding_box()
        meta = next(i for i, line in enumerate(original) if "deepseek-chat" in line)
        menu, entry = meta-1, meta+1
        assert entry == len(original)-1 and not original[menu].strip()
        assert all(v in original[meta] for v in ("◐", "审阅", "128k", "24%"))
        assert not any(t in original[entry] for t in ("快捷键","继续提问","命令","文件"))
        assert not any(t in original[meta] for t in ("30.7k","上下文","magpie/","均衡"))
        inline = page.evaluate("data.sizes[size][0] >= 88")
        assert ("⑂ main" in original[meta]) == inline
        assert not any(k in original[entry] for k in ("改动","测试","查找"))
        assert sum("main" in line and "~/Code/kazi" in line for line in original)==1
        assert any("7.5s" in line and "$0.0004" in line for line in original[:menu])
        page.locator('#screen button[title="展开快捷键"]').click()
        after = content()
        assert page.locator("#dialog").is_hidden()
        assert page.locator("#screen").bounding_box() == rect
        assert after[:menu] == original[:menu] and after[meta]==original[meta]
        assert all(s in after[menu] for s in ("Shift+Tab", "Ctrl+P", "改动", "测试", "查找"))
        assert all(s in after[entry] for s in ("命令","文件","收起"))
        assert "继续提问" not in after[entry] and "快捷键" not in after[entry]
        page.locator('#screen button[title="收起快捷键"]').click()
        assert content() == original
        key("?", "long")
        assert content() == after
        key("Escape", "long")
        assert content() == original
        key("Shift+Tab","long")
        assert content()[meta]==original[meta].replace("◐","◕")
        assert content()[:meta]==original[:meta] and content()[entry:]==original[entry:]
        key("/","long")
        key("Shift+Tab","long")
        assert content()[meta]==original[meta].replace("◐","◔") and "/model" in content()[menu]
        key("Escape","long")
        page.locator('#screen button[title*="切换请求档位"]').click()
        assert content()==original
        page.locator('#screen [title="查看上下文余量"]').click()
        assert all(v in content()[menu] for v in ("97,280", "30,720", "token"))
        assert content()[meta]==original[meta]
        key("Escape","long")
        page.locator('#screen [title="选择本轮模型"]').click()
        assert "远程" in content()[entry] and "magpie" in content()[menu]
        assert "deepseek-chat" in content()[entry]+content()[menu]
        key("ArrowLeft","long")
        assert "本机" in content()[entry] and content()[meta]==original[meta]
        assert "qwen3" in content()[entry]+content()[menu] and "ollama" in content()[menu]
        key("Escape","long")
        assert content()==original
        key("/","long")
        key("ArrowRight","long")
        key("Enter","long")
        key("ArrowLeft","long")
        key("Enter","long")
        assert "qwen3" in content()[meta] and "24%" in content()[meta]
        key("Control+p","long")
        key("ArrowRight","long")
        assert "只读文件" in content()[entry] and "审阅" in content()[meta]
        page.locator('#screen [title="确认选择"]').click()
        assert "只读" in content()[meta] and "qwen3" in content()[meta]
        assert content()[:menu]==original[:menu] and content()[entry:]==original[entry:]
        page.locator('#screen [title^="选择权限模式"]').click()
        key("ArrowLeft","long")
        key("Enter","long")
        page.locator('#screen [title="选择本轮模型"]').click()
        key("ArrowRight","long")
        key("Enter","long")
        assert content()==original
        key("?", "long")
        key("d", "diff")
        key("Escape", "long")
        assert content() == original
        key("?", "long")
        page.locator('#screen button[title="选择命令"]').click()
        assert "上下文用量" in content()[entry] and "/model" in content()[menu]
        assert original[:menu] == content()[:menu] and original[meta]==content()[meta]
        key("ArrowRight", "long")
        assert "模型选择" in content()[entry]
        key("ArrowDown", "long")
        assert "权限设置" in content()[entry]
        page.locator('#screen button[title="取消"]').click()
        assert content() == original
        key("/", "long")
        key("Escape", "long")
        assert content() == original
        key("@", "long")
        assert "tests.rs" in content()[menu] and "引用" in content()[entry]
        key("Tab", "long")
        key("Enter", "long")
        assert "@src/agent/context/tests.rs" in content()[entry] and "发送" in content()[menu]
        key("Enter", "diff_two")
        key("Escape", "long")
        assert content() == original
        key("ArrowUp", "long_8")
        past = content()
        key("@", "long_8")
        key("Escape", "long_8")
        assert content() == past
        key("End", "long")
        if single:
            page.locator('#screen [title^="试写追问"]').click()
            editor=page.locator("#screen textarea")
            bar=page.locator("#screen .line").nth(meta)
            top=bar.bounding_box()["y"]
            height=bar.bounding_box()["height"]
            page.keyboard.insert_text("保持并行。")
            assert abs(top-bar.bounding_box()["y"])<1
            assert page.locator('#screen button[title="展开快捷键"]').is_hidden()
            key("Control+j","long")
            page.keyboard.insert_text("再跑一次。")
            value="保持并行。\n再跑一次。"
            assert editor.input_value()==value
            assert abs(top-bar.bounding_box()["y"]-height)<1
            assert page.locator("#screen").bounding_box()==rect
            key("Shift+Tab", "long")
            assert "◕" in bar.text_content() and editor.input_value()==value
            key("Shift+Tab","long")
            key("Shift+Tab","long")
            key("Enter","long")
            assert editor.evaluate("e=>e.readOnly") and page.locator(".undo").is_visible()
            key("Escape","long")
            assert editor.input_value()==value and editor.is_editable()
            key("Control+p","long")
            key("ArrowLeft","long")
            assert "不再确认" in content()[entry]
            key("Escape","long")
            assert editor.input_value()==value and editor.is_editable()
            editor.fill("我想看看如果换成每个用例各自清理临时目录会怎样。" * 12)
            assert editor.bounding_box()["height"]>=height*3
            assert editor.bounding_box()["y"]>=bar.bounding_box()["y"]+height-1
            assert content()[meta]==original[meta]
            key("Escape","long")
            assert content()==original and not editor.count()
            page.locator('#screen [title^="试写追问"]').click()
            key("/","long")
            assert "/model" in content()[menu]
            key("Escape","long")
            assert editor.is_editable()
            key("Escape","long")
            assert content()==original
            key("Tab","long_draft")
        else:
            page.locator('#screen button[title="试填追问"]').click()
        at("long_draft")
        draft = content()
        assert "帮我找一下" in draft[entry] and "发送" not in draft[entry]
        assert "发送" in draft[menu] and "Enter" in draft[menu]
        assert original[:menu] == draft[:menu] and original[meta] == draft[meta]
        key("?", "long_draft")
        assert content()[entry] == draft[entry] and "Esc" in content()[menu]
        key("Escape","long_draft")
        assert content() == draft
        assert page.locator("#screen").bounding_box() == rect
        key("Escape", "long")
        assert content() == original
        key("Tab", "long_draft")
        assert content() == draft
        key("Enter", "find_parallel")
        assert "3 / 3" in content()[entry]
        assert page.locator("#screen").bounding_box() == rect
        key("Escape", "long_draft")
        key("Escape", "long")
        assert content() == original

    if page.locator('body[data-start="long"]').count():
        at("long")
        assert "怎么只跑这两个用例" in page.locator("#screen").text_content()
        assert page.evaluate("layout==='plain' && autoFit()")
        single = page.locator('body[data-flow]').count()
        for w,h in [(1600,940), (720,820), (390,844), (1280,800), (1440,900)]:
            page.set_viewport_size({"width":w,"height":h})
            page.evaluate("bestGrid();paintScreen()")
            assert page.evaluate("""()=> {
              const a=$('screen').getBoundingClientRect();
              return a.left>=-1 && a.right<=innerWidth+1 && a.bottom<=innerHeight+1 &&
                document.documentElement.scrollWidth<=innerWidth && a.width>innerWidth*.74;
            }"""), (w,h)
            assert "怎么只跑这两个用例" in page.locator("#screen").text_content()
            check_shortcuts()
            if not single:
                key("ArrowUp", "long_8")
                original = page.locator("#screen").bounding_box()
                key("d", "diff")
                assert page.locator("#screen").bounding_box() == original
                page.locator('#directions [data-layout="plain"]').click()
                at("long_8")
                key("End", "long")
            if single:
                assert page.locator("#directions").is_hidden()
                assert page.locator("#flow").is_visible()
                key("ArrowUp", "long_8")
                origin = page.locator("#screen").bounding_box()
                for press, name in [("d","diff"), ("Escape","long_8"), ("t","shell"),
                                    ("Escape","long_8"), ("2","run_suite"), ("3","suite_passed"),
                                    ("4","find_parallel"), ("1","long_8")]:
                    key(press,name)
                    assert page.locator("#screen").bounding_box() == origin, (w,h,name)
                    assert page.locator("aside").is_hidden()
                key("End","long")
        if single:
            page.locator('#flow button[data-page="progress"]').click()
            at("run_suite")
            assert "正在跑完整的库测试" in page.locator("#screen").text_content()
            page.locator('#screen button[title="查看测试输出"]').first.click()
            at("run_log")
            key("Tab", "run_suite")
            key("Tab", "run_log")
            assert "running 48 tests" in page.locator("#screen").text_content()
            assert "Tab 收起" in page.locator("#screen").text_content()
            key("?", "run_log")
            key("Escape", "run_log")
            assert "停止" in page.locator("#screen").text_content()
            key("/", "run_log")
            key("Escape", "run_log")
            assert "running 48 tests" in page.locator("#screen").text_content()
            key("Escape", "suite_stopped")
            key("r", "run_suite")
            key("v", "suite_passed")
            key("4", "find_parallel")
            assert page.locator("#screen .underline").all_text_contents()==["并行"]
            key("ArrowUp", "find_serial")
            key("Enter", "long_6")
            key("Escape", "find_serial")
            key("ArrowUp", "find_group")
            page.locator('#screen button[title="定位并行测试要求"]').click()
            at("find_parallel")
            key("Enter", "long_8")
            key("End", "long")
            key("1", "long")
            assert "怎么只跑这两个用例" in page.locator("#screen").text_content()
        page.locator("#menu").click()
        open_scene("idle")
    at("idle")
    # The application tab is read-only. Keep the current size, theme and
    # scene while comparing the real buffer with the interactive design.
    page.locator('button[data-tab="app"]').click()
    at("app/idle")
    assert "New session" in page.locator("#screen").text_content()
    assert page.locator("#screen button").count() == 0
    key("Enter", "app/idle")
    page.locator('#tree [data-id="jobs"]').click()
    at("app/jobs")
    assert "Background jobs" in page.locator("#screen").text_content()
    page.select_option("#size","0")
    assert page.locator("#screen .line").count()==20
    page.select_option("#theme","4")
    assert page.locator("#ascii").is_disabled()
    key("Shift+x", "jobs")
    key("Shift+x", "app/jobs")
    page.select_option("#size","3")
    page.select_option("#theme","0")
    page.locator('button[data-tab="scenes"]').click()
    open_scene("idle")
    key("Tab", "draft")
    key("Enter", "working")
    key("Enter", "review_changes")
    key("ArrowDown", "review_two")
    key("Space", "review_one")
    # Comparing underlying implementations must not change the scope.
    selection = page.locator("#screen").text_content()
    assert "Excluded" in selection and "Apply 1 file" in selection
    page.keyboard.down("x")
    assert page.locator("#screen button").count() == 0
    key("Enter", "review_one")
    page.keyboard.up("x")
    assert page.locator("#screen").text_content() == selection
    page.locator("#peek").hover()
    page.mouse.down()
    assert page.locator("#screen button").count() == 0
    page.mouse.move(5, 5)
    page.mouse.up()
    assert page.locator("#screen").text_content() == selection
    key("Shift+x", "app/review_changes")
    key("Shift+x", "review_one")
    assert page.locator("#screen").text_content() == selection
    key("n", "none_two")
    key("Enter", "none_two")
    key("a", "review_two")
    key("Enter", "approval")
    key("Enter", "approval")
    key("ArrowDown", "allow")
    key("Enter", "progress")
    assert "2 queued" in page.locator("#screen").text_content()
    assert "Hide sidebar" not in page.locator("#screen").text_content()
    key("Tab", "progress_tools")
    key("Control+b", "sidebar_tools")
    key("Control+b", "progress_tools")
    key("Tab", "progress")
    key("Control+o", "progress_output")
    assert "Running" in page.locator("#screen").text_content()
    assert "passed" not in page.locator("#screen").text_content()
    key("Control+b", "sidebar_output")
    key("Control+b", "progress_output")
    key("Control+o", "progress")
    key("Control+b", "sidebar")
    key("Control+b", "progress")
    key("Alt+ArrowUp", "queue_live")
    key("Enter", "queue_added")
    key("Escape", "added_progress")
    assert page.evaluate("current()") == "progress"
    assert "3 queued" in page.locator("#screen").text_content()
    key("Control+b", "added_sidebar")
    assert "Summarize the results" in page.locator("#screen").text_content()
    key("Control+o", "added_sidebar_output")
    key("Alt+ArrowUp", "queue_added")
    key("Escape", "added_sidebar_output")
    key("Escape", "added_followups")
    assert "3 paused" in page.locator("#screen").text_content()
    key("Alt+ArrowUp", "added_queue")
    key("p", "added_queued")
    assert "2 paused" in page.locator("#screen").text_content()
    key("Escape", "added_queue")
    key("Escape", "added_followups")
    key("Escape", "added_sidebar_output")
    key("ArrowRight", "completed")
    key("d", "diff")
    key("]", "diff_two")
    key("n", "diff_plain_two")
    key("Escape", "completed")
    open_scene("risk")
    key("Enter", "risk")
    key("r", "risk_reason")
    key("Escape", "risk")
    key("Escape", "risk_declined")
    open_scene("mentions")
    key("ArrowDown", "mention_tui")
    key("Tab", "file_two")
    assert "Review @src/agent/tui/tests.rs now" in page.locator("#screen").text_content()
    open_scene("settings")
    key("ArrowDown", "settings_theme")
    key("Enter", "settings_theme")
    assert page.evaluate("theme") == 1
    page.select_option("#theme","0")
    key("ArrowUp", "settings")
    key("Enter", "perm_review")
    key("ArrowDown", "perm_read")
    key("Escape", "settings")
    open_scene("models")
    key("ArrowUp", "model_current")
    key("Enter", "model_current")
    key("ArrowDown", "models")
    key("Enter", "model_selected")
    open_scene("tasks")
    key("ArrowDown", "task_check")
    key("Enter", "receipt")
    key("Escape", "task_check")
    open_scene("session_switch")
    key("ArrowDown", "session_current")
    key("ArrowDown", "session_gateway")
    key("F3", "preview")
    key("Escape", "session_gateway")
    open_scene("search")
    key("ArrowDown", "search_answer")
    key("ArrowUp", "search")
    key("Control+e", "shell")
    key("Escape", "search")
    open_scene("commands")
    key("ArrowDown", "cmd_two")
    key("Enter", "compact_draft")
    key("Escape", "restored_draft")
    assert "Show me the diff" in page.locator("#screen").text_content()
    open_scene("rewind")
    key("Enter", "scope")
    key("ArrowDown", "files_only")
    key("Escape", "rewind")

    # The most recent session opens the actual multi-turn study. The latest
    # visible turn stays in view when changing width or comparing renderers.
    open_scene("idle")
    page.locator('#screen button[title="多轮对话"]').click()
    at("long")
    for mode, turns in [(0, 2), (1, 3), (2, 4), (3, 5), (4, 5), (5, 6), (6, 9)]:
        page.select_option("#size", str(mode))
        assert page.evaluate("sceneFrame()[2].filter(b=>b[4]==='UserTurn').length") == turns
        assert page.evaluate("""() => {
          const screen=$('screen'), unit=parseFloat(screen.style.getPropertyValue('--cw'));
          const boxes=sceneFrame()[2].filter(b=>['UserTurn','Reply','Code'].includes(b[4]));
          for(const [x,y,w,h,name] of boxes){
            const row=screen.querySelectorAll('.line')[y], spans=[...row.querySelectorAll('.run')];
            const run=spans[name==='Reply'?0:1];
            if(!run||/You |kazi /.test(row.textContent))return false;
            const leading=run.textContent.match(/^ */)[0].length;
            const offset=run.getBoundingClientRect().x-row.getBoundingClientRect().x;
            if(Math.abs(offset/unit+leading-x-2)>.12)return false;
          }
          return true;
        }"""), mode
    # At 210 x 57 every turn fits. Return to a scrollable viewport.
    page.select_option("#size", "3")
    for number, name in [("2", "chat"), ("3", "work")]:
        key(number, "long")
        assert page.evaluate("layout") == name
        assert "怎么只跑这两个用例" in page.locator("#screen").text_content()
    assert "shared_tempdir" in page.locator("#screen").text_content()
    key("Tab", "long")
    assert "let path = dir.path()" in page.locator("#screen").text_content()
    key("d", "diff_two")
    key("Escape", "long")
    key("4", "long")
    assert "Ask a follow-up" in page.locator("#screen").text_content()
    key("1", "long")
    key("ArrowUp", "long_8")
    key("ArrowUp", "long_7")
    for number in ["2","3","4","1"]:
        key(number, "long_7")
        assert "只改测试相关的代码" in page.locator("#screen").text_content()
    page.select_option("#size", "0")
    at("long_7")
    assert "fixtures.rs" in page.locator("#screen").text_content()
    assert "2 轮" in page.locator("#screen").text_content()
    key("Shift+x", "app/long")
    key("Shift+x", "long_7")
    key("ArrowDown", "long_8")
    key("End", "long")
    page.locator("#screen").hover()
    page.mouse.wheel(0, -140)
    page.wait_for_function("location.hash==='#long_8'")
    key("Control+End", "long")
    key("d", "diff")
    key("Escape", "long")
    key("t", "shell")
    key("Escape", "long")
    page.select_option("#size", "3")

    page.locator('button[data-tab="style"]').click()
    at("refinements")
    assert page.locator(".revision .terminal").count() == 14
    page.locator(".revision .caption button").first.click()
    at("app/long")
    key("Shift+x", "long")
    page.locator('button[data-tab="style"]').click()
    page.locator(".revision .caption button").nth(2).click()
    at("app/progress")
    key("Shift+x", "progress")

    # Navigate the real hit rectangles and open a component from the inspector.
    open_scene("idle")
    page.get_by_role("button", name="编辑草稿", exact=True).last.click()
    at("draft")
    page.locator('#screen button[title="分析任务"]').click()
    at("working")
    page.locator('#screen button[title="审查改动"]').first.click()
    at("review_changes")
    page.locator('#screen button[title="仅选第二个文件"]').first.click()
    at("review_other")
    page.locator('#screen button[title="只应用第二份改动"]').click()
    at("saved_second")
    open_scene("progress")
    page.locator("#inspect").click()
    page.locator('#screen [title^="Composer "]').click()
    at("Composer")
    page.locator('nav [data-tab="scenes"]').click()
    at("progress")
    page.locator("#inspect").click()
    page.locator("#overview").click()
    assert page.locator("#thumbs button").count() == 50
    assert page.locator(".tile").first.bounding_box()["height"] > 150
    page.select_option("#category", "主流程")
    assert page.locator("#thumbs button").count() == 7
    page.locator('[data-scene="approval"]').click()
    at("approval")
    page.locator("#query").fill("审批")
    page.keyboard.press("Enter")
    at("approval")
    page.locator("#present").click()
    assert page.locator("header").is_hidden()
    page.keyboard.press("Escape")
    assert page.locator("header").is_visible()
    page.locator("#theme").select_option("4")
    assert page.locator("#ascii").is_disabled()
    assert "▲" not in page.locator("#screen").text_content()
    page.locator("#theme").select_option("0")
    assert "▲" in page.locator("#screen").text_content()
    print("Keyboard, file selection, approval, search, hit regions, inspector, gallery and presentation passed.")

    metrics = page.evaluate("""() => {
      const issues=[], parts=new Set();
      for(const [k,[rows,hits,regions,keys,expanded]] of Object.entries(data.frames)){
        const cols=+k.split('/')[1], custom=+k.split('/')[0].split('@')[1];
        const h=custom||data.sizes.find(t=>t[0]===cols)[1];
        if(custom&&!data.portrait.some(([x,y])=>x===cols&&y===h))issues.push(k);
        if(rows.length!==h || rows.some(r=>r.reduce((w,v)=>w+v[1],0)!==cols))issues.push(k);
        for(const [name,[y,lines,openHits,openKeys]] of Object.entries(expanded||{})) {
          const last=regions.find(p=>p[4]==="StatusLine")[1];
          const legend=name==="@shortcuts", close=legend?"@shortcuts":"@cancel";
          if(y+1!==last || lines.length!==3 || JSON.stringify(lines[1])!==JSON.stringify(rows[last]) ||
             lines.some(line=>line.reduce((w,v)=>w+v[1],0)!==cols) ||
             !openKeys.some(([key,t])=>key==="Esc" && t===close) ||
             (legend && !keys.some(([key,t])=>key==="?" && t==="@shortcuts")) ||
             (data.choices.models.includes(name) && !hits.some(t=>t[4]==="@switch-model")) ||
             (data.choices.modes.includes(name) && !keys.some(([k,t])=>k==="Ctrl+P" && t==="@switch-mode")) ||
             (name==="@budget" && !hits.some(t=>t[4]==="@budget")) ||
             !openHits.some(t=>t[1]===(legend && keys.some(([v,a])=>a==="@context")?y+2:y) && t[4]===close))issues.push(k);
          for(const [x,b,w,height,a] of openHits){
            if(x+w>cols||b+height>h||(!a.startsWith("@")&&!index.has(a)))issues.push(k);
          }
        }
        for (const [x,y,w,height,name] of regions)parts.add(name);
        for (const hit of hits)if(!hit[4].startsWith('@')&&!index.has(hit[4]))issues.push(hit[4]);
      }
      const variants=data.choices.variants;
      if(Object.keys(variants).length!==data.sizes.length*2*data.choices.models.length*data.choices.modes.length)issues.push("missing status variants");
      for(const [k,[line,targets]] of Object.entries(variants)){
        const cols=+k.split("/")[0], taken=new Set();
        if(line.reduce((w,v)=>w+v[1],0)!==cols)issues.push(k);
        for(const [x,w,a] of targets){
          if(x+w>cols || (!a.startsWith("@")&&!index.has(a)))issues.push(k);
          for(let p=x;p<x+w;p++){
            if(taken.has(p))issues.push(k);
            taken.add(p);
          }
        }
      }
      for(const [k,ids] of Object.entries(application.frames)) {
        const cols=+k.split('/')[1], h=data.sizes.find(t=>t[0]===cols)[1];
        if(ids.length!==h||ids.some(i=>application.rows[i].reduce((w,r)=>w+r[1],0)!==cols))issues.push(k);
      }
      if(Object.keys(application.frames).length!==scenes.length*data.sizes.length*9)issues.push("missing captures");
      const nLong=data.catalog.filter(([name,group])=>name==="long"||group==="~long").length;
      const grids=(data.catalog.length+nLong*data.layouts.length)*2*(data.sizes.length+data.portrait.length);
      if(Object.keys(data.frames).length!==grids)issues.push("missing prototype frames");
      for(const [key] of scenes) {
        go('app',key,false);
        if($('screen').children.length!==data.sizes[size][1]||$('screen').querySelector('button'))issues.push(key);
      }
      for(const name of parts)if(!Object.hasOwn(patterns,name))issues.push(name);
      for(const [key,t] of index){
        go('scenes',key,false);
        if($('screen').children.length!==sceneFrame()[0].length+sceneFrame()[1].length)issues.push(key);
      }
      for(const key of Object.keys(patterns)) {
        go('components',key,false);
        if(!document.querySelector('#doc .terminal .run'))issues.push(key);
      }
      for(const key of Object.keys(guides)) go('style',key,false);
      go('scenes','idle',false);
      return [issues,Object.keys(data.frames).length,parts.size,Object.keys(application.frames).length];
    }""")
    assert not metrics[0], metrics[0]
    print("Visited every scene, component and guide.", metrics[1], "demo grids,", metrics[3], "application grids and", metrics[2], "parts checked.")
    for i in range(7):
        page.select_option("#size", str(i))
        assert page.evaluate("""()=>{
          const a=$('screen').getBoundingClientRect(), b=$('stage').getBoundingClientRect();
          return a.left>=b.left && a.right<=b.right+1 && a.top>=b.top && a.bottom<=b.bottom+1;
        }"""), i
    for i in range(5):
        page.select_option("#theme", str(i))
        assert page.evaluate("theme") == i
    for w, h in [(1920, 1080), (1280, 720), (1000, 720), (768, 912), (390, 844), (360, 800)]:
        page.set_viewport_size({"width": w, "height": h})
        page.reload()
        page.wait_for_selector("#screen .run", timeout=load_timeout)
        page.evaluate("fit()")
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth"), w
        assert page.evaluate("$('stage').scrollWidth <= $('stage').clientWidth + 1"), w
        if w < 900:
            page.locator("#menu").click()
            open_scene("review_changes")
            assert page.locator("aside").is_hidden()
    assert not failures, failures
    print("All seven presets, five palettes and six browser viewports passed. No network requests or script errors.")
    # Capture either renderer without rewriting the other one's references.
    prototype = os.getenv("KAZI_PROTOTYPE_IMAGES")
    if prototype or os.getenv("KAZI_PREVIEW_IMAGES"):
        out = Path(prototype or os.environ["KAZI_PREVIEW_IMAGES"])
        out.mkdir(parents=True, exist_ok=True)
        page.set_viewport_size({"width": 1440, "height": 960})
        mode = "scenes" if prototype else "app"
        page.evaluate("""mode => {size=4;theme=0;ascii=false;go(mode,'progress',false);fit()}""", mode)
        if prototype:
            page.evaluate("automatic=false;layout='plain';size=3;go('scenes','long',false);scale($('screen'),120,34,9.5)")
            page.mouse.move(0, 0)
            page.locator("#screen").screenshot(path=out / "conversation.png")
            # Use the same comparison specimens as the design guide.
            page.evaluate("go('style','refinements',false)")
            page.add_style_tag(content="""
                #doc article {max-width:1312px}
                #doc {padding-inline:22px}
                #doc .revision .pair {gap:24px}
                #doc .revision {padding:20px 24px 0}
                #doc .revision .surface {padding:14px;justify-content:center}
                #doc .revision h2 {font-size:20px}
                #doc .revision .pair {margin-bottom:20px}
                #doc .revision .caption button {font-size:15px}
                #doc .revision .caption i {display:none}
            """)
            page.set_viewport_size({"width": 1640, "height": 1420})
            page.evaluate("""() => {
              const pair=el('div');pair.id='examples';
              pair.append(...document.querySelectorAll('.revision:nth-of-type(-n+2)'));
              $('doc').querySelector('article').prepend(pair); scaleSamples();
            }""")
            page.locator("#examples").screenshot(path=out / "compare.png")
            page.evaluate("go('scenes','progress',false)")
        else:
            page.screenshot(path=out / "studio.png")
        page.add_style_tag(content="""
            body{display:block;height:auto;overflow:auto}
            body>:not(#sheet){display:none!important}
            #sheet{width:1200px;padding:38px 40px 40px;background:#ebeff1 radial-gradient(#c9ced4 .7px,transparent 1px) -4px -4px/18px 18px}
            #sheet .terminal{border-radius:14px;overflow:hidden;box-shadow:0 8px 24px #121c261e;border-block:10px solid var(--base);box-sizing:content-box}
            #sheet .caption{display:flex;align-items:center;justify-content:space-between;color:#151c22;font-size:21px;font-weight:650;height:34px;margin-bottom:13px}
            #sheet .terminal+.caption{margin-top:31px}
            #sheet small{font:15px var(--mono);color:#4b5965}
        """)
        page.evaluate("""() => {const sheet=el('section');sheet.id='sheet';document.body.append(sheet)}""")
        images = [("preview", [["idle",3],["progress",4]])]
        if not prototype:
            images.append(("review", [["risk",3],["review_changes",4]]))
        for filename, scenes in images:
            page.evaluate("""scenes => {
              const sheet=$('sheet');sheet.replaceChildren();
              for(const [key,mode] of scenes){
                const [w,h]=data.sizes[mode];
                const caption=el('div','caption',nameOf(key));
                caption.append(el('small',null,w+' × '+h));
                const term=el('div','terminal');
                sheet.append(caption,term);
                paintLines(term,sceneFrame(key,mode)[0]);
                scale(term,w,h,1120/w);
              }
            }""", scenes)
            page.locator("#sheet").screenshot(path=out / (filename + ".png"))
    browser.close()
