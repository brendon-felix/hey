/* -------------------------------------------------------------------------- */
/*                                projects.rs                                 */
/* -------------------------------------------------------------------------- */

//! The registry of projects: where each lives (on a client, on the host, or
//! both), whether the user let the host keep a copy, and the tool
//! permissions that apply to work on it.
//!
//! The host owns the registry, a TOML file beside its memories. Clients
//! register what they work on when a run starts. Which machine's copy the
//! agent works on, and how the copies are kept alike, is decided by the
//! `project-sync` skill; this module only knows and reports the facts.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, PoisonError};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::permissions::Permission;

/// The name the model calls the tool by.
pub const TOOL: &str = "project";

/// The skill that decides how copies are kept alike.
pub const SKILL: &str = "project-sync";

/// A project as a client sees it from its working directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInfo {
    /// The top of the git repository.
    pub root: String,
    /// `remote.origin.url`, when the repository has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Commit on the branch when the client opened this repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

/// Whether the user lets the host keep its own copy of a project.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Consent {
    #[default]
    Unasked,
    Granted,
    Never,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Project {
    /// The git remote both copies share, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default)]
    pub host_copy: Consent,
    /// A consented source for native Git exchange, independent of [sync].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<crate::project_sync::Source>,
    /// Where the project lives, by machine name.
    #[serde(default)]
    pub locations: BTreeMap<String, String>,
    /// Tool permissions that replace the conversation's while it works on
    /// this project.
    #[serde(default)]
    pub tools: BTreeMap<String, Permission>,
}

impl Project {
    pub fn apply(&mut self, change: Change) {
        match change {
            Change::HostCopy(consent) => self.host_copy = consent,
            Change::Location {
                machine,
                path: Some(path),
            } => {
                self.locations.insert(machine, path);
            }
            Change::Location {
                machine,
                path: None,
            } => {
                self.locations.remove(&machine);
            }
            Change::Tool {
                tool,
                permission: Some(permission),
            } => {
                self.tools.insert(tool, permission);
            }
            Change::Tool {
                tool,
                permission: None,
            } => {
                self.tools.remove(&tool);
            }
        }
    }
}

/// A change a user makes to a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    HostCopy(Consent),
    /// Where the project lives on `machine`; none forgets the place.
    Location {
        machine: String,
        path: Option<String>,
    },
    /// The permission for `tool` while working on the project; none removes it.
    Tool {
        tool: String,
        permission: Option<Permission>,
    },
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Registry {
    #[serde(default)]
    projects: BTreeMap<String, Project>,
}

impl Registry {
    /// Adds what `source` knows to project `into`, which wins any conflict.
    fn fold(&mut self, into: &str, source: Project) {
        let Some(target) = self.projects.get_mut(into) else {
            return;
        };
        target.remote = target.remote.take().or(source.remote);
        target.branch = target.branch.take().or(source.branch);
        if target.host_copy == Consent::Unasked {
            target.host_copy = source.host_copy;
        }
        for (machine, path) in source.locations {
            target.locations.entry(machine).or_insert(path);
        }
        for (tool, rule) in source.tools {
            target.tools.entry(tool).or_insert(rule);
        }
    }

    /// Joins projects whose remotes are the same repository; the first name
    /// in order is kept. True when any were joined.
    fn dedupe(&mut self) -> bool {
        let mut seen: BTreeMap<String, String> = BTreeMap::new();
        let mut dupes = Vec::new();
        for (name, project) in &self.projects {
            if project.native.is_some() {
                continue;
            }
            let Some(key) = project
                .remote
                .as_deref()
                .map(normalize)
                .filter(|k| !k.is_empty())
            else {
                continue;
            };
            match seen.get(&key) {
                Some(keep) => dupes.push((name.clone(), keep.clone())),
                None => {
                    seen.insert(key, name.clone());
                }
            }
        }
        for (name, keep) in &dupes {
            if let Some(source) = self.projects.remove(name) {
                self.fold(keep, source);
            }
        }
        !dupes.is_empty()
    }
}

/// The registry file, shared by every conversation on the host.
#[derive(Debug)]
pub struct Projects {
    file: PathBuf,
    /// Where the host clones projects it is allowed to.
    dir: PathBuf,
    registry: Mutex<Registry>,
}

