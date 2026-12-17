//! Bounded reads of several text files in one model call, through the same
//! workspace and read policy as the single-file tool.

use futures::future::join_all;
use rig_core::completion::ToolAnnotations;
use rig_core::message::ToolResultContent;
use rig_core::tool::{Tool, ToolContext, ToolExecutionError, ToolOutput, args_schema};
use rig_tools::{Read, ReadArgs};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

const MAX_FILES: usize = 8;
const MAX_LINES: usize = 200;
const MAX_BYTES_PER_FILE: usize = 4096;

pub struct ReadMany(pub Read);

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Independent text reads: path, optional one-based offset and line limit.
    #[schemars(length(min = 1, max = 8))]
    files: Vec<ReadArgs>,
}

impl Tool for ReadMany {
    const NAME: &'static str = "read_many";
    type Args = Args;
    type Output = ToolOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Read excerpts from up to eight independent text files at once, with a path and optional line range for each. Returns labeled results and per-file errors. Use `read` for images, long lines, or a full file.".into()
    }

    fn parameters(&self) -> Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        self.0.annotations()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: Args,
    ) -> Result<ToolOutput, ToolExecutionError> {
        if !(1..=MAX_FILES).contains(&args.files.len()) {
            return Err(ToolExecutionError::invalid_args(format!(
                "Read between 1 and {MAX_FILES} files at a time."
            )));
        }
        let reads = args.files.into_iter().map(|mut file| async move {
            let path = file.path.clone();
            file.limit = Some(file.limit.unwrap_or(MAX_LINES).clamp(1, MAX_LINES));
            let mut context = ToolContext::new();
            let result = match self.0.call(&mut context, file).await {
                Ok(output)
                    if output
                        .as_content()
                        .iter()
                        .any(|block| matches!(block, ToolResultContent::Image(_))) =>
                {
                    "This is an image. Use `read` to inspect it.".into()
                }
                Ok(output) => bounded(output.as_text().unwrap_or_default()),
                Err(error) => format!(
                    "Read failed ({}): {}",
                    error.kind().as_str(),
                    error.message()
                ),
            };
            ToolResultContent::text(format!("{}:\n{result}", serde_json::json!(path)))
        });
        ToolOutput::content(join_all(reads).await)
    }
}

fn bounded(text: &str) -> String {
    if text.len() <= MAX_BYTES_PER_FILE {
        return text.to_owned();
    }
    let prefix = &text[..text.floor_char_boundary(MAX_BYTES_PER_FILE)];
    format!(
        "{}\n[Excerpt limited by read_many; call read for a larger range.]",
        prefix.trim_end()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_failed_file_does_not_hide_other_excerpts() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.txt"), "first\nsecond\nthird\n").unwrap();
        let reader = ReadMany(Read {
            base: Some(dir.path().to_owned()),
            ..Read::default()
        });
        let args = Args {
            files: vec![
                ReadArgs::new("missing.txt"),
                ReadArgs::new("notes.txt").lines(2, 1),
            ],
        };
        let result = reader.call(&mut ToolContext::new(), args).await.unwrap();
        let blocks = result.as_content();
        assert_eq!(blocks.len(), 2);
        assert!(blocks[0].as_text().unwrap().contains("not_found"));
        assert!(blocks[1].as_text().unwrap().contains("second"));
        assert!(!blocks[1].as_text().unwrap().contains("first"));
    }
}
