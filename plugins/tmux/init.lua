local PANE_SCRIPT = table.concat({
  "COXIA_WAIT=0",
  'while [ ! -e "$COXIA_GO" ]; do',
  "  COXIA_WAIT=$((COXIA_WAIT + 1))",
  '  if [ "$COXIA_WAIT" -gt 600 ]; then echo "coxia: the start file never appeared, giving up" >&2; exit 1; fi',
  "  sleep 0.05",
  "done",
  'COXIA_SETUP=$(cat "$COXIA_GO"); rm -f "$COXIA_GO"; unset COXIA_GO COXIA_WAIT',
  'eval "$COXIA_SETUP"; unset COXIA_SETUP; eval "$COXIA_RUN"',
}, "\n")
local RESERVED_VARS = { COXIA_GO = true, COXIA_RUN = true, COXIA_WAIT = true, COXIA_SETUP = true }
local WINDOW_KINDS = { "proc", "cmd", "dir", "logs" }
local ALLOWED_PAIRS = { ["cmd"] = true, ["dir"] = true, ["logs"] = true, ["proc"] = true, ["cmd,dir"] = true }
local LOCK_TIMEOUT_SECS = 30
local LOCK_INTERVAL_MS = 20
local WINDOW_OPTION = "@coxia_window"
local PANE_OPTION = "@coxia_pane"

local busy = false

local function trim(text)
  return (text:gsub("%s+$", ""))
end

local function quote(text)
  return "'" .. text:gsub("'", "'\\''") .. "'"
end

local function slug_of(env)
  return (env:gsub("[:.]", "-"))
end

local function session_of(env)
  return "coxia-" .. slug_of(env)
end

