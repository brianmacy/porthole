//! Porthole's icon in the menu bar, and its menu. See ADR 0015.

use std::{cell::RefCell, ptr::null_mut};

use anyhow::{Context, Result};
use block2::RcBlock;
use dispatch2::{MainThreadBound, run_on_main};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{Bool, ProtocolObject},
    sel,
};
use objc2_app_kit::{
    NSBezierPath, NSBitmapImageRep, NSColor, NSCompositingOperation, NSDeviceRGBColorSpace,
    NSGraphicsContext, NSImage, NSLineCapStyle, NSMenu, NSMenuDelegate, NSMenuItem, NSStatusBar,
    NSStatusItem, NSVariableStatusItemLength,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString, ns_string};

/// Width and height of the icon in points, as macOS's own.
const SIDE: f64 = 18.0;
const CENTER: f64 = SIDE / 2.0;
/// The middle of the porthole's rim, which is thick and solid, unlike Spotlight's thin glass with a handle.
const RING: f64 = 6.6;
const RING_WIDTH: f64 = 3.6;
/// Cut out of the rim, evenly around it, none straight up, down or sideways.
const RIVETS: usize = 8;
const RIVET_RADIUS: f64 = 0.8;
const WAVE_WIDTH: f64 = 1.3;
/// Slightly more than the rim leaves inside, so that no gap shows.
const GLASS: f64 = 4.9;
/// Up and to the right in the window, as in the app's icon. Much smaller than the badge, and inside the rim while the badge is outside.
const MOON: (f64, f64) = (10.7, 7.1);
const MOON_RADIUS: f64 = 1.2;
const BADGE: (f64, f64) = (15.0, 3.0);
const BADGE_RADIUS: f64 = 2.2;
/// Around the badge, so that it stands apart from the rim.
const BADGE_GAP: f64 = 3.5;
/// How much of the icon shows while the service cannot be reached.
const FAINT: f64 = 0.45;

/// What is behind the glass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    /// A wave and the moon: as usual.
    Ring,
    /// The glass is filled: somebody is connected.
    Connected,
    /// A closed cover, faint: the service cannot be reached.
    Closed,
}

/// How the icon looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    /// What the glass shows.
    pub glyph: Glyph,
    /// A dot at the top right: an update is ready.
    pub badge: bool,
}

/// One line of the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// Can be chosen if `enabled`. `detail` is a second, smaller line.
    Item {
        /// Comes back in [`Choice::Picked`].
        key: String,
        /// What it says.
        title: String,
        /// Below the title, smaller.
        detail: Option<String>,
        /// Whether it can be chosen.
        enabled: bool,
    },
    /// The title of the lines that follow.
    Heading(String),
    /// A line between groups.
    Separator,
}

/// What the user does with the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// The user chose the line with this key, as it was when they clicked.
    Picked(String),
    /// The menu is about to open, a good moment to look for news.
    Opening,
}

fn circle(x: f64, y: f64, radius: f64) -> Retained<NSBezierPath> {
    let corner = CGPoint::new(x - radius, y - radius);
    let size = CGSize::new(2.0 * radius, 2.0 * radius);
    NSBezierPath::bezierPathWithOvalInRect(CGRect::new(corner, size))
}

/// From `from` to `to` with the control point `control` of a quadratic curve.
fn quadratic(path: &NSBezierPath, from: CGPoint, control: CGPoint, to: CGPoint) {
    let third = |a: f64, b: f64| a + 2.0 / 3.0 * (b - a);
    path.curveToPoint_controlPoint1_controlPoint2(
        to,
        CGPoint::new(third(from.x, control.x), third(from.y, control.y)),
        CGPoint::new(third(to.x, control.x), third(to.y, control.y)),
    );
}

fn stroke(path: &NSBezierPath, width: f64) {
    path.setLineWidth(width);
    path.setLineCapStyle(NSLineCapStyle::Round);
    path.stroke();
}

/// Draws `paths` as holes in what is drawn already.
fn cut(paths: impl FnOnce()) {
    if let Some(context) = NSGraphicsContext::currentContext() {
        let before = context.compositingOperation();
        context.setCompositingOperation(NSCompositingOperation::Clear);
        paths();
        context.setCompositingOperation(before);
    }
}

/// Where the rivets are: between the straight directions, so the rim stays whole at the top, bottom and sides.
fn rivets() -> impl Iterator<Item = (f64, f64)> {
    (0..RIVETS).map(|i| {
        let angle = std::f64::consts::TAU * (i as f64 + 0.5) / RIVETS as f64;
        (CENTER + RING * angle.cos(), CENTER + RING * angle.sin())
    })
}

