//! Everything outside the sessions: the list of Macs, and what happens before a screen is shown.

use std::{
    collections::HashMap,
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use anyhow::{Context, Error, Result};
use mac_sys::{
    app,
    devices::{Choice, Contents, Devices, Item, Standing},
    input, keyboard, login_item, preferences,
    settings::{
        self, Button, Control, Group, Id, Mark, Page, Pane, Row, Settings as SettingsWindow,
    },
    status_item::{self, StatusItem},
    window::{Answers, Question},
};
use mux::{Code, Identity, Keys, Side};
use tokio::{
    sync::{
        mpsc::{UnboundedReceiver, UnboundedSender},
        watch,
    },
    task::JoinSet,
    time::{Instant, MissedTickBehavior, interval, interval_at, timeout},
};
use tracing::{debug, info, warn};

use crate::{
    Config,
    known::Known,
    menu_bar::{self, Mac, NoMacs, Pick},
    session::{self, Codes, Name, Session, Target},
    settings::Settings,
    ssh::{self, CodeGetter},
    tailnet::{self, Host, Tailnet},
    this_mac::{self, Change, ThisMac},
    updates::{self, Failure, State, Switch, Trust, Version, Way},
};

/// For the sessions to say goodbye when the user quits.
const FAREWELL: Duration = Duration::from_secs(1);
/// Where the user can allow it.
const ACCESSIBILITY: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
const SCREEN_RECORDING: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";

/// The settings window shows how this Mac is doing.
const REFRESH: Duration = Duration::from_secs(1);

const SEND_SHORTCUTS: Id = 1;
const ASK_MACOS: Id = 2;
const KEYBOARD: Id = 3;
const THIS_MAC: Id = 4;
const SHARE_CLIPBOARD: Id = 5;
const UPDATES: Id = 6;
const OPEN_AT_LOGIN: Id = 7;
/// Buttons of the main window.
const OPEN_TAILSCALE: Id = 1;
const SET_UP: Id = 2;
const SHORTCUTS: &str = "Send macOS Shortcuts";
/// After a change to this Mac that did not work.
const LOOK_AGAIN: &str = "Look at This Mac in Settings, then try again.";
/// For what hardly ever fails. Copy Details has the reason.
const TRY_AGAIN: &str = "Try again. Copy Details has the reason.";

pub enum Event {
    App(app::Event),
    Choice(Choice),
    /// In the menu bar.
    Menu(status_item::Choice),
    Setting(settings::Choice),
    /// Whether macOS's own shortcuts shall go to the hosts. The user wants to connect to the one with this id.
    Shortcuts(String, bool),
    Found(Result<Option<Tailnet>>),
    /// The user's name for the host with this id.
    Named(String, String),
    /// The user wants to compare the code of the host with this id again.
    Forget(String),
    /// The user has this name on the host with this id.
    User(String, String),
    /// The user wants to restart the host with this id, as this user of it.
    Restart(String, String),
    /// Which key a host has.
    Met(Host, Result<Identity>),
    /// Whether the user trusts the key of a new host.
    Answered(Host, Identity, bool),
    /// What this Mac does for others. `None` if this app cannot change it.
    Looked(Result<Option<ThisMac>>),
    /// The user knows what this change means.
    Confirmed(Change),
    /// A code for a new device, unless the user did not want to give the password.
    NewCode(Result<Option<Code>>),
    /// The user wants to allow it for the service.
    ScreenRecording,
    /// Whether the user went through with the change.
    Changed(Result<bool>),
    /// Where the app is with updates.
    Updated(State),
    /// The user wants this update now, also if windows to other Macs close.
    Install(Version),
    /// Whether the new app is in place, or the user did not want to give the password.
    Installed(Version, Result<bool>),
}

struct Desk {
    config: Config,
    data: PathBuf,
    keys: Arc<Keys>,
    known: Known,
    window: Devices,
    window_open: bool,
    send: UnboundedSender<Event>,
    /// `None` before the first search has ended.
    found: Option<Result<Option<Tailnet>>>,
    searching: bool,
    /// Ids of hosts that are asked for their key, or wait for the user's answer.
    meeting: Vec<String>,
    sessions: HashMap<String, Session>,
    running: JoinSet<(String, Result<()>)>,
    settings: Settings,
    /// For the sessions: whether they may use the clipboard.
    shares_clipboard: watch::Sender<bool>,
    settings_window: SettingsWindow,
    settings_open: bool,
    /// `None` until the settings were opened.
    this_mac: Option<ThisMac>,
    /// What the settings window shows.
    pane: Id,
    menu_bar: StatusItem,
    /// Whether the app is in the Dock, `None` at first.
    in_dock: Option<bool>,
    /// Why macOS refused Open at login, until it works.
    login_refused: bool,
    /// Whether this Mac was looked at once. Until then the settings window has no panes, which never change afterwards.
    looked: bool,
    update: State,
    trust: Trust,
    /// Where downloads wait until they are installed.
    downloads: PathBuf,
}

/// Returns when the user quits.
pub async fn run(
    config: Config,
    data: PathBuf,
    send: UnboundedSender<Event>,
    mut events: UnboundedReceiver<Event>,
) -> Result<()> {
    let keys = Arc::new(Keys::open(&data.join("keys"), Side::Viewer)?);
    let window = Devices::open("Porthole", config.list.into(), {
        let send = send.clone();
        // Nobody listens only while the program ends.
        move |choice| drop(send.send(Event::Choice(choice)))
    })?;
    let menu_bar = StatusItem::new({
        let send = send.clone();
        // Nobody listens only while the program ends.
        move |choice| drop(send.send(Event::Menu(choice)))
    });
    let settings_window = SettingsWindow::new("Porthole Settings", {
        let send = send.clone();
        // Nobody listens only while the program ends.
        move |choice| drop(send.send(Event::Setting(choice)))
    });
    let mut ticks = interval(Duration::from_secs(config.search_seconds.max(1)));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut refresh = interval(REFRESH);
    refresh.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let settings = Settings::load(data.join("settings.yaml"))?;
    let home = env::home_dir().context("no home folder")?;
    let every = config.updates.interval();
    let mut update_ticks = interval_at(Instant::now() + every, every);
    update_ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut desk = Desk {
        looked: false,
        update: State::Idle,
        trust: Trust::release(&config.updates),
        downloads: config.updates.folder(&home),
        shares_clipboard: watch::Sender::new(settings.clipboard()),
        settings,
        settings_window,
        settings_open: false,
        this_mac: None,
        pane: KEYBOARD,
        known: Known::load(data.join("hosts.yaml"))?,
        config,
        data,
        keys,
        window,
        window_open: false,
        send,
        found: None,
        searching: false,
        meeting: Vec::new(),
        sessions: HashMap::new(),
        running: JoinSet::new(),
        menu_bar,
        in_dock: None,
        login_refused: false,
    };
    desk.offer_login();
    // For the menu bar, also while no window is open.
    desk.search();
    desk.show();
    desk.set_up_shortcuts();
    // The main window helps with setting it up.
    desk.look_at_this_mac();
    desk.start_updates();
    loop {
        tokio::select! {
            _ = ticks.tick() => desk.look_around(),
            _ = update_ticks.tick() => desk.check_for_updates(false),
            _ = refresh.tick() => {
                if desk.settings_open {
                    desk.show_settings();
                }
                // Who is connected to this Mac.
                desk.show_menu_bar();
            }
            Some(ended) = desk.running.join_next() => desk.ended(ended?),
            Some(event) = events.recv() => {
                if !desk.handle(event) {
                    break;
                }
            }
        }
        // With no window, Porthole stays in the menu bar only.
        let in_dock = desk.window_open || desk.settings_open || !desk.sessions.is_empty();
        if desk.in_dock != Some(in_dock) {
            desk.in_dock = Some(in_dock);
            app::set_in_dock(in_dock);
        }
    }
    for session in desk.sessions.values() {
        session.close();
    }
    let all = async { while desk.running.join_next().await.is_some() {} };
    if timeout(FAREWELL, all).await.is_err() {
        warn!("a session did not end in time");
    }
    Ok(())
}

impl Desk {
    /// Returns whether to go on.
    fn handle(&mut self, event: Event) -> bool {
        match event {
            Event::App(app::Event::Quit) => return false,
            Event::App(app::Event::Reopened) => self.bring_back(),
            // Opened at login, it waits in the menu bar.
            Event::App(app::Event::Launched { at_login }) => {
                if !at_login {
                    self.bring_back();
                }
            }
            Event::App(app::Event::Opened(link)) => {
                if menu_bar::opens_this_mac(&link) {
                    self.pane = THIS_MAC;
                    self.open_settings();
                } else {
                    // Whoever made it is not to be trusted, so not even its text goes into the log.
                    warn!("ignored a link that Porthole does not know");
                }
            }
            Event::Menu(status_item::Choice::Opening) => self.search(),
            Event::Menu(status_item::Choice::Picked(key)) => match Pick::from_key(&key) {
                Some(Pick::Update) => self.choose_update(),
                None => {}
                Some(Pick::Host(id)) => self.connect(&id),
                Some(Pick::Restart(id)) => self.ask_restart(id),
                Some(Pick::ThisMac) => {
                    self.pane = THIS_MAC;
                    self.open_settings();
                }
                Some(Pick::Open) => self.bring_back(),
                Some(Pick::Settings) => self.open_settings(),
                Some(Pick::Quit) => return false,
            },
            // They may have been in System Settings.
            Event::App(app::Event::Returned) => self.show_settings(),
            Event::App(app::Event::Settings) => self.open_settings(),
            Event::App(app::Event::Updates) => self.choose_update(),
            Event::Updated(state) => self.updated(state),
            Event::Install(version) => self.install(version),
            Event::Installed(version, result) => {
                if !self.installed(version, result) {
                    return false;
                }
            }
            Event::Setting(choice) => self.set(choice),
            Event::ScreenRecording => self.open(SCREEN_RECORDING),
            Event::Shortcuts(id, on) => {
                self.use_shortcuts(on);
                self.meet(&id);
            }
            Event::Looked(Ok(this_mac)) => {
                // Nobody would look for an update under Keyboard.
                if self.pane == KEYBOARD
                    && this_mac.as_ref().is_some_and(|it| it.update().is_some())
                {
                    self.pane = THIS_MAC;
                }
                self.this_mac = this_mac;
                self.looked = true;
                self.signal_updates();
                self.show_settings();
                // An update may have waited for this.
                self.install_by_itself();
            }
            // It does not matter to whoever only wants to connect.
            Event::Looked(Err(e)) if !self.settings_open => {
                self.looked = true;
                warn!("{e:#}");
            }
            Event::Looked(Err(e)) => {
                self.looked = true;
                self.tell_in_settings("Porthole can’t tell how this Mac is set up", TRY_AGAIN, &e)
            }
            Event::Confirmed(change) => self.make(change),
            Event::NewCode(result) => self.show_code(result),
            Event::Changed(result) => self.changed(result),
            Event::User(id, user) => {
                if let Err(e) = self.settings.set_user(id, user) {
                    self.tell("The user name could not be saved", TRY_AGAIN, &e);
                }
            }
            Event::Choice(Choice::Closed) => self.window_open = false,
            // Also for an alert about a Mac chosen in the menu bar.
            Event::Choice(Choice::Shown) => self.window_open = true,
            Event::Choice(Choice::Connect(id)) => self.connect(&id),
            Event::Choice(Choice::Forget(id)) => self.ask_to_forget(id),
            Event::Forget(id) => {
                if let Err(e) = self.known.forget(&id) {
                    self.tell("The code could not be forgotten", TRY_AGAIN, &e);
                }
            }
            Event::Choice(Choice::Rename(id)) => self.ask_name(id),
            Event::Named(id, name) => self.rename(id, &name),
            Event::Choice(Choice::Restart(id)) => self.ask_restart(id),
            Event::Restart(id, user) => {
                if let Err(e) = self.restart(id, user.trim()) {
                    self.tell("The Mac was not restarted", &format!("{e:#}."), &e);
                }
            }
            Event::Choice(Choice::Act(SET_UP)) => {
                self.pane = THIS_MAC;
                self.open_settings();
            }
            Event::Choice(Choice::Act(_)) => {
                if let Err(e) = app::open("tailscale://") {
                    warn!("{e:#}");
                    let text = "Install it from the App Store or from tailscale.com, and sign in.";
                    let question = Question::new("Tailscale did not open", text, Answers::Ok);
                    self.window.ask(question, |_| {});
                }
            }
            Event::Found(mut found) => {
                self.searching = false;
                match &mut found {
                    Err(e) => warn!("{e:#}"),
                    // Nobody wants to connect to the Mac in front of them.
                    Ok(Some(tailnet)) => {
                        if let Some(own) = self.config.this_mac.address() {
                            tailnet.hosts.retain(|host| host.address.ip() != own);
                        }
                    }
                    Ok(None) => {}
                }
                self.found = Some(found);
            }
            Event::Met(host, key) => self.met(host, key),
            Event::Answered(host, key, trusted) => {
                self.meeting.retain(|id| *id != host.id);
                if trusted {
                    let (id, name) = (host.id.clone(), host.name.clone());
                    match self.known.add(id, name, key) {
                        Ok(()) => self.start(host, key),
                        Err(e) => self.tell("The code could not be saved", TRY_AGAIN, &e),
                    }
                }
            }
        }
        self.show();
        true
    }

    fn open_settings(&mut self) {
        if !self.settings_open {
            self.settings_open = true;
            self.look_at_this_mac();
        }
        self.show_settings();
        self.settings_window.bring_forward();
    }

    fn open(&self, url: &str) {
        if let Err(e) = app::open(url) {
            self.tell("That did not open", TRY_AGAIN, &e);
        }
    }

    fn tell(&self, title: &str, text: &str, error: &Error) {
        warn!("{title}: {error:#}");
        self.window.ask(
            Question::problem(title, text, &format!("{error:#}")),
            |_| {},
        );
    }

    fn tell_in_settings(&self, title: &str, text: &str, error: &Error) {
        warn!("{title}: {error:#}");
        self.settings_window.ask(
            Question::problem(title, text, &format!("{error:#}")),
            |_| {},
        );
    }

    /// Does what the user wants in the settings window.
    fn set(&mut self, choice: settings::Choice) {
        use settings::Choice::{Closed, Opened, Pressed, Switched, Typed};
        let found = self.found.as_ref().and_then(|found| found.as_ref().ok());
        let login = found.and_then(|tailnet| tailnet.as_ref()?.login.as_deref());
        match (choice, &mut self.this_mac) {
            (Closed, _) => return self.settings_open = false,
            (Opened(pane), _) => self.pane = pane,
            (Switched(SEND_SHORTCUTS, on), _) => return self.use_shortcuts(on),
            (Switched(SHARE_CLIPBOARD, on), _) => return self.share_clipboard(on),
            (Switched(OPEN_AT_LOGIN, on), _) => self.open_at_login(on),
            (Pressed(ASK_MACOS), _) => return self.ask_macos(),
            (Switched(updates::AUTO_CHECK, on), _) => {
                if let Err(e) = self.settings.set_check_updates(on) {
                    self.tell_in_settings("The setting could not be saved", TRY_AGAIN, &e);
                }
                self.check_for_updates(false);
            }
            (Switched(updates::AUTO_INSTALL, on), _) => {
                if let Err(e) = self.settings.set_install_updates(on) {
                    self.tell_in_settings("The setting could not be saved", TRY_AGAIN, &e);
                }
                self.install_by_itself();
            }
            (Pressed(updates::CHECK_NOW), _) => self.check_for_updates(true),
            (Pressed(updates::INSTALL), _) => {
                if let Some(version) = self.update.ready() {
                    self.ask_to_install(version);
                }
            }
            (Switched(id, on), Some(this_mac)) => this_mac.switch(id, on, login),
            (Typed(this_mac::USERS, users), Some(this_mac)) => this_mac.set_users(users),
            (Pressed(this_mac::SIGN_IN), Some(this_mac)) => {
                if let Some(link) = this_mac::sign_in_link(this_mac.status()) {
                    self.open(&link);
                }
            }
            (Pressed(this_mac::APPLY), Some(_)) => self.apply(),
            (Pressed(this_mac::NEW_CODE), Some(_)) => self.make_code(),
            (Pressed(this_mac::REVERT), Some(this_mac)) => this_mac.revert(),
            (Pressed(this_mac::UPDATE), Some(this_mac)) => {
                if let Some(update) = this_mac.update() {
                    self.make(update);
                }
            }
            _ => {}
        }
        self.show_settings();
    }

    fn look_at_this_mac(&self) {
        let (config, send) = (self.config.this_mac.clone(), self.send.clone());
        tokio::spawn(async move {
            // Nobody listens only while the program ends.
            let _ = send.send(Event::Looked(config.look().await));
        });
    }

    /// Changes this Mac as the settings say, unless that could lock the user out. Then they decide.
    fn apply(&mut self) {
        let Some(this_mac) = &self.this_mac else {
            return;
        };
        // The button works only for a valid change.
        let Ok(Some(change)) = this_mac.change() else {
            return;
        };
        let Some(warning) = this_mac.warning(&change) else {
            return self.make(change);
        };
        let (title, yes) = ThisMac::question(&change);
        let change_is_off = change == Change::Off;
        let send = self.send.clone();
        let answer = move |yes| {
            if yes {
                // Nobody listens only while the program ends.
                drop(send.send(Event::Confirmed(change)));
            }
        };
        let answers = match change_is_off {
            true => Answers::Delete(yes, "Cancel"),
            false => Answers::Careful(yes, "Cancel"),
        };
        self.settings_window
            .ask(Question::new(title, &warning, answers), answer);
    }

    fn make(&mut self, change: Change) {
        if let Some(this_mac) = &mut self.this_mac {
            this_mac.set_busy(Some(change.button()));
        }
        self.show_settings();
        let send = self.send.clone();
        tokio::spawn(async move {
            // Nobody listens only while the program ends.
            let _ = send.send(Event::Changed(change.make().await));
        });
    }

    fn make_code(&mut self) {
        if let Some(this_mac) = &mut self.this_mac {
            this_mac.set_busy(Some(this_mac::NEW_CODE));
        }
        self.show_settings();
        let (config, send) = (self.config.this_mac.clone(), self.send.clone());
        tokio::spawn(async move {
            // Nobody listens only while the program ends.
            let _ = send.send(Event::NewCode(this_mac::new_code(&config).await));
        });
    }

    fn show_code(&mut self, result: Result<Option<Code>>) {
        if let Some(this_mac) = &mut self.this_mac {
            this_mac.set_busy(None);
        }
        match result {
            Ok(None) => {}
            Ok(Some(code)) => {
                let code = code.to_string();
                let text =
                    "Connect to this Mac from the new device, which then asks for this code:";
                let after = "It lets in one device, and stops working soon if none uses it.";
                let question = Question {
                    code: Some((&code, after)),
                    ..Question::new("A code for a new device", text, Answers::Ok)
                };
                self.settings_window.ask(question, |_| {});
            }
            Err(e) => self.tell_in_settings("There is no code", TRY_AGAIN, &e),
        }
        self.show_settings();
    }

    fn changed(&mut self, result: Result<bool>) {
        let Some(this_mac) = &mut self.this_mac else {
            return;
        };
        let (first_time, updating) = (this_mac.is_first_time(), this_mac.is_updating());
        this_mac.set_busy(None);
        match result {
            // They did not want to give the password, and may want to change something before they try again.
            Ok(false) => return self.show_settings(),
            Ok(true) if first_time => {
                let text = "macOS asks whether Porthole Host may record the screen and control this Mac. Allow both under \
                            Privacy & Security: Screen & System Audio Recording, and Accessibility.\n\nUntil then, \
                            others see no picture and can’t type or click.";
                let answers = Answers::Usual("Open System Settings…", "Later");
                let send = self.send.clone();
                let answer = move |yes| {
                    if yes {
                        // Nobody listens only while the program ends.
                        drop(send.send(Event::ScreenRecording));
                    }
                };
                self.settings_window
                    .ask(Question::new("One more step", text, answers), answer);
            }
            Ok(true) if updating => {
                let text = "Your settings are the same as before.";
                let question = Question::new("The service is updated", text, Answers::Ok);
                self.settings_window.ask(question, |_| {});
            }
            Ok(true) => {}
            Err(e) if updating => {
                self.tell_in_settings("The service could not be updated", LOOK_AGAIN, &e)
            }
            Err(e) => self.tell_in_settings("The settings could not be applied", LOOK_AGAIN, &e),
        }
        self.look_at_this_mac();
    }

    /// Does with the shortcuts what the user wants, as far as that is known.
    fn set_up_shortcuts(&mut self) {
        if let Some(on) = self.settings.shortcuts() {
            keyboard::take_shortcuts(on);
        } else if input::is_allowed() {
            // Whoever has allowed it already wants it.
            self.use_shortcuts(true);
        }
    }

    /// Asks the user before they connect for the first time. Then goes on with the Mac with this `id`.
    fn ask_about_shortcuts(&self, id: String) {
        let text = "Command-Space, Command-Tab and others then work there while its window is active. macOS asks you to \
                    allow Porthole under Accessibility.\n\nYou can change this in Settings → General.";
        let send = self.send.clone();
        // Nobody listens only while the program ends.
        let answer = move |yes| drop(send.send(Event::Shortcuts(id, yes)));
        let answers = Answers::Usual("Send Shortcuts", "Keep on This Mac");
        let title = "Send macOS shortcuts to the other Mac?";
        self.window.ask(Question::new(title, text, answers), answer);
    }

    fn use_shortcuts(&mut self, on: bool) {
        match self.settings.set_shortcuts(on) {
            Ok(()) => {
                keyboard::take_shortcuts(on);
                if on && !input::is_allowed() {
                    self.ask_macos();
                }
            }
            Err(e) => self.tell("The setting could not be saved", TRY_AGAIN, &e),
        }
        self.show_settings();
    }

    fn share_clipboard(&mut self, on: bool) {
        match self.settings.set_clipboard(on) {
            Ok(()) => {
                self.shares_clipboard.send_replace(on);
            }
            Err(e) => self.tell("The setting could not be saved", TRY_AGAIN, &e),
        }
        self.show_settings();
    }

    /// Only the user can allow it, in System Settings.
    fn ask_macos(&self) {
        // Puts the app into the list that the page shows.
        input::allowed();
        self.open(ACCESSIBILITY);
    }

    fn show_settings(&self) {
        let on = self.settings.shortcuts() == Some(true);
        let allowed = input::is_allowed();
        let mut rows = vec![Row {
            mark: None,
            title: SHORTCUTS.to_owned(),
            note: if on && allowed {
                "Command-Space, Command-Tab and others go to the other Mac while its window is active."
            } else {
                "Command-Space, Command-Tab and others stay on this Mac."
            }
            .to_owned(),
            control: Control::Switch {
                id: SEND_SHORTCUTS,
                on,
                enabled: true,
            },
        }];
        if on && !allowed {
            rows.push(Row {
                mark: Some(Mark::Waiting),
                title: "macOS does not allow this yet".to_owned(),
                note: "Turn on Porthole under Privacy & Security → Accessibility.".to_owned(),
                control: Control::Button(Button {
                    id: ASK_MACOS,
                    title: "Open System Settings…".to_owned(),
                    enabled: true,
                }),
            });
        }
        let shares = self.settings.clipboard();
        let clipboard = Row {
            mark: None,
            title: "Share the Clipboard".to_owned(),
            note: if shares {
                "Copy on one Mac and paste on the other: text, pictures and files."
            } else {
                "What you copy stays on the Mac where you copied it."
            }
            .to_owned(),
            control: Control::Switch {
                id: SHARE_CLIPBOARD,
                on: shares,
                enabled: true,
            },
        };
        let login = Row {
            mark: self.login_refused.then_some(Mark::Wrong),
            title: "Open at Login".to_owned(),
            note: if self.login_refused {
                "macOS refused. Turn it on under General → Login Items in System Settings."
            } else {
                "Porthole waits in the menu bar, ready to connect."
            }
            .to_owned(),
            control: Control::Switch {
                id: OPEN_AT_LOGIN,
                on: login_item::is_on(),
                enabled: true,
            },
        };
        rows.push(clipboard);
        let group = |title: &str, rows| Group {
            title: title.to_owned(),
            rows,
        };
        let mut page = Page {
            groups: vec![
                group("", vec![login]),
                group("In Windows of Other Macs", rows),
            ],
            ..Page::default()
        };
        if self.looked {
            let pane = |id, title: &str, symbol: &str| Pane {
                id,
                title: title.to_owned(),
                symbol: symbol.to_owned(),
            };
            page.panes = vec![pane(KEYBOARD, "General", "gearshape")];
            // Only an app that can let others connect has something to choose from.
            if self.this_mac.is_some() {
                page.panes
                    .push(pane(THIS_MAC, "This Mac", "desktopcomputer"));
            }
            page.panes
                .push(pane(UPDATES, "Updates", "arrow.down.circle"));
            page.pane = self.pane;
            match (self.pane, &self.this_mac) {
                (THIS_MAC, Some(this_mac)) => {
                    page.groups = this_mac.groups(this_mac.status().as_ref());
                    page.groups.splice(..0, this_mac.update_group());
                    (page.note, page.is_wrong, page.buttons) = this_mac.footer();
                }
                (UPDATES, _) => {
                    let (check, install) = self.update_switches();
                    let service = self.service_update().is_some();
                    page.groups =
                        updates::groups(&self.update, updates::running(), service, check, install);
                }
                _ => {}
            }
        }
        if let Err(e) = self.settings_window.show(page) {
            warn!("{e:#}");
        }
    }

    fn look_around(&mut self) {
        if self.window_open {
            self.search();
        }
    }

    /// Asks Tailscale which Macs there are, unless that is under way.
    fn search(&mut self) {
        if !self.searching {
            self.searching = true;
            let (config, send) = (self.config.tailnet.clone(), self.send.clone());
            tokio::spawn(async move {
                let sources = tailnet::sources(&config);
                // Nobody listens only while the program ends.
                let _ = send.send(Event::Found(tailnet::find(&sources).await));
            });
        }
    }

    fn connect(&mut self, id: &str) {
        if let Some(session) = self.sessions.get(id) {
            session.show();
        } else if self.settings.shortcuts().is_none() {
            self.ask_about_shortcuts(id.to_owned());
        } else {
            self.meet(id);
        }
    }

    /// Asks the Mac for its key before the first real connection.
    fn meet(&mut self, id: &str) {
        let host = self.host(id).cloned();
        let Some(host) = host.filter(|_| !self.meeting.iter().any(|busy| busy == id)) else {
            return;
        };
        self.meeting.push(host.id.clone());
        let (keys, transport) = (self.keys.clone(), self.config.transport.clone());
        let send = self.send.clone();
        tokio::spawn(async move {
            let key = session::meet(host.address, &keys, &transport).await;
            // Nobody listens only while the program ends.
            let _ = send.send(Event::Met(host, key));
        });
    }

    /// What the user calls `host`.
    fn name<'a>(&'a self, host: &'a Host) -> &'a str {
        self.settings.name(&host.id).unwrap_or(&host.name)
    }

    fn host(&self, id: &str) -> Option<&Host> {
        let tailnet = self.found.as_ref()?.as_ref().ok()?.as_ref()?;
        tailnet.hosts.iter().find(|host| host.id == id)
    }

    fn ask_name(&self, id: String) {
        let Some(host) = self.host(&id) else {
            return;
        };
        let now = self.name(host);
        let text = format!(
            "Only you see this name, on this Mac. Leave it empty to use its own name, {}.",
            host.name
        );
        let send = self.send.clone();
        // Nobody listens only while the program ends.
        let answer = move |name| drop(send.send(Event::Named(id, name)));
        let title = format!("Rename {now}");
        let question = Question::new(&title, &text, Answers::Usual("Rename", "Cancel"));
        self.window.ask_text(question, now, answer);
    }

    fn rename(&mut self, id: String, name: &str) {
        // Its own name is not one of the user's.
        let own = self.host(&id).is_some_and(|host| host.name == name.trim());
        let name = if own { "" } else { name };
        if let Err(e) = self.settings.set_name(id.clone(), name) {
            return self.tell("The name could not be saved", TRY_AGAIN, &e);
        }
        if let (Some(session), Some(host)) = (self.sessions.get(&id), self.host(&id)) {
            session.rename(self.name(host));
        }
    }

    fn ask_restart(&self, id: String) {
        let Some(host) = self.host(&id) else {
            return;
        };
        let title = format!("Restart {}?", self.name(host));
        let text = "Programs there end at once, and what is not saved is lost.\n\nTerminal opens and asks for your \
                    password there. This needs Allow Tailscale SSH on that Mac, and a user who is an administrator.\n\n\
                    Your user name on that Mac:";
        let own = env::var("USER").unwrap_or_default();
        let user = self.settings.user(&id).unwrap_or(&own);
        let send = self.send.clone();
        // Nobody listens only while the program ends.
        let answer = move |user| drop(send.send(Event::Restart(id, user)));
        let question = Question::new(&title, text, Answers::Careful("Restart…", "Cancel"));
        self.window.ask_text(question, user, answer);
    }

    fn ask_to_forget(&self, id: String) {
        let Some(host) = self.host(&id) else {
            return;
        };
        let title = format!("Forget the code of {}?", self.name(host));
        let text = "The next time you connect, Porthole shows you its code again to compare.";
        let question = Question::new(&title, text, Answers::Delete("Forget Its Code", "Cancel"));
        let send = self.send.clone();
        self.window.ask(question, move |yes| {
            if yes {
                // Nobody listens only while the program ends.
                drop(send.send(Event::Forget(id)));
            }
        });
    }

    fn restart(&mut self, id: String, user: &str) -> Result<()> {
        let host = self
            .host(&id)
            .context("it is not on the tailnet any more")?;
        let script = ssh::script(user, host, &self.config.restart)?;
        ssh::open(&self.data.join("restart.command"), &script)?;
        info!(name = host.name, "restarting");
        self.settings.set_user(id, user.to_owned())
    }

    fn met(&mut self, host: Host, key: Result<Identity>) {
        // Both names, because only the host's own one says which Mac this is.
        let name = &match self.settings.name(&host.id) {
            Some(name) => format!("{name} ({})", host.name),
            None => host.name.clone(),
        };
        let key = match key {
            Ok(key) => key,
            Err(e) => {
                self.meeting.retain(|id| *id != host.id);
                warn!("{name}: {e:#}");
                let title = format!("{name} does not answer");
                let text = "Check that it is switched on and on your network, and that you are on its list of people who \
                            can connect. Then try again.";
                let details = format!("{e:#}");
                let question = Question {
                    // A Mac that is off is nothing wrong here.
                    wrong: false,
                    ..Question::problem(&title, text, &details)
                };
                return self.window.ask(question, |_| {});
            }
        };
        match self.known.key(&host.id) {
            Some(known) if known == key => {
                self.meeting.retain(|id| *id != host.id);
                self.start(host, key);
            }
            Some(_) => {
                self.meeting.retain(|id| *id != host.id);
                warn!(name, "the host has another key than before");
                let title = format!("This may not be {name}");
                let text = "Its code is not the one from last time, so Porthole did not connect.\n\nIf you have set it up \
                            again, choose Forget Its Code… in its ⋯ menu and compare the new one. If not, do not connect.";
                let question = Question {
                    wrong: true,
                    ..Question::new(&title, text, Answers::Ok)
                };
                self.window.ask(question, |_| {});
            }
            None => {
                let owner = match &host.owner {
                    Some(owner) => format!("This Mac belongs to {owner}, not to you.\n\n"),
                    None => String::new(),
                };
                let text = format!(
                    "{owner}On {name}, open Porthole → Settings → This Mac. Its code must be the same as this one:"
                );
                let then = format!("Then log in with your macOS password for {name}.");
                let title = format!("Is this {name}?");
                let code = key.code().to_string();
                let question = Question {
                    code: Some((&code, &then)),
                    ..Question::new(&title, &text, Answers::Careful("Codes Match", "Cancel"))
                };
                let send = self.send.clone();
                let answer = move |yes| drop(send.send(Event::Answered(host, key, yes)));
                self.window.ask(question, answer);
            }
        }
    }

    fn start(&mut self, host: Host, key: Identity) {
        info!(name = host.name, "connecting");
        let name = Name::new(self.name(&host).to_owned());
        let own = env::var("USER").unwrap_or_default();
        let user = self.settings.user(&host.id).unwrap_or(&own).to_owned();
        let getter = CodeGetter {
            host: host.clone(),
            program: self.config.new_code.clone(),
            folder: self.data.clone(),
        };
        let Host { id, address, .. } = host;
        let remember = {
            let (send, id) = (self.send.clone(), id.clone());
            // Nobody listens only while the program ends.
            move |user| drop(send.send(Event::User(id.clone(), user)))
        };
        let tailnet = self.config.tailnet.clone();
        let target = Target {
            name,
            address,
            key,
            codes: Codes {
                getter,
                user,
                remember: Box::new(remember),
            },
            tailnet,
        };
        let size = self.config.window.into();
        let transport = self.config.transport.clone();
        let shares_clipboard = self.shares_clipboard.subscribe();
        match Session::open(target, &self.keys, transport, size, shares_clipboard) {
            Ok((session, run)) => {
                self.sessions.insert(id.clone(), session);
                self.running.spawn(async move { (id, run.await) });
            }
            Err(e) => self.tell("The window did not open", TRY_AGAIN, &e),
        }
    }

    fn ended(&mut self, (id, result): (String, Result<()>)) {
        debug!(id, "a session window was closed");
        self.sessions.remove(&id);
        if let Err(e) = result {
            let name = self.host(&id).map_or("a Mac", |host| self.name(host));
            let title = format!("The window of {name} closed");
            self.tell(
                &title,
                "Something on this Mac went wrong. Connect again.",
                &e,
            );
        }
        self.show();
        self.install_by_itself();
    }

    /// Whether the app checks for updates, and installs them, by itself. Management software may decide.
    fn update_switches(&self) -> (Switch, Switch) {
        let config = &self.config.updates;
        let forced = |key| preferences::forced(&config.identifier, key);
        (
            Switch::new(
                self.settings.check_updates(),
                forced(updates::MANAGED_CHECK),
                true,
            ),
            Switch::new(
                self.settings.install_updates(),
                forced(updates::MANAGED_INSTALL),
                false,
            ),
        )
    }

    /// Whether this copy can update itself, and whether an update is waiting or due.
    fn start_updates(&mut self) {
        let app = match this_mac::app() {
            Ok(app) => app,
            Err(e) => return self.updated(State::Unsupported(format!("{e:#}."))),
        };
        let check = self.update_switches().0.on;
        let (config, trust, folder) = (
            self.config.updates.clone(),
            self.trust.clone(),
            self.downloads.clone(),
        );
        let send = self.send.clone();
        tokio::spawn(async move {
            // Nobody listens only while the program ends.
            let progress = |state| drop(send.send(Event::Updated(state)));
            let state = updates::start(&config, &trust, &folder, &app, check, progress).await;
            let _ = send.send(Event::Updated(state));
        });
    }

    /// Asks GitHub, if the user wants that now or it is time.
    fn check_for_updates(&mut self, now: bool) {
        let can = matches!(
            self.update,
            State::Idle | State::UpToDate(_) | State::NoReleases(_) | State::Failed(_)
        );
        let due = updates::is_due(&self.config.updates, &self.downloads, SystemTime::now());
        if !can || !(now || self.update_switches().0.on && due) {
            return self.show_settings();
        }
        let (config, trust, folder) = (
            self.config.updates.clone(),
            self.trust.clone(),
            self.downloads.clone(),
        );
        let send = self.send.clone();
        tokio::spawn(async move {
            // Nobody listens only while the program ends.
            let progress = |state| drop(send.send(Event::Updated(state)));
            let state = updates::look(&config, &trust, &folder, updates::running(), progress).await;
            let _ = send.send(Event::Updated(state));
        });
        self.updated(State::Checking);
    }

    fn updated(&mut self, state: State) {
        if !matches!(state, State::Checking | State::Downloading(_)) {
            info!("updates: {state:?}");
        }
        self.update = state;
        self.signal_updates();
        self.show_settings();
        self.install_by_itself();
    }

    /// In the menu and on the Dock icon. Also for an update of the service, which only the user starts.
    fn signal_updates(&self) {
        app::set_update_item(&self.update.menu_item());
        let service = self
            .this_mac
            .as_ref()
            .is_some_and(|it| it.update().is_some());
        let badge = self.update.ready().is_some() || service;
        app::set_badge(badge.then_some("1"));
    }

    /// Installs a ready update if the user wants that, nobody would lose a window, and no password is needed.
    fn install_by_itself(&mut self) {
        let Some(version) = self.update.ready() else {
            return;
        };
        let wanted = self.update_switches().1.on;
        let can_swap = this_mac::app().is_ok_and(|app| updates::way(&app) == Ok(Way::Swap));
        // The service needs the password, and somebody may be connected.
        let needs_nothing = can_swap && self.looked && self.service_update().is_none();
        if wanted && self.sessions.is_empty() && needs_nothing {
            info!(%version, "installing by itself");
            self.install(version);
        }
    }

    /// What updates this Mac's service together with the app. `None` if it has no service.
    fn service_update(&self) -> Option<Change> {
        self.this_mac.as_ref().and_then(ThisMac::update_with_app)
    }

    /// From the app's menu or the menu bar: install a ready update, or look for one.
    fn choose_update(&mut self) {
        self.pane = UPDATES;
        self.open_settings();
        match self.update.ready() {
            Some(version) => self.ask_to_install(version),
            None => self.check_for_updates(true),
        }
    }

    fn ask_to_install(&self, version: Version) {
        if self.sessions.is_empty() {
            // Nobody listens only while the program ends.
            return drop(self.send.send(Event::Install(version)));
        }
        let text = if self.service_update().is_some() {
            "Your windows to other Macs close, and Porthole opens again. Whoever is connected to this Mac is cut off for a \
             few seconds."
        } else {
            "Your windows to other Macs close, and Porthole opens again."
        };
        let answers = Answers::Usual("Update and Relaunch", "Cancel");
        let send = self.send.clone();
        let answer = move |yes| {
            if yes {
                // Nobody listens only while the program ends.
                drop(send.send(Event::Install(version)));
            }
        };
        let title = format!("Update to Porthole {version} now?");
        self.settings_window
            .ask(Question::new(&title, text, answers), answer);
    }

    fn install(&mut self, version: Version) {
        if self.update.ready() != Some(version) {
            return;
        }
        let app = match this_mac::app() {
            Ok(app) => app,
            Err(e) => {
                return self.tell_in_settings(
                    "Porthole could not be updated",
                    "Choose Check Now in Settings → Updates to try again.",
                    &e,
                );
            }
        };
        let way = match updates::way(&app) {
            Ok(way) => way,
            Err(why) => return self.updated(State::Unsupported(why)),
        };
        let (trust, send) = (self.trust.clone(), self.send.clone());
        let staged = updates::staged(&self.config.updates, &self.downloads, version);
        let service = self.service_update();
        tokio::spawn(async move {
            let result = install(way, &trust, &staged, &app, version, service).await;
            // Nobody listens only while the program ends.
            let _ = send.send(Event::Installed(version, result));
        });
        self.updated(State::Installing(version));
    }

    /// Returns whether to go on.
    fn installed(&mut self, version: Version, result: Result<bool>) -> bool {
        match result {
            Ok(true) => match this_mac::app().and_then(|app| updates::relaunch(&app)) {
                Ok(()) => {
                    info!(%version, "updated, starting again");
                    return false;
                }
                Err(e) => {
                    // The check that found it was the last.
                    let checked = updates::checked(&self.downloads).unwrap_or_else(SystemTime::now);
                    self.updated(State::UpToDate(checked));
                    self.tell_in_settings("Porthole is updated", "Quit it, and open it again.", &e);
                }
            },
            // They did not want to give the password.
            Ok(false) => self.updated(State::Ready(version)),
            Err(e) => {
                self.updated(State::Failed(Failure::Update));
                // The service may have the new version already.
                self.look_at_this_mac();
                self.tell_in_settings(
                    "Porthole could not be updated",
                    "Choose Check Now in Settings → Updates to try again.",
                    &e,
                );
            }
        }
        true
    }

    fn show(&mut self) {
        self.window.show(self.contents());
        self.show_menu_bar();
    }

    fn bring_back(&mut self) {
        self.window_open = true;
        self.window.bring_back();
        self.look_around();
    }

    fn show_menu_bar(&mut self) {
        let macs = match self.contents() {
            Contents::Items(items) => Ok(items
                .into_iter()
                .map(|item| Mac {
                    id: item.id,
                    name: item.name,
                    standing: item.standing,
                    known: item.known,
                })
                .collect()),
            Contents::Message { .. } => Err(why_no_macs(self.found.as_ref())),
        };
        let this_mac = self
            .config
            .this_mac
            .status()
            .map(|status| (status.phase, status.visitor));
        let state = menu_bar::State {
            update: self.update.ready().map(|version| version.to_string()),
            macs,
            this_mac,
        };
        let menu = menu_bar::build(&state);
        self.menu_bar.show(menu.look, menu.lines);
    }

    /// Turns on Open at login at the first start that macOS accepts, which may be the first from Applications. After that only
    /// the user changes it.
    fn offer_login(&mut self) {
        if self.settings.login_offered() {
            return;
        }
        self.open_at_login(true);
        if !self.login_refused
            && let Err(e) = self.settings.set_login_offered()
        {
            warn!("{e:#}");
        }
    }

    fn open_at_login(&mut self, on: bool) {
        self.login_refused = match login_item::set(on) {
            Ok(()) => false,
            Err(e) => {
                warn!("Open at login: {e:#}");
                true
            }
        };
    }

    fn contents(&self) -> Contents {
        let can_set_up = self.this_mac.as_ref().is_some_and(|it| !it.is_on());
        let tailnet = match &self.found {
            Some(Ok(Some(tailnet))) if !tailnet.hosts.is_empty() => tailnet,
            found => {
                // Whoever only has Taillight can't open it.
                let has_tailscale = self.config.tailnet.tailscale.iter().any(|it| it.exists());
                return no_macs(found.as_ref(), can_set_up, has_tailscale);
            }
        };
        let items = tailnet.hosts.iter().map(|host| {
            let known = self.known.key(&host.id).is_some();
            let standing = if self.sessions.contains_key(&host.id) {
                Standing::Open
            } else if self.meeting.contains(&host.id) {
                Standing::Connecting
            } else if !host.online {
                Standing::Offline
            } else if known {
                Standing::Ready
            } else {
                Standing::New
            };
            Item {
                id: host.id.clone(),
                name: self.name(host).to_owned(),
                real_name: self.settings.name(&host.id).map(|_| host.name.clone()),
                standing,
                known,
            }
        });
        Contents::Items(items.collect())
    }
}

/// Why the list shows no Mac, from what Tailscale said: nothing yet, an error, nothing because it is not connected, or no
/// Mac that runs Porthole. `has_tailscale` says whether Tailscale's own app is there to be opened.
fn no_macs(
    found: Option<&Result<Option<Tailnet>>>,
    can_set_up: bool,
    has_tailscale: bool,
) -> Contents {
    // Whoever opens the app on the Mac that they want to reach looks for this.
    let set_up = (SET_UP, "Let Others Connect to This Mac…");
    let set_up = if can_set_up { &[set_up][..] } else { &[] };
    match found {
        None => message(None, "Looking for your Macs…", "", "", &[], false),
        Some(Err(e)) => {
            let app = if cfg!(feature = "taillight") {
                "The Tailscale app or Taillight"
            } else {
                "The Tailscale app"
            };
            message(
                Some(false),
                "Porthole can’t find your Macs",
                &format!(
                    "{app} does not answer. Check that it is running. Porthole keeps looking."
                ),
                &format!("{e:#}"),
                set_up,
                false,
            )
        }
        Some(Ok(None)) => {
            let next = if has_tailscale {
                "Connect it, and they appear here by themselves."
            } else if cfg!(feature = "taillight") {
                "Connect the Tailscale app or Taillight on this Mac, or install one of them."
            } else {
                "Connect the Tailscale app on this Mac, or install it from tailscale.com."
            };
            let text = &format!("Porthole finds your other Macs through it. {next}");
            let open = (OPEN_TAILSCALE, "Open Tailscale");
            let open = if has_tailscale { &[open][..] } else { &[] };
            let buttons = [open, set_up].concat();
            message(
                Some(false),
                "Tailscale isn’t connected",
                text,
                "",
                &buttons,
                has_tailscale,
            )
        }
        Some(Ok(Some(tailnet))) => {
            let mut text = "On the Mac you want to reach, open Porthole, choose Settings → This Mac, and allow \
                            connections. It then appears here by itself."
                .to_owned();
            if !tailnet.others.is_empty() {
                let names = tailnet.others.join(", ");
                text += &format!("\n\nYour Macs without Porthole: {names}.");
            }
            message(
                Some(true),
                "Set up your first Mac",
                &text,
                "",
                set_up,
                false,
            )
        }
    }
}

/// The same for the menu, which has less room.
fn why_no_macs(found: Option<&Result<Option<Tailnet>>>) -> NoMacs {
    let (title, detail) = match found {
        None => ("Looking for your Macs…", None),
        Some(Err(_)) => (
            "Porthole can’t find your Macs",
            Some("Open Porthole to see why"),
        ),
        Some(Ok(None)) => (
            "Tailscale isn’t connected",
            Some("Porthole finds your Macs through it"),
        ),
        Some(Ok(Some(_))) => ("No Macs yet", Some("Open Porthole to set up the first one")),
    };
    NoMacs {
        title,
        detail,
        wrong: matches!(found, Some(Err(_))),
    }
}

/// What the list shows instead of Macs. See [`Contents::Message`].
fn message(
    porthole: Option<bool>,
    title: &str,
    text: &str,
    details: &str,
    buttons: &[(Id, &str)],
    usual: bool,
) -> Contents {
    Contents::Message {
        porthole,
        title: title.to_owned(),
        text: text.to_owned(),
        details: details.to_owned(),
        buttons: buttons
            .iter()
            .map(|&(id, title)| (id, title.to_owned()))
            .collect(),
        usual,
    }
}

/// Puts the checked app of `version` in the place of `app`, and before that updates the service with it, if this Mac has one.
/// So there is one password for both, and nothing changes without it. Returns whether the user went through with it.
async fn install(
    way: Way,
    trust: &Trust,
    staged: &Path,
    app: &Path,
    version: Version,
    service: Option<Change>,
) -> Result<bool> {
    let service = match service {
        Some(change) => Some(change.root_command(staged).await?),
        None => None,
    };
    let prompt = if service.is_some() {
        format!(
            "Porthole wants to update itself and its service to version {version}. Whoever is connected to this Mac is cut \
             off for a few seconds."
        )
    } else {
        format!("Porthole wants to update itself to version {version}.")
    };
    let command = match way {
        Way::Swap => service,
        Way::AsRoot => {
            let app = updates::root_command(trust, staged, app, version)?;
            Some(match service {
                Some(service) => updates::one_after_the_other(&service, &app),
                None => app,
            })
        }
    };
    if let Some(command) = command
        && crate::admin::as_root(&command, &prompt).await?.is_none()
    {
        return Ok(false);
    }
    if way == Way::Swap {
        updates::swap(trust, staged, app, version).await?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(contents: Contents) -> (Option<bool>, String, String, String, Vec<isize>, bool) {
        let Contents::Message {
            porthole,
            title,
            text,
            details,
            buttons,
            usual,
        } = contents
        else {
            panic!("a message, not Macs: {contents:?}");
        };
        (
            porthole,
            title,
            text,
            details,
            buttons.into_iter().map(|(id, _)| id).collect(),
            usual,
        )
    }

    #[test]
    fn an_error_from_tailscale_is_only_for_copying() {
        let e = anyhow::anyhow!("Tailscale: /usr/local/bin/tailscale: No such file or directory");
        let (porthole, title, text, details, buttons, usual) =
            parts(no_macs(Some(&Err(e)), true, true));
        assert_eq!(porthole, Some(false));
        assert_eq!(title, "Porthole can’t find your Macs");
        assert!(!text.contains("/usr/local"), "{text}");
        assert_eq!(
            details,
            "Tailscale: /usr/local/bin/tailscale: No such file or directory"
        );
        assert_eq!(buttons, [SET_UP]);
        assert!(!usual);
    }

    #[test]
    fn opening_tailscale_is_the_usual_answer_when_it_is_not_connected() {
        let (_, title, text, details, buttons, usual) =
            parts(no_macs(Some(&Ok(None)), false, true));
        assert!(text.contains("Connect it"), "{text}");
        assert_eq!(title, "Tailscale isn’t connected");
        assert!(details.is_empty());
        assert_eq!(buttons, [OPEN_TAILSCALE]);
        assert!(usual);
    }

    #[test]
    fn a_missing_tailscale_is_not_offered() {
        let (_, _, text, _, buttons, usual) = parts(no_macs(Some(&Ok(None)), true, false));
        assert!(text.contains("install"), "{text}");
        assert_eq!(buttons, [SET_UP]);
        assert!(!usual);
    }

    #[test]
    fn the_first_mac_to_set_up_names_the_others() {
        let tailnet = Tailnet {
            others: vec!["mini".to_owned(), "studio".to_owned()],
            ..Tailnet::default()
        };
        let (porthole, title, text, ..) = parts(no_macs(Some(&Ok(Some(tailnet))), false, true));
        assert_eq!(porthole, Some(true));
        assert_eq!(title, "Set up your first Mac");
        assert!(
            text.ends_with("Your Macs without Porthole: mini, studio."),
            "{text}"
        );
    }

    #[test]
    fn nothing_to_press_while_looking() {
        let (porthole, title, .., buttons, _) = parts(no_macs(None, true, true));
        assert_eq!((porthole, title.as_str()), (None, "Looking for your Macs…"));
        assert!(buttons.is_empty());
    }
}
