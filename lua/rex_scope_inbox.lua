-- Rex Scope Review Inbox block for Rex 1.1+ (`rex.block_type`).
-- Shows active agent panes, answered threads, open PR reviews, and waiting drafts
-- across worktrees using zero-daemon state-file mtime watching.

local BLOCK_NAME = "app.messense.rex-scope.inbox"

local function clean(s)
  return (tostring(s or ""):gsub("%c+", " "))
end

local function is_callable(v)
  if type(v) == "function" then
    return true
  end
  local mt = type(v) == "table" and getmetatable(v)
  return type(mt) == "table" and type(mt.__call) == "function"
end

local function style_helpers()
  if type(rex) ~= "table" or type(rex.tui) ~= "table" or not is_callable(rex.tui.style) then
    local id = function(x) return tostring(x or "") end
    return { head = id, dim = id, bold = id, accent = id, good = id, warn = id, bad = id }
  end
  local s = rex.tui.style
  return {
    head = s({ dim = true, bold = true }),
    dim = s({ dim = true }),
    bold = s({ bold = true }),
    accent = s({ fg = "cyan" }),
    good = s({ fg = "green" }),
    warn = s({ fg = "yellow" }),
    bad = s({ fg = "red" }),
  }
end

local function binary_path()
  if type(rex) == "table" and type(rex.settings) == "table" and type(rex.settings.binary) == "string" and rex.settings.binary ~= "" then
    return rex.settings.binary
  end
  return "rex-scope"
end

