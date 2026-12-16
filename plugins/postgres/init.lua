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

local RESERVED_ROLES = {
  postgres = true,
  public = true,
  none = true,
  current_user = true,
  session_user = true,
  current_role = true,
}

local function user_of(c)
  return c.user or c.database
end

local function user_label(c)
  return c.user and "user" or "database"
end

local function require_contribution(svc, c, ctx)
  if not c or not c.database then
    error(
      "postgres: env `"
        .. ctx.env
        .. "` needs `database` or `use` for service `"
        .. svc.name
        .. "`"
    )
  end
end

local function check_user(user)
  if RESERVED_ROLES[user] or user:sub(1, 3) == "pg_" then
    error("postgres: `user` `" .. user .. "` is reserved by PostgreSQL")
  end
end

local function role_password(svc, c, ctx)
  local key = "role:" .. svc.project .. ":" .. user_of(c)
  if c.password then
    ctx.store:set(key, c.password)
    return c.password
  end
  return stored_password(ctx, key, nil)
end

local function seed_key(svc, c, file)
  return "seed:" .. svc.project .. ":" .. c.database .. ":" .. file
end

local SENTINEL = "coxia:done"
local ADMIN_PRELUDE = "\\set VERBOSITY terse\nset log_min_error_statement = panic;\n"

local function set_line(var)
  if var.value:find("[%z\r\n]") then
    error("postgres: `" .. var.label .. "` cannot contain a NUL byte or a newline")
  end
  local escaped = var.value:gsub("[\\']", "\\%0")
  return "\\set " .. var.name .. " '" .. escaped .. "'\n"
end

