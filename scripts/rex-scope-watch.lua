-- Companion `rex do` event watcher for rex-scope.
-- Usage:
--   rex do rex-scope-watch.lua agent_block=<BLOCK_ID> review_block=<BLOCK_ID> review=<REVIEW_ID> [binary=rex-scope] [cwd=<PATH>]

local args = rex.args or {}
local target_agent = args.agent_block
local review_block = args.review_block
local binary = args.binary or "rex-scope"
local cwd = args.cwd

local last_state = {}

-- An agent that is already working must not look like one that starts now.
local state_priority = { working = 3, blocked = 2, error = 1 }
if target_agent and target_agent ~= "" then
  local ok, status = pcall(rex.block.call, "com.superlogical.terminal", "program_status", { block_id = target_agent })
  local records = ok and type(status) == "table" and status.records or {}
  local best, best_rank = nil, -1
  for _, record in ipairs(records) do
    local s = type(record) == "table" and type(record.state) == "string" and record.state or nil
    if s then
      local rank = state_priority[s] or 0
      if rank >= best_rank then
        best, best_rank = s, rank
      end
    end
  end
  last_state[target_agent] = best
end

local function run_scope_cmd(subargs)
  local cmd = { binary }
  for _, a in ipairs(subargs) do
    table.insert(cmd, a)
  end
  if type(args.review) == "string" and args.review ~= "" then
    table.insert(cmd, "--review")
    table.insert(cmd, args.review)
  end
  if type(cwd) == "string" and cwd ~= "" then
    table.insert(cmd, "--cwd")
    table.insert(cmd, cwd)
  end
  local ok, res = pcall(rex.exec, cmd)
  if not ok then
    rex.log("rex-scope-watch: exec error: " .. tostring(res))
  elseif res and not res.ok and res.stderr and res.stderr ~= "" then
    rex.log("rex-scope-watch: " .. res.stderr)
  end
end

rex.on("terminal.program_status_changed", function(ctx, ev)
  if type(ev) ~= "table" then
    return
  end

  local block_id = (type(ctx) == "table" and ctx.block_id) or ev.block_id or ev.block or target_agent
  if not block_id or block_id == "" then
    return
  end
  if target_agent and target_agent ~= "" and block_id ~= target_agent then
    return
  end
  if review_block and review_block ~= "" and block_id == review_block then
    return
  end

  local record = ev.record
  local state = (type(record) == "table" and record.state) or ev.state
  if type(state) ~= "string" then
    return
  end

  local prev = last_state[block_id]
  last_state[block_id] = state

  -- Coming back from "blocked" continues the same turn.
  if state == "working" and prev ~= "working" and prev ~= "blocked" then
    run_scope_cmd({ "agent", "turn" })
  elseif (state == "idle" or state == "done") and prev ~= state then
    -- flush-queued honors each thread's auto_submit intent (Explain / Send Now auto-submits),
    -- refuses to clobber an unsent user draft in the input box, and uses atomic lock claiming.
    run_scope_cmd({ "agent", "flush-queued", "--block", block_id })
    run_scope_cmd({ "agent", "harvest", "--block", block_id })
  end
end)

rex.on("block_closed", function(ctx, ev)
  if type(ev) ~= "table" then
    return
  end

  local closed_id = (type(ctx) == "table" and ctx.block_id) or ev.block_id or ev.id
  if not closed_id then
    return
  end

  if review_block and review_block ~= "" and closed_id == review_block then
    rex.stop(0)
  elseif (not review_block or review_block == "") and target_agent and target_agent ~= "" and closed_id == target_agent then
    rex.stop(0)
  end
end)
