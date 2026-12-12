//! Carrying out operations on a background app without touching the user's
//! focus, pointer, keyboard or clipboard.

use std::ptr::NonNull;

use std::thread;
use std::time::{Duration, Instant};

use hush_core::{AppInfo, Error, KeyCombo, Op, Result, WindowInfo};
use objc2_application_services::{AXError, AXValue, AXValueType};
use objc2_core_foundation::{CFBoolean, CFNumber, CFRange, CFRetained, CFString, CFType};

use crate::ax::Element;
use crate::private::SyntheticFocus;
use crate::{apps, cf, keys, libreoffice, menu, pointer};

/// What an operation needs to know about where it lands.
pub(crate) struct Target<'a> {
    pub(crate) app: &'a AppInfo,
    pub(crate) window: &'a WindowInfo,
    pub(crate) window_element: &'a Element,
}

impl Target<'_> {
    fn pid(&self) -> Result<i32> {
        self.app
            .pid
            .map(|p| p as i32)
            .ok_or_else(|| Error::NotFound(format!("{} isn't running", self.app.name)))
    }

    pub(crate) fn pointer(&self) -> Result<pointer::Target> {
        Ok(pointer::Target {
            pid: self.pid()?,
            window: u32::try_from(self.window.id)
                .map_err(|_| Error::Unsupported("this window has no window-server id".into()))?,
            origin: (self.window.frame.x, self.window.frame.y),
            frontmost: self.app.frontmost,
        })
    }
}

pub(crate) fn perform(target: &Target<'_>, op: Op<'_, Element>) -> Result<()> {
    let app = target.app;
    let pid = target.pid()?;
    let app_element = Element::application(pid);
    if apps::fields_need_typing(app) {
        // Where LibreOffice's keyboard is after this: see `libreoffice`.
        // Typing into a field by its ref puts it there too, unless the text
        // ends the entry with a tab or a newline.
        let stays = |text: &str| !text.contains(['\t', '\n', '\r']);
        let into_field = match &op {
            Op::Focus(element) | Op::Press(element) | Op::SetValue(element, _) => {
                is_text(element) && !is_cell(element)
            }
            Op::Type {
                text,
                into: Some(element),
            } => is_text(element) && !is_cell(element) && stays(text),
            Op::Type { text, into: None } => libreoffice::in_field(pid) && stays(text),
            _ => false,
        };
        let result = perform_in(target, &app_element, pid, op);
        // A step that failed left the keyboard on the sheet: a refused
        // `set` on the Name Box ends with Escape, and a refused click or
        // key never moved it. Marked in the field then, the next plain
        // text would skip the formula check.
        libreoffice::keyboard_moved(pid, into_field && result.is_ok());
        return result;
    }
    perform_in(target, &app_element, pid, op)
}

