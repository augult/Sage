//! Committing and pushing a session's workspace: what the Push button runs. Plain `git`, as the
//! user's own shell would run it, and never interactive: a push that would ask for a password
//! fails with git's own message instead.

use serde::Serialize;
use std::collections::HashSet;
use std::path::{Component, Path};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// The longest any one git command may take. Only a push over a slow link comes close.
const TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChangedFile {
    pub path: String,
    /// `modified`, `added`, `deleted`, `renamed` or `untracked`.
    pub status: &'static str,
}

/// Where a workspace stands with git: what a push from it would do.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct GitState {
    /// The folder is inside a git work tree. Everything below is empty when it is not.
    pub repo: bool,
    /// The branch checked out; `None` while HEAD is detached.
    pub branch: Option<String>,
    /// The remote a push goes to: the branch's own, else `origin`, else the first there is.
    pub remote: Option<String>,
    /// Its URL, without any credentials written into it.
    pub url: Option<String>,
    /// `owner/name` when the remote is on github.com.
    pub github: Option<String>,
    /// The branch follows a branch on the remote.
    pub upstream: bool,
    /// The name of the branch on that remote.
    pub push_branch: Option<String>,
    /// Commits here that the remote does not have.
    pub ahead: u32,
    /// Uncommitted changes, untracked files included.
    pub files: Vec<ChangedFile>,
    /// The latest commits of what is checked out, newest first.
    pub commits: Vec<Commit>,
    /// The branch and changes that the user saw before pushing.
    pub revision: String,
    #[serde(skip)]
    head: Option<String>,
    #[serde(skip)]
    tree: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Commit {
    /// Short hash.
    pub hash: String,
    /// First line of the message.
    pub subject: String,
    /// How long ago, as git words it: "3 hours ago".
    pub when: String,
    pub unpushed: bool,
}

/// How many commits `state` lists.
const LISTED_COMMITS: &str = "12";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Pushed {
    /// Short hash of the commit made for the uncommitted changes, when there were any.
    pub commit: Option<String>,
    pub remote: String,
    pub branch: String,
    /// False when the remote already had everything.
    pub pushed: bool,
}

/// Runs `git` in `cwd`. Gives back what it printed, or what it said went wrong.
async fn git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    run_git(cwd, args, None).await
}

async fn run_git(cwd: &Path, args: &[&str], input: Option<String>) -> Result<String, String> {
    run_git_env(cwd, args, input, &[]).await
}

async fn run_git_env(
    cwd: &Path,
    args: &[&str],
    input: Option<String>,
    env: &[(&str, &Path)],
) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("git");
    for &(key, value) in env {
        cmd.env(key, value);
    }
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // Nobody is at a terminal to answer a prompt, and a session may be using the index right now.
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0");
    // CREATE_NO_WINDOW: no console flashing up behind the app.
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let name = args
        .iter()
        .find(|arg| !arg.starts_with('-'))
        .copied()
        .unwrap_or_default();
    let run = async {
        let Some(input) = input else {
            return cmd.output().await;
        };
        let mut child = cmd.stdin(Stdio::piped()).spawn()?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let send = async move { stdin.write_all(input.as_bytes()).await };
        let (sent, output) = tokio::join!(send, child.wait_with_output());
        let output = output?;
        if output.status.success() {
            sent?;
        }
        Ok(output)
    };
    let output = match tokio::time::timeout(TIMEOUT, run).await {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => return Err(format!("cannot run git: {e}")),
        Err(_) => {
            return Err(format!(
                "git {name} did not finish in {}s",
                TIMEOUT.as_secs()
            ));
        }
    };
    if output.status.success() {
        return String::from_utf8(output.stdout)
            .map_err(|_| format!("git {name} returned text that is not UTF-8"));
    }
    let said = [&output.stderr, &output.stdout]
        .into_iter()
        .map(|bytes| String::from_utf8_lossy(bytes).trim().to_string())
        .find(|text| !text.is_empty());
    Err(said.unwrap_or_else(|| format!("git {name} failed ({})", output.status)))
}

