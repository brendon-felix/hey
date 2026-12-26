/* -------------------------------------------------------------------------- */
/*                               repl/editor.rs                               */
/* -------------------------------------------------------------------------- */

use std::borrow::Cow;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crossterm::cursor::{MoveToColumn, MoveUp, SetCursorStyle};
use crossterm::execute;
use crossterm::terminal::{Clear, ClearType};
use fuzzy_matcher::skim::SkimMatcherV2;
use nu_ansi_term::{Color, Style};
use reedline::{
    ColumnarMenu, Completer, CompletionResult, CursorConfig, DefaultHinter, EditCommand, EditMode,
    Emacs, FileBackedHistory, Helix, Highlighter, Hinter, History, HistoryItem, KeyCode,
    KeyModifiers, Keybindings, MenuBuilder, Prompt, PromptEditMode, PromptHelixMode,
    PromptHistorySearch, PromptHistorySearchStatus, PromptViMode, Reedline, ReedlineEvent,
    ReedlineMenu, RepaintSignal, Signal, Span, StatusLine, StyledText, Suggestion, Vi,
    default_emacs_keybindings, default_helix_insert_keybindings, default_helix_normal_keybindings,
    default_vi_insert_keybindings, default_vi_normal_keybindings, default_vi_visual_keybindings,
};
use textwrap::core::display_width;

use super::commands::{self, Arg, COMMANDS};
use super::mentions::{self as host, HostIndex, Index, Mentions};
use super::models;
use super::outbox::Outbox;
use crate::config::{self, EditMode as Mode, RightPrompt};
use crate::focus;
use crate::mention::{self, Mention, Reference};
use crate::render::{self, Palette, palette, screen};

const MENU: &str = "completion_menu";

/// How often the editor looks for output to show while it waits for keys,
/// and so how smoothly an answer streams above it.
const POLL: Duration = Duration::from_millis(33);

/// Columns the prompt indicator, `> ` or another, takes before the input.
const INDICATOR: usize = 2;

/// What the right prompt shows: how full the context is, plan mode, the goal
/// and how long the answer has taken.
#[derive(Debug, Default)]
pub struct Status {
    pub context: Option<u64>,
    pub window: Option<u32>,
    /// Whether the conversation is in plan mode.
    pub plan: bool,
    /// The condition `/goal` set.
    pub goal: Option<String>,
    /// When the answer in progress began, which the prompt counts from.
    pub began: Option<Instant>,
    /// How long the latest answer took, once it ended.
    pub elapsed: Option<Duration>,
}

impl Status {
    fn short(&self) -> String {
        let context = self.context.map(|used| match self.window {
            Some(window) => format!(
                "{}/{}",
                render::tokens(used),
                render::tokens(u64::from(window))
            ),
            None => render::tokens(used),
        });
        let goal = self.goal.as_ref().map(|_| "goal".to_owned());
        self.parts(context, goal)
    }

    fn full(&self) -> String {
        let context = self.context.map(|used| match self.window {
            Some(window) => format!(
                "{} / {} tokens",
                render::tokens(used),
                render::tokens(u64::from(window))
            ),
            None => format!("{} tokens", render::tokens(used)),
        });
        let goal = self.goal.as_ref().map(|goal| format!("goal: {goal}"));
        self.parts(context, goal)
    }

