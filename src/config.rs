/* -------------------------------------------------------------------------- */
/*                                 config.rs                                  */
/* -------------------------------------------------------------------------- */

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Deserializer, Serialize};
use toml_edit::{DocumentMut, Item, TableLike, Value};

use crate::permissions::{self, Permission};

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub model: String,
    pub thinking: Option<Thinking>,
    pub system_prompt: Option<String>,
    pub max_tokens: Option<u64>,
    pub max_turns: usize,
    pub greetings: bool,
    /// What `greetings` shows when starting; nothing when empty.
    pub welcome_message: String,
    /// Stay in the REPL after answering a message given on the command
    /// line, as `--interactive` does.
    pub interactive: bool,
    pub providers: Providers,
    pub display: Display,
    pub editor: Editor,
    pub sessions: Sessions,
    pub shared: Shared,
    pub sync: Sync,
    pub memory: Memory,
    pub compaction: Compaction,
    pub instructions: Instructions,
    pub checkpoints: Checkpoints,
    pub notifications: Notifications,
    pub goal: Goal,
    /// Commands run at points of a conversation, by event.
    pub hooks: crate::hooks::Config,
    pub tools: Tools,
    pub subagents: Subagents,
    /// Where a remote host's agents may work on each machine, by its name.
    pub machines: BTreeMap<String, Directories>,
    pub mcp_servers: BTreeMap<String, McpServer>,
    pub remote: Option<String>,
    pub remotes: BTreeMap<String, Remote>,
    pub server: Server,
    pub log: Log,
    /// Settings for particular machines or operating systems, merged over
    /// the rest on those; see [`Config::load`].
    pub on: BTreeMap<String, toml::Table>,
    /// The file this was read from, or would be once created.
    #[serde(skip)]
    pub file: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            model: "openai/gpt-5.5".into(),
            thinking: None,
            system_prompt: None,
            max_tokens: None,
            max_turns: 150,
            greetings: true,
            welcome_message: "Hey!".into(),
            interactive: false,
            providers: Providers::default(),
            display: Display::default(),
            editor: Editor::default(),
            sessions: Sessions::default(),
            shared: Shared::default(),
            sync: Sync::default(),
            memory: Memory::default(),
            compaction: Compaction::default(),
            instructions: Instructions::default(),
            checkpoints: Checkpoints::default(),
            notifications: Notifications::default(),
            goal: Goal::default(),
            hooks: BTreeMap::new(),
            tools: Tools::default(),
            subagents: Subagents::default(),
            machines: BTreeMap::new(),
            mcp_servers: BTreeMap::new(),
            remote: None,
            remotes: BTreeMap::new(),
            server: Server::default(),
            log: Log::default(),
            on: BTreeMap::new(),
            file: None,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Notifications {
    pub ntfy_url: Option<String>,
    /// A Firebase service account key, to send to the Android app.
    pub fcm_key_file: Option<String>,
}

impl Config {
    /// The config at `path`, else the default file if it exists, else the defaults.
    ///
    /// One file can serve a host and its clients: tables under `[on.NAME]`
    /// are merged over the top level on the machine called NAME (its host
    /// name, or `HEY_MACHINE`) or running the operating system NAME
    /// (`linux`, `macos`, `windows`), the system's first. Tables merge key
    /// by key; any other value, a list included, is replaced.
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let file = path
            .map(Path::to_path_buf)
            .or_else(|| config_dir().map(|dir| dir.join("hey.toml")));
        let mut config = match &file {
            Some(file) if path.is_some() || file.exists() => {
                let text = fs::read_to_string(file)
                    .with_context(|| format!("failed to read config {}", file.display()))?;
                // The toml error names the line and column and shows the
                // source line; `{:#}` keeps it after this path.
                Self::parse(&text, &crate::toolbox::machine_name(), std::env::consts::OS)
                    .with_context(|| format!("invalid config {}", file.display()))?
            }
            _ => Self::default(),
        };
        config.file = file;
        Ok(config)
    }

    /// The config in `text` as machine `machine` running system `os` reads it.
    fn parse(text: &str, machine: &str, os: &str) -> Result<Self> {
        let config: Self = toml::from_str(text)?;
        if config.on.is_empty() {
            return config.validate_mcp_names();
        }
        let mut root: toml::Table = toml::from_str(text)?;
        root.remove("on");
        // Every overlay is checked, so a typo in another machine's shows up
        // here too, but only those that apply are used.
        let mut applied = root.clone();
        for (name, overlay) in &config.on {
            let mut merged = root.clone();
            merge(&mut merged, overlay.clone());
            toml::Value::Table(merged)
                .try_into::<Self>()
                .map_err(anyhow::Error::from)
                .and_then(Self::validate_mcp_names)
                .with_context(|| format!("in `[on.{name}]`"))?;
        }
        for name in [os, machine] {
            if let Some(overlay) = config.on.get(name) {
                merge(&mut applied, overlay.clone());
            }
        }
        toml::Value::Table(applied)
            .try_into::<Self>()?
            .validate_mcp_names()
    }

    fn validate_mcp_names(self) -> Result<Self> {
        anyhow::ensure!(
            !self.mcp_servers.contains_key(crate::mcp::deferred::BUILTIN),
            "MCP server name `builtin` is reserved for hey's tools"
        );
        Ok(self)
    }
}

