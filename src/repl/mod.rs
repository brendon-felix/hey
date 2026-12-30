/* -------------------------------------------------------------------------- */
/*                                repl/mod.rs                                 */
/* -------------------------------------------------------------------------- */

mod commands;
mod editor;
mod mentions;
mod models;
mod outbox;
mod theme_picker;
mod watch;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use fuzzy_matcher::skim::SkimMatcherV2;
use yansi::Paint;

use crate::backend::Backend;
use crate::browser;
use crate::clipboard::{Clipboard, Copied};
use crate::config::WhileAnswering;
use crate::config::{Config, Setting, Thinking};
use crate::mention;
use crate::permissions::Permission;
use crate::program_status::Reporter;
use crate::projects::Project;
use crate::protocol::{
    AgentId, ApprovalId, Ask, ClientAction, EditLatest, EditTarget, LatestEdit, ModelInfo, RunId,
    RunOptions, RunRequest, Snapshot,
};
use crate::render::{self, Reply, Style, Theme, palette, screen, snailprint};
use crate::sessions::SessionId;
use crate::skills::Invocation;
use crate::steer::Steer;
use crate::transcript;
use crate::turn::{self, Follow, Outcome, Step, Turn};
use crate::ui;
use commands::{ANSWERING, Command, GROUPS, Input, Scope};
pub use editor::buffer_editor;
use editor::{Choices, Editor, Read, SharedStatus, Status};
use mentions::{Index, STALE_AFTER};
use outbox::Outbox;
use watch::Watch;

/// Reads and answers, following each answer while the next message is
/// typed.
pub struct Repl {
    session: Session,
    /// Lent to a blocking task while it reads, so it is not part of the
    /// session.
    editor: Editor,
}

/// The conversation this terminal shows, and what it is doing.
struct Session {
    backend: Backend,
    thread: SessionId,
    options: RunOptions,
    window: Option<u32>,
    style: Style,
    while_answering: crate::config::WhileAnswering,
    outline_edit: crate::config::OutlineEdit,
    greetings: bool,
    welcome_message: String,
    /// Where settings changed here are saved.
    config_file: Option<PathBuf>,
    status: SharedStatus,
    /// What the host's threads are doing.
    watch: Watch,
    /// The latest run of this thread this terminal knows of, so it shows
    /// each run once.
    shown: Option<RunId>,
    /// How many of this thread's saved messages are on screen.
    displayed: usize,
    /// What the host offers to mention, and when it was fetched.
    index: Index,
    indexed: Option<Instant>,
    /// Whether the first prompt already tried the index, within `FIRST_INDEX`.
    index_tried: bool,
    clipboard: Clipboard,
    /// The run this terminal follows.
    current: Option<Current>,
    program_status: Reporter,
    /// Messages sent while it answers, until it takes them.
    outbox: Outbox,
    /// A question the run waits on, for once the editor gives up the
    /// terminal.
    asking: Option<(ApprovalId, Ask)>,
    /// Messages that were not sent, for the editor to take back.
    returned: Vec<String>,
    /// Whether the thread is in plan mode, as last heard from the host.
    plan: bool,
    /// The thread's goal, as last heard from the host, which keeps it.
    goal: Option<String>,
    config_path: Option<PathBuf>,
    /// What the agent asked this terminal to do once its answer ended.
    pending: Vec<ClientAction>,
}

struct Current {
    follow: Follow,
    then: Then,
    /// Whether this terminal sent the message the run answers, rather than
    /// following one another terminal or machine started.
    mine: bool,
}

/// What follows the end of the run this terminal follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Then {
    /// Once it has answered, the next queued message is sent.
    Answer,
    /// It was stopped, and nothing more is sent until the user sends a message.
    Halt,
    /// It was stopped to send the next queued message at once.
    SendNow,
}

/// How a message is sent while an answer is in progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// Handed to the model as soon as it can take it.
    Steer,
    /// Sent once the answer ends.
    Queue,
    /// Sent at once, stopping the answer.
    Now,
}

enum Flow {
    Continue,
    Exit,
}

pub struct Setup {
    pub backend: Backend,
    pub thread: SessionId,
    pub model: ModelInfo,
    pub thinking: Option<Thinking>,
    pub system_prompt: Option<String>,
    pub style: Style,
    pub greetings: bool,
    pub welcome_message: String,
    pub config_file: Option<PathBuf>,
    pub editor: crate::config::Editor,
    pub colors: bool,
    /// Start the conversation in plan mode.
    pub plan: bool,
    /// The config file given on the command line, which `/host` reads the
    /// known hosts from.
    pub config_path: Option<PathBuf>,
    /// What to put in the input at first, as a message edited before.
    pub draft: Option<String>,
}

impl Repl {
    pub async fn new(setup: Setup) -> Self {
        let status = Arc::new(Mutex::new(Status::default()));
        let choices = Choices {
            thinking: thinking_choices(),
            themes: render::themes(),
            hosts: known_hosts(setup.config_path.as_deref()),
        };
        let index = Index::default();
        models::fetch(setup.backend.clone(), index.clone());
        let outbox = Outbox::default();
        let wake = Arc::new(AtomicBool::new(false));
        let watch = Watch::new(setup.thread.clone(), wake.clone());
        crate::focus::show(Some(setup.thread.clone()));
        let editor = Editor::new(
            &setup.editor,
            setup.colors,
            status.clone(),
            outbox.clone(),
            choices,
            &index,
            wake,
        );
        watch.start(setup.backend.clone(), editor.repaint_signal());
        let mut session = Session {
            backend: setup.backend,
            thread: setup.thread,
            options: RunOptions {
                model: setup.model.reference,
                thinking: setup.thinking,
                system_prompt: setup.system_prompt,
            },
            window: setup.model.context_window,
            style: setup.style,
            while_answering: setup.editor.send_while_answering,
            outline_edit: setup.editor.outline_edit,
            greetings: setup.greetings,
            welcome_message: setup.welcome_message,
            config_file: setup.config_file,
            status,
            watch,
            shown: None,
            displayed: 0,
            index,
            indexed: None,
            index_tried: false,
            clipboard: Clipboard::default(),
            current: None,
            program_status: Reporter::terminal(),
            outbox,
            asking: None,
            returned: setup.draft.into_iter().collect(),
            plan: false,
            goal: None,
            config_path: setup.config_path,
            pending: Vec::new(),
        };
        if setup.plan {
            session.set_plan(true).await;
        }
        session.show_status(None, None);
        Self { session, editor }
    }

    /// Reads and answers until the user exits, answering `first` before
    /// the first read.
    pub async fn run(self, first: Option<String>) -> Result<()> {
        let Self {
            mut session,
            mut editor,
        } = self;
        if let Some(welcome) = welcome(session.greetings, &session.welcome_message) {
            snailprint(&welcome, 10000);
        }
        session.program_status.idle();
        session.show_thread(false).await;
        match first {
            Some(prompt) => {
                render::user_message(&prompt);
                session.send(prompt).await;
            }
            None => println!(),
        }
        loop {
            session.prepare(&mut editor).await;
            if let Flow::Exit = session.perform(&mut editor).await {
                break;
            }
            let read;
            (editor, read) = session.read(editor).await;
            if let Flow::Exit = session.handle(read, &mut editor).await {
                break;
            }
        }
        session.leave().await;
        crate::focus::leave(&session.backend).await;
        session.backend.settle().await;
        if session.greetings {
            snailprint("\nBye!\n\n", 10000);
        }
        Ok(())
    }
}

/// What to print when starting, if anything.
fn welcome(greetings: bool, message: &str) -> Option<String> {
    let message = message.trim_end();
    (greetings && !message.is_empty()).then(|| format!("\n{message}\n"))
}

impl Session {
    /// Catches up with the thread and gives the editor back what was not
    /// sent, before it reads.
    async fn prepare(&mut self, editor: &mut Editor) {
        // The first prompt does not wait on a slow host for completions: it
        // shows after `FIRST_INDEX`, and the fetch is tried again before the
        // next one.
        match self.indexed {
            None if !self.index_tried => {
                self.index_tried = true;
                if self.backend.remote().is_none()
                    && let Ok(cwd) = std::env::current_dir()
                    && let Ok(Ok(Some(name))) = tokio::time::timeout(
                        Duration::from_secs(2),
                        self.backend.local_project(&cwd),
                    )
                    .await
                {
                    editor.set_project(Some(&name));
                }
                if tokio::time::timeout(FIRST_INDEX, self.refresh_index(editor))
                    .await
                    .is_err()
                {
                    tracing::debug!("completions still loading; the prompt goes first");
                }
            }
            _ => self.refresh_index(editor).await,
        }
        if self.current.is_none() {
            self.catch_up().await;
        }
        if !self.returned.is_empty() {
            editor.insert(&std::mem::take(&mut self.returned).join("\n"));
        }
    }

