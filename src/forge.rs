use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::path::Path;
use std::process::Command;

pub trait Forge {
    fn current_pull_request(&self, root: &Path) -> Result<PullRequest>;
}

#[derive(Debug)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub author: String,
    pub state: String,
    pub source: String,
    pub target: String,
    pub body: String,
    pub checks: Vec<Check>,
    pub discussion: Vec<Comment>,
    pub warnings: Vec<String>,
}

#[derive(Debug)]
pub struct Check {
    pub name: String,
    pub status: String,
}

#[derive(Debug)]
pub struct Comment {
    pub author: String,
    pub body: String,
    pub review_state: Option<String>,
    pub location: Option<Location>,
}

#[derive(Debug, Clone)]
pub struct Location {
    pub path: String,
    pub line: Option<u32>,
    pub old_side: bool,
    pub outdated: bool,
}

pub struct GitHub<'a> {
    executable: &'a Path,
}

impl Default for GitHub<'static> {
    fn default() -> Self {
        Self {
            executable: Path::new("gh"),
        }
    }
}

impl GitHub<'_> {
    fn run(&self, root: &Path, args: &[&str]) -> Result<Vec<u8>> {
        let mut command = Command::new(self.executable);
        // Let gh resolve authenticated remotes (including SSH aliases), upstream
        // branches and forks. Never supply a hostname taken from raw git config.
        command
            .current_dir(root)
            .env_remove("GH_REPO")
            .env_remove("GH_DEBUG")
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1");
        if std::env::var_os("GH_ENTERPRISE_TOKEN").is_none()
            && std::env::var_os("GITHUB_ENTERPRISE_TOKEN").is_none()
        {
            command.env_remove("GH_HOST");
        }
        let output = command
            .args(args)
            .output()
            .context("Could not start GitHub CLI. Install gh and run gh auth login")?;
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr);
            bail!(
                "gh {} failed ({}): {}",
                args[0],
                output.status,
                error.trim()
            );
        }
        Ok(output.stdout)
    }

    fn inline_comments(&self, root: &Path, pr: &PullRequest) -> Result<Vec<Comment>> {
        // Use the authenticated PR's base repository, which can differ from origin.
        let url = pr
            .url
            .strip_prefix("https://")
            .or_else(|| pr.url.strip_prefix("http://"))
            .context("Unexpected GitHub pull request URL")?;
        let (host, path) = url.split_once('/').context("Missing GitHub repository")?;
        let repo = path
            .strip_suffix(&format!("/pull/{}", pr.number))
            .context("Unexpected GitHub pull request path")?;
        ensure!(
            !host.is_empty()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b)),
            "Invalid GitHub hostname"
        );
        let endpoint = format!("repos/{repo}/pulls/{}/comments?per_page=100", pr.number);
        let bytes = self.run(root, &["api", "--hostname", host, "--paginate", &endpoint])?;
        let mut comments = Vec::new();
        for page in serde_json::Deserializer::from_slice(&bytes).into_iter::<Vec<InlineComment>>() {
            for item in page? {
                comments.push(Comment {
                    author: login(item.user),
                    body: item.body,
                    review_state: None,
                    location: Some(Location {
                        path: item.path,
                        line: item.line.or(item.original_line),
                        old_side: item.side.as_deref() == Some("LEFT"),
                        outdated: item.line.is_none() && item.original_line.is_some(),
                    }),
                });
            }
        }
        Ok(comments)
    }
}

#[derive(Deserialize)]
struct User {
    login: String,
}

fn login(user: Option<User>) -> String {
    user.map_or_else(|| "ghost".into(), |user| user.login)
}

#[derive(Deserialize)]
struct InlineComment {
    user: Option<User>,
    body: String,
    path: String,
    line: Option<u32>,
    original_line: Option<u32>,
    side: Option<String>,
}

