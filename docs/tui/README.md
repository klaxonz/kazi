# kazi TUI snapshots

Real frames from `Screen::draw`, captured at six terminal sizes (60x20 up to 160x44). Separate 270x72 tests cover wide transcripts, mouse input and full-screen source reading.

The visual language and the rules behind it: [DESIGN.md](DESIGN.md).

Regenerate with:

```sh
KAZI_TUI_SNAPSHOT=1 cargo test tui_snapshots
```

The test is opt-in so a normal `cargo test` never writes files. Compare a change by regenerating before and after and diffing the frames: a layout regression shows up as a changed line.

| scenario | what it shows |
|---|---|
| `idle` | welcome, editable starter prompts and session shortcuts |
| `commands` | inline command selection and the action on Enter |
| `arguments` | parameter choices before filling a command |
| `queue` | paused follow-ups and their target model |
| `copied` | temporary confirmation beside the draft |
| `failure` | a provider error with recovery actions |
| `models` | model availability and a selected backup after a failure |
| `sessions` | full-text results, favorites and a conversation preview |
| `performance` | model timings, success rate and cost after a fallback |
| `interrupted` | review before repeating a task that made progress |
| `retrying` | a rate limit and countdown before the next attempt |
| `diagnostic` | the original response in the error reader |
| `recovered` | a previous error after a successful reply |
| `working` | plan compass, compact tool rows and live activity on the composer border |
| `long` | a scrolled transcript, full width |
| `shell` | a run of shell calls: the content, not the envelope |
| `help` | the help overlay, hanging-indented wrap |
| `approval` | the approval prompt with its risk note |
| `palette` | the Ctrl+K command palette |
| `diff` | a multi-file patch with wrapped lines and hunk headers |
| `reading` | Chinese prose, nested lists, links and a responsive table |
| `reader` | a matching line in a fenced code block |
| `groups` | eight calls with failure, cancellation, denial and skipped work |
| `expanded` | individual calls with one result expanded in place |
| `parallel` | concurrent calls still running |
| `progress` | live command output and a queued follow-up during a plan |
| `preview` | a saved session opened at a search result |
| `conflict` | reviewing external edits before an explicit overwrite |
| `settings` | aligned settings and their scope |
| `receipt` | task details after a failed check |
| `tasks` | searchable history with a selected task and its check result |
| `completed` | a completed task with file counts, a passing check and review actions |
| `browse` | a focused tool row and new output in the composer footer |


`idle`: [60x20](idle-60x20.txt) · [80x24](idle-80x24.txt) · [100x30](idle-100x30.txt) · [120x34](idle-120x34.txt) · [140x40](idle-140x40.txt) · [160x44](idle-160x44.txt)

`commands`: [60x20](commands-60x20.txt) · [80x24](commands-80x24.txt) · [100x30](commands-100x30.txt) · [120x34](commands-120x34.txt) · [140x40](commands-140x40.txt) · [160x44](commands-160x44.txt)

`arguments`: [60x20](arguments-60x20.txt) · [80x24](arguments-80x24.txt) · [100x30](arguments-100x30.txt) · [120x34](arguments-120x34.txt) · [140x40](arguments-140x40.txt) · [160x44](arguments-160x44.txt)

`queue`: [60x20](queue-60x20.txt) · [80x24](queue-80x24.txt) · [100x30](queue-100x30.txt) · [120x34](queue-120x34.txt) · [140x40](queue-140x40.txt) · [160x44](queue-160x44.txt)

`copied`: [60x20](copied-60x20.txt) · [80x24](copied-80x24.txt) · [100x30](copied-100x30.txt) · [120x34](copied-120x34.txt) · [140x40](copied-140x40.txt) · [160x44](copied-160x44.txt)

`failure`: [60x20](failure-60x20.txt) · [80x24](failure-80x24.txt) · [100x30](failure-100x30.txt) · [120x34](failure-120x34.txt) · [140x40](failure-140x40.txt) · [160x44](failure-160x44.txt)

`models`: [60x20](models-60x20.txt) · [80x24](models-80x24.txt) · [100x30](models-100x30.txt) · [120x34](models-120x34.txt) · [140x40](models-140x40.txt) · [160x44](models-160x44.txt)

`sessions`: [60x20](sessions-60x20.txt) · [80x24](sessions-80x24.txt) · [100x30](sessions-100x30.txt) · [120x34](sessions-120x34.txt) · [140x40](sessions-140x40.txt) · [160x44](sessions-160x44.txt)

`performance`: [60x20](performance-60x20.txt) · [80x24](performance-80x24.txt) · [100x30](performance-100x30.txt) · [120x34](performance-120x34.txt) · [140x40](performance-140x40.txt) · [160x44](performance-160x44.txt)

`interrupted`: [60x20](interrupted-60x20.txt) · [80x24](interrupted-80x24.txt) · [100x30](interrupted-100x30.txt) · [120x34](interrupted-120x34.txt) · [140x40](interrupted-140x40.txt) · [160x44](interrupted-160x44.txt)

`retrying`: [60x20](retrying-60x20.txt) · [80x24](retrying-80x24.txt) · [100x30](retrying-100x30.txt) · [120x34](retrying-120x34.txt) · [140x40](retrying-140x40.txt) · [160x44](retrying-160x44.txt)

`diagnostic`: [60x20](diagnostic-60x20.txt) · [80x24](diagnostic-80x24.txt) · [100x30](diagnostic-100x30.txt) · [120x34](diagnostic-120x34.txt) · [140x40](diagnostic-140x40.txt) · [160x44](diagnostic-160x44.txt)

