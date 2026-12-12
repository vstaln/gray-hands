//! Fitting a big window into a token budget, and showing one part of it.
//!
//! The structure stays (toolbars, controls, the containers a person would
//! name) and bulk is folded: the middle of long lists first, keeping the
//! first few items and the last ones (in a chat or a log the newest is at
//! the end), then the largest remaining blocks. Every fold says how much it
//! hides and which ref to `observe` to open it.

use std::collections::HashMap;

use super::{Line, View};
use crate::refs::Ref;

/// Long lists keep this many items from the start and from the end.
const KEEP_FIRST: usize = 3;
const KEEP_LAST: usize = 8;
/// A list counts as long past this many items.
const LONG: usize = KEEP_FIRST + KEEP_LAST + 1;

impl View {
    /// The element and everything inside it, with depths starting at zero.
    pub fn subtree(&self, r: Ref) -> Option<View> {
        let start = self.lines.iter().position(|line| line.r == r)?;
        let base = self.lines[start].depth;
        let end = subtree_end(&self.lines, start);
        let lines: Vec<Line> = self.lines[start..end]
            .iter()
            .map(|line| Line {
                depth: line.depth - base,
                ..line.clone()
            })
            .collect();
        let inside = |r: &Ref| lines.iter().any(|line| line.r == *r);
        Some(View {
            header: self.header.clone(),
            elided: self
                .elided
                .iter()
                .filter(|(r, _)| inside(r))
                .cloned()
                .collect(),
            focused: self.focused.filter(inside),
            lines,
        })
    }

    /// The outline, folded until it fits in about `max_tokens`.
    pub fn render_within(&self, max_tokens: usize) -> String {
        let full = self.render();
        if super::approx_tokens(&full) <= max_tokens {
            return full;
        }
        let mut fold = Fold::new(self, max_tokens);
        // A table's content comes first: its blank cells go, then the rest
        // of the window is folded, and only then the table itself. A
        // spreadsheet with 60 filled cells showed three of them, eight blank
        // ones and a hundred toolbar buttons, and an agent needed a second
        // look to read it.
        fold.drop_empty();
        fold.trim_long_lists(true);
        fold.fold_blocks(true, true);
        fold.trim_long_lists(false);
        fold.fold_blocks(true, false);
        fold.fold_blocks(false, false);
        self.render_with(&fold.hidden, &fold.notes)
    }
}

struct Fold<'v> {
    lines: &'v [Line],
    end: Vec<usize>,
    size: Vec<usize>,
    hidden: Vec<bool>,
    notes: HashMap<usize, (u16, String)>,
    total: usize,
    target: usize,
}

