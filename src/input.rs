/* -------------------------------------------------------------------------- */
/*                                  input.rs                                  */
/* -------------------------------------------------------------------------- */

//! Text the user types anywhere but the REPL's own prompt, edited by reedline
//! in the configured mode: [`Request`] reads a line below the output, and
//! [`Field`] is typed in as part of a list or screen drawn around it.

use std::borrow::Cow;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::time::Duration;

use crossterm::cursor::{MoveToColumn, MoveUp, SetCursorStyle};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{self, Clear, ClearType};
use nu_ansi_term::{Color, Style};
use reedline::{
    CursorConfig, EditCommand, EditMode, Emacs, EventStatus, Helix, Highlighter, Prompt,
    PromptEditMode, PromptHelixMode, PromptHistorySearch, PromptViMode, Reedline, ReedlineEvent,
    ReedlineRawEvent, Signal, StyledText, Vi,
};
use textwrap::core::display_width;
use unicode_segmentation::UnicodeSegmentation;
use yansi::Paint;

use crate::config::{self, EditMode as Mode};
use crate::focus;
use crate::render::{self, palette};

/// Columns the prompt indicator, `> ` or another, takes before the input.
pub const INDICATOR: usize = 2;

/// An SGR reset, which keeps reedline's prompt colour off what follows.
const RESET: &str = "\x1b[0m";

/// How often a read looks for a reason to break off.
const POLL: Duration = Duration::from_millis(33);

/// The host command Esc gives when it has nothing left to leave.
const DISMISS: &str = "dismiss";

/// Whether the terminal has the kitty keyboard protocol, asked once as one
/// that does not answer takes seconds.
static KITTY: OnceLock<bool> = OnceLock::new();

static SETTINGS: OnceLock<(Mode, bool)> = OnceLock::new();

/// Edits as `editor` says from now on.
pub fn configure(editor: &config::Editor) {
    _ = SETTINGS.set((editor.mode, editor.bracketed_paste));
}

fn settings() -> (Mode, bool) {
    SETTINGS.get().copied().unwrap_or((Mode::Emacs, true))
}

/// The cursor's shape in each mode.
pub fn cursor_config() -> CursorConfig {
    CursorConfig {
        vi_insert: Some(SetCursorStyle::BlinkingBar),
        vi_normal: Some(SetCursorStyle::BlinkingBlock),
        hx_insert: Some(SetCursorStyle::BlinkingBar),
        hx_normal: Some(SetCursorStyle::BlinkingBlock),
        hx_select: Some(SetCursorStyle::BlinkingUnderScore),
        ..CursorConfig::default()
    }
}

fn edit_mode(mode: Mode) -> Box<dyn EditMode> {
    match mode {
        Mode::Emacs => Box::new(Emacs::default()),
        Mode::Vi => Box::new(Vi::default()),
        Mode::Helix => Box::new(Helix::default()),
    }
}

/// The prompt indicator for `mode`.
pub fn indicator(mode: &PromptEditMode) -> &'static str {
    match mode {
        PromptEditMode::Vi(PromptViMode::Normal | PromptViMode::Visual)
        | PromptEditMode::Helix(PromptHelixMode::Normal | PromptHelixMode::Select) => ": ",
        _ => "> ",
    }
}

/// Rows `text` takes after the prompt, with `prefix` columns more before its
/// first line only.
pub fn rows(text: &str, width: usize, prefix: usize) -> usize {
    text.split('\n')
        .enumerate()
        .map(|(index, line)| {
            let prefix = if index == 0 { prefix } else { 0 };
            (prefix + INDICATOR + display_width(line))
                .div_ceil(width)
                .max(1)
        })
        .sum()
}

/// Rows between the first of the input and the one the cursor is on, `at`
/// bytes into `text`.
pub fn rows_to_cursor(text: &str, at: usize, width: usize, prefix: usize) -> usize {
    let before = text.get(..at).unwrap_or(text);
    let (lines, last) = before
        .rsplit_once('\n')
        .map_or((None, before), |(lines, last)| (Some(lines), last));
    let above = lines.map_or(0, |lines| rows(lines, width, prefix));
    let prefix = if lines.is_none() { prefix } else { 0 };
    above + (prefix + INDICATOR + display_width(last)) / width
}

