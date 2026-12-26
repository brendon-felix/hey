//! Whole-file writes and guarded edits on the machine that owns the file.

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rig_core::completion::ToolAnnotations;
use rig_core::tool::{
    ContentHash, FilesChanged, Scope, Tool, ToolContext, ToolErrorKind, ToolExecutionError,
    Touches, args_schema, content_hash,
};
use rig_tools::fs::{file_change, io_error};
use rig_tools::workspace::Workspace;
use rig_tools::{EditArgs, Replacement, Seen, blocking};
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
             relevant lines again unless the error shows them, then rebuild the batch from the \
             current text. To change several files, use `edit_many`.",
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
        let (before, hash) =
            unchanged_text(&self.workspace, &self.seen, &path, &args.edits).await?;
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
        let output = run_engine(&engine, context, args).await?;
        if let Some((_, text)) = engine.seen.text(&path) {
            self.seen.saw_whole(&path, &text);
        } else if let Some(hash) = engine.seen.hash(&path) {
            self.seen.saw(&path, hash);
        }
        Ok(output)
    }
}

/// The text of `path` and its hash, refused when the file changed since it
/// was last `seen`, with the lines that `edits` concern when they fit.
pub(crate) async fn unchanged_text(
    workspace: &Arc<Fenced>,
    seen: &Seen,
    path: &Path,
    edits: &[Replacement],
) -> Result<(String, ContentHash), ToolExecutionError> {
    let (workspace, seen, path) = (workspace.clone(), seen.clone(), path.to_path_buf());
    let mut edits = edits.to_vec();
    drop_unchanging(&mut edits);
    blocking(move || {
        let observed = seen.hash(&path);
        let before = (&*workspace as &dyn Workspace).read_text(&path)?;
        let hash = content_hash(before.as_bytes());
        if observed.is_some_and(|seen| seen != hash) {
            let shown = path.to_string_lossy();
            let Some(current) = current_text(&before, &edits) else {
                return Err(io_error(&shown, stale()));
            };
            // As after a `read` of these lines, a retry starts from them.
            seen.saw_whole(&path, &before);
            return Err(ToolExecutionError::other(format!(
                "{shown}: the file changed since it was last seen; nothing was written. The \
                 lines the edits concern now read as below: check that the edits still fit, \
                 then send them again, corrected to this text.\n{current}"
            )));
        }
        Ok((before, hash))
    })
    .await
}

/// Runs `engine` without the edits that change nothing, naming them after.
pub(crate) async fn run_engine(
    engine: &rig_tools::Edit,
    context: &mut ToolContext,
    mut args: EditArgs,
) -> Result<String, ToolExecutionError> {
    let whole = args.clone();
    let skipped = drop_unchanging(&mut args.edits);
    let mut output = match engine.call(context, args).await {
        // The whole batch, which cannot apply either, names every edit
        // that needs fixing by its place in the call.
        Err(error) if !skipped.is_empty() && error.kind() == ToolErrorKind::InvalidArgs => {
            return engine.call(context, whole).await;
        }
        result => result?,
    };
    if !skipped.is_empty() {
        output.push_str(&format!(
            "\nSkipped {}: `old_text` and `new_text` are the same. If a change was meant there, \
             send it with the right `new_text`.",
            skipped.join(", ")
        ));
    }
    Ok(output)
}

/// Takes out of `edits` those that replace a text with itself, naming them,
/// unless there is no other: then the call as a whole is a mistake.
fn drop_unchanging(edits: &mut Vec<Replacement>) -> Vec<String> {
    let lf = |text: &str| text.replace("\r\n", "\n");
    let same =
        |edit: &Replacement| !edit.old_text.is_empty() && lf(&edit.old_text) == lf(&edit.new_text);
    if edits.iter().all(same) {
        return Vec::new();
    }
    let skipped = edits
        .iter()
        .enumerate()
        .filter(|(_, edit)| same(edit))
        .map(|(index, _)| format!("edits[{index}]"))
        .collect();
    edits.retain(|edit| !same(edit));
    skipped
}

