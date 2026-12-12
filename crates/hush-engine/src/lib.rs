//! The platform-neutral engine behind every Hush tool. Front ends (MCP, CLI)
//! pass strings in and get strings or images back; everything an agent
//! reads is produced here.

mod act;
mod confirm;
mod handoff;
mod journal;
mod leases;
mod mirror;
mod route;
mod target;
mod timeline;
mod view;
mod wait;
mod windowless;

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use hush_core::{
    AppInfo, Diff, Error, Image, Limits, OutlineOptions, Pace, Platform, Ref, Result,
    ScriptLanguage, WindowInfo,
};

pub use leases::{HOLD, Lease, Leases};
use mirror::Mirror;
pub use view::{Mark, XRay};

/// Token budget for a full outline before its largest parts are folded
/// (about one screenshot's worth). Folded parts can be opened with `focus`.
pub const OUTLINE_BUDGET: usize = 1500;

#[derive(Clone, Debug, Default)]
pub struct ObserveOptions<'a> {
    /// A window title (or part of one); the app's main window otherwise.
    pub window: Option<&'a str>,
    /// Only this element and what's inside it, unfolded.
    pub focus: Option<Ref>,
    /// The whole outline even when only a little changed.
    pub full: bool,
}

pub struct Engine<P: Platform> {
    platform: P,
    mirrors: HashMap<(u32, u64), Mirror<P::Handle>>,
    paces: HashMap<u32, Pace>,
    options: OutlineOptions,
    journal: journal::Journal,
    /// What the user allows agents to do, app by app.
    limits: Limits,
    /// Values `keep` stored, by name, for `{name}` in later steps.
    kept: HashMap<String, String>,
    /// Whether the user agreed to the step running now, with its text, for
    /// a `confirm` check that can only happen inside it (`pick`).
    gate: Option<(bool, String)>,
    /// This session's claim on windows, when it shares a host with others.
    lease: Option<std::sync::Arc<Lease>>,
    /// Windows the running batch claimed, freed to `HOLD` when it ends.
    claimed: Vec<(u32, u64)>,
    /// Windows this session moved to the lane, which `ask` gives back.
    laned: std::collections::HashSet<(u32, u64)>,
    /// The window this session last looked at or acted in, by app pid: a
    /// call that names no window stays there (see `target`).
    worked_in: HashMap<u32, u64>,
    /// Acts that changed nothing, by window (see `act::Stuck`).
    unchanged: HashMap<(u32, u64), act::Stuck>,
    /// When each window was last read whole, and the app's event count
    /// just before: an act whose app has reported nothing since a recent
    /// read starts from it instead of reading again (see `run_batch`).
    read_at: HashMap<(u32, u64), (u64, std::time::Instant)>,
}

impl<P: Platform> std::fmt::Debug for Engine<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("windows", &self.mirrors.len())
            .finish_non_exhaustive()
    }
}

impl<P: Platform> Engine<P> {
    pub fn new(platform: P) -> Engine<P> {
        Engine {
            platform,
            mirrors: HashMap::new(),
            paces: HashMap::new(),
            options: OutlineOptions::default(),
            journal: journal::Journal::default(),
            limits: Limits::default(),
            kept: HashMap::new(),
            gate: None,
            lease: None,
            claimed: Vec::new(),
            laned: std::collections::HashSet::new(),
            worked_in: HashMap::new(),
            unchanged: HashMap::new(),
            read_at: HashMap::new(),
        }
    }

    /// Reads the window whole, noting when and the app's event count then.
    pub(crate) fn read_noting(
        &mut self,
        app: &AppInfo,
        window: &WindowInfo,
    ) -> Result<hush_core::Snapshot<P::Handle>> {
        let events = self.platform.activity(app).events;
        let snapshot = self.platform.read(app, window)?;
        self.read_at
            .insert(key(app, window), (events, std::time::Instant::now()));
        Ok(snapshot)
    }

    /// Whether the window's mirror still shows it: read whole recently, by an
    /// app that reports events and has reported none since.
    pub(crate) fn mirror_current(&self, app: &AppInfo, window: &WindowInfo) -> bool {
        let key = key(app, window);
        self.mirrors.contains_key(&key)
            && self.read_at.get(&key).is_some_and(|&(events, at)| {
                let now = self.platform.activity(app).events;
                events > 0 && now == events && at.elapsed() < STILL_CURRENT
            })
    }

