local function noop() end
local function yes() return true end

return coxia.plugin {
  name = "stubs",
  api = 1,
  kinds = {
    idstub = {
      options = { port = "integer" },
      contribution = {
        realm = "string",
        roles = coxia.schema.opt(coxia.schema.list("string")),
        clients = coxia.schema.opt(coxia.schema.list({ id = "string", public = "boolean?" })),
        users = coxia.schema.opt(coxia.schema.list({
          name = "string",
          password = "string",
          roles = coxia.schema.opt(coxia.schema.list("string")),
        })),
      },
      fragment = noop,
      ready = yes,
      commands = {
        show = {
          help = "Show the contribution",
          run = function(args, svc, c, ctx)
            print(svc.name .. " " .. c.realm .. " " .. ctx.env .. " " .. table.concat(args, ","))
          end,
        },
      },
    },
    pgstub = {
      options = { port = "integer" },
      contribution = { database = "string" },
      owns = function(c) return c.database end,
      fragment = noop,
      ready = yes,
      reset = function(svc, c, ctx)
        if os.getenv("STUB_RESET_FAIL") then error("reset failed") end
        ctx.store:set("reset:" .. c.database, (ctx.store:get("reset:" .. c.database) or 0) + 1)
      end,
      apply = function(svc, c, ctx)
        ctx.store:set("applied:" .. c.database, true)
        local data = os.getenv("STUB_DATA")
        if data then ctx.store:set("data:" .. c.database, data) end
      end,
      snapshot = function(svc, c, ctx)
        coxia.fs.write(ctx.snapshot_dir .. "/data", ctx.store:get("data:" .. c.database) or "")
        if os.getenv("STUB_SNAPSHOT_FAIL") then error("snapshot failed") end
        return { note = "x" }
      end,
      restore = function(svc, c, ctx, saved)
        ctx.store:set("data:" .. c.database, coxia.fs.read(ctx.snapshot_dir .. "/data"))
        ctx.store:set("restored-note", saved.note)
      end,
    },
    plain = {
      options = { port = "integer?" },
      fragment = noop,
      ready = noop,
    },
  },
}
