//! Choosing how a step is carried out. Accessibility actions come first:
//! they work on background windows and never touch the user's input.
//! Pointer events at the element's center are the fallback, still sent to
//! the target app only.

use hush_core::{
    Actions, Button, Direction, Error, Key, KeyCombo, Modifiers, NamedKey, Node, Op, Ref, Result,
    Role, Step, Target,
};

/// One way of carrying out a step, then the way to try if the app refuses
/// the first (an app that doesn't support an action says so; it isn't a
/// failure of the step).
pub(crate) struct Route<'a, H> {
    pub(crate) first: Op<'a, H>,
    pub(crate) fallback: Option<Op<'a, H>>,
    /// What follows `first` once it has worked, in order.
    pub(crate) then: Vec<Op<'a, H>>,
}

impl<'a, H> Route<'a, H> {
    fn only(op: Op<'a, H>) -> Route<'a, H> {
        Route {
            first: op,
            fallback: None,
            then: Vec::new(),
        }
    }
}

/// Selects everything in the field the keyboard is in; `cmd` is Control
/// where apps use that.
fn select_all() -> KeyCombo {
    KeyCombo {
        modifiers: Modifiers {
            cmd: true,
            ..Modifiers::default()
        },
        key: Key::Char('a'),
    }
}

/// `type` and `set` on an element read from the window's pixels, done as a
/// person does them: a click on it, then the keys. Accessibility can't put
/// text there, and refusing cost agents a turn each time in GnuCash's
/// register before they wrote the click themselves.
fn by_hand<'a, H: 'a>(
    element: &'a Node<H>,
    r: Ref,
    text: &'a str,
    replace: bool,
) -> Result<Route<'a, H>> {
    // Only a table cell is known to take text; anything else read from
    // pixels may be a label, and selecting all after a click on a label
    // would replace whatever the keyboard was in before.
    if replace && element.role != Role::Cell {
        return Err(Error::Unsupported(format!(
            "{r} was read from the window's pixels, and Hush can't tell that it is a field; \
             click it, check that the keyboard is in it, then type"
        )));
    }
    let (x, y) = element
        .frame
        .map(|f| f.center())
        .ok_or_else(|| no_frame(r))?;
    // The click leaves the caret where it landed, mid-text in a cell that
    // holds some: `type` adds at the end, as it does in a field.
    let caret = match (replace, element.role) {
        (true, _) => Some(select_all()),
        (false, Role::Cell) => Some(KeyCombo {
            modifiers: Modifiers::default(),
            key: Key::Named(NamedKey::End),
        }),
        (false, _) => None,
    };
    let mut then: Vec<Op<'a, H>> = caret
        .map(|combo| Op::Key { combo, repeat: 1 })
        .into_iter()
        .collect();
    then.push(Op::Type { text, into: None });
    Ok(Route {
        first: Op::Click {
            x,
            y,
            button: Button::Left,
            count: 1,
        },
        fallback: None,
        then,
    })
}

/// Routes every step except `wait` and `pick`, which the batch runner
/// handles because they read the window in between.
pub(crate) fn route<'a, H: 'a>(
    step: &'a Step,
    node: impl Fn(Ref) -> Result<&'a Node<H>>,
    read_by_sight: impl Fn(&H) -> bool,
) -> Result<Route<'a, H>> {
    Ok(match step {
        Step::Set { r, value } if read_by_sight(&node(*r)?.handle) => {
            by_hand(node(*r)?, *r, value, true)?
        }
        Step::Type {
            into: Some(r),
            text,
        } if read_by_sight(&node(*r)?.handle) => by_hand(node(*r)?, *r, text, false)?,
        Step::Click {
            target,
            button,
            count,
        } => click(target, *button, *count, &node)?,
        Step::Set { r, value } => Route::only(Op::SetValue(&node(*r)?.handle, value)),
        Step::Type { into, text } => Route::only(Op::Type {
            text,
            into: into.map(|r| node(r).map(|n| &n.handle)).transpose()?,
        }),
        Step::Key { combo, repeat } => Route::only(Op::Key {
            combo: *combo,
            repeat: *repeat,
        }),
        Step::Menu { path } => Route::only(Op::Menu(path)),
        Step::Lane => Route::only(Op::Lane),
        Step::Unlane => Route::only(Op::Unlane),
        Step::Select { r } => Route::only(Op::Select(&node(*r)?.handle)),
        Step::Focus { r } => Route::only(Op::Focus(&node(*r)?.handle)),
        Step::Show { r } => Route::only(Op::ScrollIntoView(&node(*r)?.handle)),
        Step::Scroll {
            target,
            direction,
            amount,
        } => {
            let (x, y) = point(target, &node)?;
            let lines = i32::from(*amount);
            let (dx, dy) = match direction {
                Direction::Up => (0, -lines),
                Direction::Down => (0, lines),
                Direction::Left => (-lines, 0),
                Direction::Right => (lines, 0),
            };
            Route::only(Op::Scroll { x, y, dx, dy })
        }
        Step::Pick { .. }
        | Step::Wait { .. }
        | Step::Drag { .. }
        | Step::Keep { .. }
        | Step::Ask { .. } => {
            return Err(Error::Failed(
                "pick, wait, drag, keep and ask are run by the batch, not routed".into(),
            ));
        }
    })
}