/// Merges `overlay` into `base`: tables key by key, anything else replaced.
fn merge(base: &mut toml::Table, overlay: toml::Table) {
    for (key, value) in overlay {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(base)), toml::Value::Table(overlay)) => merge(base, overlay),
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

/// A setting changed in the REPL, which is saved so it outlasts the session.
#[derive(Debug, Clone, Copy)]
pub enum Setting<'a> {
    Model(&'a str),
    Thinking(Option<Thinking>),
    Theme(&'a str),
}

impl Setting<'_> {
    /// Whether the host running the agent reads it from its config, rather
    /// than the terminal showing the conversation.
    pub fn is_hosts(self) -> bool {
        matches!(self, Setting::Model(_) | Setting::Thinking(_))
    }

    pub fn save(self, file: &Path) -> Result<()> {
        edit(file, |document| {
            match self {
                Setting::Model(model) => set(document.as_table_mut(), "model", model),
                Setting::Thinking(Some(level)) => {
                    set(document.as_table_mut(), "thinking", level.as_str())
                }
                Setting::Thinking(None) => drop(document.remove("thinking")),
                Setting::Theme(theme) => {
                    let display = document
                        .entry("display")
                        .or_insert(toml_edit::table())
                        .as_table_like_mut()
                        .context("its `display` is not a table")?;
                    set(display, "theme", theme);
                }
            }
            Ok(())
        })
    }
}

/// Changes the config at `file`, or creates it, keeping the rest of the
/// file as the user wrote it.
pub fn edit(file: &Path, change: impl FnOnce(&mut DocumentMut) -> Result<()>) -> Result<()> {
    let text = match fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let mut document: DocumentMut = text.parse()?;
    change(&mut document)?;
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    crate::fsio::write_atomic(file, document.to_string())
        .with_context(|| format!("failed to write config {}", file.display()))?;
    Ok(())
}

/// Sets `key` in `table`, keeping the comments around it.
fn set(table: &mut dyn TableLike, key: &str, value: &str) {
    let mut new = Value::from(value);
    let item = table.entry(key).or_insert(Item::None);
    if let Some(old) = item.as_value() {
        *new.decor_mut() = old.decor().clone();
    }
    *item = Item::Value(new);
}

/// How much the model reasons before answering. Unset leaves it to the
/// model's default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Thinking {
    Off,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Thinking {
    pub const ALL: [Thinking; 7] = [
        Thinking::Off,
        Thinking::Minimal,
        Thinking::Low,
        Thinking::Medium,
        Thinking::High,
        Thinking::Xhigh,
        Thinking::Max,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Thinking::Off => "off",
            Thinking::Minimal => "minimal",
            Thinking::Low => "low",
            Thinking::Medium => "medium",
            Thinking::High => "high",
            Thinking::Xhigh => "xhigh",
            Thinking::Max => "max",
        }
    }
}

impl std::str::FromStr for Thinking {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|level| level.as_str().eq_ignore_ascii_case(text))
            .ok_or_else(|| {
                let levels = Self::ALL.map(Thinking::as_str).join(", ");
                format!("unknown thinking level `{text}`; use one of {levels}")
            })
    }
}

impl From<Thinking> for rig_core::completion::Reasoning {
    fn from(thinking: Thinking) -> Self {
        use rig_core::completion::{Effort, Reasoning};
        match thinking {
            Thinking::Off => Reasoning::Off,
            Thinking::Minimal => Reasoning::Effort(Effort::Minimal),
            Thinking::Low => Reasoning::Effort(Effort::Low),
            Thinking::Medium => Reasoning::Effort(Effort::Medium),
            Thinking::High => Reasoning::Effort(Effort::High),
            Thinking::Xhigh => Reasoning::Effort(Effort::XHigh),
            Thinking::Max => Reasoning::Effort(Effort::Max),
        }
    }
}

/// Settings for a vendor, by the name model references start with.
pub type Providers = BTreeMap<String, Provider>;

