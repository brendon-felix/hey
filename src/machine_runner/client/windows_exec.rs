use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_BROKEN_PIPE, ERROR_NO_DATA, GENERIC_WRITE,
    GetLastError, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING, PIPE_ACCESS_INBOUND, ReadFile,
};
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Pipes::{
    CreateNamedPipeW, CreatePipe, PIPE_NOWAIT, PIPE_REJECT_REMOTE_CLIENTS,
};
use windows_sys::Win32::System::SystemInformation::{
    GetSystemDirectoryW, GetSystemWindowsDirectoryW,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
};

use super::super::{MAX_COMMAND, MAX_EXEC_SECONDS, MAX_READ};

const CHECK_INTERVAL: Duration = Duration::from_millis(10);
const OUTPUT_ERROR: &str = "cannot collect command output";
const PIPE_ERROR: &str = "cannot initialize command output";
const START_ERROR: &str = "cannot start command";
const STATUS_ERROR: &str = "cannot determine command status";

pub(super) fn run(
    root: &Path,
    command: &str,
    timeout_secs: Option<u64>,
) -> Result<String, &'static str> {
    if command.trim().is_empty() || command.len() > MAX_COMMAND || command.contains('\0') {
        return Err("invalid command job");
    }
    let secs = timeout_secs
        .filter(|secs| (1..=MAX_EXEC_SECONDS).contains(secs))
        .ok_or("invalid command timeout")?;
    if !root.is_absolute() {
        return Err(START_ERROR);
    }
    // A working directory, not a filesystem sandbox or a pinned handle.
    let cwd = wide_nul(root.as_os_str())?;
    let system = system_path(GetSystemDirectoryW)?;
    let windows = system_path(GetSystemWindowsDirectoryW)?;
    let ps_home = system.join(r"WindowsPowerShell\v1.0");
    let shell = wide_nul(ps_home.join("powershell.exe").as_os_str())?;
    let env = environment(&system, &windows, &ps_home)?;
    let mut args = command_line(command)?;
    let (reader, writer) = output_pipe()?;
    let input = closed_input()?;
    let job = kill_on_close_job()?;
    let deadline = Instant::now() + Duration::from_secs(secs);
    let process = launch(&job, &input, &writer, &shell, &mut args, &cwd, &env)?;
    drop(writer);
    drop(input);

    let mut output = Output::default();
    let completion = capture(&reader, &process, deadline, &mut output);
    // Kill the entire job on normal exit, timeout, or capture failure. Do not
    // wait for descendants or pending I/O after reaching the deadline.
    drop(job);
    Ok(output.format(completion?))
}

fn wide_nul(text: &OsStr) -> Result<Vec<u16>, &'static str> {
    let mut wide: Vec<_> = text.encode_wide().collect();
    if wide.contains(&0) {
        return Err(START_ERROR);
    }
    wide.push(0);
    Ok(wide)
}

fn system_path(
    query: unsafe extern "system" fn(*mut u16, u32) -> u32,
) -> Result<PathBuf, &'static str> {
    let mut wide = vec![0; 260];
    loop {
        // SAFETY: The buffer is writable for the supplied character count.
        let len = unsafe { query(wide.as_mut_ptr(), wide.len() as u32) } as usize;
        if len == 0 || len > 32_767 {
            return Err(START_ERROR);
        }
        if len < wide.len() {
            let path = PathBuf::from(OsString::from_wide(&wide[..len]));
            return path.is_absolute().then_some(path).ok_or(START_ERROR);
        }
        wide.resize(len + 1, 0);
    }
}

/// Account and system variables that ordinary tools need. Everything else in
/// the runner's environment, such as credentials, is withheld.
const PASSED: [&str; 24] = [
    "ALLUSERSPROFILE",
    "APPDATA",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "CommonProgramW6432",
    "COMPUTERNAME",
    "ComSpec",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOCALAPPDATA",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PROCESSOR_ARCHITECTURE",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "PUBLIC",
    "SystemDrive",
    "TEMP",
    "TMP",
    "USERDOMAIN",
    "USERNAME",
    "USERPROFILE",
];

fn environment(system: &Path, windows: &Path, ps_home: &Path) -> Result<Vec<u16>, &'static str> {
    // System directories come first so user entries can't shadow their tools.
    let mut path = system.as_os_str().to_owned();
    path.push(";");
    path.push(ps_home);
    if let Some(inherited) = std::env::var_os("PATH") {
        path.push(";");
        path.push(inherited);
    }
    let mut entries: Vec<(&str, OsString)> = vec![
        ("PATH", path),
        ("PATHEXT", ".COM;.EXE;.BAT;.CMD".into()),
        ("PSModulePath", ps_home.join("Modules").into()),
        ("SystemRoot", windows.into()),
        ("WINDIR", windows.into()),
    ];
    for name in PASSED {
        if let Some(value) = std::env::var_os(name) {
            entries.push((name, value));
        }
    }
    // CreateProcess expects sorted entries with an extra NUL after the last.
    entries.sort_by_key(|(name, _)| name.to_ascii_uppercase());
    let mut env = Vec::new();
    for (name, value) in entries {
        let mut entry = OsString::from(name);
        entry.push("=");
        entry.push(value);
        env.extend(wide_nul(&entry)?);
    }
    env.push(0);
    Ok(env)
}

