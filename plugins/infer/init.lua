local DEFAULT_TIMEOUT = 60
local MAX_TIMEOUT = 180
local opts = maki.api.register_options({
  max_concurrent = { default = 4, min = 1, desc = "Max concurrent infer requests." },
})
local slots = maki.async.semaphore(opts.max_concurrent)

maki.api.register_tool({
  name = "infer",
  permission = "agent",
  kind = "execute",
  description = [[Run one tool-free request on the current model with only the supplied task and context. Use for semantic filtering, classification or extraction. Each call costs tokens. One outer call can run up to 16 requests in 180 seconds, sharing 131072 input and 16384 output tokens.]],
  schema = {
    type = "object",
    additionalProperties = false,
    required = { "task" },
    properties = {
      task = { type = "string", description = "Self-contained instructions." },
      context = {
        type = "string",
        description = "Text to analyze. The full request can use up to 32768 estimated input tokens.",
      },
      thinking = {
        description = "off|adaptive|minimal|low|medium|high|xhigh|max or integer budget. Defaults to one supported level below the caller. Capped by the caller's explicit setting.",
      },
      output_schema = {
        type = "object",
        description = "JSON Schema for a validated object. Returns JSON text, or an object in code_execution.",
      },
      max_output_tokens = {
        type = "integer",
        minimum = 1,
        description = "Output limit including reasoning (default 2048).",
      },
      timeout = {
        type = "integer",
        minimum = 1,
        maximum = MAX_TIMEOUT,
        description = "Seconds including queue time, up to 180 (default 60).",
      },
    },
  },
  header = function(input)
    return input.task or "infer"
  end,
  handler = function(input, ctx)
    local timeout = input.timeout or DEFAULT_TIMEOUT
    if timeout < 1 or timeout > MAX_TIMEOUT then
      return { llm_output = "timeout must be between 1 and " .. MAX_TIMEOUT, is_error = true }
    end
    ctx:set_deadline(timeout)
    local permit = slots:acquire()
    local function release()
      if permit then
        permit:release()
        permit = nil
      end
    end
    maki.async.on_cancel(release)
    local ok, output, err = pcall(maki.agent.infer, ctx, input)
    release()
    if not ok then
      return { llm_output = tostring(output), is_error = true }
    end
    if err then
      return { llm_output = err, is_error = true }
    end
    return output
  end,
})
