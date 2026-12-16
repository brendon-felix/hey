use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use reqwest::{Url, header::CONTENT_TYPE};
use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Scope, Tool, ToolContext, ToolExecutionError, Touches, args_schema};
use rig_tools::workspace::{Stat, Workspace};
use schemars::JsonSchema;
use serde::Deserialize;
use tokio::io::AsyncWriteExt as _;

use super::{network_error, status_error};

const MAX_BYTES: u64 = 64 * 1024 * 1024;

pub struct Download {
    pub http: reqwest::Client,
    pub workspace: Arc<dyn Workspace>,
    pub base: Option<PathBuf>,
    pub confine: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DownloadArgs {
    /// A direct HTTP(S) URL to the file, not its landing page.
    pub url: String,
    /// Destination file path on the machine that runs the tool. Supports ~/.
    pub path: String,
    /// Require an image/* response to avoid saving an HTML error or landing page as an image.
    #[serde(default)]
    pub image_only: bool,
}

impl Tool for Download {
    const NAME: &'static str = "download";
    type Args = DownloadArgs;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Save a file from a direct HTTP(S) URL to disk (up to 64 MiB), including binary files \
         and images. The destination is on the machine running this tool. Creates parent \
         directories but never replaces an existing path. For images, set image_only to true \
         and use the original URL from image_search; use fetch instead to read web pages."
            .into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<DownloadArgs>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default().with_destructive(false)
    }

    fn footprint(&self, args: &DownloadArgs) -> Touches {
        Touches::Writes(Scope::Paths(vec![
            self.workspace.resolve(self.base.as_deref(), &args.path),
        ]))
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: DownloadArgs,
    ) -> Result<String, ToolExecutionError> {
        self.save(args).await
    }
}

impl Download {
    async fn save(&self, args: DownloadArgs) -> Result<String, ToolExecutionError> {
        let url = Url::parse(&args.url)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
            .filter(|url| url.username().is_empty() && url.password().is_none())
            .ok_or_else(|| {
                ToolExecutionError::invalid_args("use an HTTP(S) URL without user info")
            })?;
        let path = self.destination(&args.path)?;
        let what = "download server";
        let mut response = self
            .http
            .get(url)
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .map_err(|error| network_error(what, error.without_url()))?;
        let status = response.status();
        if !status.is_success() || status == reqwest::StatusCode::PARTIAL_CONTENT {
            return Err(status_error(what, status, ""));
        }
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<mime::Mime>().ok());
        if args.image_only
            && !content_type
                .as_ref()
                .is_some_and(|kind| kind.type_() == mime::IMAGE)
        {
            return Err(ToolExecutionError::invalid_args(format!(
                "expected an image; the server returned {}. Try another original image URL",
                content_type
                    .as_ref()
                    .map_or("no content type", mime::Mime::essence_str)
            )));
        }
        if response
            .content_length()
            .is_some_and(|size| size > MAX_BYTES)
        {
            return Err(too_large());
        }

