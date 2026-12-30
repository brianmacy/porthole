//! Files and folders as one stream of bytes, and back. Whoever unpacks one does not trust whoever has packed it.
//!
//! A stream starts with the number of entries (4 bytes) and the bytes of all files together (8 bytes). Each entry is its
//! kind (1), with a mark if only its owner may read it, which of the copied files and folders it belongs to (2), when it was changed (8, seconds), its size (8), the
//! length of its path (2), the path, and then as many bytes as its size says. Numbers are little-endian.

use std::{
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    io::{self, BufRead, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use aws_lc_rs::digest;
use mux::quoted;
use proto::Item;
use rustix::fs::{XattrFlags, setxattr, statvfs};
use tracing::{info, warn};

use crate::transfer::Outgoing;

/// More files and folders than this are refused.
const MAX_ENTRIES: u32 = 200_000;
/// macOS allows no longer paths either.
const MAX_PATH: u16 = 1024;
/// Most folders inside each other.
const MAX_DEPTH: usize = 100;
/// So much of the disk stays free.
const RESERVE: u64 = 1 << 30;

const FOLDER: u8 = 0;
const FILE: u8 = 1;
/// A file that is a program.
const PROGRAM: u8 = 2;
const LINK: u8 = 3;
/// Added to the kind of what only its owner may read.
const PRIVATE: u8 = 8;

/// Marks what came from another computer, as browsers do. macOS then checks a program before it runs for the first time.
const QUARANTINE: &str = "com.apple.quarantine";

/// Something to send.
struct Entry {
    kind: u8,
    /// Which of the copied files and folders.
    top: u16,
    changed: i64,
    size: u64,
    private: bool,
    /// Starts with the name of the copied file or folder.
    path: String,
    source: PathBuf,
    /// Where a link leads.
    target: String,
}

/// Files and folders that are about to be sent.
pub struct Packed(Vec<Entry>);

impl Packed {
    /// Looks at everything in `paths`, without reading the files.
    pub fn new(paths: &[PathBuf]) -> Result<Self> {
        let mut entries = Vec::new();
        for (top, path) in paths.iter().enumerate() {
            let name = path.file_name().context("a disk cannot be pasted")?;
            let name = name.to_str().context("a name that is not text")?;
            add(&mut entries, u16::try_from(top)?, path, name.to_owned(), 1)?;
        }
        Ok(Self(entries))
    }

    /// The bytes of all files together.
    pub fn bytes(&self) -> u64 {
        self.0.iter().map(|entry| entry.size).sum()
    }

    /// Sends it.
    pub fn write(&self, to: &mut Outgoing<impl FnMut(u64)>) -> Result<()> {
        to.write_all(&u32::try_from(self.0.len())?.to_le_bytes())?;
        to.write_all(&self.bytes().to_le_bytes())?;
        for entry in &self.0 {
            let path = entry.path.as_bytes();
            to.write_all(&[entry.kind | if entry.private { PRIVATE } else { 0 }])?;
            to.write_all(&entry.top.to_le_bytes())?;
            to.write_all(&entry.changed.to_le_bytes())?;
            to.write_all(&entry.size.to_le_bytes())?;
            to.write_all(&u16::try_from(path.len())?.to_le_bytes())?;
            to.write_all(path)?;
            match entry.kind {
                FOLDER => {}
                LINK => to.write_all(entry.target.as_bytes())?,
                _ => {
                    let file = File::open(&entry.source);
                    let file = file.with_context(|| quoted(entry.source.display()))?;
                    let hash = send(&file, to, entry.size).with_context(|| {
                        format!("{} has changed", quoted(entry.source.display()))
                    })?;
                    info!(direction = "sent", name = ?entry.path, bytes = entry.size, hash, "copied a file");
                }
            }
        }
        Ok(())
    }
}

fn add(
    entries: &mut Vec<Entry>,
    top: u16,
    source: &Path,
    path: String,
    depth: usize,
) -> Result<()> {
    let about = || quoted(source.display());
    ensure!(
        path.len() <= MAX_PATH.into(),
        "the path is too long: {}",
        quoted(&path)
    );
    ensure!(
        depth <= MAX_DEPTH,
        "too many folders inside each other: {}",
        quoted(&path)
    );
    ensure!(
        entries.len() < MAX_ENTRIES as usize,
        "more than {MAX_ENTRIES} files"
    );
    let is_top = depth == 1;
    // Whoever copies a link wants what it leads to. Inside a folder it stays a link.
    let data = if is_top {
        fs::metadata(source)
    } else {
        fs::symlink_metadata(source)
    };
    let data = data.with_context(about)?;
    let mut entry = Entry {
        kind: FOLDER,
        top,
        changed: data.mtime(),
        size: 0,
        private: data.mode() & 0o077 == 0,
        path,
        source: source.to_owned(),
        target: String::new(),
    };
    if data.is_symlink() {
        let target = fs::read_link(source).with_context(about)?;
        match target.to_str() {
            Some(target) if stays_inside(&entry.path, target) => entry.target = target.to_owned(),
            _ => {
                warn!(
                    "left out a link that leads out of the copied folder: {}",
                    quoted(&entry.path)
                );
                return Ok(());
            }
        }
        entry.kind = LINK;
        entry.size = entry.target.len() as u64;
    } else if data.is_file() {
        entry.kind = if data.mode() & 0o111 == 0 {
            FILE
        } else {
            PROGRAM
        };
        entry.size = data.len();
    } else if !data.is_dir() {
        warn!(
            "left out something that is neither a file nor a folder: {}",
            quoted(&entry.path)
        );
        return Ok(());
    }
    let (is_folder, path) = (data.is_dir(), entry.path.clone());
    entries.push(entry);
    if is_folder {
        for inside in fs::read_dir(source).with_context(about)? {
            let inside = inside.with_context(about)?;
            let name = inside.file_name();
            let name = name.to_str().context("a name that is not text")?;
            add(
                entries,
                top,
                &inside.path(),
                format!("{path}/{name}"),
                depth + 1,
            )?;
        }
    }
    Ok(())
}

/// Whether a link at `path` leads to something in the same copied folder. After its `..`, every step goes down, and all
/// links that it may pass stay inside too.
fn stays_inside(path: &str, target: &str) -> bool {
    let mut up = path.split('/').count() - 1;
    let mut down = false;
    if target.is_empty() || target.len() > MAX_PATH.into() || target.contains('\0') {
        return false;
    }
    Path::new(target).components().all(|step| match step {
        Component::ParentDir if !down && up > 1 => {
            up -= 1;
            true
        }
        Component::Normal(_) => {
            down = true;
            up > 0
        }
        Component::CurDir => true,
        _ => false,
    })
}

/// Sends exactly `size` bytes. Returns their SHA-256 hash.
fn send(from: &File, to: &mut Outgoing<impl FnMut(u64)>, size: u64) -> io::Result<String> {
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut left = size;
    while left > 0 {
        let block = to.read_from(from, left)?;
        if block.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        hash.update(block);
        left -= block.len() as u64;
    }
    Ok(text(hash))
}

/// Writes exactly `size` bytes to a file. Returns their SHA-256 hash.
fn receive(from: &mut impl BufRead, to: &mut File, size: u64) -> io::Result<String> {
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut left = size;
    while left > 0 {
        let block = from.fill_buf()?;
        if block.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let length = usize::try_from(left).map_or(block.len(), |left| left.min(block.len()));
        to.write_all(&block[..length])?;
        hash.update(&block[..length]);
        from.consume(length);
        left -= length as u64;
    }
    Ok(text(hash))
}

fn text(hash: digest::Context) -> String {
    let hash = hash.finish();
    hash.as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn take<const N: usize>(from: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    from.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn take_text(from: &mut impl Read, length: usize) -> Result<String> {
    let mut bytes = vec![0; length];
    from.read_exact(&mut bytes)?;
    String::from_utf8(bytes).context("a name that is not text")
}

/// Whether a path has only ordinary names, so that it stays in the folder it is added to.
fn check(path: &str) -> Result<()> {
    let ordinary = |name: &str| !matches!(name, "" | "." | "..") && !name.contains('\0');
    ensure!(
        path.split('/').all(ordinary),
        "a path that leads elsewhere: {}",
        quoted(path)
    );
    ensure!(
        path.split('/').count() <= MAX_DEPTH,
        "too many folders inside each other"
    );
    Ok(())
}

/// Makes something empty for each file and folder, in a new `folder`, until the contents arrive. Returns where they are.
pub fn prepare(folder: &Path, items: &[Item]) -> Result<Vec<PathBuf>> {
    let make = |(top, item): (usize, &Item)| {
        let inside = folder.join(top.to_string());
        make_folder(&inside, 0o700)?;
        let place = inside.join(item.name());
        if item.is_folder() {
            make_folder(&place, 0o755)?;
        } else {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true).mode(0o644);
            options.open(&place)?;
        }
        Ok(place)
    };
    items.iter().enumerate().map(make).collect()
}

/// Unpacks `tops` files and folders into `folder`, which must be new, so that nothing can be replaced. Only what comes from
/// [`prepare`] is there already if `prepared`, and stays the same file or folder. `started` learns how many bytes there are.
/// Returns where the files and folders are.
pub fn unpack(
    from: &mut impl BufRead,
    folder: &Path,
    tops: usize,
    prepared: bool,
    started: impl FnOnce(u64),
) -> Result<Vec<PathBuf>> {
    let count = u32::from_le_bytes(take(from)?);
    let mut left = u64::from_le_bytes(take(from)?);
    ensure!(count <= MAX_ENTRIES, "more than {MAX_ENTRIES} files");
    started(left);
    let disk = statvfs(folder)?;
    let free = disk.f_bavail.saturating_mul(disk.f_frsize);
    ensure!(
        left.saturating_add(RESERVE) <= free,
        "not enough space: {left} bytes, and {free} are free"
    );

    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let quarantine = format!("0081;{now:08x};Porthole;");
    let mut found: Vec<Option<String>> = vec![None; tops];
    // Made last, so that nothing can be written through one.
    let mut links = Vec::new();
    if !prepared {
        for top in 0..tops {
            make_folder(&folder.join(top.to_string()), 0o700)?;
        }
    }
    for _ in 0..count {
        let [kind] = take(from)?;
        // What others may not read there, they may not read here.
        let private = kind & PRIVATE != 0;
        let allowed = if private { 0o700 } else { 0o755 };
        let top = usize::from(u16::from_le_bytes(take(from)?));
        let changed = i64::from_le_bytes(take(from)?);
        let size = u64::from_le_bytes(take(from)?);
        let length = u16::from_le_bytes(take(from)?);
        ensure!(length <= MAX_PATH, "a path that is too long");
        let path = take_text(from, length.into())?;
        check(&path)?;
        left = left
            .checked_sub(size)
            .context("more bytes than announced")?;
        let name = found.get_mut(top).context("more files than were offered")?;
        let first = path.split('/').next().unwrap_or_default();
        // Once for each of them.
        let is_there = prepared && name.is_none() && path == first;
        if name.get_or_insert_with(|| first.to_owned()) != first {
            bail!("more files than were offered");
        }
        let place = folder.join(top.to_string()).join(&path);
        let about = || quoted(&path);
        match kind & !PRIVATE {
            FOLDER => {
                ensure!(size == 0, "a folder with contents of its own");
                if is_there {
                    ensure!(
                        fs::symlink_metadata(&place).with_context(about)?.is_dir(),
                        "a folder instead of a file"
                    );
                    fs::set_permissions(&place, Permissions::from_mode(allowed))?;
                } else {
                    make_folder(&place, allowed).with_context(about)?;
                }
            }
            kind @ (FILE | PROGRAM) => {
                let mode = if kind == FILE {
                    allowed & 0o644
                } else {
                    allowed
                };
                let mut options = OpenOptions::new();
                options.write(true).create_new(!is_there).mode(mode);
                let mut file = options.open(&place).with_context(about)?;
                if is_there {
                    file.set_permissions(Permissions::from_mode(mode))?;
                }
                let hash = receive(from, &mut file, size)?;
                if let Ok(seconds) = u64::try_from(changed)
                    && let Some(time) = UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
                {
                    file.set_modified(time).with_context(about)?;
                }
                info!(direction = "received", name = ?path, bytes = size, hash, "copied a file");
            }
            LINK => {
                ensure!(size <= MAX_PATH.into(), "a link that is too long");
                let target = take_text(from, size.try_into()?)?;
                ensure!(
                    stays_inside(&path, &target),
                    "a link that leads elsewhere: {}",
                    quoted(&path)
                );
                links.push((target, place));
                continue;
            }
            _ => bail!("an unknown kind of file"),
        }
        setxattr(
            &place,
            QUARANTINE,
            quarantine.as_bytes(),
            XattrFlags::empty(),
        )
        .with_context(about)?;
    }
    ensure!(left == 0, "fewer bytes than announced");
    for (target, place) in links {
        symlink(target, place)?;
    }
    let places = found.into_iter().enumerate().map(|(top, name)| {
        let name = name.context("fewer files than were offered")?;
        Ok(folder.join(top.to_string()).join(name))
    });
    places.collect()
}

/// Fails if there is something already.
pub fn make_folder(path: &Path, mode: u32) -> Result<()> {
    Ok(DirBuilder::new().mode(mode).create(path)?)
}

#[cfg(test)]
mod tests {
    use rustix::fs::getxattr;

    use proto::Bulk;

    use super::*;
    use crate::transfer::Credit;

    /// A folder that is gone after the test.
    struct Folder(PathBuf);

    impl Folder {
        fn new(test: &str) -> Self {
            let name = format!("porthole-files-{}-{test}", std::process::id());
            let folder = std::env::temp_dir().join(name);
            fs::create_dir(&folder).unwrap();
            Self(folder)
        }

        fn sub(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(&path).unwrap();
            path
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn pack(paths: &[PathBuf]) -> Vec<u8> {
        let packed = Packed::new(paths).unwrap();
        let (peer, mut pieces) = tokio::sync::mpsc::channel(1);
        let sender = std::thread::spawn(move || {
            let mut to = Outgoing::new(1, Credit::new(u64::MAX), peer, |_| {});
            packed.write(&mut to).unwrap();
            to.flush().unwrap();
        });
        let mut all = Vec::new();
        while let Some(Bulk::Piece { bytes, .. }) = pieces.blocking_recv() {
            all.extend(bytes);
        }
        sender.join().unwrap();
        all
    }

    #[test]
    fn files_and_folders_arrive_as_they_were() {
        let folder = Folder::new("whole");
        let (here, there) = (folder.sub("here"), folder.sub("there"));
        let app = folder.sub("here/My App");
        fs::create_dir_all(app.join("Versions/A/empty")).unwrap();
        fs::write(app.join("Versions/A/run"), vec![7; 3 * Bulk::MAX_PIECE + 1]).unwrap();
        fs::set_permissions(app.join("Versions/A/run"), PermissionsExt::from_mode(0o755)).unwrap();
        symlink("A", app.join("Versions/Current")).unwrap();
        symlink("Versions/Current/run", app.join("run")).unwrap();
        symlink("../../run", app.join("Versions/A/up")).unwrap();
        symlink("/etc/passwd", app.join("out")).unwrap();
        // Two with the same name, from different folders.
        let (one, two) = (here.join("ü 🎉.txt"), folder.sub("other").join("ü 🎉.txt"));
        fs::write(&one, "one").unwrap();
        fs::write(&two, "").unwrap();
        fs::set_permissions(&two, PermissionsExt::from_mode(0o600)).unwrap();
        fs::set_permissions(
            app.join("Versions/A/empty"),
            PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let time = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        File::options()
            .write(true)
            .open(&one)
            .unwrap()
            .set_modified(time)
            .unwrap();

        let bytes = pack(&[app, one, two]);
        let mut total = 0;
        let mut from = &bytes[..];
        let found = unpack(&mut from, &there, 3, false, |bytes| total = bytes).unwrap();
        assert!(from.is_empty());
        assert!(total > 3 * Bulk::MAX_PIECE as u64);
        let [app, one, two] = &found[..] else {
            panic!("{found:?}");
        };
        assert_eq!(app.file_name().unwrap(), "My App");
        assert_eq!(
            fs::read(app.join("run")).unwrap(),
            vec![7; 3 * Bulk::MAX_PIECE + 1]
        );
        assert_eq!(
            fs::read(app.join("Versions/A/up")).unwrap().len(),
            3 * Bulk::MAX_PIECE + 1
        );
        assert_eq!(
            fs::read_link(app.join("Versions/Current")).unwrap(),
            Path::new("A")
        );
        assert_eq!(fs::metadata(app.join("run")).unwrap().mode() & 0o777, 0o755);
        let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;
        assert!(app.join("Versions/A/empty").is_dir());
        assert_eq!(mode(&app.join("Versions/A/empty")), 0o700);
        assert_eq!(mode(app), 0o755);
        assert_eq!(mode(two), 0o600);
        assert!(fs::symlink_metadata(app.join("out")).is_err());
        assert_eq!(fs::read(one).unwrap(), b"one");
        assert_eq!(fs::metadata(one).unwrap().mode() & 0o777, 0o644);
        assert_eq!(fs::metadata(one).unwrap().modified().unwrap(), time);
        assert_eq!(fs::read(two).unwrap(), b"");
        for path in [app, one, &app.join("Versions/A/run")] {
            let mut mark = [0; 64];
            let length = getxattr(path, QUARANTINE, &mut mark).unwrap();
            assert!(mark[..length].starts_with(b"0081;"));
        }
    }

    /// Kind, top, path and contents.
    type Part<'a> = (u8, u16, &'a str, &'a [u8]);

    fn stream(entries: &[Part<'_>]) -> Vec<u8> {
        let total: usize = entries.iter().map(|entry| entry.3.len()).sum();
        let mut bytes = (entries.len() as u32).to_le_bytes().to_vec();
        bytes.extend((total as u64).to_le_bytes());
        for (kind, top, path, contents) in entries {
            bytes.push(*kind);
            bytes.extend(top.to_le_bytes());
            bytes.extend(0_i64.to_le_bytes());
            bytes.extend((contents.len() as u64).to_le_bytes());
            bytes.extend((path.len() as u16).to_le_bytes());
            bytes.extend(path.as_bytes());
            bytes.extend(*contents);
        }
        bytes
    }

    #[test]
    fn what_is_dragged_stays_the_same_file_when_its_contents_arrive() {
        let folder = Folder::new("dragged");
        let (here, there) = (folder.sub("here"), folder.sub("there"));
        let (file, inside) = (here.join("a ü.txt"), folder.sub("here/Folder"));
        fs::write(&file, "contents").unwrap();
        fs::write(inside.join("b"), "more").unwrap();
        let item = |name: &str, folder| Item::new(name.into(), folder).unwrap();
        let items = [item("a ü.txt", false), item("Folder", true)];
        let before = prepare(&there, &items).unwrap();
        let numbers = || before.iter().map(|it| fs::metadata(it).unwrap().ino());
        let old: Vec<_> = numbers().collect();
        assert!(prepare(&there, &items).is_err());

        let bytes = pack(&[file, inside]);
        let after = unpack(&mut &bytes[..], &there, 2, true, |_| {}).unwrap();
        assert_eq!(after, before);
        assert!(numbers().eq(old));
        assert_eq!(fs::read(&after[0]).unwrap(), b"contents");
        assert_eq!(fs::read(after[1].join("b")).unwrap(), b"more");
        assert!(getxattr(&after[0], QUARANTINE, &mut [0_u8; 100][..]).is_ok());

        // Something else than was announced.
        let there = folder.sub("other");
        prepare(&there, &[item("a ü.txt", true), item("Folder", false)]).unwrap();
        assert!(unpack(&mut &bytes[..], &there, 2, true, |_| {}).is_err());
        // Nothing arrives twice.
        let there = folder.sub("twice");
        prepare(&there, &[item("x", false)]).unwrap();
        let entries = &[(FILE, 0, "x", &b"1"[..]), (FILE, 0, "x", b"2")];
        assert!(unpack(&mut &stream(entries)[..], &there, 1, true, |_| {}).is_err());
    }

    #[test]
    fn nothing_gets_out_of_its_folder() {
        let folder = Folder::new("hostile");
        let evil: &[&[Part<'_>]] = &[
            &[(FILE, 0, "../evil", b"x")],
            &[(FILE, 0, "/tmp/evil", b"x")],
            &[(FILE, 0, "", b"x")],
            &[(FILE, 0, "a\0b", b"x")],
            &[(FOLDER, 0, "a", b""), (FILE, 0, "a/../../evil", b"x")],
            &[(FOLDER, 0, "a", b""), (FILE, 0, "a//evil", b"x")],
            // Links out, also through another one.
            &[(LINK, 0, "a", b"/etc")],
            &[(LINK, 0, "a", b"..")],
            &[(LINK, 0, "a", b"evil")],
            &[(FOLDER, 0, "a", b""), (LINK, 0, "a/b", b"../../evil")],
            &[(FOLDER, 0, "a", b""), (LINK, 0, "a/b", b"../a")],
            &[(FOLDER, 0, "a", b""), (LINK, 0, "a/b", b"c/../../evil")],
            // Writing through a link.
            &[
                (FOLDER, 0, "a", b""),
                (LINK, 0, "a/b", b"c"),
                (FILE, 0, "a/b/evil", b"x"),
            ],
            // Replacing something, also where capital letters do not count.
            &[(FILE, 0, "a", b"x"), (FILE, 0, "a", b"y")],
            &[
                (FOLDER, 0, "a", b""),
                (FILE, 0, "a/b", b"x"),
                (FOLDER, 0, "a/b", b""),
            ],
            // Not what was offered.
            &[(FILE, 1, "a", b"x")],
            &[(FILE, 0, "a", b"x"), (FILE, 0, "b", b"x")],
            &[],
            &[(FOLDER, 0, "a", b"x")],
            &[(7, 0, "a", b"x")],
            &[(20, 0, "a", b"x")],
        ];
        for (number, entries) in evil.iter().enumerate() {
            let place = folder.sub(&format!("{number}/in"));
            let result = unpack(&mut &stream(entries)[..], &place, 1, false, |_| {});
            assert!(result.is_err(), "{entries:?} became {result:?}");
            let outside: Vec<_> = fs::read_dir(place.parent().unwrap()).unwrap().collect();
            assert_eq!(outside.len(), 1, "{entries:?} got out");
        }
        // More than fits, which must not even start.
        let mut huge = stream(&[(FILE, 0, "a", b"x")]);
        huge[4..12].copy_from_slice(&u64::MAX.to_le_bytes());
        let error = unpack(&mut &huge[..], &folder.sub("huge"), 1, false, |_| {}).unwrap_err();
        assert!(error.to_string().contains("not enough space"), "{error}");
    }

    #[test]
    fn damaged_streams_never_panic_or_get_out() {
        let folder = Folder::new("damaged");
        let good = stream(&[
            (FOLDER, 0, "a", b""),
            (FILE, 0, "a/file", b"contents"),
            (LINK, 0, "a/link", b"file"),
            (PROGRAM, 1, "b", b"x"),
        ]);
        let mut seed = 1_u32;
        let mut random = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize
        };
        for round in 0..3000 {
            let mut bytes = good.clone();
            for _ in 0..=random() % 3 {
                let place = random() % bytes.len();
                bytes[place] = random() as u8;
            }
            bytes.truncate(
                good.len()
                    - if round % 4 == 0 {
                        random() % good.len()
                    } else {
                        0
                    },
            );
            let outer = folder.sub("round");
            let place = folder.sub("round/in");
            // Either is fine.
            let _ = unpack(&mut &bytes[..], &place, 2, false, |_| {});
            assert_eq!(fs::read_dir(&outer).unwrap().count(), 1);
            fs::remove_dir_all(outer).unwrap();
        }
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 0);
    }
}
