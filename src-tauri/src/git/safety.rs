//! Safe operations: what a risky command would change or lose, and recovery points that
//! keep the work, committed or not, reachable so it can be brought back.
//!
//! A recovery point is a commit under `refs/grafit/recovery/`. Its tree is the working
//! tree (tracked and untracked files, ignored ones left out); the staged state is kept as
//! a second parent. Taking one never touches the index, the working tree or any branch.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::ops::ResetMode;
use super::runner::{failure_text, run, run_env, run_raw, run_raw_env};
use super::status;
use crate::error::{Error, Result};

const PREFIX: &str = "refs/grafit/recovery/";
const KEEP: usize = 50;
const LIST_CAP: usize = 50;

/// Operations whose recovery means "bring a branch back", not "restore the working tree".
const BRANCH_ONLY: [&str; 3] = ["deleteBranch", "forcePush", "removeWorkspace"];

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Operation {
    Reset { target: String, mode: ResetMode },
    Rebase { onto: String },
    Merge { source: String },
    Pull,
    Checkout { target: String },
    ForcePush,
    DeleteBranch { name: String },
}

impl Operation {
    fn id(&self) -> &'static str {
        match self {
            Operation::Reset { .. } => "reset",
            Operation::Rebase { .. } => "rebase",
            Operation::Merge { .. } => "merge",
            Operation::Pull => "pull",
            Operation::Checkout { .. } => "checkout",
            Operation::ForcePush => "forcePush",
            Operation::DeleteBranch { .. } => "deleteBranch",
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CommitLine {
    pub oid: String,
    pub subject: String,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub operation: &'static str,
    /// Commits that would no longer be on any branch or tag.
    pub lost: Vec<CommitLine>,
    /// Commits that would arrive on the current branch.
    pub incoming: Vec<CommitLine>,
    /// Commits that would be replaced by copies with new ids.
    pub rewritten: usize,
    /// Files the operation would change on disk.
    pub changed: Vec<String>,
    /// Uncommitted files the operation would overwrite or refuse to touch.
    pub at_risk: Vec<String>,
    /// Files that would end up in conflict.
    pub conflicts: Vec<String>,
    /// Worth asking about before going on.
    pub risky: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryPoint {
    pub id: String,
    pub operation: String,
    /// Seconds since the epoch.
    pub time: i64,
    pub branch: Option<String>,
    pub head: String,
    /// Uncommitted files saved in this point.
    pub files: usize,
    /// Branches this point can bring back, as (name, commit).
    pub saved: Vec<(String, String)>,
    pub branch_only: bool,
}

/// Refs and ids coming from the UI must never be parsed as options.
fn check_rev(value: &str) -> Result<()> {
    if value.is_empty() || value.starts_with('-') || value.contains(['\n', '\0']) {
        return Err(Error::Other(format!("Invalid revision: {value}")));
    }
    Ok(())
}

fn rev(repo: &Path, name: &str) -> Option<String> {
    let spec = format!("{name}^{{commit}}");
    let out = run_raw(repo, &["rev-parse", "--verify", "--quiet", &spec]).ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn need_rev(repo: &Path, name: &str) -> Result<String> {
    check_rev(name)?;
    rev(repo, name).ok_or_else(|| Error::Other(format!("Unknown revision: {name}")))
}

fn current_branch(repo: &Path) -> Option<String> {
    let out = run_raw(repo, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn commits(repo: &Path, args: &[&str]) -> Result<Vec<CommitLine>> {
    let mut all = vec!["log", "--format=%h%x1f%s"];
    all.extend_from_slice(args);
    let out = run(repo, &all)?;
    Ok(out
        .lines()
        .filter_map(|l| l.split_once('\u{1f}'))
        .map(|(oid, subject)| CommitLine {
            oid: oid.into(),
            subject: subject.into(),
        })
        .collect())
}

/// Commits reachable from `tip` that no other branch, remote or tag would keep.
/// `without` is the branch about to move or disappear.
fn orphaned(
    repo: &Path,
    tip: &str,
    keep: Option<&str>,
    without: Option<&str>,
) -> Result<Vec<CommitLine>> {
    let exclude = without.map(|b| format!("--exclude={b}"));
    let mut args = vec![tip, "--not"];
    if let Some(k) = keep {
        args.push(k);
    }
    if let Some(e) = &exclude {
        args.push(e);
    }
    args.extend(["--branches", "--remotes", "--tags", "--"]);
    commits(repo, &args)
}

fn names(repo: &Path, args: &[&str]) -> Result<Vec<String>> {
    let mut all = vec!["diff", "--name-only", "-z", "--no-renames"];
    all.extend_from_slice(args);
    all.push("--");
    let out = run(repo, &all)?;
    Ok(out
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect())
}

/// Files a merge of `source` into HEAD would leave in conflict. Empty when git is too old
/// to tell (`merge-tree --write-tree` needs 2.38).
fn conflicts_with(repo: &Path, source: &str) -> Vec<String> {
    let Ok(out) = run_raw(
        repo,
        &[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "HEAD",
            source,
        ],
    ) else {
        return Vec::new();
    };
    if out.status.code() != Some(1) {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .skip(1)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn preview(repo: &Path, operation: &Operation) -> Result<Preview> {
    let mut p = Preview {
        operation: operation.id(),
        ..Preview::default()
    };
    if rev(repo, "HEAD").is_none() {
        return Ok(p);
    }
    let dirty = status::status(repo)?.files;
    let tracked: Vec<&str> = dirty
        .iter()
        .filter(|f| f.kind != status::ChangeKind::Untracked)
        .map(|f| f.path.as_str())
        .collect();
    let untracked: Vec<&str> = dirty
        .iter()
        .filter(|f| f.kind == status::ChangeKind::Untracked)
        .map(|f| f.path.as_str())
        .collect();
    let overlap = |changed: &[String]| -> Vec<String> {
        dirty
            .iter()
            .filter(|f| changed.contains(&f.path))
            .map(|f| f.path.clone())
            .collect()
    };
    let branch = current_branch(repo);

    match operation {
        Operation::Reset { target, mode } => {
            let target = need_rev(repo, target)?;
            p.lost = orphaned(repo, "HEAD", Some(&target), branch.as_deref())?;
            if matches!(mode, ResetMode::Hard) {
                p.changed = names(repo, &["HEAD", &target])?;
                p.at_risk = tracked.iter().map(|s| s.to_string()).collect();
                // An untracked file the target also has would be overwritten.
                let there = names(repo, &["HEAD", &target])?;
                p.at_risk.extend(
                    untracked
                        .iter()
                        .filter(|u| there.iter().any(|t| t == *u))
                        .map(|s| s.to_string()),
                );
            }
            p.risky = !p.lost.is_empty() || !p.at_risk.is_empty();
        }
        Operation::Rebase { onto } => {
            check_rev(onto)?;
            let onto = need_rev(repo, onto)?;
            let range = format!("{onto}..HEAD");
            p.rewritten = commits(repo, &[&range, "--"])?.len();
            let back = format!("HEAD..{onto}");
            p.incoming = commits(repo, &[&back, "--"])?;
            // Nothing new underneath means the rebase does nothing.
            if p.incoming.is_empty() {
                p.rewritten = 0;
            }
            p.changed = names(repo, &[&format!("HEAD...{onto}")])?;
            p.at_risk = tracked.iter().map(|s| s.to_string()).collect();
            if p.rewritten > 0 {
                p.conflicts = conflicts_with(repo, &onto);
            }
            p.risky = p.rewritten > 0 || !p.at_risk.is_empty();
        }
        Operation::Merge { source } => {
            let source = need_rev(repo, source)?;
            incoming(repo, &mut p, &source, &overlap)?;
        }
        Operation::Pull => {
            if let Some(up) = rev(repo, "@{u}") {
                incoming(repo, &mut p, &up, &overlap)?;
            }
        }
        Operation::Checkout { target } => {
            let target = need_rev(repo, target)?;
            p.changed = names(repo, &["HEAD", &target])?;
            p.at_risk = overlap(&p.changed);
            // Leaving a detached HEAD forgets commits made on it.
            if branch.is_none() {
                p.lost = orphaned(repo, "HEAD", Some(&target), None)?;
            }
            p.risky = !p.at_risk.is_empty() || !p.lost.is_empty();
        }
        Operation::ForcePush => {
            if let Some(up) = rev(repo, "@{u}") {
                let range = format!("HEAD..{up}");
                p.lost = commits(repo, &[&range, "--"])?;
                let ahead = format!("{up}..HEAD");
                p.incoming = commits(repo, &[&ahead, "--"])?;
            }
            p.risky = !p.lost.is_empty();
        }
        Operation::DeleteBranch { name } => {
            need_rev(repo, name)?;
            let full = format!("refs/heads/{name}");
            // HEAD keeps its own commits even when detached.
            p.lost = orphaned(repo, &full, Some("HEAD"), Some(name))?;
            p.risky = !p.lost.is_empty();
        }
    }
    p.lost.truncate(LIST_CAP);
    p.incoming.truncate(LIST_CAP);
    p.changed.truncate(LIST_CAP * 4);
    Ok(p)
}

fn incoming(
    repo: &Path,
    p: &mut Preview,
    source: &str,
    overlap: &dyn Fn(&[String]) -> Vec<String>,
) -> Result<()> {
    let range = format!("HEAD..{source}");
    p.incoming = commits(repo, &[&range, "--"])?;
    if p.incoming.is_empty() {
        return Ok(());
    }
    p.changed = names(repo, &[&format!("HEAD...{source}")])?;
    p.at_risk = overlap(&p.changed);
    p.conflicts = conflicts_with(repo, source);
    p.risky = !p.at_risk.is_empty() || !p.conflicts.is_empty();
    Ok(())
}

// ---- recovery points --------------------------------------------------------------

fn git_dir(repo: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(
        run(repo, &["rev-parse", "--absolute-git-dir"])?.trim(),
    ))
}

/// Whether every error of `git add` is about a repository without commits. Newer git adds
/// a second line, "unable to index file", for the same folder; for any other path that line
/// means a file was not saved.
fn only_empty_repos(stderr: &str) -> bool {
    const EMPTY: &str = " does not have a commit checked out";
    let errors: Vec<&str> = stderr
        .lines()
        .filter_map(|l| l.strip_prefix("error: "))
        .collect();
    let repos: Vec<&str> = errors
        .iter()
        .filter_map(|e| e.strip_suffix(EMPTY))
        .collect();
    !repos.is_empty()
        && errors.iter().all(|e| {
            e.ends_with(EMPTY)
                || e.strip_prefix("unable to index file ")
                    .is_some_and(|path| repos.contains(&path))
        })
}

/// The whole working tree as a tree object, built in a throwaway index so the real one
/// stays as the user left it.
pub fn worktree_tree(repo: &Path) -> Result<String> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static SERIAL: AtomicU32 = AtomicU32::new(0);

    let dir = git_dir(repo)?;
    let temp = dir.join(format!(
        "grafit-index-{}-{}",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    let real = dir.join("index");
    // Starting from the real index keeps its stat cache, so unchanged files are not re-read.
    if real.exists() {
        std::fs::copy(&real, &temp)?;
        // Git compares file times with the time of the index to notice an edit made right
        // after `git add`. A copy with a newer time would hide it, and the recovery point
        // would keep the staged text instead of the edited one.
        let time = std::fs::metadata(&real)?.modified()?;
        std::fs::File::options()
            .write(true)
            .open(&temp)?
            .set_modified(time)?;
    }
    let envs = vec![(
        "GIT_INDEX_FILE".to_string(),
        temp.to_string_lossy().into_owned(),
    )];
    let tree = run_raw_env(repo, &["add", "-A", "--ignore-errors"], &envs)
        .and_then(|out| {
            // A folder with a freshly created repository inside (no commits yet) cannot be
            // added by git. That must not block every reset and rebase; anything else that
            // could not be saved still does.
            let only_empty_repos = only_empty_repos(&String::from_utf8_lossy(&out.stderr));
            if out.status.success() || only_empty_repos {
                run_env(repo, &["write-tree"], &envs)
            } else {
                Err(Error::Git(failure_text(&out)))
            }
        })
        .map(|t| t.trim().to_string());
    let _ = std::fs::remove_file(&temp);
    tree
}

/// Commits `tree` on `parents` under a fixed name, so it works without `user.name`.
pub fn commit_tree(repo: &Path, tree: &str, parents: &[&str], message: &str) -> Result<String> {
    let envs: Vec<(String, String)> = [
        ("GIT_AUTHOR_NAME", "Grafit"),
        ("GIT_AUTHOR_EMAIL", "recovery@grafit.invalid"),
        ("GIT_COMMITTER_NAME", "Grafit"),
        ("GIT_COMMITTER_EMAIL", "recovery@grafit.invalid"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let mut args = vec!["commit-tree", tree, "-m", message];
    for parent in parents {
        args.extend(["-p", parent]);
    }
    Ok(run_env(repo, &args, &envs)?.trim().to_string())
}

/// Saves the current state before `operation`. `saved` names branches to bring back later.
/// Returns `None` in a repository without commits.
pub fn snapshot(
    repo: &Path,
    operation: &str,
    saved: &[(String, String)],
) -> Result<Option<String>> {
    if !operation.chars().all(|c| c.is_ascii_alphanumeric()) || operation.is_empty() {
        return Err(Error::Other(format!("Invalid operation: {operation}")));
    }
    let Some(head) = rev(repo, "HEAD") else {
        return Ok(None);
    };
    let branch = current_branch(repo);
    let files = status::status(repo)?.files.len();
    let tree = worktree_tree(repo)?;
    // Conflicted entries cannot be written as a tree; the working tree still has them.
    let index = run(repo, &["write-tree"])
        .ok()
        .map(|t| t.trim().to_string());

    let mut parents = vec![head.clone()];
    if let Some(index) = &index {
        parents.push(commit_tree(repo, index, &[&head], "grafit index")?);
    }
    let mut message = format!(
        "grafit recovery: {operation}\n\nHead: {head}\nBranch: {}\nFiles: {files}\n",
        branch.as_deref().unwrap_or("-")
    );
    if let Some(index) = &index {
        message.push_str(&format!("Index: {index}\n"));
    }
    for (name, oid) in saved {
        message.push_str(&format!("Saved: {oid} {name}\n"));
        if !parents.contains(oid) {
            parents.push(oid.clone());
        }
    }
    let parents: Vec<&str> = parents.iter().map(String::as_str).collect();
    let commit = commit_tree(repo, &tree, &parents, &message)?;

    let mut stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    // Two points in the same millisecond must not overwrite each other.
    while rev(repo, &format!("{PREFIX}{stamp}")).is_some() {
        stamp += 1;
    }
    let id = stamp.to_string();
    run(repo, &["update-ref", &format!("{PREFIX}{id}"), &commit])?;
    prune(repo)?;
    Ok(Some(id))
}

/// Takes the recovery point that belongs to `operation`, before it runs.
pub fn guard(repo: &Path, operation: &Operation) -> Result<Option<String>> {
    let mut saved = Vec::new();
    match operation {
        Operation::DeleteBranch { name } => {
            let oid = need_rev(repo, &format!("refs/heads/{name}"))?;
            saved.push((name.clone(), oid));
        }
        Operation::ForcePush => {
            if let Some(up) = rev(repo, "@{u}") {
                let name = current_branch(repo).unwrap_or_else(|| "remote".into());
                saved.push((format!("recovered/{name}"), up));
            }
        }
        _ => {}
    }
    snapshot(repo, operation.id(), &saved)
}

fn parse_point(id: &str, time: i64, message: &str) -> Option<(RecoveryPoint, Option<String>)> {
    let operation = message
        .lines()
        .next()?
        .strip_prefix("grafit recovery: ")?
        .trim()
        .to_string();
    let field = |key: &str| {
        message
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .map(|v| v.trim().to_string())
    };
    let saved = message
        .lines()
        .filter_map(|l| l.strip_prefix("Saved: "))
        .filter_map(|l| l.split_once(' '))
        .map(|(oid, name)| (name.trim().to_string(), oid.to_string()))
        .collect();
    let point = RecoveryPoint {
        id: id.to_string(),
        branch_only: BRANCH_ONLY.contains(&operation.as_str()),
        operation,
        time,
        branch: field("Branch: ").filter(|b| b != "-"),
        head: field("Head: ")?,
        files: field("Files: ").and_then(|f| f.parse().ok()).unwrap_or(0),
        saved,
    };
    Some((point, field("Index: ")))
}

/// Recovery points, newest first.
pub fn list(repo: &Path) -> Result<Vec<RecoveryPoint>> {
    let out = run(
        repo,
        &[
            "for-each-ref",
            "--sort=-refname",
            "--format=%(refname)%1f%(committerdate:unix)%1f%(contents)%1e",
            PREFIX,
        ],
    )?;
    Ok(out
        .split('\u{1e}')
        .filter_map(|record| {
            let mut f = record.trim_start().splitn(3, '\u{1f}');
            let id = f.next()?.strip_prefix(PREFIX)?;
            let time = f.next()?.parse().ok()?;
            parse_point(id, time, f.next()?).map(|(p, _)| p)
        })
        .collect())
}

fn point_ref(id: &str) -> Result<String> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return Err(Error::Other(format!("Invalid recovery point: {id}")));
    }
    Ok(format!("{PREFIX}{id}"))
}

pub fn delete(repo: &Path, id: &str) -> Result<()> {
    run(repo, &["update-ref", "-d", &point_ref(id)?])?;
    Ok(())
}

fn prune(repo: &Path) -> Result<()> {
    let out = run(
        repo,
        &[
            "for-each-ref",
            "--sort=-refname",
            "--format=%(refname)",
            PREFIX,
        ],
    )?;
    for name in out.lines().skip(KEEP) {
        run(repo, &["update-ref", "-d", name])?;
    }
    Ok(())
}

/// Brings back what a point saved. The current state is saved first, so a restore can be
/// undone the same way. Returns the branches that were (re)created.
pub fn restore(repo: &Path, id: &str) -> Result<Vec<String>> {
    let name = point_ref(id)?;
    let message = run(repo, &["log", "-1", "--format=%B", &name, "--"])?;
    let (point, index) = parse_point(id, 0, &message)
        .ok_or_else(|| Error::Other("Unreadable recovery point".into()))?;

    if point.branch_only {
        let mut created = Vec::new();
        for (branch, oid) in &point.saved {
            let mut candidate = branch.clone();
            let mut n = 2;
            while let Some(existing) = rev(repo, &format!("refs/heads/{candidate}")) {
                if existing == *oid {
                    break;
                }
                candidate = format!("{branch}-{n}");
                n += 1;
            }
            if rev(repo, &format!("refs/heads/{candidate}")).is_none() {
                run(repo, &["branch", &candidate, oid])?;
            }
            created.push(candidate);
        }
        return Ok(created);
    }

    // Keep the point itself in reach even if saving the current state prunes old ones.
    let commit = need_rev(repo, &name)?;
    let tree = run(repo, &["rev-parse", &format!("{commit}^{{tree}}")])?;
    snapshot(repo, "restore", &[])?;
    // An unfinished merge or rebase would otherwise survive the restore.
    let _ = super::ops::abort_operation(repo);

    match &point.branch {
        Some(branch) => {
            run(
                repo,
                &["checkout", "-q", "-f", "-B", branch, &point.head, "--"],
            )?;
        }
        None => {
            run(
                repo,
                &["checkout", "-q", "-f", "--detach", &point.head, "--"],
            )?;
        }
    }
    run(repo, &["read-tree", "--reset", "-u", tree.trim()])?;
    match index {
        Some(index) => run(repo, &["read-tree", &index])?,
        None => run(repo, &["reset", "-q"])?,
    };
    let _ = run_raw(repo, &["update-index", "-q", "--refresh"]);
    Ok(point.branch.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        run(p, &["init", "-q", "-b", "main"]).unwrap();
        run(p, &["config", "user.name", "T"]).unwrap();
        run(p, &["config", "user.email", "t@x"]).unwrap();
        run(p, &["config", "commit.gpgsign", "false"]).unwrap();
        run(p, &["config", "core.autocrlf", "false"]).unwrap();
        commit(p, "a.txt", "one\n", "first");
        dir
    }

    fn commit(p: &Path, file: &str, text: &str, msg: &str) {
        fs::write(p.join(file), text).unwrap();
        run(p, &["add", "-A"]).unwrap();
        run(p, &["commit", "-q", "-m", msg]).unwrap();
    }

    fn read(p: &Path, file: &str) -> String {
        fs::read_to_string(p.join(file)).unwrap()
    }

    #[test]
    fn an_edit_right_after_staging_is_saved() {
        let d = repo();
        let p = d.path();
        // Same length, same moment: git tells the two apart only by the time of the index.
        for i in 0..20 {
            fs::write(p.join("a.txt"), format!("staged {i:02}\n")).unwrap();
            run(p, &["add", "a.txt"]).unwrap();
            fs::write(p.join("a.txt"), format!("edited {i:02}\n")).unwrap();
            let tree = worktree_tree(p).unwrap();
            let saved = run(p, &["show", &format!("{tree}:a.txt")]).unwrap();
            assert_eq!(saved, format!("edited {i:02}\n"));
        }
    }

    #[test]
    fn only_errors_about_empty_repositories_are_ignored() {
        let old = "error: 'inner/' does not have a commit checked out";
        let new = format!("{old}\nerror: unable to index file 'inner/'");
        assert!(only_empty_repos(old));
        assert!(only_empty_repos(&new));
        assert!(!only_empty_repos(&format!(
            "{new}\nerror: unable to index file 'secret.txt'"
        )));
        assert!(!only_empty_repos("error: unable to index file 'a.txt'"));
        assert!(!only_empty_repos(""));
    }

    #[test]
    fn an_empty_repository_inside_does_not_block_a_snapshot() {
        let d = repo();
        let p = d.path();
        fs::create_dir(p.join("inner")).unwrap();
        run(&p.join("inner"), &["init", "-q"]).unwrap();
        fs::write(p.join("new.txt"), "n\n").unwrap();
        let id = snapshot(p, "reset", &[]).unwrap().unwrap();
        let saved = run(p, &["ls-tree", "--name-only", &format!("{PREFIX}{id}")]).unwrap();
        assert!(saved.contains("new.txt"));
    }

    #[test]
    fn hard_reset_is_previewed_and_fully_undone() {
        let d = repo();
        let p = d.path();
        commit(p, "b.txt", "two\n", "second");
        fs::write(p.join("a.txt"), "staged\n").unwrap();
        run(p, &["add", "a.txt"]).unwrap();
        fs::write(p.join("a.txt"), "edited\n").unwrap();
        fs::write(p.join("new.txt"), "untracked\n").unwrap();

        let op = Operation::Reset {
            target: "HEAD~1".into(),
            mode: ResetMode::Hard,
        };
        let preview = preview(p, &op).unwrap();
        assert!(preview.risky);
        assert_eq!(preview.lost.len(), 1);
        assert_eq!(preview.lost[0].subject, "second");
        assert_eq!(preview.at_risk, ["a.txt"]);
        assert_eq!(preview.changed, ["b.txt"]);

        let id = guard(p, &op).unwrap().unwrap();
        // Saving changes nothing.
        assert_eq!(read(p, "a.txt"), "edited\n");
        assert_eq!(run(p, &["show", ":a.txt"]).unwrap(), "staged\n");

        super::super::ops::reset(p, "HEAD~1", ResetMode::Hard).unwrap();
        assert_eq!(read(p, "a.txt"), "one\n");
        assert!(!p.join("b.txt").exists());

        let points = list(p).unwrap();
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].operation, "reset");
        assert_eq!(points[0].branch.as_deref(), Some("main"));
        assert_eq!(points[0].files, 2);

        restore(p, &id).unwrap();
        assert_eq!(read(p, "a.txt"), "edited\n");
        assert_eq!(read(p, "b.txt"), "two\n");
        assert_eq!(read(p, "new.txt"), "untracked\n");
        assert_eq!(run(p, &["show", ":a.txt"]).unwrap(), "staged\n");
        let status = run(p, &["status", "--porcelain"]).unwrap();
        assert!(status.contains("?? new.txt"), "{status}");
        assert_eq!(
            run(p, &["log", "-1", "--format=%s"]).unwrap().trim(),
            "second"
        );
        // The state before the restore was saved too.
        assert_eq!(list(p).unwrap().len(), 2);
    }

    #[test]
    fn a_deleted_branch_comes_back() {
        let d = repo();
        let p = d.path();
        run(p, &["switch", "-q", "-c", "feature/x"]).unwrap();
        commit(p, "f.txt", "f\n", "feature work");
        run(p, &["switch", "-q", "main"]).unwrap();
        let op = Operation::DeleteBranch {
            name: "feature/x".into(),
        };
        let pre = preview(p, &op).unwrap();
        assert!(pre.risky);
        assert_eq!(pre.lost[0].subject, "feature work");
        let id = guard(p, &op).unwrap().unwrap();
        run(p, &["branch", "-D", "feature/x"]).unwrap();
        assert_eq!(restore(p, &id).unwrap(), ["feature/x"]);
        assert_eq!(
            run(p, &["log", "-1", "--format=%s", "feature/x"])
                .unwrap()
                .trim(),
            "feature work"
        );
        // Restoring again finds the branch already there.
        assert_eq!(restore(p, &id).unwrap(), ["feature/x"]);
    }

    #[test]
    fn merge_preview_lists_incoming_commits_and_conflicts() {
        let d = repo();
        let p = d.path();
        run(p, &["switch", "-q", "-c", "other"]).unwrap();
        commit(p, "a.txt", "theirs\n", "theirs");
        run(p, &["switch", "-q", "main"]).unwrap();
        commit(p, "a.txt", "ours\n", "ours");
        let pre = preview(
            p,
            &Operation::Merge {
                source: "other".into(),
            },
        )
        .unwrap();
        assert_eq!(pre.incoming.len(), 1);
        assert_eq!(pre.changed, ["a.txt"]);
        assert_eq!(pre.conflicts, ["a.txt"]);
        assert!(pre.risky);
        // A branch that brings nothing is not worth a question.
        let none = preview(
            p,
            &Operation::Merge {
                source: "HEAD".into(),
            },
        )
        .unwrap();
        assert!(!none.risky);
    }

    #[test]
    fn points_stay_out_of_history_and_bad_ids_are_refused() {
        let d = repo();
        let p = d.path();
        fs::write(p.join("a.txt"), "x\n").unwrap();
        let id = snapshot(p, "manual", &[]).unwrap().unwrap();
        let log = super::super::history::log(p, 50, 0).unwrap();
        assert_eq!(log.len(), 1);
        assert!(delete(p, "../../heads/main").is_err());
        assert!(restore(p, "1;rm").is_err());
        delete(p, &id).unwrap();
        assert!(list(p).unwrap().is_empty());
    }
}
