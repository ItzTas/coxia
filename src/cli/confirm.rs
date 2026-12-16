use std::io::{BufRead, IsTerminal, Write};

use crate::error::Error;

fn ask(lines: &[String], input: &mut impl BufRead, out: &mut impl Write) -> Result<bool, Error> {
    for line in lines {
        writeln!(out, "{line}")?;
    }
    write!(out, "Proceed? [y/N] ")?;
    out.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    let answer = answer.trim().to_lowercase();
    Ok(answer == "y" || answer == "yes")
}

fn decide(
    lines: &[String],
    yes: bool,
    terminal: bool,
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> Result<bool, Error> {
    if yes {
        return Ok(true);
    }
    if !terminal {
        return Err(Error::Usage(
            "deleting data needs --yes when not run from a terminal".to_string(),
        ));
    }
    ask(lines, input, out)
}

pub fn confirm(lines: &[String], yes: bool) -> Result<bool, Error> {
    let stdin = std::io::stdin();
    let terminal = stdin.is_terminal();
    decide(
        lines,
        yes,
        terminal,
        &mut stdin.lock(),
        &mut std::io::stderr().lock(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(yes: bool, terminal: bool, input: &str) -> (Result<bool, Error>, String) {
        let lines = vec!["  pgstub  db  shop".to_string()];
        let mut out = Vec::new();
        let result = decide(&lines, yes, terminal, &mut input.as_bytes(), &mut out);
        (result, String::from_utf8(out).unwrap())
    }

    #[test]
    fn yes_proceeds_without_asking() {
        for terminal in [true, false] {
            let (result, out) = run(true, terminal, "");
            assert!(result.unwrap());
            assert_eq!(out, "");
        }
    }

    #[test]
    fn no_terminal_without_yes_is_a_usage_error() {
        let (result, out) = run(false, false, "y\n");
        let err = result.unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("--yes"), "{err}");
        assert_eq!(out, "");
    }

    #[test]
    fn a_terminal_prints_the_lines_and_asks() {
        let (result, out) = run(false, true, "y\n");
        assert!(result.unwrap());
        assert_eq!(out, "  pgstub  db  shop\nProceed? [y/N] ");
    }

    #[test]
    fn only_y_or_yes_proceeds() {
        for (input, expected) in [
            ("y\n", true),
            ("yes\n", true),
            ("YES\n", true),
            ("\n", false),
            ("", false),
            ("n\n", false),
            ("yep\n", false),
        ] {
            let (result, _) = run(false, true, input);
            assert_eq!(result.unwrap(), expected, "{input:?}");
        }
    }
}
