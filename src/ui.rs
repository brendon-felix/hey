/* -------------------------------------------------------------------------- */
/*                                   ui.rs                                    */
/* -------------------------------------------------------------------------- */

use std::io::{self, IsTerminal, Write, stdout};

use anyhow::{Result, bail};
use crossterm::cursor::{MoveToColumn, MoveUp};
use crossterm::event::{
    self, Event as Input, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use crossterm::style::Print;
use crossterm::terminal::{Clear, ClearType};
use crossterm::{cursor, execute, queue, terminal};
use futures::StreamExt;
use fuzzy_matcher::FuzzyMatcher;
use fuzzy_matcher::skim::SkimMatcherV2;
use yansi::Paint;

use crate::focus;
use crate::input::{self, Field, Key, Line, Request};
use crate::protocol::{Ask, Decision};
use crate::render::{self, Palette, palette};

/// Asks `ask`. Esc declines; Ctrl+C stops the run. Dropped unanswered, as
/// when another client decides first, it takes the question off the screen.
pub async fn confirm(ask: &Ask) -> Decision {
    if !std::io::stdin().is_terminal() {
        return Decision::Stop;
    }
    let decisions = [Decision::Once, Decision::Always, Decision::Decline];
    let (question, labels) = match ask {
        Ask::Question { question, choices } => return answer(question, choices).await,
        Ask::Plan { .. } => return approve_plan().await,
        Ask::Tool {
            name,
            agent,
            machine,
        } => {
            let on = machine
                .as_ref()
                .map(|machine| format!(" on {machine}"))
                .unwrap_or_default();
            let question = match agent {
                Some(agent) => format!("Run `{name}`{on} for agent “{agent}”?"),
                None => format!("Run `{name}`{on}?"),
            };
            let always = format!("Always allow `{name}`{on} in this conversation");
            (question, ["Yes".to_owned(), always, "No".to_owned()])
        }
        Ask::Directory { machine, path } => (
            format!("Let the agent use {path} on {machine}?"),
            [
                "Yes, in this conversation".to_owned(),
                format!("Always: allow it in {machine}'s config"),
                "No".to_owned(),
            ],
        ),
    };
    let answer = async { Menu::open(question, labels.into())?.answer().await };
    match answer.await {
        Ok(Answer::Picked(index)) => decisions[index].clone(),
        Ok(Answer::Dismissed) => Decision::Decline,
        Ok(Answer::Interrupted) | Err(_) => Decision::Stop,
    }
}

/// Confirms a destructive edit; Enter defaults to keeping the response.
pub async fn confirm_edit_latest(reason: &str) -> bool {
    let answer = async {
        Menu::open(
            format!("{reason} Discard the response and edit the message?"),
            vec![
                "Keep the response".into(),
                "Discard (files and other changes stay as they are)".into(),
            ],
        )?
        .answer()
        .await
    };
    matches!(answer.await, Ok(Answer::Picked(1)))
}

/// How a message typed during an answer should be sent: `Some(true)` to
/// steer the answer, `Some(false)` to queue it for after; `None` when
/// dismissed with Esc or Ctrl+C.
pub async fn steer_or_queue() -> Option<Delivery> {
    let options = vec![
        "Steer: use it in this answer".to_owned(),
        "Queue: send it after this answer".to_owned(),
        "Interrupt: stop this answer and send it now".to_owned(),
    ];
    let picked = async {
        Menu::open("Send while hey is answering?".to_owned(), options)?
            .answer()
            .await
    };
    match picked.await {
        Ok(Answer::Picked(0)) => Some(Delivery::Steer),
        Ok(Answer::Picked(1)) => Some(Delivery::Queue),
        Ok(Answer::Picked(_)) => Some(Delivery::Interrupt),
        _ => None,
    }
}

pub async fn outbox_action(options: Vec<String>) -> Option<usize> {
    let answer = async {
        Menu::open("Shared outbox".to_owned(), options)?
            .answer()
            .await
    };
    if let Ok(Answer::Picked(index)) = answer.await {
        Some(index)
    } else {
        None
    }
}

/// How a message typed during an answer is delivered.
pub enum Delivery {
    Steer,
    Queue,
    Interrupt,
}

/// Lets the user reorder, edit and remove the messages waiting to be sent:
/// `texts` in delivery order, the first `steering` of them steering the
/// answer and the rest queued after it. Kinds belong to positions, so a
/// message moved across the boundary changes kind and its neighbour takes
/// the other. `None` when cancelled; else the messages and how many steer.
pub async fn manage(texts: Vec<String>, steering: usize) -> Option<(Vec<String>, usize)> {
    let mut menu = Manager {
        texts,
        steering,
        selected: 0,
        rows: 0,
    };
    terminal::enable_raw_mode().ok()?;
    focus::reports(true);
    menu.run().await.ok().flatten()
}

struct Manager {
    texts: Vec<String>,
    steering: usize,
    selected: usize,
    rows: u16,
}

impl Manager {
    async fn run(&mut self) -> io::Result<Option<(Vec<String>, usize)>> {
        let mut events = EventStream::new();
        loop {
            if self.texts.is_empty() {
                return Ok(Some((Vec::new(), 0)));
            }
            self.draw()?;
            let Some(input) = events.next().await else {
                return Ok(None);
            };
            let input = input?;
            focus::saw(&input);
            let Input::Key(key) = input else { continue };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            if input::is_control(key, 'c') {
                return Ok(None);
            }
            let moving = key
                .modifiers
                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT);
            let last = self.texts.len() - 1;
            match key.code {
                KeyCode::Up if moving => self.shift(false),
                KeyCode::Down if moving => self.shift(true),
                KeyCode::Char('K') => self.shift(false),
                KeyCode::Char('J') => self.shift(true),
                KeyCode::Up | KeyCode::Char('k') => {
                    self.selected = self.selected.checked_sub(1).unwrap_or(last);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.selected = if self.selected == last {
                        0
                    } else {
                        self.selected + 1
                    };
                }
                KeyCode::Enter | KeyCode::Char('e') => {
                    // The line editor reads the keys meanwhile.
                    drop(events);
                    if !self.edit().await? {
                        return Ok(None);
                    }
                    events = EventStream::new();
                }
                KeyCode::Delete | KeyCode::Backspace | KeyCode::Char('d' | 'x') => self.remove(),
                KeyCode::Esc | KeyCode::Char('q') => {
                    return Ok(Some((std::mem::take(&mut self.texts), self.steering)));
                }
                _ => {}
            }
        }
    }

    /// Edits the selected message in place of the list, removing it when left
    /// empty; Esc keeps it as it was, and Ctrl+C returns false.
    async fn edit(&mut self) -> io::Result<bool> {
        self.erase()?;
        self.rows = 0;
        let request = Request {
            heading: vec![format!(
                "{} {} {}",
                palette().accent.paint("?"),
                "Edit message".bold(),
                palette()
                    .muted
                    .paint("⏎ done · Alt+⏎ newline · Esc leaves it")
            )],
            text: self.texts[self.selected].clone(),
            ..Request::default()
        };
        let line = request.read().await?;
        terminal::enable_raw_mode()?;
        focus::reports(true);
        match line {
            Line::Entered(text) if text.trim().is_empty() => self.remove(),
            Line::Entered(text) => self.texts[self.selected] = text,
            Line::Dismissed => {}
            Line::Interrupted => return Ok(false),
        }
        Ok(true)
    }

    fn erase(&self) -> io::Result<()> {
        let mut out = stdout();
        queue!(out, MoveToColumn(0))?;
        if self.rows > 1 {
            queue!(out, MoveUp(self.rows - 1))?;
        }
        queue!(out, Clear(ClearType::FromCursorDown))?;
        out.flush()
    }

    /// Moves the selected message a place down or up; the kinds stay with
    /// the places.
    fn shift(&mut self, down: bool) {
        let to = match down {
            true if self.selected + 1 < self.texts.len() => self.selected + 1,
            false if self.selected > 0 => self.selected - 1,
            _ => return,
        };
        self.texts.swap(self.selected, to);
        self.selected = to;
    }

    fn remove(&mut self) {
        self.texts.remove(self.selected);
        if self.selected < self.steering {
            self.steering -= 1;
        }
        self.selected = self.selected.min(self.texts.len().saturating_sub(1));
    }

    fn draw(&mut self) -> io::Result<()> {
        self.erase()?;
        let mut out = stdout();
        let palette = palette();
        let width = render::terminal_width().saturating_sub(14).max(1);
        let mut lines = vec![format!(
            "{} {}",
            palette.accent.paint("?"),
            "Waiting messages".bold()
        )];
        for (index, text) in self.texts.iter().enumerate() {
            let label = match index < self.steering {
                true => "↳ steering",
                false => "+ queued  ",
            };
            let selected = index == self.selected;
            let mark = match selected {
                true => palette.accent.paint("❯").to_string(),
                false => " ".to_owned(),
            };
            let rows = match selected {
                true => render::wrapped(text, width),
                false => vec![render::clip(text, width)],
            };
            for (n, row) in rows.iter().enumerate() {
                let head = if n == 0 { label } else { "          " };
                let row = match selected {
                    true => palette.name.paint(row).to_string(),
                    false => row.clone(),
                };
                let head = palette.muted.paint(head);
                lines.push(format!("{} {head} {row}", if n == 0 { &mark } else { " " }));
            }
        }
        let keys = "Enter edit · J/K move · d remove · Esc apply · Ctrl+C cancel";
        lines.push(palette.muted.paint(keys).to_string());
        queue!(out, Print(lines.join("\r\n")))?;
        self.rows = lines.len() as u16;
        out.flush()
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        _ = self.erase();
        focus::reports(false);
        _ = terminal::disable_raw_mode();
    }
}

