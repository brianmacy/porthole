//! Finds where the screen keeps changing faster than the viewer gets to see it exactly, and says what should be a video. See ADR 0006.
//! These rules know only times and areas, so they need no encoder.

use std::{collections::VecDeque, mem};

use proto::Size;

use crate::picture::{Dirty, Grid, Rect, TILE};

/// What has changed within so many seconds counts.
const MEMORY: f64 = 0.3;
/// So many changes within that time make a tile busy: 15 a second.
const OFTEN: usize = 5;
/// Nobody needs to see more changes than this within that time: 60 a second.
const ENOUGH: usize = 18;
/// Exact pixels fall behind when the viewer shows less than the first share of the changes, and keep up again only from the second one on.
const SHARES: (f64, f64) = (0.75, 0.9);
/// How long they have to be behind before video begins, in seconds.
const BEHIND: f64 = 0.15;
/// What making and showing a picture may take besides the way there and back, in seconds. Later ones count as not shown.
const WORK: f64 = 0.05;
/// A longer way than this counts as this, in seconds.
const FARTHEST: f64 = 0.5;
/// A video ends when nothing large in it has moved for so many seconds.
const REST: f64 = 0.25;
/// It gets smaller when for so many seconds less than a quarter of it was needed.
const SETTLE: f64 = 1.0;
const NEEDED: usize = 4;
/// The smallest video in tiles, in each direction.
const SMALLEST: usize = 8;

/// What should become a video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wanted {
    /// Its edges are those of tiles.
    pub area: Rect,
    /// Otherwise it can only be prepared.
    pub certain: bool,
}

/// Remembers which tiles changed in the last pictures, and how many of these the viewer has shown.
pub struct Motion {
    grid: Grid,
    /// When, and which tiles.
    pictures: VecDeque<(f64, Vec<bool>)>,
    /// When the complete exact pictures came that the viewer has shown.
    shown: VecDeque<f64>,
    /// When, and what was the largest area that kept changing.
    busy: VecDeque<(f64, Rect)>,
    /// Since when exact pixels have been behind there.
    behind: Option<f64>,
    /// How often each tile changed. Kept, as each picture needs it.
    counts: Vec<usize>,
}

impl Motion {
    /// Nothing has moved yet.
    pub fn new(size: Size) -> Self {
        Self {
            grid: Grid::new(size.width(), size.height()),
            pictures: VecDeque::new(),
            shown: VecDeque::new(),
            busy: VecDeque::new(),
            behind: None,
            counts: Vec::new(),
        }
    }

    /// All of it.
    pub fn screen(&self) -> Rect {
        self.grid.all()
    }

    /// A new picture differs from the one before where it is `dirty`. The `way` to the viewer and back takes so many seconds.
    pub fn changed(&mut self, dirty: &Dirty, way: f64, now: f64) {
        let old = |at: f64| now - at > FARTHEST + WORK + MEMORY;
        let mut spare = None;
        while let Some((_, tiles)) = self.pictures.pop_front_if(|(at, _)| old(*at)) {
            spare = Some(tiles);
        }
        while self.shown.pop_front_if(|at| old(*at)).is_some() {}
        while self
            .busy
            .pop_front_if(|(at, _)| now - *at > SETTLE)
            .is_some()
        {}
        // Otherwise nobody knows.
        if let Dirty::In(areas) = dirty {
            let mut tiles = spare.unwrap_or_default();
            tiles.clear();
            tiles.resize(self.grid.tiles(), false);
            for area in areas {
                self.grid.mark(area, &mut tiles);
            }
            self.pictures.push_back((now, tiles));
        }
        let busiest = self.busiest(now);
        self.behind = busiest
            .filter(|area| self.is_behind(area, way, now))
            .map(|_| self.behind.unwrap_or(now));
        self.busy.extend(busiest.map(|area| (now, area)));
    }

    /// The viewer shows a complete exact picture, not only a part of one. `at` is the time that [`Motion::changed`] got for it.
    pub fn shown(&mut self, at: f64) {
        if self.shown.back() != Some(&at) {
            self.shown.push_back(at);
        }
    }