local function scrub(text, secrets)
  for _, secret in ipairs(secrets) do
    for _, form in ipairs({ secret, (secret:gsub("[\\']", "\\%0")) }) do
      local out, from = {}, 1
      while true do
        local first, last = text:find(form, from, true)
        if not first then
          break
        end
        out[#out + 1] = text:sub(from, first - 1)
        out[#out + 1] = "***"
        from = last + 1
      end
      out[#out + 1] = text:sub(from)
      text = table.concat(out)
    end
  end
  return text
end

local function run(svc, ctx, args, script, secrets)
  local argv = { "psql", "-v", "ON_ERROR_STOP=1", "-q", "-tA" }
  for _, arg in ipairs(args) do
    argv[#argv + 1] = arg
  end
  local result =
    coxia.compose.exec(svc.name, argv, { env = ctx.env, stdin = script .. "\\echo " .. SENTINEL .. "\n" })
  local finished = result.stdout:find(SENTINEL, 1, true) ~= nil
  return {
    ok = result.code == 0 and finished,
    stdout = result.stdout,
    stderr = scrub(result.stderr, secrets),
  }
end

local function failure(what, result)
  local detail = result.stderr:gsub("%s+$", "")
  if detail == "" then
    detail = "the script was cut short"
  end
  error("postgres: " .. what .. ": " .. detail)
end

local function admin(svc, ctx, vars, sql)
  local lines, secrets = { ADMIN_PRELUDE }, {}
  for _, var in ipairs(vars) do
    lines[#lines + 1] = set_line(var)
    if var.secret then
      secrets[#secrets + 1] = var.value
    end
  end
  lines[#lines + 1] = sql .. "\n"
  local result = run(svc, ctx, { "-U", SUPERUSER, "-d", "postgres" }, table.concat(lines), secrets)
  if not result.ok then
    failure("psql failed", result)
  end
  return result.stdout
end

local function exists(svc, ctx, vars, sql)
  return admin(svc, ctx, vars, sql):match("^%s*1%s") ~= nil
end

local function conninfo(db)
  return "dbname='" .. db:gsub("[\\']", "\\%0") .. "'"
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

local function ensure_role(svc, c, ctx)
  local user = user_of(c)
  check_user(user)
  local password = role_password(svc, c, ctx)
  local role = {
    { name = "name", value = user, label = user_label(c) },
    { name = "pw", value = password, label = "password", secret = true },
  }
  if not exists(svc, ctx, role, "select 1 from pg_roles where rolname = :'name';") then
    admin(svc, ctx, role, "create role :\"name\" login password :'pw';")
  end
  admin(svc, ctx, role, "alter role :\"name\" with login password :'pw';")
  return user
end

local function dump_file(ctx, c)
  if c.database:find("[/\\]") or c.database == "." or c.database == ".." then
    error("postgres: `database` `" .. c.database .. "` cannot be snapshotted: it is not safe as a file name")
  end
  return ctx.snapshot_dir .. "/" .. c.database .. ".dump"
end

local function pg_tool(svc, ctx, argv, io, what)
  io.env = ctx.env
  local result = coxia.compose.exec(svc.name, argv, io)
  if result.code ~= 0 then
    local secrets = { superuser_password(svc, ctx) }
    failure(what .. " failed", { stderr = scrub(result.stderr, secrets) })
  end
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
      commands = {
        psql = {
          help = "Open psql in the container as the env's role",
          run = function(args, svc, c, ctx)
            require_contribution(svc, c, ctx)
            local argv = { "psql", "-U", user_of(c), "-d", conninfo(c.database) }
            for _, arg in ipairs(args) do
              argv[#argv + 1] = arg
            end
            local code = coxia.compose.exec_tty(svc.name, argv, { env = ctx.env })
            if code ~= 0 then
              error("postgres: psql exited with " .. code, 0)
            end
          end,
        },
      },
      fragment = function(svc, ctx)
        return {
          image = svc.options.image or IMAGE,
          ports = { "127.0.0.1:" .. port_of(svc) .. ":5432" },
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
      reset = function(svc, c, ctx)
        require_contribution(svc, c, ctx)
        local database = { { name = "db", value = c.database, label = "database" } }
        admin(svc, ctx, database, "drop database if exists :\"db\" with (force);")
        for _, file in ipairs(c.seed and c.seed.files or {}) do
          ctx.store:set(seed_key(svc, c, file), "")
        end
      end,
      snapshot = function(svc, c, ctx)
        require_contribution(svc, c, ctx)
        local argv = { "pg_dump", "--format=custom", "-U", SUPERUSER, "-d", conninfo(c.database) }
        pg_tool(svc, ctx, argv, { stdout_file = dump_file(ctx, c) }, "pg_dump")
        local seeds = {}
        for _, file in ipairs(c.seed and c.seed.files or {}) do
          seeds[file] = ctx.store:get(seed_key(svc, c, file)) or ""
        end
        return { seeds = seeds }
      end,
      restore = function(svc, c, ctx, saved)
        require_contribution(svc, c, ctx)
        local user = ensure_role(svc, c, ctx)
        local database = {
          { name = "name", value = user, label = user_label(c) },
          { name = "db", value = c.database, label = "database" },
        }
        local dump = dump_file(ctx, c)
        local list = { "sh", "-c", "pg_restore --list > /dev/null && exec cat > /dev/null" }
        local readable = pcall(pg_tool, svc, ctx, list, { stdin_file = dump }, "reading the dump")
        if not readable then
          error("postgres: the snapshot's dump `" .. c.database .. ".dump` is missing or unreadable")
        end
        local files = c.seed and c.seed.files or {}
        for _, file in ipairs(files) do
          ctx.store:set(seed_key(svc, c, file), "")
        end
        admin(svc, ctx, database, "drop database if exists :\"db\" with (force);")
        admin(svc, ctx, database, "create database :\"db\" owner :\"name\";")
        local argv = {
          "pg_restore",
          "--no-owner",
          "--exit-on-error",
          "--single-transaction",
          "--role=" .. user,
          "-U",
          SUPERUSER,
          "-d",
          conninfo(c.database),
        }
        pg_tool(svc, ctx, argv, { stdin_file = dump }, "pg_restore")
        local seeds = saved and saved.seeds or {}
        for _, file in ipairs(files) do
          ctx.store:set(seed_key(svc, c, file), seeds[file] or "")
        end
      end,
      apply = function(svc, c, ctx)
        require_contribution(svc, c, ctx)
        local user = ensure_role(svc, c, ctx)
        local database = {
          { name = "name", value = user, label = user_label(c) },
          { name = "db", value = c.database, label = "database" },
        }
        if not exists(svc, ctx, database, "select 1 from pg_database where datname = :'db';") then
          admin(svc, ctx, database, "create database :\"db\" owner :\"name\";")
          for _, file in ipairs(c.seed and c.seed.files or {}) do
            ctx.store:set(seed_key(svc, c, file), "")
          end
        end
      end,
      late_after = function(c)
        return c.seed and { c.seed.after } or {}
      end,
      late = function(svc, c, ctx)
        if not c then
          return
        end
        for _, file in ipairs(c.seed and c.seed.files or {}) do
          local content = coxia.fs.read(resolve_seed_path(ctx, file))
          if not content then
            error("postgres: seed file `" .. file .. "` does not exist")
          end
          local hash = coxia.hash.sha256(content)
          local key = seed_key(svc, c, file)
          if ctx.store:get(key) ~= hash then
            local args = { "-1", "-U", user_of(c), "-d", conninfo(c.database), "-f", "-" }
            local result = run(svc, ctx, args, content .. "\n", {})
            if not result.ok then
              failure("seed `" .. file .. "` failed", result)
            end
            ctx.store:set(key, hash)
          end
        end
      end,
      exports = function(svc, c, ctx)
        require_contribution(svc, c, ctx)
        local port = port_of(svc)
        local user = user_of(c)
        local password = role_password(svc, c, ctx)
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
          jdbc_url = string.format("jdbc:postgresql://localhost:%d/%s", port, percent_encode(c.database)),
        }
      end,
    },
  },
}
