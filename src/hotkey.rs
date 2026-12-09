use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Hotkey {
    key: u16,
    modifiers: Modifiers,
}

const CTRL_SHIFT: Modifiers = Modifiers {
    ctrl: true,
    shift: true,
    alt: false,
};
pub(crate) const OPEN_SETTINGS: Hotkey = ctrl_shift(b'U');
pub(crate) const TOGGLE_SUBTITLES: Hotkey = ctrl_shift(b'Y');
pub(crate) const CHANNEL_HOTKEYS: [Option<Hotkey>; crate::radio::Channel::ALL.len()] = [
    Some(ctrl_shift(b'1')),
    Some(ctrl_shift(b'2')),
    Some(ctrl_shift(b'3')),
    Some(ctrl_shift(b'4')),
];

const fn ctrl_shift(key: u8) -> Hotkey {
    Hotkey {
        key: key as u16,
        modifiers: CTRL_SHIFT,
    }
}

const INVALID_PRIMARY_KEY: &str = "使用字母、数字或 F1–F24 作为主键。";

impl Hotkey {
    pub fn from_virtual_key(key: u16, modifiers: Modifiers) -> Result<Self, &'static str> {
        if !matches!(key, 0x30..=0x39 | 0x41..=0x5a | 0x70..=0x87) {
            return Err(INVALID_PRIMARY_KEY);
        }
        if modifiers == Modifiers::default() {
            return Err("请至少加一个修饰键，例如 Ctrl+Shift+1。");
        }
        Ok(Self { key, modifiers })
    }
}

impl FromStr for Hotkey {
    type Err = &'static str;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let mut parts = input.rsplit('+');
        let main = parts.next().unwrap_or_default().trim().to_ascii_uppercase();
        let key = match main.as_bytes() {
            [key @ (b'A'..=b'Z' | b'0'..=b'9')] => u16::from(*key),
            _ => main
                .strip_prefix('F')
                .and_then(|number| number.parse::<u16>().ok())
                .filter(|number| (1..=24).contains(number))
                .map(|number| 0x6f + number)
                .ok_or(INVALID_PRIMARY_KEY)?,
        };

        let mut modifiers = Modifiers::default();
        for part in parts {
            let flag = match part.trim().to_ascii_lowercase().as_str() {
                "ctrl" => &mut modifiers.ctrl,
                "shift" => &mut modifiers.shift,
                "alt" => &mut modifiers.alt,
                _ => return Err("组合键使用 Ctrl、Shift 或 Alt，例如 Ctrl+Shift+1。"),
            };
            if *flag {
                return Err("组合键的修饰键不能重复。");
            }
            *flag = true;
        }
        Self::from_virtual_key(key, modifiers)
    }
}

impl TryFrom<String> for Hotkey {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<Hotkey> for String {
    fn from(value: Hotkey) -> Self {
        value.to_string()
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.modifiers.ctrl {
            f.write_str("Ctrl+")?;
        }
        if self.modifiers.shift {
            f.write_str("Shift+")?;
        }
        if self.modifiers.alt {
            f.write_str("Alt+")?;
        }
        match self.key {
            0x70..=0x87 => write!(f, "F{}", self.key - 0x6f),
            _ => write!(f, "{}", char::from(self.key as u8)),
        }
    }
}

/// Tracks the primary key even while the game is unfocused, so a held key
/// cannot activate a shortcut on focus change, modifier change, or rebinding.
#[cfg(any(windows, test))]
#[derive(Default)]
pub(crate) struct KeyPress {
    previous: Option<(Hotkey, bool)>,
}

#[cfg(any(windows, test))]
impl KeyPress {
    pub fn pressed(
        &mut self,
        shortcut: Option<Hotkey>,
        is_down: impl Fn(u16) -> bool,
        modifiers: Modifiers,
        active: bool,
    ) -> bool {
        let now = shortcut.map(|key| (key, is_down(key.key)));
        let previous = std::mem::replace(&mut self.previous, now);
        match (previous, now) {
            (Some((before, false)), Some((after, true))) => {
                active && before == after && after.modifiers == modifiers
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_use_canonical_names_and_require_modifiers() {
        assert_eq!(" shift + CTRL + u ".parse::<Hotkey>(), Ok(OPEN_SETTINGS));
        assert_eq!("alt+f24".parse::<Hotkey>().unwrap().to_string(), "Alt+F24");
        for invalid in ["U", "Shift+F25", "Ctrl+Ctrl+A", "Win+A", "Ctrl+", "+Alt+3"] {
            assert!(invalid.parse::<Hotkey>().is_err(), "{invalid}");
        }
    }

    #[test]
    fn only_new_foreground_presses_with_exact_modifiers_activate() {
        let mut key = KeyPress::default();
        let wrong = Modifiers {
            alt: true,
            ..CTRL_SHIFT
        };
        assert!(!key.pressed(Some(OPEN_SETTINGS), |_| false, CTRL_SHIFT, true));
        assert!(!key.pressed(Some(OPEN_SETTINGS), |_| true, wrong, true));
        assert!(!key.pressed(Some(OPEN_SETTINGS), |_| true, CTRL_SHIFT, true));
        assert!(!key.pressed(Some(OPEN_SETTINGS), |_| false, CTRL_SHIFT, true));
        assert!(!key.pressed(Some(OPEN_SETTINGS), |_| true, CTRL_SHIFT, false));
        assert!(!key.pressed(Some(OPEN_SETTINGS), |_| true, CTRL_SHIFT, true));
        assert!(!key.pressed(Some(OPEN_SETTINGS), |_| false, CTRL_SHIFT, true));
        assert!(key.pressed(Some(OPEN_SETTINGS), |_| true, CTRL_SHIFT, true));
        assert!(!key.pressed(Some(OPEN_SETTINGS), |_| true, CTRL_SHIFT, true));
        assert!(!key.pressed(Some(TOGGLE_SUBTITLES), |_| true, CTRL_SHIFT, true));
        assert!(!key.pressed(None, |_| true, CTRL_SHIFT, true));
    }
}
