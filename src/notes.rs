use crate::{load_review_context, write_stdout_line};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};
use rex_scope::model::{
    AgentNote, AnchorKind, FileDiff, NoteEvidence, NoteKind, ReviewState, SymbolChange,
    ThreadAnchor,
};
use rex_scope::{store::Store, vcs};
use serde::Deserialize;
use serde_json::json;
use std::{fs::File, io, path::PathBuf};

#[derive(Debug, Subcommand)]
pub enum NoteCommand {
    /// Annotate a file, symbol, hunk or line range
    Add {
        #[arg(long)]
        review: String,
        #[command(flatten)]
        note: NoteInput,
    },
    /// Publish an array of notes as one transaction (reads stdin by default)
    Import {
        #[arg(long)]
        review: String,
        /// JSON array of {file,message,kind?,line?,end_line?,symbol?,hunk?}
        file: Option<PathBuf>,
    },
    /// List notes, including dismissed notes
    List {
        #[arg(long)]
        review: String,
        #[arg(long)]
        json: bool,
    },
    /// Hide a note without changing review progress or thread status
    Dismiss {
        #[arg(long)]
        review: String,
        /// Note ID, e.g. N1
        id: String,
    },
}

#[derive(Debug, Args, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteInput {
    /// Repository-relative path in the review outline
    #[arg(long)]
    file: String,
    /// First line in a single diff hunk (old line for a deletion-only hunk)
    #[arg(long, conflicts_with_all = ["hunk", "symbol"])]
    line: Option<u32>,
    /// Inclusive last line in the same hunk
    #[arg(long, requires = "line")]
    end_line: Option<u32>,
    /// Changed symbol ID from the review outline
    #[arg(long, conflicts_with = "hunk")]
    symbol: Option<String>,
    /// One-based hunk number in this file
    #[arg(long)]
    hunk: Option<usize>,
    #[arg(long, value_enum, default_value = "rationale")]
    #[serde(default)]
    kind: NoteKind,
    #[arg(long, value_enum)]
    #[serde(default)]
    evidence: Option<NoteEvidence>,
    #[arg(long, short)]
    message: String,
}

fn review_diffs(store: &Store, review: &str) -> Result<(ReviewState, Vec<FileDiff>)> {
    let (repo, state) = load_review_context(store, None, Some(review))?;
    let snap = state.snapshot_ref(state.scope);
    let active_ref = state.active_ref();
    let diffs = vcs::load_diffs(&repo, state.scope, active_ref.as_deref(), snap)?;
    Ok((state, diffs))
}

pub fn outline(store: &Store, review: &str, json: bool) -> Result<()> {
    let (state, diffs) = review_diffs(store, review)?;
    let guardrails = rex_scope::guardrails::scan_guardrails(&diffs);
    let mut files = Vec::new();
    for file in &diffs {
        let symbols = file
            .symbols
            .iter()
            .filter(|s| s.change != SymbolChange::Unchanged);
        let hunks = file.hunks.iter().enumerate();
        if json {
            files.push(json!({
                "file": file.path,
                "status": file.status,
                "muted": file.muted,
                "binary": file.binary,
                "added": file.added,
                "deleted": file.deleted,
                "symbols": symbols.map(|s| json!({
                    "id": s.id, "kind": s.kind, "start_line": s.start_line,
                    "end_line": s.end_line, "change": s.change,
                    "declaration_changed": s.declaration_changed,
                })).collect::<Vec<_>>(),
                "hunks": hunks.map(|(i, h)| json!({
                    "id": rex_scope::propose::hunk_id(&file.path, i + 1),
                    "hunk": i + 1, "old_start": h.old_start, "old_count": h.old_count,
                    "new_start": h.new_start, "new_count": h.new_count,
                })).collect::<Vec<_>>(),
            }));
        } else {
            write_stdout_line(&format!(
                "{} {} (+{} -{})",
                file.status.code(),
                file.path,
                file.added,
                file.deleted
            ))?;
            for sym in symbols {
                write_stdout_line(&format!(
                    "  {}  L{}–{}{}",
                    sym.id,
                    sym.start_line,
                    sym.end_line,
                    if sym.is_removed() {
                        " (removed)"
                    } else if sym.declaration_changed {
                        " (signature)"
                    } else {
                        ""
                    }
                ))?;
            }
            for (i, h) in hunks {
                write_stdout_line(&format!(
                    "  #{}  -{},{} +{},{}",
                    i + 1,
                    h.old_start,
                    h.old_count,
                    h.new_start,
                    h.new_count
                ))?;
            }
        }
    }
    if json {
        write_stdout_line(&format!(
            "{}",
            json!({
                "review_id": review, "scope": state.scope, "reference": state.active_ref(),
                "round": state.round, "files": files, "guardrails": guardrails
            })
        ))?;
    }
    Ok(())
}

