-- task_stop lives next to the /tasks picker: both act on tasks the user can
-- see in the task tab, and the host's maki.task.stop does the work.

local DESCRIPTION = "Stop a background task by codename."
local ID_DESCRIPTION =
  "Task codename from 'Subagent <name>' or the <id> of the '(task <id>)' tag shown when the task moved to the background"
-- What the model reads when the final reply is not in yet.
local STOP_REQUESTED_REPLY = "Stop requested. Its output arrives later and will not wake you, so do not wait for it."
-- A subagent inside a batch has no final reply of its own. The batch sends
-- what it did, named by the subagent's own id.
local NESTED_STOPPED_REPLY = "Stopped. What it did so far arrives later as the result of task %s."
local STOPPED_OUTPUT_PREFIX_FMT = "Stopped %s."
local STOPPED_OUTPUT_FMT = "Stopped %s.\n\n%s"

local function header_buf(name)
  local buf = maki.ui.buf()
  buf:line({ { name } })
  return buf
end

local function stopped_label(stopped, id)
  if stopped.name and stopped.name ~= "" and stopped.name ~= id then
    return string.format("%s (%s)", stopped.name, id)
  end
  return (stopped.name and stopped.name ~= "") and stopped.name or id
end

local function stopped_output_reply(stopped, id)
  local label = stopped_label(stopped, id)
  if stopped.output == "" then
    return string.format(STOPPED_OUTPUT_PREFIX_FMT, label)
  end
  return string.format(STOPPED_OUTPUT_FMT, label, stopped.output)
end

-- The model stops a task by id, but the user knows it by name, so the row
-- shows the name. A handler's header is not saved with the session, so the
-- name also goes in the state for a restore to show. A refused stop keeps
-- the id.
local function reply(stopped, id)
  local output = stopped.output and stopped_output_reply(stopped, id)
    or (stopped.parent and NESTED_STOPPED_REPLY:format(id))
    or STOP_REQUESTED_REPLY
  return {
    llm_output = output,
    header = header_buf(stopped.name),
    state = { name = stopped.name },
  }
end

maki.api.register_tool({
  name = "task_stop",
  description = DESCRIPTION,
  kind = "execute",
  audiences = { "main" },
  needs_background = true,
  schema = {
    type = "object",
    required = { "id" },
    properties = {
      { name = "id", type = "string", description = ID_DESCRIPTION },
    },
  },
  header = function(input)
    return input.id
  end,
  -- A restore hook that returns nothing would also drop the restored header.
  restore = function(_, _, _, ctx)
    local state = ctx:state()
    return state and state.name and { header = header_buf(state.name) } or {}
  end,
  handler = function(input, ctx)
    local stopped, err = maki.task.stop(ctx, input.id)
    if not stopped then
      return { llm_output = err, is_error = true }
    end
    return reply(stopped, input.id)
  end,
})
