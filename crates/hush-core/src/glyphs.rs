//! Reading characters from pixels by their exact shape, learned from the
//! window itself.
//!
//! Text recognition reads words well but drops a character that stands alone
//! (GnuCash's reconcile column holds just `n`, `c` or `y`; Apple's recognizer
//! returns nothing for it in either mode). The same window draws those
//! letters inside words it does read, in the same font and size. So each
//! word read is split into its letters' shapes, and a lone character is
//! matched against them. Matching shapes needs no model and works the same on
//! every platform.

use crate::pixels::{Gray, Span};

/// One character's ink: which pixels of its tight box are drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Glyph {
    width: usize,
    height: usize,
    ink: Vec<bool>,
}

/// How far from the background a pixel must be to count as ink. Antialiased
/// edges fall either side of it the same way in a word and alone, so a
/// letter's shape repeats exactly.
const INK: i32 = 60;

/// The glyphs drawn in a box (`columns` and `rows` of the picture), left to
/// right: runs of columns holding ink, split where a column holds none.
pub fn glyphs_in(picture: &Gray<'_>, columns: Span, rows: Span) -> Vec<(Span, Glyph)> {
    let (x1, y1) = (
        columns.end.min(picture.width()),
        rows.end.min(picture.height()),
    );
    let (x0, y0) = (columns.start.min(x1), rows.start.min(y1));
    if x1 <= x0 || y1 <= y0 {
        return Vec::new();
    }
    let background = most_common(picture, x0, x1, y0, y1);
    let inked = |x: usize, y: usize| (picture.at(x, y) - background).abs() > INK;
    let mut found = Vec::new();
    let mut start = None;
    for x in x0..=x1 {
        let any = x < x1 && (y0..y1).any(|y| inked(x, y));
        match (any, start) {
            (true, None) => start = Some(x),
            (false, Some(s)) => {
                start = None;
                let Some(top) = (y0..y1).find(|&y| (s..x).any(|xx| inked(xx, y))) else {
                    continue;
                };
                let bottom = (y0..y1)
                    .rev()
                    .find(|&y| (s..x).any(|xx| inked(xx, y)))
                    .unwrap_or(top)
                    + 1;
                let ink = (top..bottom)
                    .flat_map(|y| (s..x).map(move |xx| (xx, y)))
                    .map(|(xx, y)| inked(xx, y))
                    .collect();
                found.push((
                    Span { start: s, end: x },
                    Glyph {
                        width: x - s,
                        height: bottom - top,
                        ink,
                    },
                ));
            }
            _ => {}
        }
    }
    found
}

/// One connected piece of ink: its pixels, relative to its own box.
struct Blob {
    left: usize,
    width: usize,
    height: usize,
    cells: Vec<(usize, usize)>,
}

impl Blob {
    /// Whether the stroke leans like a slash: its ink sits to the right at
    /// the top and to the left at the bottom, by a good part of its width.
    /// A `1` stands upright, and its flag puts the top's ink to the left.
    fn leans_like_a_slash(&self) -> bool {
        if self.width < 3 || self.height < 6 {
            return false;
        }
        let middle = |rows: std::ops::Range<usize>| {
            let inside: Vec<usize> = self
                .cells
                .iter()
                .filter(|(_, y)| rows.contains(y))
                .map(|(x, _)| *x)
                .collect();
            (!inside.is_empty()).then(|| inside.iter().sum::<usize>() as f64 / inside.len() as f64)
        };
        let third = self.height / 3;
        match (middle(0..third), middle(self.height - third..self.height)) {
            (Some(top), Some(bottom)) => top - bottom >= LEAN * self.width as f64,
            _ => false,
        }
    }
}

/// How far right of its bottom a slash's top sits, as a share of its width.
/// A slash drawn 5 pixels wide spans about 3 of them from bottom to top; a
/// `1` spans none.
const LEAN: f64 = 0.4;

/// The connected pieces of ink in a box, left to right. Unlike `glyphs_in`,
/// two characters that share a column of pixels stay apart: a slash tucks
/// under the bar of the `7` after it.
fn blobs_in(picture: &Gray<'_>, columns: Span, rows: Span) -> Vec<Blob> {
    let (x1, y1) = (
        columns.end.min(picture.width()),
        rows.end.min(picture.height()),
    );
    let (x0, y0) = (columns.start.min(x1), rows.start.min(y1));
    if x1 <= x0 || y1 <= y0 {
        return Vec::new();
    }
    let (w, h) = (x1 - x0, y1 - y0);
    let background = most_common(picture, x0, x1, y0, y1);
    let mut ink: Vec<bool> = (0..w * h)
        .map(|i| (picture.at(x0 + i % w, y0 + i / w) - background).abs() > INK)
        .collect();
    let mut found = Vec::new();
    for start in 0..w * h {
        if !ink[start] {
            continue;
        }
        ink[start] = false;
        let mut cells = vec![(start % w, start / w)];
        let mut next = 0;
        while let Some(&(x, y)) = cells.get(next) {
            next += 1;
            for (dx, dy) in [
                (-1i64, -1i64),
                (0, -1),
                (1, -1),
                (-1, 0),
                (1, 0),
                (-1, 1),
                (0, 1),
                (1, 1),
            ] {
                let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                    continue;
                }
                let at = ny as usize * w + nx as usize;
                if ink[at] {
                    ink[at] = false;
                    cells.push((nx as usize, ny as usize));
                }
            }
        }
        let left = cells.iter().map(|c| c.0).min().unwrap_or(0);
        let right = cells.iter().map(|c| c.0).max().unwrap_or(0);
        let top = cells.iter().map(|c| c.1).min().unwrap_or(0);
        let bottom = cells.iter().map(|c| c.1).max().unwrap_or(0);
        found.push(Blob {
            left,
            width: right - left + 1,
            height: bottom - top + 1,
            cells: cells
                .into_iter()
                .map(|(x, y)| (x - left, y - top))
                .collect(),
        });
    }
    found.sort_by_key(|blob| blob.left);
    found
}

