//! Handle-relative filesystem access for a Windows runner.

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{null, null_mut};

use anyhow::{Result, anyhow, ensure};
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT,
    FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_NO_TOKEN, HANDLE, INVALID_HANDLE_VALUE, LocalFree, RtlNtStatusToDosError, UNICODE_STRING,
};
use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
    GetTokenInformation, INHERIT_ONLY_ACE, IsValidAcl, IsValidSid, IsWellKnownSid,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_MAX_SID_SIZE, TOKEN_QUERY,
    TOKEN_USER, TokenUser, WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_NAME_NORMALIZED,
    FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_READ, FILE_TRAVERSE, FILE_TYPE_DISK,
    FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx, GetFileType,
    GetFinalPathNameByHandleW, GetVolumeNameForVolumeMountPointW, OPEN_EXISTING, READ_CONTROL,
    SYNCHRONIZE, VOLUME_NAME_DOS, VOLUME_NAME_NONE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken,
};

use super::{MAX_READ, PATH_LIMIT, read_text};

// Native constants from winternl.h / winnt.h not exported by windows-sys.
const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const OBJ_DONT_REPARSE: u32 = 0x1000;
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_DENIED_ACE_TYPE: u8 = 1;

// No delete share: an ordinary rename/delete cannot move an open component.
// No write share: existing data writers prevent the open (and new ones fail),
// including writers that could set a reparse point on a pinned directory.
// Directory handles do not need to be reopened to access their children.
const SHARE_MODE: u32 = FILE_SHARE_READ;

pub(super) struct Reader {
    root_dirs: Vec<File>,
    root_path: PathBuf,
    protected: [Identity; 2],
    // Keep the protected IDs live, and keep the credential's ancestors pinned.
    _config: File,
    _token: File,
    _token_dirs: Vec<File>,
}

pub(super) fn open_local(path: &Path) -> io::Result<File> {
    let (dirs, name) = local_walk(path, true)?;
    open_child(last_dir(&dirs), &name, Entry::File, false)
}

pub(super) fn open_workspace(
    root_path: &Path,
    token_path: &Path,
    config_file: &File,
) -> Result<(Reader, File)> {
    let (root_dirs, _) = local_walk(root_path, false)
        .map_err(|_| anyhow!("cannot open runner root directory on a local Windows volume"))?;
    let root = last_dir(&root_dirs);
    let cwd = exec_path(root).map_err(|_| anyhow!("cannot resolve runner root directory"))?;
    let root_id = identity(root).map_err(|_| anyhow!("cannot identify runner root directory"))?;
    let config_id = identity(config_file).map_err(|_| anyhow!("cannot identify runner config"))?;

    let (token_dirs, name) = local_walk(token_path, true)
        .map_err(|_| anyhow!("cannot open runner credential on a local Windows volume"))?;
    for dir in &token_dirs {
        let id = identity(dir).map_err(|_| anyhow!("cannot inspect runner credential location"))?;
        ensure!(
            id != root_id,
            "runner credential must be outside the read root"
        );
    }
    let token = open_child(last_dir(&token_dirs), &name, Entry::Token, false)
        .map_err(|_| anyhow!("cannot open runner credential"))?;
    let token_id = identity(&token).map_err(|_| anyhow!("cannot identify runner credential"))?;
    ensure!(
        token_id != config_id,
        "runner credential must be separate from config"
    );
    ensure!(
        private_token(&token).unwrap_or(false),
        "runner credential must be owned by the runner account with a private Windows DACL"
    );
    let reader = Reader {
        root_dirs,
        root_path: cwd,
        protected: [config_id, token_id],
        _config: config_file
            .try_clone()
            .map_err(|_| anyhow!("cannot pin runner config"))?,
        _token: token
            .try_clone()
            .map_err(|_| anyhow!("cannot pin runner credential"))?,
        _token_dirs: token_dirs,
    };
    Ok((reader, token))
}

impl Reader {
    pub(super) fn root_path(&self) -> &Path {
        &self.root_path
    }