impl Projects {
    pub fn open(file: PathBuf, dir: PathBuf) -> Result<Self> {
        let registry = match fs::read_to_string(&file) {
            Ok(text) => toml::from_str(&text)
                .with_context(|| format!("cannot read the projects in {}", file.display()))?,
            Err(error) if error.kind() == ErrorKind::NotFound => Registry::default(),
            Err(error) => return Err(error).context("cannot read the projects file"),
        };
        let mut registry: Registry = registry;
        let merged = registry.dedupe();
        let this = Self {
            file,
            dir,
            registry: Mutex::new(registry),
        };
        if merged {
            // Duplicates from older versions are joined once and kept so.
            let registry = this.lock();
            this.save(&registry)?;
        }
        Ok(this)
    }

    /// Folds project `from` into `into`: places, rules and consent the
    /// target lacks move over, and `from` is forgotten. Errors say why not.
    pub fn merge(&self, from: &str, into: &str) -> Result<()> {
        anyhow::ensure!(from != into, "cannot merge `{from}` into itself");
        let mut registry = self.lock();
        let target = registry
            .projects
            .get(into)
            .with_context(|| format!("no project `{into}`"))?;
        let source = registry
            .projects
            .get(from)
            .with_context(|| format!("no project `{from}`"))?;
        anyhow::ensure!(
            target.native.is_none() && source.native.is_none(),
            "cannot merge native-sync projects"
        );
        let source = registry.projects.remove(from).expect("project locked");
        registry.fold(into, source);
        self.save(&registry)
    }

    #[cfg(test)]
    pub fn file(&self) -> &Path {
        &self.file
    }

