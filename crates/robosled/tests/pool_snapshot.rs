//! The home's side of sending a run: the snapshot of the caller's working tree, the thin pack of
//! it, the `prepare` key, and `robosled pool-stage`, which ships them in one ssh session. A
//! stand-in `ssh` first on `PATH` keeps what it reads; nothing touches the network.
#![cfg(feature = "testhooks")]

#[path = "support/home.rs"]
mod home;
#[path = "support/pool.rs"]
mod pool;

use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use home::{ALPHA, Home, until};
use pool::{git, write};
use serde_json::{Value, json};

/// The stand-in `ssh`: keeps its stdin in `stdin` beside it and exits with the number in
/// `status`, 0 without one.
const SSH: &str = "#!/bin/sh\nd=$(dirname \"$0\")\ncat > \"$d/stdin\"\nexit \"$(cat \"$d/status\" 2>/dev/null || echo 0)\"\n";
/// The names a snapshot leaves on this machine, at the top and deeper, in git's order.
const SECRETS: &str = ".netrc .npmrc KEY.PEM a/.netrc a/b/.npmrc a/b/id_ed25519.pub a/b/x.pem a/x.key a/x.p12 id_rsa \
                       x.key x.pem";

/// A home whose `ssh` is the stand-in.
fn home(name: &str) -> Home {
    let h = Home::new(name, "", "", false);
    std::fs::write(h.shim.join("ssh"), SSH).unwrap();
    h
}

fn commit(dir: &Path) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "--no-gpg-sign", "-q", "-m", "c"]);
    git(dir, &["rev-parse", "HEAD"])
}

/// What one ssh session read: the request, the snapshot's commit, and the pack.
struct Shipped {
    request: Value,
    commit: String,
    pack: Vec<u8>,
}

