//! Waiting for an app to settle, driven by the platform's event counts.

use std::thread;
use std::time::{Duration, Instant};

use hush_core::{Activity, AppInfo, Outcome, Pace, Platform, Poll, Reason, Settle};

/// How often the event count is checked while waiting. Short enough that
/// the answer is at most this late, long enough to cost nothing.
const POLL: Duration = Duration::from_millis(2);

/// While no event has come, the window is read this often to see whether
/// it changed anyway (see `Settle::saw_change`), until the reaction window
/// closes. Prompt apps report within the first one (TextEdit settles in
/// about 30 ms), so they never pay for a read.
const PEEK_AFTER: Duration = Duration::from_millis(25);

/// The app answers each read on its own main thread, so a slow read (a
/// whole window over AT-SPI) holds back the very reaction being waited
/// for. Looks are spaced so reading takes at most a quarter of the time.
const PEEK_SHARE: u32 = 4;

/// The longest one step waits for its app to settle.
pub(crate) const STEP_LIMIT: Duration = Duration::from_secs(3);

/// A started wait: take `begin` just before the step's operation.
pub(crate) struct Pending {
    settle: Settle,
}

pub(crate) fn begin<P: Platform>(platform: &P, app: &AppInfo, pace: &Pace) -> Pending {
    let before: Activity = platform.activity(app);
    Pending {
        settle: Settle::begin(Instant::now(), before, pace.rules(STEP_LIMIT)),
    }
}

impl Pending {
    /// Blocks until the app settles, then teaches `pace` how long it took.
    pub(crate) fn finish<P: Platform>(
        self,
        platform: &P,
        app: &AppInfo,
        pace: &mut Pace,
    ) -> Outcome {
        self.finish_peeking(platform, app, pace, 0, &mut || None)
    }

    /// `finish`, also reading the window every `PEEK_AFTER` while the app
    /// reports no events: `look` returns what the window shows now, and
    /// each look that differs from the last (from `before`, the window just
    /// before the step) counts like an event. A press's own highlight is a
    /// change too, so the quiet window runs from the last change seen.
    pub(crate) fn finish_peeking<P: Platform>(
        mut self,
        platform: &P,
        app: &AppInfo,
        pace: &mut Pace,
        before: u64,
        look: &mut dyn FnMut() -> Option<u64>,
    ) -> Outcome {
        let mut shown = before;
        let mut seen = |settle: &mut Settle, shown: &mut u64| {
            if let Some(now) = look()
                && now != *shown
            {
                *shown = now;
                settle.saw_change(Instant::now());
                return true;
            }
            false
        };
        let mut look_at = Instant::now() + PEEK_AFTER;
        loop {
            if !self.settle.heard() && Instant::now() >= look_at {
                let started = Instant::now();
                seen(&mut self.settle, &mut shown);
                look_at = started + PEEK_AFTER.max(started.elapsed() * PEEK_SHARE);
            }
            let now = Instant::now();
            match self.settle.poll(now, platform.activity(app)) {
                // Before deciding, one more look when the app is silent: a
                // change can land between two reads, and its event comes
                // about 100 ms late.
                Poll::Done(outcome)
                    if outcome.reason != Reason::Limit
                        && !self.settle.heard()
                        && seen(&mut self.settle, &mut shown) => {}
                Poll::Done(outcome) => {
                    pace.learn(&outcome);
                    return outcome;
                }
                Poll::WaitUntil(at) => thread::sleep(at.saturating_duration_since(now).min(POLL)),
            }
        }
    }
}
