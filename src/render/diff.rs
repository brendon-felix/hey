/* -------------------------------------------------------------------------- */
/*                               render/diff.rs                               */
/* -------------------------------------------------------------------------- */

use textwrap::core::display_width;
use yansi::Paint;

use super::code::Code;
use super::tool::{self, Mark};
use super::{Color, Style, palette, theme};
use crate::config::DiffLayout;

/// Fewest columns side-by-side changes need; narrower ones are unified.
const SPLIT_WIDTH: usize = 80;

/// The rows showing what a call to `write` or `edit` changes, at most
/// `width` columns wide: code in its own colours, with the sign and, where
/// the theme names its background, a tint behind it telling lines apart.
pub fn diff_rows(name: &str, args: &str, style: &Style, width: usize) -> Option<Vec<String>> {
    let hunks = tool::changes(name, args)?;
    let path = super::call_path(args);
    Some(rows(&hunks, path.as_deref(), style, width))
}

pub(super) fn rows(
    hunks: &[Vec<(Mark, String)>],
    path: Option<&str>,
    style: &Style,
    width: usize,
) -> Vec<String> {
    let has = |mark| hunks.iter().flatten().any(|(other, _)| *other == mark);
    // A new file has nothing to set beside it.
    let split = style.diff_layout == DiffLayout::Split
        && width >= SPLIT_WIDTH
        && has(Mark::Removed)
        && has(Mark::Added);
    let column = if split { (width - 3) / 2 } else { width };
    let mut rows = Vec::new();
    let mut path = path;
    for hunk in hunks {
        // A batch names the file that the changes after it are in.
        if let [(Mark::Printed, name)] = hunk.as_slice() {
            path = Some(name);
            rows.push(palette().muted.paint(&super::clip(name, width)).to_string());
            continue;
        }
        // Each edit is a snippet of its own, so none inherits the state of
        // the one before it.
        let mut old = Code::new(path, style.highlight);
        let mut new = Code::new(path, style.highlight);
        let mut cells = |mark| {
            let code = if mark == Mark::Removed {
                &mut old
            } else {
                &mut new
            };
            hunk.iter()
                .filter(|(other, _)| *other == mark)
                .map(|(_, line)| cell(code, mark, line, column))
                .collect::<Vec<_>>()
        };
        let (removed, added) = (cells(Mark::Removed), cells(Mark::Added));
        if !split {
            rows.extend(removed.into_iter().chain(added).flatten());
            continue;
        }
        let blank = " ".repeat(column);
        let border = palette().muted.paint("│").to_string();
        for at in 0..removed.len().max(added.len()) {
            let left = removed.get(at).map_or(&[][..], Vec::as_slice);
            let right = added.get(at).map_or(&[][..], Vec::as_slice);
            for row in 0..left.len().max(right.len()) {
                rows.push(format!(
                    "{} {border} {}",
                    left.get(row).unwrap_or(&blank),
                    right.get(row).unwrap_or(&blank)
                ));
            }
        }
    }
    rows
}

/// One changed line, wrapped and filled to `width` columns.
fn cell(code: &mut Code, mark: Mark, line: &str, width: usize) -> Vec<String> {
    let tint = theme::current().tint(mark == Mark::Added);
    let on = |text: &str, color: yansi::Color| match tint {
        Some(tint) => text.fg(color).bg(tint.into()).to_string(),
        None => text.fg(color).to_string(),
    };
    let color = match mark {
        Mark::Removed => yansi::Color::Red,
        Mark::Added | Mark::Printed => yansi::Color::Green,
    };
    code.wrapped_on(line, width.saturating_sub(2), tint)
        .into_iter()
        .enumerate()
        .map(|(at, row)| {
            let sign = if at == 0 { mark.sign() } else { "  " };
            let fill = " ".repeat(width.saturating_sub(display_width(&row) + 2));
            let fill = on(&fill, Color::Default.into());
            format!("{}{row}{fill}", on(sign, color))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Display;

    #[test]
    fn a_batch_names_each_file_above_its_changes() {
        let args = r#"{"files":[
            {"path":"a.rs","edits":[{"old_text":"x","new_text":"y"}]},
            {"path":"b.rs","edits":[{"old_text":"1","new_text":"2"}]}]}"#;
        let rows = diff_rows("edit_many", args, &style(DiffLayout::Unified), 40).unwrap();
        assert_eq!(rows.len(), 6);
        assert!(rows[0].contains("a.rs") && rows[3].contains("b.rs"));
    }

    fn style(diff_layout: DiffLayout) -> Style {
        Style::from(&Display {
            diff_layout,
            ..Display::default()
        })
    }

    const EDITS: &str = r#"{"path":"a.rs","edits":[
        {"old_text":"let a = 1;\nlet b = 2;","new_text":"let a = 3;"},
        {"old_text":"x\ny","new_text":"x\nz\ny"}]}"#;

    /// Rows without their colours, which other tests may switch.
    fn plain(rows: Vec<String>) -> Vec<String> {
        rows.iter()
            .map(|row| {
                let mut text = String::new();
                let mut rest = row.as_str();
                while let Some(at) = rest.find('\x1b') {
                    text.push_str(&rest[..at]);
                    rest = &rest[at + rest[at..].find('m').unwrap() + 1..];
                }
                text + rest
            })
            .collect()
    }

    #[test]
    fn unified_changes_put_what_an_edit_removes_first() {
        let rows = diff_rows("edit", EDITS, &style(DiffLayout::Unified), 100).unwrap();
        assert!(rows.iter().all(|row| display_width(row) == 100));
        let rows = plain(rows);
        let rows: Vec<_> = rows.iter().map(|row| row.trim_end()).collect();
        assert_eq!(
            rows,
            ["- let a = 1;", "- let b = 2;", "+ let a = 3;", "+ z"]
        );
    }

    #[test]
    fn split_changes_pair_lines_within_an_edit() {
        let split = style(DiffLayout::Split);
        let rows = plain(diff_rows("edit", EDITS, &split, 83).unwrap());
        assert!(rows.iter().all(|row| display_width(row) == 83));
        let cells: Vec<_> = rows
            .iter()
            .map(|row| row.split_once('│').unwrap())
            .map(|(old, new)| (old.trim(), new.trim()))
            .collect();
        assert_eq!(
            cells,
            [
                ("- let a = 1;", "+ let a = 3;"),
                ("- let b = 2;", ""),
                ("", "+ z")
            ]
        );
        let narrow = plain(diff_rows("edit", EDITS, &split, 60).unwrap());
        assert!(narrow.iter().all(|row| !row.contains('│')));
        let write = r#"{"path":"a.rs","content":"let a = 1;"}"#;
        let created = plain(diff_rows("write", write, &split, 100).unwrap());
        assert!(created[0].starts_with("+ let a = 1;"));
    }
}