/// Asks the agent's `question`, offering `choices` and a typed answer.
async fn answer(question: &str, choices: &[String]) -> Decision {
    const TYPE: &str = "Type an answer…";
    let options: Vec<String> = choices.iter().cloned().chain([TYPE.to_owned()]).collect();
    let picked = async { Menu::open(question.to_owned(), options)?.answer().await };
    match picked.await {
        Ok(Answer::Picked(index)) => match choices.get(index) {
            Some(choice) => {
                show_answer(choice);
                Decision::Answer(choice.clone())
            }
            None => typed(question).await,
        },
        Ok(Answer::Dismissed) => Decision::Decline,
        Ok(Answer::Interrupted) | Err(_) => Decision::Stop,
    }
}

/// Leaves `answer` on the screen, above the prompt if it will be drawn again.
fn show_answer(answer: &str) {
    let mark = palette().accent.paint("›").to_string();
    for (n, row) in answer.lines().enumerate() {
        let mark = if n == 0 { &mark } else { " " };
        render::screen::line(format_args!("  {mark} {row}"));
    }
}

/// Reads the answer to `question`; Esc or an empty one declines.
async fn typed(question: &str) -> Decision {
    let request = Request {
        heading: question_rows(question),
        ..Request::default()
    };
    match request.read().await {
        Ok(Line::Entered(text)) if !text.trim().is_empty() => {
            show_answer(text.trim());
            Decision::Answer(text.trim().to_owned())
        }
        Ok(Line::Entered(_) | Line::Dismissed) => Decision::Decline,
        Ok(Line::Interrupted) | Err(_) => Decision::Stop,
    }
}

