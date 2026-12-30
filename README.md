# kazi

> *kazi* is Swahili for "work" — it works so you don't have to repeat yourself.

**A from-scratch AI agent for your terminal.** One binary, no agent framework.
It talks to any OpenAI-compatible API (OpenAI, DeepSeek, Kimi,
Qwen, OpenRouter...), Anthropic Claude, and local Ollama — and can read/write files,
run shell commands (with your approval), and fetch web pages while doing so.

```text
$ kazi run "read the LICENSE files and diff their grants in one line"
provider: openai-compatible deepseek-chat (https://api.deepseek.com/v1)
task: read the LICENSE files and diff their grants in one line

>> read_file  [ok] MIT License ...
>> read_file  [ok] Apache ...

MIT grants permissive reuse with attribution; Apache-2.0 additionally contains an
explicit patent grant and NOTICE-file requirements.
```

## Install

```sh
cargo install kazi
```

Building from source on Windows with the GNU toolchain needs **one** extra thing:
a complete MinGW-w64 on `PATH`.

```text
rustup target x86_64-pc-windows-gnu       # what most Windows setups already are
scoop install mingw-msvcrt                # or any full MinGW-w64 build
```

Why: `rust-mingw` (the component rustup installs for the GNU target) ships `ld`,
`dlltool` and the import libraries, but **not `as.exe`**. `dlltool` shells out to
an assembler when it writes an import library, so linking anything that pulls in
`windows-sys` fails with:

```text
error: error calling dlltool 'dlltool.exe': program not found
```

Pointing `PATH` at `rustlib/<target>/bin/self-contained` does not help — it has
the same missing `as`. Expose a real MinGW-w64 `bin` directory instead (MSVCRT
flavour pairs with the CRT `rust-mingw` links against). If your `PATH` builds
itself from a variable like scoop's `%SCOOP_PATH%`, add the MinGW `bin`
directory as a literal entry as well: Windows does not expand that reference
when it composes the environment block for a new process.

MSVC (`x86_64-pc-windows-msvc`) needs no MinGW, but requires the Visual Studio
Build Tools C++ workload.

## Configure (keys stay out of the file)

```sh
kazi                       # first run offers to create the config and walks you through
kazi config --init         # or do it explicitly: writes the example, prints the path
kazi auth set deepseek     # store a key locally (hidden prompt); env vars still win
kazi providers             # see what is configured and which keys are ready
```

Bare `kazi` with no config offers to create one, then asks for provider and model
and stores the key — the choice is written back to `config.toml`, so the next
launch goes straight to work. `/auth` inside a session shows where the current
provider's key comes from, and a 401 tells you the exact `kazi auth set <nick>`
command that fixes it.

`config.toml` (excerpt):

```toml
provider = "deepseek"            # default when --provider is omitted

[ui]
theme = "dark"                   # dark | light | nord | solarized | mono (preview with /theme)
# tools = "smart"                # smart | detailed | compact | hidden
# summaries = "auto"             # auto | expanded | hidden (Alt+S for this session)
# bell = true                    # ring the terminal when a task finishes

[agent]
# fallback = "ollama/qwen3:14b"  # suggest this backup in /model after a failure
# auto_fallback = false          # allow sending the conversation to the backup
# delegate_model = "ollama/qwen3:14b"
# delegate_models = ["deepseek/deepseek-chat"]
# max_usd_per_task = 1.00        # stop between rounds once the task costs more

# Optional input budget. Provider limits still apply.
# Omit this to use the discovered window and input limit.
[models."deepseek-chat"]
context_tokens = 128_000

# Request settings use the full provider/model route.
# [models."gateway/remote/auto/model"]
# reasoning_effort = "high"     # only if this model advertises high
# Only for a gateway that documents reasoning_content as a public summary.
# Leave this unset for raw reasoning, private, signed or encrypted data.
# reasoning_content_is_summary = true
# max_output_tokens = 12000     # independent per-response limit

# kazi ships no prices: an unpriced model shows tokens, never a guessed number.
[usage.prices."deepseek-chat"]
input = 0.27                     # USD per 1M input tokens
output = 1.10                    # USD per 1M output tokens
# cache_read = 0.027             # default: the input price

[providers.deepseek]
type = "openai"                  # any OpenAI-compatible endpoint
base_url = "https://api.deepseek.com/v1"
api_key_env = "DEEPSEEK_API_KEY"
model = "deepseek-chat"
# models = ["deepseek-chat", "deepseek-reasoner"]  # extras the /model picker offers (optional)

[providers.anthropic]
type = "anthropic"
api_key_env = "ANTHROPIC_API_KEY"
model = "claude-sonnet-4-5"

# Command Code's Provider API works like any other upstream: one API over
# every top model, OpenAI *and* Anthropic wires. Same key as the CLI
# (Studio -> API keys); Claude models answer only on the Anthropic wire.
[providers.commandcode]
type = "openai"                  # OpenAI wire: deepseek/*, Kimi, GLM, Qwen, grok, gemini...
base_url = "https://api.commandcode.ai/provider/v1"
api_key_env = "CMD_API_KEY"
model = "deepseek/deepseek-v4-pro"

[providers.commandcode-claude]
type = "anthropic"               # kazi appends /v1/messages, so the root stops one segment earlier
base_url = "https://api.commandcode.ai/provider"
api_key_env = "CMD_API_KEY"
model = "claude-sonnet-5-5"

[providers.ollama]
type = "ollama"                  # local, needs no key
model = "qwen3:14b"

[tools]
allow_commands = ["cargo build", "cargo test", "git status"]  # trusted foreground prefixes at project root
# sandbox_root = "D:/Code"       # file tools stay inside this directory
```

## Use

Interactive chat is the **full-screen TUI** and the only chat mode. A real
terminal (stdin and stdout) is a hard requirement; scripts, pipes and CI use
`kazi run`, which needs none:

```sh
kazi                          # TUI chat (same as `kazi chat`)
kazi run "fix the flaky test" # one task, non-interactive, exit code 0/1/2
```

Chat and `run` share the same engine and sessions.

