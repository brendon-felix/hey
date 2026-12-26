/* -------------------------------------------------------------------------- */
/*                              browser/viewer.rs                             */
/* -------------------------------------------------------------------------- */

//! A conversation full-screen, entry by entry, kept up as its run goes on:
//! thinking shows as a preview, tool calls and subagents as a line each,
//! and any of them unfolds. A subagent's card opens its own conversation.

use std::borrow::Cow;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event as Input, EventStream, KeyCode, KeyEvent,
    KeyEventKind, KeyModifiers, MouseEventKind,
};
use futures::{FutureExt, StreamExt};
use textwrap::core::display_width;
use tokio::time::{Instant, MissedTickBehavior, interval};
use yansi::Paint;

use rig_core::message::Message;

use super::entries::Transcript;
use super::{Note, SPINNER};
use crate::backend::{ActivityStream, Backend, Events};
use crate::focus;
use crate::protocol::{Activities, AgentId, ApprovalId, Event, RunId, ThreadStatus};
use crate::render::{Style, palette};
use crate::sessions::{SessionId, ThreadOrigin};
use crate::transcript;
use crate::ui::Screen;

const FRAME: Duration = Duration::from_millis(80);
/// How often a subagent's conversation is fetched again while it changes.
const AGENT_REFRESH: Duration = Duration::from_millis(300);
/// Events taken in before the screen is drawn again, so a run's replay
/// shows at once rather than an event a frame.
const BATCH: usize = 2000;
/// Rows above and below the conversation: the title and the keys.
const CHROME: usize = 2;
/// Messages of the thread loaded when it opens, and with each step back.
const WINDOW: usize = 80;
/// Messages loaded at most, before the far end unloads.
const MAX_LOADED: usize = WINDOW * 3;
/// Entries nearer the view than this stay loaded; load more nearer than it.
const KEEP_NEAR: usize = 20;

/// Rows a step of the mouse wheel or trackpad scrolls, as a terminal's own
/// scrollback moves for each it reports.
const WHEEL_ROWS: isize = 1;

/// How the viewer was closed.
pub enum Closed {
    Back,
    /// To continue the conversation in this terminal.
    Open,
    /// To continue in `thread`, a fork or this thread taken back, with
    /// `draft` put in the input to edit and send.
    Continue {
        thread: SessionId,
        draft: Option<String>,
    },
}

/// Shows `thread`, titled `title`, full-screen until closed: opened on its
/// subagent `agent` if named, its latest prompt if editing, and otherwise
/// on the latest turn's activity when there is any.
pub async fn view(
    backend: &Backend,
    thread: &SessionId,
    title: &str,
    agent: Option<AgentId>,
    edit: bool,
    style: &Style,
    outline_edit: crate::config::OutlineEdit,
) -> Result<Closed> {
    super::ensure_terminal("the conversation viewer")?;
    let mut viewer = Viewer::new(backend, thread, title, style, false, outline_edit).await?;
    if let Some(agent) = agent {
        viewer.open_agent(agent).await;
    }
    viewer.editing = edit;
    viewer.focusing_activity = !edit && viewer.pages.len() == 1;
    let _screen = Screen::enter()?;
    viewer.run(&mut EventStream::new()).await
}

/// Shows `thread` on a screen already entered, reading keys from `input`;
/// `o` asks for it to be opened in the session.
pub(super) async fn show(
    backend: &Backend,
    thread: &SessionId,
    title: &str,
    style: &Style,
    input: &mut EventStream,
    outline_edit: crate::config::OutlineEdit,
) -> Result<Closed> {
    let mut viewer = Viewer::new(backend, thread, title, style, true, outline_edit).await?;
    viewer.run(input).await
}

struct Viewer<'a> {
    backend: &'a Backend,
    thread: SessionId,
    title: String,
    origin: ThreadOrigin,
    last_message_at: Option<u64>,
    style: Style,
    /// Whether `o` opens the conversation in the session.
    openable: bool,
    /// The thread, then the subagents opened from it, the last shown.
    pages: Vec<Page>,
    /// The thread's run, while one goes on.
    run: Option<Events>,
    /// The thread's latest run known, to tell when another starts.
    last_run: Option<RunId>,
    activity: Option<ActivityStream>,
    asking: HashSet<ApprovalId>,
    fetched: Instant,
    note: Option<Note>,
    frame: usize,
    /// As last drawn, for keys to move through. Retained between frames.
    layout: Layout,
    layout_page: usize,
    painted: Vec<String>,
    outline_edit: crate::config::OutlineEdit,
    /// Opened to pick a prompt to edit: the first draw selects the latest.
    editing: bool,
    /// The direct outline opens the latest activity once replay reaches it.
    focusing_activity: bool,
    /// The first key of a two-key motion, as vim's `z` and `g`.
    pending: Option<char>,
    /// Whether the list of keys covers the conversation.
    help: bool,
}

struct Page {
    /// The saved messages of the thread, of which only those from `start`
    /// are in `transcript`: more load as the view nears its top, and the
    /// far end unloads as it moves on. Empty for a subagent.
    messages: Vec<Message>,
    start: usize,
    subject: Subject,
    transcript: Transcript,
    layout_dirty: bool,
    place: Place,
    /// Whether what is shown may be behind what the host has.
    stale: bool,
}

enum Subject {
    Thread,
    Agent {
        agent: AgentId,
        label: String,
        working: bool,
    },
}