`recovered`: [60x20](recovered-60x20.txt) · [80x24](recovered-80x24.txt) · [100x30](recovered-100x30.txt) · [120x34](recovered-120x34.txt) · [140x40](recovered-140x40.txt) · [160x44](recovered-160x44.txt)

`working`: [60x20](working-60x20.txt) · [80x24](working-80x24.txt) · [100x30](working-100x30.txt) · [120x34](working-120x34.txt) · [140x40](working-140x40.txt) · [160x44](working-160x44.txt)

`long`: [60x20](long-60x20.txt) · [80x24](long-80x24.txt) · [100x30](long-100x30.txt) · [120x34](long-120x34.txt) · [140x40](long-140x40.txt) · [160x44](long-160x44.txt)

`shell`: [60x20](shell-60x20.txt) · [80x24](shell-80x24.txt) · [100x30](shell-100x30.txt) · [120x34](shell-120x34.txt) · [140x40](shell-140x40.txt) · [160x44](shell-160x44.txt)

`help`: [60x20](help-60x20.txt) · [80x24](help-80x24.txt) · [100x30](help-100x30.txt) · [120x34](help-120x34.txt) · [140x40](help-140x40.txt) · [160x44](help-160x44.txt)

`approval`: [60x20](approval-60x20.txt) · [80x24](approval-80x24.txt) · [100x30](approval-100x30.txt) · [120x34](approval-120x34.txt) · [140x40](approval-140x40.txt) · [160x44](approval-160x44.txt)

`palette`: [60x20](palette-60x20.txt) · [80x24](palette-80x24.txt) · [100x30](palette-100x30.txt) · [120x34](palette-120x34.txt) · [140x40](palette-140x40.txt) · [160x44](palette-160x44.txt)

`diff`: [60x20](diff-60x20.txt) · [80x24](diff-80x24.txt) · [100x30](diff-100x30.txt) · [120x34](diff-120x34.txt) · [140x40](diff-140x40.txt) · [160x44](diff-160x44.txt)

`reading`: [60x20](reading-60x20.txt) · [80x24](reading-80x24.txt) · [100x30](reading-100x30.txt) · [120x34](reading-120x34.txt) · [140x40](reading-140x40.txt) · [160x44](reading-160x44.txt)

`reader`: [60x20](reader-60x20.txt) · [80x24](reader-80x24.txt) · [100x30](reader-100x30.txt) · [120x34](reader-120x34.txt) · [140x40](reader-140x40.txt) · [160x44](reader-160x44.txt)

`groups`: [60x20](groups-60x20.txt) · [80x24](groups-80x24.txt) · [100x30](groups-100x30.txt) · [120x34](groups-120x34.txt) · [140x40](groups-140x40.txt) · [160x44](groups-160x44.txt)

`expanded`: [60x20](expanded-60x20.txt) · [80x24](expanded-80x24.txt) · [100x30](expanded-100x30.txt) · [120x34](expanded-120x34.txt) · [140x40](expanded-140x40.txt) · [160x44](expanded-160x44.txt)

`parallel`: [60x20](parallel-60x20.txt) · [80x24](parallel-80x24.txt) · [100x30](parallel-100x30.txt) · [120x34](parallel-120x34.txt) · [140x40](parallel-140x40.txt) · [160x44](parallel-160x44.txt)

`progress`: [60x20](progress-60x20.txt) · [80x24](progress-80x24.txt) · [100x30](progress-100x30.txt) · [120x34](progress-120x34.txt) · [140x40](progress-140x40.txt) · [160x44](progress-160x44.txt)

`preview`: [60x20](preview-60x20.txt) · [80x24](preview-80x24.txt) · [100x30](preview-100x30.txt) · [120x34](preview-120x34.txt) · [140x40](preview-140x40.txt) · [160x44](preview-160x44.txt)

`conflict`: [60x20](conflict-60x20.txt) · [80x24](conflict-80x24.txt) · [100x30](conflict-100x30.txt) · [120x34](conflict-120x34.txt) · [140x40](conflict-140x40.txt) · [160x44](conflict-160x44.txt)

`settings`: [60x20](settings-60x20.txt) · [80x24](settings-80x24.txt) · [100x30](settings-100x30.txt) · [120x34](settings-120x34.txt) · [140x40](settings-140x40.txt) · [160x44](settings-160x44.txt)

`receipt`: [60x20](receipt-60x20.txt) · [80x24](receipt-80x24.txt) · [100x30](receipt-100x30.txt) · [120x34](receipt-120x34.txt) · [140x40](receipt-140x40.txt) · [160x44](receipt-160x44.txt)

`tasks`: [60x20](tasks-60x20.txt) · [80x24](tasks-80x24.txt) · [100x30](tasks-100x30.txt) · [120x34](tasks-120x34.txt) · [140x40](tasks-140x40.txt) · [160x44](tasks-160x44.txt)

`completed`: [60x20](completed-60x20.txt) · [80x24](completed-80x24.txt) · [100x30](completed-100x30.txt) · [120x34](completed-120x34.txt) · [140x40](completed-140x40.txt) · [160x44](completed-160x44.txt)

`browse`: [60x20](browse-60x20.txt) · [80x24](browse-80x24.txt) · [100x30](browse-100x30.txt) · [120x34](browse-120x34.txt) · [140x40](browse-140x40.txt) · [160x44](browse-160x44.txt)
