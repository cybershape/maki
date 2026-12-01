-- What the task tool runs, from input checks to the prompt loop. A background
-- task is the same call moved off its turn, so it shares all of it.
--
-- Structured-output story: the subagent gets a session-local structured_output
-- tool whose handler validates the result and keeps it in `capture`. Invalid
-- input is an inline tool error the model can fix in the same run. This plugin
-- owns structured output and subagent concurrency. Rust exposes primitives only
-- (`maki.agent.session`, `maki.json.schema_validator`, `maki.async.semaphore`).

local STRUCTURED_OUTPUT_NAME = "structured_output"
local STRUCTURED_OUTPUT_DESCRIPTION = "Report your final result. Call it exactly once when your task is complete."
local STRUCTURED_OUTPUT_ACK = "Output recorded."
local STRUCTURED_OUTPUT_PROMPT_SUFFIX = "\n\nWhen finished, call the structured_output tool with your final result."
local MAX_NUDGES = 2
local MAX_SCHEMA_ERRORS = 3
local SCHEMA_COMPILE_ERROR = "invalid output_schema"
local SCHEMA_ROOT_ERROR = "output_schema must have type object"
local STRUCTURED_MISSING_ERROR = "subagent finished without calling structured_output"
local STRUCTURED_INVALID_ERROR = "subagent result does not match output_schema"
local SUMMARY_MISSING_ERROR = "subagent finished without providing a summary"
local NUDGE_MISSING =
  "You did not call the structured_output tool. Call it now with your final result matching its input schema."
local NUDGE_SUMMARY =
  "You finished your work but did not provide a summary. Reply with a concise summary of what you did and found."
local COMBO_MODEL_CONTEXT = "model `%s`, the subagent model of the current combo: "
local TASK_MESSAGE_TOOL = "task_message"
local SYNC_NOTE =
  "\n\nYou run synchronously: the parent agent is blocked waiting for your final result and cannot read mid-task messages, so you have no task_message tool. Put everything the parent needs in your final answer."
local INVALID_INPUT_PREFIX =
  "Input does not match the required schema. Fix the errors and call structured_output again:\n"

local Runner = {}

local opts = maki.api.register_options({
  backend = { default = "builtin", desc = "Subagent execution backend: builtin or herdr-core." },
  max_concurrent = { default = 8, min = 1, desc = "Max concurrently running subagents." },
  allow_model = {
    default = false,
    desc = "Expose a `model` input that overrides the subagent model. Only enable if you trust callers to pick an exact model themselves.",
  },
})

if opts.backend ~= "builtin" and opts.backend ~= "herdr-core" then
  error("plugins.task.backend must be 'builtin' or 'herdr-core'")
end
Runner.backend = opts.backend

local schema = {
  type = "object",
  required = { "name", "description", "prompt" },
  additionalProperties = false,
  properties = {
    name = {
      type = "string",
      description = "Give each subagent a short, cool, task-inspired codename (3-8 letters), drawing from mythology, sci-fi, nature, or tools. Prefer evocative names like Forge, Atlas, Nyx, or Hawk over generic role labels, and avoid duplicates.",
    },
    description = {
      type = "string",
      description = "Short (3-5 words) description of the task",
    },
    prompt = {
      type = "string",
      description = "Detailed task prompt for the agent",
    },
    subagent_type = {
      type = "string",
      description = 'Subagent type: "research" (read-only, default) or "general" (can modify files)',
    },
    thinking = {
      description = "Thinking: off|adaptive|minimal|low|medium|high|xhigh|max|int budget. Omit to inherit parent; capped at parent.",
    },
    output_schema = {
      type = "object",
      description = "JSON Schema (object) the subagent's final result must match. When set, the result is returned as a validated JSON string.",
    },
    after = {
      type = "array",
      items = { type = "string" },
      description = "Task codenames that must finish successfully before this subagent starts (can name tasks launched in the same turn or batch). Their final outputs are prepended to this task's prompt; if any fails or is stopped, this task fails without running.",
    },
  },
}

-- Only advertise `model` when the plugin opts in: it costs tokens in every
-- task schema, and an off-by-default flag keeps the common path lean.
if opts.allow_model then
  schema.properties.model = {
    type = "string",
    description = 'Exact model spec (e.g. "proxy/codex/gpt-6.2-sol") or partial model name (e.g. "sol"). If multiple models match, an error lists the options so you can ask the user. Overrides the combo default.',
  }
end

Runner.schema = schema

local slots = maki.async.semaphore(opts.max_concurrent)

-- {on_wait} runs only when every slot is taken, right before the call parks
-- for one.
function Runner.acquire_slot(on_wait)
  local permit = slots:try_acquire()
  if permit then
    return permit
  end
  on_wait()
  return slots:acquire()
end