/// Something the tree shows, which stays itself as others open and close.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Node {
    /// An entry of the transcript, by its index.
    Entry(usize),
    /// The response starting at this entry, as a line of what it did, and
    /// when closed, the end of its reply.
    Response(usize),
}

impl Node {
    /// The entry it is, or starts at.
    fn entry(self) -> usize {
        match self {
            Node::Entry(at) | Node::Response(at) => at,
        }
    }

    fn shifted(self, by: isize) -> Self {
        let at = self.entry().saturating_add_signed(by);
        match self {
            Node::Entry(_) => Node::Entry(at),
            Node::Response(_) => Node::Response(at),
        }
    }
}

/// Where the view is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// At the end, following what is added.
    Latest,
    /// On a node, with the view's first row.
    At { selected: Node, top: usize },
    /// On a node, with the view moved from `top` only as far as needed to
    /// show it, or its first rows when it is taller than the view.
    Fit { selected: Node, top: usize },
    /// After unfolding, fit the visible subtree, not just its header.
    Opened { selected: Node, top: usize },
    /// On a node kept at the same row of the screen, `row` below the view's
    /// top, as far as it then shows; as what is around it opens, closes or
    /// wraps anew.
    Anchor { selected: Node, row: isize },
    /// On a node, with the view brought to its first row.
    Reveal(Node),
}

/// A node as shown, under the item it belongs to.
struct Item {
    node: Node,
    parent: Option<usize>,
    /// The entries of the response it is or is part of.
    response: Option<Range<usize>>,
}

/// A row as shown. Its text is shared with the entry it was drawn for, so
/// laying out a long page again copies none of it.
#[derive(Clone, Default)]
struct Row {
    indent: &'static str,
    text: Arc<str>,
}

impl From<Arc<str>> for Row {
    fn from(text: Arc<str>) -> Self {
        Self { indent: "", text }
    }
}

impl From<String> for Row {
    fn from(text: String) -> Self {
        Arc::<str>::from(text).into()
    }
}

/// Rows of the page shown, and the rows each item takes.
#[derive(Default)]
struct Layout {
    rows: Vec<Row>,
    spans: Vec<Range<usize>>,
    items: Vec<Item>,
    /// Rows whose first glyph animates, kept in row order.
    animated: Vec<usize>,
    width: usize,
    /// Rows the view has room for.
    height: usize,
}

impl Layout {
    /// Wrapping and formatting do not depend on the selection, scroll, height,
    /// or animation frame. Only content, folds, or a new width need a rebuild.
    fn refresh(&mut self, page: &mut Page, width: usize, style: &Style) {
        if std::mem::take(&mut page.layout_dirty) || self.width != width {
            *self = layout(&mut page.transcript, width, style);
        }
    }

    fn row(&self, index: usize, spinner: &str) -> Cow<'_, str> {
        let row = &self.rows[index];
        if spinner != SPINNER[0] && self.animated.binary_search(&index).is_ok() {
            Cow::Owned(row.indent.to_owned() + &row.text.replacen(SPINNER[0], spinner, 1))
        } else if row.indent.is_empty() {
            Cow::Borrowed(&row.text)
        } else {
            Cow::Owned(format!("{}{}", row.indent, row.text))
        }
    }

    fn bottom(&self) -> usize {
        self.rows.len().saturating_sub(self.height)
    }

    /// Keep a visible selection in view without scrolling its other rows in.
    fn keep_visible(&self, item: usize, top: usize) -> usize {
        let span = &self.spans[item];
        let top = if span.end <= top {
            span.end.saturating_sub(1)
        } else if span.start >= top.saturating_add(self.height) {
            (span.start + 1).saturating_sub(self.height)
        } else {
            top
        };
        top.min(self.bottom())
    }

    /// The item the row `row` is in, or the first after it.
    fn entry_at(&self, row: usize) -> Option<usize> {
        Some(
            self.spans
                .partition_point(|span| span.end <= row)
                .min(self.spans.len().checked_sub(1)?),
        )
    }

    /// The item showing `node`, or when it is hidden in a closed response,
    /// the response.
    fn find(&self, node: Node) -> Option<usize> {
        let end = self
            .items
            .partition_point(|item| item.node.entry() <= node.entry());
        let last = end.checked_sub(1)?;
        // An open response and its first part share an entry index, with
        // the response first. Otherwise fall back to the last earlier node.
        if matches!(node, Node::Response(_))
            && let Some(previous) = last.checked_sub(1)
            && self.items[previous].node == node
        {
            Some(previous)
        } else {
            Some(last)
        }
    }

    /// The rows of `item` and of what shows under it.
    fn extent(&self, item: usize) -> Range<usize> {
        let end = (item + 1..self.items.len())
            .take_while(|&child| self.items[child].parent == Some(item))
            .last()
            .map_or(self.spans[item].end, |child| self.spans[child].end);
        self.spans[item].start..end
    }

    fn push(
        &mut self,
        node: Node,
        parent: Option<usize>,
        response: Option<Range<usize>>,
        start: usize,
    ) {
        self.items.push(Item {
            node,
            parent,
            response,
        });
        self.spans.push(start..self.rows.len());
    }
}

