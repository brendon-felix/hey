use std::ffi::{CStr, OsStr, OsString};
use std::fs::File;
use std::io::{self, PipeReader, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use super::super::{MAX_COMMAND, MAX_EXEC_SECONDS, MAX_READ};
const SAFE_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin:/usr/local/sbin";
const CHECK_INTERVAL: Duration = Duration::from_millis(10);

pub(super) fn run(
    root: &File,
    command: &str,
    timeout_secs: Option<u64>,
) -> Result<String, &'static str> {
    if command.trim().is_empty() || command.len() > MAX_COMMAND || command.contains('\0') {
        return Err("invalid command job");
    }
    let secs = timeout_secs
        .filter(|secs| (1..=MAX_EXEC_SECONDS).contains(secs))
        .ok_or("invalid command timeout")?;
    let (reader, writer) = io::pipe().map_err(|_| "cannot initialize command output")?;
    set_nonblocking(reader.as_raw_fd()).map_err(|_| "cannot initialize command output")?;
    let stderr = writer
        .try_clone()
        .map_err(|_| "cannot initialize command output")?;
    let mut process = Command::new("/bin/sh");
    process
        .arg("-c")
        .arg(command)
        .env_clear()
        .envs(environment(account()))
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(stderr)
        .process_group(0);
    let fd = root.as_raw_fd();
    // SAFETY: The root fd remains open through spawn, and fchdir is
    // async-signal-safe. Use that fd instead of resolving the path again in
    // the child. The working directory is not a filesystem sandbox.
    unsafe {
        process.pre_exec(move || {
            if libc::fchdir(fd) == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        });
    }
    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut child = process.spawn().map_err(|_| "cannot start command")?;
    drop(process); // Close the parent copies of the output writers.
    let pid = child.id() as libc::pid_t;
    let mut output = Output::default();
    let completion = capture(reader, pid, deadline, &mut output);
    // The group leader has not been reaped. Kill the group before wait so it
    // cannot outlive this job (unless a descendant moved to a different group)
    // and the kernel cannot have reused the ID for an unrelated process group.
    // ECHILD means someone else reaped it and the ID may no longer be ours.
    if completion.as_ref().err().and_then(io::Error::raw_os_error) == Some(libc::ECHILD) {
        return Err("cannot determine command status");
    }
    // SAFETY: The negative ID identifies the freshly created process group.
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    let status = child
        .wait()
        .map_err(|_| "cannot determine command status")?;
    let timed_out = completion.map_err(|_| "cannot collect command output")?;
    Ok(output.format(status, timed_out))
}

struct Account {
    name: OsString,
    home: OsString,
    shell: OsString,
}

/// The runner's own account. Read it from the user database: service managers
/// such as launchd don't necessarily set HOME.
fn account() -> Option<Account> {
    let mut buffer = vec![0; 16 * 1024];
    // SAFETY: passwd is a plain C struct for which all zeroes is valid.
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found = std::ptr::null_mut();
    // SAFETY: All pointers are writable for the supplied sizes.
    let rc = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut found,
        )
    };
    if rc != 0 || found.is_null() {
        return None;
    }
    // SAFETY: A found entry's fields are C strings in buffer, which is live.
    let text = |field: *const libc::c_char| unsafe {
        OsStr::from_bytes(CStr::from_ptr(field).to_bytes()).to_owned()
    };
    Some(Account {
        name: text(entry.pw_name),
        home: text(entry.pw_dir),
        shell: text(entry.pw_shell),
    })
}

/// The account's basic environment. Nothing else is inherited from the runner,
/// so variables holding its credentials don't reach commands.
fn environment(account: Option<Account>) -> Vec<(&'static str, OsString)> {
    let mut path = OsString::from(SAFE_PATH);
    let mut env = Vec::new();
    if let Some(account) = account {
        for dir in ["/.local/bin", "/.cargo/bin"] {
            path.push(":");
            path.push(&account.home);
            path.push(dir);
        }
        env.extend([
            ("HOME", account.home),
            ("USER", account.name.clone()),
            ("LOGNAME", account.name),
            ("SHELL", account.shell),
        ]);
    }
    env.push(("PATH", path));
    if let Some(dir) = temp_dir() {
        env.push(("TMPDIR", dir));
    }
    env
}

