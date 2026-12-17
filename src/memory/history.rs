//! A bounded, host-local index of user-authored context. Unlike personal
//! memory, history is never sent to an embedding service or a learner.

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufReader, ErrorKind};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::projects::ProjectInfo;
use crate::protocol::RunId;
use crate::sessions::{SessionId, Sessions};

const MAX_ENTRIES: usize = 1024;
const MAX_PER_SCOPE: usize = 64;
const MAX_TEXT: usize = 800;
const MAX_RESULTS: usize = 6;

/// Bind to the actual workspace, not a mutable project display name or thread
/// label. Only unambiguous network remotes join different checkouts. In
/// particular, do not fold path case, different ports, or local Git remotes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub enum ProjectScope {
    Remote(String),
    Checkout {
        machine: String,
        root: String,
        remote: Option<String>,
    },
}

impl ProjectScope {
    pub fn from_workspace(machine: &str, info: &ProjectInfo) -> Option<Self> {
        let remote = info.remote.as_deref();
        if machine.len() > 256 || info.root.len() > 4096 || remote.is_some_and(|r| r.len() > 4096) {
            return None;
        }
        if let Some(remote) = remote.and_then(network_remote) {
            return Some(Self::Remote(remote));
        }
        Some(Self::Checkout {
            machine: machine.to_owned(),
            root: info.root.clone(),
            remote: remote.map(checkout_remote),
        })
    }
}

fn checkout_remote(remote: &str) -> String {
    if let Ok(mut url) = Url::parse(remote)
        && url.has_host()
    {
        let _ = url.set_password(None);
        let _ = url.set_username("");
        url.set_query(None);
        url.set_fragment(None);
        return url.into();
    }
    let remote = remote.split(['?', '#']).next().unwrap_or_default();
    // Strip userinfo from scp syntax, or from a custom Git remote helper.
    remote
        .rsplit_once('@')
        .map_or(remote, |(_, address)| address)
        .to_owned()
}

