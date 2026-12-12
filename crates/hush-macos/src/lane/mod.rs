//! The lane: a virtual display nobody can see, where an agent's apps render
//! and take input without being on the user's screen.
//!
//! A window on another Space, behind a full-screen app or in a hidden app
//! is invisible to the user but also half-dead to an agent: AppKit doesn't
//! list it, Chromium drops its page's accessibility tree, a hidden app
//! ignores clicks and a never-shown window has nothing to capture. On the
//! lane display it is on that display's current Space and unoccluded, so
//! all of that works, and the user never sees it.
//!
//! Only the window an agent asks for moves, and Hush remembers where it
//! was. It goes back there on `unlane`, when the user switches to its app
//! (they want it, so they get it), and when the process ends normally. A
//! hidden app is the exception: none of its windows are on the user's
//! screen, and showing it in the lane shows every one of them, so they all
//! move, and the app is hidden again once they are back.
//!
//! The display exists only while windows are in it. Once the last one goes
//! back, the process that made it removes it: macOS stops answering Hot
//! Corners on the user's screens while a virtual display is attached
//! (#206), so an idle Hush must leave no display behind.

mod display;
mod guard;
mod helper;
mod own;
mod place;

use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use hush_core::{Error, Rect, Result};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::NSRunningApplication;
use objc2_core_foundation::CGPoint;

use crate::ax::Element;
use crate::server::{self, Which};
use crate::{act, apps, private};
pub(crate) use helper::{serve as serve_display, use_program};
pub(crate) use own::{check_keyboard, give_own, holds};
use place::{inside, onto, position, set_position, within};

/// How long macOS may take to bring the display online, move it, or show a
/// window there. Measured: about 1 s for the display, under 100 ms for a move.
pub(super) const LIMIT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(10);

#[derive(Clone)]
pub(super) struct Parked {
    pid: i32,
    window: Element,
    /// Where it goes back to.
    from: CGPoint,
    /// Opened for an agent in an app the user is using (see `own`): it
    /// stays here when the user switches to its app.
    own: bool,
}

pub(super) struct Lane {
    /// Holding it keeps the display alive.
    _display: Owned,
    /// Keeps the user's pointer off the display.
    guard: Option<guard::Guarding>,
    /// The display's id.
    id: u32,
    bounds: Rect,
    /// Windows this process moved here, until they go back.
    parked: Vec<Parked>,
    /// Apps that were hidden when their windows came here.
    hidden: Vec<i32>,
    /// Parked windows on their way back, which `window_moved` lets go.
    leaving: Vec<Element>,
}

/// The lane display this process is responsible for.
enum Owned {
    /// In the display process (see `helper`), removed when it ends.
    Helper { _process: helper::Helper },
    /// In this process, which has no `hush` binary to start (a test
    /// binary). It stays until this process exits.
    Here { _display: Retained<AnyObject> },
}

// SAFETY: the display object is only retained and released, never messaged
// after creation, and CGVirtualDisplay is thread-agnostic.
unsafe impl Send for Lane {}

static LANE: Mutex<Option<Lane>> = Mutex::new(None);

