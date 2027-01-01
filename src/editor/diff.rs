use super::*;
use crate::model::ReviewState;
use crate::vcs::{self, RepoContext};
use tempfile::TempDir;

fn snapshot(dir: &Path, side: &str, filename: &std::ffi::OsStr, data: &[u8]) -> Result<PathBuf> {
    let parent = dir.join(side);
    fs::create_dir(&parent)?;
    let path = parent.join(filename);
    fs::write(&path, data)?;
    let mut permissions = path.metadata()?.permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&path, permissions)?;
    Ok(path)
}

pub(crate) fn prepare(
    repo: &RepoContext,
    state: &ReviewState,
    file: &FileDiff,
    command: &str,
) -> Result<(EditorLaunchRequest, TempDir)> {
    if file.binary {
        bail!("External diff requires a text file");
    }
    let parsed = parse_editor_command(command)?;
    let mut args = parsed.args.clone();
    let base = editor_basename(&parsed.program);
    match base.as_str() {
        "code" | "code-insiders" | "codium" | "cursor" | "windsurf" | "zed" => {
            if !args.iter().any(|arg| arg == "--diff" || arg == "-d") {
                args.push("--diff".into());
            }
        }
        "nvim" | "vim" | "gvim" => args.push("-d".into()),
        "idea" | "pycharm" | "rustrover" | "goland" | "webstorm" | "clion" => {
            args.push("diff".into())
        }
        _ => {}
    }
    let filename = Path::new(&file.path)
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("Missing file name"))?;
    let (before, after) = vcs::diff_sources(repo, state, file)?;
    let dir = tempfile::tempdir()?;
    let left = snapshot(dir.path(), "before", filename, &before)?;
    let right = if let Some(data) = after {
        snapshot(dir.path(), "after", filename, &data)?
    } else {
        let path = repo.root.join(&file.path).canonicalize()?;
        if !path.starts_with(repo.root.canonicalize()?) || !path.is_file() {
            bail!("Expected a regular file inside this checkout");
        }
        path
    };
    args.extend([
        left.to_string_lossy().into_owned(),
        right.to_string_lossy().into_owned(),
    ]);
    let launch_mode = classify_launch_mode(&parsed);
    let request = EditorLaunchRequest {
        program: parsed.program,
        args,
        cwd: repo.root.clone(),
        display_path: file.path.clone(),
        abs_path: right,
        line: None,
        launch_mode,
        historical_scope_note: None,
    };
    Ok((request, dir))
}