/// `robosled pool-stage` in `dir`, staging the label `t` on `alpha` without what `bases` have:
/// its exit code, its stderr, and what ssh read, when it ran.
fn stage(h: &Home, dir: &Path, bases: &[&str]) -> (i32, String, Option<Shipped>) {
    let _ = std::fs::remove_file(h.shim.join("stdin"));
    let request = json!({
        "pool": 3, "nonce": "", "caller": "examplemac", "repo": "repo-0123456789ab",
        "label": "t", "argv": ["true"], "subdir": "", "restart": "no", "mem_mib": null,
        "timeout_s": null, "age_ms": 0, "needs": [], "prepare": null, "key": null, "stage": true,
        "system": null, "env": {},
    });
    let line = json!({"host": "alpha", "request": request, "bases": bases});
    let path = format!("{}:{}", h.shim.display(), std::env::var("PATH").unwrap());
    let mut cmd = h.s.command();
    cmd.arg("pool-stage").env("PATH", path).current_dir(dir);
    cmd.stdin(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    writeln!(child.stdin.take().unwrap(), "{line}").unwrap();
    let out = child.wait_with_output().unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    let shipped = std::fs::read(h.shim.join("stdin")).ok().map(|bytes| {
        let mut parts = bytes.splitn(3, |&b| b == b'\n');
        let request = serde_json::from_slice(parts.next().unwrap()).unwrap();
        let words = String::from_utf8(parts.next().unwrap().to_vec()).unwrap();
        let pack = parts.next().unwrap_or_default().to_vec();
        let [word, commit, n] = words.split(' ').collect::<Vec<_>>()[..] else {
            panic!("{words}")
        };
        assert_eq!((word, n.parse::<usize>().unwrap()), ("pack", pack.len()));
        let commit = commit.to_owned();
        Shipped {
            request,
            commit,
            pack,
        }
    });
    (out.status.code().unwrap(), err, shipped)
}

/// The files of `commit`'s tree.
fn files(dir: &Path, commit: &str) -> String {
    git(dir, &["ls-tree", "-r", "--name-only", commit])
}

/// `pool-stage` sends the request, `pack <commit> <n>` and exactly `n` bytes in one session,
/// exits with ssh's status and leaves nothing in `pool/out/`; a snapshot the peer already has
/// ships 0 bytes.
#[test]
fn pool_stage_ships_one_file() {
    let h = home("ships");
    std::fs::write(h.shim.join("status"), "3").unwrap();
    let (code, err, shipped) = stage(&h, &h.repo(), &[]);
    let s = shipped.unwrap();
    assert_eq!(code, 3, "{err}");
    assert_eq!(s.request["stage"], true);
    assert_eq!(s.request["label"], "t");
    assert_eq!(s.request["nonce"].as_str().unwrap().len(), 32);
    assert!(!s.pack.is_empty());
    let out = std::fs::read_dir(h.s.state().join("pool/out")).unwrap();
    assert_eq!(out.count(), 0);
    let (code, _, again) = stage(&h, &h.repo(), &[&s.commit]);
    let again = again.unwrap();
    assert_eq!((code, again.commit, again.pack.len()), (3, s.commit, 0));
}

/// The snapshot is the whole working tree, from a subdirectory too, untracked files included and
/// ignored ones not, on top of `HEAD`; the user's index, `HEAD` and stash are as they were. An edit
/// of the same size in the second of its `git add` travels a second later too. Mutations: add to
/// the real index; copy the index without its mtime, and git takes the staged "2" for current.
#[test]
fn snapshot_leaves_index_and_head() {
    let h = home("index");
    let r = h.repo();
    write(&r, &[("a", "1"), (".gitignore", "ignored\n")]);
    let head = commit(&r);
    write(&r, &[("a", "2")]);
    git(&r, &["add", "a"]);
    write(&r, &[("a", "3"), ("d/new", "n"), ("ignored", "i")]);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let state = || {
        let index = std::fs::read(r.join(".git/index")).unwrap();
        (
            index,
            git(&r, &["rev-parse", "HEAD"]),
            git(&r, &["stash", "list"]),
        )
    };
    let before = state();
    let (code, err, shipped) = stage(&h, &r.join("d"), &[]);
    let s = shipped.unwrap();
    assert_eq!(code, 0, "{err}");
    assert!(state() == before, "the index, HEAD or stash moved");
    assert_eq!(git(&r, &["rev-parse", &format!("{}^", s.commit)]), head);
    assert_eq!(git(&r, &["show", &format!("{}:a", s.commit)]), "3");
    assert_eq!(files(&r, &s.commit), ".gitignore\na\nd/new");
}

/// Each secret-looking name, at the top and deeper, in any case, and an ignored one stay here, and a
/// name that only looks alike travels; a tree with an `.env*` file is not sent at all. Mutations:
/// drop the excludes; mind the case of an untracked name.
#[test]
fn secret_names_left_out_and_named() {
    let h = home("secrets");
    let r = h.repo();
    let alike = [("env.txt", ""), ("a/monkey.js", ""), ("a/key.pem.txt", "")];
    write(&r, &alike);
    write(&r, &[(".gitignore", "ignored.key\n"), ("ignored.key", "")]);
    let named: Vec<_> = SECRETS.split_whitespace().collect();
    write(
        &r,
        &named
            .iter()
            .map(|&name| (name, "secret"))
            .collect::<Vec<_>>(),
    );
    let (code, err, shipped) = stage(&h, &r, &[]);
    assert_eq!(code, 0, "{err}");
    let tree = files(&r, &shipped.unwrap().commit);
    assert_eq!(tree, ".gitignore\na/key.pem.txt\na/monkey.js\nenv.txt");
    write(&r, &[("a/.envs/prod/db", "secret")]);
    std::fs::remove_file(h.shim.join("stdin")).unwrap();
    assert_eq!(stage(&h, &r, &[]).0, 70);
}

/// Names of over 1 MiB in all are left out as a few are, and the run is still sent. Mutation: bound
/// the listing at 1 MiB, and no snapshot is made.
#[test]
fn a_great_many_secret_names_are_left_out() {
    let h = home("many-secrets");
    let r = h.repo();
    let deep = ["d".repeat(200), "e".repeat(200), "f".repeat(200)].join("/");
    let names: Vec<_> = (0..1400).map(|i| format!("{deep}/id_{i:0>200}")).collect();
    write(&r, &[("plain", "")]);
    write(&r, &names.iter().map(|n| (&**n, "")).collect::<Vec<_>>());
    assert!(names.concat().len() > 1 << 20);
    let (code, err, shipped) = stage(&h, &r, &[]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(files(&r, &shipped.unwrap().commit), "plain");
}

/// The wider names keep back only what is untracked: an edit of a tracked `ID_Table.java` travels,
/// and so does all of `id_map/`, a new file too; that of a tracked `id_a` stays, as spelt in the
/// list. Mutations: `icase` in the `add`'s own excludes, or none of them; the names' patterns for
/// directories.
#[test]
fn source_with_a_secret_looking_name_travels() {
    let h = home("alike-source");
    let r = h.repo();
    write(
        &r,
        &[("ID_Table.java", "1"), ("id_map/a", "1"), ("id_a", "1")],
    );
    commit(&r);
    write(&r, &[("id_a", "2")]);
    let now = [("ID_Table.java", "2"), ("id_map/a", "2"), ("id_map/b", "2")];
    write(&r, &now);
    let (code, err, shipped) = stage(&h, &r, &[]);
    assert_eq!(code, 0, "{err}");
    let commit = shipped.unwrap().commit;
    for (name, body) in now {
        assert_eq!(git(&r, &["show", &format!("{commit}:{name}")]), body);
    }
    assert_eq!(git(&r, &["show", &format!("{commit}:id_a")]), "1");
}

/// Two linked worktrees of one repository offer one repository id, and one `prepare` key while
/// the key's file is the same in both; it changes with the file. Mutation: take the repository's
/// name from the work tree's top instead of the common git directory.
#[test]
fn linked_worktrees_share_repo_id() {
    let needs =
        "[needs.\"t\"]\nwhere = \"anywhere\"\nprepare = \"true\"\nprepare_key = [\"k.lock\"]\n";
    let h = Home::new("worktrees", ALPHA, needs, true);
    let (r, wt) = (h.repo(), h.s.0.join("wt"));
    write(&r, &[("k.lock", "1")]);
    commit(&r);
    git(&r, &["worktree", "add", "-q", wt.to_str().unwrap()]);
    let offered = |n: usize, dir: &Path| {
        let _run = h.wait_in(dir, "t", &[]);
        until("the offer", || !h.record("alpha", n, "req").is_empty());
        serde_json::from_str::<Value>(&h.record("alpha", n, "req")).unwrap()
    };
    let (main, linked) = (offered(0, &r), offered(1, &wt));
    assert_eq!(main["repo"], linked["repo"]);
    assert_eq!(main["key"].as_str().unwrap().len(), 40, "{main}");
    assert_eq!(main["key"], linked["key"]);
    write(&wt, &[("k.lock", "2")]);
    assert_ne!(offered(2, &wt)["key"], main["key"]);
}

/// The `prepare` key changes with a variable that travels, which `prepare` may read. Mutation: make
/// it of the files alone, and what was made with the old value stays.
#[test]
fn prepare_key_knows_the_variables() {
    let needs = "[needs.\"t\"]\nwhere = \"anywhere\"\nprepare = \"true\"\nenv = [\"NAMED\"]\n";
    let mut h = Home::new("key-env", ALPHA, needs, true);
    let mut keys = Vec::new();
    for (n, value) in ["one", "one", "two"].into_iter().enumerate() {
        h.env = vec![("NAMED", value)];
        let _run = h.wait("t", &[]);
        until("the offer", || !h.record("alpha", n, "req").is_empty());
        let request: Value = serde_json::from_str(&h.record("alpha", n, "req")).unwrap();
        keys.push(request["key"].clone());
    }
    assert!(
        keys[0].is_string() && keys[0] == keys[1] && keys[1] != keys[2],
        "{keys:?}"
    );
}

/// A shallow clone, an unborn `HEAD` and submodules are not sent: 70, and no ssh.
#[test]
fn not_sendable_trees() {
    let h = home("unsendable");
    let r = h.repo();
    let url = format!("file://{}", r.display());
    git(&h.s.0, &["clone", "-q", "--depth", "1", &url, "shallow"]);
    git(&h.s.0, &["init", "-q", "unborn"]);
    write(&r, &[(".gitmodules", "")]);
    for dir in ["shallow", "unborn", "repo"] {
        let (code, err, shipped) = stage(&h, &h.s.0.join(dir), &[]);
        assert_eq!((code, err.as_str()), (70, ""), "{dir}");
        assert!(shipped.is_none(), "{dir}");
    }
}

/// A git directory that a repository carries among its files is not taken for the run's own: it is
/// not sent, and the filter its configuration names does not run. A linked worktree of a bare
/// repository and a submodule are sent. Mutation: drop `safe.bareRepository`.
#[test]
fn carried_git_directory_is_not_used() {
    let h = home("carried");
    let (r, dir) = (h.repo(), h.s.0.clone());
    let (carried, ran) = (r.join("tools"), h.marker("ran").0);
    git(&r, &["clone", "-q", "--bare", ".", "tools"]);
    write(
        &carried,
        &[("w/.gitattributes", "* filter=x\n"), ("w/f", "")],
    );
    git(&carried, &["config", "core.bare", "false"]);
    git(&carried, &["config", "core.worktree", "w"]);
    git(
        &carried,
        &["config", "filter.x.clean", &format!("touch '{ran}'; cat")],
    );
    let (code, err, shipped) = stage(&h, &carried.join("w"), &[]);
    assert!(!Path::new(&ran).exists(), "the filter ran");
    assert_eq!((code, err.as_str(), shipped.is_none()), (70, "", true));

    git(&dir, &["clone", "-q", "--bare", "repo", "bare.git"]);
    git(
        &dir.join("bare.git"),
        &["worktree", "add", "-q", "../linked"],
    );
    let file = ["-c", "protocol.file.allow=always"];
    git(&dir, &["init", "-q", "super"]);
    let add = ["submodule", "--quiet", "add", "../bare.git", "sub"];
    git(&dir.join("super"), &[&file[..], &add].concat());
    for sent in ["linked", "super/sub"] {
        let (code, err, shipped) = stage(&h, &dir.join(sent), &[]);
        assert_eq!(
            (code, err.as_str(), shipped.is_some()),
            (0, "", true),
            "{sent}"
        );
    }
}

/// Against a base the peer has, the pack is much smaller than a whole one and indexes into a
/// store that holds the base; a base this repository lacks is left out. Mutation: make the
/// snapshot without `-p HEAD`.
#[test]
fn thin_pack_against_base() {
    let h = home("thin");
    let r = h.repo();
    let spread = |i: u64| format!("{:x}\n", i.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let big: String = (0..8192).map(spread).collect();
    write(&r, &[("big", &big), ("a", "1")]);
    let base = commit(&r);
    git(&h.s.0, &["clone", "-q", "--bare", "repo", "peer.git"]);
    write(&r, &[("a", "2")]);
    let unknown = "0".repeat(40);
    let thin = stage(&h, &r, &[&base, &unknown]).2.unwrap();
    let whole = stage(&h, &r, &[]).2.unwrap();
    let (n, whole) = (thin.pack.len(), whole.pack.len());
    assert!(n * 4 < whole, "{n} of {whole}");
    std::fs::write(h.s.0.join("thin.pack"), &thin.pack).unwrap();
    let index = "git --git-dir=peer.git index-pack --stdin --fix-thin <thin.pack >/dev/null";
    let mut indexed = std::process::Command::new("/bin/sh");
    indexed.args(["-c", index]).current_dir(&h.s.0);
    assert!(indexed.status().unwrap().success());
    git(
        &h.s.0.join("peer.git"),
        &["cat-file", "-e", &format!("{}:a", thin.commit)],
    );
}
