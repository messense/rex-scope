-- Rex Scope native Rex plugin
-- Symbol-first, agent-paired code review inside Rex.

local M = {}

local EXTERNAL_CREATOR = "app.messense.rex-scope"
local EXTERNAL_FLAVOR = "app.messense.rex-scope.review"

local function detect_os()
  if type(package) == "table" and type(package.config) == "string" and package.config:sub(1, 1) == "\\" then
    return "windows"
  end
  if type(io) == "table" and type(io.open) == "function" then
    local f = io.open("/System/Library/CoreServices/SystemVersion.plist", "r")
    if f then
      f:close()
      return "macos"
    end
  end
  return "linux"
end

M.detect_os = detect_os

local function default_keys_for_os(os_name)
  if os_name == "macos" then
    return "shift+cmd+r", "alt+cmd+o"
  end
  return "ctrl+shift+r", "ctrl+alt+o"
end

local function resolve_key_bindings(spec, default_key, os_name)
  if spec == false then
    return {}
  end
  if spec == nil or spec == "" then
    return { default_key }
  end
  if type(spec) == "string" then
    return { spec }
  end
  if type(spec) == "table" then
    if #spec > 0 then
      local keys = {}
      for _, key in ipairs(spec) do
        if type(key) == "string" and key ~= "" then
          table.insert(keys, key)
        end
      end
      return keys
    end

    local platform_val = spec[os_name]
    if platform_val == nil then
      platform_val = spec.default
    end
    if platform_val == false then
      return {}
    end
    if platform_val == nil or platform_val == "" then
      return { default_key }
    end
    if type(platform_val) == "string" then
      return { platform_val }
    end
    if type(platform_val) == "table" then
      local keys = {}
      for _, key in ipairs(platform_val) do
        if type(key) == "string" and key ~= "" then
          table.insert(keys, key)
        end
      end
      return keys
    end
  end
  return { default_key }
end

local function path_basename(path)
  if type(path) ~= "string" or path == "" then
    return nil
  end
  local cleaned = path:gsub("[/\\]+$", "")
  if cleaned == "" then
    return nil
  end
  local base = cleaned:match("([^/\\]+)$")
  if type(base) == "string" and base ~= "" then
    return base
  end
  return nil
end

local function review_window_label(cwd)
  local base = path_basename(cwd)
  if base then
    return "Review: " .. base
  end
  return "Rex Scope"
end

local function percent_decode(s)
  return (s:gsub("%%(%x%x)", function(hex)
    return string.char(tonumber(hex, 16))
  end))
end

local function parse_file_uri(uri)
  if type(uri) ~= "string" or uri == "" then
    return nil
  end
  if uri:sub(1, 7) == "file://" then
    local rest = uri:sub(8)
    local slash = rest:find("/", 1, true)
    if not slash then
      return nil
    end
    return percent_decode(rest:sub(slash))
  end
  return uri
end

local function detect_cwd(ctx)
  local ok, res = pcall(rex.block.call, "com.superlogical.terminal", "pwd")
  if ok and type(res) == "table" and type(res.pwd) == "string" and res.pwd ~= "" then
    local path = parse_file_uri(res.pwd)
    if path and path ~= "" then
      return path
    end
  end

  local pok, pres = pcall(rex.block.call, "com.superlogical.terminal", "process")
  if pok and type(pres) == "table" and type(pres.foreground) == "table" then
    local cwd = pres.foreground.cwd
    if type(cwd) == "string" and cwd ~= "" then
      return cwd
    end
  end

  return nil
end

local function list_session_blocks()
  local ok, res = pcall(rex.session.list_blocks)
  if not ok or type(res) ~= "table" then
    return {}
  end
  if type(res.blocks) == "table" then
    return res.blocks
  end
  return {}
end

local function is_external_scope_block(block)
  return type(block) == "table"
    and (block.flavor == EXTERNAL_FLAVOR or block.creator_name == EXTERNAL_CREATOR)
end

