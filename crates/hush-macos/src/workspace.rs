//! App launches and switches, for every app on the machine.
//!
//! The per-app accessibility observers (see `watch`) only cover apps Hush
//! has listed. An app the user opens later, or quits and opens again, is a
//! new process none of them watch, so its window could reopen in the lane
//! (where the app last saved it) and stay there. NSWorkspace reports every
//! launch and every real switch, whichever app it is.
//!
//! The same reports say which apps are the user's: the ones running when
//! Hush started and the ones the user has switched to since. An app an
//! agent launched in the background is neither until the user goes to it,
//! even when it activates itself while the user is away.
//!
//! An app Hush opened for an agent is the agent's. Some (LibreOffice,
//! Chrome) activate themselves once they have launched, which would send
//! the user's typing to them; when one does and the user didn't click or
//! switch to it, Hush puts the user's app back in front at once. That is
//! the one activation Hush makes, and it only undoes one the user didn't.
//!
//! NSWorkspace posts these on the main run loop only, so they arrive in the
//! host, whose main thread runs it (`crate::serve_main_thread`). A process
//! that doesn't run it still has the accessibility observers.

use std::ptr::NonNull;
use std::sync::{Mutex, PoisonError};

use block2::RcBlock;
use std::time::{Duration, Instant};

use hush_core::AppInfo;
use objc2_app_kit::{
    NSApplicationActivationOptions, NSRunningApplication, NSWorkspace, NSWorkspaceApplicationKey,
    NSWorkspaceDidActivateApplicationNotification, NSWorkspaceDidLaunchApplicationNotification,
    NSWorkspaceDidTerminateApplicationNotification,
};
use objc2_core_graphics::{CGEvent, CGEventSource, CGEventSourceStateID, CGEventType};
use objc2_foundation::{NSNotification, NSString};

/// Calls `launched` with the pid of each app that finishes launching, and
/// tells the lane about each app the user switches to, for as long as the
/// process runs.
pub(crate) fn observe(launched: impl Fn(i32) + Send + Sync + 'static) {
    // NSWorkspace's own list goes stale without the main run loop; the
    // process list is always current.
    let running = crate::apps::running();
    lock().extend(
        running
            .iter()
            .filter_map(|app| app.pid)
            .map(|pid| pid as i32),
    );
    *guard(&USER_FRONT) = crate::private::front_pid();
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let on_launch = RcBlock::new(move |note: NonNull<NSNotification>| {
        if let Some(app) = running_app(note) {
            let pid = app.processIdentifier();
            claim_if_expected(&app);
            launched(pid);
            if is_agents(pid) {
                crate::lane::agents_app_started(pid);
            }
        }
    });
    let on_switch = RcBlock::new(|note: NonNull<NSNotification>| {
        let Some(app) = running_app(note) else { return };
        let pid = app.processIdentifier();
        claim_if_expected(&app);
        if guard(&AGENTS).contains(&pid) {
            if user_switched_here(pid) {
                guard(&AGENTS).retain(|&p| p != pid);
                users_switched_to(pid);
            } else if crate::private::front_pid() == Some(pid) {
                // Unless the app's own Accessibility event gave it back already
                // (`agents_app_activated`): a second round would hand the keys
                // to the user's earlier apps again, 20 to 80 ms later.
                give_back();
            }
            return;
        }
        set_user_front(pid);
        // An app can activate itself (LibreOffice and some Electron apps do as they open); only
        // a switch the user made makes it theirs or calls its windows back from the lane.
        if user_was_active() {
            users_switched_to(pid);
        }
    });
    let on_quit = RcBlock::new(|note: NonNull<NSNotification>| {
        let Some(app) = running_app(note) else { return };
        let pid = app.processIdentifier();
        guard(&AGENTS).retain(|&p| p != pid);
        crate::lane::app_quit(pid);
    });
    // SAFETY: the names are AppKit's constants, no object filter is given,
    // and the blocks are `Send + Sync`, as a nil queue (the posting
    // thread) needs. The observer tokens are kept by the center for as long
    // as the process.
    unsafe {
        let _ = center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceDidLaunchApplicationNotification),
            None,
            None,
            &on_launch,
        );
        let _ = center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceDidActivateApplicationNotification),
            None,
            None,
            &on_switch,
        );
        let _ = center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceDidTerminateApplicationNotification),
            None,
            None,
            &on_quit,
        );
    }
}

