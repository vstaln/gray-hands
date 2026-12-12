//! Finding the app and window a call is about.

use std::collections::HashSet;
use std::thread;
use std::time::{Duration, Instant};

use hush_core::{Access, AppInfo, Error, Opening, Platform, Result, WindowInfo};

use crate::Engine;

/// How long a started app may take to open its first window.
const START_LIMIT: Duration = Duration::from_secs(10);

/// How often a starting app is checked; Hush can't watch an app for events
/// before it is running.
const START_POLL: Duration = Duration::from_millis(50);

/// The line that says a window is waiting in front of the one a call is in.
fn in_front(app: &AppInfo, window: &WindowInfo) -> String {
    format!(
        "# {} has a newer window in front, {}; steps here may do nothing until it is answered (to work there, {})\n",
        app.name,
        crate::act::called(&window.title),
        crate::act::naming(&window.title)
    )
}

impl<P: Platform> Engine<P> {
    /// `app` is a name, part of a name, a bundle id or a pid. Running apps
    /// win over installed ones, exact names over partial ones.
    pub(crate) fn target(&self, app: &str, window: Option<&str>) -> Result<(AppInfo, WindowInfo)> {
        self.target_noting(app, window)
            .map(|(app, window, _)| (app, window))
    }

    /// `target`, with a line for the agent when a call that names no window
    /// stayed in the one it was working in while the app's main window is
    /// another one; empty otherwise.
    pub(crate) fn target_noting(
        &self,
        app: &str,
        window: Option<&str>,
    ) -> Result<(AppInfo, WindowInfo, String)> {
        let app = self.find_app(app)?;
        let windows = self.platform.windows(&app)?;
        let chosen = match window {
            Some(title) => {
                // An empty name is the window with no title (reports tell
                // the agent to pass one), written `""` by some agents; part
                // of a title names any other.
                let wanted = title.trim().trim_matches('"').to_lowercase();
                match wanted.is_empty() {
                    true => windows
                        .iter()
                        .filter(|w| w.title.is_empty() && !w.minimized)
                        .max_by_key(|w| w.id),
                    false => windows
                        .iter()
                        .find(|w| w.title.to_lowercase().contains(&wanted)),
                }
            }
            None => {
                let main = windows
                    .iter()
                    .find(|w| w.main && !w.minimized)
                    .or_else(|| windows.iter().find(|w| !w.minimized));
                // Refs belong to the window they were read in: when a
                // dialog became the main window after the agent looked
                // (LibreOffice's Welcome), its `click p2` pressed the
                // dialog's tab p2 instead of the sheet tab it meant.
                let worked = self
                    .worked_in
                    .get(&app.pid.unwrap_or(0))
                    .and_then(|id| windows.iter().find(|w| w.id == *id && !w.minimized));
                // The main window may be one another agent opened for
                // itself (apps make a new window main); this session keeps
                // to the window it was working in.
                let pid = app.pid.unwrap_or(0);
                match (&self.lease, worked.or(main)) {
                    (_, Some(worked)) if Some(worked) != main => Some(worked),
                    (Some(lease), Some(main))
                        if lease.taken((pid, main.id), std::time::Instant::now()) =>
                    {
                        lease
                            .latest(pid)
                            .and_then(|id| windows.iter().find(|w| w.id == id && !w.minimized))
                            .or(Some(main))
                    }
                    _ => main,
                }
            }
        };
        let Some(chosen) = chosen.cloned() else {
            let titles: Vec<String> = windows.iter().map(|w| format!("\"{}\"", w.title)).collect();
            return Err(Error::NotFound(match (window, titles.is_empty()) {
                (_, true) => format!("{} has no open windows", app.name),
                (Some(title), false) => format!(
                    "{} has no window like \"{title}\"; it has {}",
                    app.name,
                    titles.join(", ")
                ),
                (None, false) => format!(
                    "all of {}'s windows are minimized: {}",
                    app.name,
                    titles.join(", ")
                ),
            }));
        };
        // Not when another session is working in the main window: naming
        // it would only be refused.
        let pid = app.pid.unwrap_or(0);
        let others = |main: &WindowInfo| {
            self.lease
                .as_ref()
                .is_some_and(|lease| lease.taken((pid, main.id), std::time::Instant::now()))
        };
        let note = match windows.iter().find(|w| w.main && !w.minimized) {
            Some(main) if window.is_none() && main.id != chosen.id && !others(main) => format!(
                "# staying in window \"{}\"; {}'s front window is now \"{}\" (name it with window to work there)\n",
                chosen.title, app.name, main.title
            ),
            // A window named by the agent with a newer one in front of it:
            // most often a dialog waiting for an answer, and until it gets
            // one the steps here do nothing. An agent typed and clicked in
            // GnuCash's register for twelve turns behind a confirmation it
            // was never told about.
            Some(main) if main.id > chosen.id && !others(main) => in_front(&app, main),
            // GTK never makes a dialog the app's main window, so a newer,
            // smaller window is taken for one: GnuCash's "Save changes?"
            // stopped every step in the register behind it, and a look at
            // the app showed the register with no word of the dialog.
            _ => windows
                .iter()
                .filter(|w| !w.minimized && w.id > chosen.id && !others(w))
                .filter(|w| w.frame.w < chosen.frame.w && w.frame.h < chosen.frame.h)
                .max_by_key(|w| w.id)
                .map_or_else(String::new, |dialog| in_front(&app, dialog)),
        };
        Ok((app, chosen, note))
    }

