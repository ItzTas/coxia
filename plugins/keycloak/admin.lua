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

local FIELD_NAMES = {
  firstName = "first_name",
  lastName = "last_name",
  redirectUris = "redirect_uris",
  webOrigins = "web_origins",
  clientId = "id",
}

local function params_of(item)
  local shown = {}
  for _, param in ipairs(item.params or {}) do
    if tostring(param) ~= item.field then
      shown[#shown + 1] = tostring(param)
    end
  end
  if #shown == 0 then
    return ""
  end
  if #shown == 2 and tonumber(shown[1]) and tonumber(shown[2]) then
    return " (" .. shown[1] .. ".." .. shown[2] .. ")"
  end
  return " (" .. table.concat(shown, ", ") .. ")"
end

local function field_label(item)
  return FIELD_NAMES[item.field] or item.field
end

local function field_errors(errors)
  local parts = {}
  for _, item in ipairs(errors) do
    local label = item.field and (field_label(item) .. ": ") or ""
    parts[#parts + 1] = label .. tostring(item.errorMessage) .. params_of(item)
  end
  return table.concat(parts, "; ")
end

local function field_items(json)
  if type(json) ~= "table" then
    return {}
  end
  if type(json.errors) == "table" and #json.errors > 0 then
    return json.errors
  end
  if json.field then
    return { json }
  end
  return {}
end

local function message_of(response)
  local json = response.json
  local items = field_items(json)
  if #items > 0 then
    return field_errors(items)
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

local function describe(scope, method, path, response)
  local items = field_items(response.json)
  local single = #items == 1 and items[1]
  local message, label = message_of(response), scope
  if single and single.field and label then
    label = label .. "." .. field_label(single)
    message = message:sub(#field_label(single) + 3)
  end
  local where = label and (label .. ": ") or ""
  return where .. message .. " (" .. method .. " " .. path .. " answered " .. response.status .. ")"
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
  local api = { scope = nil }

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
      error("keycloak: " .. (api.scope and (api.scope .. ": ") or "") .. method .. " " .. path .. " failed: " .. tostring(err), 0)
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
      error("keycloak: " .. describe(api.scope, method, path, response), 0)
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

local function array(list)
  return coxia.json.array(list)
end

local function stringify(config)
  local out = {}
  for key, value in pairs(config or {}) do
    out[key] = tostring(value)
  end
  return out
end

local THEME_KINDS = { "login", "account", "email" }

local function theme_fields(themes)
  local fields = {}
  for _, kind in ipairs(THEME_KINDS) do
    fields[kind .. "Theme"] = themes[kind]
  end
  return fields
end

local DEFAULT_FROM = "keycloak@example.com"

local function smtp_fields(smtp)
  if not smtp then
    return nil
  end
  local fields = stringify(smtp)
  fields.from = fields.from or DEFAULT_FROM
  return fields
end

local function same_fields(left, right)
  for key, value in pairs(left) do
    if right[key] ~= value then
      return false
    end
  end
  for key in pairs(right) do
    if left[key] == nil then
      return false
    end
  end
  return true
end

local function ensure_realm(api, name, organizations, themes, smtp)
  api.scope = "realm"
  local path = "/admin/realms/" .. escape(name)
  local fields = theme_fields(themes)
  local mail = smtp_fields(smtp)
  local response = api.call("GET", path)
  if response.status == 404 then
    fields.smtpServer = mail
    fields.realm = name
    fields.enabled = true
    fields.organizationsEnabled = organizations or nil
    api.must("POST", "/admin/realms", { json = fields })
    return
  end
  if response.status ~= 200 then
    error("keycloak: " .. describe(api.scope, "GET", path, response), 0)
  end
  local changes = {}
  if organizations and not response.json.organizationsEnabled then
    changes.organizationsEnabled = true
  end
  for key, value in pairs(fields) do
    if response.json[key] ~= value then
      changes[key] = value
    end
  end
  if mail and not same_fields(mail, response.json.smtpServer or {}) then
    changes.smtpServer = mail
  end
  if next(changes) then
    api.must("PUT", path, { json = changes })
  end
end

local function ensure_roles(api, base, roles, where)
  for _, role in ipairs(roles) do
    api.scope = where .. "[" .. role .. "]"
    local path = base .. "/roles/" .. escape(role)
    local response = api.call("GET", path)
    if response.status == 404 then
      api.must("POST", base .. "/roles", { json = { name = role } })
    elseif response.status ~= 200 then
      error("keycloak: " .. describe(api.scope, "GET", path, response), 0)
    end
  end
end

local function sync_mappers(api, base, scope_id, protocol, mappers, where)
  local path = base .. "/client-scopes/" .. scope_id .. "/protocol-mappers/models"
  local existing = names_of(api.list(path))
  for _, mapper in ipairs(mappers or {}) do
    api.scope = where .. ".mappers[" .. mapper.name .. "]"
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
  local where = "client_scopes[" .. scope.name .. "]"
  api.scope = where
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
  sync_mappers(api, base, found.id, found.protocol or protocol, scope.mappers, where)
end

local function client_defaults()
  return {
    enabled = true,
    protocol = "openid-connect",
    standardFlowEnabled = true,
    publicClient = true,
    directAccessGrantsEnabled = false,
    redirectUris = array({ "*" }),
    webOrigins = array({ "+" }),
  }
end

local function declared_client_fields(client, secret)
  local fields = { clientId = client.id }
  fields.secret = secret
  fields.publicClient = client.public
  fields.directAccessGrantsEnabled = client.direct_access
  fields.redirectUris = client.redirect_uris and array(client.redirect_uris) or nil
  fields.webOrigins = client.web_origins and array(client.web_origins) or nil
  if client.service_account then
    fields.publicClient = false
    fields.serviceAccountsEnabled = true
  end
  return fields
end

local function overlay(target, fields)
  for key, value in pairs(fields) do
    target[key] = value
  end
  return target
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

local function ensure_client(api, base, client, secret)
  local where = "clients[" .. client.id .. "]"
  api.scope = where
  local declared = declared_client_fields(client, secret)
  local found = find_client(api, base, client.id)
  if not found then
    api.must("POST", base .. "/clients", { json = overlay(client_defaults(), declared) })
    found = find_client(api, base, client.id)
  else
    api.must("PUT", base .. "/clients/" .. found.id, { json = overlay(found, declared) })
  end
  local scopes = scopes_by_name(api, base)
  assign_scopes(api, base, found.id, "default", client.default_scopes, "optional", scopes, where .. ".default_scopes")
  assign_scopes(api, base, found.id, "optional", client.optional_scopes, "default", scopes, where .. ".optional_scopes")
  ensure_roles(api, base .. "/clients/" .. found.id, client.roles or {}, where .. ".roles")
end

local function role_representations(api, base, roles, where)
  local out = {}
  for _, role in ipairs(roles or {}) do
    local path = base .. "/roles/" .. escape(role)
    local response = api.call("GET", path)
    if response.status == 404 then
      error("keycloak: " .. where .. ": role `" .. role .. "` does not exist", 0)
    end
    if response.status ~= 200 then
      error("keycloak: " .. describe(api.scope, "GET", path, response), 0)
    end
    out[#out + 1] = { id = response.json.id, name = response.json.name }
  end
  return out
end

local function add_role_mappings(api, roles_base, mapping_path, roles, where)
  if not roles or #roles == 0 then
    return
  end
  local have = names_of(api.must("GET", mapping_path).json)
  local missing = {}
  for _, role in ipairs(role_representations(api, roles_base, roles, where)) do
    if not have[role.name] then
      missing[#missing + 1] = role
    end
  end
  if #missing > 0 then
    api.must("POST", mapping_path, { json = array(missing) })
  end
end

local function map_roles(api, base, target, roles, where)
  add_role_mappings(api, base, target .. "/role-mappings/realm", roles, where)
end

local function map_client_roles(api, base, target, client_roles, where)
  local ids = {}
  for client_id in pairs(client_roles or {}) do
    ids[#ids + 1] = client_id
  end
  table.sort(ids)
  for _, client_id in ipairs(ids) do
    local found = find_client(api, base, client_id)
    if not found then
      error("keycloak: " .. where .. "[" .. client_id .. "]: client `" .. client_id .. "` does not exist", 0)
    end
    local label = where .. "[" .. client_id .. "]"
    add_role_mappings(
      api,
      base .. "/clients/" .. found.id,
      target .. "/role-mappings/clients/" .. found.id,
      client_roles[client_id],
      label
    )
  end
end

local function map_service_account(api, base, client)
  local where = "clients[" .. client.id .. "].service_account"
  api.scope = where
  local found = find_client(api, base, client.id)
  local user = api.must("GET", base .. "/clients/" .. found.id .. "/service-account-user").json
  local target = base .. "/users/" .. user.id
  map_roles(api, base, target, client.service_account.roles, where .. ".roles")
  map_client_roles(api, base, target, client.service_account.client_roles, where .. ".client_roles")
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
  api.scope = "groups[" .. path .. "]"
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

local function slug_of(name)
  return (name:lower():gsub("[^%w]+", "-"):gsub("^%-+", ""):gsub("%-+$", ""))
end

local function alias_of(org)
  if org.alias then
    return org.alias
  end
  local alias = slug_of(org.name)
  if alias == "" then
    error("keycloak: organizations[" .. org.name .. "].alias: cannot derive an alias from the name, declare `alias`", 0)
  end
  return alias
end

local function check_alias(org)
  if org.alias and not org.alias:match("^[%w%-._~]+$") then
    error(
      "keycloak: organizations["
        .. org.name
        .. "].alias: `"
        .. org.alias
        .. "` must use only letters, digits, `-`, `.`, `_` and `~`",
      0
    )
  end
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
  local seen, out = {}, array({})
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
  api.scope = "organizations[" .. org.name .. "]"
  local found = find_org(api, base, org.name)
  if not found then
    local domains = merged_domains({}, org.domains)
    api.must("POST", base .. "/organizations", {
      json = { name = org.name, alias = alias_of(org), domains = #domains > 0 and domains or nil },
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

local function find_user(api, base, username)
  local found = api.must("GET", base .. "/users?username=" .. escape(username) .. "&exact=true").json or {}
  for _, user in ipairs(found) do
    if user.username == username then
      return user
    end
  end
end

local function declared_user_fields(user, username)
  local fields = { username = username, enabled = true }
  fields.email = user.email
  fields.firstName = user.first_name
  fields.lastName = user.last_name
  fields.emailVerified = user.email and true or nil
  return fields
end

local function profile_defaults(username)
  return {
    email = username .. "@example.com",
    firstName = username,
    lastName = username,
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

local function ensure_user(api, base, user, username, where)
  local desired = declared_user_fields(user, username)
  local found = find_user(api, base, username)
  if not found then
    fill_missing(desired, profile_defaults(username))
    api.must("POST", base .. "/users", { json = desired })
    found = find_user(api, base, username)
    if not found then
      error("keycloak: " .. where .. ": the user was created but cannot be found as `" .. username .. "`", 0)
    end
    return found
  end
  overlay(found, desired)
  fill_missing(found, profile_defaults(username))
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
  api.scope = where
  local found = ensure_user(api, base, user, user.name:lower(), where)
  api.must("PUT", base .. "/users/" .. found.id .. "/reset-password", {
    json = { type = "password", value = user.password, temporary = false },
  })
  map_roles(api, base, base .. "/users/" .. found.id, user.roles, where .. ".roles")
  map_client_roles(api, base, base .. "/users/" .. found.id, user.client_roles, where .. ".client_roles")
  join_groups(api, base, found.id, user.groups, cache, where .. ".groups")
  join_orgs(api, base, found.id, user.organizations, where .. ".organizations")
end

function M.check(c)
  for _, org in ipairs(c.organizations or {}) do
    check_alias(org)
    alias_of(org)
  end
end

function M.check_themes(api, themes)
  if next(themes) == nil then
    return
  end
  api.scope = nil
  local available = (api.must("GET", "/admin/serverinfo").json or {}).themes or {}
  for _, kind in ipairs(THEME_KINDS) do
    local wanted = themes[kind]
    if wanted and not names_of(available[kind])[wanted] then
      local names = {}
      for _, theme in ipairs(available[kind] or {}) do
        names[#names + 1] = theme.name
      end
      table.sort(names)
      error(
        "keycloak: "
          .. kind
          .. "_theme: Keycloak has no "
          .. kind
          .. " theme `"
          .. wanted
          .. "` (it has: "
          .. table.concat(names, ", ")
          .. "); install it again with `coxia up` in the theme's repository",
        0
      )
    end
  end
end

function M.converge(api, realm, c, themes, secrets)
  local base = "/admin/realms/" .. escape(realm)
  ensure_realm(api, realm, c.organizations ~= nil, themes or {}, c.smtp)
  ensure_roles(api, base, c.roles or {}, "roles")
  for _, scope in ipairs(c.client_scopes or {}) do
    ensure_scope(api, base, scope)
  end
  for _, client in ipairs(c.clients or {}) do
    ensure_client(api, base, client, (secrets or {})[client.id])
  end
  for _, client in ipairs(c.clients or {}) do
    if client.service_account then
      map_service_account(api, base, client)
    end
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
  api.scope = nil
end

return M
