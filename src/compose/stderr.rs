const PODMAN_BANNER: &str = "Emulate Docker CLI using podman";
const PODMAN_EXIT_PREFIX: &str = "Error: executing ";
const PODMAN_EXIT_MARK: &str = ": exit status ";
const PROGRESS_SUBJECTS: [&str; 4] = ["Container", "Network", "Volume", "Image"];

fn without_ansi(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            clean.push(c);
            continue;
        }
        if chars.next() == Some('[') {
            chars.by_ref().find(|c| ('@'..='~').contains(c));
        }
    }
    clean
}

fn from_podman(line: &str) -> bool {
    let line = line.trim_end();
    line.starts_with(PODMAN_BANNER)
        || (line.starts_with(PODMAN_EXIT_PREFIX) && line.contains(PODMAN_EXIT_MARK))
}

fn progress(line: &str) -> bool {
    let Some(rest) = line.strip_prefix(' ') else {
        return false;
    };
    rest.split_whitespace()
        .next()
        .is_some_and(|subject| PROGRESS_SUBJECTS.contains(&subject))
}

pub(super) fn command_stderr(raw: &str) -> String {
    without_ansi(raw)
        .split_inclusive('\n')
        .filter(|line| !from_podman(line))
        .collect()
}

pub(super) fn failure_stderr(stderr: &str) -> String {
    stderr
        .lines()
        .filter(|line| !line.trim().is_empty() && !progress(line))
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}
