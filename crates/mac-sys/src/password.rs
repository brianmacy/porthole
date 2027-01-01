//! What keys type, and whether it is a user's password. Shows whether the viewer's user knows the password of the Mac that
//! they log in to. See ADR 0002.

use std::{
    ffi::{CStr, c_void},
    ptr::{self, NonNull},
    sync::{Mutex, PoisonError},
};

use anyhow::{Context, Result, bail, ensure};
use objc2::{AnyThread, class, msg_send, rc::Retained, runtime::AnyObject};
use objc2_core_foundation::{CFData, CFRetained, CFString, CFType};
use objc2_foundation::{NSError, NSString};
use zeroize::Zeroizing;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut c_void;
    fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> *mut c_void;
    fn TISGetInputSourceProperty(source: *mut c_void, key: &CFString) -> *const CFData;
    static kTISPropertyUnicodeKeyLayoutData: &'static CFString;
    fn LMGetKbdType() -> u8;
    fn UCKeyTranslate(
        layout: *const c_void,
        code: u16,
        action: u16,
        modifiers: u32,
        keyboard: u32,
        options: u32,
        dead: *mut u32,
        most: usize,
        length: *mut usize,
        text: *mut u16,
    ) -> i32;
}

#[link(name = "OpenDirectory", kind = "framework")]
unsafe extern "C" {}

/// macOS's input sources abort the program when two threads use them at once.
static INPUT_SOURCES: Mutex<()> = Mutex::new(());

/// `kUCKeyActionDown`.
const DOWN: u16 = 0;
/// `kODNodeTypeAuthentication`: where macOS looks up the users that may log in.
const AUTHENTICATION: u32 = 0x2201;
/// `kODRecordTypeUsers`.
const USERS: &str = "dsRecTypeStandard:Users";

/// Turns keys into text with the keyboard layout that is used now, as the Mac does for the keys that [`crate::input::key`]
/// presses. Remembers a key that only begins a character, as Option-E does.
#[derive(Debug, Default)]
pub struct Typing {
    dead: u32,
}

impl Typing {
    /// What pressing the key with this code types. `modifiers` are the bits of `NSEventModifierFlags`. Nothing for keys
    /// such as Return, Delete or the arrows. It may be part of a password, so every copy of it is wiped.
    pub fn key(&mut self, code: u16, modifiers: u64) -> Result<Zeroizing<String>> {
        let _only = INPUT_SOURCES.lock().unwrap_or_else(PoisonError::into_inner);
        let layout = Layout::current()?;
        let mut text = Zeroizing::new([0_u16; 8]);
        let mut length = 0;
        // SAFETY: the layout's bytes live as long as `layout`, and the other pointers are to locals, with room in `text`
        // for as many characters as are asked for.
        let status = unsafe {
            UCKeyTranslate(
                layout.bytes(),
                code,
                DOWN,
                carbon(modifiers),
                LMGetKbdType().into(),
                0,
                &raw mut self.dead,
                text.len(),
                &raw mut length,
                text.as_mut_ptr(),
            )
        };
        ensure!(status == 0, "could not tell what a key types: {status}");
        let text = text.get(..length).context("too much text for a key")?;
        // Room for the most that many UTF-16 units can be in UTF-8, so that it is never moved.
        let mut typed = Zeroizing::new(String::with_capacity(3 * text.len()));
        for character in char::decode_utf16(text.iter().copied()) {
            let character = character?;
            if !character.is_control() {
                typed.push(character);
            }
        }
        Ok(typed)
    }
}

/// The bits that `UCKeyTranslate` wants for these bits of `NSEventModifierFlags`.
fn carbon(modifiers: u64) -> u32 {
    const CAPS_LOCK: u64 = 1 << 16;
    const SHIFT: u64 = 1 << 17;
    const CONTROL: u64 = 1 << 18;
    const OPTION: u64 = 1 << 19;
    const COMMAND: u64 = 1 << 20;
    [
        (COMMAND, 0x01),
        (SHIFT, 0x02),
        (CAPS_LOCK, 0x04),
        (OPTION, 0x08),
        (CONTROL, 0x10),
    ]
    .into_iter()
    .filter(|(bit, _)| modifiers & bit != 0)
    .map(|(_, carbon)| carbon)
    .sum()
}

/// The keyboard layout's own data, and the input source that keeps it.
struct Layout {
    _source: CFRetained<CFType>,
    data: NonNull<CFData>,
}

impl Layout {
    fn current() -> Result<Self> {
        // An input method such as one for Japanese has no layout of its own, but the login window always has one.
        [
            TISCopyCurrentKeyboardLayoutInputSource as unsafe extern "C" fn() -> *mut c_void,
            TISCopyCurrentASCIICapableKeyboardLayoutInputSource,
        ]
        .into_iter()
        .find_map(|copy| {
            // SAFETY: returns a retained input source or null.
            let source = NonNull::new(unsafe { copy() })?;
            // SAFETY: a Copy function returns a reference that the caller releases.
            let source = unsafe { CFRetained::from_raw(source.cast::<CFType>()) };
            let raw = CFRetained::as_ptr(&source).as_ptr().cast::<c_void>();
            // SAFETY: the source is valid, and the key is a constant of the framework. The data belongs to the source.
            let data = NonNull::new(unsafe {
                TISGetInputSourceProperty(raw, kTISPropertyUnicodeKeyLayoutData)
            } as *mut CFData)?;
            Some(Self {
                _source: source,
                data,
            })
        })
        .context("no keyboard layout")
    }

