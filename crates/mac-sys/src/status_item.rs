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
    NSAttributedStringNSStringDrawing, NSAutoresizingMaskOptions, NSBezierPath, NSBitmapImageRep,
    NSColor, NSDeviceRGBColorSpace, NSFont, NSFontAttributeName, NSFontWeightSemibold,
    NSForegroundColorAttributeName, NSGraphicsContext, NSImage, NSImageCacheMode, NSLineCapStyle,
    NSMenu, NSMenuDelegate, NSMenuItem, NSMutableParagraphStyle, NSParagraphStyleAttributeName,
    NSStatusBar, NSStatusItem, NSTextAlignment, NSTextTab, NSVariableStatusItemLength, NSView,
    NSWindingRule, NSWorkspace,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGContext;
use objc2_foundation::{
    NSArray, NSDictionary, NSMutableAttributedString, NSObject, NSObjectProtocol, NSRange,
    NSString, ns_string,
};

use crate::{
    porthole::{Tint, is_dark},
    window::{SIGN, label, warning},
};

/// Width and height of the icon in points, as macOS's own.
const SIDE: f64 = 18.0;
const CENTER: f64 = SIDE / 2.0;
/// The middle of the porthole's rim, which is thick and solid, unlike Spotlight's thin glass with a handle.
const RING: f64 = 6.9;
const RING_WIDTH: f64 = 3.0;
/// Cut out of the rim, evenly around it, none straight up, down or sideways. Only on a Retina screen: on others they blur.
const RIVETS: usize = 8;
const RIVET_RADIUS: f64 = 0.75;
const WAVE_WIDTH: f64 = 1.8;
const GLASS: f64 = 5.45;
/// Up and to the right in the window, as in the app's icon. Much smaller than the badge, and inside the rim while the badge is outside.
const SUN: (f64, f64) = (11.0, 6.9);
const SUN_RADIUS: f64 = 1.25;
const BADGE: (f64, f64) = (15.0, 3.0);
const BADGE_RADIUS: f64 = 2.2;
/// Around the badge, so that it stands apart from the rim.
const BADGE_GAP: f64 = 3.5;
/// How much of the icon shows while the service cannot be reached.
const FAINT: f64 = 0.6;

/// What is behind the glass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    /// A wave and the sun: as usual.
    Ring,
    /// The glass is full of water, with a clear wave in it: somebody is connected.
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

impl Look {
    /// What VoiceOver says.
    fn spoken(self) -> String {
        let state = match self.glyph {
            Glyph::Ring => "",
            Glyph::Connected => ", somebody is connected",
            Glyph::Closed => ", not running",
        };
        let update = if self.badge { ", update ready" } else { "" };
        format!("Porthole{state}{update}")
    }
}

/// What the icon is drawn for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bar {
    /// A light menu bar.
    Light,
    /// A dark menu bar.
    Dark,
    /// Any: macOS colors the icon like its own. For Increase Contrast and Differentiate Without Color.
    Plain,
}

impl Bar {
    fn color(self, tint: Tint) -> Retained<NSColor> {
        match self {
            Bar::Light => tint.color(false),
            Bar::Dark => tint.color(true),
            Bar::Plain => NSColor::blackColor(),
        }
    }
}

/// One line of the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// How things stand, at the top. Cannot be chosen.
    Header {
        /// In a few words.
        title: String,
        /// Below the title, smaller.
        detail: Option<String>,
        /// Whether something is wrong.
        wrong: bool,
    },
    /// Does something.
    Item {
        /// Comes back in [`Choice::Picked`].
        key: String,
        /// What it says.
        title: String,
        /// Quieter, at the right end.
        detail: Option<String>,
    },
    /// Opens a menu of its own.
    Submenu {
        /// What it says.
        title: String,
        /// What is in it.
        lines: Vec<Line>,
    },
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

/// Draws with `holes` left clear. Nothing is erased, because the menu bar itself may be below.
fn without(holes: &[Retained<NSBezierPath>], draw: impl FnOnce()) {
    NSGraphicsContext::saveGraphicsState_class();
    for hole in holes {
        let all = CGRect::new(CGPoint::ZERO, CGSize::new(SIDE, SIDE));
        let outside = NSBezierPath::bezierPathWithRect(all);
        outside.appendBezierPath(hole);
        outside.setWindingRule(NSWindingRule::EvenOdd);
        outside.addClip();
    }
    draw();
    NSGraphicsContext::restoreGraphicsState_class();
}

