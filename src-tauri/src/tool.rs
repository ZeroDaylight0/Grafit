//! Grafit as git's external diff and merge tool.
//!
//!   git difftool  → grafit --diff  "$LOCAL" "$REMOTE"
//!   git mergetool → grafit --merge "$BASE" "$LOCAL" "$REMOTE" "$MERGED"
//!
//! The app opens one window for that comparison and exits when it is done. For a merge the
//! exit code tells git whether the file was resolved (`trustExitCode`): 0 only after
//! the user saved a result, 1 when the window was closed without one.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::Serialize;

use crate::error::{Error, Result};
use crate::git::history::Diff;
use crate::git::runner::{run, run_limited_ok, run_raw};

pub const DIFF_ARG: &str = "--diff";
pub const MERGE_ARG: &str = "--merge";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum ToolRequest {
    Diff {
        local: PathBuf,
        remote: PathBuf,
    },
    Merge {
        base: Option<PathBuf>,
        local: PathBuf,
        remote: PathBuf,
        merged: PathBuf,
    },
}

static REQUEST: OnceLock<Option<ToolRequest>> = OnceLock::new();

/// Reads the command line once; `None` for a normal start.
pub fn parse(args: &[String]) -> Option<ToolRequest> {
    let path = |s: &String| PathBuf::from(s);
    match args.first().map(String::as_str) {
        Some(DIFF_ARG) if args.len() >= 3 => Some(ToolRequest::Diff {
            local: path(&args[1]),
            remote: path(&args[2]),
        }),
        Some(MERGE_ARG) if args.len() >= 5 => Some(ToolRequest::Merge {
            // Git passes an empty or missing file when there is no common ancestor.
            base: Some(path(&args[1]))
                .filter(|p| p.is_file() && p.metadata().map(|m| m.len() > 0).unwrap_or(false)),
            local: path(&args[2]),
            remote: path(&args[3]),
            merged: path(&args[4]),
        }),
        _ => None,
    }
}

pub fn init_from_env() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let _ = REQUEST.set(parse(&args));
}

pub fn request() -> Option<&'static ToolRequest> {
    REQUEST.get().and_then(Option::as_ref)
}

pub fn active() -> bool {
    request().is_some()
}

fn read(p: &Path) -> Result<String> {
    let bytes = std::fs::read(p)?;
    if bytes.iter().take(8000).any(|&b| b == 0) {
        return Err(Error::Other(format!(
            "{} is a binary file; Grafit compares text files only.",
            p.display()
        )));
    }
    // The merge result is written back, so a lossy conversion would damage the file.
    String::from_utf8(bytes)
        .map_err(|_| Error::Other(format!("{} is not UTF-8 text.", p.display())))
}

/// The two sides as one unified diff, from git itself so whitespace and rename rules match.
pub fn diff(local: &Path, remote: &Path) -> Result<Diff> {
    let dir = local.parent().unwrap_or(Path::new("."));
    let (l, r) = (local.to_string_lossy(), remote.to_string_lossy());
    let (text, truncated) = run_limited_ok(
        dir,
        // `git difftool` starts Grafit with itself set as the external diff program.
        &[
            "diff",
            "--no-ext-diff",
            "--no-index",
            "--no-color",
            "--",
            &l,
            &r,
        ],
        4 * 1024 * 1024,
        &[0, 1],
    )?;
    Ok(Diff::new(text, truncated))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeFiles {
    pub merged: String,
    pub local: String,
    pub remote: String,
    pub base: Option<String>,
    pub name: String,
}

#[tauri::command]
pub fn tool_request() -> Option<ToolRequest> {
    request().cloned()
}

#[tauri::command]
pub async fn tool_diff() -> Result<Diff> {
    match request() {
        Some(ToolRequest::Diff { local, remote }) => {
            let (l, r) = (local.clone(), remote.clone());
            tauri::async_runtime::spawn_blocking(move || diff(&l, &r))
                .await
                .map_err(|e| Error::Other(e.to_string()))?
        }
        _ => Err(Error::Other(
            "Grafit was not started as a diff tool.".into(),
        )),
    }
}

#[tauri::command]
pub fn tool_merge_files() -> Result<MergeFiles> {
    match request() {
        Some(ToolRequest::Merge {
            base,
            local,
            remote,
            merged,
        }) => Ok(MergeFiles {
            merged: read(merged)?,
            local: read(local)?,
            remote: read(remote)?,
            base: base.as_deref().map(read).transpose()?,
            name: merged
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        }),
        _ => Err(Error::Other(
            "Grafit was not started as a merge tool.".into(),
        )),
    }
}

/// Writes the resolved file and ends the merge successfully.
#[tauri::command]
pub fn tool_merge_save(app: tauri::AppHandle, text: String) -> Result<()> {
    let Some(ToolRequest::Merge { merged, .. }) = request() else {
        return Err(Error::Other(
            "Grafit was not started as a merge tool.".into(),
        ));
    };
    std::fs::write(merged, text)?;
    app.exit(0);
    Ok(())
}

/// Ends the tool window: success for a diff, "not resolved" for a merge.
#[tauri::command]
pub fn tool_close(app: tauri::AppHandle) {
    let code = match request() {
        Some(ToolRequest::Merge { .. }) => 1,
        _ => 0,
    };
    app.exit(code);
}

// ---------- git configuration ----------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSetup {
    pub difftool: bool,
    pub mergetool: bool,
}

