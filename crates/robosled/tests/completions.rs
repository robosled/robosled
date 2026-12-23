//! The shell completions in `completions/` against the binary: each file offers exactly the commands
//! the binary lists and, for each, the options its usage shows, so a command or option added to or
//! dropped from the binary alone fails here; and each file parses in its shell.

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
    option_words(synopsis).collect()
}

/// The words of `text` that are options.
fn option_words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .filter(|w| w.len() > 2 && w.starts_with("--"))
        .map(str::to_owned)
}

/// The commands a completion file offers.
fn offered_commands(file: &str, text: &str) -> BTreeSet<String> {
    let after = |mark| text.split(mark).nth(1).unwrap();
    let names: Vec<&str> = match file {
        "robosled.bash" => after("opts='")
            .split('\'')
            .next()
            .unwrap()
            .split(' ')
            .collect(),
        "_robosled" => after("commands=(\n")
            .lines()
            .map_while(|l| l.trim().strip_prefix('\'')?.split(':').next())
            .collect(),
        _ => text
            .lines()
            .filter_map(|l| {
                l.split("__fish_use_subcommand -f -a ")
                    .nth(1)?
                    .split(' ')
                    .next()
            })
            .collect(),
    };
    names.into_iter().map(str::to_owned).collect()
}

/// The options a completion file offers for `command`: in fish the `-l` words of its lines, in bash
/// and zsh the options in its `case` branch.
fn offered_options(file: &str, text: &str, command: &str) -> BTreeSet<String> {
    if file == "robosled.fish" {
        return text
            .lines()
            .filter_map(|l| l.split_once("'__robosled_in ")?.1.split_once('\''))
            .filter(|(commands, _)| commands.split(' ').any(|c| c == command))
            .filter_map(|(_, rest)| rest.split(" -l ").nth(1)?.split(' ').next())
            .map(|w| format!("--{w}"))
            .collect();
    }
    let starts = |l: &str| {
        l.split_once(')')
            .is_some_and(|(names, _)| names.split('|').any(|n| n.trim() == command))
    };
    let Some(at) = text.lines().position(starts) else {
        return BTreeSet::new(); // no branch, no options
    };
    let mut branch = String::new();
    for line in text.lines().skip(at) {
        branch += line;
        if line.ends_with(";;") {
            break;
        }
    }
    option_words(&branch).collect()
}

#[test]
fn every_command_completes() {
    let commands = commands();
    for file in FILES {
        let text = std::fs::read_to_string(completions(file)).unwrap();
        let offered = offered_commands(file, &text);
        assert_eq!(offered, commands.iter().cloned().collect(), "{file}");
        for command in &commands {
            let offered = offered_options(file, &text, command);
            assert_eq!(offered, options(command), "{file}: {command}");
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
