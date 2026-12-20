+++
title = "Tools"
weight = 4
[extra]
group = "Reference"
+++

# Tools

Maki ships with 29 built-in tools in this reference (28 on by default, 1 opt-in via plugin options). Tools marked **opt-in** are off until you enable them under `plugins` in [Configuration](/docs/configuration/).

**Permission** is the [plugin permission](/docs/lua-api/#plugin-permissions) a tool declares. A plugin must hold it to [hook](/docs/hooks/#rules) the tool or to give the tool to a `maki.agent` session. A tool marked none reaches nothing past the conversation. A tool marked undeclared may reach anything, so it costs every permission except `agent` and `input`.

## File Operations

### `bash` {#bash}

Run a bash command in the session directory by default.
- Set `workdir` instead of using `cd`. Chain dependent commands with `&&`.
- Use dedicated file tools. Do not use shell output to communicate with the user.
- Output beyond 2000 lines or 50KB is saved to the indicated log. Inspect logs with the read tool, not bash. Interactive prompts fail immediately.

**Permission:** `run`

| Parameter | Type | Required | Default | Description |
|-----------|------|----------|---------|-------------|
| `background` | boolean | no |  | Set true to run in the background. Omit timeout for the configured default. The result arrives as a message. Prefer for slow commands whose result your next step doesn't need. |
| `command` | string | yes |  | The bash command to execute |
| `timeout` | integer | no | 120 | Seconds before timeout. 0 expires immediately. Omit for the configured timeout. |
| `toolcall_reason` | string | no |  | Why you are calling this tool and what you expect. |
| `workdir` | string | no | cwd | Working directory |

### `powershell` {#powershell}

Execute a command through Windows PowerShell. Windows PowerShell 5.1 environment. Prefer one statement per call or separate statements with `;` (chained `&&` / `||` are automatically shimmed).
- Commands run in the configured working directory or the current directory.
- Use `workdir` param instead of `cd` or `Set-Location`.
- Interactive commands are not supported.
- Use `head` or `tail` param to limit output lines instead of piping to `Select-Object -First`.
- Provide a short `toolcall_reason` (one short sentence).

**Permission:** `run`

| Parameter | Type | Required | Default | Description |
|-----------|------|----------|---------|-------------|
| `background` | boolean | no |  | Run in the background. The result arrives as a message. |
| `command` | string | yes |  | The PowerShell command to execute |
| `head` | integer | no |  | Return only the first N lines |
| `tail` | integer | no |  | Return only the last N lines |
| `timeout` | integer | no | 180 | Timeout in seconds |
| `toolcall_reason` | string | no |  | Why you are calling this tool and what you expect. |
| `workdir` | string | no | current directory | Working directory |

### `list_dir` {#list_dir}

List directory contents. Returns entry names sorted alphabetically, directories first with a trailing /.

**Permission:** `fs_read`

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `path` | string | yes | Absolute path to the directory |

### `read` {#read}

Read numbered lines (1-based). For large files, locate the relevant section by search or structure first. Read a useful window and follow truncation offsets.
- In compact mode a large or zero limit may return an index at line 1 or a shorter excerpt. Use a smaller limit for source lines.
- Reuse visible content. Reread if the file changed, output was incomplete or the content left context. Avoid existence probes.

**Permission:** `fs_read`

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `limit` | integer | yes | Maximum lines from offset. Use 0 for the remaining lines. Compact output limits apply. |
| `offset` | integer | no | Line number to start from (1-indexed, default 1). Negative counts from the end: -20 starts at the 20th line from the end. |
| `path` | string | yes | File path (absolute, relative, or ~/) |

### `write` {#write}

Write content to a file, replacing existing content.

**Permission:** `fs_write`

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `append` | boolean | no | Add content to the end of the file instead of replacing it |
| `content` | string | yes | The complete file content to write |
| `path` | string | yes | Absolute path to the file |

### `edit` {#edit}

Replace an exact string match in a file.

**Permission:** `fs_write`

| Parameter | Type | Required | Default | Description |
|-----------|------|----------|---------|-------------|
| `new_string` | string | yes |  | Replacement string |
| `old_string` | string | yes |  | Exact string to find (must match uniquely unless replace_all is true) |
| `path` | string | yes |  | Absolute path to the file |
| `replace_all` | boolean | no | false | Replace all occurrences |

### `multiedit` {#multiedit}

Make multiple find-and-replace edits to a single file atomically.
Prefer this over edit when making multiple changes to the same file.

**Permission:** `fs_write`

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `edits` | array | yes | Array of edit operations to apply sequentially |
| `path` | string | yes | Absolute path to the file |

### `edit_lines` {#edit_lines}

Edit lines by number. Replaces lines from `start` to `end` (inclusive) with `new_string`. Use empty `new_string` to delete a range. `expect` is the current text of line `start`: line numbers from before your last edit of the file are stale, and a mismatch refuses the edit. Do not use with the batch tool.

**Permission:** `fs_write`

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `end` | integer | yes | Last line, inclusive |
| `expect` | string | yes | Current text of line `start`, indentation optional |
| `new_string` | string | yes | Replacement text |
| `path` | string | yes | Absolute path to the file |
| `start` | integer | yes | First line (1-indexed) |

### `insert_lines` <span class="badge badge-optin">opt-in</span> {#insert_lines}

Insert `new_string` after line `line`, or at the top with 0. Only include new lines, never lines already in the file. Do not use with the batch tool.

**Permission:** `fs_write`

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `line` | integer | yes | Line number to insert after (1-indexed). Use 0 to insert at the top. |
| `new_string` | string | yes | Text to insert |
| `path` | string | yes | Absolute path to the file |

### `glob` {#glob}

Find files by glob pattern.

**Permission:** `fs_read`

| Parameter | Type | Required | Default | Description |
|-----------|------|----------|---------|-------------|
| `path` | string | no | cwd | Directory to search in |
| `pattern` | string | yes |  | Glob pattern (e.g. **/*.rs, src/**/*.ts) |

### `grep` {#grep}

Search file contents with Rust regex. Respects .gitignore and groups matches by file in modification order.
- Run independent searches in parallel. Omit surrounding quotes and escape literal ()[]{} once (e.g. `\[`).
- `\n`, `(?s)` or `(?m)` enables multiline matching.

**Permission:** `fs_read`

| Parameter | Type | Required | Default | Description |
|-----------|------|----------|---------|-------------|
| `context_after` | integer | no |  | Context lines after match |
| `context_before` | integer | no |  | Context lines before match |
| `count` | boolean | no |  | Return how many lines match in each file instead of the lines |
| `exclude_lines` | string | no |  | Regex; skip matching lines that also match it (e.g. ^\s*//) |
| `glob` | string | no |  | File glob filter (e.g. *.c, or !**/tests/** to leave files out) |
| `limit` | integer | no |  | Max match groups to return |
| `path` | string | no | cwd | Directory to search in |
| `pattern` | string | yes |  | Regex pattern |

### `index` {#index}

Show a source file's imports, types, and function signatures with line numbers, or list the entries in a directory.

**Permission:** `fs_read`

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `path` | string | yes | File or directory path |

### `view_image` {#view_image}

View an image file (png, jpeg, gif, webp) so you can actually see it; it is returned as vision input alongside the tool result. Use instead of `read` for images.

**Permission:** `fs_read`

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `path` | string | yes | Path to the image file |

## Execution & Control

### `batch` {#batch}

Run up to 25 independent calls concurrently when you need all results. Order is unspecified and failures do not stop other calls. Never nest batches or batch dependent operations, edits to the same file or calls requiring result processing.

**Permission:** undeclared

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `tool_calls` | array | yes | Array of tool calls to execute in parallel |

### `code_execution` {#code_execution}

Execute JavaScript in an embedded QuickJS sandbox for dependent calls, filtering or summarizing results. Call a single simple tool directly.
Use only for tool orchestration, never as a scratchpad or for heavy analysis. No Node.js runtime or npm. Each run starts fresh.
Await tools with one options object. Only printed or returned output is capped here. Use `console.log`, `print`, `return` or a final expression.
`await gather(a, b)` runs calls concurrently and preserves order and sibling results. Each failed slot contains `[ERROR] ...`.
REQUIRED: pass regexes via `vars` (default `{}`) or `/regex/` literals (flags: `i`, `m`, `s`), and pass shell commands with quotes/variables, multiline text, and strings with `${...}` or backticks via `vars`. In JSON use `\\` for a backslash; JS strings strip `\(` and turn `\b` into U+0008 (even with String.raw).
Globals include `path`, `env` / `process.env` (safe subset), `process.cwd()` and `sleep(ms)`.

**Permission:** undeclared

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `code` | string | yes | JavaScript with top-level await. |
| `timeout` | integer | no | Script execution budget in seconds, excluding time awaiting tools. Omit for the configured budget. |
| `vars` | object | no | JSON object exposed as `vars`. REQUIRED for regex escapes/metacharacters (unless using a `/regex/` literal), quoted shell commands, and `${...}` or multiline text. Do not inline `\b` or `\(` in JS strings. |

### `library_help` {#library_help}

Retrieve the JavaScript function signature, parameter types, and documentation for an external library function before calling it in code_execution.

**Permission:** undeclared

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `function_name` | string | yes | The function name to inspect (e.g. "create_issue"). |
| `library_name` | string | yes | The external library name (e.g. "github"). |

### `question` {#question}

Use this tool when you need to ask the user questions during execution. This allows you to:
- Gather user preferences or requirements
- Clarify ambiguous instructions
- Get decisions on implementation choices as you work
- Offer choices to the user about what direction to take

**Permission:** none

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `questions` | array | yes | List of questions to ask the user |

### `scope_open` {#scope_open}

Group local work in this session, such as a multi-file investigation, a build/test loop or a temporary server.
- No nesting or launching subagents. Background shell commands are allowed.
- Closing or advancing stops those commands and drops intermediate calls, results and unread output. User inputs, attachments and parent interventions survive in order alongside your outcome.

**Permission:** none

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `goal` | string | yes | Subtask goal |

### `scope_close` {#scope_close}

Close the active scope. Call alone after the other tools finish. Background commands in this scope stop automatically.
Include findings, verification, changed paths and side effects in `outcome`. Give exact paths, line ranges and symbols needed for later work.

**Permission:** none

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `outcome` | string | yes | Summary for the outer task |

### `scope_next` {#scope_next}

Close the active scope and start a sibling with `goal`. Call alone after the other tools finish. Background commands in this scope stop automatically.
Include findings, verification, changed paths and side effects in `outcome`. Give exact paths, line ranges and symbols needed for later work.

**Permission:** none

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `goal` | string | yes | Next subtask goal |
| `outcome` | string | yes | Summary of the closing scope |

## Agent & Knowledge

### `infer` {#infer}

Run one tool-free request on the current model with only the supplied task and context. Use for semantic filtering, classification or extraction. Each call costs tokens. One outer call can run up to 16 requests in 180 seconds, sharing 131072 input and 16384 output tokens.

**Permission:** `agent`

| Parameter | Type | Required | Default | Description |
|-----------|------|----------|---------|-------------|
| `context` | string | no |  | Text to analyze. The full request can use up to 32768 estimated input tokens. |
| `max_output_tokens` | integer | no | 2048 | Output limit including reasoning. |
| `output_schema` | object | no |  | JSON Schema for a validated object. Returns JSON text, or an object in code_execution. |
| `task` | string | yes |  | Self-contained instructions. |
| `thinking` | any | no |  | off\|adaptive\|minimal\|low\|medium\|high\|xhigh\|max or integer budget. Defaults to one supported level below the caller. Capped by the caller's explicit setting. |
| `timeout` | integer | no | 60 | Seconds including queue time, up to 180. |

### `task` {#task}

Delegate a self-contained task to a fresh subagent. `research` (default) is read-only. `general` can implement changes within delegated permissions.
- Supply context and request concise file:line findings. Summarize the private result for the user.
- Subagents are run-to-completion. A turn without tool calls ends the task. Never ask them to wait.
- `after` queues a task until all prerequisites succeed and supplies their outputs. Any failure cancels it before it runs.
- A background receipt means the result will arrive automatically. Continue independent work or end your turn. Do not poll or sleep. A foreground call returns the final result directly.

**Permission:** undeclared

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `after` | array | no | Prerequisite codenames, including tasks launched in the same turn. A failed or stopped prerequisite prevents execution. |
| `description` | string | yes | Task title (3-5 words) |
| `name` | string | yes | Unique active codename, 3-8 letters (e.g. Forge or Nyx). Avoid role labels. |
| `output_schema` | object | no | JSON Schema for the final result, returned as a validated JSON string. |
| `prompt` | string | yes | Instructions and context |
| `subagent_type` | string | no | "research" (default) or "general" |
| `thinking` | any | no | off\|adaptive\|minimal\|low\|medium\|high\|xhigh\|max or integer budget. Inherits and never exceeds parent. |

### `task_stop` {#task_stop}

Stop a background task by codename.

**Permission:** undeclared

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `id` | string | yes | Task codename from 'Subagent &lt;name&gt;' or the &lt;id&gt; of the '(task &lt;id&gt;)' tag shown when the task moved to the background |

### `task_message` {#task_message}

Message a running subagent by id from the parent, or report to the parent from a background subagent.

**Permission:** undeclared

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `id` | string | yes | Parent only. Subagent codename or background task id. A group id reaches all its subagents. |
| `interrupt` | boolean | no | Parent only. Cancel the current step for immediate delivery. |
| `message` | string | yes | Instruction or report |

### `todo_write` {#todo_write}

Create or update a structured todo list to track tasks.

**Permission:** none

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `todos` | array | yes | The updated todo list |

### `memory` {#memory}

Persistent, project-scoped scratchpad for learnings, patterns, decisions, and gotchas across sessions.

**Permission:** undeclared

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `command` | string | yes | - `list`: tag-grouped index, no bodies; optional `tags`.<br>- `read`: one body by `path`, or collated bodies by `tags`.<br>- `write`: create `path` with `content`, or replace its whole body and discard what was there. Optional `tags`.<br>- `append`: add `content` to the end of `path`, creating it with `tags` when missing. Refused when the note would pass the read cap, condense it with `write`.<br>- `delete`: `path`. |
| `content` | string | no | Body for write or append. For `write` this is the whole note and everything not in it is discarded. Tags go in `tags`. Never include frontmatter. |
| `path` | string | no | Relative path, e.g. 'architecture.md'. |
| `tags` | array | no | snake_case tags. Filter for list/read; assigned on write, or on append when the memory is new (defaults to the filename stem). |

### `skill` {#skill}

Load a skill that provides instructions and workflows for specific tasks.

**Permission:** `fs_read`

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `name` | string | yes | Name of the skill to load |

## Web

### `webfetch` {#webfetch}

Fetch a URL and return its contents.

**Permission:** `net`

| Parameter | Type | Required | Default | Description |
|-----------|------|----------|---------|-------------|
| `format` | string | no |  | Output format: markdown (default), text, or html |
| `timeout` | integer | no | 30, max 120 | Timeout in seconds |
| `url` | string | yes |  | URL to fetch (http:// or https://) |

### `websearch` {#websearch}

Search the web for real-time information using Exa AI.

**Permission:** `net`

| Parameter | Type | Required | Default | Description |
|-----------|------|----------|---------|-------------|
| `num_results` | integer | no | 8 | Number of results to return |
| `query` | string | yes |  | Search query |