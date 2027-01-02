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
    "/custom path/scope|internal|action|--block|block:focused|" .. command)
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
assert(calls[#calls] == "rex-scope|internal|action|--block|block:outer|open|--file|src/a.rs|--symbol|run", calls[#calls])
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

-- Rex 1.1 External Block API: plugin registration, flavor launch, RPC dispatch, and fallback.
local ext_actions, ext_plugins, ext_rpc_calls, ext_exec_calls, ext_launched = {}, {}, {}, {}, nil
local ext_creators_enabled = true
local ext_blocks = {}
local ext_focused = nil
rex = {
  session_id = "session:ext",
  match = { id = "<id>" },
  set = function() end,
  mode = function() end,
  bind = function() end,
  log = function() end,
  plugin = setmetatable({ restart = function() end }, {
    __call = function(_, spec)
      ext_plugins[#ext_plugins + 1] = spec
    end,
  }),
  action = function(spec)
    ext_actions[spec.name] = spec
  end,
  exec = function(argv)
    ext_exec_calls[#ext_exec_calls + 1] = shell_words(argv)
    return { ok = true, stdout = "{}" }
  end,
  json = {
    decode = function()
      return {
        inside_repo = true,
        repo_root = "/work/ext",
        items = { { kind = "symbol", file = "src/main.rs", symbol = "run", title = "run" } },
      }
    end,
  },
  ui = { pick = function(spec) return spec.items[1] end },
  call = function(method, args)
    if method == "block_creator.list" then
      if not ext_creators_enabled then
        error("unknown method block_creator.list")
      end
      return {
        creators = {
          { name = "app.messense.rex-scope", flavors = { "review" } },
        },
      }
    end
    if method == "block.close" then
      return { closed = args.block_id }
    end
    return {}
  end,
  block = {
    call = function(creator, method, args)
      if method == "pwd" then
        return { pwd = "/work/ext" }
      end
      if creator == "app.messense.rex-scope" and method == "scope_context" then
        return { view = "review", cwd = "/work/ext", block_id = args.block_id }
      end
      if creator == "app.messense.rex-scope" and method == "scope_action" then
        ext_rpc_calls[#ext_rpc_calls + 1] = args
        return { block_id = args.block_id, status = "rpc:" .. args.action }
      end
      return {}
    end,
  },
  layout = {
    block = function(spec)
      return spec
    end,
  },
  session = {
    list_blocks = function()
      return { blocks = ext_blocks }
    end,
    focus_block = function(args)
      ext_focused = args.block_id
    end,
    new_split = function(spec)
      ext_launched = spec.layout
      return {}
    end,
  },
}

dofile("lua/rex_scope.lua").setup({ binary = "/bin/rex-scope", external_block = true })
assert(#ext_plugins == 2)
assert(ext_plugins[1].name == "app.messense.rex-scope")
assert(shell_words(ext_plugins[1].command) == "/bin/rex-scope|internal|rex-block")
assert(ext_plugins[2].name == "rex_scope_inbox")
assert(ext_plugins[2].module == "rex_scope_inbox")

ext_actions = {}
dofile("lua/rex_scope.lua").setup({ binary = "/bin/rex-scope", external_block = true, resume = false })
assert(#ext_plugins == 4)
assert(shell_words(ext_plugins[3].command) == "/bin/rex-scope|internal|rex-block|--no-resume")

-- Spawns external block flavor when advertised.
ext_actions.rex_scope_toggle.run({ block_id = "block:agent" }, {})
assert(ext_launched.flavor == "app.messense.rex-scope.review")
assert(ext_launched.options.cwd == "/work/ext")
assert(shell_words(ext_launched.options.args) == "--agent-block|block:agent")

-- Live actions dispatch via rex.block.call on BOTH local and remote sessions.
local rpc_local = ext_actions.rex_scope_open_threads.run({ block_id = "block:ext-1" })
assert(rpc_local.status == "rpc:threads")
local rpc_remote = ext_actions.rex_scope_toggle_agent_notes.run({ block_id = "block:ext-1", server = "remote" })
assert(rpc_remote.status == "rpc:toggle-notes")
assert(#ext_rpc_calls == 2)
assert(ext_rpc_calls[1].action == "threads" and ext_rpc_calls[2].action == "toggle-notes")

-- Quick Open dispatches open via scope_action RPC to an existing external Scope block.
ext_blocks = { { block_id = "block:ext-1", flavor = "app.messense.rex-scope.review" } }
ext_focused = nil
ext_actions.rex_scope_quick_open.run({ block_id = "block:agent" }, {})
assert(ext_focused == "block:ext-1")
assert(ext_rpc_calls[#ext_rpc_calls].action == "open")
assert(ext_rpc_calls[#ext_rpc_calls].file == "src/main.rs")
assert(ext_rpc_calls[#ext_rpc_calls].symbol == "run")

-- Manually launched shell Scope panes still fall back to local rex-scope action even when external blocks exist.
ext_blocks = {
  { block_id = "block:ext-1", flavor = "app.messense.rex-scope.review" },
  { block_id = "block:shell-1", flavor = "com.superlogical.terminal.shell" },
}
local before_shell_exec = #ext_exec_calls
local before_shell_rpc = #ext_rpc_calls
ext_actions.rex_scope_open_threads.run({ block_id = "block:shell-1" })
assert(#ext_rpc_calls == before_shell_rpc)
assert(#ext_exec_calls == before_shell_exec + 1)
assert(ext_exec_calls[#ext_exec_calls] == "/bin/rex-scope|internal|action|--block|block:shell-1|threads")

-- Fallback to terminal shell block and local rex-scope action when block_creator.list is unavailable.
ext_creators_enabled = false
ext_blocks = {}
ext_launched = nil
ext_actions.rex_scope_toggle.run({ block_id = "block:agent" }, {})
assert(ext_launched.flavor == "com.superlogical.terminal.shell")
assert(not pcall(ext_actions.rex_scope_open_threads.run, { block_id = "block:remote", server = "remote" }))
local before_exec = #ext_exec_calls
ext_actions.rex_scope_open_threads.run({ block_id = "block:local" })
assert(#ext_exec_calls == before_exec + 1)
assert(ext_exec_calls[#ext_exec_calls] == "/bin/rex-scope|internal|action|--block|block:local|threads")

-- Review Inbox block registration, row building, and selection navigation.
local inbox_registered = nil
rex.block_type = function(def)
  inbox_registered = def
end
local inbox = dofile("lua/rex_scope_inbox.lua")
assert(inbox_registered ~= nil)
assert(inbox_registered.name == "app.messense.rex-scope.inbox")
local rows = inbox.build_rows({
  answered = {
    { review_id = "rev_1", repo_root = "/work/app", repo_name = "app", file = "src/lib.rs", location = "src/lib.rs:10", summary = "Fixed overflow" },
  },
  pull_requests = {
    { review_id = "rev_pr", repo_root = "/work/app", repo_name = "app", number = 42, title = "Add retry", drafts = 1, open = 2 },
  },
}, {
  head = function(s) return s end,
  dim = function(s) return s end,
  bold = function(s) return s end,
  accent = function(s) return s end,
  good = function(s) return s end,
  warn = function(s) return s end,
  bad = function(s) return s end,
})
assert(#rows >= 5)
local first_sel = inbox.move_selection(rows, 1, 1)
assert(rows[first_sel].selectable and rows[first_sel].review_id == "rev_1")
local next_sel = inbox.move_selection(rows, first_sel, 1)
assert(rows[next_sel].selectable and rows[next_sel].review_id == "rev_pr")

-- Action rex_scope_inbox launches the inbox block flavor.
assert(ext_actions.rex_scope_inbox ~= nil)
ext_launched = nil
ext_actions.rex_scope_inbox.run({ block_id = "block:agent" })
assert(ext_launched.flavor == "app.messense.rex-scope.inbox")
