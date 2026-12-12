//! A server killed by a signal (an agent closing its MCP session, `kill`)
//! still cleans up: apps it moved to the lane are hidden before the lane
//! display goes away with the process, so their windows don't land on the
//! user's screen.

use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

pub(crate) fn clean_up_on_exit() {
    let Ok(mut signals) = Signals::new([SIGTERM, SIGINT, SIGHUP]) else {
        return;
    };
    std::thread::spawn(move || {
        if let Some(signal) = signals.forever().next() {
            #[cfg(target_os = "macos")]
            hush_macos::release_lane();
            let _ = std::fs::remove_file(crate::host::socket());
            std::process::exit(128 + signal);
        }
    });
}
