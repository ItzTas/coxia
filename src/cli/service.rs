use std::io::IsTerminal;

use crate::app::App;
use crate::error::Error;
use crate::lua::{Phase, PrintTarget, set_phase, set_print_target};
use crate::orchestrator::kind_call;
use crate::plugins::call;
use crate::select::resolve_env;
use crate::state::StateStore;

pub fn split_env(words: Vec<String>) -> Result<(Option<String>, Vec<String>), Error> {
    let mut env: Option<String> = None;
    let mut rest = Vec::new();
    let mut words = words.into_iter();
    while let Some(word) = words.next() {
        if word == "--" {
            rest.extend(words);
            break;
        }
        let value = if word == "--env" {
            words
                .next()
                .ok_or_else(|| Error::Usage("`--env` needs an environment name".to_string()))?
        } else if let Some(value) = word.strip_prefix("--env=") {
            value.to_string()
        } else {
            rest.push(word);
            continue;
        };
        if env.replace(value).is_some() {
            return Err(Error::Usage("`--env` was given more than once".to_string()));
        }
    }
    Ok((env, rest))
}

pub fn has_commands(app: &App, service: &str) -> bool {
    app.config
        .services
        .get(service)
        .and_then(|def| app.registry.kinds.get(&def.kind))
        .is_some_and(|kind| !kind.commands.is_empty())
}

pub async fn service_cmd(app: &App, service: &str, words: Vec<String>) -> Result<(), Error> {
    let (env, words) = split_env(words)?;
    let mut words = words.into_iter();
    let kind = &app.registry.kinds[&app.config.services[service].kind];
    let first = words.next();
    if first
        .as_deref()
        .is_none_or(|word| matches!(word, "-h" | "--help"))
    {
        for (name, command) in &kind.commands {
            println!("{name}  {}", command.help);
        }
        return Ok(());
    }
    let command = first.and_then(|word| kind.commands.get(&word).map(|command| (word, command)));
    let Some((name, command)) = command else {
        let known: Vec<&str> = kind.commands.keys().map(String::as_str).collect();
        return Err(Error::Usage(format!(
            "service `{service}` has no such command, known commands: {}",
            known.join(", ")
        )));
    };
    let interactive = std::io::stdin().is_terminal();
    let env = resolve_env(app, env.as_deref(), interactive)?;
    if !app.config.envs[&env]
        .requires
        .iter()
        .any(|req| req == service)
    {
        return Err(Error::Usage(format!(
            "env `{env}` does not require the service `{service}`"
        )));
    }
    set_phase(&app.lua, Phase::Running);
    set_print_target(&app.lua, PrintTarget::Stdout);
    let store = StateStore::open(&app.paths)?;
    let target = kind_call(app, &store, service, &env)?;
    let args = app
        .lua
        .create_sequence_from(words)
        .map_err(|err| Error::Usage(err.to_string()))?;
    let function = format!(
        "kinds.{}.commands.{name}",
        app.config.services[service].kind
    );
    call::<()>(
        &command.run,
        &command.plugin,
        &function,
        (args, target.svc, target.c, target.ctx),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|word| word.to_string()).collect()
    }

    #[test]
    fn env_after_the_double_dash_belongs_to_the_command() {
        let (env, rest) = split_env(words(&["psql", "--env", "a", "--", "--env=b", "-c"])).unwrap();
        assert_eq!(env.as_deref(), Some("a"));
        assert_eq!(rest, words(&["psql", "--env=b", "-c"]));
    }
}