/// Draws into the current graphics context, in units of [`SIDE`] with y going down.
fn draw(look: Look) {
    let alpha = if look.glyph == Glyph::Closed {
        FAINT
    } else {
        1.0
    };
    NSColor::colorWithWhite_alpha(0.0, alpha).set();
    stroke(&circle(CENTER, CENTER, RING), RING_WIDTH);
    cut(|| {
        for (x, y) in rivets() {
            circle(x, y, RIVET_RADIUS).fill();
        }
    });
    match look.glyph {
        Glyph::Ring => {
            let wave = NSBezierPath::bezierPath();
            let (left, middle, right) = (5.6, 9.0, 12.4);
            let level = 9.5;
            wave.moveToPoint(CGPoint::new(left, level));
            let up = CGPoint::new((left + middle) / 2.0, level - 2.0);
            quadratic(
                &wave,
                CGPoint::new(left, level),
                up,
                CGPoint::new(middle, level),
            );
            let down = CGPoint::new((middle + right) / 2.0, level + 2.0);
            quadratic(
                &wave,
                CGPoint::new(middle, level),
                down,
                CGPoint::new(right, level),
            );
            stroke(&wave, WAVE_WIDTH);
            circle(MOON.0, MOON.1, MOON_RADIUS).fill();
        }
        Glyph::Connected => {
            circle(CENTER, CENTER, GLASS).fill();
            cut(|| circle(MOON.0, MOON.1, MOON_RADIUS).fill());
        }
        Glyph::Closed => {
            for (y, inset) in [(8.0, 6.0), (10.2, 6.0)] {
                let bar = NSBezierPath::bezierPath();
                bar.moveToPoint(CGPoint::new(inset, y));
                bar.lineToPoint(CGPoint::new(SIDE - inset, y));
                stroke(&bar, 1.3);
            }
        }
    }
    if look.badge {
        cut(|| circle(BADGE.0, BADGE.1, BADGE_GAP).fill());
        NSColor::blackColor().set();
        circle(BADGE.0, BADGE.1, BADGE_RADIUS).fill();
    }
}

/// The icon for the menu bar, which macOS colors as its own.
fn image(look: Look) -> Retained<NSImage> {
    let handler = RcBlock::new(move |area: CGRect| {
        let transform = objc2_foundation::NSAffineTransform::transform();
        transform.scaleBy(area.size.width / SIDE);
        objc2_app_kit::NSAffineTransformNSAppKitAdditions::concat(&*transform);
        draw(look);
        Bool::YES
    });
    let image =
        NSImage::imageWithSize_flipped_drawingHandler(CGSize::new(SIDE, SIDE), true, &handler);
    image.setTemplate(true);
    image
}

/// The icon as a PNG with `side` pixels, black on clear.
pub fn glyph_png(look: Look, side: usize) -> Result<Vec<u8>> {
    let pixels = isize::try_from(side)?;
    // SAFETY: without planes AppKit allocates them itself, and the numbers fit together.
    let bitmap = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(), null_mut(), pixels, pixels, 8, 4, true, false, NSDeviceRGBColorSpace, 0, 0,
        )
    }
    .context("no memory for the icon")?;
    let context =
        NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap).context("no context")?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    // Bitmaps have y going up.
    let transform = objc2_foundation::NSAffineTransform::transform();
    transform.translateXBy_yBy(0.0, side as f64);
    transform.scaleXBy_yBy(side as f64 / SIDE, -(side as f64) / SIDE);
    objc2_app_kit::NSAffineTransformNSAppKitAdditions::concat(&*transform);
    draw(look);
    NSGraphicsContext::restoreGraphicsState_class();
    crate::porthole::png(&bitmap)
}

struct State {
    handler: Box<dyn Fn(Choice)>,
    /// What the tags of the menu's items count.
    keys: RefCell<Vec<String>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Controller does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = State]
    struct Controller;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Controller {}

    // SAFETY: the signature matches NSMenuDelegate.
    unsafe impl NSMenuDelegate for Controller {
        #[unsafe(method(menuWillOpen:))]
        fn opening(&self, _: &NSMenu) {
            (self.ivars().handler)(Choice::Opening);
        }
    }

    impl Controller {
        #[unsafe(method(pick:))]
        fn pick(&self, sender: &NSMenuItem) {
            let key = usize::try_from(sender.tag())
                .ok()
                .and_then(|tag| self.ivars().keys.borrow().get(tag).cloned());
            if let Some(key) = key {
                (self.ivars().handler)(Choice::Picked(key));
            }
        }
    }
);

struct Parts {
    item: Retained<NSStatusItem>,
    menu: Retained<NSMenu>,
    controller: Retained<Controller>,
    shown: RefCell<Option<(Look, Vec<Line>)>>,
}

/// The icon in the menu bar, usable from any thread except the main one. Hidden until it is shown.
pub struct StatusItem(MainThreadBound<Parts>);

impl StatusItem {
    /// `handler` runs on the main thread.
    pub fn new(handler: impl Fn(Choice) + Send + 'static) -> Self {
        run_on_main(|main| {
            let controller = Controller::alloc(main).set_ivars(State {
                handler: Box::new(handler),
                keys: RefCell::default(),
            });
            // SAFETY: plain NSObject init on a freshly allocated object.
            let controller: Retained<Controller> = unsafe { msg_send![super(controller), init] };
            let item =
                NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
            item.setVisible(false);
            let menu = NSMenu::new(main);
            menu.setAutoenablesItems(false);
            menu.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
            item.setMenu(Some(&menu));
            if let Some(button) = item.button(main) {
                button.setToolTip(Some(ns_string!("Porthole")));
            }
            let parts = Parts {
                item,
                menu,
                controller,
                shown: RefCell::default(),
            };
            Self(MainThreadBound::new(parts, main))
        })
    }

