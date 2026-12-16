/* -------------------------------------------------------------------------- */
/*                                 sessions.rs                                */
/* -------------------------------------------------------------------------- */

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result};
use chrono::{Local, NaiveDateTime};
use rig_core::conversation::{Author, Conversation};
use rig_core::message::{Message, UserContent};
use rig_memory::{DirStore, Store, SummaryState};

use crate::mirror::Mirror;
use serde::{Deserialize, Serialize};

use crate::{compaction, mention};

mod retention;

const ID_FORMAT: &str = "%Y%m%d-%H%M%S%3f";

/// Where the marks of a store's conversations are kept, beside its `logs/`;
/// the store reads only its own folders, so it leaves the file alone.
const MARKS: &str = "threads.json";

/// Where the names models gave conversations are kept.
const NAMES: &str = "names.json";

/// A conversation's log name: when it started, so names sort by age. Names
/// arrive from clients, so they hold only characters safe in a file name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SessionId(String);

impl SessionId {
    pub fn new() -> Self {
        Self(Local::now().format(ID_FORMAT).to_string())
    }

    /// Background hooks can submit concurrently in the same millisecond.
    pub fn background() -> Self {
        let suffix = getrandom::u64().unwrap_or_else(|_| u64::from(std::process::id()));
        let time = Local::now().format(ID_FORMAT);
        Self(format!("{time}_{suffix:016x}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// When the conversation started, for an id hey made.
    pub fn started(&self) -> Option<NaiveDateTime> {
        let time = self
            .0
            .split_once('_')
            .map_or(self.as_str(), |(time, _)| time);
        NaiveDateTime::parse_from_str(time, ID_FORMAT).ok()
    }
}

impl FromStr for SessionId {
    type Err = String;

    fn from_str(id: &str) -> Result<Self, Self::Err> {
        let valid = (1..=64).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        valid
            .then(|| Self(id.to_owned()))
            .ok_or_else(|| format!("invalid thread id {id:?}"))
    }
}

impl TryFrom<String> for SessionId {
    type Error = String;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        id.parse()
    }
}

impl From<SessionId> for String {
    fn from(id: SessionId) -> Self {
        id.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.started() {
            Some(started) => write!(f, "{}", started.format("%Y-%m-%d %H:%M")),
            None => f.write_str(&self.0),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Summary {
    pub id: SessionId,
    pub title: String,
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}  {}", self.id, self.title)
    }
}

/// Who started the thread, independently of who sends later messages.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadOrigin {
    User,
    Agent,
    #[default]
    Unknown,
}

impl ThreadOrigin {
    pub fn label(self) -> &'static str {
        match self {
            Self::User => "User-started",
            Self::Agent => "Agent-started",
            Self::Unknown => "Unknown starter",
        }
    }

    fn is_unknown(&self) -> bool {
        *self == Self::Unknown
    }
}

/// What a listing shows of a conversation beside its messages.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mark {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    /// Manually restoring an archived conversation starts a new inactivity window.
    #[serde(skip_serializing_if = "Option::is_none")]
    retention_reset_ms: Option<u64>,
    /// An answer ended that no client has shown yet.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unseen: bool,
    #[serde(skip_serializing_if = "ThreadOrigin::is_unknown")]
    pub origin: ThreadOrigin,
}

/// A conversation as a compaction of it builds on: its messages, and how
/// many of the first are a summary already, with that summary.
pub struct Basis {
    pub messages: Vec<Arc<Message>>,
    pub from: usize,
    pub state: SummaryState,
    pub last_message_at: Option<u64>,
}

/// Saved conversations: the agent appends to a session's log after every
/// run; hey itself copies, removes, marks and compacts them.
#[derive(Clone)]
pub struct Sessions {
    store: Mirror,
    dir: PathBuf,
    /// Held while the marks file is read and rewritten.
    marking: Arc<Mutex<()>>,
}