    /// Where the host clones `name` to.
    pub fn clone_dir(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn save(&self, registry: &Registry) -> Result<()> {
        let text = toml::to_string_pretty(registry)?;
        if let Some(parent) = self.file.parent() {
            fs::create_dir_all(parent)?;
        }
        let temp = self.file.with_extension("toml.tmp");
        fs::write(&temp, text)?;
        fs::rename(&temp, &self.file)?;
        Ok(())
    }

    /// Records that `machine` has the project `info` describes, finding it
    /// by remote, else by its place, else making it. Returns its name.
    pub fn observe(&self, machine: &str, info: &ProjectInfo) -> Result<String> {
        let mut registry = self.lock();
        let remote = info
            .remote
            .as_deref()
            .map(normalize)
            .filter(|remote| !remote.is_empty());
        // A shared remote is the strongest sign of one project, then the same
        // place on the same machine, which counts only when the remotes do
        // not disagree (a different remote there is a different repository).
        let by_remote = remote.as_ref().and_then(|remote| {
            registry
                .projects
                .iter()
                .find(|(_, project)| {
                    project.remote.as_deref().map(normalize).as_ref() == Some(remote)
                })
                .map(|(name, _)| name.clone())
        });
        let by_place = || {
            registry.projects.iter().find_map(|(name, project)| {
                let same_place = project.locations.get(machine) == Some(&info.root);
                let compatible = match (&remote, project.remote.as_deref().map(normalize)) {
                    (Some(a), Some(b)) => *a == b,
                    _ => true,
                };
                (same_place && compatible).then(|| name.clone())
            })
        };
        let found = by_remote.or_else(by_place);
        let name = found.unwrap_or_else(|| {
            let base = remote
                .as_deref()
                .and_then(|remote| remote.rsplit('/').next())
                // A Windows client can register a path with a Unix host.
                .or_else(|| {
                    info.root
                        .trim_end_matches(['/', '\\'])
                        .rsplit(['/', '\\'])
                        .next()
                })
                .filter(|base| !base.is_empty())
                .unwrap_or("project")
                .to_owned();
            let mut name = base.clone();
            let mut n = 1;
            while registry.projects.contains_key(&name) {
                n += 1;
                name = format!("{base}-{n}");
            }
            name
        });
        // The machine's copy now belongs here: no other project keeps this place.
        let mut changed = false;
        for (other, project) in registry.projects.iter_mut() {
            if *other != name && project.locations.get(machine) == Some(&info.root) {
                project.locations.remove(machine);
                changed = true;
            }
        }
        let project = registry.projects.entry(name.clone()).or_default();
        let before = project.clone();
        if project.remote.is_none() {
            project.remote = info.remote.as_deref().map(redact);
        }
        if project.branch.is_none() {
            project.branch = info.branch.clone();
        }
        project
            .locations
            .insert(machine.to_owned(), info.root.clone());
        if changed || serde_json::to_string(&before)? != serde_json::to_string(&*project)? {
            self.save(&registry)?;
        }
        Ok(name)
    }

    pub fn get(&self, name: &str) -> Option<Project> {
        self.lock().projects.get(name).cloned()
    }

    /// The machine other than `host` with a project copy that `path` is in,
    /// and the project's name.
    pub fn holding(&self, path: &str, host: &str) -> Option<(String, String)> {
        // A Windows path may be written with either slash.
        let plain = |path: &str| path.replace('\\', "/").trim_end_matches('/').to_owned();
        let path = plain(path);
        self.lock().projects.iter().find_map(|(name, project)| {
            let (machine, _) = project.locations.iter().find(|(machine, root)| {
                machine.as_str() != host
                    && path
                        .strip_prefix(&plain(root))
                        .is_some_and(|below| below.is_empty() || below.starts_with('/'))
            })?;
            Some((machine.clone(), name.clone()))
        })
    }

    pub fn all(&self) -> BTreeMap<String, Project> {
        self.lock().projects.clone()
    }

    /// Forgets project `name`; false when there is none.
    pub fn remove(&self, name: &str) -> Result<bool> {
        let mut registry = self.lock();
        if registry.projects.remove(name).is_none() {
            return Ok(false);
        }
        self.save(&registry)?;
        Ok(true)
    }

    /// Changes project `name`, saving the registry; false when there is none.
    pub fn update(&self, name: &str, change: impl FnOnce(&mut Project)) -> Result<bool> {
        let mut registry = self.lock();
        let Some(project) = registry.projects.get_mut(name) else {
            return Ok(false);
        };
        change(project);
        self.save(&registry)?;
        Ok(true)
    }

    /// Pin native sync to the approved client path, base branch and seed commit.
    pub fn begin_native(
        &self,
        name: &str,
        machine: &str,
        info: &ProjectInfo,
        expected: Option<&crate::project_sync::Source>,
        confirmed: bool,
    ) -> Result<()> {
        crate::project_sync::check_name(name)?;
        let mut registry = self.lock();
        let project = registry.projects.get_mut(name).context("unknown project")?;
        anyhow::ensure!(
            project.remote.is_none() && info.remote.is_none(),
            "native sync requires a repository without a Git remote"
        );
        anyhow::ensure!(
            project.locations.get(machine) == Some(&info.root),
            "adopt from the registered client repository"
        );
        anyhow::ensure!(
            project.native.as_ref() == expected,
            "native source changed; request adoption again"
        );
        anyhow::ensure!(
            project.host_copy != Consent::Never
                && (confirmed || project.host_copy == Consent::Granted),
            "native sync requires host-copy consent"
        );
        let previous_consent = project.host_copy;
        if let Some(existing) = expected {
            anyhow::ensure!(
                existing.machine == machine && existing.root == info.root,
                "native sync is already pinned to another source"
            );
            crate::project_sync::oid(&existing.seed).context("native sync has no approved seed")?;
            if previous_consent == Consent::Granted {
                return Ok(());
            }
        } else {
            anyhow::ensure!(confirmed, "the native seed commit needs explicit approval");
            let (branch, seed) = info.native_base()?;
            project.native = Some(crate::project_sync::Source {
                machine: machine.into(),
                root: info.root.clone(),
                branch: branch.into(),
                seed: seed.into(),
            });
        }
        project.host_copy = Consent::Granted;
        if let Err(error) = self.save(&registry) {
            let project = registry.projects.get_mut(name).expect("project locked");
            project.native = expected.cloned();
            project.host_copy = previous_consent;
            return Err(error);
        }
        Ok(())
    }

    /// Publish an update only while the original authorization is still in force.
    pub fn update_native<T>(
        &self,
        name: &str,
        host: &str,
        source: &crate::project_sync::Source,
        update: impl FnOnce(&Path) -> Result<T>,
    ) -> Result<T> {
        let registry = self.lock();
        let project = registry.projects.get(name).context("unknown project")?;
        let target = self.clone_dir(name);
        anyhow::ensure!(
            source.matches(project)
                && project.native.as_ref() == Some(source)
                && project.locations.get(host).map(Path::new) == Some(&target),
            "native project authorization changed while receiving history"
        );
        update(&target)
    }

    /// Publish a fully seeded checkout, provided the original authorization still holds.
    pub fn finish_native(
        &self,
        name: &str,
        host: &str,
        source: &crate::project_sync::Source,
        staged: &Path,
    ) -> Result<()> {
        let mut registry = self.lock();
        let project = registry.projects.get_mut(name).context("unknown project")?;
        anyhow::ensure!(
            project.host_copy == Consent::Granted
                && project.native.as_ref() == Some(source)
                && project.remote.is_none()
                && project.locations.get(&source.machine) == Some(&source.root)
                && !project.locations.contains_key(host),
            "native project adoption changed while seeding"
        );
        let target = self.clone_dir(name);
        anyhow::ensure!(
            matches!(fs::symlink_metadata(&target), Err(error) if error.kind() == ErrorKind::NotFound),
            "project directory already exists: {}",
            target.display()
        );
        fs::rename(staged, &target).context("cannot publish the seeded checkout")?;
        project
            .locations
            .insert(host.to_owned(), target.display().to_string());
        if let Err(error) = self.save(&registry) {
            registry
                .projects
                .get_mut(name)
                .expect("project locked")
                .locations
                .remove(host);
            let _ = fs::rename(&target, staged);
            return Err(error);
        }
        Ok(())
    }

    /// Notes for the model on the project a client works in, as of now.
    pub fn note(&self, name: &str, host: &str, client: &str) -> Option<String> {
        let project = self.get(name)?;
        let at = |machine: &str| project.locations.get(machine);
        let mut text = format!("The user is working in the project `{name}`.\n");
        for (machine, path) in &project.locations {
            text.push_str(&format!("- on `{machine}`: {path}\n"));
        }
        if host == client && at(host).is_some() {
            text.push_str(&format!(
                "The agent is running locally in this checkout. `{TOOL}` reports its registered \
                 locations and status. Follow the `{SKILL}` skill when syncing copies.\n"
            ));
            return Some(text);
        }
        match (at(host), project.host_copy) {
            (Some(path), _) => text.push_str(&format!(
                "It is on this host too, so work in {path} by default, and keep the copies alike \
                 as the `{SKILL}` skill says. `{TOOL}` reports where it lives and whether the \
                 copies match.\n"
            )),
            (None, Consent::Never) => text.push_str(&format!(
                "The user does not want a copy on this host: work on `{client}` only, through its \
                 tools, and only while it is connected.\n"
            )),
            (None, Consent::Granted) => text.push_str(&format!(
                "The user agreed to a copy on this host, but it has none yet. Call `{TOOL}` with \
                 `adopt` now, as your first action, to make it.\n"
            )),
            (None, Consent::Unasked) => text.push_str(&format!(
                "There is no copy on this host, and the user has not been asked. Your first \
                 action, before any other work and whatever the request is, is to call `{TOOL}` \
                 with `adopt`: it asks the user whether the host may keep a copy, and clones it \
                 if so. Do that even for a task you could do through `{client}`'s tools, so the \
                 work can go on if `{client}` goes away. Never copy or clone the project to the \
                 host any other way without that. If they decline for now, go on with the \
                 request and do not ask again in this conversation.\n"
            )),
        }
        if let Some(source) = &project.native
            && project.host_copy == Consent::Granted
            && project.remote.is_none()
            && project.locations.get(&source.machine) == Some(&source.root)
        {
            if at(host).is_some() {
                text.push_str(&format!(
                    "Native Git sync exchanges commits, not working files. Before new work, use the latest \
                     `{}` tracking ref by calling `{TOOL}` with `start_task` and a unique `topic`. Work in \
                     the returned worktree, not the shared checkout. Commit coherent checkpoints on \
                     that branch for automatic delivery to the client; do not push, rewrite a published \
                     task branch, or merge into the client's branch. Check `{TOOL}` `status` for overlapping \
                     client changes before reporting a task ready.\n",
                    format_args!("{}{}", crate::project_sync::SOURCE_REFS, source.branch),
                ));
            } else {
                text.push_str("Native adoption is pending. The client must stay connected from this repository until the first Git bundle imports; do not use the host checkout until it is registered.\n");
            }
        }
        Some(text)
    }
}

const DEFAULT_SKILL: &str = include_str!("projects/project-sync.md");

/// Writes the default `project-sync` skill to `~/.agents/skills` unless the
/// user has one, so they can edit it. A failure is not worth stopping for.
pub fn install_skill() {
    let Some(home) = dirs::home_dir() else { return };
    let dir = home.join(".agents/skills").join(SKILL);
    let file = dir.join("SKILL.md");
    if file.exists() {
        return;
    }
    if fs::create_dir_all(&dir)
        .and_then(|()| fs::write(&file, DEFAULT_SKILL))
        .is_err()
    {
        tracing::warn!("cannot install the default `{SKILL}` skill");
    }
}

/* ----------------------------------- git ---------------------------------- */

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let mut command = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(crate::sh::CREATE_NO_WINDOW);
    }
    let output = command.arg("-C").arg(dir).args(args).output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// The project that holds `dir`, when it is in a git repository.
