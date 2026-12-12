//! Which agent is acting on which window, when several share one host.
//!
//! Two agents acting on the same window undo each other: one types into a
//! field the other just cleared, one's diff reports the other's clicks. So a
//! window belongs to the session acting on it, while a batch runs there and
//! until `HOLD` after it ends, or until the session ends. Another session's act is
//! refused with who has it and how to go on. Reading (observe, see) stays
//! open to everyone.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use hush_core::{Error, Result};

/// How long a window stays with a session after its last step there. Long
/// enough to cover an agent's model turn between two acts (a few seconds,
/// up to about 15 s for a slow model), short enough that a window an agent
/// walked away from frees up soon.
pub const HOLD: Duration = Duration::from_secs(20);

/// The windows held across one host's sessions.
#[derive(Debug, Default)]
pub struct Leases {
    held: Mutex<HashMap<(u32, u64), Hold>>,
    next: AtomicU64,
}

#[derive(Debug)]
struct Hold {
    by: u64,
    name: String,
    last: Instant,
    /// A batch is running on it: held whatever `last` says.
    busy: bool,
}

impl Leases {
    /// A holder for one session. Its windows free up when it's dropped.
    pub fn holder(self: &Arc<Self>, name: &str) -> Arc<Lease> {
        Arc::new(Lease {
            leases: Arc::clone(self),
            id: self.next.fetch_add(1, Ordering::Relaxed),
            name: Mutex::new(name.to_owned()),
        })
    }

    fn held(&self) -> std::sync::MutexGuard<'_, HashMap<(u32, u64), Hold>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One session's claim on the windows it acts on. Engines that are one
/// agent (every shell command and test from the shell) share one.
#[derive(Debug)]
pub struct Lease {
    leases: Arc<Leases>,
    id: u64,
    name: Mutex<String>,
}

impl Lease {
    /// What other sessions are told holds the window: the agent's name.
    pub fn rename(&self, name: &str) {
        *self.name.lock().unwrap_or_else(PoisonError::into_inner) = name.to_owned();
    }

    /// Takes the window for this session while a batch runs on it, or says
    /// who has it.
    pub(crate) fn claim(&self, window: (u32, u64), app: &str, now: Instant) -> Result<()> {
        let mut held = self.leases.held();
        if let Some(hold) = held.get(&window)
            && hold.by != self.id
            && (hold.busy || now.saturating_duration_since(hold.last) < HOLD)
        {
            let ago = now.saturating_duration_since(hold.last).as_secs();
            return Err(Error::Unsupported(format!(
                "{} is acting on this {app} window (last step {ago} s ago). Open another window \
                 of the app (menu File > New Window) and act there, or wait: it frees {} s after \
                 their last step",
                hold.name,
                HOLD.as_secs()
            )));
        }
        let name = self
            .name
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        held.insert(
            window,
            Hold {
                by: self.id,
                name,
                last: now,
                busy: true,
            },
        );
        Ok(())
    }

    /// Whether another session holds the window now.
    pub(crate) fn taken(&self, window: (u32, u64), now: Instant) -> bool {
        self.leases.held().get(&window).is_some_and(|hold| {
            hold.by != self.id && (hold.busy || now.saturating_duration_since(hold.last) < HOLD)
        })
    }

    /// The window of app `pid` this session acted on last, if it holds one.
    pub(crate) fn latest(&self, pid: u32) -> Option<u64> {
        self.leases
            .held()
            .iter()
            .filter(|((owner, _), hold)| *owner == pid && hold.by == self.id)
            .max_by_key(|(_, hold)| hold.last)
            .map(|((_, window), _)| *window)
    }

    /// The batch on `windows` ended: they stay this session's for `HOLD`.
    /// Only those: engines sharing this lease may still be running others.
    pub(crate) fn idle(&self, windows: &[(u32, u64)], now: Instant) {
        let mut held = self.leases.held();
        for window in windows {
            if let Some(hold) = held.get_mut(window)
                && hold.by == self.id
            {
                hold.busy = false;
                hold.last = now;
            }
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.leases.held().retain(|_, hold| hold.by != self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_is_one_sessions_until_it_goes_quiet_or_ends() {
        let leases = Arc::new(Leases::default());
        let codex = leases.holder("Codex");
        let claude = leases.holder("Claude Code");
        let start = Instant::now();
        let notes = (42, 7);
        codex.claim(notes, "Notes", start).unwrap();
        codex.claim(notes, "Notes", start).unwrap();
        assert!(
            claude.claim(notes, "Notes", start + HOLD * 3).is_err(),
            "held while its batch runs, however long"
        );
        codex.idle(&[notes], start);
        let refused = claude
            .claim(notes, "Notes", start + Duration::from_secs(4))
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("Codex is acting on this Notes window (last step 4 s ago)"),
            "{refused}"
        );
        claude.claim((42, 8), "Notes", start).unwrap();
        claude.claim(notes, "Notes", start + HOLD).unwrap();
        claude.idle(&[notes, (42, 8)], start + HOLD);
        assert!(
            codex.claim(notes, "Notes", start + HOLD).is_err(),
            "now it's Claude's"
        );
        drop(claude);
        codex.claim(notes, "Notes", start + HOLD).unwrap();
    }
}
