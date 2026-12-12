//! The user's `confirm` limits: a press whose label holds one of their
//! words (Send, Delete, Buy) runs only when the agent marks the step
//! `confirm`, which it may do once the user has said yes. It stops an agent
//! from sending or deleting on its own initiative; it isn't a sandbox, since
//! an agent that ignores the user can mark any step.

use hush_core::{AppInfo, Error, Limits, Result, Step, Target};

use crate::mirror::Mirror;

/// The word that marks a step as already agreed with the user.
const PREFIX: &str = "confirm ";

/// The step text without its `confirm` mark, and whether it had one.
pub(crate) fn strip(text: &str) -> (&str, bool) {
    let trimmed = text.trim_start();
    match trimmed.get(..PREFIX.len()) {
        Some(head) if head.eq_ignore_ascii_case(PREFIX) => (&trimmed[PREFIX.len()..], true),
        _ => (text, false),
    }
}

/// Fails when `step` would press something the user wants to be asked
/// about and the agent didn't mark it agreed.
pub(crate) fn check<H: Clone + Eq + std::hash::Hash>(
    limits: &Limits,
    app: &AppInfo,
    step: &Step,
    mirror: &Mirror<H>,
    agreed: bool,
    text: &str,
) -> Result<()> {
    if agreed {
        return Ok(());
    }
    let Some(label) = label(step, mirror) else {
        return Ok(());
    };
    match limits.confirm_word(app, &label) {
        None => Ok(()),
        Some(word) => Err(refusal(app, &label, word, text)),
    }
}

/// Tells the agent to ask the user, and how to send the step once they agree.
pub(crate) fn refusal(app: &AppInfo, label: &str, word: &str, text: &str) -> Error {
    Error::Permission(format!(
        "the user wants to be asked before an agent presses \"{label}\" in {} (their word \
         \"{word}\"). Ask them; once they say yes, send the step again as `confirm {text}`",
        app.name
    ))
}

/// What the step presses, as a person would name it: the clicked element
/// (at a point, the smallest element there), the last menu item, or the
/// option picked.
fn label<H: Clone + Eq + std::hash::Hash>(step: &Step, mirror: &Mirror<H>) -> Option<String> {
    match step {
        Step::Click {
            target: Target::Ref(r),
            ..
        } => mirror.node(*r).map(|node| node.name.clone()),
        Step::Click {
            target: Target::Point(x, y),
            ..
        } => mirror
            .snapshot()
            .nodes
            .iter()
            .filter(|node| !node.name.is_empty())
            .filter_map(|node| Some((node.frame?, node)))
            .filter(|(f, _)| *x >= f.x && *y >= f.y && *x < f.x + f.w && *y < f.y + f.h)
            .min_by(|(a, _), (b, _)| (a.w * a.h).total_cmp(&(b.w * b.h)))
            .map(|(_, node)| node.name.clone()),
        Step::Menu { path } => path.last().cloned(),
        Step::Pick { option, .. } => Some(option.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::strip;

    #[test]
    fn the_mark_comes_off_in_any_case() {
        assert_eq!(strip("confirm click b3"), ("click b3", true));
        assert_eq!(
            strip("  Confirm menu File > Delete"),
            ("menu File > Delete", true)
        );
        assert_eq!(strip("click b3"), ("click b3", false));
        assert_eq!(strip("confirmed"), ("confirmed", false));
    }
}