    pub(super) fn read(&self, path: &str) -> Result<String, &'static str> {
        let mut parts = job_parts(path).ok_or("file path is not a visible relative path")?;
        let mut dirs = Vec::new();
        while let Some(name) = parts.next() {
            let parent = dirs.last().unwrap_or_else(|| last_dir(&self.root_dirs));
            if parts.peek().is_some() {
                let dir = open_child(parent, &name, Entry::Directory, true)
                    .map_err(|_| "cannot open file path")?;
                dirs.push(dir);
            } else {
                let mut file = open_child(parent, &name, Entry::File, true)
                    .map_err(|_| "file is not an allowed regular file")?;
                let meta = self.check_read_file(&file)?;
                let len = (u64::from(meta.nFileSizeHigh) << 32) | u64::from(meta.nFileSizeLow);
                if len > MAX_READ as u64 {
                    return Err("file exceeds size limit");
                }
                let text = read_text(&mut file, MAX_READ)?;
                self.check_read_file(&file)?;
                for dir in &dirs {
                    inspect(dir, Entry::Directory, true).map_err(|_| "cannot inspect file path")?;
                }
                return Ok(text);
            }
        }
        Err("file path is empty")
    }

    fn check_read_file(&self, file: &File) -> Result<BY_HANDLE_FILE_INFORMATION, &'static str> {
        let info =
            inspect(file, Entry::File, true).map_err(|_| "file is not an allowed regular file")?;
        let id = identity(file).map_err(|_| "cannot inspect file")?;
        if self.protected.contains(&id) {
            return Err("file is not an allowed regular file");
        }
        Ok(info)
    }
}

fn job_parts(path: &str) -> Option<std::iter::Peekable<std::vec::IntoIter<Vec<u16>>>> {
    if path.len() > PATH_LIMIT {
        return None;
    }
    // Don't use Path::components: on Windows it also splits backslashes and
    // normalizes away components the broker has no authority to name.
    path.split('/')
        .map(|name| {
            let name: Vec<_> = name.encode_utf16().collect();
            valid_component(&name, true).then_some(name)
        })
        .collect::<Option<Vec<_>>>()
        .map(|parts| parts.into_iter().peekable())
}

fn valid_component(name: &[u16], visible: bool) -> bool {
    if name.is_empty()
        || name.len() > 255
        || (visible && name[0] == u16::from(b'.'))
        || matches!(name.last(), Some(0x20 | 0x2e))
        || name.iter().any(|&unit| {
            matches!(
                unit,
                0..=0x1f | 0x7f | 0x22 | 0x2a | 0x2f | 0x3a | 0x3c | 0x3e | 0x3f | 0x5c | 0x7c
            )
        })
    {
        return false;
    }
    // Reserved even with an extension, and Win32 also accepts superscript 1–3
    // for COM/LPT. Trim spaces before the extension for the device-name test.
    let stem = name
        .split(|&unit| unit == u16::from(b'.'))
        .next()
        .unwrap_or_default();
    let stem = &stem[..stem
        .iter()
        .rposition(|&unit| unit != u16::from(b' '))
        .map_or(0, |i| i + 1)];
    let upper = |unit: u16| match unit {
        0x61..=0x7a => unit - 0x20,
        _ => unit,
    };
    let equals = |wide: &[u16], ascii: &[u8]| {
        wide.len() == ascii.len()
            && wide
                .iter()
                .zip(ascii)
                .all(|(&w, &a)| upper(w) == u16::from(a))
    };
    ![
        b"CON".as_slice(),
        b"PRN",
        b"AUX",
        b"NUL",
        b"CONIN$",
        b"CONOUT$",
        b"CLOCK$",
    ]
    .iter()
    .any(|device| equals(stem, device))
        && !(stem.len() == 4
            && (equals(&stem[..3], b"COM") || equals(&stem[..3], b"LPT"))
            && matches!(stem[3], 0x30..=0x39 | 0x00b9 | 0x00b2 | 0x00b3))
}

fn invalid_path() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid Windows runner path")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Entry {
    Directory,
    File,
    Token,
}

fn last_dir(dirs: &[File]) -> &File {
    dirs.last()
        .expect("directory walk always includes the volume root")
}

fn local_walk(path: &Path, file: bool) -> io::Result<(Vec<File>, Vec<u16>)> {
    if path.as_os_str().is_empty() {
        return Err(invalid_path());
    }
    let absolute;
    let path = if path.is_absolute() {
        path
    } else {
        if matches!(
            path.components().next(),
            Some(Component::Prefix(_) | Component::RootDir)
        ) {
            return Err(invalid_path()); // Ambiguous drive-relative paths.
        }
        absolute = std::env::current_dir()?.join(path);
        &absolute
    };
    let mut parts = path.components().peekable();
    let drive = match parts.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive,
            _ => return Err(invalid_path()), // No UNC, device, or arbitrary verbatim namespaces.
        },
        _ => return Err(invalid_path()),
    };
    if parts.next() != Some(Component::RootDir) {
        return Err(invalid_path());
    }
    let mut dirs = vec![open_volume(drive)?];
    while let Some(part) = parts.next() {
        match part {
            Component::Normal(name) => {
                let name: Vec<_> = name.encode_wide().collect();
                if !valid_component(&name, false) {
                    return Err(invalid_path());
                }
                if file && parts.peek().is_none() {
                    return Ok((dirs, name));
                }
                let child = open_child(last_dir(&dirs), &name, Entry::Directory, false)?;
                dirs.push(child);
            }
            // Go up only after opening and checking any component this backs
            // out of. Lexical normalization could silently skip a reparse point.
            Component::ParentDir if dirs.len() > 1 => {
                dirs.pop();
            }
            Component::CurDir => {}
            _ => return Err(invalid_path()),
        }
    }
    if file {
        Err(invalid_path())
    } else {
        Ok((dirs, Vec::new()))
    }
}