impl NoteInput {
    fn anchor(&self, diffs: &[FileDiff]) -> Result<ThreadAnchor> {
        ensure!(!self.message.trim().is_empty(), "note message is empty");
        ensure!(
            self.end_line.is_none() || self.line.is_some(),
            "end_line requires line"
        );
        let file = diffs
            .iter()
            .find(|file| file.path == self.file)
            .with_context(|| format!("{} is outside this review", self.file))?;
        match (self.line, &self.symbol, self.hunk) {
            (None, None, None) => Ok(ThreadAnchor::file(file)),
            (None, None, Some(n)) => {
                let hunk = n
                    .checked_sub(1)
                    .and_then(|i| file.hunks.get(i))
                    .with_context(|| format!("no hunk {n} in {}", self.file))?;
                Ok(ThreadAnchor::hunk(file, hunk))
            }
            (None, Some(id), None) => {
                let symbol = file
                    .symbols
                    .iter()
                    .find(|s| s.id == *id && s.change != SymbolChange::Unchanged)
                    .with_context(|| format!("no changed symbol {id} in {}", self.file))?;
                Ok(ThreadAnchor {
                    kind: AnchorKind::Lines,
                    symbol_path: Some(symbol.id.clone()),
                    start_line: symbol.start_line,
                    end_line: symbol.end_line,
                    hunk_hash: symbol.span_hash.clone(),
                    snippet: symbol.signature.clone(),
                    ..ThreadAnchor::file(file)
                })
            }
            (Some(start), None, None) => {
                let end = self.end_line.unwrap_or(start);
                ensure!(
                    start > 0 && start <= end,
                    "invalid line range {start}–{end}"
                );
                let hunk = file
                    .hunks
                    .iter()
                    .find(|h| {
                        let (first, count) = if h.new_count > 0 {
                            (h.new_start, h.new_count)
                        } else {
                            (h.old_start, h.old_count)
                        };
                        start >= first && end < first.saturating_add(count)
                    })
                    .with_context(|| {
                        format!(
                            "{}:{start}–{end} must be inside a single diff hunk",
                            self.file
                        )
                    })?;
                let snippet = hunk
                    .lines
                    .iter()
                    .filter_map(|l| {
                        let n = if hunk.new_count > 0 {
                            l.new_line
                        } else {
                            l.old_line
                        }?;
                        (start..=end).contains(&n).then_some(l.text.as_str())
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let symbol = file
                    .symbols
                    .iter()
                    .filter(|s| s.is_removed() == (hunk.new_count == 0))
                    .filter(|s| s.start_line <= start && end <= s.end_line)
                    .max_by_key(|s| s.depth);
                Ok(ThreadAnchor {
                    kind: AnchorKind::Lines,
                    symbol_path: symbol.map(|s| s.id.clone()),
                    start_line: start,
                    end_line: end,
                    hunk_hash: hunk.hash.clone(),
                    snippet,
                    ..ThreadAnchor::file(file)
                })
            }
            _ => bail!("choose only one of line, symbol or hunk"),
        }
    }
}

fn publish(store: &Store, review: &str, inputs: Vec<NoteInput>) -> Result<()> {
    ensure!(!inputs.is_empty(), "empty note batch");
    let (state, diffs) = review_diffs(store, review)?;
    let mut notes = Vec::new();
    for (i, input) in inputs.into_iter().enumerate() {
        let anchor = input
            .anchor(&diffs)
            .with_context(|| format!("note {}", i + 1))?;
        notes.push(AgentNote {
            id: String::new(),
            anchor,
            kind: input.kind,
            evidence: input.evidence,
            body: input.message,
            dismissed: false,
        });
    }
    let ids = store.mutate(review, |disk| {
        ensure!(
            disk.scope == state.scope
                && disk.active_ref() == state.active_ref()
                && disk.snapshot_ref(disk.scope) == state.snapshot_ref(state.scope),
            "review target changed while adding notes, refresh the outline"
        );
        let mut ids = Vec::new();
        for mut note in notes {
            if let Some(existing) = disk
                .agent_notes
                .iter()
                .find(|n| n.anchor == note.anchor && n.kind == note.kind && n.body == note.body)
            {
                ids.push(existing.id.clone());
                continue;
            }
            note.id = format!("N{}", disk.agent_notes.len() + 1);
            ids.push(note.id.clone());
            disk.agent_notes.push(note);
        }
        Ok(ids)
    })?;
    write_stdout_line(&format!("Agent notes for {review} · {}", ids.join(", ")))?;
    Ok(())
}

pub fn run(command: NoteCommand) -> Result<()> {
    let store = Store::new()?;
    match command {
        NoteCommand::Add { review, note } => publish(&store, &review, vec![note]),
        NoteCommand::Import { review, file } => {
            let notes = match file {
                Some(path) if path.as_os_str() != "-" => serde_json::from_reader(
                    File::open(&path).with_context(|| format!("reading {}", path.display()))?,
                ),
                _ => serde_json::from_reader(io::stdin().lock()),
            }
            .context("expected a JSON array of notes")?;
            publish(&store, &review, notes)
        }
        NoteCommand::List { review, json } => {
            let state = store.load_by_id(&review)?;
            if json {
                write_stdout_line(&serde_json::to_string_pretty(&state.agent_notes)?)?;
            } else {
                for note in state.agent_notes {
                    let status = if note.dismissed { " (dismissed)" } else { "" };
                    write_stdout_line(&format!(
                        "{}  {}{}  {}  {}",
                        note.id,
                        note.kind.label(),
                        status,
                        note.anchor.location(),
                        note.body
                    ))?;
                }
            }
            Ok(())
        }
        NoteCommand::Dismiss { review, id } => {
            store.mutate(&review, |state| {
                let note = state
                    .agent_notes
                    .iter_mut()
                    .find(|note| note.id == id)
                    .with_context(|| format!("unknown note {id}"))?;
                note.dismissed = true;
                Ok(())
            })?;
            write_stdout_line(&format!("Dismissed {id}."))?;
            Ok(())
        }
    }
}