impl Sessions {
    /// Opens the store in `dir`, which also keeps each conversation's
    /// Markdown in `markdown`, when that is given.
    pub fn open(dir: PathBuf, markdown: Option<PathBuf>) -> Result<Self> {
        let store = DirStore::open(&dir)
            .with_context(|| format!("cannot open sessions in {}", dir.display()))?;
        let store = Mirror::new(store, markdown);
        Ok(Self {
            store,
            dir,
            marking: Arc::default(),
        })
    }

    pub fn store(&self) -> Mirror {
        self.store.clone()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The Markdown file of `id`, when files are kept and it is written.
    pub fn markdown(&self, id: &SessionId) -> Option<PathBuf> {
        self.store.path(id).filter(|path| path.exists())
    }

    pub fn messages(&self, id: &SessionId) -> Result<Vec<Message>> {
        Ok(owned_messages(&self.conversation(id)?))
    }

    /// The saved messages and the timestamp of the last one spoken.
    pub fn timed_messages(&self, id: &SessionId) -> Result<(Vec<Message>, Option<u64>)> {
        let conversation = self.conversation(id)?;
        let last_message_at = self.last_message_at(id, &conversation);
        Ok((owned_messages(&conversation), last_message_at))
    }

    fn last_message_at(&self, id: &SessionId, conversation: &Conversation) -> Option<u64> {
        use crate::transcript::is_exchange;

        if let Some(entry) = conversation
            .entries()
            .rfind(|entry| is_exchange(entry.message))
        {
            return Some(entry.made);
        }
        // If only summaries remain, look up what they replaced. Start from
        // summaries still in the thread, not from ones dropped by a rewind.
        let mut summaries: Vec<_> = conversation
            .entries()
            .filter_map(|entry| is_summary(entry.message).then_some(entry.id))
            .collect();
        if summaries.is_empty() {
            return None;
        }
        let mut replaced = rig_memory::summarized_in_log(&self.store, id.as_str())
            .ok()?
            .replaced;
        let mut latest = None;
        while let Some(summary) = summaries.pop() {
            for entry in replaced.remove(&summary).into_iter().flatten() {
                if is_exchange(&entry.message) {
                    latest = latest.max(entry.made);
                } else if let Some(id) = entry.id.filter(|_| is_summary(&entry.message)) {
                    summaries.push(id);
                }
            }
        }
        latest
    }

    /// Every message the conversation `id` ever held, in the order they were
    /// said: those a compaction replaced too, each summary where it was
    /// written. [`Self::messages`] gives only what the model reads now.
    pub fn full_messages(&self, id: &SessionId) -> Result<Vec<Message>> {
        use rig_core::conversation::{Change, Entry};
        use rig_memory::LogRecord;

        let records = rig_memory::history(&self.store, id.as_str())
            .with_context(|| format!("cannot read the log of session {id}"))?;
        let mut seen = std::collections::HashSet::new();
        let mut messages = Vec::new();
        let mut take = |entries: &[Entry]| {
            for entry in entries {
                if entry.id.is_none_or(|id| seen.insert(id)) {
                    messages.push(Message::clone(&entry.message));
                }
            }
        };
        for (_, record) in &records {
            let LogRecord::Change(recorded) = record else {
                continue;
            };
            match &recorded.change {
                Change::Push { entries } => take(entries),
                Change::Splice { with, .. } => take(with),
                Change::Reset { state } => {
                    let held: Vec<Entry> = state
                        .entries()
                        .map(|entry| Entry {
                            message: Arc::new(entry.message.clone()),
                            author: entry.author.cloned(),
                            id: Some(entry.id),
                            made: Some(entry.made),
                        })
                        .collect();
                    take(&held)
                }
                Change::Halt { .. } | Change::Aside { .. } => {}
            }
        }
        Ok(messages)
    }

    /// Adds `messages` to the conversation `id`, provided it still holds the
    /// `held` messages it held when they were said; else nothing, returning
    /// false.
    pub fn append(&self, id: &SessionId, held: usize, messages: Vec<Message>) -> Result<bool> {
        let mut conversation = self.conversation(id)?;
        if conversation.messages().len() != held {
            return Ok(false);
        }
        conversation.extend(messages);
        self.save(id, &mut conversation)?;
        Ok(true)
    }

    /// The conversation `id` as a compaction of it builds on.
    pub fn basis(&self, id: &SessionId) -> Result<Basis> {
        let conversation = self.conversation(id)?;
        Ok(Basis {
            messages: conversation.messages().to_vec(),
            from: rig_memory::summarized_prefix(&conversation),
            state: rig_memory::summary_state(&conversation),
            last_message_at: self.last_message_at(id, &conversation),
        })
    }

    /// Puts the summary of `state` in place of the messages of `id` before
    /// its `at`th, provided that is still `kept`; else nothing, returning
    /// false. What it replaces stays in the log.
    pub fn summarize(
        &self,
        id: &SessionId,
        at: usize,
        kept: &Message,
        state: &SummaryState,
    ) -> Result<bool> {
        let mut conversation = self.conversation(id)?;
        if conversation.messages().get(at).map(|message| &**message) != Some(kept) {
            return Ok(false);
        }
        let keep_from = conversation.id(at);
        if rig_memory::apply_summary(&mut conversation, keep_from, state).is_none() {
            return Ok(false);
        }
        self.save(id, &mut conversation)?;
        Ok(true)
    }

    /// Takes the conversation `id` back to its first `keep` messages; what
    /// followed stays in its log, as a compaction's originals do.
    pub fn rewind(&self, id: &SessionId, keep: usize) -> Result<()> {
        let mut conversation = self.conversation(id)?;
        let held = conversation.messages().len();
        anyhow::ensure!(keep <= held, "the conversation holds only {held} messages");
        if keep == held {
            return Ok(());
        }
        conversation.splice(keep.., [], Author::user());
        self.save(id, &mut conversation)
    }

    fn conversation(&self, id: &SessionId) -> Result<Conversation> {
        rig_memory::load(&self.store, id.as_str())
            .with_context(|| format!("cannot read session {id}"))
    }

    fn save(&self, id: &SessionId, conversation: &mut Conversation) -> Result<()> {
        rig_memory::save(&self.store, id.as_str(), conversation)
            .with_context(|| format!("cannot save session {id}"))
    }

    /// When a conversation was last written, without loading its messages or blobs.
    pub fn modified_at(&self, id: &SessionId) -> Option<std::time::SystemTime> {
        self.log_path(id)
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
    }

    fn log_path(&self, id: &SessionId) -> PathBuf {
        self.dir.join("logs").join(format!("{}.jsonl", id.as_str()))
    }

    /// Every session with at least one message, newest first.
    pub fn list(&self) -> Result<Vec<Summary>> {
        let mut ids: Vec<SessionId> = self
            .store
            .logs()
            .with_context(|| format!("cannot list sessions in {}", self.dir.display()))?
            .into_iter()
            .filter_map(|log| log.parse().ok())
            .collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        // A names file that cannot be read must not hide the threads.
        let mut names = self.names().unwrap_or_else(|error| {
            tracing::warn!(error = format!("{error:#}"), "thread names not read");
            BTreeMap::new()
        });
        Ok(ids
            .into_iter()
            .filter_map(|id| {
                let title = match names.remove(&id) {
                    Some(name) => name,
                    None => self.title(&id)?,
                };
                Some(Summary { id, title })
            })
            .collect())
    }

    /// The names a model gave conversations; one without has no name yet.
    pub fn names(&self) -> Result<BTreeMap<SessionId, String>> {
        let path = self.dir.join(NAMES);
        match fs::read(&path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                tracing::warn!(file = %path.display(), %error, "unreadable names file ignored");
                BTreeMap::new()
            })),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    fn forget_name(&self, id: &SessionId) -> Result<()> {
        let _marking = self.marking.lock().unwrap_or_else(PoisonError::into_inner);
        let mut names = self.names()?;
        if names.remove(id).is_none() {
            return Ok(());
        }
        let path = self.dir.join(NAMES);
        crate::fsio::write_atomic(&path, serde_json::to_vec_pretty(&names)?)
            .with_context(|| format!("cannot write {}", path.display()))
    }

