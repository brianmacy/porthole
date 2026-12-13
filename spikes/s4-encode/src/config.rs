use std::path::PathBuf;

use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Relative to the configuration file.
    pub text: PathBuf,
    pub seconds: f64,
    pub video: Vec<Matrix>,
    pub lossless: Lossless,
    pub recovery: Matrix,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lossless {
    pub sizes: Vec<(usize, usize)>,
    pub scenes: Vec<Scene>,
}

/// Every combination of these is measured.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Matrix {
    sizes: Vec<(usize, usize)>,
    fps: Vec<u32>,
    codecs: Vec<Codec>,
    low_latency: Vec<bool>,
    mbits: Vec<f64>,
    scenes: Vec<Scene>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Case {
    pub size: (usize, usize),
    pub settings: Settings,
    pub scene: Scene,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    pub fps: u32,
    pub codec: Codec,
    pub low_latency: bool,
    pub mbit: f64,
}

impl Settings {
    /// Bytes per frame if every frame got the same share.
    pub fn budget(&self) -> f64 {
        self.mbit * 1e6 / 8.0 / f64::from(self.fps)
    }
}

impl Matrix {
    pub fn cases(&self) -> Vec<Case> {
        let mut cases = Vec::new();
        for &size in &self.sizes {
            for &fps in &self.fps {
                for &codec in &self.codecs {
                    for &low_latency in &self.low_latency {
                        for &mbit in &self.mbits {
                            let settings = Settings {
                                fps,
                                codec,
                                low_latency,
                                mbit,
                            };
                            cases.extend(self.scenes.iter().map(|&scene| Case {
                                size,
                                settings,
                                scene,
                            }));
                        }
                    }
                }
            }
        }
        cases
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    Hevc,
    H264,
}

/// What changes on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scene {
    /// One more character in the editor.
    Typing,
    /// The text cursor blinks.
    Cursor,
    /// A menu opens or closes.
    Menu,
    /// The whole screen shows other text, like switching windows.
    Switch,
    /// The editor scrolls on every frame.
    Scroll,
    /// A window moves over the editor on every frame.
    Drag,
}

impl Scene {
    pub fn changes_per_second(self, fps: u32) -> u32 {
        match self {
            Self::Typing => 10,
            Self::Cursor | Self::Menu | Self::Switch => 2,
            Self::Scroll | Self::Drag => fps,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_settings_are_valid() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/config/s4.yaml");
        let text = std::fs::read_to_string(path).unwrap();
        let config: Config = serde_saphyr::from_str(&text).unwrap();
        assert_eq!(config.video[0].cases().len(), 12);
        assert_eq!(config.video[2].cases().len(), 36);
    }

    #[test]
    fn budget_is_one_frames_share() {
        let settings = Settings {
            fps: 50,
            codec: Codec::Hevc,
            low_latency: true,
            mbit: 20.0,
        };
        assert_eq!(settings.budget(), 50_000.0);
    }
}
