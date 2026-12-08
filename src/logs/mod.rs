mod follow;
mod types;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::config::{EnvDef, LogsDef};
use crate::state::EnvState;

pub use follow::{Tail, follow};
pub use types::{LogEntry, LogSource, LogsError};

const PALETTE: [&str; 6] = ["31", "32", "33", "34", "35", "36"];
const CLOCK_BLANK: &str = "            ";

pub fn parse_since(s: &str) -> Result<Duration, LogsError> {
    let units = [("s", 1u64), ("m", 60), ("h", 3600), ("d", 86400)];
    let bad = || LogsError::BadDuration(s.to_string());
    let (unit, factor) = units
        .iter()
        .find(|(unit, _)| s.ends_with(unit))
        .ok_or_else(bad)?;
    let digits = &s[..s.len() - unit.len()];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let count: u64 = digits.parse().map_err(|_| bad())?;
    count
        .checked_mul(*factor)
        .map(Duration::from_secs)
        .ok_or_else(bad)
}

fn state_process_name(id: &str) -> Option<&str> {
    let rest = id.strip_prefix("process:")?;
    Some(rest.rsplit_once('@').map_or(rest, |(name, _)| name))
}

fn known_processes(
    logs_dir: &Path,
    env: Option<&EnvDef>,
    state: Option<&EnvState>,
) -> BTreeMap<String, std::path::PathBuf> {
    let recorded: BTreeMap<&str, &Path> = state
        .into_iter()
        .flat_map(|state| state.nodes.values())
        .filter_map(|node| Some((state_process_name(&node.id)?, node.log.as_deref()?)))
        .collect();
    let names: BTreeSet<&str> = match env {
        Some(env) => env.processes.keys().map(String::as_str).collect(),
        None => recorded.keys().copied().collect(),
    };
    names
        .into_iter()
        .map(|name| {
            let path = recorded
                .get(name)
                .map_or_else(|| logs_dir.join(format!("{name}.log")), |p| p.to_path_buf());
            (name.to_string(), path)
        })
        .collect()
}

fn expand<'a>(
    name: &'a str,
    views: &'a BTreeMap<String, Vec<String>>,
    processes: &BTreeMap<String, std::path::PathBuf>,
) -> Result<Vec<&'a str>, LogsError> {
    if let Some(members) = views.get(name) {
        let expanded = members
            .iter()
            .map(|member| expand_process(member, views, processes));
        return expanded.collect();
    }
    Ok(vec![expand_process(name, views, processes)?])
}

fn expand_process<'a>(
    name: &'a str,
    views: &BTreeMap<String, Vec<String>>,
    processes: &BTreeMap<String, std::path::PathBuf>,
) -> Result<&'a str, LogsError> {
    if processes.contains_key(name) {
        return Ok(name);
    }
    let accepted = processes.keys().chain(views.keys()).cloned().collect();
    Err(LogsError::UnknownName {
        name: name.to_string(),
        accepted,
    })
}

fn expand_all<'a>(
    names: &'a [String],
    views: &'a BTreeMap<String, Vec<String>>,
    processes: &BTreeMap<String, std::path::PathBuf>,
) -> Result<Vec<&'a str>, LogsError> {
    let mut all = Vec::new();
    for name in names {
        all.extend(expand(name, views, processes)?);
    }
    Ok(all)
}

pub fn resolve_sources(
    logs_dir: &Path,
    env: Option<&EnvDef>,
    state: Option<&EnvState>,
    names: &[String],
    except: &[String],
) -> Result<Vec<LogSource>, LogsError> {
    let empty = LogsDef::default();
    let logs = env.map_or(&empty, |env| &env.logs);
    let processes = known_processes(logs_dir, env, state);
    let requested = match names.is_empty() {
        true => &logs.default,
        false => names,
    };
    let selected: Vec<&str> = match requested.is_empty() {
        true => processes.keys().map(String::as_str).collect(),
        false => expand_all(requested, &logs.views, &processes)?,
    };
    let removed = expand_all(except, &logs.views, &processes)?;
    let mut seen = BTreeSet::new();
    Ok(selected
        .into_iter()
        .filter(|name| !removed.contains(name) && seen.insert(*name))
        .map(|name| LogSource::File {
            name: name.to_string(),
            path: processes[name].clone(),
        })
        .collect())
}

pub struct Filter<'a> {
    pub hide: &'a BTreeMap<String, Vec<String>>,
    pub grep: Option<&'a str>,
    pub since_ms: Option<u64>,
}

impl Filter<'_> {
    pub fn keeps(&self, entry: &LogEntry) -> bool {
        let hidden = self
            .hide
            .get(&entry.source)
            .is_some_and(|texts| texts.iter().any(|text| entry.line.contains(text.as_str())));
        let matches = self.grep.is_none_or(|text| entry.line.contains(text));
        let recent = match (self.since_ms, entry.ts_ms) {
            (Some(cutoff), Some(ts)) => ts >= cutoff,
            _ => true,
        };
        !hidden && matches && recent
    }
}

pub fn column_width(sources: &[LogSource]) -> usize {
    sources
        .iter()
        .map(|source| source.name().chars().count())
        .max()
        .unwrap_or(0)
}

pub struct Style {
    pub width: usize,
    pub color: bool,
    pub clock: Option<TimeZone>,
    pub json: bool,
}

pub fn clock_text(ts_ms: u64, tz: &TimeZone) -> Result<String, LogsError> {
    let stamp = Timestamp::from_millisecond(ts_ms as i64)?;
    let zoned = stamp.to_zoned_datetime(tz.clone());
    Ok(format!(
        "{:02}:{:02}:{:02}.{:03}",
        zoned.hour(),
        zoned.minute(),
        zoned.second(),
        zoned.millisecond()
    ))
}

impl Style {
    pub fn render(&self, index: usize, entry: &LogEntry) -> Result<String, LogsError> {
        if self.json {
            let document = serde_json::json!({
                "version": 1,
                "source": entry.source,
                "ts_ms": entry.ts_ms,
                "line": entry.line,
            });
            return Ok(document.to_string());
        }
        let fill = self.width.saturating_sub(entry.source.chars().count());
        let padded = format!("{}{}", entry.source, " ".repeat(fill));
        let name = match self.color {
            true => format!("\x1b[{}m{padded}\x1b[0m", PALETTE[index % PALETTE.len()]),
            false => padded,
        };
        let clock = match (&self.clock, entry.ts_ms) {
            (Some(tz), Some(ts)) => format!("{} ", clock_text(ts, tz)?),
            (Some(_), None) => format!("{CLOCK_BLANK} "),
            (None, _) => String::new(),
        };
        Ok(format!("{clock}{name} | {}", entry.line))
    }
}

#[cfg(test)]
mod tests;
