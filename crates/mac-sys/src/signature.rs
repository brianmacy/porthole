//! Who signed a program that runs.

use std::{ffi::c_void, mem, os::fd::AsRawFd, ptr::NonNull};

use anyhow::{Context, Result, anyhow, ensure};
use objc2_core_foundation::{CFData, CFDictionary, CFRetained, CFString, CFType};
use objc2_security::{
    SecCSFlags, SecCode, SecRequirement, SecStaticCode, kSecCSSigningInformation,
    kSecCodeInfoTeamIdentifier, kSecGuestAttributeAudit,
};

/// macOS's `audit_token_t`. Unlike a process id, it is never used again for another program.
type AuditToken = [u32; 8];

/// What a program must be signed like.
pub struct Requirement(CFRetained<SecRequirement>);

// SAFETY: a requirement never changes, and Security's objects may be used from any thread.
unsafe impl Send for Requirement {}
// SAFETY: as above.
unsafe impl Sync for Requirement {}

impl Requirement {
    /// The program `identifier` from version `oldest` on, signed by the same developer as this one. `None` if this program has no
    /// developer's signature, as when somebody builds it without a certificate.
    pub fn same_developer(identifier: &str, oldest: &str) -> Result<Option<Self>> {
        let Some(team) = own_team()? else {
            return Ok(None);
        };
        ensure!(is_plain(&team), "a strange developer: {team}");
        let program = program(identifier, oldest)?;
        Self::new(&format!(
            "{program} and anchor apple generic and certificate leaf[subject.OU] = \"{team}\""
        ))
        .map(Some)
    }

    fn new(text: &str) -> Result<Self> {
        let mut requirement = std::ptr::null_mut();
        // SAFETY: the result goes to a valid place, and is ours to release.
        let status = unsafe {
            SecRequirement::create_with_string(
                &CFString::from_str(text),
                SecCSFlags::empty(),
                NonNull::from(&mut requirement),
            )
        };
        created(status, requirement)
            .with_context(|| format!("the rule {text}"))
            .map(Self)
    }

    /// Whether the program at the other end of `socket` is signed like that, and unchanged since.
    pub fn check(&self, socket: &impl AsRawFd) -> Result<()> {
        let token = audit_token(socket)?;
        // SAFETY: an array of integers may be read as bytes.
        let bytes = unsafe {
            std::slice::from_raw_parts(token.as_ptr().cast::<u8>(), mem::size_of_val(&token))
        };
        // SAFETY: a constant of the framework.
        let key: &CFString = unsafe { kSecGuestAttributeAudit };
        let value = CFData::from_bytes(bytes);
        let attributes = CFDictionary::<CFString, CFType>::from_slices(&[key], &[value.as_ref()]);
        let mut program = std::ptr::null_mut();
        // SAFETY: the key has data of the kind it needs, and the result goes to a valid place and is ours to release.
        let status = unsafe {
            SecCode::copy_guest_with_attributes(
                None,
                Some(attributes.as_opaque()),
                SecCSFlags::empty(),
                NonNull::from(&mut program),
            )
        };
        let program = created(status, program).context("the program is not known to macOS")?;
        // SAFETY: both are valid.
        let status = unsafe { program.check_validity(SecCSFlags::empty(), Some(&self.0)) };
        ensure!(
            status == 0,
            "the program is not signed as it should be ({status})"
        );
        Ok(())
    }
}

/// Whether something can be part of a rule, and adds nothing else to it.
pub fn is_plain(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_ascii_alphanumeric() || ".-".contains(c))
}

/// The part of a rule for the program `identifier` from version `oldest` on. macOS compares versions number by number, so 0.1.9 is
/// older than 0.1.10. A program that doesn't say its version is refused.
fn program(identifier: &str, oldest: &str) -> Result<String> {
    ensure!(is_plain(identifier), "a strange name: {identifier}");
    let mut numbers = oldest.split('.');
    ensure!(
        numbers.all(|number| number.parse::<u32>().is_ok()),
        "a strange version: {oldest}"
    );
    Ok(format!(
        "identifier \"{identifier}\" and info[CFBundleVersion] >= \"{oldest}\""
    ))
}

/// The developer who signed this program.
fn own_team() -> Result<Option<String>> {
    let mut program = std::ptr::null_mut();
    // SAFETY: the result goes to a valid place, and is ours to release.
    let status = unsafe { SecCode::copy_self(SecCSFlags::empty(), NonNull::from(&mut program)) };
    let program = created(status, program).context("this program is not known to macOS")?;
    let mut file: *const SecStaticCode = std::ptr::null();
    // SAFETY: as above.
    let status = unsafe { program.copy_static_code(SecCSFlags::empty(), NonNull::from(&mut file)) };
    let file = created(status, file.cast_mut()).context("this program has no file")?;
    let mut known: *const CFDictionary = std::ptr::null();
    let flags = SecCSFlags(kSecCSSigningInformation);
    // SAFETY: as above.
    let status =
        unsafe { SecCode::copy_signing_information(&file, flags, NonNull::from(&mut known)) };
    let known = created(status, known.cast_mut()).context("this program's signature")?;
    // SAFETY: a constant of the framework, which lives as long as the program. The value, if there is one, belongs to the
    // dictionary, which lives until the end of this function.
    let team = unsafe {
        let key: &CFString = kSecCodeInfoTeamIdentifier;
        known
            .value(std::ptr::from_ref(key).cast::<c_void>())
            .cast::<CFType>()
            .as_ref()
    };
    Ok(team
        .and_then(|team| team.downcast_ref::<CFString>())
        .map(ToString::to_string))
}

