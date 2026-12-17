//! A conversation's task receipts. Persist before launching work and before
//! reporting completion; a host restart never replays a pending task.

use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::lock;
use crate::protocol::AgentId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Running,
    Completed,
    Failed,
    Interrupted,
}

/// The identity and outcome of one task, not of the agent's whole conversation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub task_id: String,
    pub agent: AgentId,
    pub label: String,
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Report {
    pub fn new(agent: AgentId, label: String) -> anyhow::Result<Self> {
        let id = getrandom::u64().map_err(|error| anyhow::anyhow!("make a task ID: {error}"))?;
        Ok(Self {
            task_id: format!("task-{id:016x}"),
            agent,
            label,
            status: Status::Running,
            output: None,
            error: None,
        })
    }

    pub fn finish(&mut self, result: Result<String, String>) {
        match result {
            Ok(output) => {
                self.status = Status::Completed;
                self.output = Some(output);
                self.error = None;
            }
            Err(error) => {
                self.status = Status::Failed;
                self.output = None;
                self.error = Some(error);
            }
        }
    }

    pub fn interrupt(&mut self, reason: &str) {
        self.status = Status::Interrupted;
        self.output = None;
        self.error = Some(reason.into());
    }
}

pub(super) struct Tasks {
    path: PathBuf,
    // Do not overwrite a ledger we could not read.
    reports: Mutex<Result<Vec<Report>, String>>,
    changed: watch::Sender<()>,
}

