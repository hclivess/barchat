//! The window (egui): a login screen, then contacts on the left (friends with presence, friend
//! requests, channels, private chats), conversations as tabs in the middle, the channel's members on
//! the right. Port of `barchat/gui.py`, plus the tray, notifications and sounds.
//!
//! `App::draw` holds the whole interface and takes a plain `egui::Ui`, so the self-test and the GUI
//! tests drive the real interface with a bare `egui::Context`, with no window.

use crate::client::{
    Session, Settings, TlsMode, CLIENT_NAME, DEFAULT_HOST, DEFAULT_PORT, FALLBACK_STATUS_CLIENT_NAME, STATUS_CLIENT_NAME,
};
use crate::desktop::{self, Presence, Sound, Tray, TrayAction};
use crate::protocol::{clean_text, password_hash};
use crate::state::{Kind, Line};
use crate::store::Store;
use eframe::egui::{self, Color32, RichText};
use serde_json::{Map, Value};
use std::sync::Arc;

pub const REPO_URL: &str = "https://github.com/hclivess/barchat";

pub fn presence_color(p: &str) -> Color32 {
    match p {
        "online" => Color32::from_rgb(0x1a, 0x8f, 0x1a),
        "away" => Color32::from_rgb(0xc0, 0x8a, 0x00),
        "in battle room" => Color32::from_rgb(0x2a, 0x6f, 0xc0),
        "playing" => Color32::from_rgb(0xb0, 0x2a, 0x2a),
        _ => Color32::from_rgb(0x88, 0x88, 0x88),
    }
}

const PRESENCE_ORDER: [&str; 6] = ["playing", "in battle room", "online", "away", "logged in", "offline"];
const SERVER: &str = "server";
/// The server's bot: it answers $commands in private messages (teiserver coordinator_server.ex).
const COORDINATOR: &str = "Coordinator";
const HELP: &str = "barchat commands: /join <channel>, /leave, /me <action>, /help
server commands go to the Coordinator: type $help for its list (a line starting with $ goes to it as a private message, and its answer opens in its tab)
commands starting with ! are for the autohosts in battle rooms, which barchat doesn't join
in the server tab, a line is sent to the server as it is (protocol commands)";

/// The login form. The password lives here only until "Log in" turns it into the protocol hash.
struct Login {
    user: String,
    password: String,
    remember: bool,
    remembered_hash: Option<String>,
    /// log in by itself on the first frame (a remembered login at startup, the option on)
    auto: bool,
    host: String,
    port: String,
    tls: TlsMode,
    message: String,
    focus_done: bool,
}

/// What the outside world gets told; the self-test and GUI tests pass `quiet` to switch it off.
pub struct Hooks {
    pub desktop: bool,
}

struct Chat {
    session: Session,
    tabs: Vec<String>,
    current: String,
    inputs: std::collections::HashMap<String, String>,
    join_open: bool,
    join_text: String,
    pm_open: bool,
    pm_text: String,
    friend_open: bool,
    friend_text: String,
    error: Option<String>,
    /// channels the user just asked to join: their tab comes to the front when the server says yes
    /// (a rejoin after a reconnect leaves the open tab alone)
    joining: Vec<String>,
    /// friends whose status changes (logged in, battle room, playing, offline) come as notifications
    watch: std::collections::BTreeSet<String>,
    watch_dirty: bool,
    /// Options > Show only online players, copied from the settings each frame
    online_only: bool,
}

enum Screen {
    Login(Login),
    Chat(Box<Chat>),
}

pub struct App {
    store: Store,
    cfg: Map<String, Value>,
    screen: Screen,
    hooks: Hooks,
    pub tray: Option<Tray>,
    about_open: bool,
    flood_open: bool,
    quit: bool,
    title: String,
    /// last window-focus state; notifications only when the window is not in front or the
    /// conversation is not the one open
    focused: bool,
}

impl App {
    pub fn new(store: Store, hooks: Hooks) -> App {
        let cfg = store.load_config();
        let mut login = App::login_form(&store, &cfg, String::new());
        // only at startup: after a log out or a failed login the form waits for the user
        login.auto = login.remembered_hash.is_some() && cfg.get("auto_login").and_then(Value::as_bool).unwrap_or(true);
        App { store, cfg, screen: Screen::Login(login), hooks, tray: None, about_open: false, flood_open: false, quit: false, title: String::new(), focused: true }
    }

    fn login_form(store: &Store, cfg: &Map<String, Value>, message: String) -> Login {
        let remembered = store.recall();
        let s = |k: &str| cfg.get(k).and_then(Value::as_str).map(str::to_string);
        Login {
            user: remembered.as_ref().map(|r| r.0.clone()).or_else(|| s("username")).unwrap_or_default(),
            password: String::new(),
            remember: remembered.is_some() || s("username").is_some_and(|u| !u.is_empty()),
            auto: false,
            remembered_hash: remembered.map(|r| r.1),
            host: s("host").unwrap_or_else(|| DEFAULT_HOST.into()),
            port: cfg.get("port").and_then(Value::as_u64).unwrap_or(DEFAULT_PORT as u64).to_string(),
            tls: TlsMode::parse(&s("tls").unwrap_or_default()),
            message,
            focus_done: false,
        }
    }

    pub fn muted(&self) -> bool {
        self.cfg.get("mute").and_then(Value::as_bool).unwrap_or(false)
    }

    /// the window's X minimises to the tray (default) instead of quitting
    pub fn to_tray(&self) -> bool {
        self.cfg.get("to_tray").and_then(Value::as_bool).unwrap_or(true)
    }

    /// friends' status changes written into the chat
    pub fn status_lines(&self) -> bool {
        self.cfg.get("status_lines").and_then(Value::as_bool).unwrap_or(true)
    }

    /// a tray notification for every friend's status change, not only the friends picked one by one
    pub fn status_notify_all(&self) -> bool {
        self.cfg.get("status_notify_all").and_then(Value::as_bool).unwrap_or(false)
    }

