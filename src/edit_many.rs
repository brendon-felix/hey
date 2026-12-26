//! Guarded edits of several files in one call. Every file's edits are made in
//! memory first, so a mistake in one leaves all of them alone; a write that
//! then fails puts back the files written before it. The batch is not
//! isolated from observers or crash-atomic.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rig_core::completion::ToolAnnotations;
use rig_core::tool::{
    ContentHash, FileChange, FilesChanged, Scope, Tool, ToolContext, ToolErrorKind,
    ToolExecutionError, Touches, args_schema, content_hash,
};
use rig_tools::fs::io_error;
use rig_tools::overlay::Overlay;
use rig_tools::workspace::Workspace;
use rig_tools::{EditArgs, Seen, blocking};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::file_tools::{run_engine, unchanged_text, write_annotations};
use crate::workbench::Fenced;

pub const MAX_FILES: usize = 16;

pub struct EditMany {
    pub workspace: Arc<Fenced>,
    pub base: Option<PathBuf>,
    pub confine: bool,
    pub seen: Seen,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// The files to edit, each named once with all of its replacements.
    #[schemars(length(min = 1, max = 16))]
    pub files: Vec<EditArgs>,
}

impl Args {
    /// The batch the typed executor will accept, also used for admission and
    /// undo, so invalid calls don't ask for directories or take checkpoints.
    pub fn parse(value: &Value) -> Result<Self, ToolExecutionError> {
        serde_json::from_value::<Self>(value.clone())
            .map_err(|error| ToolExecutionError::invalid_args(error.to_string()))?
            .checked()
    }

    fn checked(self) -> Result<Self, ToolExecutionError> {
        if !(1..=MAX_FILES).contains(&self.files.len()) {
            return Err(ToolExecutionError::invalid_args(format!(
                "Provide 1 to {MAX_FILES} files; nothing was written."
            )));
        }
        if self.paths().any(|path| path.trim().is_empty()) {
            return Err(ToolExecutionError::invalid_args(
                "File paths cannot be blank; nothing was written.",
            ));
        }
        Ok(self)
    }

    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(|file| file.path.as_str())
    }
}

/// One file's edits, made but not written.
struct Staged {
    path: PathBuf,
    before: String,
    hash: ContentHash,
    after: String,
    changes: Vec<FileChange>,
    output: String,
}

impl Tool for EditMany {
    const NAME: &'static str = "edit_many";
    type Args = Args;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        format!(
            "Replace text in up to {MAX_FILES} existing files on one machine in one call. Each \
             entry of `files` takes a `path` and `edits`, which work as in `edit`; name each file \
             once. Prefer it to several `edit` calls or a script when a change spans files. All \
             edits are checked before any file is written: if one does not match, or a file \
             changed since it was last seen, nothing is written and the error names every file \
             that needs fixing. Returns the changed lines of each file as they now read."
        )
    }

    fn parameters(&self) -> Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        write_annotations()
    }

    fn footprint(&self, args: &Args) -> Touches {
        let workspace: &dyn Workspace = &*self.workspace;
        Touches::Writes(Scope::Paths(
            args.paths()
                .map(|path| workspace.resolve(self.base.as_deref(), path))
                .collect(),
        ))
    }

    async fn call(
        &self,
        context: &mut ToolContext,
        args: Args,
    ) -> Result<String, ToolExecutionError> {
        let args = args.checked()?;
        let count = args.files.len();
        let mut paths: Vec<PathBuf> = Vec::new();
        for file in &args.files {
            let workspace: &dyn Workspace = &*self.workspace;
            let path = workspace.place(self.base.as_deref(), self.confine, &file.path)?;
            if paths.contains(&path) {
                return Err(ToolExecutionError::invalid_args(format!(
                    "{} is in `files` more than once; nothing was written. Put all of its \
                     replacements in one entry.",
                    file.path
                )));
            }
            paths.push(path);
        }
        let (mut staged, mut failed) = (Vec::new(), Vec::new());
        for (index, (file, path)) in args.files.into_iter().zip(paths).enumerate() {
            let shown = file.path.clone();
            match self.stage(file, path).await {
                Ok(file) => staged.push(file),
                Err(error) => failed.push((format!("files[{index}] ({shown})"), error)),
            }
        }
        if let Some((_, first)) = failed.first() {
            // A stale file makes the same call worth sending again.
            let kind = match failed.iter().all(|(_, error)| error.kind() == first.kind()) {
                true => first.kind(),
                false => ToolErrorKind::Other,
            };
            let reasons: Vec<String> = failed
                .iter()
                .map(|(file, error)| format!("{file}: {}", error.message()))
                .collect();
            return Err(ToolExecutionError::new(
                kind,
                format!(
                    "Nothing was written to any file: {} of {count} could not be edited. Fix \
                     these, then send the whole batch again.\n{}",
                    failed.len(),
                    reasons.join("\n")
                ),
            ));
        }
        let (workspace, seen) = (self.workspace.clone(), self.seen.clone());
        let staged = blocking(move || {
            publish(&staged, &seen, |path, bytes, expected| {
                workspace.overwrite_file(path, bytes, expected)
            })?;
            Ok(staged)
        })
        .await?;
        let unit = if count == 1 { "file" } else { "files" };
        let mut output = format!("Edited {count} {unit}.");
        let mut changes = Vec::new();
        for file in staged {
            output.push_str("\n\n");
            output.push_str(&file.output);
            changes.extend(file.changes);
        }
        context.insert_result(FilesChanged(changes))?;
        Ok(output)
    }
}

