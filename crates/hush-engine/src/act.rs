//! Running a batch of steps: route each one, wait for the app to settle,
//! stop at the first failure, and answer with what changed.

use std::collections::HashSet;
use std::collections::hash_map::Entry;
use std::fmt::Write;
use std::thread;
use std::time::{Duration, Instant};

use hush_core::{
    Access, AppInfo, Condition, Diff, Element, Error, Key, KeyCombo, NamedKey, Op, Platform,
    Reason, Ref, Result, Role, Step, WindowInfo, timeline,
};

use crate::mirror::Mirror;
use crate::route::route;
use crate::{Engine, OUTLINE_BUDGET, key, wait};

/// The longest `pick` waits for the popup's menu to close after a choice.
const MENU_CLOSE: Duration = Duration::from_millis(1500);

/// How long the batch waits for a menu to close after a click on one of its
/// items: the closing animation takes about 200 ms on macOS.
const CLICKED_MENU_CLOSE: Duration = Duration::from_millis(500);

/// How long a popup's menu may take to come up after it's pressed.
const MENU_OPEN: Duration = Duration::from_millis(1000);

fn escape() -> KeyCombo {
    KeyCombo {
        modifiers: Default::default(),
        key: Key::Named(NamedKey::Escape),
    }
}

/// How often a `wait` condition is checked when the app sends no events.
const CONDITION_POLL: Duration = Duration::from_millis(50);

/// How often `wait change` reads a window whose app reports no events.
/// Slower than `CONDITION_POLL`: these waits run for minutes, and each read
/// walks the whole window (14 to 84 ms measured).
const CHANGE_POLL: Duration = Duration::from_millis(500);

/// Which of an agent's last acts in a window changed nothing it shows.
#[derive(Default)]
pub(crate) struct Stuck {
    /// One bit per act, the newest lowest; set when it changed nothing.
    acts: u8,
    /// The menus were shown for this window already.
    told: bool,
}

impl Stuck {
    /// The acts looked back over. A click that flips a value and the key
    /// after it that does nothing come in turns, so the acts that changed
    /// nothing needn't be in a row.
    const RECENT: u8 = 0b1_1111;
    /// How many of them changed nothing before the report shows the menus.
    const TIMES: u32 = 2;
}

/// How a report refers to a window: by its title, or as untitled.
pub(crate) fn called(title: &str) -> String {
    if title.is_empty() {
        "a window with no title".to_owned()
    } else {
        format!("window \"{title}\"")
    }
}

/// What to pass as `window` to work in a window with this title.
pub(crate) fn naming(title: &str) -> String {
    if title.is_empty() {
        "pass window \"\", an empty name".to_owned()
    } else {
        "name it with window".to_owned()
    }
}

impl<P: Platform> Engine<P> {
    /// Runs `steps` (one command each, see `hush_core::step::SYNTAX`) on the
    /// window and returns a report: steps done, time, and the change.
    pub fn act(&mut self, app: &str, window: Option<&str>, steps: &[String]) -> Result<String> {
        self.batch(app, window, steps).map(|batch| batch.report)
    }

    /// `act`, also saying which step stopped the batch and why.
    pub(crate) fn batch(
        &mut self,
        app: &str,
        window: Option<&str>,
        steps: &[String],
    ) -> Result<Batch> {
        // Windows claimed while it runs are held until it ends, then a while.
        let batch = self.run_batch(app, window, steps);
        self.idle();
        batch
    }

