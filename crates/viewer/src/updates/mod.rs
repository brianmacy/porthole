//! Finding, checking and installing new releases of the app. See ADR 0016.

mod install;
mod release;
mod trust;

use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result};
pub use install::{Way, one_after_the_other, relaunch, root_command, swap, way};
use mac_sys::{
    dates,
    settings::{Button, Control, Group, Id, Mark, Row},
};
pub use release::{Version, running};
use serde::{Deserialize, Serialize};
pub use trust::Trust;

pub const CHECK_NOW: Id = 30;
pub const INSTALL: Id = 31;
pub const AUTO_CHECK: Id = 32;
pub const AUTO_INSTALL: Id = 33;

/// The keys that management software can force, in the domain of the app's identifier.
pub const MANAGED_CHECK: &str = "SUEnableAutomaticChecks";
pub const MANAGED_INSTALL: &str = "SUAutomaticallyUpdate";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// GitHub's address of the latest release.
    latest: String,
    /// Where the release's files are. They have to be there.
    downloads: String,
    /// The Developer ID's team, which signs releases.
    #[serde(deserialize_with = "crate::plain")]
    team: String,
    /// The app's bundle identifier.
    #[serde(deserialize_with = "crate::plain")]
    pub identifier: String,
    /// The app's name, as in `NAME.app` and `NAME-1.2.3.dmg`.
    name: String,
    pub check_hours: u64,
    max_megabytes: u64,
    /// In the home folder. Holds downloads until they are installed.
    folder: PathBuf,
}

impl Config {
    fn image(&self, version: Version) -> String {
        format!("{}-{version}.dmg", self.name)
    }

    fn app(&self) -> String {
        format!("{}.app", self.name)
    }

    fn max_bytes(&self) -> u64 {
        self.max_megabytes << 20
    }

    pub fn interval(&self) -> Duration {
        Duration::from_secs(self.check_hours.max(1) * 3600)
    }

    pub fn folder(&self, home: &Path) -> PathBuf {
        home.join(&self.folder)
    }
}

/// What went wrong. The log says why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// GitHub did not say whether there is an update.
    Check,
    /// There is one, but it was not downloaded or installed.
    Update,
}

/// Where the app is with updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Has not looked yet.
    Idle,
    Checking,
    /// Nothing newer at the time of the check.
    UpToDate(SystemTime),
    /// GitHub shows no release, which it also says of a private repository. At the time of the check.
    NoReleases(SystemTime),
    Downloading(Version),
    /// Downloaded and checked.
    Ready(Version),
    Installing(Version),
    Failed(Failure),
    /// This copy does not update itself, for this reason.
    Unsupported(String),
}

impl State {
    /// The version that can be installed.
    pub fn ready(&self) -> Option<Version> {
        match self {
            Self::Ready(version) => Some(*version),
            _ => None,
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Downloading(_) | Self::Installing(_)
        )
    }

    /// The menu item about updates.
    pub fn menu_item(&self) -> String {
        match self {
            Self::Ready(version) => format!("Update to {version}…"),
            _ => "Check for Updates…".to_owned(),
        }
    }
}

/// A switch that the user or management software sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Switch {
    pub on: bool,
    /// Management software has set it, and the user cannot change it.
    pub forced: bool,
}

impl Switch {
    pub fn new(user: Option<bool>, forced: Option<bool>, default: bool) -> Self {
        Self {
            on: forced.or(user).unwrap_or(default),
            forced: forced.is_some(),
        }
    }
}

/// Where downloads of `version` go.
fn stage(folder: &Path, version: Version) -> PathBuf {
    folder.join(version.to_string())
}

/// The checked app of `version`.
pub fn staged(config: &Config, folder: &Path, version: Version) -> PathBuf {
    stage(folder, version).join(config.app())
}