    fn parts(&self, context: Option<String>, goal: Option<String>) -> String {
        let plan = self.plan.then(|| "plan".to_owned());
        let took = self
            .began
            .map(|began| began.elapsed())
            .or(self.elapsed)
            .map(render::live_clock);
        plan.into_iter()
            .chain(context)
            .chain(goal)
            .chain(took)
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

pub type SharedStatus = Arc<Mutex<Status>>;

pub enum Read {
    /// Enter: what was typed, still shown above the cursor.
    Line(String),
    /// Ctrl+Q: what was typed, to send once the answer in progress ends.
    Queue(String),
    /// Ctrl+S: what was typed, to send at once, stopping the answer.
    Now(String),
    /// Alt+Up: manage the messages waiting to be sent.
    Manage,
    /// Ctrl+V: attach the clipboard's image.
    Paste,
    /// Ctrl+X: show the conversation as an outline, full-screen.
    Outline,
    /// Ctrl+G: reopen the latest user message for editing.
    EditLatest,
    /// Ctrl+C, with what was typed.
    Interrupted(String),
    /// Something outside the editor needs the terminal. What was typed
    /// stays, for the next read.
    Woken,
    Exit,
}

/// What keys bound to [`ReedlineEvent::ExecuteHostCommand`] ask for.
const QUEUE: &str = "queue";
const NOW: &str = "now";
const MANAGE: &str = "manage";
const PASTE: &str = "paste";
const OUTLINE: &str = "outline";
const EDIT_LATEST: &str = "edit_latest";

pub struct Editor {
    line_editor: Reedline,
    prompt: HeyPrompt,
    /// Breaks a read, for [`Read::Woken`].
    wake: Arc<AtomicBool>,
    repaint: RepaintSignal,
}

impl Editor {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: &config::Editor,
        colors: bool,
        status: SharedStatus,
        outbox: Outbox,
        choices: Choices,
        index: &Index,
        wake: Arc<AtomicBool>,
    ) -> Self {
        let completer = InputCompleter {
            choices,
            mentions: Mentions::new(index.clone()),
            index: index.clone(),
            matcher: SkimMatcherV2::default(),
        };
        let at_start = Arc::new(AtomicBool::new(true));
        let mut line_editor = Reedline::create()
            .with_edit_mode(Box::new(SlashGuard {
                inner: edit_mode(config.mode),
                at_start: at_start.clone(),
                lent: false,
            }))
            .with_completer(Box::new(completer))
            .with_transient_prompt(Box::new(HeyPrompt::Submitted))
            .with_highlighter(Box::new(InputHighlighter(index.clone(), at_start)))
            .with_status_line(Box::new(InputHelp(index.clone())))
            .with_buffer_editor(buffer_editor(), std::env::temp_dir().join("hey-prompt.md"))
            .with_history_exclusion_prefix(Some(" ".into()))
            .with_ansi_colors(colors)
            .with_cursor_config(CursorConfig {
                vi_insert: Some(SetCursorStyle::BlinkingBar),
                vi_normal: Some(SetCursorStyle::BlinkingBlock),
                hx_insert: Some(SetCursorStyle::BlinkingBar),
                hx_normal: Some(SetCursorStyle::BlinkingBlock),
                hx_select: Some(SetCursorStyle::BlinkingUnderScore),
                ..CursorConfig::default()
            })
            .use_kitty_keyboard_enhancement(true)
            .use_bracketed_paste(config.bracketed_paste)
            .with_break_signal(wake.clone())
            .with_external_printer(screen::Feed)
            .with_poll_interval(POLL)
            .with_mouse_click(reedline::MouseClickMode::EnabledWithOsc133);

        if config.history
            && let Some(path) = config::config_dir().map(|dir| dir.join("history.txt"))
        {
            let history = std::fs::create_dir_all(path.parent().unwrap_or(&path))
                .map_err(reedline::ReedlineError::from)
                .and_then(|()| FileBackedHistory::with_file(config.history_size, path));
            match history {
                Ok(history) => line_editor = line_editor.with_history(Box::new(history)),
                Err(error) => render::notice(&format!("input history disabled: {error}")),
            }
        }
        let repaint = line_editor.repaint_signal();
        Self {
            line_editor: styled(line_editor, palette()),
            prompt: HeyPrompt::Editing {
                status,
                outbox,
                colors,
                project: String::new(),
                right: config.right_prompt,
                above: Cell::new(0),
            },
            wake,
            repaint,
        }
    }

    /// Sets the registered project at this terminal, if any.
    pub fn set_project(&mut self, name: Option<&str>) {
        if let HeyPrompt::Editing { project, .. } = &mut self.prompt {
            *project = name
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .collect();
        }
    }

    /// Redraws the menu and hints in the current theme's colours.
    pub fn restyle(&mut self) {
        // Reedline only takes these styles by value, as it is built.
        let line_editor = std::mem::replace(&mut self.line_editor, Reedline::create());
        self.line_editor = styled(line_editor, palette());
    }

    /// Redraws the prompt in place while a line is being read.
    pub fn repaint_signal(&self) -> RepaintSignal {
        self.repaint.clone()
    }

    /// Ends a read in progress with [`Read::Woken`].
    pub fn waker(&self) -> Arc<AtomicBool> {
        self.wake.clone()
    }

    /// Reads a line, or a key that sends one another way. A read that
    /// breaks off leaves the prompt where it is, to be drawn again in place
    /// by the next; Ctrl+C takes it off the screen.
    pub fn read(&mut self) -> Read {
        // Raw mode first, or the terminal's answer would be echoed. The read
        // sets it as well, and leaves it.
        if crossterm::terminal::enable_raw_mode().is_ok() {
            focus::reports(true);
        }
        let read = self.line_editor.read_line(&self.prompt);
        focus::reports(false);
        match read {
            Ok(Signal::Success(line)) => Read::Line(line),
            Ok(Signal::HostCommand(command)) => self.host_command(&command),
            Ok(Signal::ExternalBreak(_)) => Read::Woken,
            Ok(Signal::CtrlC(typed)) => {
                erase(
                    self.above()
                        + rows(
                            &typed,
                            render::terminal_width().max(1),
                            self.project_width(),
                        ),
                );
                Read::Interrupted(typed)
            }
            Ok(_) => Read::Exit,
            Err(error) => {
                render::error(&error);
                Read::Exit
            }
        }
    }

    /// Takes `line`, submitted with Enter, off the screen.
    pub fn unprint(&self, line: &str) {
        // Submitted lines have no project prefix.
        erase(rows(line, render::terminal_width().max(1), 0));
    }

    pub fn has_draft(&self) -> bool {
        !self.line_editor.current_buffer_contents().is_empty()
    }

    /// Types `text` at the cursor.
    pub fn type_text(&mut self, text: &str) {
        self.line_editor
            .run_edit_commands(&[EditCommand::InsertString(text.to_owned())]);
    }

    /// Puts `text` in the input, before what is typed there.
    pub fn insert(&mut self, text: &str) {
        let commands = match self.line_editor.current_buffer_contents().is_empty() {
            true => vec![EditCommand::InsertString(text.to_owned())],
            false => vec![
                EditCommand::MoveToStart { select: false },
                EditCommand::InsertString(format!("{text}\n")),
                EditCommand::MoveToEnd { select: false },
            ],
        };
        self.line_editor.run_edit_commands(&commands);
    }

    /// What a key sending the input another way asks for, the input taken
    /// and kept in history as a submitted line would be.
    fn host_command(&mut self, command: &str) -> Read {
        let send = match command {
            QUEUE => Read::Queue,
            NOW => Read::Now,
            MANAGE => return Read::Manage,
            PASTE => return Read::Paste,
            OUTLINE => return Read::Outline,
            EDIT_LATEST => return Read::EditLatest,
            _ => return Read::Woken,
        };
        let typed = self.line_editor.current_buffer_contents().to_owned();
        self.line_editor.run_edit_commands(&[EditCommand::Clear]);
        if !typed.trim().is_empty() && !typed.starts_with(' ') {
            let saved = self
                .line_editor
                .history_mut()
                .save(HistoryItem::from_command_line(&typed));
            if let Err(error) = saved {
                render::notice(&format!("not kept in history: {error}"));
            }
        }
        send(typed)
    }

    /// Takes the prompt off the screen after a read that broke off, leaving
    /// the cursor where it began, which the next read draws it from again.
    /// What is drawn meanwhile must leave the cursor there too.
    pub fn erase_prompt(&self) {
        let width = render::terminal_width().max(1);
        let typed = self.line_editor.current_buffer_contents();
        let before = typed
            .get(..self.line_editor.current_insertion_point())
            .unwrap_or(typed);
        let (lines, last) = before
            .rsplit_once('\n')
            .map_or((None, before), |(lines, last)| (Some(lines), last));
        let project = self.project_width();
        let above_cursor = self.above() + lines.map_or(0, |lines| rows(lines, width, project));
        let prefix = if lines.is_none() { project } else { 0 };
        erase(above_cursor + (prefix + INDICATOR + display_width(last)) / width);
    }

    /// Rows the prompt showed above the input when last drawn.
    fn above(&self) -> usize {
        match &self.prompt {
            HeyPrompt::Editing { above, .. } => above.get(),
            HeyPrompt::Submitted => 0,
        }
    }

    fn project_width(&self) -> usize {
        match &self.prompt {
            HeyPrompt::Editing { project, .. } => display_width(project),
            HeyPrompt::Submitted => 0,
        }
    }

    pub fn clear_screen(&mut self) {
        if let Err(error) = self.line_editor.clear_screen() {
            render::error(&error);
        }
    }
}

/// Rows `text` takes after the prompt, with the project on its first line only.
fn rows(text: &str, width: usize, project: usize) -> usize {
    text.split('\n')
        .enumerate()
        .map(|(index, line)| {
            let prefix = if index == 0 { project } else { 0 };
            (prefix + INDICATOR + display_width(line))
                .div_ceil(width)
                .max(1)
        })
        .sum()
}

/// Clears the cursor's row and those below, and the `up` rows above it,
/// leaving the cursor where the first of them began.
fn erase(up: usize) {
    let mut out = std::io::stdout();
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

/// The parts of `line_editor` that keep their colours: the completion menu,
/// history hints and the selection.
fn styled(line_editor: Reedline, palette: Palette) -> Reedline {
    line_editor
        .with_menu(ReedlineMenu::EngineCompleter(Box::new(completion_menu(
            palette,
        ))))
        .with_hinter(Box::new(MessageHinter {
            history: DefaultHinter::default().with_style(fg(palette.muted)),
            command: false,
            tall: false,
        }))
        .with_visual_selection_style(Style::new().reverse())
}

/// Nushell's default completion menu: plain columns, or one suggestion per row
/// with its description alongside.
fn completion_menu(palette: Palette) -> ColumnarMenu {
    ColumnarMenu::default()
        .with_name(MENU)
        .with_columns(4)
        .with_column_width(Some(20))
        .with_column_padding(2)
        .with_text_style(fg(palette.name))
        .with_selected_text_style(fg(palette.name).reverse())
        .with_description_text_style(fg(palette.muted))
        .with_match_text_style(fg(palette.name).underline())
        .with_selected_match_text_style(fg(palette.name).underline().reverse())
}

fn fg(color: render::Color) -> Style {
    Style::new().fg(color.into())
}

impl From<render::Color> for Color {
    fn from(color: render::Color) -> Self {
        match color {
            render::Color::Default => Self::Default,
            render::Color::Ansi(index) => Self::Fixed(index),
            render::Color::Rgb(r, g, b) => Self::Rgb(r, g, b),
        }
    }
}

fn edit_mode(mode: Mode) -> Box<dyn EditMode> {
    match mode {
        Mode::Emacs => Box::new(Emacs::new(with_bindings(default_emacs_keybindings()))),
        Mode::Vi => Box::new(Vi::new(
            with_bindings(default_vi_insert_keybindings()),
            with_menu_bindings(default_vi_normal_keybindings()),
            default_vi_visual_keybindings(),
        )),
        Mode::Helix => Box::new(
            Helix::default()
                .with_insert_keybindings(with_bindings(default_helix_insert_keybindings()))
                .with_normal_keybindings(with_menu_bindings(default_helix_normal_keybindings())),
        ),
    }
}

/// Bindings for modes that insert text: menus, plus `/` and `@` opening the
/// completion menu, Ctrl+R searching history and Ctrl+O composing in `$EDITOR`.
fn with_bindings(keybindings: Keybindings) -> Keybindings {
    let mut keybindings = with_menu_bindings(keybindings);
    for sigil in ['/', '@'] {
        keybindings.add_binding(
            KeyModifiers::NONE,
            KeyCode::Char(sigil),
            ReedlineEvent::Multiple(vec![
                ReedlineEvent::Edit(vec![EditCommand::InsertChar(sigil)]),
                ReedlineEvent::Menu(MENU.into()),
            ]),
        );
    }
    keybindings.add_binding(
        KeyModifiers::CONTROL,
        KeyCode::Char('r'),
        ReedlineEvent::SearchHistory,
    );
    keybindings.add_binding(
        KeyModifiers::CONTROL,
        KeyCode::Char('o'),
        ReedlineEvent::OpenEditor,
    );
    keybindings
}

fn with_menu_bindings(mut keybindings: Keybindings) -> Keybindings {
    keybindings.add_binding(
        KeyModifiers::NONE,
        KeyCode::Tab,
        ReedlineEvent::UntilFound(vec![
            ReedlineEvent::HistoryHintComplete,
            ReedlineEvent::Menu(MENU.into()),
            ReedlineEvent::MenuNext,
        ]),
    );
    keybindings.add_binding(
        KeyModifiers::SHIFT,
        KeyCode::BackTab,
        ReedlineEvent::MenuPrevious,
    );
    for (modifiers, key, command) in [
        (KeyModifiers::CONTROL, KeyCode::Char('q'), QUEUE),
        (KeyModifiers::CONTROL, KeyCode::Char('s'), NOW),
        (KeyModifiers::ALT, KeyCode::Up, MANAGE),
        (KeyModifiers::CONTROL, KeyCode::Char('v'), PASTE),
        (KeyModifiers::CONTROL, KeyCode::Char('x'), OUTLINE),
        (KeyModifiers::CONTROL, KeyCode::Char('g'), EDIT_LATEST),
    ] {
        keybindings.add_binding(
            modifiers,
            key,
            ReedlineEvent::ExecuteHostCommand(command.into()),
        );
    }
    keybindings
}

/// History hints on messages only. Tab takes a hint before opening the menu,
/// and on a command line the commands and their arguments are the better
/// completion.
struct MessageHinter {
    history: DefaultHinter,
    command: bool,
    /// The history hint was too tall to show, so none is offered.
    tall: bool,
}

/// Newlines a hint may hold: one makes it two rows. A taller one moves the
/// prompt too far when it appears at the bottom of the screen; such a
/// message is still reachable through history with Up.
const HINT_NEWLINES: usize = 1;

impl Hinter for MessageHinter {
    fn handle(
        &mut self,
        line: &str,
        pos: usize,
        history: &dyn History,
        use_ansi_coloring: bool,
        cwd: &str,
    ) -> String {
        self.command = line.starts_with('/');
        self.tall = false;
        if self.command {
            return String::new();
        }
        let hint = self
            .history
            .handle(line, pos, history, use_ansi_coloring, cwd);
        if hint.matches('\n').count() > HINT_NEWLINES {
            self.tall = true;
            return String::new();
        }
        hint
    }

    fn complete_hint(&self) -> String {
        match self.command || self.tall {
            true => String::new(),
            false => self.history.complete_hint(),
        }
    }

    fn next_hint_token(&self) -> String {
        match self.command || self.tall {
            true => String::new(),
            false => self.history.next_hint_token(),
        }
    }

    fn continues_text_before_cursor(&self) -> bool {
        self.history.continues_text_before_cursor()
    }
}

/// `$VISUAL`, else `$EDITOR`, else `vi`, split into program and arguments so
/// values like `code --wait` work.
pub fn buffer_editor() -> std::process::Command {
    let mut words = editor_words().into_iter();
    let program = words.next().unwrap_or_else(default_editor);
    let mut command = std::process::Command::new(program);
    command.args(words);
    command
}

fn default_editor() -> String {
    if cfg!(windows) { "notepad" } else { "vi" }.into()
}

/// The editor to use as a command line: `$VISUAL` or `$EDITOR` when what it
/// names can be found, else the first of the usual editors that can be.
fn editor_words() -> Vec<String> {
    let set = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .map(|editor| {
            editor
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        });
    let usual = ["zed", "code", "nvim", "hx", "vim", "vi", "nano", "notepad"]
        .into_iter()
        .map(|name| vec![name.to_owned()]);
    set.chain(usual)
        .find(|words| words.first().is_some_and(|program| on_path(program)))
        .unwrap_or_else(|| vec![default_editor()])
}

/// Whether `program` is a path to a file, or is found in `$PATH`.
fn on_path(program: &str) -> bool {
    which::which(program).is_ok()
}

/// Why no editor could be started, naming the one tried.
pub fn editor_error(error: &std::io::Error) -> String {
    let words = editor_words();
    format!(
        "cannot start `{}`: {error}; set $VISUAL or $EDITOR to an editor on your PATH",
        words.join(" ")
    )
}

/// What slash commands and their arguments complete to, besides what the
/// host offers.
pub struct Choices {
    pub thinking: Vec<String>,
    pub themes: Vec<String>,
    pub hosts: Vec<String>,
}

impl Choices {
    /// Commands and the host's skills after `/`, then a command's argument.
    fn suggestions(
        &self,
        before: &str,
        index: &HostIndex,
        matcher: &SkimMatcherV2,
    ) -> Vec<Suggestion> {
        let Some(typed) = before.strip_prefix('/') else {
            return Vec::new();
        };
        let Some((word, arg)) = typed.split_once(' ') else {
            let span = Span::new(0, before.len());
            let commands = COMMANDS
                .iter()
                .filter(|spec| spec.name.starts_with(typed))
                .map(|spec| Suggestion {
                    value: format!("/{}", spec.name),
                    description: Some(spec.about.into()),
                    span,
                    append_whitespace: spec.arg.is_some(),
                    ..Suggestion::default()
                });
            let prompts = index
                .prompts
                .iter()
                .filter(|prompt| {
                    prompt.command().starts_with(typed)
                        || format!("{}:{}", prompt.server, prompt.name).starts_with(typed)
                })
                .map(|prompt| Suggestion {
                    value: format!("/{}", prompt.command()),
                    description: prompt.description.clone(),
                    span,
                    append_whitespace: true,
                    ..Suggestion::default()
                });
            return commands.chain(prompts).collect();
        };
        let start = before.len() - arg.len();
        let span = Span::new(start, before.len());
        let values = match commands::find(word).and_then(|spec| spec.arg) {
            Some(Arg::Model) => return models::suggestions(&index.models, arg.trim(), span),
            Some(Arg::Thinking) => &self.thinking,
            Some(Arg::Theme) => &self.themes,
            Some(Arg::Host) => &self.hosts,
            Some(Arg::Thread) => {
                return host::thread_matches(matcher, &index.threads, arg.trim())
                    .map(|summary| host::thread_suggestion(summary, span))
                    .collect();
            }
            Some(Arg::Agent) => {
                return host::agent_matches(matcher, &index.agents, arg.trim())
                    .map(|info| host::agent_suggestion(info, span))
                    .collect();
            }
            Some(Arg::Focus | Arg::Condition | Arg::Path | Arg::McpServer) | None => {
                return Vec::new();
            }
        };
        values
            .iter()
            .filter(|value| value.contains(arg.trim()))
            .map(|value| Suggestion {
                value: value.clone(),
                span,
                ..Suggestion::default()
            })
            .collect()
    }
}

/// Slash commands, skills and command arguments on a command line, `@`
/// mentions on a message.
struct InputCompleter {
    choices: Choices,
    mentions: Mentions,
    index: Index,
    matcher: SkimMatcherV2,
}

impl Completer for InputCompleter {
    fn complete(&mut self, line: &str, pos: usize) -> CompletionResult {
        let before = line.get(..pos).unwrap_or(line);
        let suggestions = if before.starts_with('/') {
            self.choices
                .suggestions(before, &host::lock(&self.index), &self.matcher)
        } else if mention::under(before, before.len()).is_some() {
            self.mentions.suggestions(line, pos)
        } else if let Some(start) = slash_start(before) {
            self.slashed_skills(line, before, start)
        } else {
            Vec::new()
        };
        CompletionResult::fresh(suggestions)
    }
}

impl InputCompleter {
    /// The skills a `/word` inside a message, where `start` is its slash,
    /// invokes; commands and MCP prompts only run from the start of one.
    /// The word is replaced to its end, past the cursor.
    fn slashed_skills(&self, line: &str, before: &str, start: usize) -> Vec<Suggestion> {
        let typed = &before[start + 1..];
        let rest = &line[before.len()..];
        let end = before.len() + rest.find(char::is_whitespace).unwrap_or(rest.len());
        let span = Span::new(start, end);
        let index = host::lock(&self.index);
        let invocable = index
            .skills
            .skills
            .iter()
            .filter(|skill| index.command(skill.name.as_str()).is_some());
        host::skill_suggestions(&self.matcher, invocable, typed)
            .map(|(skill, indices)| Suggestion {
                value: format!("/{}", skill.name),
                ..host::skill_suggestion(skill, indices, span)
            })
            .collect()
    }
}

/// Where the slash command being typed starts: a `/` at the start of the line,
/// or, past the first word, one after whitespace that runs to the end of
/// `before` without a space.
fn slash_start(before: &str) -> Option<usize> {
    if before.starts_with('/') {
        return Some(0);
    }
    let start = before.rfind('/')?;
    let after = &before[start + 1..];
    let boundary = before[..start]
        .chars()
        .next_back()
        .is_some_and(char::is_whitespace);
    (boundary && !after.contains(char::is_whitespace)).then_some(start)
}

/// Messages in the input colour with the mentions that name something picked
/// out; commands and their arguments as their roles.
struct InputHighlighter(Index, Arc<AtomicBool>);

/// Lets `/` open the completion menu only at the start of a word, as in Zed,
/// and takes note of the terminal's focus.
struct SlashGuard {
    inner: Box<dyn EditMode>,
    at_start: Arc<AtomicBool>,
    /// Whether the last event gave the terminal to an external editor.
    lent: bool,
}

impl EditMode for SlashGuard {
    fn parse_event(&mut self, event: reedline::ReedlineRawEvent) -> ReedlineEvent {
        let event = crossterm::event::Event::from(event);
        if std::mem::take(&mut self.lent) {
            focus::reports(true);
        }
        focus::saw(&event);
        let Ok(event) = reedline::ReedlineRawEvent::try_from(event) else {
            return ReedlineEvent::None;
        };
        let parsed = self.inner.parse_event(event);
        match parsed {
            ReedlineEvent::OpenEditor => {
                focus::lend();
                self.lent = true;
                parsed
            }
            ReedlineEvent::Multiple(ref events)
                if !self.at_start.load(Ordering::Relaxed)
                    && matches!(events.first(), Some(ReedlineEvent::Edit(edits))
                        if matches!(edits.as_slice(), [EditCommand::InsertChar('/')])) =>
            {
                ReedlineEvent::Edit(vec![EditCommand::InsertChar('/')])
            }
            ReedlineEvent::Enter | ReedlineEvent::Submit => {
                self.at_start.store(true, Ordering::Relaxed);
                parsed
            }
            other => other,
        }
    }

    fn edit_mode(&self) -> PromptEditMode {
        self.inner.edit_mode()
    }

    fn handle_mode_specific_event(&mut self, event: ReedlineEvent) -> reedline::EventStatus {
        self.inner.handle_mode_specific_event(event)
    }
}

impl Highlighter for InputHighlighter {
    fn highlight(&self, line: &str, cursor: usize) -> StyledText {
        self.1.store(
            line.get(..cursor)
                .is_some_and(|before| before.chars().next_back().is_none_or(char::is_whitespace)),
            Ordering::Relaxed,
        );
        let palette = palette();
        let mut styled = StyledText::new();
        let index = host::lock(&self.0);
        match line.strip_prefix('/') {
            None => message(&mut styled, line, 0, cursor, fg(palette.input), &index),
            Some(rest) => {
                let (word, arg) =
                    rest.split_at(rest.find(char::is_whitespace).unwrap_or(rest.len()));
                let builtin = commands::find(word).is_some();
                let invoked = index.command(word).is_some() || index.prompt(word).is_some();
                let word_style = match builtin || invoked {
                    true => fg(palette.name),
                    false => Color::Yellow.normal(),
                };
                styled.push((Style::default(), "/".into()));
                styled.push((word_style, word.to_owned()));
                match invoked && !builtin {
                    // What follows a skill is a message like any other.
                    true => message(
                        &mut styled,
                        arg,
                        1 + word.len(),
                        cursor,
                        fg(palette.input),
                        &index,
                    ),
                    false => styled.push((fg(palette.value), arg.to_owned())),
                }
            }
        }
        styled
    }
}

/// `text`, which starts `base` bytes into the line the `cursor` is in, as a
/// message: mentions that name something and `/skill` words picked out,
/// mentions that name nothing in yellow unless they are being typed.
fn message(
    styled: &mut StyledText,
    text: &str,
    base: usize,
    cursor: usize,
    plain: Style,
    index: &HostIndex,
) {
    let palette = palette();
    let mut marks: Vec<(std::ops::Range<usize>, Style)> = Vec::new();
    for mention in mention::mentions(text) {
        match mention.resolve(|reference| index.describe(reference)) {
            Some((_, span)) => marks.push((span, fg(palette.name).bold())),
            None => {
                let typing =
                    base + mention.span.start < cursor && cursor <= base + mention.span.end;
                if !typing {
                    marks.push((mention.span.clone(), Color::Yellow.normal()));
                }
            }
        }
    }
    for (span, name) in crate::skills::slash_names(text) {
        let inside = marks
            .iter()
            .any(|(mark, _)| mark.start < span.end && span.start < mark.end);
        if !inside && index.command(name).is_some() {
            marks.push((span, fg(palette.name).bold()));
        }
    }
    marks.sort_by_key(|(span, _)| span.start);
    let mut last = 0;
    for (span, style) in marks {
        if span.start < last {
            continue;
        }
        styled.push((plain, text[last..span.start].to_owned()));
        styled.push((style, text[span.clone()].to_owned()));
        last = span.end;
    }
    styled.push((plain, text[last..].to_owned()));
}

/// Below the line while typing a slash command or a mention: what it does, or
/// why it is unknown.
struct InputHelp(Index);

impl StatusLine for InputHelp {
    fn status(&mut self, line: &str, pos: usize, columns: u16, colors: bool) -> String {
        let (style, text) = match line.trim_start().strip_prefix('/') {
            Some(typed) => self.command_help(typed),
            None => match mention::under(line, pos) {
                Some(mention) => self.mention_help(&mention),
                None => return String::new(),
            },
        };
        let text: String = text.chars().take(usize::from(columns)).collect();
        if colors {
            style.paint(text).to_string()
        } else {
            text
        }
    }
}

impl InputHelp {
    fn mention_help(&self, mention: &Mention) -> (Style, String) {
        let muted = fg(palette().muted);
        let index = host::lock(&self.0);
        match mention.resolve(|reference| index.describe(reference)) {
            Some((attached, _)) => (muted, format!("attaches {attached}")),
            None => match mention.reference() {
                Reference::Local("") => (muted, "Tab for files and directories".into()),
                Reference::Shared("") => (muted, "Tab for the host's shared files".into()),
                Reference::Thread("") => (muted, "Tab for saved conversations".into()),
                Reference::Skill("") => (muted, "Tab for skills".into()),
                _ => (
                    Color::Yellow.normal(),
                    format!("nothing named {}; sent as typed", mention.text),
                ),
            },
        }
    }

    fn command_help(&self, typed: &str) -> (Style, String) {
        let muted = fg(palette().muted);
        let word = typed.split_whitespace().next().unwrap_or_default();
        if let Some(spec) = commands::find(word) {
            return (muted, format!("{}  {}", spec.usage(), spec.about));
        }
        let index = host::lock(&self.0);
        if let Some(prompt) = index.prompt(word) {
            let arguments: String = prompt
                .arguments
                .iter()
                .map(|name| format!(" [{name}=…]"))
                .collect();
            let about = prompt.description.as_deref().unwrap_or("an MCP prompt");
            return (muted, format!("/{}{arguments}  {about}", prompt.command()));
        }
        match index.command(word) {
            Some(skill) => (
                muted,
                format!("/{} [message]  {}", skill.name, skill.description),
            ),
            None if word.is_empty() => (muted, "Tab for commands and skills".into()),
            None => (Color::Yellow.normal(), format!("unknown command /{word}")),
        }
    }
}

/// Reedline weighs the input against the right prompt on the left prompt's
/// last line, and an empty one has none. This SGR reset is a line yet takes
/// no columns, so the status hides once the input reaches it rather than
/// being typed over.
const LEFT: &str = "\x1b[0m";

/// While editing, the live answer and queued messages sit above the project
/// and indicator. Status sits at the right edge of the input row; Reedline
/// drops it once the input reaches it.
enum HeyPrompt {
    Editing {
        status: SharedStatus,
        outbox: Outbox,
        colors: bool,
        project: String,
        right: RightPrompt,
        /// Rows drawn above the input last time, to erase them.
        above: Cell<usize>,
    },
    /// How a submitted line stays in the scrollback: without the status or
    /// anything above it.
    Submitted,
}

/// The editing status, in the muted colour.
fn status_line(status: &SharedStatus, colors: bool, summary: fn(&Status) -> String) -> String {
    let summary = summary(&status.lock().unwrap_or_else(PoisonError::into_inner));
    match colors {
        true => palette().muted.paint(&summary).to_string(),
        false => summary,
    }
}

impl Prompt for HeyPrompt {
    fn render_prompt_left(&self) -> Cow<'_, str> {
        let Self::Editing {
            outbox,
            above,
            project,
            colors,
            ..
        } = self
        else {
            return Cow::Borrowed(LEFT);
        };
        // Each row from a reset, against the prompt colour reedline sets.
        let mut rows: Vec<String> = screen::live()
            .into_iter()
            .chain(outbox.rows(render::terminal_width().saturating_sub(1)))
            .map(|row| format!("{LEFT}{row}"))
            .collect();
        // Rows above the input that fill the screen leave reedline unable to
        // move up to repaint from the first, so each repaint scrolls and
        // stacks another copy. Keep them to half the screen, the newest.
        let most = (render::terminal_height() / 2).max(1);
        if rows.len() > most {
            rows.drain(..rows.len() - most);
        }
        above.set(rows.len());
        if rows.is_empty() && project.is_empty() {
            return Cow::Borrowed(LEFT);
        }
        let mut left = rows.join("\n");
        if !rows.is_empty() {
            left.push('\n');
        }
        left.push_str(LEFT);
        if *colors && !project.is_empty() {
            left.push_str(&palette().name.paint(project).to_string());
        } else {
            left.push_str(project);
        }
        Cow::Owned(left)
    }

    fn right_prompt_on_last_line(&self) -> bool {
        true
    }

    fn render_prompt_right(&self) -> Cow<'_, str> {
        match self {
            Self::Editing {
                status,
                colors,
                right,
                ..
            } => {
                let summary = match right {
                    RightPrompt::Off => return Cow::Borrowed(""),
                    RightPrompt::Short => Status::short,
                    RightPrompt::Full => Status::full,
                };
                Cow::Owned(status_line(status, *colors, summary))
            }
            Self::Submitted => Cow::Borrowed(""),
        }
    }

