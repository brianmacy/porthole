//! Text on a clipboard of macOS, which calls it a pasteboard.

use std::cell::RefCell;

use anyhow::{Context, Result, ensure};
use dispatch2::{MainThreadBound, run_on_main};
use objc2::{
    AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained, runtime::ProtocolObject,
};
use objc2_app_kit::{
    NSPasteboard, NSPasteboardContentsOptions, NSPasteboardItem, NSPasteboardItemDataProvider,
    NSPasteboardType, NSPasteboardTypeString, NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSString, ns_string};

/// What password managers, and programs that use the clipboard only for a moment, add to their contents.
/// See <http://nspasteboard.org>.
fn private_kinds() -> [&'static NSString; 2] {
    [
        ns_string!("org.nspasteboard.ConcealedType"),
        ns_string!("org.nspasteboard.TransientType"),
    ]
}

fn text_kind() -> &'static NSPasteboardType {
    // SAFETY: an immutable string constant exported by AppKit.
    unsafe { NSPasteboardTypeString }
}

/// Whether there is text, which no program has marked as private.
fn has_text(board: &NSPasteboard) -> bool {
    let kinds = board.types().unwrap_or_default();
    let private = private_kinds()
        .iter()
        .any(|kind| kinds.containsObject(kind));
    kinds.containsObject(text_kind()) && !private
}

type Source = Box<dyn Fn() -> Option<String> + Send>;

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Provider does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Source]
    struct Provider;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Provider {}

    // SAFETY: the signature matches NSPasteboardItemDataProvider.
    unsafe impl NSPasteboardItemDataProvider for Provider {
        #[unsafe(method(pasteboard:item:provideDataForType:))]
        fn provide(
            &self,
            _: Option<&NSPasteboard>,
            item: &NSPasteboardItem,
            kind: &NSPasteboardType,
        ) {
            if let Some(text) = self.ivars()() {
                item.setString_forType(&NSString::from_str(&text), kind);
            }
        }
    }
);

/// A clipboard. Its functions wait for the main thread.
pub struct Clipboard {
    /// `None` is the one that the user knows.
    name: Option<String>,
    /// Apple does not say that the clipboard keeps it.
    provider: MainThreadBound<RefCell<Option<Retained<Provider>>>>,
}

impl Clipboard {
    /// The one for copying and pasting.
    pub fn general() -> Self {
        Self::new(None)
    }

    /// Another one, which only programs that know its name use.
    pub fn named(name: &str) -> Self {
        Self::new(Some(name.into()))
    }

    fn new(name: Option<String>) -> Self {
        let provider = run_on_main(|main| MainThreadBound::new(RefCell::default(), main));
        Self { name, provider }
    }

    fn with<T: Send>(
        &self,
        run: impl FnOnce(MainThreadMarker, &NSPasteboard) -> Result<T> + Send,
    ) -> Result<T> {
        run_on_main(|main| {
            let class = NSPasteboard::class();
            // SAFETY: both methods return a clipboard, or nil for a program outside a login session, which Apple does
            // not mention.
            let board: Option<Retained<NSPasteboard>> = unsafe {
                match &self.name {
                    None => msg_send![class, generalPasteboard],
                    Some(name) => {
                        msg_send![class, pasteboardWithName: &*NSString::from_str(name)]
                    }
                }
            };
            run(main, &*board.context("there is no clipboard here")?)
        })
    }

    /// Counts up whenever somebody copies something.
    pub fn number(&self) -> Result<i64> {
        self.with(|_, board| Ok(board.changeCount() as i64))
    }

    /// Whether there is text, which no program has marked as private. Does not read it. Programs empty the clipboard first
    /// and may need a moment until the text is there.
    pub fn has_text(&self) -> Result<bool> {
        self.with(|_, board| Ok(has_text(board)))
    }

    /// The text, unless it is private or something else was copied since `number`. macOS may first ask the user whether we may read it.
    pub fn text(&self, number: i64) -> Result<Option<String>> {
        self.with(|_, board| {
            let current = || board.changeCount() as i64 == number && has_text(board);
            let text = current()
                .then(|| board.stringForType(text_kind()))
                .flatten();
            // The user may have taken a while to answer.
            Ok(text.filter(|_| current()).map(|text| text.to_string()))
        })
    }

    /// Puts text there that `source` finds only when somebody pastes it. It runs on the main thread. Returns the new number.
    pub fn promise(&self, source: impl Fn() -> Option<String> + Send + 'static) -> Result<i64> {
        self.with(move |main, board| {
            let provider = Provider::alloc(main).set_ivars(Box::new(source));
            // SAFETY: plain NSObject init on a freshly allocated object.
            let provider: Retained<Provider> = unsafe { msg_send![super(provider), init] };
            let item = NSPasteboardItem::init(NSPasteboardItem::alloc());
            let kinds = NSArray::from_slice(&[text_kind()]);
            let promised =
                item.setDataProvider_forTypes(ProtocolObject::from_ref(&*provider), &kinds);
            ensure!(promised, "macOS takes no promises for text");
            // Not for the user's other devices, which would get it from Apple.
            board.prepareForNewContentsWithOptions(NSPasteboardContentsOptions::CurrentHostOnly);
            let item: Retained<ProtocolObject<dyn NSPasteboardWriting>> =
                ProtocolObject::from_retained(item);
            let written = board.writeObjects(&NSArray::from_retained_slice(&[item]));
            ensure!(written, "macOS does not let us copy");
            self.provider.get(main).replace(Some(provider));
            Ok(board.changeCount() as i64)
        })
    }

    /// Puts text there, marked as `private` if it is.
    pub fn copy(&self, text: &str, private: bool) -> Result<()> {
        self.with(|_, board| {
            board.clearContents();
            let mut written = board.setString_forType(&NSString::from_str(text), text_kind());
            if private {
                let [concealed, _] = private_kinds();
                written &= board.setString_forType(ns_string!(""), concealed);
            }
            ensure!(written, "macOS does not let us copy");
            Ok(())
        })
    }
}
