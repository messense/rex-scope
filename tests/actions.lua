-- Run from the checkout with lua tests/actions.lua.
local actions, calls = {}, {}
rex = {
  action = function(spec)
    assert(not actions[spec.name], spec.name)
    actions[spec.name] = spec
  end,
  mode = function() end,
  bind = function() end,
  exec = function(argv)
    calls[#calls + 1] = argv
    return { ok = true, stdout = "done\n" }
  end,
}

dofile("lua/rex_scope.lua").setup({ binary = "/custom path/scope" })
assert(actions.rex_scope_quick_open)
for name, command in pairs({
  rex_scope_open_threads = "threads",
  rex_scope_toggle_inline_threads = "toggle-threads",
  rex_scope_toggle_agent_notes = "toggle-notes",
}) do
  local spec = assert(actions[name])
  assert(spec.category == "Rex Scope")
  local count = #calls
  assert(not pcall(spec.run, {}))
  assert(not pcall(spec.run, { block_id = "block:remote", server = "remote" }))
  assert(#calls == count)
  local result = spec.run({ block_id = "block:focused" })
  assert(result.status == "done" and result.block_id == "block:focused")
  assert(#calls == count + 1)
  assert(table.concat(calls[#calls], "|") ==
    "/custom path/scope|action|--block|block:focused|" .. command)
end

rex.exec = function() return { ok = false, stderr = "Error: busy\n" } end
local ok, err = pcall(actions.rex_scope_open_threads.run, { block_id = "block:focused" })
assert(not ok and err == "busy")