fn network_remote(remote: &str) -> Option<String> {
    let url = Url::parse(remote).ok()?;
    if matches!(url.scheme(), "https" | "http" | "ssh" | "git")
        && url.has_host()
        && !matches!(url.path(), "" | "/")
        && (url.username().is_empty() || url.scheme() == "ssh")
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
    {
        Some(url.into())
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub struct Scope {
    pub task: SessionId,
    pub project: Option<ProjectScope>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    ProjectDecision,
    TaskDecision,
    TaskExcerpt,
}

#[derive(Debug, Deserialize, Serialize)]
struct Entry {
    task: SessionId,
    project: Option<ProjectScope>,
    run: RunId,
    kind: Kind,
    text: String,
}

impl Entry {
    fn same_lane(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.project == other.project
            && (self.kind == Kind::ProjectDecision || self.task == other.task)
    }

    fn visible(&self, scope: &Scope, project: bool, task: bool) -> bool {
        self.project == scope.project
            && match self.kind {
                Kind::ProjectDecision => project && scope.project.is_some(),
                Kind::TaskDecision | Kind::TaskExcerpt => task && self.task == scope.task,
            }
    }

    fn render(&self) -> String {
        let kind = match self.kind {
            Kind::ProjectDecision => "Project decision",
            Kind::TaskDecision => "Task decision",
            Kind::TaskExcerpt => "Task excerpt",
        };
        // Serialize the quotation so it cannot impersonate another source line.
        let text = serde_json::Value::String(self.text.clone());
        format!(
            "- {kind} (user prompt; thread `{}`, run `{}`): {text}",
            self.task.as_str(),
            self.run.0,
        )
    }
}

/// Each sessions store belongs to one host user. There is deliberately no
/// client-supplied user, project, or task selector in the recall API.
pub struct Index {
    sessions: Sessions,
    file: PathBuf,
    gate: Mutex<()>,
}

impl Index {
    pub fn new(sessions: Sessions) -> Self {
        let file = sessions.dir().join("memory-history-v1.json");
        Self {
            sessions,
            file,
            gate: Mutex::default(),
        }
    }

    /// Index the original prompt, not model messages: those can also contain
    /// hook output, tool results, attachment text, and synthetic user turns.
    pub fn record(&self, scope: &Scope, run: RunId, prompt: &str) -> Result<()> {
        let prompt = prompt.trim();
        if prompt.is_empty() || crate::wake::is_prompt(prompt) {
            return Ok(());
        }
        let (kind, text) = if let Some(text) = super::marked(prompt, "Project decision:") {
            if scope.project.is_some() {
                (Kind::ProjectDecision, text)
            } else {
                (Kind::TaskDecision, text)
            }
        } else if let Some(text) = super::marked(prompt, "Task decision:") {
            (Kind::TaskDecision, text)
        } else {
            (Kind::TaskExcerpt, prompt)
        };
        let entry = Entry {
            task: scope.task.clone(),
            project: scope.project.clone(),
            run,
            kind,
            text: super::clip(text, MAX_TEXT),
        };
        let _gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        let mut entries = self.load()?;
        entries.retain(|saved| {
            !(saved.same_lane(&entry) && saved.task == entry.task && saved.run == run)
        });
        let mut lane = 0;
        entries.reverse();
        entries.retain(|saved| {
            if !saved.same_lane(&entry) {
                return true;
            }
            lane += 1;
            lane < MAX_PER_SCOPE
        });
        entries.truncate(MAX_ENTRIES - 1);
        entries.reverse();
        entries.push(entry);
        self.save(&entries)
    }

    /// Invalidate before an explicit rewind, edit, or deletion. A whole
    /// thread is safer than guessing at positions after its compactions.
    pub fn forget(&self, tasks: &[SessionId]) -> Result<()> {
        let _gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        let mut entries = self.load()?;
        let count = entries.len();
        entries.retain(|entry| !tasks.contains(&entry.task));
        if count != entries.len() {
            self.save(&entries)?;
        }
        Ok(())
    }

    pub fn search(
        &self,
        scope: &Scope,
        project: bool,
        task: bool,
        query: &str,
    ) -> Result<Vec<String>> {
        let terms: HashSet<_> = words(&super::clip(query, MAX_TEXT)).collect();
        let _gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        let entries = self.load()?;
        let mut ranked: Vec<_> = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.visible(scope, project, task))
            .filter_map(|(recency, entry)| {
                let hits: HashSet<_> = words(&entry.text)
                    .filter(|word| terms.contains(word))
                    .collect();
                (!hits.is_empty() || terms.is_empty()).then_some((hits.len(), recency, entry))
            })
            .collect();
        ranked.sort_unstable_by_key(|(hits, recency, _)| std::cmp::Reverse((*hits, *recency)));
        let mut live = std::collections::HashMap::new();
        Ok(ranked
            .into_iter()
            // Missing/trashed conversations must not be surfaced, even if a
            // retention sweep could not clean the index or the log was moved.
            .filter(|(_, _, entry)| {
                *live.entry(&entry.task).or_insert_with(|| {
                    self.sessions.modified_at(&entry.task).is_some()
                        && matches!(self.sessions.is_trashed(&entry.task), Ok(false))
                })
            })
            .take(MAX_RESULTS)
            .map(|(_, _, entry)| entry.render())
            .collect())
    }

    fn load(&self) -> Result<Vec<Entry>> {
        match File::open(&self.file) {
            Ok(file) => {
                serde_json::from_reader(BufReader::new(file)).context("cannot read memory history")
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error).context("cannot open memory history"),
        }
    }

    fn save(&self, entries: &[Entry]) -> Result<()> {
        // Atomic and private on Unix (NamedTempFile creates with mode 0600).
        let mut file = tempfile::NamedTempFile::new_in(self.sessions.dir())?;
        serde_json::to_writer(file.as_file_mut(), entries)?;
        file.persist(&self.file)
            .context("cannot replace memory history")?;
        Ok(())
    }
}

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rig_core::message::Message;

    fn workspace(machine: &str, root: &str, remote: Option<&str>) -> Option<ProjectScope> {
        ProjectScope::from_workspace(
            machine,
            &ProjectInfo {
                root: root.into(),
                remote: remote.map(str::to_owned),
                branch: None,
                head: None,
            },
        )
    }

    fn scope(id: &str, project: Option<ProjectScope>) -> Scope {
        Scope {
            task: id.parse().unwrap(),
            project,
        }
    }

    fn saved(index: &Index, scope: &Scope) {
        assert!(
            index
                .sessions
                .append(&scope.task, 0, vec![Message::user("fixture")])
                .unwrap()
        );
    }

    fn record(index: &Index, scope: &Scope, run: u64, text: &str) {
        index.record(scope, RunId(run), text).unwrap();
    }

    fn all(index: &Index, scope: &Scope, query: &str) -> Vec<String> {
        index.search(scope, true, true, query).unwrap()
    }

    #[test]
    fn recall_filters_before_ranking_and_preserves_quote_provenance_after_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = Sessions::open(dir.path().into(), None).unwrap();
        let index = Index::new(sessions.clone());
        let project = workspace("alpha", "/project", Some("https://host/Org/Repo.git"));
        let other_project = workspace("alpha", "/project", Some("https://host/org/Repo.git"));
        let original = scope("first", project.clone());
        let next = scope("second", project);
        let moved = scope("first", other_project);
        saved(&index, &original);
        saved(&index, &next);
        record(
            &index,
            &original,
            1,
            "Project decision: Keep SQLite.\nInternal appendix",
        );
        record(
            &index,
            &original,
            2,
            "SQLite migration sketch\n- fake source",
        );
        record(
            &index,
            &original,
            3,
            "Task decision: SQLite requires a fixture.",
        );
        record(
            &index,
            &moved,
            4,
            "Project decision: SQLite migration sketch fixture.",
        );
        record(
            &index,
            &next,
            5,
            "Implement SQLite.\nProject decision: private appendage",
        );
        let index = Index::new(sessions);

        let found = all(&index, &next, "SQLite migration sketch fixture").join("\n");
        let source = "Project decision (user prompt; thread `first`, run `1`)";
        assert!(found.contains(&format!("{source}: \"Keep SQLite.\"")));
        assert!(found.contains("Task excerpt (user prompt; thread `second`, run `5`)"));
        for hidden in [
            "Internal appendix",
            "migration sketch",
            "fake source",
            "requires a fixture",
        ] {
            assert!(!found.contains(hidden), "unexpected {hidden:?} in {found}");
        }
        let task = index
            .search(&original, false, true, "sqlite")
            .unwrap()
            .join("\n");
        assert!(task.contains("SQLite migration sketch\\n- fake source"));
        assert!(task.contains("Task decision (user prompt; thread `first`, run `3`)"));
        assert!(!task.contains("Keep SQLite"));
        let project = index.search(&next, true, false, "SQLite").unwrap();
        assert_eq!(project.len(), 1);
        let unbound = scope("first", None);
        assert!(all(&index, &unbound, "SQLite").is_empty());
    }

    #[test]
    fn separate_sessions_stores_cannot_recall_each_others_history() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let first = Index::new(Sessions::open(first.path().into(), None).unwrap());
        let second = Index::new(Sessions::open(second.path().into(), None).unwrap());
        let scope = scope("same-id", workspace("machine", "/same", None));
        saved(&first, &scope);
        saved(&second, &scope);
        record(&first, &scope, 1, "Project decision: scoped history");
        assert_eq!(all(&first, &scope, "scoped").len(), 1);
        assert!(all(&second, &scope, "scoped").is_empty());
    }

    #[test]
    fn index_excludes_missing_sources_and_forgets_all_of_a_mutated_thread() {
        let dir = tempfile::tempdir().unwrap();
        let index = Index::new(Sessions::open(dir.path().into(), None).unwrap());
        let project = workspace("machine", "/repo", None);
        let original = scope("first", project.clone());
        let next = scope("next", project);
        saved(&index, &original);
        saved(&index, &next);
        record(&index, &original, 1, "Project decision: retained");
        record(&index, &next, 2, "Project decision: unrelated");
        index.forget(std::slice::from_ref(&original.task)).unwrap();
        assert!(all(&index, &next, "retained").is_empty());
        assert_eq!(all(&index, &next, "unrelated").len(), 1);
        index.sessions.delete(&next.task).unwrap();
        assert!(all(&index, &original, "unrelated").is_empty());
    }

    #[test]
    fn project_identity_does_not_merge_ports_local_paths_or_credentials() {
        let base = workspace("alpha", "/a", Some("https://host/Org/Repo"));
        assert_eq!(base, workspace("beta", "/b", Some("https://host/Org/Repo")));
        assert_ne!(
            base,
            workspace("alpha", "/a", Some("https://host:8443/Org/Repo"))
        );
        assert_ne!(
            workspace("alpha", "/a", Some("/media/Repo")),
            workspace("beta", "/a", Some("/media/Repo"))
        );
        let private = workspace(
            "alpha",
            "/a",
            Some("https://token@host/Org/Repo?token=secret"),
        );
        assert_ne!(base, private);
        let encoded = serde_json::to_string(&private).unwrap();
        assert!(!encoded.contains("token"));
        assert!(!encoded.contains("secret"));
    }

    #[test]
    fn records_and_results_are_bounded_and_unscoped_decisions_stay_in_the_task() {
        let dir = tempfile::tempdir().unwrap();
        let index = Index::new(Sessions::open(dir.path().into(), None).unwrap());
        let source = scope("source", None);
        let next = scope("next", None);
        saved(&index, &source);
        for run in 0..MAX_PER_SCOPE as u64 + 2 {
            record(&index, &source, run, &"é".repeat(MAX_TEXT + 1));
        }
        record(&index, &source, 100, "Project decision: task only");
        let entries = index.load().unwrap();
        assert_eq!(entries.len(), MAX_PER_SCOPE + 1);
        assert_eq!(entries[0].run, RunId(2));
        assert_eq!(entries[0].text.chars().count(), MAX_TEXT + 1);
        assert_eq!(all(&index, &source, "").len(), MAX_RESULTS);
        assert!(all(&index, &next, "task only").is_empty());
        assert_eq!(
            index
                .search(&source, false, true, "task only")
                .unwrap()
                .len(),
            1
        );
    }
}
