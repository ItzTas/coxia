mod types;

use std::collections::{BTreeMap, BTreeSet};

use mlua::{Function, Table};

use crate::app::App;
use crate::config::{EnvDef, ServiceDef};
use crate::plugins::{KindImpl, PluginError, call_sync};

pub use types::{Graph, GraphError, NodeId};

const USE_KEY: &str = "use";

#[derive(Clone, Copy, PartialEq)]
enum Mark {
    Visiting,
    Done,
}

pub(crate) fn kind_function(kind: &KindImpl, name: &str) -> Result<Option<Function>, PluginError> {
    kind.table
        .get::<Option<Function>>(name)
        .map_err(|source| PluginError::Lua {
            plugin: kind.plugin.clone(),
            source,
        })
}

pub(crate) fn used_owner(contribution: &Table) -> Option<String> {
    contribution.get::<Option<String>>(USE_KEY).ok().flatten()
}

fn process(env: &str, name: &str) -> NodeId {
    NodeId::Process {
        env: env.to_string(),
        name: name.to_string(),
    }
}

fn apply(service: &str, env: &str) -> NodeId {
    NodeId::Apply {
        service: service.to_string(),
        env: env.to_string(),
    }
}

struct Builder<'a> {
    app: &'a App,
    edges: BTreeMap<NodeId, Vec<NodeId>>,
}

impl Builder<'_> {
    fn add(&mut self, node: NodeId, deps: Vec<NodeId>) {
        self.edges.entry(node).or_default().extend(deps);
    }

    fn service_of(&self, name: &str) -> Option<&ServiceDef> {
        self.app.config.services.get(name)
    }

    fn add_service_nodes(&mut self, env: &EnvDef) -> Result<Vec<NodeId>, GraphError> {
        let mut applies = Vec::new();
        for name in &env.requires {
            let Some(service) = self.service_of(name) else {
                continue;
            };
            let kind = self.app.registry.kinds.get(&service.kind);
            self.add(NodeId::Service(name.clone()), Vec::new());
            let contribution = env.contributions.get(name);
            let owner = contribution.and_then(used_owner);
            if let Some(owner) = &owner
                && !self.owner_contributes(owner, name)
            {
                return Err(GraphError::UnknownUse {
                    env: env.name.clone(),
                    service: name.clone(),
                    owner: owner.clone(),
                });
            }
            let node = apply(name, owner.as_deref().unwrap_or(&env.name));
            self.add(node.clone(), vec![NodeId::Service(name.clone())]);
            applies.push(node);
            if let (None, Some(contribution), Some(kind)) = (owner, contribution, kind) {
                self.add_late(env, name, contribution, kind)?;
            }
        }
        Ok(applies)
    }

    fn owner_contributes(&self, owner: &str, service: &str) -> bool {
        self.app
            .config
            .envs
            .get(owner)
            .is_some_and(|env| env.contributions.contains_key(service))
    }

    fn add_late(
        &mut self,
        env: &EnvDef,
        service: &str,
        contribution: &Table,
        kind: &KindImpl,
    ) -> Result<(), GraphError> {
        if kind_function(kind, "late")?.is_none() {
            return Ok(());
        }
        let mut deps = vec![apply(service, &env.name)];
        if let Some(late_after) = kind_function(kind, "late_after")? {
            let names: Option<Vec<String>> = call_sync(
                &late_after,
                &kind.plugin,
                "late_after",
                contribution.clone(),
            )?;
            for name in names.unwrap_or_default() {
                if !env.processes.contains_key(&name) {
                    return Err(GraphError::UnknownAfter {
                        env: env.name.clone(),
                        process: format!("late:{service}"),
                        after: name,
                    });
                }
                deps.push(process(&env.name, &name));
            }
        }
        let late = NodeId::Late {
            service: service.to_string(),
            env: env.name.clone(),
        };
        self.add(late, deps);
        Ok(())
    }

    fn add_env(&mut self, env: &EnvDef) -> Result<(), GraphError> {
        let applies = self.add_service_nodes(env)?;
        let required_envs: Vec<NodeId> = env
            .requires
            .iter()
            .filter(|name| self.app.config.envs.contains_key(*name))
            .map(|name| NodeId::Env(name.clone()))
            .collect();
        for (name, def) in &env.processes {
            let mut deps = applies.clone();
            deps.extend(required_envs.iter().cloned());
            for after in &def.after {
                if !env.processes.contains_key(after) {
                    return Err(GraphError::UnknownAfter {
                        env: env.name.clone(),
                        process: name.clone(),
                        after: after.clone(),
                    });
                }
                deps.push(process(&env.name, after));
            }
            self.add(process(&env.name, name), deps);
        }
        let mut own: Vec<NodeId> = self
            .edges
            .keys()
            .filter(|node| owned_by(node, &env.name))
            .cloned()
            .collect();
        own.extend(required_envs);
        self.add(NodeId::Env(env.name.clone()), own);
        Ok(())
    }
}

