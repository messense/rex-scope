//! Compares the real screens with the mockup in `design/tui`, cell by cell.
//!
//! Every theme color is replaced by a distinct one, so a screen can be written down as three
//! grids: the text, and which color role draws the ink and the fill of each cell.

use super::*;
use crate::model::{
    AnchorKind, BriefAnnotation, BriefStep, DiffHunk, DiffLine, DiffScope, FileImportance,
    FileStatus, ReviewId, ReviewState, RexLink, ThreadAnchor, ThreadId, ThreadReply, VcsKind,
};
use crate::store::Store;
use crate::tui::{LaunchOptions, unix_now};
use crate::vcs::RepoContext;
use crossterm::event::{KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::Value;
use std::fs;
use tempfile::TempDir;

const SIZES: [(&str, u16, u16); 2] = [("wide", 118, 35), ("narrow", 58, 47)];
const SCREENS: [&str; 6] = ["review", "symbols", "compose", "send", "finish", "help"];

fn role_theme() -> (Theme, Vec<(Color, char)>) {
    let mut t = Theme::ansi_fallback();
    let mut roles = Vec::new();
    let mut role = |slot: &mut Color, name| {
        *slot = Color::Indexed(100 + roles.len() as u8);
        roles.push((*slot, name));
    };
    role(&mut t.text, 't');
    role(&mut t.text_dim, 'd');
    role(&mut t.text_muted, 'm');
    role(&mut t.selected_fg, 't');
    role(&mut t.border_active, 'f');
    role(&mut t.border_inactive, 'r');
    role(&mut t.accent, 'a');
    role(&mut t.you_fg, 'y');
    role(&mut t.changed_fg, 'w');
    role(&mut t.added_fg, 'g');
    role(&mut t.deleted_fg, 'x');
    role(&mut t.button_fg, 'b');
    role(&mut t.surface_bg, 'c');
    role(&mut t.selected_bg, 's');
    role(&mut t.selected_unfocused_bg, 'u');
    role(&mut t.accent_soft_bg, 'n');
    role(&mut t.added_bg, '+');
    role(&mut t.added_word_bg, 'p');
    role(&mut t.deleted_bg, '-');
    role(&mut t.deleted_word_bg, 'q');
    (t, roles)
}

fn hunks(open: &Value) -> Vec<DiffHunk> {
    let hunk = |hunk: &Value| {
        let header = hunk["header"].as_str().unwrap();
        let mut numbers = header
            .split(['-', '+', ',', ' ', '@'])
            .filter_map(|n| n.parse::<u32>().ok());
        let mut next = || numbers.next().unwrap();
        let (old_start, old_count, new_start, new_count) = (next(), next(), next(), next());
        let (mut old, mut new) = (old_start, new_start);
        let lines = hunk["lines"].as_array().unwrap().iter().map(|line| {
            // A changed line also names the words that changed, which only the mockup needs.
            let (sign, text) =
                line.as_str().or_else(|| line[0].as_str()).unwrap().split_at(1);
            let kind = match sign {
                "+" => DiffLineKind::Add,
                "-" => DiffLineKind::Delete,
                _ => DiffLineKind::Context,
            };
            let old_line = (kind != DiffLineKind::Add).then_some(old);
            let new_line = (kind != DiffLineKind::Delete).then_some(new);
            old += u32::from(old_line.is_some());
            new += u32::from(new_line.is_some());
            DiffLine { kind, old_line, new_line, text: text.into() }
        });
        DiffHunk {
            header: header.into(),
            old_start,
            old_count,
            new_start,
            new_count,
            hash: header.into(),
            lines: lines.collect(),
        }
    };
    open["hunks"].as_array().unwrap().iter().map(hunk).collect()
}

fn symbol(name: &str, change: SymbolChange) -> SymbolNode {
    SymbolNode {
        id: name.into(),
        kind: "fn".into(),
        name: name.into(),
        signature: format!("fn {name}()"),
        start_line: 700,
        end_line: 700,
        depth: 0,
        change,
        added: 1,
        deleted: 0,
        span_hash: name.into(),
        declaration_changed: false,
        is_test: false,
        body_range: None,
    }
}

fn files(scenario: &Value) -> Vec<FileDiff> {
    let count = |v: &Value, key: &str| v[key].as_u64().unwrap() as usize;
    let mut files: Vec<FileDiff> = scenario["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| FileDiff {
            path: f["path"].as_str().unwrap().into(),
            old_path: None,
            status: FileStatus::Modified,
            importance: FileImportance::Core,
            muted: f["muted"].as_bool().unwrap_or(false),
            binary: false,
            added: count(f, "added"),
            deleted: count(f, "deleted"),
            file_sha: "sha".into(),
            hunks: Vec::new(),
            symbols: (0..f["changes"].as_u64().unwrap_or(0))
                .map(|i| symbol(&format!("item{i}"), SymbolChange::Changed))
                .collect(),
        })
        .collect();
    let populate = |file: &mut FileDiff, open: &Value| {
        file.hunks = hunks(open);
        file.symbols.clear();
        for s in open["symbols"].as_array().unwrap() {
            file.symbols.push(SymbolNode {
                kind: s["kind"].as_str().unwrap().into(),
                signature: s["signature"].as_str().unwrap().into(),
                start_line: count(s, "start_line") as u32,
                end_line: count(s, "end_line") as u32,
                depth: s["depth"].as_u64().unwrap_or(0) as usize,
                added: count(s, "added"),
                deleted: count(s, "deleted"),
                ..symbol(s["name"].as_str().unwrap(), SymbolChange::Changed)
            });
        }
        file.symbols.extend(
            (0..count(open, "unchanged_symbols"))
                .map(|i| symbol(&format!("same{i}"), SymbolChange::Unchanged)),
        );
    };
    populate(&mut files[0], &scenario["open"]);
    let symbols_open = &scenario["symbols_open"];
    let sym_file_idx = count(symbols_open, "file_index");
    populate(&mut files[sym_file_idx], symbols_open);
    files
}

