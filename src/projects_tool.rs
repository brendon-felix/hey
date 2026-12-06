/* -------------------------------------------------------------------------- */
/*                              projects_tool.rs                              */
/* -------------------------------------------------------------------------- */

//! The `project` tool: where a project lives, whether its copies match,
//! and, with the user's consent, a copy on the host.

use std::path::Path;
use std::sync::Arc;

use rig_core::completion::ToolAnnotations;
use rig_core::message::ToolResultContent;
use rig_core::tool::{Tool, ToolContext, ToolErrorKind, ToolExecutionError, args_schema};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::host::Run;
use crate::projects::{self, Consent, Projects, Report};
use crate::protocol::{Ask, Call, Decision};

const GUIDANCE: &str = "Finds out where the project the user is working in lives and whether its \
copies match, keeps a copy on this host, and manages the host's project registry as the user's \
`/projects` does. `list` gives every project the host knows; `where` lists one's places; `status` \
reports each copy's branch, HEAD and uncommitted changes and whether they match (it does not \
fetch); `adopt` asks the user whether this host may keep a copy of a project that has none, and \
clones it from its git remote, or seeds native Git sync from the connected client if there is \
no origin; `start_task` makes a separate `hey/<topic>` worktree from the latest native sync base; \
`record` notes a copy you made in `path` on `machine`; `forget_location` \
drops a recorded place (`machine`); `merge` folds the duplicate `project` into `into`; `host_copy` sets whether this host may keep a copy \
(`consent`: `unasked`, `granted` or `never`), which the user decides, so use it only when they \
asked; `set_tool` sets the permission (`allow`, `confirm` or `deny`) of a `tool` while working on \
the project, or clears it when `permission` is left out; `remove` forgets the project (the user \
must have asked, and no files are deleted). `project` defaults to the one the user works in. To \
bring copies level, follow the `project-sync` skill.";

pub struct ProjectTool {
    pub projects: Arc<Projects>,
    pub run: Arc<Run>,
    pub host: String,
    /// The remote client's machine, when it lends tools.
    pub client: Option<String>,
    pub client_project: Option<projects::ProjectInfo>,
    /// The project the run's client works in, as the registry names it.
    pub current: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    List,
    Where,
    Status,
    Adopt,
    StartTask,
    Record,
    ForgetLocation,
    HostCopy,
    SetTool,
    Remove,
    Merge,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    pub action: Action,
    /// The project's name; the one the user works in when left out.
    #[serde(default)]
    pub project: Option<String>,
    /// For `start_task`: a unique short task topic, without the `hey/` prefix.
    #[serde(default)]
    pub topic: Option<String>,
    /// For `record`, `forget_location`: the machine the copy is on.
    #[serde(default)]
    pub machine: Option<String>,
    /// For `record`: the copy's directory.
    #[serde(default)]
    pub path: Option<String>,
    /// For `merge`: the project that keeps everything.
    #[serde(default)]
    pub into: Option<String>,
    /// For `host_copy`: `unasked`, `granted` or `never`.
    #[serde(default)]
    pub consent: Option<String>,
    /// For `set_tool`: the tool's name.
    #[serde(default)]
    pub tool: Option<String>,
    /// For `set_tool`: `allow`, `confirm` or `deny`; leave it out to clear the rule.
    #[serde(default)]
    pub permission: Option<String>,
}

fn failed(text: impl Into<String>) -> ToolExecutionError {
    ToolExecutionError::new(ToolErrorKind::Other, text.into())
}

impl ProjectTool {
    fn name(&self, args: &Args) -> Result<String, ToolExecutionError> {
        args.project
            .clone()
            .or_else(|| self.current.clone())
            .ok_or_else(|| failed("name a `project`; none is known for this conversation"))
    }

    async fn report(&self, machine: &str, path: &str) -> Result<Report, String> {
        let script = projects::report_script(path);
        if machine == self.host {
            let (program, args) = crate::sh::command_line(&script);
            let mut command = tokio::process::Command::new(program);
            command.args(args);
            #[cfg(windows)]
            command.creation_flags(crate::sh::CREATE_NO_WINDOW);
            let output = command.output().await.map_err(|error| error.to_string())?;
            return Ok(Report::parse(&String::from_utf8_lossy(&output.stdout)));
        }
        let call = Call {
            machine: machine.to_owned(),
            tool: "shell".into(),
            args: serde_json::json!({ "command": script }).to_string(),
            agent: None,
        };
        let content = self.run.call(call, None).await?;
        let text: String = content
            .iter()
            .filter_map(ToolResultContent::as_text)
            .collect::<Vec<_>>()
            .join("\n");
        Ok(Report::parse(&text))
    }

