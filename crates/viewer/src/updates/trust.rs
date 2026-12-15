//! Whether a disk image and the app in it are what the release workflow made: signed with the Developer ID of Porthole's
//! team and notarized by Apple. Uses macOS's own tools, which are what macOS itself trusts.

use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use tokio::process::Command;

use super::{Config, Version};
use crate::admin::{output, quoted};

/// Code signed with a Developer ID Application certificate, which only Apple hands out.
const DEVELOPER_ID: &str = "anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
                            and certificate leaf[field.1.2.840.113635.100.6.1.13] exists";
/// What `spctl` says of something that Apple has notarized.
const NOTARIZED: &str = "source=Notarized Developer ID";

/// What has to be true of a disk image and of the app in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trust {
    /// Code requirements, as `codesign` reads them.
    image: String,
    app: String,
    /// Whether Gatekeeper has to accept them as notarized. Only tests leave this out.
    notarized: bool,
    /// What the app is called in the disk image.
    name: String,
}

impl Trust {
    /// What a release must be.
    pub fn release(config: &Config) -> Self {
        let image = format!(
            "{DEVELOPER_ID} and certificate leaf[subject.OU] = \"{}\"",
            config.team
        );
        Self {
            app: format!("identifier \"{}\" and {image}", config.identifier),
            image,
            notarized: true,
            name: config.app(),
        }
    }

    /// Checks the disk image itself.
    pub async fn check_image(&self, image: &Path) -> Result<()> {
        let path = text(image)?;
        let requirement = format!("={}", self.image);
        output(
            "/usr/bin/codesign",
            &["--verify", "--strict", "-R", &requirement, path],
        )
        .await
        .context("the disk image is not signed by Porthole’s developer")?;
        if self.notarized {
            let arguments = [
                "--assess",
                "--type",
                "open",
                "--context",
                "context:primary-signature",
                "-vv",
                path,
            ];
            gatekeeper(&arguments).await.context("the disk image")?;
        }
        Ok(())
    }

    /// Checks an app and everything in it, and that it has `version`.
    pub async fn check_app(&self, app: &Path, version: Version) -> Result<()> {
        let path = text(app)?;
        let requirement = format!("={}", self.app);
        output(
            "/usr/bin/codesign",
            &["--verify", "--strict", "--deep", "-R", &requirement, path],
        )
        .await
        .context("the app is not signed by Porthole’s developer")?;
        if self.notarized {
            gatekeeper(&["--assess", "--type", "execute", "-vv", path])
                .await
                .context("the app")?;
        }
        let info = app.join("Contents/Info.plist");
        let found = output(
            "/usr/bin/plutil",
            &[
                "-extract",
                "CFBundleShortVersionString",
                "raw",
                "-o",
                "-",
                text(&info)?,
            ],
        )
        .await?;
        ensure!(
            found.trim() == version.to_string(),
            "the app is version {}, not {version}",
            found.trim()
        );
        Ok(())
    }

    /// Whether the running app is a release. Only a release updates itself.
    pub async fn is_release(&self, app: &Path) -> bool {
        let requirement = format!("={}", self.app);
        let path = app.to_string_lossy();
        let checked = output(
            "/usr/bin/codesign",
            &["--verify", "--strict", "-R", &requirement, &path],
        )
        .await;
        checked
            .inspect_err(|e| tracing::info!("not a release: {e:#}"))
            .is_ok()
    }

    /// Checks a disk image, then copies the app out of it into `folder` and checks the copy. Returns the copy.
    pub async fn unpack(&self, image: &Path, folder: &Path, version: Version) -> Result<PathBuf> {
        self.check_image(image).await?;
        let mount = folder.join("mount");
        fs::DirBuilder::new().mode(0o700).create(&mount)?;
        let mount_text = text(&mount)?;
        let attach = [
            "attach",
            "-quiet",
            "-readonly",
            "-nobrowse",
            "-noautoopen",
            "-mountpoint",
            mount_text,
            text(image)?,
        ];
        output("/usr/bin/hdiutil", &attach).await?;
        let app = folder.join(&self.name);
        let copied = output(
            "/usr/bin/ditto",
            &["--noqtn", text(&mount.join(&self.name))?, text(&app)?],
        )
        .await;
        let detached = detach(&mount).await;
        copied?;
        detached?;
        fs::remove_dir(&mount)?;
        self.check_app(&app, version).await?;
        Ok(app)
    }

