//! Inspect uploaded PDF bytes by handle; never interpret a label as a path.

use std::process::Stdio;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use rig_core::completion::ToolAnnotations;
use rig_core::message::{DocumentSourceKind, Image, ImageMediaType, ToolResultContent};
use rig_core::tool::{
    Tool, ToolContext, ToolErrorKind, ToolExecutionError, ToolOutput, args_schema,
};
use schemars::JsonSchema;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::media::{Artifacts, IMAGE_ARTIFACT_LIMIT};

pub const TOOL: &str = "inspect_pdf";
pub const MAX_UPLOAD: usize = 512 * 1024;
const MAX_OCR: usize = 24 * 1024;
const MAX_RENDER: usize = IMAGE_ARTIFACT_LIMIT / 4 * 3;
const TIMEOUT: Duration = Duration::from_secs(12);

pub struct InspectPdf(pub Artifacts, pub bool);

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Text,
    Render,
    Ocr,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// A PDF artifact handle from an inline attachment.
    handle: String,
    /// First page (one-based, default 1).
    page: Option<u32>,
    /// Number of pages for text mode only (1–8, default 4).
    pages: Option<u32>,
    /// Selectable text (default), render one page, or OCR one page.
    mode: Option<Mode>,
}

impl Tool for InspectPdf {
    const NAME: &'static str = TOOL;
    type Args = Args;
    type Output = ToolOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Inspect an uploaded PDF by artifact handle. Extract selectable text with `mode: text`, get an image of one page with `mode: render` (vision model), or transcribe one page with `mode: ocr` (including scanned pages and text-only models). Poppler and, for OCR, Tesseract run on the host. For a path rather than an attachment use `read_pdf`.".into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_read_only(true)
            .with_open_world(false)
    }

    async fn call(
        &self,
        _: &mut ToolContext,
        args: Args,
    ) -> Result<ToolOutput, ToolExecutionError> {
        let entry = self.0.pdf_entry(&args.handle)?;
        let bytes = entry.pdf_bytes().expect("PDF lookup verified the kind");
        let page = args.page.unwrap_or(1);
        let mode = args.mode.unwrap_or(Mode::Text);
        if matches!(mode, Mode::Text) {
            return crate::pdf::text(bytes, page, args.pages.unwrap_or(4))
                .await
                .map(|text| ToolOutput::text(format!("{}\n{text}", entry.label())));
        }
        if args.pages.unwrap_or(1) != 1 || !(1..=i32::MAX as u32).contains(&page) {
            return Err(ToolExecutionError::invalid_args(
                "Render or OCR one page at a time; page numbers start at 1.",
            ));
        }
        if matches!(mode, Mode::Render) && !self.1 {
            return Err(ToolExecutionError::invalid_args(
                "This model does not accept images. Use mode `text` or `ocr` instead.",
            ));
        }
        let png = render(bytes, page).await?;
        if matches!(mode, Mode::Ocr) {
            let text = ocr(&png).await?;
            return Ok(ToolOutput::text(format!(
                "{}\nPage {page} (OCR; verify important text)\n{text}",
                entry.label()
            )));
        }
        let image = Image {
            data: DocumentSourceKind::Base64(STANDARD.encode(png)),
            media_type: Some(ImageMediaType::PNG),
            ..Image::default()
        };
        let from = format!("Page {page} of {}", entry.label());
        let label = self
            .0
            .image(&image, &from)
            .map_or(from, |page| page.label());
        ToolOutput::content(vec![
            ToolResultContent::text(label),
            ToolResultContent::Image(image),
        ])
    }
}

pub fn decode(upload: &str) -> Result<Vec<u8>, ToolExecutionError> {
    if upload.len() > MAX_UPLOAD.div_ceil(3) * 4 {
        return Err(ToolExecutionError::invalid_args(
            "Inline PDFs are limited to 512 KiB; use `read_pdf` for larger local files.",
        ));
    }
    let bytes = STANDARD
        .decode(upload)
        .map_err(|_| ToolExecutionError::invalid_args("The PDF attachment is not valid base64."))?;
    if bytes.len() > MAX_UPLOAD || !crate::pdf::is_pdf(&bytes) {
        return Err(ToolExecutionError::invalid_args(
            "Attach a file with a PDF header, no larger than 512 KiB.",
        ));
    }
    Ok(bytes)
}

async fn render(bytes: &[u8], page: u32) -> Result<Vec<u8>, ToolExecutionError> {
    let page = page.to_string();
    let png = filter(
        "pdftoppm",
        &[
            "-png",
            "-singlefile",
            "-scale-to",
            "1800",
            "-f",
            &page,
            "-l",
            &page,
            "-",
        ],
        bytes,
        MAX_RENDER,
    )
    .await?;
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") || png.len() > MAX_RENDER {
        return Err(ToolExecutionError::invalid_args(
            "The selected page did not produce a bounded PNG. Check the page number or use selectable text if available.",
        ));
    }
    Ok(png)
}

async fn ocr(png: &[u8]) -> Result<String, ToolExecutionError> {
    let text = filter("tesseract", &["stdin", "stdout"], png, MAX_OCR).await?;
    let mut shown = String::from_utf8_lossy(&text[..text.len().min(MAX_OCR)])
        .trim()
        .to_owned();
    if shown.is_empty() {
        shown.push_str("[OCR found no text.]");
    }
    if text.len() > MAX_OCR {
        shown.push_str("\n[OCR output limit reached.]");
    }
    Ok(shown)
}