impl<'a> Viewer<'a> {
    async fn new(
        backend: &'a Backend,
        thread: &SessionId,
        title: &str,
        style: &Style,
        openable: bool,
        outline_edit: crate::config::OutlineEdit,
    ) -> Result<Self> {
        let mut activity = backend.activity().await.ok();
        let baseline = match &mut activity {
            Some(activity) => tokio::time::timeout(Duration::from_secs(2), activity.next())
                .await
                .ok()
                .flatten(),
            None => None,
        };
        let last_run = baseline
            .and_then(Result::ok)
            .and_then(|activities| activities.get(thread).and_then(|activity| activity.run));
        let mut viewer = Self {
            backend,
            thread: thread.clone(),
            title: title.to_owned(),
            origin: ThreadOrigin::Unknown,
            last_message_at: None,
            style: style.clone(),
            openable,
            pages: vec![Page::new(Subject::Thread)],
            run: None,
            last_run,
            activity,
            asking: HashSet::new(),
            fetched: Instant::now(),
            note: None,
            frame: 0,
            layout: Layout::default(),
            layout_page: 0,
            painted: Vec::new(),
            outline_edit,
            editing: false,
            focusing_activity: false,
            pending: None,
            help: false,
        };
        viewer.reload().await?;
        Ok(viewer)
    }

    async fn run(&mut self, input: &mut EventStream) -> Result<Closed> {
        let _mouse = Mouse::capture();
        let _shown = focus::Showing::new(Some(self.thread.clone()));
        let mut wheel = 0isize;
        let mut frames = interval(FRAME);
        frames.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut scrolling = interval(Duration::from_millis(16));
        scrolling.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            // What a run streams shows with the next frame, so a reply is
            // not laid out again for every token.
            let redraw = tokio::select! {
                _ = scrolling.tick(), if wheel != 0 => {
                    self.scroll(std::mem::take(&mut wheel));
                    true
                }
                _ = frames.tick() => {
                    self.frame = self.frame.wrapping_add(1);
                    self.refresh_due().await;
                    true
                }
                received = next(&mut self.run) => {
                    self.follow(received).await;
                    false
                }
                activities = next(&mut self.activity) => {
                    self.watched(activities).await;
                    true
                }
                input = input.next() => match input.inspect(super::note_focus) {
                    Some(Ok(Input::Key(key))) if key.kind != KeyEventKind::Release => {
                        self.focusing_activity = false;
                        self.scroll(std::mem::take(&mut wheel));
                        if let Some(closed) = self.key(key).await {
                            return Ok(closed);
                        }
                        true
                    }
                    Some(Ok(Input::Mouse(mouse))) => match mouse.kind {
                        MouseEventKind::ScrollDown => {
                            self.focusing_activity = false;
                            wheel = wheel.saturating_add(WHEEL_ROWS);
                            false
                        }
                        MouseEventKind::ScrollUp => {
                            self.focusing_activity = false;
                            wheel = wheel.saturating_sub(WHEEL_ROWS);
                            false
                        }
                        _ => false,
                    },
                    Some(Ok(_)) => {
                        Vec::clear(&mut self.painted);
                        true
                    }
                    Some(Err(error)) => return Err(error.into()),
                    None => return Ok(Closed::Back),
                },
            };
            if redraw {
                self.draw()?;
            }
        }
    }

    /// Opens the thread again, as it is now, keeping what was unfolded.
    async fn reload(&mut self) -> Result<()> {
        let opened = self.backend.view(&self.thread).await?;
        self.origin = opened.snapshot.origin;
        self.last_message_at = opened.snapshot.last_message_at;
        let messages = opened.snapshot.messages;
        let root = &mut self.pages[0];
        // The window stays where it was while the thread only grew.
        let kept = root.start > 0 && messages.len() >= root.messages.len();
        root.start = match kept {
            true => root.start,
            false => transcript::horizon(&messages, WINDOW),
        };
        root.messages = messages;
        let mut transcript = root.saved(root.start..root.messages.len());
        if let Some(running) = &opened.snapshot.running {
            transcript.user(&running.prompt);
        }
        transcript.unfold_as(&mut root.transcript);
        *root.transcript_mut() = transcript;
        self.run = opened.events;
        HashSet::clear(&mut self.asking);
        if self.run.is_none() {
            self.viewed().await;
        }
        Ok(())
    }

    /// Takes in what the run did, and whatever else has arrived since.
    async fn follow(&mut self, received: Option<Result<Event>>) {
        let mut received = Some(received);
        for _ in 0..BATCH {
            let Some(next) = received.take() else {
                break;
            };
            self.take(next);
            received = self.run.as_mut().and_then(|run| run.next().now_or_never());
        }
        if self.run.is_none() {
            self.pages[0].transcript_mut().settle();
            self.viewed().await;
        }
    }

    fn take(&mut self, received: Option<Result<Event>>) {
        let event = match received {
            Some(Ok(event)) => event,
            Some(Err(error)) => {
                self.note = Some(Note::failed(error.context("stopped following the answer")));
                self.run = None;
                return;
            }
            None => {
                self.run = None;
                return;
            }
        };
        match &event {
            Event::Began { run, .. } => self.last_run = Some(*run),
            Event::Approval { id, .. } => _ = self.asking.insert(*id),
            Event::Decided { id } => _ = self.asking.remove(id),
            Event::AgentStarted { agent, .. }
            | Event::Agent { agent, .. }
            | Event::AgentEnded { agent, .. } => self.stale_agents(Some(agent)),
            Event::End {
                last_message_at, ..
            } => {
                self.last_message_at = *last_message_at;
                HashSet::clear(&mut self.asking);
                self.run = None;
                self.stale_agents(None);
            }
            _ => {}
        }
        self.pages[0].transcript_mut().advance(&event);
    }

    /// Marks the pages of subagent `agent`, or of every subagent, as behind.
    fn stale_agents(&mut self, agent: Option<&AgentId>) {
        for page in &mut self.pages {
            if let Subject::Agent { agent: shown, .. } = &page.subject
                && agent.is_none_or(|agent| agent == shown)
            {
                page.stale = true;
            }
        }
    }

    /// Follows a run of the thread that started while none was followed.
    async fn watched(&mut self, activities: Option<Result<Activities>>) {
        let Some(Ok(activities)) = activities else {
            self.activity = None;
            return;
        };
        let Some(activity) = activities.get(&self.thread) else {
            return;
        };
        let running = matches!(
            activity.status,
            ThreadStatus::Running | ThreadStatus::Asking
        );
        if self.run.is_some()
            || activity.run.is_none()
            || (activity.run == self.last_run && !running)
        {
            return;
        }
        self.last_run = activity.run;
        if let Err(error) = self.reload().await {
            self.note = Some(Note::failed(error));
        }
        self.stale_agents(None);
    }

    async fn refresh_due(&mut self) {
        let due = self.fetched.elapsed() >= AGENT_REFRESH;
        if let Some(page) = self.pages.last()
            && page.stale
            && due
            && let Subject::Agent { agent, .. } = &page.subject
        {
            let agent = agent.clone();
            self.refresh_agent(&agent).await;
        }
    }

    /// Fetches subagent `agent`'s conversation for the page shown.
    async fn refresh_agent(&mut self, agent: &AgentId) {
        self.fetched = Instant::now();
        let fetched = self.backend.subagent(&self.thread, agent).await;
        let Some(page) = self.pages.last_mut() else {
            return;
        };
        page.stale = false;
        let snapshot = match fetched.and_then(|snapshot| {
            snapshot
                .context("the host no longer has this subagent: it keeps them until it restarts")
        }) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.note = Some(Note::failed(error));
                return;
            }
        };
        let mut transcript = Transcript::saved(&snapshot.messages);
        if let Some(working) = &snapshot.working {
            transcript.user(&working.message);
            working
                .steps
                .iter()
                .for_each(|step| transcript.advance(step));
        }
        transcript.unfold_as(&mut page.transcript);
        *page.transcript_mut() = transcript;
        page.subject = Subject::Agent {
            agent: agent.clone(),
            label: snapshot.label,
            working: snapshot.working.is_some(),
        };
    }

    async fn open_agent(&mut self, agent: AgentId) {
        self.pages.push(Page::new(Subject::Agent {
            label: agent.to_string(),
            agent: agent.clone(),
            working: false,
        }));
        self.refresh_agent(&agent).await;
    }

    async fn viewed(&mut self) {
        // The host takes it as read once the terminal has the focus again.
        if focus::away() {
            return;
        }
        if let Err(error) = self.backend.viewed(&self.thread).await {
            self.note = Some(Note::failed(error.context("still marked as new")));
        }
    }
}

