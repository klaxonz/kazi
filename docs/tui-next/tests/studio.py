"""Optional offline browser acceptance. Run with Playwright's Python bindings."""
from pathlib import Path
import os
import sys

from playwright.sync_api import sync_playwright

root = Path(__file__).resolve().parents[1]
url = Path(sys.argv[1]).resolve().as_uri() if len(sys.argv) > 1 else (root / "index.html").as_uri()

with sync_playwright() as p:
    browser = p.chromium.launch(executable_path=os.getenv("KAZI_PREVIEW_CHROMIUM"))
    page = browser.new_page(viewport={"width": 1440, "height": 900}, offline=True)
    page.set_default_timeout(4000)
    failures = []
    page.on("pageerror", lambda error: failures.append(str(error)))
    page.on("request", lambda r: failures.append(r.url) if r.url.startswith("http") else None)
    page.goto(url)
    page.wait_for_selector("#screen .line")

    def at(expected):
        assert page.url.endswith("#" + expected), (page.url, expected, failures)

    def key(press, expected):
        page.keyboard.press(press)
        at(expected)

    def open_scene(name):
        page.locator(f'#tree [data-id="{name}"]').click()
        at(name)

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
    key("n", "none_two")
    key("Enter", "none_two")
    key("a", "review_two")
    key("Enter", "approval")
    key("Enter", "approval")
    key("ArrowDown", "allow")
    key("Enter", "progress")
    key("Control+b", "focus")
    key("Control+b", "progress")
    key("Alt+ArrowUp", "queue_live")
    key("Enter", "queue_added")
    key("Escape", "progress")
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
    open_scene("search")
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
      for(const [k,[rows,hits,regions]] of Object.entries(data.frames)){
        const cols=+k.split('/')[1], h=data.sizes.find(t=>t[0]===cols)[1];
        if(rows.length!==h || rows.some(r=>r.reduce((w,v)=>w+v[1],0)!==cols))issues.push(k);
        for (const [x,y,w,height,name] of regions)parts.add(name);
        for (const hit of hits)if(!hit[4].startsWith('@')&&!index.has(hit[4]))issues.push(hit[4]);
      }
      for(const [k,ids] of Object.entries(application.frames)) {
        const cols=+k.split('/')[1], h=data.sizes.find(t=>t[0]===cols)[1];
        if(ids.length!==h||ids.some(i=>application.rows[i].reduce((w,r)=>w+r[1],0)!==cols))issues.push(k);
      }
      if(Object.keys(application.frames).length!==scenes.length*data.sizes.length*9)issues.push("missing captures");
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
        page.wait_for_selector("#screen .run")
        page.evaluate("fit()")
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth"), w
        assert page.evaluate("$('stage').scrollWidth <= $('stage').clientWidth + 1"), w
        if w < 900:
            page.locator("#menu").click()
            open_scene("review_changes")
            assert page.locator("aside").is_hidden()
    assert not failures, failures
    print("All seven presets, five palettes and six browser viewports passed. No network requests or script errors.")
    # Optional documentation captures use the exact rows in the read-only tab.
    if os.getenv("KAZI_PREVIEW_IMAGES"):
        out = Path(os.environ["KAZI_PREVIEW_IMAGES"])
        out.mkdir(parents=True, exist_ok=True)
        page.set_viewport_size({"width": 1440, "height": 960})
        page.evaluate("""() => {size=4;theme=0;ascii=false;go('app','progress',false);fit()}""")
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
        for filename, scenes in [
            ("preview", [["idle",3],["progress",4]]),
            ("review", [["risk",3],["review_changes",4]]),
        ]:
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
