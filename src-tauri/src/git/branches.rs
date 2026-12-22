use std::path::Path;

use serde::Serialize;

use super::runner::{run, run_raw};
use crate::error::{Error, Result};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Branch {
    pub name: String,
    pub remote: bool,
    pub current: bool,
    pub upstream: Option<String>,
    pub oid: String,
}

pub fn list(repo: &Path) -> Result<Vec<Branch>> {
    let out = run(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)%1f%(refname:lstrip=2)%1f%(HEAD)%1f%(upstream:short)%1f%(objectname:short)",
            "refs/heads",
            "refs/remotes",
        ],
    )?;
    let mut branches = Vec::new();
    for line in out.lines() {
        let f: Vec<&str> = line.split('\u{1f}').collect();
        if f.len() < 5 || f[0].ends_with("/HEAD") {
            continue;
        }
        branches.push(Branch {
            name: f[1].to_string(),
            remote: f[0].starts_with("refs/remotes/"),
            current: f[2] == "*",
            upstream: (!f[3].is_empty()).then(|| f[3].to_string()),
            oid: f[4].to_string(),
        });
    }
    Ok(branches)
}

/// Rejects names git would refuse and names that would be parsed as options.
fn validate(repo: &Path, name: &str) -> Result<()> {
    if name.is_empty() || name.starts_with('-') {
        return Err(Error::Other(format!("Invalid branch name: {name}")));
    }
    let ok = run_raw(repo, &["check-ref-format", "--branch", name])?
        .status
        .success();
    if ok {
        Ok(())
    } else {
        Err(Error::Other(format!("Invalid branch name: {name}")))
    }
}

pub fn checkout(repo: &Path, name: &str) -> Result<()> {
    validate(repo, name)?;
    let remote_ref = format!("refs/remotes/{name}");
    let is_remote = run_raw(repo, &["show-ref", "--verify", "--quiet", &remote_ref])?
        .status
        .success();
    if is_remote {
        // Checking out "origin/feature" creates (or reuses) a local "feature" that tracks it.
        let local = name.split_once('/').map(|(_, b)| b).unwrap_or(name);
        let local_ref = format!("refs/heads/{local}");
        let exists = run_raw(repo, &["show-ref", "--verify", "--quiet", &local_ref])?
            .status
            .success();
        if exists {
            run(repo, &["switch", local])?;
        } else {
            run(repo, &["switch", "--track", name])?;
        }
    } else {
        run(repo, &["switch", name])?;
    }
    Ok(())
}

pub fn create(repo: &Path, name: &str, checkout: bool, start: Option<&str>) -> Result<()> {
    validate(repo, name)?;
    if let Some(s) = start
        && (s.is_empty() || s.starts_with('-'))
    {
        return Err(Error::Other(format!("Invalid start point: {s}")));
    }
    let mut args = if checkout {
        vec!["switch", "-c", name]
    } else {
        vec!["branch", name]
    };
    args.extend(start);
    run(repo, &args)?;
    Ok(())
}

pub fn delete(repo: &Path, name: &str, force: bool) -> Result<()> {
    validate(repo, name)?;
    run(repo, &["branch", if force { "-D" } else { "-d" }, name])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn create_switch_list_delete() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        run(p, &["init", "-b", "main"]).unwrap();
        run(p, &["config", "user.name", "T"]).unwrap();
        run(p, &["config", "user.email", "t@x"]).unwrap();
        fs::write(p.join("a"), "a").unwrap();
        run(p, &["add", "."]).unwrap();
        run(p, &["commit", "-m", "init"]).unwrap();

        create(p, "feature/x", true, None).unwrap();
        let b = list(p).unwrap();
        assert!(b.iter().any(|b| b.name == "feature/x" && b.current));

        checkout(p, "main").unwrap();
        delete(p, "feature/x", false).unwrap();
        assert_eq!(list(p).unwrap().len(), 1);

        assert!(create(p, "--force", false, None).is_err());
        assert!(create(p, "bad..name", false, None).is_err());
    }
}