mod tree;

impl Page {
    /// Opens the latest response's activity, leaving each tool's body folded.
    fn focus_activity(&mut self, running: bool) -> bool {
        let Some((start, at)) = self.transcript.latest_activity(running) else {
            return false;
        };
        if let Some(entry) = self.transcript_mut().entry(start) {
            entry.set_group_open(true);
        }
        self.place = Place::Reveal(Node::Entry(at));
        true
    }

    /// Mutating the transcript or its folds invalidates the rendered layout.
    fn transcript_mut(&mut self) -> &mut Transcript {
        self.layout_dirty = true;
        &mut self.transcript
    }

    /// The page's saved messages in `range`, each entry knowing which of
    /// them it came from.
    fn saved(&self, range: Range<usize>) -> Transcript {
        let start = range.start;
        let mut transcript = Transcript::saved(&self.messages[range]);
        transcript.offset(start);
        transcript
    }

    /// Loads the messages before those shown, `more` of them, or all.
    fn load_earlier(&mut self, more: Option<usize>) {
        if self.start == 0 {
            return;
        }
        let to = match more {
            Some(more) => {
                transcript::earlier(&self.messages, self.start.saturating_sub(more), more)
            }
            None => 0,
        };
        if to >= self.start {
            return;
        }
        let earlier = self.saved(to..self.start);
        let added = earlier.len();
        self.transcript_mut().prepend(earlier);
        self.start = to;
        self.shift(added as isize);
    }

    /// Unloads the oldest messages while the view is far from them.
    fn unload_far(&mut self, selected: usize) {
        let loaded = self.messages.len() - self.start;
        if loaded <= MAX_LOADED {
            return;
        }
        let to = transcript::earlier(&self.messages, self.start + WINDOW, WINDOW);
        if to <= self.start {
            return;
        }
        // This runs with every frame, so it reads where entries came from
        // rather than building the messages' entries again.
        let Some(dropped) = self.transcript.first_from(to) else {
            return;
        };
        if selected < dropped + KEEP_NEAR {
            return;
        }
        self.transcript_mut().drop_front(dropped);
        self.start = to;
        self.shift(-(dropped as isize));
    }

    /// Keeps the view on its entry after `by` entries came or went before it.
    fn shift(&mut self, by: isize) {
        self.place = match self.place {
            Place::Latest => Place::Latest,
            Place::Anchor { selected, row } => Place::Anchor {
                selected: selected.shifted(by),
                row,
            },
            Place::At { selected, .. }
            | Place::Fit { selected, .. }
            | Place::Opened { selected, .. }
            | Place::Reveal(selected) => Place::Reveal(selected.shifted(by)),
        };
    }

