//! YAML config and the key codes the probe can type.

use std::{
    error::Error,
    fs::{self, File},
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
};

use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Where the log and snapshots go.
    pub output_dir: PathBuf,
    /// Stop after this long; 0 runs until launchd stops the agent.
    pub run_seconds: u64,
    pub fps: i32,
    /// Captured width in pixels; height follows the display's shape.
    pub capture_width: usize,
    pub stats_every_seconds: u64,
    /// Wait after each step before comparing frames.
    pub settle_ms: u64,
    /// If set, run login page steps only once this file exists.
    pub login_after_file: Option<PathBuf>,
    /// If set, run login page steps only while this file does not exist, then create it.
    pub login_once_file: Option<PathBuf>,
    /// Run once each time the login page appears.
    pub on_login_page: Vec<Step>,
    /// Run once each time the lock screen appears.
    pub on_lock_screen: Vec<Step>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    /// Save the current frame under this name.
    Snapshot(String),
    /// Move the pointer; coordinates are fractions of the screen.
    Move(Spot),
    Click(Spot),
    /// Type lower-case letters, digits and spaces.
    Keys(String),
    Press(Key),
    /// Type the first line of a file, for a throwaway test account. Never logged.
    TypeFile(PathBuf),
    WaitMs(u64),
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spot {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Key {
    Return,
    Tab,
    Delete,
    Escape,
}

impl Key {
    pub fn code(self) -> u16 {
        match self {
            Key::Return => 36,
            Key::Tab => 48,
            Key::Delete => 51,
            Key::Escape => 53,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, Box<dyn Error>> {
        Ok(serde_saphyr::from_str(&fs::read_to_string(path)?)?)
    }
}

/// The first line of a file, for a throwaway password.
pub fn first_line(path: &Path) -> io::Result<String> {
    let mut line = String::new();
    BufReader::new(File::open(path)?).read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

/// Creates `path`; false if it already exists. Lets a step run once across restarts.
pub fn claim(path: &Path) -> io::Result<bool> {
    match File::create_new(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// Virtual key codes on a US (ANSI) keyboard, in the order of `TYPEABLE`.
const TYPEABLE: &str = "abcdefghijklmnopqrstuvwxyz0123456789 ";
const CODES: [u16; 37] = [
    0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16, 6,
    29, 18, 19, 20, 21, 23, 22, 26, 28, 25, 49,
];

/// Key codes for `text`. The error names only the position, because `text` may be a password.
pub fn key_codes(text: &str) -> Result<Vec<u16>, String> {
    text.chars()
        .enumerate()
        .map(|(position, c)| {
            TYPEABLE
                .find(c)
                .map(|i| CODES[i])
                .ok_or_else(|| format!("character {position} is not a-z, 0-9 or space"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_letters_digits_and_space() {
        assert_eq!(key_codes("s7 a").unwrap(), [1, 26, 49, 0]);
        let mut all = key_codes(TYPEABLE).unwrap();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), TYPEABLE.len());
    }

    #[test]
    fn untypeable_text_is_refused_without_echoing_it() {
        let error = key_codes("ab$cret").unwrap_err();
        assert!(error.contains('2') && !error.contains('$'));
    }

    #[test]
    fn shipped_config_parses() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/s7.yaml");
        let config = Config::load(&path).unwrap();
        // The shipped steps type a password, so they must wait for the lock test and run only once.
        assert!(!config.on_login_page.is_empty());
        assert!(config.login_after_file.is_some() && config.login_once_file.is_some());
    }
}
