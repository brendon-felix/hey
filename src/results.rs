//! Present structured tool outcomes without changing their Rig disposition.
//! Oversized gateway/web text is spilled once and paged without rerunning the tool.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rig_agent::agent::{AgentHook, HookContext, OutcomeAction, OutcomeEvent};
use rig_core::completion::ToolAnnotations;
use rig_core::message::ToolResultContent;
use rig_core::tool::{Tool, ToolContext, ToolExecutionError, ToolOutput, ToolResult, args_schema};
use rig_tools::Spill;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{mcp, web};

pub const CONTINUE: &str = "continue_output";
const MAX_OPEN_OUTPUTS: usize = 32;

#[derive(Clone)]
pub struct ResultLimit {
    bytes: usize,
    spill: Option<Spill>,
    outputs: Arc<Mutex<VecDeque<StoredOutput>>>,
}

struct StoredOutput {
    id: String,
    // Keep the opened file, not a path supplied by a caller (or a path that
    // could have been replaced since the original call).
    file: File,
    len: usize,
}

#[derive(Clone)]
pub struct ContinueOutput(ResultLimit);

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Opaque ID from the previous result's continuation field.
    id: String,
    /// Zero-based UTF-8 byte offset from the same continuation field.
    offset: usize,
}

impl Tool for ContinueOutput {
    const NAME: &'static str = CONTINUE;
    type Args = Args;
    type Output = ToolOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Get the next page of an oversized tool result in this run without rerunning the original tool. Pass the previous result's `continuation` object unchanged. Stop when there is no continuation.".into()
    }

    fn parameters(&self) -> Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_read_only(true)
            .with_open_world(false)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: Args,
    ) -> Result<ToolOutput, ToolExecutionError> {
        self.0.page(&args).map(ToolOutput::json)
    }
}

impl AgentHook for ResultLimit {
    async fn on_outcome(&self, _ctx: &HookContext, event: OutcomeEvent<'_>) -> OutcomeAction {
        let (Some(tool), Some(result)) = (event.tool_name(), event.tool_result()) else {
            return OutcomeAction::proceed();
        };
        match self.present(tool, result) {
            Some(output) => OutcomeAction::rewrite_tool_output(&event, output),
            None => OutcomeAction::proceed(),
        }
    }
}

impl ResultLimit {
    pub fn new(bytes: usize, spill: Option<Spill>) -> Self {
        Self {
            bytes,
            spill,
            outputs: Arc::default(),
        }
    }

    pub fn reader(&self) -> ContinueOutput {
        ContinueOutput(self.clone())
    }

    fn outputs(&self) -> MutexGuard<'_, VecDeque<StoredOutput>> {
        self.outputs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Successful results that fit retain their existing content shape. For
    /// failures, surface Rig's typed classification rather than parsing prose.
    fn present(&self, tool: &str, result: &ToolResult) -> Option<ToolOutput> {
        let blocks = result.output().as_content();
        if limits_text(tool) && size(blocks) > self.bytes {
            let whole = text(blocks);
            let end = whole.floor_char_boundary(self.bytes);
            let mut outcome = outcome(result);
            outcome["truncated"] = json!(true);
            outcome["offset"] = json!(0);
            outcome["text"] = json!(&whole[..end]);
            outcome["total_bytes"] = json!(whole.len());
            match self.keep(&whole) {
                Ok((id, path)) => {
                    outcome["continuation"] = cursor(&id, end);
                    outcome["spill_path"] = json!(path.to_string_lossy());
                }
                Err(error) => {
                    tracing::warn!(%error, "could not spill tool output");
                    outcome["continuation_error"] = json!("output_unavailable");
                }
            }
            let images = blocks
                .iter()
                .filter(|block| matches!(block, ToolResultContent::Image(_)));
            return prepend(outcome, images);
        }
        if result.is_success() {
            return None;
        }
        prepend(outcome(result), blocks.iter())
    }

    fn keep(&self, whole: &str) -> io::Result<(String, PathBuf)> {
        let dir = &self
            .spill
            .as_ref()
            .ok_or_else(|| io::Error::other("no cache directory"))?
            .0;
        std::fs::create_dir_all(dir)?;
        let mut temp = tempfile::Builder::new()
            .prefix("output-")
            .suffix(".txt")
            .rand_bytes(16)
            .tempfile_in(dir)?;
        temp.write_all(whole.as_bytes())?;
        let (file, path) = temp.keep()?;
        // tempfile generates this basename independently of any tool output.
        let id = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let mut outputs = self.outputs();
        if outputs.len() == MAX_OPEN_OUTPUTS {
            outputs.pop_front();
        }
        outputs.push_back(StoredOutput {
            id: id.clone(),
            file,
            len: whole.len(),
        });
        Ok((id, path))
    }

