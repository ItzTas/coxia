local M = {}

local TOKEN_PATH = "/protocol/openid-connect/token"
local TIMEOUT_SECS = 30
local ACCEPTED = "--client ID, --json"

local function escape(text)
  return (tostring(text):gsub("[^%w%-._~]", function(char)
    return string.format("%%%02X", char:byte())
  end))
end

function M.parse(args)
  local parsed = { positional = {} }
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

function M.pick_client(c, flag)
  local clients = c.clients or {}
  if flag then
    for _, client in ipairs(clients) do
      if client.id == flag then
        return client
      end
    end
    error("keycloak: client `" .. flag .. "` is not declared, declared clients: " .. declared_ids(clients), 0)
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

local function request(url, realm, client, secret, user)
  local form = {
    grant_type = "password",
    client_id = client.id,
    username = user.name:lower(),
    password = user.password,
    client_secret = secret,
  }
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
  if #parsed.positional ~= 1 then
    error("keycloak: usage: token <user> [--client ID] [--json]", 0)
  end
  local user = M.pick_user(c, parsed.positional[1])
  local client = M.pick_client(c, parsed.client)
  local secret = client.public == false and secret_of(client.id) or nil
  local response = request(url, c.realm, client, secret, user)
  if parsed.json then
    print(coxia.json.encode({ version = 1, token = response }))
  else
    print(response.access_token)
  end
end

return M