        let parent = path.parent().expect("destination has a parent");
        let dir = parent.to_owned();
        let (file, temporary) = tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&dir)?;
            tempfile::Builder::new()
                .prefix(".hey-download-")
                .tempfile_in(dir)
                .map(tempfile::NamedTempFile::into_parts)
        })
        .await
        .map_err(|error| ToolExecutionError::other(error.to_string()))?
        .map_err(|error| file_error(&path, error))?;
        let mut file = tokio::fs::File::from_std(file);
        let mut size = 0;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| network_error(what, error.without_url()))?
        {
            size += chunk.len() as u64;
            if size > MAX_BYTES {
                return Err(too_large());
            }
            file.write_all(&chunk)
                .await
                .map_err(|error| file_error(&path, error))?;
        }
        file.flush()
            .await
            .map_err(|error| file_error(&path, error))?;
        drop(file);
        if self.destination(&args.path)? != path {
            return Err(ToolExecutionError::permission_denied(
                "the destination changed during the download",
            ));
        }
        temporary
            .persist_noclobber(&path)
            .map_err(|error| file_error(&path, error.error))?;
        let kind = content_type
            .as_ref()
            .map_or("unknown content type", mime::Mime::essence_str);
        Ok(format!(
            "Downloaded {size} bytes ({kind}) to {}.",
            path.display()
        ))
    }

    fn destination(&self, path: &str) -> Result<PathBuf, ToolExecutionError> {
        if self.workspace.host().is_some() {
            return Err(ToolExecutionError::invalid_args(
                "download must run on the destination machine",
            ));
        }
        // Follow the workspace rules on the destination and its parent. Keep
        // the final component unfollowed so even a dangling link is not replaced.
        self.workspace
            .place(self.base.as_deref(), self.confine, path)?;
        let joined = self
            .workspace
            .join(self.base.as_deref().unwrap_or(Path::new("")), path.as_ref());
        let (Some(parent), Some(name)) = (joined.parent(), joined.file_name()) else {
            return Err(ToolExecutionError::invalid_args(
                "give a destination file path",
            ));
        };
        let path = self.workspace.canonical(parent).join(name);
        let stat = self
            .workspace
            .stat(&path)
            .map_err(|error| file_error(&path, error))?;
        if stat != Stat::Missing {
            return Err(existing(&path));
        }
        match std::fs::symlink_metadata(&path) {
            Ok(_) => Err(existing(&path)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(path),
            Err(error) => Err(file_error(&path, error)),
        }
    }
}

fn too_large() -> ToolExecutionError {
    ToolExecutionError::invalid_args("the file exceeds the 64 MiB download limit")
}

fn existing(path: &Path) -> ToolExecutionError {
    ToolExecutionError::invalid_args(format!(
        "{} already exists; choose a different destination",
        path.display()
    ))
}

fn file_error(path: &Path, error: io::Error) -> ToolExecutionError {
    let message = format!("cannot save {}: {error}", path.display());
    match error.kind() {
        io::ErrorKind::AlreadyExists => existing(path),
        io::ErrorKind::PermissionDenied => ToolExecutionError::permission_denied(message),
        _ => ToolExecutionError::other(message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{io::AsyncReadExt, net::TcpListener};

    async fn serve(kind: &'static str, declared: usize, body: &'static [u8]) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
            }
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {declared}\r\nConnection: close\r\n\r\n"
            );
            socket.write_all(headers.as_bytes()).await.unwrap();
            socket.write_all(body).await.unwrap();
        });
        format!("http://{address}/file")
    }

    fn setup(root: &Path) -> Download {
        Download {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            workspace: Arc::new(rig_tools::workspace::Local),
            base: Some(root.into()),
            confine: true,
        }
    }

    #[tokio::test]
    async fn saves_binary_bytes_without_clobbering() {
        let root = tempfile::tempdir().unwrap();
        let tool = setup(root.path());
        let bytes = b"\x89PNG\r\n\x1a\n\0\xff";
        let args = || DownloadArgs {
            url: String::new(),
            path: "nested/photo.png".into(),
            image_only: true,
        };
        let url = serve("image/png", bytes.len(), bytes).await;
        tool.save(DownloadArgs {
            url: url.clone(),
            ..args()
        })
        .await
        .unwrap();
        assert!(
            tool.save(DownloadArgs { url, ..args() })
                .await
                .unwrap_err()
                .message()
                .contains("already exists")
        );
        assert_eq!(
            std::fs::read(root.path().join("nested/photo.png")).unwrap(),
            bytes
        );
        assert!(tool.destination("../outside").is_err());
    }

    #[tokio::test]
    async fn rejects_html_and_leaves_no_partial_file_on_truncation() {
        let root = tempfile::tempdir().unwrap();
        let tool = setup(root.path());
        for (kind, declared) in [("text/html", 3), ("image/png", 400)] {
            let url = serve(kind, declared, b"abc").await;
            let result = tool
                .save(DownloadArgs {
                    url,
                    path: "photo.png".into(),
                    image_only: true,
                })
                .await;
            assert!(result.is_err());
            assert!(std::fs::read_dir(root.path()).unwrap().next().is_none());
        }
    }
}
