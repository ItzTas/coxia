local admin = require("keycloak.admin")
local themes = require("keycloak.themes")
local declaration = require("keycloak.declaration")
local secrets = require("keycloak.secrets")
local token = require("keycloak.token")

local IMAGE = "quay.io/keycloak/keycloak:26.8.2"
local DEFAULT_PORT = 8080
local DEFAULT_MANAGEMENT_PORT = 9000
local DEFAULT_READY_TIMEOUT = 300
local ADMIN_USER = "admin"

local schema = coxia.schema

local function port_of(svc)
  return svc.options.port or DEFAULT_PORT
end

local function management_port_of(svc)
  return svc.options.management_port or DEFAULT_MANAGEMENT_PORT
end

local function url_of(svc)
  return "http://localhost:" .. port_of(svc)
end

local function admin_password(svc, ctx)
  return secrets.kept(ctx, "admin:" .. svc.project)
end

local function require_realm(svc, c, ctx)
  if not c or not c.realm then
    error("keycloak: env `" .. ctx.env .. "` needs `realm` or `use` for service `" .. svc.name .. "`")
  end
end

local function reset_message(svc, ctx)
  local down = "coxia down " .. ctx.env
  if svc.shared then
    down = down .. " (and every other env that uses `" .. svc.name .. "`, or add --force)"
  end
  return table.concat({
    "keycloak: service `" .. svc.name .. "` refused the stored admin password; its data volume was created with another one.",
    "To reset it (this deletes the Keycloak data):",
    "  1. " .. down,
    "  2. docker compose -p " .. svc.project .. " rm -sf " .. svc.name,
    "  3. docker volume rm " .. svc.project .. "_" .. svc.name .. "-data",
    "  4. coxia up " .. ctx.env,
  }, "\n")
end

local function connect(svc, ctx)
  local api, failure = admin.connect(url_of(svc), ADMIN_USER, admin_password(svc, ctx))
  if api then
    return api
  end
  if failure.refused then
    error(reset_message(svc, ctx), 0)
  end
  error("keycloak: cannot get an admin token: " .. failure.message, 0)
end

local function recreated_key(svc, c)
  return "recreated:" .. svc.project .. ":" .. c.realm
end

local GROUP_DEPTH = 8

local function group_schema(depth)
  local children = "table?"
  if depth > 0 then
    children = schema.opt(schema.list(group_schema(depth - 1)))
  end
  return { name = "string", roles = schema.opt(schema.list("string")), children = children }
end

local mapper = { name = "string", type = "string", config = "table?" }
local strings = schema.opt(schema.list("string"))

