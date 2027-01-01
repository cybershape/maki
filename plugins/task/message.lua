-- task_message is one name with two directions, picked by who calls it:
-- the parent steers a background subagent by id, a subagent reports to its
-- parent. Keeping the name leaves room for subagent-to-subagent messages.

local PARENT_DESCRIPTION =
  [[Send a new fact or instruction to a background subagent by id. It reads the message after its current step. Use interrupt only for urgent changes, as it cancels running tools.]]
local SUB_DESCRIPTION =
  [[Report a finding, blocker or risk that changes the parent's plan. Skip routine progress. You are run-to-completion. Continue independent work and NEVER sleep or poll for a reply. If blocked, finish with your results and blocker.]]
local ID_DESCRIPTION = "Parent only. Subagent codename or background task id. A group id reaches all its subagents."
local MESSAGE_DESCRIPTION = "Instruction or report"
local INTERRUPT_DESCRIPTION = "Parent only. Cancel the current step for immediate delivery."
local REASON_DESCRIPTION = "Purpose in one short sentence."
local QUEUED = "Message queued for %s."
local INTERRUPTED = "Interrupted %s with the message."
local NO_SESSION_ERR = "no parent session to report to"
local REPORT_HEAD = "[Report from %s]"
local DISPLAY = "%s reported: %s"
local REPORT_QUEUED = "Report queued for the parent agent."
local REPORT_REQUIRES_BACKGROUND = "The parent is waiting for your final result. Put the report in your final answer."
local PARENT_RECIPIENT = "parent"
local SEND_ARROW = "→ "
local HEADER_MESSAGE = "%s%s: %s"
local HEADER_REASON = "%s%s · %s"

-- The recipient stays visible even when a toolcall_reason takes the message
-- text's place, matching the compact rows' `reason · detail` shape.
local function header_line(recipient, input)
  local reason = input.toolcall_reason
  if reason and reason:find("%S") then
    return HEADER_REASON:format(SEND_ARROW, recipient, reason)
  end
  return HEADER_MESSAGE:format(SEND_ARROW, recipient, input.message)
end

local function header_buf(recipient, input)
  local buf = maki.ui.buf()
  buf:line({ { header_line(recipient, input) } })
  return buf
end

-- The handler's header is not saved with the session, so the resolved
-- recipient also goes in the state for a restore to show.
local function sent_reply(text, recipient, input)
  return {
    llm_output = text,
    header = header_buf(recipient, input),
    state = { name = recipient },
  }
end

local function to_parent(input, ctx)
  local session = ctx:session_id()
  if not session then
    return { llm_output = NO_SESSION_ERR, is_error = true }
  end
  if not ctx:task_backgrounded() then
    return { llm_output = REPORT_REQUIRES_BACKGROUND, is_error = true }
  end
  local task = ctx:task_name() or ctx:task_id()
  local text = REPORT_HEAD:format(task) .. "\n" .. input.message
  local ok, err = maki.session.notify(text, {
    session = session,
    display = DISPLAY:format(task, input.message),
    wake = true,
  })
  if not ok then
    return { llm_output = err, is_error = true }
  end
  return sent_reply(REPORT_QUEUED, PARENT_RECIPIENT, input)
end

local function to_subagent(input, ctx)
  if not input.id or not input.id:find("%S") then
    return { llm_output = "Provide the task codename or call id from its receipt.", is_error = true }
  end
  local interrupt = input.interrupt == true
  local sent, err = maki.task.send(ctx, input.id, input.message, { interrupt = interrupt })
  if not sent then
    return { llm_output = err, is_error = true }
  end
  -- A target that already finished comes back with both slots filled: the
  -- message was only late, so the note is a plain result, not a failure.
  if err then
    return sent_reply(err, sent.name or input.id, input)
  end
  return sent_reply((interrupt and INTERRUPTED or QUEUED):format(sent.name), sent.name, input)
end

maki.api.register_tool({
  name = "task_message",
  description = "Message a running subagent by id from the parent, or report to the parent from a background subagent.",
  audiences = { "main", "research_sub", "general_sub" },
  describe = function(dctx)
    return dctx.audience == "main" and PARENT_DESCRIPTION or SUB_DESCRIPTION
  end,
  schema = {
    type = "object",
    required = { "message" },
    additionalProperties = false,
    properties = {
      { name = "id", type = "string", description = ID_DESCRIPTION, needs_background = "required" },
      { name = "message", type = "string", description = MESSAGE_DESCRIPTION },
      {
        name = "interrupt",
        type = "boolean",
        description = INTERRUPT_DESCRIPTION,
        needs_background = true,
      },
      -- Declared here so the host does not lift it into the header on its
      -- own: the recipient must stay visible even with a reason.
      { name = "toolcall_reason", type = "string", description = REASON_DESCRIPTION },
    },
  },
  header = function(input)
    return header_line(input.id or PARENT_RECIPIENT, input)
  end,
  restore = function(input, _, _, ctx)
    local state = ctx:state()
    if state and state.name then
      return { header = header_buf(state.name, input) }
    end
    return {}
  end,
  handler = function(input, ctx)
    if ctx:audience() == "main" then
      return to_subagent(input, ctx)
    end
    return to_parent(input, ctx)
  end,
})

maki.api.register_prompt_hint({
  prompt = { "research", "general" },
  tools = { "task_message" },
  slot = "tool_usage",
  content = "- Use **task_message** for important mid-task reports. Continue independent work after reporting.",
})

maki.api.register_prompt_hint({
  prompt = "system",
  tools = { "task_message" },
  slot = "tool_usage",
  content = "- `[Report from <codename>]` is a progress update. Act if needed, skip acknowledgements and continue independent work. When none remains, end your turn for automatic delivery. Do not poll or sleep.",
})