    /// Shows the icon with these lines. Changes nothing that is shown already, so an open menu stays as it is.
    pub fn show(&self, look: Look, lines: Vec<Line>) {
        run_on_main(|main| {
            let parts = self.0.get(main);
            let shown = Some((look, lines));
            if *parts.shown.borrow() != shown {
                parts.fill(
                    main,
                    shown.as_ref().map(|(look, lines)| (*look, &lines[..])),
                );
                *parts.shown.borrow_mut() = shown;
            }
            parts.item.setVisible(true);
        });
    }

    /// Takes the icon out of the menu bar until it is shown again.
    pub fn hide(&self) {
        run_on_main(|main| self.0.get(main).item.setVisible(false));
    }
}

impl Parts {
    fn fill(&self, main: MainThreadMarker, shown: Option<(Look, &[Line])>) {
        let Some((look, lines)) = shown else { return };
        if let Some(button) = self.item.button(main) {
            button.setImage(Some(&image(look)));
        }
        self.menu.removeAllItems();
        let mut keys = self.controller.ivars().keys.borrow_mut();
        keys.clear();
        for line in lines {
            let item = match line {
                Line::Separator => NSMenuItem::separatorItem(main),
                Line::Heading(title) => {
                    NSMenuItem::sectionHeaderWithTitle(&NSString::from_str(title), main)
                }
                Line::Item {
                    key,
                    title,
                    detail,
                    enabled,
                } => {
                    // SAFETY: Controller implements pick: for a menu item.
                    let item = unsafe {
                        NSMenuItem::initWithTitle_action_keyEquivalent(
                            NSMenuItem::alloc(main),
                            &NSString::from_str(title),
                            Some(sel!(pick:)),
                            ns_string!(""),
                        )
                    };
                    // SAFETY: the controller lives as long as the menu, in the same Parts.
                    unsafe { item.setTarget(Some(&self.controller)) };
                    item.setSubtitle(detail.as_deref().map(NSString::from_str).as_deref());
                    item.setEnabled(*enabled);
                    item.setTag(isize::try_from(keys.len()).unwrap_or(isize::MAX));
                    keys.push(key.clone());
                    item
                }
            };
            self.menu.addItem(&item);
        }
    }
}

#[cfg(test)]
mod tests {
    use objc2_foundation::NSData;

    use super::*;

    /// How opaque each pixel is, row by row from the top.
    fn alpha(look: Look, side: usize) -> Vec<Vec<u8>> {
        let png = glyph_png(look, side).unwrap();
        let bitmap = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(&png)).unwrap();
        (0..side)
            .map(|y| {
                (0..side)
                    .map(|x| {
                        let color = bitmap.colorAtX_y(x as isize, y as isize).unwrap();
                        (color.alphaComponent() * 255.0).round() as u8
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn the_glyph_shows_its_state() {
        // Twice the size, as on a Retina screen: a point is two pixels.
        let side = 36;
        let at =
            |pixels: &Vec<Vec<u8>>, x: f64, y: f64| pixels[(y * 2.0) as usize][(x * 2.0) as usize];
        let look = |glyph, badge| alpha(Look { glyph, badge }, side);
        let ring = look(Glyph::Ring, false);
        let connected = look(Glyph::Connected, false);
        let closed = look(Glyph::Closed, false);
        let badged = look(Glyph::Ring, true);
        // The rim at the bottom, which the badge does not touch, and a rivet cut out of it at the bottom left.
        let rivet = rivets().nth(2).unwrap();
        assert!(rivet.0 < CENTER && rivet.1 > CENTER);
        for pixels in [&ring, &connected, &badged] {
            assert!(at(pixels, CENTER, CENTER + RING) > 200);
            assert!(at(pixels, rivet.0, rivet.1) < 50);
        }
        // The moon: a dot in the window, cut out of it while the glass is filled, and gone behind the closed cover.
        let moon = |pixels: &Vec<Vec<u8>>| at(pixels, MOON.0, MOON.1);
        assert!(moon(&ring) > 200 && moon(&badged) > 200);
        assert!(moon(&connected) < 50 && moon(&closed) < 50);
        // The glass is filled only while somebody is connected.
        assert!(at(&connected, CENTER, CENTER - 2.0) > 200);
        assert!(at(&ring, CENTER, CENTER - 2.0) < 50);
        // The dot only with an update, with a gap around it.
        // Inside the dot, but outside the rim.
        let (x, y) = (BADGE.0 + 1.0, BADGE.1 - 1.0);
        assert!(at(&badged, x, y) > 200 && at(&ring, x, y) < 50);
        // On the rim, in the middle of the gap, and not on a rivet.
        let (x, y) = (12.9, 5.1);
        assert!(at(&ring, x, y) > 200 && at(&badged, x, y) < 50);
        // Closed is faint everywhere.
        let most = closed.iter().flatten().max().unwrap();
        assert!(*most > 50 && *most < 140, "{most}");
    }
}
