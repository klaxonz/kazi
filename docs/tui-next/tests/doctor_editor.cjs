// Companion to doctor.py --editor. Run only the installed editor's PTY and
// headless xterm packages in Node. No editor window, extensions or clipboard.
"use strict";
const fs = require("node:fs");
const path = require("node:path");
const assert = require("node:assert/strict");
const { setTimeout: wait } = require("node:timers/promises");
const [app, binary] = process.argv.slice(2);
const scenario = JSON.parse(fs.readFileSync(0, "utf8"));

// Some VS Code builds ship JS in node_modules.asar with native modules
// alongside it. Stage just the required packages in the fixture's temp dir.
function packages() {
  const names = ["node-pty", "@xterm/headless", "@xterm/addon-unicode11"];
  const modules = path.join(app, "node_modules");
  if (names.every(name => fs.existsSync(path.join(modules, name, "package.json")))) {
    return modules;
  }
  const file = modules + ".asar";
  const target = fs.mkdtempSync(path.join(process.env.TEMP, "editor-"));
  const fd = fs.openSync(file, "r");
  function read(offset, size) {
    const out = Buffer.alloc(size);
    assert.equal(fs.readSync(fd, out, 0, size, offset), size);
    return out;
  }
  function extract(relative, entry) {
    const dest = path.join(target, relative);
    if (entry.files) {
      fs.mkdirSync(dest, {recursive: true});
      for (const [part, child] of Object.entries(entry.files)) {
        assert.equal(path.win32.basename(part), part);
        assert(![".", ".."].includes(part));
        extract(path.join(relative, part), child);
      }
    } else if (entry.unpacked) {
      fs.copyFileSync(path.join(file + ".unpacked", relative), dest);
    } else {
      fs.writeFileSync(dest, read(start + Number(entry.offset), entry.size));
    }
  }
  const header = read(0, 16);
  const start = 8 + header.readUInt32LE(4);
  try {
    const root = JSON.parse(read(16, header.readUInt32LE(12)));
    for (const name of names) {
      extract(name, name.split("/").reduce((e, part) => e.files[part], root));
    }
  } finally {
    fs.closeSync(fd);
  }
  return target;
}

const modules = packages();
const pty = require(path.join(modules, "node-pty"));
const {Terminal} = require(path.join(modules, "@xterm/headless"));
const {Unicode11Addon} = require(path.join(modules, "@xterm/addon-unicode11"));
const size = {cols: 100, rows: 32};
const term = new Terminal({...size, allowProposedApi: true});
term.loadAddon(new Unicode11Addon());
term.unicode.activeVersion = "11";
let clipboard = false;
term.parser.registerOscHandler(52, () => { clipboard = true; return true; });
assert.equal(process.env.KAZI_OSC52, "only");
const child = pty.spawn(binary, ["chat", "editor"], {
  ...size, cwd: process.cwd(), env: process.env, useConptyDll: true,
});
let exit;
child.onExit(evt => { exit = evt; });
child.onData(data => term.write(data));
term.onData(data => child.write(data));

function screen() {
  return Array.from({length: term.rows}, (_, i) =>
    term.buffer.active.getLine(i)?.translateToString(true) || ""
  ).join("\n");
}

async function run() {
  try {
    for (const [input, present, absent] of scenario.steps) {
      if (input) term.input(input, true);
      const until = Date.now() + 8000;
      for (;;) {
        await wait(40);
        const frame = screen();
        assert(!clipboard, "unexpected OSC 52");
        if (present.every(s => frame.includes(s)) && absent.every(s => !frame.includes(s))) break;
        assert(!exit && Date.now() < until, JSON.stringify(present) + "\n" + frame);
      }
    }
    term.input("\x03", true);
    for (let i = 0; !exit && i < 100; ++i) await wait(40);
    assert.equal(exit?.exitCode, 0);
    assert(!clipboard, "unexpected OSC 52");
    const version = name => require(path.join(modules, name, "package.json")).version;
    console.log("VS Code terminal components:", "node-pty", version("node-pty"),
      "@xterm/headless", version("@xterm/headless"));
  } finally {
    if (!exit) child.kill();
    term.dispose();
  }
}
// A packaged ConPTY socket worker can retain the Node event loop after exit.
// The interactive child has already exited (or was killed in finally).
run().then(() => process.exit(0), err => { console.error(err); process.exit(1); });