/// The base URL `[providers.<vendor>]` names, expanded.
pub fn base_url(providers: &Providers, vendor: &str) -> Result<Option<String>> {
    providers
        .get(vendor)
        .and_then(|provider| provider.base_url.as_deref())
        .map(expand)
        .transpose()
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Provider {
    pub base_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Display {
    pub syntax_highlighting: bool,
    pub theme: String,
    pub wrap_width: usize,
    pub colors: bool,
    pub animations: bool,
    pub thinking_output: Output,
    pub tool_output: Output,
    pub subagent_output: Output,
    /// How the changes a call makes to a file are laid out.
    pub diff_layout: DiffLayout,
    /// Seconds an activity runs before its REPL preview can appear.
    pub preview_after_secs: u64,
    /// Seconds an answer takes before its end is notified; 0 never does.
    pub notify_after_secs: u64,
}

impl Default for Display {
    fn default() -> Self {
        Self {
            syntax_highlighting: true,
            theme: "ansi".into(),
            wrap_width: 100,
            colors: true,
            animations: true,
            thinking_output: Output::Hidden,
            tool_output: Output::Hidden,
            subagent_output: Output::Preview,
            diff_layout: DiffLayout::Unified,
            preview_after_secs: 5,
            notify_after_secs: 0,
        }
    }
}

/// How much shows of what the agent does besides answering: its reasoning,
/// what its tool calls write or print, what its subagents do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Output {
    Full,
    Preview,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffLayout {
    /// Removed lines above the added ones.
    Unified,
    /// Removed lines beside the added ones.
    Split,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditMode {
    Emacs,
    Vi,
    Helix,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RightPrompt {
    Off,
    Short,
    Full,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Editor {
    pub mode: EditMode,
    pub bracketed_paste: bool,
    pub history: bool,
    pub history_size: usize,
    pub right_prompt: RightPrompt,
    pub send_while_answering: WhileAnswering,
    pub outline_edit: OutlineEdit,
}

/// How the outline edits a selected user message.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutlineEdit {
    #[default]
    InPlace,
    Fork,
}

/// What Enter does with a message typed while an answer is in progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WhileAnswering {
    Ask,
    Steer,
    Queue,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            mode: EditMode::Emacs,
            bracketed_paste: true,
            history: true,
            history_size: 1000,
            right_prompt: RightPrompt::Short,
            send_while_answering: WhileAnswering::Ask,
            outline_edit: OutlineEdit::default(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sessions {
    dir: Option<String>,
    /// Automatically archive inactive conversations and move older logs to trash.
    pub auto_retention: bool,
    /// Keep every conversation as a Markdown file, redrawn as it goes, to
    /// read in an editor, `bat` or Obsidian.
    markdown: bool,
    /// Where those files go; `<data dir>/hey/markdown` unless set.
    markdown_dir: Option<String>,
}

impl Default for Sessions {
    fn default() -> Self {
        Self {
            dir: None,
            auto_retention: false,
            markdown: true,
            markdown_dir: None,
        }
    }
}

impl Sessions {
    /// Where the Markdown of conversations is kept; none when `markdown` is off.
    pub fn markdown_dir(&self) -> Result<Option<PathBuf>> {
        if !self.markdown {
            return Ok(None);
        }
        match &self.markdown_dir {
            Some(dir) => expand_path(dir).map(Some),
            None => data_dir()
                .map(|dir| Some(dir.join("markdown")))
                .context("set `sessions.markdown_dir`"),
        }
    }

    pub fn dir(&self) -> Result<PathBuf> {
        match &self.dir {
            Some(dir) => expand_path(dir),
            None => data_dir()
                .map(|dir| dir.join("sessions"))
                .context("set `sessions.dir`"),
        }
    }
}

/// What hey records of what it does, in a log file a day.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Log {
    /// What is recorded, as `tracing` filter directives; `HEY_LOG` overrides it.
    pub filter: String,
    /// Record prompts, replies and tool arguments and results too.
    pub content: bool,
    dir: Option<String>,
}

impl Default for Log {
    fn default() -> Self {
        Self {
            filter: "warn,hey=info,rig=info".into(),
            content: false,
            dir: None,
        }
    }
}

impl Log {
    pub fn dir(&self) -> Result<PathBuf> {
        match &self.dir {
            Some(dir) => expand_path(dir),
            None => cache_dir()
                .map(|dir| dir.join("logs"))
                .context("set `log.dir`"),
        }
    }
}

/// The host's repository of files any client can attach with `@shared:`.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Shared {
    dir: Option<String>,
}

impl Shared {
    pub fn dir(&self) -> Result<PathBuf> {
        match &self.dir {
            Some(dir) => expand_path(dir),
            None => data_dir()
                .map(|dir| dir.join("shared"))
                .context("set `shared.dir`"),
        }
    }
}

/// Files, folders and git repositories a client copies to its remote host,
/// and where the host keeps what clients copied.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sync {
    /// Paths on this machine to keep copied on the host.
    pub paths: Vec<String>,
    /// Seconds between pushes.
    pub interval_secs: u64,
    dir: Option<String>,
}

impl Default for Sync {
    fn default() -> Self {
        Self {
            paths: Vec::new(),
            interval_secs: 30,
            dir: None,
        }
    }
}

impl Sync {
    pub fn interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.interval_secs.max(1))
    }

    /// Where the host keeps synced copies, by machine and name.
    pub fn dir(&self) -> Result<PathBuf> {
        match &self.dir {
            Some(dir) => expand_path(dir),
            None => data_dir()
                .map(|dir| dir.join("sync"))
                .context("set `sync.dir`"),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Memory {
    pub enabled: bool,
    /// The model that decides what to remember; else the conversation's.
    pub model: Option<String>,
    /// The model that places memories by meaning, to recall the closest.
    pub embedding_model: String,
    /// Most memories one recall gives.
    pub recall: usize,
    file: Option<String>,
}

impl Default for Memory {
    fn default() -> Self {
        Self {
            enabled: true,
            model: None,
            embedding_model: "ollama/qwen3-embedding:0.6b".into(),
            recall: 20,
            file: None,
        }
    }
}

impl Memory {
    pub fn file(&self) -> Result<PathBuf> {
        match &self.file {
            Some(file) => expand_path(file),
            None => data_dir()
                .map(|dir| dir.join("memories.md"))
                .context("set `memory.file`"),
        }
    }
}

/// When and how a conversation's older messages are replaced by a summary.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Compaction {
    /// Compact on its own once `threshold` is passed; `/compact` and the
    /// model's `compact` tool work either way.
    pub auto: bool,
    /// Tokens a model call may take in and give back before the
    /// conversation is compacted; at most 90% of the model's window.
    pub threshold: u64,
    /// The model that writes summaries; else the conversation's.
    pub model: Option<String>,
}

impl Default for Compaction {
    fn default() -> Self {
        Self {
            auto: true,
            threshold: 400_000,
            model: None,
        }
    }
}

/// Which project instructions, `AGENTS.md` files, the model is given.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Instructions {
    pub enabled: bool,
    /// Most bytes of them, together; the rest is cut.
    pub max_bytes: usize,
}

impl Default for Instructions {
    fn default() -> Self {
        Self {
            enabled: true,
            max_bytes: 32 * 1024,
        }
    }
}

/// How `/goal` judges whether its condition is met.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Goal {
    /// The model that judges; else `compaction.model`, else the
    /// conversation's.
    pub model: Option<String>,
    /// Most times one message is answered again for a goal not yet met.
    pub max_rounds: usize,
}