/// Clears the cursor's row and those below, and the `up` rows above it,
/// leaving the cursor where the first of them began.
pub fn erase(up: usize) {
    let mut out = io::stdout();
    let _ = match u16::try_from(up) {
        Ok(0) => execute!(out, MoveToColumn(0), Clear(ClearType::FromCursorDown)),
        up => execute!(
            out,
            MoveToColumn(0),
            MoveUp(up.unwrap_or(u16::MAX)),
            Clear(ClearType::FromCursorDown)
        ),
    };
}

/// Takes note of the terminal's focus from the events `inner` parses.
pub struct Watched {
    inner: Box<dyn EditMode>,
    /// Whether the last event gave the terminal to an external editor.
    lent: bool,
}

impl Watched {
    pub fn new(inner: Box<dyn EditMode>) -> Self {
        Self { inner, lent: false }
    }
}

impl EditMode for Watched {
    fn parse_event(&mut self, event: ReedlineRawEvent) -> ReedlineEvent {
        let event = Event::from(event);
        if std::mem::take(&mut self.lent) {
            focus::reports(true);
        }
        focus::saw(&event);
        let Ok(event) = ReedlineRawEvent::try_from(event) else {
            return ReedlineEvent::None;
        };
        let parsed = self.inner.parse_event(event);
        if parsed == ReedlineEvent::OpenEditor {
            focus::lend();
            self.lent = true;
        }
        parsed
    }

    fn edit_mode(&self) -> PromptEditMode {
        self.inner.edit_mode()
    }

    fn handle_mode_specific_event(&mut self, event: ReedlineEvent) -> EventStatus {
        self.inner.handle_mode_specific_event(event)
    }
}

/// Has Esc dismiss the input once it has no mode or half-typed command to
/// leave: at once in Emacs mode, from normal mode in the others.
struct Dismissing {
    inner: Box<dyn EditMode>,
    /// Whether normal mode may be waiting for the rest of a command.
    pending: bool,
}

impl EditMode for Dismissing {
    fn parse_event(&mut self, event: ReedlineRawEvent) -> ReedlineEvent {
        let event = Event::from(event);
        let key = match &event {
            Event::Key(key) => Some(*key),
            _ => None,
        };
        let Ok(event) = ReedlineRawEvent::try_from(event) else {
            return ReedlineEvent::None;
        };
        let normal = matches!(
            self.edit_mode(),
            PromptEditMode::Vi(PromptViMode::Normal)
                | PromptEditMode::Helix(PromptHelixMode::Normal)
        );
        let modeless = matches!(
            self.edit_mode(),
            PromptEditMode::Default | PromptEditMode::Emacs
        );
        let escape = key.is_some_and(|key| key.code == KeyCode::Esc);
        let pending = std::mem::take(&mut self.pending);
        if escape && (modeless || normal && !pending) {
            return ReedlineEvent::ExecuteHostCommand(DISMISS.into());
        }
        match self.inner.parse_event(event) {
            ReedlineEvent::None => {
                self.pending =
                    normal && key.is_some_and(|key| matches!(key.code, KeyCode::Char(_)));
                ReedlineEvent::None
            }
            // There is none to search.
            ReedlineEvent::SearchHistory => ReedlineEvent::None,
            parsed => parsed,
        }
    }

    fn edit_mode(&self) -> PromptEditMode {
        self.inner.edit_mode()
    }

    fn handle_mode_specific_event(&mut self, event: ReedlineEvent) -> EventStatus {
        self.inner.handle_mode_specific_event(event)
    }
}

/* ---------------------------------- Lines --------------------------------- */

/// How reading a line ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    Entered(String),
    /// Esc, or Ctrl+D with nothing typed.
    Dismissed,
    /// Ctrl+C.
    Interrupted,
}

/// A line to read, under `heading`, all of it taken off the screen when it
/// ends.
#[derive(Default)]
pub struct Request {
    /// Rows above the input, each narrower than the terminal.
    pub heading: Vec<String>,
    /// What is typed already.
    pub text: String,
    /// Show no more of the text than its length.
    pub secret: bool,
}

impl Request {
    /// Reads the line on a blocking thread. Dropped before it ends, it takes
    /// the prompt off the screen first.
    pub async fn read(self) -> io::Result<Line> {
        let wake = Arc::new(AtomicBool::new(false));
        let (done, ended) = mpsc::channel::<()>();
        let _reading = Reading {
            wake: wake.clone(),
            ended,
        };
        tokio::task::spawn_blocking(move || {
            // Dropped last, once the terminal is as it was.
            let _done = done;
            self.read_until(wake)
        })
        .await
        .map_err(io::Error::other)?
    }

