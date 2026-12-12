//! Reading a window from its pixels, the same on every platform.
//!
//! A platform captures the window's picture and recognizes text in it (a
//! `Recognizer`); everything else happens here: each window's last read is
//! kept, and a new read redoes only the band of rows that changed; tables are
//! found and their cells filled, a single character by its shape (see
//! `glyphs`); and the result becomes the outline's elements.

use std::hash::{DefaultHasher, Hash, Hasher};

mod layout;

pub use layout::{Element, elements};

use crate::glyphs::Atlas;
use crate::model::Rect;
use crate::pixels::{self, Gray, Span};
use crate::platform::Result;
use layout::tables;

/// A word recognized in the picture, its box in the picture's pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub frame: Rect,
}

/// A line of recognized text, its box in the picture's pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct TextLine {
    pub frame: Rect,
    pub words: Vec<Word>,
}

/// Text recognition on one captured picture: what each platform supplies.
pub trait Recognizer {
    /// The lines of text in the picture, or only in its rows `band` (top and
    /// bottom pixel row, bottom exclusive). Boxes are in the whole picture's
    /// pixels either way.
    fn recognize(&self, band: Option<(usize, usize)>) -> Result<Vec<TextLine>>;
}

/// One label seen in the window.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub text: String,
    /// Window-relative points.
    pub frame: Rect,
}

impl Seen {
    /// The same for the same label in the same place, so a label keeps its
    /// ref from one read to the next.
    pub fn id(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.text.hash(&mut hasher);
        ((self.frame.x / 8.0).round() as i64).hash(&mut hasher);
        ((self.frame.y / 8.0).round() as i64).hash(&mut hasher);
        hasher.finish()
    }
}

/// A table drawn in the window: its rows top to bottom, the first being its
/// header when it has one, each with its cells left to right.
#[derive(Clone, Debug, PartialEq)]
pub struct SeenTable {
    pub frame: Rect,
    pub rows: Vec<Vec<Seen>>,
}

/// What the window's pixels show: its labels, in reading order (rows top to
/// bottom, then left to right), and its tables, whose cells hold the labels
/// inside them.
#[derive(Clone, Debug, PartialEq)]
pub struct Read {
    pub labels: Vec<Seen>,
    pub tables: Vec<SeenTable>,
}

/// Labels this short are mostly icons misread as letters; inside a table
/// cell, they're kept.
const MIN_CHARS: usize = 2;

/// Windows whose last read is kept.
const CACHED_WINDOWS: usize = 16;

/// Past this share of the window, a change is read whole: one band costs
/// about as much as the window then.
const BAND_LIMIT: f64 = 0.6;

/// What the last read of a window found, before its tables took their labels,
/// and a hash of each of its tiles.
#[derive(Clone, Debug)]
struct Cached {
    width: usize,
    height: usize,
    tiles: Vec<u64>,
    labels: Vec<Seen>,
    singles: Vec<Seen>,
    atlas: Atlas,
}

/// Reads windows from their pictures, keeping each one's last read.
#[derive(Debug, Default)]
pub struct Reader {
    cache: Vec<(u64, Cached)>,
}

