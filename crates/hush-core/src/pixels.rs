//! What a window's pixels say about its layout, for apps that show little or
//! nothing to accessibility (GnuCash's GTK windows, games, apps that draw
//! their own interface): where its tables are, with their rows, columns and
//! cells, and which parts of the window changed since the last look.
//!
//! Pure computation on a grayscale picture, so every platform shares it; a
//! platform only captures the picture. Positions are in the picture's pixels;
//! the caller knows how many pixels make a point.

use std::hash::{DefaultHasher, Hash, Hasher};

/// A grayscale picture, one byte per pixel, rows top to bottom.
#[derive(Clone, Copy, Debug)]
pub struct Gray<'a> {
    width: usize,
    height: usize,
    pixels: &'a [u8],
}

impl<'a> Gray<'a> {
    /// `None` unless `pixels` holds `width` times `height` bytes.
    pub fn new(width: usize, height: usize, pixels: &'a [u8]) -> Option<Gray<'a>> {
        (width > 0 && height > 0 && pixels.len() >= width * height).then_some(Gray {
            width,
            height,
            pixels,
        })
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn pixels(&self) -> &'a [u8] {
        self.pixels
    }
}

impl Gray<'_> {
    pub(crate) fn at(&self, x: usize, y: usize) -> i32 {
        i32::from(self.pixels[y * self.width + x])
    }
}

/// A run of pixels along one axis, end exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn len(&self) -> usize {
        self.end - self.start
    }

    pub fn is_empty(&self) -> bool {
        self.end <= self.start
    }

    fn overlap(&self, other: &Span) -> usize {
        self.end
            .min(other.end)
            .saturating_sub(self.start.max(other.start))
    }
}

/// A grid drawn in the picture: its columns left to right and rows top to
/// bottom. Cell (row, column) is their crossing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    pub columns: Vec<Span>,
    pub rows: Vec<Span>,
}

/// How much darker or lighter than both sides a pixel must be to belong to a
/// drawn line, or than the pixel above to start a row. JPEG noise and
/// antialiasing stay under it; GnuCash's grid lines and row colors clear it.
const CONTRAST: i32 = 14;

/// The tables in the picture. `scale` is how many pixels make a point (2 for
/// a picture taken at twice the window's size).
pub fn tables(picture: &Gray<'_>, scale: f64) -> Vec<Table> {
    let points = |n: f64| (n * scale).round().max(1.0) as usize;
    // A column line spans at least three rows of text; a letter's stroke
    // never does.
    let separators = column_lines(picture, points(48.0));
    let mut tables = Vec::new();
    for group in overlapping(&separators) {
        if let Some(table) = table_from(picture, &group, points(10.0)) {
            tables.push(table);
        }
    }
    tables
}

/// A vertical line: its x (center) and the rows it covers.
#[derive(Clone, Copy, Debug)]
struct Line {
    x: usize,
    span: Span,
}

/// Vertical lines at least `min_run` pixels long: columns of pixels that are
/// darker (or lighter) than the pixels two to each side, as a 1 to 3 pixel
/// line is. Neighboring columns of one thick line merge.
fn column_lines(picture: &Gray<'_>, min_run: usize) -> Vec<Line> {
    let (w, h) = (picture.width, picture.height);
    if w < 5 || h < min_run {
        return Vec::new();
    }
    let mut found: Vec<Line> = Vec::new();
    for x in 2..w - 2 {
        let mut best = Span { start: 0, end: 0 };
        let (mut start, mut gap) = (None::<usize>, 0usize);
        for y in 0..=h {
            let on = y < h && {
                let (p, l, r) = (picture.at(x, y), picture.at(x - 2, y), picture.at(x + 2, y));
                (l - p > CONTRAST && r - p > CONTRAST) || (p - l > CONTRAST && p - r > CONTRAST)
            };
            match (on, start) {
                (true, None) => {
                    start = Some(y);
                    gap = 0;
                }
                (true, Some(_)) => gap = 0,
                // A short break (a crossing row line, a dropped pixel) doesn't end the line.
                (false, Some(_)) if gap < 2 && y < h => gap += 1,
                (false, Some(s)) => {
                    let end = y - gap;
                    if end - s > best.len() {
                        best = Span { start: s, end };
                    }
                    start = None;
                }
                (false, None) => {}
            }
        }
        if best.len() < min_run {
            continue;
        }
        match found.last_mut() {
            Some(last) if x - last.x <= 2 && last.span.overlap(&best) * 2 > best.len() => {
                last.x = (last.x + x).div_ceil(2);
            }
            _ => found.push(Line { x, span: best }),
        }
    }
    found
}

