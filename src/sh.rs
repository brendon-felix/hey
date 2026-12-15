//! Running a command line the way the platform's shell does: `sh -c` on
//! Unix, PowerShell (else `cmd`) on Windows.

use std::ffi::{OsStr, OsString};

/// Keeps a console window from flashing up for a child process (Windows).
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// `program` and `args` as they should be started here. A `sh -c <line>`
/// call, which is how the built-in tools start a command, is rewritten on
/// Windows to PowerShell (`pwsh`, `powershell`) or `cmd`, whichever is found.
/// Anything else, and everything on Unix, is returned unchanged.
pub fn invocation(program: &OsStr, args: &[OsString]) -> (OsString, Vec<OsString>) {
    #[cfg(windows)]
    if program == "sh"
        && let [flag, line] = args
        && flag == "-c"
    {
        return windows(line);
    }
    (program.to_owned(), args.to_vec())
}

/// The shell program and arguments that run `line`.
pub fn command_line(line: &str) -> (OsString, Vec<OsString>) {
    invocation(
        OsStr::new("sh"),
        &[OsString::from("-c"), OsString::from(line)],
    )
}

#[cfg(windows)]
fn windows(line: &OsStr) -> (OsString, Vec<OsString>) {
    if let Some(powershell) = powershell() {
        let args = ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"]
            .map(OsString::from)
            .into_iter()
            .chain([line.to_owned()])
            .collect();
        return (powershell.into_os_string(), args);
    }
    let comspec = std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into());
    (comspec, vec!["/D".into(), "/C".into(), line.to_owned()])
}

/// PowerShell 7 if installed (on `PATH` or in its usual folder), else the
/// Windows PowerShell every Windows ships, which `PATH` may not name.
#[cfg(windows)]
fn powershell() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    use std::sync::OnceLock;

    static FOUND: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
            let seven = var("ProgramFiles").map(|dir| dir.join(r"PowerShell\7\pwsh.exe"));
            let system = var("SystemRoot")
                .map(|dir| dir.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"));
            // Store execution aliases may launch PowerShell through a broker,
            // outside the worker's hidden console. Use a real executable.
            let on_path = |name| which::which(name).ok().filter(|path| !store_alias(path));
            on_path("pwsh")
                .or_else(|| seven.filter(|path| path.is_file()))
                .or_else(|| system.filter(|path| path.is_file()))
                .or_else(|| on_path("powershell"))
        })
        .clone()
}

#[cfg(windows)]
fn store_alias(path: &std::path::Path) -> bool {
    path.components()
        .any(|component| component.as_os_str().eq_ignore_ascii_case("WindowsApps"))
}

#[cfg(all(test, windows))]
#[test]
fn skips_store_aliases_but_not_regular_powershell_installs() {
    use std::path::Path;

    assert!(store_alias(Path::new(
        r"C:\Users\me\AppData\Local\Microsoft\WINDOWSAPPS\pwsh.exe"
    )));
    assert!(!store_alias(Path::new(
        r"C:\Program Files\PowerShell\7\pwsh.exe"
    )));
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn unix_keeps_sh() {
        let (program, args) = command_line("echo hi");
        assert_eq!(program, "sh");
        assert_eq!(args, ["-c", "echo hi"]);
    }
}