    /// log in at startup with the remembered login, without pressing Log in
    /// the send queue's rate: (commands a minute, burst), below the server's limit
    pub fn send_rate(&self) -> (f64, f64) {
        let f = |k: &str, d: f64| self.cfg.get(k).and_then(Value::as_f64).unwrap_or(d);
        crate::client::clamp_rate(f("send_per_min", crate::client::SEND_PER_MIN), f("send_burst", crate::client::SEND_BURST))
    }

    /// don't log in while BAR runs (its lobby is logged in to the same account)
    pub fn wait_for_bar(&self) -> bool {
        self.cfg.get("wait_for_bar").and_then(Value::as_bool).unwrap_or(true)
    }

    /// log in under a name teiserver sends every player's status to (see client::STATUS_CLIENT_NAME)
    /// the contact lists leave out offline friends and private chats (see `ChatState::hidden_offline`)
    pub fn online_only(&self) -> bool {
        self.cfg.get("online_only").and_then(Value::as_bool).unwrap_or(false)
    }

    pub fn all_statuses(&self) -> bool {
        self.cfg.get("all_statuses").and_then(Value::as_bool).unwrap_or(true)
    }

    pub fn auto_login(&self) -> bool {
        self.cfg.get("auto_login").and_then(Value::as_bool).unwrap_or(true)
    }

    pub fn notifications(&self) -> bool {
        self.cfg.get("notify").and_then(Value::as_bool).unwrap_or(true)
    }

