//! Keyboard, mouse and scrolling, as if they came from devices attached to this Mac. See ADR 0001.

use std::{
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{self as cg, CGEventField as Field, CGEventFlags as Flags};

/// Shift, Control, Option, Command, Caps Lock and Fn.
pub const MODIFIERS: std::ops::RangeInclusive<u16> = 54..=63;
/// How long macOS may take to notice that keys were released.
const NOTICED_WITHIN: Duration = Duration::from_millis(100);
const POLL: Duration = Duration::from_millis(5);

/// Whether this program may control the Mac and take its keyboard.
pub fn is_allowed() -> bool {
    cg::CGPreflightPostEventAccess()
}

/// The same, but asks the user the first time.
pub fn allowed() -> bool {
    cg::CGRequestPostEventAccess()
}

fn post(event: &cg::CGEvent) {
    cg::CGEvent::post(cg::CGEventTapLocation::HIDEventTap, Some(event));
}

/// Presses or releases a key. `modifiers` are the bits of `NSEventModifierFlags`, including those of this key.
pub fn key(code: u16, down: bool, repeated: bool, modifiers: u64) -> Result<()> {
    let event = cg::CGEvent::new_keyboard_event(None, code, down).context("no keyboard event")?;
    fill(&event, code, repeated, modifiers);
    post(&event);
    Ok(())
}

/// Replaces what macOS guessed for a new event. Its guess has every modifier that it takes for held.
fn fill(event: &cg::CGEvent, code: u16, repeated: bool, modifiers: u64) {
    cg::CGEvent::set_flags(Some(event), own(code) | Flags(modifiers));
    let repeated = i64::from(repeated);
    cg::CGEvent::set_integer_value_field(Some(event), Field::KeyboardEventAutorepeat, repeated);
}

/// What macOS adds to every event of some keys, whatever is held.
fn own(code: u16) -> Flags {
    match code {
        // The arrows.
        123..=126 => Flags::MaskNumericPad | Flags::MaskSecondaryFn,
        // The keypad.
        65 | 67 | 69 | 75 | 76 | 78 | 81..=89 | 91 | 92 => Flags::MaskNumericPad,
        // F1 to F20, Clear, Help, Home, End, Page Up, Page Down and Forward Delete.
        64 | 71 | 79 | 80 | 96..=101 | 103 | 105..=107 | 109 | 111 | 113..=122 => {
            Flags::MaskSecondaryFn
        }
        _ => Flags(0),
    }
}

/// The bits of `NSEventModifierFlags` for a modifier key: one for the kind of key, one for exactly this key.
pub fn modifier(code: u16) -> u64 {
    match code {
        54 => 1 << 20 | 0x10,   // right command
        55 => 1 << 20 | 0x08,   // left command
        56 => 1 << 17 | 0x02,   // left shift
        57 => 1 << 16,          // caps lock
        58 => 1 << 19 | 0x20,   // left option
        59 => 1 << 18 | 0x01,   // left control
        60 => 1 << 17 | 0x04,   // right shift
        61 => 1 << 19 | 0x40,   // right option
        62 => 1 << 18 | 0x2000, // right control
        63 => 1 << 23,          // fn
        _ => 0,
    }
}

/// Releases every modifier that macOS takes for held, whoever pressed it. An arrow key is enough to make it think so of Fn, since
/// macOS also learns what is held from the flags of the events that programs post, and without a keyboard nothing corrects that.
/// Returns the names of those that it still takes for held a moment later. Without the permission it only looks, because macOS would
/// ask the user for it.
pub fn let_go() -> Result<Vec<&'static str>> {
    let codes = held_now();
    if codes.is_empty() || !is_allowed() {
        return Ok(names(&codes));
    }
    for code in codes {
        key(code, false, false, 0)?;
    }
    let started = Instant::now();
    loop {
        let codes = held_now();
        if codes.is_empty() || started.elapsed() > NOTICED_WITHIN {
            return Ok(names(&codes));
        }
        thread::sleep(POLL);
    }
}

fn held_now() -> Vec<u16> {
    use cg::{CGEventSource as Source, CGEventSourceStateID as State};
    // What the keyboards say, and what programs have added.
    let states = [State::HIDSystemState, State::CombinedSessionState];
    let flags = states.map(Source::flags_state);
    let is_down = |code| states.iter().any(|&state| Source::key_state(state, code));
    held(flags[0] | flags[1], is_down)
}