/// A remote URL without the user name and password that may be written into it.
fn without_credentials(url: &str) -> String {
    for scheme in ["https://", "http://"] {
        if let Some(rest) = url.strip_prefix(scheme) {
            let authority = &rest[..rest.find('/').unwrap_or(rest.len())];
            if let Some(at) = authority.rfind('@') {
                return format!("{scheme}{}", &rest[at + 1..]);
            }
        }
    }
    url.to_string()
}

/// `owner/name` of a remote on github.com, in any of the forms git takes for one.
fn github_slug(url: &str) -> Option<String> {
    let url = without_credentials(url.trim());
    let lower = url.to_ascii_lowercase();
    let prefix = [
        "https://github.com/",
        "http://github.com/",
        "ssh://git@github.com/",
        "git://github.com/",
        "git@github.com:",
    ]
    .into_iter()
    .find(|prefix| lower.starts_with(prefix))?;
    let path = url[prefix.len()..].trim_end_matches('/');
    let (owner, name) = path.strip_suffix(".git").unwrap_or(path).split_once('/')?;
    (!owner.is_empty() && !name.is_empty() && !name.contains('/'))
        .then(|| format!("{owner}/{name}"))
}

/// Our status invocation specifies --no-renames: a move is two independent paths.
fn parse_status(out: &str) -> Vec<ChangedFile> {
    out.split('\0')
        .filter_map(|entry| {
            let (code, path) = entry
                .split_at_checked(3)
                .filter(|(_, path)| !path.is_empty())?;
            let status = if code.starts_with("??") {
                "untracked"
            } else if code.contains('D') {
                "deleted"
            } else if code.starts_with('A') {
                "added"
            } else {
                "modified"
            };
            Some(ChangedFile {
                path: path.to_string(),
                status,
            })
        })
        .collect()
}

/// Build the exact Git tree to be reviewed (including untracked contents, modes and
/// deletes) without changing the user's index, refs or object database. Unrelated
/// staged work outside the session is not part of this tree.
async fn review_tree(
    cwd: &Path,
    head: Option<&str>,
    files: &[ChangedFile],
) -> Result<String, String> {
    if files.is_empty() {
        return match head {
            Some(commit) => git(cwd, &["rev-parse", &format!("{commit}^{{tree}}")])
                .await
                .map(|s| s.trim().to_owned()),
            None => Ok(String::new()),
        };
    }
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let index = dir.path().join("index");
    let objects = dir.path().join("objects");
    let info = objects.join("info");
    std::fs::create_dir_all(&info).map_err(|e| e.to_string())?;
    let original = git(
        cwd,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ],
    )
    .await?;
    let original = original.trim_end_matches(['\r', '\n']);
    if original.contains(['\r', '\n']) {
        return Err("Cannot review a Git object directory containing a newline.".into());
    }
    std::fs::write(info.join("alternates"), format!("{original}\n")).map_err(|e| e.to_string())?;
    let env = [
        ("GIT_INDEX_FILE", index.as_path()),
        ("GIT_OBJECT_DIRECTORY", objects.as_path()),
    ];
    run_git_env(cwd, &["read-tree", head.unwrap_or("--empty")], None, &env).await?;
    // Use the same reviewed subset in nested workspaces and repos with staged paths.
    let paths = files
        .iter()
        .map(|file| format!("{}\0", file.path))
        .collect::<String>();
    run_git_env(
        cwd,
        &[
            "--literal-pathspecs",
            "add",
            "-A",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ],
        Some(paths),
        &env,
    )
    .await?;
    Ok(run_git_env(cwd, &["write-tree"], None, &env)
        .await?
        .trim()
        .to_owned())
}

async fn remote_for(cwd: &Path, branch: Option<&str>) -> Option<String> {
    if let Some(branch) = branch
        && let Ok(name) = git(
            cwd,
            &["config", "--get", &format!("branch.{branch}.remote")],
        )
        .await
        && !name.trim().is_empty()
        && name.trim() != "."
    {
        return Some(name.trim().to_string());
    }
    let remotes = git(cwd, &["remote"]).await.ok()?;
    let names: Vec<&str> = remotes
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    names
        .iter()
        .find(|name| **name == "origin")
        .or(names.first())
        .map(|name| name.to_string())
}

