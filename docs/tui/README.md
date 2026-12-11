# kazi TUI snapshots

Real frames from `Screen::draw`, captured at six terminal sizes (60x20 up to 160x44) because every layout bug in this UI is a narrow-terminal bug.

The visual language and the rules behind it: [DESIGN.md](DESIGN.md).

Regenerate with:

```sh
KAZI_TUI_SNAPSHOT=1 cargo test tui_snapshots
```

The test is opt-in so a normal `cargo test` never writes files. Compare a change by regenerating before and after and diffing the frames: a layout regression shows up as a changed line.

| scenario | what it shows |
|---|---|
| `idle` | a fresh session: the welcome, said once |
| `working` | plan compass, compact tool rows and live activity on the composer border |
| `long` | a scrolled transcript, full width |
| `shell` | a run of shell calls: the content, not the envelope |
| `help` | the help overlay, hanging-indented wrap |
| `approval` | the approval prompt with its risk note |
| `palette` | the Ctrl+K command palette |
| `diff` | the diff reader hugging its content |
| `settings` | aligned settings and their scope |
| `receipt` | task details after a failed check |
| `browse` | browse mode: a focused tool row, the new-output pill |


`idle`: [60x20](idle-60x20.txt) · [80x24](idle-80x24.txt) · [100x30](idle-100x30.txt) · [120x34](idle-120x34.txt) · [140x40](idle-140x40.txt) · [160x44](idle-160x44.txt)

`working`: [60x20](working-60x20.txt) · [80x24](working-80x24.txt) · [100x30](working-100x30.txt) · [120x34](working-120x34.txt) · [140x40](working-140x40.txt) · [160x44](working-160x44.txt)

`long`: [60x20](long-60x20.txt) · [80x24](long-80x24.txt) · [100x30](long-100x30.txt) · [120x34](long-120x34.txt) · [140x40](long-140x40.txt) · [160x44](long-160x44.txt)

`shell`: [60x20](shell-60x20.txt) · [80x24](shell-80x24.txt) · [100x30](shell-100x30.txt) · [120x34](shell-120x34.txt) · [140x40](shell-140x40.txt) · [160x44](shell-160x44.txt)

`help`: [60x20](help-60x20.txt) · [80x24](help-80x24.txt) · [100x30](help-100x30.txt) · [120x34](help-120x34.txt) · [140x40](help-140x40.txt) · [160x44](help-160x44.txt)

`approval`: [60x20](approval-60x20.txt) · [80x24](approval-80x24.txt) · [100x30](approval-100x30.txt) · [120x34](approval-120x34.txt) · [140x40](approval-140x40.txt) · [160x44](approval-160x44.txt)

`palette`: [60x20](palette-60x20.txt) · [80x24](palette-80x24.txt) · [100x30](palette-100x30.txt) · [120x34](palette-120x34.txt) · [140x40](palette-140x40.txt) · [160x44](palette-160x44.txt)

`diff`: [60x20](diff-60x20.txt) · [80x24](diff-80x24.txt) · [100x30](diff-100x30.txt) · [120x34](diff-120x34.txt) · [140x40](diff-140x40.txt) · [160x44](diff-160x44.txt)

`settings`: [60x20](settings-60x20.txt) · [80x24](settings-80x24.txt) · [100x30](settings-100x30.txt) · [120x34](settings-120x34.txt) · [140x40](settings-140x40.txt) · [160x44](settings-160x44.txt)

`receipt`: [60x20](receipt-60x20.txt) · [80x24](receipt-80x24.txt) · [100x30](receipt-100x30.txt) · [120x34](receipt-120x34.txt) · [140x40](receipt-140x40.txt) · [160x44](receipt-160x44.txt)

`browse`: [60x20](browse-60x20.txt) · [80x24](browse-80x24.txt) · [100x30](browse-100x30.txt) · [120x34](browse-120x34.txt) · [140x40](browse-140x40.txt) · [160x44](browse-160x44.txt)
