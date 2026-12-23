local ToolView = require("maki.tool_view")
local shorten_path = require("maki.shorten_path")
local truncate = require("maki.truncate")
local output_limits = require("maki.output_limits")

local HIGHLIGHT_CONTEXT_LINES = 200
local INDEX_MARKER_RESERVE_BYTES = 64
local INDEX_WRAPPER_RESERVE_LINES = 8
local CUT_NOTE = "\n\nLines cut at %d bytes, the `...` at their end is not in the file: %s"
local CUT_NOTE_ITEM = "%d (%d bytes)"
local CUT_NOTE_MORE = " and %d more"
local CUT_NOTE_WHOLE_LINE = " Read one alone (limit=1) for up to %d bytes of it."
local CUT_NOTE_MAX_LINES = 5

-- Anthropic rejects images over 5MB base64; 3MB raw is ~4MB encoded,
-- which leaves headroom.
local MAX_RAW_BYTES = 3 * 1024 * 1024
-- Anthropic downscales anything over 1568px on the long edge server-side
-- anyway, so ship fewer bytes and do it here.
local MAX_EDGE = 1568
-- Refuse absurdly large files up front; maki.image.decode also enforces a
-- host-side pixel cap against decode bombs.
local MAX_IMAGE_BYTES = 50 * 1024 * 1024

