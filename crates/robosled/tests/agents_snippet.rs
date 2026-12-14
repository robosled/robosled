//! The paragraph `docs/agent-setup.md` gives agents is the one `robosled setup` prints, byte for byte:
//! the first fenced block of the document, as the binary prints it, between blank lines.

use std::path::Path;
use std::process::Command;

/// The lines of the first fenced block of `text`, without its fences, joined by `\n`.
fn first_fenced_block(text: &str) -> String {
    let mut lines = text.lines().skip_while(|l| !l.starts_with("```"));
    lines
        .next()
        .expect("docs/agent-setup.md has no fenced block");
    let body: Vec<&str> = lines.take_while(|l| !l.starts_with("```")).collect();
    body.join("\n")
}

/// `robosled setup` with no agent on `PATH`, so that it prints the paragraph alone.
fn setup_output() -> String {
    let empty = std::env::temp_dir().join(format!("robosled-snippet-{}", std::process::id()));
    std::fs::create_dir_all(&empty).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_robosled"))
        .arg("setup")
        .env_clear()
        .env("PATH", &empty)
        .env("HOME", &empty)
        .env("ROBOSLED_STATE_DIR", empty.join("state"))
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&empty);
    assert!(out.status.success(), "robosled setup: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// Mutation: a word changed, added or dropped in the document's block, or a line of it left out,
/// turns this red.
#[test]
fn docs_snippet_is_what_setup_prints() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let doc = root.join("docs/agent-setup.md");
    let block = first_fenced_block(&std::fs::read_to_string(doc).unwrap());
    let printed = setup_output();
    assert!(
        printed.contains(&format!("\n\n{block}\n\n")),
        "docs/agent-setup.md's first block:\n{block}\n\nis not a paragraph of what `robosled setup` prints:\n{printed}"
    );
}
