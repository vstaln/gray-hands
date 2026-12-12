//! What a session did, written as a test file (see `hush_core::test_file`)
//! so an agent's run can be replayed with `hush test`. Each step that ran is
//! kept with its refs turned into locators, read from the window as it was
//! just before the step.

use hush_core::outline::Line;
use hush_core::{Locator, Ref, Step};

/// The most steps kept; a session that runs longer keeps its first ones.
const MOST: usize = 2000;

#[derive(Debug, Default)]
pub(crate) struct Journal {
    lines: Vec<String>,
    steps: usize,
    /// The app and window the last kept step ran on.
    at: Option<(String, Option<String>)>,
    full: bool,
}

impl Journal {
    /// Keeps a step that ran on `app`'s `window` (`None`: its main window).
    /// `before` is the window's outline just before the step; `after`, the
    /// latest read, names elements the step itself brought in. `named` are
    /// refs that stand for locators the agent wrote, written back as those.
    pub(crate) fn note(
        &mut self,
        app: &str,
        window: Option<&str>,
        step: &Step,
        lines: (&[Line], &[Line]),
        named: &[(Ref, String)],
    ) {
        let (before, after) = lines;
        if !self.room() {
            return;
        }
        self.at(app, window);
        let mut unnamed: Vec<Ref> = Vec::new();
        let line = step.write(&mut |r| {
            if let Some((_, locator)) = named.iter().find(|(stand_in, _)| *stand_in == r) {
                return locator.clone();
            }
            Locator::of(before, r)
                .or_else(|| Locator::of(after, r))
                .map_or_else(
                    || {
                        unnamed.push(r);
                        r.to_string()
                    },
                    |locator| locator.to_string(),
                )
        });
        if !unnamed.is_empty() {
            let refs: Vec<String> = unnamed.iter().map(Ref::to_string).collect();
            self.lines.push(format!(
                "# {} wasn't in the outline when this ran; name it as the outline shows it",
                refs.join(", ")
            ));
        }
        self.lines.push(line);
        self.steps += 1;
    }

    /// Keeps a step as the agent wrote it, with each ref outside quotes
    /// turned into its locator: for a step whose `{name}` sits where only a
    /// filled value parses (`scroll t2 down {n}`, `key {combo}`), so the
    /// test keeps `{name}` and a replay uses the value it keeps then.
    pub(crate) fn note_text(
        &mut self,
        app: &str,
        window: Option<&str>,
        text: &str,
        lines: (&[Line], &[Line]),
    ) {
        let (before, after) = lines;
        if !self.room() {
            return;
        }
        self.at(app, window);
        let line = outside_quotes(text, &mut |word| {
            Ref::parse(word)
                .and_then(|r| Locator::of(before, r).or_else(|| Locator::of(after, r)))
                .map(|locator| locator.to_string())
        });
        self.lines.push(line);
        self.steps += 1;
    }

    fn room(&mut self) -> bool {
        if self.steps >= MOST {
            self.full = true;
        }
        !self.full
    }

    /// Writes the `app` and `window` lines when the step runs somewhere
    /// else than the last one.
    fn at(&mut self, app: &str, window: Option<&str>) {
        let here = (app.to_owned(), window.map(str::to_owned));
        if self.at.as_ref().map(|(app, _)| app) != Some(&here.0) {
            self.lines.push(format!("app {app}"));
            if let Some(title) = window {
                self.lines.push(format!("window {}", quoted(title)));
            }
        } else if self.at.as_ref() != Some(&here) {
            self.lines.push(match window {
                Some(title) => format!("window {}", quoted(title)),
                None => "window".into(),
            });
        }
        self.at = Some(here);
    }

    /// The test file of everything kept since the last take, or `None`.
    pub(crate) fn take(&mut self) -> Option<String> {
        if self.steps == 0 {
            return None;
        }
        let mut out = String::from(
            "# Saved by hush save. Run it with hush test; add expect lines to check results.\n",
        );
        if self.full {
            out.push_str(&format!("# Only the first {MOST} steps were kept.\n"));
        }
        for line in self.lines.drain(..) {
            out.push_str(&line);
            out.push('\n');
        }
        *self = Journal::default();
        Some(out)
    }
}

/// `text` with each word outside double quotes replaced by what `swap`
/// returns for it, when it returns something.
fn outside_quotes(text: &str, swap: &mut dyn FnMut(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let mut quoted = false;
    let mut escaped = false;
    let mut flush = |word: &mut String, out: &mut String| {
        if !word.is_empty() {
            out.push_str(&swap(word).unwrap_or_else(|| word.clone()));
            word.clear();
        }
    };
    for c in text.chars() {
        if quoted {
            out.push(c);
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => quoted = false,
                _ => {}
            }
        } else if c.is_ascii_alphanumeric() {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            quoted = c == '"';
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use super::outside_quotes;

    #[test]
    fn only_words_outside_quotes_are_swapped() {
        let mut swap = |word: &str| (word == "t2").then(|| "list \"Files\"".to_owned());
        assert_eq!(
            outside_quotes("scroll t2 down {n}", &mut swap),
            "scroll list \"Files\" down {n}"
        );
        assert_eq!(
            outside_quotes("type t2 \"t2 \\\" t2\"", &mut swap),
            "type list \"Files\" \"t2 \\\" t2\""
        );
    }
}
