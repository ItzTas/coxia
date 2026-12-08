local M = {}

local TOKEN_PATH = "/realms/master/protocol/openid-connect/token"
local TIMEOUT_SECS = 30
local BODY_LIMIT = 300
local PAGE = "first=0&max=1000"

local function escape(text)
  return (tostring(text):gsub("[^%w%-._~]", function(char)
    return string.format("%%%02X", char:byte())
  end))
end

local function field_errors(json)
  local parts = {}
  for _, item in ipairs(json.errors) do
    parts[#parts + 1] = (item.field and (item.field .. ": ") or "") .. tostring(item.errorMessage)
  end
  return table.concat(parts, "; ")
end

local function message_of(response)
  local json = response.json
  if type(json) == "table" and type(json.errors) == "table" and #json.errors > 0 then
    return field_errors(json)
  end
  local message = type(json) == "table" and (json.errorMessage or json.error_description or json.error or json.message)
  if type(message) == "string" and message ~= "" then
    return message
  end
  local body = (response.body or ""):gsub("%s+", " ")
  if body == "" then
    return "no message"
  end
  return body:sub(1, BODY_LIMIT)
end

local function describe(method, path, response)
  return method .. " " .. path .. " answered " .. response.status .. ": " .. message_of(response)
end

local function names_of(list, field)
  local set = {}
  for _, item in ipairs(list or {}) do
    set[item[field or "name"]] = item
  end
  return set
end

function M.connect(base, username, password)
  local token
  local api = {}

  local function login()
    local response, err = coxia.http.request {
      method = "POST",
      url = base .. TOKEN_PATH,
      form = { grant_type = "password", client_id = "admin-cli", username = username, password = password },
      timeout_secs = TIMEOUT_SECS,
    }
    if not response then
      return { status = 0, message = "cannot reach " .. base .. ": " .. tostring(err) }
    end
    if response.status ~= 200 or type(response.json) ~= "table" or not response.json.access_token then
      local refused = response.status == 401 or (type(response.json) == "table" and response.json.error == "invalid_grant")
      return { status = response.status, refused = refused, message = message_of(response) }
    end
    token = response.json.access_token
  end

  function api.call(method, path, opts, retried)
    opts = opts or {}
    local response, err = coxia.http.request {
      method = method,
      url = base .. path,
      headers = { Authorization = "Bearer " .. token },
      json = opts.json,
      timeout_secs = TIMEOUT_SECS,
    }
    if not response then
      error("keycloak: " .. method .. " " .. path .. " failed: " .. tostring(err), 0)
    end
    if response.status == 401 and not retried then
      local failure = login()
      if failure then
        error("keycloak: cannot renew the admin token: " .. failure.message, 0)
      end
      return api.call(method, path, opts, true)
    end
    return { status = response.status, json = response.json, body = response.body }
  end

  function api.must(method, path, opts)
    local response = api.call(method, path, opts)
    if response.status < 200 or response.status >= 300 then
      error("keycloak: " .. describe(method, path, response), 0)
    end
    return response
  end

  function api.list(path)
    local separator = path:find("?", 1, true) and "&" or "?"
    return api.must("GET", path .. separator .. PAGE).json or {}
  end

  function api.realm(name)
    local prefix = "/admin/realms/" .. escape(name)
    local kc = {}
    kc.get = function(path)
      return api.call("GET", prefix .. path)
    end
    kc.post = function(path, body)
      return api.call("POST", prefix .. path, { json = body })
    end
    kc.put = function(path, body)
      return api.call("PUT", prefix .. path, { json = body })
    end
    kc.delete = function(path)
      return api.call("DELETE", prefix .. path)
    end
    return kc
  end

  local failure = login()
  if failure then
    return nil, failure
  end
  return api
end

local function ensure_realm(api, name, organizations)
  local path = "/admin/realms/" .. escape(name)
  local response = api.call("GET", path)
  if response.status == 404 then
    api.must("POST", "/admin/realms", {
      json = { realm = name, enabled = true, organizationsEnabled = organizations or nil },
    })
    return
  end
  if response.status ~= 200 then
    error("keycloak: " .. describe("GET", path, response), 0)
  end
  if organizations and not response.json.organizationsEnabled then
    api.must("PUT", path, { json = { organizationsEnabled = true } })
  end
end

local function ensure_roles(api, base, roles)
  for _, role in ipairs(roles) do
    local path = base .. "/roles/" .. escape(role)
    local response = api.call("GET", path)
    if response.status == 404 then
      api.must("POST", base .. "/roles", { json = { name = role } })
    elseif response.status ~= 200 then
      error("keycloak: " .. describe("GET", path, response), 0)
    end
  end
end

local function stringify(config)
  local out = {}
  for key, value in pairs(config or {}) do
    out[key] = tostring(value)
  end
  return out
end

local function sync_mappers(api, base, scope_id, protocol, mappers)
  local path = base .. "/client-scopes/" .. scope_id .. "/protocol-mappers/models"
  local existing = names_of(api.list(path))
  for _, mapper in ipairs(mappers or {}) do
    local config = stringify(mapper.config)
    local found = existing[mapper.name]
    if not found then
      api.must("POST", path, {
        json = { name = mapper.name, protocol = protocol, protocolMapper = mapper.type, config = config },
      })
    else
      local merged = found.config or {}
      for key, value in pairs(config) do
        merged[key] = value
      end
      found.config = merged
      found.protocolMapper = mapper.type
      api.must("PUT", path .. "/" .. found.id, { json = found })
    end
  end
end

local function scopes_by_name(api, base)
  return names_of(api.list(base .. "/client-scopes"))
end

local function ensure_scope(api, base, scope)
  local protocol = scope.protocol or "openid-connect"
  local attributes = {}
  if scope.include_in_token_scope ~= nil then
    attributes["include.in.token.scope"] = tostring(scope.include_in_token_scope)
  end
  local found = scopes_by_name(api, base)[scope.name]
  if not found then
    api.must("POST", base .. "/client-scopes", {
      json = { name = scope.name, protocol = protocol, attributes = attributes },
    })
    found = scopes_by_name(api, base)[scope.name]
  elseif next(attributes) or (scope.protocol and scope.protocol ~= found.protocol) then
    found.attributes = found.attributes or {}
    for key, value in pairs(attributes) do
      found.attributes[key] = value
    end
    found.protocol = protocol
    api.must("PUT", base .. "/client-scopes/" .. found.id, { json = found })
  end
  sync_mappers(api, base, found.id, found.protocol or protocol, scope.mappers)
end

local function client_representation(client)
  return {
    clientId = client.id,
    enabled = true,
    protocol = "openid-connect",
    standardFlowEnabled = true,
    publicClient = client.public ~= false,
    directAccessGrantsEnabled = client.direct_access == true,
    redirectUris = client.redirect_uris or { "*" },
    webOrigins = client.web_origins or { "+" },
  }
end

local function assign_scopes(api, base, uuid, kind, names, other, scopes, where)
  local prefix = base .. "/clients/" .. uuid .. "/"
  local have = names_of(api.list(prefix .. kind .. "-client-scopes"))
  local opposite = names_of(api.list(prefix .. other .. "-client-scopes"))
  for _, name in ipairs(names or {}) do
    local scope = scopes[name]
    if not scope then
      error("keycloak: " .. where .. ": client scope `" .. name .. "` does not exist", 0)
    end
    if not have[name] then
      if opposite[name] then
        api.must("DELETE", prefix .. other .. "-client-scopes/" .. scope.id)
      end
      api.must("PUT", prefix .. kind .. "-client-scopes/" .. scope.id)
    end
  end
end

local function find_client(api, base, id)
  local found = api.must("GET", base .. "/clients?clientId=" .. escape(id)).json or {}
  for _, client in ipairs(found) do
    if client.clientId == id then
      return client
    end
  end
end

local function ensure_client(api, base, client)
  local desired = client_representation(client)
  local found = find_client(api, base, client.id)
  if not found then
    api.must("POST", base .. "/clients", { json = desired })
    found = find_client(api, base, client.id)
  else
    for key, value in pairs(desired) do
      found[key] = value
    end
    api.must("PUT", base .. "/clients/" .. found.id, { json = found })
  end
  local scopes = scopes_by_name(api, base)
  local where = "clients[" .. client.id .. "]"
  assign_scopes(api, base, found.id, "default", client.default_scopes, "optional", scopes, where .. ".default_scopes")
  assign_scopes(api, base, found.id, "optional", client.optional_scopes, "default", scopes, where .. ".optional_scopes")
end

local function role_representations(api, base, roles, where)
  local out = {}
  for _, role in ipairs(roles or {}) do
    local response = api.call("GET", base .. "/roles/" .. escape(role))
    if response.status == 404 then
      error("keycloak: " .. where .. ": role `" .. role .. "` does not exist", 0)
    end
    if response.status ~= 200 then
      error("keycloak: " .. describe("GET", base .. "/roles/" .. escape(role), response), 0)
    end
    out[#out + 1] = { id = response.json.id, name = response.json.name }
  end
  return out
end

local function map_roles(api, base, target, roles, where)
  if not roles or #roles == 0 then
    return
  end
  local path = target .. "/role-mappings/realm"
  local have = names_of(api.must("GET", path).json)
  local missing = {}
  for _, role in ipairs(role_representations(api, base, roles, where)) do
    if not have[role.name] then
      missing[#missing + 1] = role
    end
  end
  if #missing > 0 then
    api.must("POST", path, { json = missing })
  end
end

local function child_named(api, path, name)
  for _, group in ipairs(api.list(path)) do
    if group.name == name then
      return group
    end
  end
end

local function find_group(api, base, parent_id, name)
  if parent_id then
    return child_named(api, base .. "/groups/" .. parent_id .. "/children", name)
  end
  local found = api.list(base .. "/groups?search=" .. escape(name) .. "&exact=true")
  for _, group in ipairs(found) do
    if group.name == name and group.path == "/" .. name then
      return group
    end
  end
end

local function ensure_group(api, base, group, parent, paths)
  local path = (parent and parent.path or "") .. "/" .. group.name
  local found = find_group(api, base, parent and parent.id, group.name)
  if not found then
    local create = parent and (base .. "/groups/" .. parent.id .. "/children") or (base .. "/groups")
    api.must("POST", create, { json = { name = group.name } })
    found = find_group(api, base, parent and parent.id, group.name)
  end
  paths[path] = found.id
  map_roles(api, base, base .. "/groups/" .. found.id, group.roles, "groups[" .. path .. "].roles")
  for _, child in ipairs(group.children or {}) do
    ensure_group(api, base, child, { id = found.id, path = path }, paths)
  end
end

local function resolve_group(api, base, path, paths)
  if paths[path] then
    return paths[path]
  end
  local parent_id
  local walked = ""
  for name in path:gmatch("[^/]+") do
    walked = walked .. "/" .. name
    local group = find_group(api, base, parent_id, name)
    if not group then
      return nil
    end
    parent_id = group.id
    paths[walked] = group.id
  end
  return parent_id
end

local function domain_names(org)
  local names = {}
  for _, domain in ipairs(org.domains or {}) do
    names[#names + 1] = type(domain) == "table" and domain.name or domain
  end
  return names
end

local function find_org(api, base, name)
  local found = api.list(base .. "/organizations?search=" .. escape(name) .. "&exact=true")
  for _, org in ipairs(found) do
    if org.name == name then
      return org
    end
  end
end

local function merged_domains(existing, declared)
  local seen, out = {}, {}
  for _, list in ipairs({ existing, declared or {} }) do
    for _, name in ipairs(list) do
      if not seen[name] then
        seen[name] = true
        out[#out + 1] = { name = name }
      end
    end
  end
  return out, #out > #existing
end

local function ensure_org(api, base, org)
  local found = find_org(api, base, org.name)
  if not found then
    local domains = merged_domains({}, org.domains)
    api.must("POST", base .. "/organizations", {
      json = { name = org.name, alias = org.alias or org.name, domains = #domains > 0 and domains or nil },
    })
    return
  end
  local domains, changed = merged_domains(domain_names(found), org.domains)
  changed = changed or (org.alias ~= nil and org.alias ~= found.alias)
  if changed then
    found.alias = org.alias or found.alias
    found.domains = domains
    api.must("PUT", base .. "/organizations/" .. found.id, { json = found })
  end
end

local function find_user(api, base, name)
  local found = api.must("GET", base .. "/users?username=" .. escape(name) .. "&exact=true").json or {}
  for _, user in ipairs(found) do
    if user.username == name then
      return user
    end
  end
end

local function user_representation(user)
  local desired = { username = user.name, enabled = true }
  desired.email = user.email
  desired.firstName = user.first_name
  desired.lastName = user.last_name
  desired.emailVerified = user.email and true or nil
  return desired
end

local function profile_defaults(user)
  return {
    email = user.name .. "@example.com",
    firstName = user.name,
    lastName = user.name,
    emailVerified = true,
  }
end

local function fill_missing(target, defaults)
  for key, value in pairs(defaults) do
    if target[key] == nil or target[key] == "" then
      target[key] = value
    end
  end
end

local function ensure_user(api, base, user)
  local desired = user_representation(user)
  local found = find_user(api, base, user.name)
  if not found then
    fill_missing(desired, profile_defaults(user))
    api.must("POST", base .. "/users", { json = desired })
    return find_user(api, base, user.name)
  end
  for key, value in pairs(desired) do
    found[key] = value
  end
  fill_missing(found, profile_defaults(user))
  api.must("PUT", base .. "/users/" .. found.id, { json = found })
  return found
end

local function join_groups(api, base, user_id, paths_wanted, cache, where)
  for _, path in ipairs(paths_wanted or {}) do
    local group_id = resolve_group(api, base, path, cache)
    if not group_id then
      error("keycloak: " .. where .. ": group `" .. path .. "` does not exist", 0)
    end
    api.must("PUT", base .. "/users/" .. user_id .. "/groups/" .. group_id)
  end
end

local function join_orgs(api, base, user_id, names, where)
  for _, name in ipairs(names or {}) do
    local org = find_org(api, base, name)
    if not org then
      error("keycloak: " .. where .. ": organization `" .. name .. "` does not exist", 0)
    end
    local member = base .. "/organizations/" .. org.id .. "/members/" .. user_id
    if api.call("GET", member).status == 404 then
      api.must("POST", base .. "/organizations/" .. org.id .. "/members", { json = user_id })
    end
  end
end

local function converge_user(api, base, user, cache)
  local where = "users[" .. user.name .. "]"
  local found = ensure_user(api, base, user)
  api.must("PUT", base .. "/users/" .. found.id .. "/reset-password", {
    json = { type = "password", value = user.password, temporary = false },
  })
  map_roles(api, base, base .. "/users/" .. found.id, user.roles, where .. ".roles")
  join_groups(api, base, found.id, user.groups, cache, where .. ".groups")
  join_orgs(api, base, found.id, user.organizations, where .. ".organizations")
end

function M.converge(api, realm, c)
  local base = "/admin/realms/" .. escape(realm)
  ensure_realm(api, realm, c.organizations ~= nil)
  ensure_roles(api, base, c.roles or {})
  for _, scope in ipairs(c.client_scopes or {}) do
    ensure_scope(api, base, scope)
  end
  for _, client in ipairs(c.clients or {}) do
    ensure_client(api, base, client)
  end
  local paths = {}
  for _, group in ipairs(c.groups or {}) do
    ensure_group(api, base, group, nil, paths)
  end
  for _, org in ipairs(c.organizations or {}) do
    ensure_org(api, base, org)
  end
  for _, user in ipairs(c.users or {}) do
    converge_user(api, base, user, paths)
  end
end

return M