/// `text` with each `1` that is drawn as a slash put right. Text
/// recognition without language correction reads the slashes of a date as
/// ones: GnuCash's `10/02/26` came back as `10102126`. Only when the box
/// holds exactly one piece of ink per character, so each `1` has its shape;
/// a line at the end taller than the characters (a field's edge, read as one
/// more `1`) is dropped first.
pub fn slashes_put_right(picture: &Gray<'_>, columns: Span, rows: Span, text: &str) -> String {
    if !text.contains('1') || text.chars().any(char::is_whitespace) {
        return text.to_owned();
    }
    let blobs = blobs_in(picture, columns, rows);
    let mut letters: Vec<char> = text.chars().collect();
    let mut heights: Vec<usize> = blobs.iter().map(|blob| blob.height).collect();
    heights.sort_unstable();
    let usual = heights.get(heights.len() / 2).copied().unwrap_or(0);
    let edge = blobs
        .last()
        .is_some_and(|last| last.width <= 2 && last.height * 4 > usual * 5);
    if edge && blobs.len() == letters.len() && letters.last() == Some(&'1') {
        letters.pop();
    }
    let blobs = &blobs[..blobs.len() - usize::from(edge)];
    if blobs.len() != letters.len() {
        return text.to_owned();
    }
    letters
        .into_iter()
        .zip(blobs)
        .map(|(c, blob)| {
            if c == '1' && blob.leans_like_a_slash() {
                '/'
            } else {
                c
            }
        })
        .collect()
}

fn most_common(picture: &Gray<'_>, x0: usize, x1: usize, y0: usize, y1: usize) -> i32 {
    let mut counts = [0u32; 256];
    for y in y0..y1 {
        for x in x0..x1 {
            counts[picture.at(x, y) as usize] += 1;
        }
    }
    (0..256).max_by_key(|&v| counts[v]).unwrap_or(0) as i32
}

/// Letter shapes learned from one window's words.
#[derive(Clone, Debug, Default)]
pub struct Atlas {
    known: Vec<(char, Glyph)>,
}

/// The share of a glyph's pixels that must agree with a learned letter. Two
/// renderings of one letter agree on nearly all of them; `n` and `h`, or `c`
/// and `e`, differ in a whole stroke.
const MATCH: f64 = 0.9;

impl Atlas {
    /// Learns the letters of `text`, read in the box `columns` x `rows`, when
    /// the box splits into exactly one glyph per character (letters that
    /// touch, like an italic `rn`, teach nothing).
    pub fn learn(&mut self, picture: &Gray<'_>, columns: Span, rows: Span, text: &str) {
        let letters: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
        let glyphs = glyphs_in(picture, columns, rows);
        if glyphs.len() != letters.len() {
            return;
        }
        for (letter, (_, glyph)) in letters.into_iter().zip(glyphs) {
            if !self.known.iter().any(|(c, g)| *c == letter && *g == glyph) {
                self.known.push((letter, glyph));
            }
        }
    }

    pub fn len(&self) -> usize {
        self.known.len()
    }

    pub fn is_empty(&self) -> bool {
        self.known.is_empty()
    }

    /// The text drawn in the box, when every glyph in it matches a learned
    /// letter; `None` when any doesn't.
    pub fn read(&self, picture: &Gray<'_>, columns: Span, rows: Span) -> Option<String> {
        let glyphs = glyphs_in(picture, columns, rows);
        if glyphs.is_empty() {
            return None;
        }
        let mut text = String::new();
        let mut last_end = None;
        for (span, glyph) in &glyphs {
            // A gap wider than a letter is a space.
            if let Some(end) = last_end
                && span.start - end > glyph.height / 2
            {
                text.push(' ');
            }
            text.push(self.letter(glyph)?);
            last_end = Some(span.end);
        }
        Some(text)
    }

