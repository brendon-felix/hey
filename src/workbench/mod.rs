/* -------------------------------------------------------------------------- */
/*                             workbench/mod.rs                               */
/* -------------------------------------------------------------------------- */

//! What a remote client lends the host's agents: its own tools, run on its
//! machine under its own permissions, in the directories its config and its
//! user allow.

mod access;
mod fence;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::Result;
use rig_core::tool::{Tool, ToolOutput};
use rig_tools::workspace::{Local, Workspace};
use rig_tools::{Delete, List, Live, Move, Read, Search, Seen, Shell};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::agent;
use crate::client::Client;
use crate::config::Config;
use crate::file_tools::{Edit, Write};
use crate::permissions::{Origin, Permission, Permissions, Reporter};
use crate::protocol::{Ask, Call, CallId, CallResult, Decision, Event, FollowerId, Lent};
use crate::sessions::SessionId;
use crate::skills;
use crate::toolbox::{Place, Toolbox, dynamic, machine_name};

use access::{Access, Verdict};
pub use fence::Fenced;

/// The most output [`forward`] gathers into one piece.
const MAX_BATCH: usize = 64 * 1024;

pub struct Workbench {
    toolbox: Toolbox,
    access: Access,
    /// The permissions of a conversation the host's agents have not called
    /// on here yet.
    permissions: Permissions,
    /// This process's working directory, canonical: where relative paths
    /// start, and what the user is asked to allow for paths inside it.
    cwd: PathBuf,
    conversations: Mutex<HashMap<SessionId, Arc<Lending>>>,
}

/// What a conversation's calls here are allowed, and what they have seen.
struct Lending {
    permissions: Arc<Permissions>,
    /// Directories the user allowed for this conversation.
    granted: Mutex<Vec<PathBuf>>,
    /// Held while a directory is admitted, so calls that want the same one
    /// at once ask about it once.
    admitting: tokio::sync::Mutex<()>,
    seen: Seen,
}

impl Workbench {
    /// This machine's tools as `config` gives them. Its MCP servers connect
    /// in the background.
    pub fn new(config: &Config) -> Result<Self> {
        let machine = machine_name();
        let access = Access::new(
            machine.clone(),
            config.machines.get(&machine),
            config.file.clone(),
        )?;
        let toolbox = Toolbox::new(config)?;
        let permissions = Permissions::resolve(
            toolbox
                .origins()
                .iter()
                .map(|(name, origin)| (name.as_str(), origin))
                .chain([(skills::TOOL, &Origin::Builtin)]),
            &config.tools,
        )
        .with_later(toolbox.later());
        let cwd = agent::working_directory();
        Ok(Self {
            cwd: cwd.canonicalize().unwrap_or(cwd),
            toolbox,
            access,
            permissions,
            conversations: Mutex::default(),
        })
    }

    pub fn machine(&self) -> &str {
        self.access.machine()
    }

    /// The tools this machine lends, as of now.
    pub fn lent(&self) -> Lent {
        let mut tools = self.toolbox.definitions();
        tools.push(dynamic(skills::Found::default().loader()).definition());
        Lent {
            machine: self.machine().to_owned(),
            tools,
            deferred: self.toolbox.preamble(),
            shell: Some(self.toolbox.shell().label()),
        }
    }

    /// [`Self::lent`], once the MCP servers still connecting have had a
    /// little longer to.
    pub async fn lent_settled(&self) -> Lent {
        self.toolbox.settled(crate::toolbox::PATIENCE).await;
        self.lent()
    }

    /// Runs `call` for conversation `thread` once its permission and the
    /// directories it works in allow it, showing its output and asking its
    /// questions through `reporter`.
    pub async fn run(
        &self,
        thread: &SessionId,
        call: &Call,
        reporter: &impl Reporter,
    ) -> CallResult {
        tracing::info!(thread = thread.as_str(), tool = %call.tool, agent = ?call.agent, "running a call for the host");
        let result = self.attempt(thread, call, reporter).await;
        if let Err(error) = &result {
            tracing::warn!(thread = thread.as_str(), tool = %call.tool, %error, "call for the host failed");
        }
        result
    }