return coxia.plugin {
  name = "keycloak",
  api = 1,
  kinds = {
    keycloak = {
      ready_timeout = DEFAULT_READY_TIMEOUT,
      options = {
        port = "integer?",
        management_port = "integer?",
        image = "string?",
        ready_timeout = "integer?",
      },
      contribution = {
        realm = "string?",
        use = "string?",
        roles = strings,
        client_scopes = schema.opt(schema.list({
          name = "string",
          protocol = "string?",
          include_in_token_scope = "boolean?",
          mappers = schema.opt(schema.list(mapper)),
        })),
        clients = schema.opt(schema.list({
          id = "string",
          public = "boolean?",
          direct_access = "boolean?",
          redirect_uris = strings,
          web_origins = strings,
          default_scopes = strings,
          optional_scopes = strings,
          token_params = "table?",
          secret = "string?",
          roles = strings,
          service_account = schema.opt({ roles = strings, client_roles = "table?" }),
        })),
        groups = schema.opt(schema.list(group_schema(GROUP_DEPTH))),
        organizations = schema.opt(schema.list({
          name = "string",
          alias = "string?",
          domains = strings,
        })),
        users = schema.opt(schema.list({
          name = "string",
          password = "string",
          email = "string?",
          first_name = "string?",
          last_name = "string?",
          roles = strings,
          client_roles = "table?",
          groups = strings,
          organizations = strings,
        })),
        themes = schema.opt(schema.list({ jar = "string", build = "string?", cwd = "string?" })),
        login_theme = "string?",
        account_theme = "string?",
        email_theme = "string?",
        smtp = "table?",
        customize = "function?",
      },
      owns = function(c)
        return c.realm
      end,
      commands = {
        token = {
          help = "Print an access token for a declared user, or for a service account without a user",
          run = function(args, svc, c, ctx)
            require_realm(svc, c, ctx)
            declaration.check(c)
            token.run(args, c, url_of(svc), function(client)
              return secrets.confidential(client) and secrets.of(ctx, svc, c.realm, client) or nil
            end)
          end,
        },
      },
      fragment = function(svc, ctx)
        return {
          image = svc.options.image or IMAGE,
          command = { "start-dev" },
          ports = {
            "127.0.0.1:" .. port_of(svc) .. ":8080",
            "127.0.0.1:" .. management_port_of(svc) .. ":9000",
          },
          environment = {
            KC_HEALTH_ENABLED = "true",
            KC_BOOTSTRAP_ADMIN_USERNAME = ADMIN_USER,
            KC_BOOTSTRAP_ADMIN_PASSWORD = admin_password(svc, ctx),
          },
          volumes = { "data:/opt/keycloak/data" },
        }
      end,
      ready = function(svc)
        local response = coxia.http.request {
          url = "http://localhost:" .. management_port_of(svc) .. "/health/ready",
          timeout_secs = 5,
        }
        return response ~= nil and response.status == 200
      end,
      reset = function(svc, c, ctx)
        require_realm(svc, c, ctx)
        local response = connect(svc, ctx).realm(c.realm).delete("")
        if response.status ~= 404 and (response.status < 200 or response.status >= 300) then
          error("keycloak: cannot delete realm `" .. c.realm .. "`: status " .. response.status, 0)
        end
        ctx.store:set(recreated_key(svc, c), true)
      end,
      apply = function(svc, c, ctx)
        require_realm(svc, c, ctx)
        declaration.check(c)
        local realm_themes = themes.realm_fields(c, themes.install(svc, c, ctx))
        local api = connect(svc, ctx)
        admin.check_themes(api, realm_themes)
        local client_secrets = secrets.all(ctx, svc, c)
        local converged, err = pcall(admin.converge, api, c.realm, c, realm_themes, client_secrets)
        if not converged then
          local mail_secrets = { c.smtp and tostring(c.smtp.password or "") }
          error(secrets.scrub(secrets.scrub(tostring(err), client_secrets), mail_secrets), 0)
        end
        if c.customize then
          c.customize(api.realm(c.realm))
        end
      end,
      exports = function(svc, c, ctx)
        require_realm(svc, c, ctx)
        local url = url_of(svc)
        return {
          url = url,
          realm = c.realm,
          issuer_uri = url .. "/realms/" .. c.realm,
          admin_url = url .. "/admin/master/console/#/" .. c.realm,
          secrets = secrets.all(ctx, svc, c),
        }
      end,
      summary = function(svc, c, ctx)
        if not c then
          return nil
        end
        local lines = {}
        if c.users and #c.users > 0 then
          local parts = {}
          for _, user in ipairs(c.users) do
            parts[#parts + 1] = user.name .. "/" .. user.password
          end
          lines[#lines + 1] = "users: " .. table.concat(parts, " · ")
        end
        if c.themes and c.realm then
          lines[#lines + 1] = "login: " .. url_of(svc) .. "/realms/" .. c.realm .. "/account"
        end
        local key = recreated_key(svc, c)
        if c.realm and ctx.store:get(key) then
          lines[#lines + 1] = "note: user ids changed (realm recreated)"
          ctx.store:set(key, false)
        end
        if #lines == 0 then
          return nil
        end
        return lines
      end,
    },
  },
}
