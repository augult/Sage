//! Turn-zero environment snapshot.
//!
//! Agents routinely spend their first turns on `pwd`, `ls`, `which python`. Each of those is a round
//! of deliberation that a few milliseconds of harness time can replace. The snapshot goes into the
//! first user message (never the system prompt, which must stay byte-identical across sessions).

use crate::state::Session;
use crate::util::{date_string, now_ms};
use serde_json::Value;
use std::path::Path;
#[cfg(unix)]
use std::{process::Stdio, time::Duration};

/// A target line of a Makefile: `name:`, not a `name := value` assignment.
static MAKE_TARGET: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"(?m)^([A-Za-z0-9][A-Za-z0-9_.-]*):(?:[^=]|$)").expect("valid regex")
});

const PROBED_TOOLS: &[&str] = &[
    "python3", "python", "pip", "uv", "node", "npm", "pnpm", "yarn", "bun", "deno", "cargo",
    "rustc", "go", "java", "mvn", "gradle", "gcc", "g++", "clang", "make", "cmake", "docker",
    "git", "rg", "jq", "curl", "wget", "sqlite3", "ruby", "php", "dotnet",
];

const MAX_TOP_LEVEL: usize = 40;
/// A workspace of at most this many files is listed in full.
const MAX_TREE: usize = 60;

#[cfg(unix)]
async fn probe(root: &Path) -> String {
    let script = format!(
        "for t in {}; do command -v $t >/dev/null 2>&1 && echo \"+$t\" || echo \"-$t\"; done; echo \"py=$(python3 --version 2>&1 | head -1)\"; echo \"node=$(node --version 2>&1 | head -1)\"; echo \"branch=$(git rev-parse --abbrev-ref HEAD 2>/dev/null)\"; echo \"dirty=$(git status --porcelain 2>/dev/null | wc -l | tr -d ' ')\"",
        PROBED_TOOLS.join(" ")
    );
    unix_shell(&script, root).await.unwrap_or_default()
}

#[cfg(unix)]
async fn unix_shell(script: &str, cwd: &Path) -> Option<String> {
    let child = tokio::process::Command::new("bash")
        .arg("-c")
        .arg(script)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let out = tokio::time::timeout(Duration::from_secs(6), child.wait_with_output())
        .await
        .ok()?
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(windows)]
fn command_on_path(name: &str, dirs: &[std::path::PathBuf], extensions: &[&str]) -> bool {
    dirs.iter().any(|dir| {
        dir.is_absolute()
            && extensions.iter().any(|extension| {
                // Microsoft Store aliases are often zero-byte placeholders.
                dir.join(format!("{name}{extension}"))
                    .metadata()
                    .is_ok_and(|entry| entry.is_file() && entry.len() > 0)
            })
    })
}

#[cfg(windows)]
async fn probe(root: &Path) -> String {
    use std::fmt::Write as _;

    let dirs: Vec<_> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    let ext = std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".into());
    let extensions: Vec<_> = ext.split(';').filter(|ext| ext.starts_with('.')).collect();
    let tools = PROBED_TOOLS
        .iter()
        .copied()
        .chain(["py", "bash", "sh", "pwsh"]);
    let mut probe = String::new();
    for tool in tools {
        let mark = if command_on_path(tool, &dirs, &extensions) {
            '+'
        } else {
            '-'
        };
        let _ = writeln!(probe, "{mark}{tool}");
    }
    if let Some(status) = crate::changes::git(root, &["status", "--porcelain=v2", "--branch"]).await
        && let Some(branch) = status
            .lines()
            .find_map(|line| line.strip_prefix("# branch.head "))
    {
        let dirty = status.lines().filter(|line| !line.starts_with('#')).count();
        let _ = writeln!(probe, "branch={branch}\ndirty={dirty}");
    }
    probe
}

#[cfg(not(any(unix, windows)))]
async fn probe(_: &Path) -> String {
    let _ = PROBED_TOOLS;
    String::new()
}

/// The text of a manifest, where it is an ordinary file of ordinary size. A link is not followed:
/// a repository can point one at anything, a device that never ends included.
fn manifest_text(path: &Path) -> Option<String> {
    const MAX_MANIFEST: u64 = 1024 * 1024;
    let md = std::fs::symlink_metadata(path).ok()?;
    (md.is_file() && md.len() <= MAX_MANIFEST)
        .then(|| std::fs::read_to_string(path).ok())
        .flatten()
}

