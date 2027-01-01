//! Text, pictures and files on a clipboard of macOS, which calls it a pasteboard.

#[cfg(feature = "pretend")]
pub mod pretend;
mod service;

use std::{cell::RefCell, fmt, path::PathBuf};

use anyhow::{Context, Result, anyhow, ensure};
use dispatch2::{MainThreadBound, run_on_main};
use objc2::{
    AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class,
    msg_send, rc::Retained, runtime::ProtocolObject,
};
use objc2_app_kit::{
    NSBitmapImageFileType, NSBitmapImageRep, NSPasteboard, NSPasteboardContentsOptions,
    NSPasteboardItem, NSPasteboardItemDataProvider, NSPasteboardNameDrag, NSPasteboardType,
    NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeRTF, NSPasteboardTypeRTFD,
    NSPasteboardTypeString, NSPasteboardTypeTIFF, NSPasteboardWriting,
};
use objc2_foundation::{
    NSArray, NSData, NSDictionary, NSObject, NSObjectProtocol, NSString, NSURL, ns_string,
};
use zeroize::Zeroizing;

use self::service::Service;
use crate::app;

/// What password managers, and programs that use the clipboard only for a moment, add to their contents.
/// See <http://nspasteboard.org>.
fn private_kinds() -> [&'static NSString; 2] {
    [
        ns_string!("org.nspasteboard.ConcealedType"),
        ns_string!("org.nspasteboard.TransientType"),
    ]
}

/// What Universal Clipboard adds to something from another device of the user.
fn elsewhere_kind() -> &'static NSString {
    ns_string!("com.apple.is-remote-clipboard")
}

fn text_kind() -> &'static NSPasteboardType {
    // SAFETY: an immutable string constant exported by AppKit.
    unsafe { NSPasteboardTypeString }
}

fn png_kind() -> &'static NSPasteboardType {
    // SAFETY: as above.
    unsafe { NSPasteboardTypePNG }
}

fn tiff_kind() -> &'static NSPasteboardType {
    // SAFETY: as above.
    unsafe { NSPasteboardTypeTIFF }
}

fn file_kind() -> &'static NSPasteboardType {
    // SAFETY: as above.
    unsafe { NSPasteboardTypeFileURL }
}

fn formatted_kinds() -> [&'static NSPasteboardType; 2] {
    // SAFETY: as above.
    unsafe { [NSPasteboardTypeRTF, NSPasteboardTypeRTFD] }
}

/// What can be pasted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Contents {
    /// There is text.
    pub text: bool,
    /// There is a picture.
    pub image: bool,
    /// How many files and folders. Then nothing else counts, because Finder adds their names and icons.
    pub files: usize,
    /// A program has marked all of it as private.
    pub private: bool,
    /// Apple's Universal Clipboard has brought it from another device.
    pub elsewhere: bool,
}

/// `None` if there is nothing that can be pasted on another Mac.
fn contents(board: &NSPasteboard) -> Option<Contents> {
    let kinds = board.types().unwrap_or_default();
    let has = |kind: &NSPasteboardType| kinds.containsObject(kind);
    let private = private_kinds().into_iter().any(has);
    let elsewhere = has(elsewhere_kind());
    if has(file_kind()) {
        let items = board.pasteboardItems().unwrap_or_default();
        let files = items
            .iter()
            .filter(|item| item.types().containsObject(file_kind()))
            .count();
        return (files > 0).then_some(Contents {
            files,
            private,
            elsewhere,
            ..Contents::default()
        });
    }
    let text = has(text_kind());
    // Word processors and spreadsheets add a picture of their text, which would be pasted instead of it.
    let image =
        (has(png_kind()) || has(tiff_kind())) && !(text && formatted_kinds().into_iter().any(has));
    (text || image).then_some(Contents {
        text,
        image,
        files: 0,
        private,
        elsewhere,
    })
}

/// A picture as a PNG file, whatever it was before.
fn png(board: &NSPasteboard) -> Option<Vec<u8>> {
    if let Some(png) = board.dataForType(png_kind()) {
        return Some(png.to_vec());
    }
    let bitmap = NSBitmapImageRep::imageRepWithData(&*board.dataForType(tiff_kind())?)?;
    // SAFETY: there are no properties whose types could be wrong.
    let png = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    };
    Some(png?.to_vec())
}