/// Asks whether to carry out the plan already shown above the prompt.
async fn approve_plan() -> Decision {
    let options = [
        "Yes, carry it out".to_owned(),
        "No, keep planning".to_owned(),
        "Tell it what to change…".to_owned(),
    ];
    let picked = async {
        Menu::open(
            "Approve this plan and leave plan mode?".to_owned(),
            options.into(),
        )?
        .answer()
        .await
    };
    match picked.await {
        Ok(Answer::Picked(0)) => Decision::Once,
        Ok(Answer::Picked(1) | Answer::Dismissed) => Decision::Decline,
        Ok(Answer::Picked(_)) => typed("What should change?").await,
        Ok(Answer::Interrupted) | Err(_) => Decision::Stop,
    }
}

/// `question` wrapped to the terminal's width, after a mark.
fn question_rows(question: &str) -> Vec<String> {
    let palette = palette();
    let width = render::terminal_width().saturating_sub(4).max(1);
    let mut rows: Vec<String> = render::wrapped(question, width)
        .iter()
        .enumerate()
        .map(|(n, row)| match n {
            0 => format!("{} {}", palette.accent.paint("?"), row.bold()),
            _ => format!("  {}", row.bold()),
        })
        .collect();
    if let Some(last) = rows.last_mut() {
        last.push_str(&format!(" {}", palette.muted.paint("›")));
    }
    rows
}

enum Answer {
    Picked(usize),
    Dismissed,
    Interrupted,
}

/// A question and its options, drawn below the cursor in raw mode until it
/// is dropped, which clears it and leaves raw mode.
struct Menu {
    question: String,
    options: Vec<String>,
    selected: usize,
    /// Rows on screen, to clear before drawing again.
    rows: u16,
}

