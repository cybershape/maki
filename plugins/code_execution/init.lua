-- Policy for the JavaScript sandbox: which tools it may call, and what the
-- model sees (via the `describe(dctx)` callback). The sandbox and dispatch live
-- in Rust, which exposes primitives only (`maki.api.get_tools`,
-- `maki.agent.call_tool`); orchestration policy is here.

local ToolView = require("maki.tool_view")
local output_limits = require("maki.output_limits")
local partial = require("maki.partial")
local tool_filter = require("maki.tool_filter")
local output_log = require("output_log")

local MAX_SCRIPT_LINES = 2000
local OPEN_READ_CHECK_LINES = 1
local READ_INPUT_SLOTS = { "tool.read.input", "tool.*.input" }
local LIST_INPUT_SLOTS = { "tool.list_dir.input", "tool.*.input" }
local OPEN_READ_HOOKED_ERR = "open() cannot read while a plugin hooks the read tool, call read() instead"
local INSPECT_HOOKED_ERR = "fs cannot look at files while a plugin hooks the list_dir tool, call list_dir() instead"
local MKDIR_BASH_HINT = ", create the directory with the bash tool instead"
local MKDIR_POWERSHELL_HINT = ", create the directory with the powershell tool instead"
local REMOVAL_BASH = "use the bash tool"
local REMOVAL_POWERSHELL = "use the powershell tool"
local OPEN_APPEND_UNSUPPORTED_ERR = "open() cannot append because the write tool has no append option"
local NO_OUTPUT = "(no output)"
local CANCELLED_ERR = "cancelled"
local LOG_EXT = ".log"
local FULL_OUTPUT_LINE = "Full output: %s"
-- The lines the reply dropped sit in the log with their original numbering,
-- so one `read` from this offset recovers them.
local READ_GAP = "Lines %d-%d were cut. Read them with the read tool: offset=%d."
local TIME_LIMIT_SUBSTR = "time limit exceeded"
-- Same marker the batch tool uses for a failed child, so a failure reads the
-- same wherever the model meets it.
local ERROR_PREFIX = "[ERROR] "
local CALL_RUNNING = "running"
local CALL_SUCCESS = "success"
local CALL_ERROR = "error"
local NANOS_PER_MILLISECOND = 1000000
local ANNOTATION_SEP = " · "
local GATHER_HINT = "\n\nHint: `gather(...)` keeps the other results, returning `"
  .. ERROR_PREFIX
  .. "...` for the failed call."
local JS_TOOLS_HEADER = "\n\nAvailable tools (async JavaScript functions taking an options object):\n"
local JS_WORKFLOW_TOOLS_NOTE =
  "\nWorkflow mode: orchestrate subagents from this script. Await every `task(...)` call and use `gather(task(...), task(...))` for parallel fan-out. Pass `output_schema` to task for machine-readable results (a JSON string, parse with `JSON.parse`).\n"
local WORKFLOW_OFF_NOTE = "\nNot callable: %s\n"
local CALLABLE_TOOLS_ERR = "cannot list callable tools: "
local JS_IMPORT_HINT =
  "\n\nHint: ES module `import` statements are not supported in script mode. Built-ins (`vars`, `fs`, `path`, `process`, `env`, `gather`, `sleep`), tools, and external libraries are already pre-bound globals; use them directly without importing."
local JS_OBJECT_KEY_HINT =
  '\n\nHint: Tool calls take a single options object with explicit `key: value` pairs for every argument (e.g. `edit({ path: "...", old_string: "...", new_string: "..." })`). Never pass bare positional values inside `{ ... }`.'
local JS_GATHER_BRACKET_HINT =
  "\n\nHint: `gather(...)` takes comma-separated arguments closed with `)`, not `])`, unless you opened `gather([...])`."
local JS_TRIPLE_QUOTE_HINT =
  "\n\nHint: JavaScript does not support Python triple-quoted strings (`'''` or `\"\"\"`). Use backtick template literals (`` `...` ``) or normal quotes for multiline strings."
local JS_TEMPLATE_INTERP_HINT =
  "\n\nHint: JavaScript template literals (including `String.raw`) still evaluate `${...}` interpolation. Pass Kotlin/Shell/template strings via `vars` (e.g. `vars.old`, `vars.new`) or escape literal `${...}` as `\\${...}` / use normal quotes."
local JS_STRING_QUOTE_HINT =
  "\n\nHint: Unescaped quotes (or Bash `'\\''` inside JS `'...'`) broke out of a JavaScript string literal. Pass complex commands/strings via the `vars` parameter (`vars.cmd`), use backticks (`` `...` ``), or call the `bash` tool directly."
local JS_OCTAL_TEMPLATE_HINT =
  "\n\nHint: JS template literals forbid octal escapes like `\\000`. Use `\\x00`, `String.raw` / `\\\\000`, or single quotes instead."
local JS_SLEEP_TIMEOUT_HINT =
  "\n\nHint: `sleep()` counts toward the %ds script execution budget. Do NOT poll files or background tasks in a loop; end your turn so background results wake you automatically."
local JS_EXISTS_HINT =
  "\n\nHint: Use `fs.existsSync(path)` (or `glob`) to check whether a file exists without throwing."
local JS_BROWSE_DEAD_TAB_HINT =
  "\n\nHint: That browser tab is closed or detached; do not retry the same `tab` ID. Call `browse.tabs({ action: 'list' })` or `browse.tabs({ action: 'new', url })` to get a live tab."
local JS_BROWSE_NEWLINE_HINT =
  "\n\nHint: Outer JS expanded `\\n` into a literal newline inside the `browse.execute` string. Pass the script via `vars` (`vars.script`), use `String.fromCharCode(10)`, or use `String.raw` (or `\\\\n` inside normal JS strings) instead."
local BROWSE_ERR_MARKER = "browse__"
local BROWSE_DEAD_TAB_PATTERNS = {
  "Detached while handling command",
  "tab went away",
  "is gone (the tab was closed",
}
local BROWSE_UNCLOSED_STR_SUBSTR = "unexpected end of string"
local BROWSE_EXECUTE_STACK_SUBSTR = "execute.js:"
local GREP_TOOL_NAME = "grep"
local GREP_INVALID_REGEX_SUBSTR = "invalid regex pattern"
local GREP_CTRL_CHAR_SUBSTR = "pattern contains"
local GREP_EXCLUDE_ERR_SUBSTR = "in exclude_lines"
local MAX_JS_GREP_QUOTE_PREVIEW = 120
local REGEX_DELIM_BYTES = {
  [40] = true,
  [41] = true,
  [91] = true,
  [93] = true,
  [123] = true,
  [125] = true,
}
local SIMPLE_JS_ESCAPES = {
  [92] = "\\",
  [39] = "'",
  [34] = '"',
  [110] = "\n",
  [114] = "\r",
  [116] = "\t",
  [98] = "\b",
  [102] = "\f",
  [118] = "\v",
}
local READ_CALL_ERR_PREFIX = "Error: read:"
local PATH_NOT_FOUND_SUBSTR = "path not found:"
local JS_PROMISE_ALL = "Promise.all("
local JS_MISSING_GLOBAL_NOTES = {
  URL = "Parse URLs with string operations",
  URLSearchParams = "Parse query strings with string operations",
  Buffer = "Use UTF-8 strings instead of Buffer",
  fetch = "Fetch URLs with the `webfetch` tool",
  setTimeout = "Use `await sleep(ms)` instead",
  setInterval = "Use a loop with `await sleep(ms)` instead",
}
local MCP_CALL_ERR_HINT =
  "\n\nHint: Parameter or runtime error in external library '%s'. Please inspect its schema using `%s` before retrying."
local MCP_OUTPUT_SCHEMA_TYPE_HINT =
  "\n\nHint: `%s.%s` declares an `outputSchema`, so this sandbox already parses its JSON result into a JS object/array (not a string). Inspect its fields or call `JSON.stringify(...)` instead of calling `.%s()`."