[See the terminal layouts](docs/tui/) or open [the offline comparison](docs/tui-next/index.html#app/idle) locally. Press `Shift+X` to switch between a captured frame and the interactive prototype.

- **Start with a draft.** The welcome screen lists up to three saved conversations from this directory.
  Click one to select it in the session browser, then press `Enter` to resume.
  When the list is empty, click an example to edit it. You can also press
  `Tab` to cycle through examples. Edit the text and press `Enter` to send it.
  `Ctrl+R` opens saved sessions, `F2` opens settings, and `F1` shows shortcuts.
  Press `Tab` inside help to switch between shortcuts and commands.
  In a menu or reader, press or click `F1` to reveal the current actions.
  Press it again to hide them. Closing the menu also hides its shortcuts.
  File and permission confirmations keep their decision keys visible.
- **Read one conversation column.** A question starts with `›` on the panel
  background. Its text lines up with replies and drafts. Logs and code stay
  literal. Questions over six lines or at least 600 characters long start
  folded. Click the question or press `Enter` or `Space` in browse mode to
  expand it. Press `e` for the full text or `y` to copy the original question.
- **Check the next request above the cursor.** The dial before the model
  shows the selected reasoning level. Click to see native options. `◎` means
  provider default and `○` can represent an explicit `none`.
  The directory and Git branch sit next to the model when space allows,
  moving into the header in narrow windows. Click the directory for its
  full path. Permissions and estimated context use stay above the draft.
  Click a field for details or to change it when available. `/model` shows
  the full route and `/context` shows used and remaining tokens.
  In `~32% ━━━━━━──────────┃──── 100k ×2`, the tick marks the automatic
  compaction threshold and `×2` counts successful summaries. The fill can
  extend past the tick. Disabling automatic compaction hides it. In ASCII
  mode the fill, empty track and tick use `#`, `-` and `|`. Narrow terminals
  can omit the count or the bar. Click the percentage for details. The latest
  answer keeps a compact receipt with elapsed time and reported usage. Open
  it or use `/tasks` for exact counts, including past turns. Costs appear
  only when pricing is available.
- **Choose a command.** Type `/` or press `Ctrl+K`, then move with `↑` or `↓`.
  Click a suggestion or press `Enter` to open a view or read a report.
  For example, `/res` opens the session list. Press `Enter` again to resume
  the selected chat. Actions such as `/clear`, `/exit`, `/yolo`, `/retry` and
  project commands are inserted for review. Fully typed commands run on
  the first `Enter`. For several inline choices, `Tab` and `Shift+Tab` move forward
  and back. `→` at the end of the draft inserts the highlighted choice. `Tab`
  fills a unique match. Inside the command palette, `Tab` always inserts.
  `Esc` cancels the selection. `Ctrl+K` preserves your draft and caret.
- **Answers are rendered.** Markdown is formatted, fenced code is syntax
  highlighted (Rust, Python, JS/TS, JSON, TOML, YAML, shell, C/C++, Go, Java,
  SQL, HTML, CSS). The conversation uses the full terminal width with a
  two-cell margin on each side. Questions, streamed answers, lists and quotes
  reflow to the available columns when you resize or toggle the sidebar.
  Very narrow panes use every cell.
  The editor stays at the bottom and grows upward for multiline drafts. Logs
  and source files can use the full width.
  Hover over a linked title to preview the URL or click to copy it. On narrow
  screens, wide tables stack values under their column names. Tables respect
  Markdown column alignment. Major headings have a blank line on each side.
  Both chat and the answer reader distinguish emphasis, inline code, list
  markers and quotes. Table rules separate wrapped records. Copying a block
  or answer preserves its source. Quoted notes, tips and warnings have distinct labels.
- **Work with a code block.** Click `Open` to read the block full screen or `Copy`
  to copy its contents with the original indentation and no line numbers. The
  controls appear when the closing fence arrives and there is room for both.
  `Ctrl+click` a reply to read its source. Use `[` and `]` to select a code block,
  `b` to open it and `Esc` to go back.
- **Read while a reply streams.** Scroll up to keep your place as output arrives.
  A thin marker shows your position in the right margin. Move the pointer there
  to reveal the track, drag the marker to jump, or click above or below it to turn
  a page. Page turns and `PgUp` / `PgDn` leave one line of overlap. Click
  `↓ Latest` or the new line count, scroll to the bottom, or press `Ctrl+End`
  to resume following the reply. The scrollbar hides at the bottom.
- **Follow tool calls in order.** Consecutive reads, directory listings and file
  lookups share a short tree. Groups of six or more and repeated URL fetches
  start folded. Click the heading to toggle a group. Failed and stopped calls
  stay visible. Searches show the scope and match count. Expand for hits.
  Edits show changed lines and open their patch when clicked.
- **Watch a command run.** Queued commands wait for execution before the timer
  starts. Smart mode shows the latest five lines in place and folds ordinary
  successes to one row. Only process output counts toward the preview or
  omitted line count. Standard error is highlighted separately. A supplied intent
  accompanies the actual command or target. Click to expand to ten rows or again
  to collapse. Live text stays out of search and copy until the result arrives.
- **Inspect a result in place.** Click an individual file or fetch to preview
  up to eight wrapped rows. `Ctrl+O` cycles through Smart, Detailed (arguments,
  previews and timings), Compact (one row per call or group) and Hidden
  (approvals, failures and changes remain visible) for this session only.
  Save a default in `F2` → Tool previews or with `/details smart|detailed|compact|hidden`.
  Older `details = true` and `false` select Detailed and Compact respectively.
- **Read the full output.** Click `Full output` below a long preview or
  `Ctrl+click` the tool. `Ctrl+G` opens the latest result and `/last [n]` opens
  retained output. For commands, `c` copies the process streams (stdout,
  then stderr), without the exit status, approval, or checkpoint notes.
  A single warning summarizes undo coverage. Use `/task N` for each command,
  its working directory, approval source and checkpoint details, or
  `/allow history` for the permission log. On failure, the preview keeps
  diagnostic lines and test totals. Click the underlined line or `View output`
  to open the log. Press `d` to return to the first diagnostic and `Esc` to go
  back. Receipts report command exits separately from configured checks.
  Only a successful rerun of the same command in the same directory resolves
  an earlier nonzero exit within that task. The full-screen reader wraps long lines. Press `w` to switch
  to aligned columns and scroll with `←` / `→`. Press `w` again to restore
  wrapping. `/diff [n]` opens a patch. In a patch, `[` and `]` move between
  files and `{` and `}` move between hunks. Press `n` to toggle line numbers
  in code and patches.
- **Annotate an answer.** `Alt+N` opens the answer you are reading, or the latest answer. `/review answer` also opens it. Use `Space` and the arrows or drag across lines. `b` selects a block. Press `Enter` to add or edit a note, `[` or `]` to jump, `d` to delete and `u` to undo. `p` opens an editable draft in source order. Review it with `Enter` and confirm with `y`. Your message editor stays separate. Unsent notes live in the open session.
- **Review Git changes.** `/review` selects a scope. `staged` compares HEAD to the index, `unstaged` compares the index to the working tree, and `worktree` shows both separately for tracked files. `base main` uses the merge base through HEAD. `commit SHA` compares with the first parent. `pr NUMBER` or `pr URL` reads a pull request through `gh`. Use `/review last` to reopen a snapshot. Use `/project:review` to call an existing custom prompt named `review`.
- **Inspect and verify.** Select a hunk with `h` or a file with `f`. `a` sends the displayed snapshot and saved notes for analysis without tools. `g` returns to findings. Use `Enter` to locate a finding, `d` to discuss it and `i` to ignore it. `Space` selects a proposed single-line replacement on an exact addition. Press `f` to review selected fixes and `y` to apply them to the working tree under current permissions. Nothing is staged, committed or posted to a PR. `v` checks the expected file and line content. A matching replacement confirms the textual edit only. Run the relevant tests to verify behavior.
- **Run a command yourself.** In an empty chat editor type `!python -u verify.py`. Confirm the current project, sharing scope and risks with `Enter`, then `y` to run once. This does not authorize the model or make a model request. The next normal chat message in that session includes the command, directory, status and up to 8,192 characters of output. Commands are unavailable in read-only and plan modes. Wait for a busy task to finish or use another session. `Ctrl+C` cancels editing or stops the running command. `Esc` backs out of confirmation, then puts the command in the ordinary message editor. Pasted and recalled messages starting with `!` are ordinary text.
- **Keep output local.** Type `!!` instead of `!` to keep the command and output in memory for the open session. `Alt+J` opens the full output. Use `←/→` to switch records, mark a line with `Space`, move to the last line and press `Enter` to insert just those lines into the draft. `r` recalls the command for a new review. Closing the session discards the local records. The command itself can still write files and access the network.
- **Reference a file.** Type `@settings` to search project files by name, relative path and recent use. Use `↑/↓`, `Enter` or click a match. `Esc` hides the list. Type `@src/main.rs:30-80` for inclusive lines or `@"文 档/settings.rs":2-3` for a name with spaces. The picker and loader honor ignore rules and refuse links and paths outside the project. Each excerpt is capped at 64 KiB **after** selecting lines.
- **Review attachments.** Press `Alt+I` or click the attachment summary. Choose an item with `↑/↓`. For text use `s` and enter a range, or click the first and last line. An empty range restores the whole-file preview. `PgUp/PgDn` scroll, `d` removes, `r` reloads and `Esc` returns. If a file changed after review, reload it and check again. Fix or remove failed attachments before sending.
- **Paste screenshots.** Use `Ctrl+V` in the message or queue editor if your terminal delivers that key. Path references like `@shot.png` also work. Review the dimensions and thumbnail of each image. Clipboard screenshots follow file references in paste order. Reloading a screenshot reads the current clipboard. Draft and queue recovery remember the image count only. Paste again or remove expired images after restarting. Sent images become part of the conversation. The limit is 5 MiB per image, 16 screenshots and 32 distinct file selections per message.
- **Look up a command while writing.** Press `Ctrl+K`, type to filter, then press
  `Tab` to put the command in the editor. Add arguments before running it.
  An unfinished message returns with its caret when you run the command or
  press `Esc`. If suggestions are visible, `Esc` hides them first.
- **Run sessions side by side.** Press `F11` or use `/dashboard`. The `K`
  in a chat header and the session counts open the same full-screen view.
  Use `Alt+Left` and `Alt+Right` to switch between open sessions. While a
  task runs, `Ctrl+N` starts a separate chat in the same folder. Each chat
  has its own agent, draft, queue, permissions, jobs and cancellation.
- **Switch conversations.** Press `Ctrl+R` or click the session switcher. The previous conversation is selected when available. Search by name, folder or message, then use `F3` to preview or `Enter` to open the matching passage. The list marks unsent work and distinguishes saved drafts, paused queues and interrupted requests. It never searches draft or queue text. Switching between open sessions keeps the draft, caret, reading position and running queue. Reopening saved work restores its draft and pauses a saved queue for review. By default drafts live only in this window. Use `/queue persist on` for local storage across restarts.
- **Read an answer.** `/answer` opens the latest answer. At idle, press
  `Esc` to browse the conversation, `[` or `]` for the previous or next turn,
  `a` for the answer and `e` for the reader. `Ctrl+click` on the answer opens
  its source. In the reader, `m` switches between Markdown and the formatted
  answer. Use `i` for the outline, `{` and `}` for headings, `j` and `k` for
  paragraphs, `p` to copy the current paragraph and `c` for the original
  answer. `b` opens code and `t` opens a table. Use `w` in code to switch
  wrapping, the horizontal arrows to pan and `c` to copy the source.
  `Esc` returns one level without losing the draft or search.
- **Scan the result.** Reads stay in request order. A batch tracks completed,
  running and queued calls. Expand the group to see each path and range.
  Failed reads keep a reason even when folded. Search previews show hits
  from different files first. Click a file or use `←` / `→` on a focused
  search in browse mode to inspect its matches. Press `e` for the full result.
  After a successful edit, one row shows the net change. Open `View diff`
  for the file list and patches. `Undo` is available for live checkpoints.
  A successful foreground command shows its exit status with `View output`.
  Use `Details` for the task audit, `Ctrl+O` for individual operations and
  `/last [n]` for the original output. Command exits and required checks
  are tracked separately.
- **Follow a checklist.** Updates share one progress row. A completed
  checklist folds after two seconds or when you ask another question.
  Use `/plan pin` to keep it visible and `/plan unpin` to release it.
  `/todos` shows the latest steps. Pending reviews and unresolved work
  remain visible.
- **Follow a public summary.** If the model provides one, the latest lines
  replace the waiting animation. Starting a tool folds that segment. When
  the answer starts, click `Thinking summary` or press `Enter` on it in
  browse mode to restore the individual segments in order with the tools.
  A segment opened manually stays open while the answer streams.
  Press `Alt+S` or use `/thinking [auto|expanded|hidden]` to switch the
  current session. Expanded keeps all segments open. Hidden shows only the
  waiting indicator before a tool or answer. Save a default with `F2` then
  `s`. New and reopened sessions use that default. The display setting does
  not alter `/effort`, provider requests or retention. Public summaries stay
  with their saved assistant messages and can be reviewed after reopening
  the session. Answer copies and Markdown exports omit them.
- **Find the original question.** When the entire viewport belongs to one
  reply and its prompt has scrolled away, click `Back to question` at the
  top or press `Alt+P`. In browse mode the footer counts questions, including
  rounds with several tools. Use `p` to return to the question, `[` and `]`
  to switch turns, and `a` to see the last answer in the turn. Press `z` to
  fold a past turn or reopen it. Folded summaries flag unfinished work and
  problems. Jumping to a search match opens just the folds containing it.
  `Ctrl+End` resumes following the latest output.
- **Find a passage.** Press `Ctrl+F` to browse recent prompts or type to search
  the transcript. On a question, press `Tab` to insert it at the current caret without sending. Press `Ctrl+R` in Find to search saved sessions for the same text. Clear the query with `Ctrl+U` to return to the prompt list.
  Matches are underlined, including inside long paths. Press `Enter` to jump to
  an item or `Ctrl+E` to open it at the matching text. In a reader, `Ctrl+F`
  edits the query, `Ctrl+U` clears it and `Enter` applies it. `F3` and `Shift+F3`
  cycle through matches. Use `PgUp` and `PgDn` for pages, `g` and `G` for the
  start and end, `c` to copy the text without decorations, and `Esc` to go back
  one level. The original draft and search selection stay in place.
- **Change the next request.** Click the directory in the header for its full
  path. Click a setting above the draft, press `Enter` to apply a permission
  or effort change, or `Esc` to cancel. Model and effort changes are available
  while idle. When an approval arrives while you type, press `F2` to focus it.
- **Follow the workspace.** Chat starts in a single column unless you have a saved sidebar preference. Use `Ctrl+B` or `/sidebar on` to enable the workspace. It appears at 116 columns and 15 rows or more when there is a plan, an edited file, a live job, a delegated task or a queued message. The sidebar ends above the full-width editor. Click an arrow to fold a section, a file for its latest result or a section label to open its list. With one column the plan sits above the conversation and the queue above the prompt.
- **Follow a sub-agent.** Press `F4`, click Agents, or run `/agents`. Use `↑↓` to switch between live workers. The preview shows the model, elapsed time, recent tools and retry activity. `Enter` opens a searchable snapshot. `Esc` returns to the live list or chat.
- **Retry one failed agent.** Once the parent task finishes, select a failed read-only agent and press `r`. Kazi checks that its original request is still in history and its model remains approved. The new attempt returns its own report without rerunning the parent or siblings. Writable agents require a fresh request. The list covers the latest delegation task in the current open chat and resets on session change.
- **Check a plan or job.** In `/todos` or `/jobs`, use the arrow keys to select an item. Press `Enter` for the full plan or the selected job's latest 60 lines. Press `Ctrl+F` to search, `c` to copy and `Esc` to return. The job list keeps your selection when a process finishes. `/jobs <id>` opens that job directly.
- **Adjust conversation layout.** Open `/reading` or press `F2` then `r`.
  Preview changes with `Space`, reset one field with `x` or all with `d`,
  then save with `Enter` or cancel with `Esc`. Choose which reply statistics
  and status fields to show. Plain replies hide statistics by default.
  `/task` keeps the recorded details. Click the project name for the full
  path. Projects with the same name show enough parent folders to tell
  known workspaces apart.
- **Try a layout for this session.** Use `/compact-mode [normal|compact]`
  and `/timestamps [off|brief|full]` independently. Brief shows UTC at
  questions, day changes and gaps of at least five minutes. Full gives
  the date and time of each timed message. Check the message details if
  the text leaves too little room. Old messages without times stay undated.
- **Keep reading while changing settings.** In `F2` settings, press `t` to choose a tool display mode or use `Enter` to toggle the sidebar or completion bell. Review permission changes before applying them with `Enter`. Theme, sidebar and preview changes keep your place in the conversation. A successful copy briefly shows `Copied`. If a preference cannot be saved, the current session keeps the change and shows why the write failed.
- **Open reports on demand.** `/status`, `/context`, `/usage`, `/usage models` and `/cost` open a reader. An empty plan or queue gives a brief message in the composer. `PgUp` and `PgDn` scroll, `c` copies the report and `Esc` returns to your draft.
- **Continue interrupted work.** Stopping or losing a stream keeps the question, visible answer and completed tool results in the chat. Type a follow-up or use `/retry continue` to build on them. Check uncertain command outcomes before acting again. Stopping leaves file edits in place. Use **View diff** or `/undo` to review changes. File recovery cannot reverse external actions.
- **Regenerate or edit.** `/retry` starts again from the original question. Text and known reads can be retried directly. Earlier writes, commands and uncertain actions require confirmation. `/retry edit` borrows the composer and Esc restores the existing draft and caret. `/retry check` opens the recorded check output. In `/model`, Enter switches without sending. F8 reviews an eligible retry on a new model and `y` confirms. Open **More** or `/task` for details. In F5, press F2 to expand earlier attempts, including their errors and patches.
- **Recover a paused queue.** On a failed or stopped head, `/retry` retries that item alone. `/retry queue` resumes later messages only after a successful retry. `/retry skip` shows the next message and asks before dropping the current one. `/retry edit` edits the matching queue entry. A stopped direct prompt leaves queued items paused.
- **Inspect the cause.** Click `Details` to inspect a diagnostic and press `c` to copy the original response retained by the provider client. Starting another task folds the earlier error into one line. Reopen it with `/task [id]` and select `View error details`.
- **Track progress.** The composer shows when kazi is waiting for a response, generating text, using tools or waiting to retry. Long foreground commands show elapsed time and up to three recent lines of output once they have run for a second. The live preview samples a 4 KiB tail from stdout and stderr. Buffered programs may be quiet until they flush. `/usage` includes first-round time to first token when measured. If a configured check fails, open the result and choose `Draft a fix for the failed check`. Review the draft and press `Enter` to send it.
- **Review the result.** The latest change summary previews up to three files with available line counts and the configured check result. Click `View diff`, `Details` or `Undo` to review the patch, inspect the task or open a confirmation. Older results collapse to one line.
- **Find a finished task.** `/tasks [filter]` searches this session, including archived records. Use `/` to filter by goal or `#number`, `Ctrl+U` to clear, and `Esc` to finish filtering. Use the arrow keys to select, `Enter` for details and `d` for a recorded diff. With an empty draft while idle, `e` prepares an export command. Add an optional path and press `Enter` to write the file.
- **Task details are available on demand.** `/task [id]` opens a finished task with its outcome, elapsed time, recorded changes, and the last configured check. Click a task result to open the same panel. From there you can inspect the patch, confirm undo for checkpointed files, or run the original task again. `/diff task [epoch]` opens a patch by checkpoint number.
- **Follow the conversation.** `›` marks your question, aligned with the answer below it.
  A live `Thinking…` marker appears where the reply will begin. The first
  visible text replaces it. Tools show their own activity, then the marker
  returns if the model needs more time. Scroll up to read earlier messages
  while a short status above the editor tracks the running task.
- **Browse mode.** At idle, `Esc` moves focus to the transcript and preserves the draft. `j`/`k` move between tools and finished tasks. `g`/`G` jump to the first or newest item. `Enter` expands a folded group, toggles a tool preview or opens a patch or task. `Space` toggles a group and `e` opens the full result. `i` or `Esc` returns to typing. While scrolled up, click `↓ N new` or press `Ctrl+End` to follow the tail.
- **Stop or follow up.** Click `■` (`[x]` in ASCII) at the right of the editor
  to stop immediately. Pressing `Esc` dismisses any suggestions first.
  Your draft stays in place. Type
  a follow-up and click `Queue` or press `Enter` to run it after this task.
- **The input stays yours.** Click in the composer to focus it and place the caret.
  `Ctrl+Z`/`Ctrl+Y` undo and redo an editing run, `Ctrl+←/→` move by
  word, `Ctrl+Delete`/`Ctrl+Backspace` delete one.
  `Ctrl+J` starts a new line (also `Shift+Enter` or `Ctrl+Enter` when the terminal sends the modifier). After six displayed rows, the editor shows how many rows are hidden above or below. Press `F7` to expand or shrink the editor.
  `↑/↓` moves by displayed row, then browses history at the edges. `Esc` or moving past the newest entry restores the original draft, caret and undo stack. Editing a preview makes it the draft.
  A bracketed paste is one undo step. Line endings become LF. Tabs, blank lines and surrounding whitespace stay in the message. Only single-line input can run a slash command. For a message beginning with a slash, include a line break with `Ctrl+J`.
  A paste longer than six lines or at least 600 characters folds into a line and character count in the compact editor. `F8` toggles the latest block. Editing inside it removes the fold. Backspace just after a folded block or Delete just before it removes the entire block. Undo restores it.
- **Reuse earlier input.** Press `F6` to search. `Tab` cycles through all entries, this project and this session. `F2` filters messages or commands. Select a row with `↑/↓` and scroll its preview with `PgUp/PgDn`. `Enter` inserts the text at the caret without running it. `Esc` returns to the draft. New chat history entries include the project directory, session name and input type in the local plaintext history file. Older entries appear under All.
- **Set a draft aside.** Press `F9` to stash one draft for this session. Press it again to restore the draft or swap it with your current text. Both keep their caret positions.
- **Choose where the next message goes.** During a task, `Enter` queues a
  follow-up by default. Press or click `Alt+M` to cycle the action beside
  the draft, then press `Enter` or click the action. `[ui] busy_enter = "steer"`
  in the config changes the default to Steer.
  - **Steer** adds a correction at the next model decision. Use `Alt+M`
    during approval to compose one before deciding on the action. Pending
    writes are reconsidered. Running commands can still have side effects.
    `Alt+U` withdraws the latest pending correction or retrieves a missed
    one if the turn ended first. Missed messages stay in this window.
  - **Stop & send** stops the current task and waits for tool results. If
    an outcome is unknown, check `/task` and the working tree, then retrieve
    the message with `Alt+U` and decide whether to send it.
  - **BTW** or `/btw question` asks the current model a separate question
    with recent visible conversation and no tools. `Alt+B` opens a side
    editor without moving the main caret. `Alt+C` copies the answer,
    `Alt+X` closes it and `Alt+A` explicitly adds the exchange as a new
    prompt. Only that last action brings it into the main conversation.
- **Review follow-ups before they run.** Press `Alt+Up` to manage follow-ups without clearing your draft, click a preview or use `/queue`. The panel holds the queue while open. `Enter` edits or saves, `Ctrl+J` inserts a newline, `Shift+↑/↓` reorders and `Delete` removes. In the list, `Ctrl+Z` restores a removed item and its settings before you close the panel. Restoring an item or cancelling an edit with `Esc` pauses execution. Another `Esc` closes the panel. Press `p` in the list to pause or resume. With a paused queue and no running task, `Enter` sends the draft now and `Alt+Down` appends it to the queue.
  While a task runs or the queue is paused, `F10` puts a draft ahead of existing pending messages. Review an interrupted, failed or retargeted first item before inserting ahead of it. The queue editor shares the main editor's movement, undo, mouse placement, `F7` and `F8` controls. Type `@path` and press `Tab` to complete a file reference.
  When idle, `/queue next` runs just the first item. A failure, failed check or cancellation leaves the item at the front and pauses the queue. After stopping a task, `/retry edit` restores its prompt for editing without sending it. For an interrupted follow-up it opens the matching queue item. An edited or deleted follow-up cannot be resent from its old receipt.
- **Continue in the current directory.** Use `kazi -c` or `kazi chat --continue` for the most recently active unarchived chat in this folder. Use `kazi chat --resume <name>` for a specific session.
- **Recover work after a restart.** Drafts and waiting messages stay in memory by default. `/queue persist on` saves the current and stashed drafts, their caret positions, waiting messages and running request on this device for this chat. The files are plaintext. `/queue persist off` removes the saved draft and queue. On normal exit Kazi flushes the latest edit. An abrupt shutdown can lose edits made before the last save.
- **Review interrupted work.** Nothing runs automatically on reopen. In `/queue`, check the first item for partial work. Press `p` to retry just that interrupted or failed item, then review the remaining paused messages. When all remaining messages are pending, `p` resumes the queue. A changed model, reasoning level, output limit, permission or working directory pauses the queue. Press `t` to use current settings for the selected item. A follow-up enters input history when it starts.
- **Scrolling up pauses automatic scrolling.** The status line shows how many new lines arrived. Click that count or press `Ctrl+End` to return to the latest output.

### Keyboard focus

In chat, `F1` shows shortcuts and `F2` opens settings. In a menu, `F1`
toggles local hints. A confirmation, approval or open panel handles keys
before the editor. `Esc` dismisses one interaction at a time, including
inline suggestions and temporary commands. In the work area it stops
a running task or switches between writing and browsing when idle.

| Focus | Keys and effects |
| --- | --- |
| Chat | `Ctrl+K` commands, `Ctrl+F` Find, `Ctrl+R` saved sessions, `Ctrl+P` permission picker |
| Idle chat | `Ctrl+T` selects a model, `Ctrl+N` prepares `/new`. Enter confirms, Esc cancels. |
| Chat history | `F3` / `Shift+F3` next / previous hit, `F4` agents, `F5` tasks, `Ctrl+G` latest tool result. `Ctrl+L` leaves the transcript searchable. |
| Draft | `Home` / `End` move to the logical line edges. `Ctrl+A` / `Ctrl+E` move to the draft edges. `Ctrl+U` / `Ctrl+X` delete to the start / end of the entire draft. `Ctrl+W` deletes the previous word. `Shift+↑/↓` moves by displayed row without entering history. |
| Inline commands, arguments and files | `Tab` / `Shift+Tab` next / previous, `→` at the end inserts, `Enter` chooses. Without suggestions, `Shift+Tab` advances reasoning in the idle editor. |
| Find | `Ctrl+E` opens the selected hit, `Ctrl+U` clears the query, `Ctrl+R` searches sessions. |
| Saved sessions | `F2` star, `F3` preview, `F4` branch, `Delete` opens a named confirmation. In the preview, `F3` / `Shift+F3` navigate matches. |
| Model list | `Enter` selects for this chat. `F6` / `F7` review config changes, `F8` reviews an eligible retry, `F9` sends a test. |
| Transcript | `PgUp/PgDn` scroll, `Ctrl+Home/End` jump, `Ctrl+O` cycles tool display modes, `Alt+S` cycles summary modes, `Ctrl+B` toggles the sidebar. |

`Esc` goes back one level, including from suggestions, readers and side
answers. Repeated presses in a running chat leave the task running. The
approval prompt labels its own `Esc` action, which can decline just the
pending operation. `Ctrl+C` or the stop button stops the active task.
Repeated interrupts while it is stopping have no further effect. At idle
`Ctrl+C` requests exit. `Ctrl+D` deletes forward
in the editor or requests exit on an empty prompt. If unsaved work would
be lost, `Esc` returns to it. When offered, `Ctrl+S` enables local draft and
queue saving for this chat and exits.

Use `F1` for shortcuts in the current view and `/keys` to inspect your
bindings. The shortcuts shown in this guide are the defaults. For example,
`/keys set chat.sessions Alt+R` changes the session picker. Use
`/keys set reader.search Alt+F` to change search in a result reader
independently. A conflict in the same scope blocks saving. If a terminal
intercepts the combination, use the command menu or the corresponding
slash command. `/keys reset` restores defaults.

Approval prompts start with no selection. If you are drafting a message or
another review has already appeared in this task, press `F2` to enter review.
The draft and cursor stay in place. Review the actual command, directory,
execution mode and risks. The model's stated purpose is separate. Use `PgUp`
and `PgDn` to read long commands. Click an action, select with arrows and
Enter, or use `y` to allow once, `n` to deny or `m` for more choices.

Eligible main-task commands offer `t` for this task and `a` for this session.
These grants cover the same command, arguments, working directory and
foreground or background choice. They authorize future effects even if
scripts or files change. Deletion and overwrite prompts are single-use.
Use `r` to give a constraint, `v` to request revision with fresh review, or
`b` to block commands, writes and writable delegation for the rest of this
task. These shortcuts also work directly from command review.

`Esc` leaves the reason editor or More without deciding. At the first level
`Esc` denies this request. Read-only work can continue after denial. `Ctrl+C`
stops the entire task. Actions already executed may have effects. The mouse
wheel scrolls lists, long approval requests, and the transcript. Clicking a command suggestion has the same effect as pressing `Enter`.
Hold `Shift` while dragging to select text natively.

Slash commands: `/help [command]` (overlay, or one command's usage), `/new`,
`/clear`, `/compact`, `/branch [name]`, `/branch --from`,
`/dashboard`, `/resume [prefix]`, `/sessions [prefix]`, `/save`, `/saveas <name>`, `/reload`, `/stay`, `/rename [name]`,
`/provider [nick|#]`, `/model`, `/permission [mode]`, `/yolo`, `/allow`, `/status`,
`/keys`, `/doctor`, `/goal`, `/usage [models|reset]`, `/context`, `/plan`, `/todos`, `/tools`, `/undo [n]`, `/rewind [n]`,
`/last [n]`,
`/init [force]`,
`/task [id]`, `/tasks [filter]`, `/diff [n|task [epoch]]`, `/review [scope]`, `/queue [pause|resume|next|clear|drop <n>|persist on|off]`, `/btw [question]`, `/auth`, `/settings`, `/theme`, `/details`, `/thinking`, `/reading`, `/compact-mode`, `/timestamps`, `/sidebar`,
`/export [path|task [id] [path]]`, `/copy [all|tool [n]|diff [n]|code [n]]`, `/retry [edit|continue|queue|skip|check]`,
`/effort [level|default]`, `/output [tokens|default]`, `/cost [reset]`, `/pin [n|off]`, `/find [--regex] [pattern]`,
`/jobs [id|kill <id>|checks [id]]`, `/loop`, `/watch`, `/mcp [reconnect|refresh] [name]`, `/skills [name]`, `/skill:<name> [arguments]`, `/instructions`, `/memory`, `/remember <preference>`, `/hooks`,
`/exit`.
Chat saves after each task. If writing fails, click `Unsaved` or use `/save` to retry. `/export notes.md` saves a readable copy before you leave.
`/undo [n]` previews files from this session’s latest checkpoints, including previous launches. Use `/undo --all [n]` to explicitly include other sessions. Check the session, paths and differences before pressing `y`. Use `/undo restore` to review and reverse the latest file restore in this chat.
In the TUI, `/rewind` opens the questions in this chat, including saved turns
from previous runs. Type to filter questions. Select a question, then choose a scope.
**Chat only** keeps files intact. **Files only** preserves all messages.
**Files and chat** restores tracked files before shortening the conversation.
Esc goes back without applying changes. File actions are unavailable when
Kazi cannot match the selected history to checkpoints safely.

The selected question and later messages leave the active chat. Kazi saves
the original conversation under a separate name in Ctrl+R. An empty composer
can take the selected question as a draft. Pending work stays paused, and
rewound tasks remain in `/tasks` as read-only records. `/rewind n` preselects
the nth question from the end. Enter opens the review. Choose a scope and
press Enter again to confirm. A changed preview requires a fresh review.
Kazi backs up affected files before writing. If backup fails it stops.
To recover the chat, open the named `-before-rewind` copy in Ctrl+R.

`/init` scans the repo and writes `KAZI.md` conventions. While a task runs, the commands that only read the
UI/transcript (`/dashboard`, `/new`, `/help`, `/theme`, `/details`, `/thinking`, `/reading`, `/compact-mode`, `/timestamps`, `/sidebar`, `/permission`, `/yolo`, `/allow`,
`/plan`, `/agents`, `/status`, `/usage`, `/context`, `/sessions`, `/copy`, `/task`, `/tasks`, `/diff`,
`/queue`, `/cost`, `/find`) act immediately instead of refusing the keystroke. `/copy` and
right-click copy use the platform clipboard tool (`clip`, `pbcopy`, `wl-copy`,
`xclip`, `xsel`) and fall back to the terminal's OSC 52 escape over SSH (or with
`KAZI_OSC52=1`), so a remote session can copy without extra tooling.

- **Switch models with `/model`.** `Tab` switches between recent models and the full catalog. Typing searches the entire catalog. Press `Enter` to select a model or use `/model <provider>/<model>` directly. `/model back` restores the previous model. `/provider` opens a provider-only picker.
- **Refresh the catalog.** Chat loads the last complete list for each provider, endpoint and account from `models-v1` in the state directory. Missing and expired lists refresh independently at startup. Opening `/model` checks the configuration and cache again. Press `F5` for the highlighted provider or `Shift+F5` for all providers. Outside the picker, `F5` still opens task history.
- **Read the source labels.** `Live` and `Cached` distinguish provider results from `Config` and `Built-in` suggestions. Complete lists, including empty ones, are fresh for two hours. A timeout, authentication problem or incomplete response keeps the previous rows as `Stale`. Reopen after a minute to retry, or refresh manually. A missing current model stays selected until you change it. After editing a provider endpoint, explicitly select a model to switch the conversation to the new endpoint.
- **Test before switching.** `F9` in the picker sends `ping` to the highlighted model with no history or tools. `/model test` checks the active model. Tests have a five-second deadline and may incur provider charges. `F2` expands diagnostics for a failed test. `Ready` means a request or test succeeded during this run. Catalog discovery alone leaves models `Unchecked`.
- **Save a model.** Press `F6` for the launch default or `F7` for the manual backup. Review the model and config scope, then press `y` to save or `Esc` to cancel. Both leave the current conversation on its active model. `/model default` and `/model backup` save the active model and also accept a full `provider/model` argument. With `--profile`, these settings go into the selected profile. Flags and environment variables still take precedence. The six most recent selections and successful requests or tests are saved locally per config and profile. Health checks start fresh on each launch.
- **Recover automatically.** `/model auto` shows the policy. `/model auto on` allows chat and `kazi run` to resend the conversation, attachments and tool definitions to the backup. After normal retries, a connection error, HTTP 404, 408, 429 or 5xx can trigger one switch on the first round, before any text or tool execution. The backup stays active in chat. `/model back` switches back. `/model auto off` restores manual recovery. Choosing a new backup also resets automatic recovery. `/model backup off` clears both settings.
- **Compare models.** `/usage models` reports success counts and rates, mean first-round time to first text, output tokens per second of model time, token counts and configured costs by provider/model for this run. It includes delegated tasks and counts each fallback attempt separately. Tests and cancelled tasks are excluded. Missing timings appear as `—`. `/usage reset` clears the totals.
- **Browse conversations.** `Ctrl+R`, `/sessions` and `/find <text>` open the same browser. Search names, folders and saved user and assistant messages. `/find --regex timeout|retry` searches with a case-insensitive regular expression. `F2` toggles a favorite, `Tab` filters favorites, `F3` opens a scrollable preview and `Enter` resumes the selection. Favorites survive restarts.
- **Preview a theme.** Open `/theme` and move through the list. `Enter` applies
  the preview and `Esc` restores the current colours. Use `/theme nord` to
  select a theme directly.
- The full model catalog combines configured models, live gateway results, and built-in suggestions. A model listed by a gateway may require an upstream subscription. First run walks you through choosing a provider and model before asking for a key when required.

Enter `/settings` to see the provider, model, effort, permissions,
theme, tool output, sidebar and bell. Select a setting with the arrow keys and
press `Enter` to edit it. The panel shows whether the choice applies to the
session or saves to your config. `KAZI_ASCII=1` uses ASCII glyphs for limited
terminals.

Every task run checkpoints the files it is about to modify (newest 20 kept),
and `/undo` previews the latest checkpoints in this chat across restarts. Review
the source session and every restore or removal before pressing `y`. Press
`Esc` to cancel. Edits made after the original task can be overwritten.
If a checkpoint, backup or target changes while the preview is open, start
again with `/undo`. Restoring multiple files is not atomic. The chat stays intact.

Permission modes: `edit` (default) gates commands behind approval, `review`
stages every write as a changeset you accept file by file, `plan` refuses
writes and commands with a "propose, don't edit" instruction (the model reads,
plans via `todo_write`, and answers; read tools keep working), `read-only`
refuses anything that writes without the planning guidance, and `yolo` runs
unattended. In the TUI, `/permission` shows the current mode and explains
each choice. `Ctrl+P` and the permission label open the same picker, even
while a task runs. Press `Enter` to apply or `Esc` to cancel.
Use `/permission <mode>` to set a specific mode. The composer border shows the
current mode. `--permission-mode` picks the startup one. `@file` in a task attaches a file's contents (the TUI
echoes `attaching @a.rs, @b.rs` when the task starts), and `/context` shows
where the token budget goes. `@screenshot.png` (png / jpg / webp / gif, up to
5 MiB) is sent as an **image** rather than inlined as text, on both wires; a
provider marked `vision = false` refuses it locally with an actionable message
instead of spending a round on a certain rejection.

