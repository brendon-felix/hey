//! Windows-only transport for a detached worker. No network listener.

use std::fs;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, LocalFree, SetHandleInformation};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;

const PREFIX: &str = r"\\.\pipe\hey-local-";

#[derive(Deserialize, Serialize)]
struct Endpoint {
    pipe: String,
}

pub(super) fn read_endpoint(path: &Path) -> Result<Option<PathBuf>> {
    let contents = match fs::read(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
    };
    let endpoint: Endpoint =
        serde_json::from_slice(&contents).context("invalid local worker endpoint")?;
    ensure!(
        endpoint.pipe.strip_prefix(PREFIX).is_some_and(|suffix| {
            suffix.len() == 32 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
        }),
        "invalid local worker pipe name"
    );
    Ok(Some(endpoint.pipe.into()))
}

pub(super) fn detach(command: &mut Command) -> io::Result<()> {
    // CreateProcess inherits more than the explicitly redirected child stdio.
    // If a script captured our output, an extra copy in the detached worker
    // would keep that script waiting for EOF even after this process exits.
    // SAFETY: these are borrowed standard handles; we only change inheritance
    // on pipes, and do not close them or change I/O in this process.
    unsafe {
        for stream in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            let handle = GetStdHandle(stream);
            if GetFileType(handle) == FILE_TYPE_PIPE
                && SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
    }
    // A private, hidden console keeps this worker independent of the caller's
    // terminal and lets ordinary tool children inherit a console without
    // Windows allocating a visible one for each child.
    command.creation_flags(crate::sh::CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    Ok(())
}

pub(super) struct Listener {
    name: String,
    next: NamedPipeServer,
}

impl Listener {
    pub(super) fn publish(path: &Path) -> Result<Self> {
        // A fresh name on every launch prevents stale discovery data from
        // pointing at a different legitimate worker.
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|error| anyhow!("cannot name worker pipe: {error}"))?;
        let name = format!("{PREFIX}{:032x}", u128::from_ne_bytes(nonce));
        let next = create(&name, true).context("cannot create the private local worker pipe")?;
        let data = serde_json::to_vec(&Endpoint { pipe: name.clone() })?;
        crate::fsio::write_atomic(path, data).context("cannot publish the local worker pipe")?;
        Ok(Self { name, next })
    }
}

impl axum::serve::Listener for Listener {
    type Io = NamedPipeServer;
    type Addr = ();

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.next.connect().await {
                Ok(()) => loop {
                    match create(&self.name, false) {
                        Ok(next) => return (std::mem::replace(&mut self.next, next), ()),
                        Err(error) => {
                            tracing::warn!(%error, "cannot create the next local worker pipe instance");
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                },
                Err(error) => {
                    tracing::debug!(%error, "local worker pipe connect failed");
                    _ = self.next.disconnect();
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(())
    }
}

struct Descriptor(PSECURITY_DESCRIPTOR);

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: the conversion API allocated this descriptor with LocalAlloc.
        unsafe { LocalFree(self.0) };
    }
}

fn create(name: &str, first: bool) -> io::Result<NamedPipeServer> {
    // Do not use the default pipe ACL, which grants access to other accounts.
    // OW is the object's owner (the account that created the pipe).
    let sddl: Vec<u16> = "D:P(A;;GA;;;OW)\0".encode_utf16().collect();
    let mut raw = std::ptr::null_mut();
    // SAFETY: sddl is NUL terminated and raw is a valid out pointer.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut raw,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let descriptor = Descriptor(raw);
    let mut security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    // SAFETY: the initialized security attributes and descriptor remain valid
    // for the duration of CreateNamedPipe; the returned handle isn't inherited.
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, (&raw mut security).cast())
    }
}