    fn set_option(&mut self, key: &str, v: bool) {
        self.cfg.insert(key.into(), Value::Bool(v));
        let _ = self.store.save_config(&self.cfg);
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    pub fn session(&self) -> Option<&Session> {
        match &self.screen {
            Screen::Chat(c) => Some(&c.session),
            _ => None,
        }
    }

    pub fn session_mut(&mut self) -> Option<&mut Session> {
        match &mut self.screen {
            Screen::Chat(c) => Some(&mut c.session),
            _ => None,
        }
    }

    pub fn current_tab(&self) -> Option<&str> {
        match &self.screen {
            Screen::Chat(c) => Some(&c.current),
            _ => None,
        }
    }

    pub fn tabs(&self) -> Vec<String> {
        match &self.screen {
            Screen::Chat(c) => c.tabs.clone(),
            _ => Vec::new(),
        }
    }

    pub fn window_title(&self) -> &str {
        &self.title
    }

    pub fn presence(&self) -> Presence {
        match self.session() {
            Some(s) if s.state.logged_in && s.state.my_away => Presence::Away,
            Some(s) if s.state.logged_in => Presence::Online,
            _ => Presence::Offline,
        }
    }

    /// Fill the login form (the GUI tests and the demo recorder use it).
    pub fn fill_login(&mut self, user: &str, password: &str, host: &str, port: u16, remember: bool) {
        if let Screen::Login(l) = &mut self.screen {
            l.user = user.into();
            l.password = password.into();
            l.host = host.into();
            l.port = port.to_string();
            l.remember = remember;
            l.tls = TlsMode::None;
        }
    }

    pub fn login_message(&self) -> Option<&str> {
        match &self.screen {
            Screen::Login(l) => Some(&l.message),
            _ => None,
        }
    }

    pub fn is_login_screen(&self) -> bool {
        matches!(self.screen, Screen::Login(_))
    }

    // ------------------------------------------------------------------ actions

    /// "Log in": hash the password at once, wipe the typed text, start the session.
    pub fn submit_login(&mut self, ctx: &egui::Context) {
        // the tests and the self-test (no desktop) never wait for a BAR on the machine running them
        let hold = (self.hooks.desktop && self.wait_for_bar()).then_some(desktop::bar_running as fn() -> bool);
        let Screen::Login(l) = &mut self.screen else { return };
        let user = l.user.trim().to_string();
        if user.is_empty() || user.contains(' ') {
            l.message = "Enter your BAR username.".into();
            return;
        }
        let pw_hash = if !l.password.is_empty() {
            password_hash(&l.password)
        } else if let Some(h) = &l.remembered_hash {
            h.clone()
        } else {
            l.message = "Enter your password.".into();
            return;
        };
        wipe(&mut l.password);
        let Ok(port) = l.port.trim().parse::<u16>() else {
            l.message = "Port must be a number.".into();
            return;
        };
        let host = l.host.trim().to_string();
        if host.is_empty() {
            l.message = "Enter the server.".into();
            return;
        }
        self.cfg.insert("username".into(), Value::String(if l.remember { user.clone() } else { String::new() }));
        self.cfg.insert("host".into(), Value::String(host.clone()));
        self.cfg.insert("port".into(), Value::from(port));
        self.cfg.insert("tls".into(), Value::String(l.tls.as_str().into()));
        let _ = self.store.save_config(&self.cfg);
        if l.remember {
            let _ = self.store.remember(&user, &pw_hash);
        } else {
            self.store.forget();
        }
        let settings = Settings { host, port, tls: l.tls, hold, ..Settings::default() };
        let install_id = self.cfg.get("install_id").and_then(Value::as_str).unwrap_or_default().to_string();
        let c = ctx.clone();
        let waker = Arc::new(move || c.request_repaint());
        let mut session = if self.all_statuses() {
            Session::with_client(settings, &user, &pw_hash, &install_id, STATUS_CLIENT_NAME, Some(waker))
                .with_fallback(FALLBACK_STATUS_CLIENT_NAME)
        } else {
            Session::with_client(settings, &user, &pw_hash, &install_id, CLIENT_NAME, Some(waker))
        };
        let (per_min, burst) = self.send_rate();
        session.conn.set_rate(per_min, burst);
        session.start();
        session.state.set_active(Some(SERVER));
        session.state.history_root = Some(self.store.dir().join("history"));
        self.screen = Screen::Chat(Box::new(Chat {
            session,
            tabs: vec![SERVER.into()],
            current: SERVER.into(),
            inputs: Default::default(),
            join_open: false,
            join_text: String::new(),
            pm_open: false,
            pm_text: String::new(),
            friend_open: false,
            friend_text: String::new(),
            error: None,
            joining: Vec::new(),
            watch: self
                .cfg
                .get("watch")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default(),
            watch_dirty: false,
            online_only: false,
        }));
    }

    pub fn logout(&mut self, message: &str) {
        if let Screen::Chat(c) = &self.screen {
            c.session.stop();
        }
        self.screen = Screen::Login(App::login_form(&self.store, &self.cfg, message.into()));
    }

    pub fn request_quit(&mut self) {
        if let Screen::Chat(c) = &self.screen {
            c.session.stop();
        }
        self.quit = true;
    }

    pub fn set_away(&mut self, away: bool) {
        if let Some(s) = self.session_mut() {
            if s.state.logged_in {
                s.set_away(away);
            }
        }
    }

    pub fn open_tab(&mut self, key: &str) {
        if let Screen::Chat(c) = &mut self.screen {
            c.open(key, true);
        }
    }

    /// Put text into a conversation's input line, as if typed (the demo recorder uses it).
    pub fn set_input(&mut self, key: &str, text: &str) {
        if let Screen::Chat(c) = &mut self.screen {
            c.inputs.insert(key.to_string(), text.to_string());
        }
    }

    /// Send what was typed into a conversation (the input line's Enter).
    pub fn send_to(&mut self, key: &str, text: &str) {
        if let Screen::Chat(c) = &mut self.screen {
            c.send(key, text);
        }
    }

    fn tray_actions(&mut self, ctx: &egui::Context) {
        let actions = self.tray.as_mut().map(|t| t.poll()).unwrap_or_default();
        for a in actions {
            match a {
                TrayAction::Show => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                TrayAction::Online => self.set_away(false),
                TrayAction::Away => self.set_away(true),
                TrayAction::ToggleMute => {
                    let m = !self.muted();
                    self.set_option("mute", m);
                }
                TrayAction::Logout => self.logout(""),
                TrayAction::Quit => self.request_quit(),
            }
        }
    }

    /// Everything that is not drawing: the session's news, alerts, the tray, the title.
    pub fn tick(&mut self, ctx: &egui::Context) {
        self.focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        if let Screen::Login(l) = &mut self.screen {
            if std::mem::take(&mut l.auto) {
                self.submit_login(ctx);
            }
        }
        if crate::single::take_show() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        self.tray_actions(ctx);
        let (muted, notify_on, focused, desktop) = (self.muted(), self.notifications(), self.focused, self.hooks.desktop);
        let (status_lines, status_all) = (self.status_lines(), self.status_notify_all());
        let online_only = self.online_only();
        let mut back_to_login: Option<String> = None;
        if let Screen::Chat(c) = &mut self.screen {
            c.session.state.status_lines = status_lines;
            c.online_only = online_only;
            let changed = c.session.pump();
            for k in &changed {
                if let Some(name) = k.strip_prefix("chan:") {
                    if c.session.state.channels.contains_key(name) {
                        let asked = c.joining.iter().any(|j| j == name);
                        c.joining.retain(|j| j != name);
                        c.open(&format!("#{name}"), asked);
                    }
                } else if let Some(name) = k.strip_prefix("pm:") {
                    c.open(&format!("@{name}"), false);
                }
            }
            // a channel we left or were refused: close its tab
            c.tabs.retain(|t| !t.starts_with('#') || c.session.state.channels.contains_key(&t[1..]));
            if !c.tabs.contains(&c.current) {
                c.current = SERVER.into();
                c.session.state.set_active(Some(SERVER));
            }
            for a in std::mem::take(&mut c.session.state.alerts) {
                if focused && c.current == a.key {
                    continue; // the user is looking at it
                }
                if desktop {
                    if notify_on {
                        desktop::notify(&a.title, &a.body);
                    }
                    if !muted {
                        desktop::play(match a.key.chars().next() {
                            Some('@') => Sound::Pm,
                            Some('#') => Sound::Mention,
                            _ => Sound::FriendRequest,
                        });
                    }
                    if !focused {
                        ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
                    }
                }
            }
            for (n, what) in std::mem::take(&mut c.session.state.status_events) {
                if desktop && (status_all || c.watch.contains(&n)) {
                    desktop::notify(&n, &format!("{n} {what}"));
                    if !muted {
                        desktop::play(Sound::for_status(&what));
                    }
                }
            }
            if c.watch_dirty {
                c.watch_dirty = false;
                let list = c.watch.iter().cloned().map(Value::String).collect();
                self.cfg.insert("watch".into(), Value::Array(list));
                let _ = self.store.save_config(&self.cfg);
            }
            let st = &c.session.state;
            if let Some(why) = &st.denied {
                if !st.logged_in && !c.session.conn.is_alive() {
                    back_to_login = Some(format!("Login failed: {why}"));
                }
            } else if c.session.conn.replaced() && !c.session.conn.is_alive() {
                back_to_login = Some("This account logged in somewhere else, so the server logged barchat out (one login per account).".into());
            }
        }
        if let Some(m) = back_to_login {
            self.logout(&m);
        }
        let title = match self.session() {
            Some(s) => {
                let total: u32 = s.state.unread.values().sum();
                let mut t = CLIENT_NAME.to_string();
                if total > 0 {
                    t += &format!(" ({total})");
                }
                if let Some(me) = &s.state.me {
                    t += &format!(" - {me}");
                }
                t
            }
            None => CLIENT_NAME.to_string(),
        };
        if title != self.title {
            if self.hooks.desktop {
                ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            }
            self.title = title;
        }
        let presence = self.presence();
        let muted = self.muted();
        let tip = match self.session() {
            Some(s) => format!("barchat - {} ({})", presence.label(), s.status),
            None => "barchat - offline".to_string(),
        };
        if let Some(t) = &mut self.tray {
            t.set(presence, muted, &tip);
        }
    }

    // ------------------------------------------------------------------ drawing

    pub fn draw(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                let (text, p) = match self.session() {
                    // the session's status line says "online as ..."; an away flag set since says away
                    Some(s) if s.state.my_away && s.status.starts_with("online") => (s.status.replacen("online", "away", 1), self.presence()),
                    Some(s) => (s.status.clone(), self.presence()),
                    None => ("not logged in".to_string(), Presence::Offline),
                };
                dot(ui, presence_color(p.label()));
                ui.label(text);
                let queued = self.session().map_or(0, |s| s.conn.queued());
                if queued > 0 {
                    ui.weak(format!("({queued} waiting to send, flood protection)"));
                }
                if let Some(s) = self.session().filter(|s| s.conn.holding()) {
                    if ui
                        .button("Log in now")
                        .on_hover_text("BAR's lobby is logged in to this account: the server allows one login per account, so this logs BAR out")
                        .clicked()
                    {
                        s.conn.connect_now();
                    }
                }
                if self.muted() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.weak("sounds muted"));
                }
            });
        });
        let store = self.store.clone();
        match &mut self.screen {
            Screen::Login(l) => {
                let mut submit = false;
                let mut forget = false;
                egui::CentralPanel::default_margins().show(ui, |ui| login_ui(ui, l, &mut submit, &mut forget));
                if forget {
                    store.forget();
                    if let Screen::Login(l) = &mut self.screen {
                        l.remembered_hash = None;
                        l.remember = false;
                        l.message = "Saved login removed.".into();
                    }
                    self.cfg.insert("username".into(), Value::String(String::new()));
                    let _ = self.store.save_config(&self.cfg);
                }
                if submit {
                    self.submit_login(&ctx);
                }
            }
            Screen::Chat(c) => c.draw(ui),
        }
        if self.flood_open {
            let mut open = true;
            let (mut per_min, mut burst) = self.send_rate();
            let mut changed = false;
            egui::Window::new("Flood protection").open(&mut open).collapsible(false).resizable(false).show(&ctx, |ui| {
                ui.label("Everything barchat sends waits in a queue and goes out at this pace.");
                ui.label(format!(
                    "The server disconnects a connection that sends more than {} commands a minute.",
                    crate::client::SERVER_PER_MIN
                ));
                egui::Grid::new("flood").num_columns(2).show(ui, |ui| {
                    ui.label("Commands a minute");
                    changed |= ui.add(egui::Slider::new(&mut per_min, 1.0..=crate::client::SERVER_PER_MIN - 1.0).integer()).changed();
                    ui.end_row();
                    ui.label("Burst (sent at once)");
                    changed |= ui.add(egui::Slider::new(&mut burst, 1.0..=per_min.max(1.0)).integer()).changed();
                    ui.end_row();
                });
                if ui.button("Defaults").clicked() {
                    (per_min, burst) = (crate::client::SEND_PER_MIN, crate::client::SEND_BURST);
                    changed = true;
                }
            });
            if changed {
                let (p, b) = crate::client::clamp_rate(per_min, burst);
                self.cfg.insert("send_per_min".into(), Value::from(p));
                self.cfg.insert("send_burst".into(), Value::from(b));
                let _ = self.store.save_config(&self.cfg);
                if let Some(s) = self.session() {
                    s.conn.set_rate(p, b);
                }
            }
            self.flood_open = open;
        }
        if self.about_open {
            let mut open = true;
            egui::Window::new("About barchat").open(&mut open).collapsible(false).resizable(false).show(&ctx, |ui| {
                ui.heading(CLIENT_NAME);
                ui.label("Chat for the Beyond All Reason lobby: friends with presence, channels and private messages.");
                ui.label("Your password is turned into the protocol hash at once and never stored.");
                if ui.link(REPO_URL).on_hover_text(REPO_URL).clicked() {
                    desktop::open_url(REPO_URL);
                }
                ui.label("MIT licence.");
            });
            self.about_open = open;
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            let logged_in = self.session().is_some_and(|s| s.state.logged_in);
            let in_chat = self.session().is_some();
            ui.menu_button("File", |ui| {
                if ui.add_enabled(in_chat, egui::Button::new("Log out")).clicked() {
                    self.logout("");
                }
                if ui.button("Quit").clicked() {
                    self.request_quit();
                }
            });
            ui.menu_button("Chat", |ui| {
                if let Screen::Chat(c) = &mut self.screen {
                    if ui.add_enabled(logged_in, egui::Button::new("Join channel...")).clicked() {
                        c.session.send("CHANNELS");
                        c.join_open = true;
                    }
                    if ui.add_enabled(logged_in, egui::Button::new("Message user...")).clicked() {
                        c.pm_open = true;
                    }
                    if ui.add_enabled(logged_in, egui::Button::new("Add friend...")).clicked() {
                        c.friend_open = true;
                    }
                    let closable = c.current != SERVER;
                    if ui.add_enabled(closable, egui::Button::new("Close tab")).clicked() {
                        let cur = c.current.clone();
                        c.close(&cur);
                    }
                    ui.separator();
                }
                let mut away = self.session().is_some_and(|s| s.state.my_away);
                if ui.add_enabled(logged_in, egui::Checkbox::new(&mut away, "Away")).changed() {
                    self.set_away(away);
                }
            });
            ui.menu_button("Options", |ui| {
                let mut n = self.notifications();
                if ui.checkbox(&mut n, "Notifications for private messages and mentions").changed() {
                    self.set_option("notify", n);
                }
                let mut m = self.muted();
                if ui.checkbox(&mut m, "Mute sounds").changed() {
                    self.set_option("mute", m);
                }
                let mut t = self.to_tray();
                if ui.checkbox(&mut t, "Minimize to tray when the window is closed").changed() {
                    self.set_option("to_tray", t);
                }
                ui.separator();
                if ui.button("Flood protection...").clicked() {
                    self.flood_open = true;
                    ui.close();
                }
                let mut al = self.auto_login();
                if ui
                    .checkbox(&mut al, "Log in automatically at startup")
                    .on_hover_text("With \"Remember me\" ticked at the last login (Windows keeps the password encrypted for your account)")
                    .changed()
                {
                    self.set_option("auto_login", al);
                }
                let mut wb = self.wait_for_bar();
                if ui
                    .checkbox(&mut wb, "Wait while BAR is running")
                    .on_hover_text(
                        "BAR's lobby logs in to the same account and the server allows one login per account:                          barchat logs in when BAR closes instead of logging BAR out (from the next login)",
                    )
                    .changed()
                {
                    self.set_option("wait_for_bar", wb);
                }
                let mut st = self.all_statuses();
                if ui
                    .checkbox(&mut st, "Receive every player's status")
                    .on_hover_text(
                        "The server sends who is playing or away only to the lobbies it knows by name (BAR's own, skylobby,                          modlobby, barchat). On, barchat logs in as \"barchat-<version>\", or as \"skylobby-barchat\" on a server that does not know barchat yet; off, as \"barchat <version>\", and players show as                          \"logged in\" because their status isn't sent (from the next login)",
                    )
                    .changed()
                {
                    self.set_option("all_statuses", st);
                }
                ui.separator();
                let mut oo = self.online_only();
                if ui
                    .checkbox(&mut oo, "Show only online players")
                    .on_hover_text("Offline friends and private chats are left out of the lists, except a chat open in view or with unread messages")
                    .changed()
                {
                    self.set_option("online_only", oo);
                }
                let mut l = self.status_lines();
                if ui.checkbox(&mut l, "Show friends' status changes in chat").changed() {
                    self.set_option("status_lines", l);
                }
                let mut a = self.status_notify_all();
                if ui
                    .checkbox(&mut a, "Notify me of every friend's status change")
                    .on_hover_text("Off: only friends you picked (right-click a friend > Notify me when their status changes)")
                    .changed()
                {
                    self.set_option("status_notify_all", a);
                }
                if ui.button("Play the sounds").clicked() && self.hooks.desktop {
                    desktop::play_all();
                }
            });
            ui.menu_button("Help", |ui| {
                if ui.button("About barchat").clicked() {
                    self.about_open = true;
                }
                if ui.button("Project page").on_hover_text(REPO_URL).clicked() {
                    desktop::open_url(REPO_URL);
                    ui.close();
                }
            });
        });
    }
}

