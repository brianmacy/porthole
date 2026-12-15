//! What GitHub says about the latest release, and getting its disk image.

use std::{fmt, path::Path, str::FromStr};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use super::Config;
use crate::admin::output;

/// A version like 1.2.3. Nothing else is a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(u64, u64, u64);

impl FromStr for Version {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let mut parts = text.split('.').map(|part| {
            // Neither "+1" nor "01".
            let is_number = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            ensure!(
                is_number && (part == "0" || !part.starts_with('0')),
                "not a version: {text}"
            );
            Ok(part.parse::<u64>()?)
        });
        let mut next = || parts.next().context("not a version")?;
        let version = Self(next()?, next()?, next()?);
        ensure!(parts.next().is_none(), "not a version: {text}");
        Ok(version)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// The running app's.
pub fn running() -> Version {
    env!("CARGO_PKG_VERSION")
        .parse()
        .expect("the workspace's version is like 1.2.3")
}

/// The latest release, as far as it matters here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// Where its disk image is.
    pub image: String,
    /// In bytes.
    pub size: u64,
    /// The image's SHA-256 as GitHub has computed it, in lowercase hex.
    pub sha256: String,
}

#[derive(Deserialize)]
struct Answer {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    state: String,
    size: u64,
    digest: Option<String>,
    browser_download_url: String,
}