    /// Gives `id` the name `name`.
    pub fn set_name(&self, id: &SessionId, name: &str) -> Result<()> {
        let _marking = self.marking.lock().unwrap_or_else(PoisonError::into_inner);
        let mut names = self.names()?;
        if names.get(id).is_some_and(|old| old == name) {
            return Ok(());
        }
        names.insert(id.clone(), name.to_owned());
        let path = self.dir.join(NAMES);
        crate::fsio::write_atomic(&path, serde_json::to_vec_pretty(&names)?)
            .with_context(|| format!("cannot write {}", path.display()))
    }

    /// The start of the first thing the user typed in `id`, which a
    /// compaction may have replaced with a summary; its log keeps it.
    fn title(&self, id: &SessionId) -> Option<String> {
        let messages = self.messages(id).ok()?;
        let compacted = messages.first().is_some_and(is_summary);
        let first = compacted
            .then(|| rig_memory::summarized_in_log(&self.store, id.as_str()).ok())
            .flatten()
            .and_then(|summarized| {
                let replaced = summarized.replaced.into_values().flatten();
                replaced
                    .min_by_key(|entry| entry.made)
                    .map(|entry| entry.message)
            });
        first
            .and_then(|message| title(std::slice::from_ref(&*message)))
            .or_else(|| title(&messages))
    }