pub async fn state(cwd: &Path) -> Result<GitState, String> {
    state_for(cwd, true).await
}

pub async fn state_for(cwd: &Path, preview: bool) -> Result<GitState, String> {
    if git(cwd, &["rev-parse", "--is-inside-work-tree"])
        .await
        .is_ok_and(|out| out.trim() == "true")
    {
        let branch = git(cwd, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .await
            .ok()
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty());
        let remote = remote_for(cwd, branch.as_deref()).await;
        let url = match &remote {
            Some(name) => git(cwd, &["remote", "get-url", "--push", name])
                .await
                .ok()
                .map(|url| url.trim().to_string()),
            None => None,
        };
        let upstream = git(cwd, &["rev-parse", "--abbrev-ref", "@{upstream}"])
            .await
            .is_ok();
        let mut push_branch = branch.clone();
        if let Some(branch) = branch.as_deref()
            && upstream
            && let Ok(target) =
                git(cwd, &["config", "--get", &format!("branch.{branch}.merge")]).await
            && let Some(target) = target.trim().strip_prefix("refs/heads/")
        {
            push_branch = Some(target.to_string());
        }
        // Without an upstream, compare to the known branches of the selected remote.
        let remembered = remote.as_ref().map(|name| format!("--remotes={name}"));
        let comparison = match (upstream, remembered.as_deref()) {
            (true, _) => vec!["HEAD", "--not", "@{upstream}"],
            (false, Some(remote_refs)) => vec!["HEAD", "--not", remote_refs],
            _ => Vec::new(),
        };
        let head = git(cwd, &["rev-parse", "--verify", "HEAD"])
            .await
            .ok()
            .map(|s| s.trim().to_owned());
        let (mut ahead, mut unpushed) = (0, HashSet::new());
        if head.is_some() && !comparison.is_empty() {
            let mut count = vec!["rev-list", "--count"];
            count.extend_from_slice(&comparison);
            ahead = git(cwd, &count)
                .await?
                .trim()
                .parse()
                .map_err(|e| format!("Invalid Git commit count: {e}"))?;
            if ahead > 0 {
                let mut recent = vec!["rev-list", "-n", LISTED_COMMITS];
                recent.extend_from_slice(&comparison);
                unpushed.extend(git(cwd, &recent).await?.lines().map(String::from));
            }
        }
        let prefix = git(cwd, &["rev-parse", "--show-prefix"]).await?;
        let prefix = prefix.strip_suffix('\n').unwrap_or(&prefix);
        // A move across the session boundary is shown only as the in-scope addition or deletion.
        let status = git(
            cwd,
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--no-renames",
                "--",
                ".",
            ],
        )
        .await?;
        let mut files = parse_status(&status);
        for file in &mut files {
            file.path = file
                .path
                .strip_prefix(prefix)
                .ok_or("Git returned a path outside this session.")?
                .to_string();
        }
        let tree = if preview {
            review_tree(cwd, head.as_deref(), &files).await?
        } else {
            String::new()
        };
        let revision = if preview {
            format!(
                "{:016x}",
                sage_core::util::fnv64(
                    &serde_json::to_vec(&(
                        &branch,
                        &remote,
                        &url,
                        &push_branch,
                        &head,
                        ahead,
                        &files,
                        &tree
                    ))
                    .map_err(|e| e.to_string())?
                )
            )
        } else {
            String::new()
        };
        let log = if head.is_some() {
            git(
                cwd,
                &[
                    "log",
                    "-n",
                    LISTED_COMMITS,
                    "--format=%H%x1f%h%x1f%cr%x1f%s",
                ],
            )
            .await?
        } else {
            String::new()
        };
        let commits = log
            .lines()
            .filter_map(|line| {
                let mut parts = line.splitn(4, '\u{1f}');
                let unpushed = unpushed.contains(parts.next()?);
                Some(Commit {
                    hash: parts.next()?.to_string(),
                    when: parts.next()?.to_string(),
                    subject: parts.next()?.to_string(),
                    unpushed,
                })
            })
            .collect();
        Ok(GitState {
            repo: true,
            branch,
            github: url.as_deref().and_then(github_slug),
            url: url.as_deref().map(without_credentials),
            remote,
            upstream,
            push_branch,
            ahead,
            files,
            commits,
            revision,
            head,
            tree,
        })
    } else {
        Ok(GitState::default())
    }
}