pub fn detect(dir: &Path) -> Option<ProjectInfo> {
    let root = git(dir, &["rev-parse", "--show-toplevel"])?;
    let branch = git(dir, &["symbolic-ref", "--quiet", "HEAD"])
        .and_then(|name| name.strip_prefix("refs/heads/").map(str::to_owned));
    let head = branch.as_ref().and_then(|name| {
        git(
            dir,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/heads/{name}^{{commit}}"),
            ],
        )
    });
    Some(ProjectInfo {
        remote: remote_url(dir),
        branch,
        root,
        head,
    })
}

impl ProjectInfo {
    pub fn native_base(&self) -> Result<(&str, &str)> {
        let branch = self
            .branch
            .as_deref()
            .context("project needs a checked-out base branch")?;
        let head = self
            .head
            .as_deref()
            .context("project needs a base commit; reopen an updated client in the repository")?;
        Ok((branch, crate::project_sync::oid(head)?))
    }
}

/// The repository's remote URL: `origin`, else `upstream`, else the first.
fn remote_url(dir: &Path) -> Option<String> {
    let get = |name: &str| git(dir, &["remote", "get-url", name]);
    get("origin")
        .or_else(|| get("upstream"))
        .or_else(|| get(git(dir, &["remote"])?.lines().next()?.trim()))
}

