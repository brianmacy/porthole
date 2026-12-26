//! Files that only root can change.

use std::{
    ffi::{c_int, c_uint, c_void},
    fs::File,
    io::{self, ErrorKind, Read},
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::MetadataExt,
    },
    path::{Component, Path, PathBuf},
    ptr,
};

use anyhow::{Context, Result, bail, ensure};
use rustix::fs::{CWD, Mode, OFlags, fstatfs, openat};

const ROOT: u32 = 0;

// From macOS's `sys/acl.h`. libc has none of it.
const ACL_TYPE_EXTENDED: c_uint = 0x100;
const ACL_FIRST_ENTRY: c_int = 0;
const ACL_NEXT_ENTRY: c_int = -1;
const ACL_EXTENDED_DENY: c_uint = 2;
/// Reading, running, and waiting for others: `ACL_READ_DATA`, `ACL_EXECUTE`, `ACL_READ_ATTRIBUTES`, `ACL_READ_EXTATTRIBUTES`,
/// `ACL_READ_SECURITY` and `ACL_SYNCHRONIZE`. Everything else changes something.
const HARMLESS: u64 = 1 << 1 | 1 << 3 | 1 << 7 | 1 << 9 | 1 << 11 | 1 << 20;

unsafe extern "C" {
    fn acl_get_fd_np(fd: c_int, kind: c_uint) -> *mut c_void;
    fn acl_get_entry(acl: *mut c_void, which: c_int, entry: *mut *mut c_void) -> c_int;
    fn acl_get_tag_type(entry: *mut c_void, tag: *mut c_uint) -> c_int;
    fn acl_get_permset_mask_np(entry: *mut c_void, mask: *mut u64) -> c_int;
    fn acl_free(object: *mut c_void) -> c_int;
}

/// An access control list, which can allow more than the mode of a file does.
struct Acl(*mut c_void);

impl Drop for Acl {
    fn drop(&mut self) {
        // SAFETY: it came from `acl_get_fd_np`, and nothing uses it any more.
        unsafe { acl_free(self.0) };
    }
}

impl Acl {
    /// `None` if the file has none, as almost all.
    fn of(file: &File) -> Result<Option<Self>> {
        // SAFETY: the file is open.
        let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
        if !acl.is_null() {
            return Ok(Some(Self(acl)));
        }
        let error = io::Error::last_os_error();
        if error.kind() == ErrorKind::NotFound {
            return Ok(None);
        }
        Err(error).context("its access control list")
    }

    /// Whether it lets anybody change something.
    fn allows_changes(&self) -> Result<bool> {
        let mut which = ACL_FIRST_ENTRY;
        loop {
            let mut entry = ptr::null_mut();
            // SAFETY: the list is valid, and the result goes to a valid place.
            if unsafe { acl_get_entry(self.0, which, &raw mut entry) } != 0 {
                let error = io::Error::last_os_error();
                // How macOS says that there are no more.
                ensure!(error.kind() == ErrorKind::InvalidInput, error);
                return Ok(false);
            }
            which = ACL_NEXT_ENTRY;
            let (mut tag, mut allowed) = (0, 0);
            // SAFETY: the entry belongs to the list, which is still there, and the results go to valid places.
            let status = unsafe {
                acl_get_tag_type(entry, &raw mut tag)
                    | acl_get_permset_mask_np(entry, &raw mut allowed)
            };
            ensure!(status == 0, io::Error::last_os_error());
            if tag != ACL_EXTENDED_DENY && allowed & !HARMLESS != 0 {
                return Ok(true);
            }
        }
    }
}

/// Fails if somebody other than `owner` can change what is open here.
fn check(file: &File, owner: u32) -> Result<()> {
    // Any user can mount a disk image that says its files are root's. macOS believes such a disk as little as we do: it runs no
    // program there as the program's owner.
    let disk = fstatfs(file)?;
    let flags = disk.f_flags.cast_signed();
    ensure!(
        disk.f_owner == ROOT
            && flags & libc::MNT_LOCAL != 0
            && flags & (libc::MNT_NOSUID | libc::MNT_IGNORE_OWNERSHIP) == 0,
        "it is on a disk whose owners do not count"
    );
    let about = file.metadata()?;
    ensure!(
        about.uid() == owner,
        "it belongs to user {}, not to {owner}",
        about.uid()
    );
    ensure!(
        about.mode() & 0o022 == 0,
        "others can write it (mode {:o})",
        about.mode() & 0o7777
    );
    if let Some(acl) = Acl::of(file)? {
        ensure!(
            !acl.allows_changes()?,
            "its access control list lets others change it"
        );
    }
    Ok(())
}