    fn page(&self, args: &Args) -> Result<Value, ToolExecutionError> {
        let mut outputs = self.outputs();
        let item = outputs.iter_mut().find(|item| item.id == args.id).ok_or_else(|| {
            ToolExecutionError::not_found("This output continuation is not available in this run. If you have its spill_path, use read or search there.")
                .with_code("continuation_expired")
        })?;
        let offset = args.offset;
        if offset >= item.len {
            return Err(invalid_offset());
        }
        // Even when the configured budget is tiny, fit one UTF-8 scalar so
        // the cursor always advances. Only read one page from the spill file.
        let mut bytes = vec![0; self.bytes.max(4).min(item.len - offset)];
        item.file
            .seek(SeekFrom::Start(offset as u64))
            .and_then(|_| item.file.read_exact(&mut bytes))
            .map_err(|error| {
                tracing::warn!(%error, "could not read tool output continuation");
                ToolExecutionError::other("The saved tool output could not be read.")
                    .with_code("output_unavailable")
            })?;
        let page = match std::str::from_utf8(&bytes) {
            Ok(text) => text,
            Err(error) if error.error_len().is_none() && error.valid_up_to() > 0 => {
                std::str::from_utf8(&bytes[..error.valid_up_to()]).map_err(|_| invalid_offset())?
            }
            Err(_) => return Err(invalid_offset()),
        };
        let end = offset + page.len();
        let mut outcome = json!({
            "status": "success",
            "code": if end < item.len { "output_truncated" } else { "output_complete" },
            "offset": offset,
            "text": page,
            "total_bytes": item.len,
        });
        if end < item.len {
            outcome["continuation"] = cursor(&args.id, end);
        }
        Ok(outcome)
    }
}

fn invalid_offset() -> ToolExecutionError {
    ToolExecutionError::invalid_args("Use the byte offset returned in the continuation object.")
        .with_code("invalid_continuation_offset")
}

fn cursor(id: &str, offset: usize) -> Value {
    json!({ "id": id, "offset": offset })
}

fn outcome(result: &ToolResult) -> Value {
    let status = result.status_name();
    match result.error().or_else(|| result.refusal()) {
        Some(error) => json!({
            "status": status,
            "code": error.code().unwrap_or_else(|| error.kind().as_str()),
            "kind": error.kind().as_str(),
            "retryable": error.retryable(),
        }),
        None if result.is_skipped() => json!({ "status": status, "code": "skipped" }),
        None => json!({ "status": status, "code": "output_truncated" }),
    }
}

fn prepend<'a>(
    metadata: Value,
    blocks: impl Iterator<Item = &'a ToolResultContent>,
) -> Option<ToolOutput> {
    let content = std::iter::once(ToolResultContent::Json { value: metadata })
        .chain(blocks.cloned())
        .collect();
    ToolOutput::content(content).ok()
}

fn limits_text(tool: &str) -> bool {
    use mcp::deferred::{CALL, READ_RESOURCE, RESOURCES};
    tool.starts_with(mcp::PREFIX)
        || web::TOOLS.contains(&tool)
        || [CALL, RESOURCES, READ_RESOURCE].contains(&tool)
}

/// Bytes of tool text before provider serialization; images have their own budget.
fn size(blocks: &[ToolResultContent]) -> usize {
    blocks
        .iter()
        .filter_map(|block| match block {
            ToolResultContent::Text(text) => Some(text.text.len()),
            ToolResultContent::Json { value } => Some(value.to_string().len()),
            ToolResultContent::Image(_) => None,
        })
        .enumerate()
        .map(|(index, len)| len + usize::from(index > 0))
        .sum()
}

