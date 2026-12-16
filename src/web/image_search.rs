use std::fmt::Write as _;

use reqwest::{Url, header::ACCEPT};
use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Tool, ToolContext, ToolExecutionError, args_schema};
use schemars::JsonSchema;
use serde::{Deserialize, de::DeserializeOwned};

use super::{network_error, status_error};

const BRAVE: &str = "https://api.search.brave.com/res/v1/images/search";
const COMMONS: &str = "https://commons.wikimedia.org/w/api.php";
const MAX_RESULTS: usize = 12;
const MAX_RESPONSE: usize = 1024 * 1024;

pub struct ImageSearch {
    pub http: reqwest::Client,
    pub key: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImageSearchArgs {
    /// What image to look for, such as a subject, place, or style.
    pub query: String,
    /// Maximum results, from 1 to 12 (default 6).
    pub count: Option<usize>,
}

impl Tool for ImageSearch {
    const NAME: &'static str = "image_search";
    type Args = ImageSearchArgs;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Find images with direct original file URLs, thumbnails, and source pages. Use it instead \
         of web_search when looking for an image to save. Pass an original image URL to download, \
         not its source page or thumbnail. Searches Brave when configured, otherwise Wikimedia \
         Commons. Check the source page for reuse terms and attribution."
            .into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<ImageSearchArgs>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default().with_read_only(true)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: ImageSearchArgs,
    ) -> Result<String, ToolExecutionError> {
        let query = args.query.trim();
        if query.is_empty() || query.chars().count() > 400 {
            return Err(ToolExecutionError::invalid_args(
                "the image query must have 1–400 characters",
            ));
        }
        let limit = args.count.unwrap_or(6);
        if !(1..=MAX_RESULTS).contains(&limit) {
            return Err(ToolExecutionError::invalid_args("count must be 1–12"));
        }
        let count = limit.to_string();
        if let Some(key) = &self.key {
            let request = self
                .http
                .get(BRAVE)
                .header("X-Subscription-Token", key)
                .query(&[("q", query), ("count", &count), ("safesearch", "strict")]);
            match answer::<BraveResponse>(request, "Brave Image Search").await {
                Ok(response) => {
                    return Ok(render(
                        "Brave Image Search",
                        query,
                        response.images(),
                        limit,
                    ));
                }
                Err(error) => {
                    let results = self.commons(query, &count, limit).await?;
                    return Ok(format!("{error}\nFalling back to {results}"));
                }
            }
        }
        self.commons(query, &count, limit).await
    }
}

impl ImageSearch {
    async fn commons(
        &self,
        query: &str,
        count: &str,
        limit: usize,
    ) -> Result<String, ToolExecutionError> {
        let request = self.http.get(COMMONS).query(&[
            ("action", "query"),
            ("generator", "search"),
            ("gsrsearch", query),
            ("gsrnamespace", "6"),
            ("gsrlimit", count),
            ("prop", "imageinfo"),
            ("iiprop", "url|size"),
            ("iiurlwidth", "400"),
            ("format", "json"),
            ("formatversion", "2"),
        ]);
        let response: CommonsResponse = answer(request, "Wikimedia Commons").await?;
        let images = response.images()?;
        Ok(render("Wikimedia Commons", query, images, limit))
    }
}

