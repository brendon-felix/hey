//! Exchange committed Git history for projects adopted without an origin.
//! Each side writes its own branches; imports only advance tracking refs.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::client::Client;
use crate::projects::{Consent, Project, ProjectInfo, Projects};

pub const MAX_BUNDLE: usize = 64 * 1024 * 1024;
pub const INTERVAL: Duration = Duration::from_secs(5);
pub const SOURCE_REFS: &str = "refs/remotes/hey-source/";
pub const TASK_REFS: &str = "refs/remotes/hey/";
const HEADS: &str = "refs/heads/";
const HOST_TASKS: &str = "refs/heads/hey/";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Source {
    pub machine: String,
    pub root: String,
    pub branch: String,
    /// The specific commit whose reachable history was approved for the seed.
    #[serde(default)]
    pub seed: String,
}

impl Source {
    pub fn matches(&self, project: &Project) -> bool {
        project.host_copy == Consent::Granted
            && project.remote.is_none()
            && project.locations.get(&self.machine) == Some(&self.root)
    }
}

#[derive(Default, Deserialize, Serialize)]
pub struct Tips {
    pub base: Option<String>,
    pub tasks: BTreeMap<String, String>,
}

pub struct Server<'a> {
    pub projects: &'a Projects,
    pub machine: &'a str,
}

pub fn check_name(name: &str) -> Result<()> {
    // Joining a registry key must yield exactly one portable path component.
    ensure!(
        !name.is_empty()
            && !matches!(name, "." | "..")
            && !name.eq_ignore_ascii_case(".hey-worktrees")
            && !name.ends_with(['.', ' '])
            && !name
                .chars()
                .any(|c| c.is_control() || "/\\:<>\"|?*".contains(c)),
        "invalid project name for a native checkout"
    );
    Ok(())
}

impl Server<'_> {
    fn source(&self, name: &str, machine: &str) -> Result<(Source, Option<PathBuf>)> {
        check_name(name)?;
        let project = self.projects.get(name).context("unknown project")?;
        let source = project
            .native
            .as_ref()
            .context("native project sync not enabled")?;
        ensure!(
            source.machine == machine && source.matches(&project),
            "project sync is not authorized for this source"
        );
        oid(&source.seed).context("native sync has no approved seed")?;
        let checkout = self.projects.clone_dir(name);
        let existing = match project.locations.get(self.machine) {
            Some(path) if Path::new(path) == checkout => Some(checkout),
            Some(_) => bail!("project is not in the managed checkout"),
            None => None,
        };
        Ok((source.clone(), existing))
    }

    pub fn tips(&self, name: &str, machine: &str) -> Result<Tips> {
        let (source, Some(dir)) = self.source(name, machine)? else {
            return Ok(Tips::default());
        };
        Ok(Tips {
            base: Some(source_tip(&dir, &source)?),
            tasks: refs(&dir, HOST_TASKS)?,
        })
    }

    pub fn receive(&self, name: &str, machine: &str, bytes: &[u8]) -> Result<()> {
        ensure!(
            bytes.len() <= MAX_BUNDLE,
            "Git bundle exceeds {MAX_BUNDLE} bytes"
        );
        let (source, existing) = self.source(name, machine)?;
        let head = format!("{HEADS}{}", source.branch);
        let track = format!("{SOURCE_REFS}{}", source.branch);
        if let Some(dir) = existing {
            let previous = source_tip(&dir, &source)?;
            let prepared =
                Incoming::verify(Some(&dir), &head, bytes, Some(&previous), None, true, None)?;
            return self
                .projects
                .update_native(name, self.machine, &source, |dir| {
                    ensure!(
                        source_tip(dir, &source)? == previous,
                        "synced base moved; retry the upload"
                    );
                    prepared.publish(dir, &track, Some(&previous))
                });
        }
        let prepared = Incoming::verify(None, &head, bytes, None, Some(&source.seed), true, None)?;
        let checkout = self.projects.clone_dir(name);
        let parent = checkout.parent().context("missing project directory")?;
        fs::create_dir_all(parent)?;
        let tmp = Scratch::new(parent)?;
        let dir = tmp.0.join("checkout");
        private_dir(&dir)?;
        init(&dir, &source.seed, false)?;
        prepared.publish(&dir, &track, None)?;
        checkout_git(&dir, |c| {
            c.args(["checkout", "--detach", &source.seed, "--"])
        })?;
        // Recheck consent, the registered source and the destination under the registry lock.
        self.projects
            .finish_native(name, self.machine, &source, &dir)?;
        Ok(())
    }

    pub fn start_task(&self, name: &str, machine: &str, topic: &str) -> Result<(PathBuf, String)> {
        let (source, Some(dir)) = self.source(name, machine)? else {
            bail!("project seed is pending")
        };
        ensure!(
            !topic.is_empty()
                && topic.len() <= 80
                && topic
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "task topic must be 1–80 letters, numbers, hyphens or underscores"
        );
        let branch = format!("hey/{topic}");
        let base = source_tip(&dir, &source)?;
        let parent = dir
            .parent()
            .context("missing project directory")?
            .join(".hey-worktrees");
        private_dir(&parent)?;
        let worktrees = parent.join(name);
        private_dir(&worktrees)?;
        let path = worktrees.join(topic);
        ensure!(
            matches!(fs::symlink_metadata(&path), Err(error) if error.kind() == std::io::ErrorKind::NotFound),
            "task worktree already exists: {}",
            path.display()
        );
        checkout_git(&dir, |c| {
            c.args(["worktree", "add", "-b", &branch, "--"])
                .arg(&path)
                .arg(&base)
        })?;
        Ok((path, base))
    }

    pub fn send(
        &self,
        name: &str,
        machine: &str,
        topic: &str,
        have: Option<&str>,
    ) -> Result<Option<Vec<u8>>> {
        let (_, Some(dir)) = self.source(name, machine)? else {
            bail!("project seed is pending")
        };
        export(&dir, &format!("{HOST_TASKS}{topic}"), have)
    }
}

