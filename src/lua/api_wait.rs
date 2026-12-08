use std::time::Duration;

use mlua::{Function, Lua, Table, Value};
use tokio::time::Instant;

use super::require_running;

const DEFAULT_INTERVAL_MS: u64 = 500;

pub fn install(lua: &Lua) -> mlua::Result<Table> {
    let wait = lua.create_table()?;
    wait.set(
        "poll",
        lua.create_async_function(
            |lua, (check, timeout_secs, interval_ms): (Function, f64, Option<u64>)| async move {
                require_running(&lua, "wait.poll")?;
                let deadline = Instant::now() + Duration::from_secs_f64(timeout_secs.max(0.0));
                let interval = Duration::from_millis(interval_ms.unwrap_or(DEFAULT_INTERVAL_MS));
                loop {
                    let result: Value = check.call_async(()).await?;
                    if result.as_boolean().unwrap_or(!result.is_nil()) {
                        return Ok(true);
                    }
                    if Instant::now() >= deadline {
                        return Ok(false);
                    }
                    tokio::time::sleep(interval).await;
                }
            },
        )?,
    )?;
    Ok(wait)
}

#[cfg(test)]
mod tests {
    use crate::lua::test_support::running_runtime;

    #[tokio::test]
    async fn poll_returns_false_after_timeout() {
        let (lua, _dir) = running_runtime();
        let ok: bool = lua
            .load("return coxia.wait.poll(function() return false end, 0.2, 50)")
            .eval_async()
            .await
            .unwrap();
        assert!(!ok);
    }

    #[tokio::test]
    async fn poll_returns_true_once_the_check_passes() {
        let (lua, _dir) = running_runtime();
        let ok: bool = lua
            .load("local n = 0; return coxia.wait.poll(function() n = n + 1; return n >= 3 end, 5, 10)")
            .eval_async()
            .await
            .unwrap();
        assert!(ok);
    }
}