fn command_line(command: &str) -> Result<Vec<u16>, &'static str> {
    // The executable path is passed separately. Encode the script into a
    // fixed bootstrap so none of its characters are parsed as launcher options
    // or quoting, and it can have its own param block and `using` statements.
    let encoded = STANDARD.encode(command);
    let line = format!(
        r#"powershell.exe -NoLogo -NoProfile -NonInteractive -OutputFormat Text -Command "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); $OutputEncoding = [Console]::OutputEncoding; $env:PSModulePath = $PSHOME + '\Modules'; . ([ScriptBlock]::Create([System.Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{encoded}'))))""#
    );
    wide_nul(OsStr::new(&line))
}

fn output_pipe() -> Result<(OwnedHandle, OwnedHandle), &'static str> {
    // Anonymous pipes are blocking. Use a single-instance, local-only named
    // pipe so reads never wait, even if a pending write is canceled by a child.
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).map_err(|_| PIPE_ERROR)?;
    let name = format!(r"\\.\pipe\hey-runner-{}", URL_SAFE_NO_PAD.encode(nonce));
    let name = wide_nul(OsStr::new(&name))?;
    // SAFETY: The name is terminated. Null attributes make this byte-mode
    // reader non-inheritable. The first-instance flag rejects name collisions.
    let reader = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            0,
            8192,
            0,
            null(),
        )
    };
    if reader == INVALID_HANDLE_VALUE {
        return Err(PIPE_ERROR);
    }
    // SAFETY: Successful CreateNamedPipeW returned a new owned handle.
    let reader = unsafe { OwnedHandle::from_raw_handle(reader) };
    // SAFETY: The name is terminated and the server instance is live. Opening
    // the client connects it and leaves its writes in blocking mode.
    let writer = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE,
            0,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if writer == INVALID_HANDLE_VALUE {
        return Err(PIPE_ERROR);
    }
    // SAFETY: Successful CreateFileW returned a new owned handle.
    let writer = unsafe { OwnedHandle::from_raw_handle(writer) };
    Ok((reader, inheritable(&writer)?))
}

fn closed_input() -> Result<OwnedHandle, &'static str> {
    let (mut reader, mut writer) = (null_mut(), null_mut());
    // SAFETY: Both out pointers are valid. Null attributes make the handles
    // non-inheritable; duplicate only the endpoints the child needs.
    if unsafe { CreatePipe(&mut reader, &mut writer, null(), 0) } == 0 {
        return Err(PIPE_ERROR);
    }
    // SAFETY: Successful CreatePipe returned two new owned handles.
    let reader = unsafe { OwnedHandle::from_raw_handle(reader) };
    drop(unsafe { OwnedHandle::from_raw_handle(writer) });
    // No writers remain: the child's stdin is at EOF from the start.
    inheritable(&reader)
}

fn inheritable(handle: &OwnedHandle) -> Result<OwnedHandle, &'static str> {
    let mut copy = null_mut();
    // SAFETY: The source handle is live and copy is valid output storage.
    let ok = unsafe {
        let process = GetCurrentProcess();
        DuplicateHandle(
            process,
            handle.as_raw_handle(),
            process,
            &mut copy,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if ok == 0 {
        return Err(PIPE_ERROR);
    }
    // SAFETY: DuplicateHandle returned a new owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(copy) })
}

fn kill_on_close_job() -> Result<OwnedHandle, &'static str> {
    // SAFETY: The two null pointers request an unnamed, non-inheritable job.
    let job = unsafe { CreateJobObjectW(null(), null()) };
    if job.is_null() {
        return Err(START_ERROR);
    }
    // SAFETY: CreateJobObjectW returned a new owned handle.
    let job = unsafe { OwnedHandle::from_raw_handle(job) };
    let mut limit = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limit.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: The live job and the type and size of the information match.
    if unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limit).cast(),
            size_of_val(&limit) as u32,
        )
    } == 0
    {
        return Err(START_ERROR);
    }
    Ok(job)
}

#[repr(C, align(16))]
#[derive(Clone, Default)]
struct AttributeStorage {
    _bytes: [u8; 16],
}

struct Attributes(Vec<AttributeStorage>);

