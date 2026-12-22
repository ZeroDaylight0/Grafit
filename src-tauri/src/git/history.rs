use std::path::Path;

use serde::Serialize;

use super::runner::{literal, run, run_raw};
use crate::error::{Error, Result};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Commit {
    pub oid: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    pub time: i64,
    pub subject: String,
    pub refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitFile {
    pub path: String,
    pub status: String,
    pub additions: Option<u32>,
    pub deletions: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Diff {
    pub text: String,
    pub truncated: bool,
    pub binary: bool,
}

impl Diff {
    pub fn new(text: String, truncated: bool) -> Self {
        let binary = text.contains("\nBinary files ") || text.starts_with("Binary files ");
        Diff {
            text,
            truncated,
            binary,
        }
    }
}

/// Diffs larger than this are cut so a minified bundle cannot freeze the viewer;
/// the UI offers "show anyway" which asks for the full text.
pub(crate) const DIFF_LIMIT: usize = 512 * 1024;

const FIELD: char = '\u{1f}';
const RECORD: char = '\u{1e}';

fn has_commits(repo: &Path) -> Result<bool> {
    Ok(
        run_raw(repo, &["rev-parse", "--verify", "--quiet", "HEAD"])?
            .status
            .success(),
    )
}

pub fn parse_log(out: &str) -> Vec<Commit> {
    out.split(RECORD)
        .map(|r| r.trim_start_matches('\n'))
        .filter(|r| !r.is_empty())
        .filter_map(|record| {
            let f: Vec<&str> = record.split(FIELD).collect();
            if f.len() < 7 {
                return None;
            }
            Some(Commit {
                oid: f[0].to_string(),
                parents: f[1].split_whitespace().map(str::to_string).collect(),
                author: f[2].to_string(),
                email: f[3].to_string(),
                time: f[4].parse().unwrap_or(0),
                subject: f[5].to_string(),
                refs: f[6]
                    .split(", ")
                    .filter(|s| !s.is_empty())
                    .map(|s| s.trim_start_matches("HEAD -> ").to_string())
                    .collect(),
            })
        })
        .collect()
}

/// A page of history (all branches, topological order). The output is parsed record by
/// record as git writes it, so a page of 1 000 commits from a 1 000 000-commit history
/// costs the same as from a small one.
pub fn log(repo: &Path, limit: u32, skip: u32) -> Result<Vec<Commit>> {
    if !has_commits(repo)? {
        return Ok(Vec::new());
    }
    let n = format!("-n{}", limit.clamp(1, 5000));
    let skip = format!("--skip={skip}");
    let mut commits = Vec::with_capacity(limit as usize);
    let end = super::runner::stream(
        repo,
        &[
            "log",
            "--exclude=refs/grafit/*",
            // Stashes have their own list; here they would add "index on main" commits.
            "--exclude=refs/stash",
            "--all",
            "--topo-order",
            &n,
            &skip,
            "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%s%x1f%D%x1e",
        ],
        &[],
        RECORD as u8,
        false,
        |rec| {
            commits.extend(parse_log(&String::from_utf8_lossy(rec)));
            true
        },
    )?;
    if !end.success {
        return Err(Error::Git(end.stderr));
    }
    Ok(commits)
}

fn is_root(repo: &Path, oid: &str) -> Result<bool> {
    let parents = run(repo, &["rev-list", "--parents", "-n1", oid])?;
    Ok(parents.split_whitespace().count() == 1)
}

fn check_oid(oid: &str) -> Result<()> {
    if oid.is_empty() || !oid.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(Error::Other(format!("Invalid commit id: {oid}")));
    }
    Ok(())
}

/// Files changed by a commit, compared with its first parent.
pub fn commit_files(repo: &Path, oid: &str) -> Result<Vec<CommitFile>> {
    check_oid(oid)?;
    let parent = format!("{oid}^");
    let root = is_root(repo, oid)?;
    let range: Vec<&str> = if root {
        vec!["diff-tree", "--root", "-r", "-z", "--no-commit-id"]
    } else {
        vec!["diff", "-z", parent.as_str()]
    };

    let mut name_args = range.clone();
    name_args.extend(["-M", "--name-status", oid]);
    let names = run(repo, &name_args)?;

    let mut num_args = range.clone();
    num_args.extend(["-M", "--numstat", oid]);
    let nums = run(repo, &num_args)?;

    // name-status -z: STATUS\0path\0 (renames: Rxxx\0old\0new\0)
    let mut files = Vec::new();
    let mut it = names.split('\0').filter(|s| !s.is_empty());
    while let Some(status) = it.next() {
        let path = if status.starts_with('R') || status.starts_with('C') {
            it.next();
            it.next()
        } else {
            it.next()
        };
        if let Some(path) = path {
            files.push(CommitFile {
                path: path.to_string(),
                status: status.chars().next().unwrap_or('M').to_string(),
                additions: None,
                deletions: None,
            });
        }
    }

    // A lookup table: a commit that vendors 50 000 files must not cost 50 000² comparisons.
    let index: std::collections::HashMap<String, usize> = files
        .iter()
        .enumerate()
        .map(|(i, f)| (f.path.clone(), i))
        .collect();

    // numstat -z: add\tdel\tpath\0 (renames: add\tdel\t\0old\0new\0)
    let mut it = nums.split('\0');
    while let Some(entry) = it.next() {
        let mut parts = entry.splitn(3, '\t');
        let (Some(add), Some(del), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let path = if path.is_empty() {
            it.next();
            it.next().unwrap_or("")
        } else {
            path
        };
        if let Some(&i) = index.get(path) {
            files[i].additions = add.parse().ok();
            files[i].deletions = del.parse().ok();
        }
    }
    Ok(files)
}

pub fn commit_diff(repo: &Path, oid: &str, file: &str, full: bool) -> Result<Diff> {
    check_oid(oid)?;
    let parent = format!("{oid}^");
    let root = is_root(repo, oid)?;
    let mut args: Vec<&str> = if root {
        vec!["show", "--no-ext-diff", "--format=", "-M", oid]
    } else {
        vec!["diff", "--no-ext-diff", "-M", parent.as_str(), oid]
    };
    // Limited to the new path alone, git cannot see a rename and shows the whole file as
    // added. With the old path in the pathspec too, the diff shows only what changed.
    let old_path = if root {
        None
    } else {
        renamed_from(repo, &[&parent, oid], file)?
    };
    let (file, old_path) = (literal(file), old_path.as_deref().map(literal));
    args.extend(["--", &file]);
    args.extend(old_path.as_deref());
    let limit = if full { usize::MAX } else { DIFF_LIMIT };
    let (text, truncated) = super::runner::run_limited(repo, &args, limit)?;
    Ok(Diff::new(text, truncated))
}

/// The path `file` had before a rename between `revs` (two commits, or one commit and the
/// working tree), if it was renamed.
pub(crate) fn renamed_from(repo: &Path, revs: &[&str], file: &str) -> Result<Option<String>> {
    let mut args = vec!["diff", "-z", "-M", "--name-status", "--diff-filter=R"];
    args.extend_from_slice(revs);
    let out = run(repo, &args)?;
    let mut it = out.split('\0').filter(|s| !s.is_empty());
    while let Some(status) = it.next() {
        let (Some(old), Some(new)) = (it.next(), it.next()) else {
            break;
        };
        if status.starts_with('R') && new == file {
            return Ok(Some(old.to_string()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn parses_log_records() {
        let raw = "abc\u{1f}p1 p2\u{1f}Ann\u{1f}a@x\u{1f}1700000000\u{1f}Merge it\u{1f}HEAD -> main, origin/main, tag: v1\u{1e}\n\
def\u{1f}\u{1f}Bob\u{1f}b@x\u{1f}1690000000\u{1f}init\u{1f}\u{1e}\n";
        let c = parse_log(raw);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].parents, vec!["p1", "p2"]);
        assert_eq!(c[0].refs, vec!["main", "origin/main", "tag: v1"]);
        assert!(c[1].parents.is_empty());
        assert!(c[1].refs.is_empty());
    }

    #[test]
    fn reads_history_files_and_diff() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        run(p, &["init", "-b", "main"]).unwrap();
        run(p, &["config", "user.name", "T"]).unwrap();
        run(p, &["config", "user.email", "t@x"]).unwrap();
        assert!(log(p, 10, 0).unwrap().is_empty());

        fs::write(p.join("a.txt"), "one\n").unwrap();
        run(p, &["add", "."]).unwrap();
        run(p, &["commit", "-m", "first"]).unwrap();
        fs::write(p.join("a.txt"), "one\ntwo\n").unwrap();
        fs::write(p.join("b.txt"), "b\n").unwrap();
        run(p, &["add", "."]).unwrap();
        run(p, &["commit", "-m", "second"]).unwrap();

        let commits = log(p, 10, 0).unwrap();
        let page = log(p, 1, 1).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].oid, commits[1].oid, "skip pages through history");
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].subject, "second");

        let root_files = commit_files(p, &commits[1].oid).unwrap();
        assert_eq!(root_files.len(), 1);

        let files = commit_files(p, &commits[0].oid).unwrap();
        let a = files.iter().find(|f| f.path == "a.txt").unwrap();
        assert_eq!(a.status, "M");
        assert_eq!(a.additions, Some(1));
        assert!(files.iter().any(|f| f.path == "b.txt" && f.status == "A"));

        let diff = commit_diff(p, &commits[0].oid, "a.txt", false).unwrap();
        assert!(diff.text.contains("+two"));
        assert!(!diff.truncated);
    }

    #[test]
    fn a_renamed_file_shows_only_its_changes() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        run(p, &["init", "-b", "main"]).unwrap();
        run(p, &["config", "user.name", "T"]).unwrap();
        run(p, &["config", "user.email", "t@x"]).unwrap();
        let body: String = (1..=40).map(|i| format!("line {i}\n")).collect();
        fs::write(p.join("old.txt"), &body).unwrap();
        run(p, &["add", "."]).unwrap();
        run(p, &["commit", "-m", "first"]).unwrap();
        run(p, &["mv", "old.txt", "new.txt"]).unwrap();
        fs::write(p.join("new.txt"), format!("{body}line 41\n")).unwrap();
        run(p, &["add", "."]).unwrap();
        run(p, &["commit", "-m", "rename"]).unwrap();

        let head = run(p, &["rev-parse", "HEAD"]).unwrap().trim().to_string();
        let files = commit_files(p, &head).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].status, "R");
        assert_eq!(files[0].additions, Some(1));

        let diff = commit_diff(p, &head, "new.txt", false).unwrap();
        assert!(diff.text.contains("rename from old.txt"), "{}", diff.text);
        assert!(diff.text.contains("+line 41"));
        assert!(!diff.text.contains("+line 1\n"));
    }
}
