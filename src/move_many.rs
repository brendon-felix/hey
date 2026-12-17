//! Bounded, rollback-on-error moves on a single machine. Each rename is
//! no-replace; the batch is not isolated from observers or crash-atomic.

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rig_core::completion::ToolAnnotations;
use rig_core::tool::{
    FileChange, FileState, FilesChanged, Tool, ToolContext, ToolExecutionError, args_schema,
};
use rig_tools::workspace::{Stat, Workspace};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::workbench::Fenced;

pub const MAX_MOVES: usize = 32;

pub struct MoveMany {
    pub workspace: Arc<Fenced>,
    pub base: Option<PathBuf>,
    pub confine: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Independent moves with distinct source and destination paths.
    #[schemars(length(min = 1, max = 32))]
    moves: Vec<Pair>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Pair {
    /// An existing regular file.
    from: String,
    /// A new file path in an existing directory. Never overwritten.
    to: String,
}

/// The exact paths the typed executor will accept, also used for admission
/// and undo. Invalid calls don't ask for directories or take checkpoints.
impl Args {
    pub fn parse(value: &Value) -> Result<Self, ToolExecutionError> {
        serde_json::from_value::<Self>(value.clone())
            .map_err(|error| ToolExecutionError::invalid_args(error.to_string()))?
            .checked()
    }

    fn checked(self) -> Result<Self, ToolExecutionError> {
        if !(1..=MAX_MOVES).contains(&self.moves.len()) {
            return Err(ToolExecutionError::invalid_args(format!(
                "Provide 1 to {MAX_MOVES} moves."
            )));
        }
        if self.paths().any(|path| path.trim().is_empty()) {
            return Err(ToolExecutionError::invalid_args(
                "Move paths cannot be blank.",
            ));
        }
        Ok(self)
    }

    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.moves
            .iter()
            .flat_map(|pair| [pair.from.as_str(), pair.to.as_str()])
    }
}

impl Tool for MoveMany {
    const NAME: &'static str = "move_many";
    type Args = Args;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        format!(
            "Move 1 to {MAX_MOVES} independent regular files in a batch on one machine. All paths must be distinct; destination folders must exist. No overwrites, chains, swaps, or cross-filesystem moves. Checks every pair first and rolls back earlier moves on failure."
        )
    }

    fn parameters(&self) -> Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_destructive(true)
            .with_idempotent(false)
            .with_open_world(false)
    }

    async fn call(
        &self,
        context: &mut ToolContext,
        args: Args,
    ) -> Result<String, ToolExecutionError> {
        let args = args.checked()?;
        let (workspace, base, confine) = (self.workspace.clone(), self.base.clone(), self.confine);
        let count = args.moves.len();
        let changes = rig_tools::blocking(move || {
            // Serialize batches in this process, including their rollback.
            static BATCH: Mutex<()> = Mutex::new(());
            let _guard = BATCH
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prepared = prepare(&workspace, base.as_deref(), confine, args)?;
            apply(&prepared, |from, to| workspace.rename_new(from, to))?;
            Ok(prepared.iter().flat_map(file_changes).collect())
        })
        .await?;
        context.insert_result(FilesChanged(changes))?;
        Ok(format!("Moved {count} files."))
    }
}

struct Move {
    from: PathBuf,
    to: PathBuf,
    state: FileState,
    identity: same_file::Handle,
}