    /// Reads the line on this thread.
    pub fn read_blocking(self) -> io::Result<Line> {
        self.read_until(Arc::default())
    }

    fn read_until(mut self, wake: Arc<AtomicBool>) -> io::Result<Line> {
        // As in the REPL's prompt, rows that fill the screen would leave
        // reedline unable to repaint from the first.
        let most = (render::terminal_height() / 2).max(1);
        if self.heading.len() > most {
            self.heading.truncate(most.saturating_sub(1));
            self.heading.push("  …".to_owned());
        }
        let above = self.heading.len();
        // Raw mode before the engine is built, which asks the terminal what it
        // supports, or the answers would be echoed.
        terminal::enable_raw_mode()?;
        focus::reports(true);
        let (mode, paste) = settings();
        let mut engine = Reedline::create()
            .with_edit_mode(Box::new(Dismissing {
                inner: Box::new(Watched::new(edit_mode(mode))),
                pending: false,
            }))
            .with_highlighter(Box::new(Typed {
                secret: self.secret,
            }))
            .with_visual_selection_style(Style::new().reverse())
            .with_ansi_colors(yansi::is_enabled())
            .with_cursor_config(cursor_config())
            .use_kitty_keyboard_enhancement(*KITTY.get_or_init(reedline::kitty_protocol_available))
            .use_bracketed_paste(paste)
            .with_break_signal(wake)
            .with_poll_interval(POLL);
        if !self.secret {
            engine = engine.with_buffer_editor(
                crate::repl::buffer_editor(),
                std::env::temp_dir().join("hey-prompt.md"),
            );
        }
        if !self.text.is_empty() {
            engine.run_edit_commands(&[EditCommand::InsertString(self.text)]);
        }
        let read = engine.read_line(&LinePrompt(self.heading));
        focus::reports(false);
        let width = render::terminal_width().max(1);
        Ok(match read.map_err(io::Error::other)? {
            Signal::Success(text) => {
                erase(above + rows(&text, width, 0));
                Line::Entered(text)
            }
            Signal::CtrlC(typed) => {
                erase(above + rows(&typed, width, 0));
                Line::Interrupted
            }
            Signal::HostCommand(_) | Signal::ExternalBreak(_) => {
                let typed = engine.current_buffer_contents();
                let at = engine.current_insertion_point();
                erase(above + rows_to_cursor(typed, at, width, 0));
                Line::Dismissed
            }
            _ => {
                erase(above + 1);
                Line::Dismissed
            }
        })
    }
}

/// Breaks a read off when dropped, and waits for it to leave the terminal.
struct Reading {
    wake: Arc<AtomicBool>,
    ended: mpsc::Receiver<()>,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.wake.store(true, Ordering::Relaxed);
        _ = self.ended.recv();
    }
}

struct Typed {
    secret: bool,
}

impl Highlighter for Typed {
    fn highlight(&self, line: &str, _cursor: usize) -> StyledText {
        let shown = match self.secret {
            // One per byte, as reedline finds the cursor by its byte offset.
            true => "*".repeat(line.len()),
            false => line.to_owned(),
        };
        let mut styled = StyledText::new();
        styled.push((Style::new().fg(palette().input.into()), shown));
        styled
    }
}

/// With these rows above the input.
struct LinePrompt(Vec<String>);

impl Prompt for LinePrompt {
    fn render_prompt_left(&self) -> Cow<'_, str> {
        let rows = self.0.iter().map(|row| format!("{RESET}{row}\n"));
        Cow::Owned(rows.chain([RESET.to_owned()]).collect())
    }

    fn render_prompt_right(&self) -> Cow<'_, str> {
        Cow::Borrowed("")
    }

    fn render_prompt_indicator(&self, mode: PromptEditMode) -> Cow<'_, str> {
        Cow::Borrowed(indicator(&mode))
    }

    fn render_prompt_multiline_indicator(&self) -> Cow<'_, str> {
        Cow::Borrowed("  ")
    }

    fn render_prompt_history_search_indicator(&self, _: PromptHistorySearch) -> Cow<'_, str> {
        Cow::Borrowed("? ")
    }

    fn get_prompt_color(&self) -> Color {
        palette().accent.into()
    }

    fn get_indicator_color(&self) -> Color {
        palette().accent.into()
    }
}

/* --------------------------------- Fields --------------------------------- */

/// What a key did in a [`Field`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// The text is another.
    Changed,
    /// At most the cursor moved.
    Kept,
    Submit,
    Dismiss,
    /// Up or down, for the list the field is part of.
    Up,
    Down,
}