fn open_volume(drive: u8) -> io::Result<File> {
    let drive_root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
    let mut volume = [0u16; 64];
    // SAFETY: drive_root is NUL terminated; volume is a writable UTF-16 buffer.
    if unsafe {
        GetVolumeNameForVolumeMountPointW(
            drive_root.as_ptr(),
            volume.as_mut_ptr(),
            volume.len() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // Open the local volume GUID root, not a requester-supplied DOS device or
    // a drive mapping that could change between resolution and this open.
    // SAFETY: volume is NUL terminated on success; no inheritable attributes.
    let handle = unsafe {
        CreateFileW(
            volume.as_ptr(),
            FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            SHARE_MODE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateFileW just returned this owned handle.
    let file = unsafe { File::from_raw_handle(handle) };
    inspect(&file, Entry::Directory, false)?;
    Ok(file)
}

fn open_child(parent: &File, name: &[u16], entry: Entry, visible: bool) -> io::Result<File> {
    // Every call site has verified this is exactly one ordinary component.
    // NtCreateFile is the Windows counterpart to openat; joining strings and
    // reopening full paths with CreateFileW would not pin intermediate lookups.
    let bytes = std::mem::size_of_val(name) as u16;
    let name = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: name.as_ptr().cast_mut(),
    };
    let attrs = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        SecurityDescriptor: null(),
        SecurityQualityOfService: null(),
    };
    let (rights, options) = match entry {
        Entry::Directory => (FILE_TRAVERSE, FILE_DIRECTORY_FILE),
        Entry::File => (FILE_READ_DATA, FILE_NON_DIRECTORY_FILE),
        Entry::Token => (FILE_READ_DATA | READ_CONTROL, FILE_NON_DIRECTORY_FILE),
    };
    let mut handle = null_mut();
    let mut status_block = IO_STATUS_BLOCK::default();
    // SAFETY: the live directory, single-component name and output buffers
    // remain valid throughout the synchronous call. The open never creates.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            rights | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            &attrs,
            &mut status_block,
            null(),
            0,
            SHARE_MODE,
            FILE_OPEN,
            options | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        )
    };
    if status < 0 {
        // SAFETY: this conversion accepts any NTSTATUS value.
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ));
    }
    // SAFETY: the successful call returned a new, non-inheritable handle.
    let file = unsafe { File::from_raw_handle(handle) };
    inspect(&file, entry, visible)?;
    Ok(file)
}

fn inspect(file: &File, entry: Entry, visible: bool) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file owns a live handle.
    if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK {
        return Err(invalid_path());
    }
    // SAFETY: the handle is live and info is writable and correctly sized.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let attrs = info.dwFileAttributes;
    if attrs & (FILE_ATTRIBUTE_DEVICE | FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || (attrs & FILE_ATTRIBUTE_DIRECTORY != 0) != (entry == Entry::Directory)
        || (entry != Entry::Directory && info.nNumberOfLinks != 1)
    {
        return Err(invalid_path());
    }
    if visible {
        if attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0 {
            return Err(invalid_path());
        }
        // An 8.3 alias may not start with a dot even when the real name does.
        let name = final_path(file, VOLUME_NAME_NONE)?;
        let basename = name
            .rsplit(|&unit| unit == u16::from(b'\\'))
            .next()
            .unwrap_or_default();
        if !valid_component(basename, true) {
            return Err(invalid_path());
        }
    }
    Ok(info)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity(u64, [u8; 16]);

fn identity(file: &File) -> io::Result<Identity> {
    let mut info = FILE_ID_INFO::default();
    // SAFETY: the FileIdInfo class writes a FILE_ID_INFO to this live buffer.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(Identity(info.VolumeSerialNumber, info.FileId.Identifier))
}

fn final_path(file: &File, volume: u32) -> io::Result<Vec<u16>> {
    let mut name = vec![0u16; 260];
    loop {
        // SAFETY: the handle is live and name has the advertised writable size.
        let size = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                name.as_mut_ptr(),
                name.len() as u32,
                FILE_NAME_NORMALIZED | volume,
            )
        } as usize;
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        if size < name.len() {
            name.truncate(size);
            return Ok(name);
        }
        if size > 32768 {
            return Err(invalid_path());
        }
        name.resize(size + 1, 0);
    }
}

