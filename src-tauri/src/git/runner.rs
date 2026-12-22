use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

use serde::Serialize;

use crate::error::{Error, Result};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitBinary {
    pub path: PathBuf,
    pub version: String,
    /// "system" for a git found on PATH, "bundled" for the copy Grafit manages.
    pub source: &'static str,
}

/// Settings from the user's git config that would change output Grafit parses. Without
/// these, `diff.noprefix` breaks staging of single hunks (`git apply` expects `a/` and
/// `b/`), and `log.showSignature` mixes signature checks into the history.
const FIXED_CONFIG: [&str; 12] = [
    "-c",
    "core.quotepath=false",
    "-c",
    "color.ui=false",
    "-c",
    "color.diff=false",
    "-c",
    "diff.noprefix=false",
    "-c",
    "diff.mnemonicPrefix=false",
    "-c",
    "log.showSignature=false",
];

static GIT: OnceLock<GitBinary> = OnceLock::new();

fn probe(path: &Path, source: &'static str) -> Option<GitBinary> {
    let out = base_command(path).arg("--version").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let version = text.trim().trim_start_matches("git version ").to_string();
    Some(GitBinary {
        path: path.to_path_buf(),
        version,
        source,
    })
}

/// Where Grafit keeps its own portable Git (MinGit on Windows).
pub fn bundled_dir() -> Option<PathBuf> {
    Some(dirs::data_local_dir()?.join("Grafit").join("git"))
}

/// The portable Git in [`bundled_dir`], when it is there and runs.
pub fn probe_bundled() -> Option<GitBinary> {
    bundled_candidate().and_then(|p| probe(&p, "bundled"))
}

fn bundled_candidate() -> Option<PathBuf> {
    let base = bundled_dir()?;
    let exe = if cfg!(windows) {
        base.join("cmd").join("git.exe")
    } else {
        base.join("bin").join("git")
    };
    exe.exists().then_some(exe)
}

fn locate() -> Option<GitBinary> {
    if let Some(custom) = std::env::var_os("GRAFIT_GIT")
        && let Some(found) = probe(Path::new(&custom), "system")
    {
        return Some(found);
    }
    if let Ok(path) = which::which("git")
        && let Some(found) = probe(&path, "system")
    {
        return Some(found);
    }
    // Git installed while Grafit runs is not on this process's PATH yet: try the usual folders.
    for dir in installed_candidates() {
        if let Some(found) = probe(&dir, "system") {
            return Some(found);
        }
    }
    bundled_candidate().and_then(|p| probe(&p, "bundled"))
}

fn installed_candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
            if let Some(base) = std::env::var_os(var) {
                v.push(PathBuf::from(base).join("Git").join("cmd").join("git.exe"));
            }
        }
        if let Some(local) = dirs::data_local_dir() {
            v.push(
                local
                    .join("Programs")
                    .join("Git")
                    .join("cmd")
                    .join("git.exe"),
            );
        }
    } else {
        for p in [
            "/usr/bin/git",
            "/usr/local/bin/git",
            "/opt/homebrew/bin/git",
        ] {
            v.push(PathBuf::from(p));
        }
    }
    v.retain(|p| p.exists());
    v
}

/// The git Grafit uses. Once found it is kept; while it is missing every call looks again,
/// so installing Git while Grafit is open works without a restart.
pub fn git_binary() -> Option<&'static GitBinary> {
    if let Some(g) = GIT.get() {
        return Some(g);
    }
    let found = locate()?;
    Some(GIT.get_or_init(|| found))
}