#[derive(Deserialize)]
struct Message {
    author: Option<User>,
    body: String,
    state: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Status {
    Run {
        name: String,
        status: String,
        conclusion: Option<String>,
    },
    Context {
        context: String,
        state: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct View {
    number: u64,
    state: String,
    is_draft: bool,
    title: String,
    body: String,
    author: Option<User>,
    url: String,
    head_ref_name: String,
    base_ref_name: String,
    status_check_rollup: Option<Vec<Status>>,
    comments: Vec<Message>,
    reviews: Vec<Message>,
}

impl Forge for GitHub<'_> {
    fn current_pull_request(&self, root: &Path) -> Result<PullRequest> {
        const FIELDS: &str =
            "number,state,isDraft,title,body,author,url,headRefName,baseRefName,comments,reviews";
        let mut warnings = Vec::new();
        let view = |fields: &str| self.run(root, &["pr", "view", "--json", fields]);
        let data = match view(&format!("{FIELDS},statusCheckRollup")) {
            Ok(bytes) => bytes,
            Err(error) if error.to_string().to_lowercase().contains("check") => {
                warnings.push(format!("Checks unavailable: {error}"));
                view(FIELDS)?
            }
            Err(error) => return Err(error),
        };
        let view: View = serde_json::from_slice(&data).context("Invalid gh pr view response")?;
        let checks = view
            .status_check_rollup
            .unwrap_or_default()
            .into_iter()
            .map(|item| match item {
                Status::Run {
                    name,
                    status,
                    conclusion,
                } => Check {
                    name,
                    status: conclusion.filter(|v| !v.is_empty()).unwrap_or(status),
                },
                Status::Context { context, state } => Check {
                    name: context,
                    status: state,
                },
            })
            .collect();
        let discussion = view
            .comments
            .into_iter()
            .chain(view.reviews)
            .map(|message| Comment {
                author: login(message.author),
                review_state: message.state,
                body: message.body,
                location: None,
            })
            .collect();
        let mut pr = PullRequest {
            number: view.number,
            title: view.title,
            url: view.url,
            author: login(view.author),
            state: if view.is_draft && view.state == "OPEN" {
                "DRAFT".into()
            } else {
                view.state
            },
            source: view.head_ref_name,
            target: view.base_ref_name,
            body: view.body,
            checks,
            discussion,
            warnings,
        };
        match self.inline_comments(root, &pr) {
            Ok(comments) => pr.discussion.extend(comments),
            Err(e) => pr
                .warnings
                .push(format!("Inline comments unavailable: {e}")),
        }
        Ok(pr)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn authenticated_checkout_selects_host_and_base_repo_for_all_pages() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let exe = root.join("gh");
        std::fs::write(&exe, r#"#!/bin/sh
set -eu
test -z "${GH_REPO:-}"
test "$GH_PROMPT_DISABLED" = 1
host=$(cat host)
case "$1" in
pr)
    test "$2" = view && test "$3" = --json && test "$#" = 4 || exit 2
    if [ -f denied ] && echo "$4" | grep -q statusCheckRollup; then
        echo "checks permission denied" >&2; exit 1
    fi
    cat <<JSON
{"number":42,"title":"Fix","url":"https://$host/base/repo/pull/42","state":"OPEN","isDraft":true,
"headRefName":"feature","baseRefName":"main","body":"Summary","author":{"login":"dev"},
"statusCheckRollup":[{"name":"lint","status":"COMPLETED","conclusion":"SUCCESS"},{"context":"build","state":"PENDING"}],
"comments":[{"body":"Hi","author":null}],"reviews":[{"body":"","author":{"login":"bob"},"state":"APPROVED"}]}
JSON
    ;;
api)
    test "$*" = "api --hostname $host --paginate repos/base/repo/pulls/42/comments?per_page=100"
    if [ -f denied ]; then echo 'forbidden' >&2; exit 1; fi
    echo '[{"path":"a.rs","line":4,"body":"why","user":{"login":"alice"}}]'
    echo '[{"path":"b.rs","side":"LEFT","original_line":5,"body":"old","user":null}]'
    ;;
*) exit 2 ;;
esac
"#).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let forge = GitHub { executable: &exe };
        for host in ["github.com", "git.corp.example"] {
            std::fs::write(root.join("host"), host).unwrap();
            let pr = forge.current_pull_request(root).unwrap();
            assert!(pr.warnings.is_empty(), "{:?}", pr.warnings);
            assert_eq!(pr.state, "DRAFT");
            assert_eq!(pr.checks[0].status, "SUCCESS");
            assert_eq!(pr.checks[1].status, "PENDING");
            assert_eq!(pr.discussion.len(), 4);
            assert_eq!(pr.discussion[1].review_state.as_deref(), Some("APPROVED"));
            let loc = pr.discussion[3].location.as_ref().unwrap();
            assert!(loc.outdated && loc.old_side && loc.line == Some(5));
        }
        std::fs::write(root.join("denied"), "").unwrap();
        let pr = forge.current_pull_request(root).unwrap();
        assert_eq!(pr.warnings.len(), 2);
        assert_eq!(pr.discussion.len(), 2);
    }
}
