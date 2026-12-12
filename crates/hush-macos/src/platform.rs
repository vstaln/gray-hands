//! `hush_core::Platform` for macOS.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use hush_core::timeline::Input;
use hush_core::{
    Activity, AppInfo, Error, Image, MenuEntry, Op, Opening, Platform, Played, Poll, Rect, Result,
    Role, Rules, ScriptLanguage, Settle, Snapshot, Timed, WindowInfo,
};

use crate::ax::{self, Element};
use crate::script;
use crate::seen::{self, Handle};
use crate::watch::Watcher;
use crate::{act, apps, capture, cf, menu, play, read, windows};

/// How long one accessibility call may block on an app that isn't
/// answering. Long enough for a busy app, short enough that a hung one
/// fails a step instead of the whole session.
const AX_TIMEOUT_SECONDS: f32 = 1.5;

/// How long a just-launched app may take to start answering Accessibility.
/// Calculator and TextEdit answer about 0.3 s after `open -g` returns.
const STARTING_LIMIT: Duration = Duration::from_secs(10);

/// One platform serves every session in the process, each on its own
/// thread, so its state sits behind locks held only for map lookups.
#[derive(Debug)]
pub struct MacPlatform {
    watcher: Watcher,
    /// Window elements by window id with their app's pid, refreshed for one
    /// app on each of its `windows` calls.
    windows: Mutex<HashMap<u64, (i32, Element)>>,
    /// Windows on other Spaces found without `AXWindows`.
    off_space: Mutex<windows::Known>,
    /// Chromium and Electron apps whose web content was switched on.
    web_enabled: Mutex<HashSet<i32>>,
    /// One lock per app for input: two sessions acting on the same app take
    /// turns, so their clicks and keys never interleave. Different apps run
    /// at the same time.
    acting: Mutex<HashMap<i32, Arc<Mutex<()>>>>,
}