    /// Reads a line on a blocking thread, following the run meanwhile, its
    /// output above the prompt. A question the run asks breaks the read off,
    /// as does a message given back.
    async fn read(&mut self, editor: Editor) -> (Editor, Read) {
        let wake = editor.waker();
        screen::editing(editor.repaint_signal());
        let mut reading = tokio::task::spawn_blocking(move || {
            let mut editor = editor;
            let read = editor.read();
            (editor, read)
        });
        let start = tokio::time::Instant::now() + Duration::from_secs(2);
        let mut outbox_tick = tokio::time::interval_at(start, Duration::from_secs(2));
        outbox_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let (editor, read) = loop {
            let following = self.current.as_mut().filter(|_| self.asking.is_none());
            let step = tokio::select! {
                read = &mut reading => {
                    break read.unwrap_or_else(|error: tokio::task::JoinError| {
                        std::panic::resume_unwind(error.into_panic())
                    });
                }
                step = next(following, &self.backend, &self.thread, &mut self.program_status) => step,
                _ = outbox_tick.tick() => {
                    if let Ok(Ok(view)) = tokio::time::timeout(Duration::from_millis(500), self.backend.outbox(&self.thread)).await
                        && self.outbox.set_shared(view) {
                        wake.store(true, Ordering::Relaxed);
                    }
                    continue;
                }
            };
            self.on(step, &wake).await;
        };
        // A message is shown where the model takes it, not where it was typed.
        if let Read::Line(line) = &read
            && self.current.is_some()
            && matches!(self.parse(line), Input::Empty | Input::Message(_))
        {
            editor.unprint(line);
        }
        // A read that broke off left its prompt, which the next draws again
        // in place: until then, output waits for it, as anything printed
        // here would be drawn over.
        match read {
            Read::Line(_) | Read::Interrupted(_) | Read::Exit => screen::direct(),
            Read::Queue(_)
            | Read::Now(_)
            | Read::Manage
            | Read::Paste
            | Read::Outline
            | Read::EditLatest
            | Read::Woken => {}
        }
        (editor, read)
    }

    /// Acts on a step of the run followed while the editor reads, breaking
    /// the read off when the terminal or the input is needed.
    async fn on(&mut self, step: Step, wake: &Arc<AtomicBool>) {
        match step {
            Step::Drawn => {}
            Step::Steered { prompt, queued } => match queued {
                Some(id) => self.outbox.printed([id]),
                None => self.outbox.steered(&prompt),
            },
            Step::Goal(goal) => {
                if goal != self.goal {
                    render::notice(&match &goal {
                        Some(goal) => format!("goal: {goal}"),
                        None => "goal cleared".to_owned(),
                    });
                    self.note_goal(goal);
                }
            }
            Step::Ask { id, ask } => {
                self.asking = Some((id, ask));
                screen::wake_when_printed(wake.clone());
            }
            Step::Ended(outcome) => {
                self.ended(outcome).await;
                // The read is broken off so the actions are done at once, not
                // at the next line typed.
                if !self.pending.is_empty() {
                    wake.store(true, Ordering::Relaxed);
                }
            }
        }
        if !self.returned.is_empty() {
            wake.store(true, Ordering::Relaxed);
        }
    }

    async fn handle(&mut self, read: Read, editor: &mut Editor) -> Flow {
        match read {
            Read::Line(line) => return self.input(&line, Way::Steer, editor).await,
            Read::Queue(typed) => return self.input(&typed, Way::Queue, editor).await,
            Read::Now(typed) => return self.input(&typed, Way::Now, editor).await,
            Read::Outline => {
                if let Err(error) = self.view(None).await {
                    render::error(&format!("{error:#}"));
                }
            }
            Read::EditLatest => {
                editor.erase_prompt();
                screen::direct();
                if let Err(error) = self.edit_latest(editor).await {
                    render::error(&format!("{error:#}"));
                }
            }
            Read::Paste => match crate::clipboard::paste_image() {
                Ok(Some(mention)) => editor.type_text(&format!("{mention} ")),
                Ok(None) => render::notice("no image in the clipboard"),
                Err(error) => render::notice(&format!("nothing pasted: {error:#}")),
            },
            Read::Manage => self.manage().await,
            Read::Interrupted(typed) => match self.current.is_some() {
                true => self.interrupt(typed).await,
                false => return Flow::Exit,
            },
            Read::Woken => {
                if let (Some((id, ask)), Some(current)) = (self.asking.take(), &mut self.current) {
                    // The question takes the prompt's place, and leaves it.
                    editor.erase_prompt();
                    current
                        .follow
                        .approve(&self.backend, &self.thread, id, &ask)
                        .await;
                }
            }
            Read::Exit => return Flow::Exit,
        }
        Flow::Continue
    }

    fn parse(&self, line: &str) -> Input {
        commands::parse(line, self.current.is_some(), |word| {
            let index = mentions::lock(&self.index);
            index.command(word).is_some() || index.prompt(word).is_some()
        })
    }

    /// Runs a command, or sends a message the `way` it was sent. Only Enter
    /// runs a command: the other keys leave the prompt to be drawn again in
    /// place, which a command's output would be drawn over.
    async fn input(&mut self, line: &str, way: Way, editor: &mut Editor) -> Flow {
        match self.parse(line) {
            Input::Empty if way == Way::Now => self.send_now(None).await,
            Input::Empty => {}
            Input::Message(message) => self.message(message, way).await,
            Input::Command(_) | Input::Invalid(_) if way != Way::Steer => {
                render::notice("Enter runs commands");
                self.returned.push(line.to_owned());
            }
            Input::Invalid(why) => println!("{}\n", why.yellow()),
            Input::Command(Command::Exit) => return Flow::Exit,
            Input::Command(command) => {
                if let Err(error) = self.execute(command, editor).await {
                    render::error(&format!("{error:#}"));
                    println!();
                }
            }
        }
        Flow::Continue
    }

    /// Sends `message`: at once when nothing is answering, else the `way`
    /// it was sent. Once a stopped answer ends, nothing is steered.
    async fn message(&mut self, message: String, way: Way) {
        let Some(current) = &self.current else {
            // Enter leaves the message on screen; the other keys take it off.
            if way != Way::Steer {
                render::user_message(&message);
            }
            return self.send(message).await;
        };
        match (way, current.then) {
            (Way::Steer, Then::Answer) => {
                let steer = match self.while_answering {
                    WhileAnswering::Steer => Some(crate::ui::Delivery::Steer),
                    WhileAnswering::Queue => Some(crate::ui::Delivery::Queue),
                    WhileAnswering::Ask => crate::ui::steer_or_queue().await,
                };
                match steer {
                    Some(crate::ui::Delivery::Steer) => self.steer(message).await,
                    Some(crate::ui::Delivery::Queue) => self.queue_follow_up(message).await,
                    Some(crate::ui::Delivery::Interrupt) => self.send_now(Some(message)).await,
                    // Dismissed: the message goes back to the input.
                    None => self.returned.push(message),
                }
            }
            (Way::Now, _) => self.send_now(Some(message)).await,
            (Way::Steer | Way::Queue, _) => self.queue_follow_up(message).await,
        }
    }

    async fn queue_follow_up(&mut self, message: String) {
        let request = turn::request(message.clone(), self.options.clone());
        if !self
            .queue_on_host(
                message.clone(),
                crate::host::outbox::Payload::FollowUp {
                    request: Box::new(request),
                },
            )
            .await
        {
            self.outbox.queue(message);
        }
    }

    /// True when the host path handled the action, including a refusal. Never
    /// silently fall back to a local queue after an ambiguous host write.
    async fn queue_on_host(
        &mut self,
        draft: String,
        payload: crate::host::outbox::Payload,
    ) -> bool {
        let result = async {
            let Some(view) = self.backend.outbox(&self.thread).await? else {
                return Ok::<_, anyhow::Error>(None);
            };
            self.outbox.set_shared(Some(view));
            let id =
                getrandom::u64().map_err(|e| anyhow::anyhow!("cannot allocate outbox ID: {e}"))?;
            let entry = crate::host::outbox::Submission {
                id: format!("{id:016x}"),
                payload,
            };
            let accepted = self.backend.queue_message(&self.thread, entry).await?;
            if let Ok(view) = self.backend.outbox(&self.thread).await {
                self.outbox.set_shared(view);
            }
            Ok(Some(accepted))
        }
        .await;
        match result {
            Ok(None) => false,
            Ok(Some(true)) => true,
            Ok(Some(false)) => {
                render::notice("The host refused this outbox item; back in the input.");
                self.returned.push(draft);
                true
            }
            Err(error) => {
                render::error(&format!(
                    "Outbox delivery not confirmed; check before retrying: {error:#}"
                ));
                self.returned.push(draft);
                true
            }
        }
    }

