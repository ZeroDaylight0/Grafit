//! Power-user operations: hunk staging, conflicts, interactive rebase, reflog, blame,
//! file history, worktrees, submodules, Git LFS, signing, hooks, patches and the console.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::runner::{literal, run, run_env, run_raw, run_with_stdin};
use crate::error::{Error, Result};

fn check_arg(value: &str, what: &str) -> Result<()> {
    if value.is_empty() || value.starts_with('-') || value.contains(['\n', '\0']) {
        return Err(Error::Other(format!("Invalid {what}: {value}")));
    }
    Ok(())
}

fn git_dir(repo: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(
        run(repo, &["rev-parse", "--absolute-git-dir"])?.trim(),
    ))
}

/// Resolves a repository-relative path and refuses anything that escapes the repository.
fn inside(repo: &Path, file: &str) -> Result<PathBuf> {
    let rel = Path::new(file);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(Error::Other(format!("Invalid path: {file}")));
    }
    Ok(repo.join(rel))
}

const NOT_UTF8: &str = "This file is not UTF-8 text, so editing parts of it here would damage it. Work with the whole file instead.";

// ---- Hunks -----------------------------------------------------------------

/// Applies a patch to the index (`cached`) or the working tree, optionally in reverse.
/// Used to stage, unstage or discard single hunks.
pub fn apply_patch(repo: &Path, patch: &str, cached: bool, reverse: bool) -> Result<()> {
    // The diff was decoded as UTF-8; in another encoding its letters are already lost, and
    // applying it would write the replacement characters into the file.
    if patch.contains('\u{FFFD}') {
        return Err(Error::Other(NOT_UTF8.into()));
    }
    let mut args = vec!["apply", "--whitespace=nowarn", "--recount"];
    if cached {
        args.push("--cached");
    }
    if reverse {
        args.push("--reverse");
    }
    args.push("-");
    let mut text = patch.to_string();
    if !text.ends_with('\n') {
        text.push('\n');
    }
    run_with_stdin(repo, &args, text.as_bytes())?;
    Ok(())
}

/// Diff of one file between index and working tree (`staged = false`) or HEAD and index.
pub fn file_diff(repo: &Path, file: &str, staged: bool) -> Result<String> {
    check_arg(file, "path")?;
    let file = literal(file);
    let mut args = vec!["diff", "--no-ext-diff", "--no-textconv"];
    if staged {
        args.push("--cached");
    }
    args.extend(["--", &file]);
    run(repo, &args)
}

// ---- Conflicts and in-progress operations ------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationState {
    /// "merge", "rebase", "cherry-pick", "revert" or null.
    pub kind: Option<String>,
    pub conflicts: Vec<String>,
}

pub fn operation_state(repo: &Path) -> Result<OperationState> {
    let dir = git_dir(repo)?;
    let kind = if dir.join("rebase-merge").exists() || dir.join("rebase-apply").exists() {
        Some("rebase")
    } else if dir.join("CHERRY_PICK_HEAD").exists() {
        Some("cherry-pick")
    } else if dir.join("REVERT_HEAD").exists() {
        Some("revert")
    } else if dir.join("MERGE_HEAD").exists() {
        Some("merge")
    } else {
        None
    };
    let out = run(repo, &["diff", "--name-only", "--diff-filter=U", "-z"])?;
    let conflicts = out
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    Ok(OperationState {
        kind: kind.map(str::to_string),
        conflicts,
    })
}

pub fn read_file(repo: &Path, file: &str) -> Result<String> {
    let p = inside(repo, file)?;
    // The text is written back when the conflict is saved, so a lossy conversion would
    // destroy a file in another encoding (or a binary one).
    let read = || -> Result<String> {
        String::from_utf8(std::fs::read(&p)?).map_err(|_| Error::Other(NOT_UTF8.into()))
    };
    let text = read()?;
    // For the three-way view every conflict also needs the common ancestor ("base").
    // Rewrite the markers in diff3 style when the file still has git's untouched markers.
    let conflicted = text.contains("<<<<<<<") && !text.contains("|||||||");
    if conflicted
        && operation_state(repo)?.conflicts.iter().any(|c| c == file)
        && run_raw(
            repo,
            &["checkout", "--conflict=diff3", "--", &literal(file)],
        )?
        .status
        .success()
    {
        return read();
    }
    Ok(text)
}

/// Writes the resolved content and marks the file as resolved.
pub fn resolve_file(repo: &Path, file: &str, content: &str) -> Result<()> {
    let p = inside(repo, file)?;
    std::fs::write(&p, content)?;
    run(repo, &["add", "--", &literal(file)])?;
    Ok(())
}

/// Takes one whole side of a conflicted file: "ours" or "theirs".
pub fn resolve_side(repo: &Path, file: &str, side: &str) -> Result<()> {
    check_arg(file, "path")?;
    let flag = match side {
        "ours" => "--ours",
        "theirs" => "--theirs",
        _ => return Err(Error::Other(format!("Unknown side: {side}"))),
    };
    // In a modify/delete conflict one side has no version of the file (no index stage 2
    // for "ours", no stage 3 for "theirs"). Taking that side means deleting the file;
    // `checkout` would fail with "does not have our version".
    let stage = if side == "ours" { "2" } else { "3" };
    let file = &literal(file);
    let stages = run(repo, &["ls-files", "-u", "-z", "--", file])?;
    let has_side = stages
        .split('\0')
        .filter_map(|e| e.split_whitespace().nth(2))
        .any(|s| s == stage);
    if has_side || stages.is_empty() {
        run(repo, &["checkout", flag, "--", file])?;
        run(repo, &["add", "--", file])?;
    } else {
        run(repo, &["rm", "-q", "-f", "--", file])?;
    }
    Ok(())
}

