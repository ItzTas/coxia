use std::collections::BTreeMap;
use std::time::Duration;

use mlua::serde::SerializeOptions;
use mlua::{Lua, LuaSerdeExt, Table, Value};
use serde::Deserialize;

use super::require_running;

const DEFAULT_TIMEOUT_SECS: f64 = 30.0;

#[derive(Debug, Deserialize)]
struct RequestOpts {
    method: Option<String>,
    url: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    json: Option<serde_json::Value>,
    form: Option<BTreeMap<String, String>>,
    body: Option<String>,
    timeout_secs: Option<f64>,
}

fn form_encode(form: &BTreeMap<String, String>) -> String {
    let mut url = reqwest::Url::parse("http://form.invalid/").expect("static url");
    url.query_pairs_mut().extend_pairs(form);
    url.query().unwrap_or_default().to_string()
}

fn is_loopback(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn client_for(url: &str) -> reqwest::Client {
    let direct = reqwest::Url::parse(url).is_ok_and(|url| is_loopback(&url));
    let builder = reqwest::Client::builder();
    let builder = if direct { builder.no_proxy() } else { builder };
    builder.build().unwrap_or_default()
}

fn build(client: &reqwest::Client, opts: RequestOpts) -> mlua::Result<reqwest::RequestBuilder> {
    let method = opts.method.as_deref().unwrap_or("GET").to_uppercase();
    let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(mlua::Error::external)?;
    let timeout = opts.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS).max(0.0);
    let mut request = client
        .request(method, &opts.url)
        .timeout(Duration::from_secs_f64(timeout));
    for (name, value) in &opts.headers {
        request = request.header(name, value);
    }
    if let Some(json) = &opts.json {
        request = request.json(json);
    }
    if let Some(form) = &opts.form {
        request = request
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(form_encode(form));
    }
    if let Some(body) = opts.body {
        request = request.body(body);
    }
    Ok(request)
}

async fn respond(lua: &Lua, response: reqwest::Response) -> mlua::Result<Table> {
    let status = response.status().as_u16();
    let is_json = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("application/json"));
    let body = response.text().await.map_err(mlua::Error::external)?;
    let result = lua.create_table()?;
    result.set("status", status)?;
    if is_json && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&body) {
        let options = SerializeOptions::new()
            .serialize_none_to_null(false)
            .serialize_unit_to_null(false);
        result.set("json", lua.to_value_with(&parsed, options)?)?;
    }
    result.set("body", body)?;
    Ok(result)
}

pub fn install(lua: &Lua) -> mlua::Result<Table> {
    let http = lua.create_table()?;
    http.set(
        "request",
        lua.create_async_function(|lua, opts: Value| async move {
            require_running(&lua, "http.request")?;
            let opts: RequestOpts = lua.from_value(opts)?;
            let request = build(&client_for(&opts.url), opts)?;
            let response = match request.send().await {
                Ok(response) => response,
                Err(err) => return Ok((None, Some(err.to_string()))),
            };
            match respond(&lua, response).await {
                Ok(table) => Ok((Some(table), None)),
                Err(err) => Ok((None, Some(err.to_string()))),
            }
        })?,
    )?;
    Ok(http)
}

#[cfg(test)]
mod tests {
    use super::is_loopback;
    use crate::lua::test_support::running_runtime;

    #[test]
    fn loopback_hosts_are_recognised() {
        let loopback = |url: &str| is_loopback(&reqwest::Url::parse(url).unwrap());
        assert!(loopback("http://localhost:8080/x"));
        assert!(loopback("http://127.0.0.1/"));
        assert!(loopback("http://[::1]:9000/"));
        assert!(!loopback("http://example.com/"));
        assert!(!loopback("http://10.0.0.1/"));
    }

    #[tokio::test]
    async fn http_request_returns_nil_and_message_when_refused() {
        let (lua, _dir) = running_runtime();
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        lua.globals().set("port", port).unwrap();
        let (response, message): (Option<mlua::Table>, Option<String>) = lua
            .load(r#"return coxia.http.request{ url = "http://127.0.0.1:" .. port }"#)
            .eval_async()
            .await
            .unwrap();
        assert!(response.is_none());
        assert!(!message.unwrap().is_empty());
    }

    #[tokio::test]
    async fn http_request_decodes_json_responses() {
        let (lua, _dir) = running_runtime();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let body = r#"{"ok":true}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        });
        lua.globals().set("port", port).unwrap();
        let (status, ok): (u16, bool) = lua
            .load(
                r#"
                local r = coxia.http.request{ url = "http://127.0.0.1:" .. port }
                return r.status, r.json.ok
                "#,
            )
            .eval_async()
            .await
            .unwrap();
        assert_eq!(status, 200);
        assert!(ok);
    }
}