/// Lines grouped by the rows they share: each group is one table's column
/// lines.
fn overlapping(lines: &[Line]) -> Vec<Vec<Line>> {
    let mut groups: Vec<Vec<Line>> = Vec::new();
    for line in lines {
        let home = groups.iter_mut().find(|group| {
            group.iter().any(|other| {
                let shared = other.span.overlap(&line.span);
                shared * 5 >= other.span.len().min(line.span.len()) * 3
            })
        });
        match home {
            Some(group) => group.push(*line),
            None => groups.push(vec![*line]),
        }
    }
    groups.retain(|group| group.len() >= 2);
    groups
}

/// The table one group of column lines draws: its rows from where the shade
/// changes across the whole width between the lines, and its outer edges from
/// how far those changes reach.
fn table_from(picture: &Gray<'_>, lines: &[Line], min_row: usize) -> Option<Table> {
    let top = lines.iter().map(|l| l.span.start).min()?;
    let bottom = lines.iter().map(|l| l.span.end).max()?;
    let (left_line, right_line) = (lines.first()?.x, lines.last()?.x);
    let across = |y: usize, from: usize, to: usize| {
        let changed = (from..to)
            .filter(|&x| (picture.at(x, y) - picture.at(x, y - 1)).abs() > CONTRAST)
            .count();
        changed * 2 >= (to - from).max(1)
    };
    // Row boundaries: where most of the width between the first and last
    // column line changes shade.
    let mut boundaries: Vec<usize> = Vec::new();
    for y in top.max(1)..bottom.min(picture.height) {
        if across(y, left_line, right_line) {
            match boundaries.last() {
                Some(&last) if y - last <= 2 => {}
                _ => boundaries.push(y),
            }
        }
    }
    let mut edges = vec![top];
    edges.extend(boundaries.iter().copied().filter(|&y| y > top));
    edges.push(bottom);
    let rows: Vec<Span> = edges
        .windows(2)
        .map(|pair| Span {
            start: pair[0],
            end: pair[1],
        })
        .filter(|row| row.len() >= min_row)
        .collect();
    // The empty space below the last row (a register's unused area) reads as
    // one tall row: rows are about the same height, so a much taller one
    // isn't a row.
    let mut heights: Vec<usize> = rows.iter().map(Span::len).collect();
    heights.sort_unstable();
    let typical = heights.get(heights.len() / 2).copied().unwrap_or(0);
    let rows: Vec<Span> = rows
        .into_iter()
        .filter(|row| row.len() <= typical * 2)
        .collect();
    if rows.len() < 2 {
        return None;
    }
    // The outer columns end where the row boundaries stop: the first and last
    // cells often have no line of their own on the outside.
    let reach = |toward_left: bool| -> usize {
        let mut ends: Vec<usize> = boundaries
            .iter()
            .map(|&y| {
                let mut x = if toward_left { left_line } else { right_line };
                loop {
                    let next = if toward_left {
                        x.checked_sub(1)
                    } else {
                        Some(x + 1).filter(|&n| n < picture.width)
                    };
                    let Some(next) = next else { break x };
                    if (picture.at(next, y) - picture.at(next, y - 1)).abs() <= CONTRAST {
                        break x;
                    }
                    x = next;
                }
            })
            .collect();
        ends.sort_unstable();
        ends.get(ends.len() / 2).copied().unwrap_or(if toward_left {
            left_line
        } else {
            right_line
        })
    };
    let (left, right) = (reach(true), reach(false));
    let mut xs = vec![left];
    xs.extend(
        lines
            .iter()
            .map(|l| l.x)
            .filter(|&x| x > left + 2 && x + 2 < right),
    );
    xs.push(right);
    let columns: Vec<Span> = xs
        .windows(2)
        .map(|pair| Span {
            start: pair[0],
            end: pair[1],
        })
        .filter(|column| column.len() >= min_row)
        .collect();
    (columns.len() >= 2).then_some(Table { columns, rows })
}