/// Continues the operation after all conflicts are resolved, keeping git's prepared message.
pub fn continue_operation(repo: &Path) -> Result<()> {
    let state = operation_state(repo)?;
    if !state.conflicts.is_empty() {
        return Err(Error::Other(format!(
            "{} files still have conflicts",
            state.conflicts.len()
        )));
    }
    let no_editor = [("GIT_EDITOR".to_string(), "true".to_string())];
    match state.kind.as_deref() {
        Some("rebase") => run_env(repo, &["rebase", "--continue"], &no_editor)?,
        Some("cherry-pick") => run_env(repo, &["cherry-pick", "--continue"], &no_editor)?,
        Some("revert") => run_env(repo, &["revert", "--continue"], &no_editor)?,
        // Without an editor git keeps the "# Conflicts:" lines of its prepared message.
        Some("merge") => run_env(
            repo,
            &["commit", "--no-edit", "--cleanup=strip"],
            &no_editor,
        )?,
        _ => return Ok(()),
    };
    clean_rebase_files(repo);
    Ok(())
}

pub fn merge_branch(repo: &Path, branch: &str, no_ff: bool) -> Result<()> {
    check_arg(branch, "branch")?;
    let env = [("GIT_EDITOR".to_string(), "true".to_string())];
    let mut args = vec!["merge"];
    if no_ff {
        args.push("--no-ff");
    }
    args.extend(["--no-edit", branch]);
    run_env(repo, &args, &env)?;
    Ok(())
}

pub fn rebase_onto(repo: &Path, branch: &str) -> Result<()> {
    check_arg(branch, "branch")?;
    let env = [("GIT_EDITOR".to_string(), "true".to_string())];
    run_env(repo, &["rebase", branch], &env)?;
    Ok(())
}

// ---- Interactive rebase -------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RebaseCommit {
    pub oid: String,
    pub subject: String,
    pub author: String,
}

