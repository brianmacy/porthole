//! Plays back what the viewer's user does.

use std::{collections::BTreeSet, time::Instant};

use anyhow::Result;
use mac_sys::{
    display,
    input::{self, Mouse},
    password::Typing,
};
use proto::{Input, Secret, Size, UNLOCKS_WITHIN};
use tracing::warn;
use zeroize::{Zeroize, Zeroizing};

/// Remembers what is pressed, so that nothing stays pressed when the viewer goes away.
pub struct Player {
    display: u32,
    size: Size,
    held: Held,
    /// In points on all displays together.
    pointer: (f64, f64),
}

impl Player {
    pub fn new(display: u32, size: Size) -> Self {
        Self {
            display,
            size,
            held: Held::default(),
            pointer: (0.0, 0.0),
        }
    }

    pub fn play(&mut self, input: Input) -> Result<()> {
        match input {
            Input::Key {
                code,
                down,
                repeated,
            } => {
                self.held.key(code, down);
                input::key(code, down, repeated, self.held.modifiers())
            }
            Input::Pointer { x, y } => {
                let origin = display::origin(self.display);
                // Two pixels per point, see `Virtual::resize`.
                let point = |at: u16, max: usize| f64::from(at).min(max as f64 - 1.0) / 2.0;
                self.pointer = (
                    origin.0 + point(x, self.size.width()),
                    origin.1 + point(y, self.size.height()),
                );
                self.stay()
            }
            Input::Button {
                button,
                down,
                clicks,
            } => self.button(button, down, clicks),
            Input::Scroll {
                x,
                y,
                phase,
                momentum,
            } => input::scroll(x, y, phase, momentum, self.held.modifiers()),
            Input::Release => self.release(),
        }
    }

    /// Where the mouse is, in points on all displays together.
    pub fn pointer(&self) -> (f64, f64) {
        self.pointer
    }

    /// Whether any key or button is pressed.
    pub fn holds_any(&self) -> bool {
        !self.held.keys.is_empty() || !self.held.buttons.is_empty()
    }

    /// Whether this button is pressed.
    pub fn holds(&self, button: u8) -> bool {
        self.held.buttons.contains(&button)
    }

    /// Moves the mouse to where it is, so that apps look at it once more.
    pub fn stay(&self) -> Result<()> {
        let what = self.held.button().map_or(Mouse::Move, Mouse::Drag);
        input::mouse(what, self.pointer, 0, self.held.modifiers())
    }

    /// Presses and releases a key.
    pub fn tap(&self, code: u16) -> Result<()> {
        input::key(code, true, false, self.held.modifiers())?;
        input::key(code, false, false, self.held.modifiers())
    }

    /// Presses or releases a button where the mouse is.
    pub fn button(&mut self, button: u8, down: bool, clicks: u8) -> Result<()> {
        let what = if down {
            self.held.buttons.insert(button);
            Mouse::Down(button)
        } else {
            self.held.buttons.remove(&button);
            Mouse::Up(button)
        };
        input::mouse(what, self.pointer, clicks, self.held.modifiers())
    }

    /// Releases everything.
    pub fn release(&mut self) -> Result<()> {
        while let Some(button) = self.held.button() {
            self.button(button, false, 1)?;
        }
        while let Some(code) = self.held.keys.pop_first() {
            input::key(code, false, false, self.held.modifiers())?;
        }
        Ok(())
    }
}

const SHIFT: u64 = 1 << 17;
const CONTROL: u64 = 1 << 18;
const OPTION: u64 = 1 << 19;
const COMMAND: u64 = 1 << 20;

/// What the viewer's user ended with Return or a click while the desktop was hidden.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    /// What they typed: maybe the password.
    Line(Secret),
    /// They moved around in it or used a shortcut, so what is in the field is not known.
    Edited,
}

/// What the viewer's user types while the desktop is hidden, as text: it may be the password that unlocks it. See ADR 0002.
pub struct Typed {
    held: Held,
    typing: Typing,
    /// What they type now. Never longer than [`Secret::MAX`], so that it stays where it is in memory and is wiped there.
    line: Zeroizing<String>,
    /// Whether they have edited the line in a way that is not followed here: then it is not what is in the field.
    edited: bool,
    /// What they ended last, with Return or a click, and when.
    ended: Option<(Instant, Ended)>,
}

impl Default for Typed {
    fn default() -> Self {
        Self {
            held: Held::default(),
            typing: Typing::default(),
            line: Zeroizing::new(String::with_capacity(Secret::MAX)),
            edited: false,
            ended: None,
        }
    }
}

