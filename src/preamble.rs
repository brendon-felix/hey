/* -------------------------------------------------------------------------- */
/*                                preamble.rs                                 */
/* -------------------------------------------------------------------------- */

//! Workspace facts and request-local information, kept apart from stable policy.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;
use serde::Serialize;

use crate::protocol::{ClientInfo, Machine, RunRequest, Surface};
use crate::sessions::SessionId;
use crate::skills::Source;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const HOMEPAGE: &str = env!("CARGO_PKG_HOMEPAGE");
const DEFAULTS: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/blob/main/defaults.toml");

/// Where a host runs the agent.
#[derive(Debug, Clone, Copy)]
pub enum Hosting {
    /// In the user's own `hey`, on their machine.
    #[cfg_attr(any(unix, windows), allow(dead_code))]
    Local,
    /// A detached worker on the user's own machine.
    #[cfg_attr(not(any(unix, windows)), allow(dead_code))]
    Background,
    /// Behind `hey --serve`, for clients on other machines.
    Served { listen: SocketAddr },
}

/// How this run was submitted, captured at admission, not inferred from who's
/// following it later or from the client settings a continuation inherits.
#[derive(Debug, Clone, Serialize)]
pub struct Submission {
    pub machine: Option<String>,
    pub surface: &'static str,
    #[serde(skip)]
    surface_detail: Option<&'static str>,
}

impl Submission {
    pub fn from_request(
        request: &RunRequest,
        submitting_machine: Option<&str>,
        local_host: Option<&str>,
        automatic: bool,
    ) -> Self {
        let machine = if automatic || request.surface == Surface::Thread {
            None
        } else {
            submitting_machine
                .filter(|name| !name.trim().is_empty())
                .or_else(|| local_host.filter(|_| request.client.is_none()))
                .or_else(|| {
                    let client = request.client.as_ref()?;
                    client
                        .lent
                        .as_ref()
                        .map(|lent| lent.machine.as_str())
                        .filter(|name| !name.trim().is_empty())
                        .or_else(|| {
                            client
                                .machine
                                .hostname
                                .as_deref()
                                .filter(|name| !name.trim().is_empty())
                        })
                })
                .map(str::to_owned)
        };
        let (surface, surface_detail) = if automatic {
            ("host continuation", None)
        } else {
            match request.surface {
                Surface::Unknown => ("unknown", None),
                Surface::Repl => ("interactive terminal", None),
                Surface::Once => (
                    "single-message CLI",
                    Some(
                        "The submitting CLI exits after printing the reply; avoid unnecessary follow-up questions.",
                    ),
                ),
                Surface::Print => (
                    "plain-output CLI",
                    Some("The submitting CLI is noninteractive; keep the reply clean and plain."),
                ),
                Surface::Json => ("JSON", None),
                Surface::Acp => ("Agent Client Protocol", None),
                Surface::Android => ("Android", None),
                Surface::Background => (
                    "background submission",
                    Some(
                        "For a requested alert, use `push_notify` if configured and the user wants push or has no connected desktop. Otherwise use `desktop_notify` when reachable. Do not duplicate alerts or notify for routine results.",
                    ),
                ),
                Surface::Thread => (
                    "another conversation's agent",
                    Some(
                        "The sender can read your reply using `threads`, and you can message it back with `thread_message` if it needs more.",
                    ),
                ),
            }
        };
        Self {
            machine,
            surface,
            surface_detail,
        }
    }

    fn line(&self) -> String {
        let machine = self
            .machine
            .as_deref()
            .map_or_else(|| "unknown".to_owned(), |name| format!("`{name}`"));
        let detail = self
            .surface_detail
            .map_or_else(String::new, |text| format!(" {text}"));
        format!(
            "Initial turn submission: surface {}; machine {machine}.{detail}",
            self.surface
        )
    }
}