    /// The saved session `id`, if there is one.
    pub fn find(&self, id: &str) -> Option<SessionId> {
        let id: SessionId = id.parse().ok()?;
        let logs = self.store.logs().ok()?;
        logs.iter().any(|log| log == id.as_str()).then_some(id)
    }

    /// Starts a new conversation as a copy of what `id` saved, with a
    /// lineage of its own so the two go on apart: all of it, or only its
    /// first `keep` messages.
    pub fn fork(
        &self,
        id: &SessionId,
        keep: Option<usize>,
        origin: ThreadOrigin,
    ) -> Result<SessionId> {
        let mut messages = self.messages(id)?;
        if let Some(keep) = keep {
            anyhow::ensure!(
                keep <= messages.len(),
                "the conversation holds only {} messages",
                messages.len()
            );
            messages.truncate(keep);
        }
        anyhow::ensure!(
            !messages.is_empty(),
            "nothing is saved in this conversation yet"
        );
        let copy = SessionId::new();
        let mut conversation = Conversation::from_messages(messages);
        rig_memory::save(&self.store, copy.as_str(), &mut conversation)
            .with_context(|| format!("cannot save the copy of {id}"))?;
        self.record_origin(&copy, origin)?;
        if let Some(name) = self.names()?.get(id) {
            self.set_name(&copy, name)?;
        }
        Ok(copy)
    }

    /// Removes the conversation `id` and its mark; false when nothing was
    /// saved. Images it saved stay among the store's blobs, which other
    /// conversations may share.
    pub fn delete(&self, id: &SessionId) -> Result<bool> {
        // The store keeps a log as `logs/<name>.jsonl` and has no call to
        // remove one.
        let log = self.log_path(id);
        let removed = match fs::remove_file(&log) {
            Ok(()) => true,
            Err(error) if error.kind() == ErrorKind::NotFound => false,
            Err(error) => {
                return Err(error).with_context(|| format!("cannot remove {}", log.display()));
            }
        };
        if let Err(error) = self.store.forget(id) {
            tracing::warn!(thread = id.as_str(), %error, "cannot remove a thread's Markdown");
        }
        self.mark(id, |mark| *mark = Mark::default())?;
        self.forget_name(id)?;
        Ok(removed)
    }

