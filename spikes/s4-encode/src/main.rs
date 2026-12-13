//! S4 spike (throwaway): how fast and how small can the Mac encode what a developer sees?
//!
//! Usage: `s4-encode <config.yaml>`. Draws its own pictures, so it needs no screen or login.

mod codec;
mod config;
mod image;
mod scene;
mod text;

use std::{
    collections::{HashMap, hash_map::Entry},
    env,
    error::Error,
    fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use codec::{Decoder, Encoder, Request};
use config::{Case, Config, Scene};
use image::Image;
use scene::Screen;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Screens = HashMap<(usize, usize), Screen>;

/// Level 1 is the fastest of zstd's normal levels.
const ZSTD_LEVEL: i32 = 1;

fn main() -> Result<()> {
    let path = env::args().nth(1).ok_or("usage: s4-encode <config.yaml>")?;
    let path = Path::new(&path);
    let config: Config = serde_saphyr::from_str(&fs::read_to_string(path)?)?;
    let folder = path.parent().ok_or("the configuration has no folder")?;
    let text = fs::read_to_string(folder.join(&config.text))?;

    let video: Vec<Case> = config
        .video
        .iter()
        .flat_map(config::Matrix::cases)
        .collect();
    let recovery = config.recovery.cases();
    let sizes = video.iter().chain(&recovery).map(|c| c.size);
    let mut screens = Screens::new();
    for size in sizes.chain(config.lossless.sizes.iter().copied()) {
        if let Entry::Vacant(missing) = screens.entry(size) {
            missing.insert(Screen::draw(size, &text)?);
        }
    }

    println!("== video");
    for case in &video {
        if let Err(e) = measure_video(case, config.seconds, &screens[&case.size]) {
            println!("{}: failed: {e}", describe(case));
        }
    }
    println!("== changed area only, without loss");
    for size in &config.lossless.sizes {
        for &scene in &config.lossless.scenes {
            measure_lossless(*size, scene, &screens[size])?;
        }
    }
    println!("== recovery after lost frames");
    for case in &recovery {
        if let Err(e) = measure_recovery(case, &screens[&case.size]) {
            println!("{}: failed: {e}", describe(case));
        }
    }
    Ok(())
}

fn describe(case: &Case) -> String {
    let (width, height) = case.size;
    let s = &case.settings;
    let mode = if s.low_latency { "low-latency" } else { "fast" };
    let scene = case.scene;
    format!(
        "{width}x{height}@{} {:?} {mode} {} Mbit/s {scene:?}",
        s.fps, s.codec, s.mbit
    )
}

/// Nearest-rank percentiles: 50, 95 and 100.
fn percentiles(values: &[f64]) -> [f64; 3] {
    let mut sorted = values.to_vec();
    sorted.sort_unstable_by(f64::total_cmp);
    [50, 95, 100].map(|percent| {
        let rank = (sorted.len() * percent).div_ceil(100);
        sorted
            .get(rank.saturating_sub(1))
            .copied()
            .unwrap_or(f64::NAN)
    })
}

/// `p50/p95/worst`, after multiplying by `scale`.
fn summary(values: impl Iterator<Item = f64>, scale: f64) -> String {
    let values: Vec<f64> = values.map(|v| v * scale).collect();
    let [p50, p95, max] = percentiles(&values);
    format!("{p50:.1}/{p95:.1}/{max:.1}")
}

fn measure_video(case: &Case, seconds: f64, screen: &Screen) -> Result<()> {
    let encoder = Encoder::new(case.size, &case.settings, false)?;
    let per_second = case.scene.changes_per_second(case.settings.fps);
    let interval = 1.0 / f64::from(per_second);
    let steps = (seconds * f64::from(per_second)) as usize;
    let mut frame = Image::new(case.size.0, case.size.1);

    let mut frames = Vec::new();
    let mut late = 0;
    let start = Instant::now();
    for step in 0..=steps {
        screen.compose(case.scene, step, &mut frame);
        let picture = encoder.picture(&frame)?;
        let at = step as f64 * interval;
        match Duration::from_secs_f64(at).checked_sub(start.elapsed()) {
            Some(early) => thread::sleep(early),
            None => late += 1,
        }
        frames.push(encoder.encode(&picture, at, &Request::default())?);
    }

    // The encoder is done, so this cannot slow it down.
    let first = frames[0].as_ref().ok_or("the first frame was dropped")?;
    let decoder = Decoder::new(first, case.size)?;
    let mut before = frame.clone();
    let (mut quality, mut decoding) = (Vec::new(), Vec::new());
    for (step, encoded) in frames.iter().enumerate() {
        screen.compose(case.scene, step, &mut frame);
        if let Some(encoded) = encoded {
            let (shown, seconds) = decoder.decode(encoded)?;
            if step > 0 {
                decoding.push(seconds);
                quality.push(-frame.quality(&shown, &frame.changed_tiles(&before)));
            }
        }
        std::mem::swap(&mut before, &mut frame);
    }

    let later: Vec<_> = frames[1..].iter().flatten().collect();
    let budget = case.settings.budget();
    let over = later.iter().filter(|f| f.bytes as f64 > 2.0 * budget);
    println!(
        "{}: encode {} ms, decode {} ms, first frame {:.1} ms {:.0} KB, then {} KB, {} of {} over twice the {:.1} KB \
         share, {} more complete, quality {} dB (worst last), {} dropped, {late} late{}",
        describe(case),
        summary(later.iter().map(|f| f.seconds), 1e3),
        summary(decoding.into_iter(), 1e3),
        first.seconds * 1e3,
        first.bytes as f64 / 1e3,
        summary(later.iter().map(|f| f.bytes as f64), 1e-3),
        over.count(),
        later.len(),
        budget / 1e3,
        later.iter().filter(|f| f.complete).count(),
        // Sorted from best to worst.
        summary(quality.into_iter(), -1.0),
        frames.len() - 1 - later.len(),
        refused(&encoder),
    );
    Ok(())
}

fn refused(encoder: &Encoder) -> String {
    if encoder.refused.is_empty() {
        String::new()
    } else {
        format!(", not supported: {}", encoder.refused.join(" "))
    }
}

fn measure_lossless(size: (usize, usize), scene: Scene, screen: &Screen) -> Result<()> {
    const STEPS: usize = 100;
    let mut before = Image::new(size.0, size.1);
    let mut now = before.clone();
    screen.compose(scene, 0, &mut before);
    let mut compressor = zstd::bulk::Compressor::new(ZSTD_LEVEL)?;
    let mut rows = Vec::new();
    for step in 1..=STEPS {
        screen.compose(scene, step, &mut now);
        let start = Instant::now();
        let tiles = now.changed_tiles(&before);
        let compared = start.elapsed();
        let start = Instant::now();
        let distance = now.scrolled(&before, &tiles);
        let new: Vec<_> = tiles
            .iter()
            .copied()
            .filter(|t| !distance.is_some_and(|d| now.moved(&before, t, d)))
            .collect();
        let new = compressor.compress(&now.pack(&new))?;
        let scroll_time = start.elapsed();
        let packed = now.pack(&tiles);
        let start = Instant::now();
        let lz4 = lz4_flex::block::compress(&packed);
        let lz4_time = start.elapsed();
        let start = Instant::now();
        let zstd = compressor.compress(&packed)?;
        let zstd_time = start.elapsed();
        rows.push([
            compared.as_secs_f64() * 1e3,
            packed.len() as f64 / 1e3,
            lz4_time.as_secs_f64() * 1e3,
            lz4.len() as f64 / 1e3,
            zstd_time.as_secs_f64() * 1e3,
            zstd.len() as f64 / 1e3,
            scroll_time.as_secs_f64() * 1e3,
            new.len() as f64 / 1e3,
        ]);
        std::mem::swap(&mut before, &mut now);
    }
    let [
        compared,
        raw,
        lz4_time,
        lz4,
        zstd_time,
        zstd,
        scroll_time,
        new,
    ] = std::array::from_fn(|i| summary(rows.iter().map(|r| r[i]), 1.0));
    println!(
        "{}x{} {scene:?}: compare {compared} ms, raw {raw} KB, lz4 {lz4_time} ms {lz4} KB, zstd {zstd_time} ms {zstd} KB, \
         scrolling found and the rest with zstd {scroll_time} ms {new} KB",
        size.0, size.1
    );
    Ok(())
}

/// Loses some frames and checks that the picture recovers without a complete new frame.
fn measure_recovery(case: &Case, screen: &Screen) -> Result<()> {
    const CONFIRMED_UNTIL: usize = 30;
    const RECOVER_AT: usize = 45;
    const COMPLETE_AT: usize = 60;
    const STEPS: usize = 75;
    let encoder = Encoder::new(case.size, &case.settings, true)?;
    let interval = 1.0 / f64::from(case.settings.fps);
    let mut image = Image::new(case.size.0, case.size.1);
    let mut decoder = None;
    let mut waiting: Vec<i64> = Vec::new();
    let mut tokens = 0;
    let mut report = Vec::new();
    for step in 0..STEPS {
        screen.compose(case.scene, step, &mut image);
        let request = Request {
            confirmed: &waiting,
            recover: step == RECOVER_AT,
            complete: step == COMPLETE_AT,
        };
        let picture = encoder.picture(&image)?;
        let frame = encoder.encode(&picture, step as f64 * interval, &request)?;
        waiting.clear();
        let Some(frame) = frame else {
            report.push(format!("frame {step} dropped by the encoder"));
            continue;
        };
        // From here until the recovery, nothing reaches the viewer.
        if (CONFIRMED_UNTIL..RECOVER_AT).contains(&step) {
            continue;
        }
        tokens += usize::from(frame.token.is_some());
        waiting.extend(frame.token);
        if decoder.is_none() {
            decoder = Some(Decoder::new(&frame, case.size)?);
        }
        let shown = match &decoder {
            Some(decoder) => decoder.decode(&frame),
            None => continue,
        };
        let interesting = [CONFIRMED_UNTIL - 1, RECOVER_AT, RECOVER_AT + 1, COMPLETE_AT];
        if interesting.contains(&step) {
            let quality = match shown {
                Ok((shown, _)) => {
                    let all = image.changed_tiles(&Image::new(image.width, image.height));
                    format!("{:.1} dB", image.quality(&shown, &all))
                }
                Err(e) => e,
            };
            let kind = if frame.complete {
                "complete"
            } else {
                "partial"
            };
            let kilobytes = frame.bytes as f64 / 1e3;
            report.push(format!("frame {step} {kind} {kilobytes:.1} KB {quality}"));
        }
    }
    println!(
        "{}: {tokens} frames to confirm; lost {CONFIRMED_UNTIL} to {}; {}{}",
        describe(case),
        RECOVER_AT - 1,
        report.join(", "),
        refused(&encoder),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_use_the_nearest_rank() {
        let values: Vec<f64> = (1..=20).rev().map(f64::from).collect();
        assert_eq!(percentiles(&values), [10.0, 19.0, 20.0]);
        assert!(percentiles(&[])[0].is_nan());
    }
}
