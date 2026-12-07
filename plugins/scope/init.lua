local ToolView = require("maki.tool_view")

local BODY_VIEW = { max_lines = 4, keep = "head" }

maki.api.register_prompt_hint({
  slot = "tool_usage",
  content = "- Open a work scope (**scope_open** / **scope_close** / **scope_next**) whenever a sequential local subtask will produce substantial intermediate output (e.g. exploratory reads, build/test loops, debugging, temporary dev servers) and the outer task only needs its conclusion, verification result, and side effects; reserve **task** strictly for independent parallel work.",
})

local OPEN_DESCRIPTION =
  [[Open an inline work scope whenever a local subtask will generate substantial intermediate output (e.g. exploratory reads, build/test loops, debugging, temporary local servers), while subsequent work only needs its conclusion, verification result, and side effects.

While a scope is open:
- You keep working in the same session across multiple turns until you call scope_close or scope_next.
- Nesting scopes is NOT allowed and launching subagents (task) is NOT allowed.
- Background bash/powershell commands (background: true) ARE allowed inside a scope, e.g. for a temporary dev server or watcher, and will be automatically stopped when the scope closes or advances.
- When you close or advance the scope, all intermediate tool calls, outputs, and uncollected background output inside it are folded out of your model context; ONLY the text you pass as `outcome` returns to the outer task.]]

local CLOSE_DESCRIPTION = [[Close the active inline work scope and return a concise `outcome` to the outer task.

Rules:
- Must be called alone in its own turn after all inner tool calls are finished.
- Any background bash/powershell commands started inside this scope will be automatically stopped, and their unread/late output will NOT enter the outer context.
- Put EVERYTHING the outer task needs into `outcome`: conclusion, key findings, verification results, and ALL modified file paths or side effects.]]

local NEXT_DESCRIPTION =
  [[Close the active inline work scope with `outcome` and immediately open a sibling scope with `goal`.

Rules:
- Must be called alone in its own turn after all inner tool calls are finished.
- Any background bash/powershell commands started inside the closing scope will be automatically stopped before starting the next scope.
- `outcome` must capture all findings and modified file paths from the closing scope.]]

local function outcome_buf(text, opts)
  local view = ToolView.new(maki.ui.buf(), opts or BODY_VIEW)
  view:set_lines(ToolView.plain_lines(text or ""))
  return view.buf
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
        "Opened work scope: %s. Any background bash/powershell started here will be stopped automatically when this scope closes; only your `outcome` returns to the outer context.",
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
