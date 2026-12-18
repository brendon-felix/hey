//! A standalone worker that polls the broker for file reads and opt-in commands.

#[cfg(not(unix))]
pub async fn run(_path: &std::path::Path) -> anyhow::Result<()> {
    anyhow::bail!("machine runners are only supported on Unix")
}

#[cfg(unix)]
pub use unix::run;

#[cfg(unix)]
#[path = "client/exec.rs"]
mod exec;

#[cfg(unix)]
mod unix {
    use std::ffi::CString;
    use std::fs::{File, Metadata, OpenOptions};
    use std::io::{self, Read};
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use anyhow::{Result, anyhow, bail, ensure};
    use reqwest::header::{AUTHORIZATION, HeaderValue};
    use reqwest::{Client, Response, StatusCode, Url};
    use serde::Deserialize;
    use url::Host;

    use super::super::{EXEC_HEADER, Job, MAX_COMMAND, MAX_READ, Report, token_valid, valid_name};

    const PATH_LIMIT: usize = 1024;
    const CONFIG_LIMIT: usize = 16 * 1024;
    const TOKEN_LIMIT: usize = 4 * 1024;
    const JOB_LIMIT: usize = 16 * 1024;
    // A command byte can require up to six bytes when escaped in JSON.
    const EXEC_JOB_LIMIT: usize = MAX_COMMAND * 6 + 1024;
    const IDLE_PAUSE: Duration = Duration::from_millis(250);
    const MAX_BACKOFF: Duration = Duration::from_secs(30);
    const OPEN_DIR: libc::c_int = libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    const OPEN_FILE: libc::c_int =
        libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOCTTY;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Config {
        url: String,
        name: String,
        token_file: PathBuf,
        root: PathBuf,
        #[serde(default)]
        allow_exec: bool,
    }

    /// Run until interrupted, or until a permanent broker rejection or setup error.
    pub async fn run(path: &Path) -> Result<()> {
        let path = path.to_owned();
        let (config, reader, auth) = tokio::task::spawn_blocking(move || setup(&path))
            .await
            .map_err(|_| anyhow!("could not initialize machine runner"))??;
        let (next, report) = endpoints(&config.url, &config.name)?;
        let http = http_client()?;
        let reader = Arc::new(reader);
        let mut backoff = Duration::from_secs(1);
        tracing::info!(name = %config.name, "machine runner started");
        loop {
            let started = tokio::time::Instant::now();
            match poll(&http, &next, &auth, config.allow_exec).await {
                Ok(Some(job)) => {
                    backoff = Duration::from_secs(1);
                    // The ID comes from the broker. Don't let arbitrary text (or
                    // control characters) supplied in its place get into logs.
                    let id = job.id.clone();
                    let log_id = if loggable_id(&id) {
                        id.as_str()
                    } else {
                        "<invalid>"
                    };
                    let reader = Arc::clone(&reader);
                    let allow_exec = config.allow_exec;
                    let result =
                        tokio::task::spawn_blocking(move || reader.perform(&job, allow_exec))
                            .await
                            .unwrap_or(Err("runner job failed"))
                            .map_err(str::to_owned);
                    tracing::info!(
                        job = log_id,
                        success = result.is_ok(),
                        "machine runner job finished"
                    );
                    let report_result = http
                        .post(report.clone())
                        .header(AUTHORIZATION, auth.clone())
                        .timeout(Duration::from_secs(10))
                        .json(&Report {
                            id: id.clone(),
                            result,
                        })
                        .send()
                        .await;
                    match report_result {
                        Ok(response) if response.status() == StatusCode::NO_CONTENT => {
                            tracing::debug!(job = log_id, "machine runner report accepted");
                        }
                        Ok(response) if is_permanent(response.status()) => {
                            bail!(
                                "machine runner report rejected (HTTP {})",
                                response.status()
                            );
                        }
                        Ok(response) => {
                            tracing::warn!(job = log_id, status = %response.status(), "machine runner report not accepted");
                            tokio::time::sleep(backoff).await;
                        }
                        Err(_) => {
                            // The broker may have processed this report even if the
                            // response was lost. Don't replay it without a contract.
                            tracing::warn!(
                                job = log_id,
                                "machine runner report delivery not confirmed"
                            );
                            tokio::time::sleep(backoff).await;
                        }
                    }
                }
                Ok(None) => {
                    backoff = Duration::from_secs(1);
                    // A healthy broker long polls, but a broken one might not.
                    if started.elapsed() < IDLE_PAUSE {
                        tokio::time::sleep_until(started + IDLE_PAUSE).await;
                    }
                }
                Err(PollError::Rejected(status)) => {
                    bail!("machine runner poll rejected (HTTP {status})");
                }
                Err(PollError::Retry(reason)) => {
                    tracing::warn!(reason, "machine runner poll failed; retrying");
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                }
            }
        }
    }