**Check terminal input.** Open `/doctor` directly or use the command
palette to keep an unsent draft. Press `i` to test keys, IME confirmation
and paste. Only events delivered by the terminal can be inspected. Try
`Ctrl+J` for a newline. If no event arrives, check the terminal's bindings
and try an alternative with `/keys`. The display samples need a visual check.

Clipboard diagnostics check the available channels without reading or
changing the clipboard. To test paste, copy `KAZI-CLIP-TEST` yourself and
paste it in the test area. `Esc` returns to the overview. Press `r` to
retest, `p` to preview a report, then `c` to replace the clipboard with it.
The report includes input categories and effective shortcuts, never raw
input, clipboard text, environment values or file paths.

**Work toward a verified goal.** Start with an observable result, for example

```text
/goal Fix sync retries. Run `cargo test --workspace` and keep the public API and test assertions unchanged.
```

Open `/goal` or click the goal in the header for the original requirements,
constraints, check results, remaining work and budget used.

The model can ask for missing decisions using `ask_user`. It declares the
conditions and exact verification commands with `goal_check`. Registration
does not run or approve commands. Each check needs a recorded foreground
execution in the project root and a successful exit. Name required commands
in backticks. A failed check stays open. Repeated failures, missing evidence,
unavailable checks, permission problems or exhausted budgets pause the goal.

