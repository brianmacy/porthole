//! The window with the app's settings: boxes from top to bottom, which the caller describes, as in macOS's System Settings.

use std::cell::{OnceCell, RefCell};

use anyhow::{Context, Result};
use dispatch2::{MainThreadBound, run_on_main};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSBox, NSBoxType, NSButton, NSColor, NSControlSize,
    NSControlStateValueOff, NSControlStateValueOn, NSControlTextEditingDelegate, NSFont,
    NSFontWeightRegular, NSFontWeightSemibold, NSImage, NSSwitch, NSTextField, NSTextFieldDelegate,
    NSTitlePosition, NSToolbar, NSToolbarDelegate, NSToolbarItem, NSToolbarItemIdentifier, NSView,
    NSWindow, NSWindowDelegate, NSWindowStyleMask, NSWindowToolbarStyle,
};
use objc2_core_foundation::{CGPoint, CGSize};
use objc2_foundation::{NSArray, NSNotification, NSObject, NSObjectProtocol, NSString, ns_string};

use crate::window::{alert, label, new_window, picture, show_alert};

const WIDTH: f64 = 520.0;
const MARGIN: f64 = 20.0;
/// Between two boxes, or a box and the title above it.
const GROUP_GAP: f64 = 20.0;
const TITLE_GAP: f64 = 7.0;
/// Between a box and what is in it.
const PADDING: CGSize = CGSize::new(14.0, 11.0);
/// Between a text and what belongs to it, next to it and below it.
const GAP: CGSize = CGSize::new(12.0, 3.0);
const CORNER: f64 = 10.0;
const DOT: f64 = 9.0;

/// Tells the controls apart.
pub type Id = isize;

/// What the window shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Page {
    /// The panes that the user can choose from, in the toolbar. They never change.
    pub panes: Vec<Pane>,
    /// The one that this is.
    pub pane: Id,
    /// Boxes from top to bottom.
    pub groups: Vec<Group>,
    /// What the buttons below them are about.
    pub note: String,
    /// The last one is the usual answer.
    pub buttons: Vec<Button>,
}

/// Stands for a pane in the toolbar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pane {
    /// Comes back when the user chooses it.
    pub id: Id,
    /// Its name.
    pub title: String,
    /// One of Apple's symbols.
    pub symbol: String,
}

/// A box with what belongs together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// Stands above it. May be empty.
    pub title: String,
    /// From top to bottom.
    pub rows: Vec<Row>,
}

/// One thing that the user can read or change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Shows at a glance how it is. The title has to say it too.
    pub mark: Option<Mark>,
    /// What it is.
    pub title: String,
    /// Explains it. May be empty.
    pub note: String,
    /// What the user can do with it.
    pub control: Control,
}

/// How something is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// It works.
    Good,
    /// It is not there yet, or the user has to do something.
    Attention,
}

/// Belongs to a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    /// Nothing.
    None,
    /// Text that the user can copy.
    Value(String),
    /// Something that is on or off.
    Switch {
        /// Comes back with the user's choice.
        id: Id,
        /// Whether it is on.
        on: bool,
        /// Whether the user can change it.
        enabled: bool,
    },
    /// One line of text, below the title.
    Field {
        /// Comes back with the user's choice.
        id: Id,
        /// What is in it.
        value: String,
        /// Whether the user can change it.
        enabled: bool,
    },
    /// Does something.
    Button(Button),
}

/// Does something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Button {
    /// Comes back with the user's choice.
    pub id: Id,
    /// What it does.
    pub title: String,
    /// Whether the user can click it.
    pub enabled: bool,
}

impl Page {
    /// Whether the same views can show both.
    fn is_like(&self, other: &Self) -> bool {
        self.pane == other.pane
            && self.groups.len() == other.groups.len()
            && self.groups.iter().zip(&other.groups).all(|(a, b)| {
                a.rows.len() == b.rows.len()
                    && a.rows.iter().zip(&b.rows).all(|(a, b)| a.is_like(b))
            })
            && self
                .buttons
                .iter()
                .map(|it| it.id)
                .eq(other.buttons.iter().map(|it| it.id))
    }
}

