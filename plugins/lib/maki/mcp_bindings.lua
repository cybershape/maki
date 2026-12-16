local GLOBALS = {
  "console",
  "print",
  "gather",
  "sleep",
  "fs",
  "path",
  "env",
  "process",
  "require",
  "vars",
  "globalThis",
  "__proto__",
  "undefined",
  "Infinity",
  "NaN",
  "Object",
  "Array",
  "JSON",
  "Promise",
  "String",
  "Number",
  "Boolean",
  "Error",
  "TypeError",
  "Map",
  "Set",
  "WeakSet",
  "Math",
  "Date",
  "RegExp",
}

local function claim(names, candidate)
  while names[candidate] do
    candidate ..= "_"
  end
  names[candidate] = true
  return candidate
end

local McpBindings = {}

function McpBindings.libraries(modules, tools, live)
  if #modules == 0 then
    return {}
  end
  local globals, wires, shadowed = {}, {}, {}
  for _, name in ipairs(GLOBALS) do
    globals[name] = true
  end
  for _, t in ipairs(live and maki.api.get_tools() or tools) do
    globals[t.alias or t.name] = true
    shadowed[t.name] = true
  end
  if live then
    for _, t in ipairs(tools) do
      local bind = t.alias or t.name
      globals[bind] = true
      if t.source == "mcp" then
        wires[t.name] = bind
      end
    end
  end

  local libs = {}
  for _, module in ipairs(modules) do
    local names, functions = {}, {}
    for _, entry in ipairs(module.functions) do
      local fn = live and entry or { name = entry }
      if not names[fn.name] then
        names[fn.name] = true
        table.insert(functions, fn)
      end
    end
    module.functions = {}
    for _, fn in ipairs(functions) do
      local wire = module.name .. "__" .. fn.name
      globals[module.js_names[wire] or wire] = true
      local alias = module.js_names[fn.name]
      fn.js_name = alias and claim(names, alias) or fn.name
      fn.bind = wires[wire]
      if fn.bind or (not live and not shadowed[wire]) then
        table.insert(module.functions, fn)
      end
    end
  end
  for _, module in ipairs(modules) do
    module.js_name = claim(globals, module.js_names[module.name] or module.name)
    if #module.functions > 0 then
      table.insert(libs, module)
    end
  end
  return libs
end

return McpBindings