/// Everything the model is told about one run's surroundings.
pub struct Setting<'a> {
    pub hosting: Hosting,
    pub host: &'a Machine,
    pub client: Option<&'a ClientInfo>,
    pub submission: &'a Submission,
    pub model: &'a str,
    pub started: Option<NaiveDateTime>,
    pub thread: &'a SessionId,
    /// Where conversations are saved.
    pub sessions: &'a Path,
    pub shared: &'a Path,
    /// Where the host keeps copies the user's clients synced.
    pub synced: &'a Path,
    /// The memories file; `None` when memory is off.
    pub memories: Option<&'a Path>,
    /// Where skills are looked for, farthest first.
    pub skills: &'a [(Source, PathBuf)],
    /// Where tools keep whole the output they cut.
    pub spill: Option<&'a Path>,
}

impl Setting<'_> {
    pub fn workspace(&self) -> String {
        let lines = [
            Some(format!(
                "You are hey {VERSION}, a command-line agent ({HOMEPAGE}), answering as `{}`.",
                self.model
            )),
            Some(self.host_line()),
            self.user_line(),
            self.windows_line(),
            self.host
                .config
                .as_deref()
                .map(|config| self.config_line(config)),
            self.client
                .and_then(|client| client.machine.config.as_deref())
                .map(|config| {
                    format!(
                        "The user's own config file, on their machine, sets their display, \
                         editor and remote: {config}."
                    )
                }),
            Some(format!(
                "Conversations are saved in {}, named by their IDs.",
                self.sessions.display()
            )),
            Some(format!(
                "`@shared:` mentions attach from {}, a repository on the host every client can \
                 use.",
                self.shared.display()
            )),
            Some(format!(
                "Files, folders and git repositories the user syncs from their machine are \
                 copied to {}/<machine>/<name>, while their client is connected. Work there \
                 when their machine is out of reach; the copies are one way, so tell the user \
                 what you changed, and expect them to be a little behind their machine.",
                self.synced.display()
            )),
            Some(self.memories_line()),
            self.skills_line(),
            self.spill.map(|dir| {
                format!(
                    "Tool output too long to give you whole is kept whole in {}.",
                    dir.display()
                )
            }),
        ];
        let bullets: String = lines
            .into_iter()
            .flatten()
            .map(|line| format!("\n- {line}"))
            .collect();
        format!("Workspace:{bullets}")
    }

    pub fn turn(&self) -> String {
        let started = self.started.map_or_else(String::new, |started| {
            format!(
                " (started {} in the user's local time)",
                started.format("%A %Y-%m-%d %H:%M")
            )
        });
        format!(
            "Conversation `{}`{started}. {} This describes the run's initial submission, not who is \
             reading it now. Use `conversation_connections` for live tool-capable follower \
             machines and tool routing. A follower is not evidence of the submission surface, \
             and runner enrollment is separate from following and ordinary tool routing.",
            self.thread.as_str(),
            self.submission.line()
        )
    }

    fn memories_line(&self) -> String {
        match self.memories {
            Some(file) => format!(
                "Memory is not in this prompt: call `recall_memory` when a request depends on \
                 personal preferences, prior project decisions, or earlier task context. Use the \
                 scoped index before searching conversation logs. Personal memories are kept in {}, \
                 a Markdown list you may edit when asked, with their embeddings in {}.",
                file.display(),
                file.with_extension("vectors.json").display()
            ),
            None => "Memory is off (`memory.enabled` in the config), so nothing is remembered \
                      across conversations."
                .into(),
        }
    }

    fn skills_line(&self) -> Option<String> {
        let dirs = |source: Source| {
            let dirs: Vec<String> = self
                .skills
                .iter()
                .filter(|(of, _)| *of == source)
                .map(|(_, dir)| dir.display().to_string())
                .collect();
            (!dirs.is_empty()).then(|| dirs.join(", "))
        };
        let found = match (dirs(Source::Global), dirs(Source::Project)) {
            (None, None) => return None,
            (Some(global), None) => format!("in {global}"),
            (None, Some(project)) => format!("for this project in {project}"),
            (Some(global), Some(project)) => {
                format!("in {global} for every project, and for this one in {project}")
            }
        };
        Some(format!(
            "Agent Skills (https://agentskills.io) are found {found}, each a folder named after \
             it holding a SKILL.md; a nearer one replaces a farther one of the same name. The \
             user invokes one with `/name` or `@skill:name`, and `/skills` lists them."
        ))
    }

    fn host_line(&self) -> String {
        let host = describe(self.host);
        let cwd = self.host.cwd.as_deref().unwrap_or("an unknown directory");
        match self.hosting {
            Hosting::Local | Hosting::Background => format!(
                "You run on the user's machine, {host}. Your tools act on it, from {cwd}. \
                 That is the user's working directory for this request: the project or files \
                 they mean by \"here\" or \"this\" are likely in it, so look there (list, read, \
                 search, run commands) when a request may depend on local files; relative paths \
                 resolve against it."
            ),
            Hosting::Served { listen } => format!(
                "You run on a hey host, {host}, served by `hey --serve` listening on {listen}. \
                 Your tools act on the host, from {cwd}, or on the machine a call names. Treat {cwd} as the working directory for the \
                 request: when it may depend on local files, inspect them there rather than \
                 guessing; relative paths resolve against it."
            ),
        }
    }

    fn user_line(&self) -> Option<String> {
        match self.client {
            Some(ClientInfo {
                machine,
                remote,
                url,
                lent,
                ..
            }) => {
                let cwd = machine
                    .cwd
                    .as_deref()
                    .map(|cwd| format!(", working in {cwd},"))
                    .unwrap_or_default();
                let reach = lent.as_ref().map_or_else(String::new, |lent| format!(
                    " `{}` supplied client tool definitions for this run. This does not mean it \
                     is still following. If it disconnects, carry on with the host and synced \
                     files. If blocked by its absence, use `resume_on_reconnect` to continue \
                     when it comes back.",
                    lent.machine,
                ));
                Some(format!(
                    "Client context supplied for the run describes {}{cwd} and remote \
                     `{remote}` at {url}.{reach}",
                    describe(machine)
                ))
            }
            None => None,
        }
    }

    /// Shell guidance, for whichever machines in play run Windows.
    fn windows_line(&self) -> Option<String> {
        let host_windows = self.host.os == "windows";
        let client_windows = self.client.is_some_and(|c| c.machine.os == "windows");
        let on = match (host_windows, client_windows) {
            (false, false) => return None,
            (true, true) => "the host and the user's machine run",
            (true, false) => "the host runs",
            (false, true) => "the user's machine runs",
        };
        Some(format!(
            "Because {on} Windows, a `shell` call there must use a shell and commands Windows \
             supports: do not assume `sh`, bash, or Unix tools such as `ls`, `cat`, `grep`, \
             `sed`, `head` or `rm`, and do not write `&&`, `$(...)`, `/dev/null` or \
             `~` paths. Use PowerShell or cmd syntax, or the shell the tool's description \
             names (for example Nushell), and Windows paths. Prefer the dedicated `read`, \
             `write`, `edit`, `list`, `search`, `move` and `delete` tools over shell \
             commands. If a call fails with `program not found`, the shell is not available \
             there; switch to a supported one instead of retrying."
        ))
    }

    fn config_line(&self, config: &str) -> String {
        let missing = match Path::new(config).exists() {
            true => "",
            false => " (not created yet, so every option has its default)",
        };
        let (whose, restart) = match self.hosting {
            Hosting::Local | Hosting::Background => ("hey's", "in the next answer"),
            Hosting::Served { .. } => ("The host's", "in the next answer"),
        };
        format!(
            "{whose} config file is {config}{missing}. It sets the model, tools and their \
             permissions, MCP servers and memory; every option, with its default, is documented \
             at {DEFAULTS}. Changes take effect {restart}."
        )
    }
}

/// `name` (os, arch), or the platform alone when the name is unknown.
fn describe(machine: &Machine) -> String {
    let platform = format!("{}, {}", machine.os, machine.arch);
    match &machine.hostname {
        Some(name) => format!("`{name}` ({platform})"),
        None => format!("a {platform} machine"),
    }
}