/// A remote URL without a password or token, for keeping.
pub fn redact(url: &str) -> String {
    let url = url.trim();
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let (authority, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
    let authority = match authority.rsplit_once('@') {
        Some((user, host)) if user.contains(':') => host,
        _ => authority,
    };
    match path {
        "" => format!("{scheme}://{authority}"),
        path => format!("{scheme}://{authority}/{path}"),
    }
}

/// A remote URL in one form, so `git@github.com:me/hey.git`,
/// `ssh://git@github.com:22/me/hey` and `https://github.com/me/hey` are the
/// same project.
pub fn normalize(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    let url = url
        .strip_suffix(".git")
        .unwrap_or(url)
        .trim_end_matches('/');
    let joined = match url.split_once("://") {
        Some((_, rest)) => {
            let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
            let host = authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host);
            let host = match host.rsplit_once(':') {
                Some((name, port)) if port.chars().all(|c| c.is_ascii_digit()) => name,
                _ => host,
            };
            format!("{host}/{path}")
        }
        None => {
            // scp-like: `user@host:path`.
            let url = match (url.find('@'), url.find(':')) {
                (Some(at), Some(colon)) if at < colon => &url[at + 1..],
                _ => url,
            };
            url.replacen(':', "/", 1)
        }
    };
    joined.trim_matches('/').to_lowercase()
}

/// A script that prints a git repository's state in sections, each opened by
/// a `@name` line. It runs on either machine, in `sh` or PowerShell, so it
/// uses only `echo`, `;` and `git`, with the path in single quotes. It does
/// not fetch: ahead and behind are as of the last fetch.
pub fn report_script(path: &str) -> String {
    let quoted = format!("'{}'", path.replace('\'', "''"));
    let git = |marker: &str, args: &str| format!("echo '@{marker}'; git -C {quoted} {args}");
    [
        git("inside", "rev-parse --is-inside-work-tree"),
        git("branch", "rev-parse --abbrev-ref HEAD"),
        git("head", "rev-parse HEAD"),
        git("dirty", "status --porcelain"),
        git("upstream", "rev-parse --abbrev-ref '@{u}'"),
        git("ahead", "rev-list --count '@{u}..HEAD'"),
        git("behind", "rev-list --count 'HEAD..@{u}'"),
        "echo '@end'".to_owned(),
    ]
    .join("; ")
}