- `/goal pause` interrupts the active attempt. `/goal add <requirement>`
  keeps existing conditions, invalidates earlier results and pauses for review.
- `/goal resume` continues with recorded actions and the remaining round and
  cost allowances. Inspect interrupted commands for partial effects first.
- `/goal stop` ends the goal. Opening a saved session never restarts it.
  The local session file retains the goal and evidence across compaction.
  Normal chat uses its usual completion rules.

Review the registered checks and any command approval. A zero exit code
does not prove that a test suite covers every requirement. Kazi restricts
direct edits to test files and verification scripts in goal mode. Project
scripts and build plugins can have side effects.

**Clarify and review.** The interactive agent can call `ask_user` when
a decision would change its approach. Choose one or more options, enter a
custom answer or add conditions. Go back to edit answers, then confirm
once on the review page. Cancel to submit no answer. The form belongs to
the current task. Switching sessions leaves it open and keeps your draft.
A submitted answer is a tool result in the chat. Ordinary lists stay text.

`/plan on` pauses writes and commands while the model investigates.
A completed checklist proposal opens for review. `/plan` reopens it and
`/todos` shows live progress. Select a step or extend the range with
`Shift+Up/Down`. Use `c` for a comment or `g` for general feedback.
`Enter` saves the note. Use `r` and confirm to request a new version.
`[` and `]` browse versions, including their original annotations.
The review compares new and old steps and retains answers and conditions.
`Esc` closes review without starting work. Saved proposals and comments
are stored locally with task receipts.