/// The modifier keys that are down or whose kind is in the `flags`.
fn held(flags: Flags, is_down: impl Fn(u16) -> bool) -> Vec<u16> {
    // Without the bits for exactly one key.
    let kind = |code| modifier(code) & !0xffff;
    MODIFIERS
        .filter(|&code| is_down(code) || flags.0 & kind(code) != 0)
        .collect()
}

/// Each name once.
fn names(codes: &[u16]) -> Vec<&'static str> {
    let mut names: Vec<_> = codes.iter().map(|&code| name(code)).collect();
    names.sort_unstable();
    names.dedup();
    names
}

fn name(code: u16) -> &'static str {
    match code {
        54 | 55 => "Command",
        56 | 60 => "Shift",
        57 => "Caps Lock",
        58 | 61 => "Option",
        59 | 62 => "Control",
        _ => "Fn",
    }
}

/// What the mouse does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mouse {
    /// Moves without a pressed button.
    Move,
    /// Moves with this button pressed.
    Drag(u8),
    /// Presses this button: 0 is left, 1 right.
    Down(u8),
    /// Releases this button.
    Up(u8),
}

/// Moves the mouse or clicks. `x` and `y` are in points on all displays together, `clicks` is 2 for a double click.
pub fn mouse(what: Mouse, (x, y): (f64, f64), clicks: u8, modifiers: u64) -> Result<()> {
    use cg::CGEventType as Type;
    let (button, types) = match what {
        Mouse::Move => (0, [Type::MouseMoved; 3]),
        Mouse::Drag(button) => (
            button,
            [
                Type::LeftMouseDragged,
                Type::RightMouseDragged,
                Type::OtherMouseDragged,
            ],
        ),
        Mouse::Down(button) => (
            button,
            [
                Type::LeftMouseDown,
                Type::RightMouseDown,
                Type::OtherMouseDown,
            ],
        ),
        Mouse::Up(button) => (
            button,
            [Type::LeftMouseUp, Type::RightMouseUp, Type::OtherMouseUp],
        ),
    };
    let kind = types[usize::from(button.min(2))];
    let button = cg::CGMouseButton(button.into());
    let event = cg::CGEvent::new_mouse_event(None, kind, CGPoint::new(x, y), button)
        .context("no mouse event")?;
    cg::CGEvent::set_flags(Some(&event), Flags(modifiers));
    cg::CGEvent::set_integer_value_field(Some(&event), Field::MouseEventClickState, clicks.into());
    post(&event);
    Ok(())
}

/// Scrolls by points. The phases are those of `NSEventPhase`, for trackpads.
pub fn scroll(x: i16, y: i16, phase: u8, momentum: u8, modifiers: u64) -> Result<()> {
    let event = scroll_event(x, y, phase, momentum, modifiers)?;
    post(&event);
    Ok(())
}

fn scroll_event(
    x: i16,
    y: i16,
    phase: u8,
    momentum: u8,
    modifiers: u64,
) -> Result<CFRetained<cg::CGEvent>> {
    let units = cg::CGScrollEventUnit::Pixel;
    let event = cg::CGEvent::new_scroll_wheel_event2(None, units, 2, y.into(), x.into(), 0)
        .context("no scroll event")?;
    cg::CGEvent::set_flags(Some(&event), Flags(modifiers));
    // Began, changed, ended, cancelled and may begin have other numbers in CoreGraphics than in AppKit.
    let phase = match phase {
        1 => 1,
        2 | 4 => 2,
        8 => 4,
        16 => 8,
        32 => 128,
        _ => 0,
    };
    let momentum = match momentum {
        1 => 1,
        4 => 2,
        8 | 16 => 3,
        _ => 0,
    };
    for (field, value) in [
        (Field::ScrollWheelEventScrollPhase, phase),
        (Field::ScrollWheelEventMomentumPhase, momentum),
    ] {
        cg::CGEvent::set_integer_value_field(Some(&event), field, value);
    }
    Ok(event)
}

#[cfg(test)]
mod tests {
    use objc2_app_kit::NSEvent;

