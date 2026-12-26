use std::collections::BTreeMap;

use crate::app::{App, UntrustedMode};
use crate::cli::AppArgs;
use crate::cli::commands::list_cmd::warn_skipped;
use crate::cli::service::{has_commands, service_cmd};
use crate::error::Error;
use crate::lua::{Phase, PrintTarget, set_phase, set_print_target};
use crate::orchestrator::plugin_context;
use crate::plugins::{CommandImpl, call};
use crate::select::resolve_env;
use crate::state::StateStore;

fn collect(app: &App) -> Result<BTreeMap<&str, &CommandImpl>, Error> {
    let mut found: BTreeMap<&str, &CommandImpl> = BTreeMap::new();
    let all = app
        .registry
        .commands
        .iter()
        .chain(&app.config.commands)
        .map(|(name, command)| (name.as_str(), command));
    for (name, command) in all {
        if let Some(first) = found.insert(name, command) {
            return Err(Error::Usage(format!(
                "command `{name}` is defined by both `{}` and `{}`",
                first.plugin, command.plugin
            )));
        }
    }
    Ok(found)
}

fn longest_match<'a>(
    commands: &BTreeMap<&'a str, &'a CommandImpl>,
    words: &[String],
) -> Option<(&'a str, &'a CommandImpl, usize)> {
    commands
        .iter()
        .filter_map(|(name, command)| {
            let parts: Vec<&str> = name.split_whitespace().collect();
            let matches =
                words.len() >= parts.len() && parts.iter().zip(words).all(|(a, b)| a == b);
            matches.then_some((*name, *command, parts.len()))
        })
        .max_by_key(|(_, _, length)| *length)
}

fn unknown(commands: &BTreeMap<&str, &CommandImpl>, words: &[String]) -> Error {
    let known = commands.keys().copied().collect::<Vec<_>>().join(", ");
    Error::Usage(format!(
        "unknown command `{}`, known commands: {}; run `coxia --help` for the rest",
        words.join(" "),
        if known.is_empty() { "none" } else { &known }
    ))
}

pub async fn external_cmd(_app_args: &AppArgs, words: Vec<String>) -> Result<(), Error> {
    let cwd = std::env::current_dir()?;
    let app = App::load(cwd, UntrustedMode::Skip).await?;
    warn_skipped(&app);
    if words.first().is_some_and(|first| has_commands(&app, first)) {
        let service = words[0].clone();
        return service_cmd(&app, &service, words[1..].to_vec()).await;
    }
    let commands = collect(&app)?;
    let Some((name, command, used)) = longest_match(&commands, &words) else {
        return Err(unknown(&commands, &words));
    };
    set_phase(&app.lua, Phase::Running);
    set_print_target(&app.lua, PrintTarget::Stdout);
    let store = StateStore::open(&app.paths)?;
    let env = resolve_env(&app, None, false).ok();
    let ctx = plugin_context(&app, &store, &command.plugin, env.as_deref())?;
    let args = app
        .lua
        .create_sequence_from(words[used..].iter().map(String::as_str))
        .map_err(|err| Error::Usage(err.to_string()))?;
    call::<()>(
        &command.run,
        &command.plugin,
        &format!("commands.{name}"),
        (args, ctx),
    )
    .await?;
    Ok(())
}

fn service_lines(app: &App) -> Vec<(String, String)> {
    let mut lines = Vec::new();
    for service in app.config.services.values() {
        let Some(kind) = app.registry.kinds.get(&service.kind) else {
            continue;
        };
        for (name, command) in &kind.commands {
            let label = format!("{} {name}", service.name);
            lines.push((label, format!("{} ({})", command.help, command.plugin)));
        }
    }
    lines
}

fn section(title: &str, lines: &[(String, String)]) -> Option<String> {
    let width = lines.iter().map(|(label, _)| label.len()).max()?;
    let body: Vec<String> = lines
        .iter()
        .map(|(label, text)| format!("  {label:<width$}  {text}"))
        .collect();
    Some(format!("{title}:\n{}", body.join("\n")))
}

async fn load_help() -> Result<Option<String>, Error> {
    let app = App::load(std::env::current_dir()?, UntrustedMode::Skip).await?;
    let commands: Vec<(String, String)> = collect(&app)?
        .iter()
        .map(|(name, command)| {
            (
                name.to_string(),
                format!("{} ({})", command.help, command.plugin),
            )
        })
        .collect();
    let sections: Vec<String> = [
        section("Plugin commands", &commands),
        section("Service commands", &service_lines(&app)),
    ]
    .into_iter()
    .flatten()
    .collect();
    Ok((!sections.is_empty()).then(|| sections.join("\n\n")))
}

pub fn help_section() -> Option<String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    runtime.block_on(load_help()).ok().flatten()
}
