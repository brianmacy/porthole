//! Putting a checked app in the place of the running one, and starting it.

use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{self, Stdio},
};

use anyhow::{Context, Result};
use rustix::fs::{Access, CWD, RenameFlags, StatVfsMountFlags, access, renameat_with, statvfs};

use super::{Trust, Version};
use crate::admin::{output, quoted};

/// How the app can be replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// The user may write there.
    Swap,
    /// Needs an administrator's password.
    AsRoot,
}

/// How the app at `app` can be replaced, or why it can't, in words for the user.
pub fn way(app: &Path) -> Result<Way, String> {
    const MOVE: &str = "Move Porthole to the Applications folder, and open it from there.";
    if app
        .components()
        .any(|part| part.as_os_str() == "AppTranslocation")
    {
        return Err(MOVE.to_owned());
    }
    let folder = app.parent().ok_or_else(|| MOVE.to_owned())?;
    let read_only = statvfs(folder).map(|it| it.f_flag.contains(StatVfsMountFlags::RDONLY));
    if read_only.unwrap_or(true) {
        return Err(MOVE.to_owned());
    }
    let may_write = |path| access(path, Access::WRITE_OK).is_ok();
    Ok(if may_write(folder) && may_write(app) {
        Way::Swap
    } else {
        Way::AsRoot
    })
}

/// A folder next to `app` that only this user can open.
fn beside(app: &Path) -> Result<PathBuf> {
    let folder = app.parent().context("the app has no folder")?;
    let name = format!(".porthole-update-{}", process::id());
    let beside = folder.join(name);
    if beside.exists() {
        fs::remove_dir_all(&beside)?;
    }
    fs::DirBuilder::new().mode(0o700).create(&beside)?;
    Ok(beside)
}

/// Copies `staged` next to `app`, checks the copy, and swaps the two in one step. The old app is removed.
pub async fn swap(trust: &Trust, staged: &Path, app: &Path, version: Version) -> Result<()> {
    let beside = beside(app)?;
    let result = async {
        let new = beside.join("new.app");
        let text = |path: &Path| {
            path.to_str()
                .context("a strange folder name")
                .map(str::to_owned)
        };
        output("/usr/bin/ditto", &["--noqtn", &text(staged)?, &text(&new)?]).await?;
        trust.check_app(&new, version).await?;
        renameat_with(CWD, &new, CWD, app, RenameFlags::EXCHANGE).context("swapping the apps")?;
        Ok(())
    }
    .await;
    // Holds the old app now, or the new one if something went wrong.
    fs::remove_dir_all(&beside)?;
    result
}

/// What replaces `app` as root. It works with a copy that nobody but root can change after the check.
pub fn root_command(trust: &Trust, staged: &Path, app: &Path, version: Version) -> Result<String> {
    let text = |path: &Path| path.to_str().map(quoted).context("a strange folder name");
    let folder = text(
        &app.parent()
            .context("the app has no folder")?
            .join(".porthole-update.XXXXXX"),
    )?;
    let check = trust.shell_check("\"$dir/new.app\"", version);
    Ok(format!(
        "set -eu\n\
         umask 022\n\
         app={app}\n\
         dir=$(mktemp -d {folder})\n\
         trap 'rm -rf \"$dir\"' EXIT\n\
         ditto --noqtn {staged} \"$dir/new.app\"\n\
         chown -R root:wheel \"$dir/new.app\" 2>/dev/null || [ \"$(id -u)\" != 0 ]\n\
         {check}\n\
         mv \"$app\" \"$dir/old.app\"\n\
         mv \"$dir/new.app\" \"$app\"",
        app = text(app)?,
        staged = text(staged)?,
    ))
}

/// Runs both commands as one, the second only if the first succeeds.
pub fn one_after_the_other(first: &str, second: &str) -> String {
    format!("set -e\n(\n{first}\n)\n(\n{second}\n)")
}