/// Moves `target` into the lane, creating the lane if needed. When the app
/// is hidden, its `others` come too (see the module comment).
pub(crate) fn park(
    pid: i32,
    target: &Element,
    others: impl FnOnce() -> Result<Vec<Element>>,
) -> Result<()> {
    let hidden = apps::is_hidden(pid);
    let mut moving = vec![target.clone()];
    if hidden {
        moving.extend(others()?.into_iter().filter(|window| window != target));
    }
    let bounds = bounds()?;
    // Read before taking the lock: a slow app answers slowly.
    let from = moving
        .iter()
        .map(|window| {
            let at = position(window)
                .ok_or_else(|| Error::Failed("couldn't read where the window is".into()))?;
            // One the app reopened in the lane has no place of its own.
            Ok(if within(at, bounds) {
                onto(at, bounds, display::main())
            } else {
                at
            })
        })
        .collect::<Result<Vec<_>>>()?;
    {
        let mut lane = state()?;
        let lane = made(&mut lane, bounds)?;
        for (window, from) in moving.iter().zip(from) {
            // Parked twice, a window keeps the place it had the first time.
            if !lane.parked.iter().any(|p| &p.window == window) {
                lane.parked.push(Parked {
                    pid,
                    window: window.clone(),
                    from,
                    own: false,
                });
            }
        }
        if hidden && !lane.hidden.contains(&pid) {
            lane.hidden.push(pid);
        }
    }
    for (i, window) in moving.iter().enumerate() {
        let step = 30.0 * i as f64;
        let at = CGPoint {
            x: bounds.x + 40.0 + step,
            y: bounds.y + 40.0 + step,
        };
        set_position(window, at)?;
    }
    if hidden {
        // `AXHidden` false would call `-[NSApplication unhide:]`, which
        // activates; ordering a window in calls `unhideWithoutActivation`.
        let _showing = Showing::start(pid);
        act::perform_action(target, "AXRaise")?;
        if !wait(LIMIT, || !apps::is_hidden(pid)) {
            return Err(Error::Failed(
                "the app stayed hidden; it can't be shown in the lane without activating it".into(),
            ));
        }
    }
    if !wait(LIMIT, || moving.iter().all(|window| inside(window, bounds))) {
        return Err(Error::Failed(
            "the app moved its window back out of the lane".into(),
        ));
    }
    Ok(())
}

/// Held while `take_agents` runs, so only one runs at a time.
static TAKING: Mutex<()> = Mutex::new(());

/// Apps the lane is unhiding to show their windows there, which
/// `keep_out_of_sight` doesn't hide again.
static SHOWING: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// Marks `pid` as shown by the lane until dropped.
struct Showing(i32);

impl Showing {
    fn start(pid: i32) -> Self {
        lock(&SHOWING).push(pid);
        Self(pid)
    }
}

impl Drop for Showing {
    fn drop(&mut self) {
        let mut showing = lock(&SHOWING);
        if let Some(at) = showing.iter().position(|&p| p == self.0) {
            showing.remove(at);
        }
    }
}

/// Whether the lane is showing `pid`'s windows right now (it unhides the app to).
pub(crate) fn showing(pid: i32) -> bool {
    lock(&SHOWING).contains(&pid)
}

/// Sends `window` back to where it was, with the rest of its app when the
/// app was hidden (it is hidden again). A window in the lane that Hush
/// didn't move here, which an app reopens where it last was, goes to the
/// same place on the main display.
pub(crate) fn restore(pid: i32, window: &Element) -> Result<()> {
    // Handed to the user on purpose: `keep_agents_in` leaves this app's
    // windows where they are from now on.
    lock(&HANDED).insert(pid);
    let Some(bounds) = in_use() else {
        return Ok(());
    };
    let whole_app = state()?
        .as_ref()
        .is_some_and(|lane| lane.hidden.contains(&pid));
    if whole_app {
        send_back(|p| p.pid == pid)?;
    } else {
        send_back(|p| &p.window == window)?;
    }
    evict(std::slice::from_ref(window), bounds)
}