`a` and `Enter` start only the reviewed version. The confirmation shows
the permission that will apply. Any required command or file review still
applies. A resumed proposal cannot restore an old Auto-approve grant.
`/plan off` leaves planning without sending a request.

**Execution permissions.** `/yolo on` enables Auto-approve in the active session. `/yolo off`
restores the base permission, even after repeated toggles. A new, copied,
branched or reopened chat clears temporary grants. Writable delegates use
their own review batch and ask for commands. Read-only delegates cannot write.
Queued requests check the current policy when dispatched.

**Effective permissions.** Use `/allow` to see rule numbers, scope, directory
and matching behavior. `/allow revoke 2 4` revokes individual rules. Configured
`tools.allow_commands` values are trusted prefixes with additional arguments,
so use narrow prefixes. They apply to foreground commands in the project root
and skip shell separators. `/allow add COMMAND` persists an exact foreground
command for the current project in the local Kazi state directory. Scripts
and their effects can change between approvals. `/allow clear` turns off
Auto-approve, removes temporary grants and suspends configured prefixes for
this session. Project rules remain. Choose `/allow clear task`, `session`,
`config`, `project` or `all` to limit or expand that scope. Clearing project
rules deletes them from local storage. Config edits are never required.
`/allow history` shows decisions by task. Add a filter such as `denied` or
`#3`. Task details retain decisions alongside the outcome.

**Review mode** stages creations, edits, moves, replacements and deletions.
Use the arrows to inspect files, `Space` to toggle one, `a` or `n` to select
all or none, `[` and `]` to visit diff hunks and `h` to include or exclude a
hunk where available. Press `f` to reject one file with feedback or `v` to
request a revised batch. `Esc` discards the batch. `Enter` opens the list of
changes to apply and discard. Read through it and press `y` to confirm, or
`Esc` to return. If disk contents change, `r` refreshes the comparison and
`o` opens the overwrite confirmation. Selected files are checked before
writing. Multiple writes are not atomic. Headless `kazi run` refuses staged
changes when there is no interactive reviewer.

**Shell effects.** Approving a command allows it to change files directly,
even in Review. Kazi compares regular project files around foreground commands
and checkpoints observed changes for `/undo`. The scan covers up to 2,048
entries, 1 MiB per file and 16 MiB total. It skips links, Git metadata, common
build and dependency directories. Background activity, external effects,
concurrent edits and interrupted commands cannot be reliably attributed or
undone. Review the actual paths before restoring.

In the TUI, **`/rewind`** previews the affected paths
for a selected question. Only changes recorded by checkpointed tools can be
restored. Later manual edits to those files may be lost. Multiple file
writes are not atomic. If a write fails, inspect the workspace before retrying.
When both scopes are selected, Kazi shortens the chat only after file restoration succeeds.

**Cost** is only ever shown when you configured a price: `/cost` splits the
current task, this run, the cache-hit share and the per-task budget, `/status`
names the running task's cost, and `agent.max_usd_per_task` stops a task between
rounds instead of blowing a budget. Prompt caching is on for the Anthropic wire
(stable system block + tool catalog); `/cost` reports what it saved.

