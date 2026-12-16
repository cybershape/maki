local ToolView = require("maki.tool_view")
local mcp_bindings = require("maki.mcp_bindings").libraries

local function returns_lines(output_schema, type_fn, indent)
  if type(output_schema) ~= "table" then
    return nil
  end
  local lines = { indent .. "Returns: " .. type_fn(output_schema) }
  local props = output_schema.properties
  if type(props) == "table" then
    local names = {}
    for k in pairs(props) do
      names[#names + 1] = k
    end
    table.sort(names)
    for _, k in ipairs(names) do
      local prop = props[k]
      local pdesc = type(prop) == "table" and prop.description or nil
      if pdesc and #pdesc > 0 then
        lines[#lines + 1] = string.format("%s- %s (%s): %s", indent, k, type_fn(prop), pdesc)
      else
        lines[#lines + 1] = string.format("%s- %s (%s)", indent, k, type_fn(prop))
      end
    end
  end
  return lines
end

local JS_TYPES = {
  string = "string",
  integer = "number",
  number = "number",
  boolean = "boolean",
  object = "object",
  array = "any[]",
  null = "null",
}

local function js_type(prop)
  if not prop or type(prop) ~= "table" then
    return "any"
  end
  local t = prop.type
  local variants = prop.anyOf or prop.oneOf
  if type(t) == "table" then
    variants = {}
    for _, kind in ipairs(t) do
      table.insert(variants, { type = kind, items = prop.items })
    end
  end
  if type(variants) == "table" and #variants > 0 then
    local types = {}
    for _, variant in ipairs(variants) do
      table.insert(types, js_type(variant))
    end
    return table.concat(types, " | ")
  end
  if t == "array" then
    if type(prop.items) == "table" then
      return js_type(prop.items) .. "[]"
    end
    return "any[]"
  end
  return JS_TYPES[t] or "any"
end

local function format_js_doc(name, desc, schema, output_schema)
  schema = schema or {}
  local props = schema.properties or {}
  local req_set = {}
  if schema.required and type(schema.required) == "table" then
    for _, k in ipairs(schema.required) do
      req_set[k] = true
    end
  end

  local req_args = {}
  local opt_args = {}
  for k, v in pairs(props) do
    if req_set[k] then
      table.insert(req_args, { name = k, prop = v })
    else
      table.insert(opt_args, { name = k, prop = v })
    end
  end
  table.sort(req_args, function(a, b)
    return a.name < b.name
  end)
  table.sort(opt_args, function(a, b)
    return a.name < b.name
  end)

  local sig_lines = {}
  for _, a in ipairs(req_args) do
    table.insert(sig_lines, string.format("  %s: %s,", a.name, js_type(a.prop)))
  end
  for _, a in ipairs(opt_args) do
    local def_suffix = ""
    if a.prop and a.prop.default ~= nil then
      if type(a.prop.default) == "string" then
        def_suffix = string.format(" = %q", a.prop.default)
      else
        def_suffix = " = " .. tostring(a.prop.default)
      end
    end
    table.insert(sig_lines, string.format("  %s?: %s%s,", a.name, js_type(a.prop), def_suffix))
  end

  local sig_args_str = #sig_lines > 0 and ("{\n" .. table.concat(sig_lines, "\n") .. "\n}") or ""
  local ret_type = output_schema and ("Promise<" .. js_type(output_schema) .. ">") or "Promise<string>"
  local doc_lines = {
    string.format("async function %s(%s): %s", name, sig_args_str, ret_type),
  }
  if desc and #desc > 0 then
    table.insert(doc_lines, "")
    table.insert(doc_lines, desc)
  end
  if #req_args > 0 or #opt_args > 0 then
    table.insert(doc_lines, "")
    table.insert(doc_lines, "Parameters:")
    for _, a in ipairs(req_args) do
      local pdesc = (a.prop and a.prop.description) or ""
      if #pdesc > 0 then
        table.insert(doc_lines, string.format("- %s (%s, required): %s", a.name, js_type(a.prop), pdesc))
      else
        table.insert(doc_lines, string.format("- %s (%s, required)", a.name, js_type(a.prop)))
      end
    end
    for _, a in ipairs(opt_args) do
      local pdesc = (a.prop and a.prop.description) or ""
      if #pdesc > 0 then
        table.insert(doc_lines, string.format("- %s (%s, optional): %s", a.name, js_type(a.prop), pdesc))
      else
        table.insert(doc_lines, string.format("- %s (%s, optional)", a.name, js_type(a.prop)))
      end
    end
  end
  local returns = returns_lines(output_schema, js_type, "")
  if returns then
    table.insert(doc_lines, "")
    for _, line in ipairs(returns) do
      table.insert(doc_lines, line)
    end
  end
  return table.concat(doc_lines, "\n")
end

local DESCRIPTION =
  "Retrieve the JavaScript function signature, parameter types, and documentation for an external library function before calling it in code_execution."

maki.api.register_tool({
  name = "library_help",
  kind = "inspect",
  description = DESCRIPTION,

  schema = {
    type = "object",
    properties = {
      library_name = {
        type = "string",
        description = 'The external library name (e.g. "github").',
        required = true,
      },
      function_name = {
        type = "string",
        description = 'The function name to inspect (e.g. "create_issue").',
        required = true,
      },
    },
  },

  header = function(input)
    local buf = maki.ui.buf()
    local lib = input.library_name or ""
    local fn = input.function_name or ""
    local spans = {
      { "help: ", "dim" },
      { lib .. "." .. fn, "tool" },
    }
    buf:line(spans)
    return buf
  end,

  restore = function(_input, output, _is_error, _ctx)
    return ToolView.restore(output, { max_lines = 30 })
  end,

  handler = function(input, ctx)
    local library_name = input.library_name
    local function_name = input.function_name

    if not library_name or #library_name == 0 or not function_name or #function_name == 0 then
      return {
        llm_output = "error: both 'library_name' and 'function_name' are required parameters.",
        is_error = true,
      }
    end

    local libs, err = maki.agent.mcp_libraries(ctx)
    if err then
      return { llm_output = "error fetching external libraries: " .. err, is_error = true }
    end

    local tools, tools_err = maki.agent.callable_tools(ctx)
    if tools_err then
      return { llm_output = "error fetching callable tools: " .. tools_err, is_error = true }
    end
    libs = mcp_bindings(libs, tools, true)
    local matched_lib = nil
    local available_libs = {}

    for _, lib in ipairs(libs) do
      table.insert(available_libs, lib.js_name)
      if lib.name == library_name or lib.js_name == library_name then
        matched_lib = lib
        break
      end
    end

    if not matched_lib then
      if #available_libs == 0 then
        return {
          llm_output = string.format(
            "Library '%s' not found. No external libraries are currently available.",
            library_name
          ),
          is_error = true,
        }
      end
      table.sort(available_libs)
      return {
        llm_output = string.format(
          "Library '%s' not found.\n\nAvailable libraries:\n- %s",
          library_name,
          table.concat(available_libs, "\n- ")
        ),
        is_error = true,
      }
    end

    local matched_fn = nil
    local available_funcs = {}
    for _, fn in ipairs(matched_lib.functions) do
      table.insert(available_funcs, fn.js_name)
      if fn.name == function_name or fn.js_name == function_name then
        matched_fn = fn
        break
      end
    end

    if not matched_fn then
      table.sort(available_funcs)
      local funcs_msg = #available_funcs > 0 and table.concat(available_funcs, "\n- ") or "(none)"
      return {
        llm_output = string.format(
          "Function '%s' not found in library '%s'.\n\nAvailable functions in '%s':\n- %s",
          function_name,
          library_name,
          library_name,
          funcs_msg
        ),
        is_error = true,
      }
    end

    local doc = format_js_doc(matched_fn.js_name, matched_fn.description, matched_fn.schema, matched_fn.output_schema)
    return { llm_output = doc }
  end,
})
