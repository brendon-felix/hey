//! One detached host per conversation store, reached over a private local endpoint.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep};

use crate::{client::Client, config::Config, host::Host, preamble::Hosting, server};

#[cfg(windows)]
#[path = "local_worker_pipe.rs"]
mod pipe;

struct Store {
    root: PathBuf,
    private: PathBuf,
}

impl Store {
    fn new(config: &Config) -> Result<Self> {
        let root = config.sessions.dir()?;
        fs::create_dir_all(&root)
            .with_context(|| format!("cannot create conversation store {}", root.display()))?;
        let root = root.canonicalize()?;
        Ok(Self {
            private: root.join(".worker"),
            root,
        })
    }

    fn lock(&self) -> Result<Option<File>> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join(".host.lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    #[cfg(unix)]
    fn prepare(&self) -> Result<()> {
        match fs::DirBuilder::new().mode(0o700).create(&self.private) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.into()),
        }
        let dir = fs::symlink_metadata(&self.private)?;
        // SAFETY: geteuid has no arguments or preconditions.
        if !dir.is_dir() || dir.uid() != unsafe { libc::geteuid() } || dir.mode() & 0o077 != 0 {
            bail!(
                "{} must be a private directory owned by you (mode 0700)",
                self.private.display()
            );
        }
        Ok(())
    }

    #[cfg(windows)]
    fn prepare(&self) -> Result<()> {
        fs::create_dir_all(&self.private)?;
        let meta = fs::symlink_metadata(&self.private)?;
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        anyhow::ensure!(
            meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "{} must be a regular directory, not a reparse point",
            self.private.display()
        );
        Ok(())
    }

    fn endpoint_file(&self) -> PathBuf {
        self.private.join(if cfg!(windows) {
            "endpoint.json"
        } else {
            "agent.sock"
        })
    }

    fn client(&self, config: &Config) -> Result<Option<Client>> {
        #[cfg(unix)]
        let endpoint = self.endpoint_file();
        #[cfg(windows)]
        let Some(endpoint) = pipe::read_endpoint(&self.endpoint_file())? else {
            return Ok(None);
        };
        Ok(Some(Client::local(&endpoint, config)?))
    }

    async fn ready(&self, config: &Config) -> Result<Option<Client>> {
        let Some(client) = self.client(config)? else {
            return Ok(None);
        };
        let Some(actual) = client.local_profile().await? else {
            return Ok(None);
        };
        verify_profile(actual, config)?;
        Ok(Some(client))
    }
}

/// The network server and the local worker must not write the same store.
pub fn lock_host(config: &Config) -> Result<File> {
    Store::new(config)?.lock()?.context(
        "another hey host is already using this conversation store; stop it first or set a different sessions.dir",
    )
}

fn profile(config: &Config) -> Result<Option<String>> {
    config
        .file
        .as_ref()
        .map(|file| {
            let path = std::path::absolute(file)?;
            Ok(path.canonicalize().unwrap_or(path).display().to_string())
        })
        .transpose()
}

fn verify_profile(actual: Option<String>, config: &Config) -> Result<()> {
    if actual != profile(config)? {
        bail!(
            "the local worker is using {}; use its config, stop it with --stop-local, or set a different sessions.dir",
            actual.as_deref().unwrap_or("the default config")
        );
    }
    Ok(())
}

pub async fn connect(config: &Config, config_path: Option<&Path>) -> Result<Client> {
    let store = Store::new(config)?;
    store.prepare()?;
    if let Some(client) = store.ready(config).await? {
        return Ok(client);
    }

    let log_path = store.private.join("startup.log");
    // Only the child takes the lifetime lock. Concurrent launches may spawn
    // two children; only one can touch the socket or open the Host.
    let exe = std::env::current_exe()?;
    let mut launch = if cfg!(target_os = "linux")
        && std::env::var_os("INVOCATION_ID").is_some()
        && (std::env::var_os("XDG_RUNTIME_DIR").is_some()
            || std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some())
        && let Ok(systemd_run) = which::which("systemd-run")
    {
        // A systemd timer's service kills its entire cgroup on exit, even
        // a child that called setsid. A transient user scope keeps the
        // caller's environment and cwd, but outlives that service.
        let mut launch = Command::new(systemd_run);
        launch.args(["--user", "--scope", "--quiet", "--"]).arg(exe);
        launch
    } else {
        Command::new(exe)
    };
    launch.arg("--local-worker");
    if let Some(path) = config_path {
        launch.arg("--config").arg(path);
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;
    launch
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    #[cfg(windows)]
    pipe::detach(&mut launch)
        .context("cannot detach the local hey worker from its standard pipes")?;
    // SAFETY: the only operation after fork is the async-signal-safe setsid.
    #[cfg(unix)]
    unsafe {
        launch.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = launch
        .spawn()
        .context("cannot launch the local hey worker")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(client) = store.ready(config).await? {
            return Ok(client);
        }
        if Instant::now() >= deadline {
            bail!(
                "the local worker did not become ready; see {} (another hey host may already use this store)",
                log_path.display()
            );
        }
        child.try_wait()?;
        sleep(Duration::from_millis(50)).await;
    }
}

pub async fn stop(config: &Config) -> Result<()> {
    let store = Store::new(config)?;
    if !store.private.exists() || store.lock()?.is_some() {
        return Ok(());
    }
    store.prepare()?;
    let client = store
        .ready(config)
        .await?
        .context("no local worker is ready for this store")?;
    client.stop_local().await?;
    // Wait until checkpoints and run recovery are written and the endpoint is removed.
    let deadline = Instant::now() + Duration::from_secs(25);
    while store.lock()?.is_none() {
        if Instant::now() >= deadline {
            bail!("the local worker is still shutting down");
        }
        sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

pub async fn run(config: &Config) -> Result<()> {
    let store = Store::new(config)?;
    let Some(_lock) = store.lock()? else {
        return Ok(());
    };
    store.prepare()?;
    let endpoint = store.endpoint_file();
    match fs::remove_file(&endpoint) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    let host = Arc::new(Host::new(config, Hosting::Background).await?);
    host.start_maintenance(config.sessions.auto_retention);
    #[cfg(unix)]
    let listener = UnixListener::bind(&endpoint)
        .with_context(|| format!("cannot bind local worker socket {}", endpoint.display()))?;
    #[cfg(windows)]
    let listener = pipe::Listener::publish(&endpoint)?;
    // Keep the worker alive without a terminal, with the same recovery as --serve.
    tokio::spawn({
        let host = host.clone();
        async move { host.resume_interrupted().await }
    });
    let stop = Arc::new(Notify::new());
    let stopping = async {
        let stopped = tokio::select! {
            stopped = crate::shutdown() => stopped,
            _ = stop.notified() => Ok(()),
        };
        host.wind_down(Duration::from_secs(20)).await;
        stopped
    };
    let served = tokio::select! {
        served = server::local(listener, host.clone(), profile(config)?, stop.clone()) => {
            host.wind_down(Duration::from_secs(20)).await;
            served
        }
        stopped = stopping => stopped,
    };
    fs::remove_file(&endpoint)?;
    served
}