/// Commits after `base`, oldest first: the list shown in the rebase editor.
pub fn rebase_commits(repo: &Path, base: &str) -> Result<Vec<RebaseCommit>> {
    check_arg(base, "base")?;
    let range = format!("{base}..HEAD");
    let out = run(
        repo,
        &[
            "log",
            "--reverse",
            "--no-merges",
            "--format=%H%x1f%s%x1f%an",
            &range,
        ],
    )?;
    Ok(out
        .lines()
        .filter_map(|l| {
            let mut f = l.split('\u{1f}');
            Some(RebaseCommit {
                oid: f.next()?.to_string(),
                subject: f.next()?.to_string(),
                author: f.next().unwrap_or("").to_string(),
            })
        })
        .collect())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RebaseStep {
    /// pick, reword, squash, fixup or drop
    pub action: String,
    pub oid: String,
    /// New message for reword.
    pub message: Option<String>,
}

/// Builds the todo list git reads. Reword is done with an `exec` that amends the message,
/// so no editor is ever opened.
pub fn build_todo(steps: &[RebaseStep], msg_dir: &Path) -> Result<String> {
    let mut todo = String::new();
    for (i, s) in steps.iter().enumerate() {
        if !s.oid.chars().all(|c| c.is_ascii_hexdigit()) || s.oid.len() < 7 {
            return Err(Error::Other(format!("Invalid commit: {}", s.oid)));
        }
        match s.action.as_str() {
            "pick" | "squash" | "fixup" | "drop" => {
                todo.push_str(&format!("{} {}\n", s.action, s.oid))
            }
            "reword" => {
                let msg = s.message.as_deref().unwrap_or("").trim();
                if msg.is_empty() {
                    return Err(Error::Other("A reworded commit needs a message".into()));
                }
                let file = msg_dir.join(format!("msg-{i}.txt"));
                std::fs::write(&file, msg)?;
                let path = file.to_string_lossy().replace('\\', "/");
                todo.push_str(&format!(
                    "pick {}\nexec git commit --amend --allow-empty -q -F {}\n",
                    s.oid,
                    shell_quote(&path)
                ));
            }
            other => return Err(Error::Other(format!("Unknown action: {other}"))),
        }
    }
    if steps
        .iter()
        .find(|s| s.action != "drop")
        .is_some_and(|s| s.action == "squash" || s.action == "fixup")
    {
        return Err(Error::Other(
            "The first commit cannot be squashed into a previous one".into(),
        ));
    }
    Ok(todo)
}

/// Quotes a path for the POSIX shell git runs `exec` lines and editors with.
fn shell_quote(path: &str) -> String {
    format!("'{}'", path.replace('\'', "'\\''"))
}

const REBASE_FILES: &str = "grafit-rebase-";

/// Removes the todo list and messages of a finished rebase; does nothing during one.
pub(crate) fn clean_rebase_files(repo: &Path) {
    let Ok(dir) = git_dir(repo) else { return };
    if dir.join("rebase-merge").exists() || dir.join("rebase-apply").exists() {
        return;
    }
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(REBASE_FILES)
        {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

pub fn rebase_interactive(repo: &Path, base: &str, steps: &[RebaseStep]) -> Result<()> {
    check_arg(base, "base")?;
    clean_rebase_files(repo);
    // New messages are read while the rebase runs, which can be much later: it may stop at a
    // conflict and be continued after a restart. They stay until the rebase has ended.
    let dir = git_dir(repo)?.join(format!("{REBASE_FILES}{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir)?;
    let result = (|| {
        let todo = build_todo(steps, &dir)?;
        let todo_file = dir.join("todo.txt");
        std::fs::write(&todo_file, todo)?;
        let todo_path = todo_file.to_string_lossy().replace('\\', "/");
        // git runs the sequence editor through its shell: copying our list over its file
        // is all the "editing" needed. Squash messages are kept as git combines them.
        let env = [
            (
                "GIT_SEQUENCE_EDITOR".to_string(),
                format!("cp {}", shell_quote(&todo_path)),
            ),
            ("GIT_EDITOR".to_string(), "true".to_string()),
        ];
        run_env(repo, &["rebase", "-i", "--autostash", base], &env)
    })();
    clean_rebase_files(repo);
    result.map(|_| ())
}

// ---- Reflog, file history, blame -----------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReflogEntry {
    pub oid: String,
    pub selector: String,
    pub action: String,
    pub time: i64,
}

pub fn reflog(repo: &Path, limit: u32) -> Result<Vec<ReflogEntry>> {
    let n = format!("-n{limit}");
    let out = run(repo, &["reflog", &n, "--format=%H%x1f%gd%x1f%gs%x1f%ct"])?;
    Ok(out
        .lines()
        .filter_map(|l| {
            let mut f = l.split('\u{1f}');
            Some(ReflogEntry {
                oid: f.next()?.to_string(),
                selector: f.next()?.to_string(),
                action: f.next()?.to_string(),
                time: f.next().and_then(|t| t.parse().ok()).unwrap_or(0),
            })
        })
        .collect())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileCommit {
    pub oid: String,
    pub subject: String,
    pub author: String,
    pub time: i64,
    /// The file's path in this commit (changes across renames).
    pub path: String,
}

pub fn file_history(repo: &Path, file: &str) -> Result<Vec<FileCommit>> {
    check_arg(file, "path")?;
    let out = run(
        repo,
        &[
            "log",
            "--follow",
            "-n300",
            "--name-only",
            "--format=%x1e%H%x1f%s%x1f%an%x1f%ct",
            "--",
            file,
        ],
    )?;
    Ok(out
        .split('\u{1e}')
        .filter_map(|rec| {
            let mut lines = rec.lines().filter(|l| !l.trim().is_empty());
            let head = lines.next()?;
            let mut f = head.split('\u{1f}');
            Some(FileCommit {
                oid: f.next()?.to_string(),
                subject: f.next()?.to_string(),
                author: f.next()?.to_string(),
                time: f.next().and_then(|t| t.parse().ok()).unwrap_or(0),
                path: lines.next().unwrap_or(file).to_string(),
            })
        })
        .collect())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlameLine {
    pub oid: String,
    pub author: String,
    pub time: i64,
    pub summary: String,
    pub line: u32,
    pub text: String,
}

pub fn parse_blame(out: &str) -> Vec<BlameLine> {
    use std::collections::HashMap;
    let mut meta: HashMap<String, (String, i64, String)> = HashMap::new();
    let mut lines = Vec::new();
    let mut cur_oid = String::new();
    let mut cur_line = 0u32;
    let (mut author, mut time, mut summary) = (String::new(), 0i64, String::new());
    for l in out.lines() {
        if let Some(text) = l.strip_prefix('\t') {
            let entry = meta
                .entry(cur_oid.clone())
                .or_insert_with(|| (author.clone(), time, summary.clone()))
                .clone();
            lines.push(BlameLine {
                oid: cur_oid.clone(),
                author: entry.0,
                time: entry.1,
                summary: entry.2,
                line: cur_line,
                text: text.to_string(),
            });
        } else if let Some(v) = l.strip_prefix("author ") {
            author = v.to_string();
        } else if let Some(v) = l.strip_prefix("author-time ") {
            time = v.parse().unwrap_or(0);
        } else if let Some(v) = l.strip_prefix("summary ") {
            summary = v.to_string();
        } else {
            let mut parts = l.split_whitespace();
            if let (Some(oid), Some(_orig), Some(fin)) = (parts.next(), parts.next(), parts.next())
                && oid.len() == 40
                && oid.chars().all(|c| c.is_ascii_hexdigit())
            {
                cur_oid = oid.to_string();
                cur_line = fin.parse().unwrap_or(0);
                if let Some(m) = meta.get(&cur_oid) {
                    author = m.0.clone();
                    time = m.1;
                    summary = m.2.clone();
                }
            }
        }
    }
    lines
}

pub fn blame(repo: &Path, file: &str) -> Result<Vec<BlameLine>> {
    check_arg(file, "path")?;
    let out = run(repo, &["blame", "--porcelain", "-w", "--", file])?;
    Ok(parse_blame(&out))
}

// ---- Worktrees and submodules ----------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Worktree {
    pub path: String,
    pub branch: Option<String>,
    pub head: String,
    pub main: bool,
    pub locked: bool,
}

pub fn worktrees(repo: &Path) -> Result<Vec<Worktree>> {
    let out = run(repo, &["worktree", "list", "--porcelain"])?;
    let mut list: Vec<Worktree> = Vec::new();
    for block in out.split("\n\n").filter(|b| !b.trim().is_empty()) {
        let mut w = Worktree {
            path: String::new(),
            branch: None,
            head: String::new(),
            main: list.is_empty(),
            locked: false,
        };
        for l in block.lines() {
            if let Some(v) = l.strip_prefix("worktree ") {
                w.path = v.to_string();
            } else if let Some(v) = l.strip_prefix("HEAD ") {
                w.head = v.chars().take(7).collect();
            } else if let Some(v) = l.strip_prefix("branch ") {
                w.branch = Some(v.trim_start_matches("refs/heads/").to_string());
            } else if l.starts_with("locked") {
                w.locked = true;
            }
        }
        list.push(w);
    }
    Ok(list)
}

pub fn worktree_add(repo: &Path, path: &str, branch: &str, create: bool) -> Result<()> {
    check_arg(path, "path")?;
    check_arg(branch, "branch")?;
    if create {
        run(repo, &["worktree", "add", "-b", branch, path])?;
    } else {
        run(repo, &["worktree", "add", path, branch])?;
    }
    Ok(())
}

pub fn worktree_remove(repo: &Path, path: &str, force: bool) -> Result<()> {
    check_arg(path, "path")?;
    if force {
        run(repo, &["worktree", "remove", "--force", path])?;
    } else {
        run(repo, &["worktree", "remove", path])?;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Submodule {
    pub path: String,
    pub oid: String,
    /// "ok", "modified", "uninitialized" or "conflict"
    pub state: String,
    pub describe: Option<String>,
}

pub fn submodules(repo: &Path) -> Result<Vec<Submodule>> {
    let out = run(repo, &["submodule", "status"])?;
    Ok(out
        .lines()
        .filter_map(|l| {
            let state = match l.chars().next()? {
                '-' => "uninitialized",
                '+' => "modified",
                'U' => "conflict",
                _ => "ok",
            };
            // "oid path (describe)": the path can contain spaces.
            let (oid, rest) = l[1..].split_once(' ')?;
            let oid = oid.chars().take(7).collect();
            let (path, describe) = match rest.strip_suffix(')').and_then(|r| r.rsplit_once(" (")) {
                Some((path, d)) => (path.to_string(), Some(d.to_string())),
                None => (rest.to_string(), None),
            };
            Some(Submodule {
                path,
                oid,
                state: state.into(),
                describe,
            })
        })
        .collect())
}

pub fn submodules_update(repo: &Path, envs: &[(String, String)]) -> Result<String> {
    run_env(
        repo,
        &["submodule", "update", "--init", "--recursive"],
        envs,
    )
}

// ---- Git LFS -------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LfsInfo {
    pub installed: bool,
    pub version: Option<String>,
    pub patterns: Vec<String>,
}

pub fn lfs_info(repo: &Path) -> Result<LfsInfo> {
    let v = run_raw(repo, &["lfs", "version"])?;
    if !v.status.success() {
        return Ok(LfsInfo {
            installed: false,
            version: None,
            patterns: Vec::new(),
        });
    }
    let version = String::from_utf8_lossy(&v.stdout).trim().to_string();
    let attrs = std::fs::read_to_string(repo.join(".gitattributes")).unwrap_or_default();
    let patterns = attrs
        .lines()
        .filter(|l| l.contains("filter=lfs"))
        .filter_map(|l| l.split_whitespace().next().map(str::to_string))
        .collect();
    Ok(LfsInfo {
        installed: true,
        version: Some(version),
        patterns,
    })
}

pub fn lfs_track(repo: &Path, pattern: &str, untrack: bool) -> Result<()> {
    check_arg(pattern, "pattern")?;
    run(
        repo,
        &["lfs", if untrack { "untrack" } else { "track" }, pattern],
    )?;
    Ok(())
}

pub fn lfs_pull(repo: &Path, envs: &[(String, String)]) -> Result<String> {
    run_env(repo, &["lfs", "pull"], envs)
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LfsLock {
    pub id: String,
    pub path: String,
    pub owner: String,
    pub locked_at: String,
}

/// Parses `git lfs locks --json`.
pub fn parse_lfs_locks(json: &str) -> Vec<LfsLock> {
    let v: serde_json::Value = serde_json::from_str(json.trim()).unwrap_or_default();
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|l| LfsLock {
                    id: l["id"].as_str().unwrap_or_default().to_string(),
                    path: l["path"].as_str().unwrap_or_default().to_string(),
                    owner: l["owner"]["name"].as_str().unwrap_or_default().to_string(),
                    locked_at: l["locked_at"].as_str().unwrap_or_default().to_string(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Files locked on the server (Git LFS file locking), so two people do not edit one binary file.
pub fn lfs_locks(repo: &Path, envs: &[(String, String)]) -> Result<Vec<LfsLock>> {
    Ok(parse_lfs_locks(&run_env(
        repo,
        &["lfs", "locks", "--json"],
        envs,
    )?))
}

pub fn lfs_lock(
    repo: &Path,
    file: &str,
    unlock: bool,
    force: bool,
    envs: &[(String, String)],
) -> Result<()> {
    check_arg(file, "file")?;
    let mut args = vec!["lfs", if unlock { "unlock" } else { "lock" }];
    if unlock && force {
        args.push("--force");
    }
    args.push("--");
    args.push(file);
    run_env(repo, &args, envs)?;
    Ok(())
}

// ---- Commit message helpers -----------------------------------------------------

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Person {
    pub name: String,
    pub email: String,
    /// Commits by this person in the scanned history.
    pub commits: u32,
}

/// Parses `git log --format=%aN%x00%aE` into people, most commits first.
pub fn parse_people(out: &str) -> Vec<Person> {
    let mut map: std::collections::HashMap<String, Person> = Default::default();
    for line in out.lines() {
        let Some((name, email)) = line.split_once('\0') else {
            continue;
        };
        let (name, email) = (name.trim(), email.trim());
        if name.is_empty() || email.is_empty() {
            continue;
        }
        map.entry(email.to_ascii_lowercase())
            .and_modify(|p| p.commits += 1)
            .or_insert(Person {
                name: name.to_string(),
                email: email.to_string(),
                commits: 1,
            });
    }
    let mut v: Vec<Person> = map.into_values().collect();
    v.sort_by(|a, b| b.commits.cmp(&a.commits).then(a.name.cmp(&b.name)));
    v
}

/// People who committed recently, for the co-author picker.
pub fn people(repo: &Path) -> Result<Vec<Person>> {
    let out = run_raw(repo, &["log", "-n", "3000", "--format=%aN%x00%aE"])?;
    if !out.status.success() {
        return Ok(Vec::new()); // no commits yet
    }
    Ok(parse_people(&String::from_utf8_lossy(&out.stdout)))
}

/// Text of the file set in `commit.template`, without `#` comment lines.
pub fn commit_template(repo: &Path) -> Result<Option<String>> {
    let out = run_raw(repo, &["config", "--path", "--get", "commit.template"])?;
    let file = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || file.is_empty() {
        return Ok(None);
    }
    let mut p = std::path::PathBuf::from(&file);
    if p.is_relative() {
        p = repo.join(p);
    }
    let Ok(text) = std::fs::read_to_string(&p) else {
        return Ok(None);
    };
    let body: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
    let t = body.join("\n").trim_end().to_string();
    Ok(if t.trim().is_empty() { None } else { Some(t) })
}

// ---- Signing ---------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Signing {
    pub enabled: bool,
    /// "openpgp", "ssh" or "x509"
    pub format: String,
    pub key: String,
}

fn config_get(repo: &Path, key: &str) -> Result<Option<String>> {
    let out = run_raw(repo, &["config", "--get", key])?;
    Ok(out
        .status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string()))
}

pub fn signing_get(repo: &Path) -> Result<Signing> {
    Ok(Signing {
        enabled: config_get(repo, "commit.gpgsign")?.as_deref() == Some("true"),
        format: config_get(repo, "gpg.format")?.unwrap_or_else(|| "openpgp".into()),
        key: config_get(repo, "user.signingkey")?.unwrap_or_default(),
    })
}

/// Saves signing settings for this repository only (`git config --local`).
pub fn signing_set(repo: &Path, s: &Signing) -> Result<()> {
    if !["openpgp", "ssh", "x509"].contains(&s.format.as_str()) {
        return Err(Error::Other(format!(
            "Unknown signing format: {}",
            s.format
        )));
    }
    run(
        repo,
        &[
            "config",
            "--local",
            "commit.gpgsign",
            if s.enabled { "true" } else { "false" },
        ],
    )?;
    run(
        repo,
        &[
            "config",
            "--local",
            "tag.gpgsign",
            if s.enabled { "true" } else { "false" },
        ],
    )?;
    run(repo, &["config", "--local", "gpg.format", &s.format])?;
    if s.key.trim().is_empty() {
        let _ = run_raw(repo, &["config", "--local", "--unset", "user.signingkey"]);
    } else {
        run(
            repo,
            &["config", "--local", "user.signingkey", s.key.trim()],
        )?;
    }
    Ok(())
}

// ---- Hooks -----------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hook {
    pub name: String,
    pub enabled: bool,
}

/// Git's own answer covers `core.hooksPath` (with `~`) and linked worktrees, whose hooks
/// are in the main repository.
fn hooks_dir(repo: &Path) -> Result<PathBuf> {
    let path = run(repo, &["rev-parse", "--git-path", "hooks"])?;
    Ok(repo.join(path.trim_end_matches(['\r', '\n'])))
}

pub fn hooks(repo: &Path) -> Result<Vec<Hook>> {
    let dir = hooks_dir(repo)?;
    let mut list: Vec<Hook> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if name.ends_with(".sample") || !e.path().is_file() {
                        return None;
                    }
                    let enabled = !name.ends_with(".disabled");
                    Some(Hook {
                        name: name.trim_end_matches(".disabled").to_string(),
                        enabled,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    list.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(list)
}

pub fn hook_toggle(repo: &Path, name: &str, enable: bool) -> Result<()> {
    if name.is_empty() || name.contains(['/', '\\', '.']) {
        return Err(Error::Other(format!("Invalid hook: {name}")));
    }
    let dir = hooks_dir(repo)?;
    let on = dir.join(name);
    let off = dir.join(format!("{name}.disabled"));
    if enable && off.exists() {
        std::fs::rename(off, on)?;
    } else if !enable && on.exists() {
        std::fs::rename(on, off)?;
    }
    Ok(())
}

// ---- Patches -----------------------------------------------------------------------

/// Writes `git format-patch` files for one commit into `dest` and returns their paths.
pub fn format_patch(repo: &Path, oid: &str, dest: &Path) -> Result<Vec<String>> {
    check_arg(oid, "commit")?;
    let dest_s = dest.to_string_lossy().to_string();
    let out = run(repo, &["format-patch", "-1", oid, "-o", &dest_s])?;
    Ok(out.lines().map(str::to_string).collect())
}

/// Applies a patch file: mailbox patches (`format-patch`) become commits, plain diffs change files.
pub fn apply_patch_file(repo: &Path, file: &Path) -> Result<String> {
    // Patches keep the encoding of the files they change, so this may not be UTF-8.
    let text = std::fs::read(file)?;
    let f = file.to_string_lossy().to_string();
    if text.starts_with(b"From ") {
        run(repo, &["am", "--3way", &f])
    } else {
        run(repo, &["apply", "--3way", &f])
    }
}

// ---- Console -----------------------------------------------------------------------

/// Splits a command line into words with simple quoting rules ("a b", 'a b', a\ b).
pub fn split_words(line: &str) -> Result<Vec<String>> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                has = true;
            }
            (None, '\\')
                if chars
                    .peek()
                    .is_some_and(|n| n.is_whitespace() || *n == '"' || *n == '\'') =>
            {
                cur.push(chars.next().unwrap_or(' '));
                has = true;
            }
            (None, c) if c.is_whitespace() => {
                if has || !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if quote.is_some() {
        return Err(Error::Other("Unclosed quote".into()));
    }
    if has || !cur.is_empty() {
        words.push(cur);
    }
    Ok(words)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleResult {
    pub ok: bool,
    pub output: String,
}

/// Runs a git command typed by the user ("git" in front is optional).
pub fn console(repo: &Path, line: &str, envs: &[(String, String)]) -> Result<ConsoleResult> {
    let mut words = split_words(line)?;
    if words.first().map(String::as_str) == Some("git") {
        words.remove(0);
    }
    if words.is_empty() {
        return Err(Error::Other(
            "Type a git command, for example: status".into(),
        ));
    }
    let args: Vec<&str> = words.iter().map(String::as_str).collect();
    let out = super::runner::run_raw_env(repo, &args, envs)?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&err);
    }
    const LIMIT: usize = 200_000;
    if text.len() > LIMIT {
        let mut cut = LIMIT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n…");
    }
    Ok(ConsoleResult {
        ok: out.status.success(),
        output: text,
    })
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
        dir
    }

    fn commit(p: &Path, file: &str, text: &str, msg: &str) {
        fs::write(p.join(file), text).unwrap();
        run(p, &["add", "."]).unwrap();
        run(p, &["commit", "-q", "-m", msg]).unwrap();
    }

    fn subjects(p: &Path) -> Vec<String> {
        run(p, &["log", "--format=%s"])
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn stages_and_discards_a_single_hunk() {
        let dir = repo();
        let p = dir.path();
        let base: String = (1..=30).map(|i| format!("line {i}\n")).collect();
        commit(p, "a.txt", &base, "base");
        let changed = base
            .replace("line 2\n", "line two\n")
            .replace("line 28\n", "line twenty-eight\n");
        fs::write(p.join("a.txt"), &changed).unwrap();

        let diff = file_diff(p, "a.txt", false).unwrap();
        let header: String = diff.split("@@").next().unwrap().to_string();
        let hunks: Vec<usize> = diff.match_indices("@@ -").map(|(i, _)| i).collect();
        assert_eq!(hunks.len(), 2);
        let first = &diff[hunks[0]..hunks[1]];
        apply_patch(p, &format!("{header}{first}"), true, false).unwrap();
        let staged = file_diff(p, "a.txt", true).unwrap();
        assert!(staged.contains("+line two") && !staged.contains("twenty-eight"));

        let rest = file_diff(p, "a.txt", false).unwrap();
        apply_patch(p, &rest, false, true).unwrap();
        let now = fs::read_to_string(p.join("a.txt")).unwrap();
        assert!(now.contains("line two") && now.contains("line 28\n"));
    }

    #[test]
    fn takes_the_deleting_side_of_a_modify_delete_conflict() {
        for (side, exists) in [("theirs", false), ("ours", true)] {
            let dir = repo();
            let p = dir.path();
            commit(p, "a.txt", "base\n", "base");
            run(p, &["switch", "-q", "-c", "side"]).unwrap();
            run(p, &["rm", "-q", "a.txt"]).unwrap();
            run(p, &["commit", "-q", "-m", "delete"]).unwrap();
            run(p, &["switch", "-q", "main"]).unwrap();
            commit(p, "a.txt", "changed\n", "change");
            assert!(merge_branch(p, "side", false).is_err());
            resolve_side(p, "a.txt", side).unwrap();
            assert!(operation_state(p).unwrap().conflicts.is_empty(), "{side}");
            assert_eq!(p.join("a.txt").exists(), exists, "{side}");
            continue_operation(p).unwrap();
        }
    }

    #[test]
    fn resolves_merge_conflicts() {
        let dir = repo();
        let p = dir.path();
        commit(p, "a.txt", "base\n", "base");
        run(p, &["switch", "-q", "-c", "side"]).unwrap();
        commit(p, "a.txt", "side\n", "side");
        run(p, &["switch", "-q", "main"]).unwrap();
        commit(p, "a.txt", "main\n", "main");
        assert!(merge_branch(p, "side", false).is_err());
        let st = operation_state(p).unwrap();
        assert_eq!(st.kind.as_deref(), Some("merge"));
        assert_eq!(st.conflicts, vec!["a.txt"]);
        let text = read_file(p, "a.txt").unwrap();
        assert!(text.contains("<<<<<<<"));
        assert!(
            text.contains("|||||||"),
            "three-way markers with the base version"
        );
        assert!(read_file(p, "../outside").is_err());
        resolve_file(p, "a.txt", "main and side\n").unwrap();
        continue_operation(p).unwrap();
        assert!(operation_state(p).unwrap().kind.is_none());
        assert_eq!(
            fs::read_to_string(p.join("a.txt")).unwrap(),
            "main and side\n"
        );
    }

    #[test]
    fn interactive_rebase_reorders_squashes_rewords_and_drops() {
        let dir = repo();
        let p = dir.path();
        commit(p, "base.txt", "0", "base");
        commit(p, "a.txt", "a", "add a");
        commit(p, "b.txt", "b", "add b");
        commit(p, "c.txt", "c", "add c");
        commit(p, "d.txt", "d", "add d");
        let list = rebase_commits(p, "HEAD~4").unwrap();
        assert_eq!(
            list.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>(),
            ["add a", "add b", "add c", "add d"]
        );
        let id = |i: usize| list[i].oid.clone();
        let steps = vec![
            RebaseStep {
                action: "reword".into(),
                oid: id(1),
                message: Some("add b, reworded".into()),
            },
            RebaseStep {
                action: "pick".into(),
                oid: id(0),
                message: None,
            },
            RebaseStep {
                action: "fixup".into(),
                oid: id(2),
                message: None,
            },
            RebaseStep {
                action: "drop".into(),
                oid: id(3),
                message: None,
            },
        ];
        rebase_interactive(p, "HEAD~4", &steps).unwrap();
        assert_eq!(subjects(p), ["add a", "add b, reworded", "base"]);
        assert!(p.join("c.txt").exists());
        assert!(!p.join("d.txt").exists());
        assert!(
            build_todo(
                &[RebaseStep {
                    action: "squash".into(),
                    oid: id(0),
                    message: None
                }],
                p
            )
            .is_err()
        );
    }

    #[test]
    fn reflog_history_and_blame() {
        let dir = repo();
        let p = dir.path();
        commit(p, "a.txt", "one\n", "first");
        commit(p, "a.txt", "one\ntwo\n", "second");
        run(p, &["mv", "a.txt", "b.txt"]).unwrap();
        run(p, &["commit", "-q", "-m", "rename"]).unwrap();
        assert!(reflog(p, 10).unwrap().len() >= 3);
        let h = file_history(p, "b.txt").unwrap();
        assert_eq!(
            h.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>(),
            ["rename", "second", "first"]
        );
        assert_eq!(h[2].path, "a.txt");
        let b = blame(p, "b.txt").unwrap();
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].summary, "first");
        assert_eq!(b[1].summary, "second");
        assert_eq!(b[1].text, "two");
    }

    #[test]
    fn worktrees_hooks_signing_and_console() {
        let dir = repo();
        let p = dir.path();
        commit(p, "a.txt", "a", "first");
        let wt = tempfile::tempdir().unwrap();
        let wt_path = wt.path().join("feature").to_string_lossy().to_string();
        worktree_add(p, &wt_path, "feature", true).unwrap();
        let list = worktrees(p).unwrap();
        assert_eq!(list.len(), 2);
        assert!(list[0].main && list[1].branch.as_deref() == Some("feature"));
        worktree_remove(p, &wt_path, false).unwrap();

        let hooks_path = git_dir(p).unwrap().join("hooks");
        fs::create_dir_all(&hooks_path).unwrap();
        fs::write(hooks_path.join("pre-commit"), "#!/bin/sh\nexit 0\n").unwrap();
        hook_toggle(p, "pre-commit", false).unwrap();
        assert!(
            hooks(p)
                .unwrap()
                .iter()
                .any(|h| h.name == "pre-commit" && !h.enabled)
        );
        hook_toggle(p, "pre-commit", true).unwrap();
        assert!(hook_toggle(p, "../x", true).is_err());

        signing_set(
            p,
            &Signing {
                enabled: true,
                format: "ssh".into(),
                key: "~/.ssh/id_ed25519.pub".into(),
            },
        )
        .unwrap();
        let s = signing_get(p).unwrap();
        assert!(s.enabled && s.format == "ssh");
        signing_set(
            p,
            &Signing {
                enabled: false,
                format: "openpgp".into(),
                key: String::new(),
            },
        )
        .unwrap();

        let r = console(p, "git log --format=%s", &[]).unwrap();
        assert!(r.ok && r.output.contains("first"));
        assert!(!console(p, "not-a-command", &[]).unwrap().ok);
        assert_eq!(
            split_words(r#"commit -m "two words" 'x y' a\ b"#).unwrap(),
            ["commit", "-m", "two words", "x y", "a b"]
        );
        assert!(split_words("log \"open").is_err());
    }

    #[test]
    fn patches_round_trip() {
        let src = repo();
        commit(src.path(), "a.txt", "a\n", "first");
        commit(src.path(), "a.txt", "a\nb\n", "second");
        let out = tempfile::tempdir().unwrap();
        let files = format_patch(src.path(), "HEAD", out.path()).unwrap();
        assert_eq!(files.len(), 1);

        let dst = repo();
        commit(dst.path(), "a.txt", "a\n", "first");
        apply_patch_file(dst.path(), Path::new(&files[0])).unwrap();
        assert_eq!(subjects(dst.path())[0], "second");
    }
    #[test]
    fn people_and_commit_template() {
        let dir = repo();
        let p = dir.path();
        assert!(people(p).unwrap().is_empty());
        commit(
            p, "a.txt", "a
", "one",
        );
        commit(
            p, "a.txt", "b
", "two",
        );
        let list = people(p).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].email, "t@x");
        assert_eq!(list[0].commits, 2);

        assert_eq!(commit_template(p).unwrap(), None);
        fs::write(
            p.join("tmpl.txt"),
            "feat: 

# explain why
Refs: 
",
        )
        .unwrap();
        run(p, &["config", "commit.template", "tmpl.txt"]).unwrap();
        assert_eq!(
            commit_template(p).unwrap().as_deref(),
            Some(
                "feat: 

Refs:"
            )
        );
    }

    #[test]
    fn parses_people_and_locks() {
        let v = parse_people(
            "A a@x
B b@x
A again A@X
 
",
        );
        assert_eq!(v[0].name, "A");
        assert_eq!(v[0].commits, 2);
        assert_eq!(v.len(), 2);

        let locks = parse_lfs_locks(
            r#"[{"id":"3","path":"art/hero.psd","owner":{"name":"dev-a"},"locked_at":"2026-11-28T10:00:00Z"}]"#,
        );
        assert_eq!(locks[0].path, "art/hero.psd");
        assert_eq!(locks[0].owner, "dev-a");
        assert!(parse_lfs_locks("not json").is_empty());
    }

    #[test]
    fn a_reworded_message_survives_a_conflict_before_it() {
        let dir = repo();
        let p = dir.path();
        commit(p, "a.txt", "base\n", "base");
        commit(p, "a.txt", "one\n", "one");
        commit(p, "a.txt", "two\n", "two");
        commit(p, "b.txt", "b\n", "three");
        let oids: Vec<String> = rebase_commits(p, "HEAD~3")
            .unwrap()
            .into_iter()
            .map(|c| c.oid)
            .collect();
        let step = |action: &str, oid: &str, message: Option<&str>| RebaseStep {
            action: action.into(),
            oid: oid.into(),
            message: message.map(str::to_string),
        };
        // Without "one", "two" conflicts; the reworded commit comes after that stop.
        let steps = [
            step("drop", &oids[0], None),
            step("pick", &oids[1], None),
            step("reword", &oids[2], Some("it's \"three\"")),
        ];
        assert!(rebase_interactive(p, "HEAD~3", &steps).is_err());
        assert_eq!(operation_state(p).unwrap().conflicts, ["a.txt"]);
        resolve_file(p, "a.txt", "two\n").unwrap();
        continue_operation(p).unwrap();
        assert_eq!(subjects(p), ["it's \"three\"", "two", "base"]);
        let left = fs::read_dir(p.join(".git"))
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(REBASE_FILES));
        assert!(!left, "helper files are removed after the rebase");

        // Squashing into a dropped commit has nothing to go into.
        let steps = [step("drop", &oids[0], None), step("squash", &oids[1], None)];
        assert!(build_todo(&steps, p).is_err());
    }

    #[test]
    fn hunks_can_be_staged_whatever_the_diff_settings_are() {
        let dir = repo();
        let p = dir.path();
        commit(p, "[a].txt", "one\n", "first");
        run(p, &["config", "diff.noprefix", "true"]).unwrap();
        run(p, &["config", "color.diff", "always"]).unwrap();
        run(p, &["config", "diff.external", "false"]).unwrap();
        fs::write(p.join("[a].txt"), "two\n").unwrap();
        let diff = file_diff(p, "[a].txt", false).unwrap();
        apply_patch(p, &diff, true, false).unwrap();
        assert!(file_diff(p, "[a].txt", true).unwrap().contains("+two"));
    }

    #[test]
    fn text_in_another_encoding_is_never_rewritten() {
        let dir = repo();
        let p = dir.path();
        // "привет" in Windows-1251.
        let old = b"\xef\xf0\xe8\xe2\xe5\xf2\n";
        fs::write(p.join("a.txt"), old).unwrap();
        run(p, &["add", "."]).unwrap();
        run(p, &["commit", "-q", "-m", "first"]).unwrap();
        assert!(read_file(p, "a.txt").is_err());
        fs::write(p.join("a.txt"), "x\n").unwrap();
        let diff = file_diff(p, "a.txt", false).unwrap();
        assert!(apply_patch(p, &diff, false, true).is_err());
        assert_eq!(fs::read(p.join("a.txt")).unwrap(), b"x\n");
    }

    #[test]
    fn a_linked_worktree_shows_the_hooks_of_its_repository() {
        let dir = repo();
        let p = dir.path();
        commit(p, "a.txt", "1\n", "first");
        fs::create_dir_all(p.join(".git/hooks")).unwrap();
        fs::write(p.join(".git/hooks/pre-commit"), "#!/bin/sh\n").unwrap();
        let other = tempfile::tempdir().unwrap();
        let tree = other.path().join("tree");
        worktree_add(p, &tree.to_string_lossy(), "side", true).unwrap();
        assert!(hooks(&tree).unwrap().iter().any(|h| h.name == "pre-commit"));
    }
}
