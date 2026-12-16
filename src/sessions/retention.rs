use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::*;

const DAY: Duration = Duration::from_secs(86_400);
const ARCHIVE_AFTER: Duration = Duration::from_secs(7 * DAY.as_secs());
const TRASH_AFTER: Duration = Duration::from_secs(30 * DAY.as_secs());

#[derive(Default)]
pub struct RetentionCounts {
    pub archived: usize,
    pub trashed: Vec<SessionId>,
}

impl Mark {
    pub fn set_archived(&mut self, archived: bool) {
        if self.archived && !archived {
            self.retention_reset_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .and_then(|time| time.as_millis().try_into().ok());
        }
        self.archived = archived;
    }
}

impl Sessions {
    /// Archive by last log write; move older logs out of the store without
    /// removing their metadata, Markdown, or shared blobs. The host holds
    /// its thread lock and supplies which sessions may not be touched.
    pub fn retain_recent(
        &self,
        now: SystemTime,
        protected: impl Fn(&SessionId) -> bool,
    ) -> Result<RetentionCounts> {
        let _marking = self.marking.lock().unwrap_or_else(PoisonError::into_inner);
        let mut marks = self.marks()?;
        let mut counts = RetentionCounts::default();
        for id in self
            .store
            .logs()?
            .into_iter()
            .filter_map(|log| log.parse().ok())
        {
            if protected(&id) || marks.get(&id).is_some_and(|mark| mark.pinned) {
                continue;
            }
            let Some(modified) = self.modified_at(&id) else {
                continue;
            };
            let reset = marks
                .get(&id)
                .and_then(|mark| mark.retention_reset_ms)
                .and_then(|ms| UNIX_EPOCH.checked_add(Duration::from_millis(ms)));
            let last = reset.map_or(modified, |reset| modified.max(reset));
            let Ok(age) = now.duration_since(last) else {
                continue;
            };
            if age > TRASH_AFTER {
                match self.trash_log(&id) {
                    Ok(()) => counts.trashed.push(id),
                    Err(error) => {
                        tracing::warn!(thread = id.as_str(), %error, "retention could not move log to trash")
                    }
                }
            } else if age > ARCHIVE_AFTER {
                let mark = marks.entry(id).or_default();
                if !mark.archived {
                    mark.archived = true;
                    counts.archived += 1;
                }
            }
        }
        if counts.archived != 0 {
            self.write_marks(&marks)?;
        }
        Ok(counts)
    }

    fn trash_path(&self, id: &SessionId) -> PathBuf {
        self.dir
            .join("trash")
            .join(format!("{}.jsonl", id.as_str()))
    }

    pub fn is_trashed(&self, id: &SessionId) -> Result<bool> {
        Ok(self.trash_path(id).try_exists()?)
    }

    fn trash_log(&self, id: &SessionId) -> Result<()> {
        let from = self.log_path(id);
        let to = self.trash_path(id);
        fs::create_dir_all(self.dir.join("trash"))?;
        anyhow::ensure!(!to.try_exists()?, "a recoverable copy is already in trash");
        fs::rename(from, &to).with_context(|| format!("cannot move log to {}", to.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retention_archives_then_trashes_by_last_write_without_destroying_logs() {
        let path =
            std::env::temp_dir().join(format!("hey-retention-{:x}", getrandom::u64().unwrap()));
        let store = Sessions::open(path.clone(), None).unwrap();
        let now = SystemTime::now();
        let log = |id: &str, days: u32| -> SessionId {
            let id: SessionId = id.parse().unwrap();
            let path = store.log_path(&id);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let file = fs::File::create(path).unwrap();
            file.set_modified(now - DAY * days).unwrap();
            id
        };
        let week = log("week", 8);
        let month = log("month", 31);
        let recent = log("recent", 2);
        let protected = log("protected", 90);
        let pinned = log("pinned", 90);
        let restored = log("restored", 90);
        store.mark(&pinned, |mark| mark.pinned = true).unwrap();
        store
            .mark(&restored, |mark| {
                mark.archived = true;
                mark.set_archived(false);
            })
            .unwrap();

        let counts = store
            .retain_recent(now + Duration::from_secs(1), |id| id == &protected)
            .unwrap();
        assert_eq!((counts.archived, counts.trashed.len()), (1, 1));
        let marks = store.marks().unwrap();
        assert!(marks[&week].archived);
        assert!(!marks[&restored].archived);
        assert!(!store.log_path(&month).exists());
        assert!(path.join("trash/month.jsonl").exists());
        for id in [week, recent, protected.clone(), pinned, restored] {
            assert!(store.log_path(&id).exists());
        }
        let next = store
            .retain_recent(now + Duration::from_secs(1), |id| id == &protected)
            .unwrap();
        assert_eq!((next.archived, next.trashed.len()), (0, 0));
        fs::remove_dir_all(path).unwrap();
    }
}