    /// The ids of the app's windows; none when they can't be listed.
    pub(crate) fn window_ids(&self, app: &AppInfo) -> HashSet<u64> {
        self.platform
            .windows(app)
            .map(|windows| windows.iter().map(|w| w.id).collect())
            .unwrap_or_default()
    }

    /// The app's main window, when it is one that wasn't in `known`. Every
    /// window seen is added to `known`, so each one is followed once.
    pub(crate) fn opened(&self, app: &AppInfo, known: &mut HashSet<u64>) -> Option<WindowInfo> {
        let windows = self.platform.windows(app).ok()?;
        let new = windows
            .iter()
            .find(|w| w.main && !w.minimized && !known.contains(&w.id))
            .cloned();
        known.extend(windows.iter().map(|w| w.id));
        new
    }

    /// The window that took the place of `gone`, claimed for this session:
    /// the app's only window with the same title that opened after it, or
    /// else its only window that opened after it at all (a dialog that
    /// closes as the next one opens). Window ids grow as windows open, so a
    /// window that was already there, such as the user's own, has a smaller
    /// one and is left alone.
    pub(crate) fn successor(&mut self, app: &AppInfo, gone: &WindowInfo) -> Option<WindowInfo> {
        let newer: Vec<WindowInfo> = self
            .platform
            .windows(app)
            .ok()?
            .into_iter()
            .filter(|w| w.id > gone.id && !w.minimized)
            .collect();
        let only = |windows: Vec<&WindowInfo>| match windows[..] {
            [one] => Some(one.clone()),
            _ => None,
        };
        let next = only(newer.iter().filter(|w| w.title == gone.title).collect())
            .or_else(|| only(newer.iter().collect()))?;
        self.claim(app, &next).ok()?;
        Some(next)
    }

