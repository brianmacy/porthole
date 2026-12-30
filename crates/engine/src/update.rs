//! The compressed form of a change.
//!
//! It is compressed with zstd and holds, uncompressed:
//! - how far the moved tiles come from, in rows (4 bytes, signed, little-endian)
//! - one bit per tile: moved
//! - one bit per tile: replaced
//! - the pixels of each replaced tile, row by row
//!
//! A large change is compressed in several parts, which follow each other as frames of zstd. Together they are the same as one.
//!
//! The viewer moves first, then replaces.

use std::{fmt, io, mem, thread};

use proto::Size;
use zstd::bulk::{Compressor, Decompressor};

use crate::picture::{Dirty, Frame, Grid, Picture, Rect};

/// The fastest of zstd's normal levels.
pub(crate) const LEVEL: i32 = 1;
const DISTANCE: usize = 4;
/// Changes of up to this many tiles are never split, because they are small in any case.
const FEW: usize = 64;
/// A guess for the first big change: half of a tile's pixels.
const TILE_BYTES: usize = 2048;
/// So many bytes keep a core busy for so much longer than it takes to ask it.
const PART: usize = 1 << 20;
/// Most of what a change gains comes from the first few cores.
const CORES: usize = 4;

/// Why a change could not be made or applied.
#[derive(Debug)]
pub enum Error {
    /// zstd failed, at the viewer usually because the data is damaged or too long.
    Compression(io::Error),
    /// The change does not fit the picture.
    Malformed,
    /// The frame has another size than the session.
    WrongSize,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compression(e) => write!(f, "compression: {e}"),
            Self::Malformed => f.write_str("malformed change"),
            Self::WrongSize => f.write_str("the frame has the wrong size"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Compression(error)
    }
}

/// A change that is ready to send.
#[derive(Debug)]
pub struct Sent {
    /// For [`Receiver::apply`].
    pub body: Vec<u8>,
    /// Tiles that only moved.
    pub moved: usize,
    /// Tiles with new pixels.
    pub replaced: usize,
    /// Tiles that are still different at the viewer, because the change was too big for one piece.
    pub left: usize,
    /// Where it has changed although it should not have, found while looking [`Dirty::Anywhere`].
    pub missed: Vec<Rect>,
}

/// The host's side.
pub struct Sender {
    grid: Grid,
    /// What the viewer has after applying everything sent.
    viewer: Picture,
    packers: Vec<Packer>,
    /// Each thread that helps calls this first.
    prepare: fn(),
    /// How many bytes a new tile took last time, after compression.
    tile_bytes: usize,
    /// Where the next piece of a big change begins, so that every part of the screen gets its turn.
    next: usize,
    /// The tiles that may be different at the viewer.
    suspects: Vec<bool>,
    /// The tiles that the viewer shows as a video at the moment. They are not in any change.
    covered: Vec<bool>,
    /// The tiles that were a video, so the viewer has to paint them again, even if nothing in them has changed.
    stale: Vec<bool>,
    /// A change before and after compression. Kept, because macOS takes longer to hand out so much memory than we need to fill it.
    plain: Vec<u8>,
}

/// Compresses one part of a change.
struct Packer {
    compressor: Compressor<'static>,
    packed: Vec<u8>,
}

impl Packer {
    fn pack(&mut self, plain: &[u8]) -> io::Result<()> {
        self.packed.clear();
        self.compressor
            .compress_to_buffer(plain, &mut self.packed)?;
        Ok(())
    }
}

impl Sender {
    /// The viewer starts with an empty [`Receiver`] of the same size.
    pub fn new(size: Size) -> Result<Self, Error> {
        Self::with_threads(size, || {})
    }

    /// The same, but each thread that helps with a large change calls `prepare` first, for example to get its priority.
    pub fn with_threads(size: Size, prepare: fn()) -> Result<Self, Error> {
        let grid = Grid::new(size.width(), size.height());
        // Enough for any change, so that none waits for memory. macOS only provides what is written to.
        let longest = DISTANCE + grid.tiles().div_ceil(8) * 2 + size.width() * size.height() * 4;
        let packer = |_| {
            Ok(Packer {
                compressor: Compressor::new(LEVEL)?,
                packed: Vec::with_capacity(zstd::zstd_safe::compress_bound(longest)),
            })
        };
        Ok(Self {
            grid,
            viewer: Picture::new(size.width(), size.height()),
            packers: (0..CORES).map(packer).collect::<io::Result<_>>()?,
            prepare,
            tile_bytes: TILE_BYTES,
            next: 0,
            suspects: vec![true; grid.tiles()],
            covered: vec![false; grid.tiles()],
            stale: vec![false; grid.tiles()],
            plain: Vec::new(),
        })
    }