/// Whether a point has at least two pixels where it is drawn now.
fn is_fine() -> bool {
    NSGraphicsContext::currentContext().is_some_and(|context| {
        let points = CGSize::new(1.0, 1.0);
        let pixels = CGContext::convert_size_to_device_space(Some(&context.CGContext()), points);
        pixels.width.abs() > 1.5
    })
}

/// Where the rivets are: between the straight directions, so the rim stays whole at the top, bottom and sides.
fn rivets() -> impl Iterator<Item = (f64, f64)> {
    (0..RIVETS).map(|i| {
        let angle = std::f64::consts::TAU * (i as f64 + 0.5) / RIVETS as f64;
        (CENTER + RING * angle.cos(), CENTER + RING * angle.sin())
    })
}

/// Draws into the current graphics context, in units of [`SIDE`] with y going down.
fn draw(look: Look, bar: Bar) {
    let badge = look.badge.then(|| circle(BADGE.0, BADGE.1, BADGE_GAP));
    without(badge.as_slice(), || draw_porthole(look.glyph, bar));
    if look.badge {
        bar.color(Tint::Ink).setFill();
        circle(BADGE.0, BADGE.1, BADGE_RADIUS).fill();
    }
}

fn draw_porthole(glyph: Glyph, bar: Bar) {
    let mut ink = bar.color(Tint::Ink);
    if glyph == Glyph::Closed {
        ink = ink.colorWithAlphaComponent(FAINT);
    }
    ink.set();
    let rivets: Vec<_> = if is_fine() {
        rivets().map(|(x, y)| circle(x, y, RIVET_RADIUS)).collect()
    } else {
        Vec::new()
    };
    without(&rivets, || {
        stroke(&circle(CENTER, CENTER, RING), RING_WIDTH);
    });
    match glyph {
        Glyph::Ring => {
            circle(SUN.0, SUN.1, SUN_RADIUS).fill();
            bar.color(Tint::Blue).setStroke();
            stroke(&wave(5.4, 12.6, 10.0, 1.1), WAVE_WIDTH);
        }
        Glyph::Connected => {
            bar.color(Tint::Blue).setFill();
            without(&[clear_wave()], || circle(CENTER, CENTER, GLASS).fill());
        }
        Glyph::Closed => {
            for y in [7.5, 10.5] {
                let rib = NSBezierPath::bezierPath();
                rib.moveToPoint(CGPoint::new(6.2, y));
                rib.lineToPoint(CGPoint::new(SIDE - 6.2, y));
                stroke(&rib, 1.3);
            }
        }
    }
}

/// One wave around `level`, `height` up and then as much down.
fn wave(left: f64, right: f64, level: f64, height: f64) -> Retained<NSBezierPath> {
    let path = NSBezierPath::bezierPath();
    let middle = (left + right) / 2.0;
    path.moveToPoint(CGPoint::new(left, level));
    for (from, to, by) in [(left, middle, -2.0), (middle, right, 2.0)] {
        quadratic(
            &path,
            CGPoint::new(from, level),
            CGPoint::new((from + to) / 2.0, level + by * height),
            CGPoint::new(to, level),
        );
    }
    path
}

/// The wave across the full glass, as an area.
fn clear_wave() -> Retained<NSBezierPath> {
    const LEVEL: f64 = 9.9;
    const HEIGHT: f64 = 1.15;
    const LENGTH: f64 = 8.6;
    const THICK: f64 = 1.8;
    const STEPS: i32 = 48;
    let (left, right) = (CENTER - RING, CENTER + RING);
    let point = |step: i32, side: f64| {
        let x = left + (right - left) * f64::from(step) / f64::from(STEPS);
        let wave = HEIGHT * (std::f64::consts::TAU * (x - 2.6) / LENGTH).sin();
        CGPoint::new(x, LEVEL - wave + side * THICK / 2.0)
    };
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(point(0, -1.0));
    for step in 1..=STEPS {
        path.lineToPoint(point(step, -1.0));
    }
    for step in (0..=STEPS).rev() {
        path.lineToPoint(point(step, 1.0));
    }
    path.closePath();
    path
}