fn perform_in(
    target: &Target<'_>,
    app_element: &Element,
    pid: i32,
    op: Op<'_, Element>,
) -> Result<()> {
    let app = target.app;
    let app_element = app_element.clone();
    match op {
        // The platform handles them: they need the app's other windows.
        Op::Lane | Op::Unlane | Op::HandOver => {
            Err(Error::Unsupported("lane needs the whole app".into()))
        }
        Op::Press(element)
            if apps::clicks_follow_the_real_pointer(app) && libreoffice::is_sheet_tab(element) =>
        {
            // Not `Unsupported`: the engine would then try a click by
            // position, and its refusal would hide why the sheet didn't show.
            libreoffice::show_sheet(target, &app_element, element).map_err(|error| match error {
                Error::Unsupported(why) => Error::Failed(why),
                other => other,
            })
        }
        // LibreOffice ignores focus on a combo box, and a press on one, and
        // takes focus on the text inside. A click on its Name Box left focus
        // on the sheet, and the address typed next went into cell A1. Not
        // read back: the box reports the focus only once its window is key
        // inside the app, which the keys that follow see to.
        Op::Focus(element) | Op::Press(element)
            if apps::fields_need_typing(app) && is_text(element) && !is_cell(element) =>
        {
            set(&text_inside(element), "AXFocused", CFBoolean::new(true))
        }
        Op::Press(element) => perform_action(element, "AXPress"),
        Op::ShowMenu(element) => perform_action(element, "AXShowMenu"),
        Op::ScrollIntoView(element) => perform_action(element, "AXScrollToVisible"),
        Op::Focus(element) => set(element, "AXFocused", CFBoolean::new(true)),
        Op::Select(element) => select(element).map(|()| {
            // A spreadsheet's cursor follows focus, not selection.
            if is_cell(element) {
                let _ = set(element, "AXFocused", CFBoolean::new(true));
            }
        }),
        Op::SetValue(element, value)
            if apps::fields_need_typing(app) && is_text(element) && !is_cell(element) =>
        {
            type_into_field(target, &app_element, element, value)
        }
        // LibreOffice's cells never take a value through Accessibility, and
        // trying first cost half a second per cell.
        Op::SetValue(element, value) if apps::fields_need_typing(app) && is_cell(element) => {
            type_into_cell(target, &app_element, element, value, None)
        }
        Op::SetValue(element, value) => set_value(element, value).or_else(|refused| {
            // A spreadsheet cell takes no value through Accessibility; typed
            // in and committed with Return, as a person fills one, it does.
            if is_cell(element) {
                type_into_cell(target, &app_element, element, value, Some(refused))
            } else {
                Err(refused)
            }
        }),
        Op::Type { text, into } => type_text(target, &app_element, into, text),
        Op::Key { combo, repeat } => {
            // Chromium greys out its menu items while its window isn't key,
            // but takes Cmd keys inside its synthetic key window like any
            // other key.
            if combo.modifiers.cmd
                && apps::keys_need_key_window(app)
                && keys::code(combo.key).is_some()
            {
                return with_keys(target, &app_element, || {
                    keys::post_combo(pid, combo, repeat);
                });
            }
            if combo.modifiers.cmd {
                // Background apps ignore Cmd key events; their menu items don't.
                for _ in 0..repeat.max(1) {
                    if !menu::press_shortcut(&app_element, combo)? {
                        return Err(Error::Unsupported(format!(
                            "no menu item has the shortcut {combo}, and {} ignores Cmd keys while in the \
                             background; use menu or click instead",
                            app.name
                        )));
                    }
                }
                return Ok(());
            }
            if keys::code(combo.key).is_none() {
                return Err(Error::Unsupported(format!("no key code for {combo}")));
            }
            with_keys(target, &app_element, || {
                keys::post_combo(pid, combo, repeat);
            })
        }
        Op::Menu(path) => menu::press_path(&app_element, path),
        Op::Click { .. } if apps::clicks_follow_the_real_pointer(app) => {
            Err(libreoffice::no_click_by_position(target))
        }
        Op::Click {
            x,
            y,
            button,
            count,
        } => {
            let pointer = target.pointer()?;
            if count == 2 && apps::is_gtk(app) {
                pointer::click(&pointer, x, y, button, 1)?;
            }
            pointer::click(&pointer, x, y, button, count)
        }
        Op::Scroll { x, y, dx, dy } => pointer::scroll(&target.pointer()?, x, y, dx, dy),
    }
}

/// How long a press waits for the app's reply. AppKit answers `AXPress` on
/// a button only after its highlight animation, about 100 ms later (measured
/// on macOS 27.2: 101 to 112 ms), though the button's action has already run
/// at the start of it. Waiting that long made every press 100 ms slower; the
/// settle wait that follows sees what the press did.
const PRESS_REPLY: f32 = 0.025;

pub(crate) fn perform_action(element: &Element, action: &str) -> Result<()> {
    let name = cf::cfstr(action);
    let press = action == "AXPress";
    // SAFETY: setting a live element's timeout and performing an action on
    // it; the timeout goes back to the default (0) right after.
    let status = unsafe {
        if press {
            element.raw().set_messaging_timeout(PRESS_REPLY);
        }
        let status = element.raw().perform_action(&name);
        if press {
            element.raw().set_messaging_timeout(0.0);
        }
        status
    };
    match status {
        AXError::Success => Ok(()),
        // A press that didn't answer within `PRESS_REPLY` (a button's
        // highlight, or a modal dialog it opened) reports this, although it
        // worked. The settle wait and the diff show what really happened.
        AXError::CannotComplete if action == "AXPress" => Ok(()),
        other => Err(error(other, action)),
    }
}

/// Sets a boolean attribute to true.
pub(crate) fn set_flag(element: &Element, attribute: &str) -> Result<()> {
    set_bool(element, attribute, true)
}

pub(crate) fn set_bool(element: &Element, attribute: &str, value: bool) -> Result<()> {
    set(element, attribute, CFBoolean::new(value))
}

pub(crate) fn set(element: &Element, attribute: &str, value: &CFType) -> Result<()> {
    let name = cf::cfstr(attribute);
    // SAFETY: setting an attribute on a live element with a CF value.
    let status = unsafe { element.raw().set_attribute_value(&name, value) };
    if status == AXError::Success {
        Ok(())
    } else {
        Err(error(status, attribute))
    }
}