    /// Starts answering `prompt`, to follow while the next is typed.
    async fn send(&mut self, prompt: String) {
        let request = turn::request(prompt, self.options.clone());
        if let Err(error) = self.start(request).await {
            render::error(&format!("{error:#}"));
            screen::line("");
            let unsent = self.outbox.take();
            self.give_back(unsent);
        }
    }

    async fn start(&mut self, request: RunRequest) -> Result<()> {
        self.program_status.working();
        match turn::start(&self.backend, &self.thread, request, &self.style, true).await {
            Ok(follow) => {
                self.follow(follow);
                Ok(())
            }
            Err(error) => {
                self.program_status.finish(Outcome::Failed);
                Err(error)
            }
        }
    }

    /// Has the model answering handed `message` as soon as it can, or, when
    /// its answer is ending, sends it next.
    async fn steer(&mut self, message: String) {
        let steer = Steer {
            attachments: turn::attachments(&message),
            prompt: message.clone(),
        };
        if let Some(run) = self
            .current
            .as_ref()
            .and_then(|current| current.follow.run_id())
            && self
                .queue_on_host(
                    message.clone(),
                    crate::host::outbox::Payload::Steer {
                        run: run.0,
                        message: steer.clone(),
                    },
                )
                .await
        {
            return;
        }
        match self.backend.steer(&self.thread, &steer).await {
            Ok(true) => self.outbox.steering(message),
            Ok(false) => self.outbox.queue_first(message),
            Err(error) => {
                render::error(&format!("{error:#}"));
                self.outbox.queue_first(message);
            }
        }
    }

    /// Stops the answer to send `message`, or the next queued, at once.
    async fn send_now(&mut self, message: Option<String>) {
        match self.backend.outbox(&self.thread).await {
            Ok(Some(view))
                if view.items.iter().any(|item| {
                    item.kind == "follow_up" && item.state != crate::host::outbox::Delivery::Claimed
                }) =>
            {
                render::notice(
                    "Shared replies are waiting. Stop the current reply and resume the shared outbox to send them in order.",
                );
                self.returned.extend(message);
                return;
            }
            Err(error) => {
                render::error(&format!("Could not check the shared outbox: {error:#}"));
                self.returned.extend(message);
                return;
            }
            _ => {}
        }
        let Some(current) = &mut self.current else {
            return;
        };
        match message {
            Some(message) => self.outbox.queue_first(message),
            None if !self.outbox.has_queued() => return,
            None => {}
        }
        current.then = Then::SendNow;
        current.follow.stop(&self.backend, &self.thread).await;
    }

    /// Holds the answer in progress, or goes on with it. The host tells every
    /// client following it, this one included.
    async fn pause(&self, paused: bool) -> Result<()> {
        if !self.backend.pause(&self.thread, paused).await? {
            render::notice(match paused {
                true => "cannot pause: already paused, ending, or compacting",
                false => "the response is not paused",
            });
        }
        Ok(())
    }

    /// Ctrl+C or `/stop`: stops the answer, and puts back in the input what
    /// was typed.
    async fn interrupt(&mut self, typed: String) {
        let Some(current) = &mut self.current else {
            return;
        };
        current.then = Then::Halt;
        current.follow.stop(&self.backend, &self.thread).await;
        // The queue stays as it is; only what was typed goes back.
        if !typed.trim().is_empty() {
            self.returned.push(typed);
        }
    }

    /// Ctrl+G: discard the latest response and reopen its prompt, after
    /// confirmation if the host says the response is no longer fresh.
    async fn edit_latest(&mut self, editor: &Editor) -> Result<()> {
        if editor.has_draft() || !self.returned.is_empty() {
            render::notice("clear or save your current draft before editing the latest message");
            return Ok(());
        }
        let run = self
            .current
            .as_ref()
            .and_then(|current| current.follow.run_id());
        let mut result = self
            .backend
            .edit_latest(
                &self.thread,
                EditLatest {
                    target: run.map(|run| EditTarget::Running { run }),
                    confirmed: false,
                },
            )
            .await?;
        if let LatestEdit::Confirm { target, reason } = result {
            if !ui::confirm_edit_latest(&reason).await {
                return Ok(());
            }
            result = self
                .backend
                .edit_latest(
                    &self.thread,
                    EditLatest {
                        target: Some(target),
                        confirmed: true,
                    },
                )
                .await?;
        }
        match result {
            LatestEdit::Draft { text } => {
                if let Some(current) = &mut self.current {
                    current.follow.discard_display();
                    if let Some(run) = current.follow.run_id() {
                        self.shown = Some(run);
                    }
                }
                self.asking = None;
                // Keep queued messages separate from the prompt being edited.
                let queued = self.outbox.take();
                self.continue_in(self.thread.clone(), Some(text)).await;
                self.outbox.set_queued(queued);
            }
            LatestEdit::Unavailable { reason } | LatestEdit::Confirm { reason, .. } => {
                render::notice(&reason);
            }
        }
        Ok(())
    }

    /// The run followed ended with `outcome`: the next queued message is
    /// sent if it answered, or was stopped for that; else what waited goes
    /// back to the input.
    async fn ended(&mut self, outcome: Outcome) {
        let Some(Current { follow, then, mine }) = self.current.take() else {
            return;
        };
        self.set_answering(false);
        let mut turn = follow.end(&self.backend, &self.thread, outcome).await;
        if mine {
            self.pending.append(&mut turn.actions);
        }
        self.record(&turn);
        let unsteered = self.outbox.unsteered();
        if matches!(then, Then::Halt) {
            self.program_status.idle();
            // Interrupted: the queue is kept, steering messages first, and
            // goes on after the next message sent has been answered.
            for message in unsteered.into_iter().rev() {
                self.outbox.queue_first(message);
            }
            if self.current.is_none() {
                self.watch.set_following(false);
            }
            return;
        }
        self.give_back(unsteered);
        let send = matches!(
            (then, outcome),
            (Then::Answer, Outcome::Answered) | (Then::SendNow, _)
        );
        match send.then(|| self.outbox.next()).flatten() {
            Some(next) => {
                render::user_message(&next);
                self.send(next).await;
            }
            None => {
                self.program_status.finish(outcome);
                let unsent = self.outbox.take();
                self.give_back(unsent);
            }
        }
        // Only now, so the next run, this terminal's own, wakes nothing.
        if self.current.is_none() {
            self.watch.set_following(false);
        }
    }

    /// Alt+Up: reorders, edits and removes the messages waiting, steering
    /// and queued alike. Steering ones are taken back from the host first
    /// and handed over again in their new order, unless the model took them
    /// meanwhile.
    async fn manage(&mut self) {
        match self.backend.outbox(&self.thread).await {
            Ok(Some(view))
                if view.paused
                    || view
                        .items
                        .iter()
                        .any(|item| item.state != crate::host::outbox::Delivery::Claimed) =>
            {
                self.manage_shared(view).await;
                return;
            }
            Ok(_) => {}
            Err(error) => {
                render::error(&format!("Cannot read shared outbox: {error:#}"));
                return;
            }
        }
        let (texts, steering) = self.outbox.snapshot();
        if texts.is_empty() {
            render::notice("no messages waiting");
            return;
        }
        let Some((mut texts, mut steering)) = crate::ui::manage(texts.clone(), steering).await
        else {
            return;
        };
        let (before, was_steering) = self.outbox.snapshot();
        if texts == before && steering == was_steering {
            return;
        }
        // Those the model has been handed since are gone from the list.
        for prompt in before[..was_steering].iter().rev() {
            let withdrawn = self
                .backend
                .unsteer(&self.thread, prompt)
                .await
                .unwrap_or(false);
            if withdrawn {
                continue;
            }
            self.outbox.steered(prompt);
            if let Some(at) = texts.iter().position(|text| text == prompt) {
                texts.remove(at);
                if at < steering {
                    steering -= 1;
                }
            }
        }
        let queued = texts.split_off(steering);
        self.outbox.unsteered();
        self.outbox.set_queued(queued);
        // Messages the run no longer takes go first in the queue, in order.
        let mut refused = Vec::new();
        for message in texts {
            let steer = Steer {
                attachments: turn::attachments(&message),
                prompt: message.clone(),
            };
            match self.backend.steer(&self.thread, &steer).await {
                Ok(true) if refused.is_empty() => self.outbox.steering(message),
                _ => refused.push(message),
            }
        }
        for message in refused.into_iter().rev() {
            self.outbox.queue_first(message);
        }
    }