impl Reader {
    /// Reads `window`'s picture, `scale` pixels to a point (1, or 2 for a
    /// picture taken at twice the window's size, which small text needs).
    pub fn read(
        &mut self,
        window: u64,
        picture: &Gray<'_>,
        scale: usize,
        recognizer: &dyn Recognizer,
    ) -> Result<Read> {
        let scale = scale.max(1);
        let (width, height) = (picture.width(), picture.height());
        let tiles = pixels::tiles(picture);
        let cached = self
            .cache
            .iter()
            .position(|(id, _)| *id == window)
            .map(|at| self.cache.remove(at).1)
            .filter(|c| c.width == width && c.height == height);
        let to_points = |r: Rect| Rect {
            x: r.x / scale as f64,
            y: r.y / scale as f64,
            w: r.w / scale as f64,
            h: r.h / scale as f64,
        };
        let (labels, singles, atlas) = match cached {
            // The same picture: the same text.
            Some(c) if c.tiles == tiles => (c.labels, c.singles, c.atlas),
            Some(c) => {
                let band = changed_band(&c.tiles, &tiles, width, height).and_then(|band| {
                    whole_lines(band, &c.labels, &c.singles, height, scale as f64)
                });
                match band {
                    Some((top, bottom)) => {
                        let (band_top, band_bottom) =
                            (top as f64 / scale as f64, bottom as f64 / scale as f64);
                        let outside = |seen: &Seen| {
                            seen.frame.y + seen.frame.h <= band_top || seen.frame.y >= band_bottom
                        };
                        let mut labels: Vec<Seen> = c.labels.into_iter().filter(outside).collect();
                        let mut singles: Vec<Seen> =
                            c.singles.into_iter().filter(outside).collect();
                        let mut atlas = c.atlas;
                        let lines = recognizer.recognize(Some((top, bottom)))?;
                        take(
                            &lines,
                            picture,
                            &to_points,
                            &mut labels,
                            &mut singles,
                            &mut atlas,
                        );
                        (labels, singles, atlas)
                    }
                    None => whole(picture, recognizer, &to_points)?,
                }
            }
            None => whole(picture, recognizer, &to_points)?,
        };
        self.cache.push((
            window,
            Cached {
                width,
                height,
                tiles,
                labels: labels.clone(),
                singles: singles.clone(),
                atlas: atlas.clone(),
            },
        ));
        let excess = self.cache.len().saturating_sub(CACHED_WINDOWS);
        self.cache.drain(..excess);
        let mut labels = labels;
        let tables = tables(picture, scale, &atlas, &mut labels, &singles);
        Ok(Read {
            labels: in_reading_order(labels),
            tables,
        })
    }
}

fn whole(
    picture: &Gray<'_>,
    recognizer: &dyn Recognizer,
    to_points: &dyn Fn(Rect) -> Rect,
) -> Result<(Vec<Seen>, Vec<Seen>, Atlas)> {
    let (mut labels, mut singles, mut atlas) = (Vec::new(), Vec::new(), Atlas::default());
    let lines = recognizer.recognize(None)?;
    take(
        &lines,
        picture,
        to_points,
        &mut labels,
        &mut singles,
        &mut atlas,
    );
    Ok((labels, singles, atlas))
}

/// Sorts recognized lines into `labels` (two characters or more) and
/// `singles` (kept for table cells), learning each word's letter shapes.
fn take(
    lines: &[TextLine],
    picture: &Gray<'_>,
    to_points: &dyn Fn(Rect) -> Rect,
    labels: &mut Vec<Seen>,
    singles: &mut Vec<Seen>,
    atlas: &mut Atlas,
) {
    for line in lines {
        for word in &line.words {
            let f = word.frame;
            // A little wider than the word's box, which can clip its first and last letter.
            let columns = Span {
                start: (f.x - 3.0).max(0.0) as usize,
                end: (f.x + f.w + 3.0).max(0.0) as usize,
            };
            let rows = Span {
                start: (f.y - 2.0).max(0.0) as usize,
                end: (f.y + f.h + 2.0).max(0.0) as usize,
            };
            atlas.learn(picture, columns, rows, &word.text);
        }
        let words: Vec<(String, Rect)> = line
            .words
            .iter()
            .map(|w| {
                let f = w.frame;
                let columns = Span {
                    start: (f.x - 3.0).max(0.0) as usize,
                    end: (f.x + f.w + 3.0).max(0.0) as usize,
                };
                let rows = Span {
                    start: (f.y - 2.0).max(0.0) as usize,
                    end: (f.y + f.h + 2.0).max(0.0) as usize,
                };
                (
                    crate::glyphs::slashes_put_right(picture, columns, rows, &w.text),
                    to_points(w.frame),
                )
            })
            .collect();
        for (text, frame) in split_at_gaps(words, to_points(line.frame)) {
            match text.chars().filter(|c| c.is_alphanumeric()).count() {
                n if n >= MIN_CHARS => labels.push(Seen { text, frame }),
                1 => singles.push(Seen { text, frame }),
                _ => {}
            }
        }
    }
}