/// The icon for the menu bar. It follows the color of the bar it is in, which differs between two screens.
fn image(look: Look) -> Retained<NSImage> {
    let workspace = NSWorkspace::sharedWorkspace();
    let plain = workspace.accessibilityDisplayShouldIncreaseContrast()
        || workspace.accessibilityDisplayShouldDifferentiateWithoutColor();
    let handler = RcBlock::new(move |_: CGRect| {
        let bar = match (plain, is_dark()) {
            (true, _) => Bar::Plain,
            (false, true) => Bar::Dark,
            (false, false) => Bar::Light,
        };
        draw(look, bar);
        Bool::YES
    });
    let image =
        NSImage::imageWithSize_flipped_drawingHandler(CGSize::new(SIDE, SIDE), true, &handler);
    // Drawn anew each time, or it would keep the color of the first bar.
    image.setCacheMode(NSImageCacheMode::Never);
    image.setTemplate(plain);
    image.setAccessibilityDescription(Some(&NSString::from_str(&look.spoken())));
    image
}

/// The icon as a PNG with `side` pixels, on clear.
pub fn glyph_png(look: Look, bar: Bar, side: usize) -> Result<Vec<u8>> {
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
    draw(look, bar);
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
            // Nothing is ever ticked, so the titles start at the edge, below the header.
            menu.setShowsStateColumn(false);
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
        self.add(main, &self.menu, lines, &mut keys);
        // An open menu keeps the height of the lines taken out until it is asked for its size.
        self.menu.size();
    }

    fn add(&self, main: MainThreadMarker, menu: &NSMenu, lines: &[Line], keys: &mut Vec<String>) {
        let edge = detail_edge(lines);
        for line in lines {
            let item = match line {
                Line::Separator => NSMenuItem::separatorItem(main),
                Line::Header {
                    title,
                    detail,
                    wrong,
                } => {
                    let item = NSMenuItem::new(main);
                    item.setView(Some(&header(main, title, detail.as_deref(), *wrong)));
                    item.setEnabled(false);
                    item
                }
                Line::Submenu { title, lines } => {
                    let title = NSString::from_str(title);
                    let submenu = NSMenu::initWithTitle(NSMenu::alloc(main), &title);
                    submenu.setAutoenablesItems(false);
                    self.add(main, &submenu, lines, keys);
                    let item = NSMenuItem::new(main);
                    item.setTitle(&title);
                    item.setSubmenu(Some(&submenu));
                    item
                }
                Line::Item { key, title, detail } => {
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
                    if let Some(detail) = detail {
                        item.setAttributedTitle(Some(&with_detail(title, detail, edge)));
                    }
                    item.setTag(isize::try_from(keys.len()).unwrap_or(isize::MAX));
                    keys.push(key.clone());
                    item
                }
            };
            menu.addItem(&item);
        }
    }
}

/// Width of the header, which is the least width of the menu.
const WIDTH: f64 = 280.0;
/// From the edge of the menu to its text.
const SIDES: f64 = 14.0;
/// The least distance between a title and its detail, and the least place of the details' right end.
const DETAIL_GAP: f64 = 28.0;
const DETAIL_EDGE: f64 = WIDTH - 2.0 * SIDES;