fn users_switched_to(pid: i32) {
    set_user_front(pid);
    let mut users = lock();
    if !users.contains(&pid) {
        users.push(pid);
    }
    drop(users);
    crate::lane::user_switched_to(pid);
}

/// Apps Hush is opening for an agent, until each one's process appears:
/// the bundle path, bundle id or name it was opened by, and when.
static EXPECTED: Mutex<Vec<(AppInfo, Instant)>> = Mutex::new(Vec::new());

/// The processes of apps Hush opened for an agent, until the user switches to one.
static AGENTS: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// The app the user last had in front, which gets it back when an agent's app takes it.
static USER_FRONT: Mutex<Option<i32>> = Mutex::new(None);

/// The user's apps before that one, most recent first: where Cmd-Tab should
/// take them next.
static USER_BEFORE: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// How many of the user's earlier apps keep their place ahead of an agent's
/// app in the app order.
const KEPT_AHEAD: usize = 3;

fn set_user_front(pid: i32) {
    let mut front = guard(&USER_FRONT);
    if *front != Some(pid) {
        let mut before = guard(&USER_BEFORE);
        before.retain(|&p| p != pid);
        if let Some(old) = *front {
            before.retain(|&p| p != old);
            before.insert(0, old);
        }
        before.truncate(KEPT_AHEAD);
        *front = Some(pid);
    }
}

/// How long an app Hush opened may take to start its process.
const EXPECT_LIMIT: Duration = Duration::from_secs(60);

/// Marks the next process of `app` as an agent's. Called just before Hush opens it.
pub(crate) fn expect_agents(app: &AppInfo) {
    let mut expected = guard(&EXPECTED);
    expected.retain(|(_, at)| at.elapsed() < EXPECT_LIMIT);
    expected.push((app.clone(), Instant::now()));
}

fn claim_if_expected(app: &NSRunningApplication) {
    let pid = app.processIdentifier();
    if lock().contains(&pid) || guard(&AGENTS).contains(&pid) {
        return;
    }
    let path = app
        .bundleURL()
        .and_then(|url| url.path())
        .map(|p| p.to_string());
    let id = app.bundleIdentifier().map(|id| id.to_string());
    let name = app.localizedName().map(|n| n.to_string());
    let mut expected = guard(&EXPECTED);
    let Some(at) = expected.iter().position(|(wanted, opened)| {
        opened.elapsed() < EXPECT_LIMIT
            && match (&wanted.path, &wanted.id) {
                (Some(want), _) => path.as_deref().is_some_and(|p| same_path(p, want)),
                (None, Some(want)) => id.as_deref() == Some(want),
                (None, None) => name.as_deref() == Some(wanted.name.as_str()),
            }
    }) else {
        return;
    };
    expected.remove(at);
    drop(expected);
    guard(&AGENTS).push(pid);
    // Out of sight from the start, even while it doesn't answer Accessibility (GnuCash's
    // first dialogs); the lane shows its windows again where the user can't see them.
    // Hiding never activates anything.
    app.hide();
}

fn same_path(a: &str, b: &str) -> bool {
    let real = |p: &str| std::fs::canonicalize(p).unwrap_or_else(|_| p.into());
    real(a.trim_end_matches('/')) == real(b.trim_end_matches('/'))
}

/// An agent's app `pid` says it became active (its own Accessibility event,
/// on the observer thread). Unless the user just switched to it, the user's
/// app goes back in front at once. NSWorkspace reports the same switch later,
/// on the main run loop: GnuCash held the front for 20 to 80 ms that way each
/// time it opened a dialog (GTK activates its app to show one).
pub(crate) fn agents_app_activated(pid: i32) {
    if is_agents(pid) && !user_switched_here(pid) {
        give_back();
    }
}