    /// Whether the viewer has shown too few of the changes in `area`, not counting those that it cannot have shown yet.
    fn is_behind(&self, area: &Rect, way: f64, now: f64) -> bool {
        let now = now - way.min(FARTHEST) - WORK;
        let changes = self.changes(area, MEMORY, now);
        if changes < OFTEN {
            return false;
        }
        // The same pictures, or it would seem to be behind whenever fewer come than before.
        let shown = self.shown.iter().filter(|at| recently(**at, now, MEMORY));
        let (less, enough) = SHARES;
        let share = if self.behind.is_some() { enough } else { less };
        (shown.count() as f64) < changes.min(ENOUGH) as f64 * share
    }

    /// What should be a video while there is none. `again` says that there was one a moment ago, so that this is certain at once.
    pub fn starts(&self, again: bool, now: f64) -> Option<Wanted> {
        let since = self.behind?;
        let (_, last) = self.busy.back()?;
        let moved = self.moved(REST, now, |_| true)?;
        Some(Wanted {
            // The same if it stays in its place.
            area: self.grown(last, &moved),
            certain: again || now - since >= BEHIND,
        })
    }

    /// Whether this `video` is over. How well exact pixels would do now does not matter, or it would come and go.
    pub fn ends(&self, video: &Rect, now: f64) -> bool {
        self.changes(video, REST, now) == 0 || self.moved_in(video, REST, now).is_none()
    }

    /// The area that a `video` should have instead, if it began `since` then: a larger one as soon as something moves out of it, with all
    /// that it had, or a much smaller one after a while.
    ///
    /// On a `slow` connection it takes the whole screen as soon as it has to grow. What moves on through that does not make it smaller, or it
    /// would grow again and again.
    pub fn elsewhere(&self, video: &Rect, since: f64, slow: bool, now: f64) -> Option<Rect> {
        let moved = self.moved_in(video, REST, now)?;
        if !video.contains(&moved) {
            return Some(if slow {
                self.screen()
            } else {
                self.grown(video, &moved)
            });
        }
        let needed = self.moved_in(video, SETTLE, now)?;
        let small = needed.width * needed.height * NEEDED < video.width * video.height;
        let stays = self.busy.back().is_some_and(|(_, last)| *last == needed);
        (small && (stays || !slow) && now - since >= SETTLE).then_some(needed)
    }

    /// The area around everything large that moved within so many `seconds`, if some of it was in `video`.
    fn moved_in(&self, video: &Rect, seconds: f64, now: f64) -> Option<Rect> {
        self.moved(seconds, now, |area| area.is_near(video, 0))
    }

    fn moved(&self, seconds: f64, now: f64, counts: impl Fn(&Rect) -> bool) -> Option<Rect> {
        let busy = self.busy.iter().filter(|(at, _)| now - *at <= seconds);
        let areas = busy.map(|(_, area)| *area).filter(counts);
        areas.reduce(|all, area| all.around(&area))
    }