/// Overwrite the typed password before dropping it.
fn wipe(s: &mut String) {
    // SAFETY: writing zero bytes keeps the string valid UTF-8.
    unsafe {
        for b in s.as_bytes_mut() {
            std::ptr::write_volatile(b, 0);
        }
    }
    s.clear();
}

fn dot(ui: &mut egui::Ui, color: Color32) {
    let size = ui.text_style_height(&egui::TextStyle::Body);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size * 0.8, size), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), size * 0.3, color);
}

fn login_ui(ui: &mut egui::Ui, l: &mut Login, submit: &mut bool, forget: &mut bool) {
    ui.vertical_centered(|ui| {
        ui.add_space(24.0);
        ui.heading("Beyond All Reason lobby chat");
        ui.add_space(12.0);
    });
    let width = 380.0f32.min(ui.available_width());
    let margin = ((ui.available_width() - width) / 2.0).max(0.0);
    ui.horizontal(|ui| {
        ui.add_space(margin);
        ui.vertical(|ui| {
            ui.set_width(width);
            egui::Grid::new("login").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                ui.label("Username");
                let u = ui.add(egui::TextEdit::singleline(&mut l.user).desired_width(220.0));
                ui.end_row();
                ui.label("Password");
                let p = ui.add(egui::TextEdit::singleline(&mut l.password).password(true).desired_width(220.0));
                ui.end_row();
                if !l.focus_done {
                    if l.user.is_empty() { u.request_focus() } else { p.request_focus() }
                    l.focus_done = true;
                }
                if (u.lost_focus() || p.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    *submit = true;
                }
                ui.label("Server");
                ui.add(egui::TextEdit::singleline(&mut l.host).desired_width(220.0));
                ui.end_row();
                ui.label("Port");
                ui.add(egui::TextEdit::singleline(&mut l.port).desired_width(80.0));
                ui.end_row();
                ui.label("Encryption");
                egui::ComboBox::from_id_salt("tls").selected_text(l.tls.as_str()).show_ui(ui, |ui| {
                    for m in [TlsMode::None, TlsMode::Stls, TlsMode::Tls] {
                        ui.selectable_value(&mut l.tls, m, m.as_str());
                    }
                });
                ui.end_row();
            });
            if l.remembered_hash.is_some() {
                ui.weak("(password remembered; type one to replace it)");
            }
            let label = if Store::can_remember_secret() { "Remember me" } else { "Remember me (username only on this system)" };
            ui.checkbox(&mut l.remember, label);
            ui.horizontal(|ui| {
                if ui.button("Log in").clicked() {
                    *submit = true;
                }
                if ui.button("Forget saved login").clicked() {
                    *forget = true;
                }
            });
            if !l.message.is_empty() {
                ui.colored_label(Color32::from_rgb(0xb0, 0x2a, 0x2a), &l.message);
            }
            ui.add_space(8.0);
            ui.weak(
                "The BAR server (server4) only offers the unencrypted port today, like the official client. \
                 Logging in here signs out your other session of the same account.",
            );
        });
    });
}