fn touches(workspace: &dyn Workspace, base: Option<&Path>, path: &str) -> Touches {
    Touches::Writes(Scope::Paths(vec![workspace.resolve(base, path)]))
}

pub(crate) fn write_annotations() -> ToolAnnotations {
    ToolAnnotations::default()
        .with_destructive(true)
        .with_idempotent(false)
        .with_open_world(false)
}

/// Lines shown on either side of the text an edit replaces.
const AROUND: usize = 5;

/// Most bytes of the current text a refused edit shows.
const SHOWN_BYTES: usize = 12_000;

/// The lines of `text` that `edits` concern, numbered as ranges. `None` when
/// they cannot all be shown: the text to replace is gone or in several
/// places, or it is too much. The agent then has to read the file itself.
fn current_text(text: &str, edits: &[Replacement]) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut ranges = Vec::new();
    for edit in edits {
        let old = edit.old_text.as_str();
        let at = text.find(old).filter(|_| !old.is_empty())?;
        if text[at + old.len()..].contains(old) {
            return None;
        }
        let first = text[..at].matches('\n').count();
        let last = first + old.trim_end_matches('\n').matches('\n').count();
        ranges.push((
            first.saturating_sub(AROUND),
            (last + AROUND + 1).min(lines.len()),
        ));
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in ranges {
        match merged.last_mut() {
            Some((_, last)) if start <= *last => *last = end.max(*last),
            _ => merged.push((start, end)),
        }
    }
    let shown = merged
        .into_iter()
        .map(|(start, end)| {
            format!(
                "[lines {}-{end}]\n{}",
                start + 1,
                lines[start..end].join("\n")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    (!shown.is_empty() && shown.len() <= SHOWN_BYTES).then_some(shown)
}

pub(crate) fn stale() -> io::Error {
    io::Error::other(
        "the file changed since it was last seen; nothing was written. Use `read` with \
         `offset` and `limit` for the relevant lines, then retry with the current text. \
         Do not retry before rereading or switch to a whole-file write to bypass this check.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_edit_that_changes_nothing_does_not_hold_up_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "one\ntwo\n").unwrap();
        let tool = Edit {
            workspace: Arc::new(Fenced::new(Vec::new())),
            base: None,
            confine: false,
            seen: Seen::default(),
        };
        let call = async |edits: Vec<Replacement>| {
            let args = EditArgs::new(path.to_string_lossy(), edits);
            tool.call(&mut ToolContext::new(), args).await
        };
        let same = || Replacement::new("one", "one");
        let failed = call(vec![same(), Replacement::new("gone", "x")])
            .await
            .unwrap_err();
        assert!(failed.message().contains("edits[1]"), "{failed}");
        assert!(call(vec![same()]).await.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\n");
        let done = call(vec![same(), Replacement::new("two", "2")])
            .await
            .unwrap();
        assert!(done.contains("Skipped edits[0]"), "{done}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\n2\n");
    }

    #[test]
    fn a_refused_edit_shows_only_the_lines_it_concerns_or_nothing() {
        let text: String = (1..=100).map(|n| format!("line {n};\n")).collect();
        let edit = |old: &str| Replacement::new(old, "x");
        assert_eq!(
            current_text(&text, &[edit("line 50;\nline 51;\n")]).unwrap(),
            format!(
                "[lines 45-56]\n{}",
                (45..=56)
                    .map(|n| format!("line {n};"))
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        );
        let two = current_text(&text, &[edit("line 90;"), edit("line 1;")]).unwrap();
        assert!(two.starts_with("[lines 1-6]") && two.contains("[lines 85-95]"));
        assert!(current_text(&text, &[edit("line 50;"), edit("gone")]).is_none());
        assert!(
            current_text(&text, &[edit("line 5")]).is_none(),
            "ambiguous"
        );
        assert!(current_text(&"x".repeat(20_000), &[edit(&"x".repeat(20_000))]).is_none());
    }
}