    /// The same as `check_app`, as commands for the shell, which end it if something is wrong.
    pub fn shell_check(&self, app: &str, version: Version) -> String {
        let requirement = quoted(&format!("={}", self.app));
        let mut lines = vec![format!(
            "codesign --verify --strict --deep -R {requirement} {app}"
        )];
        if self.notarized {
            lines.push(format!(
                "out=$(spctl --assess --type execute -vv {app} 2>&1)\n\
                 case $out in *override=*) exit 1 ;; esac\n\
                 printf '%s\\n' \"$out\" | grep -qx {}",
                quoted(NOTARIZED)
            ));
        }
        lines.push(format!(
            "test \"$(plutil -extract CFBundleShortVersionString raw -o - {app}/Contents/Info.plist)\" = {}",
            quoted(&version.to_string())
        ));
        lines.join("\n")
    }
}

async fn detach(mount: &Path) -> Result<()> {
    let path = text(mount)?;
    if output("/usr/bin/hdiutil", &["detach", "-quiet", path])
        .await
        .is_err()
    {
        output("/usr/bin/hdiutil", &["detach", "-quiet", "-force", path]).await?;
    }
    Ok(())
}

/// Asks Gatekeeper, which also knows whether Apple has notarized it.
async fn gatekeeper(arguments: &[&str]) -> Result<()> {
    let answer = Command::new("/usr/sbin/spctl")
        .args(arguments)
        .output()
        .await?;
    let text = String::from_utf8_lossy(&answer.stderr);
    ensure!(
        answer.status.success() && is_notarized(&text),
        "Gatekeeper does not accept it as notarized: {}",
        text.trim()
    );
    Ok(())
}

/// Whether `spctl` has said that Apple has notarized it. With Gatekeeper turned off, it accepts everything and says so.
pub fn is_notarized(answer: &str) -> bool {
    let mut lines = answer.lines().map(str::trim);
    !answer.contains("override=") && lines.any(|line| line == NOTARIZED)
}

fn text(path: &Path) -> Result<&str> {
    path.to_str().context("a strange folder name")
}

#[cfg(test)]
pub(super) mod tests {
    use std::{env, process};

    use super::*;
    use crate::updates::tests::config;

    /// An app, signed on the spot with this identifier and version, in a new folder.
    pub async fn app(folder: &Path, identifier: &str, version: &str) -> PathBuf {
        let app = folder.join("Porthole.app");
        fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        fs::copy("/usr/bin/true", app.join("Contents/MacOS/rd-viewer")).unwrap();
        let info = format!(
            "<plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>rd-viewer</string>\
             <key>CFBundleIdentifier</key><string>{identifier}</string>\
             <key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>"
        );
        fs::write(app.join("Contents/Info.plist"), info).unwrap();
        output(
            "/usr/bin/codesign",
            &["--force", "--sign", "-", text(&app).unwrap()],
        )
        .await
        .unwrap();
        app
    }

    /// Checks only the signature that the tests make.
    pub fn test_trust() -> Trust {
        Trust {
            image: "identifier \"Porthole-9.9.9\"".into(),
            app: "identifier \"test.porthole\"".into(),
            notarized: false,
            name: "Porthole.app".into(),
        }
    }

