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

-- Reviews of a checkout and of a repository inside it, and a shell whose label outlived Scope.
local function record(cwd, owner)
  return { { program = "rex-scope", owner = owner, cwd = cwd } }
end
local records = {
  ["block:old"] = record("/work/old"),
  ["block:outer"] = record("/work/outer", { pid = 1 }),
  ["block:inner"] = record("/work/outer/inner", { pid = 2 }),
}
local blocks = {}
for _, id in ipairs({ "block:old", "block:outer", "block:inner" }) do
  blocks[#blocks + 1] = { block_id = id, label = "Review: x", flavor = "com.superlogical.terminal.shell" }
end
local cwd, closed, focused, opened, picked, setting
local function shell_words(argv)
  return table.concat(argv, "|")
end
actions, calls = {}, {}
rex.match, rex.session_id = { id = "<id>" }, "session:1"
rex.set = function(key, value) setting = { key = key, value = value } end
rex.exec = function(argv)
  calls[#calls + 1] = shell_words(argv)
  return { ok = true, stdout = "{}" }
end
rex.json = { decode = function() return { inside_repo = true, repo_root = cwd, items = picked } end }
rex.ui = { pick = function(spec) return spec.items[1] end }
rex.log = function() end
rex.block = {
  call = function(_, method, args)
    if method == "pwd" then
      return { pwd = cwd }
    end
    return method == "program_resume_records" and { records = records[args.block_id] or {} } or {}
  end,
}
rex.call = function(method, args)
  assert(method == "block.close")
  closed = args.block_id
end
rex.layout = { block = function(spec) return spec.options end }
rex.session = {
  list_blocks = function() return { blocks = blocks } end,
  focus_block = function(args) focused = args.block_id end,
  new_split = function(spec)
    opened = spec.layout.cwd
    return {}
  end,
}
dofile("lua/rex_scope.lua").setup({ resume = false })
assert(setting == nil)
actions = {}
dofile("lua/rex_scope.lua").setup()
assert(setting.key == "resume.trust.rex-scope")
assert(shell_words(setting.value.command) == "rex-scope|view|--review|<id>")

local function toggle(dir, ctx)
  cwd, closed, opened = dir, nil, nil
  ctx = ctx or {}
  ctx.block_id = ctx.block_id or "block:shell"
  actions.rex_scope_toggle.run(ctx, {})
  return closed, opened
end
local function expect(want_closed, want_opened, got_closed, got_opened)
  assert(got_closed == want_closed, tostring(got_closed))
  assert(got_opened == want_opened, tostring(got_opened))
end
expect("block:outer", nil, toggle("/work/outer"))
expect("block:inner", nil, toggle("/work/outer/inner"))
expect(nil, "/work/outer/other", toggle("/work/outer/other"))
expect(nil, "/work/outer2", toggle("/work/outer2"))
expect(nil, "/work/old", toggle("/work/old"))
expect("block:inner", nil, toggle("/work/outer", { block_id = "block:inner" }))
expect("block:outer", nil, toggle("/work/outer/src", { server = "remote" }))

-- Quick Open sends an open review to the file instead of starting it again.
picked = { { kind = "symbol", file = "src/a.rs", symbol = "run", title = "run" } }
cwd, closed, opened = "/work/outer", nil, nil
actions.rex_scope_quick_open.run({ block_id = "block:shell" }, {})
assert(calls[#calls] == "rex-scope|action|--block|block:outer|open|--file|src/a.rs|--symbol|run", calls[#calls])
assert(focused == "block:outer" and not closed and not opened)

-- Closing a focused review does not invoke rex-scope repos or the repo picker.
local before_calls = #calls
local picker_called = false
rex.ui.pick = function() picker_called = true; return nil end
expect("block:inner", nil, toggle("/work/not-a-repo", { block_id = "block:inner" }))
assert(#calls == before_calls and not picker_called)

-- run_action tolerates ok = true with nil stdout.
rex.exec = function() return { ok = true } end
local res = actions.rex_scope_open_threads.run({ block_id = "block:focused" })
assert(res.status == "")

-- Process fallback recognizes rex-scope.exe when no OSC 7577 resume record exists.
blocks[#blocks + 1] = { block_id = "block:win", label = "shell", flavor = "com.superlogical.terminal.shell" }
local orig_block_call = rex.block.call
rex.block.call = function(cap, method, args)
  if method == "process" and args and args.block_id == "block:win" then
    return { foreground = { name = "rex-scope.exe", cwd = "/work/win" } }
  end
  return orig_block_call(cap, method, args)
end
rex.exec = function(argv)
  calls[#calls + 1] = shell_words(argv)
  return { ok = true, stdout = "{}" }
end
expect("block:win", nil, toggle("/work/win"))

-- Watch script seeds working state over trailing idle records and ignores blocked->working.
local watch_calls, handlers = {}, {}
rex = {
  args = { agent_block = "block:agent", review_block = "block:review", review = "rev_1", cwd = "/work/outer" },
  block = {
    call = function(_, method)
      if method == "program_status" then
        return { records = { { state = "working" }, { state = "idle" } } }
      end
      return {}
    end,
  },
  exec = function(argv)
    watch_calls[#watch_calls + 1] = shell_words(argv)
    return { ok = true, stdout = "" }
  end,
  on = function(name, fn) handlers[name] = fn end,
  log = function() end,
  stop = function() end,
}
dofile("scripts/rex-scope-watch.lua")
local emit = handlers["terminal.program_status_changed"]
emit({ block_id = "block:agent" }, { record = { state = "working" } })
assert(#watch_calls == 0)
emit({ block_id = "block:agent" }, { record = { state = "blocked" } })
emit({ block_id = "block:agent" }, { record = { state = "working" } })
assert(#watch_calls == 0)
emit({ block_id = "block:agent" }, { record = { state = "idle" } })
assert(#watch_calls == 2)
emit({ block_id = "block:agent" }, { record = { state = "working" } })
assert(#watch_calls == 3 and watch_calls[3] == "rex-scope|agent|turn|--review|rev_1|--cwd|/work/outer", watch_calls[3])