    fn run_batch(&mut self, app: &str, window: Option<&str>, steps: &[String]) -> Result<Batch> {
        // A `confirm` mark says the user agreed to this step; the rest of
        // the batch sees the step without it.
        let (texts, agreed): (Vec<String>, Vec<bool>) = steps
            .iter()
            .map(|text| {
                let (text, agreed) = crate::confirm::strip(text);
                (text.to_owned(), agreed)
            })
            .unzip();
        let steps = texts.as_slice();
        // Every step's syntax is checked before any runs. A step that names
        // elements by locator is parsed again just before it runs, against
        // the window as the earlier steps left it.
        // A `{name}` is checked with its value: one kept before, or for a
        // name a `keep` in this batch sets, a stand-in that parses where a
        // number, key or text goes. Such a step is parsed again when it runs.
        let keeping: Vec<&str> = steps
            .iter()
            .filter_map(|text| {
                let rest = text.trim_start().strip_prefix("keep ")?;
                rest.split_whitespace().next()
            })
            .collect();
        let checked = steps
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let probe = hush_core::step::fill(text, &|name| {
                    self.kept
                        .get(name)
                        .cloned()
                        .or_else(|| keeping.contains(&name).then(|| "1".to_owned()))
                });
                Step::check(&probe)
                    .map(|(step, located)| (step, located || probe != *text))
                    .map_err(|e| Error::Failed(format!("step {} (`{text}`): {e}", i + 1)))
            })
            .collect::<Result<Vec<(Step, bool)>>>()?;
        let parsed: Vec<Step> = checked.iter().map(|(step, _)| step.clone()).collect();
        if parsed.is_empty() {
            return Err(Error::Failed("act needs at least one step".into()));
        }

        if window.is_none() && parsed.iter().all(|s| matches!(s, Step::Menu { .. })) {
            let found = self.find_app(app)?;
            self.limits.check(&found, Access::Act)?;
            for ((step, agreed), text) in parsed.iter().zip(&agreed).zip(steps) {
                if let (Step::Menu { path }, false) = (step, agreed)
                    && let Some(item) = path.last()
                    && let Some(word) = self.limits.confirm_word(&found, item)
                {
                    return Err(crate::confirm::refusal(&found, item, word, text));
                }
            }
            if self.platform.windows(&found)?.is_empty() {
                return self
                    .menus_without_window(&found, &parsed, steps)
                    .map(|report| Batch { report });
            }
            // Another agent holds the window: New Window still goes through
            // the app's menu bar, so this agent can get a window of its own,
            // as the refusal tells it to. Only New Window: New Tab, Folder
            // or Note would land in the held window.
            let opens = |step: &Step| {
                matches!(step, Step::Menu { path }
                    if path.last().is_some_and(|item| item.trim_end_matches(['…', '.']).eq_ignore_ascii_case("new window")))
            };
            if parsed.iter().all(opens)
                && let Err(held) = self
                    .target(app, None)
                    .and_then(|(app, window)| self.claim(&app, &window))
            {
                let before = self.window_ids(&found);
                for step in &parsed {
                    let Step::Menu { path } = step else { continue };
                    self.platform.press_menu(&found, path)?;
                }
                let mut known = before;
                let deadline = Instant::now() + Duration::from_secs(3);
                let opened = loop {
                    if let Some(opened) = self.opened(&found, &mut known) {
                        break Some(opened);
                    }
                    if Instant::now() >= deadline {
                        break None;
                    }
                    // Waits for the app to put its new window up.
                    thread::sleep(Duration::from_millis(20));
                };
                let report = match opened {
                    Some(window) => {
                        self.claim(&found, &window)?;
                        format!(
                            "# {} steps · opened window \"{}\"; act on it with window \"{}\"\n",
                            parsed.len(),
                            window.title,
                            window.title
                        )
                    }
                    None => return Err(held),
                };
                return Ok(Batch { report });
            }
        }
        let window_title = window;
        let (app, mut window, front) = self.target_noting(app, window)?;
        // In a window the agent named, a batch doesn't follow a window a
        // step opens (see `follows`), so the report says one opened instead.
        let before = window_title.is_some().then(|| self.window_ids(&app));
        self.limits.check(&app, Access::Act)?;
        self.claim(&app, &window)?;
        let mut key = key(&app, &window);
        // Read again unless nothing can have changed: a step's settle
        // compares against the window as it was just before it (see
        // `wait::PEEK_AFTER`). The read cost 30 ms of every act on the
        // fixture. Diffs still compare against what the agent last saw.
        if !self.mirror_current(&app, &window) {
            let snapshot = self.read_noting(&app, &window)?;
            match self.mirrors.entry(key) {
                Entry::Vacant(entry) => {
                    let mirror = entry.insert(Mirror::new(snapshot, &self.options));
                    mirror.mark_seen();
                }
                Entry::Occupied(entry) => entry.into_mut().update(snapshot, &self.options),
            }
        }
        // Unless the caller named a window, a step that opens one (cmd+n,
        // File > New, a button that opens a dialog) takes the rest of the
        // batch with it, so `type` lands where the agent expects. `lane`
        // always does: in an app the user is using, it opens the agent a
        // window of its own instead of taking the user's.
        let follows = |step: &Step| window_title.is_none() || matches!(step, Step::Lane);
        let mut known = checked
            .iter()
            .any(|(step, _)| follows(step))
            .then(|| self.window_ids(&app));
        let mut moved = None;

        let started = Instant::now();
        let mut done = 0;
        let mut stopped = None;
        let mut dirty = false;
        let mut last_settle = None;
        let mut kept = Vec::new();
        let mut filled = vec![false; steps.len()];
        for (i, (step, located)) in checked.iter().enumerate() {
            // Values kept so far, this batch's included, go in for their
            // `{name}`; a step that has one is parsed again with it.
            let text = hush_core::step::fill(&steps[i], &|name| self.kept.get(name).cloned());
            filled[i] = text != steps[i];
            let step = match (located, filled[i]) {
                (true, _) | (_, true) => self.locate(&app, &window, &text, &mut dirty),
                (false, false) => Ok(step.clone()),
            };
            let before = self.mirror(&app, &window).current.lines.clone();
            let ran = step.and_then(|step| {
                // The check must see the window as the step will: read it
                // again for a ref the last read didn't have, and before any
                // click while the user has confirm words, since an app may
                // change without reporting events.
                let clicks = matches!(step, Step::Click { .. });
                let fresh = clicks && (dirty || self.limits.has_confirm());
                if fresh || needs_refresh(&step, self.mirror(&app, &window)) {
                    self.refresh(&app, &window, &mut dirty)?;
                }
                self.gate = Some((agreed[i], steps[i].clone()));
                crate::confirm::check(
                    &self.limits,
                    &app,
                    &step,
                    self.mirror(&app, &window),
                    agreed[i],
                    &steps[i],
                )?;
                // A menu item takes effect when its menu finishes closing
                // (about 200 ms on macOS): a click on Apply right after
                // choosing Medium applied the value from before.
                let chosen_item = match &step {
                    Step::Click {
                        target: hush_core::Target::Ref(r),
                        ..
                    } => {
                        // Only an item of a menu that pops up closes it; one
                        // in a menu that stays (or a list drawn as menu items)
                        // would hold the batch for nothing.
                        let snapshot = self.mirror(&app, &window).snapshot();
                        self.mirror(&app, &window)
                            .node(*r)
                            .filter(|n| n.role == hush_core::Role::MenuItem)
                            .and_then(|n| n.parent)
                            .is_some_and(|p| snapshot.nodes[p].role == hush_core::Role::Menu)
                            .then_some(*r)
                    }
                    _ => None,
                };
                let settled = self.run(&app, &window, &step, &mut dirty);
                if let (Some(item), Ok(_)) = (chosen_item, &settled) {
                    let _ = self.wait_for(
                        &app,
                        &window,
                        &Condition::Gone(Element::Ref(item)),
                        CLICKED_MENU_CLOSE,
                        &mut dirty,
                    );
                }
                self.gate = None;
                Ok((step, settled?))
            });
            match ran {
                Ok((step, settled)) => {
                    done += 1;
                    if let Step::Keep { name, .. } = &step {
                        let chars = self.kept.get(name).map_or(0, |v| v.chars().count());
                        kept.push(format!("{name} ({chars} chars)"));
                    }
                    last_settle = settled.or(last_settle);
                    let after = &self
                        .mirrors
                        .get(&key)
                        .expect("act creates the mirror first")
                        .current
                        .lines;
                    // A step that used a kept value is saved as written,
                    // with its `{name}`, so a replay uses the value it keeps
                    // then; its locators stay locators.
                    let written = filled[i].then(|| as_written(&steps[i])).flatten();
                    match (&written, filled[i]) {
                        (Some((written, named)), _) => {
                            self.journal.note(
                                &app.name,
                                window_title,
                                written,
                                (&before, after),
                                named,
                            );
                        }
                        // Only parses filled: kept as written, never the value.
                        (None, true) => {
                            self.journal.note_text(
                                &app.name,
                                window_title,
                                &steps[i],
                                (&before, after),
                            );
                        }
                        (None, false) => {
                            self.journal.note(
                                &app.name,
                                window_title,
                                &step,
                                (&before, after),
                                &[],
                            );
                        }
                    }
                    let opened = match (&mut known, &step) {
                        (Some(known), step)
                            if !matches!(step, Step::Wait { .. } | Step::Ask { .. }) =>
                        {
                            self.opened(&app, known).filter(|_| follows(step))
                        }
                        _ => None,
                    };
                    if let Some(opened) = opened {
                        let opened_key = crate::key(&app, &opened);
                        if let Entry::Vacant(entry) = self.mirrors.entry(opened_key) {
                            // Not marked seen: the report shows the new window whole.
                            match self.platform.read(&app, &opened) {
                                Ok(snapshot) => {
                                    entry.insert(Mirror::new(snapshot, &self.options));
                                }
                                Err(error) => {
                                    stopped = Some((i, error));
                                    break;
                                }
                            }
                        }
                        // A window a step opened is this session's too; one
                        // another session opened meanwhile isn't followed.
                        if let Err(error) = self.claim(&app, &opened) {
                            stopped = Some((i, error));
                            break;
                        }
                        moved = Some((i, opened.title.clone()));
                        window = opened;
                        key = opened_key;
                        dirty = false;
                    }
                    // Which windows this session put in the lane, for `ask`;
                    // after following, so an agent's own window counts.
                    match &step {
                        Step::Lane => {
                            self.laned.insert(key);
                        }
                        Step::Unlane => {
                            self.laned.remove(&key);
                        }
                        _ => {}
                    }
                }
                Err(error) => {
                    stopped = Some((i, error));
                    break;
                }
            }
        }

        let mut out = format!(
            "# {done}/{} steps · {:.2} s",
            parsed.len(),
            started.elapsed().as_secs_f64()
        );
        if let Some(settle) = last_settle {
            let _ = write!(out, " · {settle}");
        }
        out.push('\n');
        out.push_str(&front);
        if !kept.is_empty() {
            let _ = writeln!(out, "# kept {}", kept.join(", "));
        }
        if let Some((i, title)) = &moved {
            let _ = writeln!(
                out,
                "# step {} opened window \"{title}\"; the steps after it ran there",
                i + 1
            );
        }
        if let Some((i, error)) = &stopped {
            let _ = writeln!(
                out,
                "# stopped at step {} (`{}`): {error}",
                i + 1,
                steps[*i]
            );
        }
        // An agent that named GnuCash's register ran a menu command there,
        // which raised a "Save changes" dialog, and then spent six turns
        // looking for a window it had never been told about.
        if let Some(before) = &before
            && moved.is_none()
        {
            let now = self.platform.windows(&app).unwrap_or_default();
            // With the named window gone, what opened took its place: the
            // read below says so.
            let still_here = now.iter().any(|w| w.id == window.id);
            let opened: Vec<WindowInfo> = now
                .into_iter()
                .filter(|w| still_here && !before.contains(&w.id) && !w.minimized)
                .collect();
            // One new window is almost always a dialog that wants an answer:
            // the report shows it, whole, in place of the window named.
            // Told only that a window with no title had opened, an agent
            // spent ten turns trying names for it.
            let shown = match opened.as_slice() {
                [one] if self.claim(&app, one).is_ok() => self
                    .platform
                    .read(&app, one)
                    .ok()
                    .map(|snapshot| (one.clone(), snapshot)),
                _ => None,
            };
            if let Some((next, snapshot)) = shown {
                let next_key = crate::key(&app, &next);
                self.mirrors
                    .insert(next_key, Mirror::new(snapshot, &self.options));
                let _ = writeln!(
                    out,
                    "# {} opened {} during this; this is it (to work there, {})",
                    app.name,
                    called(&next.title),
                    naming(&next.title)
                );
                window = next;
                key = next_key;
            } else {
                for opened in &opened {
                    let _ = writeln!(
                        out,
                        "# {} opened {} during this (to work there, {})",
                        app.name,
                        called(&opened.title),
                        naming(&opened.title)
                    );
                }
            }
        }
        // A step may close the window (Save, OK, Close); the report of what
        // ran still matters more than the read that can't happen.
        let mut read = self.read_noting(&app, &window);
        if matches!(read, Err(Error::Stale(_)))
            && let Some(next) = self.successor(&app, &window)
        {
            // The window that came in its place: GnuCash's Reconcile dialog
            // closes on OK and its Reconcile window opens with the same
            // title; its "Save changes" dialog closes and the Reconcile
            // dialog opens. The agent gets the new one, whole.
            self.mirrors.remove(&key);
            let next_key = crate::key(&app, &next);
            self.mirrors.remove(&next_key);
            if let Ok(snapshot) = self.platform.read(&app, &next) {
                self.mirrors
                    .insert(next_key, Mirror::new(snapshot, &self.options));
                let _ = if next.title == window.title {
                    writeln!(
                        out,
                        "# window \"{}\" closed and a new one with the same title opened; this is the new one",
                        window.title
                    )
                } else {
                    writeln!(
                        out,
                        "# window \"{}\" closed and window \"{}\" opened; this is the new one",
                        window.title, next.title
                    )
                };
                window = next;
                key = next_key;
                read = self.read_noting(&app, &window);
            }
        }
        let snapshot = match read {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.mirrors.remove(&key);
                // Name what is left: an agent that closed LibreOffice's
                // Welcome dialog didn't know its workbook was still open,
                // and later opened it again through File > Open.
                let left: Vec<String> = self
                    .platform
                    .windows(&app)
                    .unwrap_or_default()
                    .iter()
                    .filter(|w| w.id != window.id && !w.minimized)
                    .map(|w| format!("\"{}\"", w.title))
                    .collect();
                let next = if left.is_empty() {
                    "observe the app again".to_owned()
                } else {
                    format!(
                        "{} still has window {}; observe it",
                        app.name,
                        left.join(", ")
                    )
                };
                let _ = writeln!(
                    out,
                    "# window \"{}\" is gone ({error}); {next}",
                    window.title
                );
                return Ok(Batch { report: out });
            }
        };
        self.worked_in.insert(app.pid.unwrap_or(0), window.id);
        let mirror = self.mirrors.get_mut(&key).expect("mirror created above");
        mirror.update(snapshot, &self.options);
        let diff = Diff::between(&mirror.seen, &mirror.current);
        let unchanged = diff.is_empty();
        if unchanged {
            out.push_str("# no visible change\n");
        } else if diff.replaces(&mirror.current) {
            out.push_str(&mirror.current.render_within(OUTLINE_BUDGET));
        } else {
            out.push_str(&diff.render());
        }
        out.push_str(&mirror.new_text_in_full(&self.options));
        mirror.mark_seen();
        // Acts that ran and changed nothing: an agent in that spot tries
        // variations of them. Bench agents spent ten or more of their 45
        // turns typing `y` into a GnuCash cell that takes no typing, with the
        // Reconcile command in the app's menus all along. Telling them to
        // look at the menus changed nothing (they didn't), so the report
        // shows what the menus offer, once for a window.
        let acted = stopped.is_none() && parsed.iter().any(|s| !matches!(s, Step::Wait { .. }));
        if acted {
            let recent = self.unchanged.entry(key).or_default();
            recent.acts = (recent.acts << 1 | u8::from(unchanged)) & Stuck::RECENT;
            if recent.acts.count_ones() >= Stuck::TIMES && !recent.told {
                recent.told = true;
                let offered = self
                    .platform
                    .menus(&app)
                    .map(|entries| hush_core::menus::offered(&entries))
                    .unwrap_or_default();
                if !offered.is_empty() {
                    let _ = writeln!(
                        out,
                        "# {} acts here changed nothing. What {}'s menus offer now (run one with menu A > B):",
                        Stuck::TIMES,
                        app.name
                    );
                    out.push_str(&offered);
                }
            }
        }
        Ok(Batch { report: out })
    }

    /// Runs one step. Returns how the app settled, when it was waited for.
    fn run(
        &mut self,
        app: &AppInfo,
        window: &WindowInfo,
        step: &Step,
        dirty: &mut bool,
    ) -> Result<Option<String>> {
        match step {
            Step::Wait { until, within } => {
                self.wait_for(app, window, until, *within, dirty)?;
                Ok(None)
            }
            Step::Ask { until, within } => self
                .hand_over(app, window, until.as_ref(), *within, dirty)
                .map(Some),
            Step::Keep { name, r } => {
                if *dirty || self.mirror(app, window).node(*r).is_none() {
                    self.refresh(app, window, dirty)?;
                }
                let node = self.mirror(app, window).node(*r).ok_or_else(|| {
                    Error::Stale(format!("{r} isn't in the window any more; observe again"))
                })?;
                let value = node.value.clone().unwrap_or_else(|| node.name.clone());
                self.kept.insert(name.clone(), value);
                Ok(None)
            }
            Step::Drag { from, to } => {
                for target in [from, to] {
                    if let hush_core::Target::Ref(r) = target
                        && (*dirty || self.mirror(app, window).node(*r).is_none())
                    {
                        self.refresh(app, window, dirty)?;
                    }
                }
                let mirror = self.mirror(app, window);
                let node = |r: Ref| {
                    mirror.node(r).ok_or_else(|| {
                        Error::Stale(format!("{r} isn't in the window any more; observe again"))
                    })
                };
                let start = crate::route::point(from, &node)?;
                let mut end = crate::route::point(to, &node)?;
                // Onto a ref, the dragged item takes its place: the upper
                // part of the target when moving up, the lower part when
                // moving down, so a list drops it before or after.
                if let hush_core::Target::Ref(r) = to
                    && let Some(frame) = node(*r)?.frame
                {
                    end.1 += if end.1 < start.1 {
                        -frame.h / 4.0
                    } else {
                        frame.h / 4.0
                    };
                }
                let events = timeline::drag(start, end);
                let pace = self.paces.entry(app.pid.unwrap_or(0)).or_default();
                let pending = wait::begin(&self.platform, app, pace);
                self.platform.play(app, window, &events)?;
                let outcome = pending.finish(
                    &self.platform,
                    app,
                    self.paces.entry(app.pid.unwrap_or(0)).or_default(),
                );
                *dirty = true;
                Ok(Some(format!(
                    "dragged, settled in {} ms",
                    outcome.after.as_millis()
                )))
            }
            Step::Pick { r, option } => {
                let opened = Step::Click {
                    target: hush_core::Target::Ref(*r),
                    button: hush_core::Button::Left,
                    count: 1,
                };
                // The options are the menu items the press brought up; items
                // that were already there belong to other menus.
                let before: HashSet<Ref> = self
                    .menu_items(app, window, &HashSet::new())
                    .map(|(r, _)| r)
                    .collect();
                self.run(app, window, &opened, dirty)?;
                // The menu comes up a moment after the press, while the app
                // starts tracking it: read once, it wasn't there yet, and
                // pick said the popup had no options.
                let deadline = Instant::now() + MENU_OPEN;
                loop {
                    self.refresh(app, window, dirty)?;
                    if self.menu_items(app, window, &before).next().is_some()
                        || Instant::now() >= deadline
                    {
                        break;
                    }
                    thread::sleep(CONDITION_POLL / 2);
                }
                let mut exclude = before;
                if self.menu_items(app, window, &exclude).next().is_none() {
                    exclude.clear();
                }
                let item = self.find_option(app, window, option, &exclude);
                // The check runs on the option the menu really has, which
                // may be longer than what the agent typed (`Del`, "Delete").
                let refused = item.and_then(|item| {
                    let (agreed, text) = self.gate.as_ref()?;
                    let name = self.mirror(app, window).node(item)?.name.clone();
                    let word = self.limits.confirm_word(app, &name)?;
                    (!agreed).then(|| crate::confirm::refusal(app, &name, word, text))
                });
                if let Some(refusal) = refused {
                    let _ = self.platform.perform(
                        app,
                        window,
                        Op::Key {
                            combo: escape(),
                            repeat: 1,
                        },
                    );
                    return Err(refusal);
                }
                match item {
                    Some(item) => {
                        let chosen = Step::Click {
                            target: hush_core::Target::Ref(item),
                            button: hush_core::Button::Left,
                            count: 1,
                        };
                        let settled = self.run(app, window, &chosen, dirty)?;
                        // The app takes the choice when its menu finishes
                        // closing (an animation of about 200 ms on macOS),
                        // after its first burst of events; answering before
                        // that reports a menu that is about to vanish and a
                        // value that hasn't changed yet. A menu that stays
                        // open is closed so it doesn't float over the user.
                        if self
                            .wait_for(
                                app,
                                window,
                                &Condition::Gone(Element::Ref(item)),
                                MENU_CLOSE,
                                dirty,
                            )
                            .is_err()
                        {
                            let _ = self.platform.perform(
                                app,
                                window,
                                Op::Key {
                                    combo: escape(),
                                    repeat: 1,
                                },
                            );
                        }
                        Ok(settled)
                    }
                    None => {
                        let choices = self.option_names(app, window, &exclude);
                        let _ = self.platform.perform(
                            app,
                            window,
                            Op::Key {
                                combo: escape(),
                                repeat: 1,
                            },
                        );
                        Err(Error::NotFound(format!(
                            "no option \"{option}\" in {r}; it has {}",
                            choices.join(", ")
                        )))
                    }
                }
            }
            _ => {
                if *dirty || needs_refresh(step, self.mirror(app, window)) {
                    self.refresh(app, window, dirty)?;
                }
                let mirror = self
                    .mirrors
                    .get(&key(app, window))
                    .expect("act creates the mirror first");
                let node = |r: Ref| {
                    mirror.node(r).ok_or_else(|| {
                        Error::Stale(format!("{r} isn't in the window any more; observe again"))
                    })
                };
                if let Some(r) = target_ref(step)
                    && let Some(why) = mirror.behind_sheet(r)
                {
                    return Err(Error::Unsupported(why));
                }
                let route = route(step, node, |handle| self.platform.read_by_sight(handle))?;
                let pace = self.paces.entry(app.pid.unwrap_or(0)).or_default();
                let pending = wait::begin(&self.platform, app, pace);
                match self.platform.perform(app, window, route.first) {
                    Err(Error::Unsupported(_)) if route.fallback.is_some() => {
                        self.platform
                            .perform(app, window, route.fallback.expect("checked"))?;
                    }
                    other => other?,
                }
                for op in route.then {
                    self.platform.perform(app, window, op)?;
                }
                // The window as it was just before the step, to tell whether
                // it changed before the app said so.
                let before = fingerprint(self.mirror(app, window).snapshot());
                let (platform, paces) = (&self.platform, &mut self.paces);
                let mut seen = false;
                let outcome = pending.finish_peeking(
                    platform,
                    app,
                    paces.entry(app.pid.unwrap_or(0)).or_default(),
                    before,
                    &mut || {
                        let now = platform.read(app, window).ok().map(|now| fingerprint(&now));
                        seen |= now.is_some_and(|now| now != before);
                        now
                    },
                );
                if outcome.events > 0 || seen {
                    *dirty = true;
                }
                let ms = outcome.after.as_millis();
                Ok(Some(match outcome.reason {
                    Reason::Quiet => format!("settled in {ms} ms"),
                    Reason::NoReaction => format!("no reaction within {ms} ms"),
                    Reason::Limit => format!("still busy after {ms} ms"),
                }))
            }
        }
    }

    fn wait_for(
        &mut self,
        app: &AppInfo,
        window: &WindowInfo,
        until: &Condition,
        within: Duration,
        dirty: &mut bool,
    ) -> Result<()> {
        let deadline = Instant::now() + within;
        if let Condition::Elapsed(time) = until {
            thread::sleep((*time).min(within));
            *dirty = true;
            return Ok(());
        }
        if let Condition::Changed(element) = until {
            return self.wait_for_change(app, window, element.as_ref(), deadline, within, dirty);
        }
        loop {
            if let Condition::Settled = until {
                let pace = self.paces.entry(app.pid.unwrap_or(0)).or_default();
                let pending = wait::begin(&self.platform, app, pace);
                pending.finish(
                    &self.platform,
                    app,
                    self.paces.entry(app.pid.unwrap_or(0)).or_default(),
                );
                *dirty = true;
                return Ok(());
            }
            let before = self.platform.activity(app);
            *dirty = true;
            self.refresh(app, window, dirty)?;
            if met(until, self.mirror(app, window)) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(Error::Failed(format!(
                    "still waiting after {:.1} s",
                    within.as_secs_f64()
                )));
            }
            // Check again as soon as the app reports a change.
            let next = Instant::now() + CONDITION_POLL;
            while Instant::now() < next.min(deadline)
                && self.platform.activity(app).events == before.events
            {
                thread::sleep(Duration::from_millis(2));
            }
        }
    }

    /// Waits until the window, or the part of it under `element`, reads
    /// differently from now. Between reads it sleeps until the app reports
    /// an accessibility event, so a long wait on a quiet app costs nothing
    /// but the event count checks.
    fn wait_for_change(
        &mut self,
        app: &AppInfo,
        window: &WindowInfo,
        element: Option<&Element>,
        deadline: Instant,
        within: Duration,
        dirty: &mut bool,
    ) -> Result<()> {
        // What the agent would read: the whole outline, or the element's
        // part of it (`None` once it's gone, which counts as a change).
        let look = |mirror: &Mirror<P::Handle>| -> Option<String> {
            let Some(element) = element else {
                return Some(mirror.current.render());
            };
            let r = match element {
                Element::Ref(r) => Some(*r),
                Element::Find(locator) => locator.find(&mirror.current.lines).ok(),
            }?;
            mirror.current.subtree(r).map(|view| view.render())
        };
        let mut before = self.platform.activity(app);
        self.refresh(app, window, dirty)?;
        let start = look(self.mirror(app, window));
        if element.is_some() && start.is_none() {
            return Err(Error::NotFound(
                "that element isn't in the window, so it can't change; wait for it instead".into(),
            ));
        }
        loop {
            // Wake on the next event, or after CHANGE_POLL for an app that
            // changes without saying so.
            let next = (Instant::now() + CHANGE_POLL).min(deadline);
            while Instant::now() < next && self.platform.activity(app).events == before.events {
                thread::sleep(Duration::from_millis(2));
            }
            // Counted before the read, so an event during it wakes the next
            // round instead of being missed.
            before = self.platform.activity(app);
            self.refresh(app, window, dirty)?;
            if look(self.mirror(app, window)) != start {
                *dirty = true;
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(Error::Failed(format!(
                    "nothing changed in {:.1} s",
                    within.as_secs_f64()
                )));
            }
        }
    }

    /// Parses `text` with its locators turned into refs of the window as it
    /// is now. A locator that finds nothing is tried once more on a fresh
    /// read, in case the app changed without saying so.
    fn locate(
        &mut self,
        app: &AppInfo,
        window: &WindowInfo,
        text: &str,
        dirty: &mut bool,
    ) -> Result<Step> {
        if *dirty {
            self.refresh(app, window, dirty)?;
        }
        let parse = |engine: &Self| {
            let lines = &engine.mirror(app, window).current.lines;
            Step::parse_with(text, &mut |locator| {
                locator.find(lines).map_err(|miss| miss.explain(locator))
            })
            .map_err(Error::NotFound)
        };
        match parse(self) {
            Err(_) => {
                self.refresh(app, window, dirty)?;
                parse(self)
            }
            found => found,
        }
    }

    pub(crate) fn refresh(
        &mut self,
        app: &AppInfo,
        window: &WindowInfo,
        dirty: &mut bool,
    ) -> Result<()> {
        let snapshot = self.read_noting(app, window)?;
        let options = self.options.clone();
        if let Some(mirror) = self.mirrors.get_mut(&key(app, window)) {
            mirror.update(snapshot, &options);
        }
        *dirty = false;
        Ok(())
    }

    pub(crate) fn mirror(&self, app: &AppInfo, window: &WindowInfo) -> &Mirror<P::Handle> {
        self.mirrors
            .get(&key(app, window))
            .expect("act creates the mirror first")
    }

    /// Menu items in the window, in outline order, leaving out `exclude`.
    fn menu_items<'m>(
        &'m self,
        app: &AppInfo,
        window: &WindowInfo,
        exclude: &'m HashSet<Ref>,
    ) -> impl Iterator<Item = (Ref, &'m str)> + 'm {
        self.mirror(app, window)
            .nodes()
            .filter(move |(r, node)| node.role == Role::MenuItem && !exclude.contains(r))
            .map(|(r, node)| (r, node.name.as_str()))
    }

    fn find_option(
        &self,
        app: &AppInfo,
        window: &WindowInfo,
        option: &str,
        exclude: &HashSet<Ref>,
    ) -> Option<Ref> {
        let wanted = option.to_lowercase();
        let items: Vec<(Ref, String)> = self
            .menu_items(app, window, exclude)
            .map(|(r, name)| (r, name.to_lowercase()))
            .collect();
        items
            .iter()
            .find(|(_, name)| *name == wanted)
            .or_else(|| items.iter().find(|(_, name)| name.contains(&wanted)))
            .map(|(r, _)| *r)
    }

    fn option_names(
        &self,
        app: &AppInfo,
        window: &WindowInfo,
        exclude: &HashSet<Ref>,
    ) -> Vec<String> {
        self.menu_items(app, window, exclude)
            .filter(|(_, name)| !name.is_empty())
            .map(|(_, name)| format!("\"{name}\""))
            .take(15)
            .collect()
    }
}

