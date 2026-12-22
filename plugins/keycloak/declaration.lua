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

local function check_clients(clients)
  for _, client in ipairs(clients or {}) do
    local where = "keycloak: clients[" .. client.id .. "].secret"
    if client.secret == "" then
      error(where .. " cannot be empty", 0)
    end
    if client.secret ~= nil and not secrets.confidential(client) then
      error(where .. ": only a confidential client has a secret, set public = false", 0)
    end
  end
end

function M.check(c)
  check_groups(c.groups)
  admin.check(c)
  check_clients(c.clients)
end

return M