fn owned_by(node: &NodeId, env_name: &str) -> bool {
    match node {
        NodeId::Process { env, .. } | NodeId::Late { env, .. } => env == env_name,
        NodeId::Apply { env, .. } => env == env_name,
        NodeId::Env(_) | NodeId::Service(_) => false,
    }
}

fn reachable_envs(app: &App, root: &str) -> Result<Vec<String>, GraphError> {
    if !app.config.envs.contains_key(root) {
        return Err(GraphError::UnknownEnv(root.to_string()));
    }
    let mut seen = vec![root.to_string()];
    let mut next = 0;
    while let Some(name) = seen.get(next).cloned() {
        next += 1;
        for required in &app.config.envs[&name].requires {
            if app.config.envs.contains_key(required) && !seen.contains(required) {
                seen.push(required.clone());
            }
        }
    }
    Ok(seen)
}

fn check_duplicate_owned(app: &App, services: &BTreeSet<String>) -> Result<(), GraphError> {
    for service_name in services {
        let Some(kind) = app
            .config
            .services
            .get(service_name)
            .and_then(|service| app.registry.kinds.get(&service.kind))
        else {
            continue;
        };
        let Some(owns) = kind_function(kind, "owns")? else {
            continue;
        };
        let mut owners: BTreeMap<String, String> = BTreeMap::new();
        for env in app.config.envs.values() {
            let Some(contribution) = env.contributions.get(service_name) else {
                continue;
            };
            if used_owner(contribution).is_some() {
                continue;
            }
            let name: Option<String> =
                call_sync(&owns, &kind.plugin, "owns", contribution.clone())?;
            let Some(name) = name else {
                continue;
            };
            if let Some(first_env) = owners.insert(name.clone(), env.name.clone()) {
                return Err(GraphError::DuplicateOwned {
                    service: service_name.clone(),
                    name,
                    first_env,
                    second_env: env.name.clone(),
                });
            }
        }
    }
    Ok(())
}

impl Graph {
    pub fn build(app: &App, root: &str) -> Result<Graph, GraphError> {
        let envs = reachable_envs(app, root)?;
        let mut builder = Builder {
            app,
            edges: BTreeMap::new(),
        };
        for name in &envs {
            builder.add_env(&app.config.envs[name])?;
        }
        let services = builder
            .edges
            .keys()
            .filter_map(|node| match node {
                NodeId::Service(name) => Some(name.clone()),
                _ => None,
            })
            .collect();
        check_duplicate_owned(app, &services)?;
        let graph = Graph {
            root: root.to_string(),
            envs,
            edges: builder.edges,
        };
        graph.walk()?;
        Ok(graph)
    }

    pub fn nodes(&self) -> impl Iterator<Item = &NodeId> {
        self.edges.keys()
    }

    pub fn deps(&self, id: &NodeId) -> &[NodeId] {
        self.edges.get(id).map_or(&[], Vec::as_slice)
    }

    pub fn envs(&self) -> Vec<String> {
        self.envs.clone()
    }

    pub fn order(&self) -> Vec<NodeId> {
        self.walk().unwrap_or_default()
    }

    fn walk(&self) -> Result<Vec<NodeId>, GraphError> {
        let root = NodeId::Env(self.root.clone());
        let starts = std::iter::once(&root).chain(self.edges.keys());
        let mut marks: BTreeMap<&NodeId, Mark> = BTreeMap::new();
        let mut order = Vec::new();
        for start in starts {
            if marks.contains_key(start) {
                continue;
            }
            marks.insert(start, Mark::Visiting);
            let mut stack: Vec<(&NodeId, usize)> = vec![(start, 0)];
            while let Some((node, index)) = stack.last().copied() {
                let Some(dep) = self.deps(node).get(index) else {
                    marks.insert(node, Mark::Done);
                    order.push(node.clone());
                    stack.pop();
                    continue;
                };
                if let Some(top) = stack.last_mut() {
                    top.1 += 1;
                }
                match marks.get(dep) {
                    Some(Mark::Done) => {}
                    Some(Mark::Visiting) => return Err(self.cycle(&stack, dep)),
                    None => {
                        marks.insert(dep, Mark::Visiting);
                        stack.push((dep, 0));
                    }
                }
            }
        }
        Ok(order)
    }

    fn cycle(&self, stack: &[(&NodeId, usize)], back_to: &NodeId) -> GraphError {
        let from = stack
            .iter()
            .position(|(node, _)| *node == back_to)
            .unwrap_or(0);
        let mut path: Vec<NodeId> = stack[from..]
            .iter()
            .map(|(node, _)| (*node).clone())
            .collect();
        path.push(back_to.clone());
        GraphError::Cycle(path)
    }
}

#[cfg(test)]
mod tests;