impl Chat {
    fn open(&mut self, key: &str, select: bool) {
        if !self.tabs.iter().any(|t| t == key) {
            self.tabs.push(key.to_string());
        }
        if select {
            self.current = key.to_string();
            self.session.state.set_active(Some(key));
        }
    }

    fn close(&mut self, key: &str) {
        if key == SERVER {
            return;
        }
        if let Some(name) = key.strip_prefix('#') {
            let _ = self.session.leave(name);
        }
        self.tabs.retain(|t| t != key);
        if self.current == key {
            self.current = SERVER.into();
            self.session.state.set_active(Some(SERVER));
        }
    }

    fn send(&mut self, key: &str, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        if text == "/help" || text == "/?" {
            for l in HELP.lines() {
                self.session.state.note(key, l);
            }
            return;
        }
        // server commands ($help, $whois ...) are the Coordinator's: a channel would only show them
        // to everyone, and the answer comes privately from the Coordinator either way
        if text.starts_with('$') && key != format!("@{COORDINATOR}") {
            self.error = self.session.pm(COORDINATOR, text).err();
            self.open(&format!("@{COORDINATOR}"), true);
            return;
        }
        if text.starts_with('!') && key.starts_with('#') {
            self.session.state.note(
                key,
                "commands starting with ! are for the autohosts of battle rooms; in a channel nobody answers them                  (the server's own commands start with $: type $help)",
            );
        }
        let r = if let Some(c) = key.strip_prefix('#') {
            if let Some(rest) = text.strip_prefix("/join ") {
                self.joining.push(rest.trim().trim_start_matches('#').to_string());
                self.session.join(rest.trim())
            } else if text == "/leave" || text == "/part" {
                self.close(key);
                Ok(())
            } else {
                self.session.say(c, text)
            }
        } else if let Some(u) = key.strip_prefix('@') {
            self.session.pm(u, text)
        } else {
            // the server tab sends raw protocol commands
            let line = clean_text(text);
            if let Some(ch) = line.strip_prefix("JOIN ").and_then(|r| r.split_whitespace().next()) {
                self.joining.push(ch.trim_start_matches('#').to_string());
            }
            self.session.send(line);
            Ok(())
        };
        self.error = r.err();
    }

