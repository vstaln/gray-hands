//! A read laid out: tables found in the picture with their cells filled, and
//! the outline elements a platform turns into its nodes.

use std::hash::{DefaultHasher, Hash, Hasher};

use super::{Read, Seen, SeenTable};
use crate::glyphs::Atlas;
use crate::model::{Rect, Role};
use crate::pixels::{self, Gray, Span};

/// A cell with text, by row and place in it, and how far its ink stops from
/// the grid lines left and right of it (see `pixels::margins`).
type Drawn = (usize, usize, Option<(usize, usize)>);

/// How far into a table's padding text must run to count as cut off.
const CUT: usize = 3;

/// Which cells hold text that is cut off, from each one's margins left and
/// right. A cell that fits keeps the table's padding on the side its text is
/// aligned to, so the smaller of a cell's two margins is that padding. Cells
/// that fit agree on it to a pixel, while centered text and text that is cut
/// off each have their own, so the table's padding is the smaller margin
/// most cells share. Text that is cut off starts at the padding on the left
/// and runs into it on the right.
fn cut_off(margins: &[Option<(usize, usize)>]) -> Vec<bool> {
    let smaller: Vec<usize> = margins
        .iter()
        .flatten()
        .map(|&(left, right)| left.min(right))
        .collect();
    let shared = |padding: usize| {
        smaller
            .iter()
            .filter(|&&margin| margin == padding || margin == padding + 1)
            .count()
    };
    // The larger of two equally common ones: cut-off text has the smaller.
    let padding = smaller
        .iter()
        .copied()
        .max_by_key(|&margin| (shared(margin), margin))
        .unwrap_or(0);
    margins
        .iter()
        .map(|cell| cell.is_some_and(|(left, right)| right + CUT <= padding && left <= padding + 2))
        .collect()
}

/// The tables in the picture, each cell holding the labels whose middle is
/// inside it, which leave `labels`. A cell with something drawn in it and no
/// label (a single character) is read by its shape.
pub(super) fn tables(
    full: &Gray<'_>,
    scale: usize,
    atlas: &Atlas,
    labels: &mut Vec<Seen>,
    singles: &[Seen],
) -> Vec<SeenTable> {
    // At the window's own size (a pixel a point) the search is quicker. Each
    // pixel keeps the darkest of the ones it stands for: averaged, GnuCash's
    // one-pixel column lines faded below what counts as a line.
    let (width, small_w, small_h) = (full.width(), full.width() / scale, full.height() / scale);
    let gray = full.pixels();
    let mut small = vec![0u8; small_w * small_h];
    for y in 0..small_h {
        for x in 0..small_w {
            let mut darkest = u8::MAX;
            for dy in 0..scale {
                for dx in 0..scale {
                    darkest = darkest.min(gray[(scale * y + dy) * width + scale * x + dx]);
                }
            }
            small[y * small_w + x] = darkest;
        }
    }
    let Some(picture) = Gray::new(small_w, small_h, &small) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for table in pixels::tables(&picture, 1.0) {
        let span = |s: &Span| (s.start as f64, s.len() as f64);
        let mut rows: Vec<Vec<Seen>> = Vec::new();
        // Where each cell's text sits between its grid lines.
        let mut drawn: Vec<Drawn> = Vec::new();
        for row in &table.rows {
            let mut cells = Vec::new();
            for column in &table.columns {
                let ((x, w), (y, h)) = (span(column), span(row));
                let cell = Rect { x, y, w, h };
                let inside = |seen: &Seen| {
                    let (cx, cy) = (
                        seen.frame.x + seen.frame.w / 2.0,
                        seen.frame.y + seen.frame.h / 2.0,
                    );
                    cx >= cell.x && cx < cell.x + cell.w && cy >= cell.y && cy < cell.y + cell.h
                };
                let mut text: Vec<String> = Vec::new();
                labels.retain(|label| {
                    let keep = !inside(label);
                    if !keep {
                        text.push(label.text.clone());
                    }
                    keep
                });
                if text.is_empty() {
                    text.extend(singles.iter().filter(|s| inside(s)).map(|s| s.text.clone()));
                }
                if text.is_empty() && pixels::has_ink(&picture, *column, *row) {
                    // Inside the grid lines, in the full picture.
                    let full_span = |s: &Span| Span {
                        start: scale * s.start + 2 * scale,
                        end: (scale * s.end).saturating_sub(2 * scale),
                    };
                    text.extend(atlas.read(full, full_span(column), full_span(row)));
                }
                let text = text.join(" ");
                if !text.is_empty() {
                    drawn.push((
                        rows.len(),
                        cells.len(),
                        pixels::margins(&picture, *column, *row),
                    ));
                }
                cells.push(Seen { text, frame: cell });
            }
            rows.push(cells);
        }
        // Text cut off by a narrow column ends in part of a letter, which
        // reads as anything: GnuCash's `GNC-512` came back as `GNC-5'`. The
        // part letter is dropped and the cut is shown.
        let margins: Vec<Option<(usize, usize)>> = drawn.iter().map(|d| d.2).collect();
        for ((row, cell, _), cut) in drawn.iter().zip(cut_off(&margins)) {
            if cut {
                let text = &mut rows[*row][*cell].text;
                text.pop();
                text.push('…');
            }
        }
        let (first, last) = (table.columns[0], table.columns[table.columns.len() - 1]);
        let (top, bottom) = (table.rows[0], table.rows[table.rows.len() - 1]);
        found.push(SeenTable {
            frame: Rect {
                x: first.start as f64,
                y: top.start as f64,
                w: (last.end - first.start) as f64,
                h: (bottom.end - top.start) as f64,
            },
            rows,
        });
    }
    found
}