fn manifest_note(root: &Path, name: &str) -> Option<String> {
    match name {
        "package.json" => {
            let v: Value = serde_json::from_str(&manifest_text(&root.join(name))?).ok()?;
            let scripts: Vec<&str> = v
                .get("scripts")?
                .as_object()?
                .keys()
                .map(String::as_str)
                .take(12)
                .collect();
            (!scripts.is_empty()).then(|| format!("package.json (scripts: {})", scripts.join(", ")))
        }
        "Makefile" | "makefile" | "GNUmakefile" => {
            let text = manifest_text(&root.join(name))?;
            let mut targets: Vec<&str> = MAKE_TARGET
                .captures_iter(&text)
                .filter_map(|c| c.get(1).map(|m| m.as_str()))
                .filter(|t| !t.starts_with('.'))
                .collect();
            targets.dedup();
            targets.truncate(12);
            (!targets.is_empty()).then(|| format!("{name} (targets: {})", targets.join(", ")))
        }
        _ => None,
    }
}

fn top_level(root: &Path) -> String {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name == ".git" || name == ".DS_Store" {
            continue;
        }
        if entry.path().is_dir() {
            dirs.push(format!("{name}/"));
        } else {
            files.push(manifest_note(root, &name).unwrap_or(name));
        }
    }
    dirs.sort();
    files.sort();
    let all: Vec<String> = dirs.into_iter().chain(files).collect();
    if all.is_empty() {
        return "(empty directory)".to_string();
    }
    let more = all.len().saturating_sub(MAX_TOP_LEVEL);
    let mut line = all
        .into_iter()
        .take(MAX_TOP_LEVEL)
        .collect::<Vec<_>>()
        .join("  ");
    if more > 0 {
        line.push_str(&format!("  … +{more} more"));
    }
    line
}

/// Every file of a small workspace with its length, so that the model need not list directories.
fn tree(root: &Path) -> Option<String> {
    let files = crate::workspace::small_tree(root, MAX_TREE)?;
    if files.is_empty() {
        return None;
    }
    let entry = |rel: &std::path::PathBuf| {
        let name = rel.to_string_lossy().into_owned();
        let note = (rel.components().count() == 1)
            .then(|| manifest_note(root, &name))
            .flatten();
        match (
            note,
            crate::attach::measure(&root.join(rel)).and_then(|size| size.lines),
        ) {
            (Some(note), _) => note,
            (None, Some(lines)) => format!("{name} {lines}"),
            (None, None) => name,
        }
    };
    Some(files.iter().map(entry).collect::<Vec<_>>().join("  "))
}