impl Typed {
    /// Follows what the user does. Returns what they have just ended, if anything.
    pub fn input(&mut self, input: Input) -> Option<Ended> {
        const RETURN: u16 = 36;
        const TAB: u16 = 48;
        const DELETE: u16 = 51;
        const ESCAPE: u16 = 53;
        const ENTER: u16 = 76;
        // Such as the arrows, Home, End and Forward Delete, which move in the line or delete after where they are.
        const MOVING: [u16; 7] = [115, 117, 119, 123, 124, 125, 126];
        // Shift, Control, Option, Command, Caps Lock and Fn.
        const MODIFIERS: std::ops::RangeInclusive<u16> = 54..=63;
        match input {
            Input::Key { code, down, .. } => {
                self.held.key(code, down);
                if !down {
                    return None;
                }
                let modifiers = self.held.modifiers();
                match code {
                    RETURN | ENTER => return Some(self.end()),
                    // Another field, or an empty one.
                    TAB | ESCAPE => self.clear(),
                    // Such as Option-Delete, which deletes a word, though in a password field macOS does not show where it starts.
                    DELETE if modifiers & (OPTION | COMMAND | CONTROL) != 0 => {
                        self.edited |= !self.line.is_empty();
                    }
                    DELETE => {
                        self.line.pop();
                    }
                    _ if MOVING.contains(&code) => self.edited |= !self.line.is_empty(),
                    // Such as Command-A or Command-V.
                    _ if !MODIFIERS.contains(&code) && modifiers & (COMMAND | CONTROL) != 0 => {
                        self.edited = true;
                    }
                    _ => match self.typing.key(code, self.held.modifiers()) {
                        Ok(text) if self.line.len() + text.len() <= Secret::MAX => {
                            self.line.push_str(&text);
                        }
                        Ok(_) => self.clear(),
                        Err(e) => {
                            // A password that is checked then is wrong, and the viewer's user hears why.
                            warn!("could not tell what was typed: {e:#}");
                            self.clear();
                        }
                    },
                }
                None
            }
            // Such as the arrow next to the password. The field keeps what is in it if it was not that.
            Input::Button { down: true, .. } if !self.line.is_empty() || self.edited => {
                Some(self.end())
            }
            Input::Button { .. } | Input::Pointer { .. } | Input::Scroll { .. } => None,
            Input::Release => {
                self.held = Held::default();
                None
            }
        }
    }

    /// What the user ended just now, if they did: maybe the password that has unlocked the screen.
    pub fn just_ended(&self) -> Option<&Ended> {
        let (at, ended) = self.ended.as_ref()?;
        (at.elapsed() < UNLOCKS_WITHIN).then_some(ended)
    }

    /// Forgets what was ended, once somebody else has it.
    pub fn forget(&mut self) {
        self.ended = None;
    }

    fn end(&mut self) -> Ended {
        let ended = if self.edited {
            Ended::Edited
        } else {
            let mut text = String::with_capacity(Secret::MAX);
            text.push_str(&self.line);
            Ended::Line(Secret::new(text))
        };
        self.clear();
        self.ended = Some((Instant::now(), ended.clone()));
        ended
    }

    fn clear(&mut self) {
        self.line.zeroize();
        self.edited = false;
    }
}

#[derive(Debug, Default)]
struct Held {
    keys: BTreeSet<u16>,
    buttons: BTreeSet<u8>,
}

impl Held {
    fn key(&mut self, code: u16, down: bool) {
        if down {
            self.keys.insert(code);
        } else {
            self.keys.remove(&code);
        }
    }

    fn button(&self) -> Option<u8> {
        self.buttons.first().copied()
    }