    async fn manage_shared(&self, view: crate::host::outbox::View) {
        use crate::host::outbox::Delivery;
        let removable = view
            .items
            .iter()
            .filter(|item| item.state != Delivery::Claimed)
            .collect::<Vec<_>>();
        let mut options = vec![
            "Keep the shared outbox unchanged".to_owned(),
            if view.paused {
                "Resume queued replies".into()
            } else {
                "Pause queued replies".into()
            },
        ];
        options.extend(removable.iter().map(|item| {
            format!(
                "Remove {}: {}",
                item.kind,
                render::clip(item.prompt.lines().next().unwrap_or_default(), 56)
            )
        }));
        let result = match crate::ui::outbox_action(options).await {
            None | Some(0) => return,
            Some(1) => self
                .backend
                .pause_outbox(&self.thread, !view.paused)
                .await
                .map(|()| true),
            Some(index) => match removable.get(index - 2) {
                Some(item) => self.backend.withdraw_outbox(&self.thread, &item.id).await,
                None => return,
            },
        };
        match result {
            Ok(true) => {}
            Ok(false) => render::notice("That outbox item is no longer waiting."),
            Err(error) => render::error(&format!("Could not update shared outbox: {error:#}")),
        }
        if let Ok(view) = self.backend.outbox(&self.thread).await {
            self.outbox.set_shared(view);
        }
    }

    /// Puts `messages`, which were not sent, back in the input.
    fn give_back(&mut self, messages: Vec<String>) {
        if !messages.is_empty() {
            render::notice("not sent; back in the input");
            self.returned.extend(messages);
        }
    }

    /// Has the editor offer the commands there are while answering, or not.
    fn set_answering(&self, answering: bool) {
        mentions::lock(&self.index).answering = answering;
    }

    /// Follows `follow` from here on.
    fn follow(&mut self, follow: Follow) {
        self.set_answering(true);
        self.program_status.working();
        self.watch.set_following(true);
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .began = Some(Instant::now());
        self.current = Some(Current {
            follow,
            then: Then::Answer,
            mine: true,
        });
    }

    /// Stops following the run, which goes on, along with what was steering
    /// it; what was queued for after it goes back to the input.
    fn let_go(&mut self) {
        self.program_status.idle();
        if self.current.take().is_some() {
            self.set_answering(false);
            self.watch.set_following(false);
            self.status
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .began = None;
            self.outbox.unsteered();
            let unsent = self.outbox.take();
            self.give_back(unsent);
        }
    }

    /// On exit, detach from an independent host without stopping its run.
    async fn leave(&mut self) {
        let Some(mut current) = self.current.take() else {
            return;
        };
        self.program_status.idle();
        match self.backend.remote() {
            Some(remote) => {
                self.outbox.unsteered();
                render::notice(&format!("the answer goes on on `{remote}`"));
            }
            None if self.backend.keeps_running() => {
                self.outbox.unsteered();
                render::notice(
                    "the answer goes on in the background; reopen it with hey --local --threads",
                );
            }
            None => {
                current.follow.stop(&self.backend, &self.thread).await;
                render::notice("stopped the answer, which runs in this process");
            }
        }
        let unsent = self.outbox.take().len();
        if unsent > 0 {
            render::notice(&format!("{unsent} unsent message(s) dropped"));
        }
    }

    /// Shows a run of this thread this terminal has not, such as one
    /// started in another terminal or on another machine, or a goal set there.
    async fn catch_up(&mut self) {
        self.watch.rest();
        let recheck = self.watch.take_goal_moved();
        let Some(activity) = self.watch.activity(&self.thread) else {
            return;
        };
        let new_run = activity.run.filter(|run| self.shown != Some(*run));
        if new_run.is_none() && !(recheck && activity.goal != self.goal) {
            return;
        }
        // Once per run, even when showing it fails, rather than retried.
        self.shown = new_run.or(self.shown);
        self.sync(false).await;
    }

    /// Prints what this thread saved that is not on screen, then follows
    /// its run in progress, if any; else the thread is then seen.
    /// `announce_empty` says so when there is nothing at all.
    async fn sync(&mut self, announce_empty: bool) {
        let opened = match self.backend.open(&self.thread).await {
            Ok(opened) => opened,
            Err(error) => return render::error(&format!("{error:#}")),
        };
        let Snapshot {
            messages,
            running,
            plan,
            goal,
            ..
        } = opened.snapshot;
        self.note_plan(plan);
        self.note_goal(goal);
        let new = match self.displayed {
            // Opening a long thread prints only its latest turns; `/view`
            // goes further back.
            0 => {
                let from = transcript::horizon(&messages, transcript::HORIZON);
                if from > 0 {
                    render::notice(&format!(
                        "{from} earlier messages not shown; Ctrl+X outlines all of it"
                    ));
                }
                &messages[from..]
            }
            shown => messages.get(shown..).unwrap_or_default(),
        };
        if !new.is_empty() {
            render::conversation(new, &self.style);
        } else if messages.is_empty() && running.is_none() && announce_empty {
            println!("\n{}\n", "Nothing said yet.".bold());
        }
        self.displayed = messages.len();
        self.outbox
            .printed(crate::host::outbox::queued_in(&messages));
        match (running, opened.events) {
            (Some(_), Some(_)) if self.current.is_some() => {}
            (Some(running), Some(events)) => {
                if !crate::wake::is_prompt(&running.prompt) {
                    render::user_message(&running.prompt);
                }
                self.outbox.printed(running.queued);
                self.follow(Follow::new(events, &self.style, true));
                if let Some(current) = &mut self.current {
                    current.mine = false;
                }
            }
            _ => turn::viewed(&self.backend, &self.thread).await,
        }
    }

    fn record(&mut self, turn: &Turn) {
        self.shown = turn.run.or(self.shown);
        self.displayed = turn.saved.unwrap_or(self.displayed);
        if let Some(plan) = turn.plan {
            self.note_plan(plan);
        }
        if turn.context.is_some() || turn.plan.is_some() {
            self.show_status(turn.context, turn.elapsed);
        }
    }

    /// Shows `thread` from here on; nothing of it is on screen yet.
    fn set_thread(&mut self, thread: SessionId) {
        self.let_go();
        self.watch.set_current(thread.clone());
        crate::focus::show(Some(thread.clone()));
        self.shown = self
            .watch
            .activity(&thread)
            .and_then(|activity| activity.run);
        self.displayed = 0;
        self.outbox.forget_shared();
        self.thread = thread;
        // Each conversation has its own.
        self.goal = None;
        self.show_status(None, None);
    }

    /// Refreshes completions and the prompt's project, unless what was
    /// fetched is still fresh. Tells of skills that newly failed to load.
    async fn refresh_index(&mut self, editor: &mut Editor) {
        if self.indexed.is_some_and(|at| at.elapsed() < STALE_AFTER) {
            return;
        }
        let project = async {
            let Ok(cwd) = std::env::current_dir() else {
                return;
            };
            if let Ok(Ok(projects)) =
                tokio::time::timeout(FIRST_INDEX, self.backend.projects()).await
            {
                editor.set_project(project_in(&projects, &crate::toolbox::machine_name(), &cwd));
            }
        };
        let (threads, shared, skills, prompts, agents, ()) = tokio::join!(
            self.backend.threads(),
            self.backend.shared(),
            self.all_skills(),
            self.backend.prompts(),
            self.backend.subagents(&self.thread),
            project,
        );
        let mut index = mentions::lock(&self.index);
        // A host older than subagent listing has none to complete; saying so
        // at every prompt would only be noise.
        index.agents = agents
            .inspect_err(|error| {
                tracing::debug!(error = format!("{error:#}"), "no subagent completions")
            })
            .unwrap_or_default();
        match prompts {
            Ok(prompts) => index.prompts = prompts,
            Err(error) => render::notice(&format!("no MCP prompt completions: {error:#}")),
        }
        match threads {
            Ok(threads) => {
                index.threads = threads.into_iter().map(|thread| thread.summary).collect()
            }
            Err(error) => render::notice(&format!("no conversation completions: {error:#}")),
        }
        match shared {
            Ok(shared) => index.shared = shared,
            Err(error) => render::notice(&format!("no shared file completions: {error:#}")),
        }
        match skills {
            Ok(skills) => {
                for problem in skills
                    .problems
                    .iter()
                    .filter(|problem| !index.skills.problems.contains(problem))
                {
                    render::notice(&format!("skill not loaded: {problem}"));
                }
                index.skills = skills;
            }
            Err(error) => render::notice(&format!("no skill completions: {error:#}")),
        }
        self.indexed = Some(Instant::now());
    }