/// The user switched to `pid`, so its windows in the lane come back, except
/// the agents' own (see `own`), and the app stays shown. Called on an observer thread, once by NSWorkspace and
/// once by the app's own observer when Hush watches it; the moving happens
/// on another thread, once, since it waits on the app.
pub(crate) fn user_switched_to(pid: i32) {
    // An agent's app that activated itself: `workspace` gives the front back,
    // and its windows stay here. Once the user clicks into it, it's theirs.
    if crate::workspace::is_agents(pid) {
        return;
    }
    let Some(bounds) = in_use() else { return };
    {
        let mut switching = lock(&SWITCHING);
        if switching.contains(&pid) {
            return;
        }
        switching.push(pid);
    }
    thread::spawn(move || {
        // Hush's own synthetic focus (`private::SyntheticFocus`) makes an
        // app believe it is active without the window server putting it in
        // front; only a real switch puts it there. Not the front window:
        // `to_top` raises lane windows above the user's. The deadline covers
        // the window server catching up after the app hears it is active.
        if wait(SWITCH, || private::front_pid() == Some(pid)) {
            if let Ok(mut lane) = state()
                && let Some(lane) = lane.as_mut()
            {
                lane.hidden.retain(|&hidden| hidden != pid);
            }
            own::user_switched_to(pid, bounds);
        }
        lock(&SWITCHING).retain(|&other| other != pid);
    });
}

/// Apps whose switch is being handled.
static SWITCHING: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// `pid` opened `window`. One that opens in the lane while its app is the
/// user's front app and has no window parked there is the user's: an app
/// they reopened put it back where it was when they quit, which was here.
/// It moves to the main display. Called on the observer thread.
pub(crate) fn window_opened(pid: i32, window: &Element) {
    if crate::workspace::is_agents(pid) {
        let window = window.clone();
        thread::spawn(move || take_agents(pid, &[window]));
        return;
    }
    let Some(bounds) = in_use() else { return };
    let window = window.clone();
    thread::spawn(move || {
        let agents = state()
            .ok()
            .and_then(|lane| {
                lane.as_ref()
                    .map(|lane| lane.parked.iter().any(|p| p.pid == pid))
            })
            .unwrap_or(false);
        if !agents && private::front_pid() == Some(pid) && inside(&window, bounds) {
            let _ = evict(std::slice::from_ref(&window), bounds);
        }
    });
}

/// An app Hush opened for an agent started: its first windows go to the lane
/// as soon as it has them (later ones come through `window_opened`, once
/// Hush watches the app).
pub(crate) fn agents_app_started(pid: i32) {
    thread::spawn(move || keep_out_of_sight(pid));
    thread::spawn(move || {
        let app = Element::application(pid);
        let mut windows = Vec::new();
        wait(FIRST_WINDOW, || {
            windows = app.elements("AXWindows");
            !windows.is_empty()
        });
        take_agents(pid, &windows);
    });
}

/// An app is starting for an agent: makes the display now, while the app
/// launches, so its first windows go there as soon as they appear. Made once
/// the first window showed, the display took about a second to come up, and
/// the window stayed on the user's screen that long (0.4 to 0.8 s in every
/// bench trial). If no window has come by the time one should have, the
/// display closes again.
pub(crate) fn prepare() {
    // Only a process that hears about launches parks a starting app's
    // windows; elsewhere the display would only sit there.
    if !crate::serves_main_thread() {
        return;
    }
    *lock(&STARTING) += 1;
    thread::spawn(|| {
        let made = bounds();
        // A deadline, not a settle wait: the app's windows are parked by
        // `agents_app_started` as they come, and an empty lane must not stay.
        thread::sleep(FIRST_WINDOW);
        *lock(&STARTING) -= 1;
        if let Ok(bounds) = made {
            close_if_empty(bounds, &[]);
        }
    });
}

/// Apps starting for an agent whose windows the lane is waiting for. While
/// there are any, an empty lane stays: closed when some other app quit, it
/// had to be made again as their windows showed, and they stayed on the
/// user's screen for that second.
static STARTING: Mutex<usize> = Mutex::new(0);