impl Row {
    fn is_like(&self, other: &Self) -> bool {
        self.mark.is_some() == other.mark.is_some()
            && match (&self.control, &other.control) {
                (Control::None, Control::None) | (Control::Value(_), Control::Value(_)) => true,
                (Control::Switch { id: a, .. }, Control::Switch { id: b, .. })
                | (Control::Field { id: a, .. }, Control::Field { id: b, .. })
                | (Control::Button(Button { id: a, .. }), Control::Button(Button { id: b, .. })) => {
                    a == b
                }
                _ => false,
            }
    }
}

/// What the user wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// They turned a switch on or off.
    Switched(Id, bool),
    /// They changed a field to this.
    Typed(Id, String),
    /// They clicked a button.
    Pressed(Id),
    /// They chose a pane.
    Opened(Id),
    /// The window was closed.
    Closed,
}

struct Ivars {
    handler: Box<dyn Fn(Choice)>,
    panes: OnceCell<Vec<Pane>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Controller does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct Controller;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Controller {}

    // SAFETY: the signature matches NSWindowDelegate.
    unsafe impl NSWindowDelegate for Controller {
        #[unsafe(method(windowWillClose:))]
        fn closing(&self, _: &NSNotification) {
            (self.ivars().handler)(Choice::Closed);
        }
    }

    // SAFETY: the signature matches NSControlTextEditingDelegate.
    unsafe impl NSControlTextEditingDelegate for Controller {
        #[unsafe(method(controlTextDidChange:))]
        fn typed(&self, change: &NSNotification) {
            let field = change.object().and_then(|it| it.downcast::<NSTextField>().ok());
            if let Some(field) = field {
                let text = field.stringValue().to_string();
                (self.ivars().handler)(Choice::Typed(field.tag(), text));
            }
        }
    }

    // SAFETY: it has no required methods.
    unsafe impl NSTextFieldDelegate for Controller {}

    // SAFETY: the signatures match NSToolbarDelegate.
    unsafe impl NSToolbarDelegate for Controller {
        #[unsafe(method_id(toolbar:itemForItemIdentifier:willBeInsertedIntoToolbar:))]
        fn item(
            &self,
            _: &NSToolbar,
            name: &NSToolbarItemIdentifier,
            _: bool,
        ) -> Option<Retained<NSToolbarItem>> {
            let mut panes = self.ivars().panes.get().into_iter().flatten();
            let pane = panes.find(|pane| identifier(pane.id).isEqualToString(name));
            pane.map(|pane| self.pane_item(pane))
        }

        #[unsafe(method_id(toolbarDefaultItemIdentifiers:))]
        fn usual(&self, _: &NSToolbar) -> Retained<NSArray<NSToolbarItemIdentifier>> {
            self.identifiers()
        }

        #[unsafe(method_id(toolbarAllowedItemIdentifiers:))]
        fn possible(&self, _: &NSToolbar) -> Retained<NSArray<NSToolbarItemIdentifier>> {
            self.identifiers()
        }

        #[unsafe(method_id(toolbarSelectableItemIdentifiers:))]
        fn selectable(&self, _: &NSToolbar) -> Retained<NSArray<NSToolbarItemIdentifier>> {
            self.identifiers()
        }
    }

    impl Controller {
        #[unsafe(method(switch:))]
        fn switch(&self, sender: &NSSwitch) {
            let on = sender.state() == NSControlStateValueOn;
            (self.ivars().handler)(Choice::Switched(sender.tag(), on));
        }

        #[unsafe(method(press:))]
        fn press(&self, sender: &NSButton) {
            (self.ivars().handler)(Choice::Pressed(sender.tag()));
        }

        #[unsafe(method(open:))]
        fn open(&self, sender: &NSToolbarItem) {
            (self.ivars().handler)(Choice::Opened(sender.tag()));
        }
    }
);

