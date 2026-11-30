-- The on-disk copy of a code_execution run that outgrew its reply. Lines are
-- kept here while the script runs: the interpreter's output callback cannot
-- yield, so nothing touches the disk until the run has returned.

local M = {}

local Log = {}
Log.__index = Log

--- A log that holds its lines until {Log:flush} writes them. The output
--- callback that fills it cannot yield, so this does not touch the disk.
function M.open()
  return setmetatable({ lines = {} }, Log)
end

--- Remembers {text}. Nothing reaches the disk yet.
function Log:push(text)
  self.lines[#self.lines + 1] = text
end

--- Writes every line pushed to {path}, creating its parent directories.
--- Returns nil plus an error message when the file could not be made.
function Log:flush(path)
  local dir = maki.fs.dirname(path)
  local made, mkdir_err = maki.fs.mkdir(dir, { parents = true })
  if not made then
    return nil, tostring(mkdir_err)
  end
  local wrote, write_err = maki.fs.write(path, table.concat(self.lines))
  self.lines = {}
  if not wrote then
    return nil, tostring(write_err)
  end
  return true
end

return M
