-- The /tasks panel: the focused session's activity — its subagents and the
-- command jobs a plugin left in it, running ones first.
--
-- Two modes share one list layout:
-- - Passive mode (`focus = false`, builtin only): sits above the input while any task or job
--   is running (or idle), leaving typing and input history untouched, and
--   auto-hides once all tasks and jobs finish.
-- - Focused mode (`focus = true`): entered via Ctrl+X (or /tasks) even when the
--   passive panel is hidden, taking keyboard focus for ↑/↓/j/k selection,
--   previewing, stopping, and deleting. Ctrl+X, Esc, or Enter exits focus,
--   returning to passive mode on builtin if work remains, or hiding the panel.

local ListPicker = require("maki.list_picker")
local ListNav = require("maki.list_nav")
local Rows = require("picker_rows")

local PASSIVE_ENABLED = require("runner").backend == "builtin"
local TITLE = " Tasks "
local MAX_HEIGHT = 10
local BORDER_ROWS = 2
local PANEL_ORDER = 20
local TICK_MS = 100
local CLOCK_TICK_MS = 1000
local MIN_NAME_WIDTH = 8
local RUNNING_ICON = "· "
local MAIN_ICON = "● "
local RUNNING_COUNT_ICON = "● "
local JOB_COUNT_ICON = "▶ "
local DONE_ICON = "✓ "
local ERROR_ICON = "✗ "
local CANCELLED_ICON = "⊘ "
local IDLE_ICON = "◌ "
local CONFIRM_HINT = "  Ctrl+D again to delete"
local STOP_PARENT_HINT_FMT = "  Ctrl+S again to stop all of %s"
local MAIN_TASK_ID = "main"
local PASSIVE_FOOTER = { { "Ctrl+X", "focus" } }
local FOCUSED_FOOTER = {
  { "↑/↓", "move" },
  { "Enter", "open" },
  { "Ctrl+S", "stop" },
  { "Ctrl+D", "delete" },
  { "Ctrl+R", "jobs" },
  { "Ctrl+X/Esc", "back" },
}
local NESTED_INDENT = "  "
local DESC_SEP = ": "
local ICONS = {
  working = { RUNNING_ICON, "accent", true },
  done = { DONE_ICON, "success" },
  error = { ERROR_ICON, "error" },
  cancelled = { CANCELLED_ICON, "dim" },
  idle = { IDLE_ICON, "dim" },
}
local MAIN = { MAIN_ICON, "accent" }

local board = nil
local panels = {}
local focused_session = nil
local sync_gen = 0
local clock_timer = nil

local function dispw(s)
  if maki.ui and maki.ui.display_width then
    return maki.ui.display_width(s)
  end
  return utf8.len(s) or #s
end

local function has_activity(tasks, jobs)
  for _, job in ipairs(jobs or {}) do
    if job.status == "running" then
      return true
    end
  end
  for _, task in ipairs(tasks or {}) do
    if not task.wrapper and Rows.alive(task.status) then
      return true
    end
  end
  return false
end

local function label_spans(task, label, base)
  local desc = task and task.description
  if not desc or desc == "" then
    return { { label, base } }
  end
  local cut_at = #task.name + #DESC_SEP
  local desc_style = base == "selected" and base or "dim"
  return {
    { label:sub(1, cut_at), base },
    { label:sub(cut_at + 1), desc_style },
  }
end

local function icon_of(task)
  local icon = ICONS[task.status] or MAIN
  return icon[1], icon[2], icon[3]
end

local function icon_of_row(row)
  if row.task then
    return icon_of(row.task)
  end
  local job = row.job
  if job.status == "running" then
    return RUNNING_ICON, "accent", true
  end
  if job.exit_code == 0 then
    return DONE_ICON, "success"
  elseif job.exit_code == -1 then
    return CANCELLED_ICON, "dim"
  end
  return ERROR_ICON, "error"
end