    /// Every conversation's mark; one without is plain.
    pub fn marks(&self) -> Result<BTreeMap<SessionId, Mark>> {
        let path = self.dir.join(MARKS);
        match fs::read(&path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                let aside = crate::fsio::set_aside(&path);
                tracing::warn!(file = %path.display(), %error, ?aside, "unreadable marks file set aside");
                BTreeMap::new()
            })),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    /// Records a new thread's starter without changing a known starter.
    pub fn record_origin(&self, id: &SessionId, origin: ThreadOrigin) -> Result<()> {
        self.mark(id, |mark| {
            if mark.origin == ThreadOrigin::Unknown {
                mark.origin = origin;
            }
        })
    }

    /// Changes the mark of `id`. The file is read just before it is
    /// rewritten, so another hey keeping the same store loses little.
    pub fn mark(&self, id: &SessionId, change: impl FnOnce(&mut Mark)) -> Result<()> {
        let _marking = self.marking.lock().unwrap_or_else(PoisonError::into_inner);
        let mut marks = self.marks()?;
        let mark = marks.entry(id.clone()).or_default();
        let before = mark.clone();
        change(mark);
        if *mark == before {
            return Ok(());
        }
        if *mark == Mark::default() {
            marks.remove(id);
        }
        self.write_marks(&marks)
    }

    fn write_marks(&self, marks: &BTreeMap<SessionId, Mark>) -> Result<()> {
        let path = self.dir.join(MARKS);
        crate::fsio::write_atomic(&path, serde_json::to_vec_pretty(marks)?)
            .with_context(|| format!("cannot write {}", path.display()))
    }
}

fn owned_messages(conversation: &Conversation) -> Vec<Message> {
    conversation
        .messages()
        .iter()
        .map(|message| Message::clone(message))
        .collect()
}

/// The start of the first thing the user typed.
fn title(messages: &[Message]) -> Option<String> {
    messages.iter().find_map(|message| match message {
        Message::User { content } => content.iter().find_map(|content| match content {
            UserContent::Text(text)
                if !mention::is_context(&text.text)
                    && compaction::summary_in(&text.text).is_none() =>
            {
                Some(rig_memory::title_of(&text.text))
            }
            _ => None,
        }),
        _ => None,
    })
}

