local M = {}

local SECRET_BYTES = 16
local SECRET_COMMAND = "head -c " .. SECRET_BYTES .. " /dev/urandom | od -An -tx1 | tr -d ' \\n'"

function M.generate()
  local result = coxia.exec({ "sh", "-c", SECRET_COMMAND })
  if result.code ~= 0 or #result.stdout ~= SECRET_BYTES * 2 then
    error("keycloak: cannot generate a secret from /dev/urandom", 0)
  end
  return result.stdout
end

function M.confidential(client)
  return client.public == false or client.service_account ~= nil
end

function M.kept(ctx, key)
  local existing = ctx.store:get(key)
  if existing and existing ~= "" then
    return existing
  end
  local fresh = M.generate()
  ctx.store:set(key, fresh)
  return fresh
end

function M.of(ctx, svc, realm, client)
  local key = "client-secret:" .. svc.project .. ":" .. realm .. ":" .. client.id
  if client.secret then
    ctx.store:set(key, client.secret)
    return client.secret
  end
  return M.kept(ctx, key)
end

function M.all(ctx, svc, c)
  local all = {}
  for _, client in ipairs(c.clients or {}) do
    if M.confidential(client) then
      all[client.id] = M.of(ctx, svc, c.realm, client)
    end
  end
  return all
end

function M.scrub(text, secrets)
  local ordered = {}
  for _, secret in pairs(secrets) do
    if secret ~= "" then
      ordered[#ordered + 1] = secret
    end
  end
  table.sort(ordered, function(left, right)
    return #left > #right
  end)
  for _, secret in ipairs(ordered) do
    local from = 1
    local out = {}
    while true do
      local start, stop = text:find(secret, from, true)
      if not start then
        break
      end
      out[#out + 1] = text:sub(from, start - 1) .. "***"
      from = stop + 1
    end
    text = table.concat(out) .. text:sub(from)
  end
  return text
end

return M
