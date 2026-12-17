//! Snapshots of media already supplied by the user or returned by an admitted
//! tool call. Handles are scoped; resolving one never reads a file or URL.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use rig_agent::agent::{
    AgentHook, DispatchAction, DispatchEvent, HookContext, OutcomeAction, OutcomeEvent,
};
use rig_core::completion::ToolAnnotations;
use rig_core::effect::EffectKind;
use rig_core::message::{DocumentSourceKind, Image, Message, Text, ToolResultContent, UserContent};
use rig_core::tool::{Tool, ToolContext, ToolExecutionError, ToolOutput, args_schema};
use schemars::JsonSchema;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::agent::Model;
use crate::compaction::{IMAGE_BYTES, KEEP_IMAGES, evict_images, replace_images};

const MAX_STORED: usize = 24 * 1024 * 1024;
const MAX_ENTRIES: usize = 64;
const MAX_SELECTED: usize = 8;
pub const COMPARE: &str = "compare_images";
pub const IMAGE_ARTIFACT_LIMIT: usize = IMAGE_BYTES;

#[derive(Clone, Default)]
pub struct Artifacts(Arc<Mutex<VecDeque<Entry>>>);

#[derive(Clone)]
pub struct Entry {
    id: String,
    label: String,
    digest: [u8; 32],
    media: Media,
    bytes: usize,
}

#[derive(Clone)]
enum Media {
    Image(Arc<Image>),
    Pdf(Arc<[u8]>),
}

impl Entry {
    pub fn label(&self) -> String {
        let kind = match self.media {
            Media::Image(_) => "Image",
            Media::Pdf(_) => "PDF",
        };
        format!(
            "{kind} artifact {} ({})",
            self.id,
            serde_json::json!(self.label)
        )
    }

    #[cfg(test)]
    pub fn id(&self) -> &str {
        &self.id
    }

    fn image(&self) -> Option<&Image> {
        match &self.media {
            Media::Image(image) => Some(image),
            Media::Pdf(_) => None,
        }
    }

    pub fn pdf_bytes(&self) -> Option<&[u8]> {
        match &self.media {
            Media::Pdf(bytes) => Some(bytes),
            Media::Image(_) => None,
        }
    }
}

impl Artifacts {
    pub fn clear(&self) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    pub fn image(&self, image: &Image, label: &str) -> Option<Entry> {
        // Never reinterpret a URL, provider file ID, or raw provider item as
        // a portable byte snapshot.
        let DocumentSourceKind::Base64(data) = &image.data else {
            return None;
        };
        let media_type = image.media_type.as_ref()?;
        if data.is_empty() || data.len() > IMAGE_BYTES {
            return None;
        }
        let digest = Sha256::new()
            .chain_update(b"image:")
            .chain_update(media_type.extension())
            .chain_update(data)
            .finalize()
            .into();
        self.insert(digest, label, data.len(), || {
            Media::Image(Arc::new(Image {
                native: None,
                ..image.clone()
            }))
        })
    }

    pub fn pdf(&self, encoded: &str, label: &str) -> Result<Entry, ToolExecutionError> {
        let bytes = crate::pdf_media::decode(encoded)?;
        let digest = Sha256::new()
            .chain_update(b"pdf:")
            .chain_update(&bytes)
            .finalize()
            .into();
        self.insert(digest, label, bytes.len(), || Media::Pdf(bytes.into()))
            .ok_or_else(|| ToolExecutionError::other("Could not assign a PDF artifact handle."))
    }

    pub fn pdf_entry(&self, id: &str) -> Result<Entry, ToolExecutionError> {
        let mut selected = self.select(&[id.to_owned()])?;
        selected
            .pop()
            .filter(|entry| entry.pdf_bytes().is_some())
            .ok_or_else(|| ToolExecutionError::invalid_args("Select the handle of a PDF artifact."))
    }

    /// A worker gets a new store with only the parent's selected entries.
    pub fn scoped(selected: &[Entry]) -> Self {
        Self(Arc::new(Mutex::new(selected.iter().cloned().collect())))
    }

    fn insert(
        &self,
        digest: [u8; 32],
        label: &str,
        bytes: usize,
        media: impl FnOnce() -> Media,
    ) -> Option<Entry> {
        let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = entries.iter().position(|entry| entry.digest == digest) {
            let mut entry = entries.remove(at)?;
            entry.label = short_label(label);
            entries.push_back(entry.clone());
            return Some(entry);
        }
        let entry = Entry {
            id: format!(
                "media-{:016x}{:016x}",
                getrandom::u64().ok()?,
                getrandom::u64().ok()?
            ),
            label: short_label(label),
            digest,
            media: media(),
            bytes,
        };
        let mut used: usize = entries.iter().map(|entry| entry.bytes).sum();
        while entries.len() >= MAX_ENTRIES || used + entry.bytes > MAX_STORED {
            used -= entries.pop_front()?.bytes;
        }
        entries.push_back(entry.clone());
        Some(entry)
    }