    /// The skills the agent has: the host's, and, when the host is another
    /// machine, those found here, in the global and the working directory's
    /// `.agents/skills`, which travel with the message that invokes them.
    async fn all_skills(&self) -> Result<crate::skills::Found> {
        let host = self.backend.skills().await?;
        if self.backend.remote().is_none() {
            turn::set_client_skills(Vec::new());
            return Ok(host);
        }
        let here = crate::skills::find(&crate::agent::working_directory());
        let (all, from_here) = host.with_client(here);
        turn::set_client_skills(
            all.skills
                .iter()
                .filter(|skill| from_here.contains(&skill.name))
                .cloned()
                .collect(),
        );
        Ok(all)
    }

    /// Does what the agent asked of this terminal once its answer ended, in
    /// the order it asked. A failed one is told and the rest go on.
    async fn perform(&mut self, editor: &mut Editor) -> Flow {
        if self.current.is_some() {
            return Flow::Continue;
        }
        for action in std::mem::take(&mut self.pending) {
            if let ClientAction::Exit = action {
                return Flow::Exit;
            }
            if let Err(error) = self.act(action, editor).await {
                render::error(&format!("{error:#}"));
                println!();
            }
        }
        Flow::Continue
    }

    async fn act(&mut self, action: ClientAction, editor: &mut Editor) -> Result<()> {
        match action {
            ClientAction::Open { thread } => self.open(thread).await,
            ClientAction::New => {
                self.set_thread(SessionId::new());
                println!("{}\n", "Started a new conversation.".bold());
            }
            ClientAction::Fork => self.fork().await?,
            ClientAction::Copy { all } => {
                let scope = if all { Scope::Thread } else { Scope::Reply };
                self.copy(scope).await?
            }
            ClientAction::CopyText { text } => self.copy_text(&text, "the text")?,
            ClientAction::SetModel { model, save } => self.use_model(&model, save).await?,
            ClientAction::SetThinking { thinking, save } => self.use_thinking(thinking, save),
            ClientAction::SetTheme { theme, save } => self.use_theme(&theme, save, editor)?,
            ClientAction::SetGoal { goal } => self.note_goal(goal),
            ClientAction::OpenMarkdown => self.write_markdown(None).await?,
            ClientAction::Clear => editor.clear_screen(),
            ClientAction::Exit => {}
        }
        Ok(())
    }

    async fn execute(&mut self, command: Command, editor: &mut Editor) -> Result<()> {
        match command {
            Command::Help => help(),
            Command::New => {
                self.set_thread(SessionId::new());
                println!("{}\n", "Started a new conversation.".bold());
            }
            Command::Threads => self.browse().await?,
            Command::Resume(query) => self.resume(query.as_deref()).await?,
            Command::Pause => self.pause(true).await?,
            Command::Unpause => self.pause(false).await?,
            Command::Stop => self.interrupt(String::new()).await,
            Command::Fork => self.fork().await?,
            Command::Edit => self.view_and(None, true).await?,
            Command::View(query) => self.view(query.as_deref()).await?,
            Command::Copy(scope) => self.copy(scope).await?,
            Command::Open(path) => self.write_markdown(path.as_deref()).await?,
            Command::Compact(focus) => self.compact(focus.unwrap_or_default()).await?,
            Command::Undo => self.undo().await?,
            Command::Plan => {
                let on = !self.plan;
                self.set_plan(on).await;
                let told = match on {
                    true => {
                        "Plan mode: only tools that change nothing run, until you approve a plan."
                    }
                    false => "Left plan mode.",
                };
                println!("{}\n", told.bold());
            }
            Command::Goal(condition) => self.change_goal(condition).await?,
            Command::Model(reference) => self.switch_model(reference).await?,
            Command::Host(name) => self.switch_host(name, editor).await?,
            Command::Think(level) => self.set_thinking(level)?,
            Command::Theme(theme) => self.switch_theme(theme, editor)?,
            Command::Tools => self.list_tools().await?,
            Command::McpLogin(name) => {
                let name = name
                    .context("usage: /mcp-login SERVER (use the name from [mcp_servers.SERVER])")?;
                let result = tokio::select! {
                    result = self.backend.mcp_login(name.clone()) => result?,
                    signal = tokio::signal::ctrl_c() => {
                        signal?;
                        render::notice("MCP sign-in cancelled");
                        return Ok(());
                    }
                };
                self.indexed = None;
                render::notice(&format!("Signed in to MCP server {name}."));
                if let Some(error) = result {
                    render::notice(&format!(
                        "Could not reconnect to MCP server {name}: {error}"
                    ));
                }
            }
            Command::Skills => self.list_skills().await?,
            Command::Agents => self.list_agents().await?,
            Command::Memories => browser::memories::browse(&self.backend).await?,
            Command::Projects => {
                browser::projects::browse(&self.backend).await?;
                self.indexed = None;
            }
            Command::Init => {
                self.message(crate::instructions::INIT_PROMPT.to_owned(), Way::Steer)
                    .await
            }
            Command::Clear => editor.clear_screen(),
            Command::Paste => match crate::clipboard::paste_image()? {
                Some(mention) => {
                    render::notice(&format!("attached to your next message: {mention}"));
                    self.returned.push(format!("{mention} "));
                }
                None => render::notice("no image in the clipboard"),
            },
            Command::Exit => {}
        }
        Ok(())
    }

    /// Lists the host's conversations to open one, and leaves this one if
    /// it was deleted there.
    async fn browse(&mut self) -> Result<()> {
        let browsed = browser::threads::browse(
            &self.backend,
            Some(&self.thread),
            &self.style,
            self.outline_edit,
        )
        .await?;
        match browsed.open {
            Some(thread) if browsed.draft.is_some() || thread == self.thread => {
                self.continue_in(thread, browsed.draft).await
            }
            Some(thread) => self.open(thread).await,
            None if browsed.deleted.contains(&self.thread) => {
                self.set_thread(SessionId::new());
                println!(
                    "{}\n",
                    "Deleted this conversation; started a new one.".bold()
                );
            }
            None => {}
        }
        self.indexed = None;
        Ok(())
    }

    /// Opens the conversation `query` names, by id or else by the best match
    /// of its date and title; without one, the newest besides this one that
    /// is not archived.
    async fn resume(&mut self, query: Option<&str>) -> Result<()> {
        let threads = self.backend.threads().await?;
        let summaries = threads.iter().map(|thread| &thread.summary);
        let found = match query {
            None => threads
                .iter()
                .find(|thread| !thread.archived && thread.summary.id != self.thread)
                .map(|thread| &thread.summary),
            Some(query) => summaries
                .clone()
                .find(|summary| summary.id.as_str() == query)
                .or_else(|| {
                    mentions::thread_matches(&SkimMatcherV2::default(), summaries, query).next()
                }),
        };
        match (found, query) {
            (Some(summary), _) => self.open(summary.id.clone()).await,
            (None, None) => println!("{}\n", "No other conversation to resume.".bold()),
            (None, Some(query)) => anyhow::bail!("no conversation matches {query:?}"),
        }
        Ok(())
    }

    /// Shows `thread` from here on, all of it.
    async fn open(&mut self, thread: SessionId) {
        self.set_thread(thread);
        self.show_thread(true).await;
    }

    /// Goes on in a copy of this conversation, leaving the original as it is.
    async fn fork(&mut self) -> Result<()> {
        let copy = self.backend.fork(&self.thread).await?;
        // The copy holds what is on screen, so nothing of it is printed again.
        let displayed = self.displayed;
        // It has the goal of this one too.
        let goal = self.goal.take();
        self.set_thread(copy);
        self.note_goal(goal);
        self.displayed = displayed;
        self.indexed = None;
        println!(
            "{}\n",
            "Forked this conversation; you are now in the copy.".bold()
        );
        Ok(())
    }

    /// Prints the whole conversation, then follows its run if one is in
    /// progress. `announce_empty` says so when there is nothing.
    async fn show_thread(&mut self, announce_empty: bool) {
        self.displayed = 0;
        self.sync(announce_empty).await;
    }

    /// Shows this conversation full-screen, or its subagent `query` names
    /// by id or label, until the viewer closes.
    async fn view(&mut self, query: Option<&str>) -> Result<()> {
        self.view_and(query, false).await
    }

    /// [`Self::view`], opened on the latest prompt to edit when `edit` says
    /// so; an edit or fork made there goes on here.
    async fn view_and(&mut self, query: Option<&str>, edit: bool) -> Result<()> {
        if edit && self.current.is_some() {
            anyhow::bail!(
                "wait for the answer to end, or stop it, before editing; /fork copies it as it is"
            );
        }
        let agent = match query {
            Some(query) => Some(self.subagent(query).await?),
            None => None,
        };
        let title = mentions::lock(&self.index)
            .threads
            .iter()
            .find(|summary| summary.id == self.thread)
            .map_or_else(
                || "This conversation".to_owned(),
                |summary| summary.title.clone(),
            );
        let closed = browser::viewer::view(
            &self.backend,
            &self.thread,
            &title,
            agent,
            edit,
            &self.style,
            self.outline_edit,
        )
        .await?;
        self.indexed = None;
        if let browser::viewer::Closed::Continue { thread, draft } = closed {
            self.continue_in(thread, draft).await;
        }
        Ok(())
    }