    fn letter(&self, glyph: &Glyph) -> Option<char> {
        self.known
            .iter()
            .filter(|(_, known)| known.width == glyph.width && known.height == glyph.height)
            .map(|(c, known)| {
                let same = known
                    .ink
                    .iter()
                    .zip(&glyph.ink)
                    .filter(|(a, b)| a == b)
                    .count();
                (*c, same as f64 / glyph.ink.len().max(1) as f64)
            })
            .filter(|&(_, score)| score >= MATCH)
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(c, _)| c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Letters drawn as 5x7 bitmaps on a light background.
    const N: [&str; 7] = [
        "     ", "     ", "#### ", "#   #", "#   #", "#   #", "#   #",
    ];
    const C: [&str; 7] = [
        "     ", "     ", " ### ", "#    ", "#    ", "#    ", " ### ",
    ];
    const E: [&str; 7] = [
        "     ", "     ", " ### ", "#   #", "#####", "#    ", " ### ",
    ];

    fn canvas(w: usize, h: usize) -> Vec<u8> {
        vec![230u8; w * h]
    }

    fn draw(pixels: &mut [u8], w: usize, x: usize, y: usize, letter: &[&str; 7]) {
        for (dy, row) in letter.iter().enumerate() {
            for (dx, cell) in row.chars().enumerate() {
                if cell == '#' {
                    pixels[(y + dy) * w + x + dx] = 30;
                }
            }
        }
    }

    fn span(start: usize, end: usize) -> Span {
        Span { start, end }
    }

    #[test]
    fn a_lone_letter_is_read_from_the_words_around_it() {
        let (w, h) = (80, 30);
        let mut pixels = canvas(w, h);
        // The word "nce" at y 2..9, and alone: "c" at y 18..25.
        draw(&mut pixels, w, 2, 2, &N);
        draw(&mut pixels, w, 9, 2, &C);
        draw(&mut pixels, w, 16, 2, &E);
        draw(&mut pixels, w, 40, 18, &C);
        let picture = Gray::new(w, h, &pixels).unwrap();
        let mut atlas = Atlas::default();
        atlas.learn(&picture, span(0, 24), span(0, 12), "nce");
        assert_eq!(atlas.len(), 3);
        assert_eq!(
            atlas.read(&picture, span(30, 60), span(14, 28)).as_deref(),
            Some("c")
        );
    }

    const ONE: [&str; 7] = [
        "  #  ", " ##  ", "# #  ", "  #  ", "  #  ", "  #  ", "#####",
    ];
    const SLASH: [&str; 7] = [
        "    #", "    #", "   # ", "  #  ", " #   ", "#    ", "#    ",
    ];
    const ZERO: [&str; 7] = [
        " ### ", "#   #", "#   #", "#   #", "#   #", "#   #", " ### ",
    ];

    #[test]
    fn a_one_drawn_as_a_slash_is_read_as_a_slash() {
        let (w, h) = (80, 12);
        let mut pixels = canvas(w, h);
        // "10/01" drawn, and read by the recognizer as "10101".
        for (i, letter) in [&ONE, &ZERO, &SLASH, &ZERO, &ONE].into_iter().enumerate() {
            draw(&mut pixels, w, 2 + i * 7, 2, letter);
        }
        let picture = Gray::new(w, h, &pixels).unwrap();
        assert_eq!(
            slashes_put_right(&picture, span(0, 40), span(0, 12), "10101"),
            "10/01"
        );
        // Two strokes that share columns of pixels without touching are
        // still two pieces: the second slash starts three columns after the
        // first, under its top.
        let mut pixels = canvas(w, h);
        draw(&mut pixels, w, 2, 3, &ONE);
        draw(&mut pixels, w, 9, 3, &SLASH);
        draw(&mut pixels, w, 12, 3, &SLASH);
        let tucked = Gray::new(w, h, &pixels).unwrap();
        assert_eq!(
            slashes_put_right(&tucked, span(0, 40), span(0, 12), "111"),
            "1//"
        );
        // A count of pieces that doesn't match the text leaves it alone.
        assert_eq!(
            slashes_put_right(&picture, span(0, 40), span(0, 12), "1010"),
            "1010"
        );
    }

    #[test]
    fn an_unknown_shape_reads_as_nothing() {
        let (w, h) = (80, 30);
        let mut pixels = canvas(w, h);
        draw(&mut pixels, w, 2, 2, &N);
        draw(&mut pixels, w, 40, 18, &E);
        let picture = Gray::new(w, h, &pixels).unwrap();
        let mut atlas = Atlas::default();
        atlas.learn(&picture, span(0, 10), span(0, 12), "n");
        assert_eq!(atlas.read(&picture, span(30, 60), span(14, 28)), None);
    }

    #[test]
    fn a_word_that_doesnt_split_into_its_letters_teaches_nothing() {
        let (w, h) = (80, 30);
        let mut pixels = canvas(w, h);
        draw(&mut pixels, w, 2, 2, &N);
        draw(&mut pixels, w, 9, 2, &C);
        let picture = Gray::new(w, h, &pixels).unwrap();
        let mut atlas = Atlas::default();
        atlas.learn(&picture, span(0, 24), span(0, 12), "nce");
        assert!(atlas.is_empty());
    }
}