/// Commits whatever is uncommitted under `message`, then pushes the branch to its remote.
pub async fn push(cwd: &Path, message: &str, revision: &str) -> Result<Pushed, String> {
    let before = state(cwd).await?;
    if before.revision != revision {
        return Err(
            "Git changed since the preview. Review the refreshed list and try again.".into(),
        );
    }
    if !before.repo {
        return Err("Not a git repository.".into());
    }
    let Some(branch) = before.branch else {
        return Err("No branch is checked out.".into());
    };
    let Some(remote) = before.remote else {
        return Err("No remote to push to.".into());
    };
    let destination = before.push_branch.unwrap_or_else(|| branch.clone());
    let mut commit = None;
    if !before.files.is_empty() {
        let message = message.trim();
        if message.is_empty() {
            return Err("No commit message.".into());
        }
        // Register new paths so --only can commit them without including unrelated staged work.
        let mut new_paths = String::new();
        let mut paths = String::new();
        for file in &before.files {
            paths.push_str(&file.path);
            paths.push('\0');
            if file.status == "untracked" {
                new_paths.push_str(&file.path);
                new_paths.push('\0');
            }
        }
        if !new_paths.is_empty() {
            run_git(
                cwd,
                &[
                    "--literal-pathspecs",
                    "add",
                    "--intent-to-add",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ],
                Some(new_paths),
            )
            .await?;
        }
        run_git(
            cwd,
            &[
                "--literal-pathspecs",
                "commit",
                "--only",
                "--quiet",
                "--message",
                message,
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ],
            Some(paths),
        )
        .await?;
        commit = git(cwd, &["rev-parse", "--short", "HEAD"])
            .await
            .ok()
            .map(|hash| hash.trim().to_string());
    }
    if before.upstream && before.ahead == 0 && commit.is_none() {
        return Ok(Pushed {
            commit,
            remote,
            branch: destination,
            pushed: false,
        });
    }
    // A hook, another process or the agent may have edited files AFTER our check,
    // while Git prepared the commit. Never publish different bytes. If a commit
    // was made, leave it intact and clearly distinguish its local/remote state.
    let target = if commit.is_some() {
        let info = git(cwd, &["log", "-1", "--format=%H%n%T%n%P", "HEAD"]).await?;
        let mut lines = info.lines();
        let oid = lines
            .next()
            .ok_or("Could not identify the local commit; nothing pushed.")?;
        let tree = lines.next().unwrap_or("");
        let parents = lines.next().unwrap_or("");
        if tree != before.tree || parents != before.head.as_deref().unwrap_or("") {
            return Err("The local commit no longer matches the reviewed changes. Nothing was pushed; inspect the local commit before continuing.".into());
        }
        oid.to_owned()
    } else {
        before.head.ok_or("There is no commit to push.")?
    };
    // Use the reviewed commit, not a branch ref that can move during the push.
    let refs = format!("{target}:refs/heads/{destination}");
    git(cwd, &["push", "--quiet", "--", &remote, &refs]).await?;
    if !before.upstream {
        git(
            cwd,
            &[
                "branch",
                "--set-upstream-to",
                &format!("{remote}/{destination}"),
                "--",
                &branch,
            ],
        )
        .await
        .map_err(|e| format!("Pushed {target}, but could not set branch tracking: {e}"))?;
    }
    Ok(Pushed {
        commit,
        remote,
        branch: destination,
        pushed: true,
    })
}