/// Hides an agent's starting app whenever a window of it is on the user's
/// screens, until its windows are in the lane.
///
/// Hiding it once as it launches isn't enough: it can show itself again
/// (LibreOffice did, before it had finished launching, when a hide doesn't
/// stick), and Accessibility, which parks its windows, answers a starting
/// app late (LibreOffice: 0.7 s after its window showed). The window
/// server's list answers at once.
fn keep_out_of_sight(pid: i32) {
    let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else {
        return;
    };
    let started = Instant::now();
    let mut settled: Option<Instant> = None;
    let mut asked: Option<Instant> = None;
    let mut hid: Option<Instant> = None;
    // Until the user switches to it: then it's theirs, and shown where they are.
    while started.elapsed() < FIRST_WINDOW
        && !app.isTerminated()
        && crate::workspace::is_agents(pid)
    {
        // Any Hush process's lane: a window there is out of the user's sight.
        let lane = display::existing().map(display::frame);
        let shown: Vec<bool> = server::windows(Which::OnScreen)
            .iter()
            .filter(|w| w.pid == pid && w.is_document_sized())
            .map(|w| {
                !lane.is_some_and(|bounds| {
                    within(
                        CGPoint {
                            x: w.x + 1.0,
                            y: w.y + 1.0,
                        },
                        bounds,
                    )
                })
            })
            .collect();
        if shown.contains(&true) {
            settled = None;
            // Not asked whether it is hidden: Accessibility answers a busy app
            // late, and `isHidden` read here stayed true while LibreOffice
            // showed its window for 0.9 s. Asked again until it goes; a busy
            // app takes a while to hide (LibreOffice: 0.4 s).
            if !showing(pid) && hid.is_none_or(|at| at.elapsed() >= REHIDE) {
                hid = Some(Instant::now());
                app.hide();
                // In case nothing else is about to park it; not on every
                // hide, for an app that keeps showing itself (BenchLab).
                if asked.is_none_or(|at| at.elapsed() >= Duration::from_millis(500)) {
                    asked = Some(Instant::now());
                    agents_windows_opened(pid);
                }
            }
        } else if !shown.is_empty() {
            // In the lane, and staying there for a while: done.
            let since = *settled.get_or_insert_with(Instant::now);
            if since.elapsed() >= SETTLED {
                return;
            }
        }
        // The polling interval. A window shows for at most about this long;
        // each look at the list costs 0.3 ms, so this uses about 3% of a core
        // for the few seconds an app takes to start.
        thread::sleep(Duration::from_millis(10));
    }
}

/// How often `keep_out_of_sight` asks an app whose window is still on the
/// user's screen to hide.
const REHIDE: Duration = Duration::from_millis(50);

/// How long an agent's starting app's windows stay in the lane before
/// `keep_out_of_sight` stops watching (LibreOffice opens its document a
/// second after its first window).
const SETTLED: Duration = Duration::from_secs(2);

/// Takes the windows an agent's app has now, which it may have opened before
/// Hush started watching it.
pub(crate) fn agents_windows_opened(pid: i32) {
    thread::spawn(move || take_agents(pid, &Element::application(pid).elements("AXWindows")));
}

/// An agent's app has windows at `frames`: any that isn't in the lane goes
/// there now. The app's own word that it opened a window is what usually
/// brings one in (`window_opened`), but it doesn't always come: LibreOffice's
/// Open dialog stayed on the user's screen for whole bench trials. This runs
/// whenever Hush lists the app's windows, which every step does.
pub(crate) fn keep_agents_in(pid: i32, frames: &[Rect]) {
    // Before anything that takes the lane's lock: this runs on every
    // listing, and most are of the user's own apps.
    if !crate::workspace::is_agents(pid) || lock(&HANDED).contains(&pid) {
        return;
    }
    let bounds = in_use();
    let out = |frame: &Rect| {
        let at = CGPoint {
            x: frame.x,
            y: frame.y,
        };
        !bounds.is_some_and(|bounds| within(at, bounds))
    };
    if !frames.iter().any(out) {
        return;
    }
    // One at a time for an app: a window that can't be moved would
    // otherwise start a thread on every listing.
    if !lock(&KEEPING).insert(pid) {
        return;
    }
    thread::spawn(move || {
        take_agents(pid, &Element::application(pid).elements("AXWindows"));
        lock(&KEEPING).remove(&pid);
    });
}