/// Makes the folder for downloads, which only this user can open, and removes all but `keep` from it.
fn clean(folder: &Path, keep: Option<Version>) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let is_kept =
            keep.is_some_and(|keep| entry.file_name().to_str() == Some(&keep.to_string()));
        if entry.file_type()?.is_dir() && !is_kept {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

/// When the last check began or found nothing new. `None` if there was none.
pub fn checked(folder: &Path) -> Option<SystemTime> {
    fs::metadata(folder.join("checked"))
        .and_then(|it| it.modified())
        .ok()
}

/// What a check found when it found nothing to download. Kept in `checked`, which is empty while a check runs, and after one
/// that failed or found a newer version.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Found {
    /// The version that checked.
    running: String,
    newest: Newest,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Newest {
    /// The one that checked.
    Running,
    /// No release at all.
    None,
}

/// Keeps what the check found, at the time it ends. Returns that.
fn remember(folder: &Path, running: Version, newest: Newest) -> Result<State> {
    let found = Found {
        running: running.to_string(),
        newest,
    };
    mux::save(&folder.join("checked"), &found)?;
    last(folder, running).context("the result of the check is lost")
}

/// What the last check found, if it found nothing new and `running` made it.
pub fn last(folder: &Path, running: Version) -> Option<State> {
    let path = folder.join("checked");
    let found = mux::load::<Found>(&path).ok()?;
    if found.running != running.to_string() {
        return None;
    }
    let at = checked(folder)?;
    Some(match found.newest {
        Newest::Running => State::UpToDate(at),
        Newest::None => State::NoReleases(at),
    })
}

/// Whether it is time to check again.
pub fn is_due(config: &Config, folder: &Path, now: SystemTime) -> bool {
    let last = checked(folder);
    last.is_none_or(|last| {
        now.duration_since(last)
            .is_ok_and(|since| since >= config.interval())
    })
}

/// A version newer than `running` that was downloaded and checked before, if there is one.
pub async fn find_staged(
    config: &Config,
    trust: &Trust,
    folder: &Path,
    running: Version,
) -> Option<Version> {
    let entries = fs::read_dir(folder).ok()?;
    let versions =
        entries.filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<Version>().ok());
    let version = versions.filter(|version| *version > running).max()?;
    let app = staged(config, folder, version);
    trust.check_app(&app, version).await.ok()?;
    Some(version)
}

/// Asks GitHub for the latest release, and downloads and checks it if it is newer than `running`. Tells `progress` when it
/// begins to download. Returns where it ends.
pub async fn look(
    config: &Config,
    trust: &Trust,
    folder: &Path,
    running: Version,
    progress: impl Fn(State),
) -> State {
    let found = AtomicBool::new(false);
    let progress = |state| {
        found.store(true, Relaxed);
        progress(state);
    };
    match look_or_fail(config, trust, folder, running, progress).await {
        Ok(state) => state,
        Err(e) => {
            tracing::warn!("updates: {e:#}");
            State::Failed(if found.load(Relaxed) {
                Failure::Update
            } else {
                Failure::Check
            })
        }
    }
}

async fn look_or_fail(
    config: &Config,
    trust: &Trust,
    folder: &Path,
    running: Version,
    progress: impl Fn(State),
) -> Result<State> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    fs::write(folder.join("checked"), "")?;
    let Some(release) = release::latest(config).await? else {
        clean(folder, None)?;
        return remember(folder, running, Newest::None);
    };
    let version = release.version;
    if version <= running {
        clean(folder, None)?;
        return remember(folder, running, Newest::Running);
    }
    let app = staged(config, folder, version);
    if trust.check_app(&app, version).await.is_ok() {
        return Ok(State::Ready(version));
    }
    clean(folder, None)?;
    progress(State::Downloading(version));
    let stage = stage(folder, version);
    fs::DirBuilder::new().mode(0o700).create(&stage)?;
    let image = stage.join(config.image(version));
    release::download(config, &release, &image).await?;
    trust.unpack(&image, &stage, version).await?;
    fs::remove_file(&image)?;
    Ok(State::Ready(version))
}