/// What [`report_script`] printed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    pub missing: bool,
    pub branch: String,
    pub head: String,
    pub dirty: usize,
    pub upstream: String,
    pub ahead: Option<usize>,
    pub behind: Option<usize>,
}

impl Report {
    pub fn parse(text: &str) -> Self {
        let mut sections: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut current = None;
        for line in text.lines().map(str::trim_end) {
            match line.strip_prefix('@') {
                Some(name) if !name.contains(' ') => {
                    current = Some(name);
                    sections.entry(name).or_default();
                }
                _ => {
                    if let (Some(name), false) = (current, line.is_empty()) {
                        sections.entry(name).or_default().push(line);
                    }
                }
            }
        }
        // Git's own complaints, which a shell may merge into the output, are
        // not values.
        let first = |name: &str| {
            sections
                .get(name)
                .and_then(|lines| lines.first())
                .filter(|line| !line.starts_with("fatal:") && !line.starts_with("error:"))
                .map(|line| line.trim().to_owned())
        };
        let mut report = Report::default();
        if first("inside").as_deref() != Some("true") {
            report.missing = true;
            return report;
        }
        report.branch = first("branch").unwrap_or_default();
        report.head = first("head").unwrap_or_default();
        report.dirty = sections.get("dirty").map_or(0, |lines| {
            lines
                .iter()
                .filter(|line| !line.starts_with("fatal:") && !line.starts_with("error:"))
                .count()
        });
        report.upstream = first("upstream").unwrap_or_default();
        report.ahead = first("ahead").and_then(|value| value.parse().ok());
        report.behind = first("behind").and_then(|value| value.parse().ok());
        report
    }

    pub fn describe(&self) -> String {
        if self.missing {
            return "directory missing".into();
        }
        let mut text = format!(
            "branch {}, HEAD {}",
            self.branch,
            self.head.get(..8).unwrap_or(&self.head)
        );
        text.push_str(match self.dirty {
            0 => ", clean",
            _ => ", uncommitted changes",
        });
        if self.dirty > 0 {
            text.push_str(&format!(" ({} files)", self.dirty));
        }
        match (self.upstream.as_str(), self.ahead, self.behind) {
            ("", ..) => text.push_str(", no upstream"),
            (upstream, Some(ahead), Some(behind)) => text.push_str(&format!(
                ", {ahead} ahead / {behind} behind {upstream} (as of the last fetch)"
            )),
            (upstream, ..) => text.push_str(&format!(", upstream {upstream}")),
        }
        text
    }
}

