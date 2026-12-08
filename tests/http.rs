mod common;

use std::io::{Read, Write};
use std::net::TcpListener;

use common::Sandbox;

struct Cleanup<'a>(&'a Sandbox);

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        common::stop_host_processes(self.0, &["e".to_string()], &[]);
    }
}

fn closed_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn serve_ok_forever() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let reply = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    port
}

fn loopback_probe(host: &str, port: u16) -> Sandbox {
    let sandbox = Sandbox::new();
    let plugin = sandbox.dir.path().join("config/coxia/plugins/probe");
    std::fs::create_dir_all(&plugin).unwrap();
    std::fs::write(
        plugin.join("init.lua"),
        format!(
            r#"return coxia.plugin {{
  name = "probe",
  api = 1,
  kinds = {{ probe = {{
    options = {{ ready_timeout = "integer?" }},
    fragment = function() return nil end,
    ready = function()
      local r = coxia.http.request {{ url = "http://{host}:{port}/", timeout_secs = 3 }}
      return r ~= nil and r.status == 200
    end,
  }} }},
}}"#
        ),
    )
    .unwrap();
    sandbox.write_config(&format!(
        r#"service "svc" {{ kind = "probe", ready_timeout = 6 }}
env "e" {{ requires = {{ "svc" }}, processes = {{ p = {{ path = "{}", run = "sleep 300" }} }} }}"#,
        sandbox.dir.path().display()
    ));
    sandbox
}

fn through_closed_proxy(sandbox: &Sandbox, proxy: &str) -> std::process::Output {
    sandbox
        .coxia_command(sandbox.dir.path(), &["up", "e"])
        .env("HTTP_PROXY", proxy)
        .env("http_proxy", proxy)
        .env("ALL_PROXY", proxy)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .output()
        .unwrap()
}

#[test]
fn process_http_readiness_ignores_proxy_variables() {
    let port = serve_ok_forever();
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{ p = {{
  path = "{}", run = "sleep 300",
  ready = {{ http = "http://127.0.0.1:{port}/", timeout = 5 }},
}} }} }}"#,
        sandbox.dir.path().display()
    ));
    let proxy = format!("http://127.0.0.1:{}", closed_port());
    let out = through_closed_proxy(&sandbox, &proxy);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn http_request_to_loopback_ignores_proxy_variables() {
    let port = serve_ok_forever();
    for host in ["localhost", "127.0.0.1"] {
        let sandbox = loopback_probe(host, port);
        let _cleanup = Cleanup(&sandbox);
        let proxy = format!("http://127.0.0.1:{}", closed_port());
        let out = through_closed_proxy(&sandbox, &proxy);
        assert!(
            out.status.success(),
            "{host}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
