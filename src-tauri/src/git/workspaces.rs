//! Task workspaces: one worktree and branch per task, so a coding agent (or a person) can
//! work on it without touching the main checkout. Changes are compared with the commit
//! the task started from and taken back as files, hunks or commits.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::history::{DIFF_LIMIT, Diff};
use super::runner::{literal, run, run_limited, run_raw, run_with_stdin};
use super::{safety, status};
use crate::error::{Error, Result};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangedFile {
    pub path: String,
    /// A, M, D or T as `git diff --name-status` reports it.
    pub status: char,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub name: String,
    pub branch: String,
    pub path: String,
    /// The branch or commit the task started from.
    pub base: String,
    /// Commits made in the workspace.
    pub commits: Vec<safety::CommitLine>,
    /// Everything that differs from the start, committed or not.
    pub files: Vec<ChangedFile>,
    /// Files with changes that are not committed.
    pub uncommitted: usize,
    /// The folder is still there.
    pub present: bool,
}

/// A branch-safe form of a task name.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.truncate(
        out.char_indices()
            .nth(40)
            .map(|(i, _)| i)
            .unwrap_or(out.len()),
    );
    out.trim_end_matches('-').to_string()
}

/// Where workspaces of `repo` live: next to it, never inside it.
fn root(repo: &Path) -> Result<PathBuf> {
    let name = repo
        .file_name()
        .ok_or_else(|| Error::Other("Cannot tell the repository's folder".into()))?
        .to_string_lossy();
    let parent = repo
        .parent()
        .ok_or_else(|| Error::Other("The repository has no parent folder".into()))?;
    Ok(parent.join(format!("{name}.workspaces")))
}

/// Folders of linked worktrees by branch name.
fn folders(repo: &Path) -> Result<Vec<(String, PathBuf)>> {
    let out = run(repo, &["worktree", "list", "--porcelain"])?;
    let mut all = Vec::new();
    let mut path = None;
    for line in out.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(p));
        } else if let Some(b) = line.strip_prefix("branch refs/heads/")
            && let Some(p) = path.take()
        {
            all.push((b.to_string(), p));
        }
    }
    Ok(all)
}

fn setting(repo: &Path, branch: &str, key: &str) -> Option<String> {
    let out = run_raw(
        repo,
        &["config", "--get", &format!("branch.{branch}.{key}")],
    )
    .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

struct Found {
    branch: String,
    base: String,
    name: String,
    dir: Option<PathBuf>,
}

fn found(repo: &Path) -> Result<Vec<Found>> {
    let out = run_raw(
        repo,
        &[
            "config",
            "--name-only",
            "--get-regexp",
            "^branch\\..*\\.grafitbase$",
        ],
    )?;
    let folders = folders(repo)?;
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|key| {
            let branch = key
                .strip_prefix("branch.")?
                .strip_suffix(".grafitbase")?
                .to_string();
            let base = setting(repo, &branch, "grafitbase")?;
            let name = setting(repo, &branch, "grafittask").unwrap_or_else(|| branch.clone());
            let dir = folders
                .iter()
                .find(|(b, _)| *b == branch)
                .map(|(_, p)| p.clone())
                .filter(|p| p.is_dir());
            Some(Found {
                branch,
                base,
                name,
                dir,
            })
        })
        .collect())
}

fn one(repo: &Path, branch: &str) -> Result<Found> {
    found(repo)?
        .into_iter()
        .find(|f| f.branch == branch)
        .ok_or_else(|| Error::Other(format!("No workspace for {branch}")))
}

/// The folder of a workspace, for running commands in it.
pub fn folder(repo: &Path, branch: &str) -> Result<PathBuf> {
    one(repo, branch)?
        .dir
        .ok_or_else(|| Error::Other("The workspace folder is gone".into()))
}