impl Attributes {
    fn new() -> Result<Self, &'static str> {
        let mut size = 0;
        // SAFETY: The initial null-list call queries the storage size.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size) };
        if size == 0 {
            return Err(START_ERROR);
        }
        let mut storage =
            vec![AttributeStorage::default(); size.div_ceil(size_of::<AttributeStorage>())];
        // SAFETY: The allocation is aligned, writable and at least size bytes.
        if unsafe {
            InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), 2, 0, &mut size)
        } == 0
        {
            return Err(START_ERROR);
        }
        Ok(Self(storage))
    }

    fn as_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: Self can only be constructed with an initialized list.
        unsafe { DeleteProcThreadAttributeList(self.as_ptr()) };
    }
}

fn launch(
    job: &OwnedHandle,
    input: &OwnedHandle,
    output: &OwnedHandle,
    shell: &[u16],
    args: &mut [u16],
    cwd: &[u16],
    env: &[u16],
) -> Result<OwnedHandle, &'static str> {
    let handles = [input.as_raw_handle(), output.as_raw_handle()];
    let jobs = [job.as_raw_handle()];
    let mut attributes = Attributes::new()?;
    // JOB_LIST (Windows 10+) makes assignment atomic with process creation:
    // even the shell's first instruction runs inside the job. Fail closed if
    // the kernel cannot assign it (for example due to an enclosing job).
    for (attribute, values) in [
        (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handles.as_slice()),
        (PROC_THREAD_ATTRIBUTE_JOB_LIST, jobs.as_slice()),
    ] {
        // SAFETY: The initialized list and handle arrays outlive CreateProcess
        // and the arrays remain live until the list is deleted (reverse drop order).
        if unsafe {
            UpdateProcThreadAttribute(
                attributes.as_ptr(),
                0,
                attribute as usize,
                values.as_ptr().cast(),
                size_of_val(values),
                null_mut(),
                null(),
            )
        } == 0
        {
            return Err(START_ERROR);
        }
    }
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = handles[0];
    startup.StartupInfo.hStdOutput = handles[1];
    startup.StartupInfo.hStdError = handles[1];
    startup.lpAttributeList = attributes.as_ptr();
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: The input strings and environment block are terminated; args is
    // writable. Startup covers both structures as indicated by its size and flag.
    if unsafe {
        CreateProcessW(
            shell.as_ptr(),
            args.as_mut_ptr(),
            null(),
            null(),
            1, // Required with HANDLE_LIST; only the listed handles are inherited.
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            env.as_ptr().cast(),
            cwd.as_ptr(),
            (&raw const startup).cast(),
            &mut info,
        )
    } == 0
    {
        return Err(START_ERROR);
    }
    // SAFETY: Successful CreateProcessW returned two new owned handles.
    unsafe {
        drop(OwnedHandle::from_raw_handle(info.hThread));
        Ok(OwnedHandle::from_raw_handle(info.hProcess))
    }
}

fn read_available(reader: &OwnedHandle, buffer: &mut [u8]) -> Result<usize, &'static str> {
    let mut count = 0;
    // SAFETY: The buffer is writable for this many bytes, and the pipe was
    // opened with PIPE_NOWAIT. ReadFile returns immediately if it is empty.
    if unsafe {
        ReadFile(
            reader.as_raw_handle(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            &mut count,
            null_mut(),
        )
    } != 0
    {
        return Ok(count as usize);
    }
    // SAFETY: This reads the calling thread's last error from ReadFile.
    match unsafe { GetLastError() } {
        ERROR_BROKEN_PIPE | ERROR_NO_DATA => Ok(0),
        _ => Err(OUTPUT_ERROR),
    }
}

fn exited(process: &OwnedHandle, wait_ms: u32) -> Result<bool, &'static str> {
    // SAFETY: The handle is live and wait_ms is bounded by the caller.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), wait_ms) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(STATUS_ERROR),
    }
}

fn capture(
    reader: &OwnedHandle,
    process: &OwnedHandle,
    deadline: Instant,
    output: &mut Output,
) -> Result<Option<u32>, &'static str> {
    let mut buffer = [0; 8192];
    loop {
        if Instant::now() >= deadline {
            return Ok(None);
        }
        let finished = exited(process, 0)?;
        if finished {
            // Collect the buffered tail without waiting for any descendant
            // writers. Bound even the drain of a continuously fed pipe.
            while !output.truncated && Instant::now() < deadline {
                let count = read_available(reader, &mut buffer)?;
                if count == 0 {
                    break;
                }
                output.push(&buffer[..count]);
            }
            let mut code = 0;
            // SAFETY: The process handle is live and the exit code is writable.
            // The wait above distinguished exit code 259 from STILL_ACTIVE.
            if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } == 0 {
                return Err(STATUS_ERROR);
            }
            return Ok(Some(code));
        }
        let count = read_available(reader, &mut buffer)?;
        if count != 0 {
            output.push(&buffer[..count]);
            continue;
        }
        let wait = deadline
            .saturating_duration_since(Instant::now())
            .min(CHECK_INTERVAL);
        // If there's <1 ms left, round up rather than spinning. A signaled
        // process wakes the wait early even if all its output is closed.
        if !wait.is_zero() {
            exited(process, (wait.as_nanos().div_ceil(1_000_000)) as u32)?;
        }
    }
}