impl Controller {
    fn identifiers(&self) -> Retained<NSArray<NSToolbarItemIdentifier>> {
        let panes = self.ivars().panes.get().into_iter().flatten();
        let names = panes.map(|pane| identifier(pane.id)).collect::<Vec<_>>();
        NSArray::from_retained_slice(&names)
    }

    fn pane_item(&self, pane: &Pane) -> Retained<NSToolbarItem> {
        let title = NSString::from_str(&pane.title);
        let item = NSToolbarItem::initWithItemIdentifier(
            NSToolbarItem::alloc(self.mtm()),
            &identifier(pane.id),
        );
        item.setLabel(&title);
        item.setTag(pane.id);
        item.setImage(
            NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str(&pane.symbol),
                Some(&title),
            )
            .as_deref(),
        );
        // SAFETY: the controller implements `open:` for a toolbar item, and lives as long as the window.
        unsafe {
            item.setTarget(Some(self));
            item.setAction(Some(sel!(open:)));
        }
        item
    }
}

fn identifier(pane: Id) -> Retained<NSString> {
    NSString::from_str(&pane.to_string())
}

/// The window, usable from any thread except the main one.
pub struct Settings(MainThreadBound<Parts>);

struct Parts {
    window: Retained<NSWindow>,
    controller: Retained<Controller>,
    shown: RefCell<Option<(Page, Views)>>,
}

struct Views {
    groups: Vec<GroupView>,
    note: Retained<NSTextField>,
    buttons: Vec<Retained<NSButton>>,
}

struct GroupView {
    title: Retained<NSTextField>,
    /// Behind the rows.
    box_: Retained<NSBox>,
    rows: Vec<RowView>,
}

struct RowView {
    /// Above every row except the first.
    line: Option<Retained<NSBox>>,
    mark: Option<Retained<NSBox>>,
    title: Retained<NSTextField>,
    note: Retained<NSTextField>,
    control: ControlView,
}

enum ControlView {
    None,
    Text(Retained<NSTextField>),
    Switch(Retained<NSSwitch>),
    Button(Retained<NSButton>),
}

impl ControlView {
    fn view(&self) -> Option<&NSView> {
        match self {
            Self::None => None,
            Self::Text(text) => Some(text),
            Self::Switch(switch) => Some(switch),
            Self::Button(button) => Some(button),
        }
    }
}

impl Settings {
    /// Makes the window without showing it. `handler` runs on the main thread.
    pub fn new(handler: impl Fn(Choice) + Send + 'static) -> Self {
        run_on_main(|main| {
            let window = new_window(main, "Settings", (WIDTH, 100.0));
            window.setStyleMask(NSWindowStyleMask::Titled | NSWindowStyleMask::Closable);
            let controller = Controller::alloc(main).set_ivars(Ivars {
                handler: Box::new(handler),
                panes: OnceCell::new(),
            });
            // SAFETY: plain NSObject init on a freshly allocated object.
            let controller: Retained<Controller> = unsafe { msg_send![super(controller), init] };
            window.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
            let parts = Parts {
                window,
                controller,
                shown: RefCell::default(),
            };
            Self(MainThreadBound::new(parts, main))
        })
    }

    /// Replaces what the window shows. Whoever is typing can go on.
    pub fn show(&self, page: Page) -> Result<()> {
        run_on_main(|main| self.0.get(main).show(main, page))
    }

    /// Opens the window, or puts it in front.
    pub fn bring_forward(&self) {
        run_on_main(|main| {
            let window = &self.0.get(main).window;
            if !window.isVisible() {
                window.center();
            }
            window.makeKeyAndOrderFront(None);
            NSApplication::sharedApplication(main).activate();
        });
    }

    /// Tells the user something, or asks a question if there are two `buttons`. `answer` gets whether the user chose the
    /// first one.
    pub fn ask(
        &self,
        title: &str,
        text: &str,
        buttons: Option<(&str, &str)>,
        answer: impl FnOnce(bool) + Send + 'static,
    ) {
        run_on_main(|main| {
            let is_question = buttons.is_some();
            let alert = alert(main, title, text, buttons);
            let window = &self.0.get(main).window;
            show_alert(&alert, window, move |first| answer(is_question && first));
        });
    }