    fn lines(&self, key: &str) -> &[Line] {
        let st = &self.session.state;
        if key == SERVER {
            &st.server
        } else if let Some(c) = key.strip_prefix('#') {
            st.channels.get(c).map(|c| c.lines.as_slice()).unwrap_or(&[])
        } else if let Some(u) = key.strip_prefix('@') {
            st.pms.get(u).map(|v| v.as_slice()).unwrap_or(&[])
        } else {
            &[]
        }
    }

    fn draw(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::Panel::left("contacts").resizable(true).default_size(220.0).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("contacts").show(ui, |ui| self.contacts(ui));
        });
        if let Some(name) = self.current.strip_prefix('#').map(str::to_string) {
            egui::Panel::right("members").resizable(true).default_size(170.0).show(ui, |ui| self.members(ui, &name));
        }
        egui::CentralPanel::default_margins().show(ui, |ui| self.conversation(ui));
        self.dialogs(&ctx);
    }

    fn contact_row(&mut self, ui: &mut egui::Ui, name: &str, key: &str, text: String, color: Option<Color32>, menu: impl FnOnce(&mut Self, &mut egui::Ui)) {
        let unread = self.session.state.unread.get(key).copied().unwrap_or(0);
        let label = if unread > 0 { RichText::new(format!("{text}  ({unread})")).strong() } else { RichText::new(text) };
        let r = ui
            .horizontal(|ui| {
                if let Some(c) = color {
                    dot(ui, c);
                }
                ui.add(egui::Label::new(label).sense(egui::Sense::click()).selectable(false))
            })
            .inner;
        if r.double_clicked() {
            self.open(key, true);
        }
        r.on_hover_text(name).context_menu(|ui| menu(self, ui));
    }

    fn contacts(&mut self, ui: &mut egui::Ui) {
        let st = &self.session.state;
        let mut friends: Vec<String> = st.friends.iter().cloned().collect();
        friends.sort_by_key(|n| (PRESENCE_ORDER.iter().position(|p| *p == st.presence(n)).unwrap_or(9), n.to_lowercase()));
        let online = st.friends.iter().filter(|n| st.users.contains_key(*n)).count();
        let header = format!("Friends ({online}/{} online)", st.friends.len());
        let only = self.online_only;
        friends.retain(|n| !(only && st.hidden_offline(n)));
        egui::CollapsingHeader::new(header).id_salt("friends").default_open(true).show(ui, |ui| {
            for n in friends {
                let p = self.session.state.presence(&n);
                let bell = if self.watch.contains(&n) { " (notify)" } else { "" };
                self.contact_row(ui, &n, &format!("@{n}"), format!("{n} - {p}{bell}"), Some(presence_color(p)), |c, ui| {
                    if ui.button("Message").clicked() {
                        c.open(&format!("@{n}"), true);
                    }
                    let mut w = c.watch.contains(&n);
                    if ui.checkbox(&mut w, "Notify me when their status changes").changed() {
                        if w {
                            c.watch.insert(n.clone());
                        } else {
                            c.watch.remove(&n);
                        }
                        c.watch_dirty = true;
                    }
                    if ui.button(format!("Unfriend {n}")).clicked() {
                        c.error = c.session.friend("UNFRIEND", &n).err();
                    }
                });
            }
        });
        let requests: Vec<String> = self.session.state.requests.iter().cloned().collect();
        egui::CollapsingHeader::new(format!("Friend requests ({})", requests.len())).id_salt("requests").default_open(true).show(ui, |ui| {
            for n in requests {
                ui.horizontal(|ui| {
                    ui.label(format!("{n} wants to be your friend"));
                });
                ui.horizontal(|ui| {
                    if ui.small_button("Accept").clicked() {
                        self.error = self.session.friend("ACCEPTFRIENDREQUEST", &n).err();
                    }
                    if ui.small_button("Decline").clicked() {
                        self.error = self.session.friend("DECLINEFRIENDREQUEST", &n).err();
                    }
                });
            }
        });
        let channels: Vec<String> = self.session.state.channels.keys().cloned().collect();
        egui::CollapsingHeader::new("Channels").id_salt("channels").default_open(true).show(ui, |ui| {
            for n in channels {
                self.contact_row(ui, &n, &format!("#{n}"), format!("#{n}"), None, |c, ui| {
                    if ui.button("Open").clicked() {
                        c.open(&format!("#{n}"), true);
                    }
                    if ui.button("Leave").clicked() {
                        c.close(&format!("#{n}"));
                    }
                });
            }
        });
        let pms: Vec<String> =
            self.session.state.pms.keys().filter(|n| !(only && self.session.state.hidden_offline(n))).cloned().collect();
        egui::CollapsingHeader::new("Private chats").id_salt("pms").default_open(true).show(ui, |ui| {
            for n in pms {
                let p = self.session.state.presence(&n);
                let is_friend = self.session.state.friends.contains(&n);
                self.contact_row(ui, &n, &format!("@{n}"), n.clone(), Some(presence_color(p)), |c, ui| {
                    if ui.button("Open").clicked() {
                        c.open(&format!("@{n}"), true);
                    }
                    if !is_friend && ui.button("Add friend").clicked() {
                        c.error = c.session.friend("FRIENDREQUEST", &n).err();
                        c.session.state.sys(&format!("friend request sent to {n}"));
                    }
                });
            }
        });
    }

    fn members(&mut self, ui: &mut egui::Ui, channel: &str) {
        let Some(ch) = self.session.state.channels.get(channel) else { return };
        let mut members: Vec<String> = ch.members.iter().cloned().collect();
        members.sort_by_key(|n| n.to_lowercase());
        ui.strong(format!("{} in #{channel}", members.len()));
        ui.separator();
        egui::ScrollArea::vertical().id_salt("members").show(ui, |ui| {
            for n in members {
                let p = self.session.state.presence(&n);
                let is_friend = self.session.state.friends.contains(&n);
                let me = self.session.state.me.as_deref() == Some(n.as_str());
                let r = ui
                    .horizontal(|ui| {
                        dot(ui, presence_color(p));
                        ui.add(egui::Label::new(n.as_str()).sense(egui::Sense::click()).selectable(false))
                    })
                    .inner;
                if r.double_clicked() && !me {
                    self.open(&format!("@{n}"), true);
                }
                r.context_menu(|ui| {
                    if ui.add_enabled(!me, egui::Button::new("Message")).clicked() {
                        self.open(&format!("@{n}"), true);
                    }
                    if !is_friend && !me && ui.button("Add friend").clicked() {
                        self.error = self.session.friend("FRIENDREQUEST", &n).err();
                        self.session.state.sys(&format!("friend request sent to {n}"));
                    }
                });
            }
        });
    }

    fn conversation(&mut self, ui: &mut egui::Ui) {
        // the tab strip
        let mut select: Option<String> = None;
        let mut close: Option<String> = None;
        ui.horizontal_wrapped(|ui| {
            for key in self.tabs.clone() {
                let unread = self.session.state.unread.get(&key).copied().unwrap_or(0);
                let title = if unread > 0 { format!("{key} ({unread})") } else { key.clone() };
                let r = ui.selectable_label(self.current == key, title);
                if r.clicked() {
                    select = Some(key.clone());
                }
                if r.middle_clicked() {
                    close = Some(key.clone());
                }
                if key != SERVER && ui.small_button("x").on_hover_text("close").clicked() {
                    close = Some(key.clone());
                }
                ui.add_space(6.0);
            }
        });
        if let Some(k) = select {
            self.open(&k, true);
        }
        if let Some(k) = close {
            self.close(&k);
        }
        ui.separator();
        let key = self.current.clone();
        if let Some(c) = key.strip_prefix('#').and_then(|c| self.session.state.channels.get(c)) {
            if !c.topic.is_empty() {
                ui.weak(format!("Topic: {}", c.topic));
            }
        } else if let Some(u) = key.strip_prefix('@') {
            ui.weak(format!("{u} is {}", self.session.state.presence(u)));
        }
        if let Some(e) = &self.error {
            ui.colored_label(Color32::from_rgb(0xb0, 0x2a, 0x2a), e);
        }
        // the input line at the bottom, the lines above it
        let input_h = ui.spacing().interact_size.y + 8.0;
        let mut quote: Option<String> = None;
        let lines_h = (ui.available_height() - input_h).max(40.0);
        egui::ScrollArea::vertical().id_salt(("lines", &key)).max_height(lines_h).min_scrolled_height(lines_h).stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
            let me = self.session.state.me.clone().unwrap_or_default();
            for line in self.lines(&key) {
                draw_line(ui, line, &me, &mut quote);
            }
        });
        let mut text = self.inputs.remove(&key).unwrap_or_default();
        let quoted = quote.is_some();
        if let Some(q) = quote {
            text = if text.is_empty() { format!("{q} ") } else { format!("{q} {text}") };
        }
        let hint = if key == SERVER { "raw protocol command" } else if key.starts_with('#') { "message (/me action, /join name, /leave)" } else { "private message" };
        let r = ui.add(egui::TextEdit::singleline(&mut text).hint_text(hint).desired_width(f32::INFINITY).id_salt(("input", &key)));
        if quoted {
            r.request_focus();
        }
        if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            self.send(&key, &text);
            text.clear();
            r.request_focus();
        }
        self.inputs.insert(key, text);
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if self.join_open {
            let mut open = true;
            let mut go: Option<String> = None;
            egui::Window::new("Join channel").open(&mut open).collapsible(false).default_size([320.0, 360.0]).show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let r = ui.add(egui::TextEdit::singleline(&mut self.join_text).hint_text("channel name").desired_width(200.0));
                    if ui.button("Join").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                        go = Some(self.join_text.trim().trim_start_matches('#').to_string());
                    }
                });
                ui.separator();
                let mut list: Vec<(String, i64)> = self.session.state.channel_list.iter().map(|(k, v)| (k.clone(), *v)).collect();
                list.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                egui::ScrollArea::vertical().id_salt("chanlist").show(ui, |ui| {
                    for (name, count) in list {
                        let r = ui.add(egui::Label::new(format!("#{name}  ({count})")).sense(egui::Sense::click()).selectable(false));
                        if r.clicked() {
                            self.join_text = name.clone();
                        }
                        if r.double_clicked() {
                            go = Some(name);
                        }
                    }
                });
            });
            if let Some(n) = go.filter(|n| !n.is_empty()) {
                match self.session.join(&n) {
                    Ok(()) => {
                        open = false;
                        self.join_text.clear();
                    }
                    Err(e) => self.error = Some(e),
                }
            }
            self.join_open = open;
        }
        if self.pm_open {
            let mut open = true;
            let mut go = false;
            egui::Window::new("Message user").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut self.pm_text).hint_text("username"));
                if ui.button("Open").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                    go = true;
                }
            });
            let n = self.pm_text.trim().to_string();
            if go && !n.is_empty() && !n.contains(' ') {
                self.session.state.pm_lines(&n);
                self.open(&format!("@{n}"), true);
                self.pm_text.clear();
                open = false;
            }
            self.pm_open = open;
        }
        if self.friend_open {
            let mut open = true;
            let mut go = false;
            egui::Window::new("Add friend").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
                ui.label("Send a friend request to:");
                let r = ui.add(egui::TextEdit::singleline(&mut self.friend_text).hint_text("username"));
                if ui.button("Send").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                    go = true;
                }
            });
            let n = self.friend_text.trim().to_string();
            if go && !n.is_empty() {
                match self.session.friend("FRIENDREQUEST", &n) {
                    Ok(()) => {
                        self.session.state.sys(&format!("friend request sent to {n}"));
                        self.friend_text.clear();
                        open = false;
                    }
                    Err(e) => self.error = Some(e),
                }
            }
            self.friend_open = open;
        }
    }
}