    pub fn select(&self, ids: &[String]) -> Result<Vec<Entry>, ToolExecutionError> {
        if ids.len() > MAX_SELECTED {
            return Err(ToolExecutionError::invalid_args(
                "Select at most eight media handles.",
            ));
        }
        let entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut seen = HashSet::new();
        let mut selected = Vec::new();
        let mut bytes = 0;
        for id in ids.iter().filter(|id| seen.insert(*id)) {
            let entry = entries.iter().find(|entry| &entry.id == id).ok_or_else(||
                ToolExecutionError::not_found("A media handle is unknown or expired in this context; reattach or read the original again."))?;
            if entry.image().is_some() {
                bytes += entry.bytes;
            }
            if bytes > IMAGE_BYTES {
                return Err(ToolExecutionError::invalid_args(
                    "The selected images exceed the inline image budget; select fewer.",
                ));
            }
            selected.push(entry.clone());
        }
        Ok(selected)
    }
}

fn short_label(label: &str) -> String {
    label[..label.floor_char_boundary(180)].to_owned()
}

pub fn prompt(text: &str, selected: &[Entry]) -> Message {
    let mut content = vec![UserContent::text(text)];
    for entry in selected {
        if let Some(image) = entry.image() {
            content.push(UserContent::text(entry.label()));
            content.push(UserContent::Image(image.clone()));
        } else {
            content.push(UserContent::text(format!(
                "{} — use `inspect_pdf` with this handle.",
                entry.label()
            )));
        }
    }
    Message::User { content }
}

pub struct Compare(pub Artifacts, pub bool);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompareArgs {
    /// Image artifact handles, in the order to present them (2–8).
    #[schemars(length(min = 2, max = 8))]
    handles: Vec<String>,
}

impl Tool for Compare {
    const NAME: &'static str = COMPARE;
    type Args = CompareArgs;
    type Output = ToolOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Present selected image artifacts side by side in one result, in the specified order. Use the handles from image attachments or prior tool results, not paths. Use a vision-capable model.".into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<CompareArgs>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_read_only(true)
            .with_open_world(false)
    }

    async fn call(
        &self,
        _: &mut ToolContext,
        args: CompareArgs,
    ) -> Result<ToolOutput, ToolExecutionError> {
        if !self.1 {
            return Err(ToolExecutionError::invalid_args(
                "This model does not accept images. Select a vision-capable model.",
            ));
        }
        let selected = self.0.select(&args.handles)?;
        if selected.len() < 2 {
            return Err(ToolExecutionError::invalid_args(
                "Select at least two distinct image handles.",
            ));
        }
        let mut content = Vec::new();
        for entry in selected {
            let image = entry.image().ok_or_else(|| {
                ToolExecutionError::invalid_args(
                    "Select only image handles; use `inspect_pdf` for PDF handles.",
                )
            })?;
            content.push(ToolResultContent::text(entry.label()));
            content.push(ToolResultContent::Image(image.clone()));
        }
        ToolOutput::content(content)
    }
}

impl AgentHook for Artifacts {
    async fn on_outcome(&self, _: &HookContext, event: OutcomeEvent<'_>) -> OutcomeAction {
        let (Some(tool), Some(result)) = (event.tool_name(), event.tool_result()) else {
            return OutcomeAction::proceed();
        };
        if [Compare::NAME, crate::pdf_media::TOOL].contains(&tool) {
            return OutcomeAction::proceed();
        }
        let blocks = result.output().as_content();
        if !blocks
            .iter()
            .any(|block| matches!(block, ToolResultContent::Image(_)))
        {
            return OutcomeAction::proceed();
        }
        let args = (tool == "read")
            .then(|| serde_json::from_str::<serde_json::Value>(event.tool_args()?).ok())
            .flatten();
        let label = args
            .as_ref()
            .and_then(|args| args.get("path")?.as_str())
            .unwrap_or(tool);
        let mut labeled = Vec::new();
        for block in blocks {
            if let ToolResultContent::Image(image) = block
                && let Some(entry) = self.image(image, label)
            {
                labeled.push(ToolResultContent::text(entry.label()));
            }
            labeled.push(block.clone());
        }
        if labeled.len() != blocks.len()
            && let Ok(output) = ToolOutput::content(labeled)
        {
            return OutcomeAction::rewrite_tool_output(&event, output);
        }
        OutcomeAction::proceed()
    }
}