/// Puts the file at `path` back as the last commit has it, in the index and on disk.
pub async fn discard(cwd: &Path, path: &str) -> Result<(), String> {
    if path.is_empty()
        || Path::new(path)
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err("Choose a file within the session folder.".into());
    }
    git(
        cwd,
        &[
            "--literal-pathspecs",
            "restore",
            "--source=HEAD",
            "--staged",
            "--worktree",
            "--",
            path,
        ],
    )
    .await
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn push_current(cwd: &Path, message: &str) -> Result<Pushed, String> {
        push(cwd, message, &state(cwd).await?.revision).await
    }

    #[test]
    fn remotes_are_shown_without_credentials_and_github_ones_by_owner_and_name() {
        assert_eq!(
            without_credentials("https://user:token@github.com/acme/logkit.git"),
            "https://github.com/acme/logkit.git"
        );
        assert_eq!(
            without_credentials("git@github.com:acme/logkit.git"),
            "git@github.com:acme/logkit.git"
        );
        for url in [
            "https://github.com/acme/logkit.git",
            "https://x-access-token:abc@github.com/acme/logkit",
            "git@github.com:acme/logkit.git",
            "ssh://git@github.com/acme/logkit.git",
            "https://GitHub.com/acme/logkit/",
        ] {
            assert_eq!(github_slug(url).as_deref(), Some("acme/logkit"), "{url}");
        }
        for url in [
            "https://gitlab.com/acme/logkit.git",
            "/srv/git/logkit.git",
            "https://github.com/acme",
            "https://github.com/acme/logkit/tree/main",
        ] {
            assert_eq!(github_slug(url), None, "{url}");
        }
    }

    #[test]
    fn status_entries_are_read_with_their_kind() {
        let files = parse_status(
            " M src/lib.rs\0?? notes/new file.md\0D  old.txt\0 D then.rs\0?? now.rs\0A  added.rs\0MM both.rs\0",
        );
        let read: Vec<(&str, &str)> = files
            .iter()
            .map(|file| (file.path.as_str(), file.status))
            .collect();
        assert_eq!(
            read,
            [
                ("src/lib.rs", "modified"),
                ("notes/new file.md", "untracked"),
                ("old.txt", "deleted"),
                ("then.rs", "deleted"),
                ("now.rs", "untracked"),
                ("added.rs", "added"),
                ("both.rs", "modified")
            ]
        );
        assert!(parse_status("").is_empty());
    }

    #[tokio::test]
    async fn commits_what_changed_and_pushes_it_to_the_remote() {
        let base = std::env::temp_dir().join(format!("sage-git-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (origin, work) = (base.join("origin.git"), base.join("work"));
        std::fs::create_dir_all(&work).unwrap();
        git(&base, &["init", "--quiet", "--bare", "origin.git"])
            .await
            .unwrap();
        git(&work, &["init", "--quiet"]).await.unwrap();
        for args in [
            ["symbolic-ref", "HEAD", "refs/heads/main"],
            ["config", "user.name", "Test"],
            ["config", "user.email", "test@example.com"],
            ["config", "commit.gpgsign", "false"],
        ] {
            git(&work, &args).await.unwrap();
        }
        git(
            &work,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        )
        .await
        .unwrap();
        std::fs::write(work.join("a.txt"), "one\n").unwrap();

        let found = state(&work).await.unwrap();
        assert_eq!(
            (
                found.repo,
                found.branch.as_deref(),
                found.remote.as_deref(),
                found.upstream,
                found.github.as_deref()
            ),
            (true, Some("main"), Some("origin"), false, None)
        );
        assert_eq!(
            found.files,
            [ChangedFile {
                path: "a.txt".into(),
                status: "untracked"
            }]
        );

        // Uncommitted changes need a message; with one they are committed and pushed.
        assert_eq!(
            push_current(&work, "  ").await,
            Err("No commit message.".to_string())
        );
        let done = push_current(&work, "Add a").await.unwrap();
        assert!(done.pushed && done.commit.is_some());
        assert_eq!(
            (done.remote.as_str(), done.branch.as_str()),
            ("origin", "main")
        );
        assert_eq!(
            git(&origin, &["log", "--format=%s", "main"])
                .await
                .unwrap()
                .trim(),
            "Add a"
        );

        // The branch now follows the remote's, and with nothing new nothing is pushed.
        let found = state(&work).await.unwrap();
        assert!(found.upstream && found.ahead == 0 && found.files.is_empty());
        assert_eq!(
            push_current(&work, "").await.unwrap(),
            Pushed {
                commit: None,
                remote: "origin".into(),
                branch: "main".into(),
                pushed: false
            }
        );

        // A commit made some other way is pushed as it is, with no message asked for.
        std::fs::write(work.join("a.txt"), "two\n").unwrap();
        assert_eq!(
            state(&work).await.unwrap().files,
            [ChangedFile {
                path: "a.txt".into(),
                status: "modified"
            }]
        );
        discard(&work, "a.txt").await.unwrap();
        // As the commit has it, with whatever line ending git checks it out with here.
        assert!(
            state(&work).await.unwrap().files.is_empty()
                && std::fs::read_to_string(work.join("a.txt"))
                    .unwrap()
                    .trim_end()
                    == "one"
        );
        std::fs::write(work.join("a.txt"), "two\n").unwrap();
        git(
            &work,
            &["commit", "--quiet", "--all", "--message", "Change a"],
        )
        .await
        .unwrap();
        let found = state(&work).await.unwrap();
        assert_eq!(found.ahead, 1);
        assert!(found.commits[0].unpushed && !found.commits[1].unpushed);
        assert_eq!(
            found
                .commits
                .iter()
                .map(|commit| commit.subject.as_str())
                .collect::<Vec<_>>(),
            ["Change a", "Add a"]
        );
        assert!(
            found
                .commits
                .iter()
                .all(|commit| !commit.hash.is_empty() && commit.when.ends_with("ago"))
        );
        let done = push_current(&work, "").await.unwrap();
        assert!(done.pushed && done.commit.is_none());
        assert_eq!(
            git(&origin, &["log", "--format=%s", "main"])
                .await
                .unwrap()
                .trim(),
            "Change a\nAdd a"
        );

        let nested = work.join("nested");
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(work.join("a.txt"), "outside the session\n").unwrap();
        git(&work, &["add", "--", "a.txt"]).await.unwrap();
        std::fs::write(nested.join("inside.txt"), "inside the session\n").unwrap();
        let preview = state(&nested).await.unwrap();
        assert_eq!(preview.files.len(), 1);
        assert_eq!(preview.files[0].path, "inside.txt");
        std::fs::write(
            nested.join("inside.txt"),
            "new content, same path and status\n",
        )
        .unwrap();
        assert_ne!(preview.revision, state(&nested).await.unwrap().revision);
        assert!(
            push(&nested, "Same path, different content", &preview.revision)
                .await
                .is_err()
        );
        std::fs::write(nested.join("inside.txt"), "inside the session\n").unwrap();
        std::fs::write(nested.join("second.txt"), "added after preview\n").unwrap();
        assert!(
            push(&nested, "Stale preview", &preview.revision)
                .await
                .unwrap_err()
                .contains("since the preview")
        );
        push_current(&nested, "Commit session files").await.unwrap();
        assert_eq!(
            git(
                &origin,
                &["diff-tree", "--no-commit-id", "--name-only", "-r", "main"]
            )
            .await
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
            ["nested/inside.txt", "nested/second.txt"]
        );
        assert_eq!(
            git(&work, &["diff", "--cached", "--name-only"])
                .await
                .unwrap()
                .trim(),
            "a.txt"
        );
        std::fs::remove_file(nested.join("second.txt")).unwrap();
        git(&nested, &["add", "-u", "--", "second.txt"])
            .await
            .unwrap();
        push_current(&nested, "Delete the second file")
            .await
            .unwrap();
        assert_eq!(
            git(&work, &["diff", "--cached", "--name-only"])
                .await
                .unwrap()
                .trim(),
            "a.txt"
        );

        std::fs::remove_dir_all(&base).unwrap();
    }
}
