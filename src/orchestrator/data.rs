use std::collections::BTreeSet;

use mlua::Table;

use crate::app::App;
use crate::graph::{kind_function, used_owner};
use crate::lua::{Phase, set_phase};
use crate::plugins::{KindImpl, PluginError, call_sync};
use crate::snapshot::RestorePlan;
use crate::state::StateStore;

use super::down::{down, stop_process_nodes};
use super::runner::Runners;
use super::types::{DownError, ResetEntry, StopReport, UpError};

#[derive(Debug, Default)]
pub enum DataStep {
    #[default]
    None,
    Reset {
        services: BTreeSet<String>,
    },
    Restore(RestorePlan),
}

impl DataStep {
    pub(super) fn selects(&self, service: &str) -> bool {
        match self {
            DataStep::None => false,
            DataStep::Reset { services } => services.contains(service),
            DataStep::Restore(plan) => plan.manifest.services.contains_key(service),
        }
    }

    pub fn services(&self) -> Option<BTreeSet<String>> {
        match self {
            DataStep::None => None,
            DataStep::Reset { services } => Some(services.clone()),
            DataStep::Restore(plan) => Some(plan.manifest.services.keys().cloned().collect()),
        }
    }
}

#[derive(Debug, Default)]
pub struct UpOptions {
    pub data: DataStep,
}

#[derive(Debug, Default)]
pub struct DataTargets {
    pub entries: Vec<ResetEntry>,
    pub skipped: Vec<(String, String)>,
}

pub(super) fn owned_name(
    kind: &KindImpl,
    contribution: &Table,
    env: &str,
) -> Result<String, PluginError> {
    let Some(owns) = kind_function(kind, "owns")? else {
        return Ok(env.to_string());
    };
    let name: Option<String> = call_sync(&owns, &kind.plugin, "owns", contribution.clone())?;
    Ok(name.unwrap_or_else(|| env.to_string()))
}

fn all_targets(app: &App, env: &str, need: &str) -> Result<DataTargets, UpError> {
    let def = app
        .config
        .envs
        .get(env)
        .ok_or_else(|| UpError::Usage(format!("no environment named `{env}`")))?;
    let mut targets = DataTargets::default();
    for (service, contribution) in &def.contributions {
        let Some(service_def) = app.config.services.get(service) else {
            continue;
        };
        let kind =
            app.registry
                .kinds
                .get(&service_def.kind)
                .ok_or_else(|| PluginError::Unknown {
                    what: "kind".to_string(),
                    name: service_def.kind.clone(),
                })?;
        if let Some(owner) = used_owner(contribution) {
            let reason = format!("uses the data of env `{owner}`");
            targets.skipped.push((service.clone(), reason));
            continue;
        }
        if kind_function(kind, need)?.is_none() {
            let reason = format!("kind `{}` has no {need}", service_def.kind);
            targets.skipped.push((service.clone(), reason));
            continue;
        }
        targets.entries.push(ResetEntry {
            service: service.clone(),
            kind: service_def.kind.clone(),
            name: owned_name(kind, contribution, env)?,
        });
    }
    Ok(targets)
}

pub fn data_targets(
    app: &App,
    env: &str,
    requested: &[String],
    need: &str,
) -> Result<DataTargets, UpError> {
    set_phase(&app.lua, Phase::Running);
    let mut targets = all_targets(app, env, need)?;
    if requested.is_empty() {
        return Ok(targets);
    }
    for name in requested {
        if targets.entries.iter().any(|entry| &entry.service == name) {
            continue;
        }
        let reason = targets
            .skipped
            .iter()
            .find(|(service, _)| service == name)
            .map_or("it has no contribution to that service", |(_, reason)| {
                reason
            });
        return Err(UpError::Usage(format!(
            "env `{env}` cannot {need} `{name}`: {reason}"
        )));
    }
    targets
        .entries
        .retain(|entry| requested.contains(&entry.service));
    targets.skipped.clear();
    Ok(targets)
}

fn uses_data(app: &App, user: &str, owner: &str, services: &BTreeSet<String>) -> bool {
    let Some(def) = app.config.envs.get(user) else {
        return false;
    };
    services.iter().any(|service| {
        def.contributions
            .get(service)
            .and_then(used_owner)
            .is_some_and(|used| used == owner)
    })
}

pub async fn data_dependants(
    app: &App,
    store: &StateStore,
    env: &str,
    services: &BTreeSet<String>,
) -> Result<Vec<String>, DownError> {
    let runners = Runners::new(app, store);
    let held_by = store
        .read_env(env)?
        .map(|state| state.held_by)
        .unwrap_or_default();
    let mut dependants = Vec::new();
    for name in store.env_names()? {
        if name == env {
            continue;
        }
        let depends = held_by.contains(&name) || uses_data(app, &name, env, services);
        if depends && runners.env_live(&name).await? {
            dependants.push(name);
        }
    }
    Ok(dependants)
}

fn in_use(env: &str, dependants: Vec<String>) -> Result<(), DownError> {
    if dependants.is_empty() {
        return Ok(());
    }
    Err(DownError::DataInUse {
        env: env.to_string(),
        dependants,
    })
}

pub async fn stop_for_data(
    app: &App,
    env: &str,
    services: &BTreeSet<String>,
    force: bool,
) -> Result<StopReport, DownError> {
    set_phase(&app.lua, Phase::Running);
    let store = StateStore::open(&app.paths)?;
    let dependants = data_dependants(app, &store, env, services).await?;
    if !force {
        in_use(env, dependants)?;
        return Ok(StopReport::default());
    }
    let mut report = StopReport::default();
    for dependant in dependants {
        let down = match down(app, &dependant, true).await {
            Ok(down) => down,
            Err(err) => {
                report.warn();
                return Err(err);
            }
        };
        report.hook_failures.extend(down.hook_failures);
        report.stopped.push(dependant);
    }
    Ok(report)
}

pub(super) async fn clear_for_data(
    app: &App,
    store: &StateStore,
    env: &str,
    services: &BTreeSet<String>,
) -> Result<(), DownError> {
    in_use(env, data_dependants(app, store, env, services).await?)?;
    let Some(state) = store.read_env(env)? else {
        return Ok(());
    };
    stop_process_nodes(&Runners::new(app, store), store, state).await
}