fn base_command(git: &Path) -> Command {
    let mut cmd = Command::new(git);
    // Never block on an interactive credential prompt in a GUI process.
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    // Status refreshes must not take index.lock, or a git command the user runs in a
    // terminal at the same moment fails with "index.lock exists".
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    // Grafit reads git's messages ("not fully merged", "Binary files … differ", push
    // rejections) to decide what to show. A translated git (LANG=ru_RU, de_DE, …) would
    // break those checks, so git speaks English here; the interface translates the hints.
    // LANGUAGE only changes the message catalog, not the character set hooks run with.
    cmd.env("LANGUAGE", "en");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Runs git in `dir` and returns its output whether or not it succeeded.
pub fn run_raw(dir: &Path, args: &[&str]) -> Result<Output> {
    run_raw_env(dir, args, &[])
}

/// Like [`run_raw`] with extra environment variables. Secrets (tokens) are passed this way,
/// never as arguments, so they stay out of the process list and the command log.
pub fn run_raw_env(dir: &Path, args: &[&str], envs: &[(String, String)]) -> Result<Output> {
    let git = git_binary().ok_or(Error::GitNotFound)?;
    let started = std::time::Instant::now();
    let output = base_command(&git.path)
        .current_dir(dir)
        .envs(envs.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .args(FIXED_CONFIG)
        .args(args)
        .output()?;
    super::cmdlog::record(
        dir,
        args,
        started.elapsed(),
        output.status.success(),
        &output.stderr,
    );
    Ok(output)
}

/// Runs git with `input` piped to stdin; used for long path lists
/// (`--pathspec-from-file=-`) that would overflow the command line on Windows.
pub fn run_with_stdin(dir: &Path, args: &[&str], input: &[u8]) -> Result<String> {
    use std::io::Write;
    use std::process::Stdio;

    let git = git_binary().ok_or(Error::GitNotFound)?;
    let started = std::time::Instant::now();
    let mut child = base_command(&git.path)
        .current_dir(dir)
        .args(FIXED_CONFIG)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Feed stdin from another thread while stdout and stderr are read here: a long path list
    // and a chatty hook could otherwise fill both pipes and wait on each other forever.
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let data = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&data));
    let output = child.wait_with_output()?;
    match writer.join() {
        // Git may exit before reading everything (a locked index, a bad pathspec); its own
        // error below says why, which is more useful than "broken pipe".
        Ok(Err(e)) if e.kind() != std::io::ErrorKind::BrokenPipe && output.status.success() => {
            return Err(e.into());
        }
        _ => {}
    }
    super::cmdlog::record(
        dir,
        args,
        started.elapsed(),
        output.status.success(),
        &output.stderr,
    );
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(Error::Git(failure_text(&output)))
    }
}

/// What git said when it failed. Merge conflicts and "nothing to commit" are printed to
/// stdout, so an error made of stderr alone would be empty.
pub fn failure_text(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stderr.is_empty() {
        stdout
    } else if stdout.contains("CONFLICT (") {
        format!("{stdout}\n{stderr}")
    } else {
        stderr
    }
}

/// A path as a pathspec that matches only that path. Git reads `[id].ts` as a pattern that
/// also matches `i.ts` and `d.ts`, so discarding one file could throw away another. Plain
/// names stay as they are, which keeps the command log readable.
pub fn literal(path: &str) -> String {
    if path.starts_with(':') || path.contains(['*', '?', '[', '\\']) {
        format!(":(literal){path}")
    } else {
        path.to_string()
    }
}

/// NUL-separated [`literal`] paths for `--pathspec-from-file=- --pathspec-file-nul`.
pub fn pathspec<S: AsRef<str>>(files: &[S]) -> Vec<u8> {
    let mut buf = Vec::new();
    for f in files {
        buf.extend_from_slice(literal(f.as_ref()).as_bytes());
        buf.push(0);
    }
    buf
}

/// Runs git in `dir` and returns stdout, turning a non-zero exit into an error.
pub fn run(dir: &Path, args: &[&str]) -> Result<String> {
    run_env(dir, args, &[])
}

/// Like [`run`] with extra environment variables.
pub fn run_env(dir: &Path, args: &[&str], envs: &[(String, String)]) -> Result<String> {
    let output = run_raw_env(dir, args, envs)?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(Error::Git(failure_text(&output)))
    }
}

/// How a streamed command ended.
#[derive(Debug)]
pub struct StreamEnd {
    pub success: bool,
    /// The reader stopped early and git was terminated.
    pub stopped: bool,
    /// Exit code when git ran to the end.
    pub code: Option<i32>,
    pub stderr: String,
}