impl EditMany {
    /// Makes one file's edits over the disk, which stays as it is.
    async fn stage(&self, args: EditArgs, path: PathBuf) -> Result<Staged, ToolExecutionError> {
        let (before, hash) =
            unchanged_text(&self.workspace, &self.seen, &path, &args.edits).await?;
        let overlay = Arc::new(Overlay::new(self.workspace.clone()));
        let engine = rig_tools::Edit {
            workspace: overlay.clone(),
            base: self.base.clone(),
            confine: self.confine,
            seen: Seen::default(),
        };
        engine.seen.saw_whole(&path, &before);
        let mut context = ToolContext::new();
        let output = run_engine(&engine, &mut context, args).await?;
        let changes = context.result::<FilesChanged>()?.unwrap_or_default().0;
        let after = (&*overlay as &dyn Workspace).read_text(&path)?;
        Ok(Staged {
            path,
            before,
            hash,
            after,
            changes,
            output,
        })
    }
}

/// Writes every staged file with `write`, which refuses a file that no longer
/// has the hash it is given. When one fails, those before it are put back,
/// unless another writer has changed them since.
fn publish(
    staged: &[Staged],
    seen: &Seen,
    mut write: impl FnMut(&Path, &[u8], &ContentHash) -> io::Result<()>,
) -> Result<(), ToolExecutionError> {
    for (index, file) in staged.iter().enumerate() {
        let Err(error) = write(&file.path, file.after.as_bytes(), &file.hash) else {
            continue;
        };
        let mut residue = Vec::new();
        for done in staged[..index].iter().rev() {
            let written = content_hash(done.after.as_bytes());
            if let Err(error) = write(&done.path, done.before.as_bytes(), &written) {
                seen.forget(&done.path);
                residue.push(format!("{}: {error}", done.path.display()));
            }
        }
        let error = io_error(&file.path.to_string_lossy(), error);
        let rest = if residue.is_empty() {
            "No edits of this batch remain applied.".to_owned()
        } else {
            format!(
                "The batch was only partly undone; read these files before going on: {}",
                residue.join("; ")
            )
        };
        return Err(ToolExecutionError::new(
            error.kind(),
            format!("{} {rest}", error.message()),
        ));
    }
    for file in staged {
        seen.saw_whole(&file.path, &file.after);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn fixture() -> (tempfile::TempDir, PathBuf, EditMany) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join("a"), "one\r\ntwo\r\n").unwrap();
        fs::write(root.join("b"), "three\n").unwrap();
        let tool = EditMany {
            workspace: Arc::new(Fenced::new(Vec::new())),
            base: Some(root.clone()),
            confine: true,
            seen: Seen::default(),
        };
        (dir, root, tool)
    }

    fn batch(files: &[(&str, &str, &str)]) -> Args {
        let files: Vec<Value> = files
            .iter()
            .map(|(path, old, new)| {
                json!({"path": path, "edits": [{"old_text": old, "new_text": new}]})
            })
            .collect();
        Args::parse(&json!({ "files": files })).unwrap()
    }

    fn text(root: &Path, name: &str) -> String {
        fs::read_to_string(root.join(name)).unwrap()
    }

    #[tokio::test]
    async fn edits_every_file_and_reports_each_change() {
        let (_dir, root, tool) = fixture();
        let mut context = ToolContext::new();
        let output = tool
            .call(
                &mut context,
                batch(&[("a", "two", "2"), ("b", "three", "3")]),
            )
            .await
            .unwrap();
        assert!(
            output.starts_with("Edited 2 files.\n\nEdited a: line 2."),
            "{output}"
        );
        assert!(output.contains("\n\nEdited b: line 1."), "{output}");
        assert_eq!(text(&root, "a"), "one\r\n2\r\n", "line endings are kept");
        assert_eq!(text(&root, "b"), "3\n");
        assert_eq!(
            context.result::<FilesChanged>().unwrap().unwrap().0.len(),
            2
        );
        // What the batch left counts as seen, so a next one goes through.
        tool.call(&mut context, batch(&[("a", "2", "II")]))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn one_bad_file_leaves_all_alone_and_every_problem_is_named() {
        let (_dir, root, tool) = fixture();
        let mut context = ToolContext::new();
        let error = tool
            .call(
                &mut context,
                batch(&[("a", "two", "2"), ("b", "gone", "x"), ("c", "x", "y")]),
            )
            .await
            .unwrap_err();
        let message = error.message();
        assert!(message.starts_with("Nothing was written"), "{message}");
        assert!(message.contains("files[1] (b)"), "{message}");
        assert!(message.contains("files[2] (c)"), "{message}");
        assert!(!message.contains("files[0]"), "{message}");
        assert_eq!(text(&root, "a"), "one\r\ntwo\r\n");
        assert!(context.result::<FilesChanged>().unwrap().is_none());

        let twice = batch(&[("a", "one", "1"), ("./a", "two", "2")]);
        let error = tool.call(&mut context, twice).await.unwrap_err();
        assert!(error.message().contains("more than once"), "{error}");
        assert_eq!(text(&root, "a"), "one\r\ntwo\r\n");
    }

    #[tokio::test]
    async fn a_file_changed_since_it_was_seen_holds_up_the_batch() {
        let (_dir, root, tool) = fixture();
        tool.seen.saw_whole(&root.join("b"), "three\n");
        fs::write(root.join("b"), "three\nmore\n").unwrap();
        let args = batch(&[("a", "two", "2"), ("b", "three", "3")]);
        let mut context = ToolContext::new();
        let error = tool.call(&mut context, args.clone()).await.unwrap_err();
        assert!(error.message().contains("changed since"), "{error}");
        assert!(error.message().contains("more"), "{error}");
        assert_eq!(text(&root, "a"), "one\r\ntwo\r\n");
        tool.call(&mut context, args).await.unwrap();
        assert_eq!(text(&root, "b"), "3\nmore\n");
    }

    async fn staged(tool: &EditMany, root: &Path) -> Vec<Staged> {
        let mut staged = Vec::new();
        for file in batch(&[("a", "two", "2"), ("b", "three", "3")]).files {
            let path = root.join(&file.path);
            staged.push(tool.stage(file, path).await.unwrap());
        }
        staged
    }

    #[tokio::test]
    async fn a_failed_write_puts_back_the_files_before_it() {
        let (_dir, root, tool) = fixture();
        let staged = staged(&tool, &root).await;
        assert_eq!(text(&root, "a"), "one\r\ntwo\r\n", "staging writes nothing");
        fs::write(root.join("b"), "another writer\n").unwrap();
        let error = publish(&staged, &tool.seen, |path, bytes, expected| {
            tool.workspace.overwrite_file(path, bytes, expected)
        })
        .unwrap_err();
        assert!(error.message().contains("No edits of this batch remain"));
        assert_eq!(text(&root, "a"), "one\r\ntwo\r\n");
        assert_eq!(text(&root, "b"), "another writer\n");
    }

    #[tokio::test]
    async fn undoing_a_batch_does_not_overwrite_another_writer() {
        let (_dir, root, tool) = fixture();
        let staged = staged(&tool, &root).await;
        let error = publish(&staged, &tool.seen, |path, bytes, expected| {
            if path == root.join("b") {
                fs::write(root.join("a"), "another writer\n").unwrap();
                return Err(io::Error::other("injected failure"));
            }
            tool.workspace.overwrite_file(path, bytes, expected)
        })
        .unwrap_err();
        assert!(error.message().contains("only partly undone"), "{error}");
        assert_eq!(text(&root, "a"), "another writer\n");
        assert_eq!(text(&root, "b"), "three\n");
    }

    #[test]
    fn refuses_batches_that_are_empty_too_large_or_blank() {
        let file =
            |path: &str| json!({"path": path, "edits": [{"old_text": "a", "new_text": "b"}]});
        for files in [Vec::new(), vec![file("a"); MAX_FILES + 1], vec![file(" ")]] {
            assert!(Args::parse(&json!({ "files": files })).is_err());
        }
    }
}