    async fn status(&self, name: &str) -> Result<String, ToolExecutionError> {
        let project = self
            .projects
            .get(name)
            .ok_or_else(|| failed(format!("no project `{name}`")))?;
        let mut out = format!("{name}:\n");
        let mut reports = Vec::new();
        for (machine, path) in &project.locations {
            match self.report(machine, path).await {
                Ok(mut report) => {
                    if let Some(source) = &project.native
                        && machine == &self.host
                        && std::path::Path::new(path) == self.projects.clone_dir(name)
                    {
                        let dir = std::path::PathBuf::from(path);
                        let source = source.clone();
                        let branch =
                            format!("{}{}", crate::project_sync::SOURCE_REFS, source.branch);
                        let tracked = tokio::task::spawn_blocking(move || {
                            crate::project_sync::source_tip(&dir, &source)
                        })
                        .await
                        .map_err(anyhow::Error::from)
                        .and_then(|result| result);
                        match tracked {
                            Ok(head) => {
                                report = Report {
                                    branch,
                                    head,
                                    dirty: report.dirty,
                                    ..Report::default()
                                };
                            }
                            Err(error) => {
                                out.push_str(&format!(
                                    "- {machine} {path}: {branch} unavailable ({error:#})\n"
                                ));
                                continue;
                            }
                        }
                    }
                    out.push_str(&format!("- {machine} {path}: {}\n", report.describe()));
                    if let Some(source) = &project.native
                        && machine == &source.machine
                        && report.branch != source.branch
                    {
                        out.push_str(&format!(
                            "  Not comparing against the synced base: `{}` is not checked out.\n",
                            source.branch
                        ));
                    } else {
                        reports.push((machine.clone(), report));
                    }
                }
                Err(error) => out.push_str(&format!("- {machine} {path}: unreachable ({error})\n")),
            }
        }
        match reports.as_slice() {
            [(_, a), (_, b)]
                if project.native.is_some() && !a.missing && !b.missing && a.head != b.head =>
            {
                out.push_str("The source branch and host tracking ref differ; automatic sync requires a fast-forward.\n");
            }
            [(_, a), (_, b)] => out.push_str(&format!("{}\n", projects::compare(a, b))),
            _ if project.locations.len() == 1 => out.push_str("only one copy exists\n"),
            _ => {}
        }
        if let (Some(source), Some(path)) = (project.native, project.locations.get(&self.host)) {
            let path = std::path::PathBuf::from(path);
            let warnings =
                tokio::task::spawn_blocking(move || crate::project_sync::overlap(&path, &source))
                    .await;
            match warnings {
                Ok(Ok(warnings)) => {
                    for warning in warnings {
                        out.push_str(&format!("- possible conflict: {warning}\n"));
                    }
                }
                Ok(Err(error)) => {
                    out.push_str(&format!("- could not check for overlap: {error:#}\n"))
                }
                Err(error) => out.push_str(&format!("- could not check for overlap: {error}\n")),
            }
        }
        Ok(out)
    }