    /// What the window looks like, as a PNG. Needs no permission.
    pub fn picture(&self) -> Result<Vec<u8>> {
        run_on_main(|main| picture(&self.0.get(main).window))
    }
}

impl Parts {
    fn show(&self, main: MainThreadMarker, page: Page) -> Result<()> {
        let mut shown = self.shown.borrow_mut();
        if shown.as_ref().is_some_and(|(old, _)| *old == page) {
            return Ok(());
        }
        if !page.panes.is_empty() {
            self.choose(main, &page);
        }
        let all = self
            .window
            .contentView()
            .context("the window has no contents")?;
        let views = match shown.take() {
            Some((old, views)) if old.is_like(&page) => views,
            _ => {
                for view in all.subviews() {
                    view.removeFromSuperview();
                }
                self.views(main, &all, &page)
            }
        };
        let height = views.arrange(&page);

        // The title bar stays where it is.
        let before = self.window.frame();
        let corner = CGPoint::new(before.origin.x, before.origin.y + before.size.height);
        self.window.setContentSize(CGSize::new(WIDTH, height));
        self.window.setFrameTopLeftPoint(corner);
        // Views count from the bottom, and `arrange` from the top.
        for view in all.subviews() {
            let frame = view.frame();
            let bottom = height - frame.origin.y - frame.size.height;
            view.setFrameOrigin(CGPoint::new(frame.origin.x, bottom));
        }
        *shown = Some((page, views));
        Ok(())
    }

    /// Shows in the toolbar where the user is.
    fn choose(&self, main: MainThreadMarker, page: &Page) {
        let toolbar = self.window.toolbar().unwrap_or_else(|| {
            let panes = &self.controller.ivars().panes;
            panes.get_or_init(|| page.panes.clone());
            let toolbar =
                NSToolbar::initWithIdentifier(NSToolbar::alloc(main), ns_string!("settings"));
            toolbar.setDelegate(Some(ProtocolObject::from_ref(&*self.controller)));
            toolbar.setAllowsUserCustomization(false);
            self.window
                .setToolbarStyle(NSWindowToolbarStyle::Preference);
            self.window.setToolbar(Some(&toolbar));
            toolbar
        });
        toolbar.setSelectedItemIdentifier(Some(&identifier(page.pane)));
        if let Some(pane) = page.panes.iter().find(|pane| pane.id == page.pane) {
            self.window.setTitle(&NSString::from_str(&pane.title));
        }
    }