/// How long after a step an agent app's windows are watched for one that
/// opens on the user's screen. LibreOffice's Open dialog came 100 to 200 ms
/// after its key; nothing measured came later than 300 ms.
const AFTER_STEP: Duration = Duration::from_millis(400);

/// Windows of `pid` on the user's screens now: on screen and in no lane.
/// Smaller than a menu item, a window is one of the app's helper surfaces.
fn strays(pid: i32) -> Vec<u32> {
    let lane = display::existing().map(display::frame);
    server::windows(Which::OnScreen)
        .iter()
        .filter(|w| w.pid == pid && w.width >= 40.0 && w.height >= 16.0)
        .filter(|w| {
            let at = CGPoint {
                x: w.x + 1.0,
                y: w.y + 1.0,
            };
            !lane.is_some_and(|bounds| within(at, bounds))
        })
        .map(|w| w.id)
        .collect()
}

/// A step just ran on `pid`: for a moment after it, a window the app opens
/// on the user's screen is moved to the lane as soon as it shows. Listing
/// the app's windows brings one in too (`keep_agents_in`), but only when
/// the next call lists them: the Open dialog showed for 0.2 s that way.
pub(crate) fn watch_after_step(pid: i32) {
    if !crate::workspace::is_agents(pid) || lock(&HANDED).contains(&pid) {
        return;
    }
    // One watcher for an app; a step during its watch makes it last longer.
    let running = lock(&WATCHED)
        .insert(pid, Instant::now() + AFTER_STEP)
        .is_some();
    if running {
        return;
    }
    thread::spawn(move || {
        // A window that can't be moved isn't asked again and again.
        let mut refused: Vec<u32> = Vec::new();
        loop {
            let out: Vec<u32> = strays(pid)
                .into_iter()
                .filter(|id| !refused.contains(id))
                .collect();
            if !out.is_empty() {
                take_agents(pid, &Element::application(pid).elements("AXWindows"));
                refused.extend(strays(pid));
            }
            let mut watched = lock(&WATCHED);
            if watched
                .get(&pid)
                .is_none_or(|until| Instant::now() >= *until)
            {
                watched.remove(&pid);
                return;
            }
            drop(watched);
            // The polling interval: a window shows for about this long. Each
            // look at the window server's list costs 0.3 ms.
            thread::sleep(Duration::from_millis(10));
        }
    });
}

/// Apps being watched after a step, by pid, and until when.
static WATCHED: Mutex<std::collections::BTreeMap<i32, Instant>> =
    Mutex::new(std::collections::BTreeMap::new());

/// Apps with a window an agent handed to the user (`ask`), by pid.
static HANDED: Mutex<std::collections::BTreeSet<i32>> =
    Mutex::new(std::collections::BTreeSet::new());

/// Apps whose stray windows are being brought in (see `keep_agents_in`).
static KEEPING: Mutex<std::collections::BTreeSet<i32>> =
    Mutex::new(std::collections::BTreeSet::new());

/// How long an app Hush opened may take to show its first window (LibreOffice
/// takes about 5 s from launch to its document window).
const FIRST_WINDOW: Duration = Duration::from_secs(15);