    /// Goes on in `thread`, a fork or this thread taken back, printed anew,
    /// with `draft` in the input to edit and send.
    async fn continue_in(&mut self, thread: SessionId, draft: Option<String>) {
        let forked = thread != self.thread;
        if forked {
            self.set_thread(thread);
        } else {
            // What was dropped is still on screen: print the rest afresh.
            self.let_go();
            self.displayed = 0;
        }
        let told = match (forked, draft.is_some()) {
            (true, true) => "Forked before that message; edit it below and send it.",
            (true, false) => "Forked here; you are now in the copy.",
            (false, _) => "Took this conversation back to that message; edit it below and send it.",
        };
        println!("\n{}\n", told.bold());
        self.show_thread(false).await;
        if let Some(draft) = draft {
            self.returned.push(draft);
        }
    }

    /// The subagent of this conversation `query` names: by id, else by the
    /// best match of its label.
    async fn subagent(&self, query: &str) -> Result<AgentId> {
        let agents = self.backend.subagents(&self.thread).await?;
        if agents.is_empty() {
            anyhow::bail!(
                "this conversation has no subagents; the host keeps them until it restarts"
            );
        }
        let found = agents
            .iter()
            .find(|info| info.agent.as_str() == query)
            .or_else(|| mentions::agent_matches(&SkimMatcherV2::default(), &agents, query).next());
        match found {
            Some(info) => Ok(info.agent.clone()),
            None => {
                let known: Vec<String> = agents
                    .iter()
                    .map(|info| format!("{} ({})", info.agent, info.label))
                    .collect();
                anyhow::bail!(
                    "no subagent matches {query:?}; there are: {}",
                    known.join(", ")
                )
            }
        }
    }

    /// Copies what was said in `scope` as the Markdown it was written in, as
    /// opposed to how it shows: unwrapped, without reasoning or tool calls.
    async fn copy(&mut self, scope: Scope) -> Result<()> {
        let messages = self.backend.open(&self.thread).await?.snapshot.messages;
        let (text, what) = match scope {
            Scope::Reply => (transcript::last_reply(&messages), "the latest reply"),
            Scope::Thread => (
                Some(transcript::thread(&messages)).filter(|text| !text.is_empty()),
                "this conversation",
            ),
        };
        let Some(text) = text else {
            println!("{}\n", "Nothing to copy yet.".bold());
            return Ok(());
        };
        let what = format!("{what} ({} lines)", text.lines().count());
        self.copy_text(&text, &what)
    }

    /// Puts `text`, which is `what`, on the user's clipboard.
    fn copy_text(&mut self, text: &str, what: &str) -> Result<()> {
        let what = what.to_owned();
        match self.clipboard.copy(text)? {
            Copied::System => println!("{}\n", format!("Copied {what}.").bold()),
            Copied::Terminal(unavailable) => {
                println!(
                    "{}",
                    format!("Sent {what} to the terminal's clipboard.").bold()
                );
                let why = unavailable.map_or("over SSH".to_owned(), |error| {
                    format!("no system clipboard: {error}")
                });
                render::notice(&format!("{why}; by OSC 52, which some terminals ignore"));
                println!();
            }
        }
        Ok(())
    }

