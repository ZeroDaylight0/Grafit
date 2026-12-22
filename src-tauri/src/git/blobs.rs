//! Both versions of a file, for the comparisons a text diff cannot show (pictures, JSON,
//! CSV), and the diff that leaves whitespace-only changes out.

use std::path::{Component, Path};

use base64::Engine;
use serde::Serialize;

use super::history::{DIFF_LIMIT, Diff};
use super::runner::{literal, run_limited, run_raw};
use crate::error::{Error, Result};

/// Larger files are not worth decoding in the interface.
const LIMIT: u64 = 8 * 1024 * 1024;

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pair {
    /// Base64; `None` when the file did not exist on that side.
    pub before: Option<String>,
    pub after: Option<String>,
    /// A side was over the size limit and was left out.
    pub too_large: bool,
}

fn check_path(file: &str) -> Result<()> {
    let inside = Path::new(file)
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    if file.is_empty() || !inside {
        return Err(Error::Other(format!("Invalid path: {file}")));
    }
    Ok(())
}

fn check_oid(oid: &str) -> Result<()> {
    if oid.is_empty() || !oid.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(Error::Other(format!("Invalid commit id: {oid}")));
    }
    Ok(())
}

fn encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// The file as stored in `rev`, if it is there.
fn stored(repo: &Path, rev: &str, file: &str, too_large: &mut bool) -> Result<Option<String>> {
    let spec = format!("{rev}:{file}");
    let size = run_raw(repo, &["cat-file", "-s", &spec])?;
    if !size.status.success() {
        return Ok(None);
    }
    let size: u64 = String::from_utf8_lossy(&size.stdout)
        .trim()
        .parse()
        .unwrap_or(0);
    if size > LIMIT {
        *too_large = true;
        return Ok(None);
    }
    let out = run_raw(repo, &["cat-file", "blob", &spec])?;
    Ok(out.status.success().then(|| encode(&out.stdout)))
}

/// Before and after a commit (`oid`), or the last commit against the working tree.
pub fn pair(repo: &Path, file: &str, old_file: Option<&str>, oid: Option<&str>) -> Result<Pair> {
    let old_file = old_file.unwrap_or(file);
    check_path(file)?;
    check_path(old_file)?;
    let mut pair = Pair::default();
    match oid {
        Some(oid) => {
            check_oid(oid)?;
            pair.before = stored(repo, &format!("{oid}^"), old_file, &mut pair.too_large)?;
            pair.after = stored(repo, oid, file, &mut pair.too_large)?;
        }
        None => {
            pair.before = stored(repo, "HEAD", old_file, &mut pair.too_large)?;
            let full = repo.join(file);
            if let Ok(meta) = std::fs::symlink_metadata(&full)
                && meta.is_file()
            {
                if meta.len() > LIMIT {
                    pair.too_large = true;
                } else {
                    pair.after = Some(encode(&std::fs::read(full)?));
                }
            }
        }
    }
    Ok(pair)
}

/// A diff that ignores changes in indentation and line endings. Read only: it cannot be
/// applied as a patch.
pub fn diff_ignoring_space(repo: &Path, file: &str, oid: Option<&str>) -> Result<Diff> {
    check_path(file)?;
    let file = &literal(file);
    let flags = ["-w", "--ignore-blank-lines"];
    let (text, cut) = match oid {
        Some(oid) => {
            check_oid(oid)?;
            run_limited(
                repo,
                &[
                    "show",
                    "--no-ext-diff",
                    "--format=",
                    "--first-parent",
                    "-M",
                    flags[0],
                    flags[1],
                    oid,
                    "--",
                    file,
                ],
                DIFF_LIMIT,
            )?
        }
        None => run_limited(
            repo,
            &[
                "diff",
                "--no-ext-diff",
                "-M",
                flags[0],
                flags[1],
                "HEAD",
                "--",
                file,
            ],
            DIFF_LIMIT,
        )?,
    };
    Ok(Diff::new(text, cut))
}

#[cfg(test)]
mod tests {
    use super::super::runner::run;
    use super::*;
    use std::fs;

    #[test]
    fn reads_both_sides_and_ignores_spacing() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        run(p, &["init", "-q", "-b", "main"]).unwrap();
        run(p, &["config", "user.name", "T"]).unwrap();
        run(p, &["config", "user.email", "t@x"]).unwrap();
        run(p, &["config", "commit.gpgsign", "false"]).unwrap();
        run(p, &["config", "core.autocrlf", "false"]).unwrap();
        fs::write(p.join("a"), "x = 1\n").unwrap();
        run(p, &["add", "."]).unwrap();
        run(p, &["commit", "-q", "-m", "one"]).unwrap();

        fs::write(p.join("a"), "    x  =  1\n").unwrap();
        let got = pair(p, "a", None, None).unwrap();
        assert_eq!(got.before.unwrap(), encode(b"x = 1\n"));
        assert_eq!(got.after.unwrap(), encode(b"    x  =  1\n"));
        assert!(
            !diff_ignoring_space(p, "a", None)
                .unwrap()
                .text
                .contains("@@")
        );

        let first = run(p, &["rev-parse", "HEAD"]).unwrap();
        let added = pair(p, "a", None, Some(first.trim())).unwrap();
        assert!(added.before.is_none() && added.after.is_some());
        assert!(pair(p, "../a", None, None).is_err());
        assert!(pair(p, "a", None, Some("--x")).is_err());
    }
}