`/usage` shows session cache share and last-task speed. The character-based
context estimate is calibrated against the prompt tokens the provider reports.

`/effort` opens the current model's native choices from the provider's model
catalog. If the catalog lists no levels, Kazi offers no guessed choices.
Use `/effort <level>` to select one or `/effort default` to omit the field.
An advertised `none` sends that exact value. In the idle editor, `Shift+Tab` advances through the choices when no suggestions are open.

`/output` opens an editor with the current limit and any advertised maximum.
Type a positive token count or press `Tab` for the default, then `Enter` to apply.
`/output 12000` sets a limit and `/output default` clears it. OpenAI-compatible
requests omit the limit by default. Anthropic Messages requires a token
limit and defaults to 4096 in Kazi. The CLI leaves temperature unset.

Kazi saves each choice independently under `[models."provider/full-model-id"]`
in the active configuration. Prompt wording, delegation and retries never
adjust reasoning. Old `preset`, `presets`, `delegate_preset` and `auto_effort`
entries are ignored. Select a native level explicitly to override the default.

When a provider reports an output limit, Kazi continues the answer without
tools and joins the text in one history entry. Incomplete tool batches are
discarded before execution and requested again in smaller batches. Each
recovery allows up to three follow-ups within the round and cost budgets.
Exhaustion leaves partial text in history and reports failure. The plan
waits for the final answer before showing all items complete.

**Background jobs** are for the things that never finish: say "start the dev server"
and the model calls `run_command` with `background: true`, getting a job id back
immediately instead of blocking the round (and timing out). `job_output` polls its
tail, `job_kill` stops it — including the process tree, so a server spawned through
`cmd /C` really dies. `/jobs` lists them from the TUI (`/jobs <id>` shows output,
`/jobs kill <id>` stops one). `/jobs` also shows how many of the eight live job
slots are occupied. A timed-out process holds its slot until it exits. Cancelling
a task, switching models or sessions, and exiting stop the session's jobs.
Headless `kazi run` stops jobs when the run ends.

### Scheduled checks and watches

Use these commands in a TUI session. Review the source, scope, timing and
limits before pressing `y` to start. `Esc` closes the preview.

```text
/loop 5m ci --count 24 --for 2h
/loop 30s status build/status.txt
/watch log logs/server.log --match ERROR --every 5s
/watch file config.toml --for 15m
/watch job 3
/jobs checks
```

- `ci` checks the latest GitHub Actions run on the current branch, then
  follows that run ID to completion. It needs Git, an authenticated GitHub
  CLI, network access and command permission. A completed run with a
  conclusion other than success is reported as failed.
- `status` reads the first word of a project file. `running` stays quiet.
  `success` or `failed` notifies once and stops.
- Log watches start at the end of the file. They match new complete lines
  using a case-insensitive literal (`error` by default), suppress repeated
  matches and recognize recovery markers such as `recovered`. Matching
  snippets can appear in local check history. File watches compare contents
  up to 8 MiB and report changes without including the contents.
- A job watch follows an existing `/jobs` ID. Stopping the watch leaves
  the job alone. Use `/jobs kill <id>` to stop the process.

`/loop`, `/watch` and `/jobs checks [id]` open the check list. Use `p` to
pause, `r` to resume, `c` and `y` to cancel. From the jobs list press `m`.
The default limits are 3,600 checks and one hour of wall time including
pauses. Watches default to five seconds between checks. Each interval
starts after the previous check finishes. Up to eight checks can be active
in one session. The first limit reached, a permission denial or three
consecutive failures stops a check.

All matching runs locally without model calls. Notifications stay in the
owning session. Checks run only while Kazi is open. In saved sessions the
latest 64 reports are kept in `checks.json` in the session state directory.
Reopening a session shows past results without starting any workers.

Set `agent.feedback_command` (say `cargo clippy --all-targets -- -D warnings`)
and kazi runs it after every round that changed files, feeding the output back
to the model so it fixes its own mistakes before answering. The `delegate`
tool pushes a self-contained sub-task into a fresh agent context and returns
its full final report. For a progress label, supply a short distinct `title`.
Independent read-only delegates in one batch run concurrently, up to
`max_parallel_agents = 4` under `[agent]`. Set it to 1 to serialize them.
Each agent has its own read limit. Writable delegates share the serial
write queue. Chat distinguishes queued, running and finished calls.
JSON events use `tool_start` to open a card, `tool_running` on dispatch,
and `tool_end` on completion, rejection or cancellation.
`preparing_agents` counts requests still being generated. `sub_agent_started`,
`sub_agent_progress` and `sub_agent_done` carry the parent tool call ID.

Use `/model delegate ollama/qwen3:14b` to send delegated tasks to a specific
model with its own saved settings. `/model delegate` shows the setting. `/model delegate off`
restores inheritance. A delegate receives its own prompt, project instructions
and tool access within the parent permission mode. It starts read-only unless
the caller explicitly requests writes. The parent can pass `model`
to `delegate`. Model choices are limited to the active model, `delegate_model`
and entries you list under `[agent] delegate_models`. Nested delegation is
disabled. `[sub]` marks the start and outcome. Reported usage and configured
costs count towards the parent task. Budget checks run between rounds, so
concurrent calls may finish before the parent can stop.

Headless (exit code 0 + final answer → scriptable):

```sh
kazi run "list the 10 largest .rs files in src and summarize each"
kazi run --provider ollama --model qwen3:14b "explain what 115Manager/data is"
kazi run --output json "check cargo test status" | jq -r .answer   # structured mode
```

`--output json` emits one task report with `ok`, `provider`, `task`, `answer`,
`events`, `tool_calls` and `usage`. `error` appears on failure. `cost_usd` is
omitted when pricing is unavailable. `events` preserves arrival order, including
`model_fallback`, `sub_agent_done` and `tool_end` with capped output and diffs.
A provider can supply a public summary as `reasoning_summary`. On compatible
gateways, `reasoning_content` also works when the message or the exact
provider/model route declares `reasoning_content_is_summary = true`. Only set
this for documented public summaries. The JSON event sequence is
`summary_start`, one or more `summary_delta` events with `text`, then
`summary_end`. Plain output, `answer`, copied answers and future prompts
exclude those events. The client does not infer summaries from answer text,
usage, signatures, redactions or private thinking blocks.

`tool_calls` lists calls in start order even if they finish out of order.
An unfinished call has `null` for both `is_error` and `elapsed_ms`.
If setup fails before the provider is ready, the report contains `ok: false`,
the error, empty event and call lists, and the requested provider or an empty string.

```json
[
  {"id":"one","name":"delegate","is_error":false,"elapsed_ms":11},
  {"id":"two","name":"read_file","is_error":true,"elapsed_ms":2}
]
```

Discovery:

```sh
kazi tools       # built-in tools
kazi providers   # configured providers
kazi config      # show config path / current contents
```

Override anything per call: `--provider <nick>` `--model <name>`
`--resume <session>` / `--yolo` (see Safety).

**Profiles** switch a whole configuration layer without editing the file:
`config.toml` stays the "home" setup, and `profiles/work.toml` next to it
overrides any key (`--profile work`, or `KAZI_PROFILE=work` for scripts and
CI). Tables merge key by key — the profile can change `provider` and add one
`[providers.*]` entry without restating your theme, tools or prices. A missing
profile is an error, never a silent fallback.

## Project instructions and your own commands

kazi reads the repository's own guidance before it starts:

- `KAZI.md` (or the cross-tool `AGENTS.md`) in the working directory **and every
  parent directory** up to the filesystem root, plus `<config>/kazi/KAZI.md` for
  the machine. Outer files come first, so the nearest one is the most specific
  and wins when they disagree;
- each file is capped at 16 KiB and the whole set at 48 KiB (truncation is
  marked, never silent), so a stray 2 MB file cannot eat the context window;
- they land in the system prompt with their paths, which means sub-agents get
  them too. `/instructions` shows what was loaded, and
  `[agent] instructions = false` turns the whole thing off.

In the TUI, type `记住这个项目的 UI 修改要沿用现有主题配色`, `remember …` or
`/remember <preference>` to preview a personal preference. Press `y` to confirm
or `Esc` to cancel. The default scope is the nearest Git root (otherwise the
current directory). Press `g` before confirming to make it global. Pasted
prose, files, tool output and ordinary questions never save a preference.

Use `/memory` to inspect the source and effective scope. Select a row and use
`e` to edit its text, topic or optional UTC expiry date, `Space` to toggle it or
`d` to delete it. Changes require confirmation. Use `topic = value` to group
related preferences explicitly. A repeated topic in one scope offers an update.
A project entry takes precedence over the same global topic. Explicit requests
for the current turn take priority. For example, `这次忽略所有偏好` skips them
once. Topic matching for natural language covers common cases such as UI
colors, response language and length. Use explicit topics for custom rules.

Personal preferences are stored in `personal/memory.json` under the local
state directory. Keep secrets out of them. Each new task includes applicable
preferences in its model requests. Changes take effect on the next task,
including in resumed sessions. `/instructions` reports their status separately
from repository instructions. Disabling repository instructions leaves
personal preferences enabled.

Kazi can run project prompts. Save the following as `.kazi/commands/inspect.md`
or use `<config>/kazi/commands/inspect.md` for all projects.

```markdown
---
description: Review a diff the way this repo expects
argument-hint: <path>
---
Read $1 and review it against the rules in docs/style.md.
Mention every finding with a file:line reference. Extra notes: $ARGUMENTS
```

`/inspect src/agent/mod.rs` then sends that prompt as an ordinary task, with
`$ARGUMENTS` (raw text) and `$1`…`$9` substituted. Without a placeholder the
arguments are appended as a final line. The command shows up in the `/`
dropdown, in `/help` (under "project commands") and in `/help inspect`; a custom
name that would shadow a built-in is labelled, never silently unreachable.
`kazi run "/inspect src/agent/mod.rs"` expands it too, so scripts get the same
verbs.

## Skills

A skill is a procedure you want the model to follow — how this repo cuts a
release, what a code review must check, how the team writes migrations. Put it
in `.kazi/skills/<name>/SKILL.md` (or `<config>/kazi/skills/` for every
project):

