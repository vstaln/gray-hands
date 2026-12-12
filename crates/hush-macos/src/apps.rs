//! Running and installed apps.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use hush_core::AppInfo;
use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication};

use crate::server::{self, Which};

/// Apps with a user interface that are running now.
///
/// NSWorkspace's list only refreshes on a main run loop, which a CLI or MCP
/// server doesn't run, so an app launched after Hush started would never
/// appear. The process list is always current; each new pid is asked once
/// whether it is a regular app, and the answer is kept until the pid ends.
pub(crate) fn running() -> Vec<AppInfo> {
    let frontmost = frontmost_pid();
    let pids = all_pids();
    let mut known = KNOWN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    known.retain(|pid, _| pids.contains(pid));
    let mut apps = Vec::new();
    let now = Instant::now();
    for pid in pids {
        let entry = known.entry(pid).or_insert_with(|| Seen::ask(pid, now));
        // A process that just started may not have declared itself an app
        // yet (it does so as it finishes launching), so "not an app" is
        // only trusted after a few seconds.
        if entry.app.is_none() && entry.bundled && now.duration_since(entry.first) < SETTLING {
            *entry = Seen {
                first: entry.first,
                ..Seen::ask(pid, now)
            };
        }
        if let Some(app) = &entry.app {
            let mut app = app.clone();
            app.frontmost = frontmost == Some(pid);
            apps.push(app);
        }
    }
    apps.sort_by_key(|app| (!app.frontmost, app.name.to_lowercase()));
    apps
}

/// What each pid seen so far is: a regular app, or not one.
static KNOWN: Mutex<BTreeMap<i32, Seen>> = Mutex::new(BTreeMap::new());

/// How long after first sight a bundled process is asked again.
const SETTLING: Duration = Duration::from_secs(5);

struct Seen {
    first: Instant,
    bundled: bool,
    app: Option<AppInfo>,
}

impl Seen {
    fn ask(pid: i32, now: Instant) -> Seen {
        // Only processes inside an app bundle can be regular apps; the path
        // check is one syscall, the AppKit lookup is not.
        let bundled = in_app_bundle(pid);
        let app = bundled
            .then(|| NSRunningApplication::runningApplicationWithProcessIdentifier(pid))
            .flatten()
            .filter(|app| app.activationPolicy() == NSApplicationActivationPolicy::Regular)
            .map(|app| describe(&app));
        Seen {
            first: now,
            bundled,
            app,
        }
    }
}

fn in_app_bundle(pid: i32) -> bool {
    let mut buffer = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is PROC_PIDPATHINFO_MAXSIZE bytes, as required.
    let length =
        unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    // `/Contents/MacOS/`, not `.app/Contents/MacOS/`: some apps run from a
    // code-signing clone named `Name.app.bundle`.
    length > 0
        && buffer[..length as usize]
            .windows(16)
            .any(|w| w == b"/Contents/MacOS/")
}

fn all_pids() -> Vec<i32> {
    // SAFETY: a null buffer asks for the count; the second call fills at
    // most `capacity` pids and returns how many it wrote.
    unsafe {
        let count = libc::proc_listallpids(std::ptr::null_mut(), 0).max(0) as usize;
        let mut pids = vec![0i32; count + 64];
        let bytes = (pids.len() * size_of::<i32>()) as libc::c_int;
        let written = libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes).max(0) as usize;
        pids.truncate(written.min(pids.len()));
        pids.retain(|&pid| pid > 0);
        pids
    }
}

/// Installed apps whose name contains `query`, from the standard folders.
pub(crate) fn installed(query: &str) -> Vec<AppInfo> {
    let query = query.to_lowercase();
    let home = std::env::var("HOME").unwrap_or_default();
    let folders = [
        "/Applications".to_owned(),
        "/Applications/Utilities".to_owned(),
        "/System/Applications".to_owned(),
        "/System/Applications/Utilities".to_owned(),
        format!("{home}/Applications"),
    ];
    let mut apps = Vec::new();
    for folder in &folders {
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "app")
                && let Some(name) = path.file_stem().and_then(|n| n.to_str())
                && name.to_lowercase().contains(&query)
            {
                apps.push(AppInfo {
                    name: name.to_owned(),
                    pid: None,
                    id: bundle_id(&path),
                    path: path.to_str().map(str::to_owned),
                    frontmost: false,
                });
            }
        }
    }
    apps.sort_by(|a, b| a.name.cmp(&b.name));
    apps.dedup_by(|a, b| a.path == b.path);
    apps
}

/// The app the user is in: the window server's front process, the one they
/// switched to. The topmost window can belong to another app (one that
/// ordered a window front without activating, or one whose window the lane
/// just moved), and taking that app for the user's skipped the synthetic
/// focus its clicks need (#199). Asking Accessibility for the focused app
/// instead fails whenever that app is slow to answer (kAXErrorCannotComplete,
/// seen with Electron apps). The owner of the topmost window stands in when
/// the private symbol is missing.
pub(crate) fn frontmost_pid() -> Option<i32> {
    crate::private::front_pid().or_else(|| {
        server::windows(Which::OnScreen)
            .first()
            .map(|window| window.pid)
    })
}