/// Builds the `<env>` block for the first message of a session.
pub async fn snapshot(sess: &Session) -> String {
    let root = &sess.ws.root;
    let probed = probe(root).await;
    let (mut present, mut absent) = (Vec::new(), Vec::new());
    let (mut py, mut node, mut branch, mut dirty) =
        (String::new(), String::new(), String::new(), String::new());
    for line in probed.lines() {
        if let Some(t) = line.strip_prefix('+') {
            present.push(t.to_string());
        } else if let Some(t) = line.strip_prefix('-') {
            absent.push(t);
        } else if let Some(v) = line.strip_prefix("py=") {
            py = v.trim().trim_start_matches("Python ").to_string();
        } else if let Some(v) = line.strip_prefix("node=") {
            node = v.trim().trim_start_matches('v').to_string();
        } else if let Some(v) = line.strip_prefix("branch=") {
            branch = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("dirty=") {
            dirty = v.trim().to_string();
        }
    }
    let looks_like_version = |v: &str| v.chars().next().is_some_and(|c| c.is_ascii_digit());
    for t in &mut present {
        if t == "python3" && looks_like_version(&py) {
            *t = format!("python3 {py}");
        } else if t == "node" && looks_like_version(&node) {
            *t = format!("node {node}");
        }
    }

    let mut out = String::from("<env>\n");
    let git = if branch.is_empty() && cfg!(windows) {
        String::new()
    } else if branch.is_empty() {
        " (not a git repository)".to_string()
    } else if dirty == "0" || dirty.is_empty() {
        format!(" (git: {branch}, clean)")
    } else {
        format!(" (git: {branch}, {dirty} uncommitted changes)")
    };
    // Without this, models `cd` to the absolute path and spell it out in every call. Where command
    // output is cut the same way, say so: a relative path in it is not what the program printed.
    let output = if sess.features.short_paths {
        ", as command output does"
    } else {
        ""
    };
    out.push_str(&format!(
        "cwd: {}{git}; every tool already runs here, so give paths relative to it{output}\n",
        root.display()
    ));
    out.push_str(&format!(
        "os: {} {} · date: {}\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
        date_string(now_ms() / 1000)
    ));
    if !present.is_empty() {
        let label = if cfg!(windows) {
            "on PATH"
        } else {
            "installed"
        };
        out.push_str(&format!("{label}: {}\n", present.join(", ")));
    }
    // "Not installed" is the single most common cause of failed commands; say it before it bites.
    let missing: Vec<&str> = absent
        .into_iter()
        .filter(|t| {
            !matches!(
                *t,
                "python"
                    | "pip"
                    | "deno"
                    | "bun"
                    | "yarn"
                    | "mvn"
                    | "gradle"
                    | "clang"
                    | "php"
                    | "ruby"
                    | "dotnet"
                    | "wget"
            )
        })
        .collect();
    if !missing.is_empty() && !present.is_empty() {
        let label = if cfg!(windows) {
            "not on PATH"
        } else {
            "not installed"
        };
        out.push_str(&format!("{label}: {}\n", missing.join(", ")));
    }
    match sess.features.survey.then(|| tree(root)).flatten() {
        Some(tree) => out.push_str(&format!("files, with line counts: {tree}\n")),
        None => out.push_str(&format!("files: {}\n", top_level(root))),
    }
    out.push_str("</env>");
    out
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use crate::state::{Features, test_session};

    #[test]
    fn path_probe_skips_alias_placeholders_and_recognizes_wrappers() {
        let session = test_session("windows-path-probe", Features::sage());
        let root = session.ws.root.clone();
        std::fs::write(root.join("python3.exe"), "").unwrap();
        std::fs::write(root.join("npm.cmd"), "@echo off\n").unwrap();
        let dirs = [root];
        let extensions = [".EXE", ".CMD"];
        assert!(!command_on_path("python3", &dirs, &extensions));
        assert!(command_on_path("npm", &dirs, &extensions));
        assert!(!command_on_path("missing", &dirs, &extensions));
    }

    #[tokio::test]
    async fn windows_snapshot_reports_the_actual_git_state() {
        let session = test_session("windows-bootstrap-git", Features::sage());
        let root = &session.ws.root;
        if crate::changes::git(root, &["--version"]).await.is_none() {
            return;
        }
        crate::changes::git(root, &["init", "-q", "--initial-branch=main"])
            .await
            .unwrap();
        let clean = snapshot(&session).await;
        assert!(clean.contains("(git: main, clean)"), "{clean}");
        std::fs::write(root.join("pending.txt"), "work").unwrap();
        let dirty = snapshot(&session).await;
        assert!(
            dirty.contains("(git: main, 1 uncommitted changes)"),
            "{dirty}"
        );
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::state::{Features, test_session};

    #[tokio::test]
    async fn snapshot_names_the_place_the_tools_and_the_files() {
        let mut s = test_session("bootstrap", Features::sage().without("survey").unwrap());
        std::fs::create_dir_all(s.ws.root.join("src")).unwrap();
        std::fs::write(
            s.ws.root.join("package.json"),
            r#"{"scripts": {"test": "node --test", "build": "tsc"}}"#,
        )
        .unwrap();
        std::fs::write(
            s.ws.root.join("Makefile"),
            "CC=gcc\nall: build\n\nbuild:\n\tcc x.c\n.PHONY: all\ntest: build\n\t./t\n",
        )
        .unwrap();
        std::fs::write(
            s.ws.root.join("AGENTS.md"),
            "Always run `make test` before finishing.\n",
        )
        .unwrap();

        let env = snapshot(&s).await;
        assert!(env.starts_with("<env>\ncwd: "), "{env}");
        assert!(env.contains("(not a git repository); every tool already runs here, so give paths relative to it, as command output does\n"), "{env}");
        assert!(env.contains(&format!(
            "os: {} {} · date: 20",
            std::env::consts::OS,
            std::env::consts::ARCH
        )));
        assert!(env.contains("installed: ") && env.contains("git"), "{env}");
        assert!(env.contains("files: src/  AGENTS.md  Makefile (targets: all, build, test)  package.json (scripts: test, build)"), "{env}");
        // Project instructions are part of the system prompt, so they are not said a second time here.
        assert!(
            env.ends_with("</env>") && !env.contains("make test"),
            "{env}"
        );

        // Where command output keeps its absolute paths, nothing is said about it.
        s.features = Features::sage()
            .without("survey")
            .unwrap()
            .without("short_paths")
            .unwrap();
        assert!(snapshot(&s).await.contains(
            "(not a git repository); every tool already runs here, so give paths relative to it\n"
        ));
    }
}
