local ToolView = require("maki.tool_view")

local BODY_VIEW = { max_lines = 4, keep = "head" }

maki.api.register_prompt_hint({
  slot = "tool_usage",
  content = table.concat({
    "- Open a work scope (**scope_open** / **scope_close** / **scope_next**) whenever a sequential local subtask will span multiple turns or produce substantial intermediate output (multi-file investigation, large diffs or logs, build/test/lint verification loops, debugging, temporary servers) and subsequent work will not need the raw file contents or full output (`code_execution` only compacts one turn, whereas **scope_open** folds multi-turn history out). If you are about to edit or inspect the same files next, keep reading and editing inside the same scope instead of closing early. Reserve **task** strictly for independent parallel work.",
    "- Call **scope_open** in parallel with your first tool calls in the same turn (no extra round-trip). If a routine check unexpectedly returns large output or expands into multi-step investigation or verification, call **scope_open** mid-task and continue from what you already know without redoing completed checks.",
  }, "\n"),
})

maki.api.register_prompt_hint({
  slot = "efficient_tools",
  content = "scope_open",
})

local OPEN_DESCRIPTION =
  [[Open an inline work scope whenever a local subtask will span multiple turns or generate substantial intermediate output (multi-file investigation, large diffs or logs, build/test/lint loops, debugging, temporary local servers), while subsequent work will not need the raw file contents or full outputs—only its conclusion, verification result, and side effects.

While a scope is open:
- You may call scope_open in the same turn alongside your first tool calls (no extra round-trip needed).
- If a check unexpectedly produces large output or turns into multi-step investigation, open a scope mid-task and continue forward without repeating checks already done before scope_open.
- If the next step will edit or closely inspect the same files you are reading, keep those edits inside this scope rather than closing early after read-only exploration.
- You keep working in the same session across multiple turns until you call scope_close or scope_next.
- Nesting scopes is NOT allowed and launching subagents (task) is NOT allowed.
- Background bash/powershell commands (background: true) ARE allowed inside a scope, e.g. for a temporary dev server or watcher, and will be automatically stopped when the scope closes or advances.
- Closing or advancing hides intermediate tool calls, their results and uncollected background output. The outer task receives `outcome` and the original user inputs, attachments and parent interventions in order.]]

local CLOSE_DESCRIPTION = [[Close the active inline work scope and return a concise `outcome` to the outer task.

Rules:
- Must be called alone in its own turn after all inner tool calls are finished.
- Any background bash/powershell commands started inside this scope will be automatically stopped, and their unread/late output will NOT enter the outer context.
- Include the conclusion, verification results, all modified file paths or side effects, and exact file paths, line ranges, and symbol names for anything the outer task will still edit or reference. User inputs and parent interventions are preserved automatically.]]

local NEXT_DESCRIPTION =
  [[Close the active inline work scope with `outcome` and immediately open a sibling scope with `goal`.

Rules:
- Must be called alone in its own turn after all inner tool calls are finished.
- Any background bash/powershell commands started inside the closing scope will be automatically stopped before starting the next scope.
- `outcome` must capture all findings, modified file paths, and exact file paths, line ranges, and symbol names needed by the next scope. User inputs and parent interventions are preserved automatically.]]

local function outcome_buf(text)
  return ToolView.restore(text or "", BODY_VIEW)
end

local function close_reply(prefix, outcome, stopped)
  local msg = prefix
  if stopped > 0 then
    msg = string.format("%s Auto-stopped %d scope background task(s).", prefix, stopped)
  end
  return {
    llm_output = msg,
    body = outcome_buf(outcome),
    state = { outcome = outcome, stopped_bg = stopped },
  }
end

maki.api.register_tool({
  name = "scope_open",
  description = OPEN_DESCRIPTION,
  kind = "inspect",
  audiences = { "main", "research_sub", "general_sub" },
  permission = {},
  schema = {
    type = "object",
    required = { "goal" },
    additionalProperties = false,
    properties = {
      goal = {
        type = "string",
        description = "Short description of the subtask this scope covers",
      },
    },
  },
  header = function(input)
    return input.goal or "work scope"
  end,
  handler = function(input)
    local goal = (input.goal or ""):match("^%s*(.-)%s*$")
    if goal == "" then
      return { llm_output = "goal must be non-empty", is_error = true }
    end
    return {
      llm_output = string.format(
        "Opened work scope: %s. Any background bash/powershell started here will be stopped automatically when this scope closes. User inputs and parent interventions return alongside your `outcome`.",
        goal
      ),
      state = { goal = goal },
    }
  end,
})

maki.api.register_tool({
  name = "scope_close",
  description = CLOSE_DESCRIPTION,
  kind = "inspect",
  audiences = { "main", "research_sub", "general_sub" },
  permission = {},
  schema = {
    type = "object",
    required = { "outcome" },
    additionalProperties = false,
    properties = {
      outcome = {
        type = "string",
        description = "Concise final result, findings, and all modified file paths/side effects to return to the outer task",
      },
    },
  },
  header = function(input)
    return input.outcome or "close scope"
  end,
  restore = function(input, _, _, ctx)
    local st = ctx:state()
    local outcome = (st and st.outcome) or input.outcome or ""
    return outcome ~= "" and { body = outcome_buf(outcome) } or {}
  end,
  handler = function(input, ctx)
    local outcome = (input.outcome or ""):match("^%s*(.-)%s*$")
    if outcome == "" then
      return { llm_output = "outcome must be non-empty", is_error = true }
    end
    local stopped = maki.agent.close_scope_tasks(ctx)
    return close_reply("Closed work scope.", outcome, stopped)
  end,
})

maki.api.register_tool({
  name = "scope_next",
  description = NEXT_DESCRIPTION,
  kind = "inspect",
  audiences = { "main", "research_sub", "general_sub" },
  permission = {},
  schema = {
    type = "object",
    required = { "outcome", "goal" },
    additionalProperties = false,
    properties = {
      outcome = {
        type = "string",
        description = "Concise final result, findings, and all modified file paths/side effects from the closing scope",
      },
      goal = {
        type = "string",
        description = "Short description of the next sibling subtask scope",
      },
    },
  },
  header = function(input)
    return input.goal or "next scope"
  end,
  restore = function(input, _, _, ctx)
    local st = ctx:state()
    local outcome = (st and st.outcome) or input.outcome or ""
    return outcome ~= "" and { body = outcome_buf(outcome) } or {}
  end,
  handler = function(input, ctx)
    local outcome = (input.outcome or ""):match("^%s*(.-)%s*$")
    local goal = (input.goal or ""):match("^%s*(.-)%s*$")
    if outcome == "" then
      return { llm_output = "outcome must be non-empty", is_error = true }
    end
    if goal == "" then
      return { llm_output = "goal must be non-empty", is_error = true }
    end
    local stopped = maki.agent.close_scope_tasks(ctx)
    return close_reply(string.format("Closed previous work scope and opened next scope: %s.", goal), outcome, stopped)
  end,
})