local function build_rows(data, st)
  local rows = {}
  local function push_heading(label, count)
    if #rows > 0 then
      rows[#rows + 1] = { selectable = false, text = { "" } }
    end
    local suffix = count and ("  " .. tostring(count)) or ""
    rows[#rows + 1] = { selectable = false, text = { st.head(label .. suffix) } }
  end

  local answered = data.answered or {}
  if #answered > 0 then
    push_heading("ANSWERED", #answered)
    for _, item in ipairs(answered) do
      rows[#rows + 1] = {
        selectable = true,
        review_id = item.review_id,
        cwd = item.repo_root,
        file = item.file,
        text = {
          st.good("● ") .. st.bold(clean(item.summary)),
          st.dim(clean(item.location) .. " · " .. clean(item.repo_name)),
        },
      }
    end
  end

  local prs = data.pull_requests or {}
  if #prs > 0 then
    push_heading("PR REVIEWS", #prs)
    for _, pr in ipairs(prs) do
      local badge = string.format("#%s", tostring(pr.number or ""))
      rows[#rows + 1] = {
        selectable = true,
        review_id = pr.review_id,
        cwd = pr.repo_root,
        text = {
          st.accent(badge .. " ") .. clean(pr.title),
          st.dim(string.format("%d draft · %d open · %s", pr.drafts or 0, pr.open or 0, clean(pr.repo_name))),
        },
      }
    end
  end

  local waiting = data.waiting_agent or {}
  if #waiting > 0 then
    push_heading("WITH AN AGENT", #waiting)
    for _, item in ipairs(waiting) do
      rows[#rows + 1] = {
        selectable = true,
        review_id = item.review_id,
        cwd = item.repo_root,
        file = item.file,
        text = {
          st.warn("◐ ") .. clean(item.summary),
          st.dim(clean(item.location) .. " · " .. clean(item.repo_name)),
        },
      }
    end
  end

  local drafts = data.drafts or {}
  if #drafts > 0 then
    push_heading("DRAFTS", #drafts)
    for _, item in ipairs(drafts) do
      rows[#rows + 1] = {
        selectable = true,
        review_id = item.review_id,
        cwd = item.repo_root,
        file = item.file,
        text = {
          "· " .. clean(item.summary),
          st.dim(clean(item.location) .. " · " .. clean(item.repo_name)),
        },
      }
    end
  end

  if #rows == 0 then
    rows[1] = { selectable = false, text = { st.dim("All caught up — no waiting threads or PR reviews.") } }
  end
  return rows
end

local function read_inbox(self)
  local cache = self.cache
  local cmd = { binary_path(), "internal", "inbox", "--json" }
  if type(self.options) == "table" and type(self.options.cwd) == "string" and self.options.cwd ~= "" then
    cmd[#cmd + 1] = "--cwd"
    cmd[#cmd + 1] = self.options.cwd
  end
  local ran, why = rex.exec(cmd, { timeout = 10 })
  if ran and ran.ok and type(ran.stdout) == "string" and ran.stdout ~= "" then
    local ok, decoded = pcall(rex.json.decode, ran.stdout)
    if ok and type(decoded) == "table" then
      cache.data = decoded
      cache.problem = nil
    else
      cache.problem = "could not decode inbox output"
    end
  else
    cache.problem = why or (ran and ran.stderr) or "rex-scope internal inbox failed"
  end
  cache.rows = build_rows(cache.data or {}, style_helpers())
  if not cache.at or cache.at < 1 or cache.at > #cache.rows then
    cache.at = 1
    for i, r in ipairs(cache.rows) do
      if r.selectable then
        cache.at = i
        break
      end
    end
  end
  self:redraw()
end

local function check_mtimes(self)
  local watch = self.cache.data and self.cache.data.watch or {}
  local stamp = ""
  for _, path in ipairs(watch) do
    local stat = rex.fs and rex.fs.stat and rex.fs.stat(path) or nil
    stamp = stamp .. ":" .. tostring(stat and stat.mtime or 0)
  end
  if stamp ~= self.cache.stamp then
    self.cache.stamp = stamp
    read_inbox(self)
  end
end

local function start(self)
  if self.cache.timer then
    return
  end
  self.cache.rows = {}
  self.cache.timer = self:every(1, check_mtimes)
  self:after(0, read_inbox)
end

local function move_selection(rows, cur, delta)
  if #rows == 0 then
    return 1
  end
  local idx = cur or 1
  for _ = 1, #rows do
    idx = idx + delta
    if idx < 1 then
      idx = #rows
    elseif idx > #rows then
      idx = 1
    end
    if rows[idx] and rows[idx].selectable then
      return idx
    end
  end
  return cur or 1
end

local function open_selected(self)
  local row = (self.cache.rows or {})[self.cache.at or 1]
  if not row or not row.selectable or not row.review_id then
    return
  end
  local args = { binary_path(), "view", "--review", row.review_id }
  if row.file and row.file ~= "" then
    args[#args + 1] = "--file"
    args[#args + 1] = row.file
  end
  local layout = type(rex.layout) == "table" and type(rex.layout.block) == "function"
      and rex.layout.block({
        flavor = "com.superlogical.terminal.shell",
        options = { command = args, cwd = row.cwd },
      })
    or {
      block = {
        flavor = "com.superlogical.terminal.shell",
        options = { command = args, cwd = row.cwd },
      },
    }
  rex.session.new_split({
    anchor_id = self.id,
    direction = "horizontal",
    side = "after",
    focus = true,
    layout = layout,
  })
end

local function register()
  if type(rex) ~= "table" or not is_callable(rex.block_type) then
    return false
  end
  rex.block_type({
    name = BLOCK_NAME,
    title = "Rex Scope Inbox",
    description = "Waiting review threads, agent replies, and open PR reviews across worktrees.",
    create = start,
    draw = function(self, frame)
      if not self.cache.timer then
        return self:after(0, start)
      end
      if self.cache.problem then
        return frame:print(1, 1, self.cache.problem)
      end
      self.cache.list = frame:list({
        items = self.cache.rows or {},
        selected = self.cache.at or 1,
        last = self.cache.list,
        columns = { {}, { align = "right" } },
        row = function(item)
          return item.text
        end,
      })
    end,
    key = function(self, event)
      local step = ({ up = -1, k = -1, down = 1, j = 1 })[event.key]
      if step then
        self.cache.at = move_selection(self.cache.rows or {}, self.cache.at or 1, step)
        self:redraw()
      elseif event.key == "enter" then
        open_selected(self)
      elseif event.key == "r" then
        read_inbox(self)
      end
    end,
    methods = {
      open = {
        title = "Open in Rex Scope",
        description = "Open the selected review in a split.",
        run = open_selected,
      },
      refresh = {
        title = "Refresh inbox",
        description = "Reload review state from disk.",
        run = function(self)
          read_inbox(self)
        end,
      },
    },
  })
  return true
end

register()

return {
  BLOCK_NAME = BLOCK_NAME,
  build_rows = build_rows,
  move_selection = move_selection,
  register = register,
}
