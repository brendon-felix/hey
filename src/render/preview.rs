/* -------------------------------------------------------------------------- */
/*                              render/preview.rs                             */
/* -------------------------------------------------------------------------- */

use std::collections::VecDeque;
use std::time::Instant;

use rig_core::streaming::parse_partial_arguments;
use textwrap::core::display_width;
use yansi::{Paint, Style};

use super::code::Code;
use super::tool::PREVIEW_LINES;
use super::{AgentStep, CallStatus, call_line, clip, palette, summarize, wrap};
use crate::route;

/// Most rows of the text being written the box shows.
const ROWS: usize = 10;

/// What a [`Preview`] shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// A command's output: its latest lines.
    Command,
    /// The model's reasoning, wrapped: its latest rows.
    Reasoning,
    /// What one subagent does: its latest steps.
    Agent,
    /// The lines a call to `write` or `edit` removes and adds, marked `-`
    /// and `+`: the first of them.
    Changes,
    /// What a call gave back: its first lines.
    Returned,
}

impl Source {
    fn keeps_first(self) -> bool {
        matches!(self, Source::Changes | Source::Returned)
    }
}

/// Some of what the agent does besides answering, in a box: shown in place
/// as more arrives, and left in place once it ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    source: Source,
    /// What the box's top border says.
    label: String,
    /// The lines it keeps, each with its `\n` once complete.
    lines: VecDeque<String>,
    /// How many lines it has been given.
    total: usize,
    steps: VecDeque<AgentStep>,
    /// The file whose code it shows, to highlight in its language.
    path: Option<String>,
}

impl Preview {
    pub fn new(source: Source) -> Self {
        Self {
            source,
            label: String::new(),
            lines: VecDeque::new(),
            total: 0,
            steps: VecDeque::new(),
            path: None,
        }
    }

    /// Highlights the lines as code of the file at `path`.
    pub fn code_of(&mut self, path: Option<String>) {
        self.path = path;
    }

    pub fn source(&self) -> Source {
        self.source
    }

    pub fn label(&mut self, label: String) {
        self.label = label;
    }

    pub(super) fn step(&mut self, step: AgentStep) {
        if self.steps.len() == PREVIEW_LINES {
            self.steps.pop_front();
        }
        self.steps.push_back(step);
    }

    pub fn push(&mut self, text: &str) {
        for piece in text.split_inclusive('\n') {
            match self.lines.back_mut() {
                Some(open) if !open.ends_with('\n') => open.push_str(piece),
                _ => {
                    self.lines.push_back(piece.to_owned());
                    self.total += 1;
                }
            }
            // Reasoning spaces its paragraphs, which would waste a preview's rows.
            if self.source == Source::Reasoning
                && self
                    .lines
                    .back()
                    .is_some_and(|line| line.ends_with('\n') && blank(line))
            {
                self.lines.pop_back();
                self.total -= 1;
            }
        }
        if self.source.keeps_first() {
            self.lines.truncate(PREVIEW_LINES);
        } else {
            let excess = self.lines.len().saturating_sub(PREVIEW_LINES);
            self.lines.drain(..excess);
        }
    }

