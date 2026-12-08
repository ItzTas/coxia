use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum PathsError {
    #[error("HOME is not set")]
    NoHome,
}

#[derive(Debug, Clone)]
pub struct Paths {
    pub home: PathBuf,
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
}

impl Paths {
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Paths, PathsError> {
        let non_empty = |key: &str| get(key).filter(|value| !value.is_empty());
        let home = PathBuf::from(non_empty("HOME").ok_or(PathsError::NoHome)?);
        let dir = |key: &str, fallback: &str| {
            non_empty(key)
                .map(PathBuf::from)
                .filter(|dir| dir.is_absolute())
                .unwrap_or_else(|| home.join(fallback))
                .join("coxia")
        };
        Ok(Paths {
            config_dir: dir("XDG_CONFIG_HOME", ".config"),
            state_dir: dir("XDG_STATE_HOME", ".local/state"),
            home,
        })
    }

    pub fn from_env() -> Result<Paths, PathsError> {
        Paths::from_vars(|key| std::env::var(key).ok())
    }

    pub fn expand_home(&self, p: &str) -> PathBuf {
        if p == "~" {
            return self.home.clone();
        }
        match p.strip_prefix("~/") {
            Some(rest) => self.home.join(rest),
            None => PathBuf::from(p),
        }
    }

    pub fn plugins_dir(&self) -> PathBuf {
        self.config_dir.join("plugins")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn uses_xdg_dirs_when_set() {
        let paths = Paths::from_vars(vars(&[
            ("HOME", "/h"),
            ("XDG_CONFIG_HOME", "/x"),
            ("XDG_STATE_HOME", "/y"),
        ]))
        .unwrap();
        assert_eq!(paths.config_dir, PathBuf::from("/x/coxia"));
        assert_eq!(paths.state_dir, PathBuf::from("/y/coxia"));
        assert_eq!(paths.plugins_dir(), PathBuf::from("/x/coxia/plugins"));
    }

    #[test]
    fn falls_back_to_home() {
        let paths = Paths::from_vars(vars(&[("HOME", "/h")])).unwrap();
        assert_eq!(paths.home, PathBuf::from("/h"));
        assert_eq!(paths.config_dir, PathBuf::from("/h/.config/coxia"));
        assert_eq!(paths.state_dir, PathBuf::from("/h/.local/state/coxia"));
    }

    #[test]
    fn empty_or_relative_xdg_values_count_as_unset() {
        for value in ["", "relative/dir"] {
            let paths = Paths::from_vars(vars(&[
                ("HOME", "/h"),
                ("XDG_CONFIG_HOME", value),
                ("XDG_STATE_HOME", value),
            ]))
            .unwrap();
            assert_eq!(
                paths.config_dir,
                PathBuf::from("/h/.config/coxia"),
                "{value:?}"
            );
            assert_eq!(
                paths.state_dir,
                PathBuf::from("/h/.local/state/coxia"),
                "{value:?}"
            );
        }
    }

    #[test]
    fn expand_home_replaces_leading_tilde() {
        let paths = Paths::from_vars(vars(&[("HOME", "/h")])).unwrap();
        assert_eq!(paths.expand_home("~/a"), PathBuf::from("/h/a"));
        assert_eq!(paths.expand_home("a/~"), PathBuf::from("a/~"));
        assert_eq!(paths.expand_home("~"), PathBuf::from("/h"));
    }

    #[test]
    fn missing_home_is_an_error() {
        let result = Paths::from_vars(vars(&[]));
        assert!(matches!(result, Err(PathsError::NoHome)));
    }
}