/// Where the files and folders are.
pub(crate) fn files(board: &NSPasteboard) -> Vec<PathBuf> {
    let items = board.pasteboardItems().unwrap_or_default();
    items
        .iter()
        .filter_map(|item| {
            let address = NSURL::URLWithString(&*item.stringForType(file_kind())?)?;
            // Finder's own addresses have a number instead of a name.
            let path = address.filePathURL()?.path()?;
            Some(PathBuf::from(path.to_string()))
        })
        .collect()
}

/// What an app wants to paste.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wanted {
    /// The text.
    Text,
    /// The picture, as a PNG file.
    Image,
    /// One of the files, counted from 0.
    File(usize),
}

/// What it gets.
pub enum Found {
    /// The text. It may be a password, so our copy of it is wiped.
    Text(Zeroizing<String>),
    /// A PNG file.
    Image(Vec<u8>),
    /// Where the file or folder is.
    File(PathBuf),
}

/// What Universal Clipboard has brought.
#[derive(Debug, Clone, Copy)]
pub struct Over {
    /// Its number.
    pub number: i64,
    /// The number of the last that was copied on this Mac, if it is known.
    pub here: Option<i64>,
}

/// Why there is nothing to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nothing {
    /// Something else was copied since.
    Changed,
    /// It is marked as private.
    Private,
    /// macOS or the program that has it gives nothing.
    Empty,
}

impl fmt::Display for Nothing {
    fn fmt(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
        to.write_str(match self {
            Self::Changed => "something else was copied since",
            Self::Private => "it is private",
            Self::Empty => "macOS gives nothing",
        })
    }
}

impl std::error::Error for Nothing {}

/// How many Universal Clipboard may have brought since the last copy on this Mac. Asking about one takes about 0.1 ms.
const MOST: u64 = 100;

type Source = std::rc::Rc<dyn Fn(Wanted) -> Option<Found>>;

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Provider does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    // Which file this is about.
    #[ivars = (usize, Source)]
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
            // Something else may be copied while an app waits, and take our place.
            let _keep = self.retain();
            let (file, source) = self.ivars();
            let wanted = if kind == text_kind() {
                Wanted::Text
            } else if kind == file_kind() {
                Wanted::File(*file)
            } else {
                Wanted::Image
            };
            match source(wanted) {
                Some(Found::Text(text)) => {
                    item.setString_forType(&NSString::from_str(&text), kind);
                }
                Some(Found::Image(png)) => {
                    item.setData_forType(&NSData::from_vec(png), kind);
                }
                Some(Found::File(path)) => {
                    let address =
                        NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
                    if let Some(address) = address.absoluteString() {
                        item.setString_forType(&address, kind);
                    }
                }
                // The app that pastes gets nothing.
                None => {}
            }
        }
    }
);

/// A clipboard. Most of its functions wait for the main thread.
pub struct Clipboard {
    /// `None` is the one that the user knows.
    name: Option<String>,
    /// The error says what this macOS lacks for that.
    service: Result<Service>,
    /// Apple does not say that the clipboard keeps them.
    providers: MainThreadBound<RefCell<Vec<Retained<Provider>>>>,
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

    /// Behaves as on macOS 26, which cannot tell what Universal Clipboard has brought. For tests.
    pub fn that_cannot_tell(mut self) -> Self {
        self.service = Err(anyhow!("as on macOS 26"));
        self
    }

    /// The one with what the user drags. macOS lets every program read it.
    pub fn dragged() -> Self {
        // SAFETY: an immutable string constant exported by AppKit.
        Self::named(&unsafe { NSPasteboardNameDrag }.to_string())
    }

    fn new(name: Option<String>) -> Self {
        let providers = run_on_main(|main| MainThreadBound::new(RefCell::default(), main));
        let mut clipboard = Self {
            service: Err(anyhow!("not looked for yet")),
            name,
            providers,
        };
        clipboard.service = clipboard.find_service();
        clipboard
    }

    fn find_service(&self) -> Result<Service> {
        let service = Service::new(self.name.as_deref())?;
        let appkit = self.with(|_, board| Ok(board.changeCount() as i64))?;
        service.check(appkit, MOST)?;
        Ok(service)
    }