fn click<'a, H: 'a>(
    target: &Target,
    button: Button,
    count: u8,
    node: &impl Fn(Ref) -> Result<&'a Node<H>>,
) -> Result<Route<'a, H>> {
    let pixel = |(x, y): (f64, f64)| Op::Click {
        x,
        y,
        button,
        count,
    };
    let Target::Ref(r) = target else {
        return Ok(Route::only(pixel(point(target, node)?)));
    };
    let element = node(*r)?;
    let center = element.frame.map(|f| f.center());
    let first = match (button, count) {
        (Button::Left, 1) if element.actions.has(Actions::PRESS) => Op::Press(&element.handle),
        (Button::Left, 1) if element.role.is_text_input() => Op::Focus(&element.handle),
        (Button::Left, 1) if element.actions.has(Actions::SELECT) || element.role == Role::Row => {
            Op::Select(&element.handle)
        }
        (Button::Right, 1) => Op::ShowMenu(&element.handle),
        _ => {
            let center = center.ok_or_else(|| no_frame(*r))?;
            return Ok(Route::only(pixel(center)));
        }
    };
    Ok(Route {
        first,
        fallback: center.map(pixel),
        then: Vec::new(),
    })
}

pub(crate) fn point<'a, H: 'a>(
    target: &Target,
    node: &impl Fn(Ref) -> Result<&'a Node<H>>,
) -> Result<(f64, f64)> {
    match target {
        Target::Point(x, y) => Ok((*x, *y)),
        Target::Ref(r) => node(*r)?
            .frame
            .map(|f| f.center())
            .ok_or_else(|| no_frame(*r)),
    }
}

fn no_frame(r: Ref) -> Error {
    Error::Unsupported(format!(
        "{r} has no position on screen, so it can't be clicked by pointer"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hush_core::{Rect, States};

    fn element(role: Role, actions: Actions) -> Node<u8> {
        Node {
            handle: 7,
            role,
            name: String::new(),
            value: None,
            frame: Some(Rect {
                x: 10.0,
                y: 20.0,
                w: 100.0,
                h: 40.0,
            }),
            states: States::default(),
            actions,
            parent: None,
            unread: 0,
        }
    }

    fn routed(step: &str, node: &Node<u8>) -> (String, Option<String>) {
        let step = Step::parse(step).unwrap();
        let route = route(&step, |_| Ok(node), |_| false).unwrap();
        (
            format!("{:?}", route.first),
            route.fallback.map(|op| format!("{op:?}")),
        )
    }

    #[test]
    fn a_press_comes_first_with_a_pointer_click_at_the_center_as_fallback() {
        let button = element(Role::Button, Actions::PRESS);
        let (first, fallback) = routed("click b1", &button);
        assert_eq!(first, "Press(7)");
        assert_eq!(
            fallback.unwrap(),
            "Click { x: 60.0, y: 40.0, button: Left, count: 1 }"
        );
    }

    #[test]
    fn text_goes_into_a_cell_read_read_by_sight_by_a_click_and_keys() {
        let cell = element(Role::Cell, Actions::default());
        let ops = |step: &str| {
            let step = Step::parse(step).unwrap();
            let route = route(&step, |_| Ok(&cell), |_| true).unwrap();
            let mut ops = vec![format!("{:?}", route.first)];
            ops.extend(route.then.iter().map(|op| format!("{op:?}")));
            ops.join(" · ")
        };
        // `type` adds after what the cell holds.
        let typed = ops("type i1 paid");
        assert!(
            typed.starts_with("Click { x: 60.0, y: 40.0, button: Left, count: 1 } · Key {")
                && typed.contains("End")
                && typed.ends_with("Type { text: \"paid\", into: None }"),
            "{typed}"
        );
        // `set` replaces what the cell holds.
        let set = ops("set i1 paid");
        assert!(set.starts_with("Click {") && set.ends_with("Type { text: \"paid\", into: None }"));
        assert!(set.contains("Key {") && set.contains("cmd: true"), "{set}");
    }

    #[test]
    fn set_refuses_a_label_read_read_by_sight_and_says_what_to_do() {
        let label = element(Role::Seen, Actions::default());
        let step = Step::parse("set v1 paid").unwrap();
        let Err(Error::Unsupported(why)) = route(&step, |_| Ok(&label), |_| true) else {
            panic!("a label took a value");
        };
        assert!(
            why.contains("click it, check that the keyboard is in it, then type"),
            "{why}"
        );
        // Typing into it is what the agent asked for: a click, then the keys.
        let step = Step::parse("type v1 paid").unwrap();
        assert_eq!(
            route(&step, |_| Ok(&label), |_| true).unwrap().then.len(),
            1
        );
    }

    #[test]
    fn fields_are_focused_rows_selected_and_double_clicks_use_the_pointer() {
        assert_eq!(
            routed("click t1", &element(Role::TextField, Actions::SET_VALUE)).0,
            "Focus(7)"
        );
        assert_eq!(
            routed("click i1", &element(Role::Row, Actions::default())).0,
            "Select(7)"
        );
        let (first, fallback) = routed("double i1", &element(Role::Row, Actions::SELECT));
        assert!(
            first.starts_with("Click {") && first.contains("count: 2"),
            "{first}"
        );
        assert!(fallback.is_none());
        assert_eq!(
            routed("right b1", &element(Role::Button, Actions::PRESS)).0,
            "ShowMenu(7)"
        );
    }
}
