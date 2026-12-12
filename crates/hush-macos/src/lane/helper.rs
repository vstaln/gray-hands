//! The lane display in a process of its own.
//!
//! Once a virtual display has been moved with `CGConfigureDisplayOrigin`,
//! releasing it no longer detaches it: it stays until its process exits
//! (measured on macOS 27.2: gone 30 ms after release when never moved,
//! still there 12 s later when moved). `CGRestorePermanentDisplayConfiguration`
//! detaches it too, but it also undoes the user's own session display
//! changes. So the display lives in a small child process (`hush
//! lane-display`) that exits when Hush closes its stdin, and the display
//! goes with it.

use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

use hush_core::{Error, Result};

use super::display;

/// The `hush` binary that serves the display, when this process knows it.
static PROGRAM: Mutex<Option<PathBuf>> = Mutex::new(None);

pub(crate) fn use_program(path: PathBuf) {
    *PROGRAM
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(path);
}

pub(super) fn program() -> Option<PathBuf> {
    PROGRAM
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// A running display process. Dropping it ends the process and removes the
/// display.
pub(super) struct Helper {
    child: Child,
}

impl Drop for Helper {
    fn drop(&mut self) {
        // Closing stdin tells it to exit; waiting reaps it.
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

/// Starts the display process and returns it with the display's id, once
/// the display is online and in place.
pub(super) fn start(program: &PathBuf) -> Result<(Helper, u32)> {
    // Its own process group, so a Ctrl-C or hangup meant for Hush doesn't
    // end it before Hush has sent the lane's windows back; it exits when
    // Hush closes its stdin, or when Hush dies and stdin closes with it.
    let mut child = Command::new(program)
        .arg("lane-display")
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::Failed(format!("couldn't start the lane display process: {e}")))?;
    let mut line = String::new();
    if let Some(stdout) = child.stdout.take() {
        let _ = BufReader::new(stdout).read_line(&mut line);
    }
    match line.trim().parse::<u32>() {
        Ok(id) => Ok((Helper { child }, id)),
        Err(_) => {
            let mut why = String::new();
            if let Some(mut stderr) = child.stderr.take() {
                let _ = stderr.read_to_string(&mut why);
            }
            let _ = child.wait();
            Err(Error::Failed(match why.trim() {
                "" => "the lane display process ended without a display".into(),
                why => why.to_owned(),
            }))
        }
    }
}

/// The child's side: makes and places the display, prints its id, and
/// keeps it until stdin closes.
pub(crate) fn serve() -> Result<()> {
    let (display, id) = display::create()?;
    display::place(id)?;
    println!("{id}");
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
    drop(display);
    Ok(())
}
