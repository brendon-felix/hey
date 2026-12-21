//! OAuth credentials are local to the account running hey, including headless hosts.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Write};
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use futures::future::BoxFuture;
use rmcp::transport::auth::{
    AuthError, CredentialRefreshGuard, CredentialStore, StoredCredentials,
};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use url::Url;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

#[derive(Clone)]
pub(super) struct Store {
    root: PathBuf,
    key: String,
}

impl Store {
    pub(super) fn new(name: &str, url: &Url) -> anyhow::Result<Self> {
        Ok(Self::at(
            crate::config::data_dir()?.join("mcp-oauth"),
            name,
            url,
        ))
    }

    fn at(root: PathBuf, name: &str, url: &Url) -> Self {
        // `Url` already canonicalizes host casing, default ports, and dot
        // segments. Fragments are not sent to servers. Keep path, query and
        // userinfo in the digest so distinct server contexts don't share tokens.
        let mut url = url.clone();
        url.set_fragment(None);
        let mut hash = Sha256::new();
        hash.update((name.len() as u64).to_be_bytes());
        hash.update(name);
        hash.update(url.as_str());
        let mut key = String::with_capacity(64);
        for byte in hash.finalize() {
            use std::fmt::Write as _;
            write!(key, "{byte:02x}").expect("writing to String cannot fail");
        }
        Self { root, key }
    }

    fn credential_path(&self) -> PathBuf {
        self.root.join(format!("{}.json", self.key))
    }

    fn lock_path(&self) -> PathBuf {
        self.root.join(format!("{}.lock", self.key))
    }

    fn prepare(&self) -> io::Result<()> {
        if let Some(parent) = self.root.parent() {
            fs::create_dir_all(parent)?;
        }
        #[cfg(unix)]
        let create = fs::DirBuilder::new().mode(0o700).create(&self.root);
        #[cfg(not(unix))]
        let create = fs::create_dir(&self.root);
        match create {
            Ok(()) => (),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error),
        }
        check_private(&fs::symlink_metadata(&self.root)?, true)
    }

    fn open_lock(&self) -> io::Result<File> {
        self.prepare()?;
        // The lock has a stable inode across replacement and clear of the JSON.
        // Never unlink the lock file: another process may still hold it open.
        private_open_options()
            .read(true)
            .write(true)
            .create(true)
            .open(self.lock_path())
            .and_then(check_open_file)
    }

    fn read(&self) -> io::Result<Option<StoredCredentials>> {
        if !self.exists()? {
            return Ok(None);
        }
        let file = match private_open_options()
            .read(true)
            .open(self.credential_path())
        {
            Ok(file) => check_open_file(file)?,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        serde_json::from_reader(io::BufReader::new(file))
            .map(Some)
            .map_err(|_| ErrorKind::InvalidData.into())
    }

    fn write(&self, credentials: StoredCredentials) -> io::Result<()> {
        self.prepare()?;
        // Unlike the general atomic-write helper, NamedTempFile creates a
        // unique sibling with owner-only permissions on Unix before any write.
        let mut temporary = tempfile::NamedTempFile::new_in(&self.root)?;
        serde_json::to_writer(&mut temporary, &credentials)
            .map_err(|error| error.io_error_kind().unwrap_or(ErrorKind::InvalidData))?;
        temporary.flush()?;
        temporary.as_file().sync_all()?;
        temporary
            .persist(self.credential_path())
            .map_err(|error| error.error)?;
        self.sync_directory()
    }

    fn remove(&self) -> io::Result<()> {
        if !self.exists()? {
            return Ok(());
        }
        match fs::remove_file(self.credential_path()) {
            Ok(()) => self.sync_directory(),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn exists(&self) -> io::Result<bool> {
        match fs::symlink_metadata(&self.root) {
            Ok(metadata) => check_private(&metadata, true).map(|()| true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn sync_directory(&self) -> io::Result<()> {
        #[cfg(unix)]
        File::open(&self.root)?.sync_all()?;
        Ok(())
    }
}

fn private_open_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    options
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    options
}

fn check_open_file(file: File) -> io::Result<File> {
    check_private(&file.metadata()?, false)?;
    Ok(file)
}

fn check_private(metadata: &fs::Metadata, directory: bool) -> io::Result<()> {
    let expected_type = if directory {
        metadata.is_dir()
    } else {
        metadata.is_file()
    };
    if !expected_type {
        return Err(ErrorKind::PermissionDenied.into());
    }
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no preconditions.
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
            return Err(ErrorKind::PermissionDenied.into());
        }
    }
    #[cfg(windows)]
    {
        // Files inherit the ACL of the account's data directory. Don't follow
        // junctions or other reparse points out of that directory.
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(ErrorKind::PermissionDenied.into());
        }
    }
    Ok(())
}

fn store_error(operation: &str, error: impl Into<io::Error>) -> AuthError {
    // Do not surface serde errors (which may quote credential values), paths,
    // or the configuration name and URL.
    let kind = error.into().kind();
    AuthError::CredentialStoreError(format!("{operation}: {kind}"))
}

async fn in_worker<T: Send + 'static>(
    operation: &'static str,
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, AuthError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| store_error(operation, ErrorKind::Other))?
        .map_err(|error| store_error(operation, error))
}