/// Starts `app` once this program has ended.
pub fn relaunch(app: &Path) -> Result<()> {
    std::process::Command::new("/bin/sh")
        .args([
            "-c",
            "while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; exec /usr/bin/open \"$2\"",
            "sh",
        ])
        .arg(process::id().to_string())
        .arg(app)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updates::trust::tests::{app, folder, test_trust};

    fn version(app: &Path) -> String {
        let plist = fs::read_to_string(app.join("Contents/Info.plist")).unwrap();
        plist
            .split("<string>")
            .last()
            .unwrap()
            .split('<')
            .next()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn a_moved_or_read_only_app_is_not_replaced() {
        let translocated = Path::new("/private/var/folders/x/AppTranslocation/ABC/d/Porthole.app");
        assert!(way(translocated).is_err());
        // Nobody may write to the system's volume.
        assert!(way(Path::new("/System/Applications/Calculator.app")).is_err());
        let folder = folder("install-way");
        let app = folder.join("Porthole.app");
        fs::create_dir(&app).unwrap();
        assert_eq!(way(&app), Ok(Way::Swap));
        fs::remove_dir_all(folder).unwrap();
    }

    #[tokio::test]
    async fn the_new_app_takes_the_place_of_the_old_one() {
        let folder = folder("install-swap");
        let installed = app(&folder.join("Applications"), "test.porthole", "1.0.0").await;
        let staged = app(&folder.join("stage"), "test.porthole", "9.9.9").await;
        let trust = test_trust();
        swap(&trust, &staged, &installed, "9.9.9".parse().unwrap())
            .await
            .unwrap();
        assert_eq!(version(&installed), "9.9.9");
        assert_eq!(
            fs::read_dir(folder.join("Applications")).unwrap().count(),
            1
        );

        // Changed after the check.
        let staged = app(&folder.join("stage2"), "test.porthole", "9.9.10").await;
        fs::write(staged.join("Contents/MacOS/rd-viewer"), b"#!/bin/sh\n").unwrap();
        assert!(
            swap(&trust, &staged, &installed, "9.9.10".parse().unwrap())
                .await
                .is_err()
        );
        assert_eq!(version(&installed), "9.9.9");
        assert_eq!(
            fs::read_dir(folder.join("Applications")).unwrap().count(),
            1
        );
        fs::remove_dir_all(folder).unwrap();
    }

    #[tokio::test]
    async fn the_second_command_runs_only_after_the_first() {
        let run = async |first, second| {
            output("/bin/sh", &["-c", &one_after_the_other(first, second)]).await
        };
        let clean_up = "set -eu\ntrap 'echo cleaned' EXIT\necho \"it's\"";
        assert_eq!(
            run(clean_up, "echo second").await.unwrap(),
            "it's\ncleaned\nsecond\n"
        );
        let folder = folder("install-both");
        let mark = folder.join("mark");
        let touch = format!("touch {}", quoted(mark.to_str().unwrap()));
        assert!(run("set -eu\nfalse\ntrue", &touch).await.is_err());
        assert!(!mark.exists());
        assert!(run(&touch, "set -eu\nfalse\ntrue").await.is_err());
        assert!(mark.exists());
        fs::remove_dir_all(folder).unwrap();
    }

    /// What will run as root, but as this user.
    #[tokio::test]
    async fn the_command_as_root_installs_only_what_was_checked() {
        let folder = folder("install-root \"it's\" $(x)");
        let applications = folder.join("Applications");
        let installed = app(&applications, "test.porthole", "1.0.0").await;
        let staged = app(&folder.join("stage"), "test.porthole", "9.9.9").await;
        let trust = test_trust();
        let run = async |staged: &Path, version: &str| {
            let command =
                root_command(&trust, staged, &installed, version.parse().unwrap()).unwrap();
            output("/bin/sh", &["-c", &command]).await
        };
        assert!(run(&staged, "9.9.8").await.is_err());
        assert_eq!(version(&installed), "1.0.0");
        run(&staged, "9.9.9").await.unwrap();
        assert_eq!(version(&installed), "9.9.9");
        fs::write(staged.join("Contents/MacOS/rd-viewer"), b"#!/bin/sh\n").unwrap();
        assert!(run(&staged, "9.9.9").await.is_err());
        // Nothing stays behind.
        assert_eq!(fs::read_dir(&applications).unwrap().count(), 1);
        fs::remove_dir_all(folder).unwrap();
    }
}