/// One element of the outline made from a read: its stable id, and its parent
/// as an index into the same list (`None`: the window itself).
#[derive(Clone, Debug, PartialEq)]
pub struct Element {
    pub id: u64,
    pub role: Role,
    pub name: String,
    pub value: Option<String>,
    pub frame: Rect,
    pub parent: Option<usize>,
}

/// The read as outline elements: each table as a table of rows of cells, then
/// the loose labels. A cell is named after its column (the header row's
/// text) and holds its own text, so GnuCash's reconcile column reads
/// `cell "R" = "n"`. A cell's id follows its place, so a cell whose text
/// changes keeps its ref and the diff shows the new text.
pub fn elements(read: &Read) -> Vec<Element> {
    let id = |kind: &str, table: usize, row: usize, column: usize| {
        let mut hasher = DefaultHasher::new();
        (kind, table, row, column).hash(&mut hasher);
        hasher.finish()
    };
    let mut out = Vec::new();
    for (t, table) in read.tables.iter().enumerate() {
        let Some(header) = table.rows.first() else {
            continue;
        };
        let table_at = out.len();
        out.push(Element {
            id: id("table", t, 0, 0),
            role: Role::Table,
            name: String::new(),
            value: None,
            frame: table.frame,
            parent: None,
        });
        for (r, row) in table.rows.iter().enumerate() {
            let Some(first) = row.first() else { continue };
            let row_at = out.len();
            out.push(Element {
                id: id("row", t, r, 0),
                role: Role::Row,
                name: String::new(),
                value: None,
                frame: Rect {
                    w: table.frame.w,
                    ..first.frame
                },
                parent: Some(table_at),
            });
            for (c, cell) in row.iter().enumerate() {
                let (name, value) = if r == 0 {
                    (cell.text.clone(), None)
                } else {
                    (
                        header.get(c).map(|h| h.text.clone()).unwrap_or_default(),
                        Some(cell.text.clone()),
                    )
                };
                out.push(Element {
                    id: id("cell", t, r, c),
                    role: Role::Cell,
                    name,
                    value,
                    frame: cell.frame,
                    parent: Some(row_at),
                });
            }
        }
    }
    for label in &read.labels {
        out.push(Element {
            id: label.id(),
            role: Role::Seen,
            name: label.text.clone(),
            value: None,
            frame: label.frame,
            parent: None,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_that_runs_into_the_padding_is_cut_off_and_aligned_text_is_not() {
        // GnuCash's register: left-aligned text 10 from the line, numbers
        // right-aligned 10 from it, and a narrow column's text 5 from it.
        let register = [
            Some((10, 60)),
            Some((50, 10)),
            Some((10, 5)),
            Some((9, 72)),
            None,
        ];
        assert_eq!(cut_off(&register), [false, false, true, false, false]);
        // A grid of right-aligned amounts in wide columns: none is cut off.
        let amounts = [Some((40, 10)), Some((52, 10)), Some((31, 9))];
        assert_eq!(cut_off(&amounts), [false, false, false]);
        // Centered marks and words have wide margins on both sides; they
        // don't raise the padding the left-aligned text is held to.
        let centered = [
            Some((30, 31)),
            Some((24, 25)),
            Some((40, 41)),
            Some((18, 19)),
            Some((8, 40)),
            Some((8, 22)),
            Some((9, 55)),
        ];
        assert_eq!(cut_off(&centered), [false; 7]);
        // Most cells cut off: the padding can't be told, so none is marked.
        let narrow = [Some((10, 5)), Some((10, 5)), Some((10, 5))];
        assert_eq!(cut_off(&narrow), [false, false, false]);
    }

    #[test]
    fn a_table_becomes_rows_of_cells_named_by_their_column() {
        let header = |text: &str, x: f64| Seen {
            text: text.into(),
            frame: Rect {
                x,
                y: 0.0,
                w: 40.0,
                h: 20.0,
            },
        };
        let read = Read {
            labels: vec![],
            tables: vec![SeenTable {
                frame: Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 80.0,
                    h: 40.0,
                },
                rows: vec![
                    vec![header("Date", 0.0), header("R", 40.0)],
                    vec![
                        Seen {
                            text: "09/11".into(),
                            ..header("", 0.0)
                        },
                        Seen {
                            text: "n".into(),
                            ..header("", 40.0)
                        },
                    ],
                ],
            }],
        };
        let elements = elements(&read);
        let cell = elements
            .iter()
            .find(|e| e.role == Role::Cell && e.value.as_deref() == Some("n"))
            .unwrap();
        assert_eq!(cell.name, "R");
    }
}