async fn filter(
    program: &str,
    args: &[&str],
    bytes: &[u8],
    cap: usize,
) -> Result<Vec<u8>, ToolExecutionError> {
    tokio::time::timeout(TIMEOUT, async {
        let mut child = tokio::process::Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound => ToolExecutionError::not_found(format!(
                    "Install {} on the host to use this PDF mode.",
                    if program == "pdftoppm" { "Poppler (pdftoppm)" } else { "Tesseract" },
                )),
                _ => ToolExecutionError::other(error.to_string()),
            })?;
        let mut stdin = child.stdin.take().expect("PDF media stdin was piped");
        let mut stdout = child
            .stdout
            .take()
            .expect("PDF media stdout was piped")
            .take((cap + 1) as u64);
        let mut output = Vec::new();
        let reading = stdout.read_to_end(&mut output);
        let writing = async move { _ = stdin.write_all(bytes).await };
        tokio::pin!(reading, writing);
        tokio::select! {
            result = &mut reading => result,
            () = &mut writing => reading.await,
        }
        .map_err(|error| ToolExecutionError::other(error.to_string()))?;
        if output.len() <= cap {
            let status = child.wait().await.map_err(|error| ToolExecutionError::other(error.to_string()))?;
            if !status.success() {
                return Err(ToolExecutionError::invalid_args(format!(
                    "{program} could not process this PDF page. Check the page number, file, password, or OCR language data."
                )));
            }
        }
        Ok(output)
    })
    .await
    .map_err(|_| ToolExecutionError::new(ToolErrorKind::Timeout, format!("{program} timed out.")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_validate_pdf_before_storing_it() {
        assert_eq!(
            decode(&STANDARD.encode(b"%PDF-1.6\n")).unwrap(),
            b"%PDF-1.6\n"
        );
        assert!(decode("?#").is_err());
        assert!(decode(&STANDARD.encode(b"not a PDF")).is_err());
        let mut bytes = vec![0; MAX_UPLOAD + 1];
        bytes[..5].copy_from_slice(b"%PDF-");
        assert!(decode(&STANDARD.encode(bytes)).is_err());
    }

    #[tokio::test]
    async fn worker_can_extract_selected_pdf_without_inheriting_other_uploads() {
        let parent = Artifacts::default();
        let pdf = crate::pdf::tests::fixture();
        let selected = parent.pdf(&STANDARD.encode(pdf), "upload.pdf").unwrap();
        let other = parent
            .pdf(&STANDARD.encode("%PDF-second"), "not-shared.pdf")
            .unwrap();
        let scoped = Artifacts::scoped(std::slice::from_ref(&selected));
        assert!(scoped.pdf_entry(other.id()).is_err());
        let tool = InspectPdf(scoped, false);
        let read = |mode| Args {
            handle: selected.id().to_owned(),
            page: Some(2),
            pages: Some(1),
            mode: Some(mode),
        };
        let render = tool.call(&mut ToolContext::new(), read(Mode::Render)).await;
        assert!(
            render
                .err()
                .unwrap()
                .message()
                .contains("does not accept images")
        );
        let result = tool.call(&mut ToolContext::new(), read(Mode::Text)).await;
        if result
            .as_ref()
            .is_err_and(|error| error.kind() == ToolErrorKind::NotFound)
        {
            eprintln!("skipped selectable text check: pdftotext missing");
            return;
        }
        let result = result.unwrap();
        assert!(result.as_text().unwrap().contains("Page 2\nSecond page"));
        assert!(!result.as_text().unwrap().contains("First page"));
    }

    #[tokio::test]
    async fn renders_an_uploaded_page_and_rejects_an_out_of_range_page() {
        let store = Artifacts::default();
        let pdf = crate::pdf::tests::fixture();
        let entry = store.pdf(&STANDARD.encode(pdf), "upload.pdf").unwrap();
        let result = InspectPdf(store.clone(), true)
            .call(
                &mut ToolContext::new(),
                Args {
                    handle: entry.id().to_owned(),
                    page: Some(2),
                    pages: None,
                    mode: Some(Mode::Render),
                },
            )
            .await;
        if result
            .as_ref()
            .is_err_and(|error| error.kind() == ToolErrorKind::NotFound)
        {
            eprintln!("skipped Poppler round trip: pdftoppm missing");
            return;
        }
        let result = result.unwrap();
        let ToolResultContent::Image(image) = &result.as_content()[1] else {
            panic!("expected a PNG")
        };
        let DocumentSourceKind::Base64(png) = &image.data else {
            panic!("expected bytes")
        };
        let png = STANDARD.decode(png).unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(render(entry.pdf_bytes().unwrap(), 99).await.is_err());
        let transcription = ocr(&png).await;
        match transcription {
            Ok(text) => assert!(text.to_ascii_lowercase().contains("second page"), "{text}"),
            Err(error) if error.kind() == ToolErrorKind::NotFound => {
                eprintln!("skipped Tesseract round trip: tesseract missing")
            }
            Err(error) => panic!("OCR failed: {error}"),
        }
    }
}