local function tmux(args)
  local argv = { "tmux" }
  for _, arg in ipairs(args) do
    argv[#argv + 1] = arg
  end
  return coxia.exec(argv)
end

local function run(args)
  local result = tmux(args)
  if result.code ~= 0 then
    error("tmux " .. args[1] .. ": " .. trim(result.stderr), 0)
  end
  return result.stdout
end

local function has_session(session)
  return tmux({ "has-session", "-t", "=" .. session }).code == 0
end

local function exclusive(action)
  coxia.wait.poll(function()
    return not busy
  end, LOCK_TIMEOUT_SECS, LOCK_INTERVAL_MS)
  busy = true
  local ok, result = pcall(action)
  busy = false
  if not ok then
    error(result, 0)
  end
  return result
end

local function base_index()
  local result = tmux({ "start-server", ";", "show", "-gv", "base-index" })
  return tonumber(trim(result.stdout)) or 0
end

local function windows_of(session)
  local format = "#{window_index}\t#{window_name}\t#{window_id}\t#{" .. WINDOW_OPTION .. "}"
  local out = run({ "list-windows", "-t", "=" .. session, "-F", format })
  local found = {}
  for index, name, id, key in out:gmatch("(%d+)\t([^\t\n]*)\t(@%d+)\t([^\t\n]*)") do
    found[#found + 1] = { index = tonumber(index), name = name, id = id, key = key }
  end
  return found
end

local function find_window(session, key)
  for _, window in ipairs(windows_of(session)) do
    if window.key == key then
      return window
    end
  end
end

local function next_index(windows, floor)
  local last = floor - 1
  for _, window in ipairs(windows) do
    last = math.max(last, window.index)
  end
  return last + 1
end

local function create_in_new_session(session, spec, flags)
  local args = { "new-session", "-d", "-s", session, "-n", spec.name }
  for _, flag in ipairs(flags) do
    args[#args + 1] = flag
  end
  local id, pid, actual, pane = run(args):match("(@%d+) (%d+) (%d+) (%%%d+)")
  local target = spec.index or spec.floor
  if target and tonumber(actual) ~= target then
    run({ "move-window", "-s", id, "-t", "=" .. session .. ":" .. target })
  end
  return id, tonumber(pid), pane
end

local function create_in_session(session, spec, flags)
  local windows = windows_of(session)
  local taken = {}
  for _, window in ipairs(windows) do
    taken[window.index] = true
  end
  local index = spec.index
  if not index or taken[index] then
    index = next_index(windows, spec.floor or 0)
  end
  local args = { "new-window", "-t", "=" .. session .. ":" .. index, "-n", spec.name }
  for _, flag in ipairs(flags) do
    args[#args + 1] = flag
  end
  local id, pid, pane = run(args):match("(@%d+) (%d+) %d+ (%%%d+)")
  return id, tonumber(pid), pane
end

local function release_stale(session, key)
  local format = "#{pane_id}\t#{" .. PANE_OPTION .. "}"
  local out = run({ "list-panes", "-s", "-t", "=" .. session, "-F", format })
  for pane, owner in out:gmatch("(%%%d+)\t([^\t\n]*)") do
    if owner == key then
      tmux({ "kill-pane", "-t", pane })
    end
  end
  if has_session(session) then
    local window = find_window(session, key)
    if window then
      tmux({ "set-option", "-w", "-u", "-t", window.id, WINDOW_OPTION })
    end
  end
end

local function create_window(session, spec)
  local flags = { "-P", "-F", "#{window_id} #{pane_pid} #{window_index} #{pane_id}" }
  if spec.cwd then
    flags[#flags + 1] = "-c"
    flags[#flags + 1] = spec.cwd
  end
  for _, entry in ipairs(spec.environment or {}) do
    flags[#flags + 1] = "-e"
    flags[#flags + 1] = entry
  end
  for _, word in ipairs(spec.command or {}) do
    flags[#flags + 1] = word
  end
  return exclusive(function()
    if spec.reclaim and has_session(session) then
      release_stale(session, spec.key)
    end
    local id, pid, pane
    if has_session(session) then
      id, pid, pane = create_in_session(session, spec, flags)
    else
      id, pid, pane = create_in_new_session(session, spec, flags)
    end
    run({ "set-option", "-w", "-t", id, WINDOW_OPTION, spec.key })
    run({ "set-option", "-p", "-t", pane, PANE_OPTION, spec.key })
    return { id, pid, pane }
  end)
end

local function sorted_names(map)
  local names = {}
  for name in pairs(map) do
    names[#names + 1] = name
  end
  table.sort(names)
  return names
end

local function process_path(env, name)
  local process = env.processes[name]
  return process and process.path
end

local function first_process_path(env, ctx)
  local first = sorted_names(env.processes)[1]
  return first and env.processes[first].path or ctx.base_dir
end

local function expand_dir(value, env, ctx)
  local known = process_path(env, value)
  if known then
    return known
  end
  if value == "~" or value:sub(1, 2) == "~/" then
    return ctx.home .. value:sub(2)
  end
  if value:sub(1, 1) == "/" then
    return value
  end
  return ctx.base_dir .. "/" .. value
end

local function check(settings, env)
  local windows = settings.windows
  if not windows then
    return nil
  end
  local names, listed, runners = {}, {}, {}
  for _, window in ipairs(windows) do
    local present = {}
    for _, kind in ipairs(WINDOW_KINDS) do
      if window[kind] ~= nil then
        present[#present + 1] = kind
      end
    end
    table.sort(present)
    if not ALLOWED_PAIRS[table.concat(present, ",")] then
      error("window `" .. window.name .. "` needs exactly one of proc, cmd, dir or logs (dir may sit with cmd)", 0)
    end
    if names[window.name] then
      error("window name `" .. window.name .. "` is used twice", 0)
    end
    names[window.name] = true
    if window.proc then
      local process = env.processes[window.proc]
      if not process then
        error("window `" .. window.name .. "` names the unknown process `" .. window.proc .. "`", 0)
      end
      if process.runner and process.runner ~= "tmux" then
        error(
          "window `" .. window.name .. "` shows process `" .. window.proc .. "`, whose runner is `"
            .. process.runner .. "`; a proc window needs the tmux runner",
          0
        )
      end
      if listed[window.proc] then
        error("process `" .. window.proc .. "` is in two windows", 0)
      end
      listed[window.proc] = true
      runners[window.proc] = "tmux"
    end
  end
  return { runners = runners }
end

local function window_spec(window, env, ctx)
  if window.logs then
    local words = { quote(ctx.exe), "logs" }
    for _, name in ipairs(window.logs) do
      words[#words + 1] = quote(name)
    end
    words[#words + 1] = "--env"
    words[#words + 1] = quote(env.name)
    words[#words + 1] = "-f"
    return { cwd = ctx.base_dir, command = { table.concat(words, " ") } }
  end
  if window.cmd then
    local cwd = window.dir and expand_dir(window.dir, env, ctx) or first_process_path(env, ctx)
    return { cwd = cwd, command = { window.cmd } }
  end
  return { cwd = expand_dir(window.dir, env, ctx) }
end

local function ensure_layout_window(session, position, base, layout, env, ctx)
  local window = layout[position]
  local key = "w:" .. window.name
  if has_session(session) and find_window(session, key) then
    return
  end
  local spec = window_spec(window, env, ctx)
  spec.name = window.name
  spec.key = key
  spec.index = base + position - 1
  spec.floor = base + #layout
  create_window(session, spec)
end

local function layout_position(layout, process)
  for position, window in ipairs(layout or {}) do
    if window.proc == process then
      return position, window
    end
  end
end

local function pane_state(handle)
  local format = "#{pane_pid} #{pane_dead} #{" .. PANE_OPTION .. "}"
  local result = tmux({ "display-message", "-p", "-t", handle.pane, format })
  if result.code ~= 0 then
    return nil
  end
  local pid, dead, key = result.stdout:match("^(%d+) (%d) ([^\n]*)")
  if tonumber(pid) ~= handle.pgid or key ~= handle.key then
    return nil
  end
  return { dead = dead == "1" }
end

local function new_go_path(ctx, env)
  local script = 'umask 077; mkdir -p "$1" && mktemp -u "$1/go-$2.XXXXXXXXXX"'
  local result = coxia.exec({ "sh", "-c", script, "sh", ctx.state_dir .. "/tmux", slug_of(env) })
  if result.code ~= 0 then
    error("tmux: cannot prepare the start file: " .. trim(result.stderr), 0)
  end
  return trim(result.stdout)
end

local function go_content(proc)
  local names = sorted_names(proc.vars)
  local lines = {}
  for _, name in ipairs(names) do
    if RESERVED_VARS[name] then
      error("tmux: process `" .. proc.name .. "`: variable `" .. name .. "` is reserved by coxia", 0)
    end
    if not name:match("^[%a_][%w_]*$") then
      error("tmux: process `" .. proc.name .. "`: variable `" .. name .. "` is not a shell identifier", 0)
    end
    lines[#lines + 1] = name .. "=" .. quote(proc.vars[name])
    lines[#lines + 1] = "export " .. name
  end
  lines[#lines + 1] = "COXIA_RUN=" .. quote(proc.run)
  return table.concat(lines, "\n") .. "\n"
end

local function write_go_file(path, content)
  local script = 'umask 077; cat > "$1.part" && mv "$1.part" "$1"'
  local result = coxia.exec({ "sh", "-c", script, "sh", path }, { stdin = content })
  if result.code ~= 0 then
    error("tmux: cannot write the start file: " .. trim(result.stderr), 0)
  end
end

local function release(proc, ctx, id, pid, go, content)
  local identity = coxia.proc.identify(pid)
  if not identity then
    error("tmux: the window of `" .. proc.name .. "` closed at once", 0)
  end
  local pipe = quote(ctx.exe) .. " __logpipe " .. quote(proc.log)
  local piped = tmux({ "pipe-pane", "-o", "-t", id, pipe })
  if piped.code ~= 0 then
    error("tmux: cannot copy the output of `" .. proc.name .. "`: " .. trim(piped.stderr), 0)
  end
  write_go_file(go, content)
  return identity
end

local function start(proc, ctx)
  local session = session_of(proc.env)
  local content = go_content(proc)
  local windows = ctx.settings and ctx.settings.windows
  local spec = {
    name = proc.name,
    key = "p:" .. proc.name,
    reclaim = true,
    cwd = proc.cwd,
    environment = { "COXIA_GO=" .. new_go_path(ctx, proc.env) },
    command = { "sh", "-c", PANE_SCRIPT },
  }
  local go = spec.environment[1]:sub(#"COXIA_GO=" + 1)
  if windows then
    local base = base_index()
    local position, window = layout_position(windows, proc.name)
    spec.floor = base + #windows
    if position then
      spec.index = base + position - 1
      spec.name = window.name
    end
  end
  local created = create_window(session, spec)
  local id, pid, pane = created[1], created[2], created[3]
  local ok, identity = pcall(release, proc, ctx, id, pid, go, content)
  if not ok then
    tmux({ "kill-pane", "-t", pane })
    error(identity, 0)
  end
  return {
    session = session,
    window = id,
    pane = pane,
    key = spec.key,
    pgid = pid,
    start_ticks = identity.start_ticks,
  }
end

local function alive(handle, ctx)
  local state = pane_state(handle)
  return state ~= nil and not state.dead and coxia.proc.alive(handle)
end

local function stop(handle, grace_secs, ctx)
  local state = pane_state(handle)
  local owned = state ~= nil and (state.dead or coxia.proc.alive(handle))
  coxia.proc.stop(handle, grace_secs)
  if owned then
    tmux({ "kill-pane", "-t", handle.pane })
  end
end

local function uses_tmux(env)
  if env.settings.tmux then
    return true
  end
  for _, process in pairs(env.processes) do
    if process.runner == "tmux" then
      return true
    end
  end
  return false
end

local function before_up(env, ctx)
  local settings = env.settings.tmux
  local layout = settings and settings.windows
  if not layout then
    return
  end
  local session = session_of(env.name)
  local base = base_index()
  for position, window in ipairs(layout) do
    if not window.proc then
      ensure_layout_window(session, position, base, layout, env, ctx)
    end
  end
end

local function after_down(env, ctx)
  if not uses_tmux(env) then
    return
  end
  coxia.exec({ "sh", "-c", 'rm -f "$1"/go-"$2".*', "sh", ctx.state_dir .. "/tmux", slug_of(env.name) })
  local session = session_of(env.name)
  local ok, exists = pcall(has_session, session)
  if ok and exists then
    run({ "kill-session", "-t", "=" .. session })
  end
end

local function attach(args, ctx)
  local env = args[1] or ctx.env
  if not env then
    error("tmux attach: no environment applies here, name one", 0)
  end
  local session = session_of(env)
  if not has_session(session) then
    error("tmux attach: env `" .. env .. "` has no session `" .. session .. "`, run `coxia up " .. env .. "` first", 0)
  end
  local inside = os.getenv("TMUX")
  local action = (inside and inside ~= "") and "switch-client" or "attach"
  local code = coxia.exec_tty({ "tmux", action, "-t", "=" .. session })
  if code ~= 0 then
    error("tmux " .. action .. " exited with " .. code, 0)
  end
end

local function render_status(envs)
  local parts = {}
  for _, entry in ipairs(envs) do
    if entry.live then
      parts[#parts + 1] = "● " .. entry.name
    end
  end
  return table.concat(parts, " ")
end

return coxia.plugin {
  name = "tmux",
  api = 1,
  env_settings = {
    windows = coxia.schema.opt(coxia.schema.list({
      name = "string",
      proc = "string?",
      cmd = "string?",
      dir = "string?",
      logs = coxia.schema.opt(coxia.schema.list("string")),
    })),
  },
  check = check,
  runners = { tmux = { start = start, stop = stop, alive = alive } },
  commands = {
    ["tmux attach"] = {
      help = "Switch to the session of an environment, or attach to it",
      run = attach,
    },
  },
  formats = { ["tmux-status"] = { render = render_status } },
  hooks = { before_up = before_up, after_down = after_down },
}