local function has_external_block()
  if type(rex.call) ~= "function" then
    return false
  end
  local ok, res = pcall(rex.call, "block_creator.list", {})
  if not ok or type(res) ~= "table" then
    return false
  end
  local creators = res.creators or res.block_creators or res
  if type(creators) ~= "table" then
    return false
  end
  for _, creator in ipairs(creators) do
    if type(creator) == "table" and creator.name == EXTERNAL_CREATOR then
      local flavors = creator.flavors
      if type(flavors) == "table" then
        for _, flavor in ipairs(flavors) do
          if flavor == "review" or flavor == EXTERNAL_FLAVOR then
            return true
          end
          if type(flavor) == "table"
            and (flavor.name == "review" or flavor.flavor == EXTERNAL_FLAVOR) then
            return true
          end
        end
      end
    end
  end
  return false
end

-- The checkout a block reviews, or nil when Scope is not running in it. Labels outlive the
-- program, so they cannot tell.
local function review_root(block)
  if is_external_scope_block(block) then
    if type(rex.block) == "table" and type(rex.block.call) == "function" then
      local ok, res = pcall(rex.block.call, EXTERNAL_CREATOR, "scope_context", {
        block_id = block.block_id,
      })
      if ok and type(res) == "table" and type(res.cwd) == "string" and res.cwd ~= "" then
        return res.cwd
      end
    end
    return nil
  end
  if type(block.flavor) == "string" and not block.flavor:find("terminal", 1, true) then
    return nil
  end
  local terminal, args = "com.superlogical.terminal", { block_id = block.block_id }
  local ok, res = pcall(rex.block.call, terminal, "program_resume_records", args)
  for _, record in ipairs(ok and type(res) == "table" and res.records or {}) do
    if record.program == "rex-scope" and type(record.owner) == "table" and record.cwd then
      return record.cwd
    end
  end
  ok, res = pcall(rex.block.call, terminal, "process", args)
  local program = ok and type(res) == "table" and res.foreground
  if type(program) == "table" and (program.name == "rex-scope" or program.name == "rex-scope.exe") then
    return program.cwd
  end
  return nil
end

