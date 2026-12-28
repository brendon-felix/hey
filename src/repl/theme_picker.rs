/* -------------------------------------------------------------------------- */
/*                            repl/theme_picker.rs                            */
/* -------------------------------------------------------------------------- */

//! Picks a theme while previewing it: as each theme is selected, a sample
//! conversation and the picker itself are drawn in its colours.

use std::collections::HashMap;
use std::io::{IsTerminal, Write, stdin, stdout};
use std::sync::Arc;

use anyhow::{Result, bail};
use crossterm::event::{self, Event, KeyEventKind};
use crossterm::style::Print;
use crossterm::terminal::{self, BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate};
use crossterm::{cursor, queue};

use crate::render::{self, Theme};
use crate::ui::{List, Screen};

const PROMPT: &str = "Select a theme";
const KEYS: &str = "↑↓ preview · ⏎ choose · esc cancel · type to filter";
const LIST_ROWS: usize = 10;

const QUESTION: &str = "Show me a factorial in Rust and an API client in Python";

pub const SAMPLE: &str = r#"# Sample text with code:

- Rust **function** for computing _factorial_:

    ```rust
    fn factorial(n: u32) -> u32 {
        if n == 0 { 1 } else { n * factorial(n - 1) }
    }
    ```
- Python **class** for an _API client_:

    ```python
    class APIClient:
        def __init__(self, api_key):
            self.api_key = api_key
    ```
"#;

/// Picks one of the themes, starting at the current one; `None` when
/// cancelled with Esc or Ctrl+C.
pub fn pick() -> Result<Option<String>> {
    if !stdout().is_terminal() || !stdin().is_terminal() {
        bail!("the theme picker needs a terminal");
    }
    let current = render::current_theme();
    let names = render::themes();
    let selected = names
        .iter()
        .position(|name| *name == current.name)
        .or(Some(0));
    let mut picker = Picker {
        list: List::new(names.clone(), selected),
        names,
        loaded: HashMap::new(),
        current,
    };
    let _screen = Screen::enter()?;
    picker.run()
}

struct Picker {
    names: Vec<String>,
    list: List,
    loaded: HashMap<usize, Arc<Theme>>,
    /// What is previewed while nothing matches the filter.
    current: Arc<Theme>,
}

impl Picker {
    fn run(&mut self) -> Result<Option<String>> {
        loop {
            self.draw()?;
            let event = event::read()?;
            crate::focus::saw(&event);
            if let Event::Key(key) = event
                && key.kind != KeyEventKind::Release
                && let Some(picked) = self.list.key(key)
            {
                return Ok(picked.map(|index| self.names[index].clone()));
            }
        }
    }

    fn previewed(&mut self) -> Result<Arc<Theme>> {
        let Some(index) = self.list.selected() else {
            return Ok(self.current.clone());
        };
        if let Some(theme) = self.loaded.get(&index) {
            return Ok(theme.clone());
        }
        let theme = Arc::new(Theme::load(&self.names[index])?);
        self.loaded.insert(index, theme.clone());
        Ok(theme)
    }

    /// The sample conversation, then the picker under it, all in the selected
    /// theme's colours.
    fn draw(&mut self) -> Result<()> {
        let (width, height) = terminal::size().map(|(w, h)| (usize::from(w), usize::from(h)))?;
        let theme = self.previewed()?;
        let mut lines = sample(&theme, width);
        let picker = self.picker(&theme);
        lines.truncate(height.saturating_sub(picker.len()));
        lines.extend(picker);
        lines.resize(height, String::new());

        let mut out = stdout().lock();
        queue!(out, BeginSynchronizedUpdate)?;
        for (row, line) in lines.iter().enumerate() {
            queue!(
                out,
                cursor::MoveTo(0, row as u16),
                Print(line),
                Clear(ClearType::UntilNewLine)
            )?;
        }
        queue!(out, EndSynchronizedUpdate)?;
        out.flush()?;
        Ok(())
    }

    /// The prompt, themes and keys.
    fn picker(&mut self, theme: &Theme) -> Vec<String> {
        let mut lines = self.list.rows(PROMPT, theme.palette, LIST_ROWS);
        lines.push(String::new());
        lines.push(theme.palette.muted.paint(KEYS).to_string());
        lines
    }
}

/// A question and its answer as the REPL draws them.
fn sample(theme: &Arc<Theme>, width: usize) -> Vec<String> {
    let mut lines = vec![
        String::new(),
        render::user_line(QUESTION, theme.palette),
        String::new(),
    ];
    lines.extend(render::reply_rows(SAMPLE, theme.clone(), width));
    lines.push(String::new());
    lines
}
