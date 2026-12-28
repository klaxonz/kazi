# kazi TUI snapshots

Real frames from `Screen::draw`, captured at seven terminal sizes (60x20 up to 210x57). Separate 270x72 tests cover wide transcripts, mouse input and full-screen source reading.

[Open the local viewer](../tui-next/index.html#app/idle) for coloured frames,
[read the design system](DESIGN.md) or [browse the Rust components](../../src/agent/tui/ui/).

To refresh the reference files from the repository root, run

```sh
KAZI_TUI_SNAPSHOT=1 cargo test --locked --lib tui_snapshots
python docs/tui-next/build.py --capture
```

The first command writes fixed-width text files. The second records all
five themes and ASCII variants for the viewer. Regular tests leave both
sets of reference files untouched.

| scenario | what it shows |
|---|---|
| `idle` | welcome with project history and a quiet editor |
| `draft` | a multiline draft before sending |
| `mentions` | path completion in the middle of an existing message |
| `plan` | current step, completion count and plan reader |
| `jobs` | live background jobs with the selected command and its output |
| `rewind` | select a previous question before reviewing the scope |
| `scope` | check chat and file consequences before rewinding |
| `undo` | preview exact checkpoint ownership and file operations |
| `risk` | a force push with consequences, directory and explicit choices |
| `commands` | inline command choices and the selected result |
| `arguments` | parameter choices before filling a command |
| `followups` | interrupted task, paused messages and an unsent draft |
| `exit_draft` | explicit local save, discard, or return to a private draft |
| `queue` | paused follow-ups and their target model |
| `copied` | temporary confirmation beside the draft |
| `failure` | a provider error with recovery actions |
| `models` | model availability and a selected backup after a failure |
| `session_switch` | previous session, private draft and current conversation |
| `branch_point` | revising an earlier question in a separate conversation |
| `sessions` | full-text results, favorites and a conversation preview |
| `performance` | model timings, success rate and cost after a fallback |
| `interrupted` | review before repeating a task that made progress |
| `retrying` | a rate limit and countdown before the next attempt |
| `diagnostic` | the original response in the error reader |
| `recovered` | a previous error after a successful reply |
| `working` | plan compass, compact tool rows and live activity on the composer border |
| `long` | nine turns in the default conversation column |
| `shell` | a sequence of commands and compact results |
| `help` | the help overlay, hanging-indented wrap |
| `approval` | a command awaiting a decision with no default authorization |
| `prompts` | recent prompts in transcript search |
| `search` | matched text in messages and tool results |
| `palette` | command search above an unfinished message |
| `permissions` | reviewing a permission change from the composer |
| `nohits` | empty search with the current query |
| `diff` | a multi-file patch with wrapped lines and hunk headers |
| `reading` | Chinese prose, nested lists, links and a responsive table |
| `reader` | a matching line in a fenced code block |
| `groups` | eight calls with failure, cancellation, denial and skipped work |
| `expanded` | individual calls with one result expanded in place |
| `parallel` | concurrent calls with the optional plan sidebar |
| `progress` | live command output and a queued follow-up during a plan |
| `preview` | a saved session opened at a search result |
| `review_changes` | selecting files and reading a patch before any write |
| `conflict` | reviewing external edits before an explicit overwrite |
| `settings` | aligned settings and their scope |
| `receipt` | task details after a failed check |
| `tasks` | searchable history with a selected task and its check result |
| `completed` | a completed task with file counts, a passing check and review actions |
| `browse` | a focused tool row and new output in the composer footer |


`idle`: [60x20](idle-60x20.txt) · [80x24](idle-80x24.txt) · [100x30](idle-100x30.txt) · [120x34](idle-120x34.txt) · [140x40](idle-140x40.txt) · [160x44](idle-160x44.txt) · [210x57](idle-210x57.txt)

`draft`: [60x20](draft-60x20.txt) · [80x24](draft-80x24.txt) · [100x30](draft-100x30.txt) · [120x34](draft-120x34.txt) · [140x40](draft-140x40.txt) · [160x44](draft-160x44.txt) · [210x57](draft-210x57.txt)

`mentions`: [60x20](mentions-60x20.txt) · [80x24](mentions-80x24.txt) · [100x30](mentions-100x30.txt) · [120x34](mentions-120x34.txt) · [140x40](mentions-140x40.txt) · [160x44](mentions-160x44.txt) · [210x57](mentions-210x57.txt)

`plan`: [60x20](plan-60x20.txt) · [80x24](plan-80x24.txt) · [100x30](plan-100x30.txt) · [120x34](plan-120x34.txt) · [140x40](plan-140x40.txt) · [160x44](plan-160x44.txt) · [210x57](plan-210x57.txt)

`jobs`: [60x20](jobs-60x20.txt) · [80x24](jobs-80x24.txt) · [100x30](jobs-100x30.txt) · [120x34](jobs-120x34.txt) · [140x40](jobs-140x40.txt) · [160x44](jobs-160x44.txt) · [210x57](jobs-210x57.txt)

`rewind`: [60x20](rewind-60x20.txt) · [80x24](rewind-80x24.txt) · [100x30](rewind-100x30.txt) · [120x34](rewind-120x34.txt) · [140x40](rewind-140x40.txt) · [160x44](rewind-160x44.txt) · [210x57](rewind-210x57.txt)

`scope`: [60x20](scope-60x20.txt) · [80x24](scope-80x24.txt) · [100x30](scope-100x30.txt) · [120x34](scope-120x34.txt) · [140x40](scope-140x40.txt) · [160x44](scope-160x44.txt) · [210x57](scope-210x57.txt)

`undo`: [60x20](undo-60x20.txt) · [80x24](undo-80x24.txt) · [100x30](undo-100x30.txt) · [120x34](undo-120x34.txt) · [140x40](undo-140x40.txt) · [160x44](undo-160x44.txt) · [210x57](undo-210x57.txt)

`risk`: [60x20](risk-60x20.txt) · [80x24](risk-80x24.txt) · [100x30](risk-100x30.txt) · [120x34](risk-120x34.txt) · [140x40](risk-140x40.txt) · [160x44](risk-160x44.txt) · [210x57](risk-210x57.txt)

`commands`: [60x20](commands-60x20.txt) · [80x24](commands-80x24.txt) · [100x30](commands-100x30.txt) · [120x34](commands-120x34.txt) · [140x40](commands-140x40.txt) · [160x44](commands-160x44.txt) · [210x57](commands-210x57.txt)

`arguments`: [60x20](arguments-60x20.txt) · [80x24](arguments-80x24.txt) · [100x30](arguments-100x30.txt) · [120x34](arguments-120x34.txt) · [140x40](arguments-140x40.txt) · [160x44](arguments-160x44.txt) · [210x57](arguments-210x57.txt)

`followups`: [60x20](followups-60x20.txt) · [80x24](followups-80x24.txt) · [100x30](followups-100x30.txt) · [120x34](followups-120x34.txt) · [140x40](followups-140x40.txt) · [160x44](followups-160x44.txt) · [210x57](followups-210x57.txt)

`exit_draft`: [60x20](exit_draft-60x20.txt) · [80x24](exit_draft-80x24.txt) · [100x30](exit_draft-100x30.txt) · [120x34](exit_draft-120x34.txt) · [140x40](exit_draft-140x40.txt) · [160x44](exit_draft-160x44.txt) · [210x57](exit_draft-210x57.txt)

`queue`: [60x20](queue-60x20.txt) · [80x24](queue-80x24.txt) · [100x30](queue-100x30.txt) · [120x34](queue-120x34.txt) · [140x40](queue-140x40.txt) · [160x44](queue-160x44.txt) · [210x57](queue-210x57.txt)

`copied`: [60x20](copied-60x20.txt) · [80x24](copied-80x24.txt) · [100x30](copied-100x30.txt) · [120x34](copied-120x34.txt) · [140x40](copied-140x40.txt) · [160x44](copied-160x44.txt) · [210x57](copied-210x57.txt)

`failure`: [60x20](failure-60x20.txt) · [80x24](failure-80x24.txt) · [100x30](failure-100x30.txt) · [120x34](failure-120x34.txt) · [140x40](failure-140x40.txt) · [160x44](failure-160x44.txt) · [210x57](failure-210x57.txt)

`models`: [60x20](models-60x20.txt) · [80x24](models-80x24.txt) · [100x30](models-100x30.txt) · [120x34](models-120x34.txt) · [140x40](models-140x40.txt) · [160x44](models-160x44.txt) · [210x57](models-210x57.txt)

`session_switch`: [60x20](session_switch-60x20.txt) · [80x24](session_switch-80x24.txt) · [100x30](session_switch-100x30.txt) · [120x34](session_switch-120x34.txt) · [140x40](session_switch-140x40.txt) · [160x44](session_switch-160x44.txt) · [210x57](session_switch-210x57.txt)

`branch_point`: [60x20](branch_point-60x20.txt) · [80x24](branch_point-80x24.txt) · [100x30](branch_point-100x30.txt) · [120x34](branch_point-120x34.txt) · [140x40](branch_point-140x40.txt) · [160x44](branch_point-160x44.txt) · [210x57](branch_point-210x57.txt)

`sessions`: [60x20](sessions-60x20.txt) · [80x24](sessions-80x24.txt) · [100x30](sessions-100x30.txt) · [120x34](sessions-120x34.txt) · [140x40](sessions-140x40.txt) · [160x44](sessions-160x44.txt) · [210x57](sessions-210x57.txt)

`performance`: [60x20](performance-60x20.txt) · [80x24](performance-80x24.txt) · [100x30](performance-100x30.txt) · [120x34](performance-120x34.txt) · [140x40](performance-140x40.txt) · [160x44](performance-160x44.txt) · [210x57](performance-210x57.txt)

`interrupted`: [60x20](interrupted-60x20.txt) · [80x24](interrupted-80x24.txt) · [100x30](interrupted-100x30.txt) · [120x34](interrupted-120x34.txt) · [140x40](interrupted-140x40.txt) · [160x44](interrupted-160x44.txt) · [210x57](interrupted-210x57.txt)

`retrying`: [60x20](retrying-60x20.txt) · [80x24](retrying-80x24.txt) · [100x30](retrying-100x30.txt) · [120x34](retrying-120x34.txt) · [140x40](retrying-140x40.txt) · [160x44](retrying-160x44.txt) · [210x57](retrying-210x57.txt)

`diagnostic`: [60x20](diagnostic-60x20.txt) · [80x24](diagnostic-80x24.txt) · [100x30](diagnostic-100x30.txt) · [120x34](diagnostic-120x34.txt) · [140x40](diagnostic-140x40.txt) · [160x44](diagnostic-160x44.txt) · [210x57](diagnostic-210x57.txt)

`recovered`: [60x20](recovered-60x20.txt) · [80x24](recovered-80x24.txt) · [100x30](recovered-100x30.txt) · [120x34](recovered-120x34.txt) · [140x40](recovered-140x40.txt) · [160x44](recovered-160x44.txt) · [210x57](recovered-210x57.txt)

`working`: [60x20](working-60x20.txt) · [80x24](working-80x24.txt) · [100x30](working-100x30.txt) · [120x34](working-120x34.txt) · [140x40](working-140x40.txt) · [160x44](working-160x44.txt) · [210x57](working-210x57.txt)

`long`: [60x20](long-60x20.txt) · [80x24](long-80x24.txt) · [100x30](long-100x30.txt) · [120x34](long-120x34.txt) · [140x40](long-140x40.txt) · [160x44](long-160x44.txt) · [210x57](long-210x57.txt)

`shell`: [60x20](shell-60x20.txt) · [80x24](shell-80x24.txt) · [100x30](shell-100x30.txt) · [120x34](shell-120x34.txt) · [140x40](shell-140x40.txt) · [160x44](shell-160x44.txt) · [210x57](shell-210x57.txt)

`help`: [60x20](help-60x20.txt) · [80x24](help-80x24.txt) · [100x30](help-100x30.txt) · [120x34](help-120x34.txt) · [140x40](help-140x40.txt) · [160x44](help-160x44.txt) · [210x57](help-210x57.txt)

`approval`: [60x20](approval-60x20.txt) · [80x24](approval-80x24.txt) · [100x30](approval-100x30.txt) · [120x34](approval-120x34.txt) · [140x40](approval-140x40.txt) · [160x44](approval-160x44.txt) · [210x57](approval-210x57.txt)

`prompts`: [60x20](prompts-60x20.txt) · [80x24](prompts-80x24.txt) · [100x30](prompts-100x30.txt) · [120x34](prompts-120x34.txt) · [140x40](prompts-140x40.txt) · [160x44](prompts-160x44.txt) · [210x57](prompts-210x57.txt)

`search`: [60x20](search-60x20.txt) · [80x24](search-80x24.txt) · [100x30](search-100x30.txt) · [120x34](search-120x34.txt) · [140x40](search-140x40.txt) · [160x44](search-160x44.txt) · [210x57](search-210x57.txt)

`palette`: [60x20](palette-60x20.txt) · [80x24](palette-80x24.txt) · [100x30](palette-100x30.txt) · [120x34](palette-120x34.txt) · [140x40](palette-140x40.txt) · [160x44](palette-160x44.txt) · [210x57](palette-210x57.txt)

`permissions`: [60x20](permissions-60x20.txt) · [80x24](permissions-80x24.txt) · [100x30](permissions-100x30.txt) · [120x34](permissions-120x34.txt) · [140x40](permissions-140x40.txt) · [160x44](permissions-160x44.txt) · [210x57](permissions-210x57.txt)

`nohits`: [60x20](nohits-60x20.txt) · [80x24](nohits-80x24.txt) · [100x30](nohits-100x30.txt) · [120x34](nohits-120x34.txt) · [140x40](nohits-140x40.txt) · [160x44](nohits-160x44.txt) · [210x57](nohits-210x57.txt)

`diff`: [60x20](diff-60x20.txt) · [80x24](diff-80x24.txt) · [100x30](diff-100x30.txt) · [120x34](diff-120x34.txt) · [140x40](diff-140x40.txt) · [160x44](diff-160x44.txt) · [210x57](diff-210x57.txt)

`reading`: [60x20](reading-60x20.txt) · [80x24](reading-80x24.txt) · [100x30](reading-100x30.txt) · [120x34](reading-120x34.txt) · [140x40](reading-140x40.txt) · [160x44](reading-160x44.txt) · [210x57](reading-210x57.txt)

`reader`: [60x20](reader-60x20.txt) · [80x24](reader-80x24.txt) · [100x30](reader-100x30.txt) · [120x34](reader-120x34.txt) · [140x40](reader-140x40.txt) · [160x44](reader-160x44.txt) · [210x57](reader-210x57.txt)

`groups`: [60x20](groups-60x20.txt) · [80x24](groups-80x24.txt) · [100x30](groups-100x30.txt) · [120x34](groups-120x34.txt) · [140x40](groups-140x40.txt) · [160x44](groups-160x44.txt) · [210x57](groups-210x57.txt)

`expanded`: [60x20](expanded-60x20.txt) · [80x24](expanded-80x24.txt) · [100x30](expanded-100x30.txt) · [120x34](expanded-120x34.txt) · [140x40](expanded-140x40.txt) · [160x44](expanded-160x44.txt) · [210x57](expanded-210x57.txt)

`parallel`: [60x20](parallel-60x20.txt) · [80x24](parallel-80x24.txt) · [100x30](parallel-100x30.txt) · [120x34](parallel-120x34.txt) · [140x40](parallel-140x40.txt) · [160x44](parallel-160x44.txt) · [210x57](parallel-210x57.txt)

`progress`: [60x20](progress-60x20.txt) · [80x24](progress-80x24.txt) · [100x30](progress-100x30.txt) · [120x34](progress-120x34.txt) · [140x40](progress-140x40.txt) · [160x44](progress-160x44.txt) · [210x57](progress-210x57.txt)

`preview`: [60x20](preview-60x20.txt) · [80x24](preview-80x24.txt) · [100x30](preview-100x30.txt) · [120x34](preview-120x34.txt) · [140x40](preview-140x40.txt) · [160x44](preview-160x44.txt) · [210x57](preview-210x57.txt)

`review_changes`: [60x20](review_changes-60x20.txt) · [80x24](review_changes-80x24.txt) · [100x30](review_changes-100x30.txt) · [120x34](review_changes-120x34.txt) · [140x40](review_changes-140x40.txt) · [160x44](review_changes-160x44.txt) · [210x57](review_changes-210x57.txt)

`conflict`: [60x20](conflict-60x20.txt) · [80x24](conflict-80x24.txt) · [100x30](conflict-100x30.txt) · [120x34](conflict-120x34.txt) · [140x40](conflict-140x40.txt) · [160x44](conflict-160x44.txt) · [210x57](conflict-210x57.txt)

`settings`: [60x20](settings-60x20.txt) · [80x24](settings-80x24.txt) · [100x30](settings-100x30.txt) · [120x34](settings-120x34.txt) · [140x40](settings-140x40.txt) · [160x44](settings-160x44.txt) · [210x57](settings-210x57.txt)

`receipt`: [60x20](receipt-60x20.txt) · [80x24](receipt-80x24.txt) · [100x30](receipt-100x30.txt) · [120x34](receipt-120x34.txt) · [140x40](receipt-140x40.txt) · [160x44](receipt-160x44.txt) · [210x57](receipt-210x57.txt)

`tasks`: [60x20](tasks-60x20.txt) · [80x24](tasks-80x24.txt) · [100x30](tasks-100x30.txt) · [120x34](tasks-120x34.txt) · [140x40](tasks-140x40.txt) · [160x44](tasks-160x44.txt) · [210x57](tasks-210x57.txt)

`completed`: [60x20](completed-60x20.txt) · [80x24](completed-80x24.txt) · [100x30](completed-100x30.txt) · [120x34](completed-120x34.txt) · [140x40](completed-140x40.txt) · [160x44](completed-160x44.txt) · [210x57](completed-210x57.txt)

`browse`: [60x20](browse-60x20.txt) · [80x24](browse-80x24.txt) · [100x30](browse-100x30.txt) · [120x34](browse-120x34.txt) · [140x40](browse-140x40.txt) · [160x44](browse-160x44.txt) · [210x57](browse-210x57.txt)
