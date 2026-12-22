//! Everyday operations beyond committing: staging, discarding, undo, revert,
//! cherry-pick, reset, tags, stash actions and remotes.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::history::{DIFF_LIMIT, Diff};
use super::runner::{literal, pathspec, run, run_limited_ok, run_raw, run_with_stdin};
use crate::error::{Error, Result};

/// Object ids and refs coming from the UI must never be parsed as options.
fn check_arg(value: &str, what: &str) -> Result<()> {
    if value.is_empty() || value.starts_with('-') || value.contains(['\n', '\0']) {
        return Err(Error::Other(format!("Invalid {what}: {value}")));
    }
    Ok(())
}

/// Whether the path exists in the working tree (a dangling symlink counts).
pub(crate) fn on_disk(repo: &Path, file: &str) -> bool {
    std::fs::symlink_metadata(repo.join(file)).is_ok()
}

/// The given paths that the last commit has.
pub(crate) fn in_head(repo: &Path, files: &[String]) -> Result<Vec<String>> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let input: String = files.iter().map(|f| format!("HEAD:{f}\n")).collect();
    let out = run_with_stdin(repo, &["cat-file", "--batch-check"], input.as_bytes())?;
    Ok(files
        .iter()
        .zip(out.lines())
        .filter(|(_, line)| !line.ends_with(" missing"))
        .map(|(f, _)| f.clone())
        .collect())
}

pub fn stage(repo: &Path, files: &[String]) -> Result<()> {
    let (present, missing): (Vec<&String>, Vec<&String>) =
        files.iter().partition(|f| on_disk(repo, f));
    if !present.is_empty() {
        run_with_stdin(
            repo,
            &["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"],
            &pathspec(&present),
        )?;
    }
    if !missing.is_empty() {
        // `git add` fails on a file whose deletion is staged already (`git rm`, `git mv`):
        // it is neither in the index nor on disk. `update-index` takes that as done.
        let mut paths = Vec::new();
        for f in &missing {
            paths.extend_from_slice(f.as_bytes());
            paths.push(0);
        }
        run_with_stdin(repo, &["update-index", "--remove", "-z", "--stdin"], &paths)?;
    }
    Ok(())
}

pub fn unstage(repo: &Path, files: &[String]) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let unborn = !run_raw(repo, &["rev-parse", "--verify", "--quiet", "HEAD"])?
        .status
        .success();
    let args: &[&str] = if unborn {
        &[
            "rm",
            "--cached",
            "-r",
            "-q",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ]
    } else {
        &[
            "restore",
            "--staged",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ]
    };
    run_with_stdin(repo, args, &pathspec(files))?;
    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscardItem {
    pub path: String,
    pub untracked: bool,
}

/// Throws away local changes. Untracked files are deleted, tracked files go back to HEAD.
pub fn discard(repo: &Path, items: &[DiscardItem]) -> Result<()> {
    let (untracked, tracked): (Vec<_>, Vec<_>) = items.iter().partition(|i| i.untracked);
    let tracked: Vec<String> = tracked.into_iter().map(|i| i.path.clone()).collect();
    let untracked: Vec<String> = untracked.into_iter().map(|i| i.path.clone()).collect();
    if !tracked.is_empty() {
        let has_head = run_raw(repo, &["rev-parse", "--verify", "--quiet", "HEAD"])?
            .status
            .success();
        // Before the first commit there is no HEAD to restore from: every tracked change is
        // a new file in the index, and discarding it means removing it from both.
        let args: &[&str] = if has_head {
            &[
                "restore",
                "--source=HEAD",
                "--staged",
                "--worktree",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ]
        } else {
            &[
                "rm",
                "-f",
                "-r",
                "-q",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ]
        };
        run_with_stdin(repo, args, &pathspec(&tracked))?;
    }
    for f in &untracked {
        // The paths follow "--", so a file named "-x" is a path, not an option.
        if f.is_empty() || f.contains(['\n', '\0']) {
            return Err(Error::Other(format!("Invalid path: {f}")));
        }
    }
    // `git clean` has no --pathspec-from-file: pass the paths in batches that stay well
    // under the Windows command line limit, instead of one git process per file.
    let mut batch: Vec<&str> = Vec::new();
    let mut len = 0;
    for f in &untracked {
        if !batch.is_empty() && (len + f.len() > 16_000 || batch.len() >= 200) {
            clean_paths(repo, &batch)?;
            batch.clear();
            len = 0;
        }
        len += f.len() + 3;
        batch.push(f);
    }
    if !batch.is_empty() {
        clean_paths(repo, &batch)?;
    }
    Ok(())
}