```markdown
---
description: Cut a release — version bump, changelog, tag, push
---
1. cargo fmt / clippy --all-targets / test --all-targets must be clean
2. bump Cargo.toml, write the CHANGELOG section, commit "vX.Y.Z: …"
3. tag vX.Y.Z, push main, then push the tag
```

The model sees a catalog of names and descriptions and can load a procedure
with `use_skill`. Use `/skills` to inspect that list or `/skills release` to
read a procedure. The nearest installation wins in the model catalog.

In the TUI, type `/skill:release 只检查 0.33.0 的发布准备情况` or search by
name or description in the `/` menu or `Ctrl+K`. Enter opens a preview with
the source, procedure and editable arguments. Use `Tab` to complete an
argument or file reference, `Esc` to cancel and `Enter` in the preview to
send. The palette preserves a draft and its caret. Kazi resolves file
references such as `@CHANGELOG.md:1-30` in your arguments. Examples inside
the procedure stay literal. The selected procedure and arguments go to the
current model under the existing workspace, permissions and tool limits.

With multiple installations, choose `/skill:project:release` or
`/skill:global:release`. Numbered project variants start at `1` for the
nearest one. A custom `/release` remains a separate command. If the source
changes after preview, reselect it before submitting. Direct invocation
requires a readable, complete body of up to 32,768 characters and a file no
larger than 256 KiB. `KAZI_SKILLS_DIR` can override the global skills
directory with an absolute path.

Optional top-level fields in the front matter include
`argument-hint: [check|publish] <version>` for suggested values,
`user-invocable: false` to omit the skill from direct invocation, and
`disable-model-invocation: true` to omit it from automatic discovery by
the model. Arguments remain editable free text.

## Hooks

A project can put its own policy around the agent — CI rules, a secret scanner,
"no writes to vendor/" — without forking kazi:

```toml
[[hooks]]
event = "pre_tool"            # pre_tool | post_tool | post_task
command = ".kazi/hooks/guard.sh"
timeout_secs = 10
on_failure = "deny"           # deny (default for pre_tool) or warn
```

The hook gets one JSON object on stdin — `event`, `tool`, `args`, `cwd`
after a call, `is_error`/`preview` or the task's `ok`/`answer` — and
signals with its exit code. A non-zero **pre_tool** refuses the call: the model
sees the hook's output as the reason and adapts, the human is never asked to
approve something the project already vetoed. `post_tool` and
`post_task` are advisory (their output is reported, never used to undo
work), and a hook that times out counts as a failure. `/hooks` shows what is
configured and whether each one denies or warns.

## Built-in tools

| tool         | effect                                                  |
|--------------|---------------------------------------------------------|
| `list_dir`   | directory listing (names, sizes, dirs marked)           |
| `glob`       | find files by pattern (`**/*.rs`, `src/**/mod.rs`)      |
| `search_files` | recursive text search (glob filter, hidden/binaries skipped) |
| `read_file`  | numbered lines, paging by offset/limit, refuses binaries |
| `apply_patch`| exact, unique find-and-replace; ambiguity is an error   |
| `write_file` | create/overwrite, makes parent directories              |
| `delete_file`| one file, checkpointed for `/undo`, `dry_run` available  |
| `move_file`  | rename/move, no clobber unless `overwrite = true`       |
| `run_command`| shell command — **approval-gated** (below); `background: true` returns a job id |
| `job_output` | status + output tail of a background job                |
| `job_kill`   | stop a background job (process tree included)           |
| `fetch_url`  | HTTPS text, HTML and PDF extraction, or image/PDF with `attach=true` |
| `mcp_resources` | list/read an MCP server's resources (when configured) |
| `mcp_prompts`   | list/render an MCP server's prompt templates          |
| `use_skill`  | load a project skill's procedure (when skills exist)    |

Agents fail lucidly on purpose: every error text is fed back to the model (`is_error`),
which usually corrects its next call — that's how the loop learns.

Approvals run one at a time before dispatch. In each round, reads can overlap
(`agent.max_parallel_tools`, default 4), writes and other potentially stateful
calls run one at a time in request order, and up to two background commands
can start concurrently. Cancellation distinguishes calls that never started
from calls interrupted while running. The history keeps results in request order.

## MCP servers

Local MCP (Model Context Protocol) servers plug into the same catalog as
built-in tools — add them to `config.toml`:

```toml
[mcp.servers.files]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "D:/Code"]

# remote servers use `url` instead of `command` (Streamable HTTP transport):
[mcp.servers.remote]
url = "https://mcp.example.com/mcp"
api_key_env = "EXAMPLE_TOKEN"     # sent as `Authorization: Bearer <token>`
```

Tool names from a server become `mcp_<server>_<name>` so they never collide
with built-ins (schemas pass through verbatim; server-side `isError` surfaces
to the model as an error result). stdio servers spawn at startup and die with
the agent; HTTP servers are only touched per request. A server that fails to
initialize logs a warning and is skipped, never blocking the rest.

Both transports serve tool calls **concurrently** (routed by JSON-RPC id), so
a single server can answer several calls from one model round at once.

Servers can also expose **resources** (files, rows, documents) and **prompt
templates**; those are bridged as two extra tools once at least one server
comes up:

- `mcp_resources { server }` lists them, `mcp_resources { server, uri }` reads
  one (text is returned; binary `blob` content is described, not inlined);
- `mcp_prompts { server }` lists templates with their arguments,
  `mcp_prompts { server, name, arguments }` renders one.

Both are read-only and unapproved, like every other inspection tool. A server
that does not implement `resources/*` or `prompts/*` says so instead of
looking empty — MCP marks both capabilities optional. `/mcp` prints each
configured server with its transport and the tools it bridged.
Interactive chat opens while servers connect. `/mcp` shows each server's status
(connecting, ready, degraded or failed), available tools and last error.
`/mcp refresh [name]` reloads the catalog. `/mcp reconnect [name]` opens a new
connection. Omit the name to update all servers. A failed reconnect keeps the
previous working connection. Active tasks retain their tools until they finish.
Tool, resource and prompt list notifications trigger a refresh. HTTP receives
notifications on POST response streams only. Use `/mcp refresh` for changes
made while an HTTP server was idle.

## Reliability & bookkeeping

- To keep test sessions separate, set `KAZI_STATE_DIR` to an absolute directory.
  It holds sessions, checkpoints, model catalogs, recent models and input history. Relative
  paths are ignored. `KAZI_CONFIG` selects a separate configuration file.
  Credentials and global instructions still use their usual locations.
- Provider calls retry rate limits, server 5xx and network errors
  (`agent.max_retries`, default 3); a 429's own `Retry-After` hint is honored
  before exponential backoff kicks in, and streams never duplicate an
  already-printed answer.
  After two consecutive requests exhaust their retries, the provider enters a
  five-second cooldown shared by the process. Further failures extend the wait
  up to 60 seconds. Success clears it. Automatic fallback requires explicit
  opt-in and can switch once per task, only before first-round output or tool use.
- Token usage of the current task shows in `/status` and in the
  `--output json` report; every `RoundDone` event carries the round's wall
  time and time-to-first-token.
- The context budget checks `[models."provider/full-id"] context_tokens`,
  the configured model name, the short name, and `agent.max_context_tokens`
  in order. Kazi caps the result at the reported input limit and the total
  window minus this reply's output reservation. With no configured budget,
  it uses the tightest known input bound, falling back to 60k. `kazi run`
  can reuse fresh cached limits without an extra network request.
- In a 1,000,000-token window, an OpenAI-compatible model advertising up to
  384,000 output tokens still has a 1,000,000 input budget by default if
  its input limit allows it. `/output 64000` reduces that budget to 936,000.
  Anthropic reserves its required output parameter, normally 4,096.
  `!` marks a limit conflict. `/context` explains the adjustment.
- `/context` shows the route, policy source, estimated use, remaining tokens,
  last measured prompt, trigger, target, saved tokens and last result.
  The estimate includes the system prompt, retained messages and tool schemas.
  A catalog refresh by itself never rewrites history.

### Context management

Open `/settings` and press `c`. Use `Tab` to edit the global policy or the
current model, arrows to move and `Enter` to edit a number. The preview uses
the current input budget. `F6` validates and saves. `F7` stages a reset and
`Esc` discards unsaved changes. Resetting a model removes its exact override
when saved. A profile can inherit an exact override from its base file.

```toml
[compaction]
enabled = true
mode = "percent"
trigger = 80
target = 60
keep_recent = 0
auto_continue = true
methods = ["summary"]
timeout_seconds = 30
prepare = false
idle = false
idle_seconds = 300
idle_min_tokens = 10000

[compaction.routes."gateway/*"]
mode = "auto"
target = 55

[compaction.routes."gateway/vendor/*"]
mode = "percent"
trigger = 75
target = 50

[compaction.routes."gateway/vendor/large"]
mode = "tokens"
trigger = 50000
target = 30000
keep_recent = 6000
methods = ["structured", "summary"]
```

An exact provider/model ID wins, followed by the longest matching prefix,
then the global policy. Each route entry is independent and omitted fields
use the defaults shown above. The trigger determines **when** Kazi acts.
The target determines **how much** it tries to retain.

- `percent` uses the effective input budget. With 100,000 available, the
  defaults trigger at 80,000 and aim for 60,000. `auto` leaves 10% headroom,
  with a minimum of 8,192 tokens capped at 20% of the budget. The target is
  a percentage below 80. `tokens` uses fixed counts. If the trigger reaches
  the available budget, Kazi warns and uses 80% and 60% for that window.
- Kazi checks after an answer and before every request, including requests
  following tools, a model change or a resumed session. Completed calls and
  results stay paired. Pins, recent text and the current question can keep
  usage above the target. `/pin` uses a zero-based retained message index.