fn temp_dir() -> Option<OsString> {
    if let Some(dir) = std::env::var_os("TMPDIR") {
        return Some(dir);
    }
    #[cfg(target_os = "macos")]
    {
        let mut buffer = [0u8; 1024];
        // SAFETY: buffer is writable for the supplied length.
        let len = unsafe {
            libc::confstr(
                libc::_CS_DARWIN_USER_TEMP_DIR,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            )
        };
        if (2..=buffer.len()).contains(&len) {
            return Some(OsStr::from_bytes(&buffer[..len - 1]).to_owned());
        }
    }
    None
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: fd is an open pipe read end, and F_SETFL takes an integer.
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) };
    if rc == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn has_exited(pid: libc::pid_t) -> io::Result<bool> {
    // WNOWAIT observes the exit without reaping the leader. A zero si_pid
    // means there is no exit to report (including systems that leave it alone).
    // SAFETY: A zeroed siginfo_t can be passed as an output buffer.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: info is writable and pid is a child process ID.
    let rc = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if rc != 0 {
        let error = io::Error::last_os_error();
        return match error.kind() {
            io::ErrorKind::Interrupted => Ok(false),
            _ => Err(error),
        };
    }
    // SAFETY: On exit, waitid sets the SIGCHLD fields; otherwise info is zeroed.
    Ok(unsafe { info.si_pid() } != 0)
}

fn capture(
    mut reader: PipeReader,
    pid: libc::pid_t,
    deadline: Instant,
    output: &mut Output,
) -> io::Result<bool> {
    let mut buffer = [0; 8192];
    let mut eof = false;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(true);
        }
        if has_exited(pid)? {
            // Collect the tail without waiting for any descendant that still
            // holds a writer. Bound even the drain of a continuously fed pipe.
            while !eof && !output.truncated {
                match reader.read(&mut buffer) {
                    Ok(n) if n != 0 => output.push(&buffer[..n]),
                    Ok(_) => break,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                    Err(err) => return Err(err),
                }
            }
            return Ok(false);
        }
        if !eof {
            match reader.read(&mut buffer) {
                Ok(0) => eof = true,
                Ok(n) => {
                    output.push(&buffer[..n]);
                    continue;
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => (),
                Err(err) => return Err(err),
            }
        }
        std::thread::sleep(remaining.min(CHECK_INTERVAL));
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

    fn format(self, status: ExitStatus, timed_out: bool) -> String {
        let mut result = if timed_out {
            "status: timed out\noutput:\n".to_owned()
        } else if let Some(code) = status.code() {
            format!("status: exit code {code}\noutput:\n")
        } else if let Some(signal) = status.signal() {
            format!("status: killed by signal {signal}\noutput:\n")
        } else {
            "status: unknown\noutput:\n".to_owned()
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
    fn command_validates_limits() {
        let root = tempfile::tempdir().unwrap();
        let root = File::open(root.path()).unwrap();
        for command in ["", "   ", "x\0y", &"x".repeat(MAX_COMMAND + 1)] {
            assert_eq!(run(&root, command, Some(1)), Err("invalid command job"));
        }
        for secs in [None, Some(0), Some(MAX_EXEC_SECONDS + 1)] {
            assert_eq!(run(&root, "true", secs), Err("invalid command timeout"));
        }
        assert!(
            run(
                &root,
                &format!("#{}", "x".repeat(MAX_COMMAND - 1)),
                Some(MAX_EXEC_SECONDS)
            )
            .is_ok()
        );
    }

    #[test]
    fn keeps_status_and_bounds_output_including_lossy_utf8() {
        let root = tempfile::tempdir().unwrap();
        let root = File::open(root.path()).unwrap();
        let result = run(
            &root,
            "head -c 40000 /dev/zero | tr '\\000' '\\377'; printf err >&2; exit 7",
            Some(10),
        )
        .unwrap();
        assert!(result.starts_with("status: exit code 7\noutput:\n�"));
        assert!(result.ends_with("[output truncated]"));
        assert!(result.len() <= MAX_READ);
    }

    #[test]
    fn times_out_with_partial_output_and_kills_background_child() {
        let root = tempfile::tempdir().unwrap();
        let fd = File::open(root.path()).unwrap();
        let start = Instant::now();
        let result = run(
            &fd,
            "(sleep 2; printf escaped > marker) & printf partial; wait",
            Some(1),
        )
        .unwrap();
        assert_eq!(result, "status: timed out\noutput:\npartial");
        assert!(start.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(1200));
        assert!(!root.path().join("marker").exists());
    }

    #[test]
    fn starts_in_pinned_root_with_closed_stdin_and_account_env() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("which"), "pinned").unwrap();
        let root_fd = File::open(&root).unwrap();
        std::fs::rename(&root, tmp.path().join("original")).unwrap();
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("which"), "replacement").unwrap();
        let result = run(&root_fd, "if read line; then exit 9; fi; printf '%s|%s|%s|%s|' \"$HOME\" \"$USER\" \"$PATH\" \"${CARGO_MANIFEST_DIR-unset}\"; cat which; printf '|err' >&2", Some(5)).unwrap();
        // Cargo sets CARGO_MANIFEST_DIR for this process; it must not leak.
        let account = account().unwrap();
        let (home, user) = (account.home.display(), account.name.display());
        assert_eq!(
            result,
            format!(
                "status: exit code 0\noutput:\n{home}|{user}|{SAFE_PATH}:{home}/.local/bin:{home}/.cargo/bin|unset|pinned|err"
            )
        );
    }
}