fn hhmm(ts: u64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(ts as i64, 0) {
        chrono::LocalResult::Single(t) => t.format("%H:%M").to_string(),
        _ => String::new(),
    }
}

/// How a quoted line reads in the input: `"<bob> hello" -`, the reply typed after it.
pub fn quote_of(line: &Line) -> String {
    let said = match line.kind {
        Kind::Ex => format!("* {} {}", line.who, line.text),
        _ => format!("<{}> {}", line.who, line.text),
    };
    format!("\"{said}\" -")
}

/// One line of a conversation; a line from someone else that names us stands out. Right-click:
/// quote it into the input, or copy it.
fn draw_line(ui: &mut egui::Ui, line: &Line, me: &str, quote: &mut Option<String>) {
    let t = hhmm(line.ts);
    let job = match line.kind {
        Kind::Say => format!("[{t}] <{}> {}", line.who, line.text),
        Kind::Ex => format!("[{t}]  * {} {}", line.who, line.text),
        Kind::Sys => format!("[{t}] -- {}", line.text),
    };
    let rt = match line.kind {
        Kind::Sys => RichText::new(job).color(Color32::from_rgb(0x88, 0x88, 0x88)),
        Kind::Ex => RichText::new(job).italics(),
        Kind::Say => RichText::new(job),
    };
    let rt = if line.kind != Kind::Sys && !me.is_empty() && line.who != me && crate::state::mentions(&line.text, me) {
        rt.strong().color(Color32::from_rgb(0x1f, 0x5f, 0xa8))
    } else {
        rt
    };
    let r = ui.add(egui::Label::new(rt.clone()).wrap());
    if line.kind != Kind::Sys {
        r.context_menu(|ui| {
            if ui.button("Quote").clicked() {
                *quote = Some(quote_of(line));
                ui.close();
            }
            if ui.button("Copy").clicked() {
                ui.ctx().copy_text(rt.text().to_string());
                ui.close();
            }
            for u in desktop::urls(&line.text) {
                if ui.button(format!("Open {u}")).clicked() {
                    desktop::open_url(&u);
                    ui.close();
                }
            }
        });
    }
}