impl Default for Goal {
    fn default() -> Self {
        Self {
            model: None,
            max_rounds: 10,
        }
    }
}

/// Whether answers keep the files they change as they were, for `/undo`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Checkpoints {
    pub enabled: bool,
}

impl Default for Checkpoints {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tools {
    /// Run every tool without asking, whatever `default` and `permissions` say.
    pub allow_all: bool,
    pub default: Permission,
    /// What `shell` and `spawn_process` run a command with.
    pub shell: crate::sh::Shell,
    #[serde(deserialize_with = "over_default_rules")]
    pub permissions: BTreeMap<String, Permission>,
    /// Most bytes of a result from an MCP tool, `fetch` or `web_search` the
    /// model reads.
    #[serde(alias = "mcp_result_bytes")]
    pub result_bytes: usize,
    /// Legacy setting, accepted for compatibility. Stock hey always defers MCP.
    pub defer_mcp_above: Option<usize>,
}

impl Default for Tools {
    fn default() -> Self {
        Self {
            allow_all: false,
            default: Permission::Confirm,
            shell: crate::sh::Shell::default(),
            permissions: permissions::default_rules(),
            result_bytes: 16 * 1024,
            defer_mcp_above: None,
        }
    }
}

/// The user's rules extend the defaults rather than replace them, so adding
/// `shell = "allow"` keeps the read-only tools allowed.
fn over_default_rules<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, Permission>, D::Error> {
    let mut rules = permissions::default_rules();
    rules.extend(BTreeMap::deserialize(deserializer)?);
    Ok(rules)
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Subagents {
    /// Offer the agent the tool that starts subagents.
    pub enabled: bool,
    /// The model subagents use; else their parent's.
    pub model: Option<String>,
}

impl Default for Subagents {
    fn default() -> Self {
        Self {
            enabled: true,
            model: None,
        }
    }
}

/// Directories a remote host's agents may use on a machine without asking,
/// and those they are kept out of, which win.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Directories {
    pub allow: Vec<String>,
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "RawMcpServer")]
pub struct McpServer {
    pub transport: McpTransport,
    /// The only tools offered to the model, by the server's names for them;
    /// all of them when unset. Every tool offered costs prompt tokens on
    /// every model call, whether or not it is used.
    pub tools: Option<BTreeSet<String>>,
    /// Whether its tools are left out of what the model is told, to be
    /// found with `tool_search` and called with `mcp_call`.
    pub deferred: bool,
}

