use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use notify::RecursiveMode;
use notify_debouncer_mini::{DebounceEventResult, Debouncer, new_debouncer};
use tauri::{AppHandle, Emitter, Manager, State};

type FsDebouncer = Debouncer<notify::RecommendedWatcher>;

#[derive(Default)]
pub struct RepoWatcher(Mutex<Option<(PathBuf, FsDebouncer)>>);

/// Changes inside `.git` that do not affect what the user sees (objects, logs, lock files)
/// would otherwise trigger a refresh storm during every git command.
fn is_noise(root: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(root) else {
        return false;
    };
    let mut parts = rel.components();
    match parts.next() {
        Some(Component::Normal(first)) if first == ".git" => match parts.next() {
            Some(Component::Normal(second)) => {
                let s = second.to_string_lossy();
                // Everything that moves a branch or starts and ends an operation.
                !matches!(
                    s.as_ref(),
                    "index"
                        | "HEAD"
                        | "refs"
                        | "packed-refs"
                        | "MERGE_HEAD"
                        | "CHERRY_PICK_HEAD"
                        | "REVERT_HEAD"
                )
            }
            _ => true,
        },
        _ => false,
    }
}

#[tauri::command]
pub fn watch_repo(
    app: AppHandle,
    state: State<'_, RepoWatcher>,
    path: PathBuf,
) -> Result<(), String> {
    let mut slot = state.0.lock().map_err(|e| e.to_string())?;
    if slot.as_ref().is_some_and(|(p, _)| p == &path) {
        return Ok(());
    }
    *slot = None;

    let root = path.clone();
    let handle = app.clone();
    let mut debouncer = new_debouncer(
        Duration::from_millis(350),
        move |res: DebounceEventResult| {
            if let Ok(events) = res
                && events.iter().any(|e| !is_noise(&root, &e.path))
            {
                let _ = handle.emit("repo-changed", root.to_string_lossy().to_string());
            }
        },
    )
    .map_err(|e| e.to_string())?;
    debouncer
        .watcher()
        .watch(&path, RecursiveMode::Recursive)
        .map_err(|e| e.to_string())?;
    *slot = Some((path, debouncer));
    Ok(())
}

#[tauri::command]
pub fn unwatch_repo(state: State<'_, RepoWatcher>) {
    if let Ok(mut slot) = state.0.lock() {
        *slot = None;
    }
}

pub fn init(app: &AppHandle) {
    app.manage(RepoWatcher::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_git_internals() {
        let root = Path::new("/r");
        assert!(is_noise(root, Path::new("/r/.git/objects/ab/cd")));
        assert!(is_noise(root, Path::new("/r/.git/logs/HEAD")));
        assert!(!is_noise(root, Path::new("/r/.git/index")));
        assert!(!is_noise(root, Path::new("/r/.git/HEAD")));
        assert!(!is_noise(root, Path::new("/r/.git/packed-refs")));
        assert!(!is_noise(root, Path::new("/r/src/main.rs")));
        assert!(!is_noise(root, Path::new("/r/Cargo.lock")));
    }
}
