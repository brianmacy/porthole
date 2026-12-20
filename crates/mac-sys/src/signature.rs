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
    /// The program `identifier`, signed by the same developer as this one. `None` if this program has no developer's signature,
    /// as when somebody builds it without a certificate.
    pub fn same_developer(identifier: &str) -> Result<Option<Self>> {
        let Some(team) = own_team()? else {
            return Ok(None);
        };
        // Both become part of the rule.
        let plain = |c: char| c.is_ascii_alphanumeric() || ".-".contains(c);
        ensure!(team.chars().all(plain), "a strange developer: {team}");
        ensure!(
            identifier.chars().all(plain),
            "a strange name: {identifier}"
        );
        Self::new(&format!(
            "identifier \"{identifier}\" and anchor apple generic and certificate leaf[subject.OU] = \"{team}\""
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
        os::unix::net::UnixListener,
        process::{Command, Stdio},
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

    #[test]
    fn a_test_is_not_signed_by_apple() {
        let (one, _other) = std::os::unix::net::UnixStream::pair().unwrap();
        let rule = Requirement::new("anchor apple").unwrap();
        assert!(rule.check(&one).is_err());
        own_team().unwrap();
    }
}