    /// Equal to [`Picture::fingerprint`] at the viewer once it has applied everything.
    pub fn fingerprint(&self) -> u64 {
        self.viewer.fingerprint()
    }

    /// What the viewer needs to show `now`, or `None` if it already does. A change that takes many more bytes than `piece`
    /// comes in several pieces. Call this again for the next one, with the newest frame.
    pub fn update(&mut self, now: &Frame<'_>, piece: usize) -> Result<Option<Sent>, Error> {
        self.update_in(now, piece, &Dirty::Anywhere)
    }

    /// Remembers where to look the next time.
    pub fn suspect(&mut self, dirty: &Dirty) {
        if let Dirty::In(areas) = dirty {
            for area in areas {
                self.grid.mark(area, &mut self.suspects);
            }
        }
    }

    /// From now on the viewer shows this area as a video, or nothing. What was one before is in the next changes, exactly.
    pub fn cover(&mut self, area: Option<&Rect>) {
        for (stale, covered) in self.stale.iter_mut().zip(&mut self.covered) {
            *stale |= mem::take(covered);
        }
        if let Some(area) = area {
            self.grid.mark(area, &mut self.covered);
        }
    }

    /// The same, but looks only where `now` is `dirty`: where it may differ from the frame of the last call.
    pub fn update_in(
        &mut self,
        now: &Frame<'_>,
        piece: usize,
        dirty: &Dirty,
    ) -> Result<Option<Sent>, Error> {
        let before = self.viewer.frame();
        if now.size() != before.size() {
            return Err(Error::WrongSize);
        }
        self.suspect(dirty);
        let before = self.viewer.frame();
        let (changed, missed) = match dirty {
            Dirty::In(_) => (self.grid.changed(now, &before, &self.suspects), Vec::new()),
            Dirty::Anywhere => {
                let everywhere = vec![true; self.grid.tiles()];
                let changed = self.grid.changed(now, &before, &everywhere);
                let told = |tile: usize| self.suspects[tile] || self.covered[tile];
                let missed = changed.iter().filter(|tile| !told(**tile));
                let missed = self.grid.join(missed.copied());
                (changed, missed)
            }
        };
        self.suspects.fill(false);
        let mut wanted = vec![false; self.grid.tiles()];
        for tile in changed {
            wanted[tile] = true;
        }
        let shown = self.stale.iter().zip(&self.covered);
        for (wanted, (stale, covered)) in wanted.iter_mut().zip(shown) {
            *wanted = (*wanted || *stale) && !covered;
        }
        let wanted = wanted.iter().enumerate().filter(|(_, wanted)| **wanted);
        let changed: Vec<usize> = wanted.map(|(tile, _)| tile).collect();
        if changed.is_empty() {
            return Ok(None);
        }
        // The rest of a picture has not scrolled again.
        let is_rest = matches!(dirty, Dirty::In(areas) if areas.is_empty());
        let distance = (!is_rest).then(|| self.grid.scrolled(now, &before, &changed));
        let distance = distance.flatten().unwrap_or(0);
        let (moved, waiting): (Vec<usize>, Vec<usize>) = changed
            .iter()
            .partition(|tile| distance != 0 && self.grid.moved(now, &before, **tile, distance));

        // Every part of the screen gets its turn.
        let first = waiting.partition_point(|tile| *tile < self.next);
        let mut most = (piece / self.tile_bytes.max(1)).max(FEW);
        let (body, replaced) = loop {
            let turn = waiting[first..].iter().chain(&waiting[..first]);
            let mut replaced: Vec<usize> = turn.take(most).copied().collect();
            let last = replaced.last().copied();
            // The viewer reads them in this order.
            replaced.sort_unstable();
            let body = self.pack(now, distance, [&moved, &replaced])?;
            if replaced.len() >= FEW {
                self.tile_bytes = body.len() / replaced.len();
            }
            // These tiles are much harder to compress than the last ones. So few that it fits are less than half as many.
            if replaced.len() > FEW && body.len() / 2 > piece {
                most = (piece / self.tile_bytes.max(1)).max(FEW);
                continue;
            }
            if replaced.len() < waiting.len() {
                self.next = last.map_or(0, |tile| tile + 1);
            }
            break (body, replaced);
        };
        for tile in &waiting {
            self.suspects[*tile] = true;
        }
        for tile in &replaced {
            self.suspects[*tile] = false;
        }
        let left = waiting.len() - replaced.len();
        for tile in moved.iter().chain(&replaced) {
            self.viewer.take_tile(now, &self.grid.area(*tile));
            self.stale[*tile] = false;
        }
        Ok(Some(Sent {
            body,
            moved: moved.len(),
            replaced: replaced.len(),
            left,
            missed,
        }))
    }