#[derive(Debug, Clone)]
pub enum McpTransport {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        headers: BTreeMap<String, String>,
        oauth: bool,
        oauth_scopes: Vec<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMcpServer {
    /// Redundant with `command`/`url`, but accepted so entries copied from
    /// other clients' docs work as written.
    #[serde(rename = "type")]
    transport: Option<Transport>,
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    oauth: bool,
    #[serde(default)]
    oauth_scopes: Vec<String>,
    tools: Option<BTreeSet<String>>,
    #[serde(default)]
    deferred: bool,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Transport {
    #[serde(alias = "local")]
    Stdio,
    #[serde(alias = "remote", alias = "streamable-http", alias = "streamableHttp")]
    Http,
}

impl TryFrom<RawMcpServer> for McpServer {
    type Error = &'static str;

    fn try_from(raw: RawMcpServer) -> Result<Self, Self::Error> {
        let local_only = !raw.args.is_empty() || !raw.env.is_empty();
        if raw.oauth && raw.url.is_none() {
            return Err("`oauth` requires a remote server (`url`)");
        }
        if !raw.oauth_scopes.is_empty() && !raw.oauth {
            return Err("`oauth_scopes` requires `oauth = true`");
        }
        if raw.oauth_scopes.iter().any(|scope| {
            scope.is_empty()
                || !scope
                    .bytes()
                    .all(|b| matches!(b, b'!' | b'#'..=b'[' | b']'..=b'~'))
        }) {
            return Err("each `oauth_scopes` entry must be one OAuth scope token");
        }
        if raw.oauth
            && raw
                .headers
                .keys()
                .any(|h| h.eq_ignore_ascii_case("authorization"))
        {
            return Err("`oauth` cannot be combined with a static Authorization header");
        }
        let transport = match (raw.command, raw.url) {
            (Some(_), Some(_)) => Err("set either `command` or `url`, not both"),
            (None, None) => Err("set `command` for a local server or `url` for a remote one"),
            (Some(_), None) if !raw.headers.is_empty() => {
                Err("`headers` only applies to a remote server (`url`)")
            }
            (None, Some(_)) if local_only => {
                Err("`args` and `env` only apply to a local server (`command`)")
            }
            (Some(command), None) => Ok(McpTransport::Stdio {
                command,
                args: raw.args,
                env: raw.env,
            }),
            (None, Some(url)) => Ok(McpTransport::Http {
                url,
                headers: raw.headers,
                oauth: raw.oauth,
                oauth_scopes: raw.oauth_scopes,
            }),
        }?;
        match (raw.transport, &transport) {
            (Some(Transport::Stdio), McpTransport::Http { .. }) => {
                Err("a local (`stdio`) server is started with `command`, not `url`")
            }
            (Some(Transport::Http), McpTransport::Stdio { .. }) => {
                Err("a remote (`http`) server is reached at a `url`, not a `command`")
            }
            _ => Ok(Self {
                transport,
                tools: raw.tools,
                deferred: raw.deferred,
            }),
        }
    }
}

/// A host that runs the agent and keeps its threads, reached by `hey --remote`.
#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "RawRemote")]
pub struct Remote {
    pub url: String,
    pub token: TokenSource,
    /// Discover the WorkOS client ID from this remote over HTTPS.
    pub workos: bool,
    pub workos_client_id: Option<String>,
    /// Sent with every request, for a proxy in front of the host that wants
    /// its own credentials, such as Cloudflare Access.
    pub headers: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRemote {
    url: String,
    token: Option<String>,
    token_file: Option<String>,
    #[serde(default)]
    workos: bool,
    workos_client_id: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
}

impl TryFrom<RawRemote> for Remote {
    type Error = &'static str;

    fn try_from(raw: RawRemote) -> Result<Self, Self::Error> {
        if raw.workos && raw.workos_client_id.is_some() {
            return Err("set either `workos = true` or `workos_client_id`, not both");
        }
        if raw.token.is_some() || raw.token_file.is_some() {
            if raw.workos {
                return Err("workos = true cannot be used with token or token_file");
            }
            if raw.workos_client_id.is_some() {
                return Err("workos_client_id cannot be used with token or token_file");
            }
        }
        Ok(Self {
            url: raw.url,
            token: TokenSource::new(raw.token, raw.token_file)?,
            workos: raw.workos,
            workos_client_id: raw.workos_client_id,
            headers: raw.headers,
        })
    }
}

const DEFAULT_LISTEN: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 7700);

/// How `hey --serve` hosts the agent for remote clients.
#[derive(Debug, Deserialize)]
#[serde(try_from = "RawServer")]
pub struct Server {
    pub listen: SocketAddr,
    pub token: TokenSource,
    pub workos: Option<crate::workos_auth::Policy>,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            listen: DEFAULT_LISTEN,
            token: TokenSource::Kept,
            workos: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawServer {
    listen: SocketAddr,
    token: Option<String>,
    token_file: Option<String>,
    workos: Option<crate::workos_auth::Policy>,
}

impl Default for RawServer {
    fn default() -> Self {
        Self {
            listen: DEFAULT_LISTEN,
            token: None,
            token_file: None,
            workos: None,
        }
    }
}

impl TryFrom<RawServer> for Server {
    type Error = &'static str;

    fn try_from(raw: RawServer) -> Result<Self, Self::Error> {
        if raw
            .workos
            .as_ref()
            .is_some_and(|p| !crate::workos_auth::validate_policy(p))
        {
            return Err(
                "server.workos requires a WorkOS client ID and a nonempty explicit user allowlist",
            );
        }
        Ok(Self {
            listen: raw.listen,
            token: TokenSource::new(raw.token, raw.token_file)?,
            workos: raw.workos,
        })
    }
}

/// Where the token a host and its clients share comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenSource {
    /// `token`: the token itself, which may name environment variables.
    Value(String),
    /// `token_file`: a file holding just the token, such as one in a folder
    /// synced between the host and its clients.
    File(String),
    /// Neither: hey keeps the token itself.
    Kept,
}

impl TokenSource {
    fn new(token: Option<String>, token_file: Option<String>) -> Result<Self, &'static str> {
        match (token, token_file) {
            (Some(_), Some(_)) => Err("set either `token` or `token_file`, not both"),
            (Some(token), None) => Ok(Self::Value(token)),
            (None, Some(path)) => Ok(Self::File(path)),
            (None, None) => Ok(Self::Kept),
        }
    }
}

pub fn config_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("hey"))
}

