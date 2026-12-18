/* -------------------------------------------------------------------------- */
/*                               render/mod.rs                                */
/* -------------------------------------------------------------------------- */

mod code;
mod group;
mod highlight;
mod link;
mod preview;
mod reply;
pub mod screen;
mod stream;
mod theme;
mod tool;
mod wrap;

use std::io::{Write, stdout};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::Duration;

use rig_core::message::{AssistantContent, Message, UserContent};
use textwrap::core::display_width;
use unicode_segmentation::UnicodeSegmentation;
use yansi::Paint;

use crate::compaction;
use crate::config::{Display, Output};
use crate::mention;
use crate::protocol::Event;
use crate::route;
use crate::steer;
use preview::{Preview, Source};

pub use code::Code;
pub use link::linkify;
pub use reply::{Reply, rows as reply_rows};
pub use stream::{FRAME, Stream};
pub use theme::{Color, Palette, Theme, palette, themes};

static ANIMATIONS: AtomicBool = AtomicBool::new(false);

pub fn configure(display: &Display) {
    if display.colors {
        yansi::enable();
    } else {
        yansi::disable();
    }
    ANIMATIONS.store(display.animations, Ordering::Relaxed);
    match Theme::load(&display.theme) {
        Ok(theme) => theme::set(theme),
        Err(error) => notice(&format!("{error:#}; using the terminal's colours")),
    }
}

fn animations() -> bool {
    ANIMATIONS.load(Ordering::Relaxed)
}

/// Switches every colour hey draws, from replies to the prompt.
pub fn set_theme(theme: Theme) {
    theme::set(theme);
}

pub fn current_theme() -> Arc<Theme> {
    theme::current()
}

/// How replies are drawn; the colours come from the current [`Theme`].
#[derive(Debug, Clone)]
pub struct Style {
    pub highlight: bool,
    /// Most columns a reply takes, when narrower than the terminal.
    pub wrap: Option<usize>,
    pub thinking_output: Output,
    pub tool_output: Output,
    pub subagent_output: Output,
    /// How long an activity runs before its REPL preview can appear.
    pub preview_after: std::time::Duration,
    /// How long an answer goes before its end is notified.
    pub notify_after: Option<std::time::Duration>,
}

impl From<&Display> for Style {
    fn from(display: &Display) -> Self {
        Self {
            highlight: display.syntax_highlighting,
            wrap: (display.wrap_width > 0).then_some(display.wrap_width),
            thinking_output: display.thinking_output,
            tool_output: display.tool_output,
            subagent_output: display.subagent_output,
            preview_after: std::time::Duration::from_secs(display.preview_after_secs),
            notify_after: (display.notify_after_secs > 0)
                .then(|| std::time::Duration::from_secs(display.notify_after_secs)),
        }
    }
}

impl Style {
    fn width(&self) -> usize {
        let terminal = terminal_width();
        self.wrap.map_or(terminal, |wrap| wrap.min(terminal))
    }
}

pub fn user_message(text: &str) {
    screen::line(format_args!("\n{}", user_line(text, palette())));
}

pub fn user_line(text: &str, palette: Palette) -> String {
    format!(
        "{}{}",
        palette.accent.paint("> "),
        palette.input.paint(text)
    )
}