/// What a batch did: the report an agent reads.
pub(crate) struct Batch {
    pub(crate) report: String,
}

/// What a window shows, to compare two reads of it: each element's role,
/// name and value.
fn fingerprint<H>(snapshot: &hush_core::Snapshot<H>) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    for node in &snapshot.nodes {
        node.role.hash(&mut hasher);
        node.name.hash(&mut hasher);
        node.value.hash(&mut hasher);
    }
    hasher.finish()
}

/// The step as the agent wrote it, before kept values went in: each
/// locator gets a stand-in ref, returned with the locator it stands for.
fn as_written(text: &str) -> Option<(Step, Vec<(Ref, String)>)> {
    let mut named = Vec::new();
    let step = Step::parse_with(text, &mut |locator| {
        // Past any ref a window hands out.
        let stand_in =
            Ref::parse(&format!("z{}", 900_000 + named.len())).expect("a well-formed ref");
        named.push((stand_in, locator.to_string()));
        Ok(stand_in)
    })
    .ok()?;
    Some((step, named))
}

/// A step names a ref the mirror doesn't know (it appeared after the last
/// read), so the window is read again before routing.
fn needs_refresh<H: Clone + Eq + std::hash::Hash>(step: &Step, mirror: &Mirror<H>) -> bool {
    target_ref(step).is_some_and(|r| mirror.node(r).is_none())
}