/// Where the app stands when it starts: whether it can update itself, whether a checked download is waiting, and what the
/// last check found. Checks only if `check` and it is time.
pub async fn start(
    config: &Config,
    trust: &Trust,
    folder: &Path,
    app: &Path,
    check: bool,
    progress: impl Fn(State),
) -> State {
    if !trust.is_release(app).await {
        return State::Unsupported(
            "Only Porthole from its published releases updates itself. This copy was built somewhere else."
                .to_owned(),
        );
    }
    if let Err(why) = way(app) {
        return State::Unsupported(why);
    }
    let running = running();
    if let Some(version) = find_staged(config, trust, folder, running).await {
        return State::Ready(version);
    }
    if check && is_due(config, folder, SystemTime::now()) {
        progress(State::Checking);
        return look(config, trust, folder, running, progress).await;
    }
    last(folder, running).unwrap_or(State::Idle)
}

/// What Settings → Updates shows. `service` is whether an update also updates this Mac's service.
pub fn groups(
    state: &State,
    running: Version,
    service: bool,
    check: Switch,
    install: Switch,
) -> Vec<Group> {
    let row = |mark, title: &str, note: &str, control| Row {
        mark,
        title: title.to_owned(),
        note: note.to_owned(),
        control,
    };
    let button = |id, title: &str, enabled| {
        Control::Button(Button {
            id,
            title: title.to_owned(),
            enabled,
        })
    };
    let check_now = button(CHECK_NOW, "Check Now", !state.is_busy());
    let yours = match option_env!("PORTHOLE_TEST_BUILD") {
        Some(build) => format!("You have Porthole {running}, test build {build}."),
        None => format!("You have Porthole {running}."),
    };
    let at = |time| format!("{yours} Last checked {}.", dates::date_and_time(time));
    let status = match state {
        State::Idle => row(None, "Not checked yet", &yours, check_now),
        State::Checking => row(None, "Checking for updates…", &yours, check_now),
        State::UpToDate(time) => row(None, "Porthole is up to date", &at(*time), check_now),
        State::NoReleases(time) => row(None, "No published releases yet", &at(*time), check_now),
        State::Downloading(version) => row(
            None,
            &format!("Downloading Porthole {version}…"),
            &yours,
            check_now,
        ),
        State::Ready(version) => row(
            None,
            &format!("Porthole {version} is ready"),
            &format!(
                "{yours} Updating closes your windows to other Macs, and Porthole opens again.{}",
                if service {
                    " It also updates the service, which cuts off whoever is connected to this Mac for a few seconds."
                } else {
                    ""
                }
            ),
            button(INSTALL, "Update and Relaunch", true),
        ),
        State::Installing(version) => row(
            None,
            &format!("Updating to {version}…"),
            &yours,
            button(INSTALL, "Update and Relaunch", false),
        ),
        State::Failed(Failure::Check) => row(
            Some(Mark::Wrong),
            "Porthole could not check for updates",
            "Check that this Mac is online, then choose Check Now.",
            check_now,
        ),
        State::Failed(Failure::Update) => row(
            Some(Mark::Wrong),
            "Porthole could not be updated",
            &format!("{yours} Choose Check Now to try again."),
            check_now,
        ),
        State::Unsupported(why) => {
            row(None, "This copy does not update itself", why, Control::None)
        }
    };
    let switch = |id, title: &str, note: &str, it: Switch| {
        let note = if it.forced {
            "Set by your organization."
        } else {
            note
        };
        row(
            None,
            title,
            note,
            Control::Switch {
                id,
                on: it.on,
                enabled: !it.forced,
            },
        )
    };
    let can_update = !matches!(state, State::Unsupported(_));
    let group = |rows| Group {
        title: String::new(),
        rows,
    };
    let mut groups = vec![group(vec![status])];
    if can_update {
        groups.push(group(vec![
            switch(
                AUTO_CHECK,
                "Check for Updates Automatically",
                "Porthole asks GitHub once a day. GitHub sees this Mac’s address.",
                check,
            ),
            switch(
                AUTO_INSTALL,
                "Install Updates Automatically",
                "Porthole closes and opens again. Only while no window to another Mac is open, and if no password is \
                 needed, as on a Mac that allows connections.",
                install,
            ),
        ]));
    }
    groups
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn config() -> Config {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/viewer.yaml");
        mux::load::<crate::Config>(&path).unwrap().updates
    }

    fn rows(state: &State, check: Switch, install: Switch) -> Vec<Row> {
        let running = "0.1.1".parse().unwrap();
        groups(state, running, false, check, install)
            .into_iter()
            .flat_map(|group| group.rows)
            .collect()
    }

    fn buttons(rows: &[Row]) -> Vec<(Id, String, bool)> {
        let controls = rows.iter().map(|row| &row.control);
        let buttons = controls.filter_map(|control| match control {
            Control::Button(it) => Some((it.id, it.title.clone(), it.enabled)),
            _ => None,
        });
        buttons.collect()
    }

    #[test]
    fn the_settings_are_for_porthole() {
        let config = config();
        assert_eq!(config.team, "YRJ3RU94RD");
        assert_eq!(config.identifier, "io.github.brianmacy.porthole");
        assert_eq!(config.image("0.1.1".parse().unwrap()), "Porthole-0.1.1.dmg");
        assert_eq!(config.interval(), Duration::from_secs(24 * 3600));
    }

    #[test]
    fn management_software_wins() {
        assert_eq!(
            Switch::new(None, None, true),
            Switch {
                on: true,
                forced: false
            }
        );
        assert_eq!(
            Switch::new(Some(false), None, true),
            Switch {
                on: false,
                forced: false
            }
        );
        assert_eq!(
            Switch::new(Some(false), Some(true), false),
            Switch {
                on: true,
                forced: true
            }
        );
        let forced = Switch {
            on: false,
            forced: true,
        };
        let rows = rows(&State::UpToDate(SystemTime::now()), forced, forced);
        let switches = rows.iter().filter(|row| {
            matches!(
                row.control,
                Control::Switch {
                    enabled: false,
                    on: false,
                    ..
                }
            )
        });
        assert_eq!(switches.count(), 2);
        assert!(
            rows.iter()
                .all(|row| row.control == Control::None || !row.note.is_empty())
        );
        assert!(rows[1].note.contains("organization"));
    }

    #[test]
    fn settings_show_what_can_be_done() {
        let usual = Switch {
            on: true,
            forced: false,
        };
        let ready = rows(&State::Ready("0.1.2".parse().unwrap()), usual, usual);
        assert_eq!(
            buttons(&ready),
            [(INSTALL, "Update and Relaunch".to_owned(), true)]
        );
        assert_eq!(ready[0].title, "Porthole 0.1.2 is ready");
        assert!(!ready[0].note.contains("service"));
        let (state, running) = (
            State::Ready("0.1.2".parse().unwrap()),
            "0.1.1".parse().unwrap(),
        );
        let with_service = groups(&state, running, true, usual, usual);
        assert!(
            with_service[0].rows[0]
                .note
                .contains("also updates the service")
        );
        let checking = rows(&State::Checking, usual, usual);
        assert_eq!(
            buttons(&checking),
            [(CHECK_NOW, "Check Now".to_owned(), false)]
        );
        for (failure, title) in [
            (Failure::Check, "Porthole could not check for updates"),
            (Failure::Update, "Porthole could not be updated"),
        ] {
            let failed = rows(&State::Failed(failure), usual, usual);
            assert_eq!(
                (failed[0].mark, failed[0].title.as_str()),
                (Some(Mark::Wrong), title)
            );
            assert!(buttons(&failed)[0].2);
        }
        let unsupported = rows(
            &State::Unsupported("Move Porthole to Applications.".into()),
            usual,
            usual,
        );
        assert!(buttons(&unsupported).is_empty() && unsupported.len() == 1);
        assert_eq!(
            State::Ready("0.1.2".parse().unwrap()).menu_item(),
            "Update to 0.1.2…"
        );
        assert_eq!(
            State::UpToDate(SystemTime::now()).menu_item(),
            "Check for Updates…"
        );
    }

    #[test]
    fn the_page_says_when_it_last_checked() {
        let on = Switch {
            on: true,
            forced: false,
        };
        let then = SystemTime::now() - Duration::from_secs(3600);
        let when = format!("Last checked {}.", dates::date_and_time(then));
        let up_to_date = rows(&State::UpToDate(then), on, on);
        assert_eq!(up_to_date[0].title, "Porthole is up to date");
        assert_eq!(
            up_to_date[0].note,
            format!("You have Porthole 0.1.1. {when}")
        );
        let none = rows(&State::NoReleases(then), on, on);
        assert!(none[0].note.ends_with(&when), "{}", none[0].note);
        assert_eq!(
            rows(&State::Idle, on, on)[0].note,
            "You have Porthole 0.1.1."
        );
    }

    /// A configuration whose latest release, read from a file, is `release`. With `None` the file stays as it is.
    fn feed(folder: &Path, release: Option<&str>) -> Config {
        let feed = folder.join("latest.json");
        if let Some(release) = release {
            let json = include_str!("testdata.json").replace("0.1.1", release);
            fs::write(&feed, json).unwrap();
        }
        Config {
            latest: format!("file://{}", feed.display()),
            ..config()
        }
    }

    #[tokio::test]
    async fn the_last_result_outlasts_the_app() {
        let folder = trust::tests::folder("updates-last");
        let downloads = folder.join("downloads");
        let trust = trust::tests::test_trust();
        let running: Version = "0.1.1".parse().unwrap();
        assert_eq!(last(&downloads, running), None);

        let config = feed(&folder, Some("0.1.1"));
        let state = look(&config, &trust, &downloads, running, |_| {}).await;
        let State::UpToDate(at) = state else {
            panic!("{state:?}");
        };
        assert_eq!(Some(at), checked(&downloads));
        assert!(SystemTime::now().duration_since(at).unwrap() < Duration::from_secs(60));
        // As if the app opened again.
        assert_eq!(last(&downloads, running), Some(State::UpToDate(at)));
        assert!(!is_due(&config, &downloads, SystemTime::now()));
        // Another version has not checked yet.
        assert_eq!(last(&downloads, "0.1.2".parse().unwrap()), None);
        assert_eq!(last(&downloads, "0.1.0".parse().unwrap()), None);

        // An older release than the one running is nothing new either.
        let config = feed(&folder, Some("0.1.0"));
        let state = look(&config, &trust, &downloads, running, |_| {}).await;
        assert!(matches!(state, State::UpToDate(_)), "{state:?}");
        assert_eq!(last(&downloads, running), Some(state));

        // A check that fails confirms nothing, though it counts as one.
        fs::remove_file(folder.join("latest.json")).unwrap();
        let state = look(&config, &trust, &downloads, running, |_| {}).await;
        assert_eq!(state, State::Failed(Failure::Check));
        assert_eq!(last(&downloads, running), None);
        assert!(checked(&downloads).is_some());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn no_releases_is_kept_too() {
        let folder = trust::tests::folder("updates-none");
        let running: Version = "0.1.2".parse().unwrap();
        let State::NoReleases(at) = remember(&folder, running, Newest::None).unwrap() else {
            panic!();
        };
        assert_eq!(last(&folder, running), Some(State::NoReleases(at)));
        let text = fs::read_to_string(folder.join("checked")).unwrap();
        assert_eq!(text, "running: \"0.1.2\"\nnewest: none\n");
        // A file that the app does not understand is as if there were none.
        fs::write(folder.join("checked"), "running: [").unwrap();
        assert_eq!(last(&folder, running), None);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn it_checks_again_after_a_day() {
        let config = config();
        let folder = trust::tests::folder("updates-due");
        let now = SystemTime::now();
        assert!(is_due(&config, &folder, now));
        fs::write(folder.join("checked"), "").unwrap();
        assert!(!is_due(
            &config,
            &folder,
            now + Duration::from_secs(23 * 3600)
        ));
        assert!(is_due(
            &config,
            &folder,
            now + Duration::from_secs(25 * 3600)
        ));
        fs::remove_dir_all(folder).unwrap();
    }

    /// The whole way with a real release, from a copy that `package/test-update-feed.sh` makes: finding it, downloading it,
    /// checking it as a release, and putting it in the place of an installed app. Download it first:
    /// `PORTHOLE_DMG=…/Porthole-0.1.1.dmg cargo test -p viewer -- --ignored a_real_release`.
    #[tokio::test]
    #[ignore = "needs a published disk image of Porthole"]
    async fn a_real_release_is_found_checked_and_installed() {
        let image = PathBuf::from(
            std::env::var("PORTHOLE_DMG").expect("PORTHOLE_DMG names the disk image"),
        );
        let folder = trust::tests::folder("updates-real");
        let old = trust::tests::app(
            &folder.join("Applications"),
            "io.github.brianmacy.porthole",
            "0.0.1",
        )
        .await;
        let resources = old.join("Contents/Resources");
        fs::create_dir_all(&resources).unwrap();
        let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/viewer.yaml");
        fs::copy(bundled, resources.join("viewer.yaml")).unwrap();
        let feed = folder.join("feed");
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../package/test-update-feed.sh");
        let arguments = [
            old.to_str().unwrap(),
            image.to_str().unwrap(),
            feed.to_str().unwrap(),
        ];
        crate::admin::output(script.to_str().unwrap(), &arguments)
            .await
            .unwrap();
        let config = mux::load::<crate::Config>(&feed.join("viewer.yaml"))
            .unwrap()
            .updates;
        assert!(config.latest.starts_with("file://"));

        let trust = Trust::release(&config);
        let downloads = folder.join("downloads");
        let state = look(
            &config,
            &trust,
            &downloads,
            "0.0.1".parse().unwrap(),
            |_| {},
        )
        .await;
        let State::Ready(version) = state else {
            panic!("{state:?}");
        };
        // Downloaded and checked once already.
        assert_eq!(
            find_staged(&config, &trust, &downloads, "0.0.1".parse().unwrap()).await,
            Some(version)
        );
        let staged = staged(&config, &downloads, version);
        // The app that is replaced is no release, but the one that replaces it is checked as one.
        swap(&trust, &staged, &old, version).await.unwrap();
        trust.check_app(&old, version).await.unwrap();
        // Nothing newer than itself.
        let state = look(&config, &trust, &downloads, version, |_| {}).await;
        assert!(matches!(state, State::UpToDate(_)), "{state:?}");
        fs::remove_dir_all(folder).unwrap();
    }

    #[tokio::test]
    async fn only_the_newest_download_stays() {
        let config = config();
        let folder = trust::tests::folder("updates-staged");
        let trust = trust::tests::test_trust();
        for version in ["0.1.2", "0.1.3", "0.1.0"] {
            let stage = folder.join(version);
            trust::tests::app(&stage, "test.porthole", version).await;
        }
        let running = "0.1.1".parse().unwrap();
        let found = find_staged(&config, &trust, &folder, running).await;
        assert_eq!(found, Some("0.1.3".parse().unwrap()));
        clean(&folder, found).unwrap();
        let left = fs::read_dir(&folder)
            .unwrap()
            .map(|it| it.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(left, ["0.1.3"]);
        // Nothing newer than what runs.
        assert_eq!(
            find_staged(&config, &trust, &folder, "0.1.3".parse().unwrap()).await,
            None
        );
        fs::remove_dir_all(folder).unwrap();
    }
}
