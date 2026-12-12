//! Counting each app's accessibility events, which is how Hush knows when an
//! app has finished reacting (see `hush_core::settle`).
//!
//! One background thread runs a Core Foundation run loop holding one
//! AXObserver per watched app. The callback only bumps a counter, so it never
//! slows the app or the run loop down.
//!
//! Every app Hush lists also gets a light observer for new windows and
//! activation only. A window that opens on another Space never shows up in
//! `AXWindows` (see `windows`), but its creation notification carries its
//! element, and receiving it gives the window an element id that later
//! token lookups find. When the user switches to an app, its windows are on
//! the current Space for a while, so they are read then for the same
//! reason: once the user moves on, they can still be reached.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use hush_core::Activity;
use objc2_application_services::{AXError, AXObserver, AXUIElement};
use objc2_core_foundation::{
    CFRetained, CFRunLoop, CFRunLoopRunResult, CFString, kCFRunLoopDefaultMode,
};

use crate::ax::Element;
use crate::cf;

/// Notifications that mean "the UI changed". Registered on the application
/// element, they cover every element of the app.
const NOTIFICATIONS: [&str; 17] = [
    "AXValueChanged",
    "AXUIElementDestroyed",
    "AXCreated",
    "AXFocusedUIElementChanged",
    "AXFocusedWindowChanged",
    "AXSelectedChildrenChanged",
    "AXSelectedTextChanged",
    "AXSelectedRowsChanged",
    "AXRowCountChanged",
    "AXTitleChanged",
    "AXLayoutChanged",
    "AXWindowCreated",
    "AXMenuOpened",
    "AXMenuClosed",
    "AXResized",
    "AXLoadComplete",
    "AXLiveRegionChanged",
];

type Counts = Mutex<HashMap<i32, Activity>>;
type Created = Mutex<HashMap<i32, Vec<Element>>>;

/// What one observer's callback does with its notifications.
enum Counter {
    /// Counts every notification for the settle wait.
    Activity { pid: i32, counts: Arc<Counts> },
    /// Keeps the element of each window the app creates.
    Windows { pid: i32, created: Arc<Created> },
}

/// The run loop handle, which is safe to use from any thread for adding
/// sources and waking it.
struct Loop(CFRetained<CFRunLoop>);

// SAFETY: CFRunLoopAddSource and CFRunLoopWakeUp are documented thread-safe.
unsafe impl Send for Loop {}
// SAFETY: as above; the handle is only used for those two calls.
unsafe impl Sync for Loop {}

/// An observer held only to keep it registered; its callbacks run on the
/// event thread's run loop.
struct Kept(#[allow(dead_code)] CFRetained<AXObserver>);

// SAFETY: a kept observer is never called, only released on drop, and
// CFRelease is thread-safe.
unsafe impl Send for Kept {}

pub(crate) struct Watcher {
    counts: Arc<Counts>,
    created: Arc<Created>,
    run_loop: Loop,
    thread: Thread,
    /// Observers stay alive (and registered) for as long as the watcher.
    observers: Mutex<HashMap<i32, Kept>>,
    /// Apps whose window observer was asked for. Registering one is a round
    /// trip to the app that blocks for the messaging timeout when the app
    /// is busy, so it happens on the registrar thread, never in a call.
    window_watched: Arc<Mutex<HashSet<i32>>>,
    registrar: mpsc::Sender<i32>,
}

impl std::fmt::Debug for Watcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watcher").finish_non_exhaustive()
    }
}

impl Watcher {
    pub(crate) fn start() -> Watcher {
        let (sender, receiver) = mpsc::channel();
        let handle = thread::Builder::new()
            .name("hush-ax-events".into())
            .spawn(move || {
                let current = CFRunLoop::current().expect("every thread has a run loop");
                let _ = sender.send(Loop(current));
                loop {
                    // SAFETY: the default mode constant is always set.
                    let mode = unsafe { kCFRunLoopDefaultMode };
                    let result = CFRunLoop::run_in_mode(mode, 3600.0, false);
                    // With no observer added yet the loop returns at once;
                    // wait for `watch` to unpark the thread.
                    if result == CFRunLoopRunResult::Finished {
                        thread::park_timeout(Duration::from_secs(1));
                    }
                }
            })
            .expect("spawn the accessibility event thread");
        let run_loop = receiver.recv().expect("event thread starts");
        let created: Arc<Created> = Arc::default();
        let registrar = registrar(
            Loop(run_loop.0.clone()),
            handle.thread().clone(),
            Arc::clone(&created),
        );
        let window_watched: Arc<Mutex<HashSet<i32>>> = Arc::default();
        {
            // Apps launched from now on are watched from the start, so a
            // window one reopens in the lane is caught (see `workspace`).
            let watched = Arc::clone(&window_watched);
            let registrar = registrar.clone();
            crate::workspace::observe(move |pid| watch_windows(&watched, &registrar, pid));
        }
        Watcher {
            counts: Arc::default(),
            created,
            run_loop,
            thread: handle.thread().clone(),
            observers: Mutex::default(),
            window_watched,
            registrar,
        }
    }

    /// Starts counting events for `pid` if it isn't counted yet.
    pub(crate) fn watch(&self, pid: i32) {
        if self
            .observers
            .lock()
            .expect("observer lock")
            .contains_key(&pid)
        {
            return;
        }
        // Registering is a round trip to the app, which a busy app makes
        // slow, so it happens outside the lock other sessions need.
        let counter = Counter::Activity {
            pid,
            counts: Arc::clone(&self.counts),
        };
        let Some(observer) = self.observe(pid, &NOTIFICATIONS, counter) else {
            return;
        };
        let mut observers = self.observers.lock().expect("observer lock");
        if observers.contains_key(&pid) {
            // Another session registered it first; this one goes.
            return;
        }
        self.counts
            .lock()
            .expect("counts lock")
            .entry(pid)
            .or_default();
        observers.insert(pid, Kept(observer));
    }