type ProgressSink = Box<dyn Fn(&Path, &str) + Send + Sync>;
static PROGRESS: OnceLock<ProgressSink> = OnceLock::new();

/// Installs a callback for progress lines of long network commands (clone, fetch, push).
pub fn set_progress_sink(sink: ProgressSink) {
    let _ = PROGRESS.set(sink);
}

/// Runs git and hands stdout to `on_record` one `sep`-terminated record at a time, without
/// holding the whole output in memory. Returning `false` stops reading and ends git, so a
/// caller that needs the first N commits or the first 512 KB of a diff never waits for the
/// rest. Stderr is read on another thread; lines ending in `\r` or `\n` are passed to the
/// progress sink when `progress` is set.
pub fn stream(
    dir: &Path,
    args: &[&str],
    envs: &[(String, String)],
    sep: u8,
    progress: bool,
    mut on_record: impl FnMut(&[u8]) -> bool,
) -> Result<StreamEnd> {
    use std::io::{BufRead, BufReader, Read};
    use std::process::Stdio;

    let git = git_binary().ok_or(Error::GitNotFound)?;
    let started = std::time::Instant::now();
    let mut child = base_command(&git.path)
        .current_dir(dir)
        .envs(envs.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .args(FIXED_CONFIG)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let mut stderr_pipe = child.stderr.take().expect("stderr is piped");
    let dir_owned = dir.to_path_buf();
    let errors = std::thread::spawn(move || {
        // Keep the last 64 KB: enough for any error message, bounded for chatty commands.
        let mut kept: Vec<u8> = Vec::new();
        let mut line: Vec<u8> = Vec::new();
        let mut buf = [0u8; 8192];
        while let Ok(n) = stderr_pipe.read(&mut buf) {
            if n == 0 {
                break;
            }
            for &b in &buf[..n] {
                if b == b'\r' || b == b'\n' {
                    if progress
                        && !line.is_empty()
                        && let Some(sink) = PROGRESS.get()
                    {
                        sink(&dir_owned, String::from_utf8_lossy(&line).trim());
                    }
                    line.clear();
                } else {
                    line.push(b);
                }
            }
            kept.extend_from_slice(&buf[..n]);
            if kept.len() > 64 * 1024 {
                kept.drain(..kept.len() - 64 * 1024);
            }
        }
        kept
    });

    let mut reader =
        BufReader::with_capacity(64 * 1024, child.stdout.take().expect("stdout is piped"));
    let mut record = Vec::new();
    let mut stopped = false;
    loop {
        record.clear();
        let n = match reader.read_until(sep, &mut record) {
            Ok(n) => n,
            Err(e) => {
                // Do not leave git running (and holding locks) after a failed read.
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.into());
            }
        };
        if n == 0 {
            break;
        }
        if record.last() == Some(&sep) {
            record.pop();
        }
        if !on_record(&record) {
            stopped = true;
            let _ = child.kill();
            break;
        }
    }
    drop(reader);
    let status = child.wait()?;
    let stderr = errors.join().unwrap_or_default();
    let success = stopped || status.success();
    super::cmdlog::record(dir, args, started.elapsed(), success, &stderr);
    Ok(StreamEnd {
        success,
        stopped,
        code: status.code(),
        stderr: String::from_utf8_lossy(&stderr).trim().to_string(),
    })
}

/// Stdout of git up to `limit` bytes; the flag says whether more was cut off.
/// A 2 GB diff of a generated file costs 512 KB instead of 2 GB of memory.
pub fn run_limited(dir: &Path, args: &[&str], limit: usize) -> Result<(String, bool)> {
    run_limited_ok(dir, args, limit, &[0])
}

/// [`run_limited`] that also accepts the given exit codes (`diff --no-index` exits 1 when
/// the files differ, which is the normal case).
pub fn run_limited_ok(
    dir: &Path,
    args: &[&str],
    limit: usize,
    ok_codes: &[i32],
) -> Result<(String, bool)> {
    let mut out: Vec<u8> = Vec::new();
    let mut truncated = false;
    let end = stream(dir, args, &[], b'\n', false, |line| {
        if out.len() + line.len() + 1 > limit {
            truncated = true;
            return false;
        }
        out.extend_from_slice(line);
        out.push(b'\n');
        true
    })?;
    let accepted = end.stopped || end.code.is_some_and(|c| ok_codes.contains(&c));
    if !accepted {
        return Err(Error::Git(end.stderr));
    }
    Ok((String::from_utf8_lossy(&out).into_owned(), truncated))
}

