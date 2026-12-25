//! Asks macOS's clipboard service directly, with private functions that have been there since at least macOS 27. Unlike
//! AppKit's they need not run on the main thread. None of them asks what kinds of contents there are: if Universal Clipboard
//! has announced something, the service first asks the other device for that, for up to 10 s, and until then it answers nobody.

use std::{
    ffi::{CStr, c_void},
    mem, ptr,
    sync::OnceLock,
};

use anyhow::{Context, Result, anyhow, ensure};
use objc2_core_foundation::{CFRetained, CFString, CFType};

const CREATE: &CStr = c"CFPasteboardCreate";
/// What AppKit calls the change count. CFPasteboardGetChangeCount is something else.
const COUNT: &CStr = c"CFPasteboardGetGenerationCount";
const IS_LOCAL_ONLY: &CStr = c"CFPasteboardGetIsGenerationLocalOnly";
/// The name of the clipboard that the user knows.
const GENERAL: &CStr = c"kCFPasteboardGeneral";

/// The error for a number that is not the current one.
const NOT_CURRENT: i32 = -6;

/// What the last function returns: only the error and the number, which it repeats, matter here.
#[repr(C)]
#[derive(Debug)]
struct Answer {
    error: i32,
    number: isize,
    /// Not a `bool`, as it can be anything after an error.
    is_local_only: u8,
}

#[derive(Clone, Copy)]
struct Functions {
    create: unsafe extern "C" fn(*const c_void, &CFString) -> *mut CFType,
    count: unsafe extern "C" fn(&CFType) -> isize,
    is_local_only: unsafe extern "C" fn(&CFType, isize) -> Answer,
    general: &'static CFString,
}

// SAFETY: functions of macOS that run on a queue of their own, and a string constant that never changes.
unsafe impl Send for Functions {}
// SAFETY: as above.
unsafe impl Sync for Functions {}

pub(super) fn find(name: &CStr) -> Option<*mut c_void> {
    // SAFETY: the name ends with a zero.
    let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    (!found.is_null()).then_some(found)
}

/// The same, but says which one is missing.
fn need(name: &CStr) -> Result<*mut c_void> {
    find(name).with_context(|| format!("it has no {}", name.to_string_lossy()))
}

impl Functions {
    fn get() -> Result<Self> {
        static FOUND: OnceLock<Result<Functions, String>> = OnceLock::new();
        let found = FOUND.get_or_init(|| Self::look_up().map_err(|e| e.to_string()));
        found.clone().map_err(|why| anyhow!(why))
    }

    fn look_up() -> Result<Self> {
        let found = (need(CREATE)?, need(COUNT)?, need(IS_LOCAL_ONLY)?);
        let general = need(GENERAL)?.cast::<Option<&'static CFString>>();
        // SAFETY: CoreFoundation is never unloaded. The functions take and return what is declared above, as their code
        // in macOS 27.3 shows, and the constant is a pointer to a string.
        unsafe {
            Ok(Self {
                create: mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*const c_void, &CFString) -> *mut CFType,
                >(found.0),
                count: mem::transmute::<*mut c_void, unsafe extern "C" fn(&CFType) -> isize>(
                    found.1,
                ),
                is_local_only: mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(&CFType, isize) -> Answer,
                >(found.2),
                general: (*general).context("its clipboard has no name")?,
            })
        }
    }
}

/// One of the clipboards.
pub(super) struct Service {
    functions: Functions,
    board: CFRetained<CFType>,
}

// SAFETY: the functions may be called on any thread, each of them does its work on the clipboard's own queue.
unsafe impl Send for Service {}
// SAFETY: as above.
unsafe impl Sync for Service {}

impl Service {
    /// `None` is the clipboard that the user knows. The error says what this macOS lacks.
    pub(super) fn new(name: Option<&str>) -> Result<Self> {
        #[cfg(feature = "pretend")]
        ensure!(
            !super::pretend::OLD_WAY.load(std::sync::atomic::Ordering::Relaxed),
            "a test does without it"
        );
        let functions = Functions::get()?;
        let name = name.map(CFString::from_str);
        let name = name.as_deref().unwrap_or(functions.general);
        // SAFETY: the function returns a new object, or null.
        let board = unsafe {
            let board = (functions.create)(ptr::null(), name);
            CFRetained::from_raw(ptr::NonNull::new(board).context("there is no clipboard")?)
        };
        Ok(Self { functions, board })
    }

    /// Whether the functions do what we know from macOS 27, as others may have changed them. `appkit` is the clipboard's number
    /// there, and `most` how far it may be off: it can be old, and something may be copied in between.
    pub(super) fn check(&self, appkit: i64, most: u64) -> Result<()> {
        let number = self.number();
        ensure!(
            number.abs_diff(appkit) < most,
            "its clipboard has number {number}, but {appkit} in AppKit"
        );
        // Something may be copied in between, but hardly twice.
        let is_current_there = || self.is_there(self.number()) == Some(true);
        let never = number.saturating_add_unsigned(most);
        ensure!(
            (is_current_there() || is_current_there()) && self.is_there(never) == Some(false),
            "it says {:?} about the clipboard's number {number}, and {:?} about {never}, which is not there",
            self.ask(number),
            self.ask(never)
        );
        Ok(())
    }

    /// What AppKit knows as the clipboard's number, which can be old.
    fn known_number(&self) -> i64 {
        // SAFETY: a clipboard.
        unsafe { (self.functions.count)(&self.board) as i64 }
    }

    /// The clipboard's number. The service tells no program when Universal Clipboard announces something while its last
    /// announcement still stands, so this asks whether the next numbers are there. More than two in between two looks are
    /// not likely, and the next copy on this Mac puts it right.
    pub(super) fn number(&self) -> i64 {
        let known = self.known_number();
        let is_there = |number: &i64| self.is_there(*number) == Some(true);
        [known + 2, known + 1]
            .into_iter()
            .find(is_there)
            .unwrap_or(known)
    }

    /// Whether `number` belongs to the last thing that a program on this Mac has copied, or to what Universal Clipboard has
    /// announced. There can be both at once, and the higher number is the clipboard's own. `None` if macOS gives another
    /// answer than we know.
    pub(super) fn is_there(&self, number: i64) -> Option<bool> {
        let answer = self.ask(number);
        match answer.error {
            0 if answer.number as i64 == number => Some(true),
            NOT_CURRENT => Some(false),
            _ => None,
        }
    }

    fn ask(&self, number: i64) -> Answer {
        // SAFETY: a clipboard and any number.
        unsafe { (self.functions.is_local_only)(&self.board, number as isize) }
    }

    /// Returns once the service answers again.
    pub(super) fn wait(&self) {
        self.is_there(0);
    }
}