impl Menu {
    fn open(question: String, options: Vec<String>) -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        focus::reports(true);
        Ok(Self {
            question,
            options,
            selected: 0,
            rows: 0,
        })
    }

    async fn answer(&mut self) -> io::Result<Answer> {
        let mut input = EventStream::new();
        let last = self.options.len().saturating_sub(1);
        loop {
            self.draw()?;
            let Some(input) = input.next().await else {
                return Ok(Answer::Interrupted);
            };
            let input = input?;
            focus::saw(&input);
            let Input::Key(key) = input else { continue };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            match key.code {
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(Answer::Interrupted);
                }
                KeyCode::Enter => return Ok(Answer::Picked(self.selected)),
                KeyCode::Esc | KeyCode::Char('q') => return Ok(Answer::Dismissed),
                KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') => {
                    self.selected = self.selected.checked_sub(1).unwrap_or(last);
                }
                KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => {
                    self.selected = if self.selected == last {
                        0
                    } else {
                        self.selected + 1
                    };
                }
                _ => {}
            }
        }
    }

    /// Draws the question and options, wrapping them at the terminal's
    /// width so all of them can be read; the rows are counted from the
    /// wrapping so they can be erased.
    fn draw(&mut self) -> io::Result<()> {
        let mut out = stdout();
        self.erase(&mut out)?;
        let palette = palette();
        let width = render::terminal_width().saturating_sub(4).max(1);
        let mut lines = question_rows(&self.question);
        for (index, option) in self.options.iter().enumerate() {
            for (n, row) in render::wrapped(option, width).iter().enumerate() {
                lines.push(match (index == self.selected, n == 0) {
                    (true, true) => {
                        format!("{} {}", palette.accent.paint("❯"), palette.name.paint(row))
                    }
                    (true, false) => format!("  {}", palette.name.paint(row)),
                    (false, _) => format!("  {row}"),
                });
            }
        }
        queue!(out, Print(render::linkify(&lines.join("\r\n"))))?;
        self.rows = lines.len() as u16;
        out.flush()
    }

    /// Moves to the menu's first row and clears it and everything below.
    fn erase(&self, out: &mut impl Write) -> io::Result<()> {
        queue!(out, MoveToColumn(0))?;
        // `MoveUp(0)` would still move a row.
        if self.rows > 1 {
            queue!(out, MoveUp(self.rows - 1))?;
        }
        queue!(out, Clear(ClearType::FromCursorDown))
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        let mut out = stdout();
        _ = self.erase(&mut out).and_then(|()| out.flush());
        focus::reports(false);
        _ = terminal::disable_raw_mode();
    }
}

/// Asks for a secret without showing it; `None` when nothing is entered.
/// `why_needed` explains the failure when there is no terminal to ask in.
pub fn secret(prompt: &str, why_needed: &str) -> Result<Option<String>> {
    if !std::io::stdin().is_terminal() {
        bail!("{why_needed}");
    }
    let request = Request {
        heading: question_rows(prompt),
        secret: true,
        ..Request::default()
    };
    match request.read_blocking()? {
        Line::Entered(secret) => {
            Ok(Some(secret.trim().to_owned()).filter(|secret| !secret.is_empty()))
        }
        Line::Dismissed => Ok(None),
        Line::Interrupted => bail!("interrupted"),
    }
}

/// Picks one of `items`, starting at `current`; `None` when cancelled with
/// Esc or Ctrl+C.
pub fn pick(prompt: &str, items: &[String], current: usize) -> Result<Option<usize>> {
    if !std::io::stdin().is_terminal() || !stdout().is_terminal() {
        bail!("a choice needs a terminal");
    }
    println!();
    let picked = Picking::open()?.run(prompt, List::new(items.to_vec(), Some(current)))?;
    if let Some(item) = picked.and_then(|index| items.get(index)) {
        let palette = palette();
        println!(
            "{} {} {} {}",
            palette.input.paint("✔"),
            prompt.bold(),
            palette.muted.paint("·"),
            palette.input.paint(item.trim())
        );
    }
    println!();
    Ok(picked)
}

/// A [`List`] drawn below the output in raw mode, cleared when dropped.
struct Picking {
    rows: usize,
}

impl Picking {
    const MOST: usize = 15;

    fn open() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        focus::reports(true);
        _ = execute!(stdout(), cursor::Hide);
        Ok(Self { rows: 0 })
    }

    fn run(mut self, prompt: &str, mut list: List) -> io::Result<Option<usize>> {
        loop {
            let most = Self::MOST.min(render::terminal_height().saturating_sub(2).max(1));
            let lines = list.rows(prompt, palette(), most);
            input::erase(self.rows.saturating_sub(1));
            self.rows = lines.len();
            let mut out = stdout();
            queue!(out, Print(lines.join("\r\n")))?;
            out.flush()?;
            let event = event::read()?;
            focus::saw(&event);
            if let Input::Key(key) = event
                && key.kind != KeyEventKind::Release
                && let Some(picked) = list.key(key)
            {
                return Ok(picked);
            }
        }
    }
}

