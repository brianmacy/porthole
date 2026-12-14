//! Plays back what the viewer's user does.

use std::collections::BTreeSet;

use anyhow::Result;
use mac_sys::{
    display,
    input::{self, Mouse},
};
use proto::{Input, Size};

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
        const SHIFT: u64 = 1 << 17;
        const CONTROL: u64 = 1 << 18;
        const OPTION: u64 = 1 << 19;
        const COMMAND: u64 = 1 << 20;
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