/// The rows of pixels holding every changed tile, a tile more each side for
/// text that reaches past them; `None` when that's most of the window.
fn changed_band(
    before: &[u64],
    now: &[u64],
    width: usize,
    height: usize,
) -> Option<(usize, usize)> {
    let across = width.div_ceil(pixels::TILE);
    let rows: Vec<usize> = (0..now.len())
        .filter(|&i| before.get(i) != Some(&now[i]))
        .map(|i| i / across)
        .collect();
    let (first, last) = (*rows.iter().min()?, *rows.iter().max()?);
    let top = first.saturating_sub(1) * pixels::TILE;
    let bottom = ((last + 2) * pixels::TILE).min(height);
    ((bottom - top) as f64 <= height as f64 * BAND_LIMIT).then_some((top, bottom))
}

/// The band widened until no known label crosses its edges: a tile line can
/// cut through a line of text in an unchanged row next to the change, and
/// that line, dropped from the cache, would be read again cut in half.
/// `None` when it grows past `BAND_LIMIT`.
fn whole_lines(
    (mut top, mut bottom): (usize, usize),
    labels: &[Seen],
    singles: &[Seen],
    height: usize,
    scale: f64,
) -> Option<(usize, usize)> {
    loop {
        let (mut grew_top, mut grew_bottom) = (top, bottom);
        for seen in labels.iter().chain(singles) {
            // In pixels, a pixel more each side.
            let first = (seen.frame.y * scale).floor().max(0.0) as usize;
            let last = ((seen.frame.y + seen.frame.h) * scale).ceil() as usize + 1;
            if first < top && last > top {
                grew_top = grew_top.min(first.saturating_sub(1));
            }
            if first < bottom && last > bottom {
                grew_bottom = grew_bottom.max(last.min(height));
            }
        }
        if (grew_top, grew_bottom) == (top, bottom) {
            break;
        }
        (top, bottom) = (grew_top, grew_bottom);
    }
    ((bottom - top) as f64 <= height as f64 * BAND_LIMIT).then_some((top, bottom))
}

/// Words grouped into labels: a gap wider than most of a line's height
/// between two words is a gap between two labels (a word space is about a
/// third of it).
fn split_at_gaps(words: Vec<(String, Rect)>, line: Rect) -> Vec<(String, Rect)> {
    let mut labels: Vec<(String, Rect)> = Vec::new();
    for (word, frame) in words {
        match labels.last_mut() {
            Some((text, at)) if frame.x - (at.x + at.w) < line.h * 0.8 => {
                text.push(' ');
                text.push_str(&word);
                let right = (at.x + at.w).max(frame.x + frame.w);
                at.y = at.y.min(frame.y);
                at.h = at.h.max(frame.h);
                at.w = right - at.x;
            }
            _ => labels.push((word, frame)),
        }
    }
    labels
}