local MEDIA_TYPES = {
  png = "image/png",
  jpeg = "image/jpeg",
  gif = "image/gif",
  webp = "image/webp",
}
local MAX_AUDIO_URL_BYTES = 50 * 1024 * 1024
-- Use the shortest prefix here. The decoder checks the actual MIME and encoded length.
local MAX_AUDIO_BYTES = 3 * math.floor((MAX_AUDIO_URL_BYTES - #"data:audio/wav;base64,") / 4)
local PROBE_BYTES = 512
local IMAGE_EXT = { png = true, jpeg = true, jpg = true, gif = true, webp = true }
local AUDIO_EXT = { wav = true, mp3 = true, m4a = true, webm = true, ogg = true }
local LIMIT_HINT =
  "Use limit=0 to request the remaining lines. Compact mode may shorten the output. Use a small positive limit for a slice."

local DESCRIPTION = [[Read text, images (PNG, JPEG, GIF, WebP) or audio (WAV, MP3, M4A, WebM, Ogg).
- Images and audio require model support. Call read directly with path only. The entire file is used. Oversized images are downscaled; animated images may lose all but the first frame. Audio must fit 20 minutes and a 50 MiB data URL.
- Text requires limit and returns numbered lines (1-based). For large files, locate the relevant section by search or structure first. Read a useful window and follow truncation offsets.
- In compact mode a large or zero limit may return an index at line 1 or a shorter excerpt. Use a smaller limit for source lines.
- Reuse visible content. Reread if the file changed, output was incomplete or the content left context. Avoid existence probes.]]

local opts = maki.api.register_options(output_limits.extend({
  max_line_bytes = { default = 500, min = 80, desc = "Truncate lines the model sees at this many bytes." },
  max_single_line_bytes = {
    default = 8192,
    min = 80,
    desc = "Truncate a line read alone (`limit=1`) at this many bytes, so the model can read a long line in full.",
  },
  elision_threshold = { default = 400, min = 50, desc = "File line threshold above which full reads are truncated." },
  elision_lines = { default = 200, min = 20, desc = "Number of lines to return when a large file read is truncated." },
}))

local function read_view_opts(ctx)
  local tol = ctx:tool_output_lines()
  return { max_lines = (tol and tol.read) or 0, keep = "head" }
end

local function apply_highlights(view, lines, ext, prefix)
  local opts = prefix and { prefix = prefix } or nil
  local ok, highlighted = pcall(maki.ui.highlight, table.concat(lines, "\n"), ext, opts)
  if not ok or not highlighted then
    return
  end
  for i, hl_spans in ipairs(highlighted) do
    local plain = view.all_lines[i]
    if not plain then
      break
    end
    view:update_line(i, { plain[1], table.unpack(hl_spans) })
  end
  view:flush()
end

-- We also read some lines above `start`, so the highlighter knows when the
-- window opens inside a block comment or a string. Everything comes from one
-- `read_lines` call, so the window, its context and the total always agree.
-- Lines arrive already cut to `max_line_bytes`, so even a huge file or line
-- never fills the Lua heap that all plugins share.
local function read_window(path, start, limit, count, ctx, max_line_bytes)
  local first = math.max(start - HIGHLIGHT_CONTEXT_LINES, 1)
  local context_len = start - first
  local page, err = maki.fs.read_lines(path, {
    offset = first,
    limit = limit and context_len + limit,
    max_line_bytes = max_line_bytes or output_limits.line_bytes(opts, ctx),
    count = count,
  })
  if not page then
    return nil, err
  end
  local lines = page.lines
  local cut = {}
  for _, entry in ipairs(page.cut) do
    if entry.line >= start then
      cut[#cut + 1] = entry
    end
  end
  return {
    lines = table.move(lines, context_len + 1, #lines, 1, {}),
    cut = cut,
    total = page.total,
    context = table.concat(lines, "\n", 1, math.min(context_len, #lines)),
  }
end

local function build_file_view(lines, start_line, total_lines, path, ctx, prefix)
  local buf = maki.ui.buf()
  local view = ToolView.new(buf, read_view_opts(ctx))
  local nr_fmt = ToolView.line_nr_fmt(start_line + #lines - 1) .. " "

  for i, line in ipairs(lines) do
    view:append({ { string.format(nr_fmt, start_line + i - 1), "line_nr" }, { line } })
  end

  local trunc_start = start_line + #lines
  if trunc_start <= total_lines then
    view:append({
      {
        string.format(
          "... Truncated %d lines. Use offset=%d to read further.",
          total_lines - trunc_start + 1,
          trunc_start
        ),
        "dim",
      },
    })
  end

  view:finish()

  local view_opts = read_view_opts(ctx)
  local max_lines = view_opts.max_lines
  local ext = path:match("%.([^%.]+)$") or ""
  local highlighted = false
  local function trigger_highlight()
    if ext ~= "" and not highlighted then
      highlighted = true
      maki.async.run(function()
        pcall(apply_highlights, view, lines, ext, prefix)
      end)
    end
  end

  buf:on("click", function()
    view:toggle()
    if view.expanded then
      trigger_highlight()
    end
  end)

  if max_lines > 0 then
    trigger_highlight()
  end
  return buf
end

-- A negative offset counts back from the last line, so the file is counted
-- first. One past the start of the file still means line 1, like `tail`.
local function first_line(path, offset, ctx)
  offset = math.floor(offset)
  if offset >= 0 then
    return math.max(offset, 1)
  end
  local page, err = maki.fs.read_lines(path, {
    limit = 1,
    max_line_bytes = output_limits.line_bytes(opts, ctx),
  })
  if not page then
    return nil, err
  end
  return math.max(page.total + offset + 1, 1)
end

local function format_warning_header(path, total_lines, limit, start, shown)
  return string.format(
    "Note: '%s' has %d lines. Compact read (limit=%d): showing lines %d-%d.\n\n",
    shorten_path(path),
    total_lines,
    limit,
    start,
    start + shown - 1
  )
end

local function format_trunc_footer(trunc_start, total_lines)
  return string.format(
    "\n\n...\n\nTruncated lines: %d-%d. Use offset=%d to read further.",
    trunc_start,
    total_lines,
    trunc_start
  )
end

local function cap_lines_to_bytes(lines, start, total_lines, max_output_bytes, header_fn)
  if not max_output_bytes or #lines == 0 then
    return lines
  end
  local nr_fmt = ToolView.line_nr_fmt(start + #lines - 1) .. ": %s"
  local body_bytes = 0
  local kept = 0
  for i, line in ipairs(lines) do
    local formatted_len = #string.format(nr_fmt, start + i - 1, line)
    body_bytes = body_bytes + formatted_len + (i > 1 and 1 or 0)
    local header_bytes = header_fn and #header_fn(i) or 0
    if body_bytes + header_bytes > max_output_bytes then
      break
    end
    local footer_bytes = (start + i <= total_lines) and #format_trunc_footer(start + i, total_lines) or 0
    if body_bytes + header_bytes + footer_bytes <= max_output_bytes then
      kept = i
    end
  end
  -- Keep at least one line so `offset` advances and avoids an infinite retry loop.
  if kept == 0 then
    kept = 1
  end
  if kept < #lines then
    return table.move(lines, 1, kept, 1, {})
  end
  return lines
end

-- The cut itself is only a `...` at the end of the line, which reads like
-- the file's own text once it is copied somewhere else.
local function cut_note(
  cut: { { line: number, bytes: number } },
  max_line_bytes: number,
  whole_line_bytes: number | false
)
  if #cut == 0 then
    return ""
  end
  local items = {}
  for i = 1, math.min(#cut, CUT_NOTE_MAX_LINES) do
    items[i] = CUT_NOTE_ITEM:format(cut[i].line, cut[i].bytes)
  end
  local note = CUT_NOTE:format(max_line_bytes, table.concat(items, ", "))
  if #cut > CUT_NOTE_MAX_LINES then
    note = note .. CUT_NOTE_MORE:format(#cut - CUT_NOTE_MAX_LINES)
  end
  note = note .. "."
  if whole_line_bytes then
    note = note .. CUT_NOTE_WHOLE_LINE:format(whole_line_bytes)
  end
  return note
end

local function maybe_load_instructions(path, ctx)
  local parent = maki.fs.dirname(path)
  if parent and not ctx:is_instruction_file(path) then
    ctx:load_instructions(parent)
  end
end

local function read_file(path, offset, limit, ctx)
  local start, start_err = first_line(path, offset, ctx)
  if not start then
    return { llm_output = "read error: " .. tostring(start_err), is_error = true }
  end
  local max_output_lines, max_output_bytes = output_limits.resolve(opts, ctx)
  local max_lines = limit > 0 and limit or nil
  if max_output_lines then
    max_lines = math.min(max_lines or max_output_lines, max_output_lines)
  end
  local elision_threshold = opts.elision_threshold or 400
  local elision_lines = opts.elision_lines or 200
  local may_elide = ctx:output_mode() ~= "full" and (limit == 0 or limit > elision_threshold)
  if may_elide then
    local window_lines = math.max(elision_threshold, elision_lines)
    max_lines = math.min(max_lines or window_lines, window_lines)
  end
  -- A line read alone is the way to get one the page view cut.
  local max_line_bytes = output_limits.line_bytes(opts, ctx)
  local alone_gets_more = opts.max_single_line_bytes > max_line_bytes
  if limit == 1 and max_line_bytes > 0 and alone_gets_more then
    max_line_bytes = opts.max_single_line_bytes
    alone_gets_more = false
  end

  local window, err = read_window(path, start, max_lines, true, ctx, max_line_bytes)
  if not window then
    return { llm_output = "read error: " .. tostring(err), is_error = true }
  end
  local lines, total_lines = window.lines, window.total

  ctx:record_read(path)

  local remaining_lines = total_lines - start + 1
  local header_fn = nil

  if may_elide and remaining_lines > elision_threshold then
    if start <= 1 and maki.agent and maki.agent.call_tool then
      local index_out, index_err = maki.agent.call_tool(
        ctx,
        "index",
        { path = path },
        { output_mode = ctx:output_mode() }
      )
      if
        index_out
        and not index_err
        and not index_out:find("use the read tool instead", 1, true)
        and #index_out:gsub("%s+", "") > 0
      then
        local header = string.format(
          "Note: '%s' has %d lines. Compact read (limit=%d): structural index with line numbers:\n\n",
          shorten_path(path),
          total_lines,
          limit
        )
        local footer =
          "\n\nHint: Call `read` with `offset` and `limit` to inspect specific sections (e.g. `offset=100, limit=50`), or use `grep` to search."
        local trimmed_index = index_out:gsub("\n+$", "")
        if max_output_lines or max_output_bytes then
          local body_lines = max_output_lines and math.max(max_output_lines - INDEX_WRAPPER_RESERVE_LINES, 1)
          local body_bytes = max_output_bytes
            and math.max(max_output_bytes - #header - #footer - INDEX_MARKER_RESERVE_BYTES, 1)
          trimmed_index = truncate(trimmed_index, body_lines, body_bytes)
        end
        local warning = header .. trimmed_index .. footer
        local over_bytes = max_output_bytes and #warning > max_output_bytes
        local over_lines = max_output_lines and (select(2, warning:gsub("\n", "\n")) + 1) > max_output_lines
        if over_bytes or over_lines then
          warning = truncate(warning, max_output_lines, max_output_bytes)
        end
        local buf = maki.ui.buf()
        local view = ToolView.new(buf, read_view_opts(ctx))
        view:append({
          { string.format("Index skeleton of %s (%d lines):", shorten_path(path), total_lines), "section" },
        })
        for _, s_line in ipairs(maki.split(index_out:gsub("\n+$", ""), "\n")) do
          view:append({ { s_line } })
        end
        view:finish()

        maybe_load_instructions(path, ctx)

        return {
          llm_output = warning,
          body = buf,
          annotation = string.format("index (%d lines)", total_lines),
        }
      end
    end

    if #lines > elision_lines then
      lines = table.move(lines, 1, elision_lines, 1, {})
    end
    header_fn = function(shown)
      return format_warning_header(path, total_lines, limit, start, shown)
    end
  end

  lines = cap_lines_to_bytes(lines, start, total_lines, max_output_bytes, header_fn)
  local warning_header = header_fn and #lines > 0 and header_fn(#lines) or nil

  local parts = {}
  local nr_fmt = ToolView.line_nr_fmt(start + #lines - 1) .. ": %s"
  for i, line in ipairs(lines) do
    parts[#parts + 1] = string.format(nr_fmt, start + i - 1, line)
  end
  local llm_output = (warning_header or "") .. table.concat(parts, "\n")
  if #lines == 0 then
    llm_output = total_lines == 0 and "(empty file)"
      or ("offset %d is past the end of the file (%d lines)"):format(start, total_lines)
  end

  local trunc_start = start + #lines
  if trunc_start <= total_lines then
    llm_output = llm_output .. format_trunc_footer(trunc_start, total_lines)
  end

  local shown_end = start + #lines - 1
  local visible_cut = {}
  for _, entry in ipairs(window.cut) do
    if entry.line <= shown_end then
      visible_cut[#visible_cut + 1] = entry
    end
  end
  llm_output = llm_output .. cut_note(visible_cut, max_line_bytes, alone_gets_more and opts.max_single_line_bytes)

  local shown = #lines
  local annotation = shown < total_lines and string.format("%d of %d lines", shown, total_lines)
    or string.format("%d lines", shown)

  maybe_load_instructions(path, ctx)

  return {
    llm_output = llm_output,
    body = build_file_view(lines, start, total_lines, path, ctx, window.context),
    annotation = annotation,
  }
end

local function format_size(bytes)
  if bytes >= 1024 * 1024 then
    return string.format("%.1fMB", bytes / (1024 * 1024))
  end
  return string.format("%dKB", math.ceil(bytes / 1024))
end

local function caption(path, bytes, width, height, note)
  -- Shortened path, not basename: two screenshot.png in different dirs must
  -- stay distinguishable when several images land in one turn.
  return string.format("[image: %s %s %dx%d%s]", shorten_path(path), format_size(bytes), width, height, note or "")
end

local function fail(msg)
  return { llm_output = msg, is_error = true }
end

local function path_header(path)
  local buf = maki.ui.buf()
  buf:line({ { shorten_path(path or ""), "path" } })
  return buf
end

local function media_kind(head)
  local magic = head:sub(1, 4)
  if magic == "RIFF" then
    local form = head:sub(9, 12)
    if form == "WEBP" then
      return "image"
    elseif form == "WAVE" then
      return "audio"
    end
  end
  if magic == "\137PNG" or head:sub(1, 3) == "\255\216\255" or head:match("^GIF8[79]a") then
    return "image"
  end
  if
    head:sub(1, 5) == "OggS\0"
    or magic == "\026\069\223\163"
    or (head:byte(1) == 0 and head:sub(5, 8) == "ftyp")
    or head:match("^ID3[\002-\004]")
    or head:match("^\255[\224-\255]")
  then
    return "audio"
  end
end

local function load_image(path, bytes)
  local size = buffer.len(bytes)
  local info, probe_err = maki.image.probe(bytes)
  if not info then
    return fail(path .. " is not an image (" .. (probe_err or "unrecognized format") .. ")")
  end
  if not MEDIA_TYPES[info.format] then
    return fail("unsupported image format " .. info.format .. ": only png, jpeg, gif, and webp can be viewed")
  end

  -- Decode fully even on the pass-through path: a corrupt file shipped
  -- undecoded poisons message history and fails every later request.
  local img, decode_err = maki.image.decode(bytes)
  if not img then
    return fail("cannot decode " .. path .. ": " .. (decode_err or "unknown error"))
  end

  if size <= MAX_RAW_BYTES and math.max(info.width, info.height) <= MAX_EDGE then
    return {
      llm_output = caption(path, size, info.width, info.height),
      image = img,
    }
  end

  -- Too big for the API: downscale to fit MAX_EDGE and re-encode. JPEG stays
  -- JPEG (photos recompress far smaller); everything else becomes PNG since
  -- gif/webp encoding isn't supported.
  local resized = math.max(info.width, info.height) > MAX_EDGE
  if resized then
    img = img:resize(MAX_EDGE, MAX_EDGE)
  end

  local out_format = info.format == "jpeg" and "jpeg" or "png"
  local encoded = img:encode(out_format)
  if #encoded > MAX_RAW_BYTES and out_format == "png" then
    -- PNG can stay huge at 1568px (e.g. noisy screenshots); JPEG is the only
    -- remaining lever.
    out_format = "jpeg"
    encoded = img:encode(out_format)
  end
  if #encoded > MAX_RAW_BYTES then
    return fail(
      string.format(
        "%s is too large to view (%s after downscaling; limit %s)",
        path,
        format_size(#encoded),
        format_size(MAX_RAW_BYTES)
      )
    )
  end

  local note = resized and string.format(", downscaled from %dx%d", info.width, info.height) or ", re-encoded"
  -- Animated gif/webp lose their animation when re-encoded.
  if info.format == "gif" or info.format == "webp" then
    note = note .. ", first frame only"
  end

  return {
    llm_output = caption(path, #encoded, img:width(), img:height(), note),
    image = { media_type = MEDIA_TYPES[out_format], data = maki.base64.encode(encoded) },
  }
end

local function load_audio(path, bytes)
  local audio, err = maki.audio.decode(bytes)
  if not audio then
    return fail("cannot decode " .. path .. ": " .. err)
  end
  return {
    audio = audio,
    llm_output = string.format(
      "[audio: %s %s %s %dms]",
      shorten_path(path),
      audio:media_type(),
      format_size(buffer.len(bytes)),
      audio:duration_ms()
    ),
  }
end

local function read_media(path, kind, size, ctx)
  if ctx:nested() then
    return fail("Call read directly with path only to receive " .. kind .. " input.")
  end
  if kind == "image" then
    local disabled = ctx:config("disabled_tools", {})
    if table.find(disabled, "view_image") then
      return fail("Image reading is disabled by configuration.")
    end
    if not ctx:supports_vision() then
      return fail("The current model does not support image input.")
    end
  elseif not ctx:supports_audio() then
    return fail("The current model does not support audio input.")
  end

  local max_bytes = kind == "image" and MAX_IMAGE_BYTES or MAX_AUDIO_BYTES
  local too_large = kind == "image" and "Image exceeds the 50 MiB input limit."
    or "Audio exceeds the 50 MiB data URL limit."
  if size > max_bytes then
    return fail(too_large)
  end
  local bytes, err = maki.fs.read_bytes(path, { len = max_bytes + 1 })
  if not bytes then
    return fail("cannot read " .. path .. ": " .. err)
  end
  if buffer.len(bytes) > max_bytes then
    return fail(too_large)
  end
  if kind == "image" then
    return load_image(path, bytes)
  end
  return load_audio(path, bytes)
end

maki.api.register_prompt_hint({
  slot = "tool_usage",
  content = "- Use **read** directly for small files or known ranges. Locate relevant sections first in large files.",
})

maki.api.register_tool({
  name = "read",
  permission = "fs_read",
  kind = "read",
  description = DESCRIPTION,

  schema = {
    type = "object",
    properties = {
      path = {
        type = "string",
        description = "File path (absolute, relative, or ~/)",
        required = true,
        alias = "file_path",
      },
      offset = {
        type = "integer",
        description = "Line number to start from (1-indexed, default 1). Negative counts from the end: -20 starts at the 20th line from the end.",
      },
      limit = {
        type = "integer",
        description = "Required for text. Maximum lines from offset. Use 0 for the remaining lines. Compact output limits apply.",
      },
    },
  },

  header = function(input)
    if not input.limit then
      return path_header(input.path)
    end
    local buf = maki.ui.buf()
    local s = shorten_path(input.path or "")
    local start = input.offset or 1
    if start > 0 and input.limit > 0 then
      s = s .. ":" .. start .. "-" .. (start + input.limit - 1)
    else
      s = s .. ":" .. start
    end
    buf:line({ { s, "path" } })
    return buf
  end,

  restore = function(input, output, is_error, ctx)
    if is_error then
      return nil
    end
    if output:match("^%[image: ") or output:match("^%[audio: ") then
      return { header = path_header(input.path) }
    end
    local lines, start_line, total_lines = {}, nil, nil
    for _, raw in ipairs(maki.split(output, "\n")) do
      local nr, text = raw:match("^%s*(%d+): (.*)$")
      if nr then
        start_line = start_line or tonumber(nr)
        lines[#lines + 1] = text
      else
        local trunc_end = raw:match("Truncated lines: %d+%-(%d+)")
        if trunc_end then
          total_lines = tonumber(trunc_end)
        end
      end
    end
    if #lines == 0 then
      return ToolView.restore(output, read_view_opts(ctx))
    end
    start_line = start_line or 1
    total_lines = total_lines or (start_line + #lines - 1)
    local path = input.path or ""
    -- The llm text starts at `offset`, so the context above it can only
    -- come from the file as it is now, and a file edited since the call may
    -- colour the window differently than the live call did. Restore runs on
    -- every load and re-render, so read just those lines and not a whole log.
    local above = start_line > 1 and read_window(path, start_line, 0, false, ctx)
    return build_file_view(lines, start_line, total_lines, path, ctx, above and above.context)
  end,

  handler = function(input, ctx)
    local raw = input.path
    if not raw then
      return { llm_output = "error: path is required", is_error = true }
    end
    local path = maki.fs.abspath(raw)
    local meta, meta_err = maki.fs.metadata(path)
    if not meta then
      return fail(meta_err or "error: path not found: " .. path)
    end
    if meta.is_dir then
      return { llm_output = "error: path is a directory, use the list tool instead", is_error = true }
    end
    local probe, err = maki.fs.read_bytes(path, { len = PROBE_BYTES })
    if not probe then
      return fail("cannot read " .. path .. ": " .. err)
    end
    local head = buffer.tostring(probe)
    local kind = media_kind(head)
    if kind then
      local result = read_media(path, kind, meta.size, ctx)
      result.header = path_header(raw)
      return result
    end
    -- Sparse logs can have entire lines of NUL padding after a text header.
    local binary = head:find("^[^\n]*%z") or head:sub(1, 5) == "%PDF-" or head:sub(1, 4) == "PK\003\004"
    if binary or not input.limit then
      local ext = path:lower():match("%.(%w+)$")
      if ext == "pcm" then
        return fail("Wrap raw PCM in a WAV container before reading audio.")
      elseif IMAGE_EXT[ext] or AUDIO_EXT[ext] then
        return fail("Unrecognized or damaged media file: " .. path .. ". For text, supply limit.")
      elseif binary then
        return fail("Unsupported binary file: " .. path)
      end
      return fail("invalid parameter 'limit': required. " .. LIMIT_HINT)
    end
    return read_file(path, input.offset or 1, input.limit, ctx)
  end,
})