/// Moves windows of an agent's app (see `workspace`) into the lane before
/// the user sees much of them. Hiding the app takes effect at once, while
/// the lane display can take a second to come up; parking a hidden app's
/// windows shows them again there, without activating it.
fn take_agents(pid: i32, windows: &[Element]) {
    // One at a time: the launch, each new window and each time the app shows
    // itself start one, and one hiding the app while another shows it in the
    // lane kept its window flickering on the user's screen.
    let _taking = lock(&TAKING);
    let outside: Vec<&Element> = windows
        .iter()
        .filter(|window| !in_use().is_some_and(|bounds| inside(window, bounds)))
        .collect();
    let Some(first) = outside.first() else {
        // Hidden again after it showed itself, with its windows already here:
        // parking shows them again (see `park`).
        if apps::is_hidden(pid)
            && let Some(window) = windows.first()
        {
            let _ = park(pid, window, || {
                Ok(Element::application(pid).elements("AXWindows"))
            });
        }
        return;
    };
    // Hiding never activates anything. Through the app, not Accessibility, so
    // an app slow to answer it is hidden too. Only while the lane has to be
    // made: into a lane that is there, the window moves at once, and hiding
    // the app would take its other windows out of the lane with it.
    if in_use().is_none()
        && let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
    {
        app.hide();
        // `park` shows a hidden app's windows in the lane; asked before the
        // hide took effect, it left the app hidden (LibreOffice then took no
        // keys).
        wait(LIMIT, || apps::is_hidden(pid));
    }
    let _ = park(pid, first, || {
        Ok(Element::application(pid).elements("AXWindows"))
    });
}

/// How long after an app hears it is active the window server may take to
/// put it in front.
const SWITCH: Duration = Duration::from_millis(500);

/// Puts `window` above the other windows in the lane, when it's there.
///
/// Every app's windows go to the same corner of the lane, so they overlap,
/// and macOS drops a drag-and-drop on whatever window is at the drop point:
/// an agent's drag in one app landed in another app's window on top of it.
/// Clicks and keys go to their window directly and don't need this. Raising
/// a window orders it front without activating its app; a window outside the
/// lane is left alone, since raising it would put it over the user's.
pub(crate) fn to_top(window: &Element) -> Result<()> {
    let Some(bounds) = state()?.as_ref().map(|lane| lane.bounds) else {
        return Ok(());
    };
    if inside(window, bounds) {
        act::perform_action(window, "AXRaise")?;
    }
    Ok(())
}

/// `pid` quit: its parked windows are gone, and when nothing else is in
/// the lane, the display goes too. Without this, the lane outlived the
/// agent's apps until the host ended, and macOS doesn't answer Hot Corners
/// while a virtual display is attached (#206).
pub(crate) fn app_quit(pid: i32) {
    let bounds = {
        let Ok(mut lane) = state() else { return };
        let Some(lane) = lane.as_mut() else { return };
        lane.parked.retain(|p| p.pid != pid);
        lane.hidden.retain(|&p| p != pid);
        lane.bounds
    };
    // Off the main thread: closing waits for the window server.
    thread::spawn(move || close_if_empty(bounds, &[]));
}

/// Sends every window back before the display goes away with the process.
pub(crate) fn release() {
    let _ = send_back(|_| true);
}

/// Moves the picked parked windows back, forgets the ones that left the
/// lane, and hides again each hidden app whose windows are all back.
pub(super) fn send_back(pick: impl Fn(&Parked) -> bool) -> Result<()> {
    let (going, bounds) = match state()?.as_mut() {
        Some(lane) => {
            let going = lane
                .parked
                .iter()
                .filter(|p| pick(p))
                .cloned()
                .collect::<Vec<_>>();
            lane.leaving.extend(going.iter().map(|p| p.window.clone()));
            (going, lane.bounds)
        }
        None => return Ok(()),
    };
    for parked in &going {
        // One the user or its app already moved out stays where it is now.
        if inside(&parked.window, bounds) {
            let _ = set_position(&parked.window, parked.from);
        }
    }
    let all_out = wait(LIMIT, || going.iter().all(|p| !inside(&p.window, bounds)));
    let out: Vec<&Parked> = going
        .iter()
        .filter(|p| !inside(&p.window, bounds))
        .collect();
    let rehide = {
        let mut lane = state()?;
        let Some(lane) = lane.as_mut() else {
            return Ok(());
        };
        lane.parked
            .retain(|kept| !out.iter().any(|p| p.window == kept.window));
        lane.leaving
            .retain(|window| !going.iter().any(|p| &p.window == window));
        let parked = &lane.parked;
        let (done, waiting) = lane
            .hidden
            .iter()
            .partition::<Vec<i32>, _>(|&&pid| !parked.iter().any(|p| p.pid == pid));
        lane.hidden = waiting;
        done
    };
    let left: Vec<u32> = out
        .iter()
        .filter_map(|p| private::window_id(&p.window))
        .collect();
    for pid in rehide {
        // Hiding never activates anything.
        let _ = act::set_bool(&Element::application(pid), "AXHidden", true);
    }
    close_if_empty(bounds, &left);
    if all_out {
        Ok(())
    } else {
        Err(Error::Failed(
            "the app kept its window in the lane; it stays parked".into(),
        ))
    }
}