/// Rows are labels whose vertical centers are within half a line of each
/// other.
fn in_reading_order(mut seen: Vec<Seen>) -> Vec<Seen> {
    seen.sort_by(|a, b| a.frame.y.total_cmp(&b.frame.y));
    let mut rows: Vec<Vec<Seen>> = Vec::new();
    for label in seen {
        let center = label.frame.y + label.frame.h / 2.0;
        match rows.last_mut() {
            Some(row)
                if (row[0].frame.y + row[0].frame.h / 2.0 - center).abs()
                    < row[0].frame.h.max(label.frame.h) / 2.0 =>
            {
                row.push(label)
            }
            _ => rows.push(vec![label]),
        }
    }
    rows.into_iter()
        .flat_map(|mut row| {
            row.sort_by(|a, b| a.frame.x.total_cmp(&b.frame.x));
            row
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// Says what it was given and records each band it was asked for.
    struct Fake {
        lines: Vec<TextLine>,
        asked: RefCell<Vec<Option<(usize, usize)>>>,
    }

    impl Recognizer for Fake {
        fn recognize(&self, band: Option<(usize, usize)>) -> Result<Vec<TextLine>> {
            self.asked.borrow_mut().push(band);
            Ok(self
                .lines
                .iter()
                .filter(|l| band.is_none_or(|(t, b)| l.frame.y >= t as f64 && l.frame.y < b as f64))
                .cloned()
                .collect())
        }
    }

    fn line(text: &str, x: f64, y: f64) -> TextLine {
        let frame = Rect {
            x,
            y,
            w: 8.0 * text.len() as f64,
            h: 12.0,
        };
        TextLine {
            frame,
            words: vec![Word {
                text: text.into(),
                frame,
            }],
        }
    }

    #[test]
    fn an_unchanged_picture_isnt_read_again() {
        let (w, h) = (200, 400);
        let pixels = vec![240u8; w * h];
        let picture = Gray::new(w, h, &pixels).unwrap();
        let fake = Fake {
            lines: vec![line("Save", 10.0, 20.0)],
            asked: RefCell::default(),
        };
        let mut reader = Reader::default();
        let first = reader.read(7, &picture, 1, &fake).unwrap();
        let second = reader.read(7, &picture, 1, &fake).unwrap();
        assert_eq!(first, second);
        assert_eq!(fake.asked.borrow().as_slice(), [None]);
        assert_eq!(first.labels[0].text, "Save");
    }

    #[test]
    fn a_change_is_read_in_its_band_and_the_rest_is_kept() {
        let (w, h) = (200, 400);
        let mut pixels = vec![240u8; w * h];
        let fake = Fake {
            lines: vec![line("Save", 10.0, 20.0), line("Total", 10.0, 300.0)],
            asked: RefCell::default(),
        };
        let mut reader = Reader::default();
        reader
            .read(7, &Gray::new(w, h, &pixels).unwrap(), 1, &fake)
            .unwrap();
        // Something changes near the bottom only.
        for x in 10..60 {
            pixels[305 * w + x] = 0;
        }
        let read = reader
            .read(7, &Gray::new(w, h, &pixels).unwrap(), 1, &fake)
            .unwrap();
        let asked = fake.asked.borrow();
        assert_eq!(asked.len(), 2);
        let (top, bottom) = asked[1].expect("a band");
        assert!(top <= 300 && bottom > 305 && top > 20, "{top}..{bottom}");
        let texts: Vec<&str> = read.labels.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["Save", "Total"]);
    }

    #[test]
    fn a_band_grows_to_take_whole_lines_of_text() {
        // A label from y 30 to 44 points is 60 to 88 pixels at twice the
        // window's size: the band 64..128 cuts it, so it grows to start above it.
        let label = Seen {
            text: "Orchard".into(),
            frame: Rect {
                x: 0.0,
                y: 30.0,
                w: 50.0,
                h: 14.0,
            },
        };
        assert_eq!(
            whole_lines((64, 128), std::slice::from_ref(&label), &[], 1000, 2.0),
            Some((59, 128))
        );
        assert_eq!(
            whole_lines((96, 128), &[label], &[], 1000, 2.0),
            Some((96, 128))
        );
    }

    #[test]
    fn labels_read_in_rows_left_to_right() {
        let at = |text: &str, x: f64, y: f64| Seen {
            text: text.into(),
            frame: Rect {
                x,
                y,
                w: 40.0,
                h: 14.0,
            },
        };
        let order = in_reading_order(vec![
            at("Export", 280.0, 14.0),
            at("Clip", 20.0, 60.0),
            at("Import", 160.0, 16.0),
        ]);
        let texts: Vec<&str> = order.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, ["Import", "Export", "Clip"]);
    }
}