fn clean_paths(repo: &Path, files: &[&str]) -> Result<()> {
    let mut args = vec!["clean", "-f", "-q", "--"];
    let files: Vec<String> = files.iter().map(|f| literal(f)).collect();
    args.extend(files.iter().map(String::as_str));
    run(repo, &args)?;
    Ok(())
}

/// Diff of a pending change against HEAD (or the empty tree for new files).
pub fn worktree_diff(repo: &Path, file: &str, untracked: bool, full: bool) -> Result<Diff> {
    let limit = if full { usize::MAX } else { DIFF_LIMIT };
    let (text, truncated) = if untracked {
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        run_limited_ok(
            repo,
            &["diff", "--no-ext-diff", "--no-index", "--", null, file],
            limit,
            &[0, 1],
        )?
    } else {
        let has_head = run_raw(repo, &["rev-parse", "--verify", "--quiet", "HEAD"])?
            .status
            .success();
        if has_head {
            // A staged rename: include the old path, or the file shows as entirely new.
            let old = super::history::renamed_from(repo, &["HEAD"], file)?;
            let (file, old) = (literal(file), old.as_deref().map(literal));
            let mut args = vec!["diff", "--no-ext-diff", "-M", "HEAD", "--", &file];
            args.extend(old.as_deref());
            run_limited_ok(repo, &args, limit, &[0])?
        } else {
            run_limited_ok(
                repo,
                &["diff", "--no-ext-diff", "--cached", "--", &literal(file)],
                limit,
                &[0],
            )?
        }
    };
    Ok(Diff::new(text, truncated))
}

/// Undoes the last commit but keeps its changes in the working tree.
pub fn undo_last_commit(repo: &Path) -> Result<()> {
    let has_parent = run_raw(repo, &["rev-parse", "--verify", "--quiet", "HEAD~1"])?
        .status
        .success();
    if has_parent {
        run(repo, &["reset", "--soft", "HEAD~1"])?;
    } else {
        // The very first commit: drop the branch ref, keep the index.
        run(repo, &["update-ref", "-d", "HEAD"])?;
    }
    Ok(())
}

/// Changes the message of the last commit (and adds what is staged).
pub fn amend_message(repo: &Path, message: &str) -> Result<()> {
    if message.trim().is_empty() {
        return Err(Error::Other("Commit message is empty".into()));
    }
    run_with_stdin(
        repo,
        &["commit", "--amend", "-q", "-F", "-"],
        message.as_bytes(),
    )?;
    Ok(())
}

pub fn revert(repo: &Path, oid: &str) -> Result<()> {
    check_arg(oid, "commit")?;
    let parents = run(repo, &["rev-list", "--parents", "-n1", oid])?;
    let is_merge = parents.split_whitespace().count() > 2;
    if is_merge {
        run(repo, &["revert", "--no-edit", "-m", "1", oid])?;
    } else {
        run(repo, &["revert", "--no-edit", oid])?;
    }
    Ok(())
}

