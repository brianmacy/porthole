//! What the user has chosen in the app.

use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Contents {
    /// Whether macOS's own shortcuts go to the hosts. `None` until the user has been asked.
    shortcuts: Option<bool>,
}

pub struct Settings {
    file: PathBuf,
    contents: Contents,
}

impl Settings {
    pub fn load(file: PathBuf) -> Result<Self> {
        let contents = if file.try_exists()? {
            mux::load(&file)?
        } else {
            Contents::default()
        };
        Ok(Self { file, contents })
    }

    pub fn shortcuts(&self) -> Option<bool> {
        self.contents.shortcuts
    }

    pub fn set_shortcuts(&mut self, on: bool) -> Result<()> {
        let contents = Contents {
            shortcuts: Some(on),
        };
        mux::save(&self.file, &contents)?;
        self.contents = contents;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn asks_once_and_remembers_the_answer() {
        let file =
            std::env::temp_dir().join(format!("viewer-{}-settings.yaml", std::process::id()));
        let load = || Settings::load(file.clone()).unwrap();
        assert_eq!(load().shortcuts(), None);
        for on in [false, true] {
            load().set_shortcuts(on).unwrap();
            assert_eq!(load().shortcuts(), Some(on));
        }
        fs::remove_file(file).unwrap();
    }
}
