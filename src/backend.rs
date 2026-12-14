/* -------------------------------------------------------------------------- */
/*                                 backend.rs                                 */
/* -------------------------------------------------------------------------- */

use std::sync::Arc;

use anyhow::Result;
use futures::StreamExt;
use futures::stream::BoxStream;

use crate::client::Client;
use crate::host::{self, Host};
use crate::protocol::{
    Activities, AgentId, AgentInfo, AgentSnapshot, ApprovalId, Call, CallId, Decision, Defaults,
    Event, FollowerId, ModelInfo, Models, Revision, RunRequest, Snapshot, ThreadInfo, Tools,
    Undone,
};
use crate::sessions::SessionId;
use crate::skills::Found;
use crate::steer::Steer;
use crate::subagents::Kinds;
use crate::workbench::{self, Workbench};

pub type Events = BoxStream<'static, Result<Event>>;

/// What the host's threads are doing, then each change, and a repeat at
/// least every `host::HEARTBEAT` while the host is reachable.
pub type ActivityStream = BoxStream<'static, Result<Activities>>;

/// A thread as saved, and the events of its run in progress.
pub struct Opened {
    pub snapshot: Snapshot,
    pub events: Option<Events>,
}

/// Where the agent runs and threads are kept: in this process, or on a
/// remote host, which this machine runs tool calls for.
#[derive(Clone)]
pub enum Backend {
    Local(Arc<Host>),
    Remote(Client, Arc<Workbench>),
}

impl Backend {
    /// The remote's name, for the status line.
    pub fn remote(&self) -> Option<&str> {
        match self {
            Backend::Local(_) => None,
            Backend::Remote(client, _) => Some(client.name()),
        }
    }

    pub async fn defaults(&self) -> Result<Defaults> {
        match self {
            Backend::Local(host) => Ok(host.defaults()),
            Backend::Remote(client, _) => client.defaults().await,
        }
    }

    pub async fn model(&self, reference: &str) -> Result<ModelInfo> {
        match self {
            Backend::Local(host) => host.model(reference),
            Backend::Remote(client, _) => client.model(reference).await,
        }
    }

    /// Models with tool support the host can use, and why a vendor's could
    /// not be listed.
    pub async fn models(&self) -> Result<Models> {
        match self {
            Backend::Local(host) => Ok(host.models().await),
            Backend::Remote(client, _) => client.models().await,
        }
    }

    /// Every thread with its status, newest first.
    pub async fn threads(&self) -> Result<Vec<ThreadInfo>> {
        match self {
            Backend::Local(host) => host.threads(),
            Backend::Remote(client, _) => client.threads().await,
        }
    }

    /// Tells the host the thread was shown up to its latest answer.
    pub async fn viewed(&self, id: &SessionId) -> Result<()> {
        match self {
            Backend::Local(host) => host.viewed(id),
            Backend::Remote(client, _) => client.viewed(id).await,
        }
    }

    pub async fn archive(&self, id: &SessionId, archived: bool) -> Result<()> {
        match self {
            Backend::Local(host) => host.archive(id, archived),
            Backend::Remote(client, _) => client.archive(id, archived).await,
        }
    }

    /// A new thread holding a copy of what `id` saved.
    pub async fn fork(&self, id: &SessionId) -> Result<SessionId> {
        match self {
            Backend::Local(host) => host.fork(id, None),
            Backend::Remote(client, _) => client.fork(id).await,
        }
    }

    /// A new thread holding a copy of the first `keep` messages `id` saved.
    pub async fn fork_at(&self, id: &SessionId, keep: usize) -> Result<SessionId> {
        match self {
            Backend::Local(host) => host.fork(id, Some(keep)),
            Backend::Remote(client, _) => client.fork_at(id, keep).await,
        }
    }

    /// Takes thread `id` back to its first `keep` messages, leaving files
    /// as they are.
    pub async fn rewind(&self, id: &SessionId, keep: usize) -> Result<()> {
        match self {
            Backend::Local(host) => Ok(host.rewind(id, keep)?),
            Backend::Remote(client, _) => client.rewind(id, keep).await,
        }
    }

    /// The file holding the thread as Markdown, redrawn as it goes; none on
    /// a remote host, whose files are not on this machine.
    pub fn markdown(&self, id: &SessionId) -> Option<std::path::PathBuf> {
        match self {
            Backend::Local(host) => host.markdown(id),
            Backend::Remote(..) => None,
        }
    }

    /// Removes the thread, unless it is answering.
    pub async fn delete(&self, id: &SessionId) -> Result<()> {
        match self {
            Backend::Local(host) => Ok(host.delete(id)?),
            Backend::Remote(client, _) => client.delete(id).await,
        }
    }

