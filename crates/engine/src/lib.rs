//! Finds what changed on the screen, and applies the change at the viewer. See ADR 0006.
//!
//! The host keeps a copy of the picture that the viewer has once it has applied everything sent. Each new frame is compared
//! with that copy, so frames can be skipped at any time without losing a change.

mod flow;
mod motion;
mod picture;
mod pointer;
mod update;

pub use flow::{Arrivals, Flow};
pub use motion::{Motion, Wanted};
pub use picture::{Dirty, Frame, Picture, Rect};
pub use pointer::{pack, unpack};
pub use update::{Error, Receiver, Sender, Sent};