    /// The compressed form of a change, with the tiles that moved and those with new pixels.
    fn pack(
        &mut self,
        now: &Frame<'_>,
        distance: isize,
        [moved, replaced]: [&[usize]; 2],
    ) -> Result<Vec<u8>, Error> {
        // Tiles are 32x32, so even 5K pictures are far below the limits of these numbers.
        let body = &mut self.plain;
        body.clear();
        body.extend((distance as i32).to_le_bytes());
        for tiles in [moved, replaced] {
            let mut bits = vec![0_u8; self.grid.tiles().div_ceil(8)];
            for tile in tiles {
                bits[tile / 8] |= 1 << (tile % 8);
            }
            body.extend(bits);
        }
        for tile in replaced {
            let area = self.grid.area(*tile);
            for y in area.y..area.y + area.height {
                body.extend_from_slice(now.row(area.x, y, area.width));
            }
        }
        let count = (body.len() / PART).clamp(1, CORES);
        let prepare = self.prepare;
        let packers = &mut self.packers[..count];
        let parts = body.chunks(body.len().div_ceil(count));
        thread::scope(|scope| {
            let mut work = packers.iter_mut().zip(parts);
            // This thread does the first part itself.
            let own = work.next();
            let helpers: Vec<_> = work
                .map(|(packer, part)| {
                    thread::Builder::new().spawn_scoped(scope, move || {
                        prepare();
                        packer.pack(part)
                    })
                })
                .collect::<io::Result<_>>()?;
            let own = own.map_or(Ok(()), |(packer, part)| packer.pack(part));
            let join = |helper: thread::ScopedJoinHandle<'_, io::Result<()>>| {
                let failed = |_| Err(io::Error::other("a thread that compresses has failed"));
                helper.join().unwrap_or_else(failed)
            };
            helpers.into_iter().map(join).fold(own, io::Result::and)
        })?;
        let parts: Vec<&[u8]> = packers.iter().map(|it| it.packed.as_slice()).collect();
        Ok(parts.concat())
    }
}

/// The viewer's side.
pub struct Receiver {
    grid: Grid,
    picture: Picture,
    decompressor: Decompressor<'static>,
    /// The last change, unpacked. Kept for the same reason as the sender's.
    plain: Vec<u8>,
}

impl Receiver {
    /// Starts with an all-zero picture.
    pub fn new(size: Size) -> Result<Self, Error> {
        Ok(Self {
            grid: Grid::new(size.width(), size.height()),
            picture: Picture::new(size.width(), size.height()),
            decompressor: Decompressor::new()?,
            plain: Vec::new(),
        })
    }

    /// What to show.
    pub fn picture(&self) -> &Picture {
        &self.picture
    }

    /// Applies a change completely or, if it is malformed, not at all. Returns the areas to redraw.
    pub fn apply(&mut self, body: &[u8]) -> Result<Vec<Rect>, Error> {
        let bits = self.grid.tiles().div_ceil(8);
        let all_pixels = self.picture.frame().size();
        let longest = DISTANCE + 2 * bits + all_pixels.0 * all_pixels.1 * 4;
        let mut plain = mem::take(&mut self.plain);
        plain.clear();
        plain.reserve_exact(longest);
        let result = self
            .decompressor
            .decompress_to_buffer(body, &mut plain)
            .map_err(Error::from)
            .and_then(|_| self.apply_plain(&plain));
        self.plain = plain;
        result
    }

