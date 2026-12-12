//! Key combinations like `cmd+shift+z`, named the same way on every platform.

use std::fmt;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Modifiers {
    pub cmd: bool,
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub function: bool,
}

impl Modifiers {
    pub fn is_empty(&self) -> bool {
        *self == Modifiers::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NamedKey {
    Enter,
    Tab,
    Space,
    Escape,
    Backspace,
    ForwardDelete,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    /// F1 to F20.
    F(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// A printable character, lowercase for letters.
    Char(char),
    Named(NamedKey),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    pub modifiers: Modifiers,
    pub key: Key,
}

impl KeyCombo {
    /// Parses `cmd+s`, `Shift+Tab`, `enter`, `cmd++`. Modifier aliases:
    /// cmd/command/meta/super/win, alt/opt/option, ctrl/control, fn.
    pub fn parse(text: &str) -> Result<KeyCombo, String> {
        let lower = text.trim().to_lowercase();
        if lower.is_empty() {
            return Err("empty key".into());
        }
        let (mods_part, key_part) = if let Some(rest) = lower.strip_suffix("++") {
            (rest, "+")
        } else {
            match lower.rsplit_once('+') {
                Some((mods, key)) => (mods, key),
                None => ("", lower.as_str()),
            }
        };
        let mut modifiers = Modifiers::default();
        for name in mods_part.split('+').filter(|part| !part.is_empty()) {
            match name {
                "cmd" | "command" | "meta" | "super" | "win" => modifiers.cmd = true,
                "shift" => modifiers.shift = true,
                "alt" | "opt" | "option" => modifiers.alt = true,
                "ctrl" | "control" => modifiers.ctrl = true,
                "fn" => modifiers.function = true,
                other => return Err(format!("unknown modifier '{other}' in '{text}'")),
            }
        }
        Ok(KeyCombo {
            modifiers,
            key: parse_key(key_part)
                .ok_or_else(|| format!("unknown key '{key_part}' in '{text}'"))?,
        })
    }
}

fn parse_key(name: &str) -> Option<Key> {
    use NamedKey::*;
    // Names come spelled many ways (Page_Down, page-down, ArrowUp); a
    // single character is the key itself.
    let joined: String;
    let name = if name.chars().count() > 1 {
        joined = name
            .chars()
            .filter(|c| !matches!(c, '_' | '-' | ' '))
            .collect();
        joined.as_str()
    } else {
        name
    };
    let named = match name {
        "enter" | "return" => Enter,
        "tab" => Tab,
        "space" => Space,
        "esc" | "escape" => Escape,
        "backspace" => Backspace,
        // Delete is Forward Delete, as Playwright, pyautogui and X11 name it
        // and agents mean it: `key delete` on selected cells should clear
        // them, and Backspace (the Mac's Delete key) opened LibreOffice's
        // Delete Contents dialog instead.
        "delete" | "forwarddelete" | "del" => ForwardDelete,
        "up" | "arrowup" => Up,
        "down" | "arrowdown" => Down,
        "left" | "arrowleft" => Left,
        "right" | "arrowright" => Right,
        "home" => Home,
        "end" => End,
        "pageup" | "pgup" | "prior" => PageUp,
        "pagedown" | "pgdn" | "next" => PageDown,
        _ => return symbol(name).map(Key::Char).or_else(|| other_key(name)),
    };
    Some(Key::Named(named))
}

/// Symbol keys by name, as X11 keysyms and agents spell them.
fn symbol(name: &str) -> Option<char> {
    Some(match name {
        "plus" => '+',
        "minus" | "hyphen" => '-',
        "asterisk" | "star" | "multiply" => '*',
        "slash" | "divide" => '/',
        "backslash" => '\\',
        "equal" | "equals" => '=',
        "comma" => ',',
        "period" | "dot" => '.',
        "semicolon" => ';',
        "colon" => ':',
        "apostrophe" | "quote" => '\'',
        "grave" | "backtick" => '`',
        "bracketleft" => '[',
        "bracketright" => ']',
        "underscore" => '_',
        _ => return None,
    })
}

/// A function key (f1 to f20) or a single character.
fn other_key(name: &str) -> Option<Key> {
    if let Some(number) = name.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
        return (1..=20)
            .contains(&number)
            .then_some(Key::Named(NamedKey::F(number)));
    }
    let mut chars = name.chars();
    let c = chars.next()?;
    chars.next().is_none().then_some(Key::Char(c))
}

impl fmt::Display for KeyCombo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let m = &self.modifiers;
        for (on, name) in [
            (m.ctrl, "ctrl"),
            (m.alt, "alt"),
            (m.shift, "shift"),
            (m.cmd, "cmd"),
            (m.function, "fn"),
        ] {
            if on {
                write!(f, "{name}+")?;
            }
        }
        match self.key {
            Key::Char(c) => write!(f, "{c}"),
            Key::Named(NamedKey::F(n)) => write!(f, "f{n}"),
            Key::Named(named) => write!(f, "{}", format!("{named:?}").to_lowercase()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_combos_and_aliases() {
        let undo = KeyCombo::parse("Cmd+Shift+Z").unwrap();
        assert!(undo.modifiers.cmd && undo.modifiers.shift && !undo.modifiers.alt);
        assert_eq!(undo.key, Key::Char('z'));
        assert_eq!(KeyCombo::parse("cmd++").unwrap().key, Key::Char('+'));
        assert_eq!(
            KeyCombo::parse("return").unwrap().key,
            Key::Named(NamedKey::Enter)
        );
        assert_eq!(KeyCombo::parse("opt+f12").unwrap().to_string(), "alt+f12");
    }

    #[test]
    fn rejects_unknown_names_with_the_reason() {
        assert!(KeyCombo::parse("hyper+a").unwrap_err().contains("hyper"));
        assert!(KeyCombo::parse("cmd+f99").is_err());
        assert!(KeyCombo::parse("cmd+ab").is_err());
    }

    #[test]
    fn takes_the_spellings_agents_use() {
        let page_down = Key::Named(NamedKey::PageDown);
        for name in ["cmd+Page_Down", "ctrl+PageDown", "page-down", "PgDn"] {
            assert_eq!(KeyCombo::parse(name).unwrap().key, page_down, "{name}");
        }
        assert_eq!(KeyCombo::parse("asterisk").unwrap().key, Key::Char('*'));
        assert_eq!(
            KeyCombo::parse("ArrowUp").unwrap().key,
            Key::Named(NamedKey::Up)
        );
        assert_eq!(KeyCombo::parse("cmd+-").unwrap().key, Key::Char('-'));
        assert_eq!(KeyCombo::parse("_").unwrap().key, Key::Char('_'));
    }

    #[test]
    fn delete_deletes_forward_and_backspace_backward() {
        let key = |name: &str| KeyCombo::parse(name).unwrap().key;
        assert_eq!(key("delete"), Key::Named(NamedKey::ForwardDelete));
        assert_eq!(key("Delete"), Key::Named(NamedKey::ForwardDelete));
        assert_eq!(key("backspace"), Key::Named(NamedKey::Backspace));
        assert_eq!(key("BackSpace"), Key::Named(NamedKey::Backspace));
    }
}