    async fn adopt(&self, name: &str) -> Result<String, ToolExecutionError> {
        let project = self
            .projects
            .get(name)
            .ok_or_else(|| failed(format!("no project `{name}`")))?;
        if let Some(path) = project.locations.get(&self.host) {
            return Ok(format!("the host already has `{name}` in {path}"));
        }
        if project.host_copy == Consent::Never {
            return Err(failed(
                "the user refused a copy on this host; do not ask again",
            ));
        }
        let native = if project.remote.is_none() {
            let client = self.client.as_deref().ok_or_else(|| {
                failed("Connect a hey client from this repository to seed it without a git remote")
            })?;
            let info = self
                .client_project
                .as_ref()
                .ok_or_else(|| failed("Open hey in the repository to approve native adoption"))?;
            if info.remote.is_some() || project.locations.get(client) != Some(&info.root) {
                return Err(failed(
                    "adopt from the registered client repository without a git remote",
                ));
            }
            let (branch, seed) = if let Some(source) = &project.native {
                if source.machine != client || source.root != info.root {
                    return Err(failed("native sync is already pinned to another source"));
                }
                let seed = crate::project_sync::oid(&source.seed)
                    .map_err(|_| failed("native sync has no approved seed"))?;
                (source.branch.as_str(), seed)
            } else {
                info.native_base()
                    .map_err(|error| failed(format!("{error:#}")))?
            };
            Some((client, info, branch, seed))
        } else {
            None
        };
        let mut confirmed = false;
        if project.host_copy == Consent::Unasked || (native.is_some() && project.native.is_none()) {
            let target = self.projects.clone_dir(name);
            let details = if let Some((_, _, branch, seed)) = native {
                format!(
                    "This shares the committed history of {branch} at {seed}, including files deleted in later commits, and syncs future fast-forward updates automatically. Hey can create separate task worktrees on the host without another adoption prompt; uncommitted files stay on your machine."
                )
            } else {
                "Changes will be synced back through git.".to_owned()
            };
            let ask = Ask::Question {
                question: format!(
                    "May I keep a copy of `{name}` on {} ({}), so I can work on it while \
                         your machine is away? {details}",
                    self.host,
                    target.display()
                ),
                choices: vec![
                    "Yes, make a host copy".into(),
                    "Not now".into(),
                    "Never for this project".into(),
                ],
            };
            match self.run.ask(ask).await {
                Decision::Answer(answer) if answer.starts_with("Yes") => {
                    confirmed = true;
                    if native.is_none() {
                        self.save(name, |p| p.host_copy = Consent::Granted)?;
                    }
                }
                Decision::Answer(answer) if answer.starts_with("Never") => {
                    self.save(name, |p| p.host_copy = Consent::Never)?;
                    return Err(failed("the user said never; work on the client only"));
                }
                Decision::Stop => return Err(failed("stopped")),
                _ => return Err(failed("the user declined for now; do not clone")),
            }
        }
        if let Some((client, info, _, _)) = native {
            self.projects
                .begin_native(name, client, info, project.native.as_ref(), confirmed)
                .map_err(|error| failed(format!("{error:#}")))?;
            // The client loop notices the newly approved source without a shell call.
            let seeded = async {
                loop {
                    if let Some(path) = self
                        .projects
                        .get(name)
                        .and_then(|p| p.locations.get(&self.host).cloned())
                    {
                        return path;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                }
            };
            return Ok(
                match tokio::time::timeout(crate::project_sync::INTERVAL * 2, seeded).await {
                    Ok(path) => format!(
                        "seeded `{name}` at {path} on {}; start `hey/<task>` from its `hey-source` tracking ref",
                        self.host
                    ),
                    Err(_) => format!(
                        "Native Git adoption for `{name}` is pending. Keep the updated client open in that repository until the first bundle imports; check `project status` before using the host copy."
                    ),
                },
            );
        }
        let remote = project
            .remote
            .ok_or_else(|| failed("missing project remote"))?;
        let target = self.projects.clone_dir(name);
        let mut command = tokio::process::Command::new("git");
        command.arg("clone");
        if let Some(branch) = &project.branch {
            command.args(["--branch", branch]);
        }
        let output = command
            .arg(&remote)
            .arg(&target)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .await
            .map_err(|error| failed(error.to_string()))?;
        if !output.status.success() {
            return Err(failed(format!(
                "git clone failed (the host may lack access to the remote): {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let path = target.display().to_string();
        let host = self.host.clone();
        self.save(name, |p| {
            p.locations.insert(host, path.clone());
        })?;
        Ok(format!("cloned `{name}` to {path} on {}", self.host))
    }

    fn save(
        &self,
        name: &str,
        change: impl FnOnce(&mut projects::Project),
    ) -> Result<(), ToolExecutionError> {
        self.projects
            .update(name, change)
            .map_err(|error| failed(format!("{error:#}")))?
            .then_some(())
            .ok_or_else(|| failed(format!("no project `{name}`")))
    }

    /// Has the user confirm a change to the registry, which the tool being
    /// allowed does not stand for.
    async fn sure(&self, question: &str) -> Result<(), ToolExecutionError> {
        let ask = Ask::Question {
            question: question.to_owned(),
            choices: vec!["Yes".into(), "No".into()],
        };
        match self.run.ask(ask).await {
            Decision::Answer(answer) if answer == "Yes" => Ok(()),
            Decision::Stop => Err(failed("stopped")),
            _ => Err(failed("the user declined; do not retry")),
        }
    }
}

impl Tool for ProjectTool {
    const NAME: &'static str = projects::TOOL;
    type Args = Args;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        GUIDANCE.into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default().with_open_world(true)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: Args,
    ) -> Result<String, ToolExecutionError> {
        match args.action {
            Action::List => {
                let all = self.projects.all();
                if all.is_empty() {
                    return Ok("The host knows no projects yet.".into());
                }
                let mut out = String::new();
                for (name, project) in all {
                    out.push_str(&format!("{name} (host copy: {:?})\n", project.host_copy));
                    if let Some(remote) = &project.remote {
                        out.push_str(&format!("  git remote: {remote}\n"));
                    }
                    for (machine, path) in &project.locations {
                        out.push_str(&format!("  {machine}: {path}\n"));
                    }
                    for (tool, rule) in &project.tools {
                        out.push_str(&format!("  tool {tool}: {rule:?}\n"));
                    }
                }
                Ok(out)
            }
            Action::ForgetLocation => {
                let name = self.name(&args)?;
                let machine = args
                    .machine
                    .ok_or_else(|| failed("`forget_location` needs `machine`"))?;
                self.sure(&format!("Forget where `{name}` lives on {machine}?"))
                    .await?;
                self.save(&name, |p| {
                    p.locations.remove(&machine);
                })?;
                Ok(format!("forgot `{name}` on {machine}"))
            }
            Action::HostCopy => {
                let name = self.name(&args)?;
                let consent = match args.consent.as_deref().map(str::trim) {
                    Some("unasked") => Consent::Unasked,
                    Some("granted") => Consent::Granted,
                    Some("never") => Consent::Never,
                    _ => {
                        return Err(failed(
                            "`host_copy` needs `consent`: unasked, granted or never",
                        ));
                    }
                };
                self.sure(&format!(
                    "Set whether this host may keep a copy of `{name}` to {consent:?}?"
                ))
                .await?;
                self.save(&name, |p| p.host_copy = consent)?;
                Ok(format!("host copy of `{name}`: {consent:?}"))
            }
            Action::SetTool => {
                let name = self.name(&args)?;
                let tool = args.tool.ok_or_else(|| failed("`set_tool` needs `tool`"))?;
                let permission = match args.permission.as_deref().map(str::trim) {
                    None | Some("") => None,
                    Some("allow") => Some(crate::permissions::Permission::Allow),
                    Some("confirm") => Some(crate::permissions::Permission::Confirm),
                    Some("deny") => Some(crate::permissions::Permission::Deny),
                    Some(other) => {
                        return Err(failed(format!(
                            "no permission `{other}`; use allow, confirm or deny"
                        )));
                    }
                };
                self.sure(&format!(
                    "While working on `{name}`, set `{tool}` to {}?",
                    permission.map_or("no rule".to_owned(), |rule| format!("{rule:?}"))
                ))
                .await?;
                self.save(&name, |p| {
                    match permission {
                        Some(rule) => p.tools.insert(tool.clone(), rule),
                        None => p.tools.remove(&tool),
                    };
                })?;
                Ok(format!(
                    "`{tool}` for `{name}`: {}",
                    permission.map_or("cleared".to_owned(), |rule| format!("{rule:?}"))
                ))
            }
            Action::Remove => {
                let name = self.name(&args)?;
                self.sure(&format!(
                    "Forget the project `{name}`? Its places and rules are dropped; no files are deleted."
                ))
                .await?;
                match self
                    .projects
                    .remove(&name)
                    .map_err(|error| failed(format!("{error:#}")))?
                {
                    true => Ok(format!("forgot `{name}`")),
                    false => Err(failed(format!("no project `{name}`"))),
                }
            }
            Action::Merge => {
                let from = self.name(&args)?;
                let into = args.into.ok_or_else(|| failed("`merge` needs `into`"))?;
                self.sure(&format!(
                    "Merge `{from}` into `{into}`? Its places and rules move over; no files are deleted."
                ))
                .await?;
                self.projects
                    .merge(&from, &into)
                    .map_err(|error| failed(format!("{error:#}")))?;
                Ok(format!("merged `{from}` into `{into}`"))
            }
            Action::Where => {
                let name = self.name(&args)?;
                let project = self
                    .projects
                    .get(&name)
                    .ok_or_else(|| failed(format!("no project `{name}`")))?;
                let mut out = format!("{name} (host copy: {:?})\n", project.host_copy);
                if let Some(remote) = &project.remote {
                    out.push_str(&format!("git remote: {remote}\n"));
                }
                for (machine, path) in &project.locations {
                    out.push_str(&format!("- {machine}: {path}\n"));
                }
                Ok(out)
            }
            Action::Status => self.status(&self.name(&args)?).await,
            Action::Adopt => self.adopt(&self.name(&args)?).await,
            Action::StartTask => {
                let name = self.name(&args)?;
                let topic = args.topic.ok_or_else(|| failed("name a unique `topic`"))?;
                let projects = self.projects.clone();
                let host = self.host.clone();
                tokio::task::spawn_blocking(move || {
                    let source = projects.get(&name).and_then(|p| p.native)
                        .ok_or_else(|| failed("this project does not use native Git sync"))?;
                    let server = crate::project_sync::Server { projects: &projects, machine: &host };
                    let (path, base) = server.start_task(&name, &source.machine, &topic)
                        .map_err(|error| failed(format!("{error:#}")))?;
                    Ok(format!("Started `hey/{topic}` at {} from synced base {base}. Work and commit there; the client sees commits automatically.", path.display()))
                }).await.map_err(|error| failed(error.to_string()))?
            }
            Action::Record => {
                let name = self.name(&args)?;
                let (Some(machine), Some(path)) = (args.machine, args.path) else {
                    return Err(failed("`record` needs `machine` and `path`"));
                };
                if machine == self.host && !Path::new(&path).is_absolute() {
                    return Err(failed("`path` must be absolute"));
                }
                self.save(&name, |p| {
                    p.locations.insert(machine.clone(), path.clone());
                })?;
                Ok(format!("recorded `{name}` on {machine}"))
            }
        }
    }
}
