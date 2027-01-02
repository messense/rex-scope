use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn init(repo: &Path) {
    fs::create_dir_all(repo).unwrap();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["commit", "--allow-empty", "-m", "initial"]);
}

fn run(repo: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rex-scope"))
        .current_dir(repo)
        .env("XDG_STATE_HOME", repo.parent().unwrap().join("state"))
        .args(args)
        .output()
        .unwrap()
}

fn ok(repo: &Path, args: &[&str]) -> Vec<u8> {
    let out = run(repo, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn json(repo: &Path, args: &[&str]) -> Value {
    serde_json::from_slice(&ok(repo, args)).unwrap()
}

#[test]
fn lifecycle_and_lookup_are_independent_of_progress() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let r = repo.as_path();
    init(r);
    for args in [
        &["status", "--json"][..],
        &["agent", "list"],
        &["agent", "status"],
    ] {
        assert!(!run(r, args).status.success());
    }
    assert_eq!(
        json(r, &["review", "list", "--json"]),
        serde_json::json!([])
    );
    assert!(!tmp.path().join("state").exists());

    let first = json(r, &["review", "create", "--name", "First", "--json"]);
    let id = first["id"].as_str().unwrap();
    assert_eq!(first["branch"], "main");
    assert_eq!(first["status"], "active");
    let second = json(r, &["review", "create", "--json"]);
    let other = second["id"].as_str().unwrap();
    assert_ne!(id, other);
    assert_eq!(json(r, &["status", "--json"])["review_id"], other);
    ok(r, &["review", "edit", id, "--name", "Renamed"]);
    assert_eq!(
        json(r, &["review", "show", id, "--json"])["name"],
        "Renamed"
    );
    ok(r, &["review", "complete", id]);
    assert_eq!(
        json(r, &["status", "--review", id, "--json"])["status"],
        "completed"
    );
    assert_eq!(json(r, &["status", "--json"])["review_id"], other);
    ok(r, &["review", "archive", other]);
    assert!(!run(r, &["status"]).status.success());
    assert_eq!(
        json(r, &["review", "list", "--json"])
            .as_array()
            .unwrap()
            .len(),
        2
    );
    ok(r, &["review", "reopen", id]);
    let status = json(r, &["status", "--json"]);
    assert_eq!(status["review_id"], id);
    assert_eq!(status["name"], "Renamed");
    ok(r, &["review", "delete", id]);
    assert!(!run(r, &["review", "show", id]).status.success());
    assert_eq!(
        json(r, &["review", "list", "--json"])[0]["status"],
        "archived"
    );
}

#[test]
fn reviews_are_selected_by_checkout_and_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("b");
    init(&a);
    init(&b);
    let main = json(&a, &["review", "create", "--json"]);
    git(&a, &["checkout", "-b", "feature"]);
    assert!(!run(&a, &["status"]).status.success());
    let feature = json(
        &a,
        &[
            "review", "create", "--scope", "commit", "--commit", "HEAD", "--json",
        ],
    );
    assert_eq!(feature["scope"], "commit");
    assert!(feature["commit_ref"].is_string());
    git(&a, &["checkout", "main"]);
    assert_eq!(json(&a, &["status", "--json"])["review_id"], main["id"]);
    ok(&b, &["review", "create"]);
    assert_eq!(
        json(&b, &["review", "list", "--json"])
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        json(&b, &["review", "list", "--all-repos", "--json"])
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn legacy_json_without_lifecycle_fields_still_loads() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init(&repo);
    let mut old = json(&repo, &["review", "create", "--json"]);
    let dir = fs::read_dir(tmp.path().join("state/rex-scope"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let file = dir.join(format!("{}.json", old["id"].as_str().unwrap()));
    for key in ["name", "branch", "status"] {
        old.as_object_mut().unwrap().remove(key);
    }
    let bytes = serde_json::to_vec(&old).unwrap();
    fs::write(&file, &bytes).unwrap();
    let status = json(&repo, &["status", "--json"]);
    assert_eq!(status["review_id"], old["id"]);
    assert_eq!(status["status"], "active");
    assert_eq!(fs::read(file).unwrap(), bytes);
}

#[test]
fn invalid_arguments_leave_no_review() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init(&repo);
    for args in [
        &["view", "--no-persist", "--review", "rev_12345678"][..],
        &["view", "--no-persist", "--agent-block", "agent"],
        &["review", "create", "--scope", "branch", "--commit", "HEAD"],
        &["review", "create", "--commit=--help"],
        &["review", "create", "--commit", "missing-revision"],
    ] {
        assert!(!run(&repo, args).status.success(), "{args:?}");
    }
    assert_eq!(
        json(&repo, &["review", "list", "--json"]),
        serde_json::json!([])
    );
}

#[test]
fn git_range_pins_both_endpoints_and_omits_later_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init(&repo);
    for name in ["first.rs", "second.rs"] {
        fs::write(repo.join(name), "fn changed() {}\n").unwrap();
        git(&repo, &["add", name]);
        git(&repo, &["commit", "-m", name]);
    }
    for invalid in [
        "HEAD..",
        "..HEAD",
        "HEAD...HEAD",
        "HEAD..--help",
        "missing..HEAD",
    ] {
        assert!(
            !run(&repo, &["review", "create", "--commit", invalid])
                .status
                .success()
        );
    }
    let review = json(
        &repo,
        &["review", "create", "--commit", "HEAD~2..HEAD", "--json"],
    );
    let range = review["commit_ref"].as_str().unwrap();
    let (a, b) = range.split_once("..").unwrap();
    for sha in [a, b] {
        assert!(matches!(sha.len(), 40 | 64) && sha.bytes().all(|ch| ch.is_ascii_hexdigit()));
    }
    assert_ne!(a, b);
    fs::write(repo.join("third.rs"), "fn later() {}\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "later"]);
    fs::write(repo.join("fourth.rs"), "fn dirty() {}\n").unwrap();
    let status = json(
        &repo,
        &[
            "status",
            "--review",
            review["id"].as_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(status["files_changed"], 2);
}

#[test]
fn last_turn_starts_when_the_agent_does() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init(&repo);
    ok(&repo, &["review", "create", "--scope", "last-turn"]);
    let changed = |names: &[&str]| {
        let items = json(&repo, &["internal", "pick", "--json"]);
        let found: Vec<_> = items["items"].as_array().unwrap().iter()
            .filter(|item| item["kind"] == "file" && item["detail"] != "[repo]")
            .map(|item| item["file"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(found, names);
    };

    ok(&repo, &["agent", "turn"]);
    fs::write(repo.join("one.rs"), "fn one() {}\n").unwrap();
    changed(&["one.rs"]);
    ok(&repo, &["agent", "turn"]);
    fs::write(repo.join("two.rs"), "fn two() {}\n").unwrap();
    changed(&["two.rs"]);
}

#[cfg(unix)]
#[test]
fn cli_exits_zero_without_panicking_on_broken_pipe() {
    use std::io::Read;
    use std::process::Stdio;

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init(&repo);
    for idx in 0..40 {
        fs::write(
            repo.join(format!("file_{idx:02}.rs")),
            format!("pub fn func_{idx}() -> usize {{ {idx} }}\n"),
        )
        .unwrap();
    }
    let created = json(&repo, &["review", "create", "--json"]);
    let id = created["id"].as_str().unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_rex-scope"))
        .current_dir(&repo)
        .env("XDG_STATE_HOME", tmp.path().join("state"))
        .args(["review", "outline", "--review", id, "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdout = child.stdout.take().unwrap();
    let mut prefix = [0u8; 8];
    stdout.read_exact(&mut prefix).unwrap();
    drop(stdout);

    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "expected exit 0 on BrokenPipe, got {status}, stderr: {stderr}");
    assert!(stderr.is_empty(), "expected empty stderr on BrokenPipe, got: {stderr}");
}