/// Locks `mutex`, ignoring poisoning: a session that panicked mid-call left
/// at worst a stale cache entry, which the next refresh replaces.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// True once the app answers. A hung app fails only after the whole
/// timeout; one that fails at once is still starting up (just launched), so
/// that one is asked again until it answers or `STARTING_LIMIT` passes.
fn answers_once_started(app: &Element) -> bool {
    let deadline = Instant::now() + STARTING_LIMIT;
    let hung = Duration::from_secs_f32(AX_TIMEOUT_SECONDS / 2.0);
    loop {
        let asked = Instant::now();
        if app.responding() {
            return true;
        }
        if asked.elapsed() >= hung || Instant::now() >= deadline {
            return false;
        }
        // An app that is starting has nothing to wait on yet: no
        // notification fires when it begins answering, so ask again soon.
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn not_responding(app: &AppInfo) -> Error {
    Error::Failed(format!(
        "{} isn't responding: it didn't answer Accessibility within {AX_TIMEOUT_SECONDS} s",
        app.name
    ))
}

impl MacPlatform {
    /// Fails with a permission error, naming the setting, when this process
    /// isn't allowed to use Accessibility.
    pub fn new() -> Result<MacPlatform> {
        if !ax::trusted() && crate::permissions::sandboxed() {
            return Err(Error::Permission(
                "Hush is running inside a sandbox, which hides Accessibility. Run hush outside it: \
                 in Codex, `hush setup` adds a rule that lets hush commands out of the sandbox; \
                 elsewhere, allow hush to run unsandboxed."
                    .into(),
            ));
        }
        if !ax::trusted() {
            return Err(Error::Permission(
                "Hush needs Accessibility access. Turn it on for the app running Hush (your terminal \
                 or agent) in System Settings > Privacy & Security > Accessibility."
                    .into(),
            ));
        }
        Element::system_wide().set_timeout(AX_TIMEOUT_SECONDS);
        Ok(MacPlatform {
            watcher: Watcher::start(),
            windows: Mutex::default(),
            off_space: Mutex::default(),
            web_enabled: Mutex::default(),
            acting: Mutex::default(),
        })
    }

    fn app_element(app: &AppInfo) -> Result<Element> {
        let pid = app
            .pid
            .ok_or_else(|| Error::NotFound(format!("{} isn't running", app.name)))?;
        Ok(Element::application(pid as i32))
    }

    /// Chromium and Electron build the accessibility tree of their web
    /// content only for assistive apps that ask for it, so a first read sees
    /// little more than the window buttons. `AXManualAccessibility` asks for
    /// it without the side effect of `AXEnhancedUserInterface` (window moves
    /// by other tools animate). The tree builds asynchronously; this waits
    /// until its creation events stop.
    fn enable_web_content(&self, app: &AppInfo) {
        let Some(pid) = app.pid.map(|p| p as i32) else {
            return;
        };
        if !lock(&self.web_enabled).insert(pid) || !apps::is_chromium(app) {
            return;
        }
        self.watcher.watch(pid);
        let before = self.watcher.activity(pid);
        // Chromium Embedded Framework apps (Spotify) only know the older
        // switch, so it is the fallback.
        let app_element = Element::application(pid);
        // Already on (an earlier Hush process or another assistive app):
        // the tree exists, so there is nothing to wait for.
        let on = |attribute: &str| {
            app_element
                .value(attribute)
                .ok()
                .and_then(|v| cf::boolean(&v))
                == Some(true)
        };
        if on("AXManualAccessibility") || on("AXEnhancedUserInterface") {
            return;
        }
        if act::set_flag(&app_element, "AXManualAccessibility").is_err()
            && act::set_flag(&app_element, "AXEnhancedUserInterface").is_err()
        {
            return;
        }
        let rules = Rules {
            // A first switch starts a burst of creation events within tens of
            // milliseconds; no events means the tree was already there.
            reaction: Duration::from_millis(100),
            quiet: Duration::from_millis(60),
            limit: Duration::from_millis(1500),
        };
        let mut settle = Settle::begin(Instant::now(), before, rules);
        while let Poll::WaitUntil(at) = settle.poll(Instant::now(), self.watcher.activity(pid)) {
            std::thread::sleep(
                at.saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(5)),
            );
        }
    }

    fn window_element(&self, app: &AppInfo, window: &WindowInfo) -> Result<Element> {
        if let Some((_, element)) = lock(&self.windows).get(&window.id) {
            return Ok(element.clone());
        }
        self.windows(app)?;
        lock(&self.windows)
            .get(&window.id)
            .map(|(_, element)| element.clone())
            .ok_or_else(|| Error::Stale(format!("window \"{}\" is gone", window.title)))
    }

    /// Held for the whole of one action or timeline on the app.
    fn acting_on(&self, app: &AppInfo) -> Arc<Mutex<()>> {
        let pid = app.pid.map_or(0, |p| p as i32);
        Arc::clone(lock(&self.acting).entry(pid).or_default())
    }
}

impl Drop for MacPlatform {
    fn drop(&mut self) {
        crate::lane::release();
    }
}

/// How long `/usr/bin/open` may take to answer. It returns once the app's
/// process has started, not when it has finished launching: 0.2 s as a
/// rule, a few seconds for a cold start of a large app.
const OPEN_LIMIT: Duration = Duration::from_secs(15);

impl Platform for MacPlatform {
    type Handle = Handle;

    fn read_by_sight(&self, handle: &Handle) -> bool {
        matches!(handle, Handle::Seen(_))
    }

    fn apps(&self, query: Option<&str>) -> Result<Vec<AppInfo>> {
        let mut found = apps::running();
        // From now on, windows these apps open anywhere are caught.
        for pid in found.iter().filter_map(|app| app.pid) {
            self.watcher.watch_windows(pid as i32);
        }
        if let Some(query) = query {
            let wanted = query.to_lowercase();
            found.retain(|app| {
                app.name.to_lowercase().contains(&wanted)
                    || app.id.as_deref().is_some_and(|id| id.contains(&wanted))
            });
            for installed in apps::installed(query) {
                if !found.iter().any(|app| app.path == installed.path) {
                    found.push(installed);
                }
            }
        }
        Ok(found)
    }

    fn windows(&self, app: &AppInfo) -> Result<Vec<WindowInfo>> {
        self.enable_web_content(app);
        let pid = app.pid.map_or(0, |p| p as i32);
        self.watcher.watch_windows(pid);
        let created = self.watcher.take_created(pid);
        // Listing is many round trips to the app, so it works on a copy of
        // this app's entries: a slow app never holds up other sessions.
        let mut known: windows::Known = lock(&self.off_space)
            .iter()
            .filter(|((owner, _), _)| *owner == pid)
            .map(|(key, element)| (*key, element.clone()))
            .collect();
        // Every call starts here. A hung app would otherwise wait out the
        // timeout once per listing route and then report "no open windows";
        // one quick read (well under a millisecond for a live app) fails it
        // in a single timeout with the real reason.
        let app_element = Self::app_element(app)?;
        if !answers_once_started(&app_element) {
            return Err(not_responding(app));
        }
        let listed = windows::list(&app_element, pid, created, &mut known);
        {
            let mut off_space = lock(&self.off_space);
            off_space.retain(|(owner, _), _| *owner != pid);
            off_space.extend(known);
        }
        let frames: Vec<Rect> = listed
            .iter()
            .filter(|(info, _)| !info.minimized)
            .map(|(info, _)| info.frame)
            .collect();
        crate::lane::keep_agents_in(pid, &frames);
        let mut cache = lock(&self.windows);
        cache.retain(|_, (owner, _)| *owner != pid);
        Ok(listed
            .into_iter()
            .map(|(info, element)| {
                cache.insert(info.id, (pid, element));
                info
            })
            .collect())
    }

    fn read(&self, app: &AppInfo, window: &WindowInfo) -> Result<Snapshot<Handle>> {
        let element = self.window_element(app, window)?;
        if let Some(pid) = app.pid {
            self.watcher.watch(pid as i32);
        }
        let menus = read::menu_titles(&Self::app_element(app)?);
        let snapshot =
            read::window(app, window, &element, menus).map_err(|_| not_responding(app))?;
        // A window that just closed still answers for a moment, as an
        // element with no role and nothing in it. GnuCash's Reconcile dialog
        // read that way after its OK, and the agent was told its pixels
        // couldn't be read instead of that the window was gone.
        let is_window = snapshot
            .nodes
            .first()
            .is_some_and(|root| root.role == Role::Window);
        // GTK hides a dialog it is done with instead of destroying it, so
        // the server still lists it: an element with no role and nothing in
        // it, for a window that isn't on any screen, is gone too. GnuCash's
        // "Save changes" dialog read that way after its answer.
        let empty = snapshot.nodes.len() <= 1
            && snapshot
                .nodes
                .first()
                .is_none_or(|root| root.role == Role::Other);
        if (!is_window && !on_server(window, crate::server::Which::All))
            || (empty && !on_server(window, crate::server::Which::OnScreen))
        {
            lock(&self.windows).remove(&window.id);
            return Err(Error::Stale(format!("window \"{}\" is gone", window.title)));
        }
        Ok(seen::with_pixels(snapshot, window))
    }

    fn activity(&self, app: &AppInfo) -> Activity {
        match app.pid {
            Some(pid) => {
                self.watcher.watch(pid as i32);
                self.watcher.activity(pid as i32)
            }
            None => Activity::default(),
        }
    }

    fn perform(&self, app: &AppInfo, window: &WindowInfo, op: Op<'_, Handle>) -> Result<()> {
        if matches!(op, Op::Lane | Op::Unlane | Op::HandOver) {
            let pid = app
                .pid
                .map(|p| p as i32)
                .ok_or_else(|| Error::NotFound(format!("{} isn't running", app.name)))?;
            let element = self.window_element(app, window)?;
            if matches!(op, Op::HandOver) {
                return crate::lane::restore(pid, &element);
            }
            if matches!(op, Op::Unlane) {
                // An app Hush opened for an agent has no place on the user's
                // screen: put back there, its window showed to them (an agent
                // stuck on a calendar's editor ran unlane in a bench trial).
                if crate::workspace::is_agents(pid) {
                    return Err(Error::Unsupported(format!(
                        "{} was opened for you, so its windows stay off the user's screen; \
                         unlane is for windows of the user's own apps. To see more of the \
                         window, scroll inside it or use see",
                        app.name
                    )));
                }
                return crate::lane::restore(pid, &element);
            }
            // One of the user's apps showing on their screen: the agent gets
            // a window of its own instead of theirs (see `lane::own`).
            if crate::workspace::is_users(pid)
                && !apps::is_hidden(pid)
                && !crate::lane::holds(&element)
            {
                return crate::lane::give_own(pid, &app.name);
            }
            return crate::lane::park(pid, &element, || {
                let listed = self.windows(app)?;
                let cache = lock(&self.windows);
                Ok(listed
                    .iter()
                    .filter_map(|info| cache.get(&info.id).map(|(_, element)| element.clone()))
                    .collect())
            });
        }
        let window_element = self.window_element(app, window)?;
        if needs_key_window(&op) {
            crate::lane::check_keyboard(app, &window_element)?;
        }
        let target = act::Target {
            app,
            window,
            window_element: &window_element,
        };
        let acting = self.acting_on(app);
        let _turn = lock(&acting);
        let pid = app.pid.map_or(0, |p| p as i32);
        let done = act::perform(&target, seen::to_ax(op)?);
        crate::lane::watch_after_step(pid);
        done
    }

    fn capture(&self, window: &WindowInfo, region: Option<Rect>, max_width: u32) -> Result<Image> {
        let id = u32::try_from(window.id).map_err(|_| {
            Error::Unsupported("this window has no window-server id to capture".into())
        })?;
        capture::window(id, window.frame, region, max_width)
    }

    fn launch(&self, app: &AppInfo) -> Result<()> {
        self.open(app, &Opening::default())
    }

    fn open(&self, app: &AppInfo, opening: &Opening) -> Result<()> {
        // `open -g` has Launch Services start the app without activating
        // it. Started as our child instead, an app can activate itself.
        // Some activate themselves anyway once they have launched, so the
        // app is an agent's from here on (see `workspace`).
        let mut open = std::process::Command::new("/usr/bin/open");
        open.arg("-g");
        // Not hidden (`-j`): an app launched hidden can skip part of its own
        // launch (BenchLab never finished setting up until it was shown), so
        // it is hidden once it has launched instead (see `workspace`). An app
        // that is already running (perhaps the user's, opening a file) isn't
        // the agent's.
        let running = crate::apps::running().into_iter().any(|other| {
            other.pid.is_some()
                && ((app.path.is_some() && other.path == app.path)
                    || (app.id.is_some() && other.id == app.id)
                    || (app.path.is_none() && app.id.is_none() && other.name == app.name))
        });
        let starting = opening.new_instance || !running;
        if opening.new_instance {
            open.arg("-n");
        }
        for (name, value) in &opening.env {
            open.arg("--env").arg(format!("{name}={value}"));
        }
        match (&app.path, &app.id) {
            (Some(path), _) => open.args(["-a", path]),
            (None, Some(id)) => open.args(["-b", id]),
            (None, None) => open.args(["-a", &app.name]),
        };
        if !opening.args.is_empty() {
            open.arg("--args").args(&opening.args);
        }
        if starting {
            crate::workspace::expect_agents(app);
            crate::lane::prepare();
        }
        let failed = |why: &dyn std::fmt::Display| {
            Error::Failed(format!("couldn't start {}: {why}", app.name))
        };
        let child = open
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| failed(&e))?;
        let open_pid = child.id();
        // `open` usually answers in 0.2 s, but twice in about 200 bench
        // launches it never did, though the app had started: a sample showed
        // Hush still reading its output a minute later. The wait is bounded,
        // on another thread, because reading that output is what blocks.
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(child.wait_with_output());
        });
        match receiver.recv_timeout(OPEN_LIMIT) {
            Ok(Ok(output)) if output.status.success() => Ok(()),
            Ok(Ok(output)) => Err(failed(&String::from_utf8_lossy(&output.stderr).trim())),
            Ok(Err(e)) => Err(failed(&e)),
            Err(_) => {
                // The caller waits for the app's window next and says if
                // none came, so a launch that did happen isn't reported as
                // a failure.
                let _ = std::process::Command::new("/bin/kill")
                    .args(["-KILL", &open_pid.to_string()])
                    .output();
                Ok(())
            }
        }
    }

    fn press_menu(&self, app: &AppInfo, path: &[String]) -> Result<()> {
        let app_element = Self::app_element(app)?;
        let acting = self.acting_on(app);
        let _turn = lock(&acting);
        menu::press_path(&app_element, path)
    }

    fn menus(&self, app: &AppInfo) -> Result<Vec<MenuEntry>> {
        menu::catalog(&Self::app_element(app)?)
    }

    fn play(&self, app: &AppInfo, window: &WindowInfo, events: &[Timed]) -> Result<Played> {
        let window_element = self.window_element(app, window)?;
        crate::lane::check_keyboard(app, &window_element)?;
        let target = act::Target {
            app,
            window,
            window_element: &window_element,
        };
        let acting = self.acting_on(app);
        let _turn = lock(&acting);
        // A press may start a drag-and-drop, whose drop goes to the window
        // on top at the drop point.
        if events
            .iter()
            .any(|e| matches!(e.input, Input::PointerDown { .. }))
        {
            crate::lane::to_top(&window_element)?;
        }
        play::play(&target, events)
    }

    fn script(&self, _app: &AppInfo, source: &str, language: ScriptLanguage) -> Result<String> {
        match language {
            ScriptLanguage::AppleScript => script::apple_script(source),
            ScriptLanguage::JavaScript => script::javascript(source),
        }
    }
}

// Every session in the process shares one platform.
const _: () = {
    const fn shared<T: Send + Sync>() {}
    shared::<MacPlatform>();
};

/// Steps that reach a window through the app's key window: AppKit hands
/// keys, pointer input and menu commands of the active app to it. The rest
/// are Accessibility actions on one element.
fn needs_key_window<H>(op: &Op<'_, H>) -> bool {
    matches!(
        op,
        Op::Type { .. }
            | Op::Key { .. }
            | Op::Menu(_)
            | Op::Click { .. }
            | Op::Scroll { .. }
            | Op::Focus(_)
    )
}

/// Whether the window server still has the window, anywhere or on a screen.
fn on_server(window: &WindowInfo, which: crate::server::Which) -> bool {
    crate::server::windows(which)
        .iter()
        .any(|w| u64::from(w.id) == window.id)
}