    fn bytes(&self) -> *const c_void {
        // SAFETY: the data lives as long as the source, which `self` keeps.
        let data = unsafe { self.data.as_ref() };
        CFData::byte_ptr(data).cast()
    }
}

/// Whether `password` is the password of the user with this ID. macOS counts a wrong one as a failed attempt.
pub fn verify(user: u32, password: &str) -> Result<bool> {
    let name = name(user)?;
    let mut error: *mut NSError = ptr::null_mut();
    // SAFETY: OpenDirectory's documented methods, with arguments of the types they take. Each answer is checked.
    unsafe {
        let session: Option<Retained<AnyObject>> = msg_send![class!(ODSession), defaultSession];
        let session = session.context("no Open Directory session")?;
        let node: Option<Retained<AnyObject>> = msg_send![
            class!(ODNode),
            nodeWithSession: &*session,
            type: AUTHENTICATION,
            error: &raw mut error
        ];
        let node = node.with_context(|| failed("could not reach the users", error))?;
        let users = NSString::from_str(USERS);
        let name = NSString::from_str(&name);
        let none: Option<&AnyObject> = None;
        let record: Option<Retained<AnyObject>> = msg_send![
            &*node,
            recordWithRecordType: &*users,
            name: &*name,
            attributes: none,
            error: &raw mut error
        ];
        let record = record.with_context(|| failed("could not find the user", error))?;
        error = ptr::null_mut();
        let right = with_text(
            password,
            |password| msg_send![&*record, verifyPassword: password, error: &raw mut error],
        );
        Ok(right)
    }
}

/// Lets `use_text` have `text` as macOS wants it, and wipes that afterwards. What macOS itself copies stays out of reach.
fn with_text<T>(text: &str, use_text: impl FnOnce(&NSString) -> T) -> T {
    // All of the room at once, so that it is never moved.
    let mut units = Zeroizing::new(Vec::with_capacity(text.len()));
    units.extend(text.encode_utf16());
    let Some(start) = NonNull::new(units.as_mut_ptr()) else {
        unreachable!("a vector's pointer is never null");
    };
    // SAFETY: the characters stay where they are, and unchanged, for as long as the string is there. It doesn't free them.
    let string = unsafe {
        NSString::initWithCharactersNoCopy_length_freeWhenDone(
            NSString::alloc(),
            start,
            units.len(),
            false,
        )
    };
    use_text(&string)
}

/// Whether `password` is the password of the user that this program runs as.
pub fn verify_own(password: &str) -> Result<bool> {
    // SAFETY: always allowed.
    verify(unsafe { libc::getuid() }, password)
}

fn failed(what: &str, error: *mut NSError) -> String {
    // SAFETY: Open Directory has set it, or it is still null.
    match unsafe { error.as_ref() } {
        Some(error) => format!("{what}: {}", error.localizedDescription()),
        None => what.to_owned(),
    }
}

/// The short name of the user with this ID.
fn name(user: u32) -> Result<String> {
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buffer = vec![0_u8; 4096];
    let mut found = ptr::null_mut();
    // SAFETY: every pointer is to a local, and the buffer's length is the one given.
    let status = unsafe {
        libc::getpwuid_r(
            user,
            entry.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &raw mut found,
        )
    };
    if status != 0 || found.is_null() {
        bail!("no user with ID {user}");
    }
    // SAFETY: getpwuid_r has filled it, and its strings are in `buffer`, which is still there.
    let name = unsafe { CStr::from_ptr(entry.assume_init_ref().pw_name) };
    Ok(name.to_str()?.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: u16 = 0;
    const E: u16 = 14;
    const SHIFT: u64 = 1 << 17 | 0x02;
    const OPTION: u64 = 1 << 19 | 0x20;
    const RETURN: u16 = 36;
    const LEFT: u16 = 123;

    #[test]
    fn keys_type_what_the_layout_says() {
        let mut typing = Typing::default();
        let small = typing.key(A, 0).unwrap();
        assert_eq!(small.chars().count(), 1, "{small:?}");
        assert_eq!(*typing.key(A, SHIFT).unwrap(), small.to_uppercase());
        assert_eq!(typing.key(RETURN, 0).unwrap().as_str(), "");
        assert_eq!(typing.key(LEFT, 0).unwrap().as_str(), "");
    }

    #[test]
    fn a_key_can_begin_a_character() {
        let mut typing = Typing::default();
        // On U.S. and many other layouts, Option-E begins an accent.
        if typing.key(E, OPTION).unwrap().is_empty() {
            assert_eq!(typing.key(E, 0).unwrap().as_str(), "é");
        }
    }

    #[test]
    fn a_password_is_not_copied_on_its_way_to_macos() {
        for text in ["", "short", "a longer one, with spaces", "ü 🎉 é"] {
            with_text(text, |string| {
                assert_eq!(string.to_string(), text);
                // SAFETY: NSString and CFString are toll-free bridged.
                let string: &CFString = unsafe { &*ptr::from_ref(string).cast() };
                // Its characters are ours. Anything else would be a copy that nobody wipes.
                assert!(
                    text.is_empty() || !string.characters_ptr().is_null(),
                    "{text}"
                );
            });
        }
    }

    // Never with a real user's password: macOS would count a failed attempt each time.
    #[test]
    fn users_are_found_by_their_id() {
        // SAFETY: always allowed.
        let me = unsafe { libc::getuid() };
        assert!(!name(me).unwrap().is_empty());
        // `verify` looks the user up first, and fails there for nobody.
        assert!(name(u32::MAX - 7).is_err());
    }
}