local SCHEMA_MCP_ERR_PATTERNS = {
  "invalid parameters for ",
  "returned error %-3260[012]:",
  "unknown MCP tool:",
}
-- `alias` covers hyphens; what is left is a name no substitution can fix, like
-- a leading digit. Binding it would raise a SyntaxError the model cannot act on.
local JS_IDENTIFIER = "^[%a_$][%w_$]*$"
local JS_TYPES = {
  string = "string",
  integer = "number",
  number = "number",
  boolean = "boolean",
  array = "any[]",
  object = "object",
}
local JS_KEYWORDS = {
  ["await"] = true,
  ["break"] = true,
  ["case"] = true,
  ["catch"] = true,
  ["class"] = true,
  ["const"] = true,
  ["continue"] = true,
  ["debugger"] = true,
  ["default"] = true,
  ["delete"] = true,
  ["do"] = true,
  ["else"] = true,
  ["enum"] = true,
  ["export"] = true,
  ["extends"] = true,
  ["false"] = true,
  ["finally"] = true,
  ["for"] = true,
  ["function"] = true,
  ["if"] = true,
  ["import"] = true,
  ["in"] = true,
  ["instanceof"] = true,
  ["new"] = true,
  ["null"] = true,
  ["return"] = true,
  ["super"] = true,
  ["switch"] = true,
  ["this"] = true,
  ["throw"] = true,
  ["true"] = true,
  ["try"] = true,
  ["typeof"] = true,
  ["var"] = true,
  ["void"] = true,
  ["while"] = true,
  ["with"] = true,
  ["yield"] = true,
  ["let"] = true,
  ["static"] = true,
  ["implements"] = true,
  ["interface"] = true,
  ["package"] = true,
  ["private"] = true,
  ["protected"] = true,
  ["public"] = true,
}

local function to_js_identifier(name)
  if not name or #name == 0 then
    return nil
  end
  local clean = name:gsub("[^%w_$]", "_")
  if clean:match("^%d") then
    clean = "_" .. clean
  end
  if JS_KEYWORDS[clean] then
    clean = clean .. "_"
  end
  return clean:match(JS_IDENTIFIER) and clean or nil
end

local function identifier_alias(name)
  if not name or #name == 0 or name:match("^%d") then
    return nil
  end
  return to_js_identifier(name)
end

local function js_missing_global_hint(tools, err)
  local ident = err:match("ReferenceError:%s*'?([%a_][%w_]*)'?%s+is not defined")
  local note = ident and JS_MISSING_GLOBAL_NOTES[ident]
  if not note then
    return ""
  end
  if ident == "fetch" and not tools.webfetch then
    note = "Perform HTTP requests outside the sandbox"
  end
  local shell_tool = (tools.bash and "bash") or (tools.powershell and "powershell") or nil
  local shell_note = shell_tool
      and string.format(", or run full Node.js/scripts via the `%s` tool on the host.", shell_tool)
    or "."
  return string.format(
    "\n\nHint: `%s` is not available in this minimal QuickJS-NG sandbox (not Node.js or a browser). %s%s",
    ident,
    note,
    shell_note
  )
end