fn exe() -> Result<String> {
    Ok(std::env::current_exe()?.to_string_lossy().into_owned())
}

fn commands(exe: &str) -> (String, String) {
    // Git runs these through the shell; forward slashes and quotes work on every platform.
    let exe = exe.replace('\\', "/");
    (
        format!(r#""{exe}" {DIFF_ARG} "$LOCAL" "$REMOTE""#),
        format!(r#""{exe}" {MERGE_ARG} "$BASE" "$LOCAL" "$REMOTE" "$MERGED""#),
    )
}

fn global(key: &str) -> Option<String> {
    let home = dirs_home();
    run_raw(&home, &["config", "--global", "--get", key])
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn dirs_home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

#[tauri::command]
pub fn tool_setup_status() -> ToolSetup {
    ToolSetup {
        difftool: global("diff.tool").as_deref() == Some("grafit"),
        mergetool: global("merge.tool").as_deref() == Some("grafit"),
    }
}

/// Registers Grafit as git's difftool and mergetool in the global config, or removes it.
#[tauri::command]
pub fn tool_setup(enable: bool) -> Result<ToolSetup> {
    let home = dirs_home();
    let set = |k: &str, v: &str| run(&home, &["config", "--global", k, v]).map(|_| ());
    let unset = |k: &str| {
        let _ = run_raw(&home, &["config", "--global", "--unset", k]);
    };
    if enable {
        let (d, m) = commands(&exe()?);
        set("difftool.grafit.cmd", &d)?;
        set("mergetool.grafit.cmd", &m)?;
        set("mergetool.grafit.trustExitCode", "true")?;
        set("diff.tool", "grafit")?;
        set("merge.tool", "grafit")?;
    } else {
        if global("diff.tool").as_deref() == Some("grafit") {
            unset("diff.tool");
        }
        if global("merge.tool").as_deref() == Some("grafit") {
            unset("merge.tool");
        }
        let _ = run_raw(
            &home,
            &["config", "--global", "--remove-section", "difftool.grafit"],
        );
        let _ = run_raw(
            &home,
            &["config", "--global", "--remove-section", "mergetool.grafit"],
        );
    }
    Ok(tool_setup_status())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn reads_git_tool_arguments() {
        assert_eq!(
            parse(&s(&["--diff", "a", "b"])),
            Some(ToolRequest::Diff {
                local: "a".into(),
                remote: "b".into()
            })
        );
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("base");
        std::fs::write(&base, "").unwrap();
        // An empty base means "no common ancestor".
        match parse(&s(&["--merge", base.to_str().unwrap(), "l", "r", "m"])) {
            Some(ToolRequest::Merge { base, merged, .. }) => {
                assert!(base.is_none());
                assert_eq!(merged, PathBuf::from("m"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(parse(&s(&["--diff", "only-one"])), None);
        assert_eq!(parse(&s(&[])), None);
    }

    #[test]
    fn diffs_two_files_outside_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
        std::fs::write(&a, "one\ntwo\n").unwrap();
        std::fs::write(&b, "one\nthree\n").unwrap();
        let d = diff(&a, &b).unwrap();
        assert!(
            d.text.contains("-two") && d.text.contains("+three"),
            "{}",
            d.text
        );
        let same = diff(&a, &a).unwrap();
        assert!(same.text.is_empty());
    }

    #[test]
    fn tool_commands_quote_paths_with_spaces() {
        let (d, m) = commands(r"C:\Program Files\Grafit\grafit.exe");
        assert_eq!(
            d,
            r#""C:/Program Files/Grafit/grafit.exe" --diff "$LOCAL" "$REMOTE""#
        );
        assert!(m.ends_with(r#"--merge "$BASE" "$LOCAL" "$REMOTE" "$MERGED""#));
    }

    #[test]
    fn binary_files_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.bin");
        std::fs::write(&p, [0u8, 1, 2]).unwrap();
        assert!(read(&p).is_err());
    }
}