/// Puts the user's app back in front after an agent's app took it.
///
/// Taking the front, even for a few milliseconds, put the agent's app right
/// behind the user's in the app order, where Cmd-Tab goes: the user's next
/// Cmd-Tab landed on it, Hush gave the front back, and the user couldn't
/// reach their previous app (GnuCash and LibreOffice in the bench, while the
/// user switched between Aside and Discord). So the user's earlier apps are
/// made active first, oldest first and without bringing their windows
/// forward, which puts them back ahead of it. About 2 ms each.
fn give_back() {
    let Some(front) = *guard(&USER_FRONT) else {
        return;
    };
    let mut before = guard(&USER_BEFORE).clone();
    // The user may not have switched apps since Hush started: the apps of the
    // frontmost windows on their screens fill in.
    if before.len() < KEPT_AHEAD {
        for window in crate::server::windows(crate::server::Which::OnScreen) {
            if before.len() >= KEPT_AHEAD {
                break;
            }
            if window.is_document_sized() && window.pid != front && !before.contains(&window.pid) {
                before.push(window.pid);
            }
        }
    }
    for &pid in before.iter().rev() {
        if pid != front
            && !is_agents(pid)
            && is_users(pid)
            && NSRunningApplication::runningApplicationWithProcessIdentifier(pid).is_some()
        {
            crate::private::activate_without_windows(pid);
        }
    }
    if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(front) {
        app.activateWithOptions(NSApplicationActivationOptions::empty());
    }
}

/// How recently a click must have come for a switch to an agent's app to be the user's. A
/// click on its window or Dock icon switches within a few hundred milliseconds.
const SWITCH_GESTURE: f64 = 1.0;

/// Whether the user just clicked `pid`'s window or the Dock, as switching to an agent's app
/// takes. A click in the user's own app at the same moment doesn't count (in one bench trial
/// it handed the agent's app, and its window, to the user). Keys don't count either: the event
/// source can't tell Cmd-Tab from Shift pressed while typing, and an app taking the user's
/// typing is worse than one Cmd-Tab that needs a click instead.
fn user_switched_here(pid: i32) -> bool {
    // kCGEventLeftMouseDown, kCGEventRightMouseDown, kCGEventOtherMouseDown.
    let clicked = [1, 3, 25].into_iter().any(|kind| {
        CGEventSource::seconds_since_last_event_type(
            CGEventSourceStateID::HIDSystemState,
            CGEventType(kind),
        ) < SWITCH_GESTURE
    });
    if !clicked {
        return false;
    }
    let Some(at) = CGEvent::new(None).map(|event| CGEvent::location(Some(&event))) else {
        return false;
    };
    let dock = NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(
        "com.apple.dock",
    ))
    .firstObject()
    .map(|dock| dock.processIdentifier());
    crate::server::owner_at(at.x, at.y).is_some_and(|owner| owner == pid || Some(owner) == dock)
}

/// How recently the user must have pressed a key, clicked or moved the pointer for an app
/// switch to be theirs. A person switches with the keyboard or pointer, and an app they open
/// from the Dock or Finder activates once it has launched, a few seconds later (LibreOffice
/// takes about 3 s). An agent's app that activates itself while the user is idle isn't theirs.
const SWITCH_INPUT: f64 = 10.0;

/// Whether the person at the Mac used the keyboard, mouse or trackpad in the last
/// `SWITCH_INPUT` seconds. Only hardware input counts, not events programs post.
fn user_was_active() -> bool {
    // kCGAnyInputEventType: every kind of input event.
    let any = CGEventType(u32::MAX);
    CGEventSource::seconds_since_last_event_type(CGEventSourceStateID::HIDSystemState, any)
        < SWITCH_INPUT
}

fn running_app(note: NonNull<NSNotification>) -> Option<objc2::rc::Retained<NSRunningApplication>> {
    // SAFETY: the center passes a live notification for the block's call.
    let info = unsafe { note.as_ref() }.userInfo()?;
    // SAFETY: AppKit's key, whose value is the NSRunningApplication.
    let app = info.objectForKey(unsafe { NSWorkspaceApplicationKey })?;
    app.downcast::<NSRunningApplication>().ok()
}

/// Whether `pid` is an app Hush opened for an agent that the user hasn't switched to.
pub(crate) fn is_agents(pid: i32) -> bool {
    guard(&AGENTS).contains(&pid)
}

/// Whether `pid` is one of the user's apps (see the module comment). In a
/// process that doesn't run the main run loop, only the apps that were
/// running when it started are.
pub(crate) fn is_users(pid: i32) -> bool {
    lock().contains(&pid)
}

/// The user's apps. Pids are only added, at most one per app the user
/// opens, and a reused pid belongs to a process that started later, which
/// the user opened or switched to as well, or an agent did, rarely.
static USERS: Mutex<Vec<i32>> = Mutex::new(Vec::new());

fn lock() -> std::sync::MutexGuard<'static, Vec<i32>> {
    guard(&USERS)
}

fn guard<T>(mutex: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