- `summary` requests a concise handoff. `structured` also verifies the seven
  required headings. Each configured method gets one attempt with its own
  timeout. A failed, empty, truncated or non-shrinking result leaves the
  original intact. Ctrl+C stops active compaction. Esc cancels idle
  preparation. A provider context overflow can trigger
  one compact-and-retry per task before any output from that request.
  Completed tools are never replayed by that retry. Set `auto_continue = false`
  to pause after a successful preflight compaction and use `/retry continue`
  to resume.
- `prepare` can request a summary at 90% of the trigger and hold it until
  the trigger is reached. `idle` allows a summary after the configured delay
  if usage reaches the idle minimum and exceeds the target. Both options
  are off by default. They can incur ordinary provider charges. Idle work
  yields to new input and queued or running tasks. It never sends a follow-up.
- `enabled = false` leaves manual commands available. `/compact` summarizes
  toward the target. `/compact force` considers all eligible older messages.
  In saved chats Kazi writes a private pre-compaction snapshot under
  `context-archive/<session-id>` in the state directory. `/compact history`
  lists snapshots. `/compact restore [number]` opens the original messages in
  a separate chat, defaulting to the latest snapshot. Project files and task
  queues are untouched. Snapshots contain conversation data and are retained
  separately from the live session.

Saved conversations are visible and exportable:

```sh
kazi chat "fix kproxy delay"  # TUI session named after the topic
kazi chat --continue          # most recently active unarchived chat in this folder
kazi chat --resume deployment # named session
/new refac-todo               # (typed in the TUI) switch sessions
kazi sessions                 # list: name, message count, first message as topic
kazi sessions --find "timeout|retry" --regex
kazi sessions --reindex       # optional local search cache
kazi export fix-kproxy-delay notes.md
```

In chat, `/task [id]` uses the **session's task number**. Choose **View task
record and patch** to inspect the goal, elapsed time, outcome, approvals,
checks, history boundary and file changes frozen at completion. `/diff task [epoch]`
uses the **checkpoint number** shown in that record. `/export task 3 review.md`
creates a Markdown review file and refuses to overwrite an existing path. Omit
the path for `task-3.md` or omit the number for the most recent task.

The CLI saves up to 800 task records per session. A record shares a 256 KiB
text budget across files, with a 4 MiB per-file read limit. Binary and oversized
changes can have metadata only. After a restart, archived patches remain
viewable and exportable. Undo from a task record requires its original live
session and launch.

`/branch` lets you choose the end of the chat or an earlier question.
Press `Enter` to name the branch, then `Enter` to create it or `Esc` to go back.
`/branch <name>` pre-fills the name and asks for confirmation.
The session browser shows its source and branch time. The new session starts
without the source's draft, queue, approvals, favorites or task archive.

In the TUI, press `Ctrl+R`, select a saved conversation and press `F4`.
For another project, Tab switches between the source and current folders before creation. Use `/branch --from` for the current saved conversation. Select a question
and press `Enter` to name a branch. Confirm to copy earlier turns and edit the question in the new
session. Nothing is sent until you submit it. Choose the last row to copy
the entire conversation. Branches share the working directory. Creating
one leaves the files on disk unchanged.

**Local privacy.** Under the platform's `kazi/sessions` directory, `<name>.state/tasks.json`
and the optional `<name>.state/queue.json` are plaintext. They can contain prompts,
commands, paths and source code. `<name>.branch` stores provenance. These files
are versioned separately from the conversation. Corrupt or unsupported state is
left untouched on save. Review exports before sharing them.

**Session identity and storage**

- `/new [name]` starts a chat in the active project. Named empty chats are kept. Repeated names get consecutive suffixes. Generated chats use the first question as their list title. `/clear` hides the view and a second `/clear` restores it. Delete in Ctrl+R asks for confirmation.
- `/rename <name>` changes the title while the file stem remains the stable ID. Checkpoints, tasks, favorites, draft and queue stay attached. `/saveas <name>` creates an independent chat copy in the current project. Pending tasks stay with the original.
- `--resume` and `/resume` accept an exact ID, explicit title or unique prefix. An ambiguous prefix lists candidates. A missing name requires explicit creation. `--continue` and recent conversations sort by chat activity. Viewing a chat, saving unchanged history or changing its title does not move it to the top.
- When another window changes the chat, tasks or persisted queue, Kazi stops the conflicting save. Review the local draft, use `/saveas <name>` to preserve your local version with its receipts and paused pending work, or confirm `/reload` to discard local changes. Esc cancels the reload.
- Opening a different project shows both folders. Choose `o` for the saved project, `h` to copy the conversation here, `p` for a read-only preview or Esc to cancel. Noninteractive `run --resume` rejects a different or unknown root. Model, effort and output overrides apply to the window. Session approvals reset on switch, and Auto-approve returns to the previous base permission.
- During a task, `Ctrl+R` can open another chat in the same project immediately.
  Previously opened sessions stay live. Use the dashboard to choose another project.

### Task dashboard

Press `F11` or enter `/dashboard`. Move with the arrow keys to preview recent
output. Press `Enter` to enter a chat or `Esc` to return to the active chat.
Sessions awaiting a decision come first. Use `/` to filter, `g` to group by
directory, `p` to pin a row and `e` to rename it.

- `n` creates a session. Choose its folder, provider/model, permission mode
  and first message. Choose whether to stay in the dashboard after starting.
  To isolate edits, select a new Git worktree and provide an unused path.
  It starts at the active repository's HEAD in detached mode. Commit or copy
  any work you want to keep. Closing a session leaves the worktree on disk.
- `r` sends a reply to the selected chat. Busy chats queue the reply. `a`
  reviews a pending approval for that chat. Check the directory and action
  before allowing it once or denying it. Enter the chat for detailed patch
  review, sub-agents, background jobs and task receipts.
- `x` requests cancellation in the selected session. `t` retries an eligible
  task. `d` closes a session after confirmation and keeps saved history.
  To delete a saved chat, close it first and use the session browser.
- In a shared folder, conflicting file edits require review. If a file
  changes while approval is pending, re-read it before retrying. Separate
  worktrees are recommended for concurrent commands. Shell commands can
  modify files outside the file tools and ownership can be ambiguous.
  Kazi leaves ambiguous changes in place instead of undoing them blindly.
- The session list puts the current project first. F5 cycles through project, branches, archive and all projects. Tab filters stars. F6 renames, F7 archives or restores, and F8 exports a new Markdown file in the active project. Insert marks several rows for F7 or F8. F9 returns to the parent at the branch point and F10 shows child branches. F12 lists controls.
- File recovery copies in `checkpoints/recovery` contain local file data. Keep them private. Multiple file writes are separate operations. On a partial failure, review the completed and outstanding paths and use `/undo restore` for recovery.

On Windows, build with `cargo build` and run the isolated ConPTY scenarios with `uv run --python 3.12 --with pywinpty --with pyte python tests/session_lifecycle.py`. Append `Sessions.test_windows`, `Sessions.test_project` or `Sessions.test_rewind` to run one regression.

Search defaults to literal text. `--regex` matches individual lines, ignoring
case. The optional `search-v1.index` caches metadata and readable user and
assistant text in the sessions directory. It may contain sensitive conversation
text. It excludes tool output and binary parts. Changed files are read directly.
Saving or deleting a session updates its record in an existing valid index.
The browser reuses unchanged records and formats the selected preview on demand.
A corrupt or unsupported index falls back to scanning. Move the old index aside
before rebuilding it with `kazi sessions --reindex`.

## Safety (read before the first surprise)

- `run_command` never executes without either a config allowlist match, a **y/N
  confirmation**, or the explicit `--yolo` flag.
- Allowlisted commands must be separator-free (`; & | < > backtick`, newline,
  `$(`, and `%` on Windows, where cmd expands it before parsing) — otherwise
  they still prompt. `a` ("always") remembers the exact command line, not the
  binary, so approving `git log` never clears `git push --force`.
- File tools can be sandboxed with `tools.sandbox_root` — that now covers
  `search_files` and `run_command`'s `cwd` too, not just read/write.
- A denial is reported to the model as an error result (never a silent
  nothing), so it takes a different approach instead of repeating the
  rejected call.
- `fetch_url` refuses localhost/private IPs on **every redirect hop** (https only,
  max 5 hops), not just the typed URL.
- For visual tasks the model can request `fetch_url` with `attach=true`. A
  matching PNG, JPEG, GIF, WebP or PDF up to 1 MiB is sent to the provider and
  retained in chat history. The provider must accept the requested format.
  `vision = false` blocks these parts, including when reopening a session.
  Without `attach`, images return metadata and PDFs use text extraction.
- `delete_file` always asks before removing a file (even when `run_command` is
  allowlisted) and checkpoints the content first, so `/undo` brings it back.
- Model responses can lie or edit aggressively; skim `--yolo` sessions.
- Session transcripts may contain prompt-injected content from fetched pages;
  `run_command` approvals are your last human checkpoint.

## Library

The stable surface for embedders is `kazi::prelude`: `Agent`, `Provider`,
`Tool`/`ToolCtx`/`ToolRegistry`, `Approver`/`Reviewer`, the message types, `Config`,
plus the skill and hook types. The 0.29 candidate keeps existing prelude names
and function signatures. Consumers using `ToolOutcome` literals must supply
`attachments`, and exhaustive `AgentEvent` matches need the new fallback and
sub-agent variants. See [CHANGELOG.md](CHANGELOG.md) and the
[versioning rules](docs/VERSIONING.md) for compatibility details.

Everything the CLI does is library API (crate docs: `cargo doc --open`):

```rust
use kazi::agent::{Agent, console};

let cfg = kazi::config::load(None)?.0;
let mut agent = Agent::default_cli(&cfg, Some("deepseek"), None, false).await?;
let answer = agent
    .run_task("How many .rs files are in src?", |e| console::render_event(&e))
    .await?;
```

## How it works

`docs/architecture.md` (中文) explains the loop, the two tool-calling wire protocols,
hand-rolled SSE streaming, context trimming, and the security model — with code pointers.
`docs/roadmap.md` (中文) is the product plan: where 0.19–0.21 are headed, what is
deliberately out of scope, and which known defects come first.

## License

MIT OR Apache-2.0 (dual-licensed like the Rust ecosystem).
