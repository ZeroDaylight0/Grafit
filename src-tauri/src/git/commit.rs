use std::path::Path;

use serde::{Deserialize, Serialize};

use super::ops::{in_head, on_disk, stage};
use super::runner::{pathspec, run, run_with_stdin};
use crate::error::{Error, Result};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitPlan {
    pub message: String,
    pub description: Option<String>,
    pub files: Vec<String>,
    /// Replace the last commit instead of adding a new one.
    #[serde(default)]
    pub amend: bool,
    /// Commit exactly what is staged (hunks staged in the diff view) and ignore `files`.
    #[serde(default)]
    pub staged_only: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitResult {
    pub oid: String,
    pub message: String,
    pub files: usize,
}

/// A commit of chosen files is impossible in the middle of a merge or cherry-pick, and
/// staging a file that still has conflict markers would mark it as resolved. Both are
/// refused before anything is staged.
fn check_unfinished(repo: &Path, files: &[String]) -> Result<()> {
    let state = super::advanced::operation_state(repo)?;
    if state.conflicts.iter().any(|c| files.contains(c)) {
        return Err(Error::Other(
            "Some of these files still have conflicts. Resolve them first.".into(),
        ));
    }
    let git_dir = run(repo, &["rev-parse", "--absolute-git-dir"])?;
    let git_dir = Path::new(git_dir.trim());
    if git_dir.join("MERGE_HEAD").exists() || git_dir.join("CHERRY_PICK_HEAD").exists() {
        return Err(Error::Other(
            "A merge or another operation is not finished yet. Continue or abort it first.".into(),
        ));
    }
    Ok(())
}

/// Stages exactly `plan.files` (including deletions) and commits only them,
/// leaving anything else the user had staged untouched.
pub fn commit_one(repo: &Path, plan: &CommitPlan) -> Result<CommitResult> {
    let message = plan.message.trim();
    if message.is_empty() {
        return Err(Error::Other("Commit message is empty".into()));
    }
    if plan.staged_only {
        let mut args = vec!["commit", "-m", message];
        let description = plan.description.as_deref().map(str::trim).unwrap_or("");
        if !description.is_empty() {
            args.extend(["-m", description]);
        }
        if plan.amend {
            args.push("--amend");
        }
        run(repo, &args)?;
        let oid = run(repo, &["rev-parse", "HEAD"])?.trim().to_string();
        let n = run(repo, &["show", "--name-only", "--format=", "HEAD"])?
            .lines()
            .filter(|l| !l.is_empty())
            .count();
        return Ok(CommitResult {
            oid,
            message: message.to_string(),
            files: n,
        });
    }
    if plan.files.is_empty() && !plan.amend {
        return Err(Error::Other("No files selected for the commit".into()));
    }

    if !plan.files.is_empty() {
        check_unfinished(repo, &plan.files)?;
    }
    stage(repo, &plan.files)?;
    // A file that was added and then deleted without ever being committed is gone from the
    // index now; git would reject the whole commit because of it.
    let (present, missing): (Vec<String>, Vec<String>) =
        plan.files.iter().cloned().partition(|f| on_disk(repo, f));
    let mut files = present;
    files.extend(in_head(repo, &missing)?);
    if files.is_empty() && !plan.files.is_empty() {
        return Err(Error::Other("No files selected for the commit".into()));
    }
    let spec = pathspec(&files);

    let mut args = vec!["commit", "-m", message];
    let description = plan.description.as_deref().map(str::trim).unwrap_or("");
    if !description.is_empty() {
        args.extend(["-m", description]);
    }
    if plan.amend {
        args.push("--amend");
    }
    if files.is_empty() {
        // Amend only the message.
        args.push("--only");
        run(repo, &args)?;
    } else {
        args.extend(["--pathspec-from-file=-", "--pathspec-file-nul"]);
        run_with_stdin(repo, &args, &spec)?;
    }

    let oid = run(repo, &["rev-parse", "HEAD"])?.trim().to_string();
    Ok(CommitResult {
        oid,
        message: message.to_string(),
        files: files.len(),
    })
}

/// Runs several commits in order; stops at the first failure and reports what landed.
pub fn commit_many(repo: &Path, plans: &[CommitPlan]) -> Result<Vec<CommitResult>> {
    let mut done = Vec::with_capacity(plans.len());
    for (i, plan) in plans.iter().enumerate() {
        match commit_one(repo, plan) {
            Ok(r) => done.push(r),
            Err(e) => {
                return Err(Error::Other(format!(
                    "Commit {} of {} failed ({} done): {e}",
                    i + 1,
                    plans.len(),
                    done.len()
                )));
            }
        }
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "-b", "main"]).unwrap();
        run(dir.path(), &["config", "user.name", "Test"]).unwrap();
        run(dir.path(), &["config", "user.email", "test@example.com"]).unwrap();
        run(dir.path(), &["config", "commit.gpgsign", "false"]).unwrap();
        dir
    }

    fn plan(message: &str, files: &[&str]) -> CommitPlan {
        CommitPlan {
            amend: false,
            staged_only: false,
            message: message.into(),
            description: None,
            files: files.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn commits_only_selected_files_in_separate_commits() {
        let dir = repo();
        let p = dir.path();
        fs::create_dir(p.join("src")).unwrap();
        fs::write(p.join("a.txt"), "a").unwrap();
        fs::write(p.join("src/b.txt"), "b").unwrap();
        fs::write(p.join("left out.txt"), "c").unwrap();

        let done = commit_many(
            p,
            &[plan("init: a", &["a.txt"]), plan("feat: b", &["src/b.txt"])],
        )
        .unwrap();
        assert_eq!(done.len(), 2);

        let log = run(p, &["log", "--format=%s"]).unwrap();
        assert_eq!(log.lines().collect::<Vec<_>>(), vec!["feat: b", "init: a"]);
        let status = run(p, &["status", "--porcelain", "-z"]).unwrap();
        assert_eq!(status, "?? left out.txt\0");
    }

    #[test]
    fn commits_deletions() {
        let dir = repo();
        let p = dir.path();
        fs::write(p.join("old.txt"), "x").unwrap();
        commit_one(p, &plan("add", &["old.txt"])).unwrap();
        fs::remove_file(p.join("old.txt")).unwrap();
        commit_one(p, &plan("remove", &["old.txt"])).unwrap();
        assert!(
            run(p, &["status", "--porcelain"])
                .unwrap()
                .trim()
                .is_empty()
        );
    }

    #[test]
    fn special_names_do_not_pull_in_other_files() {
        let dir = repo();
        let p = dir.path();
        for f in ["[ab].txt", "a.txt"] {
            fs::write(p.join(f), "1").unwrap();
        }
        run(p, &["add", "."]).unwrap();
        run(p, &["commit", "-m", "init"]).unwrap();
        for f in ["[ab].txt", "a.txt"] {
            fs::write(p.join(f), "changed").unwrap();
        }
        commit_one(p, &plan("route", &["[ab].txt"])).unwrap();
        let names = run(p, &["show", "--name-only", "--format=", "HEAD"]).unwrap();
        assert_eq!(names.trim(), "[ab].txt");
        assert_eq!(run(p, &["status", "--porcelain"]).unwrap(), " M a.txt\n");
    }

    #[test]
    fn commits_changes_already_staged_as_deleted_or_renamed() {
        let dir = repo();
        let p = dir.path();
        fs::write(p.join("old.txt"), "old\n").unwrap();
        fs::write(p.join("name.txt"), "one\ntwo\nthree\n").unwrap();
        commit_one(p, &plan("add", &["old.txt", "name.txt"])).unwrap();
        run(p, &["rm", "-q", "old.txt"]).unwrap();
        run(p, &["mv", "name.txt", "renamed.txt"]).unwrap();
        // Added to the index, then deleted: nothing to commit, and no reason to fail.
        fs::write(p.join("gone.txt"), "x").unwrap();
        run(p, &["add", "gone.txt"]).unwrap();
        fs::remove_file(p.join("gone.txt")).unwrap();

        let files = ["old.txt", "renamed.txt", "name.txt", "gone.txt"];
        commit_one(p, &plan("tidy", &files)).unwrap();
        assert_eq!(run(p, &["status", "--porcelain"]).unwrap(), "");
        assert_eq!(run(p, &["ls-files"]).unwrap(), "renamed.txt\n");
    }

    #[test]
    fn a_conflicted_file_is_not_marked_resolved_by_a_failed_commit() {
        let dir = repo();
        let p = dir.path();
        let save = |text: &str| {
            fs::write(p.join("a.txt"), text).unwrap();
            commit_one(p, &plan(text.trim(), &["a.txt"])).unwrap();
        };
        save("base\n");
        run(p, &["switch", "-q", "-c", "side"]).unwrap();
        save("side\n");
        run(p, &["switch", "-q", "main"]).unwrap();
        save("main\n");
        let e = run(p, &["merge", "side"]).unwrap_err();
        assert!(e.to_string().contains("CONFLICT"), "{e}");

        assert!(commit_one(p, &plan("oops", &["a.txt"])).is_err());
        let state = super::super::advanced::operation_state(p).unwrap();
        assert_eq!(state.conflicts, ["a.txt"]);
        fs::write(p.join("b.txt"), "b").unwrap();
        assert!(commit_one(p, &plan("other", &["b.txt"])).is_err());

        fs::write(p.join("a.txt"), "both\n").unwrap();
        run(p, &["add", "a.txt"]).unwrap();
        super::super::advanced::continue_operation(p).unwrap();
        let message = run(p, &["log", "-1", "--format=%B"]).unwrap();
        assert_eq!(message.trim(), "Merge branch 'side'");
    }

    #[test]
    fn rejects_empty_message() {
        let dir = repo();
        assert!(commit_one(dir.path(), &plan("  ", &["a"])).is_err());
    }
}
