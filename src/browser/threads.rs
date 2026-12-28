/* -------------------------------------------------------------------------- */
/*                             browser/threads.rs                             */
/* -------------------------------------------------------------------------- */

//! A host's conversations in a full-screen list: what each is doing, and
//! keys to open, archive, delete and fork them.

use std::time::Duration;

use anyhow::Result;
use chrono::{Datelike, Local};
use crossterm::event::{
    Event as Input, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use futures::StreamExt;
use tokio::time::{Instant, MissedTickBehavior, interval, interval_at};
use yansi::{Paint, Painted};

use super::viewer::{self, Closed};
use super::{Note, REFRESH, SPINNER, fit};
use crate::backend::Backend;
use crate::input::{Field, Key};
use crate::protocol::{ThreadInfo, ThreadStatus};
use crate::render::{Style, palette};
use crate::sessions::{SessionId, ThreadOrigin};
use crate::ui::Screen;

const FRAME: Duration = Duration::from_millis(80);
const WHEN_WIDTH: usize = 11;

/// What `?` lists; the footer names only what is used most.
const KEYS: &[(&str, &str)] = &[
    ("↑↓ j k", "move"),
    ("⏎ v", "view"),
    ("o", "continue here"),
    ("/", "filter"),
    ("tab", "show or leave archived"),
    ("a", "archive or restore"),
    ("f", "fork"),
    ("d", "delete"),
    ("r", "refresh"),
    ("q", "close"),
];

/// What the user did in the browser.
pub struct Browsed {
    /// The thread to open, if one was picked.
    pub open: Option<SessionId>,
    /// What to put in the input once it is open, as an edited message.
    pub draft: Option<String>,
    pub deleted: Vec<SessionId>,
}

/// Lists the host's conversations until one is picked or the list closed.
/// `current` is the one the REPL is in; `style` draws those viewed.
pub async fn browse(
    backend: &Backend,
    current: Option<&SessionId>,
    style: &Style,
    outline_edit: crate::config::OutlineEdit,
) -> Result<Browsed> {
    super::ensure_terminal("the conversation list")?;
    let mut browser = Browser {
        backend,
        style,
        outline_edit,
        current: current.cloned(),
        threads: backend.threads().await?,
        archived: false,
        filter: Field::default(),
        mode: Mode::Browse,
        selected: current.cloned(),
        scroll: 0,
        frame: 0,
        note: None,
        deleted: Vec::new(),
    };
    let _screen = Screen::enter()?;
    browser.run().await
}

struct Browser<'a> {
    backend: &'a Backend,
    style: &'a Style,
    outline_edit: crate::config::OutlineEdit,
    current: Option<SessionId>,
    threads: Vec<ThreadInfo>,
    /// Whether the archived threads are shown, rather than the rest.
    archived: bool,
    filter: Field,
    mode: Mode,
    /// Kept by id, so it stays put as the list refreshes.
    selected: Option<SessionId>,
    scroll: usize,
    frame: usize,
    note: Option<Note>,
    deleted: Vec<SessionId>,
}

enum Mode {
    Browse,
    Filter,
    /// The list of keys covers the conversations.
    Help,
    ConfirmDelete(SessionId),
}

/// What a key asks of the browser.
enum Act {
    Stay,
    View(SessionId),
    /// Close it, opening the thread, if one is named.
    Close(Option<SessionId>),
}

