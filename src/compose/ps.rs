use serde::Deserialize;

use super::types::{ComposeError, ContainerState};

#[derive(Deserialize)]
#[serde(untagged)]
enum Line {
    Many(Vec<Entry>),
    One(Entry),
}

#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "Service")]
    service: String,
    #[serde(rename = "State")]
    state: String,
    #[serde(rename = "Health", default)]
    health: Option<String>,
}

impl From<Entry> for ContainerState {
    fn from(entry: Entry) -> ContainerState {
        ContainerState {
            service: entry.service,
            state: entry.state,
            health: entry.health.filter(|health| !health.is_empty()),
        }
    }
}

fn parse_line(line: &str) -> Result<Vec<Entry>, ComposeError> {
    let parsed = serde_json::from_str(line).map_err(|source| ComposeError::Ps {
        line: line.to_string(),
        source,
    })?;
    Ok(match parsed {
        Line::Many(entries) => entries,
        Line::One(entry) => vec![entry],
    })
}

pub fn parse_ps(stdout: &str) -> Result<Vec<ContainerState>, ComposeError> {
    let mut states = Vec::new();
    let json_lines = stdout
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with(['{', '[']));
    for line in json_lines {
        states.extend(parse_line(line)?.into_iter().map(ContainerState::from));
    }
    Ok(states)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(service: &str, state: &str, health: Option<&str>) -> ContainerState {
        ContainerState {
            service: service.to_string(),
            state: state.to_string(),
            health: health.map(str::to_string),
        }
    }

    #[test]
    fn parse_ps_reads_ndjson() {
        let stdout = concat!(
            r#"{"ID":"1","Service":"db","State":"running","Health":"healthy","ExitCode":0}"#,
            "\n",
            r#"{"ID":"2","Service":"kc","State":"exited","Health":"","ExitCode":137}"#,
            "\n",
        );
        assert_eq!(
            parse_ps(stdout).unwrap(),
            [
                state("db", "running", Some("healthy")),
                state("kc", "exited", None)
            ]
        );
    }

    #[test]
    fn parse_ps_reads_array() {
        let stdout = concat!(
            "Emulate Docker CLI using podman. Create /etc/containers/nodocker to quiet msg.\n",
            r#"[{"Service":"db","State":"running","Health":"starting"},{"Service":"kc","State":"created"}]"#,
            "\n",
        );
        assert_eq!(
            parse_ps(stdout).unwrap(),
            [
                state("db", "running", Some("starting")),
                state("kc", "created", None)
            ]
        );
    }

    #[test]
    fn parse_ps_reads_nothing_from_an_empty_project() {
        assert!(parse_ps("").unwrap().is_empty());
        assert!(parse_ps("[]\n").unwrap().is_empty());
    }

    #[test]
    fn parse_ps_rejects_a_broken_json_line() {
        let err = parse_ps("{\"Service\":\n").unwrap_err();
        assert!(matches!(err, ComposeError::Ps { .. }), "{err}");
    }
}