/// Opens a file or folder that only root can change or replace. That needs the same of every folder above it, and no symbolic links.
/// What is checked is what is open, so nobody can swap it afterwards.
pub fn open(path: &Path) -> Result<File> {
    let mut so_far = PathBuf::new();
    let mut file: Option<File> = None;
    for part in path.components() {
        so_far.push(part);
        let refused = || format!("{} is not only root's", so_far.display());
        match part {
            Component::RootDir | Component::Normal(_) => {}
            _ => bail!("{} is not a plain path", path.display()),
        }
        ensure!(
            file.is_some() || part == Component::RootDir,
            "{} is not a whole path",
            path.display()
        );
        // Without waiting for the other end, if it is a pipe.
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        // The first part is `/`, wherever it is opened from.
        let folder = file.as_ref().map_or(CWD, File::as_fd);
        let opened = openat(folder, part.as_os_str(), flags, Mode::empty());
        let opened = File::from(opened.with_context(refused)?);
        check(&opened, ROOT).with_context(refused)?;
        file = Some(opened);
    }
    file.context("no path")
}

/// The text of a file that only root can change, see [`open`].
pub fn read(path: &Path) -> Result<String> {
    let name = || path.display().to_string();
    let mut file = open(path)?;
    ensure!(file.metadata()?.is_file(), "{} is not a file", name());
    let mut text = String::new();
    file.read_to_string(&mut text).with_context(name)?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use std::{
        fs::{self, Permissions},
        os::unix::fs::PermissionsExt,
        process::Command,
    };

    use super::*;

    /// A file of macOS, which nobody but root can change.
    const ROOTS: &str = "/private/etc/hosts";

    fn why_not(path: &str) -> String {
        format!("{:#}", read(Path::new(path)).unwrap_err())
    }

    #[test]
    fn reads_what_only_root_can_change() {
        assert_eq!(
            read(Path::new(ROOTS)).unwrap(),
            fs::read_to_string(ROOTS).unwrap()
        );
        open(Path::new("/Library")).unwrap();
    }

    #[test]
    fn refuses_links_folders_and_odd_paths() {
        // `/etc` is a link to `/private/etc`.
        assert!(why_not("/etc/hosts").starts_with("/etc is not only root's"));
        assert!(why_not("/private/etc").contains("not a file"));
        assert!(why_not("private/etc/hosts").contains("not a whole path"));
        assert!(why_not("/private/etc/../etc/hosts").contains("not a plain path"));
        assert!(why_not("").contains("no path"));
        assert!(why_not("/private/etc/no such file").contains("not only root's"));
    }

    #[test]
    fn refuses_what_a_user_can_change() {
        // Root's folder, but everybody can put something into it.
        assert!(
            why_not("/private/tmp/any").contains("/private/tmp is not only root's: others can")
        );
        let file = std::env::temp_dir().join(format!("mac-sys-{}-mine", std::process::id()));
        fs::write(&file, "log: info\n").unwrap();
        let opened = File::open(&file).unwrap();
        let me = opened.metadata().unwrap().uid();
        let refused = read(&file.canonicalize().unwrap());
        let not_mine = check(&opened, me + 1);
        let mode = |mode| {
            fs::set_permissions(&file, Permissions::from_mode(mode)).unwrap();
            check(&opened, me)
        };
        let [private, plain, group, all] = [0o600, 0o644, 0o664, 0o646].map(mode);
        fs::set_permissions(&file, Permissions::from_mode(0o644)).unwrap();
        let list = |entry: &str| {
            let chmod = |arguments: &[&str]| {
                let status = Command::new("/bin/chmod")
                    .args(arguments)
                    .arg(&file)
                    .status();
                assert!(status.unwrap().success());
            };
            chmod(&["+a", entry]);
            let result = check(&opened, me);
            chmod(&["-N"]);
            result
        };
        let [denies, reads, writes, owns] = [
            "everyone deny delete",
            "everyone allow read,execute",
            "everyone allow write",
            "everyone allow chown",
        ]
        .map(list);
        fs::remove_file(&file).unwrap();
        for fine in [private, plain, denies, reads] {
            fine.unwrap();
        }
        for bad in [refused.map(drop), not_mine, group, all, writes, owns] {
            assert!(bad.is_err());
        }
    }
}