    /// Starts keeping the windows `pid` creates, without waiting for it.
    pub(crate) fn watch_windows(&self, pid: i32) {
        watch_windows(&self.window_watched, &self.registrar, pid);
    }

    /// The windows `pid` created since the last call.
    pub(crate) fn take_created(&self, pid: i32) -> Vec<Element> {
        self.created
            .lock()
            .expect("created lock")
            .remove(&pid)
            .unwrap_or_default()
    }

    pub(crate) fn activity(&self, pid: i32) -> Activity {
        self.counts
            .lock()
            .expect("counts lock")
            .get(&pid)
            .copied()
            .unwrap_or_default()
    }

    fn observe(
        &self,
        pid: i32,
        notifications: &[&str],
        counter: Counter,
    ) -> Option<CFRetained<AXObserver>> {
        observe(&self.run_loop, &self.thread, pid, notifications, counter)
    }
}

fn watch_windows(watched: &Mutex<HashSet<i32>>, registrar: &mpsc::Sender<i32>, pid: i32) {
    if watched.lock().expect("watched lock").insert(pid) {
        let _ = registrar.send(pid);
    }
}

/// Registers window observers one app at a time, in the order asked. The
/// observers live on this thread for as long as the process.
fn registrar(run_loop: Loop, thread: Thread, created: Arc<Created>) -> mpsc::Sender<i32> {
    let (sender, receiver) = mpsc::channel::<i32>();
    thread::Builder::new()
        .name("hush-window-observers".into())
        .spawn(move || {
            let mut observers = Vec::new();
            for pid in receiver {
                let counter = Counter::Windows {
                    pid,
                    created: Arc::clone(&created),
                };
                let notifications = ["AXWindowCreated", "AXApplicationActivated", "AXWindowMoved"];
                if let Some(observer) = observe(&run_loop, &thread, pid, &notifications, counter) {
                    observers.push(observer);
                }
                // Registering can take seconds while an app is still launching (Electron), and
                // a window an agent's app opened meanwhile would stay on the user's screen.
                if crate::workspace::is_agents(pid) {
                    crate::lane::agents_windows_opened(pid);
                }
            }
        })
        .expect("spawn the window observer thread");
    sender
}

fn observe(
    run_loop: &Loop,
    thread: &Thread,
    pid: i32,
    notifications: &[&str],
    counter: Counter,
) -> Option<CFRetained<AXObserver>> {
    {
        let mut raw: *mut AXObserver = ptr::null_mut();
        // SAFETY: valid callback and out-pointer.
        let status = unsafe { AXObserver::create(pid, Some(callback), NonNull::from(&mut raw)) };
        let raw = NonNull::new(raw).filter(|_| status == AXError::Success)?;
        // SAFETY: AXObserverCreate follows the create rule.
        let observer = unsafe { CFRetained::from_raw(raw) };

        // The counter lives as long as the process: at most two per app.
        let counter = Box::into_raw(Box::new(counter));
        let app = Element::application(pid);
        for name in notifications {
            let notification: CFRetained<CFString> = cf::cfstr(name);
            // SAFETY: observer and element are live; `counter` outlives them.
            let _ = unsafe { observer.add_notification(app.raw(), &notification, counter.cast()) };
        }
        // SAFETY: getting the source of a live observer.
        let source = unsafe { observer.run_loop_source() };
        // SAFETY: the default mode constant is always set.
        run_loop
            .0
            .add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
        run_loop.0.wake_up();
        thread.unpark();
        Some(observer)
    }
}

unsafe extern "C-unwind" fn callback(
    _observer: NonNull<AXObserver>,
    element: NonNull<AXUIElement>,
    notification: NonNull<CFString>,
    refcon: *mut c_void,
) {
    // SAFETY: refcon is the leaked `Counter` registered with this observer.
    match unsafe { &*refcon.cast::<Counter>() } {
        Counter::Activity { pid, counts } => {
            if let Ok(mut counts) = counts.lock() {
                let activity = counts.entry(*pid).or_default();
                activity.events += 1;
                activity.last = Some(Instant::now());
            }
        }
        Counter::Windows { pid, created } => {
            // SAFETY: both are live for the callback; retaining the element
            // keeps it past the call.
            let (element, notification) =
                unsafe { (CFRetained::retain(element), notification.as_ref()) };
            let notification = notification.to_string();
            if notification == "AXWindowMoved" {
                crate::lane::window_moved(*pid, &Element::from_raw(element));
                return;
            }
            let found = if notification == "AXApplicationActivated" {
                // First: everything after it may wait on the app.
                crate::workspace::agents_app_activated(*pid);
                crate::lane::user_switched_to(*pid);
                // The element is the app; its windows are on screen now.
                Element::from_raw(element).elements("AXWindows")
            } else {
                let window = Element::from_raw(element);
                crate::lane::window_opened(*pid, &window);
                vec![window]
            };
            if let Ok(mut created) = created.lock() {
                let windows = created.entry(*pid).or_default();
                windows.extend(found);
                // Bounded for an app nobody asks about: the oldest go first.
                let excess = windows.len().saturating_sub(64);
                windows.drain(..excess);
            }
        }
    }
}