/// A line of text typed as part of a screen, which reads the keys and draws
/// it. Reedline's engine holds the text and runs what its edit mode makes of
/// each key, without reading or painting itself.
pub struct Field {
    /// Always there until dropped.
    engine: Option<Box<Reedline>>,
    mode: SharedMode,
}

impl Field {
    /// Holds `text`, with the cursor after it.
    pub fn new(text: &str) -> Self {
        Self::in_mode(settings().0, text)
    }

    fn in_mode(mode: Mode, text: &str) -> Self {
        let mode = SharedMode(Arc::new(Mutex::new(Dismissing {
            inner: edit_mode(mode),
            pending: false,
        })));
        let mut engine = Reedline::create().with_edit_mode(Box::new(mode.clone()));
        engine.run_edit_commands(&[EditCommand::InsertString(text.to_owned())]);
        Self {
            engine: Some(Box::new(engine)),
            mode,
        }
    }

    fn engine(&self) -> &Reedline {
        self.engine.as_ref().expect("held until dropped")
    }

    fn edit(&mut self, commands: &[EditCommand]) {
        let engine = self.engine.as_mut().expect("held until dropped");
        engine.run_edit_commands(commands);
    }

    pub fn text(&self) -> &str {
        self.engine().current_buffer_contents()
    }

    pub fn is_empty(&self) -> bool {
        self.text().is_empty()
    }

    pub fn key(&mut self, key: KeyEvent) -> Key {
        let Ok(event) = ReedlineRawEvent::try_from(Event::Key(key)) else {
            return Key::Kept;
        };
        let text = self.text().to_owned();
        let mode = self.mode.edit_mode();
        let event = self.mode.parse_event(event);
        let did = self.run(event).unwrap_or(Key::Kept);
        self.settle(&mode);
        match did {
            Key::Kept if self.text() != text => Key::Changed,
            did => did,
        }
    }

    /// Runs `event`; `None` when it does not apply, so that the next of an
    /// [`ReedlineEvent::UntilFound`] is tried.
    fn run(&mut self, event: ReedlineEvent) -> Option<Key> {
        let edit = match event {
            ReedlineEvent::Edit(mut commands) => {
                // A field is one line.
                commands.retain(|command| *command != EditCommand::InsertNewline);
                commands
            }
            ReedlineEvent::Left => vec![EditCommand::MoveLeft { select: false }],
            ReedlineEvent::Right => vec![EditCommand::MoveRight { select: false }],
            ReedlineEvent::ToStart => vec![EditCommand::MoveToStart { select: false }],
            ReedlineEvent::ToEnd => vec![EditCommand::MoveToEnd { select: false }],
            ReedlineEvent::Esc => vec![self.stay(false)],
            ReedlineEvent::CtrlD if !self.is_empty() => vec![EditCommand::Delete],
            ReedlineEvent::CtrlC | ReedlineEvent::CtrlD => return Some(Key::Dismiss),
            ReedlineEvent::ExecuteHostCommand(command) if command == DISMISS => {
                return Some(Key::Dismiss);
            }
            ReedlineEvent::Enter | ReedlineEvent::Submit | ReedlineEvent::SubmitOrNewline => {
                return Some(Key::Submit);
            }
            ReedlineEvent::Up | ReedlineEvent::PreviousHistory => return Some(Key::Up),
            ReedlineEvent::Down | ReedlineEvent::NextHistory => return Some(Key::Down),
            ReedlineEvent::Multiple(events) => {
                let mut did = None;
                for event in events {
                    match self.run(event) {
                        Some(Key::Kept) => did = Some(Key::Kept),
                        Some(ends) => return Some(ends),
                        None => {}
                    }
                }
                return did;
            }
            ReedlineEvent::UntilFound(events) => {
                return events.into_iter().find_map(|event| self.run(event));
            }
            _ => return None,
        };
        self.edit(&edit);
        Some(Key::Kept)
    }

    /// Puts the cursor where the mode lets it rest, which reedline does as it
    /// paints: on a character in normal mode, and selecting it in visual.
    fn settle(&mut self, before: &PromptEditMode) {
        let mode = self.mode.edit_mode();
        let selecting = matches!(
            mode,
            PromptEditMode::Vi(PromptViMode::Visual)
                | PromptEditMode::Helix(PromptHelixMode::Select)
        );
        if mode != *before {
            let stay = self.stay(selecting);
            self.edit(&[stay]);
        }
    }