/// How things stand, in words at full strength. An ordinary line that cannot be chosen would be gray.
fn header(
    main: MainThreadMarker,
    title: &str,
    detail: Option<&str>,
    wrong: bool,
) -> Retained<NSView> {
    // SAFETY: an immutable constant.
    let bold = NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightSemibold });
    let mut lines = vec![label(main, title, &bold, &NSColor::labelColor())];
    if let Some(detail) = detail {
        let small = NSFont::systemFontOfSize(11.0);
        let quiet = NSColor::secondaryLabelColor();
        lines.push(label(main, detail, &small, &quiet));
    }
    let view = NSView::new(main);
    let sign = if wrong { SIGN + 6.0 } else { 0.0 };
    let mut below = 5.0;
    // A view counts from the bottom.
    for (number, line) in lines.iter().enumerate().rev() {
        let room = WIDTH - 2.0 * SIDES - if number == 0 { sign } else { 0.0 };
        line.setPreferredMaxLayoutWidth(room);
        let size = line.sizeThatFits(CGSize::new(room, f64::MAX));
        // A field draws its text 2 points from its edge.
        let corner = CGPoint::new(SIDES - 2.0, below);
        line.setFrame(CGRect::new(corner, CGSize::new(room + 4.0, size.height)));
        view.addSubview(line);
        if number == 0 && wrong {
            let corner = CGPoint::new(
                SIDES + size.width.min(room) + 4.0,
                below + (size.height - SIGN) / 2.0,
            );
            let sign = warning(main);
            sign.setFrame(CGRect::new(corner, CGSize::new(SIGN, SIGN)));
            view.addSubview(&sign);
        }
        below += size.height + 1.0;
    }
    view.setFrameSize(CGSize::new(WIDTH, below + 4.0));
    view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    view
}

/// Where the details of these lines end, in points from where the titles start.
fn detail_edge(lines: &[Line]) -> f64 {
    lines
        .iter()
        .filter_map(|line| match line {
            Line::Item {
                title,
                detail: Some(detail),
                ..
            } => Some(plain(title).size().width + DETAIL_GAP + plain(detail).size().width),
            _ => None,
        })
        .fold(DETAIL_EDGE, f64::max)
        .ceil()
}

/// `text` as macOS draws the title of a line.
fn plain(text: &str) -> Retained<NSMutableAttributedString> {
    let text = NSMutableAttributedString::from_nsstring(&NSString::from_str(text));
    let all = NSRange::new(0, text.length());
    // SAFETY: a font under the font's key, for the whole text.
    unsafe {
        text.addAttribute_value_range(NSFontAttributeName, &NSFont::menuFontOfSize(0.0), all)
    };
    text
}

/// A title with a quieter `detail` that ends at `edge`.
fn with_detail(title: &str, detail: &str, edge: f64) -> Retained<NSMutableAttributedString> {
    let text = plain(&format!("{title}\t{detail}"));
    let style = NSMutableParagraphStyle::new();
    // SAFETY: no options.
    let stop = unsafe {
        NSTextTab::initWithTextAlignment_location_options(
            NSTextTab::alloc(),
            NSTextAlignment::Right,
            edge,
            &NSDictionary::new(),
        )
    };
    style.setTabStops(Some(&NSArray::from_retained_slice(&[stop])));
    let all = NSRange::new(0, text.length());
    let quiet = NSRange::new(
        title.encode_utf16().count() + 1,
        detail.encode_utf16().count(),
    );
    // SAFETY: a paragraph style and a color under their keys, within the text.
    unsafe {
        text.addAttribute_value_range(NSParagraphStyleAttributeName, &style, all);
        text.addAttribute_value_range(
            NSForegroundColorAttributeName,
            &NSColor::secondaryLabelColor(),
            quiet,
        );
    }
    text
}

#[cfg(test)]
mod tests {
    use objc2_foundation::NSData;

    use super::*;

    type Pixels = Retained<NSBitmapImageRep>;