    /// The box, `width` columns wide. Its lower border says how many lines
    /// it leaves out, then `outcome`. Reasoning has a row to itself above
    /// it, as text the reply begins.
    pub fn framed(&self, width: usize, outcome: &str) -> Vec<String> {
        let bottom = [self.left_out(), outcome.to_owned()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        let framed = framed(&self.label, self.rows(inner(width)), &bottom, width);
        match self.source {
            Source::Reasoning => std::iter::once(String::new()).chain(framed).collect(),
            _ => framed,
        }
    }

    /// How many of the lines it was given it leaves out, where they are
    /// counted: reasoning's rows are wrapped, and subagents' steps go on.
    fn left_out(&self) -> String {
        let more = match self.source {
            Source::Command | Source::Changes | Source::Returned => self.total - self.lines.len(),
            Source::Reasoning | Source::Agent => 0,
        };
        match more {
            0 => String::new(),
            1 => "1 more line".to_owned(),
            more => format!("{more} more lines"),
        }
    }

    /// At most [`PREVIEW_LINES`] rows, none wider than `width` columns.
    fn rows(&self, width: usize) -> Vec<Row> {
        let lines = self
            .lines
            .iter()
            .map(|line| line.strip_suffix('\n').unwrap_or(line));
        let lines = lines.map(|line| line.replace('\t', "    "));
        let mut added = Code::new(self.path.as_deref(), true);
        let mut removed = Code::new(self.path.as_deref(), true);
        let mut rows: Vec<Row> = match self.source {
            Source::Returned if added.is_on() => lines
                .map(|line| Row::code(&mut added, "", &line, width))
                .collect(),
            Source::Changes if added.is_on() => lines
                .map(|line| match line.split_at_checked(2) {
                    Some(("+ ", code)) => Row::code(&mut added, "+ ", code, width),
                    Some(("- ", code)) => Row::code(&mut removed, "- ", code, width),
                    _ => change(&line, width),
                })
                .collect(),
            Source::Agent => self
                .steps
                .iter()
                .map(|step| Row::painted(step.row(width)))
                .collect(),
            Source::Command | Source::Returned => lines
                .map(|line| Row::new(&[(&clip(&line, width), Style::new())]))
                .collect(),
            Source::Changes => lines.map(|line| change(&line, width)).collect(),
            Source::Reasoning => lines
                .filter(|line| !blank(line))
                .flat_map(|line| reasoning(&line, width))
                .collect(),
        };
        rows.drain(..rows.len().saturating_sub(PREVIEW_LINES));
        rows
    }
}

fn blank(line: &str) -> bool {
    line.trim().is_empty()
}

fn change(line: &str, width: usize) -> Row {
    let style = match line.as_bytes().first() {
        Some(b'+') => Style::new().green(),
        Some(b'-') => Style::new().red(),
        _ => Style::new(),
    };
    let line = clip(line, width);
    let (sign, text) = line.split_at_checked(1).unwrap_or((&line, ""));
    Row::new(&[(sign, style), (text, Style::new())])
}

fn reasoning(line: &str, width: usize) -> Vec<Row> {
    wrap::rows(line, width)
        .into_iter()
        .map(|range| Row::new(&[(&line[wrap::trimmed(line, &range)], Style::new().italic())]))
        .collect()
}

/// A row of a box: its text as painted, and the columns it takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    painted: String,
    width: usize,
}

impl Row {
    fn painted(painted: String) -> Self {
        let width = display_width(&painted);
        Self { painted, width }
    }

    /// A line of code, highlighted, after its `sign` when it has one.
    fn code(code: &mut Code, sign: &str, line: &str, width: usize) -> Self {
        let (painted, taken) = code.sized(line, width.saturating_sub(sign.len()));
        let colored = match sign {
            "+ " => sign.green().to_string(),
            "- " => sign.red().to_string(),
            _ => String::new(),
        };
        Self {
            painted: format!("{colored}{painted}"),
            width: taken + sign.len(),
        }
    }

    fn new(parts: &[(&str, Style)]) -> Self {
        Self {
            painted: parts
                .iter()
                .map(|(text, style)| text.paint(*style).to_string())
                .collect(),
            width: parts.iter().map(|(text, _)| display_width(text)).sum(),
        }
    }
}

/// Columns inside a box `width` columns wide: it is indented two, and has
/// a border and a space on each side.
fn inner(width: usize) -> usize {
    width.saturating_sub(6).max(1)
}

/// `rows` in a box `width` columns wide, its borders muted, with `top` and
/// `bottom` set in them.
pub fn framed(
    top: &str,
    rows: impl IntoIterator<Item = Row>,
    bottom: &str,
    width: usize,
) -> Vec<String> {
    let inner = inner(width);
    let palette = palette();
    let muted = palette.muted;
    let border = |left: &str, label: &str, right: &str, title: bool| {
        let label = match label.is_empty() || inner < 4 {
            true => String::new(),
            false => format!(" {} ", clip(label, inner - 2)),
        };
        let rule = "─".repeat((inner + 1).saturating_sub(display_width(&label)));
        let leading = format!("{left}─");
        let trailing = format!("{rule}{right}");
        let label = if title && !label.is_empty() {
            palette.name.paint(&label).bold().to_string()
        } else {
            muted.paint(&label).to_string()
        };
        format!(
            "  {}{label}{}",
            muted.paint(&leading),
            muted.paint(&trailing)
        )
    };
    let side = muted.paint("│");
    std::iter::once(border("╭", top, "╮", true))
        .chain(rows.into_iter().map(|row| {
            let padding = " ".repeat(inner.saturating_sub(row.width));
            format!("  {side} {}{padding} {side}", row.painted)
        }))
        .chain(std::iter::once(border("╰", bottom, "╯", false)))
        .collect()
}

/// A tool call as far as the model has written it, drawn as it grows: the
/// line it prints once complete, over a box with the end of the text the
/// model is writing into it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub started: Instant,
    name: String,
    /// Its arguments' raw JSON so far.
    args: String,
}