    async fn attempt(
        &self,
        thread: &SessionId,
        call: &Call,
        reporter: &impl Reporter,
    ) -> CallResult {
        let lending = self.lending(thread);
        self.permit(&lending, call, reporter).await?;
        let args: Value = serde_json::from_str(&call.args)
            .map_err(|error| format!("unreadable arguments: {error}"))?;
        if call.tool == skills::TOOL {
            return dynamic(self.skills().loader().excluding(self.access.excluded()))
                .run(args)
                .await
                .map(ToolOutput::into_content)
                .map_err(|error| error.to_string());
        }
        let (args, dirs) = file_scope(&call.tool, args, &self.cwd);
        let batch = call.tool == crate::move_many::MoveMany::NAME;
        if batch {
            crate::move_many::Args::parse(&args).map_err(|error| error.to_string())?;
        }
        let edits = call.tool == crate::edit_many::EditMany::NAME;
        if edits {
            crate::edit_many::Args::parse(&args).map_err(|error| error.to_string())?;
        }
        for dir in &dirs {
            self.admit(&lending, dir.clone(), reporter).await?;
        }
        let workspace = Fenced::new(self.access.excluded());
        let workspace = if batch || edits || matches!(call.tool.as_str(), Write::NAME | Edit::NAME)
        {
            workspace.with_admitted(dirs)
        } else {
            workspace
        };
        let (output, live) = mpsc::unbounded_channel::<String>();
        let place = Place::on(
            Arc::new(workspace),
            Some(Live::new(move |text: &str| {
                _ = output.send(text.to_owned())
            })),
        );
        let tools = self
            .toolbox
            .tools(&lending.seen, place, Some(lending.permissions.clone()));
        let tools = if call.tool == crate::mcp::deferred::SEARCH {
            crate::stock::tools(
                tools,
                lending.permissions.clone(),
                Arc::new(crate::route::Routes::default()),
            )
        } else {
            tools
        };
        let tool = tools
            .into_iter()
            .find(|tool| tool.name().as_str() == call.tool)
            .ok_or_else(|| format!("`{}` has no tool `{}`", self.machine(), call.tool))?;
        // The tool holds what sends its output, so the output ends with it.
        let running = async move { tool.run(args).await };
        let shown = forward(live, reporter);
        let (ran, ()) = tokio::join!(running, shown);
        ran.map(ToolOutput::into_content)
            .map_err(|error| error.to_string())
    }

    /// The locally installed skills are inputs to this tool, not paths the
    /// host chose. They need no directory grant, but explicit exclusions
    /// still win, including when a skill directory or file is a symlink.
    pub(crate) fn skills(&self) -> skills::Found {
        let excluded = self.access.excluded();
        if excluded.is_empty() {
            return skills::find(&self.cwd);
        }
        skills::find_allowed(&self.cwd, |path| {
            let canonical = Local.canonical(path);
            !excluded
                .iter()
                .any(|dir| path.starts_with(dir) || canonical.starts_with(dir))
        })
    }

    async fn permit(
        &self,
        lending: &Lending,
        call: &Call,
        reporter: &impl Reporter,
    ) -> Result<(), String> {
        let machine = self.machine();
        let shell = self.toolbox.shell();
        if let Some(message) = crate::mcp::deferred::overlap(&call.tool, &call.args, shell) {
            return Err(message);
        }
        let called = crate::mcp::deferred::called(&call.tool, &call.args);
        // `bash` is `shell`: one permission, one "always allow".
        let tool = crate::toolbox::canonical(called.as_deref().unwrap_or(&call.tool));
        match lending.permissions.get(tool) {
            Permission::Allow => Ok(()),
            Permission::Deny => Err(format!(
                "The user's configuration on `{machine}` does not allow `{tool}`."
            )),
            Permission::Confirm => {
                let ask = Ask::Tool {
                    name: tool.to_owned(),
                    agent: call.agent.clone(),
                    machine: Some(machine.to_owned()),
                };
                match reporter.ask(ask).await {
                    Decision::Once => Ok(()),
                    Decision::Always => {
                        lending.permissions.allow(tool);
                        Ok(())
                    }
                    Decision::Decline | Decision::Answer(_) => {
                        Err("The user declined this tool call.".into())
                    }
                    Decision::Stop => {
                        reporter.stop().await;
                        Err("The user stopped the run.".into())
                    }
                }
            }
        }
    }