    fn drawn(glyph: Glyph, badge: bool, bar: Bar, side: usize) -> Pixels {
        let png = glyph_png(Look { glyph, badge }, bar, side).unwrap();
        NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(&png)).unwrap()
    }

    /// Red, green, blue and opacity at `x`, `y` in points.
    fn at(pixels: &Pixels, x: f64, y: f64) -> [u8; 4] {
        let scale = pixels.pixelsWide() as f64 / SIDE;
        let color = pixels
            .colorAtX_y((x * scale) as isize, (y * scale) as isize)
            .unwrap();
        [
            color.redComponent(),
            color.greenComponent(),
            color.blueComponent(),
            color.alphaComponent(),
        ]
        .map(|part| (part * 255.0).round() as u8)
    }

    fn alpha(pixels: &Pixels, x: f64, y: f64) -> u8 {
        at(pixels, x, y)[3]
    }

    /// Whether the pixel has the color of `tint`, as far as a bitmap keeps it.
    fn is(pixels: &Pixels, (x, y): (f64, f64), tint: Tint, dark: bool) -> bool {
        let wanted = tint.color(dark);
        let wanted = [
            wanted.redComponent(),
            wanted.greenComponent(),
            wanted.blueComponent(),
            1.0,
        ]
        .map(|part| (part * 255.0).round() as u8);
        at(pixels, x, y)
            .iter()
            .zip(wanted)
            .all(|(found, wanted)| found.abs_diff(wanted) < 12)
    }

    const RIM: (f64, f64) = (CENTER, CENTER + RING);
    const SKY: (f64, f64) = (CENTER, 6.0);
    const SEA: (f64, f64) = (CENTER, 12.5);

    #[test]
    fn the_glyph_shows_its_state() {
        // Four pixels to a point.
        let side = 72;
        // The rivet at the bottom left, which the badge does not touch.
        let rivet = rivets().nth(2).unwrap();
        assert!(rivet.0 < CENTER && rivet.1 > CENTER);
        for (bar, dark) in [(Bar::Light, false), (Bar::Dark, true)] {
            let ring = drawn(Glyph::Ring, false, bar, side);
            let connected = drawn(Glyph::Connected, false, bar, side);
            let badged = drawn(Glyph::Ring, true, bar, side);
            for pixels in [&ring, &connected, &badged] {
                assert!(is(pixels, RIM, Tint::Ink, dark));
                assert!(alpha(pixels, rivet.0, rivet.1) < 50);
            }
            // A blue wave and the sun in clear glass.
            for pixels in [&ring, &badged] {
                assert!(is(pixels, (CENTER, 10.0), Tint::Blue, dark));
                assert!(is(pixels, SUN, Tint::Ink, dark));
                assert!(alpha(pixels, SKY.0, SKY.1) < 50);
            }
            // Full of water only while somebody is connected, with a clear wave.
            assert!(is(&connected, SKY, Tint::Blue, dark));
            assert!(is(&connected, SEA, Tint::Blue, dark));
            assert!(alpha(&connected, CENTER, 10.9) < 50);
            // The dot only with an update, outside the rim, with a gap around it.
            let dot = (BADGE.0 + 1.2, BADGE.1 - 1.2);
            assert!(is(&badged, dot, Tint::Ink, dark));
            assert!(alpha(&ring, dot.0, dot.1) < 50);
            let gap = (13.1, 4.9);
            assert!(is(&ring, gap, Tint::Ink, dark));
            assert!(alpha(&badged, gap.0, gap.1) < 50);
        }
    }

    #[test]
    fn closed_is_faint_and_without_color() {
        let closed = drawn(Glyph::Closed, false, Bar::Light, 72);
        for (x, y) in [RIM, (CENTER, 7.5), (CENTER, 10.5)] {
            let opaque = alpha(&closed, x, y);
            assert!((145..=160).contains(&opaque), "{opaque}");
        }
        assert!(alpha(&closed, CENTER, CENTER) < 50);
    }

    #[test]
    fn plain_is_black_in_every_state() {
        for glyph in [Glyph::Ring, Glyph::Connected, Glyph::Closed] {
            let pixels = drawn(glyph, true, Bar::Plain, 72);
            for x in 0..18 {
                for y in 0..18 {
                    let [red, green, blue, opaque] =
                        at(&pixels, f64::from(x) + 0.5, f64::from(y) + 0.5);
                    assert!(opaque < 50 || red.max(green).max(blue) < 12);
                }
            }
        }
    }

    #[test]
    fn an_ordinary_screen_gets_no_rivets() {
        let rivet = rivets().nth(2).unwrap();
        assert!(alpha(&drawn(Glyph::Ring, false, Bar::Light, 18), rivet.0, rivet.1) > 150);
    }

    #[test]
    fn voiceover_hears_the_state() {
        let spoken = |glyph, badge| Look { glyph, badge }.spoken();
        assert_eq!(spoken(Glyph::Ring, false), "Porthole");
        assert_eq!(
            spoken(Glyph::Connected, true),
            "Porthole, somebody is connected, update ready"
        );
        assert_eq!(spoken(Glyph::Closed, false), "Porthole, not running");
    }
}