    fn apply_plain(&mut self, body: &[u8]) -> Result<Vec<Rect>, Error> {
        let bits = self.grid.tiles().div_ceil(8);
        let (distance, rest) = body.split_first_chunk().ok_or(Error::Malformed)?;
        let distance = i32::from_le_bytes(*distance) as isize;
        let (moved, rest) = rest.split_at_checked(bits).ok_or(Error::Malformed)?;
        let (replaced, mut pixels) = rest.split_at_checked(bits).ok_or(Error::Malformed)?;
        let mut moved = self.tiles(moved)?;
        let replaced = self.tiles(replaced)?;

        // Check everything before touching the picture.
        let sources_fit = moved
            .iter()
            .all(|tile| self.grid.source(&self.grid.area(*tile), distance).is_some());
        let areas = replaced.iter().map(|tile| self.grid.area(*tile));
        let expected: usize = areas.map(|area| area.width * area.height * 4).sum();
        if !sources_fit || pixels.len() != expected {
            return Err(Error::Malformed);
        }

        // Never overwrite a row that is still to be moved.
        if distance < 0 {
            moved.reverse();
        }
        for tile in &moved {
            let area = self.grid.area(*tile);
            let from = self.grid.source(&area, distance).ok_or(Error::Malformed)?;
            let mut lines: Vec<usize> = (0..area.height).collect();
            if distance < 0 {
                lines.reverse();
            }
            for line in lines {
                self.picture
                    .copy_row(area.x, from + line, area.y + line, area.width);
            }
        }
        for tile in &replaced {
            let area = self.grid.area(*tile);
            for y in area.y..area.y + area.height {
                let row = self.picture.row_mut(area.x, y, area.width);
                let (new, rest) = pixels.split_at(row.len());
                row.copy_from_slice(new);
                pixels = rest;
            }
        }
        let mut changed = moved;
        changed.extend(replaced);
        changed.sort_unstable();
        Ok(self.grid.join(changed.into_iter()))
    }