    pub fn folder(name: &str) -> PathBuf {
        let folder = env::temp_dir().join(format!("viewer-{}-{name}", process::id()));
        if folder.exists() {
            fs::remove_dir_all(&folder).unwrap();
        }
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// A disk image with `app` in it, signed on the spot.
    async fn image(app: &Path, file: &Path) {
        output(
            "/usr/bin/hdiutil",
            &[
                "create",
                "-quiet",
                "-volname",
                "Porthole",
                "-srcfolder",
                text(app.parent().unwrap()).unwrap(),
                "-format",
                "UDZO",
                text(file).unwrap(),
            ],
        )
        .await
        .unwrap();
        output(
            "/usr/bin/codesign",
            &[
                "--force",
                "--sign",
                "-",
                "--identifier",
                "Porthole-9.9.9",
                text(file).unwrap(),
            ],
        )
        .await
        .unwrap();
    }

    #[test]
    fn only_notarized_is_notarized() {
        let ok = "/Applications/X.app: accepted\nsource=Notarized Developer ID\norigin=Developer ID Application: X (A)\n";
        assert!(is_notarized(ok));
        assert!(!is_notarized(
            "/Applications/X.app: accepted\nsource=Developer ID\n"
        ));
        assert!(!is_notarized(
            "/Applications/X.app: rejected\nsource=Unnotarized Developer ID\n"
        ));
        // Gatekeeper is turned off.
        assert!(!is_notarized(
            "/Applications/X.app: accepted\noverride=security disabled\nsource=Notarized Developer ID\n"
        ));
    }

    #[tokio::test]
    async fn what_is_signed_on_the_spot_is_no_release() {
        let folder = folder("trust-release");
        let version = "9.9.9".parse().unwrap();
        let app = app(&folder.join("app"), "io.github.brianmacy.porthole", "9.9.9").await;
        let trust = Trust::release(&config());
        assert!(trust.check_app(&app, version).await.is_err());
        assert!(!trust.is_release(&app).await);
        let file = folder.join("Porthole-9.9.9.dmg");
        image(&app, &file).await;
        assert!(trust.check_image(&file).await.is_err());
        // Gatekeeper alone refuses it too.
        let gatekeeper_only = Trust {
            notarized: true,
            ..test_trust()
        };
        let app = super::tests::app(&folder.join("other"), "test.porthole", "9.9.9").await;
        test_trust().check_app(&app, version).await.unwrap();
        assert!(gatekeeper_only.check_app(&app, version).await.is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[tokio::test]
    async fn the_app_comes_out_of_the_image_checked() {
        let folder = folder("trust-unpack");
        let version = "9.9.9".parse().unwrap();
        let app = app(&folder.join("app"), "test.porthole", "9.9.9").await;
        let file = folder.join("Porthole-9.9.9.dmg");
        image(&app, &file).await;
        let trust = test_trust();
        let stage = folder.join("stage");
        fs::create_dir(&stage).unwrap();
        let copy = trust.unpack(&file, &stage, version).await.unwrap();
        trust.check_app(&copy, version).await.unwrap();
        assert!(!stage.join("mount").exists());
        assert!(
            trust
                .check_app(&copy, "9.9.10".parse().unwrap())
                .await
                .is_err()
        );
        // Changed after it was signed.
        fs::write(copy.join("Contents/MacOS/rd-viewer"), b"#!/bin/sh\n").unwrap();
        assert!(trust.check_app(&copy, version).await.is_err());
        // Another identifier.
        let other = super::tests::app(&folder.join("other"), "test.other", "9.9.9").await;
        assert!(trust.check_app(&other, version).await.is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    /// The real release. Download it first, and pass its path: `PORTHOLE_DMG=… cargo test -- --ignored a_real_release`.
    #[tokio::test]
    #[ignore = "needs a published disk image of Porthole"]
    async fn a_real_release_passes() {
        let file =
            PathBuf::from(env::var("PORTHOLE_DMG").expect("PORTHOLE_DMG names the disk image"));
        let name = file.file_stem().unwrap().to_str().unwrap();
        let version = name.strip_prefix("Porthole-").unwrap().parse().unwrap();
        let folder = folder("trust-real");
        Trust::release(&config())
            .unpack(&file, &folder, version)
            .await
            .unwrap();
        fs::remove_dir_all(folder).unwrap();
    }
}