    fn render_prompt_indicator(&self, mode: PromptEditMode) -> Cow<'_, str> {
        match mode {
            PromptEditMode::Vi(PromptViMode::Normal | PromptViMode::Visual)
            | PromptEditMode::Helix(PromptHelixMode::Normal | PromptHelixMode::Select) => {
                Cow::Borrowed(": ")
            }
            _ => Cow::Borrowed("> "),
        }
    }

    fn render_prompt_multiline_indicator(&self) -> Cow<'_, str> {
        Cow::Borrowed("  ")
    }

    fn render_prompt_history_search_indicator(&self, search: PromptHistorySearch) -> Cow<'_, str> {
        match search.status {
            PromptHistorySearchStatus::Passing => Cow::Borrowed("? "),
            PromptHistorySearchStatus::Failing => Cow::Borrowed("?! "),
        }
    }

    fn get_prompt_color(&self) -> Color {
        palette().accent.into()
    }

    fn get_indicator_color(&self) -> Color {
        palette().accent.into()
    }

    fn get_prompt_right_color(&self) -> Color {
        palette().muted.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_prefix_is_only_on_the_editing_prompt() {
        let prompt = |project: &str, colors| HeyPrompt::Editing {
            status: SharedStatus::default(),
            outbox: Outbox::default(),
            colors,
            project: project.into(),
            right: RightPrompt::Off,
            above: Cell::new(0),
        };
        let plain = prompt("subthread", false);
        assert_eq!(plain.render_prompt_left(), format!("{LEFT}subthread"));
        assert_eq!(plain.render_prompt_indicator(PromptEditMode::Default), "> ");
        let colored = prompt("subthread", true);
        let name = palette().name.paint("subthread").to_string();
        assert_eq!(colored.render_prompt_left(), format!("{LEFT}{name}"));
        assert_eq!(prompt("", true).render_prompt_left(), LEFT);
        assert_eq!(HeyPrompt::Submitted.render_prompt_left(), LEFT);
    }

    #[test]
    fn only_the_first_input_line_wraps_with_the_project_prefix() {
        assert_eq!(rows("12345\n12345", 10, 0), 2);
        assert_eq!(rows("12345\n12345", 10, display_width("話題")), 3);
    }
}