    /// Acts only on windows no other session of the host is acting on.
    pub fn share_windows(&mut self, lease: std::sync::Arc<Lease>) {
        self.lease = Some(lease);
    }

    /// The agent's name, as other sessions see it when this one holds a
    /// window (an MCP client's name).
    pub fn name_agent(&mut self, name: &str) {
        if let Some(lease) = &self.lease {
            lease.rename(name);
        }
    }

    /// Takes the window for this session before acting on it.
    pub(crate) fn claim(&mut self, app: &AppInfo, window: &WindowInfo) -> Result<()> {
        let Some(lease) = &self.lease else {
            return Ok(());
        };
        lease.claim(key(app, window), &app.name, std::time::Instant::now())?;
        self.claimed.push(key(app, window));
        Ok(())
    }

    /// The batch ended: the windows it held stay this session's for a while.
    pub(crate) fn idle(&mut self) {
        let claimed = std::mem::take(&mut self.claimed);
        if let Some(lease) = &self.lease {
            lease.idle(&claimed, std::time::Instant::now());
        }
    }

    /// Applies the user's limits to every call from now on.
    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    /// One line per app: name, whether it runs, and where it's installed.
    pub fn apps(&self, query: Option<&str>) -> Result<String> {
        let apps = self.platform.apps(query)?;
        if apps.is_empty() {
            return Ok(match query {
                Some(q) => format!("no app matches \"{q}\""),
                None => "no apps with windows are running".into(),
            });
        }
        let mut out = String::new();
        for app in apps {
            let state = match (app.pid, app.frontmost) {
                (Some(_), true) => "running · front (the user's app)".to_owned(),
                (Some(_), false) => "running".to_owned(),
                (None, _) => format!("installed · {}", app.path.as_deref().unwrap_or("")),
            };
            match self.limits.mark(&app) {
                Some(mark) => out.push_str(&format!("{} · {state} · {mark}\n", app.name)),
                None => out.push_str(&format!("{} · {state}\n", app.name)),
            }
        }
        Ok(out)
    }

    /// The outline of a window the first time, then only what changed.
    /// An installed app that isn't running, named exactly, is started in
    /// the background first.
    pub fn observe(&mut self, app: &str, options: ObserveOptions<'_>) -> Result<String> {
        let started = self.start_if_needed(app)?;
        let note = started.map(|app| format!("# started {} in the background\n", app.name));
        let (app, window, front) = match (self.target_noting(app, options.window), &note) {
            // Started, but no window yet (some apps open none): say so, so
            // the agent can open one (menu File > New).
            (Err(Error::NotFound(message)), Some(note)) => {
                return Ok(format!("{note}# {message}\n"));
            }
            (target, _) => target?,
        };
        self.worked_in.insert(app.pid.unwrap_or(0), window.id);
        let snapshot = self.read_noting(&app, &window)?;
        // With a window shown whole, the app's other windows are named. An
        // agent that saw only LibreOffice's Welcome dialog spent fifteen
        // turns in File > Open on a workbook that was open behind it.
        let whole = options.focus.is_none()
            && (options.full || !self.mirrors.contains_key(&key(&app, &window)));
        let others: Vec<String> = if whole {
            self.platform
                .windows(&app)
                .unwrap_or_default()
                .iter()
                .filter(|w| w.id != window.id && !w.minimized)
                .map(|w| format!("\"{}\"", w.title))
                .collect()
        } else {
            Vec::new()
        };
        let also = if others.is_empty() {
            String::new()
        } else {
            format!(
                "# {} also has window {} open (name one with window)\n",
                app.name,
                others.join(", ")
            )
        };
        let (mirror, first_look) = match self.mirrors.entry(key(&app, &window)) {
            Entry::Occupied(entry) => {
                let mirror = entry.into_mut();
                mirror.update(snapshot, &self.options);
                (mirror, false)
            }
            Entry::Vacant(entry) => (entry.insert(Mirror::new(snapshot, &self.options)), true),
        };

        let text = if let Some(r) = options.focus {
            let view = mirror.focused(r, &self.options).ok_or_else(|| {
                Error::Stale(format!("{r} isn't in the window any more; observe again"))
            })?;
            view.render()
        } else if first_look || options.full {
            mirror.current.render_within(OUTLINE_BUDGET)
        } else {
            let diff = Diff::between(&mirror.seen, &mirror.current);
            if diff.is_empty() {
                format!("# {} · no change since the last look\n", app.name)
            } else if diff.replaces(&mirror.current) {
                mirror.current.render_within(OUTLINE_BUDGET)
                    + &mirror.new_text_in_full(&self.options)
            } else {
                diff.render() + &mirror.new_text_in_full(&self.options)
            }
        };
        // One part of the window says nothing about the rest, so the next
        // full observe still diffs against what was last seen whole.
        if options.focus.is_none() {
            mirror.mark_seen();
        }
        Ok(note.unwrap_or_default() + &front + &also + &text)
    }

