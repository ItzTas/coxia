local IMAGE = "axllent/mailpit:v1.35.1"
local DEFAULT_PORT = 8025
local DEFAULT_SMTP_PORT = 1025

local function url_of(svc)
  return "http://localhost:" .. (svc.options.port or DEFAULT_PORT)
end

local function smtp_port_of(svc)
  return svc.options.smtp_port or DEFAULT_SMTP_PORT
end

return coxia.plugin {
  name = "mailpit",
  api = 1,
  kinds = {
    mailpit = {
      options = {
        port = "integer?",
        smtp_port = "integer?",
        image = "string?",
      },
      fragment = function(svc)
        return {
          image = svc.options.image or IMAGE,
          ports = {
            "127.0.0.1:" .. (svc.options.port or DEFAULT_PORT) .. ":8025",
            "127.0.0.1:" .. smtp_port_of(svc) .. ":1025",
          },
        }
      end,
      ready = function(svc)
        local response = coxia.http.request { url = url_of(svc) .. "/readyz", timeout_secs = 5 }
        return response ~= nil and response.status == 200
      end,
      exports = function(svc)
        return { url = url_of(svc), smtp_host = "localhost", smtp_port = smtp_port_of(svc) }
      end,
      summary = function(svc)
        return { "mail: " .. url_of(svc) }
      end,
    },
  },
}