pub fn vision(model: &Model) -> bool {
    // Unknown/custom models keep their existing behavior rather than having
    // potentially supported images silently removed.
    rig_core::catalog::Catalog::builtin()
        .resolve(model.reference())
        .map_or(true, |resolved| resolved.spec.input.image)
}

pub fn shape(history: &mut Vec<Arc<Message>>, vision: bool, ollama: bool) {
    let images = if vision {
        evict_images(history, KEEP_IMAGES, IMAGE_BYTES)
    } else {
        replace_images(history, |_| {
            Some(Text::from(
                "[Image not presented: this model does not accept images.]",
            ))
        })
    };
    if let Some(images) = images {
        *history = images;
    }
    if vision && ollama {
        // Ollama rejects images within tool results, but accepts them on
        // subsequent user turns. Keep the tool results and their call IDs.
        let mut shaped = Vec::new();
        for original in history.iter() {
            let mut media = Vec::new();
            let mut message = original.clone();
            if let Message::User { content } = original.as_ref()
                && content.iter().any(|part| matches!(part, UserContent::ToolResult(r) if r.content.iter().any(|block| matches!(block, ToolResultContent::Image(_)))))
                && let Message::User { content } = Arc::make_mut(&mut message)
            {
                for part in content {
                    if let UserContent::ToolResult(result) = part {
                        for block in &mut result.content {
                            if let ToolResultContent::Image(image) = block {
                                media.push(UserContent::Image(std::mem::take(image)));
                                *block = ToolResultContent::text("[Image follows in a separate message.]");
                            } else if let ToolResultContent::Text(text) = block
                                && text.text.starts_with("Image artifact media-")
                            {
                                media.push(UserContent::Text(text.clone()));
                            }
                        }
                    }
                }
            }
            shaped.push(message);
            if !media.is_empty() {
                media.insert(
                    0,
                    UserContent::text("Images from the preceding tool results:"),
                );
                shaped.push(Arc::new(Message::User { content: media }));
            }
        }
        *history = shaped;
    }
}

pub fn ollama(model: &Model) -> bool {
    model.reference().starts_with("ollama/")
}

pub struct Present(pub bool, pub bool);

impl AgentHook for Present {
    async fn on_dispatch(&self, _: &HookContext, event: DispatchEvent<'_>) -> DispatchAction {
        let EffectKind::Completion { request, stream } = event.kind else {
            return DispatchAction::proceed();
        };
        let mut request = (**request).clone();
        shape(&mut request.chat_history, self.0, self.1);
        DispatchAction::patch(EffectKind::Completion {
            request: Arc::new(request),
            stream: *stream,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rig_core::message::ImageMediaType;

    fn image(data: &str) -> Image {
        Image {
            media_type: Some(ImageMediaType::PNG),
            data: DocumentSourceKind::base64(data),
            ..Image::default()
        }
    }

    #[tokio::test]
    async fn compare_selects_only_scoped_distinct_images_in_order() {
        let store = Artifacts::default();
        let a = store.image(&image("YQ=="), "a.png").unwrap();
        let b = store.image(&image("Yg=="), "b.png").unwrap();
        assert_eq!(
            a.id,
            store.image(a.image().unwrap(), "alias.png").unwrap().id
        );
        assert!(
            Artifacts::default()
                .select(std::slice::from_ref(&a.id))
                .is_err()
        );
        let output = Compare(store.clone(), true)
            .call(
                &mut ToolContext::new(),
                CompareArgs {
                    handles: vec![b.id.clone(), a.id.clone(), b.id.clone()],
                },
            )
            .await
            .unwrap();
        assert_eq!(
            output.as_content()[1],
            ToolResultContent::Image(b.image().unwrap().clone())
        );
        assert_eq!(
            output.as_content()[3],
            ToolResultContent::Image(a.image().unwrap().clone())
        );
        store.clear();
        assert!(store.select(&[a.id]).is_err());
    }

    #[test]
    fn text_model_keeps_labels_but_not_images_without_mutating_history() {
        let entry = Artifacts::default().image(&image("YQ=="), "a.png").unwrap();
        let original = Arc::new(prompt("Inspect only this", &[entry]));
        let mut history = vec![original.clone()];
        shape(&mut history, false, false);
        let Message::User { content } = &*history[0] else {
            panic!()
        };
        assert!(matches!(&content[1], UserContent::Text(t) if t.text.contains("a.png")));
        assert!(
            matches!(&content[2], UserContent::Text(t) if t.text.contains("does not accept images"))
        );
        assert!(
            matches!(&*original, Message::User { content } if matches!(&content[2], UserContent::Image(_)))
        );
    }
}
