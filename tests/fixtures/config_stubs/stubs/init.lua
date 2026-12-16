local function noop() end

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
      ready = noop,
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
      fragment = noop,
      ready = noop,
    },
    plain = {
      options = { port = "integer?" },
      fragment = noop,
      ready = noop,
    },
  },
}
