use clap::Args;

use crate::cli::AppArgs;
use crate::error::Error;
use crate::lua::new_runtime;
use crate::paths::Paths;
use crate::plugins::{PluginInfo, load_plugins};

#[derive(Debug, Args)]
pub struct PluginsArgs {
    #[arg(long)]
    pub json: bool,
}

fn line(info: &PluginInfo) -> String {
    let provides = &info.provides;
    let groups = [
        ("runners", &provides.runners),
        ("kinds", &provides.kinds),
        ("commands", &provides.commands),
        ("formats", &provides.formats),
        ("hooks", &provides.hooks),
    ];
    let mut parts = vec![info.name.clone(), info.source.label()];
    for (label, names) in groups {
        if names.is_empty() {
            continue;
        }
        parts.push(format!("{label}: {}", names.join(", ")));
    }
    parts.join("  ")
}

fn document(plugins: &[PluginInfo]) -> serde_json::Value {
    let items = plugins
        .iter()
        .map(|info| {
            serde_json::json!({
                "name": info.name,
                "source": info.source.label(),
                "provides": info.provides,
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({ "version": 1, "plugins": items })
}

pub async fn plugins_cmd(_app_args: &AppArgs, args: PluginsArgs) -> Result<(), Error> {
    let paths = Paths::from_env()?;
    let lua = new_runtime(&paths).map_err(|err| Error::Usage(err.to_string()))?;
    let registry = load_plugins(&lua, &paths).await?;
    if args.json {
        println!("{}", document(&registry.plugins));
        return Ok(());
    }
    for info in &registry.plugins {
        println!("{}", line(info));
    }
    Ok(())
}
