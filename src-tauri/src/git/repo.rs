use std::path::{Path, PathBuf};

use serde::Serialize;

use super::runner::{run, run_raw};
use crate::error::{Error, Result};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Remote {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoInfo {
    /// The folder the user picked.
    pub path: PathBuf,
    pub name: String,
    /// The folder is the root of a git repository.
    pub is_repo: bool,
    /// The folder sits inside a repository that starts higher up.
    pub parent_repo: Option<PathBuf>,
    pub remotes: Vec<Remote>,
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (dunce::canonicalize(a), dunce::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

pub fn remotes(repo: &Path) -> Result<Vec<Remote>> {
    let out = run(repo, &["remote", "-v"])?;
    let mut list: Vec<Remote> = Vec::new();
    for line in out.lines() {
        // "name<TAB>url (push)"; the url of a local remote can contain spaces.
        if let Some((name, rest)) = line.split_once('\t')
            && let Some(url) = rest.strip_suffix(" (push)")
        {
            list.push(Remote {
                name: name.to_string(),
                url: url.to_string(),
            });
        }
    }
    Ok(list)
}

pub fn inspect(path: &Path) -> Result<RepoInfo> {
    // A dropped file means "the folder it lives in".
    let parent;
    let path = if path.is_file() {
        parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
        parent.as_path()
    } else {
        path
    };
    if !path.is_dir() {
        return Err(Error::Other(format!(
            "Folder not found: {}",
            path.display()
        )));
    }
    let top = run_raw(path, &["rev-parse", "--show-toplevel"])?;
    let toplevel = top
        .status
        .success()
        .then(|| PathBuf::from(String::from_utf8_lossy(&top.stdout).trim()));

    let is_repo = toplevel.as_deref().is_some_and(|t| same_path(t, path));
    let parent_repo = toplevel.filter(|_| !is_repo);
    let remotes = if is_repo { remotes(path)? } else { Vec::new() };

    Ok(RepoInfo {
        path: path.to_path_buf(),
        name: folder_name(path),
        is_repo,
        parent_repo,
        remotes,
    })
}

/// Folder name git would pick for a clone URL: last path segment without `.git`.
pub fn clone_dir_name(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches('/');
    let last = trimmed.rsplit(['/', ':', '\\']).next()?;
    let name = last.strip_suffix(".git").unwrap_or(last);
    (!name.is_empty() && name != "." && name != "..").then(|| name.to_string())
}

/// Clones `url` into a new folder inside `parent` and returns the new repository.
#[cfg(test)]
pub fn clone(url: &str, parent: &Path) -> Result<RepoInfo> {
    clone_with(url, parent, &[], &CloneOptions::default())
}

/// Clone settings for large repositories.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CloneOptions {
    /// Partial clone: "blob:none" (blobless: file contents on demand) or "tree:0" (treeless).
    pub filter: Option<String>,
    /// Shallow clone with this many commits.
    pub depth: Option<u32>,
    /// Sparse checkout: only the top-level files at first; folders are added later.
    pub sparse: bool,
    /// Only the default branch.
    pub single_branch: bool,
}

impl CloneOptions {
    fn args(&self) -> Result<Vec<String>> {
        let mut a = Vec::new();
        if let Some(f) = self.filter.as_deref().filter(|f| !f.is_empty()) {
            if !matches!(f, "blob:none" | "tree:0") {
                return Err(Error::Other(format!("Unknown clone filter: {f}")));
            }
            a.push(format!("--filter={f}"));
        }
        if let Some(d) = self.depth.filter(|d| *d > 0) {
            a.push(format!("--depth={d}"));
        }
        if self.sparse {
            a.push("--sparse".into());
        }
        if self.single_branch {
            a.push("--single-branch".into());
        }
        Ok(a)
    }
}

/// Clone with extra environment (credentials for private repositories).
pub fn clone_with(
    url: &str,
    parent: &Path,
    envs: &[(String, String)],
    options: &CloneOptions,
) -> Result<RepoInfo> {
    let url = url.trim();
    if url.is_empty() || url.starts_with('-') {
        return Err(Error::Other(format!("Invalid repository URL: {url}")));
    }
    let name = clone_dir_name(url)
        .ok_or_else(|| Error::Other(format!("Cannot work out a folder name from {url}")))?;
    let dest = parent.join(&name);
    if dest.exists() && std::fs::read_dir(&dest)?.next().is_some() {
        return Err(Error::Other(format!(
            "Folder already exists and is not empty: {}",
            dest.display()
        )));
    }
    let dest_str = dest.to_string_lossy().to_string();
    let extra = options.args()?;
    let mut args: Vec<&str> = vec!["clone", "--progress"];
    args.extend(extra.iter().map(String::as_str));
    args.extend(["--", url, &dest_str]);
    let out = super::runner::run_with_progress(parent, &args, envs)?;
    if !out.status.success() {
        return Err(Error::Git(super::sync::explain(
            String::from_utf8_lossy(&out.stderr).trim(),
        )));
    }
    if options.filter.is_some() || options.depth.is_some() {
        // Partial and shallow clones fetch missing objects later; a commit-graph keeps
        // history views fast without them.
        let _ = run(&dest, &["config", "fetch.writeCommitGraph", "true"]);
    }
    inspect(&dest)
}

pub fn init(path: &Path, default_branch: &str) -> Result<RepoInfo> {
    run(path, &["init", "-b", default_branch])?;
    inspect(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn reads_remotes_with_spaces_in_the_path() {
        let d = tempfile::tempdir().unwrap();
        run(d.path(), &["init", "-q"]).unwrap();
        run(
            d.path(),
            &["remote", "add", "origin", "/srv/my repos/a.git"],
        )
        .unwrap();
        assert_eq!(remotes(d.path()).unwrap()[0].url, "/srv/my repos/a.git");
    }

    #[test]
    fn derives_clone_folder_names() {
        assert_eq!(
            clone_dir_name("https://github.com/a/b.git").as_deref(),
            Some("b")
        );
        assert_eq!(
            clone_dir_name("https://github.com/a/b/").as_deref(),
            Some("b")
        );
        assert_eq!(
            clone_dir_name("git@github.com:a/repo.git").as_deref(),
            Some("repo")
        );
        assert_eq!(clone_dir_name("").as_deref(), None);
    }

    #[test]
    fn clones_local_repo_and_opens_file_parent() {
        let src = tempfile::tempdir().unwrap();
        let s = src.path();
        run(s, &["init", "-b", "main"]).unwrap();
        run(s, &["config", "user.name", "T"]).unwrap();
        run(s, &["config", "user.email", "t@x"]).unwrap();
        fs::write(s.join("a.txt"), "a").unwrap();
        run(s, &["add", "."]).unwrap();
        run(s, &["commit", "-m", "init"]).unwrap();

        let parent = tempfile::tempdir().unwrap();
        let url = s.to_string_lossy().to_string();
        let info = clone(&url, parent.path()).unwrap();
        assert!(info.is_repo);
        assert!(info.path.join("a.txt").exists());

        // A file path resolves to its folder.
        let via_file = inspect(&info.path.join("a.txt")).unwrap();
        assert!(via_file.is_repo);

        assert!(clone("--upload-pack=evil", parent.path()).is_err());
    }
}