    /// Every menu command of the app with its shortcut, one line per menu.
    pub fn menus(&mut self, app: &str) -> Result<String> {
        let (app, _) = self.target(app, None)?;
        let entries = self.platform.menus(&app)?;
        Ok(hush_core::menus::render(&app.name, &entries))
    }

    /// A screenshot of the window, or of one element in it.
    pub fn see(
        &mut self,
        app: &str,
        window: Option<&str>,
        element: Option<Ref>,
        max_width: u32,
    ) -> Result<Image> {
        self.see_scaled(app, window, element, max_width)
            .map(|(image, _)| image)
    }

    /// `see`, with how many window points one pixel of the picture is.
    pub fn see_scaled(
        &mut self,
        app: &str,
        window: Option<&str>,
        element: Option<Ref>,
        max_width: u32,
    ) -> Result<(Image, f64)> {
        let (app, window) = self.target(app, window)?;
        let region = match element {
            None => None,
            Some(r) => {
                let mirror = self.mirrors.get(&key(&app, &window)).ok_or_else(|| {
                    Error::Stale(format!("observe the window before asking for {r}"))
                })?;
                let node = mirror
                    .node(r)
                    .ok_or_else(|| Error::Stale(format!("{r} isn't in the window any more")))?;
                Some(
                    node.frame
                        .ok_or_else(|| Error::Unsupported(format!("{r} has no frame")))?,
                )
            }
        };
        // Never wider than the window in points, so a picture of a window
        // narrower than `max_width` is 1:1 with click points: agents read a
        // place off it and click there (GnuCash's 840-point window came back
        // 960 pixels wide, and clicks landed a row off).
        let points = region.map_or(window.frame.w, |r| r.w);
        let width = max_width.min((points.round() as u32).max(1));
        let image = self.platform.capture(&window, region, width)?;
        let scale = points / f64::from(image.width.max(1));
        Ok((image, scale))
    }

    pub fn script(&mut self, app: &str, source: &str, language: ScriptLanguage) -> Result<String> {
        let apps = self.platform.apps(Some(app))?;
        let info = apps.into_iter().next().unwrap_or(AppInfo {
            name: app.to_owned(),
            pid: None,
            id: None,
            path: None,
            frontmost: false,
        });
        self.limits.check_script()?;
        self.platform.script(&info, source, language)
    }

    /// What this session did since the last save, as a test file that
    /// `hush test` replays in any session.
    pub fn save(&mut self) -> Result<String> {
        self.journal.take().ok_or_else(|| {
            Error::NotFound("nothing was done in this session since the last save".into())
        })
    }

    /// Forgets every window read and what was done,
    /// as if the session were new.
    pub fn forget(&mut self) {
        self.mirrors.clear();
        self.kept.clear();
        self.journal = journal::Journal::default();
    }

    pub fn platform(&self) -> &P {
        &self.platform
    }
}

fn key(app: &AppInfo, window: &WindowInfo) -> (u32, u64) {
    (app.pid.unwrap_or(0), window.id)
}

/// How long a read of a window whose app has reported nothing since stands
/// in for a fresh one. Apps report every change they make; this bounds a
/// change one makes without saying so (a timer redrawing a label).
const STILL_CURRENT: std::time::Duration = std::time::Duration::from_secs(5);
