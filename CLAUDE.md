# SuperGIT — notes for agents

Native Git GUI for agent-driven development (worktrees + Claude Code and
Codex sessions + commits + PRs). Rust 2024, GPUI through `gpui-kit`. Personal tool
for the author and colleagues: macOS and Linux, GitHub only (via `gh`).

Platform differences stay behind small seams; keep both working:
- `notifications.rs` → `notifications/macos.rs` (UserNotifications, objc2;
  a macOS-only dependency) or `notifications/freedesktop.rs` (notify-rust
  over D-Bus, click = default action). A banner says where, what and how
  (`notifications::Message`): title `repo / worktree`, subtitle the event
  ("Claude finished"; Linux puts it on the body's first line), body one
  sentence from `chat/notice.rs`: the call asked about, the question, the
  error, or for a finished turn Claude Haiku's summary
  (`sg_claude::summary`: one-shot `claude -p --model haiku` without
  session, tools, MCP or user settings, in the temp dir; 8 s, else the
  reply's opening, `sg_agents::digest`). Agent TUIs read their transcript's
  tail. The sound waits for the banner; neither comes once the user got to
  the conversation. Screenshot runs never call Haiku.
- `sound.rs` (Settings ▸ Notifications: a sound per event, beside the
  banner) → `sound/macos.rs` (`NSSound`, the system alert sounds) or
  `sound/freedesktop.rs` (sound theme ids: `canberra-gtk-play`, else
  `pw-play`/`paplay` on the theme's file). Same events and quiet rule as
  banners (`watch_chat`); at most one sound a second; screenshot runs are
  silent. `settings.json` `sound_approvals`/`sound_completions`: absent =
  the default, `""` = none.
- Shortcuts: `shortcut!("…")` in main.rs (cmd/ctrl) for bindings, `MOD` in
  tooltips — never a literal `cmd-`. gpui's `secondary-` does not parse in
  `KeyBinding::new` (panics at startup).
- Menus: `cx.set_menus` on macOS; elsewhere `set_app_menus` copies them into
  gpui-component's `AppMenuBar`, drawn in the title bar (`menu_bar`).
- Window chrome: on macOS the side panels reach the window's top edge
  (`FULL_HEIGHT_PANELS`) and the window buttons sit in the first row: the
  sidebar's header, or beside its rail when it is collapsed: the
  worktree's header, or the review panel's while the conversation is
  hidden (`sync_window_buttons`). A row they sit in starts `WINDOW_BUTTONS_INSET`
  further right and moves the window through `window_drag_area`. Elsewhere,
  and on macOS without a sidebar, a `TitleBar` row spans the window. Keep
  gpui-component's `TitleBar` out of columns: it is never narrower than its
  content and spills over the neighbours.
- `launch.rs`: AppleScript/`open` on macOS; Linux terminals by binary,
  `xdg-open`, editor CLIs on `PATH`. `launch::FILE_MANAGER` labels Finder.
- Paths: `settings::support_dir()` (`~/.config/supergit` on Linux) and
  `settings::xdg_dir`; Linux single instance via `single_instance.rs`
  (Unix socket; macOS uses LaunchServices + `on_open_urls`).
- Screenshot builds: `render_to_image` exists only on macOS.

## Layout

```
crates/
  sg_git/      git core: worktrees, status, log, diffs (git CLI, porcelain -z);
               difftastic.rs runs the optional `difft` and aligns its JSON;
               submodule.rs inlines changed submodules' own diffs;
               file_history.rs: a file's commits, content at one, blame
  sg_github/   pull requests and issues through the `gh` CLI
  sg_agents/   provider-neutral agent layer: `Provider`, chat model
               (chat.rs: Conversation/Item/PermissionRequest), `AgentProcess`
               trait (process.rs); Claude Code session discovery (lib.rs)
  sg_claude/   native Claude chat: `claude` stream-json process + protocol
               (process.rs), event → chat items fold (conversation.rs),
               tool summaries/diffs (tools.rs)
  sg_terminal/ embedded terminal core: PTY (rustix) + Ghostty's emulation
               (libghostty-vt) reduced to plain `Screen` runs; key/paste
               encoding, program status (OSC 7501), render holds (2026)
  sg_codex/    native Codex chat: CLI discovery + version check (install.rs),
               `codex app-server` driver (process.rs), fold (conversation.rs),
               item summaries/diffs (tools.rs), rollout discovery (sessions.rs)
  sg_radio/    the radio: mpv/yt-dlp lookup (tools.rs), links → tracks with
               yt-dlp (playlist.rs), mpv over its JSON IPC (player.rs)
  supergit/    the app (GPUI): main.rs, app.rs (view), model.rs (background
               loading), launch.rs (terminals/editor/browser), dump.rs,
               screenshot.rs (feature `screenshot`), difft_view.rs (the
               difftastic diff view), syntax.rs (syntect highlight names),
               submodules.rs (submodule rows and diff cards), terminal.rs
               (GPUI terminal view; terminal/theme.rs: app colors for it and
               for Claude), chat/terminal_mode.rs (a conversation as a TUI),
               radio.rs (the radio's state; app/radio.rs draws it),
               limits.rs (agents' plan limits; app/limits.rs draws them)
docs/ROADMAP.md
```

## Native Claude (sg_claude + supergit/src/chat.rs)

Same protocol as the Agent SDKs and the VS Code extension:
`claude -p --input-format stream-json --output-format stream-json --verbose
--include-partial-messages --permission-prompt-tool stdio [--resume=<id>]
[--append-system-prompt <initial prompt>]`.
- Host → CLI (stdin JSON lines): `control_request {subtype: initialize}` first,
  user turns `{"type":"user","message":{"role":"user","content":…}}`,
  `interrupt`, `set_permission_mode`, and `control_response` to permission
  prompts: `{"behavior":"allow","updatedInput":…,"updatedPermissions"?}` /
  `{"behavior":"deny","message":…}`.
- CLI → host: `system/init` (session_id, model, cwd), `stream_event` partial
  deltas, `assistant` (one content block per event), `user` (tool_result +
  `tool_use_result` with `structuredPatch` for edits), `control_request
  {subtype: can_use_tool, tool_name, display_name, description, input,
  permission_suggestions, tool_use_id}`, `result` (turn end, cost).
- Without `--permission-prompt-tool stdio` prompts are silently denied.
- Unsupported control requests must get an error `control_response`.
- Permission modes: `default` (alias `manual`), `acceptEdits`, `plan`,
  `auto`, `bypassPermissions`, `dontAsk`. `set_permission_mode` gets a
  `control_response` (error when refused: `auto_mode_unavailable`,
  `bypass_not_launched` — bypass needs a session launched for it) and, on
  success, `system/status {permissionMode}`; the chat follows that echo.
  Chats start in `auto` (`--permission-mode auto` always passed); where auto
  is unavailable the CLI falls back to `default` and `system/init` says so.
- Auto mode: the classifier's refusals arrive as `system/permission_denied`
  (`decision_reason_type: "classifier"`), slow checks as
  `system/permission_check_status` (`checking`/`done`), escalations as
  ordinary `can_use_tool` with `decision_reason` (may carry ANSI escapes).
- `AskUserQuestion` asks permission like any tool; `sg_claude::questions`
  turns it into a question form (`Item::UserInput`, shared with Codex).
  Answer = allow with `updatedInput` = the input plus `answers` {question
  text → label or typed text, an array for `multiSelect`}; Decline = deny.
  The CLI adds no "Other" option: the form always offers free text.
  Malformed input stays an ordinary permission prompt. A question never
  gets a tool row: live the permission request brings the form, in history
  the `tool_use` does (answers from `toolUseResult.answers`).
- What Claude is doing between messages: `system/status {status}` is
  `requesting`, `compacting` (repeated while it lasts) or null;
  `system/thinking_tokens {estimated_tokens}` while it thinks (thinking text
  itself is empty); a `stream_event` `content_block_start` of a `tool_use`
  names the tool before its input has streamed (the row shows from then).
  `compact_boundary` carries `compact_metadata {pre_tokens, post_tokens}`.
- The user's Stop ends the turn with an *error* `result`
  (`error_during_execution`, `terminal_reason: aborted_streaming |
  aborted_tools`): `conversation::was_stopped` → `interrupt_turn`, a notice,
  not a failed turn. Other failures: `result`, `errors[]` (minus
  `[ede_diagnostic]`), then the reason codes in words.
- Models: the composer's menu lists what the CLI does (`sg_claude::models`:
  a short-lived `claude -p` in the chat's cwd asked `initialize`, ~0.3 s, no
  model call; the user's settings count, as `availableModels` narrows the
  list, their hooks are off). Rows are `sg_agents::models::Model`, shared
  with Codex's `model/list`; `overflow` rows go under Older models, effort
  levels follow the model. A choice is `--model` / `--effort` on the next
  start: changing it stops the idle process, the next message resumes.
- Permission suggestions: `addRules` names the rule (`ruleContent`, often
  narrower than the tool) and where it is saved (`destination`: `session`,
  `localSettings`, `projectSettings`, `userSettings`); the button says both.
- A background task that ends sends `system/task_notification`; one in the
  foreground does too, just before its tool result (no notice for those).
- `Conversation::from_transcript` replays a session jsonl for history.
  Transcripts hold no `result`: a turn ends at `system/turn_duration` (TUI
  sessions) or after a message with `stop_reason: end_turn`. A message sent
  while Claude worked is only an `attachment {type: queued_command}`; a
  slash command is a `<command-name>` user record, its output
  `system/local_command`; compaction is `system/compact_boundary`
  (`compactMetadata {preTokens, postTokens}`).
- The chat's look: `chat/look.rs` (text sizes, timeline marks, code blocks,
  durations), `chat/timeline.rs` (which rows show, runs of calls),
  `chat/activity.rs` (the line above the composer saying what the agent is
  doing, with a clock). Bash rows read as their `description`; unfolded
  they show the command and the end of its output.
- Live test against the real CLI (costs cents): `cargo test -p sg_claude -- --ignored`.
- UI checks: `SUPERGIT_DEBUG_CHAT=resume` or `SUPERGIT_DEBUG_CHAT='prompt:…'`
  (screenshot builds only) opens/sends on startup, then screenshot it.

## Embedded terminal (sg_terminal + supergit/src/terminal.rs)

`Settings::agent_view` (`Chat | Terminal` in Settings and on a new
conversation's screen)
decides whether New / Resume open SuperGIT's chat or the agent's own TUI.
A new conversation's screen (the agent and the view, both switchable)
sits over the composer in either view: the first message starts the agent
(a TUI gets it typed in once ready); a terminal one also has Start, which
launches the TUI with nothing typed in. Design notes: docs/EMBEDDED_TERMINAL.md.
- Build: needs **Zig 0.17.x** on PATH, nothing else. libghostty-vt's Rust
  bindings come from Uzaaft/libghostty-rs at a pinned git rev (crates.io
  still pins a pre-1.0 Ghostty that needs Zig 0.15). `.cargo/config.toml`
  points `GHOSTTY_SOURCE_DIR` at `crates/sg_terminal/ghostty`, a tiny Zig
  project: its `build.zig.zon` pins the signed libghostty-vt release (Zig
  fetches it once into its global cache, shared by every worktree), and its
  `build.zig` runs Ghostty's own `zig build -Demit-lib-vt` in the fetched
  package (only that build merges the SIMD archives into one
  `libghostty-vt.a`). Bump the release and the bindings' rev together (their
  build.rs `GHOSTTY_COMMIT` is the `vt-X.Y.Z` tag); new hash: `zig fetch
  <url>`. Cargo does not watch those files: after editing them, `cargo clean
  -p libghostty-vt-sys`.
- libghostty handles are `!Send`: the `Terminal` lives on the main thread,
  the PTY reader thread only moves bytes; one repaint per batch, and the last
  frame stays up while a program holds output (mode 2026, 1 s timeout).
- Launch: `claude --session-id <new uuid>` / `--resume <id>` in the
  session's cwd, plus `--plugin-dir <support>/claude-terminal/plugin
  --settings '{"theme":"custom:supergit:dark"}'`: a generated plugin with
  themes `supergit:light|dark` (an ANSI base, overrides `ansi256(100…118)`),
  picked by the appearance the terminal's first run started in (restarts
  keep it). Claude never reloads its theme, so the colors live in the
  terminal: Claude terminals (`theme::Palette::Claude`) set palette entries
  100–118 from the GPUI theme and keep the ANSI neutrals' roles of that
  appearance, and an appearance change recolors what Claude drew,
  scrollback diffs included. Nothing in `~/.claude` changes.
  Session/terminal variables of the parent (`CLAUDECODE`, `TMUX`, …) are
  removed; `TERM=xterm-256color`, `TERM_PROGRAM=SuperGIT`.
- Status: Claude Code asks `OSC 7501 ; ?` and then reports working /
  blocked (permission, question) / done; that maps onto `Attention`. Without
  reports (Codex) status comes from output activity. Typed-in text (issue
  drafts, attached context, the first message from the composer,
  `SUPERGIT_DEBUG_CHAT=prompt:`) waits until the TUI has drawn and gone
  quiet.
- Keys: GPUI runs bindings before key listeners, so the `Terminal` key
  context binds `NoAction` to Tab/Shift-Tab (and on Linux the app's `ctrl-`
  shortcuts) to release them to the program; `cmd-c`/`cmd-v`/`cmd-a`
  (`ctrl-shift-c/v/a`) are `terminal::Copy`/`Paste`/`SelectAll`. Keys are
  encoded by libghostty (Kitty keyboard protocol: Shift+Enter is `ESC[13;2u`).
- Selection: libghostty's gesture state machine (click, double click word,
  triple click line, Option-drag block, autoscroll past the edges) and its
  formatter for copying (plain, soft wraps joined, trimmed). Drag and release
  listen on the whole window (registered in the canvas paint); typing drops
  the selection. Right click: Copy / Paste / Select All (the same actions,
  `action_context` = the terminal). Programs that track the mouse get
  clicks (right ones too), drags, motion and the wheel instead (libghostty's
  mouse encoder); Shift still selects.
- Font: Ghostty's `font-family` / `font-size` (`sg_terminal::config` reads
  its config files at startup; `terminal::TerminalFont` global), else the
  theme's mono font. Colors stay the app's. `cmd-=`/`cmd-+`, `cmd--`,
  `cmd-0` in the `Terminal` context (and its right-click menu) step the
  size of every terminal by 1 pt (6–72), saved as `terminal_font_size`.
- Scrollback: Settings ▸ Agents ▸ Terminal scrollback (1,000 to 1,000,000
  lines; `settings.json` `terminal_scrollback`, absent =
  `sg_terminal::DEFAULT_SCROLLBACK`, 100,000), every terminal, open ones
  at once (`terminal::Scrollback` global). `Terminal::set_scrollback`
  sets Ghostty's line limit and lifts its byte limit: that one defaults
  to 10 KB, rounded up to a page, and cut history to a few hundred
  lines. Lines cost ~1–1.7 KB raw (120–200 columns); a view compresses
  its history as Ghostty does (`compress_when_idle`: once the
  scrollback's `Activity` holds 250 ms, one incremental step a
  millisecond), about tenfold: 100,000 lines of code ≈ 10 MB.
- Terminal panel (`app/terminal_panel.rs`): `cmd-j` / View ▸ Toggle
  Terminal / the status bar's Terminal button / the sidebar's "⋯" menu show
  the user's shell under the review, one per worktree in its folder; shells
  outlive hiding and worktree switches, end on exit, Kill, worktree cleanup
  or project close. `terminal::spawn_in` gives shells and agent TUIs the
  same environment. Screenshot check: `SUPERGIT_DEBUG_TERMINAL_PANEL=1`.
- Tests: `cargo test -p sg_terminal` (emulation, keys, a real PTY child).
  UI check: write `{"agent_view":"terminal"}` to
  `$SUPERGIT_STATE_DIR/settings.json`, then `SUPERGIT_DEBUG_CHAT=new` (or
  `resume`, `prompt:…`) in a screenshot build; `SUPERGIT_DEBUG_TERMINAL=select`
  also drags a selection over the first rows once the TUI is ready, `=menu`
  then right-clicks it (the context menu), `=appearance` switches the app
  to the other appearance (unsaved) 6 s after it (with `resume`: a history
  drawn in one appearance, shown in the other).

## Native Codex (sg_codex)

`codex app-server` over stdio, JSON-RPC without the `jsonrpc` field, one
process per conversation (protocol of Codex 0.157; `install::MIN_VERSION`).
- CLI lookup: `SUPERGIT_CODEX`, `codex` on PATH, `~/.codex/packages/standalone`,
  `/Applications/Codex.app`; each must answer `--version` (a pnpm shim whose
  Node is gone does not). Regenerate the protocol types to read along:
  `codex app-server generate-ts --out /tmp/codex-ts`.
- Driver thread (process.rs) owns stdin and protocol state: `initialize` →
  `initialized` → `account/read` (signed out → "run `codex login`") →
  `thread/start {cwd, approvalPolicy, sandbox}`, `thread/resume {threadId,
  excludeTurns}` or `thread/fork` (same params plus `cwd`; a copy under a
  new id) → `turn/start` per queued message (with `approvalPolicy` +
  `sandboxPolicy`: Codex applies policies per turn) → `turn/interrupt
  {threadId, turnId}`. Answers to our requests reach the fold as
  `{"response": method, "result"|"error"}`; notifications and server requests
  verbatim.
- Approvals are server requests: `item/commandExecution/requestApproval`
  (`availableDecisions`: accept / acceptForSession /
  acceptWithExecpolicyAmendment / decline / cancel), `item/fileChange/
  requestApproval` (diff from the started `fileChange` item),
  `item/permissions/requestApproval`. The fold stores the exact answers in
  `PermissionRequest.suggestions[0]` (`allow`/`session`/`deny`); MCP
  elicitations are declined, anything else gets a JSON-RPC error.
- Policies (`Policy`: Read only / Auto / Full access) are Codex's approval +
  sandbox presets — never mapped onto Claude's permission modes.
- History: `read_history` runs a short-lived app server (`thread/read` +
  `thread/turns/list`, no agent starts). Discovery reads rollouts
  (`~/.codex/sessions/**/rollout-*.jsonl`: first-line `session_meta`, tail
  turn boundaries) and thread names from `session_index.jsonl`.
- Tests: recorded events (`src/conversation/tests.rs`), a fake app server
  (`tests/fake_app_server.rs`); real Codex is opt-in:
  `cargo test -p sg_codex --test live -- --ignored --nocapture`.
- UI checks: `SUPERGIT_DEBUG_AGENT=codex` with `SUPERGIT_DEBUG_CHAT=…`, and
  `SUPERGIT_DEBUG_POLICY=read-only|auto|full-access` for `prompt:` runs.

## Radio (sg_radio + supergit/src/radio.rs)

Background music from YouTube links: Settings ▸ Radio holds the playlist
(`settings.json` `radio_links`, one link per line: videos, playlists,
mixes like `watch?v=…&list=RD…`; `radio_volume`). Needs `mpv` and
`yt-dlp` (`brew install mpv yt-dlp`; `SUPERGIT_MPV` / `SUPERGIT_YTDLP`
override the lookup); without them the player says what to install.
- One `Radio` entity for the app (`SuperGitApp::radio`): it plays on
  whatever project is open. The player on screen reads `radio.json`
  (support dir: the links' listings and the last track, so it names what
  Play plays); the rest waits until it is wanted (Play, the playlist):
  then it looks for the tools and lists the links it has no listing for
  (and those older than a week) with `yt-dlp --flat-playlist -J` (four
  links at a time, threads of their own). A Play before the tools or a
  track are there waits for them (`Status::Loading`).
- mpv: one process, `--idle --no-video --no-config`, started with the
  first Play off the main thread. Its IPC connection is a socket pair
  given as its stdin (`--input-ipc-client=fd://0`): no socket file, and
  mpv quits when the connection closes (SuperGIT drops the player, exits
  or crashes). It plays one track at a time (`loadfile ytdl://<url>`,
  its yt-dlp hook resolves the stream); the radio picks the next when one
  ends (`end-file eof`), the last back to the first. Failed tracks are
  skipped for the session; three in a row stop the radio with mpv's
  logged reason. Positions arrive once a second; the app redraws for
  them only while the player shows (`Radio::revision` counts the rest).
  macOS media keys reach mpv: play/pause act on it, next/previous come
  back as `client-message` (`keybind NEXT script-message …`).
- UI (`app/radio.rs`): a square at the foot of the right rail (any
  worktree, folder projects too) says what the radio does (a note; sound
  bars while it plays; a spinner; a pause or warning badge; hovered, the
  track). A click opens the player over the panels, a popover
  (`Popover`, `RadioView::open`): the track, a line with its channel and
  playlist (or what the radio does, an error) and the time, the progress
  (click seeks), Previous / Play-Pause / Next, volume, then the playlist
  (Reload, Settings, the tracks by link; click plays; it opens scrolled
  to the track on). No links or no tools: a notice in the player's place
  (Add Links; the install command with Copy and Check Again). View ▸
  Radio: Show or Hide Radio, Play or Pause, Next, Previous.
- Tests: `cargo test -p sg_radio` (fake `mpv` / `yt-dlp` scripts); real
  ones, opt-in: `cargo test -p sg_radio --test live -- --ignored --nocapture`.
  UI checks: `SUPERGIT_DEBUG_RADIO=playing|paused|loading|failed|missing`
  (screenshot builds) fakes a radio in that state,
  `SUPERGIT_DEBUG_RADIO_PLAYLIST=1` opens its player.

## Usage limits (supergit/src/limits.rs + app/limits.rs)

The sidebar's foot shows the plan limits of the agent of the conversation
on screen (else the one shown last): its mark, the account's email, then
each window (name, share used, a bar colored by the server's severity,
when it resets). The collapsed sidebar's rail keeps the fullest window's
share at its foot. Read through each CLI, no model call, nothing spent:
- Claude: `sg_claude::limits`, a `claude -p` stream-json process (no
  session, tools, MCP or user settings, temp dir) asked `initialize`
  (`account.email`) and `get_usage` (`rate_limits.limits`: rows of
  `kind` `session` / `weekly_all` / `weekly_scoped`), then killed (~0.5 s).
  Scoped rows (one model's week, e.g. Fable) are left out.
- Codex: `sg_codex::limits`, a short-lived app server asked
  `account/read` and `account/rateLimits/read` (primary 5 h and secondary
  weekly windows of `rateLimitsByLimitId.codex`; ~2 s).
- `AgentLimits` (one for the app) reads on the background executor: when
  shown and older than 5 min or past a window's reset, 30 s after a turn of
  that agent ends (`watch_chat`), on Reload; a tick a minute redraws.
- Tests: `cargo test -p sg_claude -p sg_codex limits`; real CLIs, opt-in:
  `cargo test -p sg_claude --test live reads_the_limits -- --ignored`,
  `cargo test -p sg_codex --test live reads_the_limits -- --ignored`.
  UI checks: `SUPERGIT_DEBUG_LIMITS=normal|warning|reading|failed|none`
  (screenshot builds) fakes both agents' readings.

Core crates are UI-agnostic and synchronous; the app runs them on GPUI's
background executor and applies results on the main thread. Keep it that way:
no GPUI types in `sg_*` crates.

**Run independent slow work side by side.** Subprocesses (`git` ~5–50 ms,
`gh` ~0.5–1 s) and file reads that don't need each other's results must not
run one after another:
- `sg_git::parallel::join(a, b)` for two calls (it behaves like calling them
  in sequence, panics included), `sg_git::parallel::map(items, f)` for one
  call per worktree, submodule, PR or login. `map` runs up to
  `parallel::workers()` (2–8) threads, never one per item: dozens of
  worktrees are normal. `sg_github` (no `sg_git` dependency) uses
  `std::thread::scope`, as in `list_prs`.
- In the app, start a view's requests together, not one after another's
  result. For example, a PR's diff, commits and viewed state start with the
  listed head while its details load, and refetch only what a newer head
  changed.
- Prefer one request to several: one GraphQL document with aliased fields,
  not N `gh` calls.
- Some work must stay sequential: checks that guard a mutation, commands
  that write the same repository (`index.lock`, `packed-refs.lock`,
  `config.lock`) or the same file, and cursor pagination.
- Never do I/O or parse large data (transcripts, patches, JSON) on the main
  thread. Use the background executor, or a thread of its own when the
  shared pool may be busy with slow Git and GitHub calls (as for chat
  history).
- Cache what is expensive to recompute and rarely changes, such as avatars
  and email → account lookups. Bound caches that grow with use: per
  worktree, per PR, per session.

## Commands

```sh
cargo build                         # debug app (deps built with opt-level 2)
cargo test --workspace              # unit + integration tests (temp git repos)
cargo lint && cargo fmt --all        # lint = CI's clippy (.cargo/config.toml)
cargo run -- --dump $SUPERGIT_TEST_REPO  # data layer as text, no window
cargo run -- $SUPERGIT_TEST_REPO         # the app
scripts/bundle-macos.sh --install   # SuperGIT.app → /Applications (ad-hoc signed)
scripts/install-linux.sh            # Linux: ~/.local/bin + .desktop launcher + icon
scripts/make-icon.sh                # regenerate assets/AppIcon.icns (Swift/AppKit)
```

CI (`.github/workflows/ci.yml`, on PRs and pushes to `main`, `macos-latest`):
`cargo fmt --all --check`, `cargo clippy --workspace --all-targets
--all-features -- -D warnings` (warnings fail CI), build + `cargo test
--workspace`, and `scripts/bundle-macos.sh` (release `.app`, no upload yet).
All builds use `--locked`: commit `Cargo.lock` changes. The `CI ok` job
aggregates the rest — the one check to require for merges.

Releases (`.github/workflows/release.yml`): every merge to `main` is
released as the next patch after the newest `vX.Y.Z` tag
(`scripts/version.sh`; a higher version in `Cargo.toml` wins: bump it in a
PR for a minor or major release, nothing else bumps it). The packages are
built with `SUPERGIT_VERSION` set to it (what `updates::running_version`
reports; `bundle-macos.sh` and `install-linux.sh` run `version.sh` too, so
a local build of a commit says what that commit's release says), the tests
run once more on Linux, and publishing creates the tag. Only the head of
`main` is released: a run main has moved past, or a re-run of an old one,
publishes nothing. By hand on another branch (`gh workflow run release.yml
--ref <branch>`) it is a dry run.

### Rust workflow for agents

- **Iterate per crate.** `cargo check -p sg_git` / `cargo test -p sg_git` take
  seconds: core crates don't build GPUI. Check the app crate (`-p supergit`)
  only when you touched it.
- **Hooks** (`.claude/settings.json`, scripts in `.claude/hooks/`): every
  edited `.rs` file is rustfmt-ed — after Edit/Write the file written, after
  any Bash command (scripts, `sed`) every `.rs` file that differs from HEAD
  or is new; while Rust files differ from HEAD, finishing
  a turn or running `git commit` first needs `cargo clippy --workspace
  --all-targets -- -D warnings` to pass (exit 2 returns the errors to you).
  `SUPERGIT_NO_RUST_GATE=1` turns the gate off. CI additionally checks
  `--all-features` (`cargo lint`).
- **Lints** (`[workspace.lints]` + `clippy.toml`) fail CI. Fix the code; when a
  lint is truly wrong, use `#[expect(clippy::…, reason = "…")]` on the
  narrowest item — `#[allow]` itself is a lint error. No `unwrap()` outside
  tests (`?`, or `expect("why this holds")`), every `unsafe` block gets a
  `// SAFETY:` comment, no `println!` outside `--dump`, `foo.rs` + `foo/`
  instead of `foo/mod.rs`. `sg_claude` and `sg_github` forbid `unsafe`.
- **LSP**: the `LSP` tool talks to rust-analyzer — `findReferences` before
  changing a signature, `goToImplementation` for trait impls, `hover` for
  inferred types. Right after a session starts it answers empty while it
  indexes (about a minute). It does not push diagnostics after edits: the
  compiler (`cargo check`) is the source of truth.
- **GPUI API**: `gpui-pre 0.3.12` differs from the Zed GPUI you may remember.
  Read the real source (`goToDefinition`, or
  `~/.cargo/registry/src/*/gpui-pre-0.3.12`, `gpui-kit-0.9.1`) and existing
  views in `app.rs` before guessing a method.
- **Text is UTF-8** (Cyrillic branch names, commit subjects): never cut
  user-visible strings by byte index (`&s[..n]` panics mid-character); use
  `chars()` / `char_indices()`. Byte slicing is fine for SHAs and ASCII
  porcelain fields.

`main` is protected by a repository ruleset ("main: PR + green CI"): no
direct pushes, force-pushes or deletion, no bypass even for admins. Every
change lands through a pull request whose `CI ok` is green (no approval
needed). Work on a branch, push it, `gh pr create --fill`, then
`gh pr merge --auto --merge` — GitHub merges once CI passes and deletes the
remote branch.

Update checks (`updates.rs`, `app/update_check.rs`): the latest release of
`Aitem/SuperGIT` (`sg_github::latest_release`: `gh api`, else `curl` against
the public API) at startup and then at most every 12 hours, restarts
included (`updates.json` in the support dir); a newer tag than the running
version (`updates::running_version`: `SUPERGIT_VERSION` as built, else
`CARGO_PKG_VERSION`) shows a status bar button whose menu installs it, saves
it to Downloads or opens its release page. SuperGIT ▸ Check for Updates…
checks at once. `updates/install.rs` downloads this platform's package with
`curl` (no quarantine flag, so the ad-hoc signed app opens), checks it
against the release's `SHA256SUMS`, unpacks it next to the target (the
`.app` bundle, or the Linux binary; never a build in a Cargo target dir),
runs its `--help`, swaps it in by rename, and "Restart to Update" starts it
once this process has exited. Screenshot runs stay offline unless
`SUPERGIT_DEBUG_UPDATE=<version>` (screenshot builds) pretends to run that
version and checks right away; `SUPERGIT_DEBUG_UPDATE_INSTALL=1` then
installs it (run a copy of the binary inside a stand-in `SuperGIT.app`).

App-launch specifics (`main.rs`, `shell_env.rs`, `recent.rs`): a Dock launch
has cwd `/` and launchd's minimal PATH, so `shell_env` imports the login
shell's environment (only when `TERM` is unset) before any thread starts, and
the last repository from `~/Library/Application Support/SuperGIT/recent.json`
is reopened. Folders arrive via `on_open_urls` (Dock drop, `open -a`).
To simulate a Dock launch: `cd / && env -i HOME=$HOME SHELL=$SHELL
PATH=/usr/bin:/bin target/debug/supergit --dump`.

### Seeing the UI without screen access

`screencapture` has no permission here. Build with the `screenshot` feature and
the app renders its own window through Metal to a PNG, then quits:

```sh
cargo build --features screenshot
SUPERGIT_TAB=changes SUPERGIT_SCREENSHOT=/tmp/ui.png SUPERGIT_SCREENSHOT_DELAY=6 \
  ./target/debug/supergit $SUPERGIT_TEST_REPO
```

Then read the PNG. Use this to verify every UI change. Screenshot runs open a
real (unfocused) window — keep them few, the user may be working.
`SUPERGIT_TAB=history|changes|prs|issues|files` opens the review panel on that tab;
`SUPERGIT_DEBUG_FILE=<path>` (screenshot builds, with `SUPERGIT_TAB=files`)
shows that file of the worktree, its folders open, and
`SUPERGIT_DEBUG_FILES_SEARCH=<query>` starts the tree's search with it;
`SUPERGIT_DEBUG_FILE_FIND=<query>` opens the find bar over rendered
Markdown with that query, `SUPERGIT_DEBUG_FILE_FIND_NEXT=<n>` then makes
the match `n` steps on current;
`SUPERGIT_DEBUG_FILE_BLAME=1` shows that file's blame,
`SUPERGIT_DEBUG_FILE_VERSION=<steps>` its versions that many steps back
and `SUPERGIT_DEBUG_FILE_VERSIONS_PICKER=1` their picker;
`SUPERGIT_CHANGES_TREE=1` (screenshot builds) shows the Changes list as a tree;
`SUPERGIT_DEBUG_REBASE=<branch>` (screenshot builds) opens the Rebase dialog;
`SUPERGIT_DEBUG_CLEANUP=<branch>` (screenshot builds; or the worktree
folder's name) opens the Delete preview for that worktree, `SUPERGIT_DEBUG_CLEANUP_CONFIRM=delete|anyway`
presses that button three seconds later (the results dialog);
`SUPERGIT_DEBUG_COMMIT=<sha prefix>` (screenshot builds) selects that History
commit two seconds after startup, like a click;
`SUPERGIT_DEBUG_DRAG=x1,y1,x2,y2` (screenshot builds) drags the mouse between
two window points (PNG pixels ÷ the display's scale: half on Retina)
five seconds after startup, drawing a frame
per step, and prints what `cmd-c` would copy (text selection checks; equal
points make a click);
`SUPERGIT_DEBUG_SCROLL=x,y,dy[,count]` (screenshot builds) turns the wheel
there `count` times by `dy` px (negative: down), several runs separated by
`;` (nested scrolling, e.g. a commit's pane);
`SUPERGIT_DEBUG_RIGHT_CLICK=x,y` (screenshot builds) right-clicks that point
five seconds after startup (context menus; take the shot a bit later), and
`=x,y,mx,my` then clicks the menu item at `mx,my`;
`SUPERGIT_DEBUG_DOUBLE_CLICK=x,y` double-clicks it (renaming a conversation);
`SUPERGIT_DEBUG_SETTINGS=general|agents|notifications|diffs|repository`
(screenshot builds) opens the settings window on that page and shoots it
instead of the main window (on macOS AppKit draws it into the PNG:
`cacheDisplayInRect`); `SUPERGIT_DEBUG_SETTINGS_CLICK=1` (macOS) then
clicks the first banner and branch checkboxes after 2 s, to check the way
back to the app;
`SUPERGIT_DEBUG_PR=<number>` (screenshot builds, with `SUPERGIT_TAB=prs`)
opens that pull request, `SUPERGIT_DEBUG_PR_SCROLL=<px>` scrolls its details
(conversation, review threads), `SUPERGIT_DEBUG_PR_FILES=1` opens its Files
tab (diff) and `SUPERGIT_DEBUG_PR_MERGE=1` opens its merge dialog. A background
screenshot window only renders at startup and for the shot itself: anything
loaded from `render` (the PR tab's `ensure_pulls`) must be due by the first
frame, so these switches take effect before it. `SUPERGIT_DEBUG_ISSUE=<number>`
(with `SUPERGIT_TAB=issues`) opens that issue, `SUPERGIT_DEBUG_ISSUE_SCROLL=<px>`
scrolls it, `SUPERGIT_DEBUG_ISSUE_EDIT=title|body` opens that editor and
`SUPERGIT_DEBUG_ISSUE_ASK=1` asks the agent about it (header
buttons do not take `SUPERGIT_DEBUG_DRAG` clicks in a background window; the
bar's do). For rich PR data use a shallow
clone of a public repository (e.g. `git clone --depth 1
https://github.com/cli/cli /tmp/x`) — never merge there.

Set `SUPERGIT_STATE_DIR=/tmp/supergit-profile` for isolated UI checks. Settings,
recent repositories and workspace restoration then use that directory instead
of the user's normal application support directory. Agent transcripts remain
owned by the agent provider. Restored chats never start their agent; a
terminal conversation with history resumes its TUI once it is on screen,
unless Claude Code's registry of live sessions (`~/.claude/sessions/<pid>.json`)
shows the session open in another process.

`$SUPERGIT_TEST_REPO` is not set by the project: point it (in your shell or a
local, untracked `CLAUDE.local.md`) at a real repository with several
worktrees, Claude sessions and PRs for realistic data. Treat it as read-only:
never commit, push or create worktrees there without asking.

## Conventions and gotchas

- **Toolchain**: rustup only (`rust-toolchain.toml` pins 1.100). Homebrew Rust
  was removed because it shadowed rustup. `mise.toml` pins the same Rust and
  Zig 0.17.1 (libghostty-vt) for mise users; bump every pin together
  (`rust-toolchain.toml`, `mise.toml`, and `.github/actions/setup-zig/zig.sh`
  with its SHA-256s, used by `ci.yml` and `release.yml`).
- **GPUI version**: `gpui-kit 0.9.1` pins `gpui-pre 0.3.12`. Import GPUI through
  `gpui_kit::*` plus `gpui_kit::prelude::*` (for `when`/`when_some`);
  components via `gpui_kit::component::…`. Do not enable `gpui-kit/test-support`
  (pulls `gpui-fast`, version conflict) — the `screenshot` feature enables
  `gpui-pre-platform/test-support` directly instead.
- Edition 2024: `impl IntoElement` return types capture `cx`'s lifetime; for
  rows built inside iterator closures return a concrete `Stateful<Div>`.
- **UI work**: the `ui-design` skill (`.claude/skills/ui-design/SKILL.md`)
  holds the rules and a review checklist — nothing jumps, top-down
  hierarchy, shortcuts, WCAG AA contrast, empty/loading/error states — with
  links to Apple's and GNOME's HIG and WCAG. Load it before changing the
  UI. `contrast::tests` checks the theme's color pairs against AA as the
  app shows them (`appearance::readable_status_colors` patches gpui-kit's
  status colors; the known gaps are listed in the test).
- **Buttons**: every button has a tooltip (shown on hover and while it is
  held) that says what it does: one short phrase that does not repeat the
  button's label ("Fetch" → "Download new commits from all remotes", not
  "Fetch: …"). When its action has a keyboard shortcut, the tooltip always
  names it too, written with `MOD` — e.g. `format!("New conversation in
  this worktree ({MOD}-n)")`. Tooltips show after `TOOLTIP_DELAY` (1 s,
  main.rs): components take it from `TooltipDefaults`; an element's own
  `.tooltip(…)` needs `.tooltip_show_delay(crate::TOOLTIP_DELAY)`.
  Button labels carry no trailing "…", even when they open a dialog;
  menu items keep it (the macOS convention).
- **Copyable text**: whatever the user may take elsewhere is selectable —
  commands (install hints, `codex login`), code, paths, branch names,
  SHAs, URLs, error messages: `selectable::SelectableLabel` (one line, a
  `TextSelectionHandle` that focuses the window, as the header's title),
  `TextView::markdown(…).selectable(true)` for longer text, AppKit labels
  with `setSelectable(true)` (the settings' notes). A command or code
  block also gets a Copy button: `selectable::CopyButton` ("Copy", then
  "Copied"), in markdown `Clipboard` via `code_block_actions` (as the
  chat's code blocks). Tooltips cannot be selected: never let such text
  live only in a tooltip.
- **Zoom** (`zoom.rs`): View ▸ Actual Size / Zoom In / Zoom Out
  (`MOD-0`, `MOD-+`, `MOD--`; inside a terminal those keys size its
  text instead), saved as `settings.json` `zoom`. GPUI has no window
  zoom: the theme's `font_size` (the rem) scales gpui-kit's components
  and all rem-sized text (Markdown's code blocks size in points from
  gpui-base's theme `mono_md`: `zoom::apply` scales that after every
  theme change), and the app's own lengths are layout units
  through `crate::zoom::px`, imported over `gpui_kit::px` in `app.rs`,
  `chat.rs` and a few modules beside them (submodules inherit it).
  Lengths the window measures (viewport, split panel sizes) come back
  through `zoom::units`; saved panel sizes are layout units. Window
  geometry, synthetic mouse events, hairlines and the native window
  buttons' inset stay `gpui_kit::px`. A zoom change rebuilds the split
  panels' states (they keep points) and refreshes a CSV table's columns.
  Screenshot checks: `{"zoom":1.25}` in the profile's `settings.json`,
  or `SUPERGIT_DEBUG_ZOOM=in,in` (also `out`, `reset`) to zoom while
  running.
- **Icons**: gpui-kit embeds only its default icon set; any other
  `IconName` (lucide) draws nothing until it is listed in
  `icons::ExtraIcons` (and in the `icons_used_by_the_app_are_embedded`
  test).
- **Plugins** — the word for the right rail's items: History, Changes,
  Pull requests, Issues, Files. Each opens its panel right of the
  conversation (the plugin's panel). In code they are still the review
  tabs: `ReviewTab` (one per plugin, `ReviewTab::title` names it), the
  review panel (`render_review_panel`, `render_review_column`,
  `RepositoryView::review_open` / `review_tab` / `review_width`). Say
  "plugin" in docs, comments and talk; a new rail item is a new plugin.
  (Not Claude Code's plugins, such as the terminal's generated theme
  plugin.)
- **Window columns**: sidebar | worktree column. The worktree column:
  the conversation's column, right of it the plugin's panel, and the
  right rail of plugins at the edge, from the column's top (the window's on macOS)
  like the collapsed sidebar's at the left; then the terminal panel and
  the status bar, full width. Both columns read the same way: a header
  (`header_row`, 48px: what it shows) over a bar (`toolbar`, 41px: its
  tools) over the content. The conversation's: the worktree's header
  (`repo / worktree /` the conversation's agent mark and title), the Git
  bar (`render_git_bar`: Fetch, Pull, Push, Rebase, Delete at its left
  edge — icons only when narrow — then upstream, ahead/behind, staged),
  the conversation. The plugin's panel: its header
  (`render_review_header`: the plugin's name; Back, the list and the item
  for an opened PR or issue), then the panel's first bar. While the
  conversation is hidden (`cmd-l`) its column goes, Git bar included,
  and the plugin's panel fills the room.
- **Right rail and plugin panels**: the rail (`render_review_rail`)
  holds a square per plugin, a line under each as in the sidebar's; a
  click shows that plugin's panel right of the conversation, a click on
  the shown one hides it; the radio's square sits at its foot (not a
  plugin: its player is a popover). `RepositoryView::review_open` / `review_tab` / `review_width`
  (the panel keeps its width when the window resizes; the conversation
  takes the rest). `cmd-shift-h` toggles History; `cmd-l` hides the
  conversation so the panel fills the room (opening it if hidden), and
  back. History is the commit tree (search, scope, graph) alone; a commit
  picked in it opens under it (`v_resizable`, the tree keeps
  `history_height`), picked again or closed (×) it goes, and opening
  History starts on the tree alone. History loads only while it is on
  screen.
- **Files plugin** (`app/files.rs`, `cmd-shift-e`): the worktree's files as a
  tree (`sg_git::list_files`: tracked, untracked and ignored, `git ls-files
  --ignored --directory`: a folder ignored whole is one entry, its path
  ending in `/` (`FileKind::IgnoredDir`), its contents read one level at a
  time while it is open in `browser_dirs` (opening it lists at once); in a
  folder project `sg_git::list_folder_files` walks it, hidden files
  included, its `.gitignore`/`.ignore` files and Git's global excludes
  deciding what is ignored, nested `.git` folders left out; folders
  closed until opened, a `uniform_list`), searchable by path; changed
  files carry their status letter, folders holding changes a dot, ignored
  entries a dimmed name and, where the ignoring starts, an eye-off mark. A file
  picked in it opens right of it under the file's bar (path, wrap,
  Markdown view, open, close), level with the tree's search bar; the
  bar's first button hides the tree, and the file and its bar take the
  width (`files_tree_open`, `files_width`); code read-only in gpui-kit's `Editor` (syntect
  colors via `syntax::language_name`, line numbers, `cmd-f`), Markdown
  rendered (relative images beside the file; `MOD-f` or the bar's find
  button opens a find bar over it, `app/files/find.rs`: the matches in the
  rendered text, case ignored, marked through the `TextViewState`'s range
  highlights, the current one scrolled to with `reveal_range`; Return /
  Shift-Return step, Escape closes; in code the button opens the editor's
  own search) and CSV/TSV as a table
  (`app/files/csv.rs`: parsed where the file is read, gpui-component's
  `DataTable`, the first row the header, numbers aligned right; a click
  on a header sorts: ascending, descending, the file's order, worked out
  off the main thread, numbers by value, text with digits by value, the
  `#` column keeping the file's row numbers; cells picked as in a
  spreadsheet by the cells themselves, the table's own one-at-a-time
  selection and sort buttons off: click, drag, Shift-click, row numbers,
  a drag over headers or a Shift-click on one, `#` or `MOD-a` for all;
  `MOD-c` or the right-click menu copies them as tab-separated values,
  in the order shown), or as source. Listing and
  file are read again each poll while the panel shows (the code keeps its
  scroll; a listing that took long waits twenty times as long, `list_took`); open folders and the shown file are saved per worktree
  (`WorktreeView::browser_dirs`, `browser_file`). Over 2 MB, binary
  (a NUL in the first 8000 bytes) and submodules show a note instead.
  File references in a chat's answers open here (`file_links.rs`): once
  an answer is written, its code spans that look like files
  (`src/app.rs:42`, `app.rs`) become links; a click on a link without a
  web scheme finds the file off the main thread (from the agent's cwd,
  the worktree's top, else the one listed file whose path ends so;
  several: the tree searches for it; none: a message) and selects its
  `:42` / `#L42-L51` lines (Markdown and CSV then show as source).
  `file:` links and paths never reach the system's opener.
  In a repository the file's bar also toggles blame and versions
  (`app/files/versions.rs`, `sg_git::file_history`/`file_at`/`blame`).
  Blame (`MOD-alt-b`): a column left of the code, painted in a `canvas`
  level with the editor's rows as they are that frame (the editor's
  `text_bounds()` already holds its scroll; wrap is off beside it): per
  change its author and age, then its subject, a bar bluer the newer;
  the working tree's text is blamed as read (`--contents -`), so lines
  match. A click shows that commit's version; right click: the version
  before, Open Commit in History, Copy Commit ID. Versions
  (`MOD-alt-v`), Emacs' git-timemachine: a bar under the file's with
  Older / Newer (`MOD-alt-[` / `MOD-alt-]`), a picker of every version
  (`git log --follow`, newest first; the working tree's file is a step
  only while it differs from its last commit) and the commit shown;
  blame follows the version. Neither is saved.
- **Pull requests and Issues plugins** (`app/pulls.rs`, `app/issues.rs`): a list
  (search bar, then "This worktree · n" / "All · n") whose row opens the
  item in the list's place, the panel's full width (`app/drill.rs`): the
  panel's header then leads back (`ReviewBack`: `cmd-[`, `alt-left` on
  Linux; View ▸ Back to List) and steps to its neighbours in the list,
  which keeps its scroll and highlights the item opened last. The bar
  under it holds the item's actions (Open on GitHub, Copy URL, worktree,
  Link; an issue's Ask agent and Close / Reopen too), icons only when
  narrow; the card under that its state, title and facts. Per worktree:
  `selected` (highlight) and `opened`. Issues load only while their tab
  is on screen (one GraphQL call: open + recently closed;
  `sg_github::list_issues`). A worktree's issues: the one its branch
  names (`issue/42-…`, as "New worktree from issue" names it) plus
  `linked_issues`, minus `unlinked_issues`; "Start worktree" on an issue
  opens that dialog with the issue read, and links it. "Ask agent" on an
  issue (or `cmd-shift-a` while one is open; Ask Agent in New Conversation
  too) attaches it to the worktree's conversation on screen, a new one when
  it has none: `agent_context::issue_attachment` (state, labels,
  assignees, closing PRs, description, the loaded comments; 16 KB).
  An opened issue can be changed (`app/issues/edit.rs`,
  `sg_github::change_issue`): title (pencil) and description (Edit) in
  place, assignees / labels / milestone / type from searchable pickers
  (gpui-component's `Combobox`, saved when the list closes; labels and
  assignees add and remove only what was toggled), Close ▾ (completed or
  not planned) / Reopen, and a comment field under the comments (Comment,
  or Close / Reopen with comment; `MOD-enter` sends, via the `IssueText`
  key context). Every change is one GraphQL mutation that answers with
  the issue in depth; the viewer's `viewerCan…` permissions disable what
  GitHub would refuse. The choices (`issue_options`: labels, assignable
  people, open milestones, issue types; first 100 each) load per
  repository while an issue is open.
- **A commit's pane** (`app/commit_pane.rs`): the card, then its changes
  (the diff's bar, the file list when `commit_files_open` — toggled by
  the bar's first button, hidden by default — and the diff), scrolling
  as one: the changes are as tall as the pane, and `ScrollChain`'s
  capture-phase wheel handler moves the card away before the diff
  scrolls, and back only once the diff (or the file list) is at its top
  (probes record the diff's top and its first file header's).
  `set_tab` shows a panel from code (cherry-pick, PR review context).
- **Sidebar tree**: a repository's row (Git's logo, `icons::git_mark`)
  is also its main checkout's: a click selects it, its counts and agents
  show there, and no separate main row is drawn. Its chevron (fold) sits
  at the right edge after "+"; the tree under it starts where its name
  does (`NAME_START`): the main checkout's conversation marks and the
  linked worktrees' status dots under its first letter, then each
  worktree's type icon (a branch, a house for `main`/`master`) with its
  conversations' marks under it. A worktree's row ends in a chevron, under
  the project's, that folds its conversations
  (`WorktreeView::conversations_folded`); rows without conversations keep
  its place empty.
  A project scrolled past keeps its row pinned at the tree's top
  (`sticky::pinned_child` on the tree's `ScrollHandle`; GPUI has no
  `position: sticky`), until the next project's row pushes it away.
- **Groups** (`app/sidebar/groups.rs`, `workspace/groups.rs`): the
  user's groups of a project's worktrees and conversations ("Review
  pending"), saved per repository (`RepositoryView::groups`: `TreeGroup`
  with id, name, folded, worktree paths and conversations as (worktree
  path, `local_id`); a `Member` is in one group at most). The tree draws
  the worktrees in no group under the project's row, then each group (a
  header like Completed's: chevron, name · count, folded the most urgent
  signal of what it holds; then its conversations in the order they came,
  each naming its worktree after the title, then its worktrees in Git's
  order), then Completed, which takes completed worktrees from their
  groups (they come back when active again); a grouped conversation stays
  in its group whatever its worktree does. A conversation in a group no
  longer shows under its worktree (the main checkout's too). Drag a
  worktree's or a conversation's row onto a group (anywhere in its
  section) to put it there, onto the project's top section to take it
  out; drag a group's header onto another group to reorder
  (`DraggedMember`, `DraggedGroup`, drops only within one project).
  Closing a conversation or deleting its worktree takes it out of its
  group. Folder projects have groups too, of their conversations. Changes
  to a project that is not open are saved too (`change_view` →
  `views_changed`).
- **Folder projects**: a folder in no repository (`sg_git::Repo::find`
  → `None`: no `.git` in or above it, decided from files, not Git's
  translated messages) opens as `model::Project::Folder`: `self.folder`
  instead of `self.repo` (`active_root()` / `project_open()` mean either),
  one place to work (`model::load_folder`: the folder as a main checkout,
  `WorktreeInfo::folder`, status clean) with conversations and the
  terminal. Everything Git stays off: no Git bar, no "+" worktree, no
  `gh` calls, and the right rail holds the Files plugin alone
  (`has_plugin`; `SUPERGIT_TAB=files` opens it); the header is `folder /
  conversation`, the tree draws a folder icon (`Projects::folders`,
  saved, so folded projects draw right before they load). A folder owns
  only the sessions started in it, not those of repositories inside it.
  The initial prompt's `{#folder}…{/folder}` section is theirs. The cwd
  at launch opens only a repository; an explicit path or a recent entry
  may be a folder.
- **Agents in the sidebar**: under each worktree, a row per conversation
  that has started (`sidebar.rs` `agents_in`: the live chats once the
  worktree was open, else the saved ones): the agent's mark (in its colors
  while it works), the title, the state's mark (`AgentEntry::state`: an
  approval or a question before "working", which a live chat stopped on
  one still is); a click opens it
  (`open_project_attention`) under the worktree's header. The tree has one
  selection: the conversation picked last in the tree (`tree_agent`) while
  it is on screen, else the worktree. A conversation's title takes its
  state's color (waiting for an approval or an answer: warning, failed:
  danger, an unread result: success, working: blue; else muted; a
  selected row keeps the foreground, the light status colors fail AA on
  the selection). Waiting, failed or unread also get a bar in that color
  at the sidebar's left edge and a bold title; working a spinner; never a
  tinted background (names read worse on it). Spinners turn a step at a time
  (`SpinnerClock`, 8 redraws a second while one is drawn), never as a GPUI
  animation: that redraws the whole window every frame for as long as any
  agent works. The sidebar's header shows, right of the app's name (which
  keeps its room first, so it never comes and goes with them), three counts
  across the window's projects (`window_attention`, `COUNT_GROUPS`):
  waiting for you, results not read yet, working, the least urgent dropped
  first in a narrow header; a click opens the next one
  (`open_next_attention`, also the "⋯" menu's items). A restart
  forgets saved live states of every agent (`forget_live_states`);
  `SUPERGIT_DEBUG_ATTENTION=keep` (screenshot builds) keeps them, to see
  every state from a written `workspace.json`.
- **Tree menus** (`app/tree_menus.rs`, right click): repository = main
  checkout (New Worktree…, New Group, new conversations,
  open/reveal/terminal, Copy Path, Remove from Projects), worktree (new
  conversations, Rebase, open, copy path/branch, Move to Group ▸, Keep
  Active, Delete Worktree… → the cleanup preview), group (Rename…, Move
  Up / Down, Delete Group: what it held stays), conversation (Rename…,
  Fork, Mark as Read, copy session id / resume command, reveal
  transcript, Move to Group ▸, Close). Rows of a project that is not open get only
  what needs no open project. Close stops the agent and drops the row; the
  transcript stays where the agent keeps it. Fork: `ChatSession::fork_seed` →
  `restore` with `fork_from` = the original's id; it shows that history and
  starts as a copy (Claude `--resume <id> --fork-session`, plus
  `--session-id <new>` in the TUI; Codex `thread/fork` / `codex fork <id>`)
  until its agent names its own session.
- **Settings** (`app/settings_window.rs`): a window of its own, opened by
  ⌘, / SuperGIT ▸ Settings… from any window (a global `OpenSettings`
  handler; one window, ⌘, again brings it forward), closed by ⌘W or Esc.
  Pages: General, Agents, Notifications, Diffs, Repository, Radio. On macOS it is
  AppKit's (`settings_window/native/appkit.rs`, objc2): an
  `NSTabViewController` in the toolbar style, each page an `NSGridView`
  of labels and system controls; built once, closing hides it. Controls
  report to `Target` (define_class!; also the text view's and window's
  delegate) → an `Event` channel → a GPUI task applies it to the app
  (`native.rs`), and while the window shows every app change sends it a
  new `State`. The window handles ⌘W, Esc and the editing keys itself (the
  app's menus have no Edit menu). Elsewhere GPUI draws the same pages
  (`settings_window/gpui_window.rs`). Values are saved as they change, the
  initial prompt on leaving its field and on close (shared helpers in
  `settings_window.rs`).
- **Renaming a conversation** (`app/tree_rename.rs`): Rename… or a double
  click turns its title in the tree into a field, as in VS Code (all
  selected; Return or a click elsewhere keeps it, Escape does not; empty
  = the agent's title again). The name is SuperGIT's
  (`SavedConversation::name`, `ChatSession::set_name`; `title` stays the
  agent's): transcripts are not written.
- **Vim mode** (Settings ▸ Agents ▸ Vim mode, `settings.json`
  `vim_mode`): vim keys in the chat's composer. `vim.rs` (+ `vim/text.rs`)
  knows no GPUI: the text and selection go in with a key, one edit, a
  selection and the text box's undo/redo come out; its cases
  (`vim/tests.rs`) were checked against vim 9.1 (`vim -s`, keys as
  typed). `chat/vim_keys.rs` takes the focused composer's keys with
  `cx.intercept_keystrokes` (before bindings and the text box), applies
  the edit with `replace` (one undo step) and sends `u` / Ctrl-R to the
  text box's Undo / Redo. Insert mode leaves every key but Escape to the
  text box; Enter sends in Normal mode too. A non-Latin layout's keys run
  commands as their US-layout keys (`Key::Layout`: `в` is `d`), what `f`
  `t` `r` take stays as typed. One register for all composers, not the
  clipboard. Screenshot check: `{"vim_mode":true}` in the profile, then
  `SUPERGIT_DEBUG_CHAT=new SUPERGIT_DEBUG_KEYS="h i escape b v e"`
  (`в:d`: `в` on `d`'s key) types them 3 s in and prints the composer
  (`VISUAL "[hi]"`).
- **Panel lines**: a resizable split draws the line between its panels
  itself (gpui-component's resize handle, in the first pixel of the panel
  after it). A panel beside a handle draws no border on that side, or the
  line doubles; rails and fixed-width panels draw their own.
- **Initial prompt** (`initial_prompt.rs`, Settings ▸ Agents ▸ Initial prompt): a
  template added to every agent SuperGIT starts — Claude's
  `--append-system-prompt` (chat and TUI, on every start: a resumed session
  does not keep it), Codex's `developerInstructions` on `thread/start` / `-c
  developer_instructions=` in its TUI (new threads only: a thread keeps
  them). Placeholders `{worktree}` `{branch}` `{repo}` `{repo_name}`,
  sections `{#linked}…{/linked}` / `{#main}…{/main}`; the default tells the
  agent it works in a worktree beside the main checkout. A conversation
  finds its place in the `Places` global, which `apply_worktrees` keeps.
  `settings.json` `initial_prompt`: absent = the default, `""` = none.
- **Git calls** go through `sg_git::git()` which sets `GIT_OPTIONAL_LOCKS=0`
  (never fight agents for `index.lock`) and disables prompts. Parse porcelain
  `-z` formats, never human output.
- **Sessions** are attributed to worktrees by the transcript's `cwd`, not by
  the project directory name (`repo/box` and `repo-box` encode the same).
  `claude --resume` must run in the session's `start_cwd`. Session ids are
  unique per provider only: compare `(provider, id)`. Persisted conversations
  carry `provider` (`claude`, `codex`; empty means Claude).
- **PRs**: `gh pr list --state all` with check rollups is slow (~10 s for 100);
  fetch open + recent merged in parallel instead.
- Never modify the user's `~/.claude` configuration (hooks etc.) without asking.
- Commits by agents carry a `Co-Authored-By: Claude …` trailer — the History
  view relies on it to mark them (`sg_git::CommitAgent`; a Codex/OpenAI
  co-author gets OpenAI's mark). Agents are drawn with their official marks
  everywhere (`icons::agent_icon`, SVGs in `assets/agents`), never glyphs.
- **Diffs**: gpui-kit's `Diff` with its `syntect` feature (syntax colors;
  `syntax::parse_patch` names languages its detector misses, e.g. Clojure).
  Every diff beside a file list (Changes, a commit, a PR's Files) is
  `render_review_changes`: the list, and right of it the diff under its
  bar, level with the list's filter bar (as the Files plugin's file bar
  beside its tree); the bar's first button shows or hides the list, and
  the diff and its bar then take the width (`changes_files_open`,
  `commit_files_open`, `pull_files_open`; a commit's starts hidden).
  Unified/Split and "show with difftastic" live in `settings.json`
  (`diff_layout`, `difftastic`) and the toolbar above each diff. The
  difftastic view needs `difft` on PATH (`DFT_UNSTABLE=yes --display json`);
  JSON gives novel token ranges only, so `sg_git::difftastic` reads both
  sides itself and lines them up. Its text selection
  (`difft_view/selection.rs`) works like the built-in diff's: the list is
  one selection participant, the ends are (file, side, line, offset) keys,
  a selection stays on the side it starts on, and the copy is read from the
  data, not from the rows on screen. Screenshot checks: write
  `{"diff_layout":"split","difftastic":true}` to
  `$SUPERGIT_STATE_DIR/settings.json`.
  The file at a diff's top keeps its header pinned (`sticky.rs`), pushed
  up by the next one: difftastic's from its own list; the line diff
  (gpui-component's `Diff` keeps its list private) from a probe in each
  header's prefix slot and, between headers, the wheel turns since
  (`DiffPin`; the copy is `app/pinned_header.rs`). What moves the diff
  otherwise (scrollbar, keys, a dragged selection) leaves no header
  pinned until one is in sight: never a wrong file.
- **Submodules**: every patch is `git diff` with `PATCH_OPTIONS`
  (`--submodule=short`, explicit `a/` `b/` prefixes — user config must not
  change the format), then `sg_git::inline_submodules` finds the
  `Subproject commit` entries and inserts each submodule's own diff after
  its entry (paths under the submodule, untracked files of its checkout
  included), plus a `SubmoduleChange` (commits between the recorded commits,
  why nothing is inlined: not checked out, commits missing). The app keeps
  those per list (`Details.submodules`, `commit_submodules`, PR patches) for
  the file-list rows, the cards under submodule headers and difftastic,
  which reads a submodule's files from its checkout. Tests:
  `cargo test -p sg_git --test submodules`. Cleanup: Git removes a worktree
  with initialized submodules only with `--force`, which deletes their
  repositories (`.git/worktrees/<name>/modules`); `cleanup_worktree` forces
  only after checking every checkout (nested too) has no uncommitted
  changes, no commits no remote has and no stash. The Delete preview runs
  `sg_git::cleanup_check` first (local changes, submodule work, the
  branch's commits its base lacks and those no remote has; on a detached
  HEAD there is no branch to delete, and commits no branch, tag or remote
  has are unsaved work) and offers
  Delete anyway (`CleanupPolicy::force`: skips those checks and deletes the
  branch whatever it holds; never automatic; main, locked and protected
  stay refused). A kept branch's card offers Delete branch
  (`sg_git::force_delete_branch`).