    /// Lets a call work in `dir`, a canonical directory, once its rules or
    /// the user allow it.
    async fn admit(
        &self,
        lending: &Lending,
        dir: PathBuf,
        reporter: &impl Reporter,
    ) -> Result<(), String> {
        let machine = self.machine();
        let _admitting = lending.admitting.lock().await;
        let granted = lock(&lending.granted).clone();
        match self.access.verdict(&dir, &granted) {
            Verdict::Allowed => return Ok(()),
            Verdict::Excluded(excluded) => {
                return Err(format!(
                    "{} is in {}, which the user's configuration keeps the host's agents out of \
                     on `{machine}`",
                    dir.display(),
                    excluded.display()
                ));
            }
            Verdict::Ask => {}
        }
        let ask = Ask::Directory {
            machine: machine.to_owned(),
            path: dir.display().to_string(),
        };
        match reporter.ask(ask).await {
            Decision::Once => {}
            Decision::Always => {
                if let Err(error) = self.access.allow_always(&dir) {
                    tracing::warn!(dir = %dir.display(), error = format!("{error:#}"), "cannot allow a directory always");
                    let text = format!(
                        "{} allowed for this conversation only: {error:#}",
                        dir.display()
                    );
                    reporter.emit(Event::Notice { text }).await;
                }
            }
            Decision::Decline | Decision::Answer(_) => {
                return Err(format!(
                    "The user did not let the agent use {} on `{machine}`.",
                    dir.display()
                ));
            }
            Decision::Stop => {
                reporter.stop().await;
                return Err("The user stopped the run.".into());
            }
        }
        lock(&lending.granted).push(dir);
        Ok(())
    }

    fn lending(&self, thread: &SessionId) -> Arc<Lending> {
        let mut conversations = lock(&self.conversations);
        let lending = conversations.entry(thread.clone()).or_insert_with(|| {
            Arc::new(Lending {
                permissions: Arc::new(self.permissions.fork()),
                granted: Mutex::default(),
                admitting: tokio::sync::Mutex::default(),
                seen: Seen::default(),
            })
        });
        lending.clone()
    }
}

/// Runs a call the host gave this machine, unless another terminal here
/// takes it up first. What it shows and asks goes through the host's run,
/// as for a call on the host.
pub async fn take_up(
    client: Client,
    workbench: Arc<Workbench>,
    thread: SessionId,
    follower: FollowerId,
    id: CallId,
    call: Call,
) {
    if !client.claim(&thread, id, follower).await.unwrap_or(false) {
        return;
    }
    let relay = Relay {
        client: client.clone(),
        thread: thread.clone(),
        id,
    };
    let result = workbench.run(&thread, &call, &relay).await;
    // If the host cannot hear it, the call fails once this terminal stops
    // following the run.
    _ = client.finish(&thread, id, &result).await;
}

/// Reports a call's output and questions to the host's run.
struct Relay {
    client: Client,
    thread: SessionId,
    id: CallId,
}

impl Reporter for Relay {
    async fn emit(&self, event: Event) {
        _ = self.client.call_event(&self.thread, self.id, &event).await;
    }

    /// A question the host cannot take, as when its run ended, stops the call.
    async fn ask(&self, ask: Ask) -> Decision {
        self.client
            .call_ask(&self.thread, self.id, &ask)
            .await
            .unwrap_or(Decision::Stop)
    }

    async fn stop(&self) {
        _ = self.client.stop(&self.thread).await;
    }
}

/// Shows the output `live` brings, in order, until it ends. Each piece
/// may be a round trip to the host, so what arrives while one is on its
/// way goes in the next, up to `MAX_BATCH`, and output keeps pace with the
/// command rather than with the connection.
async fn forward(mut live: mpsc::UnboundedReceiver<String>, reporter: &impl Reporter) {
    while let Some(mut text) = live.recv().await {
        while text.len() < MAX_BATCH
            && let Ok(more) = live.try_recv()
        {
            text.push_str(&more);
        }
        reporter.emit(Event::Output { text }).await;
    }
}