impl<'v> Fold<'v> {
    fn new(view: &'v View, max_tokens: usize) -> Fold<'v> {
        let lines = &view.lines;
        let size: Vec<usize> = lines
            .iter()
            .map(|l| 2 * usize::from(l.depth) + l.head.len() + l.tail.len() + 6)
            .collect();
        Fold {
            lines,
            end: (0..lines.len()).map(|i| subtree_end(lines, i)).collect(),
            total: size.iter().sum::<usize>() + view.header.len(),
            size,
            hidden: vec![false; lines.len()],
            notes: HashMap::new(),
            target: max_tokens * 4,
        }
    }

    fn over(&self) -> bool {
        self.total > self.target
    }

    fn children(&self, index: usize) -> Vec<usize> {
        let depth = self.lines[index].depth + 1;
        (index + 1..self.end[index])
            .filter(|&j| !self.hidden[j] && self.lines[j].depth == depth)
            .collect()
    }

    fn hide(&mut self, from: usize, to: usize) -> usize {
        let mut hidden = 0;
        for j in from..to {
            if !self.hidden[j] {
                self.hidden[j] = true;
                self.total -= self.size[j];
                hidden += 1;
            }
            // A note inside a hidden range would point at nothing.
            self.notes.remove(&j);
        }
        hidden
    }

    /// Hides the items of long tables that show an empty value and hold
    /// nothing, as long as others don't: a sheet's blank cells. Only in
    /// tables: an empty field in a form is one the agent is there to fill.
    fn drop_empty(&mut self) {
        for container in 0..self.lines.len() {
            if self.hidden[container] || !self.is_table(container) {
                continue;
            }
            let children = self.children(container);
            let empty: Vec<usize> = children
                .iter()
                .copied()
                .filter(|&c| self.end[c] == c + 1 && self.lines[c].tail == " = \"\"")
                .collect();
            if children.len() <= LONG || empty.is_empty() || empty.len() == children.len() {
                continue;
            }
            for &c in &empty {
                self.hide(c, c + 1);
            }
            // An item's head is a locator a step can use.
            let example = &self.lines[empty[0]].head;
            let depth = self.lines[container].depth + 1;
            self.notes.insert(
                empty[0],
                (
                    depth,
                    format!(
                        "{} empty ones not shown; a step can still name one, like {example}",
                        empty.len()
                    ),
                ),
            );
            self.total += 80;
        }
    }

    /// Whether the line is a table, whose items are what the window is for.
    fn is_table(&self, index: usize) -> bool {
        self.lines[index].head.split(' ').next() == Some("table")
    }

    /// Hides the middle of the longest lists first. With `spare_tables`,
    /// tables keep all their items.
    fn trim_long_lists(&mut self, spare_tables: bool) {
        while self.over() {
            let longest = (0..self.lines.len())
                .filter(|&i| !self.hidden[i] && !(spare_tables && self.is_table(i)))
                .map(|i| (self.children(i), i))
                .filter(|(children, _)| children.len() > LONG)
                .max_by_key(|(children, _)| children.len());
            let Some((children, container)) = longest else {
                return;
            };
            let first_hidden = children[KEEP_FIRST];
            let last_hidden_end = self.end[children[children.len() - KEEP_LAST - 1]];
            let items = children.len() - KEEP_FIRST - KEEP_LAST;
            self.hide(first_hidden, last_hidden_end);
            let r = self.lines[container].r;
            let depth = self.lines[container].depth + 1;
            self.notes.insert(
                first_hidden,
                (depth, format!("{items} more items, observe {r} to see all")),
            );
            self.total += 40;
        }
    }

    /// Folds the biggest visible block into one line. With `spare_tables`,
    /// a block that is or holds a table is left open. With `modest`, only
    /// blocks under half of what's left qualify, so a fold never swallows
    /// most of the window while smaller ones would do.
    fn fold_blocks(&mut self, modest: bool, spare_tables: bool) {
        while self.over() {
            let candidate = (0..self.lines.len())
                .filter(|&i| !self.hidden[i] && self.lines[i].depth > 0 && self.end[i] > i + 1)
                .filter(|&i| !(spare_tables && self.holds_table(i)))
                .map(|i| (self.inside(i), i))
                .filter(|&(inside, _)| inside > 0 && (!modest || inside * 2 < self.total))
                .max_by_key(|&(inside, _)| inside);
            let Some((_, block)) = candidate else { return };
            let count = self.hide(block + 1, self.end[block]);
            let r = self.lines[block].r;
            let depth = self.lines[block].depth + 1;
            self.notes.insert(
                block + 1,
                (
                    depth,
                    format!("{count} lines inside, observe {r} to see them"),
                ),
            );
            self.total += 40;
        }
    }

    /// Whether `index` is a table or has a visible one inside it.
    fn holds_table(&self, index: usize) -> bool {
        (index..self.end[index]).any(|j| !self.hidden[j] && self.is_table(j))
    }

    /// Characters of the visible lines inside `index`.
    fn inside(&self, index: usize) -> usize {
        (index + 1..self.end[index])
            .filter(|&j| !self.hidden[j])
            .map(|j| self.size[j])
            .sum()
    }
}

fn subtree_end(lines: &[Line], start: usize) -> usize {
    let depth = lines[start].depth;
    lines[start + 1..]
        .iter()
        .position(|line| line.depth <= depth)
        .map_or(lines.len(), |offset| start + 1 + offset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Role;
    use crate::outline::OutlineOptions;
    use crate::refs::RefTable;
    use crate::test_support::{node, snapshot};

    fn chat(messages: usize) -> View {
        let mut nodes = vec![
            node(1, Role::Window, "Chat", None),
            node(2, Role::Toolbar, "", Some(0)),
            node(3, Role::Button, "Back", Some(1)),
            node(4, Role::Group, "Messages", Some(0)),
        ];
        for i in 0..messages {
            let at = nodes.len();
            nodes.push(node(
                100 + i as u32 * 2,
                Role::Group,
                &format!("message {i}"),
                Some(3),
            ));
            nodes.push(node(
                101 + i as u32 * 2,
                Role::Button,
                &format!("React to message {i}"),
                Some(at),
            ));
        }
        nodes.push(node(9, Role::TextArea, "Message", Some(0)));
        View::build(
            &snapshot(nodes),
            &mut RefTable::default(),
            &OutlineOptions::default(),
        )
        .0
    }

    #[test]
    fn a_view_that_fits_is_unchanged() {
        let view = chat(3);
        assert_eq!(view.render_within(10_000), view.render());
    }

    #[test]
    fn long_lists_keep_their_ends_and_say_how_to_see_the_rest() {
        let text = chat(200).render_within(400);
        assert!(text.contains("button \"Back\""), "{text}");
        assert!(text.contains("textarea \"Message\""), "{text}");
        assert!(text.contains("message 0\""), "{text}");
        assert!(text.contains("message 199\""), "{text}");
        assert!(!text.contains("message 100\""), "{text}");
        assert!(
            text.contains("… 189 more items, observe e3 to see all"),
            "{text}"
        );
        assert!(
            crate::approx_tokens(&text) <= 400,
            "{}",
            crate::approx_tokens(&text)
        );
    }

    /// A spreadsheet window: a toolbar of 150 buttons (fewer than the
    /// sheet's filled cells, so the sheet is the longest list) and a sheet of 35
    /// rows by 8 columns with its first 20 rows filled.
    fn sheet() -> View {
        let mut nodes = vec![
            node(1, Role::Window, "Book", None),
            node(2, Role::Toolbar, "Standard", Some(0)),
        ];
        for i in 0..150 {
            nodes.push(node(5000 + i, Role::Button, &format!("Tool {i}"), Some(1)));
        }
        let table = nodes.len();
        nodes.push(node(3, Role::Table, "Sheet 1", Some(0)));
        for row in 1..=35u32 {
            for column in 0..8u8 {
                let name = format!("{}{row}", char::from(b'A' + column));
                let mut cell = node(
                    1000 + row * 8 + u32::from(column),
                    Role::TextField,
                    &name,
                    Some(table),
                );
                cell.value = Some(if row <= 20 {
                    format!("v{name}")
                } else {
                    String::new()
                });
                nodes.push(cell);
            }
        }
        View::build(
            &snapshot(nodes),
            &mut RefTable::default(),
            &OutlineOptions::default(),
        )
        .0
    }

    #[test]
    fn a_sheets_filled_cells_all_show_and_its_blank_ones_and_toolbar_fold() {
        let text = sheet().render_within(1500);
        for row in 1..=20 {
            for column in ["A", "D", "H"] {
                let cell = format!("field \"{column}{row}\" = \"v{column}{row}\"");
                assert!(text.contains(&cell), "{cell} missing:\n{text}");
            }
        }
        assert!(!text.contains("field \"A35\""), "{text}");
        assert!(
            text.contains(
                "… 120 empty ones not shown; a step can still name one, like field \"A21\""
            ),
            "{text}"
        );
        assert!(text.contains("toolbar \"Standard\""), "{text}");
        assert!(!text.contains("Tool 75"), "{text}");
        assert!(
            crate::approx_tokens(&text) <= 1500,
            "{}",
            crate::approx_tokens(&text)
        );
    }

    #[test]
    fn empty_fields_outside_a_table_stay() {
        let mut nodes = vec![
            node(1, Role::Window, "Sign up", None),
            node(2, Role::Group, "Form", Some(0)),
        ];
        for i in 0..20 {
            let mut field = node(10 + i, Role::TextField, &format!("Field {i}"), Some(1));
            field.value = Some(if i == 0 {
                "ada@example.com".into()
            } else {
                String::new()
            });
            nodes.push(field);
        }
        nodes.push(node(3, Role::Group, "Products", Some(0)));
        for i in 0..300 {
            nodes.push(node(
                1000 + i,
                Role::Button,
                &format!("Product {i}"),
                Some(22),
            ));
        }
        let view = View::build(
            &snapshot(nodes),
            &mut RefTable::default(),
            &OutlineOptions::default(),
        )
        .0;
        let text = view.render_within(1500);
        assert!(!text.contains("empty ones not shown"), "{text}");
    }

    #[test]
    fn subtree_shows_one_part_from_depth_zero() {
        let view = chat(2);
        let messages = view
            .lines
            .iter()
            .find(|l| l.head.contains("Messages"))
            .unwrap()
            .r;
        let part = view.subtree(messages).unwrap();
        assert_eq!(part.lines.len(), 5);
        assert_eq!(part.lines[0].depth, 0);
        assert!(!part.render().contains("Back"));
    }
}