pub fn data_dir() -> Result<PathBuf> {
    dirs::data_dir()
        .map(|dir| dir.join("hey"))
        .context("no data directory on this platform")
}

pub fn cache_dir() -> Option<PathBuf> {
    dirs::cache_dir().map(|dir| dir.join("hey"))
}

/// Expands `~` and environment variables, as a shell would.
pub fn expand_path(path: &str) -> Result<PathBuf> {
    Ok(PathBuf::from(expand(path.trim())?))
}

/// Expands `~` and `$VAR`/`${VAR}`, so secrets can stay in the environment.
pub fn expand(text: &str) -> Result<String> {
    shellexpand::full(text)
        .map(|expanded| expanded.into_owned())
        .with_context(|| format!("cannot expand {text:?}"))
}

/// Configured `headers`, with their values expanded.
pub fn expand_headers<C>(headers: &BTreeMap<String, String>) -> Result<C>
where
    C: FromIterator<(http::HeaderName, http::HeaderValue)>,
{
    headers
        .iter()
        .map(|(name, value)| {
            let name = http::HeaderName::try_from(name.as_str())
                .with_context(|| format!("invalid header name {name:?}"))?;
            let value = http::HeaderValue::try_from(expand(value)?)
                .with_context(|| format!("invalid value for header {name}"))?;
            Ok((name, value))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_extend_defaults_and_servers_are_local_or_remote() {
        let config: Config = toml::from_str(
            r#"
            model = "anthropic/claude-opus-5-5"
            thinking = "high"

            [tools]
            mcp_result_bytes = 8192

            [tools.permissions]
            shell = "allow"
            "mcp:github" = "deny"

            [mcp_servers.github]
            command = "github-mcp-server"
            args = ["stdio"]

            [mcp_servers.docs]
            type = "remote"
            url = "https://example.com/mcp"
            headers = { Authorization = "Bearer ${TOKEN}" }
            tools = ["search"]
            deferred = true
            "#,
        )
        .unwrap();

        assert_eq!(config.tools.default, Permission::Confirm);
        assert_eq!(config.tools.result_bytes, 8192);
        assert_eq!(config.thinking, Some(Thinking::High));
        assert_eq!(config.tools.permissions["read"], Permission::Allow);
        assert_eq!(config.tools.permissions["shell"], Permission::Allow);
        assert_eq!(config.tools.permissions["mcp:github"], Permission::Deny);
        let (github, docs) = (&config.mcp_servers["github"], &config.mcp_servers["docs"]);
        assert!(matches!(github.transport, McpTransport::Stdio { .. }));
        assert!(github.tools.is_none());
        assert!(matches!(docs.transport, McpTransport::Http { .. }));
        assert_eq!(docs.tools, Some(BTreeSet::from(["search".to_owned()])));
        assert!(docs.deferred && !github.deferred);
        assert!(config.display.syntax_highlighting);
    }

    #[test]
    fn overlays_apply_to_their_machine_and_system_only() {
        let text = r#"
            model = "a/base"
            max_turns = 10
            [display]
            theme = "base"
            wrap_width = 90
            [on.windows.display]
            theme = "win"
            [on.fermi]
            model = "a/fermi"
            [on.fermi.display]
            wrap_width = 120
            [mcp_servers.x]
            command = "x"
            [on.fermi.mcp_servers.y]
            command = "y"
        "#;
        let fermi = Config::parse(text, "fermi", "linux").unwrap();
        assert_eq!(fermi.model, "a/fermi");
        assert_eq!(
            (fermi.display.theme.as_str(), fermi.display.wrap_width),
            ("base", 120)
        );
        assert_eq!(fermi.mcp_servers.len(), 2);
        assert_eq!(fermi.max_turns, 10);
        let imkant = Config::parse(text, "imkant", "windows").unwrap();
        assert_eq!(imkant.model, "a/base");
        assert_eq!(
            (imkant.display.theme.as_str(), imkant.display.wrap_width),
            ("win", 90)
        );
        assert_eq!(imkant.mcp_servers.len(), 1);
        // Another machine's typo is still reported.
        let error = Config::parse("[on.other]\nmax_turn = 3\n", "fermi", "linux").unwrap_err();
        assert!(format!("{error:#}").contains("[on.other]"), "{error:#}");
    }

    #[test]
    fn outline_edits_in_place_unless_configured_to_fork() {
        let defaults: Config = toml::from_str("").unwrap();
        let fork: Config = toml::from_str("[editor]\noutline_edit = 'fork'").unwrap();
        assert_eq!(defaults.editor.outline_edit, OutlineEdit::InPlace);
        assert_eq!(fork.editor.outline_edit, OutlineEdit::Fork);
    }

    #[test]
    fn documented_defaults_match_the_code() {
        let documented: Config = toml::from_str(include_str!("../defaults.toml")).unwrap();
        let built_in = Config::default();
        assert_eq!(documented.model, built_in.model);
        assert_eq!(documented.max_turns, built_in.max_turns);
        assert_eq!(documented.greetings, built_in.greetings);
        assert_eq!(documented.welcome_message, built_in.welcome_message);
        assert_eq!(documented.interactive, built_in.interactive);
        assert_eq!(documented.display.theme, built_in.display.theme);
        assert_eq!(documented.display.wrap_width, built_in.display.wrap_width);
        assert_eq!(
            documented.display.thinking_output,
            built_in.display.thinking_output
        );
        assert_eq!(documented.display.tool_output, built_in.display.tool_output);
        assert_eq!(
            documented.display.subagent_output,
            built_in.display.subagent_output
        );
        assert_eq!(documented.display.diff_layout, built_in.display.diff_layout);
        assert_eq!(documented.editor.mode, built_in.editor.mode);
        assert_eq!(documented.editor.history_size, built_in.editor.history_size);
        assert_eq!(documented.editor.right_prompt, built_in.editor.right_prompt);
        assert_eq!(
            documented.editor.send_while_answering,
            built_in.editor.send_while_answering
        );
        assert_eq!(documented.editor.outline_edit, built_in.editor.outline_edit);
        assert_eq!(documented.memory.enabled, built_in.memory.enabled);
        assert_eq!(documented.memory.recall, built_in.memory.recall);
        assert_eq!(
            documented.memory.embedding_model,
            built_in.memory.embedding_model
        );
        assert_eq!(documented.compaction.auto, built_in.compaction.auto);
        assert_eq!(
            documented.compaction.threshold,
            built_in.compaction.threshold
        );
        assert_eq!(documented.compaction.model, built_in.compaction.model);
        assert_eq!(
            documented.instructions.enabled,
            built_in.instructions.enabled
        );
        assert_eq!(
            documented.instructions.max_bytes,
            built_in.instructions.max_bytes
        );
        assert_eq!(documented.checkpoints.enabled, built_in.checkpoints.enabled);
        assert_eq!(documented.goal.model, built_in.goal.model);
        assert_eq!(documented.goal.max_rounds, built_in.goal.max_rounds);
        assert!(documented.hooks.is_empty());
        assert_eq!(documented.tools.allow_all, built_in.tools.allow_all);
        assert_eq!(documented.tools.default, built_in.tools.default);
        assert_eq!(documented.tools.shell, built_in.tools.shell);
        assert_eq!(documented.tools.permissions, built_in.tools.permissions);
        assert_eq!(documented.tools.result_bytes, built_in.tools.result_bytes);
        assert_eq!(
            documented.tools.defer_mcp_above,
            built_in.tools.defer_mcp_above
        );
        assert_eq!(
            documented.display.preview_after_secs,
            built_in.display.preview_after_secs
        );
        assert_eq!(
            documented.display.notify_after_secs,
            built_in.display.notify_after_secs
        );
        assert_eq!(documented.subagents.enabled, built_in.subagents.enabled);
        assert_eq!(documented.subagents.model, built_in.subagents.model);
        assert_eq!(documented.server.listen, built_in.server.listen);
        assert_eq!(documented.log.filter, built_in.log.filter);
        assert_eq!(documented.log.content, built_in.log.content);
    }

    #[test]
    fn rejects_mistakes_with_a_reason() {
        let error = |text| toml::from_str::<Config>(text).unwrap_err().to_string();
        assert!(
            error("[mcp_servers.x]\nurl = \"u\"\nargs = [\"a\"]").contains("only apply to a local")
        );
        assert!(error("[mcp_servers.x]\nargs = []").contains("set `command`"));
        assert!(
            error("[mcp_servers.x]\ntype = \"http\"\ncommand = \"c\"").contains("not a `command`")
        );
        assert!(error("wrap_width = 80").contains("unknown field"));
        assert!(error("[tools]\ndefault = \"maybe\"").contains("unknown variant"));
        assert!(error("[tools]\nshell = []").contains("needs a program"));
        assert!(error("[tools]\nshell = [\" \", \"-c\"]").contains("needs a program"));
        assert!(error("thinking = \"huge\"").contains("unknown variant"));
        assert!(error("[server]\ntoken = \"t\"\ntoken_file = \"f\"").contains("not both"));
    }

    #[test]
    fn mcp_oauth_requires_http_and_cannot_override_a_static_token() {
        let config = Config::parse(
            "[on.fermi.mcp_servers.workos]\nurl = 'https://mcp.workos.com/mcp'\noauth = true\noauth_scopes = ['docs:read']",
            "fermi", "linux",
        ).unwrap();
        assert!(matches!(&config.mcp_servers["workos"].transport,
            McpTransport::Http { oauth: true, oauth_scopes, .. } if oauth_scopes == &["docs:read"]));
        for (fields, message) in [
            ("command = 'tool'\noauth = true", "requires a remote server"),
            (
                "url = 'https://example.com'\noauth_scopes = ['read']",
                "requires `oauth = true`",
            ),
            (
                "url = 'https://example.com'\noauth = true\noauth_scopes = ['read write']",
                "one OAuth scope token",
            ),
            (
                "url = 'https://example.com'\noauth = true\nheaders = { aUtHoRiZaTiOn = 'Bearer x' }",
                "static Authorization header",
            ),
        ] {
            let error =
                toml::from_str::<Config>(&format!("[mcp_servers.x]\n{fields}")).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }

    #[test]
    fn builtin_is_reserved_even_in_another_machines_overlay() {
        for config in [
            "[mcp_servers.builtin]\ncommand = 'tool'",
            "[on.other.mcp_servers.builtin]\ncommand = 'tool'",
        ] {
            let error = Config::parse(config, "here", "linux").unwrap_err();
            assert!(format!("{error:#}").contains("`builtin` is reserved"));
        }
    }

    #[test]
    fn load_errors_name_file_line_and_key() {
        let dir = std::env::temp_dir().join(format!("hey-load-err-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("hey.toml");
        let load = |text: &str| {
            fs::write(&file, text).unwrap();
            format!("{:#}", Config::load(Some(&file)).unwrap_err())
        };
        let syntax = load("model = \"a\"\nmax_turns = = 3\n");
        assert!(syntax.contains(&file.display().to_string()), "{syntax}");
        assert!(syntax.contains("line 2, column"), "{syntax}");
        assert!(syntax.contains("max_turns = = 3"), "{syntax}");
        let typo = load("max_turn = 3\n");
        assert!(typo.contains(&file.display().to_string()), "{typo}");
        assert!(typo.contains("unknown field `max_turn`"), "{typo}");
        assert!(typo.contains("line 1"), "{typo}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saved_settings_keep_the_rest_of_the_file() {
        let dir = std::env::temp_dir().join(format!("hey-settings-{}", std::process::id()));
        let file = dir.join("hey.toml");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&file, "# mine\nmodel = \"openai/gpt-5.5\" # fast\nthinking = \"low\"\n\n[editor]\nmode = \"vi\"\n").unwrap();

        Setting::Model("anthropic/claude-opus-5-5")
            .save(&file)
            .unwrap();
        Setting::Thinking(None).save(&file).unwrap();
        Setting::Theme("Nord").save(&file).unwrap();

        let saved = fs::read_to_string(&file).unwrap();
        assert!(
            saved.starts_with("# mine\nmodel = \"anthropic/claude-opus-5-5\" # fast\n"),
            "{saved}"
        );
        assert!(saved.contains("\n[display]\ntheme = \"Nord\"\n"), "{saved}");
        let config: Config = toml::from_str(&saved).unwrap();
        assert_eq!(config.thinking, None);
        assert_eq!(config.editor.mode, EditMode::Vi);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn remote_workos_discovery_is_explicit_and_exclusive() {
        let parse = |fields| {
            toml::from_str::<Remote>(&format!("url = 'https://work.example.com'\n{fields}"))
        };
        let default = parse("").unwrap();
        assert!(!default.workos && default.workos_client_id.is_none());
        let bearer = parse("workos = false\ntoken = 'bearer'").unwrap();
        assert!(!bearer.workos);
        assert_eq!(bearer.token, TokenSource::Value("bearer".into()));
        let discover = parse("workos = true\nheaders = { CF-Access-Client-Id = 'id' }").unwrap();
        assert!(discover.workos && discover.workos_client_id.is_none());
        assert_eq!(discover.headers["CF-Access-Client-Id"], "id");
        let explicit = parse("workos_client_id = 'client_example'").unwrap();
        assert!(!explicit.workos);
        assert_eq!(explicit.workos_client_id.as_deref(), Some("client_example"));
        for (fields, message) in [
            (
                "workos = true\ntoken = 'bearer'",
                "cannot be used with token",
            ),
            (
                "workos = true\ntoken_file = 'file'",
                "cannot be used with token",
            ),
            (
                "workos_client_id = 'client_example'\ntoken = 'bearer'",
                "cannot be used with token",
            ),
            (
                "workos = true\nworkos_client_id = 'client_example'",
                "not both",
            ),
        ] {
            let error = parse(fields).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }

    #[test]
    fn tokens_are_given_read_from_a_file_or_kept_by_hey() {
        let config: Config = toml::from_str(
            r#"
            [server]
            token_file = "~/Vault/hey-token"

            [remotes.home]
            url = "http://home:7700"
            token = "${HEY_TOKEN}"

            [remotes.work]
            url = "https://work.example.com"
            headers = { CF-Access-Client-Id = "${ACCESS_ID}" }
            "#,
        )
        .unwrap();
        assert_eq!(
            config.server.token,
            TokenSource::File("~/Vault/hey-token".into())
        );
        assert_eq!(
            config.remotes["home"].token,
            TokenSource::Value("${HEY_TOKEN}".into())
        );
        assert_eq!(config.remotes["work"].token, TokenSource::Kept);
        assert_eq!(
            config.remotes["work"].headers["CF-Access-Client-Id"],
            "${ACCESS_ID}"
        );
        assert_eq!(Config::default().server.token, TokenSource::Kept);
    }
}