impl Drop for Picking {
    fn drop(&mut self) {
        input::erase(self.rows.saturating_sub(1));
        _ = execute!(stdout(), cursor::Show);
        focus::reports(false);
        _ = terminal::disable_raw_mode();
    }
}

/// Items to pick one of, narrowed by what is typed.
pub struct List {
    items: Vec<String>,
    filter: Field,
    /// An index into `items`, so it stays put as the filter changes.
    selected: Option<usize>,
    scroll: usize,
    matcher: SkimMatcherV2,
}

impl List {
    pub fn new(items: Vec<String>, selected: Option<usize>) -> Self {
        Self {
            items,
            filter: Field::default(),
            selected,
            scroll: 0,
            matcher: SkimMatcherV2::default(),
        }
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Handles a key; `Some` ends the picking with the item it holds.
    pub fn key(&mut self, key: KeyEvent) -> Option<Option<usize>> {
        match key.code {
            _ if input::is_control(key, 'c') => return Some(None),
            KeyCode::BackTab => self.step(-1),
            KeyCode::Tab => self.step(1),
            _ => match self.filter.key(key) {
                Key::Submit => return self.selected.map(Some),
                Key::Dismiss => return Some(None),
                Key::Up => self.step(-1),
                Key::Down => self.step(1),
                Key::Changed => {
                    self.selected = self.shown().first().copied();
                    self.scroll = 0;
                }
                Key::Kept => {}
            },
        }
        None
    }

    /// Indexes of the items matching the filter, best first.
    fn shown(&self) -> Vec<usize> {
        let mut scored: Vec<_> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                Some((index, self.matcher.fuzzy_match(item, self.filter.text())?))
            })
            .collect();
        scored.sort_by_key(|(_, score)| std::cmp::Reverse(*score));
        scored.into_iter().map(|(index, _)| index).collect()
    }

    /// Moves the selection by `by`, wrapping around the ends.
    fn step(&mut self, by: isize) {
        let shown = self.shown();
        if shown.is_empty() {
            return;
        }
        let at = self.position(&shown) as isize;
        let to = (at + by).rem_euclid(shown.len() as isize) as usize;
        self.selected = Some(shown[to]);
    }

    fn position(&self, shown: &[usize]) -> usize {
        shown
            .iter()
            .position(|index| Some(*index) == self.selected)
            .unwrap_or(0)
    }

    /// `prompt` with the filter, then at most `most` items, in `palette`'s
    /// colours.
    pub fn rows(&mut self, prompt: &str, palette: Palette, most: usize) -> Vec<String> {
        let shown = self.shown();
        let at = self.position(&shown);
        let rows = most.min(shown.len());
        self.scroll = self.scroll.min(at).max((at + 1).saturating_sub(rows));

        let width = render::terminal_width();
        let room = width.saturating_sub(prompt.chars().count() + 6);
        let mut lines = vec![format!(
            "{} {} {} {}",
            palette.accent.paint("?"),
            prompt.bold(),
            palette.muted.paint("›"),
            self.filter.view(room)
        )];
        lines.extend(shown.iter().skip(self.scroll).take(rows).map(|index| {
            let item = render::clip(&self.items[*index], width.saturating_sub(3));
            let active = Some(*index) == self.selected;
            let matched = self
                .matcher
                .fuzzy_indices(&item, self.filter.text())
                .map_or_else(Vec::new, |(_, indices)| indices);
            let text: String = item
                .chars()
                .enumerate()
                .map(|(at, c)| match (matched.contains(&at), active) {
                    (true, _) => palette.name.paint(&c).bold().to_string(),
                    (false, true) => palette.name.paint(&c).to_string(),
                    (false, false) => c.to_string(),
                })
                .collect();
            match active {
                true => format!("{} {text}", palette.accent.paint("❯")),
                false => format!("  {text}"),
            }
        }));
        lines
    }
}

/// The alternate screen in raw mode, left however its user ends. It covers
/// the conversation the terminal showed.
pub struct Screen {
    _covered: focus::Showing,
}

impl Screen {
    pub fn enter() -> Result<Self> {
        terminal::enable_raw_mode()?;
        let screen = Self {
            _covered: focus::Showing::new(None),
        };
        execute!(stdout(), terminal::EnterAlternateScreen, cursor::Hide)?;
        focus::reports(true);
        Ok(screen)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        focus::reports(false);
        _ = execute!(stdout(), cursor::Show, terminal::LeaveAlternateScreen);
        _ = terminal::disable_raw_mode();
    }
}
