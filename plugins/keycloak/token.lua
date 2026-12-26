local M = {}

local TOKEN_PATH = "/protocol/openid-connect/token"
local TIMEOUT_SECS = 30
local ACCEPTED = "--client ID, --param KEY=VALUE, --json"
local USAGE = "keycloak: usage: token [<user>] [--client ID] [--param KEY=VALUE]... [--json]"
local SENT_BY_COXIA = { "client_id", "client_secret", "grant_type", "password", "username" }

local function escape(text)
  return (tostring(text):gsub("[^%w%-._~]", function(char)
    return string.format("%%%02X", char:byte())
  end))
end

local function refuse_sent_by_coxia(key, where)
  for _, name in ipairs(SENT_BY_COXIA) do
    if name == key then
      error(
        "keycloak: " .. where .. " cannot set `" .. key .. "`: Coxia sends "
          .. table.concat(SENT_BY_COXIA, ", ") .. " itself",
        0
      )
    end
  end
end

local function param_of(text)
  local key, value = (text or ""):match("^([^=]+)=(.*)$")
  if not key then
    error("keycloak: `--param` needs KEY=VALUE", 0)
  end
  refuse_sent_by_coxia(key, "`--param`")
  return key, value
end

function M.parse(args)
  local parsed = { positional = {}, params = {} }
  local index = 1
  while index <= #args do
    local arg = args[index]
    if arg == "--json" then
      parsed.json = true
    elseif arg == "--client" then
      index = index + 1
      parsed.client = args[index]
      if not parsed.client then
        error("keycloak: `--client` needs a client id", 0)
      end
    elseif arg == "--param" then
      index = index + 1
      local key, value = param_of(args[index])
      parsed.params[key] = value
    elseif arg:sub(1, 2) == "--" then
      error("keycloak: unknown flag `" .. arg .. "`, accepted: " .. ACCEPTED, 0)
    else
      parsed.positional[#parsed.positional + 1] = arg
    end
    index = index + 1
  end
  return parsed
end

local function declared_ids(clients)
  local ids = {}
  for _, client in ipairs(clients) do
    ids[#ids + 1] = client.id
  end
  return table.concat(ids, ", ")
end

local function declared_client(clients, id)
  for _, client in ipairs(clients) do
    if client.id == id then
      return client
    end
  end
  error("keycloak: client `" .. id .. "` is not declared, declared clients: " .. declared_ids(clients), 0)
end

function M.pick_client(c, flag)
  local clients = c.clients or {}
  if flag then
    return declared_client(clients, flag)
  end
  local found = {}
  for _, client in ipairs(clients) do
    if client.direct_access == true then
      found[#found + 1] = client
    end
  end
  if #found ~= 1 then
    error("keycloak: set direct_access = true on one client or pass --client", 0)
  end
  return found[1]
end

function M.pick_service_account(c, flag)
  local clients = c.clients or {}
  if flag then
    local client = declared_client(clients, flag)
    if not client.service_account then
      error("keycloak: client `" .. flag .. "` has no service_account; name a user for the password grant", 0)
    end
    return client
  end
  local found = {}
  for _, client in ipairs(clients) do
    if client.service_account then
      found[#found + 1] = client
    end
  end
  if #found ~= 1 then
    error("keycloak: declare service_account on one client or pass --client", 0)
  end
  return found[1]
end

function M.pick_user(c, name)
  local users = c.users or {}
  local names = {}
  for _, user in ipairs(users) do
    if user.name == name then
      return user
    end
    names[#names + 1] = user.name
  end
  error("keycloak: user `" .. name .. "` is not declared, declared users: " .. table.concat(names, ", "), 0)
end

local function configured_params(client)
  local where = "client `" .. client.id .. "`"
  for key, value in pairs(client.token_params or {}) do
    if type(key) ~= "string" then
      error("keycloak: " .. where .. ": token_params keys must be parameter names (strings), found " .. type(key), 0)
    end
    if type(value) ~= "string" then
      error("keycloak: " .. where .. ": token_params." .. key .. " must be a string, found " .. type(value), 0)
    end
    refuse_sent_by_coxia(key, where .. " token_params")
  end
  return client.token_params or {}
end

local function form_of(configured, flags)
  local form = {}
  for _, source in ipairs({ configured, flags }) do
    for key, value in pairs(source) do
      form[key] = value ~= "" and value or nil
    end
  end
  return form
end

local function request(url, realm, form)
  local response, err = coxia.http.request {
    method = "POST",
    url = url .. "/realms/" .. escape(realm) .. TOKEN_PATH,
    form = form,
    timeout_secs = TIMEOUT_SECS,
  }
  if not response then
    error("keycloak: cannot reach " .. url .. ": " .. tostring(err), 0)
  end
  local json = response.json
  if response.status ~= 200 or type(json) ~= "table" or not json.access_token then
    local code = type(json) == "table" and json.error or ("status " .. response.status)
    local detail = type(json) == "table" and json.error_description or "no description"
    error("keycloak: " .. tostring(code) .. ": " .. tostring(detail), 0)
  end
  return json
end

function M.run(args, c, url, secret_of)
  local parsed = M.parse(args)
  if #parsed.positional > 1 then
    error(USAGE, 0)
  end
  local name = parsed.positional[1]
  local user = name and M.pick_user(c, name)
  local client = user and M.pick_client(c, parsed.client) or M.pick_service_account(c, parsed.client)
  local form = form_of(configured_params(client), parsed.params)
  form.client_id = client.id
  form.client_secret = secret_of(client)
  if user then
    form.grant_type = "password"
    form.username = user.name:lower()
    form.password = user.password
  else
    form.grant_type = "client_credentials"
  end
  local response = request(url, c.realm, form)
  if parsed.json then
    print(coxia.json.encode({ version = 1, token = response }))
  else
    print(response.access_token)
  end
end

return M