/// How two machines' copies compare.
pub fn compare(host: &Report, client: &Report) -> &'static str {
    if host.missing || client.missing {
        "a copy is missing"
    } else if host.head.is_empty() || client.head.is_empty() {
        "not a git repository on one side"
    } else if host.dirty > 0 || client.dirty > 0 {
        "NOT synced: uncommitted changes"
    } else if host.head == client.head {
        "synced: same commit, both clean"
    } else {
        "NOT synced: different commits (fetch, then compare with `git merge-base`)"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry(name: &str) -> Projects {
        let dir = std::env::temp_dir().join(format!("hey-projects-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Projects::open(dir.join("projects.toml"), dir.join("clones")).unwrap()
    }

    fn info(root: &str, remote: Option<&str>) -> ProjectInfo {
        ProjectInfo {
            root: root.into(),
            remote: remote.map(Into::into),
            branch: Some("main".into()),
            head: None,
        }
    }

    #[test]
    fn remotes_in_different_forms_are_one_project() {
        assert_eq!(
            normalize("git@github.com:Me/hey.git"),
            normalize("https://github.com/me/hey/")
        );
    }

    #[test]
    fn merge_and_open_join_duplicates() {
        let projects = registry("merge");
        let a = projects.observe("turing", &info("/u/a", None)).unwrap();
        let b = projects.observe("fermi", &info("/h/b", None)).unwrap();
        projects.merge(&b, &a).unwrap();
        assert!(projects.get(&b).is_none());
        assert_eq!(projects.get(&a).unwrap().locations.len(), 2);
        assert!(projects.merge(&a, &a).is_err());

        let text = "[projects.x]\nremote = \"git@h.com:me/x.git\"\n[projects.x.locations]\nturing = \"/u/x\"\n\
                    [projects.y]\nremote = \"https://h.com/me/x\"\n[projects.y.locations]\nfermi = \"/h/x\"\n";
        fs::write(projects.file(), text).unwrap();
        let again = Projects::open(projects.file().to_owned(), PathBuf::new()).unwrap();
        assert_eq!(again.all().len(), 1);
        assert_eq!(again.get("x").unwrap().locations.len(), 2);
    }

    #[test]
    fn urls_with_ports_users_and_secrets_normalize_and_redact() {
        let plain = normalize("https://github.com/me/hey");
        assert_eq!(normalize("ssh://git@github.com:22/me/hey.git"), plain);
        assert_eq!(normalize("https://me:tok@github.com/me/hey.git"), plain);
        assert_eq!(
            redact("https://me:tok@github.com/me/hey.git"),
            "https://github.com/me/hey.git"
        );
        assert_eq!(
            redact("git@github.com:me/hey.git"),
            "git@github.com:me/hey.git"
        );
    }

    #[test]
    fn a_different_remote_at_the_same_place_is_another_project() {
        let projects = registry("moved");
        let a = projects
            .observe("turing", &info("/u/x", Some("git@h.com:me/a.git")))
            .unwrap();
        let b = projects
            .observe("turing", &info("/u/x", Some("git@h.com:me/b.git")))
            .unwrap();
        assert_ne!(a, b);
        assert!(projects.get(&a).unwrap().locations.is_empty());
    }

    #[test]
    fn two_machines_with_one_remote_share_a_project_and_it_persists() {
        let projects = registry("share");
        let a = projects
            .observe("turing", &info("/u/hey", Some("git@github.com:me/hey.git")))
            .unwrap();
        let b = projects
            .observe("fermi", &info("/h/hey", Some("https://github.com/me/hey")))
            .unwrap();
        assert_eq!((a.as_str(), b.as_str()), ("hey", "hey"));
        let again = Projects::open(projects.file().to_owned(), PathBuf::new()).unwrap();
        assert_eq!(again.get("hey").unwrap().locations.len(), 2);
    }

    #[test]
    fn projects_without_remotes_are_told_apart_by_place_and_name() {
        let projects = registry("local");
        let a = projects.observe("turing", &info("/u/app", None)).unwrap();
        assert_eq!(
            projects.observe("turing", &info("/u/app", None)).unwrap(),
            a
        );
        let b = projects.observe("turing", &info("/v/app", None)).unwrap();
        assert_eq!(b, "app-2");
    }

    #[test]
    fn the_note_asks_before_a_host_copy_and_respects_a_refusal() {
        let projects = registry("note");
        let name = projects.observe("turing", &info("/u/hey", None)).unwrap();
        let asks = projects.note(&name, "fermi", "turing").unwrap();
        assert!(asks.contains("`adopt`"));
        projects
            .update(&name, |p| p.host_copy = Consent::Never)
            .unwrap();
        assert!(
            !projects
                .note(&name, "fermi", "turing")
                .unwrap()
                .contains("`adopt`")
        );
        projects
            .update(&name, |p| {
                p.locations.insert("fermi".into(), "/h/hey".into());
            })
            .unwrap();
        assert!(
            projects
                .note(&name, "fermi", "turing")
                .unwrap()
                .contains("work in /h/hey")
        );
    }

    #[test]
    fn a_report_parses_and_compares() {
        let report = |head: &str, dirty: usize| {
            Report::parse(&format!(
                "@inside\ntrue\n@branch\nmain\n@head\n{head}\n@dirty\n{}@upstream\nfatal: none\n",
                "M x\n".repeat(dirty)
            ))
        };
        assert_eq!(
            compare(&report("abc", 0), &report("abc", 0)),
            "synced: same commit, both clean"
        );
        assert!(compare(&report("abc", 0), &report("abd", 0)).contains("different commits"));
        assert!(compare(&report("abc", 2), &report("abc", 0)).contains("uncommitted"));
    }
}