    fn views(&self, main: MainThreadMarker, all: &NSView, page: &Page) -> Views {
        // SAFETY: an immutable constant.
        let bold = NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightSemibold });
        let (normal, small) = (
            NSFont::systemFontOfSize(13.0),
            NSFont::systemFontOfSize(11.0),
        );
        let (primary, secondary) = (NSColor::labelColor(), NSColor::secondaryLabelColor());
        let text = |font: &NSFont, color: &NSColor| {
            let text = label(main, "", font, color);
            all.addSubview(&text);
            text
        };
        let groups = page.groups.iter().map(|group| {
            let title = text(&bold, &primary);
            let box_ = filled(main, &NSColor::quaternarySystemFillColor(), CORNER);
            all.addSubview(&box_);
            let rows = group.rows.iter().enumerate().map(|(i, row)| RowView {
                line: (i > 0).then(|| {
                    let line = filled(main, &NSColor::separatorColor(), 0.0);
                    all.addSubview(&line);
                    line
                }),
                mark: row.mark.map(|_| {
                    let mark = filled(main, &primary, DOT / 2.0);
                    all.addSubview(&mark);
                    mark
                }),
                title: text(&normal, &primary),
                note: text(&small, &secondary),
                control: {
                    let control = self.control(main, row);
                    if let Some(view) = control.view() {
                        all.addSubview(view);
                    }
                    control
                },
            });
            let rows = rows.collect();
            GroupView { title, box_, rows }
        });
        let groups = groups.collect();
        let note = text(&small, &secondary);
        let buttons = page.buttons.iter().map(|button| {
            let view = self.button(main, button);
            all.addSubview(&view);
            view
        });
        let buttons = buttons.collect::<Vec<_>>();
        if let Some(usual) = buttons.last() {
            usual.setKeyEquivalent(ns_string!("\r"));
        }
        Views {
            groups,
            note,
            buttons,
        }
    }

    fn control(&self, main: MainThreadMarker, row: &Row) -> ControlView {
        let name = NSString::from_str(&row.title);
        match &row.control {
            Control::None => ControlView::None,
            Control::Value(_) => {
                let font = NSFont::monospacedDigitSystemFontOfSize_weight(
                    13.0,
                    // SAFETY: an immutable constant.
                    unsafe { NSFontWeightRegular },
                );
                let value = label(main, "", &font, &NSColor::secondaryLabelColor());
                value.setSelectable(true);
                value.setAccessibilityLabel(Some(&name));
                ControlView::Text(value)
            }
            Control::Switch { id, .. } => {
                let switch = NSSwitch::new(main);
                switch.setControlSize(NSControlSize::Small);
                switch.setTag(*id);
                switch.setAccessibilityLabel(Some(&name));
                // SAFETY: the controller implements `switch:` for a switch, and lives as long as the window.
                unsafe {
                    switch.setTarget(Some(&self.controller));
                    switch.setAction(Some(sel!(switch:)));
                }
                ControlView::Switch(switch)
            }
            Control::Field { id, .. } => {
                let field = NSTextField::textFieldWithString(&NSString::new(), main);
                field.setTag(*id);
                field.setAccessibilityLabel(Some(&name));
                // SAFETY: the controller lives as long as the window, and the field does not keep it.
                unsafe { field.setDelegate(Some(ProtocolObject::from_ref(&*self.controller))) };
                ControlView::Text(field)
            }
            Control::Button(button) => ControlView::Button(self.button(main, button)),
        }
    }

    fn button(&self, main: MainThreadMarker, button: &Button) -> Retained<NSButton> {
        let target: &AnyObject = &self.controller;
        let title = NSString::from_str(&button.title);
        // SAFETY: the controller implements `press:` for a button, and lives as long as the window.
        let view = unsafe {
            let action = Some(sel!(press:));
            NSButton::buttonWithTitle_target_action(&title, Some(target), action, main)
        };
        view.setTag(button.id);
        view
    }
}

impl Views {
    /// Fills the views and puts them in their places, counted from the top. Returns the height of all.
    fn arrange(&self, page: &Page) -> f64 {
        let mut top = MARGIN;
        let width = WIDTH - 2.0 * MARGIN;
        for (view, group) in self.groups.iter().zip(&page.groups) {
            let title = fill_text(&view.title, &group.title, width);
            if !group.title.is_empty() {
                place(&view.title, MARGIN, top);
                top += title.height + TITLE_GAP;
            }
            let start = top;
            for (view, row) in view.rows.iter().zip(&group.rows) {
                if let Some(line) = &view.line {
                    line.setFrameSize(CGSize::new(width - PADDING.width, 1.0));
                    place(line, MARGIN + PADDING.width, top);
                }
                top += view.arrange(row, top);
            }
            view.box_.setFrameSize(CGSize::new(width, top - start));
            place(&view.box_, MARGIN, start);
            top += GROUP_GAP;
        }
        if page.buttons.is_empty() {
            return top - GROUP_GAP + MARGIN;
        }
        let mut right = WIDTH - MARGIN;
        let mut height = 0.0_f64;
        for (view, button) in self.buttons.iter().zip(&page.buttons).rev() {
            fill_button(view, button);
            let size = view.frame().size;
            right -= size.width;
            place(view, right, top);
            right -= GAP.width;
            height = height.max(size.height);
        }
        let note = fill_text(&self.note, &page.note, right - MARGIN);
        let height = height.max(note.height);
        place(&self.note, MARGIN, top + (height - note.height) / 2.0);
        top + height + MARGIN
    }
}