async fn answer<T: DeserializeOwned>(
    request: reqwest::RequestBuilder,
    source: &str,
) -> Result<T, ToolExecutionError> {
    let mut response = request
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|error| network_error(source, error))?;
    let status = response.status();
    if !status.is_success() {
        return Err(status_error(source, status, ""));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| network_error(source, error))?
    {
        if body.len() + chunk.len() > MAX_RESPONSE {
            return Err(ToolExecutionError::provider(format!(
                "{source} returned too much data"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|error| {
        ToolExecutionError::provider(format!("{source} answered unexpectedly: {error}"))
    })
}

struct Image {
    title: String,
    original: String,
    source: String,
    thumbnail: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
}

fn web_url(value: &str) -> Option<Url> {
    Url::parse(value)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
}

fn render(provider: &str, query: &str, images: Vec<Image>, limit: usize) -> String {
    let mut output = format!("{provider} image results for {query:?}:");
    let mut originals = std::collections::HashSet::new();
    let mut shown = 0;
    for image in images {
        let (Some(original), Some(source)) = (web_url(&image.original), web_url(&image.source))
        else {
            continue;
        };
        if !originals.insert(original.clone()) {
            continue;
        }
        shown += 1;
        let title: String = image.title.split_whitespace().collect::<Vec<_>>().join(" ");
        let _ = write!(
            output,
            "\n\n{shown}. {}",
            &title[..title.floor_char_boundary(240)]
        );
        if let (Some(width), Some(height)) = (image.width, image.height) {
            let _ = write!(output, " ({width}×{height})");
        }
        let _ = write!(
            output,
            "\n   Original: {original}\n   Source page: {source}"
        );
        if let Some(thumbnail) = image.thumbnail.as_deref().and_then(web_url) {
            let _ = write!(output, "\n   Thumbnail: {thumbnail}");
        }
        if shown == limit {
            break;
        }
    }
    if shown == 0 {
        output.push_str(" no images with an original URL found.");
    }
    output
}

#[derive(Deserialize)]
struct BraveResponse {
    results: Vec<BraveImage>,
}

impl BraveResponse {
    fn images(self) -> Vec<Image> {
        self.results
            .into_iter()
            .filter_map(|image| {
                let original = image.properties?;
                Some(Image {
                    title: image.title.unwrap_or_default(),
                    original: original.url?,
                    source: image.url?,
                    thumbnail: image.thumbnail.and_then(|thumbnail| thumbnail.src),
                    width: original.width,
                    height: original.height,
                })
            })
            .collect()
    }
}

#[derive(Deserialize)]
struct BraveImage {
    title: Option<String>,
    url: Option<String>,
    properties: Option<BraveOriginal>,
    thumbnail: Option<BraveThumbnail>,
}

#[derive(Deserialize)]
struct BraveOriginal {
    url: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
}

#[derive(Deserialize)]
struct BraveThumbnail {
    src: Option<String>,
}

#[derive(Deserialize)]
struct CommonsResponse {
    query: Option<CommonsQuery>,
    error: Option<CommonsError>,
}

impl CommonsResponse {
    fn images(self) -> Result<Vec<Image>, ToolExecutionError> {
        if let Some(error) = self.error {
            return Err(ToolExecutionError::provider(format!(
                "Wikimedia Commons: {}",
                error.code
            )));
        }
        let mut pages = self.query.map_or_else(Vec::new, |query| query.pages);
        pages.sort_by_key(|page| page.index.unwrap_or(usize::MAX));
        Ok(pages
            .into_iter()
            .filter_map(|page| {
                let info = page.imageinfo.into_iter().next()?;
                Some(Image {
                    title: page.title.trim_start_matches("File:").to_owned(),
                    original: info.url,
                    source: info.descriptionurl,
                    thumbnail: info.thumburl,
                    width: info.width,
                    height: info.height,
                })
            })
            .collect())
    }
}

#[derive(Deserialize)]
struct CommonsError {
    code: String,
}

#[derive(Deserialize)]
struct CommonsQuery {
    #[serde(default)]
    pages: Vec<CommonsPage>,
}

#[derive(Deserialize)]
struct CommonsPage {
    title: String,
    index: Option<usize>,
    #[serde(default)]
    imageinfo: Vec<CommonsInfo>,
}

#[derive(Deserialize)]
struct CommonsInfo {
    url: String,
    descriptionurl: String,
    thumburl: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brave_distinguishes_original_from_page_and_thumbnail() {
        let response: BraveResponse = serde_json::from_str(
            r#"{"results":[{"title":"A cat","url":"https://example.org/page",
               "thumbnail":{"src":"https://example.org/thumb.jpg"},
               "properties":{"url":"https://example.org/cat.jpg","width":100,"height":200}},
               {"title":"Not a file","url":"https://example.org/other"}]}"#,
        )
        .unwrap();
        let text = render("Brave", "cat", response.images(), 6);
        assert!(text.contains("A cat (100×200)"));
        assert!(text.contains("Original: https://example.org/cat.jpg"));
        assert!(text.contains("Source page: https://example.org/page"));
        assert!(text.contains("Thumbnail: https://example.org/thumb.jpg"));
        assert!(!text.contains("Not a file"));
    }

    #[test]
    fn commons_orders_by_search_rank_and_honors_limit() {
        let response: CommonsResponse = serde_json::from_str(
            r#"{"query":{"pages":[
               {"title":"File:Second.jpg","index":2,"imageinfo":[{"url":"https://example.org/2.jpg","descriptionurl":"https://example.org/2"}]},
               {"title":"File:First.jpg","index":1,"imageinfo":[{"url":"https://example.org/1.jpg","descriptionurl":"https://example.org/1"}]}]}}"#,
        )
        .unwrap();
        let text = render("Wikimedia Commons", "cat", response.images().unwrap(), 1);
        assert!(text.contains("1. First.jpg"));
        assert!(!text.contains("Second.jpg"));
    }
}