/// Normalize client calls at the admission boundary, including those from
/// older hosts. The grant check and executor must see the same paths.
/// No directories are inferred for tools whose reach is not known.
fn file_scope(tool: &str, args: Value, cwd: &Path) -> (Value, Vec<PathBuf>) {
    let args = crate::lenient::normalize_dispatch(tool, args);
    let field = |key| args.get(key).and_then(Value::as_str);
    let paths = match tool {
        Read::NAME
        | Write::NAME
        | Edit::NAME
        | Delete::NAME
        | crate::web::Download::NAME
        | crate::pdf::ReadPdf::NAME => {
            vec![field("path")]
        }
        List::NAME | Search::NAME => vec![field("path").or(Some("."))],
        "read_many" | crate::edit_many::EditMany::NAME => args["files"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|file| file["path"].as_str())
            .collect(),
        Move::NAME => vec![field("from"), field("to")],
        crate::move_many::MoveMany::NAME => args["moves"]
            .as_array()
            .filter(|moves| moves.len() <= crate::move_many::MAX_MOVES)
            .into_iter()
            .flatten()
            .flat_map(|pair| [pair["from"].as_str(), pair["to"].as_str()])
            .collect(),
        Shell::NAME | "bash" | "spawn_process" => vec![field("cwd").or(Some("."))],
        _ => Vec::new(),
    };
    let mut dirs = Vec::new();
    for dir in paths.into_iter().flatten().map(|path| directory(path, cwd)) {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    (args, dirs)
}

/// The directory a call on `path` works in: the working directory when the
/// path is inside it, else the path itself when it is a directory, else
/// the directory it is in.
fn directory(path: &str, cwd: &Path) -> PathBuf {
    let path = Local.canonical(&cwd.join(shellexpand::tilde(path).as_ref()));
    if path.starts_with(cwd) {
        return cwd.to_path_buf();
    }
    match path.is_dir() {
        true => path,
        false => path
            .parent()
            .map_or_else(|| path.clone(), Path::to_path_buf),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    struct NoQuestions;

    impl Reporter for NoQuestions {
        async fn emit(&self, _event: Event) {}

        async fn ask(&self, ask: Ask) -> Decision {
            panic!("unexpected question: {ask:?}");
        }

        async fn stop(&self) {}
    }

    async fn skill_call(workbench: &Workbench, args: Value) -> Result<String, String> {
        let call = Call {
            machine: workbench.machine().into(),
            tool: skills::TOOL.into(),
            args: args.to_string(),
            agent: None,
        };
        let result = workbench
            .run(&SessionId::new(), &call, &NoQuestions)
            .await?;
        Ok(result
            .iter()
            .filter_map(|block| {
                block
                    .as_text()
                    .or_else(|| block.as_json().and_then(Value::as_str))
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    #[tokio::test]
    async fn lends_a_loader_for_locally_discovered_model_invocable_skills() {
        let root =
            std::env::temp_dir().join(format!("hey-workbench-skills-{}", std::process::id()));
        let cwd = root.join("project");
        let root_of_skills = cwd.join(".agents/skills");
        let install = |name: &str, manual: bool| {
            let dir = root_of_skills.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let text = format!(
                "---\nname: {name}\ndescription: Describe {name}.\n\
                 disable-model-invocation: {manual}\n---\nInstructions for {name}."
            );
            std::fs::write(dir.join("SKILL.md"), text).unwrap();
        };
        let visible = "hey-workbench-visible";
        let manual = "hey-workbench-manual";
        let excluded = "hey-workbench-excluded";
        install(visible, false);
        install(manual, true);
        install(excluded, false);
        let excluded_path = root_of_skills.join(excluded);
        let package = root_of_skills.join(visible);
        let refs = package.join("references");
        let blocked = package.join("private");
        for dir in [&refs, &blocked] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("notes.md"), "not sent by skill resolver").unwrap();
        }
        let mut config = Config::default();
        config.machines.entry(machine_name()).or_default().exclude = vec![
            excluded_path.display().to_string(),
            blocked.display().to_string(),
        ];
        let mut workbench = Workbench::new(&config).unwrap();
        workbench.cwd = cwd.canonicalize().unwrap();

        let lent = workbench.lent();
        let definition = lent
            .tools
            .iter()
            .find(|tool| tool.name.as_str() == skills::TOOL)
            .expect("the client lends the skill tool");
        assert!(definition.parameters["properties"].get("name").is_some());
        assert!(definition.parameters["properties"].get("machine").is_none());
        let list = skill_call(&workbench, json!({})).await.unwrap();
        assert!(list.contains(visible), "{list}");
        assert!(!list.contains(manual) && !list.contains(excluded), "{list}");
        let loaded = skill_call(&workbench, json!({ "name": visible }))
            .await
            .unwrap();
        assert!(loaded.contains(&format!("Instructions for {visible}.")));
        let (_, metadata) = loaded.split_once("<activation>").unwrap();
        let (metadata, _) = metadata.split_once("</activation>").unwrap();
        let metadata: Value = serde_json::from_str(metadata).unwrap();
        assert_eq!(metadata["machine"], workbench.machine());
        let mut args = json!({
            "name": visible,
            "owner": metadata["machine"],
            "directory": metadata["directory"],
            "version": metadata["version"],
            "resource": "references/notes.md"
        });
        let resolved = skill_call(&workbench, args.clone()).await.unwrap();
        let path = refs.join("notes.md").canonicalize().unwrap();
        assert!(resolved.contains(&path.display().to_string()));
        assert!(!resolved.contains("not sent by skill resolver"));
        args["resource"] = json!("private/notes.md");
        assert!(skill_call(&workbench, args).await.is_err());
        for name in [manual, excluded] {
            let error = skill_call(&workbench, json!({ "name": name }))
                .await
                .unwrap_err();
            assert!(!error.contains(&format!("Instructions for {name}.")));
        }
        let with_path = json!({ "name": visible, "path": excluded_path.join("SKILL.md") });
        let with_invocation = json!({ "name": manual, "invocation": "auto" });
        for args in [with_path, with_invocation] {
            assert!(
                skill_call(&workbench, args).await.is_err(),
                "the host cannot supply a path or override invocation metadata"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn resolves_configuration_for_the_lent_skill_as_a_builtin() {
        let mut config = Config::default();
        config
            .tools
            .permissions
            .insert(skills::TOOL.into(), Permission::Deny);
        let workbench = Workbench::new(&config).unwrap();
        let error = skill_call(&workbench, json!({})).await.unwrap_err();
        assert!(error.contains("does not allow `skill`"), "{error}");
    }

    #[tokio::test]
    async fn lent_file_tools_keep_write_modes_stale_recovery_and_directory_exclusions() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("project/a.txt");
        let excluded = root.path().join("private");
        std::fs::create_dir(&excluded).unwrap();
        let mut config = Config::default();
        let directories = config.machines.entry(machine_name()).or_default();
        directories.allow = vec![root.path().display().to_string()];
        directories.exclude = vec![excluded.display().to_string()];
        for tool in ["read", "write", "edit"] {
            config
                .tools
                .permissions
                .insert(tool.into(), Permission::Allow);
        }
        let workbench = Workbench::new(&config).unwrap();
        let thread = SessionId::new();
        let call = |tool: &str, args: Value| {
            let call = Call {
                machine: workbench.machine().to_owned(),
                tool: tool.to_owned(),
                args: args.to_string(),
                agent: None,
            };
            let (workbench, thread) = (&workbench, &thread);
            async move { workbench.run(thread, &call, &NoQuestions).await }
        };
        call("write", json!({"file_path": file, "content": "original"}))
            .await
            .unwrap();
        assert!(
            call("write", json!({"path": file, "content": "undesired"}))
                .await
                .is_err()
        );
        std::fs::write(&file, "original plus external text").unwrap();
        let edit = json!({"path": file, "old_text": "original", "new_text": "updated"});
        let error = call("edit", edit.clone()).await.unwrap_err();
        assert!(error.contains("changed since"), "{error}");
        call("read", json!({"path": file})).await.unwrap();
        call("edit", edit).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "updated plus external text"
        );
        let secret = excluded.join("secret.txt");
        std::fs::write(&secret, "secret").unwrap();
        let batch = json!({"files": [
            {"path": file, "edits": [{"old_text": "updated", "new_text": "batched"}]},
            {"path": secret, "edits": [{"old_text": "secret", "new_text": "leaked"}]}
        ]});
        assert!(call("edit_many", batch).await.is_err());
        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "secret");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "updated plus external text"
        );
        let blocked = excluded.join("never-created.txt");
        assert!(
            call(
                "write",
                json!({"path": blocked, "content": "new", "mode": "create"})
            )
            .await
            .is_err()
        );
        assert!(!blocked.exists());
    }

    #[tokio::test]
    async fn batch_cannot_bypass_a_denied_move_permission() {
        let mut config = Config::default();
        config
            .tools
            .permissions
            .insert("move".into(), Permission::Deny);
        let workbench = Workbench::new(&config).unwrap();
        let call = Call {
            machine: workbench.machine().to_owned(),
            tool: "move_many".into(),
            args: json!({"moves":[{"from":"a","to":"b"}]}).to_string(),
            agent: None,
        };
        let error = workbench
            .run(&SessionId::new(), &call, &NoQuestions)
            .await
            .unwrap_err();
        assert!(error.contains("does not allow `move`"), "{error}");
    }

    #[tokio::test]
    async fn batch_cannot_bypass_a_denied_edit_permission() {
        let mut config = Config::default();
        config
            .tools
            .permissions
            .insert("edit".into(), Permission::Deny);
        let workbench = Workbench::new(&config).unwrap();
        let call = Call {
            machine: workbench.machine().to_owned(),
            tool: "edit_many".into(),
            args: json!({"files":[{"path":"a","old_text":"a","new_text":"b"}]}).to_string(),
            agent: None,
        };
        let error = workbench
            .run(&SessionId::new(), &call, &NoQuestions)
            .await
            .unwrap_err();
        assert!(error.contains("does not allow `edit`"), "{error}");
    }

    #[test]
    fn calls_ask_for_the_working_directory_or_the_directory_outside_it_they_touch() {
        let root = std::env::temp_dir().join(format!("hey-workbench-{}", std::process::id()));
        std::fs::create_dir_all(root.join("project/src")).unwrap();
        std::fs::create_dir_all(root.join("elsewhere")).unwrap();
        let root = root.canonicalize().unwrap();
        let cwd = root.join("project");
        let dirs = |tool: &str, args: Value| file_scope(tool, args, &cwd).1;

        let here = std::slice::from_ref(&cwd);
        assert_eq!(dirs("read", json!({ "path": "src/main.rs" })), here);
        assert_eq!(
            dirs("list", json!({})),
            here,
            "no path lists the working directory"
        );
        assert_eq!(dirs("shell", json!({ "command": "ls /" })), here);
        assert_eq!(
            dirs("write", json!({ "path": "../elsewhere/new/file.txt" })),
            [root.join("elsewhere/new")]
        );
        for (tool, canonical, alias) in [
            (
                "write",
                json!({ "path": "../elsewhere/a" }),
                json!({ "file_path": "../elsewhere/a" }),
            ),
            (
                "move",
                json!({ "from": "src/a", "to": "../elsewhere/a" }),
                json!({ "source": "src/a", "destination": "../elsewhere/a" }),
            ),
            (
                "shell",
                json!({ "cwd": "../elsewhere" }),
                json!({ "workdir": "../elsewhere" }),
            ),
        ] {
            assert_eq!(dirs(tool, alias), dirs(tool, canonical), "{tool}");
        }
        assert_eq!(
            dirs("list", json!({ "path": "../elsewhere" })),
            [root.join("elsewhere")]
        );
        assert_eq!(
            dirs(
                "move",
                json!({ "from": "src/a.rs", "to": "../elsewhere/a.rs" })
            ),
            [cwd.clone(), root.join("elsewhere")]
        );
        assert_eq!(
            dirs(
                "read_many",
                json!({"files": [{"path": "src/a"}, {"file_path": "../elsewhere/a"}]})
            ),
            [cwd.clone(), root.join("elsewhere")]
        );
        assert_eq!(
            dirs(
                "edit_many",
                json!({"files": [{"path": "src/a"}, {"file_path": "../elsewhere/a"}]})
            ),
            [cwd.clone(), root.join("elsewhere")]
        );
        assert_eq!(
            dirs(
                "move_many",
                json!({"moves":[
                    {"source":"src/a", "destination":"../elsewhere/a"},
                    {"from":"src/b", "to":"../third/b"}
                ]})
            ),
            [cwd.clone(), root.join("elsewhere"), root.join("third")]
        );
        assert!(dirs("fetch", json!({ "url": "https://example.com" })).is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }
}
