//! Running a command line the way the platform's shell does: `sh -c` on
//! Unix, PowerShell (else `cmd`) on Windows. The agent's own commands run in
//! the [`Shell`] the user configured instead, if any.

use std::ffi::{OsStr, OsString};

use serde::Deserialize;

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

/// The shell the agent's commands run in: the platform's, or the program and
/// arguments `[tools] shell` gives, which the command line follows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Vec<String>")]
pub struct Shell(Option<Vec<String>>);

impl TryFrom<Vec<String>> for Shell {
    type Error = String;

    fn try_from(mut command: Vec<String>) -> Result<Self, String> {
        match command.first_mut() {
            Some(program) if !program.trim().is_empty() => {
                *program =
                    crate::config::expand(program.trim()).map_err(|error| format!("{error:#}"))?;
                Ok(Self(Some(command)))
            }
            _ => Err("`shell` needs a program, such as [\"nu\", \"-c\"]".into()),
        }
    }
}

impl Shell {
    /// [`invocation`], with a `sh -c <line>` call run in this shell.
    pub fn invocation(&self, program: &OsStr, args: &[OsString]) -> (OsString, Vec<OsString>) {
        if let Some([shell, flags @ ..]) = self.0.as_deref()
            && program == "sh"
            && let [flag, line] = args
            && flag == "-c"
        {
            let args = flags.iter().map(OsString::from).chain([line.clone()]);
            return (shell.into(), args.collect());
        }
        invocation(program, args)
    }

    /// The program's name, without its directory or `.exe`.
    pub fn name(&self) -> String {
        let program = match &self.0 {
            Some(command) => command[0].clone(),
            None => command_line("").0.to_string_lossy().into_owned(),
        };
        let name = program.rsplit(['/', '\\']).next().unwrap_or(&program);
        let name = name.to_lowercase();
        name.strip_suffix(".exe").unwrap_or(&name).to_owned()
    }

    /// Whether it takes the syntax of `sh`.
    pub fn posix(&self) -> bool {
        matches!(
            self.name().as_str(),
            "sh" | "bash" | "zsh" | "dash" | "ash" | "ksh"
        )
    }

    /// How the model is told of it, such as `nu -c`.
    pub fn label(&self) -> String {
        let flags = match &self.0 {
            Some(command) => &command[1..],
            None if self.posix() => return "sh -c".into(),
            None => &[],
        };
        std::iter::once(self.name())
            .chain(flags.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// `description`, of a tool said to run `sh -c`, for this shell.
    pub fn describe(&self, description: &str) -> String {
        let name = self.name();
        let mut text = description
            .replace("`sh -c`", &format!("`{}`", self.label()))
            .replace("`sh`", &format!("`{name}`"));
        if !self.posix() {
            text.push_str(&format!(
                " Write the command in the syntax of `{name}`, not of `sh`."
            ));
        }
        text
    }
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

#[cfg(test)]
mod shell_tests {
    use super::*;

    fn shell(command: &[&str]) -> Shell {
        Shell::try_from(
            command
                .iter()
                .map(|&part| part.to_owned())
                .collect::<Vec<_>>(),
        )
        .unwrap()
    }

    #[test]
    fn a_configured_shell_replaces_only_the_built_in_one() {
        let nu = shell(&["nu", "--no-config-file", "-c"]);
        let line = ["-c", "ls | length"].map(OsString::from);
        let (program, args) = nu.invocation(OsStr::new("sh"), &line);
        assert_eq!(program, "nu");
        assert_eq!(args, ["--no-config-file", "-c", "ls | length"]);
        let (program, args) = nu.invocation(OsStr::new("git"), &line);
        assert_eq!(program, "git");
        assert_eq!(args, line);
    }

    #[test]
    fn the_model_is_told_which_shell_it_is() {
        let nu = shell(&[r"C:\Programs\nu\bin\Nu.exe", "-c"]);
        assert_eq!(nu.name(), "nu");
        assert_eq!(nu.label(), "nu -c");
        let text = nu.describe("Run with `sh -c`, in a fresh `sh`.");
        assert!(
            text.starts_with("Run with `nu -c`, in a fresh `nu`."),
            "{text}"
        );
        assert!(text.contains("syntax of `nu`"), "{text}");
        let bash = shell(&["/bin/bash", "-c"]);
        assert_eq!(bash.describe("With `sh -c`."), "With `bash -c`.");
    }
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