fn exec_path(root: &File) -> io::Result<PathBuf> {
    let name = final_path(root, VOLUME_NAME_DOS)?;
    let prefix = [0x5c, 0x5c, 0x3f, 0x5c]; // \\?\
    let plain = name.strip_prefix(&prefix).ok_or_else(invalid_path)?;
    // Only strip the verbatim marker when it cannot change the path's meaning.
    let path = PathBuf::from(OsString::from_wide(plain));
    let mut parts = path.components();
    if !matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        || parts.next() != Some(Component::RootDir)
        || !parts.all(|part| matches!(part, Component::Normal(name) if valid_component(&name.encode_wide().collect::<Vec<_>>(), false)))
    {
        return Err(invalid_path());
    }
    Ok(path)
}

struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: GetSecurityInfo allocated this descriptor with LocalAlloc.
            unsafe { LocalFree(self.0) };
        }
    }
}

fn private_token(file: &File) -> io::Result<bool> {
    let mut owner = null_mut();
    let mut dacl = null_mut();
    let mut descriptor = SecurityDescriptor(null_mut());
    // SAFETY: all requested outputs are valid; the owner and ACL borrow the
    // descriptor, which remains alive while they are inspected.
    let result = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut descriptor.0,
        )
    };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    let token = effective_token()?;
    // TOKEN_USER contains a SID pointer into this buffer. Use pointer-aligned storage.
    let mut user = [0usize;
        (size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<usize>())];
    let mut size = 0;
    // SAFETY: user is an appropriately aligned and sized writable buffer.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut size,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: success initialized a TOKEN_USER; user and descriptor are live.
    let user_sid = unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    // SAFETY: owner and dacl are null or are borrowed from the live descriptor.
    Ok(unsafe {
        !owner.is_null()
            && IsValidSid(owner) != 0
            && EqualSid(owner, user_sid) != 0
            && private_dacl(dacl, owner)
    })
}

fn effective_token() -> io::Result<OwnedHandle> {
    let mut token: HANDLE = null_mut();
    // SAFETY: the pseudohandles are valid and token points to writable memory.
    if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) } == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_NO_TOKEN as i32) {
            return Err(error);
        }
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    // SAFETY: the successful call returned an owned token handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