impl Call {
    pub fn new(name: String) -> Self {
        Self {
            started: Instant::now(),
            name,
            args: String::new(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether this is the call to `name` with `args`, however their JSON
    /// is spaced.
    pub fn is(&self, name: &str, args: &str) -> bool {
        let parse = |json: &str| serde_json::from_str::<serde_json::Value>(json).ok();
        self.name == name && parse(&self.args).is_some_and(|written| Some(written) == parse(args))
    }

    pub fn push(&mut self, json: &str) {
        self.args.push_str(json);
    }

    /// At most `height` rows, none wider than `width` columns, starting
    /// with a blank one as the line the call prints does. The line names
    /// the call by its one-line arguments; longer ones show in the box.
    pub fn rows(&self, width: usize, height: usize, preview: bool, highlight: bool) -> Vec<String> {
        let mut args = parse_partial_arguments(&self.args);
        let machine = args.remove(route::ARG);
        args.retain(|_, value| !value.as_str().is_some_and(|text| text.contains('\n')));
        let summary = match args.is_empty() {
            true => String::new(),
            false => summarize(&args),
        };
        let machine = machine.as_ref().and_then(serde_json::Value::as_str);
        let mut rows = vec![
            String::new(),
            call_line(&self.name, machine, &summary, CallStatus::Running, width),
        ];
        let room = height.saturating_sub(rows.len() + 2);
        if preview
            && room > 0
            && let Some(text) = writing(&self.args).filter(|text| text.contains('\n'))
        {
            rows.extend(boxed(
                &text,
                width,
                room.min(ROWS),
                self.preview_code(&args, highlight),
            ));
        }
        rows.truncate(height);
        rows
    }

    fn preview_code(&self, args: &serde_json::Map<String, serde_json::Value>, on: bool) -> Code {
        let path = args.get("path").and_then(serde_json::Value::as_str);
        Code::new(path, on && super::tool::shows_changes(&self.name))
    }
}

/// `text` in a box `width` columns wide, its last `height` rows at most,
/// over how many lines it leaves out.
fn boxed(text: &str, width: usize, height: usize, mut code: Code) -> Vec<String> {
    let mut rows = VecDeque::new();
    for (at, line) in text.lines().enumerate() {
        // Highlight from the beginning so multiline tokens are still colored
        // correctly when only the tail of the text fits in the box.
        for painted in code.wrapped(line, inner(width)) {
            let width = display_width(&painted);
            rows.push_back((at, Row { painted, width }));
            if rows.len() > height {
                rows.pop_front();
            }
        }
    }
    let left_out = match rows.front().map_or(0, |(at, _)| *at) {
        0 => String::new(),
        1 => "1 more line".to_owned(),
        lines => format!("{lines} more lines"),
    };
    framed("", rows.into_iter().map(|(_, row)| row), &left_out, width)
}

/// The text of the string value raw JSON arguments end in, as far as it
/// has arrived: what the model is writing. Between values, that of the last
/// one with more than a line, else of the last one: what it wrote, rather
/// than an argument such as the machine after it.
fn writing(json: &str) -> Option<String> {
    // Where each complete value began and ended, and where the one still
    // being written began.
    let mut complete: Vec<(usize, usize)> = Vec::new();
    let mut open: Option<usize> = None;
    let mut string: Option<bool> = None;
    let (mut escaped, mut previous) = (false, None);
    for (at, c) in json.char_indices() {
        match string {
            Some(is_value) => match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => {
                    string = None;
                    previous = Some(c);
                    if let (true, Some(start)) = (is_value, open.take()) {
                        complete.push((start, at + 1));
                    }
                }
                _ => {}
            },
            None if c == '"' => {
                let is_value = previous == Some(':');
                if is_value {
                    open = Some(at);
                }
                string = Some(is_value);
            }
            None if !c.is_whitespace() => previous = Some(c),
            None => {}
        }
    }
    if let Some(start) = open {
        return serde_json::from_str(&format!("{}\"", complete_escapes(&json[start..]))).ok();
    }
    let texts: Vec<String> = complete
        .iter()
        .rev()
        .filter_map(|&(start, end)| serde_json::from_str(&json[start..end]).ok())
        .collect();
    let multiline = texts
        .iter()
        .position(|text| text.contains('\n'))
        .unwrap_or(0);
    texts.into_iter().nth(multiline)
}

/// `literal` without an escape it ends partway through.
fn complete_escapes(literal: &str) -> &str {
    let backslashes = literal.len() - literal.trim_end_matches('\\').len();
    if backslashes % 2 == 1 {
        return &literal[..literal.len() - 1];
    }
    match literal.rfind("\\u") {
        Some(at) if literal.len() - at < 6 => &literal[..at],
        _ => literal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_the_value_being_written_or_written_last() {
        let cases = [
            (
                r#"{"path": "a.rs", "content": "fn main() {\n    pri"#,
                Some("fn main() {\n    pri"),
            ),
            (r#"{"path": "a.rs", "cont"#, Some("a.rs")),
            (r#"{"content": "say \"hi\"\"#, Some("say \"hi\"")),
            (r#"{"content": "caf\u00e9 \u00"#, Some("café ")),
            (
                r#"{"edits": [{"old_text": "a", "new_text": "b\nc"}]}"#,
                Some("b\nc"),
            ),
            (r#"{"content": "b\nc", "machine": "turing"}"#, Some("b\nc")),
            (r#"{"path""#, None),
        ];
        for (json, expected) in cases {
            assert_eq!(writing(json).as_deref(), expected, "{json}");
        }
    }

    #[test]
    fn previews_the_latest_reasoning_wrapped_without_its_gaps() {
        yansi::disable();
        let mut preview = Preview::new(Source::Reasoning);
        for piece in [
            "one\n\ntwo\n",
            "\nthree four five six",
            " seven\n  \n",
            "eight\nnine\nten",
        ] {
            preview.push(piece);
        }
        assert_eq!(
            preview.framed(18, ""),
            [
                "",
                "  ╭──────────────╮",
                "  │ five six     │",
                "  │ seven        │",
                "  │ eight        │",
                "  │ nine         │",
                "  │ ten          │",
                "  ╰──────────────╯",
            ]
        );
    }

    #[test]
    fn previews_the_first_lines_given_back_and_counts_the_rest_below() {
        yansi::disable();
        let mut preview = Preview::new(Source::Returned);
        preview.label("read a.rs".into());
        preview.push("1\n2\n3\n4\n5\n6\n7");
        let framed = preview.framed(22, "");
        assert_eq!(
            framed,
            [
                "  ╭─ read a.rs ──────╮",
                "  │ 1                │",
                "  │ 2                │",
                "  │ 3                │",
                "  │ 4                │",
                "  │ 5                │",
                "  ╰─ 2 more lines ───╯",
            ]
        );
        assert!(framed.iter().all(|row| display_width(row) == 22));
        let mut changes = Preview::new(Source::Changes);
        changes.push("+ a\n");
        let bottom = changes.framed(30, "wrote 1 line").pop().unwrap();
        assert!(bottom.starts_with("  ╰─ wrote 1 line ─") && display_width(&bottom) == 30);
    }

    #[test]
    fn agent_box_keeps_labeled_steps_aligned_with_wide_paths() {
        let mut preview = Preview::new(Source::Agent);
        preview.label("Review files".into());
        for name in ["read", "search", "edit"] {
            preview.step(AgentStep::Tool {
                name: name.into(),
                machine: Some("fermi".into()),
                summary: "/資料/another-long-directory/main.rs".into(),
            });
        }
        let rows = preview.framed(30, "");
        assert_eq!(rows.len(), 5);
        assert!(rows.iter().all(|row| display_width(row) == 30));
        for (row, name) in rows[1..4].iter().zip(["read", "search", "edit"]) {
            assert!(row.contains(name) && row.contains("…"));
        }
    }

    #[test]
    fn streaming_file_changes_pick_a_syntax_from_incomplete_arguments() {
        for (name, json) in [
            (
                "write",
                r#"{"path":"src/main.rs","content":"fn main() {\n    let x = 1"#,
            ),
            (
                "edit",
                r#"{"path":"src/main.rs","edits":[{"new_text":"fn main() {\n    let x = 1"#,
            ),
        ] {
            let mut call = Call::new(name.into());
            call.push(json);
            let args = parse_partial_arguments(&call.args);
            assert!(call.preview_code(&args, true).is_on());
            assert!(!call.preview_code(&args, false).is_on());
            let rows = call.rows(40, 8, true, true);
            assert_eq!(rows.len(), 6);
            assert!(rows[2..].iter().all(|row| display_width(row) == 40));
        }
        let args = parse_partial_arguments(r#"{"path":"src/main.rs"}"#);
        assert!(!Call::new("read".into()).preview_code(&args, true).is_on());
        let args = parse_partial_arguments(r#"{"content":"a\nb"#);
        assert!(!Call::new("write".into()).preview_code(&args, true).is_on());
    }

    #[test]
    fn boxes_the_last_rows_within_the_width() {
        yansi::disable();
        let rows = boxed("one\ntwo\nthree", 20, 2, Code::new(None, false));
        assert_eq!(
            rows,
            [
                "  ╭────────────────╮",
                "  │ two            │",
                "  │ three          │",
                "  ╰─ 1 more line ──╯",
            ]
        );
        assert!(rows.iter().all(|row| display_width(row) == 20));
        assert!(
            boxed("a\nb\nc", 8, 1, Code::new(None, false))
                .iter()
                .all(|row| display_width(row) == 8)
        );
    }
}