// ------------------------------------------------------------------ eframe glue

struct Shell {
    app: App,
}

impl eframe::App for Shell {
    /// The session's news, alerts and the tray's actions. eframe calls this even while the window
    /// is minimised or hidden (`ui` it does not), so the tray's Show, a second start's "show" and
    /// the connection's messages are handled there too.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.app.tick(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.app.draw(ui);
        let ctx = ui.ctx().clone();
        if self.app.should_quit() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if self.app.tray.is_some() && self.app.to_tray() && ctx.input(|i| i.viewport().close_requested()) {
            // the window's X keeps barchat running in the tray; Quit (tray or File menu) ends it.
            // Minimised, not hidden: a hidden window gets no repaints on Windows, so the tray's
            // Show could never bring it back.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(s) = self.app.session() {
            s.stop();
        }
    }
}

/// Open the window and run until it closes.
pub fn run() -> Result<(), String> {
    let icon = egui::IconData { rgba: desktop::icon_rgba(64, None), width: 64, height: 64 };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(CLIENT_NAME)
            .with_app_id("barchat")
            .with_inner_size([960.0, 640.0])
            .with_min_inner_size([520.0, 360.0])
            .with_icon(Arc::new(icon)),
        ..Default::default()
    };
    eframe::run_native(
        "barchat",
        options,
        Box::new(|cc| {
            let mut app = App::new(Store::default_location(), Hooks { desktop: true });
            let ctx = cc.egui_ctx.clone();
            let c2 = cc.egui_ctx.clone();
            crate::single::on_show(move || c2.request_repaint());
            app.tray = Tray::new(move || ctx.request_repaint());
            Ok(Box::new(Shell { app }))
        }),
    )
    .map_err(|e| e.to_string())
}