    fn tiles(&self, bits: &[u8]) -> Result<Vec<usize>, Error> {
        let tiles: Vec<usize> = (0..bits.len() * 8)
            .filter(|tile| bits[tile / 8] & (1 << (tile % 8)) != 0)
            .collect();
        match tiles.last() {
            Some(last) if *last >= self.grid.tiles() => Err(Error::Malformed),
            _ => Ok(tiles),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only what is said to be dirty is looked at, and a look at everything finds what was missed.
    #[test]
    fn looks_where_it_is_told_and_notices_what_was_missed() {
        let mut sender = Sender::new(size()).unwrap();
        let mut receiver = Receiver::new(size()).unwrap();
        let mut pixels = text(0);
        let mut send = |pixels: &[u8], piece, dirty: &Dirty| {
            let frame = Frame::new(pixels, WIDTH * 4, WIDTH, HEIGHT).unwrap();
            let sent = sender.update_in(&frame, piece, dirty).unwrap();
            if let Some(sent) = &sent {
                receiver.apply(&sent.body).unwrap();
            }
            let same = receiver.picture().frame().row(0, 0, WIDTH) == &pixels[..WIDTH * 4]
                && receiver.picture().fingerprint() == sender.fingerprint();
            (
                sent.map(|sent| (sent.replaced, sent.left, sent.missed.len())),
                same,
            )
        };
        let nothing = Dirty::In(Vec::new());
        // The first one is looked at everywhere in any case, and its rest too, piece by piece.
        let (mut sent, _) = send(&pixels, 1, &nothing);
        while let Some((_, left, _)) = sent
            && left > 0
        {
            (sent, _) = send(&pixels, 1, &nothing);
        }
        assert_eq!(send(&pixels, 1, &Dirty::Anywhere), (None, true));

        // Two pixels, on the borders of tiles.
        let at = |x: usize, y: usize| (y * WIDTH + x) * 4;
        pixels[at(31, 0)] ^= 255;
        pixels[at(WIDTH - 1, HEIGHT - 1)] ^= 255;
        let area = |x, y| Rect {
            x,
            y,
            width: 1,
            height: 1,
        };
        assert_eq!(send(&pixels, 1, &nothing), (None, false));
        let first = Dirty::In(vec![area(31, 0), area(WIDTH, 0), area(0, usize::MAX)]);
        assert_eq!(send(&pixels, 1, &first), (Some((1, 0, 0)), true));
        assert_eq!(send(&pixels, 1, &Dirty::Anywhere), (Some((1, 0, 1)), true));
        assert_eq!(send(&pixels, 1, &Dirty::Anywhere), (None, true));
    }

    #[test]
    fn skipped_frames_add_up() {
        let area = |x| Rect {
            x,
            y: 0,
            width: 1,
            height: 1,
        };
        let mut dirty = Dirty::In(vec![area(1)]);
        dirty.add(Dirty::In(vec![area(2)]));
        assert_eq!(dirty, Dirty::In(vec![area(1), area(2)]));
        dirty.add(Dirty::In(vec![area(3); Dirty::MOST]));
        assert_eq!(dirty, Dirty::Anywhere);
        dirty.add(Dirty::In(Vec::new()));
        assert_eq!(dirty, Dirty::Anywhere);
    }

    /// Not a multiple of the tile size, so the edges are cut off.
    const WIDTH: usize = 700;
    const HEIGHT: usize = 490;

    fn size() -> Size {
        Size::new(WIDTH as u16, HEIGHT as u16).unwrap()
    }

    /// Something like text: rows that differ from each other, with the same background.
    fn text(scrolled: usize) -> Vec<u8> {
        let mut bytes = vec![30; WIDTH * HEIGHT * 4];
        for (y, row) in bytes.chunks_mut(WIDTH * 4).enumerate() {
            let line = y + scrolled;
            if line % 20 > 14 {
                continue;
            }
            for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                // Mixed well, so that no two lines look the same.
                let dot =
                    ((line * 1_000_003) ^ (x / 3 * 7919)).wrapping_mul(0x9e37_79b9) >> 16 & 15;
                if dot < 4 {
                    *pixel = [200, dot as u8 * 50, 90, 255];
                }
            }
        }
        bytes
    }

    fn fill(bytes: &mut [u8], area: Rect, color: u8) {
        for y in area.y..area.y + area.height {
            let start = (y * WIDTH + area.x) * 4;
            bytes[start..start + area.width * 4].fill(color);
        }
    }

    struct Pair {
        sender: Sender,
        receiver: Receiver,
    }

    impl Pair {
        fn new() -> Self {
            Self {
                sender: Sender::new(size()).unwrap(),
                receiver: Receiver::new(size()).unwrap(),
            }
        }

        /// Sends a frame, checks that the viewer shows exactly that, and returns what was sent.
        #[track_caller]
        fn show(&mut self, bytes: &[u8]) -> Option<(Sent, Vec<Rect>)> {
            let frame = Frame::new(bytes, WIDTH * 4, WIDTH, HEIGHT).unwrap();
            let sent = self.sender.update(&frame, usize::MAX).unwrap()?;
            let areas = self.receiver.apply(&sent.body).unwrap();
            let shown = self.receiver.picture().frame();
            for y in 0..HEIGHT {
                assert!(shown.row(0, y, WIDTH) == frame.row(0, y, WIDTH), "row {y}");
            }
            Some((sent, areas))
        }
    }

    #[test]
    fn the_viewer_always_shows_the_exact_picture() {
        let mut pair = Pair::new();
        assert!(pair.show(&text(0)).is_some());
        assert!(pair.show(&text(0)).is_none());

        let mut typed = text(0);
        let letter = Rect {
            x: 100,
            y: 100,
            width: 9,
            height: 14,
        };
        fill(&mut typed, letter, 99);
        let (sent, areas) = pair.show(&typed).unwrap();
        assert_eq!((sent.moved, sent.replaced), (0, 1));
        assert_eq!(areas.len(), 1);
        assert!(sent.body.len() < 2000, "{} bytes", sent.body.len());
    }

    #[test]
    fn a_big_change_comes_in_pieces_that_add_up() {
        let piece = 40_000;
        let mut pair = Pair::new();
        let noise = |seed: u32| {
            let mut state = seed;
            let next = || {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            };
            std::iter::repeat_with(next)
                .take(WIDTH * HEIGHT * 4)
                .collect::<Vec<u8>>()
        };
        let mut bytes = noise(1);
        let mut changed_last = 0;
        for step in 1.. {
            // The top never stands still, and still the bottom arrives.
            if step < 30 {
                let top = WIDTH * 32 * 4;
                bytes[..top].copy_from_slice(&noise(step)[..top]);
            }
            let frame = Frame::new(&bytes, WIDTH * 4, WIDTH, HEIGHT).unwrap();
            let Some(sent) = pair.sender.update(&frame, piece).unwrap() else {
                break;
            };
            assert!(sent.replaced <= FEW, "{sent:?}");
            let areas = pair.receiver.apply(&sent.body).unwrap();
            assert!(!areas.is_empty());
            let bottom = pair.receiver.picture().frame().row(0, HEIGHT - 1, WIDTH);
            if changed_last == 0 && bottom == frame.row(0, HEIGHT - 1, WIDTH) {
                changed_last = step;
            }
        }
        // 22 x 16 tiles.
        assert!((1..=8).contains(&changed_last), "{changed_last}");
        assert!(pair.show(&bytes).is_none());
        assert_eq!(
            pair.sender.fingerprint(),
            pair.receiver.picture().fingerprint()
        );
    }

    #[test]
    fn scrolling_moves_pixels_in_both_directions() {
        let mut pair = Pair::new();
        pair.show(&text(200));
        for scrolled in [224, 201, 230, 130, 131, 160] {
            let mut frame = text(scrolled);
            // A toolbar stays where it is.
            let toolbar = Rect {
                x: 0,
                y: 0,
                width: WIDTH,
                height: 40,
            };
            fill(&mut frame, toolbar, 77);
            let (sent, _) = pair.show(&frame).unwrap();
            if scrolled != 224 {
                assert!(sent.moved > sent.replaced, "{scrolled}: {sent:?}");
            }
        }
    }

    /// As apps without support for HiDPI look on such a display: every row is there twice.
    #[test]
    fn scrolling_is_found_when_every_row_is_there_twice() {
        let doubled = |scrolled: usize| {
            let rows = text(scrolled);
            let rows = rows.chunks(WIDTH * 4);
            let twice = rows.flat_map(|row| [row, row]).take(HEIGHT);
            twice.collect::<Vec<_>>().concat()
        };
        let mut pair = Pair::new();
        pair.show(&doubled(100));
        for scrolled in [112, 101, 90] {
            let (sent, _) = pair.show(&doubled(scrolled)).unwrap();
            assert!(sent.moved > sent.replaced, "{scrolled}: {sent:?}");
        }
    }

    /// The viewer paints a video over its picture, which stays as it was.
    #[test]
    fn what_was_a_video_is_sent_again_exactly() {
        let mut pair = Pair::new();
        let mut now = text(0);
        pair.show(&now);
        let video = Rect {
            x: 64,
            y: 64,
            width: 256,
            height: 256,
        };
        pair.sender.cover(Some(&video));
        fill(&mut now, video, 7);
        let frame = Frame::new(&now, WIDTH * 4, WIDTH, HEIGHT).unwrap();
        assert!(pair.sender.update(&frame, usize::MAX).unwrap().is_none());
        // It ends with the same pixels as at its beginning in all but one tile.
        let mut now = text(0);
        fill(&mut now, Rect { width: 32, ..video }, 9);
        pair.sender.cover(None);
        let (sent, areas) = pair.show(&now).unwrap();
        assert_eq!(sent.replaced + sent.moved, 64);
        let painted: usize = areas.iter().map(|area| area.width * area.height).sum();
        assert_eq!(painted, 256 * 256);
        assert!(pair.show(&now).is_none());
    }

    /// Or the viewer would go back to an older picture until the larger video has begun.
    #[test]
    fn nothing_is_sent_of_a_video_that_grows() {
        let mut pair = Pair::new();
        let mut now = text(0);
        pair.show(&now);
        let video = Rect {
            x: 64,
            y: 64,
            width: 256,
            height: 256,
        };
        let grown = Rect {
            width: 320,
            ..video
        };
        pair.sender.cover(Some(&video));
        fill(&mut now, video, 7);
        pair.sender.cover(Some(&grown));
        fill(&mut now, grown, 8);
        assert!(pair.show(&now).is_none());
        // All of it is exact in the end.
        pair.sender.cover(None);
        let (_, areas) = pair.show(&now).unwrap();
        let painted: usize = areas.iter().map(|area| area.width * area.height).sum();
        assert_eq!(painted, 320 * 256);
    }

    #[test]
    fn damaged_changes_do_not_touch_the_picture() {
        let mut pair = Pair::new();
        pair.show(&text(0));
        let before = pair.receiver.picture().clone();
        let bits = size().width().div_ceil(32) * size().height().div_ceil(32) / 8;
        let change = |distance: i32, moved: u8, replaced: u8, pixels: usize| {
            let mut body = distance.to_le_bytes().to_vec();
            for first in [moved, replaced] {
                let at = body.len();
                body.resize(at + bits.max(1), 0);
                body[at] = first;
            }
            body.resize(body.len() + pixels, 0);
            zstd::bulk::compress(&body, LEVEL).unwrap()
        };
        let tiles = pair.receiver.grid.tiles();
        assert_eq!(tiles.div_ceil(8), bits, "the test builds the same layout");
        for body in [
            vec![],
            vec![1, 2, 3],
            change(0, 0, 1, 0),
            change(0, 0, 0, 1),
            change(-1, 1, 0, 0),
            change(i32::MAX, 1, 0, 0),
            change(i32::MIN, 1, 0, 0),
            change(0, 0, 0, WIDTH * HEIGHT * 8),
        ] {
            assert!(pair.receiver.apply(&body).is_err());
            assert_eq!(*pair.receiver.picture(), before);
        }
        assert!(pair.receiver.apply(&change(1, 1, 0, 0)).is_ok());
    }

    /// Text needs few bytes, and what replaces it may need a hundred times as many.
    #[test]
    fn a_piece_is_not_much_too_large_after_an_easy_picture() {
        let piece = 200_000;
        let mut pair = Pair::new();
        // Some gray lines.
        let easy = |shade: u8| {
            let rows = (0..HEIGHT).map(|y| vec![shade + (y % 3) as u8; WIDTH * 4]);
            rows.collect::<Vec<_>>().concat()
        };
        pair.show(&easy(10));
        pair.show(&easy(20));
        let mut state = 1_u32;
        let noise = std::iter::repeat_with(|| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        });
        let noise: Vec<u8> = noise.take(WIDTH * HEIGHT * 4).collect();
        let frame = Frame::new(&noise, WIDTH * 4, WIDTH, HEIGHT).unwrap();
        let mut pieces = 0;
        while let Some(sent) = pair.sender.update(&frame, piece).unwrap() {
            // Not less than 64 tiles.
            let most = 2 * piece.max(FEW * 4096);
            assert!(sent.body.len() < most, "{} bytes", sent.body.len());
            pair.receiver.apply(&sent.body).unwrap();
            pieces += 1;
        }
        assert!((4..12).contains(&pieces), "{pieces} pieces");
        assert!(
            pair.receiver.picture().from(&Rect {
                x: 0,
                y: 0,
                width: WIDTH,
                height: HEIGHT
            }) == noise
        );
    }