impl Browser<'_> {
    async fn run(&mut self) -> Result<Browsed> {
        let mut input = EventStream::new();
        let mut frames = interval(FRAME);
        let mut refreshes = interval_at(Instant::now() + REFRESH, REFRESH);
        frames.set_missed_tick_behavior(MissedTickBehavior::Skip);
        refreshes.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            self.draw()?;
            let key = tokio::select! {
                _ = frames.tick() => {
                    self.frame = self.frame.wrapping_add(1);
                    continue;
                }
                _ = refreshes.tick() => {
                    self.refresh().await;
                    continue;
                }
                input = input.next() => match input.inspect(super::note_focus) {
                    Some(Ok(Input::Key(key))) if key.kind != KeyEventKind::Release => key,
                    Some(Ok(_)) => continue,
                    Some(Err(error)) => return Err(error.into()),
                    None => return Ok(self.finish(None)),
                },
            };
            match self.key(key).await {
                Act::Stay => {}
                Act::View(thread) => match self.view(&thread, &mut input).await {
                    Closed::Open => return Ok(self.finish(Some(thread))),
                    Closed::Continue { thread, draft } => {
                        let mut browsed = self.finish(Some(thread));
                        browsed.draft = draft;
                        return Ok(browsed);
                    }
                    Closed::Back => {}
                },
                Act::Close(open) => return Ok(self.finish(open)),
            }
        }
    }

    /// Shows `thread` in the viewer, back here once it closes.
    async fn view(&mut self, thread: &SessionId, input: &mut EventStream) -> Closed {
        let title = self.title(thread);
        let closed = viewer::show(
            self.backend,
            thread,
            &title,
            self.style,
            input,
            self.outline_edit,
        )
        .await;
        self.refresh().await;
        closed.unwrap_or_else(|error| {
            self.fail(error);
            Closed::Back
        })
    }

    fn finish(&mut self, open: Option<SessionId>) -> Browsed {
        Browsed {
            open,
            draft: None,
            deleted: std::mem::take(&mut self.deleted),
        }
    }

    /// Handles a key: what the browser does next.
    async fn key(&mut self, key: KeyEvent) -> Act {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Act::Close(None);
        }
        self.note = None;
        match std::mem::replace(&mut self.mode, Mode::Browse) {
            Mode::ConfirmDelete(id) => {
                if matches!(key.code, KeyCode::Char('y' | 'Y')) {
                    self.delete(id).await;
                }
            }
            Mode::Help if matches!(key.code, KeyCode::Esc | KeyCode::Char('?')) => {}
            Mode::Filter => match self.filter.key(key) {
                Key::Submit => return self.chosen(Act::View),
                Key::Dismiss => self.filter = Field::default(),
                did => {
                    self.mode = Mode::Filter;
                    match did {
                        Key::Up => self.step(-1),
                        Key::Down => self.step(1),
                        Key::Changed => {
                            self.selected = self
                                .shown()
                                .first()
                                .map(|i| self.threads[*i].summary.id.clone());
                        }
                        _ => {}
                    }
                }
            },
            Mode::Browse | Mode::Help => match key.code {
                KeyCode::Char('?') => self.mode = Mode::Help,
                KeyCode::Up | KeyCode::Char('k') => self.step(-1),
                KeyCode::Down | KeyCode::Char('j') => self.step(1),
                KeyCode::PageUp => self.step(-(super::page() as isize)),
                KeyCode::PageDown => self.step(super::page() as isize),
                KeyCode::Home | KeyCode::Char('g') => self.step(isize::MIN / 2),
                KeyCode::End | KeyCode::Char('G') => self.step(isize::MAX / 2),
                KeyCode::Enter | KeyCode::Char('v') => return self.chosen(Act::View),
                KeyCode::Char('o') => return self.chosen(|thread| Act::Close(Some(thread))),
                KeyCode::Char('a') => self.archive().await,
                KeyCode::Char('d') | KeyCode::Delete => {
                    if let Some(thread) = self.selected() {
                        self.mode = Mode::ConfirmDelete(thread.summary.id.clone());
                    }
                }
                KeyCode::Char('f') => self.fork().await,
                KeyCode::Tab => {
                    self.archived = !self.archived;
                    self.selected = None;
                }
                KeyCode::Char('/') => {
                    // Typing goes on where it ended, whatever mode that was in.
                    self.filter = Field::new(self.filter.text());
                    self.mode = Mode::Filter;
                }
                KeyCode::Char('r') => self.refresh().await,
                KeyCode::Esc if !self.filter.is_empty() => self.filter = Field::default(),
                KeyCode::Char('q') | KeyCode::Esc => return Act::Close(None),
                _ => {}
            },
        }
        Act::Stay
    }

    /// What to do with the selected thread, if there is one.
    fn chosen(&self, act: impl FnOnce(SessionId) -> Act) -> Act {
        self.selected()
            .map_or(Act::Stay, |thread| act(thread.summary.id.clone()))
    }

    /// Indexes of the threads in view: archived or not, matching the filter.
    fn shown(&self) -> Vec<usize> {
        let filter = self.filter.text().to_lowercase();
        self.threads
            .iter()
            .enumerate()
            .filter(|(_, thread)| thread.archived == self.archived)
            .filter(|(_, thread)| {
                thread.summary.title.to_lowercase().contains(&filter)
                    || (thread.origin == ThreadOrigin::Agent && "agent".contains(&filter))
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// Where the selection is among `shown`, the first when it is not there.
    fn position(&self, shown: &[usize]) -> usize {
        shown
            .iter()
            .position(|index| Some(&self.threads[*index].summary.id) == self.selected.as_ref())
            .unwrap_or(0)
    }

    fn selected(&self) -> Option<&ThreadInfo> {
        let shown = self.shown();
        shown
            .get(self.position(&shown))
            .map(|index| &self.threads[*index])
    }

    fn step(&mut self, by: isize) {
        let shown = self.shown();
        if shown.is_empty() {
            return;
        }
        let to = (self.position(&shown) as isize).saturating_add(by);
        let to = to.clamp(0, shown.len() as isize - 1) as usize;
        self.selected = Some(self.threads[shown[to]].summary.id.clone());
    }

    /// Moves the selection off a thread about to leave the view: to the one
    /// after it, else the one before.
    fn step_off(&mut self) {
        let shown = self.shown();
        let at = self.position(&shown);
        let next = shown
            .get(at + 1)
            .or_else(|| at.checked_sub(1).and_then(|before| shown.get(before)));
        self.selected = next.map(|index| self.threads[*index].summary.id.clone());
    }

    async fn refresh(&mut self) {
        match self.backend.threads().await {
            Ok(threads) => self.threads = threads,
            Err(error) => self.fail(error),
        }
    }

    async fn archive(&mut self) {
        let Some(thread) = self.selected().cloned() else {
            return;
        };
        let archived = !thread.archived;
        match self.backend.archive(&thread.summary.id, archived).await {
            Ok(()) => {
                let title = &thread.summary.title;
                self.say(match archived {
                    true => format!("Archived “{title}” · Tab shows archived"),
                    false => format!("Restored “{title}”"),
                });
                self.step_off();
                self.refresh().await;
            }
            Err(error) => self.fail(error),
        }
    }

    async fn delete(&mut self, id: SessionId) {
        let title = self.title(&id);
        match self.backend.delete(&id).await {
            Ok(()) => {
                self.say(format!("Deleted “{title}”"));
                self.step_off();
                self.deleted.push(id);
                self.refresh().await;
            }
            Err(error) => self.fail(error),
        }
    }

    async fn fork(&mut self) {
        let Some(thread) = self.selected().cloned() else {
            return;
        };
        match self.backend.fork(&thread.summary.id).await {
            Ok(copy) => {
                self.say(format!("Forked “{}”", thread.summary.title));
                self.archived = false;
                self.selected = Some(copy);
                self.refresh().await;
            }
            Err(error) => self.fail(error),
        }
    }

    fn title(&self, id: &SessionId) -> String {
        self.threads
            .iter()
            .find(|thread| &thread.summary.id == id)
            .map_or_else(|| id.to_string(), |thread| thread.summary.title.clone())
    }

    fn say(&mut self, text: String) {
        self.note = Some(Note::said(text));
    }

    fn fail(&mut self, error: anyhow::Error) {
        self.note = Some(Note::failed(error));
    }

    fn draw(&mut self) -> Result<()> {
        let (width, height) = super::size()?;
        let shown = self.shown();
        let at = self.position(&shown);
        let rows = super::page();
        self.scroll = super::scrolled(self.scroll, at, rows);

        let filtering = matches!(self.mode, Mode::Filter);
        let mut lines = vec![
            self.header(width),
            super::filter_line(filtering, &self.filter, width),
        ];
        lines.extend(
            shown
                .iter()
                .enumerate()
                .skip(self.scroll)
                .take(rows)
                .map(|(row, index)| self.row(&self.threads[*index], row == at, width)),
        );
        if shown.is_empty() {
            lines.push(format!("  {}", palette().muted.paint(&self.empty())));
        }
        if matches!(self.mode, Mode::Help) {
            lines.truncate(1);
            lines.push(String::new());
            lines.extend(super::key_rows(KEYS, width));
            lines.truncate(height.saturating_sub(1));
        }
        super::paint(lines, self.footer(width), height)
    }

    fn header(&self, width: usize) -> String {
        let view = if self.archived {
            "Archived"
        } else {
            "Conversations"
        };
        let active = self.threads.iter().filter(|thread| !thread.archived);
        let count = |status: &[ThreadStatus]| {
            active
                .clone()
                .filter(|thread| status.contains(&thread.status))
                .count()
        };
        let running = count(&[ThreadStatus::Running, ThreadStatus::Asking]);
        let new = count(&[ThreadStatus::Unseen]);
        let mut tallies = Vec::new();
        if running > 0 {
            tallies.push(
                palette()
                    .accent
                    .paint(&format!("{} {running} running", self.spinner()))
                    .to_string(),
            );
        }
        if new > 0 {
            tallies.push(format!("● {new} new").blue().to_string());
        }
        super::header(self.backend, view, &tallies, width)
    }

    fn empty(&self) -> String {
        match (self.filter.is_empty(), self.archived) {
            (false, _) => format!("Nothing matches “{}”.", self.filter.text()),
            (true, true) => "Nothing archived.".into(),
            (true, false) => "No conversations yet.".into(),
        }
    }

    fn row(&self, thread: &ThreadInfo, selected: bool, width: usize) -> String {
        let palette = palette();
        let current = self.current.as_ref() == Some(&thread.summary.id);
        let (glyph, label): (Painted<&str>, Painted<&str>) = match thread.status {
            ThreadStatus::Running => (
                palette.accent.paint(self.spinner()),
                palette.accent.paint("running"),
            ),
            ThreadStatus::Asking => ("?".yellow().bold(), "needs approval".yellow()),
            ThreadStatus::Unseen => ("●".blue(), "new".blue()),
            ThreadStatus::Idle if current => (" ".new(), palette.muted.paint("current")),
            ThreadStatus::Idle => (" ".new(), "".new()),
        };
        // Most are the user's own: only the others say who started them.
        let starter = match thread.origin {
            ThreadOrigin::Agent => "agent  ",
            ThreadOrigin::User | ThreadOrigin::Unknown => "",
        };
        let when = if width >= 50 {
            format!("{:<WHEN_WIDTH$}  ", when(&thread.summary.id))
        } else {
            String::new()
        };
        let label = if width >= 35 { label } else { "".new() };
        let fixed = 1 + 1 + 2 + starter.len() + when.len() + 2 + label.value.len() + 1;
        let available = width.saturating_sub(fixed);
        let title = if available > 0 {
            fit(&thread.summary.title, available)
        } else {
            String::new()
        };
        let gap = available.saturating_sub(title.chars().count());
        let pointer = if selected { "›" } else { " " };
        let padding = " ".repeat(gap + 2);
        let spans = [
            pointer.new(),
            glyph,
            "  ".new(),
            palette.muted.paint(when.as_str()),
            palette.muted.paint(starter),
            title.as_str().new(),
            padding.as_str().new(),
            label,
            " ".new(),
        ];
        spans
            .into_iter()
            .map(|span| {
                if selected {
                    // One bar: a span's own colour would patch it.
                    span.value.invert().to_string()
                } else {
                    span.to_string()
                }
            })
            .collect()
    }

    fn footer(&self, width: usize) -> String {
        let keys: String = match &self.mode {
            Mode::ConfirmDelete(id) => {
                let prompt = format!(
                    " Delete “{}”? y deletes it, any other key keeps it",
                    self.title(id)
                );
                return super::question(&prompt, width);
            }
            Mode::Filter => " type to filter · ↑↓ move · ⏎ view · esc clear".into(),
            Mode::Help => " esc back".into(),
            Mode::Browse if self.archived => {
                " ↑↓ move · ⏎ view · a restore · tab back · ? keys · q close".into()
            }
            Mode::Browse => " ↑↓ move · ⏎ view · o continue · / filter · ? keys · q close".into(),
        };
        super::footer(self.note.as_ref(), &keys, width)
    }

    fn spinner(&self) -> &'static str {
        SPINNER[self.frame % SPINNER.len()]
    }
}

/// When a conversation started, as briefly as still tells it apart.
fn when(id: &SessionId) -> String {
    let Some(started) = id.started() else {
        return String::new();
    };
    let today = Local::now().date_naive();
    match (today - started.date()).num_days() {
        0 => started.format("%H:%M").to_string(),
        1 => "yesterday".into(),
        2..=6 => started.format("%a %H:%M").to_string(),
        _ if started.year() == today.year() => started.format("%b %e").to_string(),
        _ => started.format("%Y-%m-%d").to_string(),
    }
}
