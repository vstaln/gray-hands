//! An app's menu commands as one compact list: how an agent learns an
//! app's whole vocabulary (and its shortcuts) in one call, then drives it
//! with `menu` and `key` steps.

use std::fmt::Write;

/// One menu item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuEntry {
    /// Titles from the menu bar down, like `["File", "Export", "Media…"]`.
    pub path: Vec<String>,
    /// In `key` step syntax, like `cmd+shift+e`.
    pub shortcut: Option<String>,
    pub enabled: bool,
}

/// One line per top-level menu:
/// `File: New [cmd+n] · Export > Media… [cmd+m] · Revert (off)`.
pub fn render(app: &str, entries: &[MenuEntry]) -> String {
    let mut out = format!(
        "# {app} menus · run one with menu A > B, or its shortcut with key · (off) = disabled now\n"
    );
    let mut current: Option<&str> = None;
    for entry in entries {
        let Some((top, rest)) = entry.path.split_first() else {
            continue;
        };
        if rest.is_empty() {
            continue;
        }
        if current != Some(top.as_str()) {
            if current.is_some() {
                out.push('\n');
            }
            let _ = write!(out, "{top}: ");
            current = Some(top);
        } else {
            out.push_str(" · ");
        }
        out.push_str(&rest.join(" > "));
        if let Some(shortcut) = &entry.shortcut {
            let _ = write!(out, " [{shortcut}]");
        }
        if !entry.enabled {
            out.push_str(" (off)");
        }
    }
    if current.is_some() {
        out.push('\n');
    }
    out
}

/// Menus that say nothing about what the app can do with its document.
const EVERY_APP_HAS: [&str; 3] = ["Window", "Windows", "Help"];

/// Items macOS adds to an app's Edit menu itself.
const ADDED_BY_THE_SYSTEM: [&str; 4] = [
    "Writing Tools",
    "AutoFill",
    "Start Dictation…",
    "Emoji & Symbols",
];

/// The most items one menu lists in `offered`.
const OFFERED_PER_MENU: usize = 24;

/// What the menus offer right now, short enough to add to a report: the
/// enabled items, a submenu as one `Name >`, no shortcuts. The app's own
/// menu (About, Settings, Quit), Window and Help are left out. GnuCash's
/// full list is about 2,500 tokens; this one is about 300.
pub fn offered(entries: &[MenuEntry]) -> String {
    let app_menu = entries.first().and_then(|entry| entry.path.first());
    let mut out = String::new();
    let mut current: Option<&str> = None;
    let mut listed: Vec<&str> = Vec::new();
    let mut more = 0;
    let close = |out: &mut String, more: &mut usize| {
        if *more > 0 {
            let _ = write!(out, " · … {more} more");
            *more = 0;
        }
        out.push('\n');
    };
    for entry in entries.iter().filter(|entry| entry.enabled) {
        let [top, item, rest @ ..] = entry.path.as_slice() else {
            continue;
        };
        if Some(top) == app_menu
            || EVERY_APP_HAS.contains(&top.as_str())
            || ADDED_BY_THE_SYSTEM.contains(&item.as_str())
        {
            continue;
        }
        if current != Some(top.as_str()) {
            if current.is_some() {
                close(&mut out, &mut more);
            }
            let _ = write!(out, "{top}:");
            current = Some(top);
            listed.clear();
        }
        // A submenu is named once, however many items it holds.
        if listed.contains(&item.as_str()) {
            continue;
        }
        listed.push(item);
        if listed.len() > OFFERED_PER_MENU {
            more += 1;
            continue;
        }
        let separator = if listed.len() == 1 { " " } else { " · " };
        let _ = write!(out, "{separator}{item}");
        if !rest.is_empty() {
            out.push_str(" >");
        }
    }
    if current.is_some() {
        close(&mut out, &mut more);
    }
    out
}