impl Release {
    /// Reads GitHub's answer about a release. Refuses anything that is not exactly what the release workflow makes.
    pub fn parse(json: &[u8], config: &Config) -> Result<Self> {
        let answer: Answer = serde_json::from_slice(json).context("GitHub's answer")?;
        ensure!(
            !answer.draft && !answer.prerelease,
            "not a published release"
        );
        let version = answer
            .tag_name
            .strip_prefix('v')
            .with_context(|| format!("the tag {} is not a version", answer.tag_name))?;
        let version: Version = version.parse()?;
        let name = config.image(version);
        let asset = answer
            .assets
            .iter()
            .find(|asset| asset.name == name)
            .with_context(|| format!("the release has no {name}"))?;
        ensure!(
            asset.state == "uploaded",
            "{name} is not uploaded completely"
        );
        let address = format!("{}v{version}/{name}", config.downloads);
        ensure!(
            asset.browser_download_url == address,
            "{name} is somewhere else: {}",
            asset.browser_download_url
        );
        let sha256 = asset
            .digest
            .as_deref()
            .and_then(|digest| digest.strip_prefix("sha256:"))
            .filter(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .with_context(|| format!("GitHub gives no SHA-256 for {name}"))?;
        ensure!(
            asset.size <= config.max_bytes(),
            "{name} is larger than {} MB",
            config.max_megabytes
        );
        Ok(Self {
            version,
            image: address,
            size: asset.size,
            sha256: sha256.to_lowercase(),
        })
    }
}

/// HTTPS only, also after a redirect, and not forever. A file on this Mac too, which only a `viewer.yaml` for testing names:
/// it is the way to try the whole update without a server, since nothing may listen on this Mac.
fn curl(config: &Config) -> Vec<String> {
    let agent = format!("User-Agent: {}/{}", config.name, running());
    [
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https,file",
        "--proto-redir",
        "=https",
        "--max-time",
        "300",
        "--header",
        &agent,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// The latest release. `None` if GitHub shows none, which it also says of a private repository.
pub async fn latest(config: &Config) -> Result<Option<Release>> {
    let mut arguments = curl(config);
    arguments.extend(
        [
            "--header",
            "Accept: application/vnd.github+json",
            "--write-out",
            "\n%{http_code}",
            &config.latest,
        ]
        .map(str::to_owned),
    );
    let arguments = arguments.iter().map(String::as_str).collect::<Vec<_>>();
    let text = output("/usr/bin/curl", &arguments).await?;
    let (body, code) = text.rsplit_once('\n').context("curl wrote no status")?;
    match code {
        "200" => Release::parse(body.as_bytes(), config).map(Some),
        // A file has no status.
        "000" if config.latest.starts_with("file://") => {
            Release::parse(body.as_bytes(), config).map(Some)
        }
        "404" => Ok(None),
        _ => bail!("GitHub answered {code}"),
    }
}

/// Downloads the release's disk image to `file`, and checks its size and SHA-256.
pub async fn download(config: &Config, release: &Release, file: &Path) -> Result<()> {
    let mut arguments = curl(config);
    let max = config.max_bytes().to_string();
    let file_name = file.to_str().context("a strange folder name")?;
    arguments.extend(
        [
            "--fail",
            "--max-filesize",
            &max,
            "--output",
            file_name,
            &release.image,
        ]
        .map(str::to_owned),
    );
    let arguments = arguments.iter().map(String::as_str).collect::<Vec<_>>();
    output("/usr/bin/curl", &arguments).await?;
    check_download(release, file)
}

/// Only catches a broken download: whoever could change the image could change GitHub's answer too.
pub fn check_download(release: &Release, file: &Path) -> Result<()> {
    let bytes = std::fs::read(file)?;
    ensure!(
        bytes.len() as u64 == release.size,
        "the download is incomplete"
    );
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &bytes);
    let hex = digest
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    ensure!(hex == release.sha256, "the download is damaged");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER: &[u8] = include_bytes!("testdata.json");

    fn config() -> Config {
        super::super::tests::config()
    }

    fn changed(change: impl FnOnce(&mut serde_json::Value)) -> Vec<u8> {
        let mut json: serde_json::Value = serde_json::from_slice(ANSWER).unwrap();
        change(&mut json);
        serde_json::to_vec(&json).unwrap()
    }

    #[test]
    fn versions_are_numbers() {
        assert!("0.1.10".parse::<Version>().unwrap() > "0.1.9".parse().unwrap());
        assert_eq!("1.2.3".parse::<Version>().unwrap().to_string(), "1.2.3");
        for wrong in [
            "1.2",
            "1.2.3.4",
            "1.2.3-rc1",
            "01.2.3",
            "1..3",
            "+1.2.3",
            " 1.2.3",
            "",
        ] {
            assert!(wrong.parse::<Version>().is_err(), "{wrong}");
        }
        assert_eq!(running().to_string(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn a_release_is_read_from_githubs_answer() {
        let release = Release::parse(ANSWER, &config()).unwrap();
        assert_eq!(
            release,
            Release {
                version: "0.1.1".parse().unwrap(),
                image: "https://github.com/brianmacy/porthole/releases/download/v0.1.1/Porthole-0.1.1.dmg".into(),
                size: 17171429,
                sha256: "9183894e82c768647986dd47242f4eceb6e0acf453df862d10ddb5a661e47825".into(),
            }
        );
    }

    #[test]
    fn anything_else_is_refused() {
        let refused = |change: fn(&mut serde_json::Value)| {
            Release::parse(&changed(change), &config()).is_err()
        };
        assert!(refused(|json| json["tag_name"] = "v0.1.1-rc1".into()));
        assert!(refused(|json| json["tag_name"] = "0.1.1".into()));
        assert!(refused(|json| json["prerelease"] = true.into()));
        assert!(refused(|json| json["draft"] = true.into()));
        // The tag names another version than the files.
        assert!(refused(|json| json["tag_name"] = "v0.1.2".into()));
        assert!(refused(|json| json["assets"][0]["browser_download_url"] =
            "https://example.com/v0.1.1/Porthole-0.1.1.dmg".into()));
        assert!(refused(
            |json| json["assets"][0]["digest"] = serde_json::Value::Null
        ));
        assert!(refused(
            |json| json["assets"][0]["digest"] = "sha1:0123".into()
        ));
        assert!(refused(|json| json["assets"][0]["state"] = "starter".into()));
        assert!(refused(
            |json| json["assets"][0]["size"] = (300u64 << 20).into()
        ));
        assert!(refused(|json| {
            json["assets"].as_array_mut().unwrap().remove(0);
        }));
    }

    #[test]
    fn a_broken_download_is_refused() {
        let folder = std::env::temp_dir().join(format!("viewer-{}-download", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("image.dmg");
        std::fs::write(&file, b"hello\n").unwrap();
        let mut release = Release::parse(ANSWER, &config()).unwrap();
        release.size = 6;
        release.sha256 = "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03".into();
        check_download(&release, &file).unwrap();
        release.size = 7;
        assert!(check_download(&release, &file).is_err());
        release.size = 6;
        release.sha256 = release.sha256.replace('5', "6");
        assert!(check_download(&release, &file).is_err());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
