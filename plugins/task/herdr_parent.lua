local Herdr = {}

local function failure(message)
  return { llm_output = "herdr-core: " .. tostring(message), is_error = true }
end

local function result(doc, call_id)
  local value = doc and doc.value
  if type(value) ~= "table" or value.call_id ~= call_id or type(value.llm_output) ~= "string" then
    return failure("invalid result for task " .. call_id)
  end
  local status = value["end"]
  if status == "finished" then
    return { llm_output = value.llm_output, format = "markdown" }
  end
  if status == "failed" or status == "cancelled" then
    return { llm_output = value.llm_output, is_error = true }
  end
  return failure("invalid result status for task " .. call_id)
end

function Herdr.run(sess, prepared, input, ctx, run_builtin)
  local core = maki.herdr
  if not core then
    return failure("this backend requires the bundled task plugin")
  end
  local session_id = ctx:session_id()
  if not session_id then
    return failure("missing parent session id")
  end
  local call_id = sess:id()
  local base = core.key(session_id, call_id)
  local delegation, delegation_err = maki.agent.delegation(ctx, prepared.options)
  if not delegation then
    return failure(delegation_err)
  end
  if delegation.shared_budget then
    return run_builtin(sess, prepared, ctx)
  end
  local cwd = maki.uv.cwd()
  if not cwd then
    return failure("cannot resolve the parent working directory")
  end
  local request = {
    cwd = cwd,
    session_id = session_id,
    call_id = call_id,
    model_spec = prepared.options.model_spec,
    delegation = delegation,
    background = ctx:backgrounded(),
    prompt = prepared.message,
    input = {
      name = prepared.options.name,
      description = prepared.options.description,
      subagent_type = input.subagent_type or "research",
      output_schema = input.output_schema,
    },
  }
  local version, write_err = core.publish_request(base, request)
  if not version then
    return failure(write_err)
  end
  local doc, run_err = core.run(sess, base, cwd, prepared.message)
  if not doc then
    return failure(run_err)
  end
  return result(doc, call_id)
end

return Herdr