fn describe(app: &NSRunningApplication) -> AppInfo {
    let pid = app.processIdentifier();
    AppInfo {
        name: app
            .localizedName()
            .map(|n| n.to_string())
            .unwrap_or_else(|| format!("pid {pid}")),
        pid: u32::try_from(pid).ok(),
        id: app.bundleIdentifier().map(|id| id.to_string()),
        path: app
            .bundleURL()
            .and_then(|url| url.path())
            .map(|p| p.to_string()),
        frontmost: false,
    }
}

fn bundle_id(path: &Path) -> Option<String> {
    // Reading Info.plist as text is enough for the identifier and avoids
    // loading the bundle. Binary plists are skipped (rare for apps).
    let plist = std::fs::read_to_string(path.join("Contents/Info.plist")).ok()?;
    let after = plist.split("<key>CFBundleIdentifier</key>").nth(1)?;
    let start = after.find("<string>")? + "<string>".len();
    let end = after[start..].find("</string>")? + start;
    Some(after[start..end].trim().to_owned())
}

/// Whether the app is hidden (cmd+H, or a lane tool such as Doorman hid it).
/// Asked through Accessibility each time: `NSRunningApplication.isHidden`
/// is only refreshed by this process's main run loop, which Hush doesn't run.
pub(crate) fn is_hidden(pid: i32) -> bool {
    // AppKit answers a boolean; apps built on AccessKit (egui, winit) answer
    // the number 1, which read as "not hidden" made `lane` skip showing them.
    crate::ax::Element::application(pid)
        .value("AXHidden")
        .ok()
        .and_then(|v| crate::cf::boolean(&v).or_else(|| crate::cf::number(&v).map(|n| n != 0.0)))
        .unwrap_or(false)
}

/// Whether the app takes key events only in the window it considers key:
/// Chromium and Electron, and LibreOffice (checked with LibreOffice 26.8 on
/// macOS 27.2: keys posted to it in the background did nothing).
pub(crate) fn keys_need_key_window(app: &AppInfo) -> bool {
    is_chromium(app)
        || matches!(
            app.id.as_deref(),
            Some("org.libreoffice.script" | "org.gnucash.Gnucash")
        )
}

/// Whether the app shows a value set through Accessibility in a text field
/// without taking it: LibreOffice's Name Box showed "E3", but Return then
/// went to the sheet (checked with LibreOffice 26.8 on macOS 27.2, which
/// ignores AXFocused on the box but not on the text inside). Typed in,
/// it takes it.
pub(crate) fn fields_need_typing(app: &AppInfo) -> bool {
    app.id.as_deref() == Some("org.libreoffice.script")
}

/// Whether the app places a click at the real pointer instead of at the
/// event's point, so a click posted to it never lands where it was aimed
/// (see `libreoffice.rs`).
pub(crate) fn clicks_follow_the_real_pointer(app: &AppInfo) -> bool {
    app.id.as_deref() == Some("org.libreoffice.script")
}

/// Whether the app is built on GTK, which counts the presses of a
/// double-click itself and ignores the click count an event carries. A
/// double-click alone opened nothing in GnuCash 5 (GTK 3.24, macOS 27.2)
/// when it was the first press on a row since its page was shown: 0 of 6
/// tries on the accounts page after a register closed, and the first try
/// in a new session. With one click on the row first it opened 6 of 6
/// times, in both states. Why that first press doesn't count isn't known;
/// spacing the two presses 16, 116 or 250 ms apart changed nothing.
pub(crate) fn is_gtk(app: &AppInfo) -> bool {
    let Some(path) = app.path.as_deref() else {
        return false;
    };
    // Where gtk-mac-bundler and hand-made bundles put the library.
    ["Contents/Resources/lib", "Contents/Frameworks"]
        .iter()
        .filter_map(|folder| std::fs::read_dir(Path::new(path).join(folder)).ok())
        .flat_map(|entries| entries.flatten())
        .any(|entry| entry.file_name().to_string_lossy().starts_with("libgtk-"))
}

/// Chromium and Electron apps (and Chromium Embedded Framework ones) need
/// their web content switched on and keys delivered to a key window.
pub(crate) fn is_chromium(app: &AppInfo) -> bool {
    let Some(path) = app.path.as_deref() else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(Path::new(path).join("Contents/Frameworks")) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        name.starts_with("electron framework")
            || name.starts_with("chromium")
            || (name.ends_with(" framework.framework")
                && [
                    "chrome", "edge", "brave", "opera", "vivaldi", "arc", "aside",
                ]
                .iter()
                .any(|browser| name.contains(browser)))
    })
}