fn select(element: &Element) -> Result<()> {
    match set(element, "AXSelected", CFBoolean::new(true)) {
        Err(Error::Unsupported(_)) => {
            // Rows in some tables are selected through their table.
            let table = element
                .element("AXParent")
                .ok_or_else(|| Error::Unsupported("this element can't be selected".into()))?;
            let rows = objc2_core_foundation::CFArray::from_retained_objects(&[element.retained()]);
            set(&table, "AXSelectedRows", &rows)
        }
        other => other,
    }
}

/// Sets a value and checks the app kept it. Text fields that don't take a
/// direct value get their whole text replaced through the selection.
fn set_value(element: &Element, value: &str) -> Result<()> {
    if element
        .value("AXEnabled")
        .ok()
        .and_then(|v| cf::boolean(&v))
        == Some(false)
    {
        return Err(Error::Unsupported(
            "it's disabled, so the app won't take a value".into(),
        ));
    }
    let current = element.value("AXValue").ok();
    let numeric = current
        .as_deref()
        .and_then(|v| v.downcast_ref::<CFNumber>())
        .is_some();
    let direct = match value.trim().parse::<f64>() {
        Ok(number) if numeric => set(element, "AXValue", &CFNumber::new_f64(number)),
        _ => set(element, "AXValue", &CFString::from_str(value)),
    };
    if direct.is_ok() && reads_back(element, value) {
        return Ok(());
    }
    // Replacing through the selection focuses the element, which only makes
    // sense for text; elsewhere it would just move the app's focus.
    if !is_text(element) {
        return direct.and(Err(Error::Failed(
            "the app didn't keep the new value".into(),
        )));
    }
    let length = element
        .string("AXValue")
        .map_or(0, |v| v.encode_utf16().count());
    let whole = range(0, length)?;
    let replaced = set(element, "AXFocused", CFBoolean::new(true))
        .and_then(|()| set(element, "AXSelectedTextRange", &whole))
        .and_then(|()| set(element, "AXSelectedText", &CFString::from_str(value)));
    match replaced {
        Ok(()) if reads_back(element, value) => Ok(()),
        Ok(()) => Err(Error::Failed("the app didn't keep the new value".into())),
        Err(_) => direct.and(Err(Error::Failed(
            "the app didn't keep the new value".into(),
        ))),
    }
}

/// How long an app may take to report a value it was given. Chromium and
/// Electron apply it at once but update their accessibility tree a moment
/// later (up to about 50 ms measured with Electron 39 on macOS 27.2).
const READ_BACK: Duration = Duration::from_millis(500);

