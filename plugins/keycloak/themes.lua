local M = {}

local OUTPUT_LINES = 20
local CONTAINER_DIR = "/opt/keycloak/themes/"
local HOST_DIR = "/plugins/keycloak-themes/"
local ROOT_USER = "0"

local function resolve(base, path)
  if path:sub(1, 1) == "/" then
    return path
  end
  return base .. "/" .. path
end

local function last_lines(text, count)
  local lines = {}
  for line in text:gmatch("[^\n]+") do
    lines[#lines + 1] = line
  end
  return table.concat(lines, "\n", math.max(1, #lines - count + 1))
end

local function build(entry, index, ctx)
  local cwd = entry.cwd and resolve(ctx.base_dir, entry.cwd) or ctx.base_dir
  local result = coxia.exec({ "sh", "-c", "exec 2>&1\n" .. entry.build }, { cwd = cwd })
  if result.code == 0 then
    return
  end
  local output = last_lines(result.stdout, OUTPUT_LINES)
  error(
    "keycloak: themes[" .. index .. "].build `" .. entry.build .. "` exited with code " .. result.code .. ":\n" .. output,
    0
  )
end

local function check_name(name, jar)
  if name == "." or name == ".." or not name:match("^[%w%-._]+$") then
    error("keycloak: " .. jar .. " holds a theme named `" .. name .. "`, which is not a usable folder name", 0)
  end
end

local function themes_in(jar)
  local found = {}
  for _, entry in ipairs(coxia.zip.list(jar)) do
    local name, kind = entry:match("^theme/([^/]+)/([^/]+)/")
    if name then
      check_name(name, jar)
      found[name] = found[name] or {}
      found[name][kind] = true
    end
  end
  if next(found) == nil then
    error("keycloak: " .. jar .. " holds no theme (no theme/<name>/<type>/ folder)", 0)
  end
  return found
end

local function owner_key(svc, name)
  return "theme:" .. svc.project .. ":" .. svc.name .. ":" .. name
end

local function check_owner(svc, ctx, name, jar, running)
  local owner = ctx.store:get(owner_key(svc, name))
  if not owner or owner.env == ctx.env or owner.jar == jar or not running[owner.env] then
    return
  end
  error(
    "keycloak: theme "
      .. name
      .. " is installed by running env "
      .. owner.env
      .. " from "
      .. owner.jar
      .. "; give one of them another themeName",
    0
  )
end

local function in_container(svc, ctx, argv)
  local result = coxia.compose.exec(svc.name, argv, { user = ROOT_USER, env = ctx.env })
  if result.code ~= 0 then
    error("keycloak: `" .. table.concat(argv, " ") .. "` failed in service `" .. svc.name .. "`: " .. result.stderr, 0)
  end
end

local function copy_in(svc, ctx, name, jar)
  local dir = ctx.state_dir .. HOST_DIR .. svc.project .. "/" .. svc.name .. "/" .. name
  local cleared = coxia.exec({ "rm", "-rf", dir })
  if cleared.code ~= 0 then
    error("keycloak: cannot clear " .. dir .. ": " .. cleared.stderr, 0)
  end
  coxia.zip.extract(jar, dir, "theme/" .. name .. "/")
  local target = CONTAINER_DIR .. name
  in_container(svc, ctx, { "rm", "-rf", target })
  coxia.compose.cp(svc.name, dir, target, { env = ctx.env })
  in_container(svc, ctx, { "chmod", "-R", "a+rX", target })
  ctx.store:set(owner_key(svc, name), { env = ctx.env, jar = jar })
end

local function running_envs()
  local running = {}
  for _, env in ipairs(coxia.state.envs()) do
    running[env] = true
  end
  return running
end

function M.install(svc, c, ctx)
  local installed = {}
  if not c.themes then
    return installed
  end
  local planned = {}
  local sources = {}
  for index, entry in ipairs(c.themes) do
    if entry.build then
      build(entry, index, ctx)
    end
    local jar = resolve(ctx.base_dir, entry.jar)
    for name, types in pairs(themes_in(jar)) do
      if sources[name] then
        error("keycloak: theme " .. name .. " is in both " .. sources[name] .. " and " .. jar .. "; keep it in one jar", 0)
      end
      sources[name] = jar
      planned[#planned + 1] = { name = name, jar = jar }
      installed[name] = types
    end
  end
  local running = running_envs()
  for _, theme in ipairs(planned) do
    check_owner(svc, ctx, theme.name, theme.jar, running)
  end
  for _, theme in ipairs(planned) do
    copy_in(svc, ctx, theme.name, theme.jar)
  end
  return installed
end

function M.realm_fields(c, installed)
  local login = c.login_theme
  if not login then
    local candidates = {}
    for name, types in pairs(installed) do
      if types.login then
        candidates[#candidates + 1] = name
      end
    end
    table.sort(candidates)
    if #candidates > 1 then
      error(
        "keycloak: the theme jars hold several login themes ("
          .. table.concat(candidates, ", ")
          .. "); set `login_theme` to one of them",
        0
      )
    end
    login = candidates[1]
  end
  return { login = login, account = c.account_theme, email = c.email_theme }
end

return M