    fn with<T: Send>(
        &self,
        run: impl FnOnce(MainThreadMarker, &NSPasteboard) -> Result<T> + Send,
    ) -> Result<T> {
        // The service may answer nobody for up to 10 s. Nothing on the main thread may wait for that.
        if let Ok(service) = &self.service
            && MainThreadMarker::new().is_none()
        {
            service.wait();
        }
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

    /// Counts up whenever somebody copies something. Does not need the main thread, except on a macOS that lacks a function.
    pub fn number(&self) -> Result<i64> {
        match &self.service {
            Ok(service) => Ok(service.number()),
            Err(_) => self.with(|_, board| Ok(board.changeCount() as i64)),
        }
    }

    /// Whether we can tell without waiting what Universal Clipboard has brought.
    pub fn can_tell(&self) -> bool {
        self.service.is_ok()
    }

    /// Why we cannot, if so.
    pub fn why_not(&self) -> Option<&anyhow::Error> {
        self.service.as_ref().err()
    }

    /// The number of the last that was copied on this Mac. It is lower than `number`, the clipboard's own, if Universal
    /// Clipboard has brought that. `known` is an earlier answer, and `elsewhere` the last number that Universal Clipboard is
    /// known to have had. Does not ask for the kind of contents, as [`Clipboard::contents`] does, nor wait for the main
    /// thread. `None` if macOS does not tell.
    pub fn last_here(
        &self,
        number: i64,
        known: Option<i64>,
        elsewhere: Option<i64>,
    ) -> Option<i64> {
        let service = self.service.as_ref().ok()?;
        // None before a known one can be the last.
        let lowest = known.unwrap_or(0).max(number.saturating_sub_unsigned(MOST));
        for before in known.into_iter().chain((lowest..number).rev()) {
            // What Universal Clipboard has announced stays there below a newer copy. If we have not seen which of the two came
            // first, we take the newer one for Universal Clipboard's, as asking what that is could make everybody wait.
            if elsewhere != Some(before) && service.is_there(before)? {
                return Some(before);
            }
        }
        Some(number)
    }

    /// What there is, or `None` if there is nothing for us, or something else was copied since `number`. Does not read it.
    /// Programs empty the clipboard first, and may need a moment until something is there, and another one until it is marked
    /// as private.
    pub fn contents(&self, number: i64) -> Result<Option<Contents>> {
        self.with(|_, board| {
            Ok((self.number_now(board) == number)
                .then(|| contents(board))
                .flatten())
        })
    }

    /// The same as [`Clipboard::number`], on the main thread. AppKit's own may be old, and what is asked after it may then be
    /// about something from Universal Clipboard.
    fn number_now(&self, board: &NSPasteboard) -> i64 {
        match &self.service {
            Ok(service) => service.number(),
            Err(_) => board.changeCount() as i64,
        }
    }

    /// Reads something, unless something else was copied since `number`. Private contents only if `private`. macOS may
    /// first ask the user whether we may read it.
    fn read<T: Send>(
        &self,
        number: i64,
        private: bool,
        read: impl FnOnce(&NSPasteboard) -> Option<T> + Send,
    ) -> Result<Result<T, Nothing>> {
        self.with(|_, board| {
            let check = || {
                if self.number_now(board) != number {
                    return Err(Nothing::Changed);
                }
                match contents(board) {
                    None => Err(Nothing::Empty),
                    Some(it) if it.private && !private => Err(Nothing::Private),
                    Some(_) => Ok(()),
                }
            };
            Ok(check().and_then(|()| {
                let found = read(board);
                // The user may have taken a while to answer.
                check()?;
                found.ok_or(Nothing::Empty)
            }))
        })
    }

    /// The text. See [`Clipboard::contents`] for when there is none, or if macOS does not let us. It may be a password, so our
    /// copy of it is wiped.
    pub fn text(&self, number: i64, private: bool) -> Result<Result<Zeroizing<String>, Nothing>> {
        self.read(number, private, |board| {
            // One block, so that no other copy is left behind. macOS's own cannot be wiped.
            Some(Zeroizing::new(
                board.stringForType(text_kind())?.to_string(),
            ))
        })
    }

    /// The picture as a PNG file.
    pub fn image(&self, number: i64, private: bool) -> Result<Result<Vec<u8>, Nothing>> {
        self.read(number, private, png)
    }

    /// Where the files and folders are.
    pub fn files(&self, number: i64, private: bool) -> Result<Result<Vec<PathBuf>, Nothing>> {
        self.read(number, private, |board| {
            Some(files(board)).filter(|files| !files.is_empty())
        })
    }

    /// Puts `contents` there, which `source` finds only when somebody pastes them. It runs on the main thread, where the app
    /// that pastes hangs for as long, at most [`Clipboard::PATIENCE`]. Returns the new number, or `None` if it was to go only
    /// `over` something, and the user has copied something else since, or if it is not `wanted` any more by the time that the main
    /// thread is free.
    pub fn promise(
        &self,
        contents: Contents,
        over: Option<Over>,
        wanted: impl Fn() -> bool + Send,
        source: impl Fn(Wanted) -> Option<Found> + Send + 'static,
    ) -> Result<Option<i64>> {
        self.with(move |main, board| {
            if !wanted() {
                return Ok(None);
            }
            if let Some(Over { number, here }) = over {
                let stands = match (&self.service, here) {
                    (Ok(service), Some(here)) => service.is_there(here) == Some(true),
                    _ => board.changeCount() as i64 == number,
                };
                if !stands {
                    return Ok(None);
                }
            }
            let source: Source = std::rc::Rc::new(source);
            let mut kinds = Vec::new();
            if contents.files > 0 {
                kinds.push(file_kind());
            }
            if contents.text {
                kinds.push(text_kind());
            }
            if contents.image {
                kinds.push(png_kind());
            }
            let kinds = NSArray::from_slice(&kinds);
            let mut providers = Vec::new();
            let mut items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = Vec::new();
            for file in 0..contents.files.max(1) {
                let provider = Provider::alloc(main).set_ivars((file, source.clone()));
                // SAFETY: plain NSObject init on a freshly allocated object.
                let provider: Retained<Provider> = unsafe { msg_send![super(provider), init] };
                let item = NSPasteboardItem::init(NSPasteboardItem::alloc());
                let mut promised =
                    item.setDataProvider_forTypes(ProtocolObject::from_ref(&*provider), &kinds);
                if contents.private {
                    let [concealed, _] = private_kinds();
                    promised &= item.setString_forType(ns_string!(""), concealed);
                }
                ensure!(promised, "macOS takes no promises for the clipboard");
                providers.push(provider);
                items.push(ProtocolObject::from_retained(item));
            }
            // Not for the user's other devices, which would get it from Apple.
            board.prepareForNewContentsWithOptions(NSPasteboardContentsOptions::CurrentHostOnly);
            let written = board.writeObjects(&NSArray::from_retained_slice(&items));
            ensure!(written, "macOS does not let us copy");
            self.providers.get(main).replace(providers);
            Ok(Some(board.changeCount() as i64))
        })
    }

    /// For how long macOS lets an app wait for something that was promised. Measured on macOS 27: 120 s.
    pub const PATIENCE: std::time::Duration = std::time::Duration::from_secs(120);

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

    /// Puts text there, as if Universal Clipboard had brought it from another device. The mark comes together with the text,
    /// so that nobody finds one without the other.
    pub fn copy_from_elsewhere(&self, text: &str) -> Result<()> {
        self.with(|_, board| {
            let item = NSPasteboardItem::init(NSPasteboardItem::alloc());
            let mut written = item.setString_forType(&NSString::from_str(text), text_kind());
            written &= item.setString_forType(ns_string!(""), elsewhere_kind());
            let item: Retained<ProtocolObject<dyn NSPasteboardWriting>> =
                ProtocolObject::from_retained(item);
            board.clearContents();
            written &= board.writeObjects(&NSArray::from_retained_slice(&[item]));
            ensure!(written, "macOS does not let us copy");
            Ok(())
        })
    }

    /// Puts a picture there, as if somebody had copied it. `png` is a PNG file.
    pub fn copy_image(&self, png: &[u8]) -> Result<()> {
        self.with(|_, board| {
            board.clearContents();
            let written = board.setData_forType(Some(&NSData::with_bytes(png)), png_kind());
            ensure!(written, "macOS does not let us copy");
            Ok(())
        })
    }

    /// Puts files and folders there, as if somebody had copied them in Finder.
    pub fn copy_files(&self, paths: &[PathBuf]) -> Result<()> {
        self.with(|_, board| {
            let addresses: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = paths
                .iter()
                .map(|path| {
                    let path = NSString::from_str(&path.to_string_lossy());
                    ProtocolObject::from_retained(NSURL::fileURLWithPath(&path))
                })
                .collect();
            board.clearContents();
            let written = board.writeObjects(&NSArray::from_retained_slice(&addresses));
            ensure!(written, "macOS does not let us copy");
            Ok(())
        })
    }
}

/// Waits on the main thread until `done`, for a [`Clipboard::promise`]. Windows, menus and other threads that need the main
/// thread go on.
pub fn wait(done: impl Fn() -> bool) -> Result<()> {
    let main = MainThreadMarker::new().context("only the main thread has to wait like this")?;
    while !done() {
        app::handle_next_event(main);
    }
    Ok(())
}
