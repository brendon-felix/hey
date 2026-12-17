//! Whole-file writes and guarded edits on the machine that owns the file.

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rig_core::completion::ToolAnnotations;
use rig_core::tool::{
    FilesChanged, Scope, Tool, ToolContext, ToolExecutionError, Touches, args_schema, content_hash,
};
use rig_tools::fs::{file_change, io_error};
use rig_tools::workspace::Workspace;
use rig_tools::{EditArgs, Seen, blocking};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::workbench::Fenced;

#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WriteMode {
    #[default]
    Create,
    Overwrite,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteArgs {
    /// The file to write.
    pub path: String,
    /// The whole new content.
    pub content: String,
    /// `create` (default) requires a new path; `overwrite` requires an existing text file.
    #[serde(default)]
    pub mode: WriteMode,
}

pub struct Write {
    pub workspace: Arc<Fenced>,
    pub base: Option<PathBuf>,
    pub confine: bool,
    pub seen: Seen,
}

impl Tool for Write {
    const NAME: &'static str = "write";
    type Args = WriteArgs;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Write a whole text file. `mode: create` (the default) creates a new file and parent \
         directories, and refuses to replace an existing entry. `mode: overwrite` replaces an \
         existing text file, and refuses if it is missing or changed since it was last seen. \
         Use `edit` for partial changes."
            .into()
    }

    fn parameters(&self) -> Value {
        args_schema::<WriteArgs>()
    }

    fn annotations(&self) -> ToolAnnotations {
        write_annotations()
    }

    fn footprint(&self, args: &WriteArgs) -> Touches {
        touches(&*self.workspace, self.base.as_deref(), &args.path)
    }

    async fn call(
        &self,
        context: &mut ToolContext,
        args: WriteArgs,
    ) -> Result<String, ToolExecutionError> {
        let workspace: &dyn Workspace = &*self.workspace;
        let path = workspace.place(self.base.as_deref(), self.confine, &args.path)?;
        let (workspace, seen) = (self.workspace.clone(), self.seen.clone());
        let (output, change) = blocking(move || {
            let shown = path.to_string_lossy();
            let before = match args.mode {
                WriteMode::Create => {
                    workspace.create_file(&path, args.content.as_bytes()).map_err(|error| {
                        if error.kind() == ErrorKind::AlreadyExists {
                            ToolExecutionError::invalid_args(format!(
                                "{shown} already exists; nothing was written. Use `edit` for partial changes \
                                 or `mode: overwrite` only for an intentional complete rewrite."
                            ))
                        } else {
                            io_error(&shown, error)
                        }
                    })?;
                    None
                }
                WriteMode::Overwrite => {
                    let before = (&*workspace as &dyn Workspace).read_text(&path)?;
                    let expected = content_hash(before.as_bytes());
                    if seen.hash(&path).is_some_and(|seen| seen != expected) {
                        return Err(io_error(&shown, stale()));
                    }
                    workspace.overwrite_file(&path, args.content.as_bytes(), &expected)
                        .map_err(|error| io_error(&shown, error))?;
                    Some(before)
                }
            };
            seen.saw_whole(&path, &args.content);
            let change = file_change(&shown, before.as_deref(), Some(&args.content));
            let path = args.path;
            let output = if let Some(before) = before {
                let lines = before.lines().count();
                let unit = if lines == 1 { "line" } else { "lines" };
                format!("Replaced {path}, which had {lines} {unit}.")
            } else {
                format!("Created {path}.")
            };
            Ok((output, change))
        })
        .await?;
        context.insert_result(FilesChanged(vec![change]))?;
        Ok(output)
    }
}

pub struct Edit {
    pub workspace: Arc<Fenced>,
    pub base: Option<PathBuf>,
    pub confine: bool,
    pub seen: Seen,
}

impl Tool for Edit {
    const NAME: &'static str = "edit";
    type Args = EditArgs;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        format!(
            "{} If the file changed since it was last seen, no edits are applied. Read the \
             relevant lines again, then rebuild the batch from the current text.",
            rig_tools::Edit::default().description()
        )
    }

    fn parameters(&self) -> Value {
        args_schema::<EditArgs>()
    }

    fn annotations(&self) -> ToolAnnotations {
        write_annotations()
    }

    fn footprint(&self, args: &EditArgs) -> Touches {
        touches(&*self.workspace, self.base.as_deref(), &args.path)
    }

    async fn call(
        &self,
        context: &mut ToolContext,
        args: EditArgs,
    ) -> Result<String, ToolExecutionError> {
        let workspace: &dyn Workspace = &*self.workspace;
        let path = workspace.place(self.base.as_deref(), self.confine, &args.path)?;
        let workspace = self.workspace.clone();
        let check = path.clone();
        let observed = self.seen.hash(&path);
        let (before, hash) = blocking(move || {
            let before = (&*workspace as &dyn Workspace).read_text(&check)?;
            let hash = content_hash(before.as_bytes());
            if observed.is_some_and(|seen| seen != hash) {
                return Err(io_error(&check.to_string_lossy(), stale()));
            }
            Ok((before, hash))
        })
        .await?;
        // Keep the upstream matcher and diff, but never let its fallback write
        // to a newer file. Failed edits must not clear the shared observation.
        let seen = Seen::default();
        seen.saw_whole(&path, &before);
        let engine = rig_tools::Edit {
            workspace: Arc::new(self.workspace.guarded_edit(path.clone(), hash)),
            base: self.base.clone(),
            confine: self.confine,
            seen,
        };
        let output = engine.call(context, args).await?;
        if let Some((_, text)) = engine.seen.text(&path) {
            self.seen.saw_whole(&path, &text);
        } else if let Some(hash) = engine.seen.hash(&path) {
            self.seen.saw(&path, hash);
        }
        Ok(output)
    }
}

fn touches(workspace: &dyn Workspace, base: Option<&Path>, path: &str) -> Touches {
    Touches::Writes(Scope::Paths(vec![workspace.resolve(base, path)]))
}

fn write_annotations() -> ToolAnnotations {
    ToolAnnotations::default()
        .with_destructive(true)
        .with_idempotent(false)
        .with_open_world(false)
}

pub(crate) fn stale() -> io::Error {
    io::Error::other(
        "the file changed since it was last seen; nothing was written. Use `read` with \
         `offset` and `limit` for the relevant lines, then retry with the current text. \
         Do not retry before rereading or switch to a whole-file write to bypass this check.",
    )
}