/// Whether the cell holds something drawn on its background: text, a mark.
/// A single character counts.
pub fn has_ink(picture: &Gray<'_>, column: Span, row: Span) -> bool {
    // Inset past the grid lines, inside the picture; the background is the
    // most common shade.
    let (x0, x1) = (
        column.start + 2,
        column.end.min(picture.width).saturating_sub(2),
    );
    let (y0, y1) = (row.start + 2, row.end.min(picture.height).saturating_sub(2));
    if x1 <= x0 || y1 <= y0 {
        return false;
    }
    let mut counts = [0u32; 256];
    for y in y0..y1 {
        for x in x0..x1 {
            counts[picture.pixels[y * picture.width + x] as usize] += 1;
        }
    }
    let background = (0..256).max_by_key(|&v| counts[v]).unwrap_or(0) as i32;
    let inked = (y0..y1)
        .flat_map(|y| (x0..x1).map(move |x| (x, y)))
        .filter(|&(x, y)| (picture.at(x, y) - background).abs() > 60)
        .count();
    inked >= 6
}

/// How far what the cell holds stops from its left and right grid lines,
/// in pixels. `None` for an empty cell, and for one whose last column of ink
/// runs most of its height: that is a border or a menu button, not text.
pub fn margins(picture: &Gray<'_>, column: Span, row: Span) -> Option<(usize, usize)> {
    let (x0, x1) = (
        column.start + 2,
        column.end.min(picture.width).saturating_sub(1),
    );
    let (y0, y1) = (row.start + 2, row.end.min(picture.height).saturating_sub(2));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let mut counts = [0u32; 256];
    for y in y0..y1 {
        for x in x0..x1 {
            counts[picture.pixels[y * picture.width + x] as usize] += 1;
        }
    }
    let background = (0..256).max_by_key(|&v| counts[v]).unwrap_or(0) as i32;
    let inked = |x: usize| {
        (y0..y1)
            .filter(|&y| (picture.at(x, y) - background).abs() > 60)
            .count()
    };
    let first = (x0..x1).find(|&x| inked(x) > 0)?;
    let last = (x0..x1).rev().find(|&x| inked(x) > 0)?;
    if inked(last) * 10 >= (y1 - y0) * 7 {
        return None;
    }
    Some((first - column.start, column.end - last))
}

/// Size of the squares `tiles` hashes, in pixels.
pub const TILE: usize = 32;