fn text(blocks: &[ToolResultContent]) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            ToolResultContent::Text(text) => Some(text.text.clone()),
            ToolResultContent::Json { value } => {
                Some(serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string()))
            }
            ToolResultContent::Image(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata(output: &ToolOutput) -> &Value {
        output.as_content()[0].as_json().unwrap()
    }

    #[test]
    fn structured_failures_preserve_feedback_and_do_not_leak_diagnostics() {
        let limit = ResultLimit::new(40, None);
        let error = ToolExecutionError::timeout("private diagnostic")
            .with_code("upstream_timeout")
            .with_retryable(true)
            .with_model_feedback("Try later.");
        let failed = ToolResult::failed(error);
        let output = limit.present("ordinary_tool", &failed).unwrap();
        assert_eq!(
            metadata(&output),
            &json!({"status":"error", "code":"upstream_timeout", "kind":"timeout", "retryable":true})
        );
        assert_eq!(output.as_content()[1].as_text(), Some("Try later."));
        let failed = failed.with_output(output);
        assert!(failed.is_error());
        assert_eq!(failed.error().unwrap().message(), "private diagnostic");

        let refused = ToolResult::failed(ToolExecutionError::refused("Denied"));
        let output = limit.present("ordinary_tool", &refused).unwrap();
        assert_eq!(metadata(&output)["status"], "denied");
        assert_eq!(metadata(&output)["code"], "permission_denied");
        assert!(refused.with_output(output).is_refused());

        let skipped = ToolResult::skipped("Skipped by tool policy");
        let output = limit.present("ordinary_tool", &skipped).unwrap();
        assert_eq!(
            metadata(&output),
            &json!({"status":"skipped", "code":"skipped"})
        );
        assert_eq!(
            output.as_content()[1].as_text(),
            Some("Skipped by tool policy")
        );
        assert!(skipped.with_output(output).is_skipped());
    }

    #[test]
    fn activated_mcp_aliases_keep_output_continuations() {
        let dir = tempfile::tempdir().unwrap();
        let limits = ResultLimit::new(4, Some(Spill(dir.path().into())));
        let alias = crate::mcp::model_name("fixture", "large_result_98bdb71b");
        let output = limits
            .present(&alias, &ToolResult::success(ToolOutput::text("123456")))
            .unwrap();
        let page = metadata(&output);
        assert_eq!(page["code"], "output_truncated");
        assert_eq!(page["continuation"]["offset"], 4);
    }

    #[test]
    fn pages_reconstruct_large_utf8_output_including_long_lines() {
        let dir = tempfile::tempdir().unwrap();
        let limit = ResultLimit::new(5, Some(Spill(dir.path().into())));
        let whole = "1234🙂été\nsecond long line";
        let output = limit
            .present(
                mcp::deferred::CALL,
                &ToolResult::success(ToolOutput::text(whole)),
            )
            .unwrap();
        let first = metadata(&output);
        assert_eq!(first["text"], "1234");
        assert_eq!(first["code"], "output_truncated");
        let spill = PathBuf::from(first["spill_path"].as_str().unwrap());
        assert_eq!(std::fs::read_to_string(spill).unwrap(), whole);
        let mut reassembled = String::new();
        let mut page = first.clone();
        loop {
            let excerpt = page["text"].as_str().unwrap();
            assert!(excerpt.len() <= 5 && !excerpt.is_empty());
            reassembled.push_str(excerpt);
            let Some(next) = page.get("continuation") else {
                break;
            };
            let args: Args = serde_json::from_value(next.clone()).unwrap();
            assert_eq!(args.offset, reassembled.len());
            page = limit.page(&args).unwrap();
        }
        assert_eq!(page["code"], "output_complete");
        assert_eq!(reassembled, whole);

        let id = first["continuation"]["id"].as_str().unwrap().to_owned();
        for offset in [5, whole.len(), usize::MAX] {
            assert_eq!(
                limit
                    .page(&Args {
                        id: id.clone(),
                        offset
                    })
                    .unwrap_err()
                    .code(),
                Some("invalid_continuation_offset")
            );
        }
        let another_run = ResultLimit::new(5, Some(Spill(dir.path().into())));
        assert_eq!(
            another_run
                .page(&Args { id, offset: 4 })
                .unwrap_err()
                .code(),
            Some("continuation_expired")
        );
    }

    #[test]
    fn large_mixed_output_keeps_images_inline_and_spills_only_text() {
        use rig_core::message::{DocumentSourceKind, Image};

        let dir = tempfile::tempdir().unwrap();
        let limit = ResultLimit::new(4, Some(Spill(dir.path().into())));
        let image = ToolResultContent::Image(Image {
            data: DocumentSourceKind::Base64("aW1hZ2U=".into()),
            ..Image::default()
        });
        let output = ToolOutput::content(vec![
            ToolResultContent::text("hi"),
            image.clone(),
            ToolResultContent::Json { value: json!(42) },
        ])
        .unwrap();
        let limited = limit
            .present(mcp::deferred::CALL, &ToolResult::success(output))
            .unwrap();
        assert_eq!(limited.as_content()[1..], [image]);
        let first = metadata(&limited);
        assert_eq!(first["text"], "hi\n4");
        let args = serde_json::from_value(first["continuation"].clone()).unwrap();
        assert_eq!(limit.page(&args).unwrap()["text"], "2");
    }

    #[test]
    fn handles_are_bounded_and_no_cache_means_no_continuation() {
        let dir = tempfile::tempdir().unwrap();
        let limit = ResultLimit::new(0, Some(Spill(dir.path().into())));
        let earliest = limit.keep("🙂end").unwrap();
        let first = limit
            .page(&Args {
                id: earliest.0.clone(),
                offset: 0,
            })
            .unwrap();
        assert_eq!(first["text"], "🙂");
        assert_eq!(first["continuation"]["offset"], 4);
        for _ in 0..MAX_OPEN_OUTPUTS {
            limit.keep("Another output.").unwrap();
        }
        assert_eq!(limit.outputs().len(), MAX_OPEN_OUTPUTS);
        assert_eq!(
            limit
                .page(&Args {
                    id: earliest.0,
                    offset: 0
                })
                .unwrap_err()
                .code(),
            Some("continuation_expired")
        );
        assert!(earliest.1.is_file(), "normal read/search fallback remains");

        let result = ToolResult::success(ToolOutput::text("large"));
        let no_cache = ResultLimit::new(3, None);
        let presented = no_cache.present(mcp::deferred::CALL, &result).unwrap();
        assert_eq!(metadata(&presented)["text"], "lar");
        assert_eq!(
            metadata(&presented)["continuation_error"],
            "output_unavailable"
        );
        assert!(metadata(&presented).get("continuation").is_none());
        assert!(no_cache.present("read", &result).is_none());
        assert!(
            ResultLimit::new(5, None)
                .present(mcp::deferred::CALL, &result)
                .is_none()
        );
    }

    #[tokio::test]
    async fn agent_advertises_continuations_and_preserves_error_flags() {
        use rig_agent::agent::{AgentBuilder, DispatchAction, DispatchEvent};
        use rig_core::message::{Message, ToolName, UserContent};
        use rig_core::test_utils::{MockCompletionModel, MockTurn};
        use rig_core::tool::DynamicTool;

        // The scripted model cannot copy the random cursor into its next
        // call. This fixture does so from the exact result the model sees.
        #[derive(Default)]
        struct CopyCursor(Mutex<Option<Value>>);
        impl AgentHook for CopyCursor {
            async fn on_outcome(
                &self,
                _ctx: &HookContext,
                event: OutcomeEvent<'_>,
            ) -> OutcomeAction {
                if event.tool_name() == Some(mcp::deferred::CALL) {
                    let result = event.tool_result().unwrap();
                    *self.0.lock().unwrap() =
                        metadata(result.output()).get("continuation").cloned();
                }
                OutcomeAction::proceed()
            }

            async fn on_dispatch(
                &self,
                _ctx: &HookContext,
                event: DispatchEvent<'_>,
            ) -> DispatchAction {
                match event.tool_name() {
                    Some(CONTINUE) => DispatchAction::rewrite_tool_args(
                        event.kind,
                        self.0.lock().unwrap().take().unwrap(),
                    ),
                    Some("policy_blocked") => DispatchAction::skip("Tool blocked by policy."),
                    _ => DispatchAction::proceed(),
                }
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let limit = ResultLimit::new(5, Some(Spill(dir.path().into())));
        let name = mcp::deferred::CALL;
        let model = MockCompletionModel::from_turns([
            MockTurn::tool_call("1", name, json!({})),
            MockTurn::tool_call("2", CONTINUE, json!({})),
            MockTurn::tool_call("3", "policy_blocked", json!({})),
            MockTurn::text("Done"),
        ]);
        let tool = DynamicTool::new(
            ToolName::new(name).unwrap(),
            "Fixture tool",
            json!({"type":"object"}),
            |_| Box::pin(async { Err(ToolExecutionError::timeout("12345tail")) }),
        );
        let blocked = DynamicTool::new(
            ToolName::new("policy_blocked").unwrap(),
            "Fixture tool blocked at dispatch",
            json!({"type":"object"}),
            |_| panic!("a blocked tool must never execute"),
        );
        AgentBuilder::new(model.clone())
            .dynamic_tools(vec![tool, blocked])
            .tool(limit.reader())
            .add_hook(limit)
            .add_hook(CopyCursor::default())
            .default_max_turns(6)
            .build()
            .prompt("Call the tool and continue output")
            .run()
            .await
            .unwrap();
        let requests = model.requests();
        assert!(
            requests[0]
                .tools
                .iter()
                .any(|tool| tool.name.as_str() == CONTINUE)
        );
        let results = requests[3]
            .chat_history
            .iter()
            .filter_map(|message| match message.as_ref() {
                Message::User { content } => Some(content.iter()),
                _ => None,
            })
            .flatten()
            .filter_map(|part| match part {
                UserContent::ToolResult(result) => Some(result),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(results.len(), 3);
        assert!(results[0].is_error);
        let first = results[0].content[0].as_json().unwrap();
        assert_eq!(first["code"], "timeout");
        assert_eq!(first["text"], "12345");
        assert!(first.get("continuation").is_some());
        assert!(!results[1].is_error);
        let page = results[1].content[0].as_json().unwrap();
        assert_eq!(page["code"], "output_complete");
        assert_eq!(page["text"], "tail");
        assert!(results[2].is_error);
        assert_eq!(results[2].content[0].as_json().unwrap()["code"], "skipped");
    }
}
