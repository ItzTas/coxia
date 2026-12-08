local function not_implemented()
  error("not implemented")
end

return coxia.plugin {
  name = "background",
  api = 1,
  runners = {
    background = {
      start = not_implemented,
      stop = not_implemented,
      alive = not_implemented,
    },
  },
}
