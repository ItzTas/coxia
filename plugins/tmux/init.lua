local PANE_SCRIPT = 'while [ ! -e "$COXIA_GO" ]; do sleep 0.05; done; rm -f "$COXIA_GO"; eval "$COXIA_RUN"'
local WINDOW_KINDS = { "proc", "cmd", "dir", "logs" }
local ALLOWED_PAIRS = { ["cmd"] = true, ["dir"] = true, ["logs"] = true, ["proc"] = true, ["cmd,dir"] = true }
local LOCK_TIMEOUT_SECS = 30
local LOCK_INTERVAL_MS = 20

local busy = false

local function trim(text)
  return (text:gsub("%s+$", ""))
end

local function quote(text)
  return "'" .. text:gsub("'", "'\\''") .. "'"
end

local function session_of(env)
  return "coxia-" .. env:gsub("[:.]", "-")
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
  local out = run({ "list-windows", "-t", "=" .. session, "-F", "#{window_index}\t#{window_name}\t#{window_id}" })
  local found = {}
  for index, name, id in out:gmatch("(%d+)\t([^\t\n]*)\t(@%d+)") do
    found[#found + 1] = { index = tonumber(index), name = name, id = id }
  end
  return found
end

local function next_index(session, floor)
  local last = floor - 1
  for _, window in ipairs(windows_of(session)) do
    last = math.max(last, window.index)
  end
  return last + 1
end

local function create_in_new_session(session, spec, flags)
  local args = { "new-session", "-d", "-s", session, "-n", spec.name }
  for _, flag in ipairs(flags) do
    args[#args + 1] = flag
  end
  local created = run(args)
  local id, pid, actual = created:match("(@%d+) (%d+) (%d+)")
  if spec.index and tonumber(actual) ~= spec.index then
    run({ "move-window", "-s", id, "-t", "=" .. session .. ":" .. spec.index })
  end
  return id, tonumber(pid)
end

local function create_in_session(session, spec, flags)
  local index = spec.index or next_index(session, spec.floor)
  local args = { "new-window", "-t", "=" .. session .. ":" .. index, "-n", spec.name }
  if spec.index then
    args[#args + 1] = "-k"
  end
  for _, flag in ipairs(flags) do
    args[#args + 1] = flag
  end
  local id, pid = run(args):match("(@%d+) (%d+)")
  return id, tonumber(pid)
end

local function create_window(session, spec)
  local flags = { "-P", "-F", "#{window_id} #{pane_pid} #{window_index}" }
  if spec.cwd then
    flags[#flags + 1] = "-c"
    flags[#flags + 1] = spec.cwd
  end
  local names = {}
  for key in pairs(spec.vars or {}) do
    names[#names + 1] = key
  end
  table.sort(names)
  for _, key in ipairs(names) do
    flags[#flags + 1] = "-e"
    flags[#flags + 1] = key .. "=" .. spec.vars[key]
  end
  for _, word in ipairs(spec.command or {}) do
    flags[#flags + 1] = word
  end
  return exclusive(function()
    if has_session(session) then
      return { create_in_session(session, spec, flags) }
    end
    return { create_in_new_session(session, spec, flags) }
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

local function validate(window, env)
  local present = {}
  for _, kind in ipairs(WINDOW_KINDS) do
    if window[kind] ~= nil then
      present[#present + 1] = kind
    end
  end
  table.sort(present)
  if not ALLOWED_PAIRS[table.concat(present, ",")] then
    error("tmux: window `" .. window.name .. "` needs exactly one of proc, cmd, dir or logs (dir may sit with cmd)", 0)
  end
  if window.proc and not env.processes[window.proc] then
    error("tmux: window `" .. window.name .. "` names the unknown process `" .. window.proc .. "`", 0)
  end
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

local function ensure_layout_window(session, position, base, window, env, ctx)
  local index = base + position - 1
  if has_session(session) then
    for _, existing in ipairs(windows_of(session)) do
      if existing.index == index and existing.name == window.name then
        return
      end
    end
  end
  local spec = window_spec(window, env, ctx)
  spec.name = window.name
  spec.index = index
  create_window(session, spec)
end

local function layout_position(layout, process)
  for position, window in ipairs(layout or {}) do
    if window.proc == process then
      return position, window
    end
  end
end

local function window_state(handle)
  local result = tmux({ "display-message", "-p", "-t", handle.window, "#{pane_pid} #{pane_dead}" })
  if result.code ~= 0 then
    return nil
  end
  local pid, dead = result.stdout:match("^(%d+) (%d)")
  if tonumber(pid) ~= handle.pgid then
    return nil
  end
  return { dead = dead == "1" }
end

local function new_go_path(ctx)
  local script = 'umask 077; mkdir -p "$1" && mktemp -u "$1/go.XXXXXXXXXX"'
  local result = coxia.exec({ "sh", "-c", script, "sh", ctx.state_dir .. "/tmux" })
  if result.code ~= 0 then
    error("tmux: cannot prepare the start file: " .. trim(result.stderr), 0)
  end
  return trim(result.stdout)
end

local function create_go_file(path)
  local result = coxia.exec({ "sh", "-c", 'umask 077; : > "$1"', "sh", path })
  if result.code ~= 0 then
    error("tmux: cannot create the start file: " .. trim(result.stderr), 0)
  end
end

local function start(proc, ctx)
  local session = session_of(proc.env)
  local windows = ctx.settings and ctx.settings.windows
  local position, window = layout_position(windows, proc.name)
  local spec = {
    name = window and window.name or proc.name,
    index = position and base_index() + position - 1,
    floor = base_index() + #(windows or {}),
    cwd = proc.cwd,
    vars = {},
    command = { "sh", "-c", PANE_SCRIPT },
  }
  for key, value in pairs(proc.vars) do
    spec.vars[key] = value
  end
  local go = new_go_path(ctx)
  spec.vars.COXIA_GO = go
  spec.vars.COXIA_RUN = proc.run
  local created = create_window(session, spec)
  local id, pid = created[1], created[2]
  local identity = coxia.proc.identify(pid)
  local pipe = quote(ctx.exe) .. " __logpipe " .. quote(proc.log)
  local piped = tmux({ "pipe-pane", "-o", "-t", id, pipe })
  if not identity or piped.code ~= 0 then
    tmux({ "kill-window", "-t", id })
    error("tmux: the window of `" .. proc.name .. "` did not start: " .. trim(piped.stderr), 0)
  end
  create_go_file(go)
  return { session = session, window = id, pgid = pid, start_ticks = identity.start_ticks }
end

local function alive(handle, ctx)
  local state = window_state(handle)
  return state ~= nil and not state.dead and coxia.proc.alive(handle)
end

local function stop(handle, grace_secs, ctx)
  coxia.proc.stop(handle, grace_secs)
  if window_state(handle) then
    tmux({ "kill-window", "-t", handle.window })
  end
end

local function before_up(env, ctx)
  local settings = env.settings.tmux
  local layout = settings and settings.windows
  if not layout then
    return
  end
  for _, window in ipairs(layout) do
    validate(window, env)
  end
  local session = session_of(env.name)
  local base = base_index()
  for position, window in ipairs(layout) do
    if not window.proc then
      ensure_layout_window(session, position, base, window, env, ctx)
    end
  end
end

local function after_down(env, ctx)
  local session = session_of(env.name)
  if has_session(session) then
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
