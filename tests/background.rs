use std::time::Duration;

use coxia::app::{App, UntrustedMode};
use coxia::lua::{LuaCtx, Phase, set_phase};
use coxia::paths::Paths;
use coxia::plugins::call;
use mlua::{Function, Table};

const EXE: &str = env!("CARGO_BIN_EXE_coxia");

async fn until(what: &str, check: impl Fn() -> bool) {
    for _ in 0..100 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test]
async fn background_runner_starts_and_stops() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = Paths {
        home: root.clone(),
        config_dir: root.join("config"),
        state_dir: root.join("state"),
    };
    let app = App::load_with(paths, root.clone(), UntrustedMode::Skip)
        .await
        .unwrap();
    set_phase(&app.lua, Phase::Running);
    app.lua.app_data_mut::<LuaCtx>().unwrap().exe = EXE.into();

    let runner = &app.registry.runners["background"];
    let get = |name: &str| -> Function { runner.table.get(name).unwrap() };
    let log = root.join("p.log");
    let proc = app.lua.create_table().unwrap();
    proc.set("run", "echo ready; sleep 300").unwrap();
    proc.set("cwd", root.display().to_string()).unwrap();
    proc.set("vars", app.lua.create_table().unwrap()).unwrap();
    proc.set("log", log.display().to_string()).unwrap();
    let ctx: Table = app.lua.create_table().unwrap();

    let handle: mlua::Value = call(&get("start"), "background", "start", (proc, ctx.clone()))
        .await
        .unwrap();
    let alive = |handle: &mlua::Value| -> bool {
        get("alive").call((handle.clone(), ctx.clone())).unwrap()
    };
    until("the process to be alive", || alive(&handle)).await;
    until("the log to hold `ready`", || {
        std::fs::read_to_string(&log).is_ok_and(|text| text.contains("ready"))
    })
    .await;

    let _: () = call(
        &get("stop"),
        "background",
        "stop",
        (handle.clone(), 2, ctx.clone()),
    )
    .await
    .unwrap();
    assert!(!alive(&handle));
}