fn prepare(
    workspace: &Fenced,
    base: Option<&Path>,
    confine: bool,
    args: Args,
) -> Result<Vec<Move>, ToolExecutionError> {
    let ws: &dyn Workspace = workspace;
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut prepared = Vec::new();
    for Pair { from, to } in args.moves {
        let mut resolve = |path: &str| {
            let full = ws.place(base, confine, path)?;
            let raw = ws.join(base.unwrap_or(Path::new("")), path.as_ref());
            if workspace
                .is_symlink(&raw)
                .map_err(|error| io_error(&raw, error))?
            {
                return Err(ToolExecutionError::invalid_args(format!(
                    "{path}: symbolic links cannot be moved or replaced in a batch."
                )));
            }
            if paths
                .iter()
                .any(|other| other.starts_with(&full) || full.starts_with(other))
            {
                return Err(ToolExecutionError::invalid_args(format!(
                    "{path}: batch move paths must be distinct and cannot contain one another."
                )));
            }
            paths.push(full.clone());
            Ok(full)
        };
        let (from, to) = (resolve(&from)?, resolve(&to)?);
        let size = match ws.stat(&from).map_err(|error| io_error(&from, error))? {
            Stat::File { size, .. } => size,
            Stat::Missing => {
                return Err(ToolExecutionError::not_found(format!(
                    "{}: no such file",
                    from.display()
                )));
            }
            _ => {
                return Err(ToolExecutionError::invalid_args(format!(
                    "{} is not a regular file",
                    from.display()
                )));
            }
        };
        if ws.stat(&to).map_err(|error| io_error(&to, error))? != Stat::Missing {
            return Err(ToolExecutionError::invalid_args(format!(
                "{} already exists; batch moves never overwrite",
                to.display()
            )));
        }
        let parent = to.parent().ok_or_else(|| {
            ToolExecutionError::invalid_args("Destination needs a parent directory.")
        })?;
        if ws.stat(parent).map_err(|error| io_error(parent, error))? != Stat::Dir {
            return Err(ToolExecutionError::invalid_args(format!(
                "Destination directory {} must already exist",
                parent.display()
            )));
        }
        let identity =
            same_file::Handle::from_path(&from).map_err(|error| io_error(&from, error))?;
        prepared.push(Move {
            from,
            to,
            state: FileState::unread(size),
            identity,
        });
    }
    Ok(prepared)
}