// rmcp defines the trait with async_trait; spell out its boxed futures here
// rather than requiring the proc macro as a separate direct dependency.
impl CredentialStore for Store {
    fn load<'a, 'f>(&'a self) -> BoxFuture<'f, Result<Option<StoredCredentials>, AuthError>>
    where
        'a: 'f,
        Self: 'f,
    {
        let store = self.clone();
        Box::pin(in_worker("read credentials", move || store.read()))
    }

    fn save<'a, 'f>(
        &'a self,
        credentials: StoredCredentials,
    ) -> BoxFuture<'f, Result<(), AuthError>>
    where
        'a: 'f,
        Self: 'f,
    {
        // Don't detach a mutation to a worker: cancellation could otherwise
        // release the caller's refresh guard before the write publishes.
        Box::pin(async move {
            self.write(credentials)
                .map_err(|error| store_error("save credentials", error))
        })
    }

    fn clear<'a, 'f>(&'a self) -> BoxFuture<'f, Result<(), AuthError>>
    where
        'a: 'f,
        Self: 'f,
    {
        Box::pin(async move {
            self.remove()
                .map_err(|error| store_error("clear credentials", error))
        })
    }

    fn acquire_refresh_guard<'a, 'f>(
        &'a self,
    ) -> BoxFuture<'f, Result<Option<CredentialRefreshGuard>, AuthError>>
    where
        'a: 'f,
        Self: 'f,
    {
        let store = self.clone();
        Box::pin(async move {
            let file = in_worker("open refresh lock", move || store.open_lock()).await?;
            loop {
                match file.try_lock() {
                    Ok(()) => return Ok(Some(CredentialRefreshGuard::new(file))),
                    // A nonblocking wait lets cancellation drop the open file
                    // immediately, rather than leaving a blocked worker behind.
                    Err(TryLockError::WouldBlock) => {
                        tokio::time::sleep(Duration::from_millis(50)).await
                    }
                    Err(TryLockError::Error(error)) if error.kind() == ErrorKind::Interrupted => (),
                    Err(TryLockError::Error(error)) => {
                        return Err(store_error("lock refresh", error));
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(dir: &Path) -> Store {
        Store::at(
            dir.join("mcp-oauth"),
            "server",
            &Url::parse("https://example.com/mcp").unwrap(),
        )
    }

    #[test]
    fn normalizes_without_merging_distinct_servers() {
        let key = |name, url| Store::at(PathBuf::new(), name, &Url::parse(url).unwrap()).key;
        let canonical = key("server", "https://example.com/mcp?a=1");
        assert_eq!(
            canonical,
            key(
                "server",
                "HTTPS://EXAMPLE.COM:443/other/../mcp?a=1#fragment"
            )
        );
        assert_ne!(canonical, key("other", "https://example.com/mcp?a=1"));
        for url in [
            "https://other.example.com/mcp?a=1",
            "https://example.com/mcp?a=2",
            "https://example.com/mcp/?a=1",
            "https://example.com:8443/mcp?a=1",
        ] {
            assert_ne!(canonical, key("server", url));
        }
    }

    #[tokio::test]
    async fn saves_replaces_and_clears_across_store_instances() {
        let dir = tempfile::tempdir().unwrap();
        let writer = store(dir.path());
        let reader = store(dir.path());
        assert!(reader.load().await.unwrap().is_none());
        reader.clear().await.unwrap();

        let mut credentials: StoredCredentials = serde_json::from_value(serde_json::json!({
            "client_id": "client",
            "token_response": {"access_token": "secret-access", "refresh_token": "secret-refresh", "token_type": "bearer"},
            "granted_scopes": ["tools"],
            "token_received_at": 23,
            "issuer": "https://issuer.example.com",
        })).unwrap();
        for received_at in [23, 24] {
            credentials.token_received_at = Some(received_at);
            let guard = writer.acquire_refresh_guard().await.unwrap().unwrap();
            writer.save(credentials.clone()).await.unwrap();
            let reloaded = reader.load().await.unwrap().unwrap();
            assert_eq!(
                serde_json::to_value(reloaded).unwrap(),
                serde_json::to_value(&credentials).unwrap()
            );
            drop(guard);
        }
        assert_eq!(fs::read_dir(&writer.root).unwrap().count(), 2);
        writer.clear().await.unwrap();
        assert!(writer.lock_path().exists());
        assert!(reader.load().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn corrupt_data_is_a_redacted_store_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        store.prepare().unwrap();
        let mut bad = private_open_options()
            .write(true)
            .create_new(true)
            .open(store.credential_path())
            .unwrap();
        bad.write_all(br#"{"client_id":"client","token_response":"secret-do-not-log"}"#)
            .unwrap();
        drop(bad);
        let error = store.load().await.unwrap_err();
        assert!(matches!(error, AuthError::CredentialStoreError(_)));
        assert!(!format!("{error:?} {error}").contains("secret-do-not-log"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn owner_only_modes_and_no_symlink_credentials() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        let _guard = store.acquire_refresh_guard().await.unwrap().unwrap();
        store
            .save(StoredCredentials::new("client".into(), None, vec![], None))
            .await
            .unwrap();
        let mode = |path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(store.root.clone()), 0o700);
        assert_eq!(mode(store.credential_path()), 0o600);
        assert_eq!(mode(store.lock_path()), 0o600);
        let other = dir.path().join("other.json");
        fs::rename(store.credential_path(), &other).unwrap();
        symlink(&other, store.credential_path()).unwrap();
        assert!(matches!(
            store.load().await,
            Err(AuthError::CredentialStoreError(_))
        ));
    }

    #[tokio::test]
    async fn refresh_guard_serializes_same_identity_and_releases_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let a = store(dir.path());
        let b = store(dir.path());
        let other = Store::at(
            a.root.clone(),
            "other",
            &Url::parse("https://example.com/mcp").unwrap(),
        );
        let guard = a.acquire_refresh_guard().await.unwrap().unwrap();
        let _other_guard = other.acquire_refresh_guard().await.unwrap().unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(25), b.acquire_refresh_guard())
                .await
                .is_err()
        );
        drop(guard);
        assert!(
            tokio::time::timeout(Duration::from_secs(2), b.acquire_refresh_guard())
                .await
                .unwrap()
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn refresh_lock_probe() {
        let Some(dir) = std::env::var_os("HEY_TEST_OAUTH_LOCK_DIR") else {
            return;
        };
        let lock = store(Path::new(&dir)).open_lock().unwrap();
        match std::env::var("HEY_TEST_OAUTH_LOCK_EXPECT")
            .unwrap()
            .as_str()
        {
            "locked" => assert!(matches!(lock.try_lock(), Err(TryLockError::WouldBlock))),
            "free" => lock.try_lock().unwrap(),
            _ => panic!("invalid test lock expectation"),
        }
    }

    #[tokio::test]
    async fn refresh_lock_is_visible_across_processes() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        let probe = |expected| {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "mcp::oauth::store::tests::refresh_lock_probe"])
                .env("HEY_TEST_OAUTH_LOCK_DIR", dir.path())
                .env("HEY_TEST_OAUTH_LOCK_EXPECT", expected)
                .output()
                .unwrap();
            let output = String::from_utf8_lossy(&output.stdout);
            assert!(output.contains("1 passed"), "{output}");
        };
        let guard = store.acquire_refresh_guard().await.unwrap().unwrap();
        probe("locked");
        drop(guard);
        probe("free");
    }
}