/// The element a step acts on by ref, if any.
fn target_ref(step: &Step) -> Option<Ref> {
    Some(match step {
        Step::Click {
            target: hush_core::Target::Ref(r),
            ..
        }
        | Step::Scroll {
            target: hush_core::Target::Ref(r),
            ..
        }
        | Step::Set { r, .. }
        | Step::Select { r }
        | Step::Focus { r }
        | Step::Show { r }
        | Step::Keep { r, .. }
        | Step::Pick { r, .. } => *r,
        Step::Type { into: Some(r), .. } => *r,
        _ => return None,
    })
}

pub(crate) fn met<H: Clone + Eq + std::hash::Hash>(until: &Condition, mirror: &Mirror<H>) -> bool {
    match until {
        Condition::Exists(element) => found(element, mirror),
        Condition::Gone(element) => !found(element, mirror),
        Condition::Text(text) => {
            let wanted = text.to_lowercase();
            mirror.snapshot().nodes.iter().any(|node| {
                node.name.to_lowercase().contains(&wanted)
                    || node
                        .value
                        .as_deref()
                        .is_some_and(|v| v.to_lowercase().contains(&wanted))
            })
        }
        Condition::Value(element, wanted) => {
            let r = match element {
                Element::Ref(r) => Some(*r),
                Element::Find(locator) => locator.find(&mirror.current.lines).ok(),
            };
            r.and_then(|r| mirror.current.lines.iter().find(|line| line.r == r))
                .is_some_and(|line| line.shows_value(wanted))
        }
        Condition::Settled | Condition::Elapsed(_) | Condition::Changed(_) => true,
    }
}

/// Whether the element is in the window. A locator without an index that
/// matches several elements counts: something it names is there. One whose
/// `[N]` is past the last match doesn't: the Nth isn't there.
fn found<H: Clone + Eq + std::hash::Hash>(element: &Element, mirror: &Mirror<H>) -> bool {
    match element {
        Element::Ref(r) => mirror.node(*r).is_some(),
        Element::Find(locator) => !matches!(
            locator.find(&mirror.current.lines),
            Err(hush_core::Miss::None(_) | hush_core::Miss::Past(_))
        ),
    }
}