/// Moves whichever of `windows` are in the lane onto the main display.
pub(super) fn evict(windows: &[Element], bounds: Rect) -> Result<()> {
    let main = display::main();
    let stuck: Vec<&Element> = windows.iter().filter(|w| inside(w, bounds)).collect();
    for window in &stuck {
        if let Some(at) = position(window) {
            let _ = set_position(window, onto(at, bounds, main));
        }
    }
    let out = wait(LIMIT, || stuck.iter().all(|w| !inside(w, bounds)));
    let left: Vec<u32> = stuck.iter().filter_map(|w| private::window_id(w)).collect();
    close_if_empty(bounds, &left);
    if out {
        Ok(())
    } else {
        Err(Error::Failed("the app kept its window in the lane".into()))
    }
}

/// The lane's frame in global screen coordinates (top-left origin), made
/// on first use.
///
/// Every Hush process makes its own display. One that used another's lost
/// its lane when that process ended: macOS moved the windows onto the
/// user's screen, and they stayed there. The frame is read each time,
/// because the display moves when the user plugs in or arranges a monitor.
pub(super) fn bounds() -> Result<Rect> {
    let mut lane = state()?;
    let lost = match lane.as_mut() {
        Some(made) if display::online(made.id) => {
            made.bounds = display::frame(made.id);
            return Ok(made.bounds);
        }
        Some(_) => lane.take(),
        None => None,
    };
    let mut fresh = match make() {
        Ok(fresh) => fresh,
        Err(error) => {
            // Kept, so the next call tries again and the windows can still
            // go back where they were.
            *lane = lost;
            return Err(error);
        }
    };
    let bounds = fresh.bounds;
    let Some(mut lost) = lost else {
        *lane = Some(fresh);
        return Ok(bounds);
    };
    // Its display went away (its process ended): macOS moved the parked
    // windows onto the user's screens. They come back to a new display.
    if let Some(guard) = lost.guard.take() {
        guard.stop();
    }
    let windows: Vec<Element> = lost.parked.iter().map(|p| p.window.clone()).collect();
    fresh.parked = std::mem::take(&mut lost.parked);
    fresh.hidden = std::mem::take(&mut lost.hidden);
    *lane = Some(fresh);
    drop(lane);
    for (i, window) in windows.iter().enumerate() {
        let step = 30.0 * i as f64;
        let _ = set_position(
            window,
            CGPoint {
                x: bounds.x + 40.0 + step,
                y: bounds.y + 40.0 + step,
            },
        );
    }
    Ok(bounds)
}

/// A new lane display, with its guard.
fn make() -> Result<Lane> {
    let (display, id) = match helper::program() {
        Some(program) => {
            let (helper, id) = helper::start(&program)?;
            (Owned::Helper { _process: helper }, id)
        }
        None => {
            let (display, id) = display::create()?;
            display::place(id)?;
            (Owned::Here { _display: display }, id)
        }
    };
    Ok(Lane {
        _display: display,
        // The process that made the display guards it, for as long as the
        // display lives.
        guard: guard::start(id),
        id,
        bounds: display::frame(id),
        parked: Vec::new(),
        hidden: Vec::new(),
        leaving: Vec::new(),
    })
}