    fn loggable_id(id: &str) -> bool {
        !id.is_empty()
            && id.len() <= 80
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    }

    fn setup(path: &Path) -> Result<(Config, Reader, HeaderValue)> {
        let mut config_file = open_local(path).map_err(|_| anyhow!("cannot open runner config"))?;
        let config_meta = config_file
            .metadata()
            .map_err(|_| anyhow!("cannot stat runner config"))?;
        ensure!(config_meta.is_file(), "runner config is not a regular file");
        let text = read_text(&mut config_file, CONFIG_LIMIT)
            .map_err(|_| anyhow!("runner config must be bounded UTF-8"))?;
        // TOML diagnostics can quote the offending input; don't print it.
        let config: Config =
            toml::from_str(&text).map_err(|_| anyhow!("invalid runner config TOML"))?;
        let base = path.parent().unwrap_or_else(|| Path::new("."));
        ensure!(
            !config.root.as_os_str().is_empty(),
            "runner root must not be empty"
        );
        ensure!(
            !config.token_file.as_os_str().is_empty(),
            "runner token path must not be empty"
        );
        let root_path = base.join(&config.root);
        let token_path = base.join(&config.token_file);
        // The configured paths are local operator choices. Resolve their
        // ancestors (e.g. /var on macOS), then pin the root directory for all jobs.
        let root_path = root_path
            .canonicalize()
            .map_err(|_| anyhow!("cannot resolve runner root"))?;
        let root = OpenOptions::new()
            .read(true)
            .custom_flags(OPEN_DIR)
            .open(&root_path)
            .map_err(|_| anyhow!("cannot open runner root directory"))?;
        let canonical_token = token_path
            .canonicalize()
            .map_err(|_| anyhow!("cannot resolve runner credential"))?;
        let root_id = identity(
            &root
                .metadata()
                .map_err(|_| anyhow!("cannot stat runner root"))?,
        );
        for ancestor in canonical_token.ancestors().skip(1) {
            // Compare directory identities, not path spelling (e.g. on a
            // case-insensitive Mac volume).
            let meta = ancestor
                .metadata()
                .map_err(|_| anyhow!("cannot inspect runner credential location"))?;
            ensure!(
                identity(&meta) != root_id,
                "runner credential must be outside the read root"
            );
        }
        let mut token_file =
            open_local(&token_path).map_err(|_| anyhow!("cannot open runner credential"))?;
        let token_meta = token_file
            .metadata()
            .map_err(|_| anyhow!("cannot stat runner credential"))?;
        // SAFETY: geteuid has no arguments or preconditions.
        let uid = unsafe { libc::geteuid() };
        ensure!(
            token_meta.is_file()
                && token_meta.nlink() == 1
                && token_meta.mode() & 0o077 == 0
                && token_meta.uid() == uid,
            "runner credential must be a private regular file owned by the runner user (chmod 600)"
        );
        ensure!(
            identity(&token_meta) != identity(&config_meta),
            "runner credential must be separate from config"
        );
        let token = read_text(&mut token_file, TOKEN_LIMIT)
            .map_err(|_| anyhow!("runner credential must be bounded UTF-8"))?;
        let token = token.trim();
        ensure!(token_valid(token), "invalid runner credential");
        let mut auth = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| anyhow!("invalid runner credential"))?;
        auth.set_sensitive(true);
        Ok((
            config,
            Reader {
                root,
                protected: [identity(&config_meta), identity(&token_meta)],
            },
            auth,
        ))
    }

    fn http_client() -> Result<Client> {
        Client::builder()
            .no_proxy()
            // Don't let a system or modified hosts-file resolver turn a plain
            // HTTP localhost URL into a connection to a remote host.
            .resolve_to_addrs(
                "localhost",
                &[
                    SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                    SocketAddr::from((Ipv6Addr::LOCALHOST, 0)),
                ],
            )
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .build()
            .map_err(|_| anyhow!("cannot initialize machine runner HTTP client"))
    }

    fn endpoints(url: &str, name: &str) -> Result<(Url, Url)> {
        ensure!(
            valid_name(name),
            "invalid runner name (expected lowercase ASCII letters, digits or hyphens)"
        );
        let mut base = Url::parse(url).map_err(|_| anyhow!("invalid runner URL"))?;
        let loopback = match base.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            Some(Host::Domain("localhost")) => true,
            _ => false,
        };
        ensure!(
            base.host().is_some()
                && (base.scheme() == "https" || (base.scheme() == "http" && loopback)),
            "runner URL must use HTTPS or loopback HTTP"
        );
        ensure!(
            base.username().is_empty()
                && base.password().is_none()
                && base.query().is_none()
                && base.fragment().is_none(),
            "runner URL must not include credentials, a query, or a fragment"
        );
        base.path_segments_mut()
            .map_err(|_| anyhow!("invalid runner URL path"))?
            .pop_if_empty()
            .extend(["v1", "machine-runner", name]);
        let endpoint = |action| -> Result<Url> {
            let mut url = base.clone();
            url.path_segments_mut()
                .map_err(|_| anyhow!("invalid runner URL path"))?
                .push(action);
            Ok(url)
        };
        Ok((endpoint("next")?, endpoint("report")?))
    }

    fn is_permanent(status: StatusCode) -> bool {
        status.is_redirection()
            || matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
    }

    enum PollError {
        Rejected(StatusCode),
        Retry(&'static str),
    }

    async fn poll(
        http: &Client,
        url: &Url,
        auth: &HeaderValue,
        allow_exec: bool,
    ) -> Result<Option<Job>, PollError> {
        let mut request = http.get(url.clone()).header(AUTHORIZATION, auth.clone());
        if allow_exec {
            request = request.header(EXEC_HEADER, "1");
        }
        let response = request
            .send()
            .await
            .map_err(|_| PollError::Retry("request did not complete"))?;
        match response.status() {
            StatusCode::NO_CONTENT => Ok(None),
            StatusCode::OK => {
                let limit = if allow_exec {
                    EXEC_JOB_LIMIT
                } else {
                    JOB_LIMIT
                };
                let bytes = job_body(response, limit).await?;
                serde_json::from_slice(&bytes)
                    .map(Some)
                    .map_err(|_| PollError::Retry("invalid job JSON"))
            }
            status if is_permanent(status) || status == StatusCode::NOT_FOUND => {
                Err(PollError::Rejected(status))
            }
            _ => Err(PollError::Retry("unexpected HTTP status")),
        }
    }

    async fn job_body(mut response: Response, limit: usize) -> Result<Vec<u8>, PollError> {
        if response
            .content_length()
            .is_some_and(|size| size > limit as u64)
        {
            return Err(PollError::Retry("job response exceeds size limit"));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| PollError::Retry("job response did not complete"))?
        {
            if chunk.len() > limit - bytes.len() {
                return Err(PollError::Retry("job response exceeds size limit"));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    fn open_local(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .custom_flags(OPEN_FILE)
            .open(path)
    }

    fn identity(meta: &Metadata) -> (u64, u64) {
        (meta.dev(), meta.ino())
    }

    fn read_text(file: &mut File, limit: usize) -> Result<String, &'static str> {
        let mut text = Vec::new();
        file.take(limit as u64 + 1)
            .read_to_end(&mut text)
            .map_err(|_| "file read failed")?;
        if text.len() > limit {
            return Err("file exceeds size limit");
        }
        String::from_utf8(text).map_err(|_| "file is not UTF-8")
    }

    struct Reader {
        root: File,
        protected: [(u64, u64); 2],
    }

    impl Reader {
        fn perform(&self, job: &Job, allow_exec: bool) -> Result<String, &'static str> {
            match job.command.as_deref() {
                None if job.timeout_secs.is_none() => self.read(&job.path),
                None => Err("invalid file read job"),
                Some(_) if !allow_exec => Err("command execution is disabled"),
                Some(command) if job.path.is_empty() => {
                    super::exec::run(&self.root, command, job.timeout_secs)
                }
                Some(_) => Err("invalid command job"),
            }
        }

        fn read(&self, path: &str) -> Result<String, &'static str> {
            // Split the original string: Path::components normalizes away
            // empty and internal `.` components before we could reject them.
            let mut parts = path.split('/').peekable();
            if path.len() > PATH_LIMIT
                || parts
                    .clone()
                    .any(|part| part.is_empty() || part.starts_with('.') || part.contains('\0'))
            {
                return Err("file path is not a visible relative path");
            }
            let mut dir = None;
            while let Some(part) = parts.next() {
                let parent = dir.as_ref().unwrap_or(&self.root);
                let name = CString::new(part).map_err(|_| "invalid file path")?;
                if parts.peek().is_some() {
                    dir = Some(open_at(parent, &name, OPEN_DIR)?);
                } else {
                    // This first check avoids opening ordinary FIFOs, sockets
                    // and devices. Check the opened descriptor again because
                    // the directory entry could have changed since fstatat.
                    check_entry(parent, &name)?;
                    let mut file = open_at(parent, &name, OPEN_FILE)?;
                    let before = self.check_file(&file)?;
                    if before.len() > MAX_READ as u64 {
                        return Err("file exceeds size limit");
                    }
                    let text = read_text(&mut file, MAX_READ)?;
                    self.check_file(&file)?;
                    return Ok(text);
                }
            }
            Err("file path is empty")
        }

        fn check_file(&self, file: &File) -> Result<Metadata, &'static str> {
            let meta = file.metadata().map_err(|_| "cannot inspect file")?;
            if !meta.is_file() || meta.nlink() != 1 || self.protected.contains(&identity(&meta)) {
                return Err("file is not an allowed regular file");
            }
            Ok(meta)
        }
    }

    fn check_entry(dir: &File, name: &CString) -> Result<(), &'static str> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: Both descriptors and the C string are valid for the call,
        // and stat points to writable memory of the correct type.
        let rc = unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc != 0 {
            return Err("cannot inspect file");
        }
        // SAFETY: A successful fstatat initialized stat.
        let stat = unsafe { stat.assume_init() };
        if stat.st_mode & libc::S_IFMT != libc::S_IFREG || stat.st_nlink != 1 {
            return Err("file is not an allowed regular file");
        }
        Ok(())
    }

    fn open_at(dir: &File, name: &CString, flags: libc::c_int) -> Result<File, &'static str> {
        // SAFETY: dir and name remain valid for the call. O_CREAT isn't used,
        // so openat takes no mode argument. A returned fd belongs to us.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), libc::O_RDONLY | flags) };
        if fd < 0 {
            return Err("cannot open file path");
        }
        // SAFETY: fd was just opened and is not owned elsewhere.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::fs;
        use std::os::unix::fs::{PermissionsExt, symlink};
        use std::os::unix::net::UnixListener;

        fn reader(path: &Path) -> Reader {
            Reader {
                root: File::open(path).unwrap(),
                protected: [(0, 0); 2],
            }
        }

        #[test]
        fn reads_only_visible_regular_files() {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("root");
            fs::create_dir_all(root.join("nested/.hidden")).unwrap();
            fs::write(tmp.path().join("secret"), "out of scope").unwrap();
            fs::write(root.join("nested/text"), "café").unwrap();
            fs::write(root.join("nested/.hidden/text"), "hidden").unwrap();
            fs::write(root.join(".hidden"), "hidden").unwrap();
            symlink(tmp.path().join("secret"), root.join("link")).unwrap();
            symlink(tmp.path(), root.join("outside")).unwrap();
            symlink(root.join("nested"), root.join("inside")).unwrap();
            fs::hard_link(tmp.path().join("secret"), root.join("hard")).unwrap();
            let socket_path = root.join("socket");
            if socket_path.as_os_str().as_encoded_bytes().len() < 100 {
                // macOS's temporary directory path can exceed the Unix socket limit.
                let _socket = UnixListener::bind(&socket_path).unwrap();
                assert!(reader(&root).read("socket").is_err());
            }
            let fifo = CString::new(root.join("pipe").as_os_str().as_encoded_bytes()).unwrap();
            // SAFETY: fifo is a valid, NUL-terminated path.
            assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
            let reader = reader(&root);
            assert_eq!(reader.read("nested/text"), Ok("café".to_owned()));
            for path in [
                "",
                "..",
                "../secret",
                "/secret",
                "nested/../nested/text",
                "nested//text",
                "nested/./text",
                "nested/text/",
                "nested/te\0xt",
                "nested/.hidden/text",
                ".hidden",
                "link",
                "outside/secret",
                "inside/text",
                "hard",
                "nested",
                "pipe",
            ] {
                assert!(reader.read(path).is_err(), "allowed {path:?}");
            }
        }

        #[test]
        fn pins_root_and_limits_bytes_and_encoding() {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("root");
            fs::create_dir(&root).unwrap();
            fs::write(root.join("edge"), vec![b'x'; MAX_READ]).unwrap();
            fs::write(root.join("beyond"), vec![b'x'; MAX_READ + 1]).unwrap();
            fs::write(root.join("bad"), [0xff]).unwrap();
            let reader = reader(&root);
            fs::rename(&root, tmp.path().join("original")).unwrap();
            fs::create_dir(&root).unwrap();
            fs::write(root.join("edge"), "replacement").unwrap();
            assert_eq!(reader.read("edge").unwrap().len(), MAX_READ);
            assert_eq!(reader.read("beyond"), Err("file exceeds size limit"));
            assert_eq!(reader.read("bad"), Err("file is not UTF-8"));
            let mut file = File::open(tmp.path().join("original/edge")).unwrap();
            assert_eq!(read_text(&mut file, 1), Err("file exceeds size limit"));
        }

        #[test]
        fn checks_transport_and_runner_name() {
            for url in [
                "http://127.1.2.3",
                "http://[::1]:8080",
                "http://localhost:8080",
                "https://example.test",
            ] {
                assert!(endpoints(url, "my-mac").is_ok(), "rejected {url}");
            }
            for url in [
                "http://example.test",
                "http://0.0.0.0",
                "http://[::]",
                "file:///tmp",
                "https://user:pass@example.test",
                "https://example.test/?token=bad",
                "https://example.test/#bad",
            ] {
                assert!(endpoints(url, "my-mac").is_err(), "accepted {url}");
            }
            assert!(endpoints("https://example.test", "../other").is_err());
            let (next, report) = endpoints("https://example.test/base/", "my-mac").unwrap();
            assert_eq!(next.path(), "/base/v1/machine-runner/my-mac/next");
            assert_eq!(report.path(), "/base/v1/machine-runner/my-mac/report");
        }

        #[test]
        fn keeps_credentials_private_and_outside_root() {
            let tmp = tempfile::tempdir().unwrap();
            fs::create_dir(tmp.path().join("root")).unwrap();
            let token_file = tmp.path().join("token");
            fs::write(&token_file, "a".repeat(64)).unwrap();
            let conf = tmp.path().join("config.toml");
            let config = |credential| {
                format!(
                    "url = 'https://example.test'\nname = 'my-mac'\ntoken_file = '{credential}'\nroot = 'root'\n"
                )
            };
            fs::write(&conf, config("token")).unwrap();
            fs::set_permissions(&token_file, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(setup(&conf).is_err());
            fs::set_permissions(&token_file, fs::Permissions::from_mode(0o600)).unwrap();
            let (_, reader, auth) = setup(&conf).unwrap();
            assert!(auth.is_sensitive());
            fs::rename(&token_file, tmp.path().join("root/token")).unwrap();
            assert!(reader.read("token").is_err());
            fs::write(&conf, config("root/token")).unwrap();
            assert!(setup(&conf).is_err());
        }

        #[tokio::test]
        async fn polls_and_reports_a_read() {
            use axum::http::HeaderMap;
            use axum::response::IntoResponse;
            use axum::routing::{get, post};
            use axum::{Json, Router};
            use std::sync::atomic::{AtomicUsize, Ordering};

            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("root");
            fs::create_dir(&root).unwrap();
            fs::write(root.join("text"), "hello").unwrap();
            let token_file = tmp.path().join("token");
            let token = "a".repeat(64);
            fs::write(&token_file, &token).unwrap();
            fs::set_permissions(token_file, fs::Permissions::from_mode(0o600)).unwrap();
            let polls = Arc::new(AtomicUsize::new(0));
            let expected = format!("Bearer {token}");
            let (send, mut received) = tokio::sync::mpsc::channel(1);
            let app = Router::new()
                .route(
                    "/v1/machine-runner/my-mac/next",
                    get(move |headers: HeaderMap| {
                        let polls = polls.clone();
                        let expected = expected.clone();
                        async move {
                            assert_eq!(headers[AUTHORIZATION], expected);
                            assert!(!headers.contains_key(EXEC_HEADER));
                            match polls.fetch_add(1, Ordering::SeqCst) {
                                0 => StatusCode::NO_CONTENT.into_response(),
                                1 => Json(Job {
                                    id: "job-1".into(),
                                    path: "text".into(),
                                    command: None,
                                    timeout_secs: None,
                                })
                                .into_response(),
                                _ => StatusCode::UNAUTHORIZED.into_response(),
                            }
                        }
                    }),
                )
                .route(
                    "/v1/machine-runner/my-mac/report",
                    post(move |headers: HeaderMap, Json(report): Json<Report>| {
                        let send = send.clone();
                        async move {
                            send.send((headers[AUTHORIZATION].clone(), report))
                                .await
                                .unwrap();
                            StatusCode::NO_CONTENT
                        }
                    }),
                );
            let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let path = tmp.path().join("config.toml");
            fs::write(
                &path,
                format!(
                    "url = 'http://{addr}'\nname = 'my-mac'\ntoken_file = 'token'\nroot = 'root'\n"
                ),
            )
            .unwrap();
            let result = tokio::time::timeout(Duration::from_secs(5), run(&path))
                .await
                .unwrap();
            assert!(result.unwrap_err().to_string().contains("401"));
            let (auth, report) = received.try_recv().unwrap();
            assert_eq!(auth, format!("Bearer {token}"));
            assert_eq!(report.id, "job-1");
            assert_eq!(report.result.as_deref(), Ok("hello"));
            server.abort();
        }

        #[tokio::test]
        async fn advertises_opt_in_and_refuses_unsolicited_exec() {
            use axum::{Json, Router, http::HeaderMap, routing::get};

            let app = Router::new().route(
                "/next",
                get(|headers: HeaderMap| async move {
                    let eligible = headers.get(EXEC_HEADER).is_some_and(|value| value == "1");
                    Json(Job {
                        id: if eligible { "enabled" } else { "disabled" }.into(),
                        path: String::new(),
                        // Ensure JSON escaping of a full-length command fits when enabled.
                        command: Some(if eligible {
                            let prefix = "printf executed > marker\n#";
                            format!("{prefix}{}", "\u{1}".repeat(MAX_COMMAND - prefix.len()))
                        } else {
                            "printf executed > marker".into()
                        }),
                        timeout_secs: Some(5),
                    })
                }),
            );
            let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap();
            let url =
                Url::parse(&format!("http://{}/next", listener.local_addr().unwrap())).unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let http = http_client().unwrap();
            let auth = HeaderValue::from_static("Bearer private");
            let tmp = tempfile::tempdir().unwrap();
            let reader = reader(tmp.path());
            let config = "url = 'https://example.test'\nname = 'my-mac'\ntoken_file = 'token'\nroot = 'root'\n";
            let off: Config = toml::from_str(config).unwrap();
            let on: Config = toml::from_str(&format!("{config}allow_exec = true\n")).unwrap();
            for (allow_exec, expected) in [(off.allow_exec, "disabled"), (on.allow_exec, "enabled")]
            {
                let Ok(Some(mut job)) = poll(&http, &url, &auth, allow_exec).await else {
                    panic!("expected command job");
                };
                assert_eq!(job.id, expected);
                if allow_exec {
                    job.path = "text".into();
                    assert_eq!(reader.perform(&job, true), Err("invalid command job"));
                    assert!(!tmp.path().join("marker").exists());
                    job.path.clear();
                    assert!(reader.perform(&job, true).is_ok());
                    assert_eq!(
                        fs::read_to_string(tmp.path().join("marker")).unwrap(),
                        "executed"
                    );
                } else {
                    assert_eq!(
                        reader.perform(&job, false),
                        Err("command execution is disabled")
                    );
                    assert!(!tmp.path().join("marker").exists());
                }
            }
            server.abort();
        }

        #[tokio::test]
        async fn does_not_follow_redirects_and_caps_chunked_jobs() {
            use axum::body::{Body, Bytes};
            use axum::response::Redirect;
            use axum::{Router, routing::get};
            let app =
                Router::new()
                    .route(
                        "/redirect",
                        get(|| async { Redirect::temporary("/too-big") }),
                    )
                    .route(
                        "/too-big",
                        get(|| async {
                            Body::from_stream(futures::stream::iter((0..3).map(|_| {
                                Ok::<_, io::Error>(Bytes::from(vec![b'x'; JOB_LIMIT / 2]))
                            })))
                        }),
                    );
            let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap();
            let url = format!("http://localhost:{}", listener.local_addr().unwrap().port());
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let http = http_client().unwrap();
            let auth = HeaderValue::from_static("Bearer private");
            let response = poll(
                &http,
                &Url::parse(&format!("{url}/redirect")).unwrap(),
                &auth,
                false,
            )
            .await;
            assert!(matches!(
                response,
                Err(PollError::Rejected(StatusCode::TEMPORARY_REDIRECT))
            ));
            let response = poll(
                &http,
                &Url::parse(&format!("{url}/too-big")).unwrap(),
                &auth,
                false,
            )
            .await;
            assert!(matches!(
                response,
                Err(PollError::Retry("job response exceeds size limit"))
            ));
            server.abort();
        }
    }
}
