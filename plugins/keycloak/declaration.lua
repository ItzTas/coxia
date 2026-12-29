local admin = require("keycloak.admin")
local secrets = require("keycloak.secrets")

local M = {}

local GROUP_KEYS = { name = true, roles = true, children = true }

local function check_groups(groups, parent)
  for index, group in ipairs(groups or {}) do
    local label = (parent or "groups") .. "[" .. index .. "]"
    if type(group) ~= "table" or type(group.name) ~= "string" then
      error("keycloak: `" .. label .. "` needs a string `name`", 0)
    end
    for key in pairs(group) do
      if not GROUP_KEYS[key] then
        error("keycloak: `" .. label .. "` has an unknown key `" .. tostring(key) .. "`, accepted: children, name, roles", 0)
      end
    end
    if group.name == "" or group.name:find("/", 1, true) then
      error("keycloak: `" .. label .. ".name` cannot be empty or contain `/`", 0)
    end
    if group.roles ~= nil and type(group.roles) ~= "table" then
      error("keycloak: `" .. label .. ".roles` must be a list of strings", 0)
    end
    if group.children ~= nil and type(group.children) ~= "table" then
      error("keycloak: `" .. label .. ".children` must be a list of groups", 0)
    end
    check_groups(group.children, label .. ".children")
  end
end

local function is_list_of_strings(value)
  if type(value) ~= "table" then
    return false
  end
  local count = 0
  for key, item in pairs(value) do
    count = count + 1
    if math.type(key) ~= "integer" or key < 1 or type(item) ~= "string" then
      return false
    end
  end
  return #value == count
end

local function check_client_roles(map, where)
  for key, roles in pairs(map or {}) do
    if type(key) ~= "string" then
      error("keycloak: " .. where .. ": keys must be client ids (strings), found " .. type(key), 0)
    end
    if not is_list_of_strings(roles) then
      error("keycloak: " .. where .. "[" .. key .. "] must be a list of role names", 0)
    end
  end
end

local function check_clients(clients)
  for _, client in ipairs(clients or {}) do
    if client.service_account ~= nil and client.public == true then
      error("keycloak: clients[" .. client.id .. "]: a client with service_account is confidential, remove public = true", 0)
    end
    if client.service_account then
      check_client_roles(client.service_account.client_roles, "clients[" .. client.id .. "].service_account.client_roles")
    end
    local where = "keycloak: clients[" .. client.id .. "].secret"
    if client.secret == "" then
      error(where .. " cannot be empty", 0)
    end
    if client.secret ~= nil and not secrets.confidential(client) then
      error(where .. ": only a confidential client has a secret, set public = false or declare service_account", 0)
    end
  end
end

local SMTP_VALUES = { string = true, number = true, boolean = true }

local function check_smtp(smtp)
  if not smtp then
    return
  end
  if type(smtp.host) ~= "string" or smtp.host == "" then
    error("keycloak: `smtp.host` must be the name of a mail server", 0)
  end
  for key, value in pairs(smtp) do
    if type(key) ~= "string" or not SMTP_VALUES[type(value)] then
      error("keycloak: `smtp." .. tostring(key) .. "` must be a named string, number or boolean", 0)
    end
  end
end

function M.check(c)
  check_groups(c.groups)
  check_smtp(c.smtp)
  admin.check(c)
  check_clients(c.clients)
  for _, user in ipairs(c.users or {}) do
    check_client_roles(user.client_roles, "users[" .. user.name .. "].client_roles")
  end
end

return M