    /// What the host's threads are doing, then each change.
    pub async fn activity(&self) -> Result<ActivityStream> {
        match self {
            Backend::Local(host) => Ok(host.activity().map(Ok).boxed()),
            Backend::Remote(client, _) => client.activity().await,
        }
    }

    /// Every path of the host's shared repository.
    pub async fn shared(&self) -> Result<Vec<String>> {
        match self {
            Backend::Local(host) => Ok(host.shared()),
            Backend::Remote(client, _) => client.shared().await,
        }
    }

    /// The skills the host's agent has, and why any were not loaded.
    pub async fn skills(&self) -> Result<Found> {
        match self {
            Backend::Local(host) => Ok(host.skills()),
            Backend::Remote(client, _) => client.skills().await,
        }
    }

    /// The kinds of subagent the host's agent may start, and why any were
    /// not loaded.
    pub async fn agents(&self) -> Result<Kinds> {
        match self {
            Backend::Local(host) => Ok(host.agents()),
            Backend::Remote(client, _) => client.agents().await,
        }
    }

    /// The prompts the host's MCP servers offer.
    pub async fn prompts(&self) -> Result<Vec<crate::mcp::Prompt>> {
        match self {
            Backend::Local(host) => Ok(host.prompts()),
            Backend::Remote(client, _) => client.prompts().await,
        }
    }

    pub async fn open(&self, id: &SessionId) -> Result<Opened> {
        match self {
            Backend::Local(host) => {
                let host::Opened { snapshot, events } = host.open(id, None)?;
                Ok(Opened {
                    snapshot,
                    events: events.map(|events| events.map(|logged| Ok(logged.event)).boxed()),
                })
            }
            Backend::Remote(client, _) => client.open(id).await,
        }
    }

    /// The thread as [`Self::open`] gives it, to look at: its run's tool
    /// calls for this machine are never handed to this view.
    pub async fn view(&self, id: &SessionId) -> Result<Opened> {
        match self {
            Backend::Local(_) => self.open(id).await,
            Backend::Remote(client, _) => client.view(id).await,
        }
    }

    /// The subagents the thread started since the host did.
    pub async fn subagents(&self, id: &SessionId) -> Result<Vec<AgentInfo>> {
        match self {
            Backend::Local(host) => Ok(host.subagents(id)),
            Backend::Remote(client, _) => client.subagents(id).await,
        }
    }

    /// What a subagent of the thread said, and the task it works on; `None`
    /// when the host knows no such subagent.
    pub async fn subagent(&self, id: &SessionId, agent: &AgentId) -> Result<Option<AgentSnapshot>> {
        match self {
            Backend::Local(host) => Ok(host.subagent(id, agent)),
            Backend::Remote(client, _) => client.subagent(id, agent).await,
        }
    }

    pub async fn start(&self, id: &SessionId, request: RunRequest) -> Result<Events> {
        match self {
            Backend::Local(host) => {
                let events = host.start(id.clone(), request, None).await?;
                Ok(events.map(|logged| Ok(logged.event)).boxed())
            }
            Backend::Remote(client, workbench) => {
                // What this machine lends is what its MCP servers have
                // offered by now, which is not known when it connects.
                let lent = workbench.lent_settled().await;
                client
                    .start(id, request, Some(lent), workbench.skills().skills)
                    .await
            }
        }
    }

