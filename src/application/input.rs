//! Keys as the app reads them (ADR 0015, 0037). The terminal's own key events are converted
//! into these at the edge (`infra::runner`), so the application names no terminal crate. The
//! names and methods follow crossterm's, which is what the app used before.

/// A key: a character, or one of the keys the app gives a meaning. Any other key is `Other`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCode {
    Char(char),
    Enter,
    Esc,
    Tab,
    Backspace,
    Up,
    Down,
    PageUp,
    PageDown,
    Other,
}

/// The modifiers held with a key. `OTHER` stands for any the app does not read (Super, Hyper,
/// Meta), so a key with one of them never compares equal to the bare key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct KeyModifiers(u8);

impl KeyModifiers {
    pub const NONE: Self = Self(0);
    pub const SHIFT: Self = Self(1);
    pub const CONTROL: Self = Self(1 << 1);
    pub const ALT: Self = Self(1 << 2);
    pub const OTHER: Self = Self(1 << 3);

    /// All of `other` is held.
    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Any of `other` is held.
    pub fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
}

impl std::ops::BitOr for KeyModifiers {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for KeyModifiers {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// Whether the key went down, repeats or came up; only terminals that report releases send
/// the last two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyEventKind {
    Press,
    Repeat,
    Release,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
    pub kind: KeyEventKind,
}

#[cfg(test)]
impl KeyEvent {
    /// A key press, as most terminals report every key (tests build keys with it).
    pub fn new(code: KeyCode, modifiers: KeyModifiers) -> Self {
        Self {
            code,
            modifiers,
            kind: KeyEventKind::Press,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifiers_combine_and_are_tested_like_crossterms() {
        let ctrl_alt = KeyModifiers::CONTROL | KeyModifiers::ALT;
        assert!(ctrl_alt.contains(KeyModifiers::CONTROL));
        assert!(!ctrl_alt.contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT));
        assert!(ctrl_alt.intersects(KeyModifiers::ALT | KeyModifiers::SHIFT));
        assert!(!KeyModifiers::NONE.intersects(ctrl_alt));
        assert!(KeyModifiers::NONE.contains(KeyModifiers::NONE));
        assert_ne!(KeyModifiers::OTHER, KeyModifiers::NONE);
        let press = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
        assert_eq!(press.kind, KeyEventKind::Press);
    }
}