pub fn create(repo: &Path, name: &str, base: &str) -> Result<Workspace> {
    let slug = slug(name);
    if slug.is_empty() {
        return Err(Error::Other("Give the task a name".into()));
    }
    if base.is_empty() || base.starts_with('-') {
        return Err(Error::Other(format!("Invalid start point: {base}")));
    }
    let start = run(
        repo,
        &["rev-parse", "--verify", &format!("{base}^{{commit}}")],
    )?;
    let start = start.trim();
    let root = root(repo)?;
    let mut branch = format!("task/{slug}");
    let mut dir = root.join(&slug);
    let mut n = 2;
    while dir.exists()
        || run_raw(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ],
        )?
        .status
        .success()
    {
        branch = format!("task/{slug}-{n}");
        dir = root.join(format!("{slug}-{n}"));
        n += 1;
    }
    std::fs::create_dir_all(&root)?;
    let dir_text = dir.to_string_lossy().into_owned();
    run(
        repo,
        &["worktree", "add", "-q", "-b", &branch, &dir_text, start],
    )?;
    run(
        repo,
        &["config", &format!("branch.{branch}.grafitbase"), start],
    )?;
    let title: String = name.trim().chars().filter(|c| !c.is_control()).collect();
    run(
        repo,
        &["config", &format!("branch.{branch}.grafittask"), &title],
    )?;
    describe(repo, one(repo, &branch)?)
}

/// The tree with everything in the workspace now, committed or not.
fn current_tree(repo: &Path, found: &Found) -> Result<String> {
    match &found.dir {
        Some(dir) => safety::worktree_tree(dir),
        None => Ok(run(
            repo,
            &[
                "rev-parse",
                &format!("refs/heads/{}^{{tree}}", found.branch),
            ],
        )?
        .trim()
        .to_string()),
    }
}

fn describe(repo: &Path, f: Found) -> Result<Workspace> {
    let range = format!("{}..refs/heads/{}", f.base, f.branch);
    let commits = run(repo, &["log", "--format=%h%x1f%s", &range, "--"])?
        .lines()
        .filter_map(|l| l.split_once('\u{1f}'))
        .map(|(oid, subject)| safety::CommitLine {
            oid: oid.into(),
            subject: subject.into(),
        })
        .collect();
    let tree = current_tree(repo, &f)?;
    let out = run(
        repo,
        &[
            "diff",
            "--name-status",
            "--no-renames",
            "-z",
            &f.base,
            &tree,
            "--",
        ],
    )?;
    let mut fields = out.split('\0');
    let mut files = Vec::new();
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        files.push(ChangedFile {
            path: path.to_string(),
            status: status.chars().next().unwrap_or('M'),
        });
    }
    let uncommitted = match &f.dir {
        Some(dir) => status::status(dir)?.files.len(),
        None => 0,
    };
    Ok(Workspace {
        present: f.dir.is_some(),
        path: f
            .dir
            .map(|d| d.to_string_lossy().into_owned())
            .unwrap_or_default(),
        name: f.name,
        branch: f.branch,
        base: f.base,
        commits,
        files,
        uncommitted,
    })
}

pub fn list(repo: &Path) -> Result<Vec<Workspace>> {
    found(repo)?
        .into_iter()
        .filter(|f| {
            // A branch deleted by hand leaves its settings behind.
            run_raw(
                repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{}", f.branch),
                ],
            )
            .is_ok_and(|o| o.status.success())
        })
        .map(|f| describe(repo, f))
        .collect()
}

/// What one file looks like compared with the start of the task.
pub fn diff(repo: &Path, branch: &str, file: &str) -> Result<Diff> {
    let f = one(repo, branch)?;
    let tree = current_tree(repo, &f)?;
    let (text, cut) = run_limited(
        repo,
        &[
            "diff",
            "--no-ext-diff",
            "--no-renames",
            &f.base,
            &tree,
            "--",
            &literal(file),
        ],
        DIFF_LIMIT,
    )?;
    Ok(Diff::new(text, cut))
}