/// Whether the element reports `value` within `READ_BACK`.
fn reads_back(element: &Element, value: &str) -> bool {
    let started = Instant::now();
    loop {
        if holds_value(element, value) {
            return true;
        }
        if started.elapsed() >= READ_BACK {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Whether the element's value differs from `before` within `READ_BACK`.
fn changes(element: &Element, before: Option<&str>) -> bool {
    let started = Instant::now();
    loop {
        if element.string("AXValue").as_deref() != before {
            return true;
        }
        if started.elapsed() >= READ_BACK {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn is_text(element: &Element) -> bool {
    matches!(
        element.string("AXRole").as_deref(),
        Some("AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField")
    )
}

/// Fills a spreadsheet cell the way a person does: on the cell, the value
/// typed, then Return (Forward Delete for an empty value).
fn type_into_cell(
    target: &Target<'_>,
    app_element: &Element,
    element: &Element,
    value: &str,
    refused: Option<Error>,
) -> Result<()> {
    let pid = target.pid()?;
    // After the agent used the Name Box or the input line, LibreOffice keeps
    // its keyboard there even once the cell is focused, and the value went
    // into the Name Box ("You must enter a valid reference"). Its focused
    // element can't tell (it named a toolbar button), so Escape always goes
    // first: it sends the keyboard back to the sheet, where it does nothing.
    if apps::fields_need_typing(target.app) {
        with_keys(target, app_element, || {
            keys::post_combo(pid, KeyCombo::parse("escape").expect("a key name"), 1);
        })?;
    }
    let on_cell = || {
        let _ = select(element);
        let _ = set(element, "AXFocused", CFBoolean::new(true));
    };
    on_cell();
    let content = apps::fields_need_typing(target.app)
        .then(|| libreoffice::cell_content(pid, target.window_element, element))
        .flatten();
    if let Some(refused) = libreoffice::formula_in_cell(element, content.as_deref(), value) {
        return Err(refused);
    }
    let enter = |text: &str| {
        with_keys(target, app_element, || {
            if text.is_empty() {
                // Forward Delete clears a cell; Backspace asks what to delete.
                keys::post_combo(
                    pid,
                    KeyCombo::parse("forwarddelete").expect("a key name"),
                    1,
                );
            } else {
                keys::post_text(pid, text);
                keys::post_combo(pid, KeyCombo::parse("return").expect("a key name"), 1);
            }
        })
    };
    enter(value)?;
    // A formula shows its result, not what was typed, so there is nothing
    // to read back: `set field "D7" =1+1` was reported as failed with the
    // cell showing 2. The report's diff shows the agent what it computes.
    if value.trim_start().starts_with('=') {
        return Ok(());
    }
    // A leading ' makes a spreadsheet keep the rest as text and isn't shown.
    let shown = value.strip_prefix('\'').unwrap_or(value);
    if reads_back(element, shown) {
        return Ok(());
    }
    // The cell read the value as a time or a number where it held text
    // before: typed again as text, it shows what was asked for.
    if libreoffice::stays_text(content.as_deref(), value) {
        on_cell();
        enter(&format!("'{value}"))?;
        if reads_back(element, value) {
            return Ok(());
        }
    }
    // Spreadsheets read what is typed (10:15 becomes a time): say what the cell shows.
    match element.string("AXValue") {
        Some(shown) => Err(Error::Failed(format!(
            "the cell took it as \"{shown}\"; type it as text with a leading ' to keep it as written"
        ))),
        None => {
            Err(refused.unwrap_or_else(|| Error::Failed("the cell didn't take the value".into())))
        }
    }
}

/// A combo box's text is its child: LibreOffice's Name Box ignored AXFocused
/// on the box but took it on the text inside. Any other field is its own.
fn text_inside(element: &Element) -> Element {
    element
        .elements("AXChildren")
        .into_iter()
        .find(|child| {
            matches!(
                child.string("AXRole").as_deref(),
                Some("AXTextArea" | "AXTextField")
            )
        })
        .unwrap_or_else(|| element.clone())
}

/// Fills a text field the way a person does: into its text, select all,
/// then the value typed in. Committing it (Return) is the agent's next
/// step, as it would be after typing.
fn type_into_field(
    target: &Target<'_>,
    app_element: &Element,
    element: &Element,
    value: &str,
) -> Result<()> {
    let text = text_inside(element);
    let pid = target.pid()?;
    with_keys(target, app_element, || {
        // Once the window is key inside the app: LibreOffice put focus set
        // before that back on the sheet, and the typed text went into a cell.
        let _ = set(&text, "AXFocused", CFBoolean::new(true));
        keys::post_combo(pid, KeyCombo::parse("cmd+a").expect("a key combo"), 1);
        if value.is_empty() {
            keys::post_combo(
                pid,
                KeyCombo::parse("forwarddelete").expect("a key name"),
                1,
            );
        } else {
            keys::post_text(pid, value);
        }
    })?;
    if reads_back(element, value) || reads_back(&text, value) {
        Ok(())
    } else {
        // Typed somewhere else, the text may sit in a cell being edited,
        // which the next Return would keep.
        let _ = with_keys(target, app_element, || {
            keys::post_combo(pid, KeyCombo::parse("escape").expect("a key name"), 1);
        });
        Err(Error::Failed(
            "the field didn't take the typed value".into(),
        ))
    }
}

/// Whether the element is an editable cell of a spreadsheet: a text field
/// right inside a table (LibreOffice Calc's cells). A list's rows or a
/// table's cells elsewhere are not, so Return never lands on one of them.
fn is_cell(element: &Element) -> bool {
    element.string("AXRole").as_deref() == Some("AXTextField")
        && element
            .element("AXParent")
            .and_then(|parent| parent.string("AXRole"))
            .is_some_and(|role| matches!(role.as_str(), "AXTable" | "AXGrid"))
}

fn holds_value(element: &Element, value: &str) -> bool {
    let Some(now) = element.string("AXValue") else {
        return false;
    };
    now.trim() == value.trim()
        || matches!((now.parse::<f64>(), value.parse::<f64>()), (Ok(a), Ok(b)) if (a - b).abs() < 1e-6)
}

/// Inserting through Accessibility comes first: it is one call, works on a
/// background window and sends no key events at all. Key events to the
/// process are the fallback.
fn type_text(
    target: &Target<'_>,
    app_element: &Element,
    into: Option<&Element>,
    text: &str,
) -> Result<()> {
    if into.is_none()
        && apps::fields_need_typing(target.app)
        && let Some(refused) =
            libreoffice::formula_in_the_way(target.pid()?, target.window_element, text)
    {
        return Err(refused);
    }
    let field = match into {
        Some(element) => {
            let _ = set(element, "AXFocused", CFBoolean::new(true));
            Some(element.clone())
        }
        None => app_element.element("AXFocusedUIElement"),
    };
    // An app that accepted the insert has the text, even if its value
    // updates a moment later; typing it again as keys would double it.
    // Chromium accepts the insert and ignores it (checked on Chrome 156 on
    // macOS 27.2), so it always gets keys.
    // Some accept it and do nothing (LibreOffice), so the insert counts only
    // once the field's value changes.
    // Tab and newline are keys a person presses, which move to the next cell
    // or field; inserted, they land in the field as characters (an agent's
    // whole spreadsheet row went into one LibreOffice cell).
    if !apps::is_chromium(target.app)
        && !text.contains(['\t', '\n', '\r'])
        && let Some(field) = &field
    {
        let before = field.string("AXValue");
        if set(field, "AXSelectedText", &CFString::from_str(text)).is_ok()
            && (before.is_none() || changes(field, before.as_deref()))
        {
            return Ok(());
        }
    }
    let pid = target.pid()?;
    with_keys(target, app_element, || keys::post_text(pid, text))
}

/// Runs `post` (which posts key events to the app) so the events are used.
///
/// AppKit apps take key events in the background. Chromium and Electron
/// insert typed text only into the window AppKit considers key, so for them
/// the window is made key inside the app first (the user's app keeps focus),
/// and keys are posted only once Accessibility confirms it: a key that lands
/// in another window or field is worse than a refused step.
pub(crate) fn with_keys(
    target: &Target<'_>,
    app_element: &Element,
    post: impl FnOnce(),
) -> Result<()> {
    if !apps::keys_need_key_window(target.app) || target.app.frontmost {
        post();
        return Ok(());
    }
    let pointer = target.pointer()?;
    if apps::is_hidden(pointer.pid) {
        return Err(Error::Unsupported(format!(
            "{} is hidden and takes no keys; run lane first, which shows it off screen without activating it",
            target.app.name
        )));
    }
    let focus = SyntheticFocus::begin(pointer.pid, pointer.window)?;
    let result = focus.make_key().and_then(|()| {
        if !wait_for_key_window(app_element, target.window_element) {
            // Usually a dialog of the app holds the keyboard (LibreOffice's
            // Welcome or an error message): say which, so it gets answered.
            let blocking = app_element
                .element("AXFocusedWindow")
                .filter(|window| window != target.window_element)
                .and_then(|window| window.string("AXTitle"))
                .map(|title| {
                    format!(
                        "; its window \"{title}\" holds the keyboard, so answer or close it first"
                    )
                })
                .unwrap_or_default();
            return Err(Error::Unsupported(format!(
                "couldn't make the window key inside {} without bringing it to the front{blocking}",
                target.app.name
            )));
        }
        post();
        // Keys are taken asynchronously; on macOS 26 a zero gap here lost 1
        // key in 50 (open-computer-use), 10 ms lost none.
        thread::sleep(KEY_RELEASE);
        Ok(())
    });
    focus.end();
    result
}

const KEY_RELEASE: Duration = Duration::from_millis(10);
const KEY_WINDOW_LIMIT: Duration = Duration::from_millis(250);

pub(crate) fn wait_for_key_window(app: &Element, window: &Element) -> bool {
    let deadline = Instant::now() + KEY_WINDOW_LIMIT;
    loop {
        if app.element("AXFocusedWindow").as_ref() == Some(window) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn range(location: usize, length: usize) -> Result<CFRetained<AXValue>> {
    let range = CFRange {
        location: location as _,
        length: length as _,
    };
    // SAFETY: the pointer refers to a CFRange, matching the CFRange type tag.
    unsafe { AXValue::new(AXValueType::CFRange, NonNull::from(&range).cast()) }
        .ok_or_else(|| Error::Failed("couldn't build a text range".into()))
}

fn error(status: AXError, what: &str) -> Error {
    match status {
        AXError::ActionUnsupported | AXError::AttributeUnsupported | AXError::IllegalArgument => {
            Error::Unsupported(format!("the element doesn't support {what}"))
        }
        AXError::InvalidUIElement => Error::Stale("the element is gone; observe again".into()),
        AXError::APIDisabled => Error::Permission("Accessibility access was turned off".into()),
        AXError::CannotComplete => Error::Failed(format!("the app didn't answer {what} in time")),
        other => Error::Failed(format!("{what} failed (AXError {})", other.0)),
    }
}