fn apply(
    prepared: &[Move],
    mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<(), ToolExecutionError> {
    for (index, item) in prepared.iter().enumerate() {
        if let Err(error) =
            check_identity(&item.from, &item.identity).and_then(|()| rename(&item.from, &item.to))
        {
            let mut residue = Vec::new();
            for previous in prepared[..index].iter().rev() {
                if let Err(error) = check_identity(&previous.to, &previous.identity)
                    .and_then(|()| rename(&previous.to, &previous.from))
                {
                    residue.push(format!(
                        "{} back to {}: {error}",
                        previous.to.display(),
                        previous.from.display()
                    ));
                }
            }
            let summary = format!(
                "Could not move {} to {}: {error}",
                item.from.display(),
                item.to.display()
            );
            let (kind, message) = if residue.is_empty() {
                (
                    error.kind(),
                    format!("{summary}. No batch moves remain applied."),
                )
            } else {
                (
                    ErrorKind::Other,
                    format!(
                        "{summary}. Rollback incomplete; inspect these paths before retrying: {}",
                        residue.join("; ")
                    ),
                )
            };
            return Err(io_error(&item.from, io::Error::new(kind, message)));
        }
    }
    Ok(())
}

fn check_identity(path: &Path, expected: &same_file::Handle) -> io::Result<()> {
    if &same_file::Handle::from_path(path)? == expected {
        Ok(())
    } else {
        Err(io::Error::other(
            "the original file is no longer at this path",
        ))
    }
}

fn file_changes(item: &Move) -> [FileChange; 2] {
    [
        FileChange::deleted(item.from.to_string_lossy(), 0).with_before(item.state.clone()),
        FileChange::created(item.to.to_string_lossy(), 0).with_after(item.state.clone()),
    ]
}

fn io_error(path: &Path, error: io::Error) -> ToolExecutionError {
    let message = format!("{}: {error}", path.display());
    match error.kind() {
        ErrorKind::PermissionDenied => ToolExecutionError::permission_denied(message),
        ErrorKind::NotFound => ToolExecutionError::not_found(message),
        ErrorKind::AlreadyExists | ErrorKind::InvalidInput => {
            ToolExecutionError::invalid_args(message)
        }
        _ => ToolExecutionError::other(message),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    // Both paths are live, NUL-terminated strings. Fail closed if the
    // kernel or filesystem does not support a no-replace rename.
    #[cfg(target_os = "linux")]
    let status = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    let status = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    let wide = |path: &Path| {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "path contains a NUL",
            ));
        }
        wide.push(0);
        Ok(wide)
    };
    let (from, to) = (wide(from)?, wide(to)?);
    // Neither MOVEFILE_REPLACE_EXISTING nor MOVEFILE_COPY_ALLOWED is set.
    let status = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) };
    if status != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn rename_new(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::Error::new(
        ErrorKind::Unsupported,
        "atomic no-replace rename is unavailable on this platform",
    ))
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos", windows)))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn fixture() -> (tempfile::TempDir, PathBuf, MoveMany) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join("a"), b"one").unwrap();
        fs::write(root.join("b"), b"two").unwrap();
        let tool = MoveMany {
            workspace: Arc::new(Fenced::new(Vec::new())),
            base: Some(root.clone()),
            confine: true,
        };
        (dir, root, tool)
    }

    fn pair(second: &str) -> Args {
        Args::parse(&json!({"moves":[{"from":"a","to":"new-a"},{"from":second,"to":"new-b"}]}))
            .unwrap()
    }

    #[tokio::test]
    async fn bad_later_pair_does_not_apply_the_first() {
        let (_dir, root, tool) = fixture();
        let mut context = ToolContext::new();
        for args in [pair("missing"), pair("./a")] {
            assert!(tool.call(&mut context, args).await.is_err());
            assert!(root.join("a").exists());
            assert!(!root.join("new-a").exists());
            assert!(context.result::<FilesChanged>().unwrap().is_none());
        }
    }

    #[test]
    fn competing_destination_rolls_back_earlier_moves_without_overwriting() {
        let (_dir, root, tool) = fixture();
        let moves = prepare(&tool.workspace, Some(&root), true, pair("b")).unwrap();
        fs::write(root.join("new-b"), b"racer").unwrap();
        let result = apply(&moves, rename_new);
        assert!(
            result
                .unwrap_err()
                .message()
                .contains("No batch moves remain applied")
        );
        assert_eq!(fs::read(root.join("a")).unwrap(), b"one");
        assert_eq!(fs::read(root.join("b")).unwrap(), b"two");
        assert_eq!(fs::read(root.join("new-b")).unwrap(), b"racer");
        assert!(!root.join("new-a").exists());
    }

    #[test]
    fn rollback_does_not_move_a_replacement_at_the_destination() {
        let (_dir, root, tool) = fixture();
        let moves = prepare(&tool.workspace, Some(&root), true, pair("b")).unwrap();
        let result = apply(&moves, |from, to| {
            if from == root.join("b") {
                fs::rename(root.join("new-a"), root.join("external")).unwrap();
                fs::write(root.join("new-a"), b"replacement").unwrap();
                return Err(io::Error::other("injected failure"));
            }
            rename_new(from, to)
        });
        assert!(
            result
                .unwrap_err()
                .message()
                .contains("original file is no longer")
        );
        assert_eq!(fs::read(root.join("new-a")).unwrap(), b"replacement");
        assert_eq!(fs::read(root.join("external")).unwrap(), b"one");
        assert!(!root.join("a").exists());
    }

    #[test]
    fn rollback_collision_reports_the_remaining_move_and_preserves_both_files() {
        let (_dir, root, tool) = fixture();
        let moves = prepare(&tool.workspace, Some(&root), true, pair("b")).unwrap();
        let result = apply(&moves, |from, to| {
            if from == root.join("b") {
                fs::write(root.join("a"), b"new source").unwrap();
                return Err(io::Error::other("injected failure"));
            }
            rename_new(from, to)
        });
        assert!(
            result
                .unwrap_err()
                .message()
                .contains("Rollback incomplete")
        );
        assert_eq!(fs::read(root.join("a")).unwrap(), b"new source");
        assert_eq!(fs::read(root.join("new-a")).unwrap(), b"one");
    }
}
