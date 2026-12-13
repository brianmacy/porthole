//! Pure calculations on frames and times.

/// A changed area in pixels, as ScreenCaptureKit reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub left: usize,
    pub top: usize,
    pub right: usize,
    pub bottom: usize,
}

impl Area {
    fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }
}

/// Compares what really changed between two frames with the areas that were reported.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    pub changed: u64,
    /// Changed pixels outside every reported area. Any would leave stale pixels at the viewer.
    pub missed: u64,
    /// Pixels inside the reported areas.
    pub reported: u64,
    /// The smallest area that holds every missed pixel.
    pub missed_in: Option<Area>,
}

/// Compares one row of pixels and adds it to `change`. `before` is updated to `now`.
pub fn compare_row(y: usize, before: &mut [u8], now: &[u8], areas: &[Area], change: &mut Change) {
    let mut spans: Vec<(usize, usize)> = areas
        .iter()
        .filter(|a| (a.top..a.bottom).contains(&y))
        .map(|a| (a.left, a.right.min(now.len() / 4)))
        .collect();
    spans.sort_unstable();
    let mut end = 0;
    for (left, right) in &spans {
        change.reported += right.saturating_sub(*left.max(&end)) as u64;
        end = end.max(*right);
    }
    if before == now {
        return;
    }
    let pixels = now.as_chunks::<4>().0.iter();
    for (x, (a, b)) in before.as_chunks::<4>().0.iter().zip(pixels).enumerate() {
        if a != b {
            change.changed += 1;
            if !spans
                .iter()
                .any(|(left, right)| (*left..*right).contains(&x))
            {
                change.missed += 1;
                let pixel = Area {
                    left: x,
                    top: y,
                    right: x + 1,
                    bottom: y + 1,
                };
                change.missed_in = Some(change.missed_in.map_or(pixel, |area| area.union(pixel)));
            }
        }
    }
    before.copy_from_slice(now);
}

/// Nearest-rank percentile. NaN without values.
pub fn percentile(values: &mut [f64], percent: usize) -> f64 {
    values.sort_unstable_by(f64::total_cmp);
    let rank = (values.len() * percent).div_ceil(100);
    values
        .get(rank.saturating_sub(1))
        .copied()
        .unwrap_or(f64::NAN)
}

/// `p50/p95/max` in milliseconds.
pub fn summary(seconds: impl Iterator<Item = f64>) -> String {
    let mut millis: Vec<f64> = seconds.map(|s| s * 1000.0).collect();
    let [p50, p95, max] = [50, 95, 100].map(|p| percentile(&mut millis, p));
    format!("p50={p50:.1} p95={p95:.1} max={max:.1} ms")
}

/// How long after each change a frame first showed it. Changes alternate between light and dark.
pub fn delays(changes: &[(f64, bool)], seen: &[(f64, bool)]) -> Vec<f64> {
    changes
        .iter()
        .enumerate()
        .filter_map(|(i, (at, light))| {
            let next = changes.get(i + 1).map_or(f64::INFINITY, |c| c.0);
            let (time, _) = seen
                .iter()
                .find(|(time, shown)| time > at && time < &next && shown == light)?;
            Some(time - at)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Area = Area {
        left: 1,
        top: 0,
        right: 3,
        bottom: 1,
    };

    fn compare(y: usize, changed: &[usize], areas: &[Area]) -> Change {
        let mut before = vec![0; 5 * 4];
        let mut now = before.clone();
        for x in changed {
            now[x * 4 + 1] = 1;
        }
        let mut change = Change::default();
        compare_row(y, &mut before, &now, areas, &mut change);
        assert_eq!(before, now);
        change
    }

    #[test]
    fn finds_changes_outside_the_reported_areas() {
        let change = |changed, missed, reported, missed_in| Change {
            changed,
            missed,
            reported,
            missed_in,
        };
        let at = |left, right, top| {
            Some(Area {
                left,
                top,
                right,
                bottom: top + 1,
            })
        };
        assert_eq!(compare(0, &[], &[AREA]), change(0, 0, 2, None));
        assert_eq!(compare(0, &[1, 2], &[AREA]), change(2, 0, 2, None));
        assert_eq!(
            compare(0, &[0, 2, 3], &[AREA]),
            change(3, 2, 2, at(0, 4, 0))
        );
        assert_eq!(compare(1, &[1], &[AREA]), change(1, 1, 0, at(1, 2, 1)));
    }

    #[test]
    fn overlapping_and_oversized_areas_count_once() {
        let wide = Area {
            left: 2,
            right: 99,
            ..AREA
        };
        assert_eq!(compare(0, &[], &[wide, AREA]).reported, 4);
    }

    #[test]
    fn percentiles_use_the_nearest_rank() {
        let mut values: Vec<f64> = (1..=20).rev().map(f64::from).collect();
        assert_eq!(percentile(&mut values, 50), 10.0);
        assert_eq!(percentile(&mut values, 95), 19.0);
        assert_eq!(percentile(&mut values, 100), 20.0);
        assert!(percentile(&mut [], 50).is_nan());
    }

    #[test]
    fn delays_pair_each_change_with_the_first_matching_frame() {
        let changes = [(1.0, true), (2.0, false), (3.0, true)];
        // The second change was never seen before the third.
        let seen = [
            (0.5, true),
            (1.25, true),
            (1.5, true),
            (2.5, true),
            (3.5, true),
        ];
        assert_eq!(delays(&changes, &seen), [0.25, 0.5]);
    }
}
