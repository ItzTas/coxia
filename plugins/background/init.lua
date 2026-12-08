return coxia.plugin {
  name = "background",
  api = 1,
  runners = {
    background = {
      start = function(proc, ctx)
        return coxia.proc.spawn {
          run = proc.run,
          cwd = proc.cwd,
          vars = proc.vars,
          log = proc.log,
        }
      end,
      stop = function(handle, grace_secs, ctx)
        coxia.proc.stop(handle, grace_secs)
      end,
      alive = function(handle, ctx)
        return coxia.proc.alive(handle)
      end,
    },
  },
}