-- The review to act on: the focused one, or the one for the checkout in cwd. On a remote session
-- cwd may be a directory inside the checkout, so the innermost review around it counts.
local function find_review(ctx, cwd)
  local remote = ctx and ctx.server ~= nil
  local found, found_root
  for _, block in ipairs(list_session_blocks()) do
    local root = review_root(block)
    if root and ctx and block.block_id == ctx.block_id then
      return block
    end
    if root and cwd and (cwd == root or remote and cwd:sub(1, #root + 1) == root .. "/")
      and (not found_root or #root > #found_root) then
      found, found_root = block, root
    end
  end
  return found
end

local function current_window_id(blocks, ctx)
  if type(ctx) == "table" and type(ctx.window_id) == "string" and ctx.window_id ~= "" then
    return ctx.window_id
  end
  local block_id = type(ctx) == "table" and ctx.block_id or nil
  if type(block_id) == "string" and block_id ~= "" then
    for _, block in ipairs(blocks) do
      if block.block_id == block_id and type(block.window_id) == "string" and block.window_id ~= "" then
        return block.window_id
      end
    end
  end
  return nil
end

local function find_viewer_block(blocks, window_id)
  local fallback = nil
  for _, block in ipairs(blocks) do
    local is_viewer = block.label == "rex-scope-viewer" or block.flavor == "com.superlogical.viewer.file"
    if is_viewer and (window_id == nil or block.window_id == window_id) then
      if block.label == "rex-scope-viewer" then
        return block
      end
      if fallback == nil then
        fallback = block
      end
    end
  end
  return fallback
end

local function close_block(ctx, block_id)
  local session_id = (ctx and ctx.session_id) or rex.session_id
  if not session_id or not block_id then
    return false
  end
  local ok = pcall(rex.call, "block.close", {
    session_id = session_id,
    block_id = block_id,
  })
  return ok
end

local function build_view_args(agent_block, extra)
  local args = {}
  if type(agent_block) == "string" and agent_block ~= "" then
    table.insert(args, "--agent-block")
    table.insert(args, agent_block)
  end
  if type(extra) == "table" then
    if type(extra.file) == "string" and extra.file ~= "" then
      table.insert(args, "--file")
      table.insert(args, extra.file)
    end
    if type(extra.symbol) == "string" and extra.symbol ~= "" then
      table.insert(args, "--symbol")
      table.insert(args, extra.symbol)
    end
  end
  return args
end

local function build_view_command(binary, cwd, agent_block, extra)
  local cmd = { binary, "view" }
  if type(cwd) == "string" and cwd ~= "" then
    table.insert(cmd, "--cwd")
    table.insert(cmd, cwd)
  end
  for _, arg in ipairs(build_view_args(agent_block, extra)) do
    table.insert(cmd, arg)
  end
  return cmd
end

local function launch_review_block(ctx, cfg, placement, cwd, agent_block, extra)
  local block_layout
  if has_external_block() and type(cwd) == "string" and cwd ~= "" then
    local ext_options = {
      cwd = cwd,
    }
    local view_args = build_view_args(agent_block, extra)
    if #view_args > 0 then
      ext_options.args = view_args
    end
    block_layout = rex.layout.block({
      flavor = EXTERNAL_FLAVOR,
      label = cfg.label,
      options = ext_options,
    })
  else
    local cmd = build_view_command(cfg.binary, cwd, agent_block, extra)
    local options = {
      command = cmd,
    }
    if type(cwd) == "string" and cwd ~= "" then
      options.cwd = cwd
    end

    block_layout = rex.layout.block({
      flavor = "com.superlogical.terminal.shell",
      label = cfg.label,
      options = options,
    })
  end

  local mode = placement or cfg.placement or "right"
  if mode == "layer" or mode == "float" or mode == "floating" then
    return rex.session.new_layer({
      bounds = { 0.08, 0.06, 0.84, 0.88 },
      layout = block_layout,
      focus = true,
    })
  elseif mode == "tab_viewer" then
    local viewer_block = rex.layout.block({
      flavor = "com.superlogical.viewer.file",
      label = "rex-scope-viewer",
      options = {},
    })
    return rex.session.new_window({
      window_label = review_window_label(cwd),
      layout = rex.layout.horizontal(0.62, block_layout, viewer_block),
      focus = true,
    })
  elseif mode == "tab" or mode == "window" then
    return rex.session.new_window({
      window_label = review_window_label(cwd),
      layout = block_layout,
      focus = true,
    })
  elseif mode == "down" or mode == "bottom" or mode == "below" then
    return rex.session.new_split({
      anchor_id = ctx and ctx.block_id or nil,
      direction = "vertical",
      side = "after",
      ratio = cfg.ratio,
      layout = block_layout,
      focus = true,
    })
  else
    return rex.session.new_split({
      anchor_id = ctx and ctx.block_id or nil,
      direction = "horizontal",
      side = "after",
      ratio = cfg.ratio,
      layout = block_layout,
      focus = true,
    })
  end
end

local function valid_pick_icon(kind)
  if kind == "symbol" or kind == "function" or kind == "method" or kind == "struct" or kind == "class" then
    return "code"
  elseif kind == "thread" or kind == "tag" or kind == "comment" then
    return "tag"
  else
    return "document"
  end
end

local function format_pick_detail(item)
  if type(item.detail) == "string" and item.detail ~= "" then
    return item.detail
  end
  local added = tonumber(item.added)
  local deleted = tonumber(item.deleted)
  if added ~= nil or deleted ~= nil then
    return string.format("+%d -%d", added or 0, deleted or 0)
  end
  return ""
end

local function resolve_local_repo_cwd(ctx, cfg, cwd)
  if (ctx and ctx.server ~= nil) or type(cwd) ~= "string" or cwd == "" then
    return cwd, false
  end

  local exec_res = rex.exec({ cfg.binary, "internal", "repos", "--cwd", cwd, "--json" })
  if not exec_res or not exec_res.ok or type(exec_res.stdout) ~= "string" or exec_res.stdout == "" then
    return cwd, false
  end

  local ok, decoded = pcall(rex.json.decode, exec_res.stdout)
  if not ok or type(decoded) ~= "table" then
    return cwd, false
  end

  if decoded.inside_repo then
    return decoded.repo_root or cwd, false
  end

  local repos = decoded.repos
  if type(repos) ~= "table" or #repos == 0 then
    return cwd, false
  end
  if #repos == 1 and type(repos[1]) == "table" and type(repos[1].path) == "string" then
    return repos[1].path, false
  end

  local items = {}
  local lookup = {}
  for idx, repo in ipairs(repos) do
    if type(repo) == "table" and type(repo.path) == "string" then
      local id = tostring(idx)
      local dirty = tonumber(repo.dirty_count) or 0
      local detail = dirty > 0 and string.format("%d changed", dirty) or "clean"
      table.insert(items, {
        id = id,
        title = repo.rel_path or repo.name or repo.path,
        subtitle = repo.path,
        detail = detail,
        icon = "folder",
      })
      lookup[id] = repo.path
    end
  end

  if #items == 0 then
    return cwd, false
  end

  -- rex.ui.pick MUST be called directly on the action call stack, never inside pcall.
  local chosen = rex.ui.pick({
    title = "Pick Repository for Rex Scope",
    placeholder = "Filter repositories (dirty repos first)...",
    items = items,
  })
  if not chosen then
    return nil, true
  end

  local chosen_id = type(chosen) == "table" and chosen.id or tostring(chosen)
  return lookup[chosen_id] or cwd, false
end

local function run_action(cmd)
  local result = rex.exec(cmd)
  if not result or not result.ok then
    local reason = (result and result.stderr or ""):gsub("^Error: ", ""):gsub("%s+$", "")
    error(reason:match("%S") and reason or "Update Rex Scope and focus a local review", 0)
  end
  return type(result.stdout) == "string" and result.stdout:match("^%s*(.-)%s*$") or ""
end

local function call_external_action(block_id, action, extra)
  local params = {
    block_id = block_id,
    action = action,
  }
  if type(extra) == "table" then
    if type(extra.file) == "string" and extra.file ~= "" then
      params.file = extra.file
    end
    if type(extra.symbol) == "string" and extra.symbol ~= "" then
      params.symbol = extra.symbol
    end
  end
  local res = rex.block.call(EXTERNAL_CREATOR, "scope_action", params)
  if type(res) == "table" and type(res.status) == "string" then
    return res.status
  end
  return ""
end

local function open_or_focus_target(ctx, cfg, cwd, file, symbol)
  local existing = find_review(ctx, cwd)
  local agent_block = ctx and ctx.block_id or nil
  local use_external = existing
    and (is_external_scope_block(existing) or (has_external_block() and existing.flavor ~= "com.superlogical.terminal.shell"))
  if existing and use_external then
    if file then
      call_external_action(existing.block_id, "open", { file = file, symbol = symbol })
    end
    rex.session.focus_block({ block_id = existing.block_id })
    return existing
  end
  -- Scope takes actions over a Unix socket, so Windows starts the review again.
  if existing and file and detect_os() == "windows" then
    if existing.block_id == agent_block then
      agent_block = nil
    end
    close_block(ctx, existing.block_id)
  elseif existing then
    if file then
      -- The open review goes there itself, so nothing the reviewer was doing is lost.
      local cmd = { cfg.binary, "internal", "action", "--block", existing.block_id, "open", "--file", file }
      if symbol then
        table.insert(cmd, "--symbol")
        table.insert(cmd, symbol)
      end
      run_action(cmd)
    end
    rex.session.focus_block({ block_id = existing.block_id })
    return existing
  end
  return launch_review_block(ctx, cfg, cfg.placement, cwd, agent_block, {
    file = file,
    symbol = symbol,
  })
end

-- Lets Rex open a review again when it restores a session. The review itself remembers the file
-- and line, so nothing that Scope was started with comes back.
local function trust_resume()
  if type(rex.set) ~= "function" or type(rex.match) ~= "table" then
    return
  end
  local drop = { "drop", values = 1 }
  rex.set("resume.trust.rex-scope", {
    command = { "rex-scope", "view", "--review", rex.match.id },
    flags = {
      ["--cwd"] = drop,
      ["--agent-block"] = drop,
      ["--file"] = drop,
      ["--symbol"] = drop,
      ["--scope"] = drop,
    },
  })
end

function M.setup(opts)
  opts = opts or {}

  local cfg = {
    binary = opts.binary or "rex-scope",
    placement = opts.placement or "right",
    ratio = opts.ratio or 0.5,
    label = opts.label or "rex-scope",
  }
  if opts.resume ~= false then
    trust_resume()
  end

  local function is_callable(v)
    if type(v) == "function" then
      return true
    end
    local mt = type(v) == "table" and getmetatable(v)
    return type(mt) == "table" and type(mt.__call) == "function"
  end

  if opts.external_block == true and is_callable(rex.plugin) then
    local plugin_cmd = { cfg.binary, "internal", "rex-block" }
    if opts.resume == false then
      table.insert(plugin_cmd, "--no-resume")
    end
    rex.plugin({
      name = EXTERNAL_CREATOR,
      command = plugin_cmd,
    })
  end

  local function live_action(name, title, command, shortcut, keywords)
    rex.action({
      name = "rex_scope_" .. name,
      title = "Rex Scope " .. title,
      description = title .. " in the focused Scope review (" .. shortcut .. ")",
      category = "Rex Scope",
      keywords = "review diff " .. keywords,
      run = function(ctx)
        if not ctx or type(ctx.block_id) ~= "string" or not ctx.block_id:match("%S") then
          error("Focus a Scope review first", 0)
        end
        if has_external_block() and type(rex.block) == "table" and type(rex.block.call) == "function" then
          local blocks = list_session_blocks()
          local focused_is_shell = false
          for _, block in ipairs(blocks) do
            if type(block) == "table" and block.block_id == ctx.block_id and not is_external_scope_block(block) then
              focused_is_shell = true
              break
            end
          end
          if not focused_is_shell then
            local status = call_external_action(ctx.block_id, command, nil)
            return { block_id = ctx.block_id, status = status }
          end
        end
        if ctx.server ~= nil then
          error("Use " .. shortcut .. " inside the remote Scope review", 0)
        end
        local status = run_action({ cfg.binary, "internal", "action", "--block", ctx.block_id, command })
        return { block_id = ctx.block_id, status = status }
      end,
    })
  end

  live_action("open_threads", "Open Threads", "threads", "d", "comments discussion drawer")
  live_action("toggle_inline_threads", "Toggle Inline Threads", "toggle-threads", "t", "comments hide show")
  live_action("toggle_agent_notes", "Toggle Agent Notes", "toggle-notes", "g a", "guidance hide show")

  rex.action({
    name = "rex_scope_toggle",
    title = "Toggle Rex Scope",
    description = "Open or close Rex Scope code review in a split, floating layer, or tab",
    category = "Rex Scope",
    keywords = "review diff symbol scope toggle",
    args = {
      placement = "string?",
      file = "string?",
      symbol = "string?",
    },
    run = function(ctx, args)
      args = args or {}
      local has_target = (args.file and args.file ~= "") or (args.symbol and args.symbol ~= "")
      local has_placement = args.placement and args.placement ~= ""

      local focused = find_review(ctx, nil)
      if focused and not has_target and not has_placement then
        close_block(ctx, focused.block_id)
        return { toggled = "closed", block_id = focused.block_id }
      end

      local cwd, cancelled = resolve_local_repo_cwd(ctx, cfg, detect_cwd(ctx))
      if cancelled then
        return { toggled = "cancelled" }
      end
      local existing = focused or find_review(ctx, cwd)
      local agent_block = ctx and ctx.block_id or nil
      if existing then
        close_block(ctx, existing.block_id)
        if not has_target and not has_placement then
          return { toggled = "closed", block_id = existing.block_id }
        end
        if agent_block == existing.block_id then
          agent_block = nil
        end
      end

      -- Spawning inside the session's terminal block works for both local
      -- and remote (ctx.server ~= nil) Rex sessions without running local rex.exec.
      local res = launch_review_block(ctx, cfg, args.placement or cfg.placement, cwd, agent_block, {
        file = args.file,
        symbol = args.symbol,
      })
      return { toggled = "opened", result = res }
    end,
  })

  rex.action({
    name = "rex_scope_quick_open",
    title = "Rex Scope Quick Open",
    description = "Pick a changed file or symbol and jump straight to it in Rex Scope",
    category = "Rex Scope",
    keywords = "review diff symbol file jump quick open",
    run = function(ctx)
      local cwd = detect_cwd(ctx)

      -- On remote sessions, rex.exec runs locally on the client machine rather
      -- than the remote host, so open Rex Scope directly in the remote session.
      if ctx and ctx.server ~= nil then
        rex.log("rex-scope: remote session detected; opening Rex Scope directly in session")
        return open_or_focus_target(ctx, cfg, cwd, nil, nil)
      end

      local cancelled
      cwd, cancelled = resolve_local_repo_cwd(ctx, cfg, cwd)
      if cancelled then
        return nil
      end

      local cmd = { cfg.binary, "internal", "pick", "--json" }
      if cwd then
        table.insert(cmd, "--cwd")
        table.insert(cmd, cwd)
      end

      local exec_res = rex.exec(cmd)
      if not exec_res or not exec_res.ok or type(exec_res.stdout) ~= "string" or exec_res.stdout == "" then
        rex.log("rex-scope: pick failed; opening Rex Scope directly")
        return open_or_focus_target(ctx, cfg, cwd, nil, nil)
      end

      local decoded_ok, decoded = pcall(rex.json.decode, exec_res.stdout)
      if not decoded_ok or type(decoded) ~= "table" then
        return open_or_focus_target(ctx, cfg, cwd, nil, nil)
      end

      local raw_items = decoded.items or decoded
      local pick_items = {}
      local lookup = {}

      for idx, entry in ipairs(raw_items) do
        if type(entry) == "table" then
          local id = tostring(entry.id or idx)
          local file = entry.file or entry.path
          local symbol = entry.symbol or entry.symbol_path
          local title = entry.title or symbol or file or id
          local subtitle = entry.subtitle or (symbol and file or "")
          local icon = valid_pick_icon(entry.kind or (symbol and "symbol" or "file"))
          local detail = format_pick_detail(entry)

          table.insert(pick_items, {
            id = id,
            title = title,
            subtitle = subtitle,
            detail = detail,
            icon = icon,
          })
          lookup[id] = { file = file, symbol = symbol }
        end
      end

      if #pick_items == 0 then
        return open_or_focus_target(ctx, cfg, cwd, nil, nil)
      end

      -- rex.ui.pick MUST be called directly inside run, never inside pcall.
      local chosen = rex.ui.pick({
        title = "Rex Scope",
        placeholder = "Jump to changed file or symbol...",
        items = pick_items,
      })

      if not chosen then
        return nil
      end

      local chosen_id = type(chosen) == "table" and chosen.id or tostring(chosen)
      local target = lookup[chosen_id]
      if target then
        return open_or_focus_target(ctx, cfg, cwd, target.file, target.symbol)
      end
      return open_or_focus_target(ctx, cfg, cwd, nil, nil)
    end,
  })

  rex.action({
    name = "rex_scope_open_viewer",
    title = "Open Rex File Viewer",
    description = "Open Rex's native file viewer beside the active pane for full-file context",
    category = "Rex Scope",
    keywords = "viewer file preview context scope",
    args = {
      path = "string?",
    },
    run = function(ctx, args)
      args = args or {}
      local path = args.path
      if type(path) ~= "string" or path == "" then
        path = detect_cwd(ctx)
      end

      local blocks = list_session_blocks()
      local window_id = current_window_id(blocks, ctx)
      local existing = find_viewer_block(blocks, window_id)
      if existing and existing.block_id then
        if type(path) == "string" and path ~= "" then
          pcall(rex.block.call, "com.superlogical.viewer", "open", {
            block_id = existing.block_id,
            items = {
              { kind = "file", name = path_basename(path) or path, path = path },
            },
            index = 0,
          })
        end
        rex.session.focus_block({ block_id = existing.block_id })
        return { viewer_block_id = existing.block_id }
      end

      local options = {}
      if type(path) == "string" and path ~= "" then
        options.path = path
      end

      local viewer_layout = rex.layout.block({
        flavor = "com.superlogical.viewer.file",
        label = "rex-scope-viewer",
        options = options,
      })

      return rex.session.new_split({
        anchor_id = ctx and ctx.block_id or nil,
        direction = "horizontal",
        side = "after",
        ratio = 0.45,
        layout = viewer_layout,
        focus = false,
      })
    end,
  })

  rex.action({
    name = "rex_scope_choose_placement",
    title = "Open Rex Scope (Choose Placement)",
    description = "Choose whether to open Rex Scope in a right split, bottom split, floating layer, or tab",
    category = "Rex Scope",
    keywords = "review layout split float layer tab placement",
    run = function(ctx)
      -- rex.ui.pick MUST be called directly inside run, never inside pcall.
      local chosen = rex.ui.pick({
        title = "Rex Scope Placement",
        placeholder = "Choose where to open Rex Scope...",
        items = {
          {
            id = "right",
            title = "Right Split",
            subtitle = "Side-by-side beside the active pane",
            icon = "code",
          },
          {
            id = "down",
            title = "Bottom Split",
            subtitle = "Stacked below the active pane",
            icon = "terminal",
          },
          {
            id = "layer",
            title = "Floating Layer",
            subtitle = "Centered overlay above the current window",
            icon = "star",
          },
          {
            id = "tab",
            title = "Dedicated Tab",
            subtitle = "Full-width tab in this session",
            icon = "document",
          },
          {
            id = "tab_viewer",
            title = "Review Tab + File Viewer",
            subtitle = "Dedicated tab with synced native com.superlogical.viewer.file split",
            icon = "document",
          },
        },
      })

      if not chosen then
        return nil
      end

      local placement = type(chosen) == "table" and chosen.id or tostring(chosen)
      local cwd = detect_cwd(ctx)
      local cancelled
      cwd, cancelled = resolve_local_repo_cwd(ctx, cfg, cwd)
      if cancelled then
        return nil
      end
      local existing = find_review(ctx, cwd)
      local agent_block = ctx and ctx.block_id or nil
      if existing then
        if agent_block == existing.block_id then
          agent_block = nil
        end
        close_block(ctx, existing.block_id)
      end

      return launch_review_block(ctx, cfg, placement, cwd, agent_block, nil)
    end,
  })

  if is_callable(rex.plugin) then
    pcall(rex.plugin, {
      name = "rex_scope_inbox",
      module = "rex_scope_inbox",
      settings = { binary = cfg.binary },
    })
  end

  rex.action({
    name = "rex_scope_inbox",
    title = "Rex Scope: Review Inbox",
    description = "Open the Review Inbox block listing waiting threads, agent replies, and open PR reviews",
    category = "Rex Scope",
    keywords = "review inbox threads pr waiting agents",
    run = function(ctx)
      local cwd = detect_cwd(ctx)
      return rex.session.new_split({
        anchor_id = ctx and ctx.block_id or nil,
        direction = "horizontal",
        side = "before",
        ratio = 0.3,
        focus = true,
        layout = rex.layout.block({
          flavor = "app.messense.rex-scope.inbox",
          label = "Review Inbox",
          options = { cwd = cwd },
        }),
      })
    end,
  })

  rex.mode("scope", { exclusive = true })
  rex.bind("scope/o", "rex_scope_quick_open")
  rex.bind("scope/v", "rex_scope_open_viewer")
  rex.bind("scope/z", "pane.zoom")
  rex.bind("scope/escape", "client.mode.exit")

  local os_name = detect_os()
  local default_toggle_key, default_quick_key = default_keys_for_os(os_name)

  for _, key in ipairs(resolve_key_bindings(opts.key, default_toggle_key, os_name)) do
    rex.bind(key, "rex_scope_toggle")
  end

  for _, quick_key in ipairs(resolve_key_bindings(opts.quick_open_key, default_quick_key, os_name)) do
    rex.bind(quick_key, "rex_scope_quick_open")
  end
end

return M
