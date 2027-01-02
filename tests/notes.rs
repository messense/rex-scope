use rex_scope::{model::ReviewState, vcs};
use serde_json::{Value, json};
use std::fs;
use std::process::Command;

#[test]
fn outline_and_atomic_notes_follow_review_anchors_without_creating_threads() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir(&repo).unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["commit", "--allow-empty", "-m", "initial"],
    ] {
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.org",
                    "-c",
                    "commit.gpgsign=false"
                ])
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    let file = repo.join("lib.rs");
    fs::write(
        &file,
        "fn hello() {\n    println!(\"private payload\");\n}\n",
    )
    .unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rex-scope"))
            .current_dir(&repo)
            .env("XDG_STATE_HOME", tmp.path().join("state"))
            .args(args)
            .output()
            .unwrap()
    };
    let ok = |args: &[&str]| {
        let out = run(args);
        assert!(
            out.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };
    let created: Value = serde_json::from_slice(&ok(&["review", "create", "--json"])).unwrap();
    let id = created["id"].as_str().unwrap();
    let outline: Value =
        serde_json::from_slice(&ok(&["review", "outline", "--review", id, "--json"])).unwrap();
    assert!(!outline.to_string().contains("private payload"));
    let entry = &outline["files"][0];
    assert_eq!(entry["file"], "lib.rs");
    assert_eq!(entry["hunks"][0]["hunk"], 1);
    let symbol = entry["symbols"][0]["id"].as_str().unwrap();
    ok(&[
        "agent",
        "note",
        "add",
        "--review",
        id,
        "--file",
        "lib.rs",
        "--symbol",
        symbol,
        "--kind",
        "risk",
        "-m",
        "Check imports",
    ]);
    let batch = tmp.path().join("notes.json");
    let import = ["agent", "note", "import", "--review", id, batch.to_str().unwrap()];
    let list = || -> Value {
        serde_json::from_slice(&ok(&["agent", "note", "list", "--review", id, "--json"])).unwrap()
    };
    let line = json!({"file":"lib.rs","line":2,"message":"One output line"});
    fs::write(
        &batch,
        json!([line,{"file":"lib.rs","hunk":0,"message":"Bad index"}]).to_string(),
    )
    .unwrap();
    assert!(!run(&import).status.success());
    assert_eq!(list().as_array().unwrap().len(), 1);
    fs::write(
        &batch,
        json!([line,
            {"file":"lib.rs","hunk":1,"message":"Adds hello","kind":"trade-off"},
            {"file":"lib.rs","message":"Tests passed","kind":"verification"}
        ])
        .to_string(),
    )
    .unwrap();
    ok(&import);
    ok(&import);
    ok(&["agent", "note", "dismiss", "--review", id, "N2"]);
    let notes = list();
    assert_eq!(notes.as_array().unwrap().len(), 4);
    assert_eq!(notes[1]["dismissed"], true);
    assert_eq!(notes[1]["anchor"]["symbol_path"], symbol);
    assert_eq!(
        notes[1]["anchor"]["snippet"],
        "    println!(\"private payload\");"
    );
    let walk = tmp.path().join("walk.json");
    fs::write(
        &walk,
        json!([{"file":"lib.rs","symbol":symbol,"group":"Entry points","note":"Read the greeting"}])
            .to_string(),
    )
    .unwrap();
    let brief = [
        "agent",
        "brief",
        "--review",
        id,
        "--summary",
        "Greeting",
        "--walkthrough",
        walk.to_str().unwrap(),
    ];
    ok(&brief);
    fs::write(&walk, r#"[{"file":"../other.rs","note":"Invalid"}]"#).unwrap();
    assert!(!run(&brief).status.success());
    let state: ReviewState =
        serde_json::from_slice(&ok(&["review", "show", id, "--json"])).unwrap();
    let steps = &state.brief.as_ref().unwrap().steps;
    assert_eq!(steps[0].group.as_deref(), Some("Entry points"));
    assert_eq!(steps[0].symbol.as_deref(), Some(symbol));
    assert!(state.threads.is_empty() && state.reviewed_hashes.is_empty());
    let context = vcs::detect_repo(&repo).unwrap();
    let diffs = || vcs::load_diffs(&context, state.scope, None, None).unwrap();
    let original = diffs();
    assert!(state.agent_notes.iter().all(|n| !n.is_stale(&original[0])));
    fs::write(file, "fn hello() {\n    println!(\"changed\");\n}\n").unwrap();
    let changed = diffs();
    assert!(state.agent_notes.iter().all(|n| n.is_stale(&changed[0])));
}
