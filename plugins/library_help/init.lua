local ToolView = require("@maki/tool_view")
local mcp_bindings = require("@maki/mcp_bindings").libraries

local MAX_SCHEMA_DEPTH = 8
local MAX_SCHEMA_NODES = 512

local function local_ref(root, ref)
  if type(ref) ~= "string" or (ref ~= "#" and ref:sub(1, 2) ~= "#/") then
    return nil
  end
  local target = root
  for part in ref:gmatch("/([^/]*)") do
    if type(target) ~= "table" then
      return nil
    end
    local key = part:gsub("~1", "/"):gsub("~0", "~")
    local index = tonumber(key)
    target = target[key] or (index and target[index + 1])
  end
  return target
end

local function sorted_names(properties)
  local names = {}
  for name in pairs(properties) do
    table.insert(names, name)
  end
  table.sort(names)
  return names
end

local function expand_output(root)
  local active = {}
  local remaining = MAX_SCHEMA_NODES
  local truncated = false
  local function expand(schema, depth)
    if remaining == 0 then
      truncated = true
      return nil
    end
    remaining -= 1
    if type(schema) ~= "table" then
      return {}
    end
    local node = { type = schema.type, description = schema.description }
    if active[schema] or depth >= MAX_SCHEMA_DEPTH then
      return node
    end
    active[schema] = true
    local target = local_ref(root, schema["$ref"])
    if type(target) == "table" then
      node = expand(target, depth + 1) or node
      node.description = schema.description or node.description
    end
    if type(schema.required) == "table" then
      node.required = schema.required
    end
    if type(schema.properties) == "table" then
      node.properties = node.properties or {}
      for _, name in ipairs(sorted_names(schema.properties)) do
        local child = expand(schema.properties[name], depth + 1)
        if not child then
          break
        end
        node.properties[name] = child
      end
    end
    if type(schema.items) == "table" then
      node.items = expand(schema.items, depth + 1)
    end
    local variants = schema.anyOf or schema.oneOf
    if type(variants) == "table" then
      node.anyOf = {}
      for i, variant in ipairs(variants) do
        node.anyOf[i] = expand(variant, depth + 1)
        if not node.anyOf[i] then
          break
        end
      end
    end
    active[schema] = nil
    return node
  end
  local output = expand(root, 0)
  return output, truncated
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

local function append_returns(lines, schema, indent)
  local function append_child(child, name)
    local desc = child.description
    local described = type(desc) == "string" and #desc > 0
    local child_indent = indent
    if name or described then
      local label = js_type(child)
      if name then
        local required = schema.required and table.find(schema.required, name)
        label = string.format("%s (%s%s)", name, label, required and ", required" or "")
      end
      table.insert(lines, indent .. "- " .. label .. (described and ": " .. desc or ""))
      child_indent = indent .. "  "
    end
    append_returns(lines, child, child_indent)
  end

  if schema.properties then
    for _, name in ipairs(sorted_names(schema.properties)) do
      append_child(schema.properties[name], name)
    end
  end
  for _, variant in ipairs(schema.anyOf or {}) do
    append_child(variant)
  end
  if schema.items then
    append_child(schema.items)
  end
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
  local output, truncated
  if type(output_schema) == "table" then
    output, truncated = expand_output(output_schema)
  end
  local return_type = output and js_type(output) or "string"
  local ret_type = "Promise<" .. return_type .. ">"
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
  if output then
    table.insert(doc_lines, "")
    table.insert(doc_lines, "Returns: " .. return_type)
    append_returns(doc_lines, output, "")
    if truncated then
      table.insert(doc_lines, "[Output schema truncated]")
    end
  end
  return table.concat(doc_lines, "\n")
end

local DESCRIPTION =
  "Retrieve the JavaScript function signature, parameter types, and documentation for an external library function before calling it in the JavaScript sandbox."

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
