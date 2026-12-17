//! Page-addressable PDF text extraction through the file workspace. PDFs
//! are piped to Poppler; no shell, user-supplied flags, or temporary copies.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Tool, ToolContext, ToolErrorKind, ToolExecutionError, args_schema};
use rig_tools::workspace::Workspace;
use schemars::JsonSchema;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const MAX_PDF: u64 = 16 * 1024 * 1024;
const MAX_TEXT: usize = 24 * 1024;
const MAX_PAGES: u32 = 8;
const TIMEOUT: Duration = Duration::from_secs(12);

pub struct ReadPdf {
    pub workspace: Arc<dyn Workspace>,
    pub base: Option<PathBuf>,
    pub confine: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// A local PDF file.
    pub path: String,
    /// First page, one-based (default 1).
    pub page: Option<u32>,
    /// Number of pages to read (default 4, maximum 8).
    pub pages: Option<u32>,
}

impl Tool for ReadPdf {
    const NAME: &'static str = "read_pdf";
    type Args = Args;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Extract selectable text from pages of a local PDF (up to 16 MiB), with page labels and a bounded result. Requires Poppler's pdftotext on the machine that reads it. Scanned pages need OCR; this tool does not render them.".into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_read_only(true)
            .with_open_world(false)
    }

    async fn call(&self, _ctx: &mut ToolContext, args: Args) -> Result<String, ToolExecutionError> {
        let first = args.page.unwrap_or(1);
        let count = args.pages.unwrap_or(4);
        let last = last_page(first, count)?;
        let path = self
            .workspace
            .place(self.base.as_deref(), self.confine, &args.path)?;
        let workspace = self.workspace.clone();
        let bytes = rig_tools::blocking(move || {
            workspace
                .read(&path, MAX_PDF)
                .map(|file| file.bytes)
                .map_err(|error| ToolExecutionError::other(error.to_string()))
        })
        .await?;
        extract_pages(&bytes, first, last).await
    }
}

pub(crate) async fn text(
    bytes: &[u8],
    first: u32,
    count: u32,
) -> Result<String, ToolExecutionError> {
    extract_pages(bytes, first, last_page(first, count)?).await
}

fn last_page(first: u32, count: u32) -> Result<u32, ToolExecutionError> {
    first
        .checked_add(count.saturating_sub(1))
        .filter(|&last| first > 0 && last <= i32::MAX as u32 && (1..=MAX_PAGES).contains(&count))
        .ok_or_else(|| {
            ToolExecutionError::invalid_args("Provide a positive page number and 1 to 8 pages.")
        })
}

async fn extract_pages(bytes: &[u8], first: u32, last: u32) -> Result<String, ToolExecutionError> {
    if !is_pdf(bytes) {
        return Err(ToolExecutionError::invalid_args(
            "The file does not have a PDF header.",
        ));
    }
    let output = tokio::time::timeout(TIMEOUT, extract(bytes, first, last))
        .await
        .map_err(|_| {
            ToolExecutionError::new(
                ToolErrorKind::Timeout,
                "PDF text extraction exceeded 12 seconds.",
            )
        })??;
    Ok(page_text(first, &output))
}

pub(crate) fn is_pdf(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(1024)]
        .windows(5)
        .any(|window| window == b"%PDF-")
}

async fn extract(bytes: &[u8], first: u32, last: u32) -> Result<Vec<u8>, ToolExecutionError> {
    let mut child = tokio::process::Command::new("pdftotext")
        .args([
            "-layout",
            "-enc",
            "UTF-8",
            "-f",
            &first.to_string(),
            "-l",
            &last.to_string(),
            "-",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => ToolExecutionError::not_found(
                "Install Poppler (pdftotext) on the machine reading this PDF.",
            ),
            _ => ToolExecutionError::other(error.to_string()),
        })?;
    let mut stdin = child.stdin.take().expect("PDF extractor stdin was piped");
    let mut stdout = child
        .stdout
        .take()
        .expect("PDF extractor stdout was piped")
        .take((MAX_TEXT + 1) as u64);
    let mut output = Vec::new();
    let transfer = async {
        let reading = stdout.read_to_end(&mut output);
        let writing = async move {
            // Some readers can exit before taking all input on invalid data.
            _ = stdin.write_all(bytes).await;
        };
        tokio::pin!(reading, writing);
        tokio::select! {
            result = &mut reading => result,
            () = &mut writing => reading.await,
        }
    };
    transfer
        .await
        .map_err(|error| ToolExecutionError::other(error.to_string()))?;
    if output.len() <= MAX_TEXT {
        let status = child
            .wait()
            .await
            .map_err(|error| ToolExecutionError::other(error.to_string()))?;
        if !status.success() {
            return Err(ToolExecutionError::invalid_args(
                "PDF text extraction failed. Check this PDF, its password, or the requested page range.",
            ));
        }
    }
    // Dropping a process whose output exceeded the limit stops it.
    Ok(output)
}

fn page_text(first: u32, output: &[u8]) -> String {
    let text = String::from_utf8_lossy(&output[..output.len().min(MAX_TEXT)]);
    let pages = text
        .strip_suffix('\u{c}')
        .unwrap_or(&text)
        .split('\u{c}')
        .zip(first..);
    let mut shown = pages
        .map(|(page, number)| {
            let page = page.trim();
            let content = if page.is_empty() {
                "[No selectable text; this page may need OCR.]"
            } else {
                page
            };
            format!("Page {number}\n{content}")
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    if output.len() > MAX_TEXT {
        shown.push_str("\n[Text limit reached. Request fewer pages or start from a later page.]");
    }
    shown
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn fixture() -> String {
        use std::fmt::Write as _;

        let stream = |word| {
            let code = format!("BT /F1 14 Tf 50 100 Td ({word}) Tj ET\n");
            format!("<< /Length {} >>\nstream\n{code}endstream", code.len())
        };
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Count 2 /Kids [3 0 R 4 0 R] /MediaBox [0 0 200 200] /Resources << /Font << /F1 5 0 R >> >> >>".into(),
            "<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>".into(),
            "<< /Type /Page /Parent 2 0 R /Contents 7 0 R >>".into(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
            stream("First page"),
            stream("Second page"),
        ];
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            writeln!(pdf, "{} 0 obj\n{object}\nendobj", i + 1).unwrap();
        }
        let xref = pdf.len();
        pdf.push_str("xref\n0 8\n0000000000 65535 f \n");
        for offset in offsets {
            writeln!(pdf, "{offset:010} 00000 n ").unwrap();
        }
        writeln!(
            pdf,
            "trailer\n<< /Size 8 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
        )
        .unwrap();
        pdf
    }

    #[tokio::test]
    async fn poppler_extracts_the_requested_page_over_pipes_when_installed() {
        let result = tokio::time::timeout(TIMEOUT, extract(fixture().as_bytes(), 2, 2))
            .await
            .expect("the test PDF did not hang");
        if result
            .as_ref()
            .is_err_and(|error| error.kind() == ToolErrorKind::NotFound)
        {
            return;
        }
        assert_eq!(page_text(2, &result.unwrap()), "Page 2\nSecond page");
    }

    #[test]
    fn excerpts_preserve_page_numbers_and_mark_scanned_pages() {
        assert_eq!(
            page_text(3, b"alpha\n\x0c\n\x0ccharlie\x0c"),
            "Page 3\nalpha\n\nPage 4\n[No selectable text; this page may need OCR.]\n\nPage 5\ncharlie"
        );
        assert!(is_pdf(b"%PDF-1.6\n"));
        assert!(!is_pdf(b"plain text"));
    }
}