    fn stay(&self, select: bool) -> EditCommand {
        EditCommand::MoveToPosition {
            position: self.engine().current_insertion_point(),
            select,
        }
    }

    /// The text in `width` columns, scrolled to keep the cursor in view and
    /// drawn as an inverted character, or an underlined one where a modal
    /// editor inserts before it.
    pub fn view(&self, width: usize) -> String {
        let mode = self.mode.edit_mode();
        let inserting = matches!(
            mode,
            PromptEditMode::Vi(PromptViMode::Insert)
                | PromptEditMode::Helix(PromptHelixMode::Insert)
        );
        let (selected, cells) = (self.engine().current_selection(), self.window(width));
        let within = |at: usize| selected.is_some_and(|(from, to)| from <= at && at < to);
        let wide = selected.is_some_and(|(from, to)| {
            self.text()
                .get(from..to)
                .is_some_and(|text| text.graphemes(true).count() > 1)
        });
        let cursor = self.engine().current_insertion_point();
        cells
            .into_iter()
            .map(|(at, cell)| match at == cursor {
                true if !yansi::is_enabled() => format!("▏{cell}"),
                true if inserting || wide => cell.underline().to_string(),
                true => cell.invert().to_string(),
                false if within(at) => cell.invert().to_string(),
                false => cell.to_owned(),
            })
            .collect()
    }

    /// The characters that show in `width` columns, each with its offset. The
    /// cursor's is among them, a space when it is after the text.
    fn window(&self, width: usize) -> Vec<(usize, &str)> {
        let text = self.text();
        let cursor = self.engine().current_insertion_point();
        let mut cells: Vec<(usize, &str)> = text
            .grapheme_indices(true)
            .map(|(at, cell)| match cell.contains(char::is_control) {
                true => (at, " "),
                false => (at, cell),
            })
            .collect();
        if cursor >= text.len() {
            cells.push((cursor, " "));
        }
        let at = cells
            .iter()
            .rposition(|(at, _)| *at <= cursor)
            .unwrap_or_default();
        let mut used = display_width(cells[at].1);
        let mut fits = |cell: &(usize, &str)| {
            used += display_width(cell.1);
            used <= width
        };
        let before = cells[..at].iter().rev().take_while(|c| fits(c)).count();
        // Only once all before the cursor shows is there room after it.
        let after = match before == at {
            true => cells[at + 1..].iter().take_while(|c| fits(c)).count(),
            false => 0,
        };
        cells.drain(at + 1 + after..);
        cells.drain(..at - before);
        cells
    }
}

impl Default for Field {
    fn default() -> Self {
        Self::new("")
    }
}

impl Drop for Field {
    fn drop(&mut self) {
        // Reedline leaves raw mode as it is dropped, which the screen this
        // field is part of still needs.
        let raw = terminal::is_raw_mode_enabled().unwrap_or(false);
        drop(self.engine.take());
        if raw {
            _ = terminal::enable_raw_mode();
        }
    }
}

/// An edit mode the engine asks for its state while a [`Field`] feeds it keys.
#[derive(Clone)]
struct SharedMode(Arc<Mutex<Dismissing>>);

impl SharedMode {
    fn lock(&self) -> MutexGuard<'_, Dismissing> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl EditMode for SharedMode {
    fn parse_event(&mut self, event: ReedlineRawEvent) -> ReedlineEvent {
        self.lock().parse_event(event)
    }

    fn edit_mode(&self) -> PromptEditMode {
        self.lock().edit_mode()
    }

    fn handle_mode_specific_event(&mut self, event: ReedlineEvent) -> EventStatus {
        self.lock().handle_mode_specific_event(event)
    }
}