    /// Starts the installed app named exactly `query` when it isn't
    /// running, and waits for it to open a window (or for the limit).
    /// Returns the app it started, if any.
    pub(crate) fn start_if_needed(&self, query: &str) -> Result<Option<AppInfo>> {
        match self.find_app(query) {
            Ok(_) => return Ok(None),
            Err(refused @ Error::Permission(_)) => return Err(refused),
            Err(_) => {}
        }
        let wanted = query.trim().to_lowercase();
        let Some(app) = self.platform.apps(Some(query))?.into_iter().find(|app| {
            app.pid.is_none()
                && (app.name.to_lowercase() == wanted || app.id.as_deref() == Some(query.trim()))
        }) else {
            return Ok(None);
        };
        self.limits.check(&app, Access::Read)?;
        self.platform.launch(&app)?;
        let deadline = Instant::now() + START_LIMIT;
        while Instant::now() < deadline {
            if let Ok(running) = self.find_app(query)
                && !self.platform.windows(&running)?.is_empty()
            {
                break;
            }
            thread::sleep(START_POLL);
        }
        Ok(Some(app))
    }

    /// Opens an app in the background with `opening`, and waits for it to
    /// open a window (or for the limit). `query` is an installed app's exact
    /// name or bundle id, or the path of an app bundle.
    pub fn open(&mut self, query: &str, opening: &Opening) -> Result<String> {
        let query = query.trim();
        let by_path = query.ends_with(".app") && std::path::Path::new(query).is_dir();
        // A copy of an app at another path has another name and no listed
        // bundle id to match the user's limits against. Arguments and
        // environment can make an app run any code (ELECTRON_RUN_AS_NODE,
        // a debugging port), which reaches every app, like a script.
        if (by_path || *opening != Opening::default()) && !self.limits.is_empty() {
            return Err(Error::Permission(
                "while the user has Hush limits, apps open only by name and without arguments or environment"
                    .into(),
            ));
        }
        let app = if by_path {
            let name = std::path::Path::new(query)
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| query.to_owned());
            AppInfo {
                name,
                pid: None,
                id: None,
                path: Some(query.to_owned()),
                frontmost: false,
            }
        } else {
            let wanted = query.to_lowercase();
            self.platform
                .apps(Some(query))?
                .into_iter()
                .find(|app| app.name.to_lowercase() == wanted || app.id.as_deref() == Some(query))
                .ok_or_else(|| Error::NotFound(format!("no app named {query}; try apps")))?
        };
        self.limits.check(&app, Access::Act)?;
        let mut known = HashSet::new();
        if let Ok(running) = self.find_app(&app.name) {
            known.extend(self.platform.windows(&running)?.iter().map(|w| w.id));
        }
        self.platform.open(&app, opening)?;
        let deadline = Instant::now() + START_LIMIT;
        while Instant::now() < deadline {
            if let Ok(running) = self.find_app(&app.name)
                && let Some(window) = self.opened(&running, &mut known)
            {
                return Ok(format!(
                    "# opened {} in the background · window \"{}\"\n",
                    running.name, window.title
                ));
            }
            thread::sleep(START_POLL);
        }
        Ok(format!(
            "# opened {} in the background; no new window yet\n",
            app.name
        ))
    }

    pub(crate) fn find_app(&self, query: &str) -> Result<AppInfo> {
        let query = query.trim();
        let candidates = self.platform.apps(Some(query))?;
        let pid: Option<u32> = query.parse().ok();
        let lower = query.to_lowercase();
        let score = |app: &AppInfo| {
            let running = app.pid.is_some();
            let exact = app.name.to_lowercase() == lower
                || app.id.as_deref() == Some(query)
                || app.pid == pid;
            (running, exact)
        };
        let best = if let Some(pid) = pid {
            self.platform
                .apps(None)?
                .into_iter()
                .find(|app| app.pid == Some(pid))
        } else {
            candidates.into_iter().max_by_key(score)
        };
        if let Some(app) = &best {
            self.limits.check(app, Access::Read)?;
        }
        match best {
            Some(app) if app.pid.is_some() => Ok(app),
            Some(app) => Err(Error::NotFound(format!(
                "{} isn't running; observe {} starts it in the background",
                app.name, app.name
            ))),
            None => Err(Error::NotFound(format!(
                "no running app matches \"{query}\"; try apps"
            ))),
        }
    }
}
