//! Keyboard, mouse and scrolling, as if they came from devices attached to this Mac. See ADR 0001.

use anyhow::{Context, Result};
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{self as cg, CGEventField as Field, CGEventFlags as Flags};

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
    // macOS marks keys such as the arrows by itself. The rest of its guess comes from an attached keyboard.
    let own = cg::CGEvent::flags(Some(&event)) & (Flags::MaskNumericPad | Flags::MaskSecondaryFn);
    cg::CGEvent::set_flags(Some(&event), own | Flags(modifiers));
    let repeated = i64::from(repeated);
    cg::CGEvent::set_integer_value_field(Some(&event), Field::KeyboardEventAutorepeat, repeated);
    post(&event);
    Ok(())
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