// SAFETY: dacl must be null or point to a live ACL, and owner to a valid SID.
unsafe fn private_dacl(dacl: *const ACL, owner: PSID) -> bool {
    // A null DACL grants everyone access. Unknown or compound allow ACEs are
    // deliberately not interpreted. Other trustees may not have any allows.
    // SAFETY: the caller supplies pointers into a live security descriptor;
    // GetAce bounds the entry in the ACL and we bound the SID in the entry.
    unsafe {
        if dacl.is_null() || IsValidAcl(dacl) == 0 {
            return false;
        }
        for i in 0..u32::from((*dacl).AceCount) {
            let mut raw = null_mut();
            if GetAce(dacl, i, &mut raw) == 0 || raw.is_null() {
                return false;
            }
            let header = &*raw.cast::<ACE_HEADER>();
            if u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0
                || header.AceType == ACCESS_DENIED_ACE_TYPE
            {
                continue;
            }
            if header.AceType != ACCESS_ALLOWED_ACE_TYPE {
                return false;
            }
            let sid_offset = offset_of!(ACCESS_ALLOWED_ACE, SidStart);
            let sid_room = (header.AceSize as usize).saturating_sub(sid_offset);
            if sid_room < 8 {
                return false;
            }
            let sid = raw.cast::<u8>().add(sid_offset);
            // SID layout is an eight-byte header plus four bytes per subauthority.
            if 8 + 4 * usize::from(*sid.add(1)) > sid_room || IsValidSid(sid.cast()) == 0 {
                return false;
            }
            if EqualSid(owner, sid.cast()) == 0
                && IsWellKnownSid(sid.cast(), WinLocalSystemSid) == 0
                && IsWellKnownSid(sid.cast(), WinBuiltinAdministratorsSid) == 0
            {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broker_paths_are_slash_separated_visible_names_only() {
        for path in [
            "",
            "/a",
            "a/",
            "a//b",
            "a/./b",
            "a/../b",
            "a/.secret",
            "a\\b",
            "C:/a",
            "a:stream",
            "a::$DATA",
            r"\\.\PhysicalDrive0",
            r"\\?\GLOBALROOT",
            "name.",
            "name ",
            "NUL.txt",
            "CoM¹.ext",
            "LPT9",
            "CON .txt",
            "conout$",
            "a\0b",
        ] {
            assert!(job_parts(path).is_none(), "{path:?}");
        }
        assert!(job_parts(&"a/".repeat(PATH_LIMIT)).is_none());
        assert_eq!(job_parts("folder/résumé.txt").unwrap().count(), 2);
    }

    #[test]
    fn token_acl_rejects_public_allows_and_null_dacls() {
        use windows_sys::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        };
        use windows_sys::Win32::Security::{GetSecurityDescriptorDacl, GetSecurityDescriptorOwner};

        for (sddl, want_private) in [
            ("O:SYD:P(A;;FA;;;SY)(A;;FA;;;BA)", true),
            ("O:SYD:P(A;;FR;;;SY)(A;;FR;;;BU)", false),
            ("O:SYD:P(A;;FR;;;SY)(A;;FR;;;WD)", false),
            ("O:SYD:P(A;;FR;;;SY)(D;;FR;;;WD)", true),
        ] {
            let sddl: Vec<_> = sddl.encode_utf16().chain([0]).collect();
            let mut descriptor = SecurityDescriptor(null_mut());
            let mut owner = null_mut();
            let mut dacl = null_mut();
            let mut present = 0;
            let mut defaulted = 0;
            // SAFETY: all outputs are writable; the initialized pointers borrow descriptor.
            unsafe {
                assert_ne!(
                    ConvertStringSecurityDescriptorToSecurityDescriptorW(
                        sddl.as_ptr(),
                        SDDL_REVISION_1,
                        &mut descriptor.0,
                        null_mut()
                    ),
                    0
                );
                assert_ne!(
                    GetSecurityDescriptorOwner(descriptor.0, &mut owner, &mut defaulted),
                    0
                );
                assert_ne!(
                    GetSecurityDescriptorDacl(
                        descriptor.0,
                        &mut present,
                        &mut dacl,
                        &mut defaulted
                    ),
                    0
                );
                assert_ne!(present, 0);
                assert_eq!(private_dacl(dacl, owner), want_private);
                assert!(!private_dacl(null(), owner));
            }
        }
    }

    #[test]
    fn reader_reads_normal_files_and_rejects_protected_or_linked_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("share");
        std::fs::create_dir(&root).unwrap();
        let ordinary = root.join("ordinary.txt");
        std::fs::write(&ordinary, "text").unwrap();
        let config_path = root.join("config.toml");
        std::fs::write(&config_path, "secret").unwrap();
        let config_file = open_local(&config_path).unwrap();
        let config_id = identity(&config_file).unwrap();
        let (root_dirs, _) = local_walk(&root, false).unwrap();
        let reader = Reader {
            root_dirs,
            root_path: root.clone(),
            protected: [config_id; 2],
            _config: config_file.try_clone().unwrap(),
            _token: config_file,
            _token_dirs: Vec::new(),
        };
        assert_eq!(reader.read("ordinary.txt"), Ok("text".into()));
        assert!(reader.read("CONFIG.TOML").is_err());
        assert!(std::fs::rename(&root, dir.path().join("moved")).is_err());
        std::fs::write(root.join("large.txt"), vec![b'x'; MAX_READ + 1]).unwrap();
        std::fs::write(root.join("invalid.txt"), [0xff]).unwrap();
        assert_eq!(reader.read("large.txt"), Err("file exceeds size limit"));
        assert_eq!(reader.read("invalid.txt"), Err("file is not UTF-8"));
        let hidden = root.join("hidden.txt");
        std::fs::write(&hidden, "secret").unwrap();
        let hidden_wide: Vec<_> = hidden.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: hidden_wide is a NUL-terminated path.
        assert_ne!(
            unsafe {
                windows_sys::Win32::Storage::FileSystem::SetFileAttributesW(
                    hidden_wide.as_ptr(),
                    FILE_ATTRIBUTE_HIDDEN,
                )
            },
            0
        );
        assert!(reader.read("hidden.txt").is_err());
        std::fs::hard_link(&ordinary, root.join("alias.txt")).unwrap();
        assert!(reader.read("ordinary.txt").is_err());
        assert!(reader.read("alias.txt").is_err());
    }
}
