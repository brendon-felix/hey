/* -------------------------------------------------------------------------- */
/*                           browser/viewer/tree.rs                           */
/* -------------------------------------------------------------------------- */

//! The viewer's keys and drawing: the conversation as a tree of what the
//! user said and the responses to it, each response a line of what it did
//! that opens into its parts, moved through as Zed's project panel is.

use super::*;
use crate::browser as screen;
use crate::config::OutlineEdit;
use chrono::Datelike;

/// What `?` lists; the footer names only what is used most.
const KEYS: &[(&str, &str)] = &[
    ("↑↓ j k", "move"),
    ("←→ h l", "close or open"),
    ("space", "open or close"),
    ("-", "up to the response"),
    ("e c", "open or close all in the response"),
    ("E C", "open or close everything"),
    ("{ }", "previous or next message you sent"),
    ("gg G", "first or latest"),
    ("^U ^D", "scroll half a screen"),
    ("zz zt zb", "center, top or bottom"),
    ("⏎", "edit your message, or open a subagent"),
    ("r", "edit your message in place"),
    ("F", "fork here"),
    ("o", "continue here, from the list"),
    ("^X q", "close"),
];

impl Viewer<'_> {
    /// Handles a key; `Some` closes the viewer. The keys follow Zed's project
    /// panel: ↑↓/jk move, →/l open or step in, ←/h close or step out to the
    /// parent, and with vim's `z` folds, `zo`/`zc` the selection and `zR`/`zM`
    /// everything.
    pub(super) async fn key(&mut self, key: KeyEvent) -> Option<Closed> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let alt = key
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::SUPER);
        self.note = None;
        // Any other key closes the list of keys and does what it does.
        if std::mem::take(&mut self.help) && matches!(key.code, KeyCode::Esc | KeyCode::Char('?')) {
            return None;
        }
        if let Some(pending) = self.pending.take() {
            match (pending, key.code) {
                ('z', KeyCode::Char('o' | 'l')) => self.open_selected(false),
                ('z', KeyCode::Char('O')) => self.open_selected(true),
                ('z', KeyCode::Char('c' | 'h')) => self.close_selected(),
                ('z', KeyCode::Char('C')) => self.close_under(),
                ('z', KeyCode::Char('a')) => self.toggle(),
                ('z', KeyCode::Char('R')) => self.open_all(true),
                ('z', KeyCode::Char('M')) => self.open_all(false),
                ('z', KeyCode::Char('z')) => self.center(),
                ('z', KeyCode::Char('t')) => self.cursor_at(0),
                ('z', KeyCode::Char('b')) => self.cursor_at(1),
                ('g', KeyCode::Char('g')) => self.first(),
                _ => {}
            }
            return None;
        }
        match key.code {
            KeyCode::Char('c') if control => return Some(Closed::Back),
            // The key that opened the outline closes it.
            KeyCode::Char('x') if control => return Some(Closed::Back),
            KeyCode::Char('d') if control => self.scroll(self.layout.height as isize / 2),
            KeyCode::Char('u') if control => self.scroll(-(self.layout.height as isize / 2)),
            KeyCode::Char('e') if control => self.scroll(1),
            KeyCode::Char('y') if control => self.scroll(-1),
            KeyCode::Char('q') => return Some(Closed::Back),
            KeyCode::Char('?') => self.help = true,
            KeyCode::Esc => match self.pages.len() {
                1 => return Some(Closed::Back),
                _ => {
                    self.pages.pop();
                    self.stale_agents(None);
                }
            },
            KeyCode::Char('o') if self.openable && self.pages.len() == 1 => {
                return Some(Closed::Open);
            }
            KeyCode::Left if alt => self.open_all(false),
            KeyCode::Right if alt => self.open_all(true),
            KeyCode::Down | KeyCode::Char('j') => self.step(1),
            KeyCode::Up | KeyCode::Char('k') => self.step(-1),
            KeyCode::Right | KeyCode::Char('l') => self.open_selected(false),
            KeyCode::Left | KeyCode::Char('h') => match self.pages.len() {
                // Out of a subagent's page once at the top of its tree.
                n if n > 1 && self.at_root() && !self.selected_open() => {
                    self.pages.pop();
                    self.stale_agents(None);
                }
                _ => self.close_selected(),
            },
            KeyCode::Char('-') => self.select_parent(),
            KeyCode::Char('z' | 'g') => {
                if let KeyCode::Char(c) = key.code {
                    self.pending = Some(c);
                }
            }
            KeyCode::PageDown | KeyCode::Char('f') if !shift => {
                self.scroll(self.layout.height as isize)
            }
            KeyCode::PageUp | KeyCode::Char('b') => self.scroll(-(self.layout.height as isize)),
            KeyCode::Home => self.first(),
            KeyCode::End | KeyCode::Char('G') => self.latest(),
            KeyCode::Char(' ') | KeyCode::Tab => self.toggle(),
            KeyCode::Char('{' | '[' | 'p') => self.jump_prompt(false),
            KeyCode::Char('}' | ']' | 'n') => self.jump_prompt(true),
            KeyCode::Char('i') => return self.edit_prompt(self.outline_edit).await,
            KeyCode::Char('r') if self.selected_prompt().is_some() => {
                return self.edit_prompt(OutlineEdit::InPlace).await;
            }
            KeyCode::Char('F') => return self.fork_here().await,
            KeyCode::Enter => match self.selected_agent() {
                Some(agent) => self.open_agent(agent).await,
                None if self.selected_prompt().is_some() => {
                    return self.edit_prompt(self.outline_edit).await;
                }
                None => self.toggle(),
            },
            KeyCode::Char('e') => self.open_selected(true),
            KeyCode::Char('c') => self.close_under(),
            KeyCode::Char('E') => self.open_all(true),
            KeyCode::Char('C') => self.open_all(false),
            _ => {}
        }
        None
    }

    pub(super) fn page(&mut self) -> &mut Page {
        let last = self.pages.len() - 1;
        &mut self.pages[last]
    }

    /// The selected item and the view's first row, as last drawn.
    fn position(&self) -> Option<(usize, usize)> {
        let page = self.pages.last()?;
        let last = self.layout.items.len().checked_sub(1)?;
        let find = |node: Node| self.layout.find(node).unwrap_or(last);
        Some(match page.place {
            Place::Latest => (last, self.layout.bottom()),
            Place::At { selected, top } => (find(selected), top.min(self.layout.bottom())),
            Place::Fit { selected, top } => {
                let item = find(selected);
                (item, self.fit(item, top))
            }
            Place::Opened { selected, top } => {
                let item = find(selected);
                (item, self.fit_rows(self.layout.extent(item), top))
            }
            Place::Anchor { selected, row } => {
                let item = find(selected);
                let top = (self.layout.spans[item].start as isize - row).max(0) as usize;
                (item, self.layout.keep_visible(item, top))
            }
            Place::Reveal(selected) => {
                let item = find(selected);
                (
                    item,
                    self.layout.spans[item].start.min(self.layout.bottom()),
                )
            }
        })
    }

    /// The selected node, as last drawn.
    fn selected(&self) -> Option<Node> {
        let (item, _) = self.position()?;
        Some(self.layout.items[item].node)
    }

    /// The view's first row nearest `top` that shows item `item`, or its
    /// first rows when it is taller than the view.
    fn fit(&self, item: usize, top: usize) -> usize {
        self.fit_rows(self.layout.spans[item].clone(), top)
    }

    fn fit_rows(&self, span: Range<usize>, top: usize) -> usize {
        let height = self.layout.height;
        let top = match span.len() > height {
            true => span.start,
            false => top.clamp(span.end.saturating_sub(height), span.start),
        };
        top.min(self.layout.bottom())
    }

    /// Selects `node`, keeping it at the row of the screen `item` was on,
    /// so what opens or closes around it does not move it.
    fn anchor(&mut self, node: Node, item: usize, top: usize) {
        let row = self.layout.spans[item].start as isize - top as isize;
        self.page().place = Place::Anchor {
            selected: node,
            row,
        };
    }

    /// Moves the selection `by` items, through the rest of a tall one
    /// first, the view following only as far as it must.
    fn step(&mut self, by: isize) {
        let Some((item, mut top)) = self.position() else {
            return;
        };
        let height = self.layout.height;
        let span = self.layout.spans[item].clone();
        if by > 0 && span.len() > height && span.end > top + height {
            top = (top + (height / 2).max(1)).min(span.end - height);
            self.page().place = Place::At {
                selected: self.layout.items[item].node,
                top,
            };
            return;
        }
        if by < 0 && span.len() > height && span.start < top {
            top = top.saturating_sub((height / 2).max(1)).max(span.start);
            self.page().place = Place::At {
                selected: self.layout.items[item].node,
                top,
            };
            return;
        }
        let last = self.layout.items.len() - 1;
        let next = item.saturating_add_signed(by).min(last);
        if by < 0 && item == 0 && self.page().start > 0 {
            self.anchor(self.layout.items[item].node, item, top);
            self.page().load_earlier(Some(WINDOW));
            return;
        }
        let node = self.layout.items[next].node;
        let top = self.layout.keep_visible(next, top);
        let at_end = next == last && top == self.layout.bottom() && by > 0;
        self.page().place = match at_end {
            true => Place::Latest,
            false => Place::At {
                selected: node,
                top,
            },
        };
    }

    /// Whether the selected item stands at the top of the tree.
    fn at_root(&self) -> bool {
        self.position()
            .is_none_or(|(item, _)| self.layout.items[item].parent.is_none())
    }

    /// Whether the selected node shows more than it would closed.
    fn selected_open(&mut self) -> bool {
        match self.selected() {
            Some(Node::Response(at)) => self
                .page()
                .transcript
                .get(at)
                .is_some_and(|entry| entry.group_open()),
            Some(Node::Entry(at)) => self
                .page()
                .transcript
                .get(at)
                .is_some_and(|entry| entry.expanded()),
            None => false,
        }
    }

    /// Opens the selected node; open already, steps into its first part, as
    /// → does on an open folder. `all` opens everything under it too.
    fn open_selected(&mut self, all: bool) {
        let Some((item, top)) = self.position() else {
            return;
        };
        let node = self.layout.items[item].node;
        let open = self.selected_open();
        let page = self.page();
        match node {
            Node::Response(at) => {
                let range = self.layout.items[item].response.clone().unwrap_or(at..at);
                if open && !all {
                    // Into its first part, as → steps into an open folder.
                    self.page().place = Place::Fit {
                        selected: Node::Entry(at),
                        top,
                    };
                    return;
                }
                let transcript = self.page().transcript_mut();
                if let Some(entry) = transcript.entry(at) {
                    entry.set_group_open(true);
                }
                if all {
                    for part in range {
                        if let Some(entry) = transcript.entry(part) {
                            entry.set_expanded(true);
                        }
                    }
                }
            }
            Node::Entry(at) => {
                if !page
                    .transcript
                    .get(at)
                    .is_some_and(|entry| entry.expandable())
                {
                    // As → on a file in Zed's project panel: nothing.
                    return;
                }
                if open && !all {
                    return self.step(1);
                }
                if let Some(entry) = page.transcript_mut().entry(at) {
                    entry.set_expanded(true);
                }
            }
        }
        // Opened in place, then brought into view from its top.
        self.page().place = Place::Opened {
            selected: node,
            top,
        };
    }

    /// Closes the selected node; closed already, selects and closes what it
    /// is part of, as ← does in a file tree.
    fn close_selected(&mut self) {
        let Some((item, top)) = self.position() else {
            return;
        };
        let node = self.layout.items[item].node;
        if self.selected_open() {
            let page = self.page();
            if let Some(entry) = page.transcript_mut().entry(node.entry()) {
                match node {
                    Node::Response(_) => entry.set_group_open(false),
                    Node::Entry(_) => entry.set_expanded(false),
                }
            }
            return self.anchor(node, item, top);
        }
        if let Some(parent) = self.layout.items[item].parent {
            let parent_node = self.layout.items[parent].node;
            let page = self.page();
            if let Some(entry) = page.transcript_mut().entry(parent_node.entry()) {
                entry.set_group_open(false);
            }
            // The response stays where it is on screen, or comes into view.
            self.page().place = Place::Fit {
                selected: parent_node,
                top: top.min(self.layout.spans[parent].start),
            };
        }
    }

    /// Selects what the selected node is part of, leaving it open.
    fn select_parent(&mut self) {
        let Some((item, top)) = self.position() else {
            return;
        };
        if let Some(parent) = self.layout.items[item].parent {
            let node = self.layout.items[parent].node;
            self.page().place = Place::Fit {
                selected: node,
                top,
            };
        }
    }

    /// Closes the response the selection is in, and every part of it,
    /// selecting the response.
    fn close_under(&mut self) {
        let Some((item, top)) = self.position() else {
            return;
        };
        let Some(range) = self.layout.items[item].response.clone() else {
            // A user message: close the part, as space would.
            return self.close_selected();
        };
        let response = self.layout.items[item].parent.unwrap_or(item);
        let transcript = self.page().transcript_mut();
        for part in range.clone() {
            if let Some(entry) = transcript.entry(part) {
                entry.set_expanded(false);
            }
        }
        if let Some(entry) = transcript.entry(range.start) {
            entry.set_group_open(false);
        }
        let node = Node::Response(range.start);
        // The response keeps its row on screen when it shows, else comes in
        // at the top of the view.
        match self.layout.spans[response].start < top {
            true => self.anchor(node, response, self.layout.spans[response].start),
            false => self.anchor(node, response, top),
        }
    }

    /// Opens or closes the selected node.
    fn toggle(&mut self) {
        match self.selected_open() {
            true => self.close_selected(),
            false => self.open_selected(false),
        }
    }

    /// Opens or closes every response and part, keeping the selection where
    /// it is on screen.
    fn open_all(&mut self, open: bool) {
        let Some((item, top)) = self.position() else {
            return;
        };
        let mut node = self.layout.items[item].node;
        // Closing hides the parts: the response takes their place.
        if !open && let Some(range) = &self.layout.items[item].response {
            node = Node::Response(range.start);
        }
        let item = match node {
            Node::Response(_) => self.layout.items[item].parent.unwrap_or(item),
            Node::Entry(_) => item,
        };
        let transcript = self.page().transcript_mut();
        let responses = transcript.responses();
        transcript
            .entries()
            .for_each(|entry| entry.set_expanded(open));
        for range in responses {
            if let Some(entry) = transcript.entry(range.start) {
                entry.set_group_open(open);
            }
        }
        self.anchor(node, item, top);
    }

    fn first(&mut self) {
        self.page().load_earlier(None);
        self.page().place = Place::Reveal(Node::Entry(0));
    }

    fn latest(&mut self) {
        self.page().place = Place::Latest;
        let page = self.page();
        // Back at the end, what is far from it unloads.
        if !page.messages.is_empty() {
            let at = transcript::horizon(&page.messages, WINDOW);
            if at > page.start {
                *page.transcript_mut() = page.saved(at..page.messages.len());
                page.start = at;
            }
        }
    }

    /// Scrolls so the selection stands in the middle of the view.
    fn center(&mut self) {
        let Some((item, _)) = self.position() else {
            return;
        };
        let span = &self.layout.spans[item];
        let top = (span.start + span.end.min(span.start + self.layout.height)) / 2;
        let top = top.saturating_sub(self.layout.height / 2);
        let node = self.layout.items[item].node;
        self.page().place = Place::At {
            selected: node,
            top: top.min(self.layout.bottom()),
        };
    }

    /// Scrolls so the selection stands at the top (`0`) or bottom (`1`).
    fn cursor_at(&mut self, edge: u8) {
        let Some((item, _)) = self.position() else {
            return;
        };
        let span = self.layout.spans[item].clone();
        let top = match edge {
            0 => span.start,
            _ => span.end.saturating_sub(self.layout.height),
        };
        let node = self.layout.items[item].node;
        self.page().place = Place::At {
            selected: node,
            top: top.min(self.layout.bottom()),
        };
    }

    /// Selects the prompt after the selection, or before it, loading
    /// earlier messages when there is none loaded before.
    fn jump_prompt(&mut self, forward: bool) {
        let Some((item, top)) = self.position() else {
            return;
        };
        let selected = self.layout.items[item].node.entry();
        let page = self.page();
        let count = page.transcript.len();
        let is_prompt = |at| page.transcript.get(at).is_some_and(|entry| entry.is_user());
        let found = match forward {
            true => (selected + 1..count).find(|&at| is_prompt(at)),
            false => (0..selected).rev().find(|&at| is_prompt(at)),
        };
        match found {
            Some(at) => {
                page.place = Place::Fit {
                    selected: Node::Entry(at),
                    top,
                }
            }
            None if !forward && page.start > 0 => {
                self.anchor(self.layout.items[item].node, item, top);
                self.page().load_earlier(Some(WINDOW));
                self.note = Some(Note::said("loaded earlier messages; press again"));
            }
            None => {
                let edge = match forward {
                    true => "this is the latest message you sent",
                    false => "this is the first message you sent",
                };
                self.note = Some(Note::said(edge));
            }
        }
    }

    /// The selected entry's saved message index and text, when it is a
    /// prompt of the thread that can be edited.
    fn selected_prompt(&mut self) -> Option<(usize, String)> {
        if self.pages.len() > 1 {
            return None;
        }
        let Node::Entry(selected) = self.selected()? else {
            return None;
        };
        let entry = self.page().transcript.get(selected)?;
        Some((entry.at()?, entry.prompt()?.to_owned()))
    }

    /// Edits the selected prompt in this thread or in a fork.
    async fn edit_prompt(&mut self, how: OutlineEdit) -> Option<Closed> {
        let Some((at, text)) = self.selected_prompt() else {
            let why = if self.pages.len() > 1 {
                "go back to the thread to edit its messages"
            } else if self.run.is_some() {
                "select a saved message; Ctrl+G edits the latest from the input"
            } else {
                "select a message you sent to edit it: { and } move between them"
            };
            self.note = Some(Note::said(why));
            return None;
        };
        let result = match how {
            // Nothing comes before the first message: a fork of it is a new thread.
            OutlineEdit::Fork if at == 0 => Ok(SessionId::new()),
            OutlineEdit::Fork => self.backend.fork_at(&self.thread, at).await,
            OutlineEdit::InPlace => {
                if self.run.is_some() {
                    self.note = Some(Note::said(
                        "the thread is answering: stop it or fork instead",
                    ));
                    return None;
                }
                self.backend
                    .rewind(&self.thread, at)
                    .await
                    .map(|()| self.thread.clone())
            }
        };
        match result {
            Ok(thread) => Some(Closed::Continue {
                thread,
                draft: Some(text),
            }),
            Err(error) => {
                self.note = Some(Note::failed(error));
                None
            }
        }
    }

    /// Forks the thread from the selection: a prompt is left out to be
    /// edited, anything else kept with the results of the calls it made; a
    /// response is kept whole.
    async fn fork_here(&mut self) -> Option<Closed> {
        if self.pages.len() > 1 {
            self.note = Some(Note::said("go back to the thread to fork it"));
            return None;
        }
        if self.selected_prompt().is_some() {
            return self.edit_prompt(OutlineEdit::Fork).await;
        }
        let (item, _) = self.position()?;
        let node = self.layout.items[item].node;
        let last = match (node, &self.layout.items[item].response) {
            (Node::Response(_), Some(range)) => range.end - 1,
            _ => node.entry(),
        };
        let page = self.page();
        let at = (node.entry()..=last)
            .rev()
            .find_map(|at| page.transcript.get(at).and_then(|entry| entry.at()));
        let Some(at) = at else {
            self.note = Some(Note::said(
                "this is not saved yet: fork once the answer ends",
            ));
            return None;
        };
        let keep = transcript::fork_point(&page.messages, at);
        if keep == 0 {
            self.note = Some(Note::said(
                "nothing comes before the first message: edit it to start over",
            ));
            return None;
        }
        match self.backend.fork_at(&self.thread, keep).await {
            Ok(thread) => Some(Closed::Continue {
                thread,
                draft: None,
            }),
            Err(error) => {
                self.note = Some(Note::failed(error));
                None
            }
        }
    }

    fn selected_agent(&mut self) -> Option<AgentId> {
        let Node::Entry(selected) = self.selected()? else {
            return None;
        };
        self.page().transcript.agent(selected).cloned()
    }

    /// Moves the view `by` rows, keeping the selection while any of it
    /// shows, else selecting the nearest item that does.
    pub(super) fn scroll(&mut self, by: isize) {
        if by == 0 {
            return;
        }
        let Some((item, top)) = self.position() else {
            return;
        };
        let top = top.saturating_add_signed(by).min(self.layout.bottom());
        let view = top..top + self.layout.height;
        let span = &self.layout.spans[item];
        let shows = span.start < view.end && span.end > view.start;
        let item = match (shows, by > 0) {
            (true, _) => item,
            (false, true) => self.layout.entry_at(top).unwrap_or(item),
            (false, false) => self
                .layout
                .entry_at(view.end.saturating_sub(1))
                .unwrap_or(item),
        };
        let node = self.layout.items[item].node;
        // At the bottom, the view follows what is added again.
        let at_end = top >= self.layout.bottom() && by > 0;
        self.page().place = match at_end {
            true => Place::Latest,
            false => Place::At {
                selected: node,
                top,
            },
        };
    }

    pub(super) fn draw(&mut self) -> Result<()> {
        let (width, height) = screen::size()?;
        let spinner = SPINNER[self.frame % SPINNER.len()];
        let page_index = self.pages.len() - 1;
        let metadata = if page_index == 0 {
            self.thread_times(width)
        } else {
            Vec::new()
        };
        let switched = self.layout_page != page_index;
        // Read the old viewport before changing history or wrapping, but
        // never use another page's layout to anchor this page.
        if !switched
            && matches!(self.page().place, Place::At { .. })
            && let Some((item, top)) = self.position()
        {
            let node = self.layout.items[item].node;
            self.anchor(node, item, top);
            let page = self.page();
            if !page.messages.is_empty() {
                if node.entry() < KEEP_NEAR {
                    page.load_earlier(Some(WINDOW));
                } else {
                    page.unload_far(node.entry());
                }
            }
        }
        let page = &mut self.pages[page_index];
        if self.focusing_activity {
            let running = self.run.is_some();
            if page.focus_activity(running) || !running {
                self.focusing_activity = false;
            }
        }
        page.layout_dirty |= switched;
        self.layout_page = page_index;
        self.layout
            .refresh(page, width.saturating_sub(2), &self.style);
        self.layout.height = height.saturating_sub(CHROME + metadata.len()).max(1);
        if std::mem::take(&mut self.editing) {
            let page = self.page();
            let latest = (0..page.transcript.len()).rev().find(|&at| {
                page.transcript
                    .get(at)
                    .is_some_and(|entry| entry.prompt().is_some())
            });
            if let Some(at) = latest {
                page.place = Place::Reveal(Node::Entry(at));
            }
        }
        let position = self.position();
        let selected = self.selected();
        let page = self.page();
        if let (Some((_, top)), Some(selected)) = (position, selected)
            && !matches!(page.place, Place::Latest | Place::At { .. })
        {
            page.place = Place::At { selected, top };
        }

        let (item, top) = position.map_or((None, 0), |(item, top)| (Some(item), top));
        let marked = item.map_or(0..0, |item| self.layout.spans[item].clone());
        // What the selection is part of shows a fainter mark beside it.
        let within = item
            .and_then(|item| self.layout.items[item].parent)
            .map_or(0..0, |parent| self.layout.extent(parent));
        // Chrome may contain wide characters and long titles. Never let a
        // row wrap onto the next line (especially from the bottom row).
        let mut lines = vec![clipped(&self.header(width), width.saturating_sub(1))];
        lines.extend(metadata);
        lines.extend(
            (top..self.layout.rows.len())
                .take(self.layout.height)
                .map(|row| {
                    let mark = match (marked.contains(&row), within.contains(&row)) {
                        (true, _) => palette().accent.paint("▌ ").to_string(),
                        (false, true) => palette().muted.paint("▏ ").to_string(),
                        (false, false) => "  ".to_owned(),
                    };
                    mark + &clipped(&self.layout.row(row, spinner), width.saturating_sub(2))
                }),
        );
        if self.layout.items.is_empty() {
            lines.push(format!("  {}", palette().muted.paint("Nothing said yet.")));
        }
        if self.help {
            lines.truncate(1);
            lines.push(String::new());
            lines.extend(screen::key_rows(KEYS, width));
            lines.truncate(height.saturating_sub(1));
        }
        let footer = clipped(&self.footer(width), width.saturating_sub(1));
        lines.resize(height.saturating_sub(1), String::new());
        lines.push(footer);
        if lines != self.painted {
            screen::repaint(&lines, &self.painted)?;
            self.painted = lines;
        }
        Ok(())
    }

    fn thread_times(&self, width: usize) -> Vec<String> {
        let today = Local::now().date_naive();
        let brief = |time: chrono::NaiveDateTime| {
            let format = match time.date() {
                date if date == today => "%H:%M",
                date if date.year() == today.year() => "%b %-d %H:%M",
                _ => "%Y-%m-%d %H:%M",
            };
            time.format(format).to_string()
        };
        let started = self.thread.started().map(brief);
        let last = self
            .last_message_at
            .and_then(|millis| i64::try_from(millis).ok())
            .and_then(DateTime::from_timestamp_millis)
            .map(|time| brief(time.with_timezone(&Local).naive_local()));
        let started = format!(" Started {}", started.as_deref().unwrap_or("—"));
        let last = format!(" Last message {}", last.as_deref().unwrap_or("—"));
        let pair = format!("{started} ·{last}");
        let width = width.saturating_sub(1);
        let rows = if display_width(&pair) <= width {
            vec![pair]
        } else {
            vec![started, last]
        };
        rows.into_iter()
            .map(|row| clipped(&palette().muted.paint(&row).to_string(), width))
            .chain([String::new()])
            .collect()
    }

    fn header(&self, width: usize) -> String {
        let spinner = SPINNER[self.frame % SPINNER.len()];
        let page = &self.pages[self.pages.len() - 1];
        let (view, working) = match &page.subject {
            Subject::Thread => (
                match self.origin {
                    ThreadOrigin::Agent => format!("{} · agent-started", self.title),
                    ThreadOrigin::User | ThreadOrigin::Unknown => self.title.clone(),
                },
                self.run.is_some(),
            ),
            Subject::Agent { label, working, .. } => {
                (format!("{label} · subagent of {}", self.title), *working)
            }
        };
        let mut tallies = Vec::new();
        if working {
            tallies.push(
                palette()
                    .accent
                    .paint(&format!("{spinner} working"))
                    .to_string(),
            );
        }
        if !self.asking.is_empty() {
            let close = if self.openable {
                "open it"
            } else {
                "close this"
            };
            tallies.push(
                format!("? needs approval: {close} to answer")
                    .yellow()
                    .to_string(),
            );
        }
        if let Some((item, _)) = self.position()
            && page.place != Place::Latest
        {
            tallies.push(
                palette()
                    .muted
                    .paint(&format!("{}/{}", item + 1, self.layout.items.len()))
                    .to_string(),
            );
        }
        screen::header(self.backend, &view, &tallies, width)
    }

    fn footer(&mut self, width: usize) -> String {
        if self.help {
            return screen::footer(None, " esc back", width);
        }
        if let Some(pending) = self.pending {
            let keys = match pending {
                'z' => " z: o/c open/close · R/M all · z/t/b scroll",
                _ => " g: g first",
            };
            return screen::footer(None, keys, width);
        }
        let agent = self.selected_agent().is_some();
        let thread = self.pages.len() == 1;
        let prompt = match self.selected() {
            Some(Node::Entry(at)) if thread => self
                .page()
                .transcript
                .get(at)
                .is_some_and(|entry| entry.prompt().is_some()),
            _ => false,
        };
        let mut keys = vec!["↑↓ move", "←→ fold"];
        if agent {
            keys.push("⏎ open");
        }
        if prompt {
            keys.push(match self.outline_edit {
                OutlineEdit::InPlace => "⏎ edit",
                OutlineEdit::Fork => "⏎ edit in fork",
            });
        }
        if self.openable && thread {
            keys.push("o continue");
        }
        keys.push("? keys");
        keys.push(if thread { "q close" } else { "esc back" });
        let keys = format!(" {}", keys.join(" · "));
        screen::footer(self.note.as_ref(), &keys, width)
    }
}