    /// The bits of `NSEventModifierFlags` for the held keys: one for the kind of key, one for exactly this key.
    fn modifiers(&self) -> u64 {
        let bits = |code: &u16| match code {
            54 => COMMAND | 0x10,
            55 => COMMAND | 0x08,
            56 => SHIFT | 0x02,
            57 => 1 << 16, // caps lock
            58 => OPTION | 0x20,
            59 => CONTROL | 0x01,
            60 => SHIFT | 0x04,
            61 => OPTION | 0x40,
            62 => CONTROL | 0x2000,
            63 => 1 << 23, // fn
            _ => 0,
        };
        self.keys.iter().map(bits).fold(0, |all, bit| all | bit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(ended: Option<Ended>) -> Secret {
        match ended {
            Some(Ended::Line(line)) => line,
            other => panic!("not a line: {other:?}"),
        }
    }

    fn key(typed: &mut Typed, code: u16) -> Option<Ended> {
        let pressed = typed.input(Input::Key {
            code,
            down: true,
            repeated: false,
        });
        let released = typed.input(Input::Key {
            code,
            down: false,
            repeated: false,
        });
        assert!(released.is_none());
        pressed
    }

    #[test]
    fn only_the_last_line_counts() {
        const A: u16 = 0;
        const S: u16 = 1;
        const RETURN: u16 = 36;
        const DELETE: u16 = 51;
        const SHIFT: u16 = 56;
        let mut typed = Typed::default();
        assert!(typed.just_ended().is_none());
        for code in [S, A, RETURN, A, S, DELETE] {
            key(&mut typed, code);
        }
        typed.input(Input::Key {
            code: SHIFT,
            down: true,
            repeated: false,
        });
        key(&mut typed, S);
        let ended = line(key(&mut typed, RETURN));
        // Whatever the layout makes of these keys.
        let mut typing = Typing::default();
        let a = typing.key(A, 0).unwrap();
        let big_s = typing.key(S, 1 << 17 | 0x02).unwrap();
        assert_eq!(ended.expose(), format!("{}{}", a.as_str(), big_s.as_str()));
        assert_eq!(typed.just_ended(), Some(&Ended::Line(ended.clone())));
        // A click after that changes nothing, but one after typing ends that.
        let click = Input::Button {
            button: 0,
            down: true,
            clicks: 1,
        };
        assert!(typed.input(click).is_none());
        assert_eq!(typed.just_ended(), Some(&Ended::Line(ended)));
        typed.input(Input::Key {
            code: SHIFT,
            down: false,
            repeated: false,
        });
        key(&mut typed, A);
        assert_eq!(line(typed.input(click)).expose(), a.as_str());
        typed.forget();
        assert!(typed.just_ended().is_none());
    }

    /// Moving in the line or using a shortcut is not followed, so what is in the field is not known then.
    #[test]
    fn an_edited_line_is_not_known() {
        const A: u16 = 0;
        const RETURN: u16 = 36;
        const TAB: u16 = 48;
        const DELETE: u16 = 51;
        const COMMAND: u16 = 55;
        const OPTION: u16 = 58;
        const LEFT: u16 = 123;
        let hold = |typed: &mut Typed, code, down| {
            typed.input(Input::Key {
                code,
                down,
                repeated: false,
            })
        };
        let mut typed = Typed::default();
        // Nothing to move in yet.
        key(&mut typed, LEFT);
        key(&mut typed, A);
        assert!(matches!(key(&mut typed, RETURN), Some(Ended::Line(_))));
        for edit in [&[A, LEFT, A][..], &[A, A, OPTION, DELETE], &[COMMAND, A]] {
            for &code in edit {
                if code == OPTION || code == COMMAND {
                    hold(&mut typed, code, true);
                } else {
                    key(&mut typed, code);
                }
            }
            hold(&mut typed, OPTION, false);
            hold(&mut typed, COMMAND, false);
            assert_eq!(key(&mut typed, RETURN), Some(Ended::Edited));
            assert_eq!(typed.just_ended(), Some(&Ended::Edited));
        }
        // Holding Command alone is no shortcut, and an empty field starts again.
        hold(&mut typed, COMMAND, true);
        hold(&mut typed, COMMAND, false);
        key(&mut typed, A);
        assert!(matches!(key(&mut typed, RETURN), Some(Ended::Line(_))));
        key(&mut typed, A);
        key(&mut typed, LEFT);
        key(&mut typed, TAB);
        key(&mut typed, A);
        assert!(matches!(key(&mut typed, RETURN), Some(Ended::Line(_))));
    }

    /// What may be a password is never moved, so no copy of it stays behind unwiped.
    #[test]
    fn the_line_stays_where_it_is() {
        const A: u16 = 0;
        const RETURN: u16 = 36;
        const TAB: u16 = 48;
        let mut typed = Typed::default();
        let at = typed.line.as_ptr();
        for _ in 0..=Secret::MAX {
            key(&mut typed, A);
            assert_eq!(typed.line.as_ptr(), at);
        }
        // Too long for a password, so it starts again.
        assert!(typed.line.len() < Secret::MAX);
        key(&mut typed, TAB);
        assert!(typed.line.is_empty());
        key(&mut typed, A);
        line(key(&mut typed, RETURN));
        assert_eq!(typed.line.as_ptr(), at);
    }

    #[test]
    fn modifiers_last_as_long_as_their_keys() {
        let mut held = Held::default();
        held.key(55, true);
        held.key(8, true);
        assert_eq!(held.modifiers(), 1 << 20 | 0x08);
        // The other command key does not end it.
        held.key(54, true);
        held.key(54, false);
        assert_eq!(held.modifiers(), 1 << 20 | 0x08);
        held.key(55, false);
        assert_eq!(held.modifiers(), 0);
    }
}