pub enum CallStatus<'a> {
    Running,
    RunningFor(&'a str),
    Done(&'a str),
    Failed(&'a str),
}

/// A tool call as it shows, `width` columns at most: its name, the machine
/// it runs on when that is named, the argument that identifies it, and its
/// outcome once it has one.
pub(super) fn call_line(
    name: &str,
    machine: Option<&str>,
    summary: &str,
    status: CallStatus<'_>,
    width: usize,
) -> String {
    let palette = palette();
    let glyph = match status {
        CallStatus::Running | CallStatus::RunningFor(_) | CallStatus::Done(_) => {
            palette.name.paint("●").to_string()
        }
        CallStatus::Failed(_) => "✗".red().to_string(),
    };
    let on = machine
        .map(|machine| format!(" on {machine}"))
        .unwrap_or_default();
    let summary = summary.replace(['\n', '\t'], " ");
    let room = width.saturating_sub(2 + name.chars().count() + on.chars().count() + 1);
    let outcome = match status {
        CallStatus::Running => String::new(),
        CallStatus::RunningFor(outcome)
        | CallStatus::Done(outcome)
        | CallStatus::Failed(outcome) => clip(outcome, room / 2),
    };
    let summary = match outcome.is_empty() {
        true => clip(&summary, room),
        false => clip(&summary, room.saturating_sub(display_width(&outcome) + 3)),
    };
    let outcome = match (status, outcome.is_empty()) {
        (_, true) | (CallStatus::Running, _) => String::new(),
        (CallStatus::RunningFor(_) | CallStatus::Done(_), false) => {
            palette.muted.paint(&format!(" · {outcome}")).to_string()
        }
        (CallStatus::Failed(_), false) => format!(" · {outcome}").red().to_string(),
    };
    format!(
        "{glyph} {}{} {}{outcome}",
        name.bold(),
        palette.muted.paint(&on),
        palette.muted.paint(&summary)
    )
}

/// The machine a call's `machine` argument names.
fn machine_arg(args: &str) -> Option<String> {
    let args: serde_json::Value = serde_json::from_str(args).ok()?;
    args.get(route::ARG)?.as_str().map(str::to_owned)
}

/// A subagent began its task, `label`.
fn agent_started(label: &str) {
    screen::line(format_args!(
        "\n{} {}",
        palette().name.paint("◇"),
        label.bold()
    ));
}

/// What a subagent did, as a line: a tool call or a notice.
fn agent_step(event: &Event) -> Option<String> {
    let step = match event {
        Event::ToolCall {
            name,
            args,
            machine,
            ..
        } => {
            let on = machine.clone().or_else(|| machine_arg(args));
            let on = on
                .map(|machine| format!(" on {machine}"))
                .unwrap_or_default();
            format!("{name}{on} {}", summarize_args(args))
        }
        Event::Notice { text } => text.clone(),
        _ => return None,
    };
    Some(step.trim_end().replace('\n', " "))
}

fn agent_ended(label: &str, error: Option<&str>) {
    let palette = palette();
    let room = terminal_width().saturating_sub(label.chars().count() + 6);
    match error {
        None => screen::line(format_args!(
            "  {} {} {}",
            palette.name.paint("◆"),
            label,
            palette.muted.paint("done")
        )),
        Some(error) => screen::line(format_args!(
            "  {} {} {}",
            "✗".red(),
            label.red(),
            clip(error, room).red()
        )),
    }
}

/// What a mention attached to the message being sent.
pub fn attached(target: &dyn std::fmt::Display) {
    let palette = palette();
    screen::line(format_args!(
        "  {} {}",
        palette.name.paint("@"),
        palette.muted.paint(&target.to_string())
    ));
}

/// That the model reasoned, where its reasoning is not shown, and for how
/// long when that is known.
pub fn thought(duration: Option<Duration>) {
    screen::line(format_args!(
        "\n{}",
        palette().muted.paint(&thought_text(duration)).italic()
    ));
}

pub fn thought_text(duration: Option<Duration>) -> String {
    match duration {
        // Some providers emit the reasoning part only alongside the answer.
        // Timing those back-to-back events does not measure the model's work.
        Some(duration) if duration.as_millis() > 0 => format!("Thought for {}", clock(duration)),
        _ => "Thought".to_owned(),
    }
}

/// A duration as `850ms` below a second, `12s` below a minute, else `2m 05s`.
pub fn clock(elapsed: Duration) -> String {
    if elapsed < Duration::from_secs(1) {
        return format!("{}ms", elapsed.as_millis());
    }
    match elapsed.as_secs() {
        seconds @ 0..60 => format!("{seconds}s"),
        seconds => format!("{}m {:02}s", seconds / 60, seconds % 60),
    }
}

/// [`clock`] for a duration still running: whole seconds only, so the text
/// changes once a second rather than at every redraw.
pub fn live_clock(elapsed: Duration) -> String {
    match elapsed.as_secs() {
        seconds @ 0..60 => format!("{seconds}s"),
        seconds => format!("{}m {:02}s", seconds / 60, seconds % 60),
    }
}

pub fn notice(text: &str) {
    screen::line(format_args!("  {}", palette().muted.paint(text)));
}

/// The conversation was compacted to `summary`, from and to about `sizes`
/// tokens when known. The summary shows as `tool_output` shows what a tool
/// gave back.
fn compacted(summary: &str, sizes: Option<(u64, u64)>, style: &Style) {
    let palette = palette();
    let sizes =
        sizes.map(|(before, after)| format!(" ~{} → ~{} tokens", tokens(before), tokens(after)));
    screen::line(format_args!(
        "\n{} {}{}",
        palette.name.paint("◇"),
        "Compacted the conversation".bold(),
        palette.muted.paint(&sizes.unwrap_or_default())
    ));
    match style.tool_output {
        Output::Full => {
            let mut reply = Reply::new(style);
            reply.text(summary);
            reply.finish();
        }
        Output::Preview => {
            let mut preview = Preview::new(Source::Returned);
            preview.label("summary".into());
            preview.push(summary);
            preview
                .framed(style.width(), "")
                .into_iter()
                .for_each(screen::line);
        }
        Output::Hidden => {}
    }
}

/// A token count in at most four columns: a tenth only below ten, as in
/// `9.5k`, `24k` and `1M`.
pub fn tokens(count: u64) -> String {
    let (value, unit) = match count {
        0..1_000 => return count.to_string(),
        1_000..999_500 => (count as f64 / 1e3, "k"),
        _ => (count as f64 / 1e6, "M"),
    };
    match value < 9.95 {
        true => format!("{value:.1}").trim_end_matches(".0").to_owned() + unit,
        false => format!("{value:.0}{unit}"),
    }
}

pub fn error(error: &dyn std::fmt::Display) {
    tracing::warn!(%error, "shown");
    screen::line(format_args!("\n{} {error}", "Error:".red()));
}

/// A conversation already had, replayed from its saved messages.
pub fn conversation(messages: &[Message], style: &Style) {
    let mut stream = Stream::replaying(style);
    for message in messages {
        match message {
            Message::System { .. } => {}
            Message::User { content } => content.iter().for_each(|content| match content {
                UserContent::Text(text)
                    if !mention::is_context(&text.text) && !crate::wake::is_prompt(&text.text) =>
                {
                    match compaction::summary_in(&text.text) {
                        Some(summary) => stream.compacted(summary, None),
                        None => {
                            stream.settle();
                            user_message(&text.text)
                        }
                    }
                }
                UserContent::ToolResult(result) => {
                    let (result, steered) = steer::split(result.clone());
                    stream.result(&result);
                    for prompt in steered {
                        stream.settle();
                        user_message(&prompt);
                    }
                }
                _ => {}
            }),
            Message::Assistant(assistant) => {
                for content in &assistant.content {
                    match content {
                        AssistantContent::Text(text) => stream.text(text.text.clone()),
                        AssistantContent::ToolCall(call) => {
                            let args = serde_json::Value::Object(call.function.arguments.clone());
                            stream.call(
                                call.function.name.as_str(),
                                &args.to_string(),
                                None,
                                Some(call.id.clone()),
                            );
                        }
                        AssistantContent::Reasoning(reasoning) => {
                            stream.reasoning(reasoning.text.clone());
                            stream.thought(None);
                        }
                        _ => {}
                    }
                }
                stream.end_part();
            }
        }
    }
    stream.settle();
    screen::line("");
}

fn summarize_args(args: &str) -> String {
    match tool_args(args) {
        Some(map) if map.is_empty() => String::new(),
        Some(map) => summarize(&map),
        None => args.to_owned(),
    }
}

/// The argument a call is known by, as its line shows it.
pub fn call_summary(args: &str) -> String {
    summarize_args(args)
}

/// The machine a call's arguments name, if any.
pub fn call_machine(args: &str) -> Option<String> {
    machine_arg(args)
}

/// A call's arguments without the machine it runs on, pretty-printed.
pub fn call_input(args: &str) -> String {
    tool_args(args)
        .and_then(|map| serde_json::to_string_pretty(&serde_json::Value::Object(map)).ok())
        .unwrap_or_else(|| args.to_owned())
}

/// The lines a call to `write` or `edit` adds, marked `+`, and removes,
/// marked `-`.
pub fn changed_lines(name: &str, args: &str) -> Option<Vec<(char, String)>> {
    let changes = tool::changes(name, args)?;
    let lines = changes.into_iter().map(|(mark, text)| match mark {
        tool::Mark::Removed => ('-', text),
        tool::Mark::Added | tool::Mark::Printed => ('+', text),
    });
    Some(lines.collect())
}

/// The file a call's arguments name, if any.
pub fn call_path(args: &str) -> Option<String> {
    match tool_args(args)?.remove("path")? {
        serde_json::Value::String(path) => Some(path),
        _ => None,
    }
}

/// The lines of a `read` result, without the notes it ends with.
pub fn read_lines(text: &str) -> &str {
    const NOTES: [&str; 4] = [
        "more lines; read on",
        "cut at",
        "[empty file]",
        "is past the end",
    ];
    let mut end = text.trim_end().len();
    let mut kept = &text[..end];
    while let Some(at) = kept.rfind('\n').map(|at| at + 1).or(Some(0)) {
        let line = &kept[at..];
        let note =
            line.starts_with('[') && line.ends_with(']') && NOTES.iter().any(|n| line.contains(n));
        if !note {
            break;
        }
        end = at;
        kept = &text[..end];
        if end == 0 {
            break;
        }
        kept = kept.trim_end_matches('\n');
    }
    &text[..end]
}

/// The rows a call to `todo` shows: its list, each item marked.
pub fn todo_rows(name: &str, args: &str) -> Option<Vec<String>> {
    tool::todos(name, args)
}

pub(crate) use tool::{command_outcome, file_outcome, primary_text};

/// What a result gave back, as text.
pub fn result_text(result: &rig_core::message::ToolResult) -> String {
    tool::text(result)
}

/// What a result's marker says of its `text`: its only line, or how many
/// it has.
pub fn result_summary(text: &str) -> String {
    tool::summary(text)
}

/// `text` in rows at most `width` columns wide, each line wrapped after
/// spaces, tabs as four spaces.
pub fn wrapped(text: &str, width: usize) -> Vec<String> {
    text.lines()
        .flat_map(|line| {
            let line = line.replace('\t', "    ").replace('\r', "");
            wrap::rows(&line, width)
                .into_iter()
                .map(|row| line[wrap::trimmed(&line, &row)].to_owned())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// A call's arguments as its tool takes them: without the machine it runs
/// on, which tools that refuse unknown arguments would reject.
pub fn tool_args(args: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    match serde_json::from_str(args).ok()? {
        serde_json::Value::Object(mut map) => {
            map.remove(route::ARG);
            Some(map)
        }
        _ => None,
    }
}

/// The argument a person would recognise a call by: a well-known one, else
/// the only string argument, else all of them.
fn summarize(map: &serde_json::Map<String, serde_json::Value>) -> String {
    let field = |key| map.get(key).and_then(serde_json::Value::as_str);
    if let Some(serde_json::Value::Array(agents)) = map.get("agents") {
        let labels: Vec<&str> = agents
            .iter()
            .filter_map(|agent| agent.get("label")?.as_str())
            .collect();
        return labels.join(", ");
    }
    if let Some(serde_json::Value::Array(todos)) = map.get("todos") {
        return format!("{} items", todos.len());
    }
    let mut strings = map.values().filter_map(serde_json::Value::as_str);
    let only_string = match (strings.next(), strings.next()) {
        (Some(only), None) if map.len() == 1 => Some(only),
        _ => None,
    };
    if let (Some(runner), Some(path)) = (field("runner"), field("path")) {
        return format!("{runner}: {path}");
    }
    match (field("from"), field("to")) {
        (Some(from), Some(to)) => format!("{from} → {to}"),
        _ => ["command", "path", "pattern", "url", "query", "question"]
            .into_iter()
            .find_map(field)
            .or(only_string)
            .map_or_else(
                || serde_json::Value::Object(map.clone()).to_string(),
                str::to_owned,
            ),
    }
}

/// The first line of `text`, cut to `width` columns.
pub fn clip(text: &str, width: usize) -> String {
    let line = text.lines().next().unwrap_or_default();
    if display_width(line) <= width && !text.contains('\n') {
        return line.to_owned();
    }
    let mut used = 0;
    let kept: String = line
        .chars()
        .take_while(|c| {
            used += display_width(c.encode_utf8(&mut [0; 4]));
            used < width
        })
        .collect();
    format!("{kept}…")
}

pub fn terminal_width() -> usize {
    crossterm::terminal::size().map_or(80, |(width, _)| usize::from(width))
}

pub fn terminal_height() -> usize {
    crossterm::terminal::size().map_or(24, |(_, height)| usize::from(height))
}

/// Prints `text` a grapheme at a time when animations are on.
pub fn snailprint(text: &str, micros: u64) {
    if !animations() {
        return show(text);
    }
    for grapheme in text.graphemes(true) {
        sleep(Duration::from_micros(micros));
        show(grapheme);
    }
}

fn show(text: impl std::fmt::Display) {
    print!("{text}");
    let _ = stdout().flush();
}

#[cfg(test)]
mod clock_tests {
    use super::*;

    #[test]
    fn durations_read_in_the_unit_that_fits() {
        assert_eq!(clock(Duration::from_millis(850)), "850ms");
        assert_eq!(clock(Duration::ZERO), "0ms");
        assert_eq!(clock(Duration::from_millis(1999)), "1s");
        assert_eq!(clock(Duration::from_secs(125)), "2m 05s");
        assert_eq!(live_clock(Duration::from_millis(850)), "0s");
        assert_eq!(live_clock(Duration::from_millis(1999)), "1s");
    }
}