    /// The area around both, with room for more where `new` reaches out of `old`: a quarter of its length, as far as the screen goes.
    fn grown(&self, old: &Rect, new: &Rect) -> Rect {
        let screen = self.grid.all();
        let both = old.around(new);
        let grow = |old: (usize, usize), both: (usize, usize), screen: usize| {
            let (mut start, mut end) = (both.0, both.0 + both.1);
            let more = (both.1 / 4).next_multiple_of(TILE);
            if start < old.0 {
                start = start.saturating_sub(more);
            }
            if end > old.0 + old.1 {
                end = (end + more).min(screen);
            }
            (start, end - start)
        };
        let (x, width) = grow((old.x, old.width), (both.x, both.width), screen.width);
        let (y, height) = grow((old.y, old.height), (both.y, both.height), screen.height);
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    /// The largest area that keeps changing. Its edges are those of tiles.
    fn busiest(&mut self, now: f64) -> Option<Rect> {
        let mut counts = mem::take(&mut self.counts);
        counts.clear();
        counts.resize(self.grid.tiles(), 0);
        for (_, tiles) in self.recent(now, MEMORY) {
            for (count, changed) in counts.iter_mut().zip(tiles) {
                *count += usize::from(*changed);
            }
        }
        let is_busy = |count: &usize| *count >= OFTEN;
        // Mostly nothing is.
        let busy = counts
            .iter()
            .any(is_busy)
            .then(|| counts.iter().map(is_busy).collect());
        self.counts = counts;
        let (tiles, area) = self.grid.largest(busy?)?;
        let least = SMALLEST * TILE;
        // Mostly filled, or it is something else that surrounds the rest.
        let filled = tiles * TILE * TILE * 2 >= area.width * area.height;
        let fits = area.width >= least && area.height >= least;
        (filled && fits).then_some(area)
    }

    /// How many pictures of the last so many `seconds` changed something in `area`.
    fn changes(&self, area: &Rect, seconds: f64, now: f64) -> usize {
        let mut wanted = vec![false; self.grid.tiles()];
        self.grid.mark(area, &mut wanted);
        let touches = |tiles: &Vec<bool>| tiles.iter().zip(&wanted).any(|(a, b)| *a && *b);
        let recent = self.recent(now, seconds);
        recent.filter(|(_, tiles)| touches(tiles)).count()
    }

    fn recent(&self, now: f64, seconds: f64) -> impl Iterator<Item = &(f64, Vec<bool>)> {
        let pictures = self.pictures.iter();
        pictures.filter(move |(at, _)| recently(*at, now, seconds))
    }
}

fn recently(at: f64, now: f64, seconds: f64) -> bool {
    at <= now && now - at <= seconds
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Rect = Rect {
        x: 320,
        y: 64,
        width: 640,
        height: 384,
    };
    const SPINNER: Rect = Rect {
        x: 400,
        y: 128,
        width: 40,
        height: 40,
    };

    /// A screen, and a viewer that shows some of its pictures.
    struct Scene {
        motion: Motion,
        now: f64,
        /// What the way there and back takes, and what a picture takes besides, in seconds.
        way: f64,
        work: f64,
        slow: bool,
        /// When which pictures will be shown, and when they came.
        shown: VecDeque<(f64, f64)>,
        /// The video by the rules, and since when.
        video: Option<(Rect, f64)>,
        /// Whether one was at least prepared.
        prepared: bool,
        /// How often it has begun, become another area, and ended.
        count: [usize; 3],
    }

    impl Scene {
        fn new(way: f64) -> Self {
            Self {
                motion: Motion::new(Size::new(2560, 1600).unwrap()),
                now: 0.0,
                way,
                work: 0.02,
                slow: false,
                shown: VecDeque::new(),
                video: None,
                prepared: false,
                count: [0; 3],
            }
        }

        /// So many `seconds` at so many pictures a second. The screen changes `at` this area, and the viewer shows this `share` of it.
        fn play(&mut self, seconds: f64, rate: f64, share: f64, at: impl Fn(f64) -> Rect) {
            let start = self.now;
            let mut due = 0.0;
            for number in 0..(seconds * rate).round() as usize {
                self.now = start + number as f64 / rate;
                while let Some((_, at)) = self.shown.pop_front_if(|(at, _)| *at <= self.now) {
                    self.motion.shown(at);
                }
                let area = at(self.now - start);
                self.motion
                    .changed(&Dirty::In(vec![area]), self.way, self.now);
                due += share;
                if due >= 1.0 {
                    due -= 1.0;
                    self.shown
                        .push_back((self.now + self.way + self.work, self.now));
                }
                self.follow();
            }
            self.now = start + seconds;
        }

        /// As the agent does, with an encoder that is there at once.
        fn follow(&mut self) {
            let [begun, changed, ended] = &mut self.count;
            if let Some((area, since)) = self.video {
                if self.motion.ends(&area, self.now) {
                    self.video = None;
                    *ended += 1;
                } else if let Some(other) = self.motion.elsewhere(&area, since, self.slow, self.now)
                {
                    self.video = Some((other, self.now));
                    *changed += 1;
                }
            } else if let Some(wanted) = self.motion.starts(false, self.now) {
                self.prepared = true;
                if wanted.certain {
                    self.video = Some((wanted.area, self.now));
                    *begun += 1;
                }
            }
        }
    }

    /// A window that is dragged to the right and back.
    fn dragged(time: f64) -> Rect {
        let way = (time * 0.5).fract();
        let x = 1600.0 * (1.0 - (way * 2.0 - 1.0).abs());
        Rect {
            x: x as usize,
            ..WINDOW
        }
    }

    /// One that is dragged in circles.
    fn around(time: f64) -> Rect {
        Rect {
            x: (900.0 + 850.0 * (time * 2.0).cos()) as usize,
            y: (600.0 + 550.0 * (time * 2.0).sin()) as usize,
            ..WINDOW
        }
    }

    #[test]
    fn a_video_begins_when_the_viewer_shows_too_few_pictures() {
        for rate in [30.0, 60.0, 120.0] {
            let mut scene = Scene::new(0.02);
            scene.play(1.0, rate, 0.4, |_| WINDOW);
            assert_eq!(scene.video.unwrap().0, WINDOW, "at {rate}");
            assert_eq!(scene.count, [1, 0, 0]);
        }
    }

    #[test]
    fn it_begins_soon() {
        let mut scene = Scene::new(0.02);
        scene.play(0.45, 60.0, 0.4, |_| WINDOW);
        assert!(scene.video.is_some());
    }

    /// However far away the viewer is, and although nobody sees more than 60 a second.
    #[test]
    fn exact_pictures_that_keep_up_stay() {
        for way in [0.0, 0.02, 0.1, 0.3] {
            let mut scene = Scene::new(way);
            scene.play(3.0, 60.0, 1.0, |_| WINDOW);
            scene.play(3.0, 120.0, 0.5, dragged);
            assert_eq!(scene.count, [0; 3], "{way} s away");
        }
    }

    /// Everything was shown, only less has happened lately. An encoder takes as much memory as a whole picture.
    #[test]
    fn nothing_is_prepared_when_changes_come_slower() {
        for way in [0.0, 0.02, 0.1, 0.3] {
            for rate in [5.0, 13.0, 25.0] {
                let mut scene = Scene::new(way);
                scene.play(1.0, 60.0, 1.0, |_| WINDOW);
                scene.play(1.0, rate, 1.0, |_| WINDOW);
                assert!(!scene.prepared, "{way} s away, then {rate} a second");
            }
        }
    }

    #[test]
    fn it_can_be_prepared() {
        let mut scene = Scene::new(0.0);
        let mut prepared = None;
        while scene.video.is_none() {
            scene.play(1.0 / 60.0, 60.0, 0.0, |_| WINDOW);
            assert!(scene.now < 1.0, "no video");
            if let Some(wanted) = scene.motion.starts(false, scene.now) {
                assert_eq!(wanted.area, WINDOW);
                prepared.get_or_insert(scene.now);
                // It was one a moment ago.
                assert!(scene.motion.starts(true, scene.now).unwrap().certain);
            }
        }
        assert!(scene.now - prepared.unwrap() > 0.1);
    }

    /// Whatever share of the pictures exact pixels would manage, also right at the limit.
    #[test]
    fn it_lasts_as_long_as_the_drag() {
        let paths: [fn(f64) -> Rect; 2] = [dragged, around];
        for (path, share) in paths
            .iter()
            .flat_map(|path| [0.0, 0.75, 1.0].map(|it| (path, it)))
        {
            let mut scene = Scene::new(0.02);
            scene.play(1.0, 60.0, 0.4, path);
            assert!(scene.video.is_some());
            scene.play(4.0, 60.0, share, path);
            let grown = scene.video;
            scene.play(10.0, 60.0, share, path);
            // By then it has room for all of it.
            assert_eq!(scene.video, grown);
            let [begun, _, ended] = scene.count;
            assert_eq!([begun, ended], [1, 0], "a share of {share}");
        }
    }

    /// Around the limit it begins once or never, but does not come and go.
    #[test]
    fn it_does_not_flap() {
        for percent in (50..100).step_by(2) {
            let mut scene = Scene::new(0.02);
            scene.play(10.0, 60.0, f64::from(percent) / 100.0, |_| WINDOW);
            assert!(scene.count[0] <= 1, "{percent}%");
            assert!(percent > 65 || scene.count[0] == 1, "{percent}%");
            assert_eq!(scene.count[2], 0, "{percent}%");
        }
    }

    /// Text has to be sharp at once, also if something small goes on blinking or turning there.
    #[test]
    fn everything_is_exact_once_the_window_rests() {
        let mut scene = Scene::new(0.02);
        scene.play(1.0, 60.0, 0.4, dragged);
        let (area, _) = scene.video.unwrap();
        assert!(!scene.motion.ends(&area, scene.now + 0.2));
        assert!(scene.motion.ends(&area, scene.now + 0.26));

        scene.play(0.6, 60.0, 0.4, |_| SPINNER);
        assert_eq!(scene.video, None);
        scene.play(3.0, 60.0, 0.4, |_| SPINNER);
        assert_eq!(scene.count[0], 1);
    }

    #[test]
    fn it_grows_with_the_window_and_never_loses_what_it_had() {
        let mut scene = Scene::new(0.02);
        scene.play(0.5, 60.0, 0.4, |_| WINDOW);
        let mut last = scene.video.unwrap().0;
        let mut areas = 1;
        for step in 1..=60 {
            // As fast as a hand does it: 1200 pixels a second.
            let x = WINDOW.x + step * 20;
            scene.play(1.0 / 60.0, 60.0, 0.4, |_| Rect { x, ..WINDOW });
            let (area, _) = scene.video.unwrap();
            if area != last {
                assert!(area.contains(&last), "{area:?} after {last:?}");
                assert!(area.x + area.width <= 2560 && area.y + area.height <= 1600);
                (last, areas) = (area, areas + 1);
            }
        }
        assert!((2..=5).contains(&areas), "{areas} areas");
    }

    /// Each new area costs a slow connection the exact pixels around the old one, until an encoder is ready.
    #[test]
    fn on_a_slow_connection_it_grows_once() {
        let right = |time: f64| Rect {
            x: (time * 200.0) as usize,
            ..WINDOW
        };
        let paths: [fn(f64) -> Rect; 3] = [dragged, around, right];
        for path in paths {
            let mut scene = Scene::new(0.02);
            scene.slow = true;
            scene.play(9.0, 60.0, 0.4, path);
            assert_eq!(scene.video.unwrap().0, scene.motion.screen());
            assert_eq!(scene.count, [1, 1, 0]);
        }
    }

    /// The rest of the screen becomes exact, although something goes on moving.
    #[test]
    fn it_shrinks_to_what_still_moves() {
        let small = Rect {
            width: 256,
            height: 256,
            ..WINDOW
        };
        for slow in [false, true] {
            let mut scene = Scene::new(0.02);
            scene.slow = slow;
            scene.play(3.0, 60.0, 0.4, dragged);
            scene.play(1.5, 60.0, 0.4, |_| small);
            assert_eq!(scene.video.unwrap().0, small);
            assert_eq!(scene.count[2], 0);
        }
    }

    #[test]
    fn it_ends_when_only_something_elsewhere_moves() {
        let mut scene = Scene::new(0.02);
        scene.play(1.0, 60.0, 0.4, |_| WINDOW);
        assert!(scene.video.is_some());
        let other = Rect {
            x: 1600,
            y: 1024,
            ..WINDOW
        };
        scene.play(1.0, 60.0, 1.0, |_| other);
        assert_eq!(scene.video, None);
    }

    #[test]
    fn a_few_big_changes_are_no_video() {
        let mut scene = Scene::new(0.02);
        let all = Rect {
            x: 0,
            y: 0,
            width: 2560,
            height: 1600,
        };
        // Switching windows and typing.
        scene.play(3.0, 4.0, 0.2, |_| all);
        scene.play(3.0, 60.0, 0.2, |_| SPINNER);
        assert_eq!(scene.count, [0; 3]);
    }
}