    fn new(subject: Subject) -> Self {
        Self {
            messages: Vec::new(),
            start: 0,
            subject,
            transcript: Transcript::default(),
            layout_dirty: true,
            place: Place::Latest,
            stale: true,
        }
    }
}

/// The next item of `stream`; with none, never.
async fn next<T>(stream: &mut Option<futures::stream::BoxStream<'static, T>>) -> Option<T> {
    match stream {
        Some(stream) => stream.next().await,
        None => std::future::pending().await,
    }
}

/// Rows of a closed response's reply it previews: the end of it.
const PREVIEW_ROWS: usize = 6;

/// `transcript`'s rows as a tree, `width` columns wide: each user message,
/// then the response to it, a line of what it did over either the end of its
/// reply (closed) or each of its parts (open). A blank row comes between
/// what the user said and the responses, and around tall parts.
fn layout(transcript: &mut Transcript, width: usize, style: &Style) -> Layout {
    let mut layout = Layout {
        width,
        ..Layout::default()
    };
    let spinner = SPINNER[0];
    // Leave room on the right so replies read like a conversation, not a
    // report filling the whole screen. Expanded details keep the full width.
    let reply_width = (width * 4 / 5).clamp(width.min(32), 100);
    let responses = transcript.responses();
    let mut next = responses.iter().peekable();
    let mut at = 0;
    let count = transcript.len();
    while at < count {
        let response = next.peek().filter(|range| range.start == at).cloned();
        let Some(range) = response else {
            // A user message, or what stands outside any response.
            if !layout.rows.is_empty() {
                layout.rows.push(Row::default());
            }
            let start = layout.rows.len();
            if let Some(entry) = transcript.entry(at) {
                match entry.user_text() {
                    Some(text) if width >= 12 => layout
                        .rows
                        .extend(user_card(text, width).into_iter().map(Row::from)),
                    _ => {
                        if entry.animated_header() {
                            layout.animated.push(start);
                        }
                        layout
                            .rows
                            .extend(entry.rows(width, style, spinner).into_iter().map(Row::from));
                    }
                }
            }
            layout.push(Node::Entry(at), None, None, start);
            at += 1;
            continue;
        };
        next.next();
        if !layout.rows.is_empty() {
            layout.rows.push(Row::default());
        }
        let open = transcript
            .entry(range.start)
            .is_some_and(|entry| entry.group_open());
        let busy = transcript.busy(range.clone());
        let start = layout.rows.len();
        if busy {
            layout.animated.push(start);
        }
        let line = response_line(
            transcript,
            range.clone(),
            open,
            busy,
            spinner,
            if open { width } else { reply_width },
        );
        layout.rows.push(line.into());
        if !open
            && let Some(reply) = transcript.last_reply(range.clone())
            && let Some(entry) = transcript.entry(reply)
        {
            let mut rows = entry.rows(reply_width.saturating_sub(2), style, spinner);
            while rows.last().is_some_and(|row| row.trim().is_empty()) {
                rows.pop();
            }
            let hidden = rows.len().saturating_sub(PREVIEW_ROWS);
            if hidden > 0 {
                let more = format!(
                    "{} {}",
                    palette().muted.paint("│"),
                    palette().muted.paint("…").italic()
                );
                layout.rows.push(more.into());
            }
            layout.rows.extend(
                rows[hidden..]
                    .iter()
                    .map(|row| Row::from(format!("{} {row}", palette().muted.paint("│")))),
            );
        }
        let parent = layout.items.len();
        layout.push(
            Node::Response(range.start),
            None,
            Some(range.clone()),
            start,
        );
        if open {
            let mut previous_compact = true;
            for part in range.clone() {
                let Some(entry) = transcript.entry(part) else {
                    continue;
                };
                let compact = entry.compact();
                if !(previous_compact && compact) {
                    layout.rows.push(Row::default());
                }
                let start = layout.rows.len();
                if entry.animated_header() {
                    layout.animated.push(start);
                }
                layout.rows.extend(
                    entry
                        .rows(width.saturating_sub(2), style, spinner)
                        .into_iter()
                        .map(|text| Row { indent: "  ", text }),
                );
                layout.push(Node::Entry(part), Some(parent), Some(range.clone()), start);
                previous_compact = compact;
            }
        }
        at = range.end;
    }
    layout
}

/// A right-aligned chat card, only as wide as its text needs to be.
fn user_card(text: &str, width: usize) -> Vec<String> {
    let limit = (width * 7 / 10).clamp(8, 76);
    let rows = crate::render::wrapped(text.trim(), limit - 4);
    let content = rows
        .iter()
        .map(|row| display_width(row))
        .max()
        .unwrap_or(0)
        .max(5);
    let indent = " ".repeat(width.saturating_sub(content + 4));
    let palette = palette();
    let top = format!("╭─ You {}╮", "─".repeat(content - 4));
    let mut card = vec![format!("{indent}{}", palette.accent.paint(&top))];
    for row in rows {
        let padding = " ".repeat(content.saturating_sub(display_width(&row)));
        card.push(format!(
            "{indent}{} {}{padding} {}",
            palette.muted.paint("│"),
            palette.input.paint(&row),
            palette.muted.paint("│"),
        ));
    }
    let bottom = format!("╰{}╯", "─".repeat(content + 2));
    card.push(format!("{indent}{}", palette.muted.paint(&bottom)));
    card
}