fn is_summary(message: &Message) -> bool {
    let Message::User { content } = message else {
        return false;
    };
    content.iter().any(|content| match content {
        UserContent::Text(text) => compaction::summary_in(&text.text).is_some(),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript;

    #[test]
    fn ids_from_clients_cannot_name_other_files() {
        assert!(SessionId::new().as_str().parse::<SessionId>().is_ok());
        for id in ["", "..", "../x", "a/b", "a\\b", "a b", &"x".repeat(65)] {
            assert!(id.parse::<SessionId>().is_err(), "{id:?}");
        }
        assert!(serde_json::from_str::<SessionId>("\"../x\"").is_err());
    }

    #[test]
    fn a_corrupt_marks_file_is_set_aside() {
        let dir = std::env::temp_dir().join(format!("hey-marks-bad-{}", std::process::id()));
        let sessions = Sessions::open(dir.clone(), None).unwrap();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(MARKS), "{ not json").unwrap();
        assert!(sessions.marks().unwrap().is_empty());
        assert!(!dir.join(MARKS).exists());
        assert!(dir.join(format!("{MARKS}.bad")).exists());
        let id: SessionId = "a".parse().unwrap();
        sessions.mark(&id, |mark| mark.unseen = true).unwrap();
        assert!(sessions.marks().unwrap()[&id].unseen);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn conversation_metadata_survives_reopen_and_archive_changes() {
        let dir = std::env::temp_dir().join(format!("hey-thread-metadata-{}", std::process::id()));
        let id = SessionId::new();
        let sessions = Sessions::open(dir.clone(), None).unwrap();
        sessions
            .mark(&id, |mark| {
                mark.title = Some("Manual title".into());
                mark.project = Some("example".into());
                mark.pinned = true;
            })
            .unwrap();
        let sessions = Sessions::open(dir.clone(), None).unwrap();
        sessions.mark(&id, |mark| mark.archived = true).unwrap();
        let marks = sessions.marks().unwrap();
        let mark = &marks[&id];
        assert_eq!(mark.title.as_deref(), Some("Manual title"));
        assert_eq!(mark.project.as_deref(), Some("example"));
        assert!(mark.pinned && mark.archived);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_thread_keeps_its_starter_across_reopen_and_status_changes() {
        let dir = std::env::temp_dir().join(format!("hey-origin-test-{}", std::process::id()));
        let id: SessionId = "new".parse().unwrap();
        let legacy: SessionId = "old".parse().unwrap();
        let sessions = Sessions::open(dir.clone(), None).unwrap();
        crate::fsio::write_atomic(&dir.join(MARKS), r#"{"old":{"archived":true}}"#).unwrap();
        sessions.record_origin(&id, ThreadOrigin::Agent).unwrap();

        let sessions = Sessions::open(dir.clone(), None).unwrap();
        sessions.record_origin(&id, ThreadOrigin::User).unwrap();
        sessions.mark(&id, |mark| mark.unseen = true).unwrap();
        sessions.mark(&id, |mark| mark.unseen = false).unwrap();
        let marks = sessions.marks().unwrap();
        assert_eq!(marks[&id].origin, ThreadOrigin::Agent);
        assert_eq!(marks[&legacy].origin, ThreadOrigin::Unknown);
        assert!(marks[&legacy].archived);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn forks_go_on_apart_and_deletes_take_the_mark() {
        let dir = std::env::temp_dir().join(format!("hey-sessions-test-{}", std::process::id()));
        let sessions = Sessions::open(dir.clone(), None).unwrap();
        let original: SessionId = "20260101-000000000".parse().unwrap();
        let mut conversation = Conversation::from_messages([Message::user("first question")]);
        rig_memory::save(&sessions.store, original.as_str(), &mut conversation).unwrap();

        sessions
            .record_origin(&original, ThreadOrigin::User)
            .unwrap();
        let copy = sessions.fork(&original, None, ThreadOrigin::Agent).unwrap();
        let marks = sessions.marks().unwrap();
        assert_eq!(marks[&original].origin, ThreadOrigin::User);
        assert_eq!(marks[&copy].origin, ThreadOrigin::Agent);
        let mut copied = rig_memory::load(&sessions.store, copy.as_str()).unwrap();
        copied.push(Message::user("only in the copy"));
        rig_memory::save(&sessions.store, copy.as_str(), &mut copied).unwrap();
        assert_eq!(sessions.messages(&original).unwrap().len(), 1);
        assert_eq!(sessions.messages(&copy).unwrap().len(), 2);

        sessions
            .mark(&original, |mark| mark.archived = true)
            .unwrap();
        assert!(sessions.marks().unwrap()[&original].archived);
        assert!(sessions.delete(&original).unwrap());
        assert!(!sessions.marks().unwrap().contains_key(&original));
        assert!(sessions.messages(&original).unwrap().is_empty());
        assert!(!sessions.delete(&original).unwrap(), "already gone");
        assert_eq!(sessions.list().unwrap().len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn forks_and_rewinds_keep_the_first_messages() {
        let dir = std::env::temp_dir().join(format!("hey-rewind-test-{}", std::process::id()));
        let sessions = Sessions::open(dir.clone(), None).unwrap();
        let id: SessionId = "20260101-000000000".parse().unwrap();
        let mut conversation = Conversation::from_messages([
            Message::user("one"),
            Message::assistant("two"),
            Message::user("three"),
            Message::assistant("four"),
        ]);
        rig_memory::save(&sessions.store, id.as_str(), &mut conversation).unwrap();

        let copy = sessions.fork(&id, Some(2), ThreadOrigin::User).unwrap();
        assert_eq!(sessions.messages(&copy).unwrap().len(), 2);
        assert!(sessions.fork(&id, Some(9), ThreadOrigin::User).is_err());
        assert!(
            sessions.fork(&id, Some(0), ThreadOrigin::User).is_err(),
            "nothing to copy"
        );
        assert_eq!(sessions.marks().unwrap()[&copy].origin, ThreadOrigin::User);

        sessions.rewind(&id, 2).unwrap();
        assert_eq!(sessions.messages(&id).unwrap().len(), 2);
        assert_eq!(
            sessions.full_messages(&id).unwrap().len(),
            4,
            "what was cut stays in the log"
        );
        sessions.rewind(&id, 0).unwrap();
        assert!(sessions.messages(&id).unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_last_message_time_ignores_internal_entries_and_compaction() {
        let dir = std::env::temp_dir().join(format!("hey-timestamp-test-{}", std::process::id()));
        let sessions = Sessions::open(dir.clone(), None).unwrap();
        let id = "timed".parse().unwrap();
        let mut conversation = sessions.conversation(&id).unwrap();
        conversation.dated(1000, |log| log.push(Message::user("question")));
        conversation.dated(2000, |log| log.push(Message::assistant("answer")));
        conversation.dated(3000, |log| log.push(Message::system("internal")));
        sessions.save(&id, &mut conversation).unwrap();
        assert_eq!(sessions.timed_messages(&id).unwrap().1, Some(2000));
        assert_eq!(sessions.basis(&id).unwrap().last_message_at, Some(2000));
        let summary = SummaryState {
            summary: "We answered the question.".into(),
            ..SummaryState::default()
        };
        for _ in 0..2 {
            rig_memory::apply_summary(&mut conversation, None, &summary).unwrap();
            sessions.save(&id, &mut conversation).unwrap();
            assert_eq!(sessions.timed_messages(&id).unwrap().1, Some(2000));
        }
        sessions.rewind(&id, 0).unwrap();
        assert_eq!(sessions.timed_messages(&id).unwrap().1, None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_summary_replaces_older_messages_but_not_the_title() {
        let dir = std::env::temp_dir().join(format!("hey-compaction-test-{}", std::process::id()));
        let sessions = Sessions::open(dir.clone(), None).unwrap();
        let id: SessionId = "20260101-000000000".parse().unwrap();
        let said = [
            "first question",
            "first answer",
            "second question",
            "second answer",
        ];
        let messages = said.iter().enumerate().map(|(at, text)| match at % 2 {
            0 => Message::user(*text),
            _ => Message::assistant(*text),
        });
        let mut conversation = Conversation::from_messages(messages);
        rig_memory::save(&sessions.store, id.as_str(), &mut conversation).unwrap();
        let state = SummaryState {
            summary: "Asked twice.".into(),
            ..SummaryState::default()
        };

        let stale = Message::user("not what is there");
        assert!(
            !sessions.summarize(&id, 2, &stale, &state).unwrap(),
            "a changed thread is left alone"
        );
        assert!(
            sessions
                .summarize(&id, 2, &Message::user("second question"), &state)
                .unwrap()
        );

        let basis = sessions.basis(&id).unwrap();
        assert_eq!(basis.messages.len(), 3);
        assert_eq!(
            (basis.from, basis.state.summary.as_str()),
            (1, "Asked twice.")
        );
        assert_eq!(sessions.list().unwrap()[0].title, "first question");

        // What the model reads is the summary and what follows it; the whole
        // conversation is every message it ever held, the summary where it was
        // written, each once.
        let model_reads = transcript::thread(&sessions.messages(&id).unwrap());
        assert!(!model_reads.contains("first answer"), "{model_reads}");
        let all = sessions.full_messages(&id).unwrap();
        let whole = transcript::thread(&all);
        for text in said {
            assert!(whole.contains(text), "{text} missing from {whole}");
        }
        assert!(whole.contains("Asked twice."), "{whole}");
        assert_eq!(all.len(), 5, "four messages and a summary");
        fs::remove_dir_all(dir).unwrap();
    }
}
