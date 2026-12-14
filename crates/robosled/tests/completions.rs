//! The shell completions in `completions/` against the binary: each file offers every command the
//! binary lists and every option each command's usage shows, so a command or option added to the
//! binary without its completion fails here; and each file parses in its shell.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_robosled");
const FILES: [&str; 3] = ["robosled.bash", "_robosled", "robosled.fish"];

fn completions(file: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../completions")
        .join(file)
}

/// The commands the binary lists under `commands:` when it runs with no arguments.
fn commands() -> Vec<String> {
    let out = Command::new(BIN).output().unwrap();
    let text = String::from_utf8(out.stderr).unwrap();
    let names: Vec<String> = text
        .lines()
        .skip_while(|l| l.trim() != "commands:")
        .skip(1)
        .take_while(|l| !l.trim().is_empty())
        .filter_map(|l| l.split_whitespace().next().map(str::to_owned))
        .collect();
    assert!(names.len() >= 15, "commands {names:?} read from:\n{text}");
    names
}

/// The options a command's usage synopsis names: `<command> --help` up to its first blank line.
fn options(command: &str) -> BTreeSet<String> {
    let out = Command::new(BIN)
        .args([command, "--help"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{command} --help: {out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let synopsis = text.split("\n\n").next().unwrap_or_default();
    synopsis
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .filter(|w| w.len() > 2 && w.starts_with("--"))
        .map(str::to_owned)
        .collect()
}

/// The words a completion file offers: each single-quoted item, cut at a zsh description (`:` or
/// `[`) and a trailing `=`, except a fish description or condition (`-d '…'`, `-n '…'`); and the
/// word after fish's `-a`, or after `-l` as `--word`. A comment, a `case` pattern or a word list
/// in double quotes offers nothing.
fn offered(file: &str) -> BTreeSet<String> {
    let text = std::fs::read_to_string(completions(file)).unwrap();
    let mut words = BTreeSet::new();
    for line in text.lines().filter(|l| !l.trim_start().starts_with('#')) {
        let parts: Vec<&str> = line.split('\'').collect();
        for (i, part) in parts.iter().enumerate() {
            if i % 2 == 0 {
                let mut tokens = part.split_whitespace().peekable();
                while let Some(t) = tokens.next() {
                    match (t, tokens.peek()) {
                        ("-a", Some(w)) => words.insert((*w).to_owned()),
                        ("-l", Some(w)) => words.insert(format!("--{w}")),
                        _ => false,
                    };
                }
                continue;
            }
            let before = parts[i - 1].trim_end();
            if before.ends_with("-d") || before.ends_with("-n") {
                continue;
            }
            let item = part.split([':', '[']).next().unwrap_or_default();
            words.extend(
                item.split_whitespace()
                    .map(|w| w.trim_end_matches('=').to_owned()),
            );
        }
    }
    words
}

#[test]
fn every_command_completes() {
    let commands = commands();
    for file in FILES {
        let words = offered(file);
        for command in &commands {
            assert!(
                words.contains(command),
                "{file} does not offer the command {command}"
            );
            for option in options(command) {
                assert!(
                    words.contains(&option),
                    "{file} does not offer {command} {option}"
                );
            }
        }
    }
}

/// Each file parses in its shell: bash always, zsh and fish where they are installed.
#[test]
fn completions_parse() {
    for (shell, file, required) in [
        ("bash", FILES[0], true),
        ("zsh", FILES[1], false),
        ("fish", FILES[2], false),
    ] {
        match Command::new(shell)
            .arg("-n")
            .arg(completions(file))
            .output()
        {
            Ok(out) => assert!(out.status.success(), "{shell} -n {file}: {out:?}"),
            Err(e) => assert!(!required, "{shell}: {e}"),
        }
    }
}