local function js_error_location(code, err)
  local line_str, col_str = err:match("agent%.js:(%d+):(%d+)")
  if not line_str then
    line_str = err:match("agent%.js:(%d+)")
  end
  local line_nr = tonumber(line_str)
  if not line_nr then
    return nil
  end
  local lines = maki.split(code, "\n")
  local line_starts = {}
  local offset = 1
  for i, line in ipairs(lines) do
    line_starts[i] = offset
    offset = offset + #line + 1
  end
  local col_nr = tonumber(col_str)
  local candidates = {}
  local err_locs = {}
  local function push_line(nr)
    if lines[nr] then
      candidates[#candidates + 1] = lines[nr]
      local line_start = line_starts[nr]
      local line_end = line_start + #lines[nr]
      err_locs[#err_locs + 1] = {
        stop_pos = col_nr and (line_start + math.min(col_nr - 1, #lines[nr])) or nil,
        line_start = line_start,
        line_end = line_end,
      }
    end
  end
  push_line(line_nr)
  -- Top-level `return` triggers an async IIFE wrapper `(async () => {\n...\n})()`, shifting stack lines by +1.
  if line_nr > 1 and code:find("return", 1, true) then
    push_line(line_nr - 1)
  end
  if #candidates == 0 then
    return nil
  end
  return candidates, err_locs
end

local REGEX_PREFIX_BYTES = {
  [string.byte("(")] = true,
  [string.byte("[")] = true,
  [string.byte("{")] = true,
  [string.byte(",")] = true,
  [string.byte(";")] = true,
  [string.byte(":")] = true,
  [string.byte("=")] = true,
  [string.byte("!")] = true,
  [string.byte("?")] = true,
  [string.byte("&")] = true,
  [string.byte("|")] = true,
  [string.byte("~")] = true,
  [string.byte("^")] = true,
  [string.byte("+")] = true,
  [string.byte("-")] = true,
  [string.byte("*")] = true,
  [string.byte("%")] = true,
  [string.byte("<")] = true,
  [string.byte(">")] = true,
}

local function is_ident_byte(b)
  return b and ((b >= 65 and b <= 90) or (b >= 97 and b <= 122) or (b >= 48 and b <= 57) or b == 95 or b == 36)
end

local function js_lex_context(code, stop_pos, line_start, line_end, on_quoted)
  local stack = {}
  local i = 1
  local scan_end = line_end or (stop_pos and (stop_pos - 1) or 0)
  local len = math.min(scan_end, #code)
  local in_template = false
  local prev_sig_byte = nil
  local prev_ident = nil
  local regex_allowed = true
  local saw_newline = false
  local stop_bracket = nil
  local stop_prev_sig = nil
  local stop_in_template_interp = false
  local stop_captured = not stop_pos
  local has_triple_quote = false
  local has_statement_import = false

  local function inside_template_interp()
    for _, frame in ipairs(stack) do
      if frame.kind == "${" then
        return true
      end
    end
    return false
  end

  local function capture_stop_before()
    if not stop_captured and i >= stop_pos then
      stop_bracket = stack[#stack]
      stop_prev_sig = prev_sig_byte
      stop_in_template_interp = inside_template_interp()
      stop_captured = true
    end
  end

  local function skip_quoted(quote, start_idx)
    local j = start_idx + 1
    while j <= len do
      local b = code:byte(j)
      if b == 92 then
        j = j + 2
      elseif b == quote then
        return j + 1, false
      elseif b == 10 or b == 13 then
        return j, true
      else
        j = j + 1
      end
    end
    return len + 1, true
  end

  local function skip_regex(start_idx)
    local j = start_idx + 1
    local in_class = false
    while j <= len do
      local b = code:byte(j)
      if b == 92 then
        j = j + 2
      elseif b == 91 then
        in_class = true
        j = j + 1
      elseif b == 93 then
        in_class = false
        j = j + 1
      elseif b == 47 and not in_class then
        return j + 1
      elseif b == 10 then
        return j + 1
      else
        j = j + 1
      end
    end
    return len + 1
  end

  local function inside_call_stack()
    for _, frame in ipairs(stack) do
      if frame.kind == "(" or frame.is_call_options then
        return true
      end
    end
    return false
  end

  while i <= len do
    capture_stop_before()
    if in_template then
      local b = code:byte(i)
      if b == 92 then
        i = i + 2
      elseif b == 96 then
        in_template = false
        prev_sig_byte = 96
        prev_ident = nil
        regex_allowed = false
        saw_newline = false
        i = i + 1
      elseif b == 36 and i < len and code:byte(i + 1) == 123 then
        stack[#stack + 1] = { kind = "${" }
        in_template = false
        prev_sig_byte = 123
        prev_ident = nil
        regex_allowed = true
        saw_newline = false
        i = i + 2
      else
        i = i + 1
      end
    else
      local b = code:byte(i)
      if b == 32 or b == 9 then
        i = i + 1
      elseif b == 10 or b == 13 then
        saw_newline = true
        i = i + 1
      elseif b == 47 and i < len and code:byte(i + 1) == 47 then
        local nl = code:find("\n", i + 2, true)
        if nl and nl <= len then
          saw_newline = true
        end
        i = nl and (nl + 1) or (len + 1)
      elseif b == 47 and i < len and code:byte(i + 1) == 42 then
        local close = code:find("*/", i + 2, true)
        local nl = code:find("\n", i + 2, true)
        if nl and (not close or nl < close + 2) then
          saw_newline = true
        end
        i = close and (close + 2) or (len + 1)
      elseif b == 47 and regex_allowed then
        local next_i = skip_regex(i)
        if not stop_captured and next_i > stop_pos then
          stop_bracket = stack[#stack]
          stop_prev_sig = nil
          stop_in_template_interp = inside_template_interp()
          stop_captured = true
        end
        i = next_i
        prev_sig_byte = 47
        prev_ident = nil
        regex_allowed = false
        saw_newline = false
      elseif b == 39 or b == 34 then
        if line_start and i >= line_start and prev_sig_byte ~= b and (i == 1 or code:byte(i - 1) ~= 92) then
          if code:sub(i, i + 2) == string.char(b):rep(3) then
            has_triple_quote = true
          end
        end
        local next_i, unclosed = skip_quoted(b, i)
        if not unclosed and on_quoted then
          on_quoted(b, code:sub(i + 1, next_i - 2))
        end
        if not stop_captured and next_i > stop_pos then
          stop_bracket = stack[#stack]
          stop_prev_sig = nil
          stop_in_template_interp = inside_template_interp()
          stop_captured = true
        end
        i = next_i
        prev_sig_byte = unclosed and nil or b
        prev_ident = nil
        regex_allowed = false
        saw_newline = false
      elseif b == 96 then
        in_template = true
        i = i + 1
      elseif b >= 48 and b <= 57 then
        while i <= len and is_ident_byte(code:byte(i)) do
          i = i + 1
        end
        if not stop_captured and i > stop_pos then
          stop_bracket = stack[#stack]
          stop_prev_sig = prev_sig_byte
          stop_in_template_interp = inside_template_interp()
          stop_captured = true
        end
        prev_ident = nil
        prev_sig_byte = code:byte(i - 1)
        regex_allowed = false
        saw_newline = false
      elseif is_ident_byte(b) then
        local start_i = i
        while i <= len and is_ident_byte(code:byte(i)) do
          i = i + 1
        end
        local ident = code:sub(start_i, i - 1)
        if line_start and start_i >= line_start and ident == "import" and not inside_call_stack() then
          local at_stmt_start = prev_sig_byte == nil or prev_sig_byte == 59 or prev_sig_byte == 125 or saw_newline
          if at_stmt_start then
            local k = i
            while k <= #code and (code:byte(k) == 32 or code:byte(k) == 9) do
              k = k + 1
            end
            local next_b = code:byte(k)
            if next_b ~= 40 and next_b ~= 46 and next_b ~= 58 then
              has_statement_import = true
            end
          end
        end
        if not stop_captured and i > stop_pos then
          stop_bracket = stack[#stack]
          stop_prev_sig = prev_sig_byte
          stop_in_template_interp = inside_template_interp()
          stop_captured = true
        end
        prev_ident = ident
        prev_sig_byte = code:byte(i - 1)
        regex_allowed = prev_ident == "return"
        saw_newline = false
      elseif b == 40 then
        local is_call = prev_ident ~= nil
        stack[#stack + 1] = { kind = "(", is_gather = prev_ident == "gather", is_call = is_call }
        prev_sig_byte = b
        prev_ident = nil
        regex_allowed = true
        saw_newline = false
        i = i + 1
      elseif b == 91 then
        stack[#stack + 1] = { kind = "[" }
        prev_sig_byte = b
        prev_ident = nil
        regex_allowed = true
        saw_newline = false
        i = i + 1
      elseif b == 123 then
        local top = stack[#stack]
        local is_call_options = prev_sig_byte == 40 and top and top.kind == "(" and top.is_call
        stack[#stack + 1] = { kind = "{", is_call_options = is_call_options }
        prev_sig_byte = b
        prev_ident = nil
        regex_allowed = true
        saw_newline = false
        i = i + 1
      elseif b == 41 then
        if stack[#stack] and stack[#stack].kind == "(" then
          stack[#stack] = nil
        end
        prev_sig_byte = b
        prev_ident = nil
        regex_allowed = false
        saw_newline = false
        i = i + 1
      elseif b == 93 then
        if stack[#stack] and stack[#stack].kind == "[" then
          stack[#stack] = nil
        end
        prev_sig_byte = b
        prev_ident = nil
        regex_allowed = false
        saw_newline = false
        i = i + 1
      elseif b == 125 then
        local top = stack[#stack]
        if top and top.kind == "${" then
          stack[#stack] = nil
          in_template = true
        elseif top and top.kind == "{" then
          stack[#stack] = nil
        end
        prev_sig_byte = b
        prev_ident = nil
        regex_allowed = false
        saw_newline = false
        i = i + 1
      else
        prev_sig_byte = b
        prev_ident = nil
        regex_allowed = REGEX_PREFIX_BYTES[b] == true
        saw_newline = false
        i = i + 1
      end
    end
  end

  if not stop_captured then
    stop_bracket = stack[#stack]
    stop_prev_sig = prev_sig_byte
    stop_in_template_interp = inside_template_interp()
  end

  return {
    top = stop_bracket,
    prev_sig_byte = stop_prev_sig,
    in_template_interp = stop_in_template_interp,
    has_triple_quote = has_triple_quote,
    has_statement_import = has_statement_import,
  }
end

local function is_obj_or_str_tok_err(err)
  return err:find("Unexpected token '}'", 1, true)
    or err:find("Unexpected token ']'", 1, true)
    or err:find("Unexpected token ','", 1, true)
    or err:find("Unexpected string", 1, true)
    or err:find("unexpected end of string", 1, true)
end

local function js_syntax_lexes(code, err)
  local candidates, err_locs = js_error_location(code, err)
  if not candidates then
    return nil
  end
  local lexes = {}
  for idx, loc in ipairs(err_locs) do
    lexes[idx] = js_lex_context(code, loc.stop_pos, loc.line_start, loc.line_end)
  end
  return lexes
end

local function has_statement_import(lexes)
  if not lexes then
    return false
  end
  for _, lex in ipairs(lexes) do
    if lex.has_statement_import then
      return true
    end
  end
  return false
end

local function is_string_quote_break(err, lex)
  if lex.prev_sig_byte ~= 39 and lex.prev_sig_byte ~= 34 then
    return false
  end
  return err:find("Unexpected token '\\'", 1, true)
    or err:find("Unexpected identifier", 1, true)
    or err:find("Unexpected string", 1, true)
    or err:find("Unexpected number", 1, true)
    or err:find("expecting '}'", 1, true)
    or err:find("expecting ','", 1, true)
    or err:find("expecting ')'", 1, true)
    or err:find("unexpected end of string", 1, true)
end

local function js_syntax_hints(code, err)
  if err:find("^runtime error:") or not err:find("SyntaxError:", 1, true) then
    return ""
  end
  if err:find("Octal escape sequences are not allowed", 1, true) then
    return JS_OCTAL_TEMPLATE_HINT
  end
  local lexes = js_syntax_lexes(code, err)
  if not lexes then
    return ""
  end

  if err:find("Unexpected token ']'", 1, true) then
    for _, lex in ipairs(lexes) do
      if lex.top and lex.top.kind == "(" and lex.top.is_gather then
        return JS_GATHER_BRACKET_HINT
      end
    end
  end

  if err:find("Unexpected token '}'", 1, true) or err:find("Unexpected token ','", 1, true) then
    for _, lex in ipairs(lexes) do
      if lex.top and lex.top.kind == "{" and lex.top.is_call_options then
        return JS_OBJECT_KEY_HINT
      end
    end
  end

  if not err:find("Unexpected token '\\'", 1, true) then
    for _, lex in ipairs(lexes) do
      if lex.has_triple_quote then
        return JS_TRIPLE_QUOTE_HINT
      end
    end
  end

  for _, lex in ipairs(lexes) do
    if is_string_quote_break(err, lex) then
      return JS_STRING_QUOTE_HINT
    end
  end

  if not is_obj_or_str_tok_err(err) and has_statement_import(lexes) then
    return JS_IMPORT_HINT
  end

  return ""
end

local function js_template_interp_hint(code, err)
  if not err:find("ReferenceError:", 1, true) then
    return ""
  end
  local lexes = js_syntax_lexes(code, err)
  if not lexes then
    return ""
  end
  for _, lex in ipairs(lexes) do
    if lex.in_template_interp then
      return JS_TEMPLATE_INTERP_HINT
    end
  end
  return ""
end

local function decode_js_quoted_with_stripped_delims(raw)
  local n = #raw
  local k = 1
  local parts = {}
  local stripped_delim = false
  while k <= n do
    local bs = raw:find("\\", k, true)
    if not bs then
      parts[#parts + 1] = raw:sub(k)
      break
    end
    if bs > k then
      parts[#parts + 1] = raw:sub(k, bs - 1)
    end
    if bs == n then
      parts[#parts + 1] = "\\"
      break
    end
    local next_b = raw:byte(bs + 1)
    local esc = SIMPLE_JS_ESCAPES[next_b]
    if esc then
      parts[#parts + 1] = esc
      k = bs + 2
    elseif next_b == 10 then
      k = bs + 2
    elseif next_b == 13 then
      k = (raw:byte(bs + 2) == 10) and (bs + 3) or (bs + 2)
    elseif next_b == 48 then
      local after = raw:byte(bs + 2)
      if not after or after < 48 or after > 55 then
        parts[#parts + 1] = "\0"
        k = bs + 2
      else
        return nil, false
      end
    elseif next_b == 120 then
      local hex = raw:sub(bs + 2, bs + 3)
      local cp = (#hex == 2 and hex:match("^%x%x$")) and tonumber(hex, 16) or nil
      if cp then
        parts[#parts + 1] = utf8.char(cp)
        k = bs + 4
      else
        return nil, false
      end
    elseif next_b == 117 then
      if raw:byte(bs + 2) == 123 then
        local close = raw:find("}", bs + 3, true)
        local hex = close and raw:sub(bs + 3, close - 1) or nil
        local cp = (hex and hex:match("^%x+$")) and tonumber(hex, 16) or nil
        if cp and cp <= 0x10FFFF then
          parts[#parts + 1] = utf8.char(cp)
          k = close + 1
        else
          return nil, false
        end
      else
        local hex = raw:sub(bs + 2, bs + 5)
        local cp = (#hex == 4 and hex:match("^%x%x%x%x$")) and tonumber(hex, 16) or nil
        if cp and not (cp >= 0xD800 and cp <= 0xDFFF) then
          parts[#parts + 1] = utf8.char(cp)
          k = bs + 6
        else
          return nil, false
        end
      end
    else
      if REGEX_DELIM_BYTES[next_b] then
        stripped_delim = true
      end
      parts[#parts + 1] = string.char(next_b)
      k = bs + 2
    end
  end
  return table.concat(parts), stripped_delim
end

local function js_grep_quote_escape_hint(code, tool_input, call_err)
  if
    type(tool_input) ~= "table"
    or not call_err:find(GREP_INVALID_REGEX_SUBSTR, 1, true)
    or call_err:find(GREP_CTRL_CHAR_SUBSTR, 1, true)
  then
    return ""
  end
  local target = call_err:find(GREP_EXCLUDE_ERR_SUBSTR, 1, true) and (tool_input.exclude_lines or tool_input.exclude)
    or tool_input.pattern
  if type(target) ~= "string" or target == "" then
    return ""
  end
  local matched_note = nil
  js_lex_context(code, nil, nil, #code, function(quote_b, raw)
    if matched_note or not raw:find("\\", 1, true) then
      return
    end
    local decoded, stripped = decode_js_quoted_with_stripped_delims(raw)
    if stripped and decoded == target then
      if #raw > MAX_JS_GREP_QUOTE_PREVIEW then
        matched_note =
          "\n\nJS string note: Normal quotes stripped `\\` before regex delimiters; pass this pattern via `vars` or `String.raw` instead."
      elseif raw:find("`", 1, true) then
        local q = string.char(quote_b)
        matched_note = string.format(
          '\n\nJS string note: Normal quotes stripped `\\` in `%s%s%s` -> "%s". Pass this pattern via `vars` instead.',
          q,
          raw,
          q,
          decoded
        )
      else
        local q = string.char(quote_b)
        matched_note = string.format(
          '\n\nJS string note: Normal quotes stripped `\\` in `%s%s%s` -> "%s". Use ``String.raw`%s` `` or `vars` instead.',
          q,
          raw,
          q,
          decoded,
          raw
        )
      end
    end
  end)
  return matched_note or ""
end

local function js_runtime_hints(err)
  if err:find(READ_CALL_ERR_PREFIX, 1, true) and err:find(PATH_NOT_FOUND_SUBSTR, 1, true) then
    return JS_EXISTS_HINT
  end
  if err:find(BROWSE_ERR_MARKER, 1, true) then
    for _, pat in ipairs(BROWSE_DEAD_TAB_PATTERNS) do
      if err:find(pat, 1, true) then
        return JS_BROWSE_DEAD_TAB_HINT
      end
    end
    if err:find(BROWSE_UNCLOSED_STR_SUBSTR, 1, true) and err:find(BROWSE_EXECUTE_STACK_SUBSTR, 1, true) then
      return JS_BROWSE_NEWLINE_HINT
    end
  end
  return ""
end

local function js_stack_line_calls(code, err, lib_name, known_fns)
  local candidates = js_error_location(code, err)
  if not candidates then
    return nil
  end
  for _, line in ipairs(candidates) do
    local fn_call = line:match("%f[%w_]" .. lib_name .. "%.([%a_][%w_]*)")
    if fn_call and not known_fns[fn_call] then
      return fn_call
    end
    if line:match("%f[%w_]" .. lib_name .. "%s*%(") then
      return "..."
    end
  end
  return nil
end

local function is_schema_mcp_err(err)
  for _, pat in ipairs(SCHEMA_MCP_ERR_PATTERNS) do
    if err:find(pat) then
      return true
    end
  end
  return false
end

local function split_top_level_args(text)
  local args = {}
  local start_i = 1
  local depth = 0
  local quote = nil
  local i = 1
  local len = #text
  while i <= len do
    local b = text:byte(i)
    if quote then
      if b == 92 then
        i = i + 1
      elseif b == quote then
        quote = nil
      end
    elseif b == 39 or b == 34 or b == 96 then
      quote = b
    elseif b == 40 or b == 91 or b == 123 then
      depth = depth + 1
    elseif b == 41 or b == 93 or b == 125 then
      if depth > 0 then
        depth = depth - 1
      end
    elseif b == 44 and depth == 0 then
      args[#args + 1] = text:sub(start_i, i - 1):match("^%s*(.-)%s*$")
      start_i = i + 1
    end
    i = i + 1
  end
  local tail = text:sub(start_i):match("^%s*(.-)%s*$")
  if tail ~= "" then
    args[#args + 1] = tail
  end
  return args
end

local function match_output_schema_call(expr, schema_fns)
  local stripped = expr:gsub("^%s*%(?%s*await%s+", ""):gsub("^%s*", "")
  local lib_name, fn_name = stripped:match("^([%a_$][%w_$]*)%s*%.%s*([%a_$][%w_$]*)%s*%(")
  if lib_name and schema_fns[lib_name] and schema_fns[lib_name][fn_name] then
    return lib_name, fn_name
  end
  return nil, nil
end

local function find_output_schema_binding(code, var_name, schema_fns)
  for rhs in code:gmatch("%f[%w_$]" .. var_name .. "%s*=%s*([^\n;]+)") do
    local lib_name, fn_name = match_output_schema_call(rhs, schema_fns)
    if lib_name then
      return lib_name, fn_name
    end
  end
  for lhs, batch_fn, args_body in code:gmatch("(%b[])%s*=%s*await%s+([%a_$][%w_$.]*)%s*(%b())") do
    if batch_fn == "gather" or batch_fn == "Promise.all" then
      local slot_idx
      local names = split_top_level_args(lhs:sub(2, -2))
      for idx, name in ipairs(names) do
        if name == var_name then
          slot_idx = idx
          break
        end
      end
      if slot_idx then
        local inner = args_body:sub(2, -2)
        if batch_fn == "Promise.all" then
          local arr = inner:match("^%s*(%b[])%s*$")
          inner = arr and arr:sub(2, -2) or nil
        end
        if inner then
          local slot_expr = split_top_level_args(inner)[slot_idx]
          if slot_expr then
            local lib_name, fn_name = match_output_schema_call(slot_expr, schema_fns)
            if lib_name then
              return lib_name, fn_name
            end
          end
        end
      end
    end
  end
  return nil, nil
end

local function output_schema_type_hint(libs, code, err)
  local schema_fns = {}
  local has_any = false
  for _, lib in ipairs(libs) do
    local lib_name = identifier_alias(lib.name)
    if lib_name then
      for _, fn in ipairs(lib.functions or {}) do
        if type(fn) == "table" and fn.output_schema then
          local fn_name = identifier_alias(fn.name) or fn.name
          if fn_name then
            schema_fns[lib_name] = schema_fns[lib_name] or {}
            schema_fns[lib_name][fn_name] = true
            has_any = true
          end
        end
      end
    end
  end
  if not has_any then
    return nil
  end
  local candidates = js_error_location(code, err)
  if not candidates then
    return nil
  end
  for _, line in ipairs(candidates) do
    for lib_name, fn_map in pairs(schema_fns) do
      for fn_name in pairs(fn_map) do
        local _, call_end = line:find("%f[%w_$]" .. lib_name .. "%s*%.%s*" .. fn_name .. "%s*%b()")
        if call_end then
          local method = line:sub(call_end + 1):match("^[%s%)]*%.%s*([%a_$][%w_$]*)%s*%(")
          if method then
            return string.format(MCP_OUTPUT_SCHEMA_TYPE_HINT, lib_name, fn_name, method)
          end
        end
      end
    end
    for var_name, method in line:gmatch("([%a_$][%w_$]*)%s*%.%s*([%a_$][%w_$]*)%s*%(") do
      if not schema_fns[var_name] then
        local lib_name, fn_name = find_output_schema_binding(code, var_name, schema_fns)
        if lib_name then
          return string.format(MCP_OUTPUT_SCHEMA_TYPE_HINT, lib_name, fn_name, method)
        end
      end
    end
  end
  return nil
end

local function mcp_library_hint(libs, code, err)
  if not libs or #libs == 0 then
    return ""
  end
  local function help_call(lib_name, fn_name)
    return string.format('library_help({ library_name: "%s", function_name: "%s" })', lib_name, fn_name)
  end

  local allow_import_scan = not is_obj_or_str_tok_err(err) and has_statement_import(js_syntax_lexes(code, err))
  local mcp_wires = {}

  for _, lib in ipairs(libs) do
    local lib_name = identifier_alias(lib.name)
    if lib_name then
      local tried_import = (allow_import_scan and code:match("import%s+" .. lib_name))
        or code:find("require('" .. lib_name .. "'", 1, true)
        or code:find('require("' .. lib_name .. '"', 1, true)
      if tried_import then
        return string.format(
          "\n\nHint: '%s' is an external library already injected as a global object in this sandbox. DO NOT import or require it; call its functions directly via `await %s.<function>({ ... })`. Use `%s` to inspect its available functions.",
          lib_name,
          lib_name,
          help_call(lib_name, "...")
        )
      end
      for _, fn in ipairs(lib.functions or {}) do
        local name_str = type(fn) == "table" and fn.name or fn
        local fn_name = identifier_alias(name_str) or name_str
        if fn_name then
          mcp_wires[lib_name .. "__" .. fn_name] = { lib = lib_name, fn = fn_name }
          mcp_wires[lib.name .. "__" .. name_str] = { lib = lib_name, fn = fn_name }
        end
      end
    end
  end

  if err:find("^parse error:") or err:find("SyntaxError", 1, true) or err:find("ReferenceError:", 1, true) then
    return ""
  end

  local schema_err = is_schema_mcp_err(err)
  local tool_prefix = err:match("^runtime error: Error: ([%a_][%w_%-]*):")
  if tool_prefix then
    local matched = schema_err and mcp_wires[tool_prefix] or nil
    if not matched then
      return ""
    end
    return string.format(MCP_CALL_ERR_HINT, matched.lib, help_call(matched.lib, matched.fn))
  end

  if err:find("TypeError: not a function", 1, true) then
    local schema_type_hint = output_schema_type_hint(libs, code, err)
    if schema_type_hint then
      return schema_type_hint
    end
  end

  for _, lib in ipairs(libs) do
    local lib_name = identifier_alias(lib.name)
    if lib_name then
      local known_fns = {}
      for _, fn in ipairs(lib.functions or {}) do
        local name_str = type(fn) == "table" and fn.name or fn
        local fn_name = identifier_alias(name_str) or name_str
        if fn_name then
          known_fns[fn_name] = true
          local wire = lib_name .. "__" .. fn_name
          local raw_wire = lib.name .. "__" .. name_str
          if schema_err and (err:find(wire, 1, true) or err:find(raw_wire, 1, true)) then
            return string.format(MCP_CALL_ERR_HINT, lib_name, help_call(lib_name, fn_name))
          end
        end
      end
      if err:find("TypeError: not a function", 1, true) then
        local fn_call = js_stack_line_calls(code, err, lib_name, known_fns)
        if fn_call then
          return string.format(MCP_CALL_ERR_HINT, lib_name, help_call(lib_name, fn_call))
        end
      end
    end
  end
  return ""
end

local opts = maki.api.register_options(output_limits.extend({
  timeout_secs = {
    default = 30,
    min = 5,
    desc = "Script execution time budget in seconds; waiting on tool calls does not count. A call's `timeout` param overrides it.",
  },
  tool_timeout_secs = {
    default = 300,
    min = 5,
    desc = "Default timeout in seconds for a child tool call inside code_execution when neither the tool call nor an outer script `timeout` sets one.",
  },
  max_memory_mb = { default = 50, min = 10, desc = "Memory limit for the sandbox (MB)." },
}))

local function new_view(ctx, buf)
  return ToolView.new(buf, { max_lines = ctx:tool_output_lines().code_execution or 3 })
end

-- One body builder for every path (start preview, handler, restore), so the
-- script renders the same no matter which lifecycle callbacks ran. The
-- header is always rebuilt from scratch; nothing mutates existing lines.
local function body_source(input)
  if type(input.vars) == "table" and next(input.vars) ~= nil then
    local vars_json = maki.json.encode(input.vars)
    if vars_json then
      return "const vars = " .. vars_json .. ";\n" .. input.code
    end
  end
  return input.code
end

local function build_body(ctx, code)
  local lines = maki.split(code:gsub("\n+$", ""), "\n")
  local hl
  local buf = maki.ui.buf()
  local view = new_view(ctx, buf)

  local function header()
    local total = #lines
    local shown = view.expanded and total or math.min(total, MAX_SCRIPT_LINES)
    local fmt = ToolView.line_nr_fmt(shown) .. " "
    local out = {}
    for i = 1, shown do
      local spans = { { string.format(fmt, i), "line_nr" } }
      for _, seg in ipairs(hl and hl[i] or { { lines[i] } }) do
        spans[#spans + 1] = seg
      end
      out[#out + 1] = spans
    end
    if shown < total then
      out[#out + 1] = { { "... (" .. (total - shown) .. " lines) (click to expand)", "dim" } }
    end
    return out
  end

  view:set_header(header())
  -- Flip the flag directly: `toggle` would flush the old header first, and
  -- each flush walks every line of a script this long.
  buf:on("click", function()
    view.expanded = not view.expanded
    view:set_header(header())
  end)

  local function highlight()
    local highlighted = maki.ui.highlight(table.concat(lines, "\n"), "js")
    if highlighted then
      hl = highlighted
      view:set_header(header())
    end
  end
  return buf, view, highlight
end

local function common_description_parts(batch_disabled, mcp_lib_names)
  local use_prefix = batch_disabled and "Use for parallel/batch calls (the batch tool is disabled; use gather), "
    or "Use for "
  local concurrency_label = batch_disabled and "Concurrency / Batch execution" or "Concurrency"
  local batch_note = batch_disabled
      and " The batch tool is disabled; use code_execution with `await gather(...)` to run multiple independent tool calls concurrently (replacing batch)."
    or ""
  local concurrency = string.format(
    "- %s: `const [a, b] = await gather(read({ path: 'a.rs', offset: 1, limit: 100 }), grep({ pattern: String.raw`fn\\(` }))` (close `gather(...)` with `)`, not `])`; or use `Promise.all` / `Promise.allSettled`). `gather(...)` keeps sibling results, returning `[ERROR] ...` for any failed slot.%s",
    concurrency_label,
    batch_note
  )
  local single_call = batch_disabled
      and "- NEVER use as a proxy or wrapper for a single tool call. If no code logic, chaining, or output filtering is needed, invoke the tool directly (batching 2+ independent calls via gather is allowed when batch is disabled)."
    or "- NEVER use as a proxy or wrapper for a single tool call. If no code logic, chaining, or output filtering is needed, invoke the tool directly."

  local mcp_line = ""
  if mcp_lib_names and #mcp_lib_names > 0 then
    mcp_line = string.format(
      "\n- Pre-bound external libraries: %s (injected as global objects — DO NOT import or require, call directly via `await <lib>.<fn>({ ... })`). Functions that declare an output schema return an object/array directly (no `JSON.parse` needed); others return strings.",
      table.concat(mcp_lib_names, ", ")
    )
  end

  return use_prefix, concurrency, mcp_line, single_call
end

local function build_description(batch_disabled, mcp_lib_names)
  local use_prefix, concurrency, mcp_line, single_call = common_description_parts(batch_disabled, mcp_lib_names)

  return ([[Execute JavaScript in an embedded QuickJS sandbox — NOT a full Node.js runtime.

Purpose:
- %schained/dependent tool calls and filtering/processing results, e.g. filtering tool output. **DRAMATICALLY** cheaper than sequential tool calls!
- Exclusively for orchestrating and chaining the available async tool functions listed below (such as `read`, `grep`, `bash`, `edit`).
- For heavy data analysis, npm/Python packages, or full runtime features: DO NOT execute them here. Run scripts on the host system via the `bash` tool instead.

Execution Model & Globals:
- Write standard JavaScript with top-level `await`. Output results via `console.log(...)`, `return`, or a final expression.
- All built-in tools are async globals taking a single options object and returning strings: `const result = await read({ path: 'file.txt', offset: 1, limit: 100 })`.
- `grep` takes a Rust regex: escape literal `(`, `)`, `[`, `]`, `{`, `}` with `\`. Inside `code_execution`, pass patterns via `vars` (e.g. `vars.pat`) or wrap them in `String.raw` (e.g. ``grep({ pattern: String.raw`foo\(|bar\{` })``) so JS keeps backslashes; in JSON tool arguments, backslashes inside `String.raw` or `vars` must still be written `\\` (otherwise JSON decodes `\b`/`\t` before JS runs).
- Tool results are complete. Only what you print/return is capped.
%s
- Built-in globals (no import needed): `vars` (optional JSON object from the tool's `vars` parameter, `{}` when omitted — pass complex regexes, shell commands, template strings with `${...}`, or multiline strings here to avoid nested JS escaping and template interpolation), `fs` (`readFileSync`, `writeFileSync`, `appendFileSync`, `readdirSync`, `statSync`, `existsSync`, `mkdirSync` — UTF-8 only; prefer `fs.existsSync(path)` over `read` to check existence), `path` (`join`, `resolve`, `dirname`, `basename`, `extname`, `normalize`, `relative`, `isAbsolute`), `env` / `process.env` (safe subset), `process.cwd()`, `gather`, `sleep(ms)`, `console.log` / `print`. `require('fs')` and `require('path')` also work.%s
- Fresh sandbox each run: no state persists between executions.
%s
- NOT a thinking scratchpad. Reason in your response text.]]):format(use_prefix, concurrency, mcp_line, single_call)
end

local description = build_description(false, nil)

local schema = {
  type = "object",
  required = { "code" },
  additionalProperties = false,
  properties = {
    code = {
      type = "string",
      description = "JavaScript code with top-level await. Tools return strings, take an options object, and MUST be awaited: `const result = await read({ path: '/file', offset: 1, limit: 100 })`.",
    },
    vars = {
      type = "object",
      description = "Optional JSON object bound as global `vars` before `code` runs. Pass complex regexes, shell commands, template strings with `${...}`, or multiline strings here (e.g. `vars.cmd`, `vars.pat`) to avoid nested JS escaping and template interpolation.",
    },
    timeout = {
      type = "integer",
      description = "Script execution budget in seconds, excluding time awaiting tools. Omit for the configured budget.",
    },
  },
}

local examples = {
  {
    code = [[const [definitions, callers] = await gather(
  grep({ pattern: String.raw`fn parse_config\(`, glob: '*.rs', limit: 5 }),
  grep({ pattern: String.raw`parse_config\(`, glob: '*test*.rs', limit: 5 })
);
console.log(definitions, callers);]],
  },
  {
    code = [[const content = await webfetch({ url: 'https://example.com/docs' });
for (const line of content.split('\n')) {
  if (line.toLowerCase().includes('auth')) console.log(line);
}]],
  },
}

-- Shared predicate for describe and handler so advertised == callable.
-- The interpreter is a calling convention, not a capability grant: a read-only
-- subagent must not reach edit/write through the sandbox.
local function interpreter_tools(tools, audience, workflow)
  local out = {}
  for _, t in ipairs(tools) do
    local aud = {}
    for _, a in ipairs(t.audiences) do
      aud[a] = true
    end
    if aud[audience] and (aud.interpreter or (workflow and aud.workflow)) then
      t.workflow_only = not aud.interpreter
      out[#out + 1] = t
    end
  end
  return out
end

local function sandbox_schema(t)
  local schema = t.schema
  if not schema or not schema.properties then
    return schema
  end
  local hidden = t.background_params
  if not hidden or #hidden == 0 then
    return schema
  end
  local properties = {}
  for name, prop in pairs(schema.properties) do
    if not table.find(hidden, name) then
      properties[name] = prop
    end
  end
  return {
    type = schema.type,
    required = schema.required,
    properties = properties,
  }
end

local function signature(t)
  local shown = sandbox_schema(t)
  local schema_props = (shown and shown.properties) or {}
  local required = {}
  for _, r in ipairs((shown and shown.required) or {}) do
    required[r] = true
  end
  local names = {}
  for pname in pairs(schema_props) do
    names[#names + 1] = pname
  end
  table.sort(names, function(a, b)
    local ra, rb = required[a] or false, required[b] or false
    if ra ~= rb then
      return ra
    end
    return a < b
  end)
  local params = {}
  for _, pname in ipairs(names) do
    local ptype = JS_TYPES[schema_props[pname].type] or "any"
    params[#params + 1] = required[pname] and (pname .. ": " .. ptype) or (pname .. "?: " .. ptype)
  end
  local arg_sig = #params > 0 and ("{ " .. table.concat(params, ", ") .. " }") or ""
  return "- " .. (t.alias or t.name) .. "(" .. arg_sig .. ") -> Promise<string>"
end

-- Keep cheap: runs on every request build. get_tools skips descriptions
-- to avoid recursion from describe callbacks.
local function describe(dctx)
  local mcp_lib_names = {}
  if dctx.mcp and dctx.mcp_libraries and #dctx.mcp_libraries > 0 then
    for _, lib in ipairs(dctx.mcp_libraries) do
      local lib_name = identifier_alias(lib.name) or lib.name
      table.insert(mcp_lib_names, lib_name)
    end
  end
  local batch_disabled = not tool_filter.matches("batch", dctx)
  local base_desc = build_description(batch_disabled, mcp_lib_names)
  local parts = { base_desc, JS_TOOLS_HEADER }
  local has_workflow_only, gated = false, {}
  -- Ask as if workflow were on, then hold back what it would unlock: those
  -- names are listed as not callable, so the model stops trying them.
  for _, t in ipairs(interpreter_tools(maki.api.get_tools(), dctx.audience, true)) do
    if tool_filter.matches(t.name, dctx, t.alias) then
      if t.workflow_only and not dctx.workflow then
        gated[#gated + 1] = t.name
      else
        has_workflow_only = has_workflow_only or t.workflow_only
        parts[#parts + 1] = signature(t) .. "\n"
      end
    end
  end
  if has_workflow_only then
    parts[#parts + 1] = JS_WORKFLOW_TOOLS_NOTE
  end
  if #gated > 0 then
    parts[#parts + 1] = WORKFLOW_OFF_NOTE:format(table.concat(gated, ", "))
  end
  if dctx.mcp and dctx.mcp_libraries and #dctx.mcp_libraries > 0 then
    local lines = {
      "\nExternal libraries (pre-bound global objects, callable in JavaScript via `await <library_name>.<function_name>({ ... })`; DO NOT import or require):",
    }
    for _, lib in ipairs(dctx.mcp_libraries) do
      local lib_name = identifier_alias(lib.name) or lib.name
      local desc = (lib.description and #lib.description > 0) and lib.description or "(no description)"
      local fn_names = {}
      local seen = {}
      for _, fn in ipairs(lib.functions or {}) do
        local fn_name = identifier_alias(fn) or fn
        if not seen[fn_name] then
          seen[fn_name] = true
          fn_names[#fn_names + 1] = fn_name
        end
      end
      local fns = #fn_names > 0 and table.concat(fn_names, ", ") or "(none)"
      table.insert(lines, string.format("- %s: %s\n  functions: %s", lib_name, desc, fns))
    end
    table.insert(
      lines,
      'Use `library_help({ library_name: "...", function_name: "..." })` to inspect parameter schemas and function documentation. Always inspect unfamiliar external library functions with library_help before calling them for the first time.\n'
    )
    parts[#parts + 1] = table.concat(lines, "\n")
  end
  return table.concat(parts)
end

-- Publishes the script before the permission prompt paints. Highlight is
-- awaited inline: an async task from here could outlive ToolDone on fast
-- auto-allowed runs and bake a stale script-only snapshot.
local function start(input, ctx)
  local buf, _, highlight = build_body(ctx, body_source(input))
  ctx:live_buf(buf)
  highlight()
end

local function hooked(slot_names)
  local slots = maki.api.get_slots()
  for _, name in ipairs(slot_names) do
    if slots[name] and #slots[name].fillers > 0 then
      return true
    end
  end
  return false
end

-- `open()` rides on the read and write tools, so hooks, plugins that replace
-- them, permission prompts, the file lock and plan mode all still apply. The
-- read tool numbers and caps lines, so we ask it for one line just to get its
-- yes and record the read, then take the real content straight from disk.
-- A read hook may have pointed that check at another file, so while one is
-- installed we refuse rather than read the path it steered away from.
-- A replacement write tool without `append` would drop the flag and overwrite
-- the file, so appends are refused there.
-- Metadata and listings (inspect) remain available to the sandbox even when
-- the list_dir tool itself is disabled or hidden from the model, since `fs`
-- inspection is a core interpreter capability. mkdir looks before it creates,
-- so mkdir also needs `inspect`.
local function shell_hint(tools, bash_text, powershell_text)
  if not tools.bash and tools.powershell then
    return powershell_text
  end
  return bash_text
end

local function file_access(tools, schemas, ctx)
  local files = {}
  if tools.read then
    files.read = function(path)
      if hooked(READ_INPUT_SLOTS) then
        return nil, OPEN_READ_HOOKED_ERR
      end
      local _, err = tools.read({ path = path, offset = 1, limit = OPEN_READ_CHECK_LINES })
      if err then
        return nil, err
      end
      return maki.fs.read(maki.fs.abspath(path))
    end
  end
  if tools.write then
    local can_append = (schemas.write.properties or {}).append ~= nil
    files.write = function(path, content, append)
      if append and not can_append then
        return nil, OPEN_APPEND_UNSUPPORTED_ERR
      end
      return tools.write({ path = path, content = content, append = append })
    end
    files.mkdir = function(path, parents)
      local _, err = ctx:can_write(path)
      if err then
        return nil, err .. shell_hint(tools, MKDIR_BASH_HINT, MKDIR_POWERSHELL_HINT)
      end
      return maki.fs.mkdir(path, { parents = parents })
    end
  end
  files.inspect = function()
    if hooked(LIST_INPUT_SLOTS) then
      return nil, INSPECT_HOOKED_ERR
    end
    return true
  end
  return files
end

local function pick_error_hint(libs, tools, code, err)
  local mcp_hint = mcp_library_hint(libs, code, err)
  if mcp_hint ~= "" then
    return mcp_hint
  end
  local syntax = js_syntax_hints(code, err)
  if syntax ~= "" then
    return syntax
  end
  local template_interp = js_template_interp_hint(code, err)
  if template_interp ~= "" then
    return template_interp
  end
  local missing_global = js_missing_global_hint(tools, err)
  if missing_global ~= "" then
    return missing_global
  end
  local runtime = js_runtime_hints(err)
  if runtime ~= "" then
    return runtime
  end
  return code:find(JS_PROMISE_ALL, 1, true) and GATHER_HINT or ""
end

-- Where a run that outgrew its reply keeps the lines the reply cut. nil when
-- there is no session to keep it under.
local function spill_path(ctx)
  local session = ctx:session_id()
  local call_id = ctx:tool_use_id()
  if not session or not call_id then
    return nil
  end
  local dir, dir_err = maki.session.data_dir({ session = session })
  if not dir then
    maki.log.warn("code_execution: no output log: " .. tostring(dir_err))
    return nil
  end
  return maki.fs.joinpath(dir, call_id:gsub("[^%w_%-]", "_") .. LOG_EXT)
end

local function handler(input, ctx)
  local started_at = os.time()
  local timeout = input.timeout or opts.timeout_secs

  local buf, view, highlight = build_body(ctx, body_source(input))
  ctx:live_buf(buf)
  maki.async.run(highlight)

  view:append({ { "Waiting for output...", "dim" } })

  local max_lines, max_bytes = output_limits.resolve(opts, ctx)

  local waiting = true
  local collected = output_limits.collector(max_lines, max_bytes)
  -- The output callback cannot yield, so a run that outgrows its reply keeps
  -- every line here and the file is written once the run has returned. The
  -- collector drops the middle, so it cannot be the copy the file is made from.
  local log = nil
  local function show(line)
    if waiting then
      waiting = false
      view:clear()
    end
    if log or not collected:fits(#line) then
      if not log then
        log = output_log.open()
        local kept = collected:newest()
        if #kept > 0 then
          log:push(table.concat(kept, "\n") .. "\n")
        end
      end
      log:push(line .. "\n")
    end
    collected:append(line)
    view:append(line)
  end

  -- Every sandbox tool call, so the compact row can show one child per call
  -- the way batch does. Concurrent calls append in dispatch order, which need
  -- not be the script's. The body keeps the script and stdout; these records
  -- travel in `state` only.
  local calls = {}
  local state = { calls = calls }

  -- Memoized, because a cancel reaches us twice: once through the hook and
  -- again as the interpreter's error, and the view is painted only once.
  local cut_reply
  local function cut(reason)
    if not cut_reply then
      cut_reply = partial.cut(view, collected:result(), reason, timeout, started_at)
      cut_reply.state = state
    end
    return cut_reply
  end

  -- Only for a handler still parked when the host gives up on it: normally
  -- the interpreter sees the cancel and we return the partial reply below.
  maki.async.on_cancel(function(reason)
    ctx:finish(cut(reason))
  end)

  -- Registry, MCP and host tools in one list, already filtered by
  -- `disabled_tools`, each entry carrying the audience of the tool a call to
  -- that name would really reach.
  local callable, callable_err = maki.agent.callable_tools(ctx)
  if callable_err then
    return { llm_output = CALLABLE_TOOLS_ERR .. callable_err, is_error = true }
  end

  local tools, schemas = {}, {}
  for _, t in ipairs(interpreter_tools(callable, ctx:audience(), ctx:workflow())) do
    local bind, name = t.alias or t.name, t.name
    if bind:match(JS_IDENTIFIER) then
      schemas[bind] = sandbox_schema(t) or {}
      local hidden = t.background_params
      tools[bind] = function(tool_input)
        if hidden and type(tool_input) == "table" then
          for _, name in ipairs(hidden) do
            tool_input[name] = nil
          end
        end
        local record = {
          tool = name,
          params = type(tool_input) == "table" and tool_input or nil,
          status = CALL_RUNNING,
        }
        calls[#calls + 1] = record
        local call_started = maki.uv.hrtime()
        local function annotate(ann)
          local sep = ANNOTATION_SEP
          if record.annotation and (sep .. record.annotation .. sep):find(sep .. ann .. sep, 1, true) then
            return
          end
          record.annotation = record.annotation and (record.annotation .. sep .. ann) or ann
        end
        local function settle(is_error)
          record.status = is_error and CALL_ERROR or CALL_SUCCESS
          record.duration_ms = math.floor((maki.uv.hrtime() - call_started) / NANOS_PER_MILLISECOND)
        end
        local call_opts
        if t.workflow_only then
          call_opts = {}
        else
          -- The script clock stops while a tool call is awaited. Child tools keep
          -- their own default timeout unless overridden explicitly or relaxed by
          -- an outer script timeout, with `opts.tool_timeout_secs` as backstop.
          local explicit = type(tool_input) == "table" and tonumber(tool_input.timeout) or nil
          if explicit then
            call_opts = { timeout = explicit }
          elseif input.timeout and input.timeout > opts.timeout_secs then
            call_opts = { timeout = input.timeout }
          else
            call_opts = { timeout = opts.tool_timeout_secs }
          end
        end
        call_opts.annotation_marks_caller = true
        call_opts.on_annotation = annotate
        call_opts.on_usage = function(usage)
          record.usage = usage
        end
        call_opts.on_done = function(done)
          settle(done.is_error)
        end
        local out, call_err = maki.agent.call_tool(ctx, name, tool_input, call_opts)
        if record.status == CALL_RUNNING then
          settle(call_err ~= nil)
        end
        if call_err and name == GREP_TOOL_NAME then
          call_err = call_err .. js_grep_quote_escape_hint(input.code, tool_input, call_err)
        end
        return out, call_err
      end
    end
  end

  local preamble_parts = {}
  if input.vars ~= nil then
    if type(input.vars) ~= "table" then
      return { llm_output = "error: vars must be an object", is_error = true }
    end
    local vars_json, enc_err = maki.json.encode(input.vars)
    if not vars_json then
      return { llm_output = "error: invalid vars: " .. tostring(enc_err), is_error = true }
    end
    local vars_literal, lit_err = maki.json.encode(vars_json)
    if not vars_literal then
      return { llm_output = "error: invalid vars: " .. tostring(lit_err), is_error = true }
    end
    table.insert(preamble_parts, string.format("globalThis.vars = JSON.parse(%s);\n", vars_literal))
  else
    table.insert(preamble_parts, "globalThis.vars = {};\n")
  end
  local libs = maki.agent.mcp_libraries(ctx)
  if libs and #libs > 0 then
    local ns_lines = {}
    for _, lib in ipairs(libs) do
      local lib_name = identifier_alias(lib.name)
      if lib_name then
        table.insert(ns_lines, string.format("globalThis.%s = {};\n", lib_name))
        for _, fn in ipairs(lib.functions or {}) do
          local raw_fn_name = fn.name
          local fn_name = identifier_alias(raw_fn_name) or raw_fn_name
          if fn_name then
            local raw_wire = lib.name .. "__" .. raw_fn_name
            local wire_alias = identifier_alias(raw_wire)
            local wire = (tools[raw_wire] and raw_wire)
              or (wire_alias and tools[wire_alias] and wire_alias)
              or (lib_name .. "__" .. fn_name)
            if tools[wire] then
              if fn.schema then
                schemas[wire] = fn.schema
              end
              -- A declared output schema means the result is JSON: decode it in
              -- the sandbox so scripts work with objects, not strings. The raw
              -- tool keeps its string contract for the host.
              if fn.output_schema then
                local raw_alias = "_raw_" .. wire
                table.insert(ns_lines, string.format("const %s = %s;\n", raw_alias, wire))
                table.insert(
                  ns_lines,
                  string.format(
                    "globalThis.%s = async (o) => { const s = await %s(o); try { return JSON.parse(s); } catch { return s; } };\n",
                    wire,
                    raw_alias
                  )
                )
              end
              table.insert(ns_lines, string.format("globalThis.%s.%s = %s;\n", lib_name, fn_name, wire))
              if raw_fn_name ~= fn_name then
                table.insert(ns_lines, string.format("globalThis.%s[%q] = %s;\n", lib_name, raw_fn_name, wire))
              end
            end
          end
        end
      end
    end
    table.insert(preamble_parts, table.concat(ns_lines))
  end

  local result, err = maki.interpreter.run(input.code, {
    timeout = timeout,
    max_memory_mb = opts.max_memory_mb,
    preamble = table.concat(preamble_parts),
    on_output = show,
    tools = tools,
    files = file_access(tools, schemas, ctx),
  })

  if err then
    if err == CANCELLED_ERR then
      return cut("cancelled")
    end
    if err:find(TIME_LIMIT_SUBSTR, 1, true) then
      local reply = cut("timeout")
      if input.code:match("%f[%w_$]sleep%s*%(") then
        reply.llm_output = reply.llm_output .. JS_SLEEP_TIMEOUT_HINT:format(timeout)
      end
      return reply
    end
    if waiting then
      view:clear()
    end
    err = shell_hint(tools, err, (err:gsub(REMOVAL_BASH, REMOVAL_POWERSHELL, 1)))
    view:append_text(err)
    view:finish()
    local hint = pick_error_hint(libs, tools, input.code, err)
    return {
      llm_output = output_limits.cut_middle(err .. hint, max_lines, max_bytes),
      is_error = true,
      body = buf,
      state = state,
    }
  end

  if result.output then
    show("return: " .. result.output)
  end

  -- Every line already went through `show`, so the collector holds the
  -- reply and a finished run keeps its tail just like a cut one. Full mode
  -- promises the whole output, so a cut there is an error.
  local over_full_limit = not max_bytes and collected:truncated()
  local llm_output = collected:result()
  if llm_output == "" then
    llm_output = NO_OUTPUT
    view:clear()
    view:append({ { "No output", "dim" } })
  elseif over_full_limit then
    llm_output = llm_output .. "\n" .. output_limits.FULL_LIMIT_NOTE
  end
  if log then
    local path = spill_path(ctx)
    local saved, save_err = path and log:flush(path)
    if saved then
      local first, last = collected:gap()
      if first then
        llm_output = llm_output .. "\n" .. READ_GAP:format(first, last, first)
      end
      local log_line = FULL_OUTPUT_LINE:format(path)
      view:append({ { log_line, "dim" } })
      llm_output = llm_output .. "\n" .. log_line
    elseif path then
      maki.log.warn(("code_execution: cannot write %s: %s"):format(path, tostring(save_err)))
    end
  end
  view:finish()

  return { llm_output = llm_output, is_error = over_full_limit, body = buf, state = state }
end

local function header(input)
  local lines = select(2, input.code:gsub("\n", "\n")) + 1
  if type(input.vars) == "table" and next(input.vars) ~= nil then
    return lines .. " lines · vars"
  end
  return lines .. " lines"
end

local function restore(input, output, is_error, ctx)
  local buf, view, highlight = build_body(ctx, body_source(input))
  local st = ctx:state()
  if st and type(st.calls) == "table" then
    for _, record in ipairs(st.calls) do
      if record.status == CALL_RUNNING then
        record.status = CALL_ERROR
      end
    end
  end
  if is_error then
    view:append(output)
  elseif output == NO_OUTPUT then
    view:append({ { "No output", "dim" } })
  else
    view:append_text(output)
  end
  view:finish()
  highlight()
  return buf
end

maki.api.register_tool({
  name = "code_execution",
  description = description,
  describe = describe,
  schema = schema,
  examples = examples,
  kind = "execute",
  audiences = { "main", "research_sub", "general_sub" },
  start_annotation = { field = "timeout", kind = "timeout" },
  start = start,
  handler = handler,
  header = header,
  restore = restore,
})