/// The line a response shows over its reply or parts: open or closed, what
/// it did, and whether it still goes on.
fn response_line(
    transcript: &Transcript,
    range: Range<usize>,
    open: bool,
    busy: bool,
    spinner: &str,
    width: usize,
) -> String {
    let palette = palette();
    let arrow = match open {
        true => "▾",
        false => "▸",
    };
    let tally = transcript.tally(range);
    let said = match (tally.is_empty(), busy) {
        (true, true) => "Answering".to_owned(),
        (true, false) => "Answered".to_owned(),
        (false, _) => tally,
    };
    let lead = match busy {
        true => palette.accent.paint(spinner).to_string(),
        false => palette.name.paint(arrow).to_string(),
    };
    let text = clip_text(&said, width.saturating_sub(2));
    format!("{lead} {}", palette.muted.paint(&text))
}

/// `text` cut to `width` columns, with an ellipsis when cut.
fn clip_text(text: &str, width: usize) -> String {
    if display_width(text) <= width {
        return text.to_owned();
    }
    let mut kept = String::new();
    for c in text.chars() {
        if display_width(&kept) + display_width(c.encode_utf8(&mut [0; 4])) + 1 > width {
            break;
        }
        kept.push(c);
    }
    kept.push('…');
    kept
}

/// The mouse's wheel and trackpad reported as scroll events while it lives,
/// rather than turned into arrow keys by the terminal.
struct Mouse;

impl Mouse {
    fn capture() -> Self {
        // Suspend alternate-scroll (wheel-to-arrow translation) while we
        // consume wheel reports. Save/restore the terminal's prior mode.
        #[cfg(not(windows))]
        let _ = crossterm::execute!(
            std::io::stdout(),
            crossterm::style::Print("\x1b[?1007s\x1b[?1007l")
        );
        _ = crossterm::execute!(std::io::stdout(), EnableMouseCapture);
        Self
    }
}

impl Drop for Mouse {
    fn drop(&mut self) {
        _ = crossterm::execute!(std::io::stdout(), DisableMouseCapture);
        #[cfg(not(windows))]
        let _ = crossterm::execute!(std::io::stdout(), crossterm::style::Print("\x1b[?1007r"));
    }
}