    /// Opens the Markdown file hey keeps of this conversation, which is
    /// redrawn as the conversation goes, in `$VISUAL` or `$EDITOR`. With a
    /// `path`, or when the agent runs on a remote host, whose file is not
    /// here, it saves a copy as of now there instead, without opening it.
    async fn write_markdown(&mut self, path: Option<&str>) -> Result<()> {
        let live = self.backend.markdown(&self.thread);
        if let (None, Some(live)) = (path, &live) {
            println!("{}", format!("Opening {}", live.display()).bold());
            if let Err(error) = editor::buffer_editor().arg(live).status() {
                render::notice(&editor::editor_error(&error));
            }
            println!();
            return Ok(());
        }
        let messages = self.backend.open(&self.thread).await?.snapshot.messages;
        let started = self
            .thread
            .started()
            .map(|started| started.format("%Y-%m-%dT%H:%M:%S").to_string());
        let Some(text) = transcript::document(self.thread.as_str(), started.as_deref(), &messages)
        else {
            println!("{}\n", "Nothing to open yet.".bold());
            return Ok(());
        };
        let file = match path {
            Some(path) => crate::config::expand_path(path)?,
            None => crate::config::data_dir()?
                .join("markdown")
                .join(format!("{}.md", self.thread.as_str())),
        };
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| anyhow::anyhow!("cannot create {}: {e}", parent.display()))?;
        }
        std::fs::write(&file, text)
            .map_err(|e| anyhow::anyhow!("cannot write {}: {e}", file.display()))?;
        println!("{}", format!("Wrote {}", file.display()).bold());
        if path.is_none()
            && let Err(error) = editor::buffer_editor().arg(&file).status()
        {
            render::notice(&editor::editor_error(&error));
        }
        println!();
        Ok(())
    }

    /// Compacts this conversation: an answer in progress before its next
    /// model call, else on a run of its own, followed as an answer is.
    async fn compact(&mut self, focus: String) -> Result<()> {
        if self.current.is_none() {
            let request = turn::compaction(focus, self.options.clone());
            self.start(request).await?;
            return Ok(());
        }
        match self.backend.compact(&self.thread, &focus).await? {
            true => render::notice("compacts before the model's next step"),
            false => render::notice("not now: the answer is ending, or compacting already"),
        }
        Ok(())
    }

    /// Puts back the files the latest answer changed, leaving the
    /// conversation as it is, and says which.
    async fn undo(&mut self) -> Result<()> {
        if self.current.is_some() {
            render::notice("not while answering; stop the answer first");
            return Ok(());
        }
        let Some(undone) = self.backend.undo(&self.thread).await? else {
            render::notice("no answer left that changed files");
            return Ok(());
        };
        println!();
        for path in &undone.restored {
            println!("  {} {path}", "restored".green());
        }
        for path in &undone.removed {
            println!("  {} {path}", "removed".yellow());
        }
        for failure in &undone.failed {
            println!("  {} {failure}", "not undone".red());
        }
        render::notice(&format!(
            "files only; the conversation is unchanged. {} earlier answer{} to undo",
            undone.left,
            if undone.left == 1 { "" } else { "s" }
        ));
        println!();
        Ok(())
    }

    /// Sets or clears the thread's goal on the host, for the answer in
    /// progress and later ones, whichever client asks for them.
    async fn change_goal(&mut self, condition: Option<String>) -> Result<()> {
        self.backend
            .set_goal(&self.thread, condition.clone())
            .await
            .context("could not update the goal")?;
        match &condition {
            Some(condition) => println!("{} {}", "Goal:".bold(), palette().name.paint(condition)),
            None if self.goal.is_some() => println!("{}", "Goal cleared.".bold()),
            None => println!("{}", "No goal set; /goal <condition> sets one.".bold()),
        }
        println!();
        self.note_goal(condition);
        Ok(())
    }

    /// The host says this is the thread's goal.
    fn note_goal(&mut self, goal: Option<String>) {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .goal = goal.clone();
        self.goal = goal;
    }

    async fn switch_model(&mut self, reference: Option<String>) -> Result<()> {
        let reference = match reference {
            Some(reference) => reference,
            None => {
                println!(
                    "{} {}",
                    "Using".bold(),
                    palette().name.paint(&self.options.model)
                );
                match self.pick_model().await? {
                    Some(reference) => reference,
                    None => return Ok(()),
                }
            }
        };
        self.use_model(&reference, true).await
    }

    /// Uses `reference` from the next message, saving it to the config when
    /// `save` says so.
    async fn use_model(&mut self, reference: &str, save: bool) -> Result<()> {
        let model = self.backend.model(reference).await?;
        self.options.model = model.reference;
        self.window = model.context_window;
        self.show_status(None, None);
        println!("{} {}", "Using".bold(), palette().name.paint(reference));
        match save {
            true => self.save(Setting::Model(reference)),
            false => println!(),
        }
        Ok(())
    }

    /// Lists the host's models afresh, with their details and why any
    /// vendor's could not be listed, to pick one; `None` when none is picked.
    async fn pick_model(&mut self) -> Result<Option<String>> {
        let listing = self.backend.models().await?;
        for problem in &listing.problems {
            render::notice(&format!("not listed: {problem}"));
        }
        let models = listing.models;
        mentions::lock(&self.index).models = models.clone();
        if models.is_empty() {
            println!(
                "{}\n",
                "No models: set a vendor's API key, run `hey --login copilot` or start Ollama."
                    .bold()
            );
            return Ok(None);
        }
        let current = &self.options.model;
        let index = models
            .iter()
            .position(|model| &model.reference == current)
            .unwrap_or(0);
        let picked = ui::pick("Select a model", &models::rows(&models, current), index)?;
        Ok(picked
            .and_then(|index| models.into_iter().nth(index))
            .map(|model| model.reference))
    }

    /// Shows the host the agent runs on and picks from the known ones, or
    /// switches to `name`. The conversation stays on the host it was on, so
    /// a new one starts on the other.
    async fn switch_host(&mut self, name: Option<String>, editor: &mut Editor) -> Result<()> {
        let hosts = known_hosts(self.config_path.as_deref());
        let current = self.backend.remote().unwrap_or(LOCAL).to_owned();
        let name = match name {
            Some(name) => name,
            None => {
                println!("{} {}", "Host".bold(), palette().name.paint(&current));
                let rows: Vec<String> = hosts
                    .iter()
                    .map(|host| match *host == current {
                        true => format!("✓ {host}"),
                        false => format!("  {host}"),
                    })
                    .collect();
                let index = hosts.iter().position(|host| *host == current).unwrap_or(0);
                match ui::pick("Select a host", &rows, index)? {
                    Some(index) => hosts.get(index).cloned().unwrap_or_default(),
                    None => return Ok(()),
                }
            }
        };
        if name == current {
            println!("{} {}\n", "Already on".bold(), palette().name.paint(&name));
            return Ok(());
        }
        if !hosts.contains(&name) {
            render::error(&format!("no host `{name}`; known: {}", hosts.join(", ")));
            return Ok(());
        }
        if self.current.is_some() {
            render::notice("an answer is in progress; wait for it or stop it first");
            return Ok(());
        }
        let config = Config::load(self.config_path.as_deref())?;
        let remote = (name != LOCAL).then_some(name.as_str());
        let backend = crate::connect(remote, &config, self.config_path.as_deref()).await?;
        let defaults = backend.defaults().await?;
        let model = backend.model(&defaults.model).await?;
        self.backend = backend;
        editor.set_project(None);
        self.watch.listen_to(self.backend.clone());
        crate::focus::follow(self.backend.clone());
        models::fetch(self.backend.clone(), self.index.clone());
        self.options.model = model.reference;
        self.options.thinking = defaults.thinking;
        self.window = model.context_window;
        self.set_thread(SessionId::new());
        self.indexed = None;
        println!(
            "{} {}\n{}\n",
            "Now on".bold(),
            palette().name.paint(&name),
            "Started a new conversation; conversations stay on the host they began on.".bold()
        );
        Ok(())
    }

    fn set_thinking(&mut self, level: Option<String>) -> Result<()> {
        let level = match level {
            Some(level) => level,
            None => {
                let choices = thinking_choices();
                let current = self
                    .options
                    .thinking
                    .map_or(DEFAULT_THINKING, Thinking::as_str);
                let index = choices
                    .iter()
                    .position(|choice| choice == current)
                    .unwrap_or(0);
                match ui::pick("Thinking", &choices, index)? {
                    Some(index) => choices.into_iter().nth(index).unwrap_or_default(),
                    None => return Ok(()),
                }
            }
        };
        let thinking = match level.as_str() {
            DEFAULT_THINKING => None,
            level => Some(level.parse::<Thinking>().map_err(anyhow::Error::msg)?),
        };
        self.use_thinking(thinking, true);
        Ok(())
    }

    /// Thinks `thinking` from the next message, saving it to the config when
    /// `save` says so.
    fn use_thinking(&mut self, thinking: Option<Thinking>, save: bool) {
        self.options.thinking = thinking;
        let described = thinking.map_or("the model's default", Thinking::as_str);
        println!("{} {}", "Thinking:".bold(), palette().name.paint(described));
        match save {
            true => self.save(Setting::Thinking(thinking)),
            false => println!(),
        }
    }

    fn switch_theme(&mut self, theme: Option<String>, editor: &mut Editor) -> Result<()> {
        let theme = match theme {
            Some(theme) => theme,
            None => match theme_picker::pick()? {
                Some(theme) => theme,
                None => return Ok(()),
            },
        };
        self.use_theme(&theme, true, editor)
    }

    /// Highlights with `theme`, saving it to the config when `save` says so.
    fn use_theme(&mut self, theme: &str, save: bool, editor: &mut Editor) -> Result<()> {
        render::set_theme(Theme::load(theme)?);
        editor.restyle();
        self.style.highlight = true;
        let mut sample = Reply::new(&self.style);
        sample.text(theme_picker::SAMPLE);
        sample.finish();
        match save {
            true => self.save(Setting::Theme(theme)),
            false => println!(),
        }
        Ok(())
    }

    /// Saves `setting` to the config file so later sessions start with it,
    /// unless a remote host's config decides it, and says which.
    fn save(&self, setting: Setting) {
        match (&self.config_file, self.backend.remote()) {
            (_, Some(remote)) if setting.is_hosts() => {
                render::notice(&format!("for this session; `{remote}` sets the default"))
            }
            (None, _) => render::notice("for this session; there is no config file to save it to"),
            (Some(file), _) => match setting.save(file) {
                Ok(()) => render::notice(&format!("saved to {}", file.display())),
                Err(error) => {
                    render::error(&format!("cannot save it to {}: {error:#}", file.display()))
                }
            },
        }
        println!();
    }

    async fn list_tools(&self) -> Result<()> {
        let tools = self.backend.tools(&self.thread).await?;
        println!();
        for (tool, permission) in tools.permissions {
            let permission = match permission {
                Permission::Allow => "allow".green(),
                Permission::Confirm => "confirm".yellow(),
                Permission::Deny => "deny".red(),
            };
            println!("  {permission:<8} {tool}");
        }
        if !tools.servers.is_empty() {
            println!("\n{}", "MCP servers".bold());
            for server in &tools.servers {
                if server.pending {
                    println!("  {} {} (connecting…)", "●".yellow(), server.name);
                    continue;
                }
                match &server.tools {
                    Ok(count) => {
                        let deferred = if server.deferred { ", deferred" } else { "" };
                        println!(
                            "  {} {} ({count} tools{deferred})",
                            "●".green(),
                            server.name
                        )
                    }
                    Err(error) => println!("  {} {}: {error}", "●".red(), server.name),
                }
            }
        }
        println!();
        Ok(())
    }

    /// The kinds of subagent the host's agent may start, and why any were
    /// not loaded.
    async fn list_agents(&self) -> Result<()> {
        let found = self.backend.agents().await?;
        let palette = palette();
        if found.kinds.is_empty() && found.problems.is_empty() {
            println!(
                "\n{}",
                "No agents. An agent is a <name>.md file, in one of:".bold()
            );
            for (source, dir) in &found.roots {
                println!(
                    "  {} {}",
                    dir.display(),
                    palette.muted.paint(source.as_str())
                );
            }
            println!();
            return Ok(());
        }
        println!();
        for kind in &found.kinds {
            let mut note = kind.source.as_str().to_owned();
            if let Some(tools) = &kind.tools {
                note.push_str(&format!(", tools: {}", tools.join(" ")));
            }
            if let Some(model) = &kind.model {
                note.push_str(&format!(", {model}"));
            }
            let room = render::terminal_width().saturating_sub(29 + note.chars().count());
            println!(
                "  {} {} {}",
                palette.name.paint(&format!("{:<24}", kind.name.as_str())),
                render::clip(&kind.description, room),
                palette.muted.paint(&note)
            );
        }
        if !found.problems.is_empty() {
            println!("\n{}", "Not loaded".bold());
            for problem in &found.problems {
                println!("  {} {problem}", "✗".red());
            }
        }
        println!();
        Ok(())
    }

    /// The host's skills, how each is invoked, and why any were not loaded.
    async fn list_skills(&self) -> Result<()> {
        let found = self.all_skills().await?;
        let palette = palette();
        if found.skills.is_empty() && found.problems.is_empty() {
            println!(
                "\n{}",
                "No skills. A skill is a folder holding a SKILL.md, in one of:".bold()
            );
            for (source, dir) in &found.roots {
                println!(
                    "  {} {}",
                    dir.display(),
                    palette.muted.paint(source.as_str())
                );
            }
            println!();
            return Ok(());
        }
        println!();
        let index = mentions::lock(&self.index);
        for skill in &found.skills {
            let invoked = match index.command(skill.name.as_str()) {
                Some(_) => format!("/{}", skill.name),
                None => format!("@{}{}", mention::SKILL, skill.name),
            };
            let who = match skill.invocation {
                Invocation::Auto => "",
                Invocation::Manual => ", only when you invoke it",
            };
            let here = match self.backend.remote() {
                Some(_) if skill_is_local(skill) => " · this machine",
                _ => "",
            };
            let note = format!("{}{here}{who}", skill.source.as_str());
            let room = render::terminal_width().saturating_sub(29 + note.chars().count());
            println!(
                "  {} {} {}",
                palette.name.paint(&format!("{invoked:<24}")),
                render::clip(&skill.description, room),
                palette.muted.paint(&note)
            );
        }
        if !found.problems.is_empty() {
            println!("\n{}", "Not loaded".bold());
            for problem in &found.problems {
                println!("  {} {problem}", "✗".red());
            }
        }
        println!();
        Ok(())
    }

    /// Puts the thread in plan mode or takes it out, on the host.
    async fn set_plan(&mut self, on: bool) {
        match self.backend.set_plan(&self.thread, on).await {
            Ok(()) => self.note_plan(on),
            Err(error) => render::error(&format!("{error:#}")),
        }
    }

    /// The host says the thread is in plan mode, or not.
    fn note_plan(&mut self, on: bool) {
        self.plan = on;
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .plan = on;
    }

    fn show_status(&self, context: Option<u64>, elapsed: Option<Duration>) {
        let mut status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        let began = match elapsed {
            Some(_) => None,
            None => status.began,
        };
        *status = Status {
            plan: self.plan,
            context,
            window: self.window,
            goal: self.goal.clone(),
            began,
            elapsed,
        };
    }
}