local function build_footer(counts, is_focused, running_only)
  local footer = {}
  if counts.running > 0 then
    footer[#footer + 1] = { RUNNING_COUNT_ICON .. counts.running, "running" }
  end
  if counts.jobs > 0 then
    footer[#footer + 1] = { JOB_COUNT_ICON .. counts.jobs, "dim" }
  end
  if counts.finished > 0 then
    footer[#footer + 1] = { tostring(counts.finished), "finished" }
  end
  local keys = is_focused and FOCUSED_FOOTER or PASSIVE_FOOTER
  for _, key in ipairs(keys) do
    local desc = key[2]
    if is_focused and key[1] == "Ctrl+R" then
      desc = running_only and "all jobs" or "running only"
    end
    footer[#footer + 1] = { key[1], desc }
  end
  return footer
end

local function rebuild(state, is_focused)
  local previous = Rows.index_of(state.rows, state.sel_id) or 1
  local built = Rows.build(state.tasks, state.jobs, "", { running_only = state.running_only })
  state.rows = built.rows
  state.sections = built.sections
  if is_focused then
    local idx = Rows.index_of(state.rows, state.sel_id) or math.min(previous, math.max(#state.rows, 1))
    state.sel_id = state.rows[idx] and Rows.row_id(state.rows[idx]) or nil
  end
end

local function render_state(state, is_focused)
  state.drawn_at = os.time()
  local lines = {}
  local cursor_line = 1
  local columns = Rows.columns(state.tasks, state.drawn_at, maki.ui.humantime, dispw)
  for _, row in ipairs(state.rows) do
    if row.section then
      lines[#lines + 1] = { { row.section, "keybind_section" } }
    end
    local selected = is_focused and Rows.row_id(row) == state.sel_id
    local base = selected and "selected" or "item"
    local icon, icon_style, spinning = icon_of_row(row)
    if selected then
      icon_style = "selected"
    end
    if spinning then
      icon_style = "spinner:" .. icon_style
    end
    local indent = row.depth and NESTED_INDENT or ""
    local line = indent ~= "" and { { indent, base }, { icon, icon_style } } or { { icon, icon_style } }
    local task = row.task
    local hint = selected and task and state.confirm and state.confirm.id == task.id and state.confirm.hint or ""
    local name = Rows.row_name(row)
    local fixed = dispw(indent) + dispw(icon) + dispw(hint)
    local avail = state.width - fixed
    local reserved = task
        and Rows.trailer(task, state.drawn_at, avail - MIN_NAME_WIDTH, maki.ui.humantime, columns, dispw)
      or ""
    local reserve = reserved ~= "" and (dispw(reserved) + 1) or 0
    local spans = label_spans(task, name, base)
    local name_width = 0
    for _, span in ipairs(ListPicker.clamp_parts(spans, math.max(avail - reserve, 0))) do
      line[#line + 1] = span
      name_width = name_width + dispw(span[1])
    end
    if hint ~= "" then
      line[#line + 1] = { hint, "match_selected" }
    end
    local room = avail - name_width
    local trailer = task and Rows.trailer(task, state.drawn_at, room, maki.ui.humantime, columns, dispw) or ""
    local trail = room - dispw(trailer)
    if trail > 0 then
      line[#line + 1] = { string.rep(" ", trail), base }
    end
    if trailer ~= "" then
      line[#line + 1] = { trailer, selected and "selected" or "dim" }
    end
    lines[#lines + 1] = line
    if selected or (not is_focused and task and task.focused) then
      cursor_line = #lines
    end
  end
  local height = math.min(math.max(#lines, 1) + BORDER_ROWS, MAX_HEIGHT)
  state.buf:set_lines(lines)
  state.win:set_config({
    height = height,
    footer = build_footer(state.sections, is_focused, state.running_only),
  })
  state.win:set_cursor(cursor_line)
end

local function render()
  if board then
    render_state(board, true)
  end
end

local function fetch_activity()
  local tasks, err = maki.task.list()
  if err then
    return nil, nil, nil, err
  end
  local session, session_err = maki.session.current()
  if session_err then
    return tasks, nil, {}, session_err
  end
  local listed, jobs_err = maki.fn.joblist(session)
  if jobs_err then
    return tasks, session, {}, jobs_err
  end
  return tasks, session, listed or {}, nil
end

local function stop_clock_timer()
  if clock_timer then
    clock_timer:stop()
    clock_timer = nil
  end
end

local schedule_sync

local function arm_clock_timer()
  stop_clock_timer()
  if maki.defer_fn then
    clock_timer = maki.defer_fn(function()
      clock_timer = nil
      if not board then
        schedule_sync()
      end
    end, CLOCK_TICK_MS)
  end
end

local function watch_passive(sid, panel)
  maki.async.spawn(function()
    while panels[sid] == panel do
      local ev = panel.win:recv()
      if not ev or ev.type == "close" then
        if panels[sid] == panel then
          panels[sid] = nil
        end
        return
      elseif ev.type == "resize" then
        panel.height = ev.height
        if panel.width ~= ev.width then
          panel.width = ev.width
          if #panel.rows > 0 then
            render_state(panel, false)
          end
        end
      end
    end
  end)
end

local function ensure_passive(sid)
  local panel = panels[sid]
  if panel and panel.win and panel.win:is_open() then
    return panel
  end
  local buf = maki.ui.buf()
  local win = maki.ui.open_win(buf, {
    title = TITLE,
    split = "panel",
    order = PANEL_ORDER,
    width = "100%",
    height = 3,
    border = "rounded",
    focus = false,
    visible = false,
    session = sid,
    footer = PASSIVE_FOOTER,
  })
  panel = {
    win = win,
    buf = buf,
    width = win.width,
    height = win.height,
    running_only = false,
    tasks = {},
    jobs = {},
    rows = {},
    sections = { running = 0, jobs = 0, finished = 0 },
  }
  panels[sid] = panel
  watch_passive(sid, panel)
  return panel
end

local function hide_passive(sid)
  local panel = sid and panels[sid]
  if panel and panel.win and panel.win:is_open() then
    panel.win:hide()
  end
end

local function sync_passive(gen)
  if gen ~= sync_gen or board then
    return
  end
  local tasks, session, jobs, err = fetch_activity()
  if gen ~= sync_gen or board or err or not session then
    return
  end
  focused_session = session
  if not has_activity(tasks, jobs) then
    stop_clock_timer()
    hide_passive(session)
    return
  end
  local panel = ensure_passive(session)
  panel.tasks = tasks
  panel.jobs = jobs
  rebuild(panel, false)
  render_state(panel, false)
  panel.win:show()
  if Rows.has_clock(tasks) then
    arm_clock_timer()
  else
    stop_clock_timer()
  end
end

schedule_sync = function()
  if not PASSIVE_ENABLED or not (maki.async and maki.async.run) then
    return
  end
  sync_gen = sync_gen + 1
  local gen = sync_gen
  maki.async.run(function()
    sync_passive(gen)
  end)
end

local function refresh()
  local this_board = board
  local tasks, session, jobs, err = fetch_activity()
  if board ~= this_board then
    return
  end
  if err then
    maki.ui.flash(err)
  end
  if not tasks then
    return
  end
  if session then
    board.session = session
    focused_session = session
    hide_passive(session)
  end
  board.tasks = tasks
  board.jobs = jobs or {}
  rebuild(board, true)
  render()
end

local function restore_passive(sid, tasks, jobs)
  local panel = sid and panels[sid]
  if panel and panel.win and panel.win:is_open() then
    if has_activity(tasks, jobs) then
      panel.tasks = tasks
      panel.jobs = jobs
      rebuild(panel, false)
      render_state(panel, false)
      panel.win:show()
    else
      panel.win:hide()
    end
  end
  schedule_sync()
end

local function finish(commit)
  local closing = board
  if not closing then
    return
  end
  board = nil
  if not commit and closing.origin_id then
    local _ = maki.task.focus(closing.origin_id)
  end
  closing.win:close()
  restore_passive(closing.session or focused_session, closing.tasks, closing.jobs)
end

local function page_size()
  return math.max(board.height - 1, 1)
end

local function preview(idx)
  board.confirm = nil
  local row = board.rows[idx]
  board.sel_id = Rows.row_id(row)
  render()
  if not row.task then
    return
  end
  local _, err = maki.task.focus(board.sel_id)
  if err then
    maki.ui.flash(err)
  end
end

local function navigate(key)
  local cursor = Rows.index_of(board.rows, board.sel_id) or 1
  return ListNav.handle_key(key, cursor, {
    count = #board.rows,
    page = page_size(),
    keys = ListNav.VIM_KEYS,
  }, preview)
end

local function open_selected()
  if not board.sel_id then
    return
  end
  local idx = Rows.index_of(board.rows, board.sel_id)
  if not idx then
    return
  end
  local row = board.rows[idx]
  if not row.task then
    maki.ui.flash("a job has no transcript to open")
    return
  end
  local _, err = maki.task.focus(board.sel_id)
  if err then
    maki.ui.flash(err)
    return
  end
  finish(true)
end

local function confirmed(task, hint)
  if board.confirm and board.confirm.id == task.id and board.confirm.hint == hint then
    board.confirm = nil
    return true
  end
  board.confirm = { id = task.id, hint = hint }
  render()
  return false
end

local function stop_selected()
  local idx = Rows.index_of(board.rows, board.sel_id)
  if not idx then
    return
  end
  local row = board.rows[idx]
  if row.task then
    local parent = Rows.stopped_parent(row.task, board.tasks)
    if parent and not confirmed(row.task, STOP_PARENT_HINT_FMT:format(parent.name)) then
      return
    end
  end
  board.confirm = nil
  if row.job then
    if row.job.status ~= "running" then
      maki.ui.flash("job " .. tostring(row.job.id) .. " already exited")
      return
    end
    local ok, stop_err = pcall(maki.fn.jobstop, row.job.id, board.session)
    if not ok then
      maki.ui.flash(tostring(stop_err))
      return
    end
    refresh()
    return
  end
  local task = row.task
  local this_board = board
  local _, err = maki.task.stop(task.id, { session = task.session })
  if board ~= this_board then
    return
  end
  if err then
    maki.ui.flash(err)
  end
  refresh()
end

local function delete_selected()
  local idx = Rows.index_of(board.rows, board.sel_id)
  if not idx then
    return
  end
  local task = board.rows[idx].task
  if not task then
    return
  end
  if Rows.deletable(task) and not confirmed(task, CONFIRM_HINT) then
    return
  end
  board.confirm = nil
  local this_board = board
  local _, err = maki.task.remove(task.id)
  if board ~= this_board then
    return
  end
  if err then
    maki.ui.flash(err)
    render()
    return
  end
  if board.origin_id == task.id then
    board.origin_id = MAIN_TASK_ID
  end
  refresh()
  if board == this_board and board.sel_id then
    local landed = board.rows[Rows.index_of(board.rows, board.sel_id)]
    if not landed or not landed.task then
      return
    end
    local _, focus_err = maki.task.focus(board.sel_id)
    if focus_err then
      maki.ui.flash(focus_err)
    end
  end
end

local function handle_key(key)
  if key == "<C-c>" or key == "<C-x>" then
    finish(false)
  elseif key == "<Esc>" then
    if board.confirm then
      board.confirm = nil
      render()
    else
      finish(false)
    end
  elseif key == "<CR>" then
    open_selected()
  elseif key == "<C-d>" then
    delete_selected()
  elseif key == "<C-s>" then
    stop_selected()
  elseif key == "<C-r>" then
    board.running_only = not board.running_only
    rebuild(board, true)
    render()
  else
    navigate(key)
  end
end

local function browse()
  refresh()
  if not board then
    return
  end
  for _, task in ipairs(board.tasks) do
    if task.focused then
      board.origin_id, board.sel_id = task.id, task.id
    end
  end
  render()

  while board do
    local ev = board.win:recv(TICK_MS)
    if not ev or ev.type == "close" then
      finish(true)
    elseif ev.type == "timeout" then
      if board.expired then
        finish(true)
      elseif board.dirty or (Rows.has_clock(board.tasks) and os.time() ~= board.drawn_at) then
        board.dirty = false
        refresh()
      end
    elseif ev.type == "key" then
      handle_key(ev.key)
    elseif ev.type == "resize" then
      board.width = ev.width
      board.height = ev.height
      render()
    end
  end
end

local function open()
  if board then
    finish(false)
    return
  end
  stop_clock_timer()
  hide_passive(focused_session)
  local buf = maki.ui.buf()
  local win = maki.ui.open_win(buf, {
    title = TITLE,
    split = "panel",
    order = PANEL_ORDER,
    width = "100%",
    height = 3,
    border = "rounded",
    focus = true,
    footer = FOCUSED_FOOTER,
  })
  board = {
    win = win,
    buf = buf,
    width = win.width,
    height = win.height,
    running_only = false,
    tasks = {},
    jobs = {},
    rows = {},
    sections = { running = 0, jobs = 0, finished = 0 },
  }
  local this_board = board
  local ok, err = pcall(browse)
  if not ok then
    if board == this_board then
      finish(false)
    end
    error(err, 0)
  end
end

maki.api.create_autocmd({ "TaskStatusChanged", "SessionStatusChanged", "JobStart", "JobExit" }, {
  callback = function()
    if board then
      board.dirty = true
    else
      schedule_sync()
    end
  end,
})

maki.api.create_autocmd("SessionFocusChanged", {
  callback = function()
    if board then
      board.expired = true
    end
    schedule_sync()
  end,
})

maki.api.create_autocmd("TaskFocusChanged", {
  callback = function(ev)
    focused_session = ev.data.session_id
    if not board then
      schedule_sync()
    end
  end,
})

maki.api.create_autocmd("SessionReset", {
  callback = function(ev)
    if board then
      board.expired = true
    end
    if ev.data and ev.data.session_id then
      panels[ev.data.session_id] = nil
    end
    schedule_sync()
  end,
})

maki.api.create_autocmd("SessionEnd", {
  callback = function(ev)
    local sid = ev.data and ev.data.session_id
    if sid then
      panels[sid] = nil
      if focused_session == sid then
        focused_session = nil
      end
    end
  end,
})

maki.api.register_command({
  name = "/tasks",
  description = "Focus tasks panel",
  handler = open,
})

maki.keymap.set({ "n", "i" }, "<C-x>", open, { desc = "Focus tasks panel" })