/// Only sync the repository this client actually opened, never a path supplied by the host.
pub fn spawn(client: Client, machine: String, info: ProjectInfo) {
    tokio::spawn(async move {
        let mut last_error = None;
        loop {
            let error = match tokio::time::timeout(
                Duration::from_secs(120),
                exchange(&client, &machine, &info),
            )
            .await
            {
                Ok(result) => result.err().map(|e| format!("{e:#}")),
                Err(_) => Some("project sync timed out; retrying on the next pass".into()),
            };
            if error != last_error
                && let Some(error) = &error
            {
                tracing::warn!(%error, "native project sync did not finish");
            }
            last_error = error;
            let delay = if last_error.is_some() {
                INTERVAL * 3
            } else {
                INTERVAL
            };
            tokio::time::sleep(delay).await;
        }
    });
}

async fn exchange(client: &Client, machine: &str, info: &ProjectInfo) -> Result<()> {
    let projects = client.projects().await?;
    for (name, project) in projects {
        let Some(source) = project.native.as_ref() else {
            continue;
        };
        if !source.matches(&project) || source.machine != machine || source.root != info.root {
            continue;
        }
        let dir = PathBuf::from(&info.root);
        let local = dir.clone();
        let expected = source.clone();
        tokio::task::spawn_blocking(move || live_source(&local, &expected)).await??;
        let tips = client.project_sync_tips(&name).await?;
        let mut errors = Vec::new();
        let base = tips.base.as_deref();
        let mut tracked = if tips.tasks.is_empty() {
            BTreeMap::new()
        } else {
            let local = dir.clone();
            tokio::task::spawn_blocking(move || refs(&local, TASK_REFS)).await??
        };
        for (topic, advertised) in tips.tasks {
            let have = tracked.remove(&topic);
            if have.as_deref() == Some(&advertised) {
                continue;
            }
            if let Err(error) = download_task(
                client,
                &dir,
                &name,
                &topic,
                have,
                base.filter(|base| *base != advertised),
            )
            .await
            {
                errors.push(format!("hey/{topic}: {error:#}"));
            }
        }
        // Report a failure in one direction without blocking the other.
        let upload = async {
            let source = source.clone();
            if let Some(bytes) = tokio::task::spawn_blocking(move || {
                export_source(&dir, &source, tips.base.as_deref())
            })
            .await??
            {
                client.project_sync_upload(&name, bytes).await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        if let Err(error) = upload.await {
            errors.push(format!("client base: {error:#}"));
        }
        ensure!(errors.is_empty(), "{name}: {}", errors.join("; "));
    }
    Ok(())
}

async fn download_task(
    client: &Client,
    dir: &Path,
    name: &str,
    topic: &str,
    mut have: Option<String>,
    base: Option<&str>,
) -> Result<()> {
    let track = format!("{TASK_REFS}{topic}");
    if let (None, Some(base)) = (&have, base) {
        let local = dir.to_owned();
        let base = oid(base)?.to_owned();
        // A new task usually descends from a commit the client already has.
        have = tokio::task::spawn_blocking(move || -> Result<_> {
            Ok(output(&local, |c| {
                c.args(["cat-file", "-e", &format!("{base}^{{commit}}")])
            })?
            .status
            .success()
            .then_some(base))
        })
        .await??;
    }
    if let Some(bytes) = client
        .project_sync_download(name, topic, have.as_deref())
        .await?
    {
        let local = dir.to_owned();
        let head = format!("{HOST_TASKS}{topic}");
        tokio::task::spawn_blocking(move || import(&local, &head, &track, &bytes, have.as_deref()))
            .await??;
    }
    Ok(())
}

fn command(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_NAMESPACE")
        .env_remove("GIT_PREFIX")
        .env_remove("GIT_IMPLICIT_WORK_TREE")
        .env_remove("GIT_SHALLOW_FILE")
        .env(
            "GIT_GRAFT_FILE",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "advice.graftFileDeprecated=false",
            "-c",
            "fetch.fsckObjects=true",
        ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(crate::sh::CREATE_NO_WINDOW);
    }
    cmd
}

fn output(dir: &Path, args: impl FnOnce(&mut Command) -> &mut Command) -> Result<Output> {
    args(&mut command(dir)).output().context("cannot run git")
}

fn checked(output: Output) -> Result<String> {
    ensure!(
        output.status.success(),
        "git: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8(output.stdout).context("git returned non-UTF-8 output")
}

fn git(dir: &Path, args: impl FnOnce(&mut Command) -> &mut Command) -> Result<String> {
    checked(output(dir, args)?)
}

// Do not let a client tree's .gitattributes select filters from the host's
// system or global Git configuration during an automatic checkout.
fn checkout_git(dir: &Path, args: impl FnOnce(&mut Command) -> &mut Command) -> Result<String> {
    git(dir, |c| {
        c.env_remove("GIT_CONFIG")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_CONFIG_PARAMETERS");
        args(c)
    })
}

pub fn oid(text: &str) -> Result<&str> {
    ensure!(
        matches!(text.len(), 40 | 64)
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid Git object ID"
    );
    Ok(text)
}

fn check_ref(dir: &Path, name: &str) -> Result<()> {
    ensure!(
        name.starts_with("refs/") && !name.ends_with('/'),
        "invalid Git ref"
    );
    git(dir, |c| c.args(["check-ref-format", name]))?;
    Ok(())
}

fn refs(dir: &Path, prefix: &str) -> Result<BTreeMap<String, String>> {
    ensure!(
        dir.join(".git").exists(),
        "not a Git checkout: {}",
        dir.display()
    );
    let listing = git(dir, |c| {
        c.args([
            "for-each-ref",
            "--format=%(objectname) %(refname) %(symref)",
            prefix,
        ])
    })?;
    let mut refs = BTreeMap::new();
    for line in listing.lines() {
        let mut fields = line.split(' ');
        if let (Some(hash), Some(name), Some("")) = (fields.next(), fields.next(), fields.next())
            && let Some(suffix) = name.strip_prefix(prefix)
        {
            refs.insert(suffix.to_owned(), oid(hash)?.to_owned());
        }
    }
    Ok(refs)
}

fn tip(dir: &Path, name: &str) -> Result<Option<String>> {
    check_ref(dir, name)?;
    // for-each-ref matches descendants too; only use the exact, non-symbolic ref.
    Ok(refs(dir, name)?.remove(""))
}

pub fn source_tip(dir: &Path, source: &Source) -> Result<String> {
    let base = tip(dir, &format!("{SOURCE_REFS}{}", source.branch))?
        .context("no client base has synced")?;
    ensure!(
        ancestor(dir, &source.seed, &base)?,
        "synced base does not descend from its approved seed"
    );
    Ok(base)
}

fn ancestor(dir: &Path, old: &str, new: &str) -> Result<bool> {
    oid(old)?;
    oid(new)?;
    let output = output(dir, |c| c.args(["merge-base", "--is-ancestor", old, new]))?;
    if matches!(output.status.code(), Some(1)) {
        return Ok(false);
    }
    checked(output)?;
    Ok(true)
}

/// Report overlapping paths, not merge conflicts: Git may still merge those paths cleanly.
pub fn overlap(dir: &Path, source: &Source) -> Result<Vec<String>> {
    let Some(base) = tip(dir, &format!("{SOURCE_REFS}{}", source.branch))? else {
        return Ok(Vec::new());
    };
    let mut warnings = Vec::new();
    for (topic, head) in refs(dir, HOST_TASKS)? {
        let merged = output(dir, |c| c.args(["merge-base", &base, &head]))?;
        if merged.status.code() == Some(1) {
            continue;
        }
        let common = checked(merged)?;
        let common = oid(common.trim())?;
        if common == base || common == head {
            continue;
        }
        let changed = |tip: &str| -> Result<_> {
            let out = output(dir, |c| {
                c.args([
                    "diff",
                    "--no-ext-diff",
                    "--no-renames",
                    "--name-only",
                    "-z",
                    common,
                    tip,
                    "--",
                ])
            })?;
            ensure!(out.status.success(), "git could not list changed paths");
            Ok(out
                .stdout
                .split(|byte| *byte == 0)
                .filter(|path| !path.is_empty())
                .map(<[u8]>::to_vec)
                .collect::<std::collections::BTreeSet<_>>())
        };
        let base_changes = changed(&base)?;
        let task_changes = changed(&head)?;
        let mut paths = base_changes.intersection(&task_changes);
        let listed = paths
            .by_ref()
            .take(8)
            .map(|p| format!("{:?}", String::from_utf8_lossy(p)))
            .collect::<Vec<_>>();
        if !listed.is_empty() {
            let extra = paths.count();
            warnings.push(format!(
                "hey/{topic} and the synced base both changed {}{}",
                listed.join(", "),
                if extra > 0 {
                    format!(" and {extra} more")
                } else {
                    String::new()
                }
            ));
        }
    }
    Ok(warnings)
}

fn live_source(dir: &Path, source: &Source) -> Result<String> {
    oid(&source.seed)?;
    let root = git(dir, |c| c.args(["rev-parse", "--show-toplevel"]))?;
    ensure!(
        Path::new(root.trim_end_matches(['\r', '\n'])) == dir && dir == Path::new(&source.root),
        "native source is no longer at the approved Git root"
    );
    ensure!(
        git(dir, |c| c.arg("remote"))?.is_empty(),
        "native source now has a Git remote"
    );
    let shallow = git(dir, |c| c.args(["rev-parse", "--is-shallow-repository"]))?;
    ensure!(
        shallow.trim() == "false",
        "native source must not be a shallow repository"
    );
    let head = format!("{HEADS}{}", source.branch);
    tip(dir, &head)?.context("approved source branch is missing")
}

fn export_source(dir: &Path, source: &Source, have: Option<&str>) -> Result<Option<Vec<u8>>> {
    let current = live_source(dir, source)?;
    if have == Some(&current) {
        return Ok(None);
    }
    let head = format!("{HEADS}{}", source.branch);
    let tmp = Scratch::new(&std::env::temp_dir())?;
    let view = tmp.0.join("repo");
    private_dir(&view)?;
    init_view(&view, &source.seed, Some(dir))?;
    let (next, previous) = if let Some(have) = have {
        oid(have)?;
        ensure!(
            is_commit(&view, have)?,
            "host base is unknown in this repository; not sending a complete bundle"
        );
        ensure!(
            ancestor(&view, &source.seed, have)?,
            "host base does not descend from the approved seed"
        );
        check_advance(&view, have, &current, true)?;
        (current.as_str(), Some(have))
    } else {
        ensure!(
            ancestor(&view, &source.seed, &current)?,
            "approved seed is no longer on the source branch"
        );
        // Even if there are newer commits, the initial upload is the approved snapshot only.
        (source.seed.as_str(), None)
    };
    let file = tmp.0.join("project.bundle");
    create_bundle(&view, &file, &head, next, previous)?;
    ensure!(
        live_source(dir, source)? == current,
        "source branch moved while preparing upload; retry"
    );
    Ok(Some(fs::read(file)?))
}

fn export(dir: &Path, head: &str, have: Option<&str>) -> Result<Option<Vec<u8>>> {
    let Some(current) = tip(dir, head)? else {
        return Ok(None);
    };
    if have == Some(&current) {
        return Ok(None);
    }
    let previous = if let Some(have) = have {
        oid(have)?;
        // No prerequisite unless we can prove the receiver's tip is an ancestor.
        // A complete bundle lets the receiver detect divergence if the branch was rewritten.
        ancestor(dir, have, &current)
            .unwrap_or(false)
            .then(|| format!("^{have}"))
    } else {
        None
    };
    let tmp = Scratch::new(&std::env::temp_dir())?;
    let file = tmp.0.join("project.bundle");
    git(dir, |c| {
        c.args(["bundle", "create"])
            .arg(&file)
            .arg(head)
            .args(previous)
    })?;
    ensure!(
        fs::metadata(&file)?.len() <= MAX_BUNDLE as u64,
        "Git bundle exceeds {MAX_BUNDLE} bytes"
    );
    Ok(Some(fs::read(file)?))
}

fn bundle_head(dir: &Path, file: &Path, head: &str) -> Result<String> {
    check_ref(dir, head)?;
    let listing = git(dir, |c| c.args(["bundle", "list-heads"]).arg(file))?;
    let (hash, name) = listing
        .trim_end()
        .split_once(' ')
        .context("bundle contains no ref")?;
    ensure!(name == head, "bundle must contain exactly {head}");
    Ok(oid(hash)?.to_owned())
}

fn init(dir: &Path, hash: &str, bare: bool) -> Result<()> {
    let format = if oid(hash)?.len() == 64 {
        "sha256"
    } else {
        "sha1"
    };
    checkout_git(dir, |c| {
        c.args(["init", "--template=", &format!("--object-format={format}")]);
        if bare {
            c.arg("--bare");
        }
        c
    })?;
    Ok(())
}

fn init_view(view: &Path, hash: &str, alternate: Option<&Path>) -> Result<()> {
    init(view, hash, true)?;
    if let Some(dir) = alternate {
        let objects = git(dir, |c| {
            c.args([
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ])
        })?;
        let path = objects
            .strip_suffix('\n')
            .context("invalid Git object directory")?;
        ensure!(
            !path.contains(['\r', '\n']) && Path::new(path).is_absolute(),
            "invalid Git object directory"
        );
        fs::write(view.join("objects/info/alternates"), objects)?;
    }
    Ok(())
}

fn is_commit(dir: &Path, hash: &str) -> Result<bool> {
    oid(hash)?;
    Ok(output(dir, |c| c.args(["cat-file", "-t", hash]))?.stdout == b"commit\n")
}

fn check_advance(dir: &Path, old: &str, new: &str, source: bool) -> Result<()> {
    ensure!(
        ancestor(dir, old, new)?,
        "branch diverged ({old} → {new}); preserving the previous tip"
    );
    if source {
        let roots = git(dir, |c| {
            c.args(["rev-list", "--max-parents=0", &format!("{old}..{new}")])
        })?;
        ensure!(
            roots.is_empty(),
            "source update introduces unrelated history"
        );
    }
    Ok(())
}

/// Create a bundle from a frozen ref in a temporary repository. It can only
/// contain objects reachable from `next`, excluding `previous`'s history.
fn create_bundle(
    dir: &Path,
    file: &Path,
    head: &str,
    next: &str,
    previous: Option<&str>,
) -> Result<()> {
    check_ref(dir, head)?;
    checkout_git(dir, |c| c.args(["update-ref", "--no-deref", head, next]))?;
    checkout_git(dir, |c| {
        c.args(["bundle", "create"])
            .arg(file)
            .arg(head)
            .args(previous.map(|p| format!("^{p}")))
    })?;
    ensure!(
        fs::metadata(file)?.len() <= MAX_BUNDLE as u64,
        "Git bundle exceeds {MAX_BUNDLE} bytes"
    );
    Ok(())
}

struct Incoming {
    _tmp: Scratch,
    next: String,
    clean_bundle: Option<PathBuf>,
}

impl Incoming {
    fn verify(
        dir: Option<&Path>,
        head: &str,
        bytes: &[u8],
        previous: Option<&str>,
        seed: Option<&str>,
        source: bool,
        prerequisite: Option<&str>,
    ) -> Result<Self> {
        ensure!(
            bytes.len() <= MAX_BUNDLE,
            "Git bundle exceeds {MAX_BUNDLE} bytes"
        );
        let tmp = Scratch::new(&std::env::temp_dir())?;
        let file = tmp.0.join("incoming.bundle");
        fs::write(&file, bytes)?;
        let next = bundle_head(&tmp.0, &file, head)?;
        if let Some(seed) = seed {
            ensure!(
                next == seed,
                "bundle does not match the approved seed {seed}"
            );
        }
        if previous == Some(&next) {
            return Ok(Self {
                _tmp: tmp,
                next,
                clean_bundle: None,
            });
        }
        let view = tmp.0.join("quarantine");
        private_dir(&view)?;
        init_view(&view, &next, dir)?;
        checkout_git(&view, |c| c.args(["bundle", "unbundle"]).arg(&file))?;
        ensure!(is_commit(&view, &next)?, "bundle tip is not a commit");
        if let Some(old) = previous {
            check_advance(&view, old, &next, source)?;
        }
        // The incoming pack may carry objects unrelated to the advertised tip.
        // Never move it into the live repository. Regenerate a pack from the
        // verified commit graph, discarding everything outside the accepted range.
        let mut repack_from = previous;
        if repack_from.is_none()
            && let (Some(dir), Some(base)) = (dir, prerequisite)
            && is_commit(dir, base)?
            && ancestor(&view, base, &next)?
        {
            // A newly tracked task may share years of history with the local
            // base. Exclude only a verified local ancestor, never a tip that
            // exists solely in the incoming pack.
            repack_from = Some(base);
        }
        let clean_bundle = if repack_from == Some(next.as_str()) {
            None
        } else {
            let clean_bundle = tmp.0.join("verified.bundle");
            create_bundle(&view, &clean_bundle, head, &next, repack_from)?;
            Some(clean_bundle)
        };
        Ok(Self {
            _tmp: tmp,
            next,
            clean_bundle,
        })
    }

    fn publish(&self, dir: &Path, track: &str, previous: Option<&str>) -> Result<()> {
        if let Some(bundle) = &self.clean_bundle {
            checkout_git(dir, |c| c.args(["bundle", "unbundle"]).arg(bundle))?;
        }
        if previous != Some(self.next.as_str()) {
            let zero = "0".repeat(self.next.len());
            git(dir, |c| {
                c.args([
                    "update-ref",
                    "--no-deref",
                    track,
                    &self.next,
                    previous.unwrap_or(&zero),
                ])
            })?;
        }
        Ok(())
    }
}

fn import(dir: &Path, head: &str, track: &str, bytes: &[u8], have: Option<&str>) -> Result<String> {
    let previous = tip(dir, track)?;
    let prepared = Incoming::verify(
        Some(dir),
        head,
        bytes,
        previous.as_deref(),
        None,
        false,
        have,
    )?;
    prepared.publish(dir, track, previous.as_deref())?;
    Ok(prepared.next)
}

fn private_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(dir)
    };
    #[cfg(not(unix))]
    let created = fs::create_dir(dir);
    match created {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = fs::symlink_metadata(dir)?;
            ensure!(
                metadata.is_dir(),
                "not a private directory: {}",
                dir.display()
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                ensure!(
                    metadata.permissions().mode() & 0o077 == 0,
                    "not a private directory: {}",
                    dir.display()
                );
            }
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(parent: &Path) -> Result<Self> {
        let mut id = [0; 16];
        getrandom::fill(&mut id)
            .map_err(|error| anyhow::anyhow!("cannot allocate a scratch path: {error}"))?;
        let dir = parent.join(format!(".hey-bundle-{:032x}", u128::from_ne_bytes(id)));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&dir)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
#[path = "project_sync_tests.rs"]
mod tests;