impl Tasks {
    pub fn open(path: PathBuf) -> Self {
        let reports = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<Vec<Report>>(&bytes)
                .map(|mut reports| {
                    for report in &mut reports {
                        if report.status == Status::Running {
                            report.interrupt("the host restarted before saving this task's result");
                        }
                    }
                    reports
                })
                .map_err(|error| error.to_string()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error.to_string()),
        };
        Self {
            path,
            reports: Mutex::new(reports),
            changed: watch::Sender::new(()),
        }
    }

    /// Register the batch before anything can run. Also reserves agents against
    /// concurrent follow-ups, even before the first worker has started polling.
    pub fn register(&self, batch: &[Report], follow_ups: &[AgentId]) -> anyhow::Result<()> {
        let mut state = lock(&self.reports);
        let reports = state
            .as_mut()
            .map_err(|error| anyhow::anyhow!("cannot read subagent tasks: {error}"))?;
        for (index, task) in batch.iter().enumerate() {
            let earlier = reports.iter().chain(&batch[..index]);
            let follow_up = follow_ups.contains(&task.agent);
            anyhow::ensure!(
                !earlier.clone().any(|entry| entry.task_id == task.task_id),
                "task ID collision; retry the call"
            );
            anyhow::ensure!(
                !earlier
                    .filter(|entry| entry.agent == task.agent)
                    .any(|entry| !follow_up || entry.status == Status::Running),
                "agent {} is already working or its ID is already in use",
                task.agent,
            );
        }
        let working = reports
            .iter()
            .filter(|task| task.status == Status::Running)
            .count();
        anyhow::ensure!(
            working + batch.len() <= 32,
            "at most 32 subagent tasks can be in flight; join some first"
        );
        let before = reports.len();
        reports.extend_from_slice(batch);
        if let Err(error) = self.save(reports) {
            reports.truncate(before);
            return Err(error);
        }
        Ok(())
    }

    /// Notify waiters only once the final result is saved. If saving fails,
    /// report the storage failure, not a result that isn't actually durable.
    pub fn finish(&self, report: Report, ended: impl FnOnce(&Report)) {
        let mut state = lock(&self.reports);
        let reports = state.as_mut().expect("only registered tasks can finish");
        let index = reports
            .iter()
            .position(|entry| entry.task_id == report.task_id)
            .expect("task was registered before launch");
        reports[index] = report;
        if let Err(error) = self.save(reports) {
            let report = &mut reports[index];
            tracing::warn!(task = report.task_id, %error, "cannot save subagent result");
            report.finish(Err(format!("cannot save subagent result: {error}")));
        }
        ended(&reports[index]);
        self.changed.send_replace(());
    }

    fn save(&self, reports: &[Report]) -> anyhow::Result<()> {
        crate::fsio::write_atomic(&self.path, serde_json::to_vec(reports)?)?;
        Ok(())
    }

    /// With no IDs, give only recent receipts, so lost IDs can be recovered
    /// without dumping all the reports into the model's context.
    pub fn recent(&self, offset: usize, limit: usize) -> anyhow::Result<Vec<Report>> {
        let state = lock(&self.reports);
        let reports = state
            .as_ref()
            .map_err(|error| anyhow::anyhow!("cannot read subagent tasks: {error}"))?;
        Ok(reports
            .iter()
            .rev()
            .skip(offset)
            .take(limit)
            .map(|entry| Report {
                task_id: entry.task_id.clone(),
                agent: entry.agent.clone(),
                label: entry.label.clone(),
                status: entry.status,
                output: None,
                error: None,
            })
            .collect())
    }

    fn read(&self, ids: &[String]) -> anyhow::Result<Vec<Report>> {
        let state = lock(&self.reports);
        let reports = state
            .as_ref()
            .map_err(|error| anyhow::anyhow!("cannot read subagent tasks: {error}"))?;
        ids.iter()
            .map(|id| {
                reports
                    .iter()
                    .find(|entry| &entry.task_id == id)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("no subagent task `{id}` in this conversation"))
            })
            .collect()
    }

    pub async fn join(&self, ids: &[String], wait: bool) -> anyhow::Result<Vec<Report>> {
        let mut changed = self.changed.subscribe();
        loop {
            let reports = self.read(ids)?;
            if !wait
                || reports
                    .iter()
                    .all(|report| report.status != Status::Running)
            {
                return Ok(reports);
            }
            // Subscribed before checking state, so completion cannot get lost
            // between the check and await. A new waiter can read the same result.
            changed.changed().await.expect("the ledger owns the sender");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_restart_recovers_failures_and_never_replays_pending_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("thread-a.json");
        let b = dir.path().join("thread-b.json");
        let tasks = Tasks::open(a.clone());
        let mut failed = Report::new(AgentId::new(), "failed".into()).unwrap();
        let pending = Report::new(AgentId::new(), "pending".into()).unwrap();
        tasks
            .register(&[failed.clone(), pending.clone()], &[])
            .unwrap();
        failed.finish(Err("model failed".into()));
        let ids = [failed.task_id.clone(), pending.task_id.clone()];
        tasks.finish(failed, |_| {});
        drop(tasks);

        let tasks = Tasks::open(a);
        let reports = tasks.join(&ids, true).await.unwrap();
        assert_eq!(reports[0].status, Status::Failed);
        assert_eq!(reports[0].error.as_deref(), Some("model failed"));
        assert_eq!(reports[1].status, Status::Interrupted);
        assert!(
            reports[1]
                .error
                .as_deref()
                .unwrap()
                .contains("host restarted")
        );
        let recent = tasks.recent(0, 2).unwrap();
        assert_eq!(recent[0].task_id, pending.task_id);
        assert_eq!(tasks.recent(1, 1).unwrap()[0].task_id, ids[0]);
        assert!(recent.iter().all(|report| report.error.is_none()));
        assert!(Tasks::open(b).join(&ids, true).await.is_err());
    }

    #[tokio::test]
    async fn follow_up_reservations_are_atomic_and_reports_do_not_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let tasks = Tasks::open(dir.path().join("thread.json"));
        let agent = AgentId::new();
        let mut first = Report::new(agent.clone(), "first".into()).unwrap();
        let mut next = Report::new(agent.clone(), "next".into()).unwrap();
        tasks.register(&[first.clone()], &[]).unwrap();
        assert!(
            tasks
                .register(&[next.clone()], std::slice::from_ref(&agent))
                .is_err()
        );
        assert_eq!(tasks.recent(0, 2).unwrap().len(), 1);
        first.finish(Ok("original".into()));
        tasks.finish(first.clone(), |_| {});
        tasks.register(&[next.clone()], &[agent]).unwrap();
        next.finish(Ok("follow-up".into()));
        tasks.finish(next.clone(), |_| {});
        let reports = tasks
            .join(&[first.task_id, next.task_id], true)
            .await
            .unwrap();
        assert_eq!(reports[0].output.as_deref(), Some("original"));
        assert_eq!(reports[1].output.as_deref(), Some("follow-up"));
    }

    #[tokio::test]
    async fn a_storage_error_is_not_acknowledged_as_a_saved_success() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("tasks");
        let file = parent.join("thread.json");
        let tasks = Tasks::open(file.clone());
        let mut report = Report::new(AgentId::new(), "worker".into()).unwrap();
        std::fs::write(&parent, "prevent directory creation").unwrap();
        assert!(tasks.register(&[report.clone()], &[]).is_err());
        assert!(tasks.recent(0, 1).unwrap().is_empty());
        std::fs::remove_file(&parent).unwrap();
        tasks.register(&[report.clone()], &[]).unwrap();
        let ids = [report.task_id.clone()];
        let temp = parent.join(format!("thread.json.{}.tmp", std::process::id()));
        std::fs::create_dir(&temp).unwrap();
        report.finish(Ok("unsaved".into()));
        tasks.finish(report, |_| {});
        let reports = tasks.join(&ids, true).await.unwrap();
        assert_eq!(reports[0].status, Status::Failed);
        assert!(reports[0].output.is_none());
        let reopened = Tasks::open(file);
        assert_eq!(
            reopened.join(&ids, true).await.unwrap()[0].status,
            Status::Interrupted
        );
    }
}
