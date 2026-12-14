+++
title = "Tools"
weight = 4
[extra]
group = "Reference"
+++

# Tools

Maki ships with 28 built-in tools in this reference (27 on by default, 1 opt-in via plugin options). Tools marked **opt-in** are off until you enable them under `plugins` in [Configuration](/docs/configuration/).

**Permission** is the [plugin permission](/docs/lua-api/#plugin-permissions) a tool declares. A plugin must hold it to [hook](/docs/hooks/#rules) the tool or to give the tool to a `maki.agent` session. A tool marked none reaches nothing past the conversation. A tool marked undeclared may reach anything, so it costs every permission except `agent` and `input`.

## File Operations

### `bash` {#bash}

Execute a bash command.
Commands run in the session's working directory (see Environment) by default.

**Permission:** `run`

| Parameter | Type | Required | Default | Description |
|-----------|------|----------|---------|-------------|
| `background` | boolean | no |  | Set true to run in the background. Omit timeout for the configured default. The result arrives as a message. Prefer for slow commands whose result your next step doesn't need. |
| `command` | string | yes |  | The bash command to execute |
| `timeout` | integer | no | 120 | Seconds before timeout. 0 expires immediately. Omit for the configured timeout. |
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
| `workdir` | string | no | current directory | Working directory |

### `list_dir` {#list_dir}

List directory contents. Returns entry names sorted alphabetically, directories first with a trailing /.

**Permission:** `fs_read`

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `path` | string | yes | Absolute path to the directory |

### `read` {#read}

Read a file. Returns contents with line numbers (1-indexed).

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

Search file contents using regex.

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

Executes multiple independent tool calls concurrently to reduce round-trips.

**Permission:** undeclared

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `tool_calls` | array | yes | Array of tool calls to execute in parallel |

### `code_execution` {#code_execution}

Execute JavaScript in an embedded QuickJS sandbox — NOT a full Node.js runtime.

**Permission:** undeclared

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `code` | string | yes | JavaScript code with top-level await. Tools return strings, take an options object, and MUST be awaited: `const result = await read({ path: '/file', offset: 1, limit: 100 })`. |
| `timeout` | integer | no | Script execution budget in seconds, excluding time awaiting tools. Omit for the configured budget. |
| `vars` | object | no | Optional JSON object bound as global `vars` before `code` runs. REQUIRED for regexes with escapes/delimiters, shell commands with quotes, multiline/template strings with `${...}` or backticks, and `browse.execute` scripts (e.g. `vars.pat`, `vars.cmd`, `vars.old`, `vars.script`). |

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

Open an inline work scope whenever a local subtask will span multiple turns or generate substantial intermediate output (multi-file investigation, large diffs or logs, build/test/lint loops, debugging, temporary local servers), while subsequent work will not need the raw file contents or full outputs—only its conclusion, verification result, and side effects.

**Permission:** none

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `goal` | string | yes | Short description of the subtask this scope covers |

### `scope_close` {#scope_close}

Close the active inline work scope and return a concise `outcome` to the outer task.

**Permission:** none

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `outcome` | string | yes | Concise final result, findings, and all modified file paths/side effects to return to the outer task |

### `scope_next` {#scope_next}

Close the active inline work scope with `outcome` and immediately open a sibling scope with `goal`.

**Permission:** none

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `goal` | string | yes | Short description of the next sibling subtask scope |
| `outcome` | string | yes | Concise final result, findings, and all modified file paths/side effects from the closing scope |

## Agent & Knowledge

### `task` {#task}

Launch an autonomous subagent to perform tasks independently. Best combined with batch.

**Permission:** undeclared

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `after` | array | no | Task codenames that must finish successfully before this subagent starts (can name tasks launched in the same turn or batch). Their final outputs are prepended to this task's prompt; if any fails or is stopped, this task fails without running. |
| `description` | string | yes | Short (3-5 words) description of the task |
| `name` | string | yes | Cool, task-inspired codename (3-8 letters, e.g. Forge, Atlas, Nyx, Hawk) from myth, sci-fi, nature, or tools, not a role label. Unique among running tasks. |
| `output_schema` | object | no | JSON Schema (object) the subagent's final result must match. When set, the result is returned as a validated JSON string. |
| `prompt` | string | yes | Detailed task prompt for the agent |
| `subagent_type` | string | no | Subagent type: "research" (read-only, default) or "general" (can modify files) |
| `thinking` | any | no | Thinking: off\|adaptive\|minimal\|low\|medium\|high\|xhigh\|max\|int budget. Omit to inherit parent; capped at parent. |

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
| `id` | string | yes | Parent only: task codename from 'Subagent &lt;name&gt;' or the &lt;id&gt; of the '(task &lt;id&gt;)' tag shown when the task moved to the background. A batch's id reaches every subagent in it |
| `interrupt` | boolean | no | Parent only: cut the current step short |
| `message` | string | yes | What the subagent should know or do, or what the parent must know |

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
| `command` | string | yes | - `list`: tag-grouped index, no bodies; optional `tags`.<br>- `read`: one body by `path`, or collated bodies by `tags`.<br>- `write`: create/overwrite `path` with `content`; optional `tags`.<br>- `append`: add `content` to the end of `path`, creating it with `tags` when missing. Refused when the note would pass the read cap, condense it with `write`.<br>- `delete`: `path`. |
| `content` | string | no | Body for write or append. Tags go in `tags`. Never include frontmatter. |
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