local function bounded_errors(errors)
  local out = {}
  for i = 1, math.min(#errors, MAX_SCHEMA_ERRORS) do
    out[i] = errors[i]
  end
  return table.concat(out, "\n")
end

function Runner.prepare(input, ctx, spec)
  local subagent_type = input.subagent_type or "research"
  if subagent_type ~= "research" and subagent_type ~= "general" then
    return nil, "unknown subagent type: " .. subagent_type
  end

  -- Compile early: a bad schema costs zero tokens. Models often leave out
  -- the root type, and tool inputs are always objects, so fill it in
  -- instead of bouncing the call.
  local validator
  local output_schema = input.output_schema
  if output_schema then
    if (output_schema.type or "object") ~= "object" then
      return nil, SCHEMA_ROOT_ERROR
    end
    output_schema.type = "object"
    local compile_err
    validator, compile_err = maki.json.schema_validator(output_schema)
    if compile_err then
      return nil, SCHEMA_COMPILE_ERROR .. ": " .. compile_err
    end
  end

  local explicit_spec = opts.allow_model and input.model or nil
  local model
  if spec then
    model = { spec = spec.model_spec }
  else
    local model_err
    model, model_err = maki.agent.resolve_model(ctx, { spec = explicit_spec })
    if model_err then
      return nil, model_err
    end
  end
  -- A combo effort is the user's pick on the combo, so it outranks the
  -- parent's thinking cap; an explicit spec or thinking input stays capped.
  local combo_thinking = not explicit_spec and model.combo and model.thinking or nil
  local delegation = spec and spec.delegation
  local thinking = input.thinking or combo_thinking
  if delegation then
    thinking = delegation.thinking
  end

  local audience = subagent_type == "research" and "research_sub" or "general_sub"
  local prompt_id = subagent_type == "research" and "research" or "general"
  local capture = validator and {} or nil
  local local_tools
  if validator then
    local_tools = {
      [STRUCTURED_OUTPUT_NAME] = {
        description = STRUCTURED_OUTPUT_DESCRIPTION,
        input_schema = output_schema,
        handler = function(value)
          local errs = validator:validate(value)
          if errs then
            capture.last_errors = bounded_errors(errs)
            return nil, INVALID_INPUT_PREFIX .. capture.last_errors
          end
          capture.value = value
          return STRUCTURED_OUTPUT_ACK
        end,
      },
    }
  end

  return {
    options = {
      model_spec = model.spec,
      local_tools = local_tools,
      audience = audience,
      mcp = true,
      name = input.name,
      description = input.description,
      thinking = thinking,
      thinking_unclamped = delegation ~= nil or (not input.thinking and combo_thinking ~= nil),
      fast = delegation and delegation.fast,
    },
    allowed_tools = delegation and delegation.tools,
    message = input.prompt,
    prompt_id = prompt_id,
    capture = capture,
    -- The user may have built the combo long ago and logged out of its
    -- provider since. Naming it turns a bare 401 into something they can fix.
    error_context = model.combo and string.format(COMBO_MODEL_CONTEXT, model.spec) or "",
  }
end

function Runner.run(sess, prepared, ctx, backgrounded)
  backgrounded = backgrounded or function()
    return ctx:backgrounded()
  end
  local background, tool_defs, system
  repeat
    background = backgrounded()
    local tool_opts = { audience = prepared.options.audience, spec = prepared.options.model_spec, mcp = true }
    if prepared.allowed_tools then
      tool_opts.only = {}
      for _, name in ipairs(prepared.allowed_tools) do
        if background or name ~= TASK_MESSAGE_TOOL then
          table.insert(tool_opts.only, name)
        end
      end
    elseif not background then
      tool_opts.except = { TASK_MESSAGE_TOOL }
    end
    local err
    tool_defs, err = maki.agent.tools(ctx, tool_opts)
    if err then
      return { llm_output = err, is_error = true }
    end
    system, err = maki.agent.system_prompt(ctx, {
      prompt_id = prepared.prompt_id,
      instructions = true,
      tools = tool_defs,
    })
    if err then
      return { llm_output = err, is_error = true }
    end
  until background or not backgrounded()

  local capture = prepared.capture
  local message = prepared.message .. (capture and STRUCTURED_OUTPUT_PROMPT_SUFFIX or "")
  local result, err = sess:prompt(message .. (background and "" or SYNC_NOTE), {
    system = system,
    tools = tool_defs,
  })
  local retries = 0
  while not err and retries < MAX_NUDGES do
    if capture and not capture.value then
      retries = retries + 1
      result, err = sess:prompt(NUDGE_MISSING)
    elseif not capture and result.text == "" then
      retries = retries + 1
      result, err = sess:prompt(NUDGE_SUMMARY)
    else
      break
    end
  end

  if err then
    err = prepared.error_context .. err
    -- A result alongside the error means the run was cut short after
    -- streaming some text, and half a transcript beats a bare error.
    if result then
      return {
        llm_output = "sub-agent interrupted (" .. err .. "). Partial output:\n" .. result.text,
        is_error = true,
      }
    end
    return { llm_output = "sub-agent error: " .. err, is_error = true }
  end
  if capture and not capture.value then
    local msg = capture.last_errors and (STRUCTURED_INVALID_ERROR .. ":\n" .. capture.last_errors)
      or STRUCTURED_MISSING_ERROR
    return { llm_output = msg, is_error = true }
  end
  if not capture and result.text == "" then
    return { llm_output = SUMMARY_MISSING_ERROR, is_error = true }
  end
  return { llm_output = capture and maki.json.encode(capture.value) or result.text, format = "markdown" }
end

return Runner