#[derive(Default)]
struct Output {
    bytes: Vec<u8>,
    truncated: bool,
}

impl Output {
    fn push(&mut self, bytes: &[u8]) {
        let count = bytes.len().min(MAX_READ - self.bytes.len());
        self.bytes.extend_from_slice(&bytes[..count]);
        self.truncated |= count < bytes.len();
    }

    fn format(self, exit_code: Option<u32>) -> String {
        let mut result = match exit_code {
            Some(code) => format!("status: exit code {code}\noutput:\n"),
            None => "status: timed out\noutput:\n".to_owned(),
        };
        let text = String::from_utf8_lossy(&self.bytes);
        let budget = MAX_READ - result.len();
        if self.truncated || text.len() > budget {
            let notice = "\n[output truncated]";
            let end = text.floor_char_boundary(text.len().min(budget - notice.len()));
            result.push_str(&text[..end]);
            result.push_str(notice);
        } else {
            result.push_str(&text);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_limits() {
        let root = tempfile::tempdir().unwrap();
        for command in ["", "   ", "x\0y", &"x".repeat(MAX_COMMAND + 1)] {
            assert_eq!(
                run(root.path(), command, Some(1)),
                Err("invalid command job")
            );
        }
        for secs in [None, Some(0), Some(MAX_EXEC_SECONDS + 1)] {
            assert_eq!(
                run(root.path(), "exit 0", secs),
                Err("invalid command timeout")
            );
        }
        let prefix = "exit 259\n#";
        let command = format!("{prefix}{}", "x".repeat(MAX_COMMAND - prefix.len()));
        assert_eq!(
            run(root.path(), &command, Some(10)).unwrap(),
            "status: exit code 259\noutput:\n"
        );
    }

    #[test]
    fn starts_in_root_with_eof_and_account_environment() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("work with spaces");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("which"), "correct").unwrap();
        let result = run(
            &root,
            "if ([Console]::Read() -ne -1) { exit 9 }; if (-not $env:USERPROFILE) { exit 8 }; if ($env:CARGO_MANIFEST_DIR) { exit 6 }; [Console]::Write([IO.File]::ReadAllText('which')); [Console]::Error.Write('|café'); exit 7",
            Some(10),
        ).unwrap();
        assert_eq!(result, "status: exit code 7\noutput:\ncorrect|café");
    }

    #[test]
    fn bounds_output_including_lossy_utf8() {
        let root = tempfile::tempdir().unwrap();
        let result = run(
            root.path(),
            "[Console]::Error.Write('err|'); $data = [byte[]](@(255) * 40000); [Console]::OpenStandardOutput().Write($data, 0, $data.Length); exit 7",
            Some(10),
        ).unwrap();
        assert!(result.starts_with("status: exit code 7\noutput:\nerr|�"));
        assert!(result.ends_with("[output truncated]"));
        assert!(result.len() <= MAX_READ);
    }

    #[test]
    fn kills_descendants_on_timeout_and_on_normal_exit() {
        let child = STANDARD.encode(
            "[IO.File]::WriteAllText('started', ''); [System.Threading.Thread]::Sleep(4500); [IO.File]::WriteAllText('escaped', '')"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        );
        for (tail, status) in [
            (
                "[System.Threading.Thread]::Sleep(15000)",
                "status: timed out",
            ),
            ("exit 0", "status: exit code 0"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let command = format!(
                r#"$p = [System.Diagnostics.ProcessStartInfo]::new(); $p.FileName = $PSHOME + '\powershell.exe'; $p.Arguments = '-NoLogo -NoProfile -NonInteractive -EncodedCommand {child}'; $p.UseShellExecute = $false; $p.CreateNoWindow = $true; $null = [Diagnostics.Process]::Start($p); while (-not [IO.File]::Exists('started')) {{ [System.Threading.Thread]::Sleep(10) }}; [Console]::Write('partial'); {tail}"#
            );
            let start = Instant::now();
            let result = run(root.path(), &command, Some(3)).unwrap();
            assert_eq!(result, format!("{status}\noutput:\npartial"));
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_secs(5));
            assert!(root.path().join("started").exists());
            assert!(!root.path().join("escaped").exists());
        }
    }
}
