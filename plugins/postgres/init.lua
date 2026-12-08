local IMAGE = "postgres:19"
local DEFAULT_PORT = 5432
local SUPERUSER = "postgres"
local PASSWORD_BYTES = 16
local PASSWORD_COMMAND = "head -c " .. PASSWORD_BYTES .. " /dev/urandom | od -An -tx1 | tr -d ' \\n'"

local function port_of(svc)
  return svc.options.port or DEFAULT_PORT
end

local function generate_password()
  local result = coxia.exec({ "sh", "-c", PASSWORD_COMMAND })
  if result.code ~= 0 or #result.stdout ~= PASSWORD_BYTES * 2 then
    error("postgres: cannot generate a password from /dev/urandom")
  end
  return result.stdout
end

local function stored_password(ctx, key, declared)
  if declared then
    return declared
  end
  local existing = ctx.store:get(key)
  if existing and existing ~= "" then
    return existing
  end
  local fresh = generate_password()
  ctx.store:set(key, fresh)
  return fresh
end

local function superuser_password(svc, ctx)
  return stored_password(ctx, "superuser:" .. svc.project, svc.options.password)
end

local function user_of(c)
  return c.user or c.database
end

local function user_password(svc, c, ctx)
  return stored_password(ctx, "role:" .. svc.project .. ":" .. c.database, c.password)
end

local function seed_key(svc, c, file)
  return "seed:" .. svc.project .. ":" .. c.database .. ":" .. file
end

local function set_line(name, value)
  if value:find("[\r\n]") then
    error("postgres: `" .. name .. "` cannot contain a newline")
  end
  local escaped = value:gsub("[\\']", "\\%0")
  return "\\set " .. name .. " '" .. escaped .. "'\n"
end

local function psql(svc, ctx, args, vars, sql)
  local argv = { "psql", "-v", "ON_ERROR_STOP=1", "-tA" }
  for _, arg in ipairs(args) do
    argv[#argv + 1] = arg
  end
  local script = {}
  for name, value in pairs(vars) do
    script[#script + 1] = set_line(name, value)
  end
  script[#script + 1] = sql
  local result =
    coxia.compose.exec(svc.name, argv, { env = ctx.env, stdin = table.concat(script) })
  if result.code ~= 0 then
    error("postgres: psql failed: " .. result.stderr)
  end
  return result.stdout
end

local function admin(svc, ctx, vars, sql)
  return psql(svc, ctx, { "-U", SUPERUSER, "-d", "postgres" }, vars, sql)
end

local function exists(svc, ctx, vars, sql)
  return admin(svc, ctx, vars, sql):match("^%s*1%s*$") ~= nil
end

local function percent_encode(text)
  return (text:gsub("[^%w%-._~]", function(char)
    return string.format("%%%02X", char:byte())
  end))
end

local function resolve_seed_path(ctx, file)
  if file:sub(1, 1) == "/" then
    return file
  end
  return ctx.base_dir .. "/" .. file
end

return coxia.plugin {
  name = "postgres",
  api = 1,
  kinds = {
    postgres = {
      options = {
        port = "integer?",
        image = "string?",
        password = "string?",
        ready_timeout = "integer?",
      },
      contribution = {
        database = "string?",
        use = "string?",
        user = "string?",
        password = "string?",
        seed = coxia.schema.opt({ files = coxia.schema.list("string"), after = "string?" }),
      },
      owns = function(c)
        return c.database
      end,
      fragment = function(svc, ctx)
        return {
          image = svc.options.image or IMAGE,
          ports = { port_of(svc) .. ":5432" },
          environment = { POSTGRES_PASSWORD = superuser_password(svc, ctx) },
          volumes = { "data:/var/lib/postgresql" },
        }
      end,
      ready = function(svc, ctx)
        local result = coxia.compose.exec(
          svc.name,
          { "pg_isready", "-h", "127.0.0.1", "-U", SUPERUSER },
          { env = ctx.env }
        )
        return result.code == 0
      end,
      apply = function(svc, c, ctx)
        if not c.database then
          error("postgres: a contribution needs `database` or `use`")
        end
        local user = user_of(c)
        local password = user_password(svc, c, ctx)
        local vars = { name = user, pw = password }
        if not exists(svc, ctx, vars, "select 1 from pg_roles where rolname = :'name'") then
          admin(svc, ctx, vars, "create role :\"name\" login password :'pw'")
        end
        admin(svc, ctx, vars, "alter role :\"name\" with login password :'pw'")
        local db_vars = { name = user, db = c.database }
        if not exists(svc, ctx, db_vars, "select 1 from pg_database where datname = :'db'") then
          admin(svc, ctx, db_vars, "create database :\"db\" owner :\"name\"")
          for _, file in ipairs(c.seed and c.seed.files or {}) do
            ctx.store:set(seed_key(svc, c, file), "")
          end
        end
      end,
      late_after = function(c)
        return c.seed and { c.seed.after } or {}
      end,
      late = function(svc, c, ctx)
        for _, file in ipairs(c.seed and c.seed.files or {}) do
          local content = coxia.fs.read(resolve_seed_path(ctx, file))
          if not content then
            error("postgres: seed file `" .. file .. "` does not exist")
          end
          local hash = coxia.hash.sha256(content)
          local key = seed_key(svc, c, file)
          if ctx.store:get(key) ~= hash then
            psql(svc, ctx, { "-U", user_of(c), "-d", c.database }, {}, content)
            ctx.store:set(key, hash)
          end
        end
      end,
      exports = function(svc, c, ctx)
        local port = port_of(svc)
        local user = user_of(c)
        local password = user_password(svc, c, ctx)
        return {
          host = "localhost",
          port = port,
          database = c.database,
          user = user,
          password = password,
          url = string.format(
            "postgres://%s:%s@localhost:%d/%s",
            percent_encode(user),
            percent_encode(password),
            port,
            percent_encode(c.database)
          ),
          jdbc_url = string.format("jdbc:postgresql://localhost:%d/%s", port, c.database),
        }
      end,
    },
  },
}