/// The item that opens another ordinary window of the app, the way the
/// user would get a second Finder or browser window: an enabled "New Window"
/// or "New <Something> Window" item, or an item inside such a submenu
/// (Terminal's profiles). Private and incognito windows don't share the
/// user's state, and "New" alone makes a new document, so neither counts.
/// The one on Cmd+N wins, then the shortest path.
pub fn new_window(entries: &[MenuEntry]) -> Option<&MenuEntry> {
    let opens_window = |title: &str| {
        let lower = title.to_lowercase();
        let words: Vec<&str> = lower.split_whitespace().collect();
        matches!(
            words.as_slice(),
            ["new", "window", ..] | ["new", _, "window", ..]
        ) && !words
            .iter()
            .any(|word| matches!(*word, "private" | "incognito" | "tab"))
    };
    entries
        .iter()
        .filter(|entry| entry.enabled && entry.path.iter().skip(1).any(|t| opens_window(t)))
        .min_by_key(|entry| (entry.shortcut.as_deref() != Some("cmd+n"), entry.path.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &[&str], shortcut: Option<&str>, enabled: bool) -> MenuEntry {
        MenuEntry {
            path: path.iter().map(|s| s.to_string()).collect(),
            shortcut: shortcut.map(str::to_owned),
            enabled,
        }
    }

    #[test]
    fn one_line_per_menu_with_shortcuts_and_disabled_items() {
        let text = render(
            "Editor",
            &[
                entry(&["File", "New"], Some("cmd+n"), true),
                entry(&["File", "Export", "Media…"], Some("cmd+m"), true),
                entry(&["File", "Revert"], None, false),
                entry(&["Clip", "Split"], Some("cmd+k"), true),
            ],
        );
        assert_eq!(
            text.lines().skip(1).collect::<Vec<_>>(),
            [
                "File: New [cmd+n] · Export > Media… [cmd+m] · Revert (off)",
                "Clip: Split [cmd+k]"
            ]
        );
    }

    #[test]
    fn what_the_menus_offer_is_the_enabled_items_with_each_submenu_named_once() {
        let text = offered(&[
            entry(&["Editor", "About Editor"], None, true),
            entry(&["File", "New"], Some("cmd+n"), true),
            entry(&["File", "Export", "Media…"], None, true),
            entry(&["File", "Export", "Stills…"], None, true),
            entry(&["File", "Revert"], None, false),
            entry(&["Edit", "Writing Tools", "Proofread"], None, true),
            entry(&["Actions", "Reconcile…"], None, true),
            entry(&["Window", "Minimize"], None, true),
            entry(&["Help", "Editor Help"], None, true),
        ]);
        assert_eq!(text, "File: New · Export >\nActions: Reconcile…\n");
    }

    #[test]
    fn a_long_menu_is_cut_with_a_count() {
        let names: Vec<String> = (0..30).map(|i| format!("Report {i}")).collect();
        let mut entries = vec![entry(&["Editor", "Quit"], None, true)];
        entries.extend(
            names
                .iter()
                .map(|name| entry(&["Reports", name], None, true)),
        );
        let text = offered(&entries);
        assert!(text.contains("Report 23 · … 6 more\n"), "{text}");
        assert!(!text.contains("Report 24"), "{text}");
    }

    #[test]
    fn the_new_window_item_is_found_in_the_usual_places() {
        let safari = [
            entry(&["File", "New Window"], Some("cmd+n"), true),
            entry(&["File", "New Private Window"], Some("cmd+shift+n"), true),
            entry(&["File", "New Tab"], Some("cmd+t"), true),
        ];
        assert_eq!(new_window(&safari).unwrap().path, ["File", "New Window"]);
        let finder = [
            entry(&["File", "New Folder"], Some("cmd+shift+n"), true),
            entry(&["File", "New Finder Window"], Some("cmd+n"), true),
        ];
        assert_eq!(
            new_window(&finder).unwrap().path,
            ["File", "New Finder Window"]
        );
        let terminal = [
            entry(&["Shell", "New Window", "Basic"], None, true),
            entry(
                &["Shell", "New Window", "New Window with Settings – Stable"],
                None,
                true,
            ),
            entry(
                &["Shell", "New Window", "New Window with Profile – Basic"],
                Some("cmd+n"),
                true,
            ),
        ];
        assert_eq!(
            new_window(&terminal).unwrap().path,
            ["Shell", "New Window", "New Window with Profile – Basic"]
        );
    }

    #[test]
    fn a_new_document_private_window_or_disabled_item_is_not_one() {
        let textedit = [entry(&["File", "New"], Some("cmd+n"), true)];
        assert!(new_window(&textedit).is_none());
        let private = [
            entry(&["File", "New Incognito Window"], Some("cmd+shift+n"), true),
            entry(&["File", "New Window"], Some("cmd+n"), false),
            entry(&["Window", "New Window"], None, true),
        ];
        assert_eq!(new_window(&private).unwrap().path, ["Window", "New Window"]);
        // A top-level menu named that way isn't an item.
        assert!(new_window(&[entry(&["New Window"], None, true)]).is_none());
    }
}