/// A window of a watched app moved. When this process's lane display has
/// gone, that is macOS moving the lane's windows onto the user's screens:
/// they go back to a new lane at once, on a thread of their own, since
/// making a display takes about a second.
///
/// A window parked for an agent's app that something moved out of the lane
/// goes back in, until the user switches to that app: Doorman pulls the
/// windows of apps an agent launched back for a moment, and an app may
/// restore a window to where it last was (LibreOffice did, behind its Tip
/// of the Day), and either left it on the user's screen.
pub(crate) fn window_moved(pid: i32, window: &Element) {
    let gone =
        state().is_ok_and(|lane| lane.as_ref().is_some_and(|lane| !display::online(lane.id)));
    if gone {
        if !RECOVERING.swap(true, std::sync::atomic::Ordering::SeqCst) {
            thread::spawn(|| {
                let _ = bounds();
                RECOVERING.store(false, std::sync::atomic::Ordering::SeqCst);
            });
        }
        return;
    }
    if !crate::workspace::is_agents(pid) {
        return;
    }
    let bounds = state().ok().and_then(|lane| {
        lane.as_ref()
            .filter(|lane| {
                lane.parked.iter().any(|p| &p.window == window) && !lane.leaving.contains(window)
            })
            .map(|lane| lane.bounds)
    });
    let Some(bounds) = bounds else { return };
    if inside(window, bounds) {
        return;
    }
    // Off the observer thread: a busy app answers slowly.
    let window = window.clone();
    thread::spawn(move || {
        let _ = set_position(
            &window,
            CGPoint {
                x: bounds.x + 40.0,
                y: bounds.y + 40.0,
            },
        );
    });
}

static RECOVERING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Removes the lane when nothing is parked and no window of any app is in
/// it: one an app put back where it last was.
///
/// `left` are windows that just went back. The window server reports a
/// window's new place a moment after Accessibility does, and macOS moves
/// whatever it still thinks is on a display that goes away, so the lane
/// waits until the server has them elsewhere too.
fn close_if_empty(bounds: Rect, left: &[u32]) {
    let empty = |lane: &Option<Lane>| {
        *lock(&STARTING) == 0
            && lane
                .as_ref()
                .is_some_and(|lane| lane.parked.is_empty() && lane.hidden.is_empty())
    };
    if !state().is_ok_and(|lane| empty(&lane)) {
        return;
    }
    wait(LIMIT, || {
        !occupants(bounds).iter().any(|id| left.contains(id))
    });
    let Ok(mut lane) = state() else { return };
    if !empty(&lane) || !occupants(bounds).is_empty() {
        return;
    }
    if let Some(mut closing) = lane.take()
        && let Some(guard) = closing.guard.take()
    {
        guard.stop();
    }
}

/// The windows of any app that the window server has on the lane display.
fn occupants(bounds: Rect) -> Vec<u32> {
    server::windows(Which::OnScreen)
        .into_iter()
        .filter(|w| {
            w.is_document_sized()
                && within(
                    CGPoint {
                        x: w.x + 1.0,
                        y: w.y + 1.0,
                    },
                    bounds,
                )
        })
        .map(|w| w.id)
        .collect()
}

/// The lane `bounds()` returned, unless it was removed since (an empty lane
/// closes when another thread sends its last window back).
pub(super) fn made(lane: &mut Option<Lane>, bounds: Rect) -> Result<&mut Lane> {
    match lane {
        Some(lane) if lane.bounds == bounds => Ok(lane),
        _ => Err(Error::Failed(
            "the lane closed while the window was on its way; run lane again".into(),
        )),
    }
}

/// The lane's frame when this or another Hush process made it, without
/// making one.
pub(super) fn in_use() -> Option<Rect> {
    if state().ok()?.is_some() {
        return bounds().ok();
    }
    display::existing().map(display::frame)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) fn state() -> Result<MutexGuard<'static, Option<Lane>>> {
    LANE.lock().map_err(|_| Error::Failed("lane lock".into()))
}

pub(super) fn wait(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(POLL);
    }
    true
}