/// What `/host` calls this machine.
const LOCAL: &str = "local";

/// How long the first prompt waits for completions from the host.
const FIRST_INDEX: Duration = Duration::from_millis(250);

/// This machine, then each remote the config names.
fn known_hosts(config_path: Option<&std::path::Path>) -> Vec<String> {
    let remotes = Config::load(config_path)
        .map(|config| config.remotes.into_keys().collect::<Vec<_>>())
        .unwrap_or_default();
    std::iter::once(LOCAL.to_owned()).chain(remotes).collect()
}

/// Leaves reasoning to the model, as an unset `thinking` does.
const DEFAULT_THINKING: &str = "default";

/// The next step of the run `current` follows; with none, never.
async fn next(
    current: Option<&mut Current>,
    backend: &Backend,
    thread: &SessionId,
    status: &mut Reporter,
) -> Step {
    match current {
        Some(current) => current.follow.next(backend, thread, status).await,
        None => std::future::pending().await,
    }
}

fn thinking_choices() -> Vec<String> {
    std::iter::once(DEFAULT_THINKING)
        .chain(Thinking::ALL.map(Thinking::as_str))
        .map(str::to_owned)
        .collect()
}

fn help() {
    let palette = palette();
    for (title, names) in GROUPS {
        println!("\n{}", title.bold());
        for spec in names.iter().filter_map(|name| commands::find(name, false)) {
            println!("  {:<22} {}", palette.name.paint(&spec.usage()), spec.about);
        }
    }
    let keys = |title: &str, keys: &[(&str, &str)]| {
        println!("\n{}", title.bold());
        for (keys, about) in keys {
            println!("  {:<22} {about}", palette.name.paint(keys));
        }
    };
    keys(
        "Keys",
        &[
            ("Tab", "Complete"),
            ("Alt+Enter", "New line"),
            ("Ctrl+O", "Write in $EDITOR"),
            ("Ctrl+R", "Search history"),
            ("Ctrl+V", "Attach the clipboard's image"),
            ("Ctrl+X", "Show the full conversation"),
            ("Ctrl+G", "Edit the latest message, discarding its response"),
            ("Ctrl+C", "Stop the answer, or exit"),
            ("Ctrl+D", "Exit"),
        ],
    );
    keys(
        "While hey is answering",
        &[
            ("Enter", "Choose steer, queue or interrupt"),
            ("Ctrl+Q", "Queue"),
            ("Ctrl+S", "Stop and send now"),
            ("Alt+Up", "Manage waiting messages"),
        ],
    );
    for spec in ANSWERING {
        println!("  {:<22} {}", palette.name.paint(&spec.usage()), spec.about);
    }
    println!();
}

/// Whether `skill` was found here rather than on the host: a remote host's
/// skills are not on this machine's disk.
fn skill_is_local(skill: &crate::skills::Skill) -> bool {
    crate::skills::find(&crate::agent::working_directory())
        .get(skill.name.as_str())
        .is_some_and(|mine| mine.dir == skill.dir)
}

/// The most specific registered project containing this terminal's directory.
fn project_in<'a>(
    projects: &'a BTreeMap<String, Project>,
    machine: &str,
    cwd: &Path,
) -> Option<&'a str> {
    projects
        .iter()
        .filter_map(|(name, project)| {
            let root = Path::new(project.locations.get(machine)?);
            (!root.as_os_str().is_empty() && cwd.starts_with(root))
                .then(|| (root.components().count(), name.as_str()))
        })
        .max_by_key(|(depth, _)| *depth)
        .map(|(_, name)| name)
}

#[cfg(test)]
mod tests {
    use axum::{
        Json, Router,
        extract::Path as RoutePath,
        http::StatusCode,
        routing::{get, put},
    };
    use futures::StreamExt;

    use super::*;
    use crate::{client::Client, config::Remote, protocol::Machine, workbench::Workbench};

    #[test]
    fn welcome_shows_the_message_unless_off_or_empty() {
        assert_eq!(welcome(true, "Hey!").as_deref(), Some("\nHey!\n"));
        assert_eq!(
            welcome(true, "Hi\nthere\n").as_deref(),
            Some("\nHi\nthere\n")
        );
        assert_eq!(welcome(true, ""), None);
        assert_eq!(welcome(false, "Hey!"), None);
    }

    #[test]
    fn prompt_project_matches_the_deepest_location_on_this_machine() {
        let at = |machine: &str, path: &str| Project {
            locations: BTreeMap::from([(machine.into(), path.into())]),
            ..Project::default()
        };
        let projects = BTreeMap::from([
            ("parent".into(), at("laptop", "/work/parent")),
            ("subthread".into(), at("laptop", "/work/parent/checkout")),
            ("other".into(), at("host", "/work/parent/checkout/src")),
        ]);
        let here = |cwd| project_in(&projects, "laptop", Path::new(cwd));
        assert_eq!(here("/work/parent/checkout"), Some("subthread"));
        assert_eq!(here("/work/parent/checkout/src"), Some("subthread"));
        assert_eq!(here("/work/parent/checkout-new"), Some("parent"));
        assert_eq!(here("/work/parent-new"), None);
    }

    #[tokio::test]
    async fn goal_command_sets_the_goal_on_the_host_whether_or_not_it_answers() {
        let thread = SessionId::new();
        let received = Arc::new(Mutex::new(Vec::new()));
        let goal = {
            let thread = thread.clone();
            let received = received.clone();
            move |RoutePath(id): RoutePath<SessionId>, Json(goal): Json<Option<String>>| async move {
                assert_eq!(id, thread);
                received.lock().unwrap().push(goal);
                StatusCode::NO_CONTENT
            }
        };
        let app = Router::new()
            .route("/v1/defaults", get(|| async { StatusCode::OK }))
            .route("/v1/threads/{id}/goal", put(goal));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let remote: Remote = toml::from_str(&format!("url = {url:?}\ntoken = 'test'")).unwrap();
        let config = Config::default();
        let workbench = Arc::new(Workbench::new(&config).unwrap());
        let client = Client::connect("test", &remote, Machine::here(None), workbench.lent())
            .await
            .unwrap();
        let style = Style::from(&config.display);
        let Repl {
            mut session,
            mut editor,
        } = Repl::new(Setup {
            backend: Backend::Connected(client, Some(workbench)),
            thread,
            model: ModelInfo {
                reference: "test/model".into(),
                context_window: None,
            },
            thinking: None,
            system_prompt: None,
            style: style.clone(),
            greetings: false,
            welcome_message: String::new(),
            config_file: None,
            editor: config.editor,
            colors: false,
            plan: false,
            config_path: None,
            draft: None,
        })
        .await;
        session
            .execute(Command::Goal(Some("all tests pass".into())), &mut editor)
            .await
            .unwrap();
        assert_eq!(session.goal.as_deref(), Some("all tests pass"));
        session.follow(Follow::new(
            futures::stream::pending().boxed(),
            &style,
            true,
        ));
        session
            .execute(Command::Goal(None), &mut editor)
            .await
            .unwrap();
        assert_eq!(session.goal, None);
        assert_eq!(
            *received.lock().unwrap(),
            [Some("all tests pass".into()), None]
        );
        server.abort();
    }
}