/// Brings the workspace's version of `files` into the main checkout as uncommitted
/// changes, merging with what is there. A recovery point is taken first.
pub fn take(repo: &Path, branch: &str, files: &[String]) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let f = one(repo, branch)?;
    let tree = current_tree(repo, &f)?;
    let mut args = vec![
        "diff",
        "--no-ext-diff",
        "--binary",
        "--full-index",
        "--no-renames",
        f.base.as_str(),
        tree.as_str(),
        "--",
    ];
    let specs: Vec<String> = files.iter().map(|f| literal(f)).collect();
    args.extend(specs.iter().map(String::as_str));
    let output = run_raw(repo, &args)?;
    if !output.status.success() {
        return Err(Error::Git(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    if output.stdout.is_empty() {
        return Ok(());
    }
    safety::snapshot(repo, "takeFiles", &[])?;
    run_with_stdin(
        repo,
        &["apply", "--3way", "--whitespace=nowarn"],
        &output.stdout,
    )?;
    Ok(())
}

/// Removes the folder and, if asked, the branch. Work in it can be brought back from the
/// recovery point, as a branch.
pub fn remove(repo: &Path, branch: &str, delete_branch: bool) -> Result<()> {
    let f = one(repo, branch)?;
    let tip = run(repo, &["rev-parse", &format!("refs/heads/{branch}")])?;
    let tip = tip.trim().to_string();
    let tree = current_tree(repo, &f)?;
    let tip_tree = run(repo, &["rev-parse", &format!("{tip}^{{tree}}")])?;
    let work = if tree != tip_tree.trim() {
        safety::commit_tree(repo, &tree, &[&tip], "Uncommitted work of the task")?
    } else {
        tip.clone()
    };
    let unmerged = !run_raw(repo, &["merge-base", "--is-ancestor", &work, "HEAD"])?
        .status
        .success();
    if unmerged {
        safety::snapshot(repo, "removeWorkspace", &[(branch.to_string(), work)])?;
    }
    if let Some(dir) = &f.dir {
        let dir = dir.to_string_lossy().into_owned();
        run(repo, &["worktree", "remove", "--force", &dir])?;
    } else {
        run(repo, &["worktree", "prune"])?;
    }
    if delete_branch {
        // Removes the task's settings along with the branch.
        run(repo, &["branch", "-D", branch])?;
    } else {
        for key in ["grafitbase", "grafittask"] {
            run(
                repo,
                &["config", "--unset", &format!("branch.{branch}.{key}")],
            )?;
        }
    }
    // Leave no empty folder behind.
    if let Ok(root) = root(repo) {
        let _ = std::fs::remove_dir(root);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn repo() -> (tempfile::TempDir, PathBuf) {
        let outer = tempfile::tempdir().unwrap();
        let p = outer.path().join("app");
        fs::create_dir(&p).unwrap();
        run(&p, &["init", "-q", "-b", "main"]).unwrap();
        run(&p, &["config", "user.name", "T"]).unwrap();
        run(&p, &["config", "user.email", "t@x"]).unwrap();
        run(&p, &["config", "commit.gpgsign", "false"]).unwrap();
        run(&p, &["config", "core.autocrlf", "false"]).unwrap();
        fs::write(p.join("a.txt"), "one\n").unwrap();
        run(&p, &["add", "."]).unwrap();
        run(&p, &["commit", "-q", "-m", "init"]).unwrap();
        (outer, p)
    }

    #[test]
    fn names_become_branch_names() {
        assert_eq!(slug("  Fix login: OAuth (v2)! "), "fix-login-oauth-v2");
        assert_eq!(slug("Поиск по файлам"), "поиск-по-файлам");
        assert_eq!(slug("!!!"), "");
        assert!(slug(&"x".repeat(90)).len() <= 40);
    }

    #[test]
    fn work_is_followed_taken_back_and_removable() {
        let (_outer, p) = repo();
        let ws = create(&p, "Add search", "HEAD").unwrap();
        assert_eq!(ws.branch, "task/add-search");
        assert!(ws.present && ws.files.is_empty());
        let dir = PathBuf::from(&ws.path);
        assert!(!dir.starts_with(&p));

        fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        run(&dir, &["commit", "-q", "-am", "extend a"]).unwrap();
        fs::write(dir.join("new.txt"), "new\n").unwrap();

        let ws = list(&p).unwrap().remove(0);
        assert_eq!(ws.name, "Add search");
        assert_eq!(ws.commits.len(), 1);
        assert_eq!(ws.uncommitted, 1);
        let mut paths: Vec<&str> = ws.files.iter().map(|f| f.path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(paths, ["a.txt", "new.txt"]);
        assert!(
            diff(&p, &ws.branch, "new.txt")
                .unwrap()
                .text
                .contains("+new")
        );

        take(&p, &ws.branch, &["new.txt".into()]).unwrap();
        assert_eq!(fs::read_to_string(p.join("new.txt")).unwrap(), "new\n");
        assert_eq!(fs::read_to_string(p.join("a.txt")).unwrap(), "one\n");

        remove(&p, &ws.branch, true).unwrap();
        assert!(!dir.exists());
        assert!(list(&p).unwrap().is_empty());
        let point = safety::list(&p)
            .unwrap()
            .into_iter()
            .find(|r| r.operation == "removeWorkspace")
            .unwrap();
        assert_eq!(safety::restore(&p, &point.id).unwrap(), ["task/add-search"]);
        // Both the commit and the uncommitted file are on the recovered branch.
        assert_eq!(
            run(&p, &["show", "task/add-search:new.txt"]).unwrap(),
            "new\n"
        );
    }
}