/// Whether `key` is Ctrl with `letter`.
pub fn is_control(key: KeyEvent, letter: char) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char(letter)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(field: &mut Field, keys: &str) -> Key {
        keys.chars()
            .map(|c| {
                field.key(KeyEvent::from(match c {
                    '\u{1b}' => KeyCode::Esc,
                    '\n' => KeyCode::Enter,
                    c => KeyCode::Char(c),
                }))
            })
            .last()
            .unwrap()
    }

    fn shown(field: &Field, width: usize) -> String {
        let cells = field.window(width);
        cells.into_iter().map(|(_, cell)| cell).collect()
    }

    #[test]
    fn edits_by_grapheme_and_word() {
        let mut field = Field::in_mode(Mode::Emacs, "café crème 🇵🇹");
        field.key(KeyCode::Left.into());
        assert_eq!(field.key(KeyCode::Backspace.into()), Key::Changed);
        assert_eq!(field.text(), "café crème🇵🇹");
        assert_eq!(field.key(KeyCode::Right.into()), Key::Kept);
        typed(&mut field, "!");
        assert_eq!(field.text(), "café crème🇵🇹!");
        field.key(KeyCode::Home.into());
        field.key(KeyCode::Delete.into());
        typed(&mut field, "C");
        assert_eq!(field.text(), "Café crème🇵🇹!");
        field.key(KeyCode::End.into());
        field.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(field.text(), "");
    }

    #[test]
    fn keys_reach_the_list_around_a_field() {
        let mut field = Field::in_mode(Mode::Emacs, "");
        assert_eq!(field.key(KeyCode::Up.into()), Key::Up);
        assert_eq!(field.key(KeyCode::Down.into()), Key::Down);
        assert_eq!(typed(&mut field, "a"), Key::Changed);
        assert_eq!(typed(&mut field, "\n"), Key::Submit);
        assert_eq!(typed(&mut field, "\u{1b}"), Key::Dismiss);
    }

    #[test]
    fn vi_mode_edits_and_leaves_insert_before_dismissing() {
        let mut field = Field::in_mode(Mode::Vi, "one two three");
        assert_eq!(typed(&mut field, "\u{1b}"), Key::Kept);
        assert_eq!(typed(&mut field, "bb"), Key::Kept);
        assert_eq!(typed(&mut field, "dw"), Key::Changed);
        assert_eq!(field.text(), "one three");
        typed(&mut field, "u");
        assert_eq!(field.text(), "one two three");
        typed(&mut field, "0cwsix\u{1b}");
        assert_eq!(field.text(), "six two three");
        assert_eq!(typed(&mut field, "j"), Key::Down);
        assert_eq!(typed(&mut field, "k"), Key::Up);
        // Esc first drops a half-typed command.
        assert_eq!(typed(&mut field, "d\u{1b}"), Key::Kept);
        assert_eq!(typed(&mut field, "\u{1b}"), Key::Dismiss);
        assert_eq!(typed(&mut field, "\n"), Key::Submit);
    }

    #[test]
    fn vi_visual_mode_selects() {
        let mut field = Field::in_mode(Mode::Vi, "abcdef");
        typed(&mut field, "\u{1b}0v");
        assert_eq!(field.engine().current_selection(), Some((0, 1)));
        typed(&mut field, "ll");
        assert_eq!(field.engine().current_selection(), Some((0, 3)));
        typed(&mut field, "d");
        assert_eq!(field.text(), "def");
        typed(&mut field, "v\u{1b}");
        assert_eq!(typed(&mut field, "x"), Key::Changed);
        assert_eq!(field.text(), "ef");
    }

    #[test]
    fn helix_mode_edits() {
        let mut field = Field::in_mode(Mode::Helix, "ab");
        assert_eq!(typed(&mut field, "c"), Key::Changed);
        assert_eq!(typed(&mut field, "\u{1b}"), Key::Kept);
        assert_eq!(typed(&mut field, "\u{1b}"), Key::Dismiss);
        assert_eq!(field.text(), "abc");
    }

    #[test]
    fn window_keeps_the_cursor_in_sight() {
        let mut field = Field::in_mode(Mode::Emacs, "abcdef");
        assert_eq!(shown(&field, 4), "def ");
        field.key(KeyCode::Left.into());
        field.key(KeyCode::Left.into());
        assert_eq!(shown(&field, 4), "bcde");
        field.key(KeyCode::Home.into());
        assert_eq!(shown(&field, 4), "abcd");
        assert_eq!(shown(&Field::in_mode(Mode::Emacs, "話題話題"), 5), "話題 ");
    }

    #[test]
    fn only_the_first_input_line_wraps_with_the_prefix() {
        assert_eq!(rows("12345\n12345", 10, 0), 2);
        assert_eq!(rows("12345\n12345", 10, display_width("話題")), 3);
        assert_eq!(rows_to_cursor("12345\n12345", 8, 10, 4), 2);
        assert_eq!(rows_to_cursor("12345\n12345", 2, 10, 4), 0);
    }

    #[test]
    fn a_secret_shows_only_its_length() {
        let shown = Typed { secret: true }.highlight("s3cret", 0);
        assert_eq!(shown.raw_string(), "******");
    }
}