impl RowView {
    /// Returns the height.
    fn arrange(&self, row: &Row, top: f64) -> f64 {
        let mut left = MARGIN + PADDING.width;
        let right = WIDTH - MARGIN - PADDING.width;
        if let (Some(view), Some(mark)) = (&self.mark, row.mark) {
            let color = match mark {
                Mark::Good => NSColor::systemGreenColor(),
                Mark::Attention => NSColor::systemOrangeColor(),
            };
            view.setFillColor(&color);
            view.setFrameSize(CGSize::new(DOT, DOT));
            place(view, left, top + PADDING.height + 4.0);
            left += DOT + GAP.width / 2.0;
        }
        let control = self.fill_control(row, right - left);
        let is_below = matches!(row.control, Control::Field { .. });
        let width = match control.width {
            _ if is_below => right - left,
            0.0 => right - left,
            width => right - left - width - GAP.width,
        };
        let title = fill_text(&self.title, &row.title, width);
        place(&self.title, left, top + PADDING.height);
        let mut text = title.height;
        if is_below {
            if let Some(view) = self.control.view() {
                place(view, left, top + PADDING.height + text + 2.0 * GAP.height);
            }
            text += control.height + 3.0 * GAP.height;
        }
        let note = fill_text(&self.note, &row.note, width);
        if !row.note.is_empty() {
            place(&self.note, left, top + PADDING.height + text + GAP.height);
            text += GAP.height + note.height;
        }
        let height = text.max(if is_below { 0.0 } else { control.height });
        if !is_below && let Some(view) = self.control.view() {
            let down = (height - control.height) / 2.0;
            place(view, right - control.width, top + PADDING.height + down);
        }
        height + 2.0 * PADDING.height
    }

    fn fill_control(&self, row: &Row, width: f64) -> CGSize {
        match (&row.control, &self.control) {
            (Control::Value(value), ControlView::Text(view)) => fill_text(view, value, width),
            (Control::Switch { on, enabled, .. }, ControlView::Switch(view)) => {
                let state = [NSControlStateValueOff, NSControlStateValueOn];
                view.setState(state[usize::from(*on)]);
                view.setEnabled(*enabled);
                view.setFrameSize(view.fittingSize());
                view.frame().size
            }
            (Control::Field { value, enabled, .. }, ControlView::Text(view)) => {
                // Setting what is there already would move the cursor.
                if view.stringValue().to_string() != *value {
                    view.setStringValue(&NSString::from_str(value));
                }
                view.setEnabled(*enabled);
                view.setFrameSize(CGSize::new(width, view.fittingSize().height));
                view.frame().size
            }
            (Control::Button(button), ControlView::Button(view)) => {
                fill_button(view, button);
                view.frame().size
            }
            // `is_like` keeps rows and views together.
            _ => CGSize::ZERO,
        }
    }
}

/// A plain area.
fn filled(main: MainThreadMarker, color: &NSColor, corner: f64) -> Retained<NSBox> {
    let area = NSBox::new(main);
    area.setBoxType(NSBoxType::Custom);
    area.setTitlePosition(NSTitlePosition::NoTitle);
    area.setBorderWidth(0.0);
    area.setCornerRadius(corner);
    area.setFillColor(color);
    area
}

fn fill_text(view: &NSTextField, text: &str, width: f64) -> CGSize {
    view.setStringValue(&NSString::from_str(text));
    view.setHidden(text.is_empty());
    let size = view.sizeThatFits(CGSize::new(width, 1000.0));
    let size = CGSize::new(size.width.ceil().min(width), size.height);
    view.setFrameSize(size);
    size
}

fn fill_button(view: &NSButton, button: &Button) {
    view.setTitle(&NSString::from_str(&button.title));
    view.setEnabled(button.enabled);
    view.sizeToFit();
}

fn place(view: &NSView, left: f64, top: f64) {
    view.setFrameOrigin(CGPoint::new(left, top));
}
