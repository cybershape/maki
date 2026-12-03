> **Personal fork.** This repository ([cybershape/maki](https://github.com/cybershape/maki)) is a strongly opinionated personal fork of upstream [Maki](https://github.com/tontinton/maki). It is **not** the upstream project; providers, defaults, and UI behavior differ. For the official agent, use [tontinton/maki](https://github.com/tontinton/maki).

**Changes in this fork (vs [tontinton/maki](https://github.com/tontinton/maki) `main`):**

- **Providers:** Built-in and bundled provider plugins are trimmed to the OpenAI **Responses API** path only (upstream’s multi-vendor built-ins and provider Lua plugins are removed). Provider management belongs in dedicated tools such as [magpie](https://github.com/yetone/magpie), with Maki consuming a unified Responses API endpoint. The Responses integration adds fuller `/models` discovery parsing and reasoning-effort / thinking-level handling based on model capabilities and metadata; CLI auth is aligned with that stack. `/fast` now sends `service_tier: "fast"` on the Responses request when the model supports a fast tier (discovered `service_tiers` containing `priority`/`fast`, or configured `pricing_fast_*`), opting into OpenAI Fast mode (formerly priority processing); upstream's Anthropic/Codex fast wiring does not apply here. The discovered fast capability persists in the model cache (a derived `supports_fast` field, since the opaque `extra` JSON is not serialized), configured `pricing_fast_*` alone enables fast mode, and replayed discovery pricing no longer drops a configured fast tier. The model picker marks fast-capable models with a monochrome ⚡. When the model ID contains `gpt-6.2` (ASCII case-insensitive), Responses sends the system prompt as the first `developer` message in `input` and appends supported reasoning effort changes as `configuration_update` items. The initial top-level effort stays fixed for the session prefix. Responses SSE parsing also monitors text, reasoning, and tool-argument channels for sustained repetition loops (`RepetitionWatch`: whitespace-normalized 24-char n-gram novelty stall lasting ≥60s after ≥400 stalled chars) and aborts into one-shot `recover_undelivered` recovery (`RepetitionLoop`).
- **Android CLI:** Builds for `aarch64-linux-android` use Android DNS. HTTPS uses `SSL_CERT_FILE` when set and otherwise reads the Termux CA bundle at `$PREFIX/etc/tls/cert.pem`. The TUI copies text through OSC 52 on Android and accepts image attachments from files.
- **Tool call reasons (`toolcall_reason`):** Injects an optional `toolcall_reason` parameter into every tool schema, prompting models to provide a concise, intent-focused reason (omitting redundant file names) for invoking the tool. The reason is displayed directly on the tool header / row title in the TUI (e.g. `reading main entry point · src/main.rs:10-29`) and stripped before execution so tool handlers receive clean arguments. In `compact_tools` mode, child tools inside `batch` calls also format and display their `toolcall_reason` in the tree. In `compact_tools` mode, `code_execution` child rows without a `toolcall_reason` merge per tool into one row (`bash x 2`), summing durations and numeric annotations ("50 lines" + "30 lines" → "80 lines") while deduping opaque ones ("exit 1", "allowed by X"); rows with a reason stay separate, and the parent's "N tools" count still reflects the actual number of sandbox calls. The `bash` tool takes `toolcall_reason` instead of upstream's free-form `description` param; do not re-add `description` when merging upstream (a merge on 2026-10-31 accidentally kept both).
- **Tools & prompts:**
  - Responses tool descriptions include input examples as text so the model can see the arguments in the final request.
  - Windows loads a bundled `powershell` tool and leaves `bash` off. Other platforms keep `bash` on and leave `powershell` off. `plugins.<name>.enabled` overrides either default. `powershell` takes `toolcall_reason` instead of a free-form `description`. At load, `pwsh.exe` on `PATH` selects PowerShell 7 (it is not launched to read a version) and otherwise `powershell.exe`. The tool description follows that choice: PowerShell 7 gets `&&` / `||`, the ternary, and `??`; Windows PowerShell 5.1 is told to prefer `;` while chained `&&` and `||` are automatically shimmed to `; if ($?) { ... }` to prevent `ParserError` crashes. Prepends UTF-8 console configuration including `chcp 65001 >$null` to prevent Chinese error stream mojibake; integrates `output_limits` for rule-based large output truncation; supports native `head` and `tail` output line slicing (avoiding `Select-Object -First` broken pipe exit code false positives); automatically parses leading `cd` or `Set-Location` into `workdir`; and provides actionable timeout diagnostics. Set `background: true` to get a task receipt and receive the command result in a later message.
  - Built-in directory listing tool is renamed from `list` to `list_dir`. When `list_dir` is disabled, it is hidden from the tools exposed to the model and from `code_execution` callable tools, but `code_execution` preserves its underlying `files.inspect` sandbox capability for `fs.statSync`, `fs.readdirSync` and `fs.existsSync`.
  - The `code_execution` tool description frames the sandbox as embedded QuickJS-NG rather than Node.js or a browser, and directs heavy data analysis, npm packages and full runtimes to the host via `bash`. Configured MCP libraries are injected as pre-bound globals, so `import` and `require` of those names get a hint to call the global instead. `fs` accepts UTF-8 only and says so when another encoding is requested. Missing web globals (`URL`, `fetch`, `Buffer`, `setTimeout`) get a hint pointing at the sandbox equivalent or the host shell. The description shows how `String.raw` preserves regex backslashes in nested `grep` calls. A raw NUL in script source reports its position and suggests a printable placeholder or `String.fromCharCode(0)` for an intentional NUL.
  - Sandbox globals: `code_execution` exposes `fs` (`readFileSync`, `writeFileSync`, `appendFileSync`, `readdirSync`, `statSync`, `existsSync`, `mkdirSync`, UTF-8 only), `path` (`join`, `resolve`, `dirname`, `basename`, `extname`, `normalize`, `relative`, `isAbsolute`), `env` / `process.env` (a non-secret allowlist), `process.cwd()`, `gather`, `sleep`, `console.log` / `print`, and `require` for `fs`, `path` and `process`. File reads and writes go through the `read` and `write` tools. Removing and renaming are refused.
  - Child tool timeout preservation in `code_execution`: When `code_execution` dispatches inner tool calls (such as `bash` or `webfetch` via `await` or `gather`), it preserves each child tool's own default deadline (e.g. `bash`'s 120s timeout) instead of truncating them to `code_execution`'s 30s script execution budget, unless an explicit timeout is passed on the child call or relaxed by an outer script timeout.
  - The main prompt recommends `batch` or `code_execution` with `gather(...)` for independent reads, searches, and checks, according to which tools are enabled. It directs dependent calls and edits to the same path to run in sequence. When `task` is enabled, it explains how to declare prerequisites with `after`.
  - MCP servers are not advertised as wire tools: the model calls them as JavaScript libraries inside `code_execution` (`library_help` documents them). External MCP library and function names with non-identifier characters (such as hyphens) are normalized to valid JavaScript identifiers across `code_execution` descriptions, sandbox namespace mounting, and `library_help`. `library_help` renders nullable and union schema types (`type` arrays, `anyOf`, and `oneOf`), including nested array elements, as JavaScript type strings. When an external library call fails on parameters or at runtime, the error appends a hint referencing `library_help({ library_name, function_name })`. Sessions saved by an older build stored those MCP tools on the request and will not resume on this fork; start a new session.
  - MCP structured results: `tools/call` responses carrying `structuredContent` are normalized to compact JSON text (preferred over the text `content`, which still backs error messages and the no-structured fallback), so callers no longer get an empty string when a server returns only structured data. A tool's declared `outputSchema` flows through `maki.agent.mcp_libraries` to `library_help` (which renders the return type and a `Returns:` section instead of a hardcoded `Promise<string>`) and to `code_execution`, where functions declaring an output schema are wrapped in the sandbox preamble to decode their JSON result into an object or array (falling back to the raw string when decoding fails); functions without one keep returning strings.
  - Added Vue single-file component (`.vue`) indexing support to the `index` tool, covering top-level SFC blocks (`<template>`, `<script>`, `<style>`), template tag hierarchy with custom component detection, and script symbol extraction for Composition API and Options API; C# indexing recurses into file-scoped and block-scoped namespace bodies.
  - Added F# (`.fs`, `.fsi`, `.fsx`) indexing support to the `index` tool using `tree-sitter-fsharp`, covering namespaces, top-level and nested modules, open imports, classes, interfaces/traits, records, discriminated unions, enums, type abbreviations, let bindings (functions and constants), and test detection.
  - Added `go.mod` manifest indexing support to the `index` tool using `tree-sitter-gomod-orchard`, extracting module declarations, Go language versions, toolchains, require dependencies (with inline comments/indirect markers), replace directives, exclude directives, retract versions, tools, and godebug settings.
  - The `bash` tool prompt clarifies that `timeout: 0` expires immediately and that background calls can omit `timeout` to use the configured default.
  - The `bash` tool automatically strips ANSI color and terminal control escape sequences (`CSI`, `OSC`, 2-character escapes, and carriage return overwrites) during stdout/stderr capture, and sets `NO_COLOR=1` on spawned processes to prevent context token waste and transcript distortion.
  - Multi-line `bash` commands (e.g. heredoc scripts) show only their first line in the collapsed tool body plus a `... (N more lines) (click to expand)` notice; clicking expands the full highlighted command. Backed by a new `max_header_lines` cap on the shared `ToolView` (`plugins/lib/maki/tool_view.lua`), which bash sets to 1; other tools keep their uncapped headers.
  - Robust `cd` hint parsing in `bash` and `powershell`: Strips shell redirection (`2>/dev/null`, `>/dev/null`, `2>&1`, `2>$null`), options (`-P`, `-L`, `--`), and whitespace from `cd <dir> && <cmd>` patterns so valid directories with redirections are not rejected with `cwd is not a directory`.
  - The `code_execution` tool description tells the model that every tool takes one options object (`edit({ path, old_string, new_string })`), and the runner appends a hint when a call puts bare values inside `{ ... }`, uses a Python triple-quoted string, or writes an ES `import`. `Promise.all` rejecting on a failed tool call points at `gather(...)`, which keeps the other results.
  - `code_execution` runs only in embedded QuickJS-NG (`rquickjs`), through `maki.interpreter.run`. The Monty Python engine and `plugins.code_execution.engine` are gone. The sandbox supports top-level `await` with last-expression completion values plus an async IIFE fallback for top-level `return`, concurrent tool calls (`gather` / `Promise.all` / `Promise.allSettled`), memory and stack limits, a script timeout that pauses while a tool call is awaited, and cancellation. `fs` / `path` / `env` / `process` go through the file tools and their permission hooks. Tool descriptions, syntax highlighting and `library_help` signatures are JavaScript.
  - `edit` can update a changed file when `old_string` still has one exact byte match. Ambiguous, fuzzy, bulk and line-number edits require a fresh read after a change. Files up to 4 MiB are checked by SHA-256 when their timestamp changes. `write` skips the stale-read check for full-file replacements. All these tools retain the per-file write lock.
  - Set `plugins.task.backend = "herdr-core"` to run each delegated agent in a local Herdr Core terminal. The default is `"builtin"`. Core transports task messages and final results, including validated structured output. Open the child terminal to scroll the chat, inspect tool calls, send guidance, or answer permission requests. The terminal reports `Agent Name: Agent Title` to Herdr throughout the task, using its codename and description. It exits after publishing the result to the parent. Workers delegated by a live chat recheck its plan mode before changing files. A foreground run without a live chat uses its starting mode. On `--resume`, Maki collects results from previously started Core workers, including children of a `batch`. Maki preserves batch results already delivered and marks outstanding operations without a recoverable worker as lost. Use the child terminal for guidance or cancellation after a parent restart. On Unix, Maki passes provider credentials from the parent over a private socket. On other platforms, use stored credentials or the builtin backend when a provider requires environment overrides. Workers inherit `--max-turns` and report their usage and cost. With `--max-budget-usd`, tasks use the builtin backend to share the live budget. If the parent process crashes before it saves the bill, a resumed run can recover the task result but its cost total excludes the previous run’s unrecorded spend.
  - Partial model name matching in `task` (`allow_model = true`) and `maki.agent.resolve_model`: passing a partial model name resolves directly when exactly one allowed model matches, and returns an error listing all matching specs (prompting the model to ask the user) when multiple match.
  - `task` requests background execution and is disallowed inside `code_execution` (`audiences = { "main" }`): the `background` input parameter and `allow_background` plugin option are removed so callers cannot switch `task` to foreground/synchronous execution (falling back to blocking with the foreground note only when the host environment itself cannot background, e.g. `--background-timeout 0` or no live chat). Removing `"workflow"` from `task`'s audiences prevents `code_execution` from exposing or calling `task(...)` even in workflow mode.
  - Dependency gating (`after`) and lifecycle prompts in `task` / `task_message`: `task` accepts an optional `after` array of task codenames (including tasks launched in the same turn or `batch`). Dependent subagents stay queued without acquiring concurrency slots or starting LLM turns until all dependencies succeed, receive upstream outputs prepended to their prompt, and fail fast without running if any dependency fails or is stopped (with validation for unknown names, self-dependencies, and cycles). `task`, `task_message`, and the `system`/`research`/`general` prompt hints also clarify that subagents are run-to-completion and must never `sleep` to wait for siblings or parent replies, and the `task` description reminds the parent main loop not to use `sleep` to wait for launched tasks since control naturally returns when they finish.
  - In compact mode, `read` can elide a request when the remaining lines exceed `plugins.read.elision_threshold` (default 400) and `limit` is zero or exceeds that threshold. From line 1 it returns a structural index when available. Otherwise it returns an excerpt of up to `plugins.read.elision_lines` lines (default 200) and a continuation offset. Full mode bypasses elision.
- **Model combos & tier removal:** The strong/medium/weak model tier system is removed end to end: the `task` tool's `model_tier` parameter, `maki.agent.resolve_model`'s `tier` option, `maki.model.tier` (replaced by `maki.model.pick("compaction")`), the picker's `!`/`@`/`#` shortcuts, `providers.toml` `models.tier`, plugin model-row `tier` fields, and the internal `ModelTier` metadata (startup fallback now uses each provider's single `default` row). A leftover `tier` key in `providers.toml` or a non-`compaction` entry in the `model-tiers` state file fails startup with a cleanup hint instead of being ignored. In its place, the model picker builds **combos**: `+` marks a main model, Enter on a second model creates the pair (listed in a `Combos` section, named `Main + Sub`), `-` deletes, `^` cycles the subagent's thinking effort (follow session, then minimal..max), and `$` still assigns the compaction model. A combo is a self-contained spec (`main-provider/main-id+sub-provider/sub-id[@effort]`), so global/project last-model memory, recents, session restore and `-m` work with it unchanged. Selecting a combo runs the session on its main model, and `task` subagents that name no model (or with `allow_model = false`) run on its subagent model; a combo effort is the user's pick and bypasses the parent thinking cap (`thinking_unclamped` on `maki.agent.session`), while explicit `thinking`/`model` inputs stay capped. The main chat status bar shows both effective thinking levels as `[main | sub]`. Combos persist to `model-combos` in the state dir. When either model ID contains `+` or the submodel ID contains `@`, the saved spec uses `/<main-spec byte length>/<main-spec>+<sub-spec>@<effort>` with an empty effort for follow-session.
- **TUI & interaction:**
  - In `compact_tools` mode, active tool and thinking rows show their duration by default. Other rows reveal their duration on mouse hover. Opening an active row follows incoming reasoning, tool arguments, and tool output in the detail popup. Scroll up to pause following and return to the bottom to resume.
  - Assistant and non-compact thinking messages use `• ` (`U+2022`) as their leading gutter marker instead of `● ` (`U+25CF`).
  - `compact_tools` mode grouping tools and thinking blocks with durations, an 80ms 10-frame Braille spinner (`⠋ ⠙ ⠚ ⠞ ⠖ ⠦ ⠴ ⠲ ⠳ ⠓`) in `spinner` theme style for active groups/rows, child tool summaries, single-line thinking summaries with `↵` newline separators, accurate summed thinking duration in turn completion stats, and full preservation across session restore. When questions asked via the `question` tool are answered, each question's answer is displayed directly under the `question` entry as a next-level child node (`Header: Answer`, falling back to `Q1: Answer`), with full detail inspection on click and preservation across session restore. Background `bash` commands seal the active compact group, render as standalone tool rows in the original style with their background badges and task tabs, and start a new compact group for subsequent tools or thinking. Visible entries before folding are configurable via `compact_lines` (default `10`, `0` folds all entries). The hidden-count line (`... (X hidden)`) expands on click to reveal all calls. Hovering over an entry changes its leading status icon into an open icon (`↗ `) with accent styling (error-red for failed calls), and clicking the underlined icon or tool name when hovered opens the detail popup (clicking elsewhere on the row does not trigger it). In the detail popup, a horizontal divider with `▲ input / output ▼` separates input and output sections cleanly, with horizontal inner padding, a 50% minimum height with non-shrinking watermark sizing during item switching, Python syntax highlighting for `code_execution` input without raw JSON formatting, completed items opening at the top, `j`/`k` shortcut keys to navigate between previous and next items, and clicking outside the popup modal closes it.
  - `task_message` headers and compact rows always name the recipient: `→ Hawk: message` for the parent steering a subagent (a call id resolves to the codename once sent, and the resolved name survives session restore via the call's state), `→ parent: message` for a subagent's report. With a `toolcall_reason` the row reads `→ Hawk · reason` instead, so the recipient stays visible even when the reason takes the message text's place.
  - `task_message` is one name with two directions: the parent steers a background subagent by `id` (with optional `interrupt`), while a research/general subagent calls it with only `message` to report to its parent mid-task. The report renders as a single clickable preview with a `▸` to expand the full text. The report lands in the parent chat's mailbox as a waking observation headed `[Report from <codename>]`, the parent replies with `task_message` and that codename, and prompt hints on both sides keep reports to plan-changing facts, blockers and risks (no acknowledgements). The `id`/`interrupt` inputs stay gated behind background delegation. Reports acknowledge queueing, and steering preserves the subagent thinking setting. A send to a recently ended subagent reports its final status.
  - `task` requires a `name` codename per subagent: a unique single-line handle of up to 40 bytes shown in `/tasks`, receipts and report lines. It is the model-facing handle: `task_message`/`task_stop` accept the codename or the call id (id wins), and a report names itself via `ctx:task_name()` wired through `ToolContext`/`AgentParams`/`LuaCtx` (no registry lookup). Codenames are unique among a session's live tasks (plugin-local reserve table + `maki.agent.list` fallback after reload); a duplicate is refused listing taken names, and the name frees when the task closes. The internal provider call id still keys tool_result pairing, session storage and batch parentage. The task's short `description` is shown beside the codename as `Hawk: find auth middleware` in the tool header (and thus compact rows, batch child rows and background result notices) and as dim text after the name in `/tasks` (on the selected row it wears the selection background so the bar stays continuous), where the filter matches it too. It flows through `maki.agent.session`'s `description` opt into `SubagentInfo`/`StoredSubagent`/`Chat`/`TaskInfo`, is exposed by `maki.agent.list`, `maki.task.list` and `maki.session.subagents`, and survives session restore. The codename stays the model-facing handle: receipts, `task_stop` replies and the status bar show it alone.
  - Inbox panel above the input box lists the session mailbox's waiting messages (subagent reports, background results, quiet notices) one line each with a leading `✉ ` indicator, capped at five rows plus `+N more`, read-only. Backed by non-consuming `SessionMailbox::peek`/`changed` APIs; a run takes messages when it appends them to history. If the user cancels before that, the notices stay in the Inbox for the next run.
  - `/tasks` (`Ctrl+X`) is a dual-mode `split = "panel"` above the input box instead of a searchable floating modal: it opens automatically by default (max height 10 rows, no search bar, flush-left rows) in passive display mode (`focus = false`) while any task or job is still active so typing and input history stay untouched, and auto-hides once all tasks and jobs finish; pressing `Ctrl+X` shows and focuses the panel (`focus = true`, even when hidden after completion) for `↑`/`↓`/`j`/`k` navigation, previewing, `Enter` to open, `Ctrl+S` to stop, `Ctrl+D` to delete, and `Ctrl+R` to filter jobs, and pressing `Ctrl+X` or `Esc` exits focus (returning to passive mode if work is still running, or hiding the panel otherwise). The passive panel keeps the time and tool columns aligned with the right edge when the terminal is resized.
  - `code_execution` in `compact_tools` mode shows one child node per sandbox tool call (registered tools and MCP library functions alike), batch-style: each child carries the tool's compact summary (including `toolcall_reason`), status and duration, and the row summary appends `· N tools` after the script's line count. The calls are recorded in the result's `state` (which now survives failed calls too, via `ToolExecResult.error_state`), so children persist across session restore while the full-mode body keeps showing the script and its output unchanged. `maki.agent.call_tool` gained an `on_done` callback (`{ is_error, annotation }`) and an `annotation_marks_caller` opt so recording callers keep the "allowed by" mark on their own row. Child call outputs are not persisted, so these child rows reveal their duration on hover but carry no open icon and cannot be clicked into a detail modal (unlike `batch` children, whose outputs split from the parent's sectioned result). MCP tools in compact rows display `mcp: mdserver.search_documents` (shared `mcp: ` prefix and dotted name) instead of the wire name (`mdserver__search_documents`), matching batch child headers.
  - `plugins.task.enabled = false` hides only the model's `task` and `task_message` tools; the plugin still loads, so `/tasks`, `Ctrl+X` and `task_stop` keep serving background tasks of other plugins (e.g. background `bash`). The `task` tool name is no longer freed for a user plugin to claim.
  - Removed the `/workflow` slash command and splash tip since `task` is no longer callable inside `code_execution`.
  - Empty replies after tool calls trigger a nudge only when the current run has a recent tool result.
  - Prompt queue with steer shortcut (Shift-Enter) to steer a running turn, plus recall editing for queued and previous prompts.
  - Context-window usage progress bar in status bar using theme colors; compact single-width Unicode per-turn stats line upon completion (`◷` elapsed / thinking, `↑ 460.5k ↓ 307` input/output tokens, `»` speed, `t₁` TTFT, `⛁` cache) with right-aligned turn completion timestamp.
  - Real-time execution elapsed timer in the status bar: Displays elapsed time formatted as `mm:ss` (or `hh:mm:ss` when exceeding one hour) immediately following the mode label (e.g. `[BUILD] 00:15`, `[PLAN] 01:23:45`) during active streaming turns and subagent execution, clearing automatically when the turn settles to idle, errors, or is cancelled.
  - Markdown LaTeX math rendering (inline `$...$` and block `$$...$$` / `\[...\]`) via a Unicode converter ported from grok build's `xai-grok-markdown` latex module (Apache-2.0): total and never-panicking on truncated streaming formulas, bounded input (4 KiB) and nesting (32 levels, including command arguments), CJK `\text{...}` passes through unchanged, display fractions stack with a 2D bar while inline stays linear. Replaces the earlier vendored `txm`, which panicked on streamed partial formulas.
  - OSC 7501 Program Status Protocol support for terminal status reporting: the title carries the consumed input while working, the turn outcome (markdown stripped) when done or errored, and the attention reason when blocked; built-in reports send no `msg`, and `maki.ui.set_program_status` no longer accepts one. The plan-approval popup is reported as `blocked` (`kind=permission`); inline image rendering for Rex (`TERM_PROGRAM=rex`).
  - Stylized user messages with a chevron prefix and adaptive background tint. Mixed Chinese and English text wraps by terminal column, including on the first line beside the right-aligned timestamp (showing time for today and date + time for previous dates). Themes support dynamic color blending (`blend = { base, toward, ratio, fallback }`) that interpolates between colors and leverages OSC 11 terminal background queries, allowing the `system` theme's `user_bg` to seamlessly adapt across both light and dark terminals.
  - Streaming markdown lays out at the gutter body width, matching how live segments are painted: tables and code blocks keep their box borders aligned while text is still streaming (previously they were laid out 2 columns too wide and re-wrapped at paint time, breaking borders until the turn flushed).
  - Layout and display options: `show_cost` (also hides cost in `/tasks` and `maki.task.list()`), `prefer_model_name`, `max_width` centering (supporting column counts, viewport ratios like `0.8`, and negative offsets like `-10`), column-boundary text wrapping, and `disable_bold` / `disable_italic` to suppress bold or italic styling across the UI.
  - Viewport resize debouncing (50ms debounce with 200ms throttle) to prevent continuous repainting and reflow thrashing during window resize animations and dragging.
  - On Windows (ConPTY), SGR mouse reports split across reads are detected and swallowed so the fragment tail does not leak into the composer as stray keystrokes.
  - On Windows, dynamically activates Kitty keyboard enhancement when running in compatible terminals (Ghostty, WezTerm, Kitty, Foot), enabling `Shift+Enter` (newline) and `Ctrl+Enter` (steer) out-of-the-box without requiring static client key mappings.
  - Model picker (`/model`): When the current model is present in `Recent`, the dialog defaults to selecting the entry in the `Recent` section instead of jumping to the provider section.
  - Clipboard copying writes to the native clipboard and sends OSC 52 in detected Herdr panes or when herdr-app sets a non-empty `HC_TERMINAL_SOCKET`. This lets the terminal forward copied text to the client even when a remote clipboard write succeeds.
  - Session picker (`/sessions`): Uses `maki.ui.display_width` to correctly calculate display column widths for full-width CJK characters, clamps long session titles with `ListPicker.clamp_parts` to prevent row overflow, and preserves full-width selection highlight styling with consistent relative timestamp alignment.
  - Scroll-to-bottom indicator: When the transcript viewport is scrolled up away from the bottom (latest content), a centered down triangle (`▼`) is displayed right above the input divider line; clicking it immediately scrolls to the latest content and re-pins auto-scroll.
  - Input history picker (`Ctrl+R`, `history_picker` builtin action): Opens a fuzzy-searchable `ListPicker` modal listing all project input history entries newest-first (deduplicated, with multi-line entries collapsed to single-line previews while still matching against the full text), recalling the selected entry into the composer while preserving any active draft.
- **ACP server:** On-disk model cache with wait-for-discovery on first run; session `thought_level` (and aliases) for reasoning effort; `usage_update` on session load, model changes, refresh, and compaction; model display names in config options; question-tool and model-metadata fixes.
- **Storage & history:** Timestamps recorded on session log records (`MessageRecord`, `ContentBlockRecord`); duration tracking for individual thinking blocks; per-project model memory (`<state>/projects/<project-id>/model`) and model thinking memory (`model_thinking.json`) that save and restore the last-used model (and its thinking level) for each project.
- **Instructions:** Per-agent and global switches for which third-party instruction files (e.g. `CLAUDE.md`, `.cursorrules`) are loaded.
- **Standby & sleep resilience:** Detects system sleep/wake transitions via cross-platform clock drift heuristics; automatically compensates tool deadlines by the sleep duration so background/foreground commands are not mistakenly killed on wake; enables TCP keepalive on HTTP connections; immediately aborts stale SSE streams on wake instead of waiting for a 30s timeout; applies a wake-up grace period so initial connection attempts during Wi-Fi re-association do not deplete the 5-retry limit; and triggers automatic HTTP MCP transport reconnection upon wake. A stream that has not delivered anything yet ends the turn instead of being retried (`no data received for Ns`): neither a body that never starts, nor SSE keep-alive comments with no text, tool arguments or moving prompt progress. Retrying those repeated the same wait for many minutes. A stall after real content has arrived is still retried. The first time a stream ends with nothing delivered, the turn asks the model to resend once, with a note that the previous reply never arrived and that a large tool call should be split, and shows `The previous reply never arrived. Asking the model to send it again.` A second miss ends the turn with the error.
- **Slow tool arguments:** Five minutes after a tool is announced, Maki checks how many argument characters arrived for that call in the preceding minute. If the arguments are still incomplete and fewer than 30 characters arrived, Maki interrupts the response. The response has a ten-minute limit from the first tool announcement. On either limit, Maki asks the model once to continue from the last completed step and split the call. The chat shows the full retry prompt on its own below the closed tool group, including when reopening the session. A second consecutive failure stops the run. A delivered answer or tool call resets the count.
- **CI & build:** Cargo release builds (including `release-lto`) disable the startup update check, `maki update`, and `maki rollback` by default. Set `MAKI_DISABLE_UPDATE=0` at build time to enable them. Release builds run only on git tags for Windows, Linux, and macOS arm64 (no NetBSD and similar upstream targets); LTO disabled for non-release builds. Telemetry (`maki-otel` and the OpenTelemetry SDK) is behind an off-by-default `otel` cargo feature, so release binaries exclude it; build with `--features otel` to export telemetry, and a build without it warns when `telemetry.enabled` is set.

<img src="./banner.png">

An AI coding agent optimized for minimal use of context tokens, while providing a great user experience.

I got frustrated with existing coding agents and hitting hourly/weekly token limits, so I built maki. It's a single Rust binary with a TUI, a bunch of tricks to keep junk out of the context window, and a Neovim style Lua plugin system.

```sh
curl -fsSL https://maki.sh/install.sh | sh
```

Other platforms and ways to install are [below](#installation). [Docs](https://maki.sh/docs) · [Plugins](https://maki.sh/plugins/) · [Discord](https://discord.gg/8VKuA4naC3)

## Benchmarks

<img src="./site/bench.svg" alt="Maki 0.5.5 at 70% pass rate and $2.06 per pass, against the FrontierHarness Eval baselines">

[FrontierHarness Eval](https://frontierharness.org/) benchmark result, [click here to download report.zip](https://github.com/tontinton/maki/releases/download/v0.5.5/frontierharness-report-2026-09-21.zip)

## Features

### Context efficiency

The whole conversation is re-sent to the model on every turn, so anything that lands in context is paid for again and again until the session ends. Most of maki is about keeping stuff out of there. The long version is in [Token Economy](https://maki.sh/docs/token-economy/).

* `index` tool - uses [tree-sitter](https://tree-sitter.github.io/tree-sitter) to parse supported programming languages to produce a high level skeleton of a file, with exact start-end lines of each item (e.g. a function's implementation is in lines 150-165). Encouraged to be used before reads. For my usage it adds 59 tok/turn but saves 224 tok/turn on read calls, saving 165 tok/turn.
* `code_execution` tool - runs JavaScript in [QuickJS-NG](https://quickjs-ng.github.io/quickjs/) with every other tool available as an async function. Maki uses it to filter / summarize / transform / pipe data to other tools as input, without it ever reaching and polluting the context window. MCP tools are callable from it too, and `fs` reads and writes files through maki. Sandbox limited by time and memory.
* `task` tool - when delegating work to subagents, the AI chooses whether to run weak / medium / strong model of used provider. Think haiku / sonnet / opus. The subagent burns its own context on greps and dead ends, only the summary comes back to yours.
* MCP tools are deferred behind a single `tool_search` tool. Datadog's MCP server alone has over 100 tools, and you don't want all of those definitions in every request when the model uses maybe two.
* Background tasks - press Ctrl-B on a slow build, test run or subagent, and the model gets a short receipt and keeps working. The result arrives as a message when it's done, so no turns are wasted on polling. The model can also start things in the background on its own.
* Interrupting isn't a waste. Press Escape on a long running tool and whatever it printed so far still goes to the model, marked as partial, so the next turn doesn't run it all again.
* Long bash output keeps both the start and the end, since the errors and the test summary are usually at the end.
* System prompt, tool descriptions, and tool examples are all concise, I've made sure not to bloat your context.
* Uses [rtk](https://github.com/rtk-ai/rtk) if you have it installed, disable with `maki.setup({ agent = { rtk = false } })` in your `init.lua`. Saves ~50% of bash output tokens. Remember bash is just 12% of total token usage, so 6% is nice, but saving on reads (65% of total) by using `index` gave me more benefit. I think I'll do bash output filtering like this myself in a future release.

### User experience

* SUPER fast startup, 60 FPS, and light on memory. Not running any JavaScript, using [ratatui](https://ratatui.rs) for TUI. Even the splash screen animation uses SIMD.
* Philosophy of not hiding anything - while other coding agents hide information as models improve (e.g. not showing number of lines read), maki leaves you in control. Tokens, cost and model are always in the status bar, and `/usage` breaks it down per model.
* UI fits everything well on my small screen laptop.
* Full visibility of subagents - each subagent gets their own "chat window" you can easily navigate between using `/tasks` (Ctrl-X). You can type into a running subagent's window to queue a message for it, or stop it with Ctrl-S.
* Rewind on Escape-Escape (no code rewind yet, only chat history). Ctrl-F in the rewind picker forks the session at that prompt instead, and `/fork` copies the whole session.
* Resume sessions with `-c` / `-r <id>`, or browse them with Ctrl-P. `maki session export` / `import` moves one to another machine.
* A `memory` tool to keep long term context, just tell maki to remember something (sometimes it uses it automatically). Managed via `/memory` (view / edit / delete memories).
* Plan mode. Ctrl-T shows the plan, Ctrl-O opens it in your editor.
* `/btw` to run a command with the chat history without interfering with the current session.
* Run bash commands using `!`, or `!!` if you want maki to not know about it.
* Fuzzy search with Ctrl-F.
* Attach images in prompts, rendered inline in terminals that support it.
* 33 themes, plus a `system` one that uses your terminal's own colors. Give it a light and a dark theme and it picks by your terminal's background.
* Notifications when a turn ends or maki needs your answer (OSC 9, terminal bell, or a desktop notification).
* Skills & MCPs (stdio or HTTP, with OAuth).
* `/cd` to change dir.
* `maki update` to get the latest release, `maki rollback` if it broke something.

### Safety

* Sensible permission system - when the agent runs `git diff && rm -rf /`, what do you think will happen in your current coding agent? It will treat it as `git *`. Maki uses tree-sitter to parse the bash command and figure out the permissions requested are `git *` and `rm *`. Disable using `--yolo`.
* Folder trust - a repo you just cloned can ship a `.maki/` dir with an `init.lua`, MCP servers and a `.env`. None of it loads until you trust the folder. Its permission `deny` rules apply anyway, so a repo can only make the agent more restricted. See [Folder Trust](https://maki.sh/docs/folder-trust/).
* SSRF protection on `webfetch` calls.

### Lua plugins

* Extend with neovim like Lua plugins - [Builtin plugins](https://github.com/tontinton/maki/tree/main/plugins), [Community plugins](https://maki.sh/plugins/), [User made plugins showcase](https://github.com/tontinton/maki/discussions/452), [Lua API reference](https://maki.sh/docs/lua-api/).
* Every builtin tool (`read`, `bash`, `edit`, even `batch`) is itself a Lua plugin, so anything maki does out of the box your plugin can do too. Tools, slash commands, keymaps, UI, providers.
* Install packages from git with `maki.pack.add`. They get locked to a commit in `pack-lock.json`, so you can commit it with your dotfiles. See [Lua Packages](https://maki.sh/docs/packages/).
* [Hooks](https://maki.sh/docs/hooks/) to rewrite a tool call before it runs, or filter its output before the model sees it (e.g. redacting secrets).

### Outside the TUI

* Use `--print --output-format stream-json` to run UI-less. Output is compatible with Claude Code, so you can easily replace your existing solutions. Same goes for `--input-format stream-json`, which speaks the Claude Code SDK protocol. See [Headless Mode](https://maki.sh/docs/headless/).
* ACP, for editors like Zed. See [below](#acp).
* Opt-in [OpenTelemetry](https://maki.sh/docs/telemetry/) export, same format as Claude Code's.

## Supported providers

| Provider | How to auth |
|---|---|
| Anthropic | `ANTHROPIC_API_KEY` only (using OAuth is against TOS). Bedrock supported via `CLAUDE_CODE_USE_BEDROCK=1`. |
| OpenAI | `OPENAI_API_KEY`, or OAuth via `maki auth login openai` |
| xAI | `XAI_API_KEY`, or OAuth via `maki auth login xai` |
| Google | `GEMINI_API_KEY` |
| Copilot | `GH_COPILOT_TOKEN`, an existing GitHub Copilot sign-in at `~/.config/github-copilot/`, or `maki auth login copilot` to import one |
| Ollama | `OLLAMA_HOST` for local (e.g. `http://localhost:11434`), or `OLLAMA_API_KEY` for cloud |
| llama.cpp | `LLAMA_CPP_HOST` (e.g. `http://localhost:8080`), optionally `LLAMA_CPP_API_KEY` |
| Mistral | `MISTRAL_API_KEY` |
| Z.AI | `ZHIPU_API_KEY` |
| DeepSeek | `DEEPSEEK_API_KEY` |
| OpenRouter | `OPENROUTER_API_KEY` |
| Requesty | `REQUESTY_API_KEY`. Set `REQUESTY_BASE_URL=https://router.eu.requesty.ai/v1` for the EU region. |
| Synthetic | `SYNTHETIC_API_KEY` |
| Regolo | `REGOLO_API_KEY`. EU-hosted open-weight models. |
| TensorX | `TENSORX_API_KEY` |
| OpenCode Zen | `OPENCODE_API_KEY`, or the free `public` key for zero-cost models. Models from the models.dev catalog. |
| OpenCode Go | `OPENCODE_API_KEY`. Models from the models.dev catalog. |
| Aperture | `APERTURE_HOST` (e.g. `https://your-host.tailnet.ts.net`). No API key needed, Tailscale handles auth. |

Anything else that speaks the OpenAI or Anthropic API can be added as a custom provider in config.

**Plugin providers** - a Lua plugin can register a provider with `maki.provider.register`, and its models behave like any built-in provider's. Handy for a company gateway behind SSO. See [docs](https://maki.sh/docs/providers/#plugin-providers) for details.

## Installation

```sh
# Linux / macOS / Git Bash on Windows
curl -fsSL https://maki.sh/install.sh | sh

# Windows (PowerShell)
irm https://maki.sh/install.ps1 | iex

# Homebrew
brew install maki

# Nix
nix run github:tontinton/maki

# Living on the edge (main branch)
cargo install --locked --git https://github.com/tontinton/maki.git maki
```

Don't blindly trust shell scripts, download it first (`curl -fsSL https://maki.sh/install.sh -o install.sh`, or `irm https://maki.sh/install.ps1 -OutFile install.ps1`), read it, then run it.

The scripts install to `~/.local/bin`, or `%LOCALAPPDATA%\maki` on Windows (added to your user PATH). Override with `MAKI_INSTALL_DIR` / `$env:MAKI_INSTALL_DIR`.

Or download a pre-built binary from [GitHub Releases](https://github.com/tontinton/maki/releases/latest).

Then set an API key for one of the [providers](#supported-providers) and run `maki` in your project. Config lives in `~/.config/maki/init.lua`, the [Quick Start](https://maki.sh/docs/quick-start/) goes through the rest.

Packaging maki? Build with `MAKI_DISABLE_UPDATE=1` to turn off self-update, see [`maki update`](https://maki.sh/docs/cli/#maki-update-maki-rollback).

## ACP

Run `maki acp` or configure your ACP supporting editor to use maki, e.g. in [Zed](https://zed.dev/)'s `settings.json`:

```json
"agent_servers": {
  "Maki": {
    "default_config_options": {
      "model": "deepseek/deepseek-flash"
    },
    "type": "custom",
    "command": "maki",
    "args": ["acp"],
    "env": {}
  }
}
```

## Example config

[tontinton/makiconf](https://github.com/tontinton/makiconf) - includes a [semble](https://github.com/MinishLab/semble) tool (Lua code) for semantic code search, and an [ast-grep](https://ast-grep.github.io) MCP server for AST-based search and replace.

## Community

[![Discord](https://img.shields.io/discord/1543246528876126218?logo=discord&logoColor=white&label=discord&color=5865F2)](https://discord.gg/8VKuA4naC3)