/// Like [`run_raw_env`] for network commands: progress lines go to the progress sink while
/// git runs, so a long clone or fetch shows how far it is.
pub fn run_with_progress(
    dir: &Path,
    args: &[&str],
    envs: &[(String, String)],
) -> Result<std::process::Output> {
    let mut stdout: Vec<u8> = Vec::new();
    let end = stream(dir, args, envs, b'\n', true, |line| {
        stdout.extend_from_slice(line);
        stdout.push(b'\n');
        true
    })?;
    #[cfg(unix)]
    let status = {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(if end.success { 0 } else { 1 << 8 })
    };
    #[cfg(windows)]
    let status = {
        use std::os::windows::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(if end.success { 0 } else { 1 })
    };
    Ok(Output {
        status,
        stdout,
        stderr: end.stderr.into_bytes(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_with_commits(n: usize) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        run(p, &["init", "-q", "-b", "main"]).unwrap();
        run(p, &["config", "user.name", "T"]).unwrap();
        run(p, &["config", "user.email", "t@x"]).unwrap();
        run(p, &["config", "commit.gpgsign", "false"]).unwrap();
        for i in 0..n {
            run(
                p,
                &["commit", "-q", "--allow-empty", "-m", &format!("c{i}")],
            )
            .unwrap();
        }
        d
    }

    #[test]
    fn streams_records_and_stops_early() {
        let d = repo_with_commits(30);
        let mut seen = Vec::new();
        let end = stream(d.path(), &["log", "--format=%s%x00"], &[], 0, false, |r| {
            let s = String::from_utf8_lossy(r).trim().to_string();
            if !s.is_empty() {
                seen.push(s);
            }
            seen.len() < 5
        })
        .unwrap();
        assert!(end.stopped && end.success);
        assert_eq!(seen, ["c29", "c28", "c27", "c26", "c25"]);
    }

    #[test]
    fn limited_output_is_cut_at_a_line() {
        let d = repo_with_commits(50);
        let (text, cut) = run_limited(d.path(), &["log", "--format=%s"], 40).unwrap();
        assert!(cut);
        assert!(text.len() <= 40 && text.ends_with('\n'));
        let (all, cut) = run_limited(d.path(), &["log", "--format=%s"], 1 << 20).unwrap();
        assert!(!cut);
        assert_eq!(all.lines().count(), 50);
    }

    #[test]
    fn large_stdin_and_large_output_do_not_block() {
        // Both pipes far larger than an OS pipe buffer: writing all of stdin before reading
        // stdout would wait forever.
        let d = repo_with_commits(1);
        let head = run(d.path(), &["rev-parse", "HEAD"]).unwrap();
        let input = format!("{}\n", head.trim()).repeat(20_000);
        let out =
            run_with_stdin(d.path(), &["cat-file", "--batch-check"], input.as_bytes()).unwrap();
        assert_eq!(out.lines().count(), 20_000);
    }

    #[test]
    fn git_errors_win_over_a_closed_stdin() {
        let d = tempfile::tempdir().unwrap();
        let input = "x\0".repeat(200_000);
        let e = run_with_stdin(
            d.path(),
            &["add", "--pathspec-from-file=-", "--pathspec-file-nul"],
            input.as_bytes(),
        )
        .unwrap_err();
        assert!(
            e.to_string()
                .to_lowercase()
                .contains("not a git repository")
        );
    }

    #[test]
    fn failures_keep_stderr() {
        let d = tempfile::tempdir().unwrap();
        let e = run_limited(d.path(), &["log"], 100).unwrap_err();
        assert!(
            e.to_string()
                .to_lowercase()
                .contains("not a git repository")
        );
        let out = run_with_progress(d.path(), &["status"], &[]).unwrap();
        assert!(!out.status.success());
    }
}