/// A hash of each `TILE`-pixel square, row by row: the squares whose hash
/// changed between two pictures are the parts that need reading again.
pub fn tiles(picture: &Gray<'_>) -> Vec<u64> {
    let across = picture.width.div_ceil(TILE);
    let down = picture.height.div_ceil(TILE);
    let mut hashes = Vec::with_capacity(across * down);
    for ty in 0..down {
        for tx in 0..across {
            let mut hasher = DefaultHasher::new();
            for y in ty * TILE..((ty + 1) * TILE).min(picture.height) {
                let row = y * picture.width;
                let from = row + tx * TILE;
                let to = row + ((tx + 1) * TILE).min(picture.width);
                picture.pixels[from..to].hash(&mut hasher);
            }
            hashes.push(hasher.finish());
        }
    }
    hashes
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A white picture with a table: dark column lines at `xs` from `top` to
    /// `bottom`, rows of `row` pixels in alternating shades, and some "text".
    fn drawn(w: usize, h: usize, xs: &[usize], top: usize, bottom: usize, row: usize) -> Vec<u8> {
        let mut p = vec![255u8; w * h];
        for y in top..bottom {
            let shade = if ((y - top) / row).is_multiple_of(2) {
                235
            } else {
                205
            };
            for x in xs[0]..*xs.last().unwrap() {
                p[y * w + x] = shade;
            }
        }
        for &x in xs {
            for y in top..bottom {
                p[y * w + x] = 120;
            }
        }
        // A letter-sized stroke in the second row's first cell: too short for a line.
        for y in top + row + 4..top + row + 14 {
            p[y * w + xs[0] + 10] = 20;
        }
        p
    }

    #[test]
    fn margins_tell_text_that_fits_from_text_that_is_cut_off() {
        // A cell 40 wide and 16 tall between grid lines at x 10 and x 50.
        let (w, h) = (60usize, 16usize);
        let cell = |ink: std::ops::Range<usize>, tall: bool| {
            let mut pixels = vec![230u8; w * h];
            for y in 0..h {
                pixels[y * w + 10] = 20;
                pixels[y * w + 50] = 20;
            }
            for x in ink {
                for y in if tall { 2..14 } else { 6..10 } {
                    pixels[y * w + x] = 30;
                }
            }
            pixels
        };
        let (column, row) = (Span { start: 10, end: 50 }, Span { start: 0, end: 16 });
        let fits = cell(20..35, false);
        let picture = Gray::new(w, h, &fits).unwrap();
        assert_eq!(margins(&picture, column, row), Some((10, 16)));
        let cut = cell(20..46, false);
        let picture = Gray::new(w, h, &cut).unwrap();
        assert_eq!(margins(&picture, column, row), Some((10, 5)));
        // A line down the right side is a border or a button, not text.
        let boxed = cell(46..47, true);
        let picture = Gray::new(w, h, &boxed).unwrap();
        assert_eq!(margins(&picture, column, row), None);
        let empty = cell(0..0, false);
        let picture = Gray::new(w, h, &empty).unwrap();
        assert_eq!(margins(&picture, column, row), None);
    }

    #[test]
    fn finds_the_rows_and_columns_of_a_drawn_table() {
        let (w, h) = (300, 200);
        let mut pixels = drawn(w, h, &[20, 100, 180, 260], 30, 150, 20);
        // The lines go on below the last row, through empty space.
        for x in [20, 100, 180, 260] {
            for y in 150..195 {
                pixels[y * w + x] = 120;
            }
        }
        let found = tables(&Gray::new(w, h, &pixels).unwrap(), 1.0);
        assert_eq!(found.len(), 1, "{found:?}");
        let table = &found[0];
        assert_eq!(table.columns.len(), 3, "{table:?}");
        assert_eq!(table.rows.len(), 6, "{table:?}");
        assert!(
            table.rows.iter().all(|r| (19..=21).contains(&r.len())),
            "{table:?}"
        );
    }

    #[test]
    fn text_alone_is_no_table() {
        let (w, h) = (200, 100);
        let mut pixels = vec![255u8; w * h];
        for x in (10..190).step_by(6) {
            for y in 40..52 {
                pixels[y * w + x] = 0;
            }
        }
        assert!(tables(&Gray::new(w, h, &pixels).unwrap(), 1.0).is_empty());
    }

    #[test]
    fn a_single_character_counts_as_ink() {
        let (w, h) = (300, 200);
        let pixels = drawn(w, h, &[20, 100, 180, 260], 30, 150, 20);
        let picture = Gray::new(w, h, &pixels).unwrap();
        let table = &tables(&picture, 1.0)[0];
        assert!(has_ink(&picture, table.columns[0], table.rows[1]));
        assert!(!has_ink(&picture, table.columns[1], table.rows[1]));
    }

    #[test]
    fn only_the_changed_tile_hashes_differently() {
        let (w, h) = (100, 70);
        let before = vec![200u8; w * h];
        let mut after = before.clone();
        after[40 * w + 70] = 0;
        let (a, b) = (
            tiles(&Gray::new(w, h, &before).unwrap()),
            tiles(&Gray::new(w, h, &after).unwrap()),
        );
        let changed: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
        // 4 tiles across, 3 down: (70, 40) is in tile (2, 1).
        assert_eq!(changed, [4 + 2]);
    }

    /// A real window, when one is given: `HUSH_PIXELS_FIXTURE=window.pgm`.
    #[test]
    #[ignore]
    fn reads_a_real_window() {
        let path = std::env::var("HUSH_PIXELS_FIXTURE").expect("HUSH_PIXELS_FIXTURE");
        let data = std::fs::read(path).unwrap();
        let header_end = data.iter().position(|&b| b == b'\n').unwrap();
        let header = String::from_utf8_lossy(&data[..header_end]);
        let fields: Vec<usize> = header
            .split_whitespace()
            .skip(1)
            .map(|f| f.parse().unwrap())
            .collect();
        let picture = Gray::new(fields[0], fields[1], &data[header_end + 1..]).unwrap();
        let started = std::time::Instant::now();
        let found = tables(&picture, 1.0);
        let took = started.elapsed();
        for table in &found {
            println!("columns {:?}", table.columns);
            println!("rows {:?}", table.rows);
            for row in &table.rows {
                let marks: String = table
                    .columns
                    .iter()
                    .map(|&c| if has_ink(&picture, c, *row) { '#' } else { '.' })
                    .collect();
                println!("{row:?} {marks}");
            }
        }
        println!("{} tables in {took:?}", found.len());
    }
}
