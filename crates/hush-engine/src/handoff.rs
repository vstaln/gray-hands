//! `ask`: the agent hands a window to the user (a sign-in, a captcha, a
//! payment, a choice only they can make) and waits until they're done.
//!
//! Hush never activates or raises anything, so it doesn't bring the window
//! forward: a window this session put in the lane goes back where it was on
//! the user's screen, and the agent tells the user in its chat what it needs.
//! The user is done when they have come to the app from elsewhere and left
//! it again, or when the step's own condition holds (`ask until gone sheet
//! "Sign In"`).

use std::thread;
use std::time::{Duration, Instant};

use hush_core::{AppInfo, Condition, Error, Op, Platform, Result, WindowInfo};

use crate::{Engine, key};

/// How often the front app is checked. The platform reports no event when
/// the user switches apps, and a quarter second late is soon enough for a
/// person finishing a task.
const POLL: Duration = Duration::from_millis(250);

impl<P: Platform> Engine<P> {
    pub(crate) fn hand_over(
        &mut self,
        app: &AppInfo,
        window: &WindowInfo,
        until: Option<&Condition>,
        within: Duration,
        dirty: &mut bool,
    ) -> Result<String> {
        // Forgotten only once it's back, so a retry tries again.
        if self.laned.contains(&key(app, window)) {
            self.platform.perform(app, window, Op::HandOver)?;
            self.laned.remove(&key(app, window));
        }
        let started = Instant::now();
        let deadline = started + within;
        // A visit counts only once the user has been somewhere else: an app
        // already in front when the wait starts (the agent's own window of
        // an app the user is using) isn't the user coming to help, and
        // leaving it to read the agent's chat isn't them being done.
        let mut away = false;
        let mut visited = false;
        let done = |how: &str| format!("{how} after {:.0} s", started.elapsed().as_secs_f64());
        loop {
            if !self
                .platform
                .windows(app)?
                .iter()
                .any(|w| w.id == window.id)
            {
                return Ok(done("the user closed the window"));
            }
            match until {
                Some(until) => {
                    self.refresh(app, window, dirty)?;
                    if crate::act::met(until, self.mirror(app, window)) {
                        return Ok(done("the user was done"));
                    }
                }
                None => {
                    let front: bool = self
                        .platform
                        .apps(None)?
                        .iter()
                        .any(|other| other.pid == app.pid && other.frontmost);
                    away |= !front;
                    if front && away {
                        visited = true;
                    } else if !front && visited {
                        *dirty = true;
                        return Ok(done("the user was done"));
                    }
                }
            }
            if Instant::now() >= deadline {
                return Err(Error::Failed(format!(
                    "the user hadn't finished after {:.0} s{}; ask them in chat whether they're done",
                    within.as_secs_f64(),
                    if visited || until.is_some() {
                        ""
                    } else {
                        " (they never switched to the app)"
                    }
                )));
            }
            thread::sleep(POLL);
        }
    }
}
