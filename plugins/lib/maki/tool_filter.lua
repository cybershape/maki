--- ToolFilter matching against `describe(dctx)` context.
local M = {}

function M.matches(name: string, dctx: any, alias: string?): boolean
  if dctx.only then
    for _, n in ipairs(dctx.only) do
      if n == name or (alias and n == alias) then
        return true
      end
    end
    return false
  end
  if dctx.except then
    for _, n in ipairs(dctx.except) do
      if n == name or (alias and n == alias) then
        return false
      end
    end
  end
  return true
end

return M
