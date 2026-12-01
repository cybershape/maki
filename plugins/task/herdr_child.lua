-- The host keeps this invocation and removes its registration before opening the session.
maki.api.register_tool({
  name = "herdr_task_child",
  description = "Execute the delegated task in this terminal.",
  audiences = { "main" },
  permission = {},
  timeout = false,
  schema = { type = "object", properties = { spec = { type = "object" } }, required = { "spec" } },
  handler = function(args, ctx)
    local spec = args.spec
    spec.input.prompt = spec.prompt
    local prepared, err = Runner.prepare(spec.input, ctx, spec)
    if not prepared then
      return { llm_output = err, is_error = true }
    end
    local sess, open_err = maki.agent.session(ctx, prepared.options)
    if not sess then
      return { llm_output = prepared.error_context .. open_err, is_error = true }
    end
    local function backgrounded()
      return spec.background or maki.worker_backgrounded(ctx)
    end
    local ok, out = pcall(Runner.run, sess, prepared, ctx, backgrounded)
    if not ok then
      out = { llm_output = tostring(out), is_error = true }
    end
    sess:close(out)
    return out
  end,
})