/// What a function of Security made for us.
fn created<T: objc2_core_foundation::Type>(status: i32, made: *mut T) -> Result<CFRetained<T>> {
    ensure!(status == 0, "macOS says {status}");
    let made = NonNull::new(made).ok_or_else(|| anyhow!("macOS gave nothing"))?;
    // SAFETY: only called with what a function has just made, which the caller has to release.
    Ok(unsafe { CFRetained::from_raw(made) })
}

/// Which program is at the other end of a Unix socket.
fn audit_token(socket: &impl AsRawFd) -> Result<AuditToken> {
    let mut token = AuditToken::default();
    let size = mem::size_of_val(&token);
    let mut length = libc::socklen_t::try_from(size)?;
    // SAFETY: `token` has room for `length` bytes, which is what macOS writes at most.
    let status = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            token.as_mut_ptr().cast(),
            &raw mut length,
        )
    };
    if status != 0 {
        return Err(std::io::Error::last_os_error()).context("who is at the other end");
    }
    ensure!(
        length as usize == size,
        "macOS said too little about the other end"
    );
    Ok(token)
}

#[cfg(test)]
mod tests {
    use std::{
        env, fs,
        io::Read,
        os::unix::net::{UnixListener, UnixStream},
        path::Path,
        process::{Command, Stdio, id},
    };

    use super::*;

    #[test]
    fn tells_programs_apart_by_who_signed_them() {
        let path = std::env::temp_dir().join(format!("mac-sys-{}.sock", std::process::id()));
        let listener = UnixListener::bind(&path).unwrap();
        let mut apples = Command::new("/usr/bin/nc")
            .arg("-U")
            .arg(&path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let (stream, _) = listener.accept().unwrap();
        let check = |rule: &str| Requirement::new(rule).unwrap().check(&stream);
        let (apple, other) = (
            check("anchor apple"),
            check("anchor apple generic and certificate leaf[subject.OU] = \"ABCDE12345\""),
        );
        apples.kill().unwrap();
        apples.wait().unwrap();
        std::fs::remove_file(&path).unwrap();
        apple.unwrap();
        assert!(other.is_err());
    }

    const NAME: &str = "com.example.versions";
    const SOCKET: &str = "PORTHOLE_TEST_SOCKET";

    /// Run by the test below, as the program at the other end.
    #[test]
    fn connects_if_asked_to() {
        if let Some(path) = env::var_os(SOCKET) {
            let mut stream = UnixStream::connect(path).unwrap();
            // Until the other end has seen enough.
            assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        }
    }

    /// Runs this program as an app with a `version`, and tells whether it is allowed with 0.1.10 as the oldest.
    fn is_allowed(folder: &Path, version: Option<&str>) -> bool {
        let app = folder.join("Test.app");
        let program = app.join("Contents/MacOS/test");
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::copy(env::current_exe().unwrap(), &program).unwrap();
        let version = version.map_or_else(String::new, |version| {
            format!("<key>CFBundleVersion</key><string>{version}</string>")
        });
        let info = format!(
            "<plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>test</string>\
             <key>CFBundleIdentifier</key><string>{NAME}</string>{version}</dict></plist>"
        );
        fs::write(app.join("Contents/Info.plist"), info).unwrap();
        let mut codesign = Command::new("/usr/bin/codesign");
        let signed = codesign.args(["--sign", "-"]).arg(&app).output().unwrap();
        assert!(signed.status.success(), "{signed:?}");
        let socket = folder.join("socket");
        let listener = UnixListener::bind(&socket).unwrap();
        let mut other = Command::new(&program)
            .args(["--exact", "signature::tests::connects_if_asked_to"])
            .env(SOCKET, &socket)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let (stream, _) = listener.accept().unwrap();
        let requirement = Requirement::new(&super::program(NAME, "0.1.10").unwrap()).unwrap();
        let allowed = requirement.check(&stream).is_ok();
        // Otherwise it may have been refused because it was gone.
        let known = Requirement::new(&format!("identifier \"{NAME}\"")).unwrap();
        known.check(&stream).unwrap();
        drop(stream);
        assert!(other.wait().unwrap().success());
        allowed
    }

    #[test]
    fn older_programs_are_refused() {
        let versions = [
            (Some("0.1.9"), false),
            (Some("0.1.9.999"), false),
            (Some("0.1.10"), true),
            // As test builds have it.
            (Some("0.1.10.900"), true),
            (Some("0.1.11"), true),
            (Some("1.0.0"), true),
            (None, false),
        ];
        for (number, (version, allowed)) in versions.into_iter().enumerate() {
            let folder = env::temp_dir().join(format!("mac-sys-{}-{number}", id()));
            fs::create_dir_all(&folder).unwrap();
            assert_eq!(is_allowed(&folder, version), allowed, "{version:?}");
            fs::remove_dir_all(&folder).unwrap();
        }
        for strange in ["", "0.1.", "0.1.x", "1\" or \"a"] {
            assert!(super::program(NAME, strange).is_err(), "{strange}");
        }
    }

    #[test]
    fn a_test_is_not_signed_by_apple() {
        let (one, _other) = std::os::unix::net::UnixStream::pair().unwrap();
        let rule = Requirement::new("anchor apple").unwrap();
        assert!(rule.check(&one).is_err());
        own_team().unwrap();
    }
}