pub fn cherry_pick(repo: &Path, oid: &str) -> Result<()> {
    check_arg(oid, "commit")?;
    // Like a revert, a merge is copied as the changes it brought to its first parent.
    let parents = run(repo, &["rev-list", "--parents", "-n1", oid])?;
    if parents.split_whitespace().count() > 2 {
        run(repo, &["cherry-pick", "-m", "1", oid])?;
    } else {
        run(repo, &["cherry-pick", oid])?;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResetMode {
    Soft,
    Mixed,
    Hard,
}

pub fn reset(repo: &Path, oid: &str, mode: ResetMode) -> Result<()> {
    check_arg(oid, "commit")?;
    let flag = match mode {
        ResetMode::Soft => "--soft",
        ResetMode::Mixed => "--mixed",
        ResetMode::Hard => "--hard",
    };
    run(repo, &["reset", "-q", flag, oid])?;
    Ok(())
}

/// Stops a cherry-pick, revert, merge or rebase that ended in conflicts.
pub fn abort_operation(repo: &Path) -> Result<()> {
    let git_dir = run(repo, &["rev-parse", "--absolute-git-dir"])?;
    let git_dir = Path::new(git_dir.trim());
    let cmd = if git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists() {
        ["rebase", "--abort"]
    } else if git_dir.join("CHERRY_PICK_HEAD").exists() {
        ["cherry-pick", "--abort"]
    } else if git_dir.join("REVERT_HEAD").exists() {
        ["revert", "--abort"]
    } else if git_dir.join("MERGE_HEAD").exists() {
        ["merge", "--abort"]
    } else {
        return Ok(());
    };
    run(repo, &cmd)?;
    super::advanced::clean_rebase_files(repo);
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tag {
    pub name: String,
    pub oid: String,
    pub message: String,
    pub time: i64,
}

pub fn tags(repo: &Path) -> Result<Vec<Tag>> {
    let out = run(
        repo,
        &[
            "for-each-ref",
            "--sort=-creatordate",
            "--format=%(refname:lstrip=2)%1f%(objectname:short)%1f%(contents:subject)%1f%(creatordate:unix)",
            "refs/tags",
        ],
    )?;
    Ok(out
        .lines()
        .filter_map(|l| {
            let mut f = l.split('\u{1f}');
            Some(Tag {
                name: f.next()?.to_string(),
                oid: f.next()?.to_string(),
                message: f.next().unwrap_or("").to_string(),
                time: f.next().and_then(|t| t.parse().ok()).unwrap_or(0),
            })
        })
        .collect())
}

pub fn tag_create(repo: &Path, name: &str, oid: &str, message: Option<&str>) -> Result<()> {
    check_arg(name, "tag name")?;
    check_arg(oid, "commit")?;
    let ok = run_raw(repo, &["check-ref-format", &format!("refs/tags/{name}")])?
        .status
        .success();
    if !ok {
        return Err(Error::Other(format!("Invalid tag name: {name}")));
    }
    match message.filter(|m| !m.trim().is_empty()) {
        Some(m) => run(repo, &["tag", "-a", name, oid, "-m", m])?,
        None => run(repo, &["tag", name, oid])?,
    };
    Ok(())
}

pub fn tag_delete(repo: &Path, name: &str) -> Result<()> {
    check_arg(name, "tag name")?;
    run(repo, &["tag", "-d", name])?;
    Ok(())
}

pub fn stash_push(repo: &Path, message: Option<&str>, untracked: bool) -> Result<()> {
    let mut args = vec!["stash", "push"];
    if untracked {
        args.push("--include-untracked");
    }
    if let Some(m) = message.filter(|m| !m.trim().is_empty()) {
        args.extend(["-m", m]);
    }
    run(repo, &args)?;
    Ok(())
}

fn check_stash(name: &str) -> Result<()> {
    let ok = name.starts_with("stash@{")
        && name.ends_with('}')
        && name[7..name.len() - 1].chars().all(|c| c.is_ascii_digit());
    if ok {
        Ok(())
    } else {
        Err(Error::Other(format!("Invalid stash: {name}")))
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StashAction {
    Apply,
    Pop,
    Drop,
}

pub fn stash_action(repo: &Path, name: &str, action: StashAction) -> Result<()> {
    check_stash(name)?;
    let verb = match action {
        StashAction::Apply => "apply",
        StashAction::Pop => "pop",
        StashAction::Drop => "drop",
    };
    run(repo, &["stash", verb, name])?;
    Ok(())
}

pub fn remote_add(repo: &Path, name: &str, url: &str) -> Result<()> {
    check_arg(name, "remote name")?;
    check_arg(url, "remote url")?;
    if url.starts_with("ext::") {
        return Err(Error::Other("This remote URL is not allowed".into()));
    }
    run(repo, &["remote", "add", name, url])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        run(p, &["init", "-b", "main"]).unwrap();
        run(p, &["config", "user.name", "T"]).unwrap();
        run(p, &["config", "user.email", "t@x"]).unwrap();
        run(p, &["config", "commit.gpgsign", "false"]).unwrap();
        run(p, &["config", "tag.gpgsign", "false"]).unwrap();
        dir
    }

    fn commit(p: &Path, file: &str, text: &str, msg: &str) {
        fs::write(p.join(file), text).unwrap();
        run(p, &["add", "."]).unwrap();
        run(p, &["commit", "-q", "-m", msg]).unwrap();
    }

    fn head_subject(p: &Path) -> String {
        run(p, &["log", "-1", "--format=%s"])
            .unwrap()
            .trim()
            .to_string()
    }

    #[test]
    fn stage_unstage_and_discard() {
        let dir = repo();
        let p = dir.path();
        commit(p, "a.txt", "one\n", "first");
        fs::write(p.join("a.txt"), "two\n").unwrap();
        fs::write(p.join("new.txt"), "n\n").unwrap();

        stage(p, &["a.txt".into()]).unwrap();
        assert!(
            run(p, &["diff", "--cached", "--name-only"])
                .unwrap()
                .contains("a.txt")
        );
        unstage(p, &["a.txt".into()]).unwrap();
        assert!(
            run(p, &["diff", "--cached", "--name-only"])
                .unwrap()
                .is_empty()
        );

        let d = worktree_diff(p, "a.txt", false, false).unwrap();
        assert!(d.text.contains("+two"));
        let d = worktree_diff(p, "new.txt", true, false).unwrap();
        assert!(d.text.contains("+n"));

        discard(
            p,
            &[
                DiscardItem {
                    path: "a.txt".into(),
                    untracked: false,
                },
                DiscardItem {
                    path: "new.txt".into(),
                    untracked: true,
                },
            ],
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(p.join("a.txt"))
                .unwrap()
                .replace('\r', ""),
            "one\n"
        );
        assert!(!p.join("new.txt").exists());
    }

    #[test]
    fn discarding_a_name_with_brackets_leaves_other_files_alone() {
        let dir = repo();
        let p = dir.path();
        fs::write(p.join("[id].ts"), "route\n").unwrap();
        commit(p, "i.ts", "one\n", "first");
        fs::write(p.join("[id].ts"), "changed\n").unwrap();
        fs::write(p.join("i.ts"), "precious\n").unwrap();
        fs::write(p.join("[xy].md"), "new\n").unwrap();
        fs::write(p.join("x.md"), "precious\n").unwrap();

        let d = worktree_diff(p, "[id].ts", false, false).unwrap();
        assert!(!d.text.contains("precious"), "{}", d.text);
        let item = |path: &str, untracked| DiscardItem {
            path: path.into(),
            untracked,
        };
        discard(p, &[item("[id].ts", false), item("[xy].md", true)]).unwrap();
        assert!(!p.join("[xy].md").exists());
        let read = |f: &str| fs::read_to_string(p.join(f)).unwrap().replace('\r', "");
        assert_eq!(read("[id].ts"), "route\n");
        assert_eq!(read("i.ts"), "precious\n");
        assert_eq!(read("x.md"), "precious\n");
    }

    #[test]
    fn a_merge_commit_can_be_cherry_picked() {
        let dir = repo();
        let p = dir.path();
        commit(p, "a.txt", "1\n", "first");
        run(p, &["branch", "target"]).unwrap();
        run(p, &["switch", "-q", "-c", "side"]).unwrap();
        commit(p, "side.txt", "s\n", "side");
        run(p, &["switch", "-q", "main"]).unwrap();
        commit(p, "b.txt", "b\n", "main work");
        run(p, &["merge", "-q", "--no-edit", "side"]).unwrap();
        let merge = run(p, &["rev-parse", "HEAD"]).unwrap();
        run(p, &["switch", "-q", "target"]).unwrap();
        cherry_pick(p, merge.trim()).unwrap();
        assert!(p.join("side.txt").exists() && !p.join("b.txt").exists());
    }

    #[test]
    fn a_tag_named_like_a_branch_keeps_its_name() {
        let dir = repo();
        let p = dir.path();
        commit(p, "a.txt", "1\n", "first");
        run(p, &["branch", "v1"]).unwrap();
        tag_create(p, "v1", "HEAD", None).unwrap();
        assert_eq!(tags(p).unwrap()[0].name, "v1");
        let branches = super::super::branches::list(p).unwrap();
        assert!(branches.iter().any(|b| b.name == "v1"));
        super::super::branches::checkout(p, "v1").unwrap();
        tag_delete(p, "v1").unwrap();
    }

    #[test]
    fn discard_before_the_first_commit_and_odd_names() {
        let dir = repo();
        let p = dir.path();
        fs::write(p.join("staged.txt"), "s\n").unwrap();
        stage(p, &["staged.txt".into()]).unwrap();
        fs::write(p.join("-dash.txt"), "d\n").unwrap();
        fs::write(p.join("plain.txt"), "p\n").unwrap();

        discard(
            p,
            &[
                DiscardItem {
                    path: "staged.txt".into(),
                    untracked: false,
                },
                DiscardItem {
                    path: "-dash.txt".into(),
                    untracked: true,
                },
                DiscardItem {
                    path: "plain.txt".into(),
                    untracked: true,
                },
            ],
        )
        .unwrap();
        assert!(!p.join("staged.txt").exists());
        assert!(!p.join("-dash.txt").exists());
        assert!(!p.join("plain.txt").exists());
        assert!(run(p, &["ls-files"]).unwrap().is_empty());
    }

    #[test]
    fn a_staged_rename_diffs_against_the_old_path() {
        let dir = repo();
        let p = dir.path();
        let body: String = (1..=30).map(|i| format!("row {i}\n")).collect();
        commit(p, "before.txt", &body, "first");
        run(p, &["mv", "before.txt", "after.txt"]).unwrap();
        fs::write(p.join("after.txt"), format!("{body}row 31\n")).unwrap();
        stage(p, &["after.txt".into()]).unwrap();
        let d = worktree_diff(p, "after.txt", false, false).unwrap();
        assert!(d.text.contains("rename from before.txt"), "{}", d.text);
        assert!(d.text.contains("+row 31"));
        assert!(!d.text.contains("+row 1\n"));
    }

    #[test]
    fn undo_revert_cherry_pick_reset() {
        let dir = repo();
        let p = dir.path();
        commit(p, "a.txt", "1\n", "first");
        commit(p, "a.txt", "2\n", "second");
        undo_last_commit(p).unwrap();
        assert_eq!(head_subject(p), "first");
        run(p, &["commit", "-q", "-m", "second again"]).unwrap();

        amend_message(p, "second, reworded").unwrap();
        assert_eq!(head_subject(p), "second, reworded");

        let oid = run(p, &["rev-parse", "HEAD"]).unwrap().trim().to_string();
        revert(p, &oid).unwrap();
        assert!(head_subject(p).starts_with("Revert"));

        run(p, &["switch", "-q", "-c", "side", "HEAD~2"]).unwrap();
        cherry_pick(p, &oid).unwrap();
        assert_eq!(head_subject(p), "second, reworded");

        reset(p, "HEAD~1", ResetMode::Hard).unwrap();
        assert_eq!(head_subject(p), "first");
        assert!(reset(p, "--hard", ResetMode::Soft).is_err());
    }

    #[test]
    fn tags_and_stashes() {
        let dir = repo();
        let p = dir.path();
        commit(p, "a.txt", "1\n", "first");
        tag_create(p, "v1.0.0", "HEAD", Some("First release")).unwrap();
        tag_create(p, "light", "HEAD", None).unwrap();
        let t = tags(p).unwrap();
        assert_eq!(t.len(), 2);
        assert!(
            t.iter()
                .any(|t| t.name == "v1.0.0" && t.message == "First release")
        );
        tag_delete(p, "light").unwrap();
        assert!(tag_create(p, "bad..tag", "HEAD", None).is_err());

        fs::write(p.join("a.txt"), "dirty\n").unwrap();
        stash_push(p, Some("wip"), true).unwrap();
        assert_eq!(super::super::stash::list(p).unwrap().len(), 1);
        stash_action(p, "stash@{0}", StashAction::Pop).unwrap();
        assert!(super::super::stash::list(p).unwrap().is_empty());
        assert!(stash_action(p, "stash@{0}; rm", StashAction::Drop).is_err());

        remote_add(p, "origin", "https://example.com/a/b.git").unwrap();
        assert!(remote_add(p, "evil", "ext::sh -c touch").is_err());
    }
}