    use super::*;

    const FN: u64 = 1 << 23;
    const PAD: u64 = 1 << 21;
    const LEFT: u16 = 123;

    /// The flags of an event that would be posted, made while macOS takes `stuck` for held. Nothing is posted.
    fn flags(code: u16, down: bool, modifiers: u64, stuck: u64) -> u64 {
        let event = cg::CGEvent::new_keyboard_event(None, code, down).unwrap();
        cg::CGEvent::set_flags(Some(&event), Flags(stuck));
        fill(&event, code, false, modifiers);
        cg::CGEvent::flags(Some(&event)).0
    }

    #[test]
    fn a_stuck_modifier_gets_into_no_event() {
        const COMMAND_AND_CONTROL: u64 = 1 << 20 | 1 << 18;
        for stuck in [0, FN | PAD, FN | 1 << 17 | 0x02] {
            // Q for the shortcut that locks, a letter, and one while the viewer's user holds Fn.
            assert_eq!(
                flags(12, true, COMMAND_AND_CONTROL, stuck),
                COMMAND_AND_CONTROL
            );
            assert_eq!(flags(0, true, 0, stuck), 0);
            assert_eq!(flags(0, true, FN, stuck), FN);
            // Fn itself, whose release has to end it.
            assert_eq!(flags(63, true, modifier(63), stuck), FN);
            assert_eq!(flags(63, false, 0, stuck), 0);
            // Left, Home, and 1 on the keypad.
            assert_eq!(flags(LEFT, true, 0, stuck), FN | PAD);
            assert_eq!(flags(LEFT, false, 0, stuck), FN | PAD);
            assert_eq!(flags(115, true, 0, stuck), FN);
            assert_eq!(flags(83, true, 0, stuck), PAD);
        }
    }

    #[test]
    fn macos_marks_the_same_keys() {
        // Knows nothing of what is held.
        let source =
            cg::CGEventSource::new(cg::CGEventSourceStateID::Private).expect("no event source");
        for code in (0..128).filter(|code| !MODIFIERS.contains(code)) {
            for down in [true, false] {
                let event = cg::CGEvent::new_keyboard_event(Some(&source), code, down).unwrap();
                let marked = cg::CGEvent::flags(Some(&event)).0 & (FN | PAD);
                assert_eq!(own(code).0, marked, "key {code}");
            }
        }
    }

    #[test]
    fn what_macos_takes_for_held_is_released() {
        let names = |flags, down: &[u16]| names(&held(Flags(flags), |code| down.contains(&code)));
        // As seen on a Mac that did not lock any more.
        assert_eq!(names(0x20a0_0000, &[63]), ["Fn"]);
        assert_eq!(names(0x20a0_0000, &[]), ["Fn"]);
        assert_eq!(names(0, &[63]), ["Fn"]);
        // Which of two is not always known, so both are released.
        assert_eq!(held(Flags(1 << 17), |_| false), [56, 60]);
        assert_eq!(names(1 << 17, &[]), ["Shift"]);
        assert_eq!(names(1 << 16, &[62]), ["Caps Lock", "Control"]);
        // Nothing, a keypad key, and a letter.
        assert!(names(0x2000_0100, &[]).is_empty());
        assert!(names(PAD, &[0]).is_empty());
    }

    #[test]
    fn apps_see_the_same_scrolling_as_on_the_other_mac() {
        // Began, changed, ended, cancelled, may begin, and a wheel without phases.
        let fingers = [1, 4, 8, 16, 32, 0].map(|phase| (phase, 0));
        // The same without the last one, after the fingers have left.
        let momentum = [1, 4, 8].map(|momentum| (0, momentum));
        for (phase, momentum) in fingers.into_iter().chain(momentum) {
            let event = scroll_event(-3, 17, phase, momentum, 0).unwrap();
            let event = NSEvent::eventWithCGEvent(&event).unwrap();
            let got = (event.phase().0, event.momentumPhase().0);
            assert_eq!(got, (phase.into(), momentum.into()));
            let moved = (event.scrollingDeltaX(), event.scrollingDeltaY());
            assert_eq!(moved, (-3.0, 17.0));
            assert!(event.hasPreciseScrollingDeltas());
        }
    }
}