fn scenario_app(screen: &str, width: u16) -> (TempDir, App) {
    let scenario: Value =
        serde_json::from_str(include_str!("../../../design/tui/scenario.json")).unwrap();
    let tmp = TempDir::new().unwrap();
    let diffs = files(&scenario);

    // Only the lines of the hunks matter, and how many lines are around them.
    fs::create_dir_all(tmp.path().join("src/tui")).unwrap();
    let write_source = |file: &FileDiff, open: &Value| {
        let mut source = vec![String::new(); open["line_count"].as_u64().unwrap() as usize];
        for line in file.hunks.iter().flat_map(|h| &h.lines) {
            if let Some(n) = line.new_line {
                source[n as usize - 1] = line.text.clone();
            }
        }
        fs::write(tmp.path().join(&file.path), source.join("\n") + "\n").unwrap();
    };
    write_source(&diffs[0], &scenario["open"]);
    let symbols_open = &scenario["symbols_open"];
    let sym_file_idx = symbols_open["file_index"].as_u64().unwrap() as usize;
    write_source(&diffs[sym_file_idx], symbols_open);

    let now = unix_now();
    let draft = matches!(screen, "send");
    let threads = scenario["threads"].as_array().unwrap().iter().enumerate().map(|(i, t)| {
        let line = t["line"].as_u64().unwrap() as u32;
        let intent: ThreadIntent = serde_json::from_value(t["intent"].clone()).unwrap();
        ReviewThread {
            review_note: None,
            id: ThreadId::from_index(i as u32 + 1),
            anchor: ThreadAnchor {
                kind: AnchorKind::Lines,
                file: diffs[0].path.clone(),
                symbol_path: None,
                start_line: line,
                end_line: line,
                hunk_hash: String::new(),
                snippet: String::new(),
                context_before: Vec::new(),
                context_after: Vec::new(),
                file_sha: Some("sha".into()),
            },
            intent,
            status: match screen {
                "send" => ThreadStatus::Draft,
                "finish" => ThreadStatus::Resolved,
                _ => ThreadStatus::Addressed,
            },
            body: t["body"].as_str().unwrap().into(),
            suggestion: None,
            drift: None,
            auto_submit: false,
            visibility: crate::model::ThreadVisibility::Private,
            host_ref: None,
            round: 1,
            created_at: now,
            replies: Vec::from_iter((!draft).then(|| ThreadReply {
                author: ReplyAuthor::Agent,
                body: t["reply"].as_str().unwrap().into(),
                round: 1,
                created_at: now,
                file_sha: None,
            })),
        }
    });
    let brief = &scenario["brief"];
    let list = |key: &str| brief[key].as_array().unwrap().iter();
    let state = ReviewState {
        name: None,
        branch: None,
        status: Default::default(),
        id: ReviewId::new("rev_reference"),
        vcs: VcsKind::Git,
        repo_root: tmp.path().to_string_lossy().into_owned(),
        scope: DiffScope::Uncommitted,
        base_ref: None,
        commit_ref: None,
        pr_scope: None,
        round: scenario["round"].as_u64().unwrap() as u32,
        snapshots: Vec::new(),
        turn: None,
        rex: RexLink { agent_block_id: Some("blk-agent".into()), ..Default::default() },
        threads: if matches!(screen, "symbols" | "compose") { Vec::new() } else { threads.collect() },
        reviewed_hashes: Default::default(),
        agent_notes: Vec::new(),
        brief: Some(ReviewBrief {
            summary: brief["summary"].as_str().unwrap().into(),
            steps: list("steps").map(|s| serde_json::from_value::<BriefStep>(s.clone()).unwrap()).collect(),
            annotations: list("annotations")
                .map(|a| serde_json::from_value::<BriefAnnotation>(a.clone()).unwrap())
                .collect(),
            risks: Vec::new(),
            checks_run: list("checks_run").map(|c| c.as_str().unwrap().into()).collect(),
            updated_at: now,
        }),
        commit_proposal: None,
        created_at: now,
        updated_at: now,
    };
    let store = Store::with_root(tmp.path().join("state"));
    store.create(&state).unwrap();
    let repo = RepoContext { root: tmp.path().into(), vcs: VcsKind::Git, default_branch: None };
    let launch = LaunchOptions::default();
    let mut app = App::new(repo, store, state, diffs, None, width, &launch);
    app.rex = Some(crate::rex::RexClient { rex_bin: "rex".into(), current_block: None });
    app.linked_agent_label = scenario["agent"].as_str().map(Into::into);
    app.theme = role_theme().0;
    app.guidance.step = Some(0);
    for (idx, f) in scenario["files"].as_array().unwrap().iter().enumerate() {
        if screen == "finish" || f["reviewed"].as_bool() == Some(true) {
            app.set_file_reviewed_state(idx, true);
        }
    }
    (tmp, app)
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

/// Reaches each screen the way a person does.
fn open(app: &mut App, screen: &str) {
    if screen == "symbols" {
        press(app, KeyCode::Char('1'));
        press(app, KeyCode::Char(']'));
        press(app, KeyCode::Char('j'));
        app.guidance.step = Some(1);
        app.status_message = None;
        app.history = Default::default();
        return;
    }
    press(app, KeyCode::Char('3'));
    for key in ":198".chars() {
        press(app, KeyCode::Char(key));
    }
    press(app, KeyCode::Enter);
    app.status_message = None;
    app.history = Default::default();
    match screen {
        "compose" => {
            press(app, KeyCode::Char('Q'));
            app.handle_paste("Does this steal Left from folding?".into());
        }
        "send" => press(app, KeyCode::Char('p')),
        "help" => press(app, KeyCode::Char('?')),
        "finish" => app.overlay = Overlay::Finish,
        _ => {}
    }
}

/// The screen in the format `design/tui/mockup.py` writes.
fn dump(app: &App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| draw(frame, app)).unwrap();
    let buffer = terminal.backend().buffer();
    let roles = role_theme().1;
    let role = |color: Color| match roles.iter().find(|(c, _)| *c == color) {
        Some((_, name)) => *name,
        None if color == Color::Reset => '.',
        None => 't',
    };
    let popup = app.hit_map.borrow().overlay_modal_area.is_some() && app.composer.is_none();
    let mut code: Vec<Rect> = app.hit_map.borrow().code_rows.iter().map(|r| r.area).collect();
    if let Some(field) = app.hit_map.borrow().overlay_modal_area.filter(|_| !popup) {
        // The composer moves the rows below it down.
        for row in code.iter_mut().filter(|r| r.y >= field.y) {
            row.y += field.height;
        }
    }
    let (mut text, mut ink, mut fill) = (String::new(), String::new(), String::new());
    for y in 0..height {
        let mut x = 0;
        while x < width {
            let cell = &buffer[(x, y)];
            let size = cell.symbol().width().max(1) as u16;
            text.push_str(cell.symbol());
            let blank = cell.symbol().trim().is_empty();
            // Syntax colors are the highlighter's business, not the mockup's.
            let in_code = !popup
                && code.iter().any(|r| (r.x..r.right()).contains(&x) && (r.y..r.bottom()).contains(&y));
            let mut name = match cell.fg {
                _ if blank => ' ',
                _ if in_code => '~',
                fg => role(fg),
            };
            if cell.modifier.contains(Modifier::BOLD) && !in_code {
                name = name.to_ascii_uppercase();
            }
            for _ in 0..size {
                ink.push(name);
                fill.push(role(cell.bg));
            }
            x += size;
        }
        for grid in [&mut text, &mut ink, &mut fill] {
            let end = grid.trim_end_matches(' ').len();
            grid.truncate(end);
            grid.push('\n');
        }
    }
    format!("# text\n{text}# ink\n{ink}# fill\n{fill}")
}

#[test]
fn screens_match_the_mockup() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = root.join("target/tui-reference");
    fs::create_dir_all(&out).unwrap();
    let mut wrong = Vec::new();
    for screen in SCREENS {
        for (size, width, height) in SIZES {
            let (_tmp, mut app) = scenario_app(screen, width);
            open(&mut app, screen);
            let actual = dump(&app, width, height);
            let name = format!("{screen}-{size}.txt");
            fs::write(out.join(&name), &actual).unwrap();
            let expected =
                fs::read_to_string(root.join("design/tui/reference").join(&name)).unwrap_or_default();
            if actual != expected {
                let row = actual.lines().zip(expected.lines()).position(|(a, b)| a != b);
                wrong.push(format!("{name}, first at line {}", row.unwrap_or(0) + 1));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "These screens differ from design/tui/reference:\n  {}\n\
         Run `python3 design/tui/mockup.py --diff` to see where.",
        wrong.join("\n  ")
    );
}