    /// Each core makes a part of its own, one after the other in the change. The viewer needs to know nothing about it.
    #[test]
    fn a_large_change_is_compressed_in_parts() {
        let parts = |mut body: &[u8]| {
            let mut count = 0;
            while !body.is_empty() {
                let part = zstd::zstd_safe::find_frame_compressed_size(body).unwrap();
                body = &body[part..];
                count += 1;
            }
            count
        };
        let size = Size::new(1280, 800).unwrap();
        let (mut sender, mut receiver) = (Sender::new(size).unwrap(), Receiver::new(size).unwrap());
        let mut pixels: Vec<u8> = (0..1280 * 800 * 4_u32).map(|it| (it / 7) as u8).collect();
        let mut show = |pixels: &[u8]| {
            let frame = Frame::new(pixels, 1280 * 4, 1280, 800).unwrap();
            let body = sender.update(&frame, usize::MAX).unwrap().unwrap().body;
            receiver.apply(&body).unwrap();
            assert_eq!(receiver.picture().fingerprint(), sender.fingerprint());
            parts(&body)
        };
        assert_eq!(show(&pixels), 3);
        pixels[0] ^= 1;
        assert_eq!(show(&pixels), 1);
    }

    #[test]
    fn a_frame_of_another_size_is_refused() {
        let bytes = vec![0; 640 * 400 * 4];
        let frame = Frame::new(&bytes, 640 * 4, 640, 400).unwrap();
        let result = Sender::new(size()).unwrap().update(&frame, usize::MAX);
        assert!(matches!(result, Err(Error::WrongSize)));
    }
}