/// `row` cut to `width` columns, its colour codes kept, so none wraps.
fn clipped(row: &str, width: usize) -> String {
    let mut kept = String::new();
    let mut used = 0;
    let mut chars = row.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            kept.push(c);
            for next in chars.by_ref() {
                kept.push(next);
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        let c = if c.is_control() { ' ' } else { c };
        let taken = display_width(c.encode_utf8(&mut [0; 4]));
        if used + taken > width {
            kept.push_str("\u{1b}[0m");
            break;
        }
        used += taken;
        kept.push(c);
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Event;
    use rig_core::message::{CallId, ToolName, ToolResult, ToolResultContent};

    impl Layout {
        fn text(&self) -> String {
            let rows: Vec<_> = (0..self.rows.len())
                .map(|row| self.row(row, SPINNER[0]))
                .collect();
            rows.join("\n")
        }
    }

    fn style() -> Style {
        Style {
            highlight: false,
            wrap: None,
            thinking_output: crate::config::Output::Preview,
            tool_output: crate::config::Output::Preview,
            subagent_output: crate::config::Output::Preview,
            diff_layout: crate::config::DiffLayout::Unified,
            preview_after: Duration::ZERO,
            notify_after: None,
        }
    }

    /// Two turns: a question, then a response that thinks, reads a file,
    /// edits it and replies.
    fn transcript() -> Transcript {
        let mut transcript = Transcript::default();
        for turn in ["first", "second"] {
            transcript.user(turn);
            transcript.advance(&Event::Reasoning { text: "hmm".into() });
            transcript.advance(&Event::Thought {
                duration: Duration::from_secs(1),
            });
            for (name, path) in [("read", "a.rs"), ("edit", "a.rs")] {
                transcript.advance(&Event::ToolCall {
                    name: name.into(),
                    args: format!(r#"{{"path":"{path}"}}"#),
                    machine: None,
                    call: None,
                });
            }
            transcript.advance(&Event::Text {
                text: format!("done with {turn}"),
            });
            transcript.advance(&Event::PartEnd);
        }
        transcript.settle();
        transcript
    }

    #[test]
    fn direct_outline_opens_the_latest_activity_without_expanding_its_body() {
        let mut page = Page::new(Subject::Thread);
        page.transcript = transcript();
        assert!(page.focus_activity(false));
        assert_eq!(page.place, Place::Reveal(Node::Entry(7)));
        assert!(!page.transcript.get(1).unwrap().group_open());
        assert!(page.transcript.get(6).unwrap().group_open());
        assert!(!page.transcript.get(7).unwrap().expanded());

        page.transcript.user("still waiting for the replay");
        assert!(!page.focus_activity(true));
        page.transcript
            .advance(&Event::Reasoning { text: "hmm".into() });
        assert!(!page.focus_activity(true));
        let call = CallId::from_wire("test");
        for (name, id) in [
            ("read", None),
            ("shell", Some(call.clone())),
            ("read", None),
        ] {
            page.transcript.advance(&Event::ToolCall {
                name: name.into(),
                args: "{}".into(),
                machine: None,
                call: id,
            });
        }
        page.transcript.advance(&Event::ToolResult {
            result: ToolResult {
                call,
                name: ToolName::new("shell").unwrap(),
                content: vec![
                    ToolResultContent::text("test log\ntest render FAILED\n[exit code 1]"),
                    ToolResultContent::text("hook context"),
                ],
                is_error: false,
            },
        });
        assert!(page.focus_activity(true));
        assert_eq!(page.place, Place::Reveal(Node::Entry(13)));
        assert!(page.transcript.get(11).unwrap().group_open());

        let compact = layout(&mut page.transcript, 100, &style()).text();
        assert!(compact.contains("exit 1 — test render FAILED"), "{compact}");
        assert!(!compact.contains("test log"));
        page.transcript.entry(13).unwrap().set_expanded(true);
        let expanded = layout(&mut page.transcript, 100, &style()).text();
        assert!(expanded.contains("test log") && expanded.contains("[exit code 1]"));
    }

    #[test]
    fn a_closed_thread_shows_prompts_and_what_each_response_did() {
        yansi::disable();
        let mut transcript = transcript();
        let layout = layout(&mut transcript, 60, &style());
        let nodes: Vec<Node> = layout.items.iter().map(|item| item.node).collect();
        assert_eq!(
            nodes,
            [
                Node::Entry(0),
                Node::Response(1),
                Node::Entry(5),
                Node::Response(6)
            ]
        );
        let prompt_rows: Vec<_> = layout.spans[0]
            .clone()
            .map(|row| layout.row(row, SPINNER[0]))
            .collect();
        assert!(prompt_rows[0].starts_with(&" ".repeat(51)));
        assert!(prompt_rows[1].ends_with("│ first │"));
        assert_eq!(display_width(&prompt_rows[1]), 60);
        assert!(layout.rows[layout.spans[1].start].text.starts_with('▸'));
        let text = layout.text();
        assert!(text.contains("▸ edited 1 file · read 1 file"), "{text}");
        assert!(
            text.contains("│ done with first"),
            "the reply's end previews: {text}"
        );
        assert!(!text.contains("Thought"), "parts stay hidden: {text}");
    }

    #[test]
    fn an_open_response_shows_its_parts_under_it() {
        yansi::disable();
        let mut transcript = transcript();
        transcript.entry(1).unwrap().set_group_open(true);
        let layout = layout(&mut transcript, 60, &style());
        let parents: Vec<Option<usize>> = layout.items.iter().map(|item| item.parent).collect();
        assert_eq!(
            parents,
            [None, None, Some(1), Some(1), Some(1), Some(1), None, None]
        );
        assert_eq!(layout.find(Node::Entry(3)), Some(4));
        // A part of a closed response is found as that response.
        assert_eq!(layout.find(Node::Entry(8)), Some(7));
        assert_eq!(layout.extent(1).end, layout.spans[5].end);
        let text = layout.text();
        assert!(text.contains("▾ edited 1 file"), "{text}");
        assert!(text.contains("  ◇ Thought"), "parts are indented: {text}");
    }

    #[test]
    fn expanded_navigation_reuses_layout_until_content_folds_or_width_change() {
        let mut page = Page::new(Subject::Thread);
        let transcript = page.transcript_mut();
        let body = "One line of a long answer with text to wrap.\n\n".repeat(600);
        for _ in 0..12 {
            transcript.user("show the details");
            for _ in 0..4 {
                transcript.advance(&Event::Reasoning { text: body.clone() });
                transcript.advance(&Event::Thought {
                    duration: Duration::from_secs(4),
                });
            }
            transcript.advance(&Event::Text { text: body.clone() });
            transcript.advance(&Event::PartEnd);
        }
        transcript.settle();
        for response in transcript.responses() {
            transcript
                .entry(response.start)
                .unwrap()
                .set_group_open(true);
        }
        let style = style();
        let mut layout = Layout::default();
        layout.refresh(&mut page, 100, &style);
        let rows = layout.rows.as_ptr();
        for top in 0..120 {
            page.place = Place::At {
                selected: Node::Entry(2),
                top,
            };
            layout.refresh(&mut page, 100, &style);
            assert_eq!(
                layout.rows.as_ptr(),
                rows,
                "scrolling must not rebuild rows"
            );
        }

        let response = Node::Response(1);
        let part = Node::Entry(2);
        assert_ne!(layout.find(response), layout.find(part));
        page.transcript_mut()
            .entry(1)
            .unwrap()
            .set_group_open(false);
        layout.refresh(&mut page, 100, &style);
        assert_eq!(layout.find(response), layout.find(part));

        layout.refresh(&mut page, 40, &style);
        assert_eq!(display_width(&layout.rows[0].text), 40);
        let count = layout.items.len();
        page.transcript_mut().user("another prompt");
        layout.refresh(&mut page, 40, &style);
        assert_eq!(layout.items.len(), count + 1);
    }

    #[test]
    fn a_refetched_conversation_keeps_the_rows_drawn() {
        let mut before = transcript();
        let drawn = before.entry(4).unwrap().rows(60, &style(), SPINNER[0]);
        let mut after = transcript();
        after.unfold_as(&mut before);
        assert!(before.entry(4).unwrap().undrawn());
        assert!(!after.entry(4).unwrap().undrawn());
        let kept = after.entry(4).unwrap().rows(60, &style(), SPINNER[0]);
        assert_eq!(kept, drawn);
    }

    #[test]
    fn a_streamed_open_response_shows_what_it_would_whole() {
        yansi::disable();
        let mut style = style();
        style.highlight = true;
        let mut page = Page::new(Subject::Thread);
        page.transcript.user("go");
        let mut layout = Layout::default();
        let mut events = vec![];
        for word in ["think\n\n", "hard ", "now"] {
            events.push(Event::Reasoning { text: word.into() });
        }
        events.push(Event::Thought {
            duration: Duration::from_secs(2),
        });
        for name in ["read", "edit"] {
            events.push(Event::ToolCallStart { name: name.into() });
            events.push(Event::ToolCall {
                name: name.into(),
                args: r#"{"path":"a.rs"}"#.into(),
                machine: None,
                call: None,
            });
            events.push(Event::Output {
                text: "out\n".into(),
            });
        }
        for word in ["# Done", "\n\n", "it ", "works\n"] {
            events.push(Event::Text { text: word.into() });
        }
        events.push(Event::PartEnd);
        for shown in 1..=events.len() {
            page.transcript_mut().advance(&events[shown - 1]);
            let mut whole = Transcript::default();
            whole.user("go");
            events[..shown]
                .iter()
                .for_each(|event| whole.advance(event));
            for transcript in [page.transcript_mut(), &mut whole] {
                transcript
                    .entries()
                    .for_each(|entry| entry.set_expanded(true));
                transcript.entry(1).unwrap().set_group_open(true);
            }
            layout.refresh(&mut page, 60, &style);
            assert_eq!(layout.text(), super::layout(&mut whole, 60, &style).text());
        }
    }

    /// Prints what a frame costs as an open response streams. Run with
    /// `cargo test --release streaming_frame_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn streaming_frame_cost() {
        let mut style = style();
        style.highlight = true;
        let mut page = Page::new(Subject::Thread);
        page.transcript.user("go");
        for at in 0..200 {
            page.transcript.advance(&Event::ToolCall {
                name: "write".into(),
                args: serde_json::json!({
                    "path": format!("{at}.rs"),
                    "content": "let x = 1;\n".repeat(300),
                })
                .to_string(),
                machine: None,
                call: None,
            });
        }
        page.transcript.entry(1).unwrap().set_group_open(true);
        let mut layout = Layout::default();
        page.transcript.advance(&Event::ToolCall {
            name: "shell".into(),
            args: r#"{"command":"build"}"#.into(),
            machine: None,
            call: None,
        });
        page.transcript.entry(201).unwrap().set_expanded(true);
        page.transcript.advance(&Event::Output {
            text: "   Compiling some crate v1.0.0 from the registry\n".repeat(5000),
        });
        let started = std::time::Instant::now();
        for _ in 0..10 {
            page.transcript_mut().advance(&Event::Output {
                text: "more\n".into(),
            });
            layout.refresh(&mut page, 100, &style);
        }
        println!("5000 lines of output: {:?} a frame", started.elapsed() / 10);
        for lines in [100, 1000, 3000] {
            page.transcript.advance(&Event::Text {
                text: "Some **bold** text and `code` in a line.\n".repeat(lines),
            });
            layout.refresh(&mut page, 100, &style);
            let started = std::time::Instant::now();
            for _ in 0..10 {
                page.transcript_mut().advance(&Event::Text {
                    text: "more ".into(),
                });
                layout.refresh(&mut page, 100, &style);
            }
            println!("+{lines} lines: {:?} a frame", started.elapsed() / 10);
        }
    }

    #[test]
    fn busy_rows_animate_without_changing_layout() {
        let mut page = Page::new(Subject::Thread);
        let transcript = page.transcript_mut();
        transcript.user("show progress");
        transcript.advance(&Event::Reasoning {
            text: "considering".into(),
        });
        transcript.entry(1).unwrap().set_group_open(true);
        let mut layout = Layout::default();
        layout.refresh(&mut page, 80, &style());
        assert_eq!(layout.animated.len(), 2, "response and reasoning headers");
        for &row in &layout.animated {
            assert!(layout.row(row, SPINNER[1]).contains(SPINNER[1]));
        }
        assert!(matches!(layout.row(0, SPINNER[1]), Cow::Borrowed(_)));
        page.transcript_mut().settle();
        layout.refresh(&mut page, 80, &style());
        assert!(layout.animated.is_empty());
    }

    #[test]
    fn selection_does_not_scroll_a_partly_visible_block_into_full_view() {
        let layout = Layout {
            height: 8,
            rows: vec![Row::default(); 24],
            spans: vec![0..3, 4..12, 14..24],
            ..Layout::default()
        };
        assert_eq!(layout.keep_visible(1, 0), 0, "its first rows already show");
        assert_eq!(layout.keep_visible(2, 0), 7, "reveal just the first row");
        assert_eq!(layout.keep_visible(1, 14), 11, "reveal just the last row");
        assert_eq!(layout.keep_visible(2, 16), 16);
    }

    #[test]
    fn cards_align_to_the_right_in_terminal_columns() {
        yansi::disable();
        let rows = user_card("日本語\nshort", 60);
        assert!(rows[0].starts_with(&" ".repeat(50)), "{rows:?}");
        assert!(rows.iter().all(|row| display_width(row) == 60), "{rows:?}");
        assert!(rows[1].contains("日本語"));
    }

    #[test]
    fn shift_keeps_the_anchored_screen_row() {
        let mut page = Page::new(Subject::Thread);
        page.place = Place::Anchor {
            selected: Node::Response(6),
            row: 3,
        };
        page.shift(20);
        assert_eq!(
            page.place,
            Place::Anchor {
                selected: Node::Response(26),
                row: 3
            }
        );
    }

    #[test]
    fn clipping_keeps_colours_and_counts_only_what_shows() {
        let red = "\u{1b}[31mabcdef\u{1b}[0m";
        let cut = clipped(red, 3);
        assert_eq!(cut, "\u{1b}[31mabc\u{1b}[0m");
        assert_eq!(clipped("日本語", 4), "日本\u{1b}[0m");
        assert_eq!(clipped("short", 10), "short");
    }
}
