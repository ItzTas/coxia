local function noop() end

return coxia.plugin {
  name = "tmux",
  api = 1,
  runners = { tmux = { start = noop, stop = noop, alive = noop } },
  env_settings = {
    windows = coxia.schema.list({
      name = "string",
      dir = "string?",
      cmd = "string?",
      proc = "string?",
      logs = coxia.schema.opt(coxia.schema.list("string")),
    }),
  },
}
