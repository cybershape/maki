local ToolView = require("@maki/tool_view")

local BODY_VIEW = { max_lines = 4, keep = "head" }

maki.api.register_prompt_hint({
  slot = "tool_usage",
  content = [[- Use **scope_open** for multi-turn local work or large outputs when only the outcome matters later (e.g. implementing a plan, ADB/browser screenshot verification, debugging loops, or large diffs/logs). Skip it for 1–2 turn tasks (like a single commit or `code_execution` call) or when only waiting on a background task that must keep running. Open alongside the first calls or mid-task without repeating checks. Keep reading, editing and verifying the same files inside one scope rather than closing early after reads. Advance with **scope_next** when switching phases or drifting to a new task, and consider **scope_close** before pausing with **question** for user decisions.]],
})

maki.api.register_prompt_hint({
  slot = "efficient_tools",
  content = "scope_open",
})

local OPEN_DESCRIPTION =
  [[Group multi-turn local work in this session, such as implementing a plan, ADB/browser screenshot verification, a build/test/debug loop, large diff/log review or a temporary server.
- Skip for 1–2 turn tasks or a background task that must keep running after this scope.
- Keep related reads, edits and verification of the same files in one scope. Advance with scope_next when switching phases or drifting to a new task.
- No nesting or launching subagents. Background shell commands are allowed.
- Closing or advancing stops those commands and drops intermediate calls, results and unread output. User inputs, attachments and parent interventions survive in order alongside your outcome.]]

local FINISH_RULES =
  [[Call alone after the other tools finish. Wait for background tests/builds to finish before closing; only leave disposable servers/watchers to auto-stop.
Include findings, verification, changed paths and side effects in `outcome`. Give exact paths, line ranges and symbols needed for later work.]]
local CLOSE_DESCRIPTION = "Close the active scope. Call only when a scope is currently open (not yet closed or compacted). "
  .. FINISH_RULES
local NEXT_DESCRIPTION = "Close the active scope and start a sibling with `goal`. Call only when a scope is currently open (not yet closed or compacted). "
  .. FINISH_RULES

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
        description = "Subtask goal",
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
        description = "Summary for the outer task",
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
        description = "Summary of the closing scope",
      },
      goal = {
        type = "string",
        description = "Next subtask goal",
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