    /// Runs a tool call the host gave this machine, which this view of the
    /// run, `follower`, takes up unless another terminal here does first;
    /// `None` when the call is for another machine.
    pub fn lend(
        &self,
        thread: &SessionId,
        follower: FollowerId,
        id: CallId,
        call: Call,
    ) -> Option<impl Future<Output = ()> + Send + 'static> {
        match self {
            Backend::Remote(client, workbench) if call.machine == workbench.machine() => {
                let (client, workbench) = (client.clone(), workbench.clone());
                Some(workbench::take_up(
                    client,
                    workbench,
                    thread.clone(),
                    follower,
                    id,
                    call,
                ))
            }
            _ => None,
        }
    }

    /// False when the approval was no longer waiting.
    pub async fn answer(
        &self,
        id: &SessionId,
        approval: ApprovalId,
        decision: Decision,
    ) -> Result<bool> {
        match self {
            Backend::Local(host) => Ok(host.answer(id, approval, decision)),
            Backend::Remote(client, _) => client.answer(id, approval, decision).await,
        }
    }

    pub async fn edit_latest(
        &self,
        id: &SessionId,
        request: crate::protocol::EditLatest,
    ) -> Result<crate::protocol::LatestEdit> {
        match self {
            Backend::Local(host) => host.edit_latest(id, request).await,
            Backend::Remote(client, _) => client.edit_latest(id, request).await,
        }
    }

    /// False when the thread was not answering.
    pub async fn stop(&self, id: &SessionId) -> Result<bool> {
        match self {
            Backend::Local(host) => Ok(host.stop(id)),
            Backend::Remote(client, _) => client.stop(id).await,
        }
    }

    /// Updates the goal the current answer is judged against; false when
    /// the thread is not answering.
    pub async fn set_running_goal(&self, id: &SessionId, goal: Option<String>) -> Result<bool> {
        match self {
            Backend::Local(host) => Ok(host.set_running_goal(id, goal)),
            Backend::Remote(client, _) => client.set_running_goal(id, goal).await,
        }
    }

    /// Has the model answering in the thread handed `steer` as soon as it
    /// can; false when the thread is not answering, or its answer is ending.
    pub async fn steer(&self, id: &SessionId, steer: &Steer) -> Result<bool> {
        match self {
            Backend::Local(host) => Ok(host.steer(id, steer.clone()).await),
            Backend::Remote(client, _) => client.steer(id, steer).await,
        }
    }

    /// Takes back a message steering the thread's answer; false when the
    /// model was already handed it.
    pub async fn unsteer(&self, id: &SessionId, prompt: &str) -> Result<bool> {
        match self {
            Backend::Local(host) => Ok(host.unsteer(id, prompt)),
            Backend::Remote(client, _) => client.unsteer(id, prompt).await,
        }
    }

    /// Has the answer in progress in the thread compact before its next
    /// model call, or once it answered; false when the thread is not
    /// answering, or its answer is ending.
    pub async fn compact(&self, id: &SessionId, focus: &str) -> Result<bool> {
        match self {
            Backend::Local(host) => Ok(host.compact_running(id, focus)),
            Backend::Remote(client, _) => client.compact(id, focus).await,
        }
    }

    /// Puts back the files of the thread's latest answer that changed any,
    /// on the host; `None` when none is left to undo.
    pub async fn undo(&self, id: &SessionId) -> Result<Option<Undone>> {
        match self {
            Backend::Local(host) => Ok(host.undo(id)?),
            Backend::Remote(client, _) => client.undo(id).await,
        }
    }

    /// Puts the thread in plan mode or takes it out.
    pub async fn set_plan(&self, id: &SessionId, on: bool) -> Result<()> {
        match self {
            Backend::Local(host) => {
                host.set_plan(id, on);
                Ok(())
            }
            Backend::Remote(client, _) => client.set_plan(id, on).await,
        }
    }

    pub async fn tools(&self, id: &SessionId) -> Result<Tools> {
        match self {
            Backend::Local(host) => Ok(host.tools(id)),
            Backend::Remote(client, _) => client.tools(id).await,
        }
    }

    /// Everything the host remembers, oldest first.
    pub async fn memories(&self) -> Result<Vec<String>> {
        match self {
            Backend::Local(host) => host.memories(),
            Backend::Remote(client, _) => client.memories().await,
        }
    }

    /// Every project the host knows, by name.
    pub async fn projects(
        &self,
    ) -> Result<std::collections::BTreeMap<String, crate::projects::Project>> {
        match self {
            Backend::Local(host) => Ok(host.projects()),
            Backend::Remote(client, _) => client.projects().await,
        }
    }

    /// False when there is no project `name`.
    pub async fn change_project(
        &self,
        name: &str,
        change: &crate::projects::Change,
    ) -> Result<bool> {
        match self {
            Backend::Local(host) => host.change_project(name, change),
            Backend::Remote(client, _) => client.change_project(name, change).await,
        }
    }

    /// False when there is no project `name`.
    pub async fn remove_project(&self, name: &str) -> Result<bool> {
        match self {
            Backend::Local(host) => host.remove_project(name),
            Backend::Remote(client, _) => client.remove_project(name).await,
        }
    }

    /// False when `memory` was not saved.
    pub async fn forget(&self, memory: &str) -> Result<bool> {
        match self {
            Backend::Local(host) => host.forget(memory),
            Backend::Remote(client, _) => client.forget(memory).await,
        }
    }

    /// False when it is already saved.
    pub async fn remember(&self, memory: &str) -> Result<bool> {
        match self {
            Backend::Local(host) => host.remember(memory),
            Backend::Remote(client, _) => client.remember(memory).await,
        }
    }

    /// Rewords a memory, or saves the new words when it is gone.
    pub async fn revise(&self, revision: &Revision) -> Result<()> {
        match self {
            Backend::Local(host) => host.revise(revision),
            Backend::Remote(client, _) => client.revise(revision).await,
        }
    }

    /// Lets a host in this process finish learning from its answers before
    /// the process exits, unless Ctrl+C says not to wait. A remote host
    /// carries on by itself.
    pub async fn settle(&self) {
        if let Backend::Local(host) = self {
            tokio::select! {
                () = host.settle() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        }
    }
}
